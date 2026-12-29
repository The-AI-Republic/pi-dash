#![forbid(unsafe_code)]

//! Native `rust/0005_project_identifier_history` migration (OPENDASH-510):
//!
//! - Creates `project_identifier_history` with indexes `(project_id)` and
//!   `(workspace_id, UPPER(old_identifier))`.
//! - Backfills the known past rename `NEWPIDASH -> OPENDASH` for workspace
//!   `ai-republic` (looked up by current identifier `OPENDASH`, so it is a
//!   no-op on databases where that project does not exist).
//! - Also backfills any live project whose original `project_identifiers`
//!   reservation still carries a different identifier than its current
//!   `projects.identifier` (since `project_identifiers` is written once on
//!   app project creation and never updated on rename).

use chrono::Utc;
use sea_orm::{
    sea_query::{Expr, Func},
    ColumnTrait, ConnectionTrait, DbBackend, DbErr, EntityTrait, JoinType, QueryFilter,
    QuerySelect, RelationTrait, Set, Statement,
};
use uuid::Uuid;

use pidash_db::entity::{project_identifier_history, project_identifiers, projects, workspaces};

pub fn create_table_sql() -> &'static str {
    "CREATE TABLE IF NOT EXISTS project_identifier_history (\
        id UUID PRIMARY KEY,\
        workspace_id UUID NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,\
        project_id UUID NOT NULL REFERENCES projects(id) ON DELETE CASCADE,\
        old_identifier TEXT NOT NULL,\
        new_identifier TEXT NOT NULL,\
        changed_at TIMESTAMPTZ NOT NULL DEFAULT now(),\
        changed_by_id UUID REFERENCES users(id) ON DELETE SET NULL\
    )"
}

pub fn create_project_idx_sql() -> &'static str {
    "CREATE INDEX IF NOT EXISTS project_identifier_history_project_id_idx \
        ON project_identifier_history (project_id)"
}

pub fn create_workspace_old_upper_idx_sql() -> &'static str {
    "CREATE INDEX IF NOT EXISTS project_identifier_history_workspace_old_upper_idx \
        ON project_identifier_history (workspace_id, UPPER(old_identifier))"
}

/// Apply DDL and backfill idempotently inside the caller's connection/tx.
pub async fn apply(db: &impl ConnectionTrait) -> Result<(), DbErr> {
    // raw-sql: Rust-owned DDL (CREATE TABLE/INDEX IF NOT EXISTS) is an allowed exception per orm-migration.md §6.
    db.execute(Statement::from_string(
        DbBackend::Postgres,
        create_table_sql(),
    ))
    .await?;
    // raw-sql: Rust-owned DDL (CREATE TABLE/INDEX IF NOT EXISTS) is an allowed exception per orm-migration.md §6.
    db.execute(Statement::from_string(
        DbBackend::Postgres,
        create_project_idx_sql(),
    ))
    .await?;
    // raw-sql: Rust-owned DDL (CREATE TABLE/INDEX IF NOT EXISTS) is an allowed exception per orm-migration.md §6.
    db.execute(Statement::from_string(
        DbBackend::Postgres,
        create_workspace_old_upper_idx_sql(),
    ))
    .await?;

    backfill_known_renames(db).await?;
    Ok(())
}

async fn has_old_identifier(
    db: &impl ConnectionTrait,
    project_id: Uuid,
    old_upper: &str,
) -> Result<bool, DbErr> {
    let hit: Option<Uuid> = project_identifier_history::Entity::find()
        .select_only()
        .column(project_identifier_history::Column::Id)
        .filter(project_identifier_history::Column::ProjectId.eq(project_id))
        .filter(
            Expr::expr(Func::upper(Expr::col(
                project_identifier_history::Column::OldIdentifier,
            )))
            .eq(old_upper),
        )
        .limit(1)
        .into_tuple()
        .one(db)
        .await?;
    Ok(hit.is_some())
}

async fn insert_backfill_row(
    db: &impl ConnectionTrait,
    workspace_id: Uuid,
    project_id: Uuid,
    old_identifier: &str,
    new_identifier: &str,
) -> Result<(), DbErr> {
    let old_upper = old_identifier.trim().to_uppercase();
    let new_upper = new_identifier.trim().to_uppercase();
    if old_upper.is_empty() || new_upper.is_empty() || old_upper == new_upper {
        return Ok(());
    }
    if has_old_identifier(db, project_id, &old_upper).await? {
        return Ok(());
    }
    let row = project_identifier_history::ActiveModel {
        id: Set(Uuid::new_v4()),
        workspace_id: Set(workspace_id),
        project_id: Set(project_id),
        old_identifier: Set(old_upper),
        new_identifier: Set(new_upper),
        changed_at: Set(Utc::now().into()),
        changed_by_id: Set(None),
    };
    project_identifier_history::Entity::insert(row)
        .exec_without_returning(db)
        .await?;
    Ok(())
}

/// Backfill `NEWPIDASH -> OPENDASH` for workspace `ai-republic` (when that
/// project exists) plus any live project whose creation-time
/// `project_identifiers.name` differs from its current `projects.identifier`.
pub async fn backfill_known_renames(db: &impl ConnectionTrait) -> Result<(), DbErr> {
    // 1. Known rename: ai-republic / OPENDASH was previously NEWPIDASH.
    let known: Option<(Uuid, Uuid, String)> = projects::Entity::find()
        .select_only()
        .column(projects::Column::Id)
        .column(projects::Column::WorkspaceId)
        .column(projects::Column::Identifier)
        .join(JoinType::InnerJoin, projects::Relation::Workspaces.def())
        .filter(workspaces::Column::Slug.eq("ai-republic"))
        .filter(workspaces::Column::DeletedAt.is_null())
        .filter(projects::Column::DeletedAt.is_null())
        .filter(Expr::expr(Func::upper(Expr::col(projects::Column::Identifier))).eq("OPENDASH"))
        .into_tuple()
        .one(db)
        .await?;
    if let Some((project_id, workspace_id, current)) = known {
        insert_backfill_row(db, workspace_id, project_id, "NEWPIDASH", &current).await?;
    }

    // 2. Any live project whose initial `project_identifiers.name` differs
    //    from its current `projects.identifier` (e.g. other past renames).
    let drifted: Vec<(Uuid, Uuid, String, String)> = project_identifiers::Entity::find()
        .select_only()
        .column(projects::Column::Id)
        .column(projects::Column::WorkspaceId)
        .column(project_identifiers::Column::Name)
        .column(projects::Column::Identifier)
        .join(
            JoinType::InnerJoin,
            project_identifiers::Relation::Projects.def(),
        )
        .filter(project_identifiers::Column::DeletedAt.is_null())
        .filter(projects::Column::DeletedAt.is_null())
        .filter(
            Expr::expr(Func::upper(Expr::col((
                project_identifiers::Entity,
                project_identifiers::Column::Name,
            ))))
            .ne(Expr::expr(Func::upper(Expr::col((
                projects::Entity,
                projects::Column::Identifier,
            ))))),
        )
        .into_tuple()
        .all(db)
        .await?;
    for (project_id, workspace_id, old_name, current) in drifted {
        insert_backfill_row(db, workspace_id, project_id, &old_name, &current).await?;
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use sea_orm::Database;

    async fn scratch_db() -> Option<sea_orm::DatabaseConnection> {
        let url = match std::env::var("DATABASE_URL") {
            Ok(url) => url,
            Err(_) => {
                eprintln!("skipping live-db test: DATABASE_URL is not set");
                return None;
            }
        };
        let mut opts = sea_orm::ConnectOptions::new(url);
        opts.max_connections(1).sqlx_logging(false);
        Some(Database::connect(opts).await.expect("connect scratch DB"))
    }

    #[tokio::test]
    async fn backfill_adds_newpidash_to_opendash_idempotently_and_is_noop_when_absent() {
        let Some(db) = scratch_db().await else {
            return;
        };
        // Isolate in temporary tables on the single pooled connection.
        for ddl in [
            "CREATE TEMPORARY TABLE users (id UUID PRIMARY KEY)",
            "CREATE TEMPORARY TABLE workspaces (
                id UUID PRIMARY KEY,
                slug TEXT NOT NULL,
                deleted_at TIMESTAMPTZ
            )",
            "CREATE TEMPORARY TABLE projects (
                id UUID PRIMARY KEY,
                workspace_id UUID NOT NULL,
                identifier TEXT NOT NULL,
                deleted_at TIMESTAMPTZ
            )",
            "CREATE TEMPORARY TABLE project_identifiers (
                id BIGINT GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY,
                workspace_id UUID,
                project_id UUID NOT NULL,
                name TEXT NOT NULL,
                deleted_at TIMESTAMPTZ
            )",
            "CREATE TEMPORARY TABLE project_identifier_history (
                id UUID PRIMARY KEY,
                workspace_id UUID NOT NULL,
                project_id UUID NOT NULL,
                old_identifier TEXT NOT NULL,
                new_identifier TEXT NOT NULL,
                changed_at TIMESTAMPTZ NOT NULL DEFAULT now(),
                changed_by_id UUID
            )",
        ] {
            db.execute(Statement::from_string(DbBackend::Postgres, ddl))
                .await
                .expect("temp ddl");
        }

        // 1. Empty DB (self-hoster without ai-republic / OPENDASH): no-op.
        backfill_known_renames(&db)
            .await
            .expect("backfill empty db");
        let rows = project_identifier_history::Entity::find()
            .all(&db)
            .await
            .expect("rows");
        assert!(rows.is_empty(), "empty DB should insert no backfill rows");

        // 2. Seed ai-republic / OPENDASH (and another drifted project).
        let ws_id = Uuid::new_v4();
        let proj_id = Uuid::new_v4();
        let other_proj_id = Uuid::new_v4();
        db.execute(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "INSERT INTO workspaces (id, slug, deleted_at) VALUES ($1, $2, NULL)",
            [ws_id.into(), "ai-republic".into()],
        ))
        .await
        .expect("insert ws");
        db.execute(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "INSERT INTO projects (id, workspace_id, identifier, deleted_at) \
             VALUES ($1, $2, 'OPENDASH', NULL), ($3, $2, 'BETA', NULL)",
            [proj_id.into(), ws_id.into(), other_proj_id.into()],
        ))
        .await
        .expect("insert projects");
        db.execute(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "INSERT INTO project_identifiers (workspace_id, project_id, name, deleted_at) \
             VALUES ($1, $2, 'NEWPIDASH', NULL), ($1, $3, 'ALPHA', NULL)",
            [ws_id.into(), proj_id.into(), other_proj_id.into()],
        ))
        .await
        .expect("insert project_identifiers");

        backfill_known_renames(&db).await.expect("first backfill");
        // Re-running is idempotent (no duplicate rows).
        backfill_known_renames(&db).await.expect("second backfill");

        let rows = project_identifier_history::Entity::find()
            .all(&db)
            .await
            .expect("rows");
        let pairs: Vec<(Uuid, String, String)> = rows
            .iter()
            .map(|r| {
                (
                    r.project_id,
                    r.old_identifier.clone(),
                    r.new_identifier.clone(),
                )
            })
            .collect();
        assert_eq!(pairs.len(), 2, "expected 2 unique backfill rows: {pairs:?}");
        assert!(pairs.contains(&(proj_id, "NEWPIDASH".to_owned(), "OPENDASH".to_owned())));
        assert!(pairs.contains(&(other_proj_id, "ALPHA".to_owned(), "BETA".to_owned())));
    }
}

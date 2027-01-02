//! Module fixtures for the module operation tests, on top of the shared
//! live-db helpers.

use pidash_db::entity::{module_issues, modules};
use sea_orm::EntityTrait;
use sqlx::PgPool;
use uuid::Uuid;

use crate::operations::deps::Deps;

pub(crate) async fn seed_module(
    pool: &PgPool,
    workspace_id: Uuid,
    project_id: Uuid,
    status: &str,
) -> Uuid {
    let id = Uuid::new_v4();
    let owner: Uuid = sqlx::query_scalar("SELECT owner_id FROM workspaces WHERE id = $1")
        .bind(workspace_id)
        .fetch_one(pool)
        .await
        .expect("workspace owner");
    sqlx::query(
        "INSERT INTO modules (id, created_at, updated_at, name, description, start_date, \
         target_date, status, created_by_id, lead_id, project_id, updated_by_id, workspace_id, \
         view_props, sort_order, external_id, external_source, archived_at, logo_props, \
         deleted_at) VALUES ($1, now(), now(), $2, '', NULL, NULL, $3, $4, NULL, $5, NULL, \
         $6, '{}', 65535, NULL, NULL, NULL, '{}', NULL)",
    )
    .bind(id)
    .bind(format!("Test module {id}"))
    .bind(status)
    .bind(owner)
    .bind(project_id)
    .bind(workspace_id)
    .execute(pool)
    .await
    .expect("seed module");
    id
}

pub(crate) async fn fetch_module(deps: &Deps, id: Uuid) -> modules::Model {
    modules::Entity::find_by_id(id)
        .one(deps.orm())
        .await
        .expect("query module")
        .expect("module row")
}

pub(crate) async fn seed_module_issue(
    pool: &PgPool,
    workspace_id: Uuid,
    project_id: Uuid,
    module_id: Uuid,
    issue_id: Uuid,
) -> Uuid {
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO module_issues (id, created_at, updated_at, issue_id, module_id, project_id, \
         workspace_id) VALUES ($1, now(), now(), $2, $3, $4, $5)",
    )
    .bind(id)
    .bind(issue_id)
    .bind(module_id)
    .bind(project_id)
    .bind(workspace_id)
    .execute(pool)
    .await
    .expect("seed module issue");
    id
}

pub(crate) async fn fetch_module_issue(deps: &Deps, id: Uuid) -> module_issues::Model {
    module_issues::Entity::find_by_id(id)
        .one(deps.orm())
        .await
        .expect("query module issue")
        .expect("module issue row")
}

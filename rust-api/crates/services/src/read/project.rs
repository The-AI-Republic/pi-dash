//! Project loader: one resolver by id or identifier returns the project
//! model plus the workspace slug it lives in.

use sea_orm::{ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter, QuerySelect};
use sqlx::PgPool;
use uuid::Uuid;

use pidash_db::entity::{projects, workspaces};
use pidash_db::v1_projects::models::project::ProjectLookup;

use super::{DbError, Error};

/// One loaded project: the entity model plus the workspace slug it was
/// resolved in.
#[derive(Debug, Clone)]
pub struct LoadedProject {
    pub model: projects::Model,
    pub workspace_slug: String,
}

/// Resolve one live (not soft-deleted) project by pk or normalized
/// identifier in this workspace slug. `None` when the lookup misses, the
/// project is soft-deleted, or the workspace slug does not match.
pub async fn resolve_project(
    pool: &PgPool,
    workspace_slug: &str,
    lookup: &ProjectLookup,
) -> Result<Option<LoadedProject>, Error> {
    let db = pidash_db::pool::sea_orm_connection(pool);
    let row = project_lookup_select(workspace_slug, lookup)
        .one(&db)
        .await
        .map_err(|error| DbError::from_orm("resolve-project", error))?;
    Ok(row.and_then(|(model, workspace)| {
        workspace.map(|workspace| LoadedProject {
            model,
            workspace_slug: workspace.slug,
        })
    }))
}

/// Whether a live (not soft-deleted) project with `project_id` exists in
/// this workspace slug, read through a caller-supplied connection.
pub async fn live_project_exists_on<C: ConnectionTrait>(
    db: &C,
    workspace_slug: &str,
    project_id: Uuid,
) -> Result<bool, Error> {
    let row = projects::Entity::find()
        .find_also_related(workspaces::Entity)
        .filter(projects::Column::DeletedAt.is_null())
        .filter(projects::Column::Id.eq(project_id))
        .filter(workspaces::Column::Slug.eq(workspace_slug))
        .limit(1)
        .one(db)
        .await
        .map_err(|error| DbError::from_orm("live-project", error))?;
    Ok(row.is_some())
}

/// The project lookup statement: the project row joined to its workspace,
/// scoped by workspace slug and the pk/identifier branch of
/// `Project.resolve`.
fn project_lookup_select(
    workspace_slug: &str,
    lookup: &ProjectLookup,
) -> sea_orm::SelectTwo<projects::Entity, workspaces::Entity> {
    let mut query = projects::Entity::find()
        .find_also_related(workspaces::Entity)
        .filter(projects::Column::DeletedAt.is_null())
        .filter(workspaces::Column::Slug.eq(workspace_slug));
    query = match lookup {
        ProjectLookup::Pk(id) => query.filter(projects::Column::Id.eq(*id)),
        ProjectLookup::Identifier(identifier) => {
            query.filter(projects::Column::Identifier.eq(identifier.as_str()))
        }
    };
    query.limit(1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sea_orm::QueryTrait;

    #[test]
    fn project_lookup_shape_covers_both_branches() {
        let id = uuid::Uuid::nil();
        let by_pk = project_lookup_select("acme", &ProjectLookup::Pk(id))
            .build(sea_orm::DbBackend::Postgres)
            .to_string();
        assert!(by_pk.contains(r#"JOIN "workspaces""#), "{by_pk}");
        assert!(
            by_pk.contains(r#""projects"."deleted_at" IS NULL"#),
            "{by_pk}"
        );
        assert!(by_pk.contains(r#""workspaces"."slug" = "#), "{by_pk}");
        assert!(by_pk.contains(r#""projects"."id" = "#), "{by_pk}");
        assert!(by_pk.contains("LIMIT 1"), "{by_pk}");

        let by_identifier =
            project_lookup_select("acme", &ProjectLookup::Identifier("SEED".to_owned()))
                .build(sea_orm::DbBackend::Postgres)
                .to_string();
        assert!(
            by_identifier.contains(r#""projects"."identifier" = "#),
            "{by_identifier}"
        );
        assert!(
            !by_identifier.contains(r#""projects"."id" = "#),
            "{by_identifier}"
        );
    }

    mod live {
        use super::*;
        use crate::read::test_support::{pool, seed_world};

        #[tokio::test]
        async fn resolve_project_by_pk_identifier_and_misses() {
            let Some(db) = pool().await else { return };
            let world = seed_world(&db).await;

            let by_pk = resolve_project(
                &db,
                &world.workspace_slug,
                &ProjectLookup::Pk(world.project_id),
            )
            .await
            .expect("resolve")
            .expect("present");
            assert_eq!(by_pk.model.id, world.project_id);
            assert_eq!(by_pk.model.name, "Seed Project");
            assert_eq!(by_pk.workspace_slug, world.workspace_slug);

            let by_identifier = resolve_project(
                &db,
                &world.workspace_slug,
                &pidash_db::v1_projects::models::project::classify_lookup("  seed  "),
            )
            .await
            .expect("resolve")
            .expect("present");
            assert_eq!(by_identifier.model.id, world.project_id);

            assert!(
                resolve_project(&db, "wrong-slug", &ProjectLookup::Pk(world.project_id))
                    .await
                    .expect("miss")
                    .is_none()
            );
            assert!(resolve_project(
                &db,
                &world.workspace_slug,
                &ProjectLookup::Pk(uuid::Uuid::new_v4())
            )
            .await
            .expect("miss")
            .is_none());
            assert!(resolve_project(
                &db,
                &world.workspace_slug,
                &ProjectLookup::Identifier("NOPE".to_owned())
            )
            .await
            .expect("miss")
            .is_none());

            sqlx::query("UPDATE projects SET deleted_at = now() WHERE id = $1")
                .bind(world.project_id)
                .execute(&db)
                .await
                .expect("soft-delete project");
            assert!(resolve_project(
                &db,
                &world.workspace_slug,
                &ProjectLookup::Pk(world.project_id)
            )
            .await
            .expect("soft-deleted miss")
            .is_none());
        }
    }
}

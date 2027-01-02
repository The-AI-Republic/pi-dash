//! The shared "archive a module" operation (`open` / `apply`).
//!
//! `open` authorizes the actor through [`Action::ModuleArchive`] and loads
//! the live module snapshot. `apply` takes the grant (and no second actor),
//! locks the row in its own transaction, re-checks the archive guard on the
//! locked row and stamps `archived_at`/`updated_at`/`updated_by_id`,
//! soft-deleting the module's live favorites on the same transaction.

use chrono::{DateTime, Utc};
use uuid::Uuid;

use crate::domain::ctx::WriteCtx;
use crate::domain::modules::set_module_archive;
use crate::domain::WriteTxn;
use crate::operations::actor::Actor;
use crate::operations::authz::{authorize_project, Action, ProjectGrant, ProjectRef};
use crate::operations::deps::Deps;
use crate::operations::error::{Entity, OpError, RuleViolation};
use crate::operations::now_micros;
use crate::read::module::{load_module_for_write, lock_module_for_write_on, ModuleWriteRow};

/// The frontend's message for a module whose status cannot be archived.
const NOT_ARCHIVABLE_MESSAGE: &str = "Only completed or cancelled modules can be archived";

/// Proof that the actor may archive this module, with the loaded snapshot.
///
/// Carries the authorizing actor; `apply` takes no second actor.
pub struct ArchiveGrant {
    authz: ProjectGrant,
    snapshot: ModuleWriteRow,
}

impl ArchiveGrant {
    /// The live module snapshot `open` loaded (for rendering only).
    pub fn snapshot(&self) -> &ModuleWriteRow {
        &self.snapshot
    }

    /// The shared project grant the authorization produced.
    pub fn authz(&self) -> &ProjectGrant {
        &self.authz
    }
}

/// What one archive applied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveOutcome {
    pub module_id: Uuid,
    pub archived_at: DateTime<Utc>,
}

/// Authorize `module.archive` for `project` without loading the module.
///
/// Frontends that activate the actor timezone after the permission gate
/// call this first, then activate their timezone, then
/// [`open_with_authz`].
pub async fn authorize(
    deps: &Deps,
    actor: &Actor,
    project: ProjectRef<'_>,
) -> Result<ProjectGrant, OpError> {
    authorize_project(deps, actor, Action::ModuleArchive, project, None).await
}

/// Authorize and load the live module snapshot in the grant's project.
pub async fn open(
    deps: &Deps,
    actor: &Actor,
    project: ProjectRef<'_>,
    module_id: Uuid,
) -> Result<ArchiveGrant, OpError> {
    let authz = authorize(deps, actor, project).await?;
    open_with_authz(deps, authz, module_id).await
}

/// Load the live module snapshot under an already authorized grant.
pub async fn open_with_authz(
    deps: &Deps,
    authz: ProjectGrant,
    module_id: Uuid,
) -> Result<ArchiveGrant, OpError> {
    let snapshot = load_module_for_write(
        deps.pool(),
        authz.workspace_id(),
        authz.project_id(),
        module_id,
    )
    .await
    .map_err(|_| OpError::Internal)?
    .ok_or(OpError::NotFound(Entity::Module))?;
    Ok(ArchiveGrant { authz, snapshot })
}

/// Archive the granted module in one transaction.
///
/// The row is locked again in the grant's workspace/project scope and the
/// guard runs against the locked row: a missing or moved row is
/// `NotFound(Module)`; a status other than `completed`/`cancelled` is the
/// frontend's archive refusal. On success the archived_at/updated_at/
/// updated_by stamps and the favorite cleanup commit together.
pub async fn apply(deps: &Deps, grant: ArchiveGrant) -> Result<ArchiveOutcome, OpError> {
    let actor = grant.authz.actor().clone();
    let workspace_id = grant.authz.workspace_id();
    let project_id = grant.authz.project_id();
    let write_ctx = WriteCtx::from(&actor).with_scope(crate::domain::WriteScope {
        workspace_id: Some(workspace_id),
        project_id: Some(project_id),
    });
    let module_id = grant.snapshot.id;

    let mut txn = WriteTxn::begin(deps.orm())
        .await
        .map_err(|_| OpError::Internal)?;
    let result = archive_in_txn(
        &write_ctx,
        &mut txn,
        workspace_id,
        project_id,
        module_id,
        now_micros(),
    )
    .await;
    match result {
        Ok(outcome) => {
            txn.commit().await.map_err(|_| OpError::Internal)?;
            Ok(outcome)
        }
        Err(error) => {
            let _ = txn.rollback().await;
            Err(error)
        }
    }
}

async fn archive_in_txn(
    write_ctx: &WriteCtx,
    txn: &mut WriteTxn,
    workspace_id: Uuid,
    project_id: Uuid,
    module_id: Uuid,
    now: DateTime<Utc>,
) -> Result<ArchiveOutcome, OpError> {
    let locked = lock_module_for_write_on(&txn.connection(), workspace_id, project_id, module_id)
        .await
        .map_err(|_| OpError::Internal)?
        .ok_or(OpError::NotFound(Entity::Module))?;
    if !matches!(locked.status.as_str(), "completed" | "cancelled") {
        return Err(OpError::Rule(RuleViolation::Custom(
            NOT_ARCHIVABLE_MESSAGE.to_owned(),
        )));
    }
    set_module_archive(
        write_ctx,
        txn,
        locked.id,
        locked.workspace_id,
        locked.project_id,
        Some(now),
        now,
    )
    .await
    .map_err(|error| {
        if error.is_not_found() {
            OpError::NotFound(Entity::Module)
        } else {
            OpError::Internal
        }
    })?;
    Ok(ArchiveOutcome {
        module_id: locked.id,
        archived_at: now,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::operations::authz::GrantBasis;
    use crate::operations::cycle::test_support::{
        favorite_deleted_at, scratch_pool, seed_favorite, seed_project_member, seed_second_project,
        seed_workspace_member, test_actor, test_deps,
    };
    use crate::operations::error::ForbidReason;
    use crate::operations::module::test_support::{fetch_module, seed_module};
    use crate::read::test_support::{seed_world, World};
    use sqlx::PgPool;

    async fn member_world(pool: &PgPool) -> (World, Deps, Actor) {
        let world = seed_world(pool).await;
        seed_workspace_member(pool, world.workspace_id, world.user_id, 15).await;
        seed_project_member(
            pool,
            world.workspace_id,
            world.project_id,
            world.user_id,
            15,
        )
        .await;
        let deps = test_deps(pool.clone());
        let actor = test_actor(world.user_id);
        (world, deps, actor)
    }

    async fn member_pool_world() -> Option<(PgPool, World, Deps, Actor)> {
        let pool = scratch_pool(2).await?;
        let (world, deps, actor) = member_world(&pool).await;
        Some((pool, world, deps, actor))
    }

    fn module_ref<'a>(world: &'a World) -> ProjectRef<'a> {
        ProjectRef::by_id(&world.workspace_slug, world.project_id)
    }

    #[tokio::test]
    async fn archive_stamps_module_and_soft_deletes_favorites() {
        let Some((pool, world, deps, actor)) = member_pool_world().await else {
            return;
        };
        let module_id = seed_module(&pool, world.workspace_id, world.project_id, "completed").await;
        let other_module =
            seed_module(&pool, world.workspace_id, world.project_id, "completed").await;
        let favorite = seed_favorite(
            &pool,
            world.workspace_id,
            world.project_id,
            "module",
            module_id,
            world.user_id,
        )
        .await;
        let other_favorite = seed_favorite(
            &pool,
            world.workspace_id,
            world.project_id,
            "module",
            other_module,
            world.user_id,
        )
        .await;
        let other_type = seed_favorite(
            &pool,
            world.workspace_id,
            world.project_id,
            "cycle",
            module_id,
            world.user_id,
        )
        .await;

        let grant = open(&deps, &actor, module_ref(&world), module_id)
            .await
            .expect("open");
        assert_eq!(grant.snapshot().id, module_id);
        assert_eq!(grant.snapshot().archived_at, None);
        let outcome = apply(&deps, grant).await.expect("apply");
        let stamped = outcome.archived_at;
        assert_eq!(outcome.module_id, module_id);
        assert_eq!(stamped.timestamp_subsec_nanos() % 1000, 0);

        let row = fetch_module(&deps, module_id).await;
        assert_eq!(
            row.archived_at.map(|at| at.with_timezone(&Utc)),
            Some(stamped)
        );
        assert_eq!(row.updated_at.with_timezone(&Utc), stamped);
        assert_eq!(row.updated_by_id, Some(world.user_id));
        assert_eq!(favorite_deleted_at(&deps, favorite).await, Some(stamped));
        assert_eq!(favorite_deleted_at(&deps, other_favorite).await, None);
        assert_eq!(favorite_deleted_at(&deps, other_type).await, None);
    }

    #[tokio::test]
    async fn archive_refuses_unfinished_statuses_without_writing() {
        let Some((pool, world, deps, actor)) = member_pool_world().await else {
            return;
        };
        for status in ["planned", "in-progress", "paused", "draft"] {
            let module_id = seed_module(&pool, world.workspace_id, world.project_id, status).await;
            let before = fetch_module(&deps, module_id).await;
            let favorite = seed_favorite(
                &pool,
                world.workspace_id,
                world.project_id,
                "module",
                module_id,
                world.user_id,
            )
            .await;
            let grant = open(&deps, &actor, module_ref(&world), module_id)
                .await
                .expect("open unfinished");
            let error = apply(&deps, grant).await.expect_err("unfinished refused");
            assert_eq!(
                error,
                OpError::Rule(RuleViolation::Custom(NOT_ARCHIVABLE_MESSAGE.to_owned()))
            );
            let after = fetch_module(&deps, module_id).await;
            assert_eq!(after.archived_at, None);
            assert_eq!(after.updated_at, before.updated_at);
            assert_eq!(after.updated_by_id, before.updated_by_id);
            assert_eq!(favorite_deleted_at(&deps, favorite).await, None);
        }
    }

    #[tokio::test]
    async fn archive_admits_cancelled_status_and_denies_guest() {
        let pool = match scratch_pool(2).await {
            Some(pool) => pool,
            None => return,
        };
        let world = seed_world(&pool).await;
        seed_workspace_member(&pool, world.workspace_id, world.user_id, 15).await;
        seed_project_member(
            &pool,
            world.workspace_id,
            world.project_id,
            world.user_id,
            5,
        )
        .await;
        let deps = test_deps(pool.clone());
        let actor = test_actor(world.user_id);
        let module_id = seed_module(&pool, world.workspace_id, world.project_id, "cancelled").await;
        let error = open(&deps, &actor, module_ref(&world), module_id)
            .await
            .err()
            .expect("guest denied");
        assert_eq!(error, OpError::Forbidden(ForbidReason::RoleTooLow));

        // A project admin (role 20) passes on the project role alone; a
        // workspace member (role 15) with project admin is enough.
        let project_admin_world = seed_world(&pool).await;
        seed_workspace_member(
            &pool,
            project_admin_world.workspace_id,
            project_admin_world.user_id,
            15,
        )
        .await;
        seed_project_member(
            &pool,
            project_admin_world.workspace_id,
            project_admin_world.project_id,
            project_admin_world.user_id,
            20,
        )
        .await;
        let project_admin_actor = test_actor(project_admin_world.user_id);
        let project_admin_module = seed_module(
            &pool,
            project_admin_world.workspace_id,
            project_admin_world.project_id,
            "cancelled",
        )
        .await;
        let grant = open(
            &deps,
            &project_admin_actor,
            module_ref(&project_admin_world),
            project_admin_module,
        )
        .await
        .expect("project admin admitted");
        assert_eq!(grant.authz().basis(), GrantBasis::Role);
        let outcome = apply(&deps, grant).await.expect("apply");
        assert_eq!(outcome.module_id, project_admin_module);

        // The archive routes keep workspace_admin_bypass false: a workspace
        // ADMIN holding only project GUEST is denied.
        let admin_world = seed_world(&pool).await;
        seed_workspace_member(&pool, admin_world.workspace_id, admin_world.user_id, 20).await;
        seed_project_member(
            &pool,
            admin_world.workspace_id,
            admin_world.project_id,
            admin_world.user_id,
            5,
        )
        .await;
        let admin_actor = test_actor(admin_world.user_id);
        let admin_module = seed_module(
            &pool,
            admin_world.workspace_id,
            admin_world.project_id,
            "completed",
        )
        .await;
        let error = open(&deps, &admin_actor, module_ref(&admin_world), admin_module)
            .await
            .err()
            .expect("workspace admin guest denied on archive");
        assert_eq!(error, OpError::Forbidden(ForbidReason::RoleTooLow));
    }

    #[tokio::test]
    async fn archive_denies_non_member_before_lookup_and_missing_module_after_auth() {
        let pool = match scratch_pool(2).await {
            Some(pool) => pool,
            None => return,
        };
        let world = seed_world(&pool).await;
        let deps = test_deps(pool.clone());
        let outsider = test_actor(world.user_id);
        let error = open(&deps, &outsider, module_ref(&world), Uuid::new_v4())
            .await
            .err()
            .expect("outsider denied");
        assert_eq!(error, OpError::Forbidden(ForbidReason::NotMember));

        let member_world = seed_world(&pool).await;
        seed_workspace_member(&pool, member_world.workspace_id, member_world.user_id, 15).await;
        seed_project_member(
            &pool,
            member_world.workspace_id,
            member_world.project_id,
            member_world.user_id,
            20,
        )
        .await;
        let admin = test_actor(member_world.user_id);
        let error = open(&deps, &admin, module_ref(&member_world), Uuid::new_v4())
            .await
            .err()
            .expect("missing module");
        assert_eq!(error, OpError::NotFound(Entity::Module));
    }

    #[tokio::test]
    async fn archive_is_tenant_scoped_and_allows_archived_project() {
        let Some((pool, world, deps, actor)) = member_pool_world().await else {
            return;
        };
        let other_project = seed_second_project(&pool, world.workspace_id).await;
        let foreign_module =
            seed_module(&pool, world.workspace_id, other_project, "completed").await;
        let error = open(&deps, &actor, module_ref(&world), foreign_module)
            .await
            .err()
            .expect("foreign project module hidden");
        assert_eq!(error, OpError::NotFound(Entity::Module));

        sqlx::query("UPDATE projects SET archived_at = now() WHERE id = $1")
            .bind(world.project_id)
            .execute(&pool)
            .await
            .expect("archive project");
        let module_id = seed_module(&pool, world.workspace_id, world.project_id, "completed").await;
        let grant = open(&deps, &actor, module_ref(&world), module_id)
            .await
            .expect("archived project allowed");
        assert_eq!(grant.authz().basis(), GrantBasis::Role);
        let outcome = apply(&deps, grant).await.expect("apply");
        assert_eq!(outcome.module_id, module_id);
    }

    #[tokio::test]
    async fn archive_apply_relocks_and_misses_a_deleted_module() {
        let Some((pool, world, deps, actor)) = member_pool_world().await else {
            return;
        };
        let module_id = seed_module(&pool, world.workspace_id, world.project_id, "completed").await;
        let grant = open(&deps, &actor, module_ref(&world), module_id)
            .await
            .expect("open");
        sqlx::query("UPDATE modules SET deleted_at = now() WHERE id = $1")
            .bind(module_id)
            .execute(&pool)
            .await
            .expect("soft delete module");
        let error = apply(&deps, grant)
            .await
            .expect_err("deleted module missed");
        assert_eq!(error, OpError::NotFound(Entity::Module));
        let row = fetch_module(&deps, module_id).await;
        assert_eq!(row.archived_at, None);
    }
}

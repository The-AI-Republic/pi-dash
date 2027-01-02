//! The shared "delete a cycle" operation (`open` / `apply`).
//!
//! `open` authorizes the actor through [`Action::CycleDelete`] (project
//! ADMIN, the cycle creator fast path and the workspace-admin exception)
//! and loads the live cycle snapshot plus its live bridge issue ids.
//! `apply` takes the grant (and no second actor), locks the cycle row in
//! its own transaction, re-reads the live bridge issue ids, writes the
//! soft delete and its fan-out through the domain writer, and returns the
//! outcome the frontends publish as their delete event.

use chrono::{DateTime, Utc};
use uuid::Uuid;

use crate::domain::ctx::WriteCtx;
use crate::domain::cycles::delete_cycle;
use crate::domain::WriteTxn;
use crate::operations::actor::Actor;
use crate::operations::authz::{authorize_project, Action, ProjectGrant, ProjectRef};
use crate::operations::deps::Deps;
use crate::operations::error::{Entity, OpError};
use crate::operations::now_micros;
use crate::read::cycle::{
    load_cycle_for_write, load_cycle_issue_ids, load_cycle_issue_ids_on, lock_cycle_for_write_on,
    CycleWriteRow,
};

/// The live cycle snapshot and bridge issues `open` loaded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CycleDeleteSnapshot {
    pub cycle: CycleWriteRow,
    pub issue_ids: Vec<Uuid>,
}

/// Proof that the actor may delete this cycle, with the loaded snapshot.
///
/// Carries the authorizing actor; `apply` takes no second actor.
pub struct DeleteGrant {
    authz: ProjectGrant,
    snapshot: CycleDeleteSnapshot,
}

impl DeleteGrant {
    /// The live cycle snapshot `open` loaded (for rendering only).
    pub fn snapshot(&self) -> &CycleDeleteSnapshot {
        &self.snapshot
    }

    /// The shared project grant the authorization produced.
    pub fn authz(&self) -> &ProjectGrant {
        &self.authz
    }
}

/// What one delete applied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeleteOutcome {
    pub cycle_id: Uuid,
    pub name: String,
    pub issue_ids: Vec<Uuid>,
    pub deleted_at: DateTime<Utc>,
}

/// Authorize `cycle.delete` for `project` without loading the cycle.
///
/// The cycle id feeds the action's creator probe, so a workspace-member
/// creator passes without an ADMIN project role. Frontends that activate
/// the actor timezone after the permission gate call this first, then
/// activate their timezone, then [`open_with_authz`].
pub async fn authorize(
    deps: &Deps,
    actor: &Actor,
    project: ProjectRef<'_>,
    cycle_id: Uuid,
) -> Result<ProjectGrant, OpError> {
    authorize_project(deps, actor, Action::CycleDelete, project, Some(cycle_id)).await
}

/// Authorize and load the live cycle snapshot in the grant's project.
pub async fn open(
    deps: &Deps,
    actor: &Actor,
    project: ProjectRef<'_>,
    cycle_id: Uuid,
) -> Result<DeleteGrant, OpError> {
    let authz = authorize(deps, actor, project, cycle_id).await?;
    open_with_authz(deps, authz, cycle_id).await
}

/// Load the live cycle snapshot and bridge ids under an already
/// authorized grant.
pub async fn open_with_authz(
    deps: &Deps,
    authz: ProjectGrant,
    cycle_id: Uuid,
) -> Result<DeleteGrant, OpError> {
    let cycle = load_cycle_for_write(
        deps.pool(),
        authz.workspace_id(),
        authz.project_id(),
        cycle_id,
    )
    .await
    .map_err(|_| OpError::Internal)?
    .ok_or(OpError::NotFound(Entity::Cycle))?;
    let issue_ids = load_cycle_issue_ids(deps.pool(), cycle_id)
        .await
        .map_err(|_| OpError::Internal)?;
    Ok(DeleteGrant {
        authz,
        snapshot: CycleDeleteSnapshot { cycle, issue_ids },
    })
}

/// Delete the granted cycle in one transaction.
///
/// The row is locked again in the grant's workspace/project scope and the
/// write runs against the locked row: a missing or moved row is
/// `NotFound(Cycle)`. The live bridge ids are read after the lock so the
/// returned outcome matches the rows the cascade deletes.
pub async fn apply(deps: &Deps, grant: DeleteGrant) -> Result<DeleteOutcome, OpError> {
    let actor = grant.authz.actor().clone();
    let workspace_id = grant.authz.workspace_id();
    let project_id = grant.authz.project_id();
    let write_ctx = WriteCtx::from(&actor).with_scope(crate::domain::WriteScope {
        workspace_id: Some(workspace_id),
        project_id: Some(project_id),
    });
    let cycle_id = grant.snapshot.cycle.id;

    let mut txn = WriteTxn::begin(deps.orm())
        .await
        .map_err(|_| OpError::Internal)?;
    let result = delete_in_txn(&write_ctx, &mut txn, workspace_id, project_id, cycle_id).await;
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

async fn delete_in_txn(
    write_ctx: &WriteCtx,
    txn: &mut WriteTxn,
    workspace_id: Uuid,
    project_id: Uuid,
    cycle_id: Uuid,
) -> Result<DeleteOutcome, OpError> {
    let locked = lock_cycle_for_write_on(&txn.connection(), workspace_id, project_id, cycle_id)
        .await
        .map_err(|_| OpError::Internal)?
        .ok_or(OpError::NotFound(Entity::Cycle))?;
    let issue_ids = load_cycle_issue_ids_on(&txn.connection(), cycle_id)
        .await
        .map_err(|_| OpError::Internal)?;
    let now = now_micros();
    delete_cycle(
        write_ctx,
        txn,
        locked.id,
        locked.workspace_id,
        locked.project_id,
        now,
        now,
    )
    .await
    .map_err(|error| {
        if error.is_not_found() {
            OpError::NotFound(Entity::Cycle)
        } else {
            OpError::Internal
        }
    })?;
    Ok(DeleteOutcome {
        cycle_id: locked.id,
        name: locked.name,
        issue_ids,
        deleted_at: now,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::operations::authz::GrantBasis;
    use crate::operations::cycle::test_support::{
        favorite_deleted_at, fetch_cycle, scratch_pool, seed_cycle, seed_favorite,
        seed_project_member, seed_second_project, seed_workspace_member, test_actor, test_deps,
    };
    use crate::operations::error::ForbidReason;
    use crate::read::test_support::{seed_world, World};
    use sqlx::PgPool;

    async fn admin_world(pool: &PgPool) -> (World, Deps, Actor) {
        let world = seed_world(pool).await;
        seed_workspace_member(pool, world.workspace_id, world.user_id, 15).await;
        seed_project_member(
            pool,
            world.workspace_id,
            world.project_id,
            world.user_id,
            20,
        )
        .await;
        let deps = test_deps(pool.clone());
        let actor = test_actor(world.user_id);
        (world, deps, actor)
    }

    async fn admin_pool_world() -> Option<(PgPool, World, Deps, Actor)> {
        let pool = scratch_pool(2).await?;
        let (world, deps, actor) = admin_world(&pool).await;
        Some((pool, world, deps, actor))
    }

    async fn creator_elsewhere(pool: &PgPool) -> Uuid {
        seed_world(pool).await.user_id
    }

    async fn set_cycle_creator(pool: &PgPool, cycle_id: Uuid, creator: Uuid) {
        sqlx::query("UPDATE cycles SET created_by_id = $1 WHERE id = $2")
            .bind(creator)
            .bind(cycle_id)
            .execute(pool)
            .await
            .expect("set cycle creator");
    }

    async fn seed_bridge(
        pool: &PgPool,
        world: &World,
        cycle_id: Uuid,
        project_id: Uuid,
        issue_id: Uuid,
        actor: Uuid,
    ) -> Uuid {
        let id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO cycle_issues (id, created_at, updated_at, created_by_id, cycle_id, \
             issue_id, project_id, updated_by_id, workspace_id, deleted_at) VALUES ($1, now(), \
             now(), $2, $3, $4, $5, $2, $6, NULL)",
        )
        .bind(id)
        .bind(actor)
        .bind(cycle_id)
        .bind(issue_id)
        .bind(project_id)
        .bind(world.workspace_id)
        .execute(pool)
        .await
        .expect("seed cycle issue");
        id
    }

    async fn bridge_deleted_at(pool: &PgPool, id: Uuid) -> Option<chrono::DateTime<Utc>> {
        sqlx::query_scalar::<_, Option<chrono::DateTime<Utc>>>(
            "SELECT deleted_at FROM cycle_issues WHERE id = $1",
        )
        .bind(id)
        .fetch_one(pool)
        .await
        .expect("fetch bridge deleted_at")
    }

    async fn seed_recent_visit(
        pool: &PgPool,
        world: &World,
        cycle_id: Uuid,
        entity_name: &str,
        user_id: Uuid,
    ) -> Uuid {
        let id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO user_recent_visits (id, workspace_id, project_id, \
             entity_identifier, entity_name, user_id, created_at, updated_at, visited_at) \
             VALUES ($1, $2, $3, $4, $5, $6, now(), now(), now())",
        )
        .bind(id)
        .bind(world.workspace_id)
        .bind(world.project_id)
        .bind(cycle_id)
        .bind(entity_name)
        .bind(user_id)
        .execute(pool)
        .await
        .expect("seed recent visit");
        id
    }

    async fn recent_visit_exists(pool: &PgPool, id: Uuid) -> bool {
        sqlx::query_scalar::<_, bool>(
            "SELECT exists(SELECT 1 FROM user_recent_visits WHERE id = $1)",
        )
        .bind(id)
        .fetch_one(pool)
        .await
        .expect("query recent visit")
    }

    fn delete_ref<'a>(world: &'a World) -> ProjectRef<'a> {
        ProjectRef::by_id(&world.workspace_slug, world.project_id)
    }

    #[tokio::test]
    async fn delete_soft_deletes_cycle_bridges_favorites_and_recent_visits() {
        let Some((pool, world, deps, actor)) = admin_pool_world().await else {
            return;
        };
        let other = seed_world(&pool).await;
        let cycle_id = seed_cycle(&pool, world.workspace_id, world.project_id, None).await;
        set_cycle_creator(&pool, cycle_id, other.user_id).await;
        let sibling = seed_cycle(&pool, world.workspace_id, world.project_id, None).await;
        let other_project = seed_second_project(&pool, world.workspace_id).await;
        let bridge = seed_bridge(
            &pool,
            &world,
            cycle_id,
            other_project,
            world.issue_id,
            actor.user_id,
        )
        .await;
        let sibling_bridge = seed_bridge(
            &pool,
            &world,
            sibling,
            world.project_id,
            world.issue_id,
            actor.user_id,
        )
        .await;
        let favorite = seed_favorite(
            &pool,
            world.workspace_id,
            world.project_id,
            "cycle",
            cycle_id,
            actor.user_id,
        )
        .await;
        let other_user_favorite = seed_favorite(
            &pool,
            world.workspace_id,
            world.project_id,
            "cycle",
            cycle_id,
            other.user_id,
        )
        .await;
        let other_type = seed_favorite(
            &pool,
            world.workspace_id,
            world.project_id,
            "module",
            cycle_id,
            actor.user_id,
        )
        .await;
        let visit = seed_recent_visit(&pool, &world, cycle_id, "cycle", actor.user_id).await;
        let other_name_visit =
            seed_recent_visit(&pool, &world, cycle_id, "issue", actor.user_id).await;

        let grant = open(&deps, &actor, delete_ref(&world), cycle_id)
            .await
            .expect("open");
        assert_eq!(grant.snapshot().cycle.id, cycle_id);
        assert_eq!(grant.snapshot().cycle.name, "Test cycle");
        assert_eq!(grant.snapshot().issue_ids, vec![world.issue_id]);
        assert_eq!(grant.authz().basis(), GrantBasis::Role);
        let outcome = apply(&deps, grant).await.expect("apply");
        assert_eq!(outcome.cycle_id, cycle_id);
        assert_eq!(outcome.name, "Test cycle");
        assert_eq!(outcome.issue_ids, vec![world.issue_id]);
        assert_eq!(outcome.deleted_at.timestamp_subsec_nanos() % 1000, 0);

        let row = fetch_cycle(&deps, cycle_id).await;
        assert_eq!(
            row.deleted_at.map(|at| at.with_timezone(&Utc)),
            Some(outcome.deleted_at)
        );
        assert_eq!(row.updated_at.with_timezone(&Utc), outcome.deleted_at);
        assert_eq!(row.updated_by_id, Some(actor.user_id));
        assert_eq!(
            bridge_deleted_at(&pool, bridge).await,
            Some(outcome.deleted_at)
        );
        assert_eq!(bridge_deleted_at(&pool, sibling_bridge).await, None);
        assert_eq!(
            favorite_deleted_at(&deps, favorite).await,
            Some(outcome.deleted_at)
        );
        assert_eq!(
            favorite_deleted_at(&deps, other_user_favorite).await,
            Some(outcome.deleted_at)
        );
        assert_eq!(favorite_deleted_at(&deps, other_type).await, None);
        assert!(!recent_visit_exists(&pool, visit).await);
        assert!(recent_visit_exists(&pool, other_name_visit).await);

        let sibling_row = fetch_cycle(&deps, sibling).await;
        assert_eq!(sibling_row.deleted_at, None);
        assert_eq!(sibling_row.updated_by_id, None);
    }

    #[tokio::test]
    async fn delete_denies_guest_and_member_and_admits_project_admin_and_creator() {
        let pool = match scratch_pool(2).await {
            Some(pool) => pool,
            None => return,
        };
        let deps = test_deps(pool.clone());

        // Project guest and project member who did not create the cycle are
        // both below the ADMIN role that delete requires.
        for role in [5i16, 15i16] {
            let world = seed_world(&pool).await;
            seed_workspace_member(&pool, world.workspace_id, world.user_id, 15).await;
            seed_project_member(
                &pool,
                world.workspace_id,
                world.project_id,
                world.user_id,
                role,
            )
            .await;
            let creator = creator_elsewhere(&pool).await;
            let cycle_id = seed_cycle(&pool, world.workspace_id, world.project_id, None).await;
            set_cycle_creator(&pool, cycle_id, creator).await;
            let error = open(
                &deps,
                &test_actor(world.user_id),
                delete_ref(&world),
                cycle_id,
            )
            .await
            .err()
            .expect("role denied");
            assert_eq!(error, OpError::Forbidden(ForbidReason::RoleTooLow));
        }

        // A workspace member creator with only the project GUEST role takes
        // the creator fast path even without an ADMIN role.
        let creator_world = seed_world(&pool).await;
        seed_workspace_member(&pool, creator_world.workspace_id, creator_world.user_id, 15).await;
        seed_project_member(
            &pool,
            creator_world.workspace_id,
            creator_world.project_id,
            creator_world.user_id,
            5,
        )
        .await;
        let creator_actor = test_actor(creator_world.user_id);
        let creator_cycle = seed_cycle(
            &pool,
            creator_world.workspace_id,
            creator_world.project_id,
            None,
        )
        .await;
        let grant = open(
            &deps,
            &creator_actor,
            delete_ref(&creator_world),
            creator_cycle,
        )
        .await
        .expect("creator admitted");
        assert_eq!(grant.authz().basis(), GrantBasis::Creator);
        let outcome = apply(&deps, grant).await.expect("creator apply");
        assert_eq!(outcome.cycle_id, creator_cycle);

        // A workspace admin holding only the project GUEST role takes the
        // workspace-admin exception.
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
        let admin_cycle = seed_cycle(
            &pool,
            admin_world.workspace_id,
            admin_world.project_id,
            None,
        )
        .await;
        set_cycle_creator(&pool, admin_cycle, creator_elsewhere(&pool).await).await;
        let grant = open(&deps, &admin_actor, delete_ref(&admin_world), admin_cycle)
            .await
            .expect("workspace admin admitted");
        assert_eq!(grant.authz().basis(), GrantBasis::WorkspaceAdmin);
        let outcome = apply(&deps, grant).await.expect("workspace admin apply");
        assert_eq!(outcome.cycle_id, admin_cycle);
    }

    #[tokio::test]
    async fn delete_denies_non_member_and_inactive_user_before_lookup() {
        let pool = match scratch_pool(2).await {
            Some(pool) => pool,
            None => return,
        };
        let world = seed_world(&pool).await;
        let deps = test_deps(pool.clone());
        let outsider = test_actor(world.user_id);
        let error = open(&deps, &outsider, delete_ref(&world), Uuid::new_v4())
            .await
            .err()
            .expect("outsider denied");
        assert_eq!(error, OpError::Forbidden(ForbidReason::NotMember));

        // An inactive creator/admin is refused before any cycle lookup.
        let inactive_world = seed_world(&pool).await;
        seed_workspace_member(
            &pool,
            inactive_world.workspace_id,
            inactive_world.user_id,
            15,
        )
        .await;
        seed_project_member(
            &pool,
            inactive_world.workspace_id,
            inactive_world.project_id,
            inactive_world.user_id,
            20,
        )
        .await;
        sqlx::query("UPDATE users SET is_active = false WHERE id = $1")
            .bind(inactive_world.user_id)
            .execute(&pool)
            .await
            .expect("deactivate user");
        let error = open(
            &deps,
            &test_actor(inactive_world.user_id),
            delete_ref(&inactive_world),
            Uuid::new_v4(),
        )
        .await
        .err()
        .expect("inactive denied");
        assert_eq!(error, OpError::Unauthenticated);
    }

    #[tokio::test]
    async fn delete_is_tenant_scoped_and_allows_archived_project() {
        let Some((pool, world, deps, actor)) = admin_pool_world().await else {
            return;
        };
        let creator = creator_elsewhere(&pool).await;
        let other_project = seed_second_project(&pool, world.workspace_id).await;
        let foreign_cycle = seed_cycle(&pool, world.workspace_id, other_project, None).await;
        set_cycle_creator(&pool, foreign_cycle, creator).await;
        let error = open(&deps, &actor, delete_ref(&world), foreign_cycle)
            .await
            .err()
            .expect("foreign project cycle hidden");
        assert_eq!(error, OpError::NotFound(Entity::Cycle));

        let missing = seed_cycle(&pool, world.workspace_id, world.project_id, None).await;
        set_cycle_creator(&pool, missing, creator).await;
        sqlx::query("UPDATE cycles SET deleted_at = now() WHERE id = $1")
            .bind(missing)
            .execute(&pool)
            .await
            .expect("soft delete missing cycle");
        let error = open(&deps, &actor, delete_ref(&world), missing)
            .await
            .err()
            .expect("deleted cycle hidden");
        assert_eq!(error, OpError::NotFound(Entity::Cycle));

        sqlx::query("UPDATE projects SET archived_at = now() WHERE id = $1")
            .bind(world.project_id)
            .execute(&pool)
            .await
            .expect("archive project");
        let cycle_id = seed_cycle(&pool, world.workspace_id, world.project_id, None).await;
        set_cycle_creator(&pool, cycle_id, creator).await;
        let grant = open(&deps, &actor, delete_ref(&world), cycle_id)
            .await
            .expect("archived project allowed");
        assert_eq!(grant.authz().basis(), GrantBasis::Role);
        let outcome = apply(&deps, grant).await.expect("apply");
        assert_eq!(outcome.cycle_id, cycle_id);
    }

    #[tokio::test]
    async fn delete_apply_relocks_and_misses_a_deleted_cycle() {
        let Some((pool, world, deps, actor)) = admin_pool_world().await else {
            return;
        };
        let creator = creator_elsewhere(&pool).await;
        let cycle_id = seed_cycle(&pool, world.workspace_id, world.project_id, None).await;
        set_cycle_creator(&pool, cycle_id, creator).await;
        let grant = open(&deps, &actor, delete_ref(&world), cycle_id)
            .await
            .expect("open");
        sqlx::query("UPDATE cycles SET deleted_at = now() WHERE id = $1")
            .bind(cycle_id)
            .execute(&pool)
            .await
            .expect("soft delete cycle");
        let error = apply(&deps, grant).await.expect_err("deleted cycle missed");
        assert_eq!(error, OpError::NotFound(Entity::Cycle));
        let row = fetch_cycle(&deps, cycle_id).await;
        assert_eq!(row.updated_by_id, None);
    }
}

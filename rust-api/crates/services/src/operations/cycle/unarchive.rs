//! The shared "unarchive a cycle" operation (`open` / `apply`).
//!
//! `open` authorizes through [`Action::CycleUnarchive`] and loads the live
//! cycle snapshot (archived or not: unarchiving a live cycle is a no-op
//! that still moves the `updated_at`/`updated_by` stamps). `apply` takes
//! the grant, locks the row in its own transaction and clears
//! `archived_at`.

use chrono::{DateTime, Utc};
use uuid::Uuid;

use crate::domain::ctx::WriteCtx;
use crate::domain::cycles::set_cycle_archive;
use crate::domain::WriteTxn;
use crate::operations::actor::Actor;
use crate::operations::authz::{authorize_project, Action, ProjectGrant, ProjectRef};
use crate::operations::deps::Deps;
use crate::operations::error::{Entity, OpError};
use crate::operations::now_micros;
use crate::read::cycle::{load_cycle_for_write, lock_cycle_for_write_on, CycleWriteRow};

/// Proof that the actor may unarchive this cycle, with the loaded
/// snapshot. Carries the authorizing actor; `apply` takes no second actor.
pub struct UnarchiveGrant {
    authz: ProjectGrant,
    snapshot: CycleWriteRow,
}

impl UnarchiveGrant {
    /// The live cycle snapshot `open` loaded.
    pub fn snapshot(&self) -> &CycleWriteRow {
        &self.snapshot
    }

    /// The shared project grant the authorization produced.
    pub fn authz(&self) -> &ProjectGrant {
        &self.authz
    }
}

/// What one unarchive applied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnarchiveOutcome {
    pub cycle_id: Uuid,
    pub updated_at: DateTime<Utc>,
}

/// Authorize `cycle.unarchive` for `project` without loading the cycle.
pub async fn authorize(
    deps: &Deps,
    actor: &Actor,
    project: ProjectRef<'_>,
) -> Result<ProjectGrant, OpError> {
    authorize_project(deps, actor, Action::CycleUnarchive, project, None).await
}

/// Authorize and load the live cycle snapshot in the grant's project.
pub async fn open(
    deps: &Deps,
    actor: &Actor,
    project: ProjectRef<'_>,
    cycle_id: Uuid,
) -> Result<UnarchiveGrant, OpError> {
    let authz = authorize(deps, actor, project).await?;
    open_with_authz(deps, authz, cycle_id).await
}

/// Load the live cycle snapshot under an already authorized grant.
pub async fn open_with_authz(
    deps: &Deps,
    authz: ProjectGrant,
    cycle_id: Uuid,
) -> Result<UnarchiveGrant, OpError> {
    let snapshot = load_cycle_for_write(
        deps.pool(),
        authz.workspace_id(),
        authz.project_id(),
        cycle_id,
    )
    .await
    .map_err(|_| OpError::Internal)?
    .ok_or(OpError::NotFound(Entity::Cycle))?;
    Ok(UnarchiveGrant { authz, snapshot })
}

/// Clear the granted cycle's `archived_at` in one transaction, moving
/// `updated_at` and `updated_by_id` with it.
pub async fn apply(deps: &Deps, grant: UnarchiveGrant) -> Result<UnarchiveOutcome, OpError> {
    let actor = grant.authz.actor().clone();
    let workspace_id = grant.authz.workspace_id();
    let project_id = grant.authz.project_id();
    let write_ctx = WriteCtx::from(&actor).with_scope(crate::domain::WriteScope {
        workspace_id: Some(workspace_id),
        project_id: Some(project_id),
    });
    let cycle_id = grant.snapshot.id;

    let mut txn = WriteTxn::begin(deps.orm())
        .await
        .map_err(|_| OpError::Internal)?;
    let result = unarchive_in_txn(
        &write_ctx,
        &mut txn,
        workspace_id,
        project_id,
        cycle_id,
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

async fn unarchive_in_txn(
    write_ctx: &WriteCtx,
    txn: &mut WriteTxn,
    workspace_id: Uuid,
    project_id: Uuid,
    cycle_id: Uuid,
    now: DateTime<Utc>,
) -> Result<UnarchiveOutcome, OpError> {
    let locked = lock_cycle_for_write_on(&txn.connection(), workspace_id, project_id, cycle_id)
        .await
        .map_err(|_| OpError::Internal)?
        .ok_or(OpError::NotFound(Entity::Cycle))?;
    set_cycle_archive(
        write_ctx,
        txn,
        locked.id,
        locked.workspace_id,
        locked.project_id,
        None,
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
    Ok(UnarchiveOutcome {
        cycle_id: locked.id,
        updated_at: now,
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

    fn archive_ref<'a>(world: &'a World) -> ProjectRef<'a> {
        ProjectRef::by_id(&world.workspace_slug, world.project_id)
    }

    async fn mark_archived(pool: &PgPool, cycle_id: Uuid) {
        sqlx::query("UPDATE cycles SET archived_at = now() WHERE id = $1")
            .bind(cycle_id)
            .execute(pool)
            .await
            .expect("mark cycle archived");
    }

    #[tokio::test]
    async fn unarchive_clears_archived_at_and_moves_stamps() {
        let Some((pool, world, deps, actor)) = member_pool_world().await else {
            return;
        };
        let past = Utc::now() - chrono::Duration::days(1);
        let cycle_id = seed_cycle(&pool, world.workspace_id, world.project_id, Some(past)).await;
        mark_archived(&pool, cycle_id).await;
        let favorite = seed_favorite(
            &pool,
            world.workspace_id,
            world.project_id,
            "cycle",
            cycle_id,
            world.user_id,
        )
        .await;
        let before = fetch_cycle(&deps, cycle_id).await;
        assert!(before.archived_at.is_some());

        let grant = open(&deps, &actor, archive_ref(&world), cycle_id)
            .await
            .expect("open");
        assert!(grant.snapshot().archived_at.is_some());
        let outcome = apply(&deps, grant).await.expect("apply");
        let stamped = outcome.updated_at;
        assert_eq!(outcome.cycle_id, cycle_id);
        assert_eq!(stamped.timestamp_subsec_nanos() % 1000, 0);

        let row = fetch_cycle(&deps, cycle_id).await;
        assert_eq!(row.archived_at, None);
        assert_eq!(row.updated_at.with_timezone(&Utc), stamped);
        assert_eq!(row.updated_by_id, Some(world.user_id));
        // Unarchive does not restore or touch favorites.
        assert_eq!(favorite_deleted_at(&deps, favorite).await, None);
    }

    #[tokio::test]
    async fn unarchive_live_cycle_is_a_no_op_that_still_stamps() {
        let Some((pool, world, deps, actor)) = member_pool_world().await else {
            return;
        };
        let past = Utc::now() - chrono::Duration::days(1);
        let cycle_id = seed_cycle(&pool, world.workspace_id, world.project_id, Some(past)).await;
        let before = fetch_cycle(&deps, cycle_id).await;
        let grant = open(&deps, &actor, archive_ref(&world), cycle_id)
            .await
            .expect("open");
        let outcome = apply(&deps, grant).await.expect("apply");
        let row = fetch_cycle(&deps, cycle_id).await;
        assert_eq!(row.archived_at, None);
        assert_eq!(row.updated_at.with_timezone(&Utc), outcome.updated_at);
        assert_eq!(row.updated_by_id, Some(world.user_id));
        assert_ne!(row.updated_at, before.updated_at);
    }

    #[tokio::test]
    async fn unarchive_denies_guest_and_admits_workspace_admin_guest() {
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
        let past = Utc::now() - chrono::Duration::days(1);
        let cycle_id = seed_cycle(&pool, world.workspace_id, world.project_id, Some(past)).await;
        mark_archived(&pool, cycle_id).await;
        let error = open(&deps, &actor, archive_ref(&world), cycle_id)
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
        let project_admin_cycle = seed_cycle(
            &pool,
            project_admin_world.workspace_id,
            project_admin_world.project_id,
            Some(past),
        )
        .await;
        mark_archived(&pool, project_admin_cycle).await;
        let grant = open(
            &deps,
            &project_admin_actor,
            archive_ref(&project_admin_world),
            project_admin_cycle,
        )
        .await
        .expect("project admin admitted");
        assert_eq!(grant.authz().basis(), GrantBasis::Role);
        let outcome = apply(&deps, grant).await.expect("apply");
        assert_eq!(outcome.cycle_id, project_admin_cycle);
        assert_eq!(
            fetch_cycle(&deps, project_admin_cycle).await.archived_at,
            None
        );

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
            Some(past),
        )
        .await;
        mark_archived(&pool, admin_cycle).await;
        let grant = open(&deps, &admin_actor, archive_ref(&admin_world), admin_cycle)
            .await
            .expect("workspace admin guest admitted");
        assert_eq!(grant.authz().basis(), GrantBasis::WorkspaceAdmin);
        let outcome = apply(&deps, grant).await.expect("apply");
        assert_eq!(outcome.cycle_id, admin_cycle);
        assert_eq!(fetch_cycle(&deps, admin_cycle).await.archived_at, None);
    }

    #[tokio::test]
    async fn unarchive_denies_non_member_before_lookup_and_misses_after_auth() {
        let pool = match scratch_pool(2).await {
            Some(pool) => pool,
            None => return,
        };
        let world = seed_world(&pool).await;
        let deps = test_deps(pool.clone());
        let outsider = test_actor(world.user_id);
        let error = open(&deps, &outsider, archive_ref(&world), Uuid::new_v4())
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
        let error = open(&deps, &admin, archive_ref(&member_world), Uuid::new_v4())
            .await
            .err()
            .expect("missing cycle");
        assert_eq!(error, OpError::NotFound(Entity::Cycle));
    }

    #[tokio::test]
    async fn unarchive_is_tenant_scoped_and_allows_archived_project() {
        let Some((pool, world, deps, actor)) = member_pool_world().await else {
            return;
        };
        let past = Utc::now() - chrono::Duration::days(1);
        let other_project = seed_second_project(&pool, world.workspace_id).await;
        let foreign_cycle = seed_cycle(&pool, world.workspace_id, other_project, Some(past)).await;
        mark_archived(&pool, foreign_cycle).await;
        let error = open(&deps, &actor, archive_ref(&world), foreign_cycle)
            .await
            .err()
            .expect("foreign project cycle hidden");
        assert_eq!(error, OpError::NotFound(Entity::Cycle));

        sqlx::query("UPDATE projects SET archived_at = now() WHERE id = $1")
            .bind(world.project_id)
            .execute(&pool)
            .await
            .expect("archive project");
        let cycle_id = seed_cycle(&pool, world.workspace_id, world.project_id, Some(past)).await;
        mark_archived(&pool, cycle_id).await;
        let grant = open(&deps, &actor, archive_ref(&world), cycle_id)
            .await
            .expect("archived project allowed");
        assert_eq!(grant.authz().basis(), GrantBasis::Role);
        let outcome = apply(&deps, grant).await.expect("apply");
        assert_eq!(outcome.cycle_id, cycle_id);
        assert_eq!(fetch_cycle(&deps, cycle_id).await.archived_at, None);
    }

    #[tokio::test]
    async fn unarchive_apply_relocks_and_misses_a_deleted_cycle() {
        let Some((pool, world, deps, actor)) = member_pool_world().await else {
            return;
        };
        let past = Utc::now() - chrono::Duration::days(1);
        let cycle_id = seed_cycle(&pool, world.workspace_id, world.project_id, Some(past)).await;
        mark_archived(&pool, cycle_id).await;
        let grant = open(&deps, &actor, archive_ref(&world), cycle_id)
            .await
            .expect("open");
        sqlx::query("UPDATE cycles SET deleted_at = now() WHERE id = $1")
            .bind(cycle_id)
            .execute(&pool)
            .await
            .expect("soft delete cycle");
        let error = apply(&deps, grant).await.expect_err("deleted cycle missed");
        assert_eq!(error, OpError::NotFound(Entity::Cycle));
        assert!(fetch_cycle(&deps, cycle_id).await.archived_at.is_some());
    }
}

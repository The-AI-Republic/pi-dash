//! The shared "archive a cycle" operation (`open` / `apply`).
//!
//! `open` authorizes the actor through [`Action::CycleArchive`] and loads
//! the live cycle snapshot. `apply` takes the grant (and no second actor),
//! locks the row in its own transaction, re-checks the archive guard on
//! the locked row and stamps `archived_at`/`updated_at`/`updated_by_id`,
//! soft-deleting the cycle's live favorites on the same transaction.

use chrono::{DateTime, Utc};
use uuid::Uuid;

use crate::domain::ctx::WriteCtx;
use crate::domain::cycles::set_cycle_archive;
use crate::domain::WriteTxn;
use crate::operations::actor::Actor;
use crate::operations::authz::{authorize_project, Action, ProjectGrant, ProjectRef};
use crate::operations::deps::Deps;
use crate::operations::error::{Entity, OpError, RuleViolation};
use crate::operations::now_micros;
use crate::read::cycle::{load_cycle_for_write, lock_cycle_for_write_on, CycleWriteRow};

/// The frontend's message for an unfinished cycle.
const NOT_COMPLETED_MESSAGE: &str = "Only completed cycles can be archived";

/// Proof that the actor may archive this cycle, with the loaded snapshot.
///
/// Carries the authorizing actor; `apply` takes no second actor.
pub struct ArchiveGrant {
    authz: ProjectGrant,
    snapshot: CycleWriteRow,
}

impl ArchiveGrant {
    /// The live cycle snapshot `open` loaded (for rendering only).
    pub fn snapshot(&self) -> &CycleWriteRow {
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
    pub cycle_id: Uuid,
    pub archived_at: DateTime<Utc>,
}

/// Authorize `cycle.archive` for `project` without loading the cycle.
///
/// Frontends that activate the actor timezone after the permission gate
/// call this first, then activate their timezone, then
/// [`open_with_authz`].
pub async fn authorize(
    deps: &Deps,
    actor: &Actor,
    project: ProjectRef<'_>,
) -> Result<ProjectGrant, OpError> {
    authorize_project(deps, actor, Action::CycleArchive, project, None).await
}

/// Authorize and load the live cycle snapshot in the grant's project.
pub async fn open(
    deps: &Deps,
    actor: &Actor,
    project: ProjectRef<'_>,
    cycle_id: Uuid,
) -> Result<ArchiveGrant, OpError> {
    let authz = authorize(deps, actor, project).await?;
    open_with_authz(deps, authz, cycle_id).await
}

/// Load the live cycle snapshot under an already authorized grant.
pub async fn open_with_authz(
    deps: &Deps,
    authz: ProjectGrant,
    cycle_id: Uuid,
) -> Result<ArchiveGrant, OpError> {
    let snapshot = load_cycle_for_write(
        deps.pool(),
        authz.workspace_id(),
        authz.project_id(),
        cycle_id,
    )
    .await
    .map_err(|_| OpError::Internal)?
    .ok_or(OpError::NotFound(Entity::Cycle))?;
    Ok(ArchiveGrant { authz, snapshot })
}

/// Archive the granted cycle in one transaction.
///
/// The row is locked again in the grant's workspace/project scope and the
/// guard runs against the locked row: a missing or moved row is
/// `NotFound(Cycle)`; a null `end_date` is `Internal` (the ported
/// `None >= now` 500, PB-1719); an end date at or after `now` is the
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
    let cycle_id = grant.snapshot.id;

    let mut txn = WriteTxn::begin(deps.orm())
        .await
        .map_err(|_| OpError::Internal)?;
    let result = archive_in_txn(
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

async fn archive_in_txn(
    write_ctx: &WriteCtx,
    txn: &mut WriteTxn,
    workspace_id: Uuid,
    project_id: Uuid,
    cycle_id: Uuid,
    now: DateTime<Utc>,
) -> Result<ArchiveOutcome, OpError> {
    let locked = lock_cycle_for_write_on(&txn.connection(), workspace_id, project_id, cycle_id)
        .await
        .map_err(|_| OpError::Internal)?
        .ok_or(OpError::NotFound(Entity::Cycle))?;
    let Some(end_date) = locked.end_date else {
        return Err(OpError::Internal);
    };
    if end_date >= now {
        return Err(OpError::Rule(RuleViolation::Custom(
            NOT_COMPLETED_MESSAGE.to_owned(),
        )));
    }
    set_cycle_archive(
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
            OpError::NotFound(Entity::Cycle)
        } else {
            OpError::Internal
        }
    })?;
    Ok(ArchiveOutcome {
        cycle_id: locked.id,
        archived_at: now,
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

    #[tokio::test]
    async fn archive_stamps_cycle_and_soft_deletes_favorites() {
        let Some((pool, world, deps, actor)) = member_pool_world().await else {
            return;
        };
        let past = Utc::now() - chrono::Duration::days(1);
        let cycle_id = seed_cycle(&pool, world.workspace_id, world.project_id, Some(past)).await;
        let other_cycle = seed_cycle(&pool, world.workspace_id, world.project_id, Some(past)).await;
        let favorite = seed_favorite(
            &pool,
            world.workspace_id,
            world.project_id,
            "cycle",
            cycle_id,
            world.user_id,
        )
        .await;
        let other_favorite = seed_favorite(
            &pool,
            world.workspace_id,
            world.project_id,
            "cycle",
            other_cycle,
            world.user_id,
        )
        .await;
        let other_type = seed_favorite(
            &pool,
            world.workspace_id,
            world.project_id,
            "module",
            cycle_id,
            world.user_id,
        )
        .await;

        let grant = open(&deps, &actor, archive_ref(&world), cycle_id)
            .await
            .expect("open");
        assert_eq!(grant.snapshot().id, cycle_id);
        assert_eq!(grant.snapshot().archived_at, None);
        let outcome = apply(&deps, grant).await.expect("apply");
        let stamped = outcome.archived_at;
        assert_eq!(outcome.cycle_id, cycle_id);
        assert_eq!(stamped.timestamp_subsec_nanos() % 1000, 0);

        let row = fetch_cycle(&deps, cycle_id).await;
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
    async fn archive_refuses_active_and_dateless_cycles_without_writing() {
        let Some((pool, world, deps, actor)) = member_pool_world().await else {
            return;
        };
        let future = Utc::now() + chrono::Duration::days(1);
        let active = seed_cycle(&pool, world.workspace_id, world.project_id, Some(future)).await;
        let active_before = fetch_cycle(&deps, active).await;
        let favorite = seed_favorite(
            &pool,
            world.workspace_id,
            world.project_id,
            "cycle",
            active,
            world.user_id,
        )
        .await;
        let grant = open(&deps, &actor, archive_ref(&world), active)
            .await
            .expect("open active");
        let error = apply(&deps, grant).await.expect_err("active refused");
        assert_eq!(
            error,
            OpError::Rule(RuleViolation::Custom(NOT_COMPLETED_MESSAGE.to_owned()))
        );
        let active_after = fetch_cycle(&deps, active).await;
        assert_eq!(active_after.archived_at, None);
        assert_eq!(active_after.updated_at, active_before.updated_at);
        assert_eq!(active_after.updated_by_id, active_before.updated_by_id);
        assert_eq!(favorite_deleted_at(&deps, favorite).await, None);

        let dateless = seed_cycle(&pool, world.workspace_id, world.project_id, None).await;
        let dateless_before = fetch_cycle(&deps, dateless).await;
        let grant = open(&deps, &actor, archive_ref(&world), dateless)
            .await
            .expect("open dateless");
        let error = apply(&deps, grant).await.expect_err("dateless refused");
        assert_eq!(error, OpError::Internal);
        let dateless_after = fetch_cycle(&deps, dateless).await;
        assert_eq!(dateless_after.archived_at, None);
        assert_eq!(dateless_after.updated_at, dateless_before.updated_at);
        assert_eq!(dateless_after.updated_by_id, dateless_before.updated_by_id);
    }

    #[tokio::test]
    async fn archive_denies_guest_and_admits_workspace_admin_guest() {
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

        // A workspace admin holding only the project GUEST role passes the
        // web-reference workspace-admin exception.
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
        let grant = open(&deps, &admin_actor, archive_ref(&admin_world), admin_cycle)
            .await
            .expect("workspace admin guest admitted");
        assert_eq!(grant.authz().basis(), GrantBasis::WorkspaceAdmin);
        let outcome = apply(&deps, grant).await.expect("apply");
        assert_eq!(outcome.cycle_id, admin_cycle);
    }

    #[tokio::test]
    async fn archive_denies_non_member_before_lookup_and_missing_cycle_after_auth() {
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
    async fn archive_is_tenant_scoped_and_allows_archived_project() {
        let Some((pool, world, deps, actor)) = member_pool_world().await else {
            return;
        };
        let past = Utc::now() - chrono::Duration::days(1);
        let other_project = seed_second_project(&pool, world.workspace_id).await;
        let foreign_cycle = seed_cycle(&pool, world.workspace_id, other_project, Some(past)).await;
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
        let grant = open(&deps, &actor, archive_ref(&world), cycle_id)
            .await
            .expect("archived project allowed");
        assert_eq!(grant.authz().basis(), GrantBasis::Role);
        let outcome = apply(&deps, grant).await.expect("apply");
        assert_eq!(outcome.cycle_id, cycle_id);
    }

    #[tokio::test]
    async fn archive_apply_relocks_and_misses_a_deleted_cycle() {
        let Some((pool, world, deps, actor)) = member_pool_world().await else {
            return;
        };
        let past = Utc::now() - chrono::Duration::days(1);
        let cycle_id = seed_cycle(&pool, world.workspace_id, world.project_id, Some(past)).await;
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
        let row = fetch_cycle(&deps, cycle_id).await;
        assert_eq!(row.archived_at, None);
    }
}

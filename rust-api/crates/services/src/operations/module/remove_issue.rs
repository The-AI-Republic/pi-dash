//! The shared "remove an issue from a module" operation (`open` / `apply`).
//!
//! `authorize` / `open_with_authz` authorize the actor through
//! [`Action::ModuleRemoveIssue`] and load the live bridge row plus its live
//! module name (or report the bridge missing). `apply` takes the grant (and
//! no second actor), locks the row in its own transaction and soft-deletes
//! it. Removing a bridge that is already missing is a no-op outcome; each
//! frontend decides whether that is a 404 or a 500.

use chrono::{DateTime, Utc};
use uuid::Uuid;

use crate::domain::ctx::WriteCtx;
use crate::domain::modules::soft_delete_module_issue;
use crate::domain::WriteTxn;
use crate::operations::actor::Actor;
use crate::operations::authz::{authorize_project, Action, ProjectGrant, ProjectRef};
use crate::operations::deps::Deps;
use crate::operations::error::{Entity, OpError};
use crate::operations::now_micros;
use crate::read::module_issue::{
    load_module_issue_for_write, load_module_name_for_write, lock_module_issue_for_write_on,
    ModuleIssueWriteRow,
};

/// The live bridge row and its live module name loaded under a grant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleIssueSnapshot {
    pub row: ModuleIssueWriteRow,
    pub module_name: String,
}

/// Proof that the actor may remove module-issue bridges on this project,
/// with the live bridge snapshot when one was found.
pub struct RemoveGrant {
    authz: ProjectGrant,
    snapshot: Option<ModuleIssueSnapshot>,
}

impl RemoveGrant {
    /// The live bridge snapshot `open` loaded, when one exists.
    pub fn snapshot(&self) -> Option<&ModuleIssueSnapshot> {
        self.snapshot.as_ref()
    }

    /// The shared project grant the authorization produced.
    pub fn authz(&self) -> &ProjectGrant {
        &self.authz
    }
}

/// The bridge one removal soft-deleted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemovedModuleIssue {
    pub bridge_id: Uuid,
    pub module_id: Uuid,
    pub issue_id: Uuid,
    pub module_name: String,
    pub deleted_at: DateTime<Utc>,
}

/// What one removal applied (a missing bridge removes nothing).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoveOutcome {
    pub removed: Option<RemovedModuleIssue>,
}

/// Authorize `module.remove_issue` for `project` without loading the bridge.
pub async fn authorize(
    deps: &Deps,
    actor: &Actor,
    project: ProjectRef<'_>,
) -> Result<ProjectGrant, OpError> {
    authorize_project(deps, actor, Action::ModuleRemoveIssue, project, None).await
}

/// Authorize and load the live bridge snapshot in the grant's project.
pub async fn open(
    deps: &Deps,
    actor: &Actor,
    project: ProjectRef<'_>,
    module_id: Uuid,
    issue_id: Uuid,
) -> Result<RemoveGrant, OpError> {
    let authz = authorize(deps, actor, project).await?;
    open_with_authz(deps, authz, module_id, issue_id).await
}

/// Load the live bridge snapshot under an already authorized grant.
///
/// A build with no live bridge carries no snapshot; a live bridge whose
/// module row is missing is `NotFound(Module)`.
pub async fn open_with_authz(
    deps: &Deps,
    authz: ProjectGrant,
    module_id: Uuid,
    issue_id: Uuid,
) -> Result<RemoveGrant, OpError> {
    let row = load_module_issue_for_write(
        deps.pool(),
        authz.workspace_id(),
        authz.project_id(),
        module_id,
        issue_id,
    )
    .await
    .map_err(|_| OpError::Internal)?;
    let snapshot = match row {
        None => None,
        Some(row) => {
            let module_name = load_module_name_for_write(
                deps.pool(),
                authz.workspace_id(),
                authz.project_id(),
                module_id,
            )
            .await
            .map_err(|_| OpError::Internal)?
            .ok_or(OpError::NotFound(Entity::Module))?;
            Some(ModuleIssueSnapshot { row, module_name })
        }
    };
    Ok(RemoveGrant { authz, snapshot })
}

/// Soft-delete the granted bridge in one transaction.
///
/// A grant with no snapshot removes nothing. A row that disappeared before
/// the lock is likewise reported as nothing removed.
pub async fn apply(deps: &Deps, grant: RemoveGrant) -> Result<RemoveOutcome, OpError> {
    let Some(snapshot) = grant.snapshot else {
        return Ok(RemoveOutcome { removed: None });
    };
    let actor = grant.authz.actor().clone();
    let workspace_id = grant.authz.workspace_id();
    let project_id = grant.authz.project_id();
    let write_ctx = WriteCtx::from(&actor).with_scope(crate::domain::WriteScope {
        workspace_id: Some(workspace_id),
        project_id: Some(project_id),
    });

    let mut txn = WriteTxn::begin(deps.orm())
        .await
        .map_err(|_| OpError::Internal)?;
    let result = remove_in_txn(
        &write_ctx,
        &mut txn,
        workspace_id,
        project_id,
        &snapshot,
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

async fn remove_in_txn(
    write_ctx: &WriteCtx,
    txn: &mut WriteTxn,
    workspace_id: Uuid,
    project_id: Uuid,
    snapshot: &ModuleIssueSnapshot,
    now: DateTime<Utc>,
) -> Result<RemoveOutcome, OpError> {
    let locked = lock_module_issue_for_write_on(
        &txn.connection(),
        workspace_id,
        project_id,
        snapshot.row.id,
    )
    .await
    .map_err(|_| OpError::Internal)?;
    let Some(locked) = locked else {
        return Ok(RemoveOutcome { removed: None });
    };
    match soft_delete_module_issue(
        write_ctx,
        txn,
        locked.id,
        locked.workspace_id,
        locked.project_id,
        now,
        now,
    )
    .await
    {
        Ok(()) => Ok(RemoveOutcome {
            removed: Some(RemovedModuleIssue {
                bridge_id: locked.id,
                module_id: locked.module_id,
                issue_id: locked.issue_id,
                module_name: snapshot.module_name.clone(),
                deleted_at: now,
            }),
        }),
        Err(error) if error.is_not_found() => Ok(RemoveOutcome { removed: None }),
        Err(_) => Err(OpError::Internal),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::operations::authz::GrantBasis;
    use crate::operations::cycle::test_support::{
        scratch_pool, seed_project_member, seed_second_project, seed_workspace_member, test_actor,
        test_deps,
    };
    use crate::operations::error::ForbidReason;
    use crate::operations::module::test_support::{
        fetch_module_issue, seed_module, seed_module_issue,
    };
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

    fn project_ref<'a>(world: &'a World) -> ProjectRef<'a> {
        ProjectRef::by_id(&world.workspace_slug, world.project_id)
    }

    #[tokio::test]
    async fn remove_soft_deletes_the_live_bridge_and_leaves_siblings() {
        let Some((pool, world, deps, actor)) = member_pool_world().await else {
            return;
        };
        let module_id = seed_module(&pool, world.workspace_id, world.project_id, "planned").await;
        let other_module =
            seed_module(&pool, world.workspace_id, world.project_id, "planned").await;
        let bridge = seed_module_issue(
            &pool,
            world.workspace_id,
            world.project_id,
            module_id,
            world.issue_id,
        )
        .await;
        let sibling = seed_module_issue(
            &pool,
            world.workspace_id,
            world.project_id,
            other_module,
            world.issue_id,
        )
        .await;
        let before = fetch_module_issue(&deps, bridge).await;
        assert_eq!(before.deleted_at, None);

        let grant = open(
            &deps,
            &actor,
            project_ref(&world),
            module_id,
            world.issue_id,
        )
        .await
        .expect("open");
        let snapshot = grant.snapshot().cloned().expect("snapshot");
        assert_eq!(snapshot.row.id, bridge);
        assert!(!snapshot.module_name.is_empty());
        let outcome = apply(&deps, grant).await.expect("apply");
        let removed = outcome.removed.expect("removed bridge");
        assert_eq!(removed.bridge_id, bridge);
        assert_eq!(removed.module_id, module_id);
        assert_eq!(removed.issue_id, world.issue_id);
        assert_eq!(removed.module_name, snapshot.module_name);
        assert_eq!(removed.deleted_at.timestamp_subsec_nanos() % 1000, 0);

        let after = fetch_module_issue(&deps, bridge).await;
        assert_eq!(
            after.deleted_at.map(|at| at.with_timezone(&Utc)),
            Some(removed.deleted_at)
        );
        assert_eq!(after.updated_at.with_timezone(&Utc), removed.deleted_at);
        assert_eq!(after.updated_by_id, Some(world.user_id));
        let sibling_after = fetch_module_issue(&deps, sibling).await;
        assert_eq!(sibling_after.deleted_at, None);
    }

    #[tokio::test]
    async fn remove_missing_bridge_is_a_no_op_outcome() {
        let Some((pool, world, deps, actor)) = member_pool_world().await else {
            return;
        };
        let module_id = seed_module(&pool, world.workspace_id, world.project_id, "planned").await;
        let grant = open(
            &deps,
            &actor,
            project_ref(&world),
            module_id,
            world.issue_id,
        )
        .await
        .expect("open");
        assert!(grant.snapshot().is_none());
        let outcome = apply(&deps, grant).await.expect("apply");
        assert!(outcome.removed.is_none());
    }

    #[tokio::test]
    async fn remove_denies_guest_and_admits_workspace_admin_guest() {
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
        let module_id = seed_module(&pool, world.workspace_id, world.project_id, "planned").await;
        let error = open(
            &deps,
            &actor,
            project_ref(&world),
            module_id,
            world.issue_id,
        )
        .await
        .err()
        .expect("guest denied");
        assert_eq!(error, OpError::Forbidden(ForbidReason::RoleTooLow));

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
            "planned",
        )
        .await;
        let bridge = seed_module_issue(
            &pool,
            admin_world.workspace_id,
            admin_world.project_id,
            admin_module,
            admin_world.issue_id,
        )
        .await;
        let grant = open(
            &deps,
            &admin_actor,
            project_ref(&admin_world),
            admin_module,
            admin_world.issue_id,
        )
        .await
        .expect("workspace admin guest admitted");
        assert_eq!(grant.authz().basis(), GrantBasis::WorkspaceAdmin);
        let outcome = apply(&deps, grant).await.expect("apply");
        assert_eq!(outcome.removed.expect("removed").bridge_id, bridge);
    }

    #[tokio::test]
    async fn remove_denies_non_member_and_inactive_user() {
        let pool = match scratch_pool(2).await {
            Some(pool) => pool,
            None => return,
        };
        let world = seed_world(&pool).await;
        let deps = test_deps(pool.clone());
        let outsider = test_actor(world.user_id);
        let error = open(
            &deps,
            &outsider,
            project_ref(&world),
            Uuid::new_v4(),
            world.issue_id,
        )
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
        sqlx::query("UPDATE users SET is_active = false WHERE id = $1")
            .bind(member_world.user_id)
            .execute(&pool)
            .await
            .expect("deactivate user");
        let inactive = test_actor(member_world.user_id);
        let error = open(
            &deps,
            &inactive,
            project_ref(&member_world),
            Uuid::new_v4(),
            member_world.issue_id,
        )
        .await
        .err()
        .expect("inactive denied");
        assert_eq!(error, OpError::Unauthenticated);
    }

    #[tokio::test]
    async fn remove_is_tenant_scoped_and_allows_archived_project() {
        let Some((pool, world, deps, actor)) = member_pool_world().await else {
            return;
        };
        let other_project = seed_second_project(&pool, world.workspace_id).await;
        let other_module = seed_module(&pool, world.workspace_id, other_project, "planned").await;
        let foreign_bridge = seed_module_issue(
            &pool,
            world.workspace_id,
            other_project,
            other_module,
            world.issue_id,
        )
        .await;
        let grant = open(
            &deps,
            &actor,
            project_ref(&world),
            other_module,
            world.issue_id,
        )
        .await
        .expect("open foreign module");
        assert!(grant.snapshot().is_none());
        let outcome = apply(&deps, grant).await.expect("apply");
        assert!(outcome.removed.is_none());
        let foreign_after = fetch_module_issue(&deps, foreign_bridge).await;
        assert_eq!(foreign_after.deleted_at, None);

        sqlx::query("UPDATE projects SET archived_at = now() WHERE id = $1")
            .bind(world.project_id)
            .execute(&pool)
            .await
            .expect("archive project");
        let module_id = seed_module(&pool, world.workspace_id, world.project_id, "planned").await;
        let bridge = seed_module_issue(
            &pool,
            world.workspace_id,
            world.project_id,
            module_id,
            world.issue_id,
        )
        .await;
        let grant = open(
            &deps,
            &actor,
            project_ref(&world),
            module_id,
            world.issue_id,
        )
        .await
        .expect("archived project allowed");
        assert_eq!(grant.authz().basis(), GrantBasis::Role);
        let outcome = apply(&deps, grant).await.expect("apply");
        assert_eq!(outcome.removed.expect("removed").bridge_id, bridge);
    }

    #[tokio::test]
    async fn remove_apply_relocks_and_misses_a_deleted_bridge() {
        let Some((pool, world, deps, actor)) = member_pool_world().await else {
            return;
        };
        let module_id = seed_module(&pool, world.workspace_id, world.project_id, "planned").await;
        let bridge = seed_module_issue(
            &pool,
            world.workspace_id,
            world.project_id,
            module_id,
            world.issue_id,
        )
        .await;
        let grant = open(
            &deps,
            &actor,
            project_ref(&world),
            module_id,
            world.issue_id,
        )
        .await
        .expect("open");
        assert!(grant.snapshot().is_some());
        sqlx::query("UPDATE module_issues SET deleted_at = now() WHERE id = $1")
            .bind(bridge)
            .execute(&pool)
            .await
            .expect("soft delete bridge");
        let outcome = apply(&deps, grant).await.expect("apply");
        assert!(outcome.removed.is_none());
        let row = fetch_module_issue(&deps, bridge).await;
        assert!(row.deleted_at.is_some());
        assert_eq!(row.updated_by_id, None);
    }
}

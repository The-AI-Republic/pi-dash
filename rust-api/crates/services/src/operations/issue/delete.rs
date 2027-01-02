//! The shared "delete an issue" operation (`open` / `apply`).
//!
//! `open` authorizes the actor with [`Action::IssueDelete`], checks the
//! archived project and loads the live issue snapshot a caller renders
//! before choosing its activity payload. `apply` takes its actor from the
//! grant, locks the issue row in its own transaction, refuses a git-synced
//! issue, writes the soft delete through the domain writer and runs the
//! post-commit chain.
//!
//! The frontend differences that remain are named options: the app path
//! stamps only `updated_at` (the domain stamps `deleted_at`), runs the
//! completion-vs-visit-delete split and stores an empty map as the
//! activity pre-image; the v1 path stamps both timestamps, runs completion
//! without the visit delete and stores its rendered pre-image.

use chrono::{DateTime, Timelike, Utc};
use serde_json::{Map, Value};
use uuid::Uuid;

use crate::domain::ctx::{WriteActor, WriteCtx, WriteScope};
use crate::domain::issues::{soft_delete, FireSpec, IssueFieldSet, SoftDeleteIssue};
use crate::domain::WriteTxn;
use crate::operations::actor::Actor;
use crate::operations::authz::{authorize_project, Action, ProjectGrant};
use crate::operations::deps::Deps;
use crate::operations::error::{ConflictKind, Entity, OpError};
use crate::operations::issue::update::IssueRef;
use crate::read::{
    issue_git_synced, live_project_exists_on, load_issue, lock_issue_on, IssueScope, LoadedIssue,
};

/// What an issue delete stores as its activity pre-image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeleteActivity {
    /// The app path stores an empty JSON object.
    EmptyMap,
    /// The v1 path stores its rendered current-instance JSON text.
    Rendered(String),
}

impl DeleteActivity {
    fn value(&self) -> Value {
        match self {
            Self::EmptyMap => Value::Object(Map::new()),
            Self::Rendered(text) => Value::String(text.clone()),
        }
    }
}

/// Options for one delete request beyond the authorized grant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeleteOptions {
    pub completion: bool,
    pub visit_delete: bool,
    pub activity: DeleteActivity,
    pub notification: Option<bool>,
    pub require_origin: bool,
    pub subscriber: Option<bool>,
    pub origin: Option<String>,
    /// True when the caller stamps `deleted_at` itself before the domain
    /// write (v1); false lets the domain stamp it after `updated_at` (app).
    pub caller_stamps_deleted_at: bool,
}

impl DeleteOptions {
    /// The web destroy pipeline: app activity shape, visit delete, no
    /// completion pair, empty activity pre-image and request origin.
    pub fn web(origin: Option<String>) -> Self {
        Self {
            completion: false,
            visit_delete: true,
            activity: DeleteActivity::EmptyMap,
            notification: Some(true),
            require_origin: true,
            subscriber: Some(false),
            origin,
            caller_stamps_deleted_at: false,
        }
    }

    /// The v1 delete pipeline: completion pair, no visit delete, rendered
    /// current-instance pre-image and no origin key.
    pub fn v1(current_instance: impl Into<String>) -> Self {
        Self {
            completion: true,
            visit_delete: false,
            activity: DeleteActivity::Rendered(current_instance.into()),
            notification: None,
            require_origin: false,
            subscriber: None,
            origin: None,
            caller_stamps_deleted_at: true,
        }
    }
}

/// Proof that the actor may delete this issue, with the snapshot loaded to
/// render its pre-image. Carries the authorizing actor; `apply` takes no
/// second actor.
pub struct DeleteGrant {
    authz: ProjectGrant,
    snapshot: LoadedIssue,
    scope: IssueScope,
}

impl DeleteGrant {
    /// The live issue snapshot `open` loaded, for rendering only.
    pub fn issue(&self) -> &LoadedIssue {
        &self.snapshot
    }

    /// The project grant the delete authorization produced.
    pub fn authz(&self) -> &ProjectGrant {
        &self.authz
    }
}

/// Authorize an issue delete and load the live snapshot.
///
/// Order: authorization (active user, project/creator/workspace-admin
/// rule, archived-project refusal), then the live-scope lookup. A missing
/// row is `NotFound(Issue)`.
pub async fn open(
    deps: &Deps,
    actor: &Actor,
    target: IssueRef<'_>,
) -> Result<DeleteGrant, OpError> {
    let authz = authorize_project(
        deps,
        actor,
        Action::IssueDelete,
        target.project(),
        Some(target.issue_id()),
    )
    .await?;
    let snapshot = load_issue(
        deps.pool(),
        authz.workspace_slug(),
        authz.project_id(),
        target.issue_id(),
        target.scope(),
        false,
        None,
    )
    .await
    .map_err(|_| OpError::Internal)?
    .ok_or(OpError::NotFound(Entity::Issue))?;
    Ok(DeleteGrant {
        authz,
        snapshot,
        scope: target.scope(),
    })
}

/// Apply one delete: refuse a git-synced issue, lock the live row in its
/// own transaction, write the soft delete on the transaction's connection
/// and run the post-commit chain.
pub async fn apply(deps: &Deps, grant: DeleteGrant, options: DeleteOptions) -> Result<(), OpError> {
    let actor = grant.authz.actor().clone();
    let actor_id = actor.user_id;
    let workspace_slug = grant.authz.workspace_slug().to_owned();
    let workspace_id = grant.authz.workspace_id();
    let project_id = grant.authz.project_id();
    let issue_id = grant.snapshot.model.id;
    let synced = issue_git_synced(deps.pool(), issue_id)
        .await
        .map_err(|_| OpError::Internal)?;
    if synced {
        return Err(OpError::Conflict(ConflictKind::GitSynced));
    }
    let write_ctx = WriteCtx::new(WriteActor {
        user_id: actor_id,
        timezone: actor.timezone.clone(),
    })
    .with_scope(WriteScope {
        workspace_id: Some(workspace_id),
        project_id: Some(project_id),
    });
    let transition = deps.transition().clone();
    let enqueue = deps.enqueue().clone();
    let pool = deps.pool().clone();

    let mut txn = WriteTxn::begin(deps.orm())
        .await
        .map_err(|_| OpError::Internal)?;
    txn.hooks_mut().register(transition);
    txn.hooks_mut().register(enqueue);

    let result = apply_in_txn(
        &grant,
        &options,
        &write_ctx,
        &workspace_slug,
        issue_id,
        grant.scope,
        &pool,
        &mut txn,
    )
    .await;
    match result {
        Ok(outcome) => {
            txn.commit().await.map_err(|_| OpError::Internal)?;
            if outcome.chain.stopped().is_some() {
                return Err(OpError::Internal);
            }
            Ok(())
        }
        Err(error) => {
            let _ = txn.rollback().await;
            Err(error)
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn apply_in_txn(
    grant: &DeleteGrant,
    options: &DeleteOptions,
    write_ctx: &WriteCtx,
    workspace_slug: &str,
    issue_id: Uuid,
    scope: IssueScope,
    pool: &sqlx::PgPool,
    txn: &mut WriteTxn,
) -> Result<crate::domain::issues::SaveOutcome, OpError> {
    let locked = lock_issue_on(
        &txn.connection(),
        workspace_slug,
        grant.authz.project_id(),
        issue_id,
        scope,
        false,
        None,
    )
    .await
    .map_err(|_| OpError::Internal)?
    .ok_or(OpError::NotFound(Entity::Issue))?;
    grant
        .authz
        .check_creator_unchanged(locked.model.created_by_id)?;

    // The NULL-state leg resolves the issue's project before the save; a
    // soft-deleted project is the required-object 404.
    if locked.model.state_id.is_none()
        && !live_project_exists_on(&txn.connection(), workspace_slug, grant.authz.project_id())
            .await
            .map_err(|_| OpError::Internal)?
    {
        return Err(OpError::NotFound(Entity::Issue));
    }

    let mut fields = IssueFieldSet::from(&locked.model);
    if options.caller_stamps_deleted_at {
        fields.deleted_at = Some(now_micros());
        fields.updated_at = now_micros();
    } else {
        fields.updated_at = now_micros();
    }
    let fire_now = if options.caller_stamps_deleted_at {
        Utc::now()
    } else {
        now_micros()
    };
    let fire = FireSpec {
        dispatch_immediate: true,
        pod_once: false,
        created_by: Some(grant.authz.actor_id()),
        moved_by_run: None,
        now: fire_now,
    };
    soft_delete(
        write_ctx,
        txn,
        pool,
        SoftDeleteIssue {
            fields,
            prev_state: locked.model.state_id,
            fire,
            origin: options.origin.clone(),
            slug: workspace_slug.to_owned(),
            completion: options.completion,
            visit_delete: options.visit_delete,
            activity_current: options.activity.value(),
            activity_notification: options.notification,
            activity_require_origin: options.require_origin,
            activity_subscriber: options.subscriber,
            skip_activity: false,
        },
    )
    .await
    .map_err(|_| OpError::Internal)
}

fn now_micros() -> DateTime<Utc> {
    let now = Utc::now();
    now.with_nanosecond(now.nanosecond() / 1000 * 1000)
        .unwrap_or(now)
}

#[cfg(test)]
mod tests {
    use std::future::Future;
    use std::pin::Pin;
    use std::str::FromStr;
    use std::sync::Arc;

    use pidash_db::config::Settings;
    use serde_json::{Map, Value};
    use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
    use sqlx::PgPool;

    use super::*;
    use crate::domain::activity::TaskEnqueueHook;
    use crate::domain::issues_move::{MoveCreationOutboxes, MoveDrainError, MovePostCommitHook};
    use crate::domain::transition::IssueTransitionHook;
    use crate::operations::actor::{Credential, Surface};
    use crate::operations::deps::EffectPolicy;
    use crate::operations::error::ForbidReason;
    use crate::orchestration::entries::{FireOutcome, FireRequest};
    use crate::read::test_support::{seed_world, World};

    struct StubTransition;

    impl IssueTransitionHook for StubTransition {
        fn enqueue_completion_comment(
            &self,
            _issue_id: Uuid,
            _prev_state_id: Option<Uuid>,
            _current_state_id: Option<Uuid>,
        ) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
            Box::pin(async {})
        }

        fn fire(
            &self,
            _actor_id: Uuid,
            _request: FireRequest,
        ) -> Pin<Box<dyn Future<Output = Result<FireOutcome, ()>> + Send + '_>> {
            Box::pin(async { Ok(FireOutcome::NoTransition) })
        }
    }

    struct StubEnqueue;

    impl TaskEnqueueHook for StubEnqueue {
        fn enqueue_task(
            &self,
            _task: &str,
            _args: Vec<Value>,
            _kwargs: Map<String, Value>,
        ) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
            Box::pin(async {})
        }
    }

    struct StubMove;

    impl MovePostCommitHook for StubMove {
        fn drain_creation(
            &self,
            _outboxes: MoveCreationOutboxes,
            _terminal_created_by: Option<Uuid>,
        ) -> Pin<Box<dyn Future<Output = Result<(), MoveDrainError>> + Send + '_>> {
            Box::pin(async { Ok(()) })
        }

        fn drain_pod(
            &self,
            _pod_id: Uuid,
        ) -> Pin<Box<dyn Future<Output = Result<(), MoveDrainError>> + Send + '_>> {
            Box::pin(async { Ok(()) })
        }

        fn send_cancel(
            &self,
            _runner_id: Uuid,
            _run_id: Uuid,
        ) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
            Box::pin(async {})
        }
    }

    async fn scratch_pool(max_connections: u32) -> Option<PgPool> {
        let url = match std::env::var("DATABASE_URL") {
            Ok(url) => url,
            Err(_) => {
                eprintln!("skipping live-db test: DATABASE_URL is not set");
                return None;
            }
        };
        let options = PgConnectOptions::from_str(&url).expect("parse scratch DATABASE_URL");
        Some(
            PgPoolOptions::new()
                .max_connections(max_connections)
                .connect_with(options)
                .await
                .expect("connect to scratch DATABASE_URL"),
        )
    }

    fn test_deps(pool: PgPool) -> Deps {
        let orm = pidash_db::pool::sea_orm_connection(&pool);
        let transition: Arc<dyn IssueTransitionHook> = Arc::new(StubTransition);
        let enqueue: Arc<dyn TaskEnqueueHook> = Arc::new(StubEnqueue);
        let move_hook: Arc<dyn MovePostCommitHook> = Arc::new(StubMove);
        Deps::new(
            pool,
            orm,
            transition,
            enqueue,
            move_hook,
            EffectPolicy::Inline,
            Arc::new(Settings::test_defaults()),
        )
    }

    fn test_actor(user_id: Uuid) -> Actor {
        Actor {
            user_id,
            timezone: Some("UTC".to_owned()),
            credential: Credential::Session,
            surface: Surface::V1,
            run: None,
        }
    }

    fn issue_ref<'a>(world: &'a World) -> IssueRef<'a> {
        IssueRef::by_id(
            &world.workspace_slug,
            world.project_id,
            world.issue_id,
            IssueScope::Live,
        )
    }

    async fn seed_project_member(pool: &PgPool, world: &World, member_id: Uuid, role: i16) {
        sqlx::query(
            "INSERT INTO project_members (id, created_at, updated_at, role, project_id, \
             workspace_id, view_props, default_props, sort_order, preferences, is_active, \
             member_id) VALUES ($1, now(), now(), $2, $3, $4, '{}', '{}', 65535, '{}', true, $5)",
        )
        .bind(Uuid::new_v4())
        .bind(role)
        .bind(world.project_id)
        .bind(world.workspace_id)
        .bind(member_id)
        .execute(pool)
        .await
        .expect("seed project member");
    }

    async fn seed_workspace_member(pool: &PgPool, workspace_id: Uuid, member_id: Uuid, role: i16) {
        sqlx::query(
            "INSERT INTO workspace_members (id, workspace_id, member_id, role, is_active, \
             view_props, default_props, issue_props, explored_features, \
             getting_started_checklist, tips, created_at, updated_at) VALUES ($1, $2, $3, $4, \
             true, '{}', '{}', '{}', '{}', '{}', '{}', now(), now())",
        )
        .bind(Uuid::new_v4())
        .bind(workspace_id)
        .bind(member_id)
        .bind(role)
        .execute(pool)
        .await
        .expect("seed workspace member");
    }

    async fn issue_deleted_at(pool: &PgPool, issue_id: Uuid) -> Option<DateTime<Utc>> {
        sqlx::query_scalar("SELECT deleted_at FROM issues WHERE id = $1")
            .bind(issue_id)
            .fetch_one(pool)
            .await
            .expect("read deleted_at")
    }

    async fn seed_git_sync(pool: &PgPool, world: &World) {
        let account_id = Uuid::new_v4();
        let repo_id = Uuid::new_v4();
        let binding_id = Uuid::new_v4();
        let sync_id = Uuid::new_v4();
        let suffix = world.workspace_id.simple().to_string();
        let full_name = format!("contract-owner/repo-{}", &suffix[..12]);
        sqlx::query(
            "INSERT INTO git_provider_accounts (id, provider, host_url, auth_type, \
             external_account_id, external_account_login, display_name, capabilities, \
             credential_config, status, verified_at, last_check_error, metadata, \
             workspace_id, created_at, updated_at) \
             VALUES ($1,'github','https://github.com','pat',$2,$3,$4,'{}','{}',\
             'connected',now(),'', '{}',$5,now(),now())",
        )
        .bind(account_id)
        .bind(format!(
            "contract:{}",
            &account_id.simple().to_string()[..8]
        ))
        .bind("contract-octocat")
        .bind("contract-octocat")
        .bind(world.workspace_id)
        .execute(pool)
        .await
        .expect("seed git provider account");
        sqlx::query(
            "INSERT INTO git_repositories (id, provider, host_url, external_id, namespace, \
             name, full_name, web_url, clone_url_http, clone_url_ssh, default_branch, \
             is_private, metadata, created_at, updated_at) \
             VALUES ($1,'github','https://github.com',$2,'contract-owner','repo',\
             $3,$4,$4 || '.git','git@github.com:' || $3 || '.git','main',false,'{}',now(),now())",
        )
        .bind(repo_id)
        .bind(format!("contract:{}", &repo_id.simple().to_string()[..8]))
        .bind(&full_name)
        .bind(format!("https://github.com/{full_name}"))
        .execute(pool)
        .await
        .expect("seed git repository");
        sqlx::query(
            "INSERT INTO git_repository_bindings (id, project_id, workspace_id, repository_id, \
             provider_account_id, actor_id, created_by_id, updated_by_id, is_sync_enabled, \
             clone_auth_mode, last_sync_error, metadata, created_at, updated_at) \
             VALUES ($1,$2,$3,$4,$5,$6,$6,$6,false,'public','','{}',now(),now())",
        )
        .bind(binding_id)
        .bind(world.project_id)
        .bind(world.workspace_id)
        .bind(repo_id)
        .bind(account_id)
        .bind(world.user_id)
        .execute(pool)
        .await
        .expect("seed git binding");
        sqlx::query(
            "INSERT INTO git_issue_syncs (id, binding_id, issue_id, project_id, workspace_id, \
             provider, external_id, external_iid, web_url, remote_state, metadata, \
             deleted_at, created_at, updated_at) \
             VALUES ($1,$2,$3,$4,$5,'github','e1','1',\
             'https://github.com/contract-owner/repo/issues/1','open','{}',NULL,now(),now())",
        )
        .bind(sync_id)
        .bind(binding_id)
        .bind(world.issue_id)
        .bind(world.project_id)
        .bind(world.workspace_id)
        .execute(pool)
        .await
        .expect("seed git issue sync");
    }

    #[test]
    fn web_options_keep_app_delete_shape() {
        let options = DeleteOptions::web(Some("https://example.test".to_owned()));
        assert!(!options.completion);
        assert!(options.visit_delete);
        assert_eq!(options.activity, DeleteActivity::EmptyMap);
        assert_eq!(options.activity.value(), Value::Object(Map::new()));
        assert_eq!(options.notification, Some(true));
        assert!(options.require_origin);
        assert_eq!(options.subscriber, Some(false));
        assert_eq!(options.origin.as_deref(), Some("https://example.test"));
        assert!(!options.caller_stamps_deleted_at);
    }

    #[test]
    fn v1_options_keep_completion_and_preimage() {
        let options = DeleteOptions::v1("{\"id\":\"x\"}");
        assert!(options.completion);
        assert!(!options.visit_delete);
        assert_eq!(
            options.activity,
            DeleteActivity::Rendered("{\"id\":\"x\"}".to_owned())
        );
        assert_eq!(
            options.activity.value(),
            Value::String("{\"id\":\"x\"}".to_owned())
        );
        assert_eq!(options.notification, None);
        assert!(!options.require_origin);
        assert_eq!(options.subscriber, None);
        assert_eq!(options.origin, None);
        assert!(options.caller_stamps_deleted_at);
    }

    #[tokio::test]
    async fn web_delete_soft_deletes_and_stamps() {
        let Some(pool) = scratch_pool(2).await else {
            return;
        };
        let world = seed_world(&pool).await;
        seed_project_member(&pool, &world, world.user_id, 20).await;
        seed_workspace_member(&pool, world.workspace_id, world.user_id, 15).await;
        let deps = test_deps(pool.clone());
        let actor = test_actor(world.user_id);
        let grant = open(&deps, &actor, issue_ref(&world))
            .await
            .expect("admin grant");
        apply(
            &deps,
            grant,
            DeleteOptions::web(Some("https://example.test".to_owned())),
        )
        .await
        .expect("delete");
        assert!(issue_deleted_at(&pool, world.issue_id).await.is_some());
        let missing = match open(&deps, &actor, issue_ref(&world)).await {
            Ok(_) => panic!("deleted issue should not be found"),
            Err(error) => error,
        };
        assert_eq!(missing, OpError::NotFound(Entity::Issue));
    }

    #[tokio::test]
    async fn v1_delete_stamps_deleted_at_and_updates() {
        let Some(pool) = scratch_pool(2).await else {
            return;
        };
        let world = seed_world(&pool).await;
        seed_project_member(&pool, &world, world.user_id, 20).await;
        seed_workspace_member(&pool, world.workspace_id, world.user_id, 15).await;
        let deps = test_deps(pool.clone());
        let actor = test_actor(world.user_id);
        let grant = open(&deps, &actor, issue_ref(&world))
            .await
            .expect("admin grant");
        apply(&deps, grant, DeleteOptions::v1("{\"id\":\"x\"}"))
            .await
            .expect("delete");
        let row: (Option<DateTime<Utc>>, DateTime<Utc>) =
            sqlx::query_as("SELECT deleted_at, updated_at FROM issues WHERE id = $1")
                .bind(world.issue_id)
                .fetch_one(&pool)
                .await
                .expect("read row");
        assert!(row.0.is_some());
        assert!(row.1 >= row.0.expect("deleted_at"));
    }

    #[tokio::test]
    async fn creator_grant_is_refused_when_creator_changed_between_open_and_apply() {
        let Some(pool) = scratch_pool(2).await else {
            return;
        };
        let world = seed_world(&pool).await;
        sqlx::query("UPDATE issues SET created_by_id = $1 WHERE id = $2")
            .bind(world.user_id)
            .bind(world.issue_id)
            .execute(&pool)
            .await
            .expect("set creator");
        seed_workspace_member(&pool, world.workspace_id, world.user_id, 15).await;
        let other = seed_world(&pool).await.user_id;
        let deps = test_deps(pool.clone());
        let actor = test_actor(world.user_id);
        let grant = open(&deps, &actor, issue_ref(&world))
            .await
            .expect("creator grant");
        sqlx::query("UPDATE issues SET created_by_id = $1 WHERE id = $2")
            .bind(other)
            .bind(world.issue_id)
            .execute(&pool)
            .await
            .expect("change creator");
        let error = apply(&deps, grant, DeleteOptions::v1("{}"))
            .await
            .expect_err("creator changed");
        assert_eq!(error, OpError::Forbidden(ForbidReason::CreatorChanged));
        assert!(issue_deleted_at(&pool, world.issue_id).await.is_none());
    }

    #[tokio::test]
    async fn workspace_admin_with_guest_project_role_can_delete() {
        let Some(pool) = scratch_pool(2).await else {
            return;
        };
        let world = seed_world(&pool).await;
        seed_project_member(&pool, &world, world.user_id, 5).await;
        seed_workspace_member(&pool, world.workspace_id, world.user_id, 20).await;
        let deps = test_deps(pool.clone());
        let actor = test_actor(world.user_id);
        let grant = open(&deps, &actor, issue_ref(&world))
            .await
            .expect("workspace-admin grant");
        apply(
            &deps,
            grant,
            DeleteOptions::web(Some("https://example.test".to_owned())),
        )
        .await
        .expect("delete");
        assert!(issue_deleted_at(&pool, world.issue_id).await.is_some());
    }

    #[tokio::test]
    async fn member_non_creator_is_refused_at_open() {
        let Some(pool) = scratch_pool(2).await else {
            return;
        };
        let world = seed_world(&pool).await;
        seed_project_member(&pool, &world, world.user_id, 15).await;
        seed_workspace_member(&pool, world.workspace_id, world.user_id, 15).await;
        let deps = test_deps(pool.clone());
        let actor = test_actor(world.user_id);
        let error = match open(&deps, &actor, issue_ref(&world)).await {
            Ok(_) => panic!("member non-creator should be refused"),
            Err(error) => error,
        };
        assert_eq!(error, OpError::Forbidden(ForbidReason::RoleTooLow));
    }

    #[tokio::test]
    async fn archived_project_is_refused_before_lookup() {
        let Some(pool) = scratch_pool(2).await else {
            return;
        };
        let world = seed_world(&pool).await;
        seed_project_member(&pool, &world, world.user_id, 20).await;
        seed_workspace_member(&pool, world.workspace_id, world.user_id, 15).await;
        sqlx::query("UPDATE projects SET archived_at = now() WHERE id = $1")
            .bind(world.project_id)
            .execute(&pool)
            .await
            .expect("archive project");
        let deps = test_deps(pool.clone());
        let actor = test_actor(world.user_id);
        let error = match open(&deps, &actor, issue_ref(&world)).await {
            Ok(_) => panic!("archived project should be refused"),
            Err(error) => error,
        };
        assert!(
            matches!(error, OpError::ProjectArchived(_)),
            "unexpected error: {error:?}"
        );
        assert!(issue_deleted_at(&pool, world.issue_id).await.is_none());
    }

    #[tokio::test]
    async fn git_synced_issue_conflicts_without_deleting() {
        let Some(pool) = scratch_pool(2).await else {
            return;
        };
        let world = seed_world(&pool).await;
        seed_project_member(&pool, &world, world.user_id, 20).await;
        seed_workspace_member(&pool, world.workspace_id, world.user_id, 15).await;
        seed_git_sync(&pool, &world).await;
        let deps = test_deps(pool.clone());
        let actor = test_actor(world.user_id);
        let grant = open(&deps, &actor, issue_ref(&world))
            .await
            .expect("admin grant");
        let error = apply(&deps, grant, DeleteOptions::web(None))
            .await
            .expect_err("git synced guard");
        assert_eq!(error, OpError::Conflict(ConflictKind::GitSynced));
        assert!(issue_deleted_at(&pool, world.issue_id).await.is_none());
    }

    #[tokio::test]
    async fn concurrent_deletes_let_one_win_and_the_other_miss() {
        let Some(pool) = scratch_pool(2).await else {
            return;
        };
        let world = seed_world(&pool).await;
        seed_project_member(&pool, &world, world.user_id, 20).await;
        seed_workspace_member(&pool, world.workspace_id, world.user_id, 15).await;
        let deps = test_deps(pool.clone());
        let actor = test_actor(world.user_id);
        let g1 = open(&deps, &actor, issue_ref(&world))
            .await
            .expect("grant 1");
        let g2 = open(&deps, &actor, issue_ref(&world))
            .await
            .expect("grant 2");
        let origin = Some("https://example.test".to_owned());
        let (r1, r2) = tokio::join!(
            apply(&deps, g1, DeleteOptions::web(origin.clone())),
            apply(&deps, g2, DeleteOptions::web(origin)),
        );
        let successes = [r1.as_ref(), r2.as_ref()]
            .iter()
            .filter(|r| r.is_ok())
            .count();
        assert_eq!(successes, 1, "exactly one delete should win: {r1:?} {r2:?}");
        let loser = if r1.is_err() { &r1 } else { &r2 };
        assert_eq!(
            loser.as_ref().expect_err("loser error"),
            &OpError::NotFound(Entity::Issue)
        );
        assert!(issue_deleted_at(&pool, world.issue_id).await.is_some());
    }
}

//! What every typed operation runs with: the pool, the ORM connection, the
//! domain hooks, the effect policy, the resolved settings and the cache
//! client.
//!
//! `Deps` is built once per frontend (in the api binary's [`AppState`] or
//! by the overlay through the SDK) and passed by reference to every
//! operation. Storage and cache settings travel with it so operations never
//! read the environment per request; the job queue, transition hook and
//! move post-commit hook stay injected trait objects because their
//! implementations live above `services`.
//!
//! [`AppState`]: pidash_api::AppState

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use pidash_db::config::Settings;
use sea_orm::DatabaseConnection;
use sqlx::PgPool;
use uuid::Uuid;

use crate::domain::activity::TaskEnqueueHook;
use crate::domain::issues_move::{MoveCreationOutboxes, MoveDrainError, MovePostCommitHook};
use crate::domain::transition::IssueTransitionHook;
use crate::orchestration::entries::{FireOutcome, FireRequest};

/// How post-write effects are drained for this frontend.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EffectPolicy {
    /// The request applies terminal effects synchronously with the ambient
    /// user (the web and v1 frontends today).
    Inline,
    /// Terminal effects are enqueued for the worker; in-request drains only
    /// enqueue (worker and overlay contexts).
    Queued,
}

impl EffectPolicy {
    /// True when this policy drains effects inside the request.
    pub const fn drains_inline(self) -> bool {
        matches!(self, EffectPolicy::Inline)
    }
}

/// The shared typed-operation dependencies.
///
/// `#[non_exhaustive]` with a constructor so a new field is not a compile
/// break for the overlay, which builds one through the SDK.
#[non_exhaustive]
#[derive(Clone)]
pub struct Deps {
    pool: PgPool,
    orm: DatabaseConnection,
    transition: Arc<dyn IssueTransitionHook>,
    enqueue: Arc<dyn TaskEnqueueHook>,
    move_hook: Arc<dyn MovePostCommitHook>,
    effect_policy: EffectPolicy,
    settings: Arc<Settings>,
    redis: Option<redis::Client>,
}

impl Deps {
    /// Build the operation deps over caller-provided hooks, policy and the
    /// resolved boot settings (the single settings source for storage,
    /// cache, runner and agent configuration).
    pub fn new(
        pool: PgPool,
        orm: DatabaseConnection,
        transition: Arc<dyn IssueTransitionHook>,
        enqueue: Arc<dyn TaskEnqueueHook>,
        move_hook: Arc<dyn MovePostCommitHook>,
        effect_policy: EffectPolicy,
        settings: Arc<Settings>,
    ) -> Self {
        Self {
            pool,
            orm,
            transition,
            enqueue,
            move_hook,
            effect_policy,
            settings,
            redis: None,
        }
    }

    /// Attach the Redis cache client (`None` when cache is disabled).
    pub fn with_redis(mut self, redis: Option<redis::Client>) -> Self {
        self.redis = redis;
        self
    }

    /// Reads, probes and row locks run on the pool; the domain write itself
    /// runs on [`Deps::orm`].
    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    /// The SeaORM connection the domain writes run on.
    pub fn orm(&self) -> &DatabaseConnection {
        &self.orm
    }

    /// The post-save orchestration hook.
    pub fn transition(&self) -> &Arc<dyn IssueTransitionHook> {
        &self.transition
    }

    /// Best-effort task enqueue (activity, webhooks, crawls).
    pub fn enqueue(&self) -> &Arc<dyn TaskEnqueueHook> {
        &self.enqueue
    }

    /// The move's post-commit drains.
    pub fn move_hook(&self) -> &Arc<dyn MovePostCommitHook> {
        &self.move_hook
    }

    /// How this frontend drains post-write effects.
    pub fn effect_policy(&self) -> EffectPolicy {
        self.effect_policy
    }

    /// The resolved boot settings carried into operations.
    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    /// The shared settings handle, for callers that keep it past the call.
    pub fn settings_arc(&self) -> Arc<Settings> {
        Arc::clone(&self.settings)
    }

    /// The Redis cache client, when cache is enabled.
    pub fn redis(&self) -> Option<&redis::Client> {
        self.redis.as_ref()
    }

    /// Read-only operation deps over a pool and settings, for a frontend
    /// service entry that has no ORM handle and only runs reads (the MCP
    /// scheduler entries). The ORM handle is derived from the pool the
    /// same way read loaders derive theirs; the write hooks are no-ops and
    /// never fire because no write operation runs on these deps.
    pub fn read_only(pool: PgPool, settings: Arc<Settings>) -> Self {
        let orm = crate::read::connection_from_pool(&pool);
        Self::new(
            pool,
            orm,
            Arc::new(NoopTransition),
            Arc::new(NoopEnqueue),
            Arc::new(NoopMove),
            EffectPolicy::Inline,
            settings,
        )
    }
}

struct NoopTransition;

impl IssueTransitionHook for NoopTransition {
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

struct NoopEnqueue;

impl TaskEnqueueHook for NoopEnqueue {
    fn enqueue_task(
        &self,
        _task: &str,
        _args: Vec<serde_json::Value>,
        _kwargs: serde_json::Map<String, serde_json::Value>,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(async {})
    }
}

struct NoopMove;

impl MovePostCommitHook for NoopMove {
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

impl fmt::Debug for Deps {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Deps")
            .field("effect_policy", &self.effect_policy)
            .field("redis", &self.redis.is_some())
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::future::Future;
    use std::pin::Pin;

    use pidash_db::config::Settings;
    use serde_json::{Map, Value};
    use uuid::Uuid;

    use crate::domain::issues_move::{MoveCreationOutboxes, MoveDrainError, MovePostCommitHook};
    use crate::orchestration::entries::{FireOutcome, FireRequest};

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

    struct TestPorts {
        deps: Deps,
        transition: Arc<dyn IssueTransitionHook>,
        enqueue: Arc<dyn TaskEnqueueHook>,
        move_hook: Arc<dyn MovePostCommitHook>,
    }

    fn deps_parts(policy: EffectPolicy, settings: Settings) -> TestPorts {
        let pool = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://127.0.0.1:1/deps_test")
            .expect("lazy pool builds");
        let orm = pidash_db::pool::sea_orm_connection(&pool);
        let transition: Arc<dyn IssueTransitionHook> = Arc::new(StubTransition);
        let enqueue: Arc<dyn TaskEnqueueHook> = Arc::new(StubEnqueue);
        let move_hook: Arc<dyn MovePostCommitHook> = Arc::new(StubMove);
        let deps = Deps::new(
            pool,
            orm,
            Arc::clone(&transition),
            Arc::clone(&enqueue),
            Arc::clone(&move_hook),
            policy,
            Arc::new(settings),
        );
        TestPorts {
            deps,
            transition,
            enqueue,
            move_hook,
        }
    }

    fn deps(policy: EffectPolicy, settings: Settings) -> Deps {
        deps_parts(policy, settings).deps
    }

    #[tokio::test]
    async fn exposes_pool_orm_hooks_policy_and_settings() {
        let mut settings = Settings::test_defaults();
        settings.storage.bucket_name = "test-bucket".to_owned();
        let ports = deps_parts(EffectPolicy::Inline, settings);
        let deps = &ports.deps;
        assert!(deps.effect_policy().drains_inline());
        assert_eq!(deps.settings().storage.bucket_name, "test-bucket");
        assert_eq!(deps.settings_arc().storage.bucket_name, "test-bucket");
        assert!(deps.redis().is_none());
        assert!(Arc::ptr_eq(deps.transition(), &ports.transition));
        assert!(Arc::ptr_eq(deps.enqueue(), &ports.enqueue));
        assert!(Arc::ptr_eq(deps.move_hook(), &ports.move_hook));
        // The pool and ORM handle are usable values.
        assert!(!deps.pool().is_closed());
        let _ = deps.orm();
    }

    #[tokio::test]
    async fn queued_policy_is_queued_and_redis_can_be_attached() {
        let deps = deps(EffectPolicy::Queued, Settings::test_defaults())
            .with_redis(redis::Client::open("redis://127.0.0.1:1/0").ok());
        assert!(!deps.effect_policy().drains_inline());
        assert_eq!(deps.effect_policy(), EffectPolicy::Queued);
        assert!(deps.redis().is_some());
    }

    #[tokio::test]
    async fn debug_does_not_render_settings_secrets() {
        let mut settings = Settings::test_defaults();
        settings.secret_key = "sentinel-secret-value".to_owned();
        let deps = deps(EffectPolicy::Inline, settings);
        let rendered = format!("{deps:?}");
        assert!(rendered.contains("effect_policy"));
        assert!(!rendered.contains("sentinel-secret-value"));
    }
}

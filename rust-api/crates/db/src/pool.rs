//! Primary/replica pools with Django-equivalent read routing.
//!
//! Mirrors `pi_dash.utils.core.dbrouters.ReadReplicaRouter`,
//! `pi_dash.utils.core.request_scope` and
//! `pi_dash.middleware.db_routing.ReadReplicaRoutingMiddleware`:
//!
//! - Writes always go to the primary (`default`); the router's
//!   `db_for_write` unconditionally returns `"default"`.
//! - Reads go to the replica only when the request opted in *and* a
//!   replica pool exists; otherwise they stay on the primary. The opt-in
//!   is explicit per request ([`RequestContext::with_replica`], the mirror
//!   of the view's `use_read_replica = True` attribute) or ambient for
//!   the current task ([`replica_scope`], the mirror of the middleware's
//!   `set_use_read_replica`).
//! - Migrations run on the primary only: [`Pools`] exposes no replica
//!   handle for schema work (the router's `allow_migrate` is true solely
//!   for `"default"`).
//!
//! The ambient flag defaults to the primary when no scope is set, exactly
//! like `should_use_read_replica()` returning `False` with no context.

use sqlx::postgres::{PgConnectOptions, PgPool, PgPoolOptions};

use crate::config::DbConfig;
use crate::context::RequestContext;

tokio::task_local! {
    static USE_READ_REPLICA: bool;
}

/// Run `fut` with the ambient read-replica flag set.
///
/// The scope ends when the future resolves, mirroring the middleware's
/// `finally: clear_read_replica_context()` cleanup: the flag cannot leak
/// into the next request on the same task.
pub async fn replica_scope<F, T>(allow: bool, fut: F) -> T
where
    F: std::future::Future<Output = T>,
{
    USE_READ_REPLICA.scope(allow, fut).await
}

/// Ambient replica opt-in for the current task. False outside any scope.
pub fn should_use_read_replica() -> bool {
    USE_READ_REPLICA.try_get().unwrap_or(false)
}

/// Which pool a statement runs against.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    Primary,
    Replica,
}

/// True when the HTTP method performs writes, mirroring the middleware's
/// `READ_ONLY_METHODS = {"GET", "HEAD", "OPTIONS"}`: anything else routes
/// to the primary before the view is even resolved.
pub fn is_write_method(method: &str) -> bool {
    !matches!(method, "GET" | "HEAD" | "OPTIONS")
}

/// Pure routing decision, unit-testable without a database.
///
/// `is_write` always routes primary. Reads route to the replica only
/// when the request opted in (explicitly on its context or ambiently on
/// the task) and a replica pool is configured.
pub fn route_for(is_write: bool, ctx: &RequestContext, replica_available: bool) -> Route {
    if is_write {
        return Route::Primary;
    }
    if replica_available && (ctx.use_read_replica() || should_use_read_replica()) {
        Route::Replica
    } else {
        Route::Primary
    }
}

/// Primary pool plus an optional read-replica pool.
#[derive(Debug, Clone)]
pub struct Pools {
    primary: PgPool,
    replica: Option<PgPool>,
}

impl Pools {
    /// Connect both pools. `replica` is `None` when no read replica is
    /// configured (the `ENABLE_READ_REPLICA != "1"` case), in which case
    /// every statement runs on the primary. Every connection carries
    /// Django's idle guards ([`connect_options`]).
    pub async fn connect(
        primary: &DbConfig,
        replica: Option<&DbConfig>,
    ) -> Result<Self, sqlx::Error> {
        let primary = pool_options(primary)
            .connect_with(connect_options(primary.url())?)
            .await?;
        let mut replica_pool = None;
        if let Some(cfg) = replica {
            replica_pool = Some(
                pool_options(cfg)
                    .connect_with(connect_options(cfg.url())?)
                    .await?,
            );
        }
        Ok(Self {
            primary,
            replica: replica_pool,
        })
    }

    /// Wrap one pool with no read replica (PIDASHCONV-918): the OSS
    /// worker-registration helper test builds its context over a lazy
    /// pool this way, since registration constructs handlers without
    /// I/O and `connect` needs a live database.
    pub fn primary_only(primary: PgPool) -> Self {
        Self {
            primary,
            replica: None,
        }
    }

    pub fn primary(&self) -> &PgPool {
        &self.primary
    }

    pub fn replica(&self) -> Option<&PgPool> {
        self.replica.as_ref()
    }

    pub fn has_replica(&self) -> bool {
        self.replica.is_some()
    }

    /// The pool for one request's statement. Reads use the replica only
    /// when [`route_for`] says so; anything else falls back to primary.
    pub fn pool_for(&self, ctx: &RequestContext, is_write: bool) -> &PgPool {
        match route_for(is_write, ctx, self.has_replica()) {
            Route::Primary => &self.primary,
            Route::Replica => self.replica.as_ref().unwrap_or(&self.primary),
        }
    }

    /// Write handle bound to a request context. The only path to the
    /// primary for writes.
    pub fn writes<'a>(&'a self, ctx: &'a RequestContext) -> crate::context::ScopedWrites<'a> {
        crate::context::ScopedWrites::new(&self.primary, ctx)
    }
}

/// Build the shared SeaORM connection over the existing primary pool
/// (ORM-01, design D5). The connector wraps the pool — it opens no
/// connections of its own, so there is still exactly one pool. Pure
/// constructor: no I/O, safe on a lazy pool in unit tests.
pub fn sea_orm_connection(primary: &PgPool) -> sea_orm::DatabaseConnection {
    sea_orm::SqlxPostgresConnector::from_sqlx_postgres_pool(primary.clone())
}

/// Django's per-connection idle guards
/// (`apps/api/pi_dash/settings/common.py:188-212`), in milliseconds: a
/// transaction left idle 60s is terminated, releasing its row locks, and a
/// plain-idle backend is reaped after 10min.
const IDLE_IN_TRANSACTION_TIMEOUT_MS: &str = "60000";
const IDLE_SESSION_TIMEOUT_MS: &str = "600000";

/// sqlx-side idle reap, strictly below Postgres's own 600s
/// `idle_session_timeout` so the pool closes idle connections before the
/// server kills them out from under it.
const POOL_IDLE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(9 * 60);

/// Connect options for one pool: the URL plus Django's `-c` idle guards
/// (sqlx sends them in the startup packet, exactly like libpq).
fn connect_options(url: &str) -> Result<PgConnectOptions, sqlx::Error> {
    Ok(url.parse::<PgConnectOptions>()?.options([
        (
            "idle_in_transaction_session_timeout",
            IDLE_IN_TRANSACTION_TIMEOUT_MS,
        ),
        ("idle_session_timeout", IDLE_SESSION_TIMEOUT_MS),
    ]))
}

fn pool_options(cfg: &DbConfig) -> PgPoolOptions {
    PgPoolOptions::new()
        .max_connections(cfg.max_connections())
        .idle_timeout(POOL_IDLE_TIMEOUT)
}

#[cfg(test)]
mod tests {
    use super::*;
    use opendash_types::{UserId, WorkspaceId};

    fn ctx(replica: bool) -> RequestContext {
        RequestContext::new(WorkspaceId::from("ws-1"), Some(UserId::from("u-1")))
            .with_replica(replica)
    }

    #[test]
    fn only_get_head_options_count_as_reads() {
        for method in ["GET", "HEAD", "OPTIONS"] {
            assert!(!is_write_method(method), "{method}");
        }
        for method in ["POST", "PUT", "PATCH", "DELETE"] {
            assert!(is_write_method(method), "{method}");
        }
    }

    #[test]
    fn writes_always_route_primary() {
        assert_eq!(route_for(true, &ctx(true), true), Route::Primary);
        assert_eq!(route_for(true, &ctx(false), false), Route::Primary);
    }

    #[test]
    fn reads_default_to_primary() {
        assert_eq!(route_for(false, &ctx(false), true), Route::Primary);
        assert_eq!(route_for(false, &ctx(true), false), Route::Primary);
    }

    #[test]
    fn opted_in_reads_use_replica_when_configured() {
        assert_eq!(route_for(false, &ctx(true), true), Route::Replica);
    }

    #[tokio::test]
    async fn ambient_scope_opts_reads_in_and_clears_after() {
        assert!(!should_use_read_replica());
        replica_scope(true, async {
            assert!(should_use_read_replica());
            assert_eq!(route_for(false, &ctx(false), true), Route::Replica);
        })
        .await;
        assert!(!should_use_read_replica());
        assert_eq!(route_for(false, &ctx(false), true), Route::Primary);
    }

    #[tokio::test]
    async fn false_scope_stays_on_primary() {
        replica_scope(false, async {
            assert_eq!(route_for(false, &ctx(false), true), Route::Primary);
        })
        .await;
    }

    /// Django's per-connection idle guards
    /// (`apps/api/pi_dash/settings/common.py:188-212`): a transaction left
    /// idle 60s is terminated, releasing its row locks, and a plain-idle
    /// backend is reaped after 10min. Both pools must carry them, since a
    /// stalled future between `BEGIN` and `COMMIT` would otherwise hold row
    /// locks with no upper bound. Needs `DATABASE_URL` (the `live_state`
    /// precedent: no database, no run).
    #[tokio::test]
    async fn pooled_connections_carry_django_idle_timeouts() {
        let Some(url) = std::env::var("DATABASE_URL").ok() else {
            return;
        };
        let cfg = DbConfig::new(url, 2).expect("db config");
        // Same URL for both arms: the assertion is per-pool, not per-host.
        let pools = Pools::connect(&cfg, Some(&cfg))
            .await
            .expect("connect pools");
        for pool in [pools.primary(), pools.replica().expect("replica pool")] {
            let in_txn: String = sqlx::query_scalar("SHOW idle_in_transaction_session_timeout")
                .fetch_one(pool)
                .await
                .expect("show in-txn timeout");
            let idle: String = sqlx::query_scalar("SHOW idle_session_timeout")
                .fetch_one(pool)
                .await
                .expect("show idle timeout");
            assert_eq!(in_txn, "1min");
            assert_eq!(idle, "10min");
        }
    }

    /// sqlx must reap idle connections before Postgres's own 600s
    /// `idle_session_timeout` kills them, so the pool never hands out a
    /// server-killed connection.
    #[test]
    fn pool_reaps_idle_connections_before_postgres_does() {
        let cfg = DbConfig::new("postgres://localhost:1/unused", 1).expect("db config");
        let idle = pool_options(&cfg).get_idle_timeout().expect("idle timeout");
        assert!(
            idle < std::time::Duration::from_secs(600),
            "sqlx must reap idle connections before Postgres kills them at 600s: {idle:?}"
        );
    }
}

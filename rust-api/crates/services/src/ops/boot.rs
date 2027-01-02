//! Boot-gate commands: `wait_for_db`, `wait_for_migrations`, `check_migrations`,
//! `clear_cache`.
//!
//! Ports of `apps/api/pi_dash/db/management/commands/wait_for_db.py:11-24`,
//! `wait_for_migrations.py:12-26` and `clear_cache.py:10-30` (fixture F37-01
//! and the first branch of F37-02), plus the new-system-only fail-fast
//! `check_migrations` gate (NEWPIDASH-378, no Django counterpart). Each
//! `run_*` function streams the exact stdout lines through the `out`
//! callback (one call per line, no trailing newline — the caller prints);
//! the wait/clear commands exit 0 on every handled path, while the check
//! command reports pending migrations as an error (exit 1).
//!
//! Documented translations (also listed in the PR):
//!
//! * `wait_for_db`: Python's check (`connections["default"]`) only builds
//!   the connection wrapper and never raises, so the retry branch is dead
//!   and `Database available!` prints even when the DB is down (F37-01
//!   BUGS — ported as is: the loop below always exits after one pass,
//!   and the typo'd retry line is kept verbatim for the unreachable
//!   branch).
//! * `wait_for_migrations`: a missing `django_migrations` table counts
//!   as pending in both implementations (Django's loader plans every
//!   migration then, so it waits too — verified live). When the database
//!   itself is down, Python crashes with an uncaught `OperationalError`
//!   (traceback, exit 1, empty stdout); the Rust port returns
//!   [`BootError::DatabaseUnavailable`], which the CLI renders as a
//!   one-line stderr message with the same exit code and no stdout.
//! * The pending check is leaf-node parity, not a reimplementation of
//!   `MigrationExecutor`: Django applies migrations in dependency order,
//!   so every leaf node being applied implies its ancestors are applied,
//!   which is exactly when `migration_plan(leaf_nodes())` is empty. The
//!   leaf set is baked in [`LEAF_MIGRATIONS`] (drift is the domain gate's).

use sqlx::Connection as _;
use std::collections::HashSet;
use std::str::FromStr;
use std::time::Duration;

/// `wait_for_db.py:15`, unstyled.
pub const WAIT_DB_START: &str = "Waiting for database...";
/// `wait_for_db.py:21`, unstyled — the `waititng` typo is ported verbatim.
pub const WAIT_DB_RETRY: &str = "Database unavailable, waititng 1 second...";
/// `wait_for_db.py:24`, `style.SUCCESS` (plain without a TTY).
pub const WAIT_DB_OK: &str = "Database available!";
/// `wait_for_migrations.py:17`, unstyled.
pub const WAIT_MIGRATIONS_POLL: &str = "Waiting for database migrations to complete...";
/// `wait_for_migrations.py:20` — capital P in `Pending`, space before `...`.
pub const WAIT_MIGRATIONS_OK: &str = "No migrations Pending. Starting processes ...";
/// `clear_cache.py:26`, `style.SUCCESS` (full `cache.clear()`).
pub const CACHE_CLEARED: &str = "Cache Cleared";
/// `clear_cache.py:30`, `style.ERROR` (any exception from the cache call).
pub const CACHE_FAILED: &str = "Failed to clear cache";

/// Leaf `(app_label, migration_name)` nodes of the Django migration graph —
/// `MigrationExecutor(connection).loader.graph.leaf_nodes()`, computed with
/// the real Django 4.2 loader over `INSTALLED_APPS`
/// (`settings/common.py:44-68`) at the ported commit (261 graph nodes),
/// re-synced for the post-port drift: db 0168→0170 (`b4defc50f`, NEWFRONT
/// merge #2801), runner 0029→0033 (`b790ee7fa` #1851, `09738d222` #1944,
/// `04b6d3784` #386, `1998bc658` #447), then db 0170→0172 and runner
/// 0033→0038 (c0ee3148b: #2903, #2910, #2912, #2907), then db 0172→0173 and
/// runner 0038→0039 (PDASHOSS01-297 dedicated-runner assignment, `42f93b62b`),
/// then db 0173→0174 (PR #3144, `ea5db8e3d`): `db/0174` depends on
/// `runner/0039` across apps, but Django's `leaf_nodes()` only counts
/// same-app children, so `runner/0039` stays a leaf, then db 0174→0177
/// (PDASHOSS01-356 github_* sunset 3/6 `45ab58e04`: `db/0177` on top of
/// `db/0176` `e82eb916e` on top of `db/0175` `9361acbff` on top of
/// `db/0174`): the linear db chain keeps one leaf, so Django (4.2 loader,
/// verified live) still reports the same nine leaves with `db/0177`:
/// PDASHOSS01-183 then adds `db/0178` (on top of `main`'s
/// `db/0177_git_provider_app_columns`) and `runner/0040`→`0041`, so the leaves
/// become `db/0178` and `runner/0041`; PDASHOSS01-234 adds
/// `db/0179_work_type` and `runner/0042_agentrun_work_type`, and P6a's
/// data-only `db/0180_rename_comment_bot` sits on top of `db/0179`, then
/// `db/0181_work_type_writer_defaults` on top of `db/0180` (it also depends
/// on `runner/0042` across apps, which stays a leaf for the same reason),
/// then `db/0182_project_settings` and the data-only
/// `db/0182_ai_completed_default_state` (NEWPIDASH-305 backfill) both on top
/// of `db/0181` (two 0182 heads), merged by
/// `db/0183_merge_ai_completed_and_project_settings`, and
/// `runner/0043_desktop_handoff` on top of `runner/0042`, then
/// `db/0184_paused_state_is_hidden` (NEWPIDASH-417) on top of `db/0183` and
/// `runner/0044_agentrun_queue_columns` (NEWPIDASH-372) on top of
/// `runner/0043`, so the leaves become `db/0184` and `runner/0044`, and
/// `license/0007_instance_setup_proof` (PDASHOSS01-390) on top of
/// `license/0006`, whose columns the instance model reads:
/// no `run_before`, `replaces`, `__first__` or `__latest__` markers exist in
/// any `pi_dash` migration, so the five first-party leaves are also exactly
/// what an `ast` parse of the `dependencies` lists in `apps/api` yields
/// (the contract test asserts that independently).
pub const LEAF_MIGRATIONS: &[(&str, &str)] = &[
    ("assistant", "0004_usersttconfig"),
    ("auth", "0012_alter_user_first_name_max_length"),
    ("contenttypes", "0002_remove_content_type_name"),
    ("db", "0184_paused_state_is_hidden"),
    ("django_celery_beat", "0018_improve_crontab_helptext"),
    ("license", "0007_instance_setup_proof"),
    ("prompting", "0007_reseed_directional_relations"),
    ("runner", "0044_agentrun_queue_columns"),
    ("sessions", "0001_initial"),
];

/// Scope and `?host=`-socket URLs are rejected by the URL parser, exactly
/// like the `serve`/`worker` boot path (same sqlx parser).
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum BootError {
    /// `DATABASE_URL` is missing or unparsable — a config error, so it
    /// fails fast instead of joining the retry loop.
    #[error("invalid DATABASE_URL: {0}")]
    BadDatabaseUrl(String),
    /// The database is unreachable, or a probe query failed: Python's
    /// uncaught `OperationalError` (traceback, exit 1). The text is a
    /// one-line summary instead of libpq's message — the documented
    /// crash-path class.
    #[error("database unavailable: {0}")]
    DatabaseUnavailable(String),
    /// The fail-fast gate found unapplied leaf migrations: the missing
    /// `app.name` entries, comma-separated, in [`LEAF_MIGRATIONS`] order.
    /// Rendered on stderr with exit 1 (a release/install failure, never
    /// a wait — entrypoints run the check under `set -e`).
    #[error("Pending migrations: {0}")]
    MigrationsPending(String),
}

/// Leaf migrations in [`LEAF_MIGRATIONS`] order absent from the applied
/// `(app, name)` set — the fail-fast gate's payload. Extra applied rows
/// (migrations deleted from disk) are ignored, matching the plan check,
/// which only requires the targets' closure to be applied.
pub fn missing_migrations_from_applied(
    applied: &HashSet<(String, String)>,
) -> Vec<(&'static str, &'static str)> {
    LEAF_MIGRATIONS
        .iter()
        .copied()
        .filter(|(app, name)| !applied.contains(&(app.to_string(), name.to_string())))
        .collect()
}

/// True while any leaf migration in [`LEAF_MIGRATIONS`] is absent from the
/// applied `(app, name)` set — the `bool(migration_plan(targets))` port.
pub fn migrations_pending_from_applied(applied: &HashSet<(String, String)>) -> bool {
    !missing_migrations_from_applied(applied).is_empty()
}

/// The `django_migrations` applied-set read, as a sea-query select
/// over the table (`MigrationLoader` reads the same). The table has no
/// SeaORM entity (it is Django's own bookkeeping), but its shape is
/// fixed, so the builder carries it; the select runs on the probe's
/// single connection through [`TxConn`] (`orm-migration.md`). A missing
/// table errors (fresh database, migrator not run yet); the caller maps
/// every error to pending.
fn applied_migrations_stmt() -> sea_query::SelectStatement {
    let mut stmt = sea_query::Query::select();
    stmt.columns([sea_query::Alias::new("app"), sea_query::Alias::new("name")]);
    stmt.from(sea_query::Alias::new("django_migrations"));
    stmt
}

pub async fn fetch_applied_migrations(
    connection: &mut sqlx::postgres::PgConnection,
) -> Result<HashSet<(String, String)>, sqlx::Error> {
    use sea_orm::{ConnectionTrait, DbBackend};
    let conn = opendash_db::orm_tx::TxConn::new(connection);
    let rows = conn
        .query_all(DbBackend::Postgres.build(&applied_migrations_stmt()))
        .await
        .map_err(opendash_db::orm_tx::into_sqlx)?;
    let mut applied = HashSet::with_capacity(rows.len());
    for row in &rows {
        let app: String = row
            .try_get_by("app")
            .map_err(opendash_db::orm_tx::into_sqlx)?;
        let name: String = row
            .try_get_by("name")
            .map_err(opendash_db::orm_tx::into_sqlx)?;
        applied.insert((app, name));
    }
    Ok(applied)
}

/// Postgres `undefined_table`: the migrator hasn't run yet. Django's
/// loader plans every migration when the table is absent (verified live:
/// plan of 260, no raise), so this one error counts as pending; every
/// other failure crashes, like Python's uncaught `OperationalError`.
fn is_missing_table(error: &sqlx::Error) -> bool {
    matches!(
        error,
        sqlx::Error::Database(database_error)
            if database_error.code().as_deref() == Some("42P01")
    )
}

/// One `_pending_migrations()` probe over an open connection: true while
/// migrations are pending. A missing table counts as pending; any other
/// query failure propagates (Python crashes with an uncaught
/// `OperationalError` there).
pub async fn migrations_pending(
    connection: &mut sqlx::postgres::PgConnection,
) -> Result<bool, sqlx::Error> {
    match fetch_applied_migrations(connection).await {
        Ok(applied) => Ok(migrations_pending_from_applied(&applied)),
        Err(error) if is_missing_table(&error) => Ok(true),
        Err(error) => Err(error),
    }
}

/// Parse `DATABASE_URL` once, before the loop, so a config error fails
/// fast instead of joining the retry loop.
fn parse_database_url(database_url: &str) -> Result<sqlx::postgres::PgConnectOptions, BootError> {
    sqlx::postgres::PgConnectOptions::from_str(database_url)
        .map_err(|error| BootError::BadDatabaseUrl(error.to_string()))
}

/// One fresh single connection per probe — the `wait_for_db` attempt and
/// the `_pending_migrations` check each open, use and close exactly one
/// connection, like Django's per-check connection use. (A pool is the
/// wrong tool here: pool establishment stalls against a dead database,
/// while a single connection fails fast.) The 5s timeout bounds each
/// probe against a hanging host (connection-refused fails instantly
/// either way).
async fn probe_connection(
    options: &sqlx::postgres::PgConnectOptions,
) -> Result<sqlx::postgres::PgConnection, sqlx::Error> {
    use sqlx::ConnectOptions as _;
    let connect = options.connect();
    tokio::time::timeout(Duration::from_secs(5), connect)
        .await
        .map_err(|_| sqlx::Error::PoolTimedOut)?
}

/// The one-shot check, `connections["default"]`: it only builds the
/// connection wrapper and never raises `OperationalError`, so it always
/// succeeds and `wait_for_db` never retries (F37-01 BUGS). It performs
/// no I/O — the wrapper was already built by parsing the URL.
fn db_wrapper_is_up() -> bool {
    true
}

/// One `_pending_migrations()` probe over a fresh single connection.
/// An unreachable database — or any query failure other than a missing
/// table — is fatal (Python's uncaught `OperationalError`: one stderr
/// line, exit 1, no stdout).
async fn migrations_pending_probe(
    options: &sqlx::postgres::PgConnectOptions,
) -> Result<bool, BootError> {
    let mut connection = probe_connection(options)
        .await
        .map_err(|error| BootError::DatabaseUnavailable(error.to_string()))?;
    let pending = migrations_pending(&mut connection)
        .await
        .map_err(|error| BootError::DatabaseUnavailable(error.to_string()))?;
    let _ = connection.close().await;
    Ok(pending)
}

/// One fail-fast probe over a fresh single connection: the applied-set
/// leaves that are still missing. A missing table counts as every leaf
/// missing (fresh database, migrator not run yet); any other query
/// failure — like an unreachable database — is fatal (the same crash
/// path as the wait gate).
async fn missing_migrations_probe(
    options: &sqlx::postgres::PgConnectOptions,
) -> Result<Vec<(&'static str, &'static str)>, BootError> {
    let mut connection = probe_connection(options)
        .await
        .map_err(|error| BootError::DatabaseUnavailable(error.to_string()))?;
    let missing = match fetch_applied_migrations(&mut connection).await {
        Ok(applied) => missing_migrations_from_applied(&applied),
        Err(error) if is_missing_table(&error) => LEAF_MIGRATIONS.to_vec(),
        Err(error) => return Err(BootError::DatabaseUnavailable(error.to_string())),
    };
    let _ = connection.close().await;
    Ok(missing)
}

/// `check_migrations` (NEWPIDASH-378): one probe, no polling, no sleeps.
/// Prints the success line and exits 0 when every leaf is applied;
/// otherwise exits 1 with the missing `app.name` entries on stderr (a
/// missing table or an unreachable database also exits nonzero). Services
/// run this at startup under `set -e` instead of waiting, so a failed or
/// unfinished release fails the container instead of hanging it.
pub async fn run_check_migrations(
    database_url: &str,
    out: &mut dyn FnMut(&str),
) -> Result<u64, BootError> {
    let options = parse_database_url(database_url)?;
    let missing = missing_migrations_probe(&options).await?;
    if missing.is_empty() {
        out(WAIT_MIGRATIONS_OK);
        return Ok(1);
    }
    let list = missing
        .iter()
        .map(|(app, name)| format!("{app}.{name}"))
        .collect::<Vec<_>>()
        .join(", ");
    Err(BootError::MigrationsPending(list))
}

/// `wait_for_db`: print the start line, perform the one-shot check, print
/// the success line (`wait_for_db.py:15-24`). The check never fails, so
/// the loop always exits after one pass — even when the database is down —
/// and the retry branch is unreachable (kept verbatim, with the
/// `waititng` typo). Returns 1 (one probe performed).
pub async fn run_wait_for_db(
    database_url: &str,
    out: &mut dyn FnMut(&str),
    sleep: Duration,
) -> Result<u64, BootError> {
    // Building the wrapper is parsing the URL: the only failure is a
    // config error (fails fast, before any output).
    parse_database_url(database_url)?;
    out(WAIT_DB_START);
    let mut attempts: u64 = 0;
    loop {
        attempts += 1;
        if db_wrapper_is_up() {
            out(WAIT_DB_OK);
            return Ok(attempts);
        }
        out(WAIT_DB_RETRY);
        tokio::time::sleep(sleep).await;
    }
}

/// `wait_for_migrations`: while the plan is non-empty, print the poll line
/// and sleep `sleep` (`wait_for_migrations.py:16-18`, 10s in production),
/// then print the success line. `max_attempts` caps the loop for tests
/// only. Returns the number of probes performed.
pub async fn run_wait_for_migrations(
    database_url: &str,
    out: &mut dyn FnMut(&str),
    sleep: Duration,
    max_attempts: Option<u64>,
) -> Result<u64, BootError> {
    let options = parse_database_url(database_url)?;
    let mut attempts: u64 = 0;
    loop {
        attempts += 1;
        if !migrations_pending_probe(&options).await? {
            out(WAIT_MIGRATIONS_OK);
            return Ok(attempts);
        }
        out(WAIT_MIGRATIONS_POLL);
        if max_attempts.is_some_and(|max| attempts >= max) {
            return Ok(attempts);
        }
        tokio::time::sleep(sleep).await;
    }
}

/// Django's default cache-key function (`key_prefix:version:key`) with the
/// project's defaults — no `KEY_PREFIX`, `VERSION` or `KEY_FUNCTION`
/// overrides exist in `settings/` — so `cache.delete("k")` removes `:1:k`.
pub fn cache_key(key: &str) -> String {
    format!(":1:{key}")
}

/// `clear_cache`: with a non-empty `--key`, `DEL` that key and report it
/// (`clear_cache.py:19-22`, printing the raw key); otherwise `FLUSHDB` the
/// whole database (`clear_cache.py:24-26` — django-redis 5.4.0 `clear()`
/// is `flushdb()`, not a pattern delete). Any failure — missing/unparsable
/// `REDIS_URL`, refused connection, command error — reports the failure
/// line (`clear_cache.py:27-30`). Returns the single stdout line.
pub async fn clear_cache(redis_url: Option<&str>, key: Option<&str>) -> String {
    match clear_cache_inner(redis_url, key).await {
        Ok(line) => line,
        Err(()) => CACHE_FAILED.to_string(),
    }
}

async fn clear_cache_inner(redis_url: Option<&str>, key: Option<&str>) -> Result<String, ()> {
    let url = redis_url.filter(|url| !url.is_empty()).ok_or(())?;
    let client = opendash_db::redis::open_client(url).map_err(|_| ())?;
    // Deliberate CLI bounds (2s connect, 5s command): django-redis
    // itself runs with blocking sockets here — `REDIS_SOCKET_*`
    // (`settings/common.py:238-239`) feed `redis_instance()`, not the
    // `CACHES` client — but a boot command must fail fast instead of
    // hanging, so the port bounds the wait and reports the failure line.
    let mut connection = tokio::time::timeout(Duration::from_secs(2), async {
        client.get_multiplexed_async_connection().await
    })
    .await
    .map_err(|_| ())?
    .map_err(|_| ())?;
    if let Some(key) = key.filter(|key| !key.is_empty()) {
        let mut command = redis::cmd("DEL");
        command.arg(cache_key(key));
        let query = command.query_async::<()>(&mut connection);
        tokio::time::timeout(Duration::from_secs(5), query)
            .await
            .map_err(|_| ())?
            .map_err(|_| ())?;
        Ok(format!("Cache Cleared for key: {key}"))
    } else {
        let command = redis::cmd("FLUSHDB");
        let query = command.query_async::<()>(&mut connection);
        tokio::time::timeout(Duration::from_secs(5), query)
            .await
            .map_err(|_| ())?
            .map_err(|_| ())?;
        Ok(CACHE_CLEARED.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The nine leaves, `(app, name)` sorted like the loader output — a
    /// mismatch here means Django's graph moved and the gate owns a re-sync.
    #[test]
    fn leaf_set_matches_django_loader() {
        let mut leaves: Vec<(&str, &str)> = LEAF_MIGRATIONS.to_vec();
        leaves.sort_unstable();
        assert_eq!(
            leaves,
            vec![
                ("assistant", "0004_usersttconfig"),
                ("auth", "0012_alter_user_first_name_max_length"),
                ("contenttypes", "0002_remove_content_type_name"),
                ("db", "0184_paused_state_is_hidden"),
                ("django_celery_beat", "0018_improve_crontab_helptext"),
                ("license", "0007_instance_setup_proof"),
                ("prompting", "0007_reseed_directional_relations"),
                ("runner", "0044_agentrun_queue_columns"),
                ("sessions", "0001_initial"),
            ]
        );
    }

    fn applied_set(pairs: &[(&str, &str)]) -> HashSet<(String, String)> {
        pairs
            .iter()
            .map(|(app, name)| (app.to_string(), name.to_string()))
            .collect()
    }

    #[test]
    fn pending_logic_empty_partial_full_and_extra() {
        // Empty database (fresh, migrator not run): pending.
        assert!(migrations_pending_from_applied(&applied_set(&[])));
        // All but one leaf: pending.
        let partial: Vec<(&str, &str)> = LEAF_MIGRATIONS[..8].to_vec();
        assert!(migrations_pending_from_applied(&applied_set(&partial)));
        // Exactly the leaves: done.
        assert!(!migrations_pending_from_applied(&applied_set(
            LEAF_MIGRATIONS
        )));
        // Leaves plus unrelated rows (ancestors, deleted migrations): done.
        let mut full: Vec<(&str, &str)> = LEAF_MIGRATIONS.to_vec();
        full.push(("db", "0001_initial"));
        full.push(("removed_app", "0001_gone"));
        assert!(!migrations_pending_from_applied(&applied_set(&full)));
    }

    #[test]
    fn applied_migrations_stmt_reads_app_name() {
        use sea_query::PostgresQueryBuilder;
        let sql = applied_migrations_stmt().to_string(PostgresQueryBuilder);
        assert_eq!(sql, r#"SELECT "app", "name" FROM "django_migrations""#);
    }

    #[test]
    fn cache_key_uses_django_default_prefix_and_version() {
        assert_eq!(cache_key("mykey"), ":1:mykey");
        assert_eq!(cache_key(""), ":1:");
    }

    #[tokio::test]
    async fn bad_database_url_fails_fast_without_probing() {
        let mut lines = Vec::new();
        let mut out = |line: &str| lines.push(line.to_string());
        let result =
            run_wait_for_db("not a database url %%", &mut out, Duration::from_millis(1)).await;
        assert!(matches!(result, Err(BootError::BadDatabaseUrl(_))));
        assert!(lines.is_empty());
    }

    /// A down database changes nothing: the one-shot check always succeeds
    /// (F37-01 BUGS), so the command prints both lines and exits 0 without
    /// touching the network (a dead port answers nothing, instantly).
    #[tokio::test]
    async fn wait_for_db_is_one_shot_against_dead_port() {
        let mut lines = Vec::new();
        let mut out = |line: &str| lines.push(line.to_string());
        let attempts = run_wait_for_db(
            "postgresql://127.0.0.1:9/pidash_806_nonexistent",
            &mut out,
            Duration::from_millis(1),
        )
        .await
        .expect("one-shot check succeeds");
        assert_eq!(attempts, 1);
        assert_eq!(
            lines,
            vec!["Waiting for database...", "Database available!"]
        );
        // The unreachable retry line keeps Python's typo byte for byte.
        assert_eq!(WAIT_DB_RETRY, "Database unavailable, waititng 1 second...");
    }

    /// A down database is fatal (Python's uncaught `OperationalError`):
    /// no stdout at all, exit 1 via [`BootError::DatabaseUnavailable`].
    #[tokio::test]
    async fn wait_for_migrations_down_db_fails_without_output() {
        let mut lines = Vec::new();
        let mut out = |line: &str| lines.push(line.to_string());
        let result = run_wait_for_migrations(
            "postgresql://127.0.0.1:9/pidash_806_nonexistent",
            &mut out,
            Duration::from_millis(1),
            Some(2),
        )
        .await;
        assert!(matches!(result, Err(BootError::DatabaseUnavailable(_))));
        assert!(lines.is_empty());
    }

    /// The fail-fast payload: absent leaves in [`LEAF_MIGRATIONS`] order —
    /// a database migrated only to the pre-merge heads names exactly the
    /// two leaves it is missing.
    #[test]
    fn missing_migrations_lists_absent_leaves_in_order() {
        // Fresh database (migrator not run): every leaf is missing.
        assert_eq!(
            missing_migrations_from_applied(&applied_set(&[])),
            LEAF_MIGRATIONS.to_vec()
        );
        // Fully migrated: nothing missing.
        assert!(missing_migrations_from_applied(&applied_set(LEAF_MIGRATIONS)).is_empty());
        // Migrated only to the stale heads: exactly the two new leaves.
        let stale: Vec<(&str, &str)> = LEAF_MIGRATIONS
            .iter()
            .copied()
            .map(|(app, name)| {
                (
                    app,
                    match (app, name) {
                        ("db", _) => "0182_project_settings",
                        ("runner", _) => "0042_agentrun_work_type",
                        _ => name,
                    },
                )
            })
            .collect();
        assert_eq!(
            missing_migrations_from_applied(&applied_set(&stale)),
            vec![
                ("db", "0184_paused_state_is_hidden"),
                ("runner", "0044_agentrun_queue_columns"),
            ]
        );
    }

    /// A bad URL fails fast without probing (config error, before any output).
    #[tokio::test]
    async fn check_migrations_bad_url_fails_fast_without_probing() {
        let mut lines = Vec::new();
        let mut out = |line: &str| lines.push(line.to_string());
        let result = run_check_migrations("not a database url %%", &mut out).await;
        assert!(matches!(result, Err(BootError::BadDatabaseUrl(_))));
        assert!(lines.is_empty());
    }

    /// A down database is fatal with no stdout (the crash path, like the
    /// wait gate) — and, unlike the wait gate, it returns instead of
    /// looping: one probe, no sleep.
    #[tokio::test]
    async fn check_migrations_down_db_fails_without_output() {
        let mut lines = Vec::new();
        let mut out = |line: &str| lines.push(line.to_string());
        let result =
            run_check_migrations("postgresql://127.0.0.1:9/pidash_806_nonexistent", &mut out).await;
        assert!(matches!(result, Err(BootError::DatabaseUnavailable(_))));
        assert!(lines.is_empty());
    }

    #[tokio::test]
    async fn clear_cache_without_redis_url_fails() {
        assert_eq!(clear_cache(None, None).await, "Failed to clear cache");
        assert_eq!(
            clear_cache(Some(""), Some("k")).await,
            "Failed to clear cache"
        );
        assert_eq!(
            clear_cache(Some("not a url %%"), None).await,
            "Failed to clear cache"
        );
        assert_eq!(
            clear_cache(Some("redis://127.0.0.1:9/"), None).await,
            "Failed to clear cache"
        );
    }

    /// Live-redis round trip on a dedicated database number (the `check`
    /// CI job runs valkey on 6379, like the db-crate pubsub test): DEL
    /// removes exactly the versioned key, FLUSHDB empties the database.
    #[tokio::test]
    async fn clear_cache_key_and_full_clear_against_redis() {
        const URL: &str = "redis://127.0.0.1:6379/6";
        let client = redis::Client::open(URL).expect("redis test client");
        let mut connection = client
            .get_multiplexed_async_connection()
            .await
            .expect("redis reachable for the ops cache test");
        redis::cmd("FLUSHDB")
            .query_async::<()>(&mut connection)
            .await
            .expect("flush test db");
        redis::cmd("SET")
            .arg(":1:opstest")
            .arg("v")
            .query_async::<()>(&mut connection)
            .await
            .expect("prime key");
        redis::cmd("SET")
            .arg("unversioned")
            .arg("v")
            .query_async::<()>(&mut connection)
            .await
            .expect("prime key");

        assert_eq!(
            clear_cache(Some(URL), Some("opstest")).await,
            "Cache Cleared for key: opstest"
        );
        let gone: Option<String> = redis::cmd("GET")
            .arg(":1:opstest")
            .query_async(&mut connection)
            .await
            .expect("get after DEL");
        assert_eq!(gone, None);
        // The key-scoped delete leaves the rest of the database alone.
        let kept: Option<String> = redis::cmd("GET")
            .arg("unversioned")
            .query_async(&mut connection)
            .await
            .expect("get survivor");
        assert_eq!(kept.as_deref(), Some("v"));

        assert_eq!(clear_cache(Some(URL), None).await, "Cache Cleared");
        let keys: Vec<String> = redis::cmd("KEYS")
            .arg("*")
            .query_async(&mut connection)
            .await
            .expect("keys after FLUSHDB");
        assert!(keys.is_empty());
    }
}

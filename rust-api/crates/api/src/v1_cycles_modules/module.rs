//! Module handlers (D-20 handlers, PIDASHCONV-406).
//!
//! Ports `apps/api/pi_dash/api/views/module.py:76-1077` (5 view classes,
//! 7 wired routes) onto the merged D-20 foundation, registered by
//! [`routes`] at the seven `apps/api/pi_dash/api/urls/module.py:15-51`
//! paths.
//!
//! Layering (all foundation use is read-only): row SQL in
//! `pidash_db::v1_cycles_modules` (`module` models, `module_queries`
//! builders), read-choice + validation rules in
//! `pidash_services::v1_cycles_modules` (`module_shapes`,
//! `module_queries`), field lists + status values in
//! `pidash_types::v1_cycles_modules::module_shapes`, gate decisions in
//! `super::gates` over the F-06 kernel (`pidash_auth::permissions`),
//! task kwargs in `pidash_jobs::v1_cycles_modules::publish`. This module
//! owns the HTTP shell: API-key auth, the slug→UUID rewrite, permission
//! wiring, DRF field coercion, the write statements, the read-shape
//! rendering and the paginated envelope. The shell mirrors the merged
//! D-19 `v1_projects` handlers (PIDASHCONV-369/371), which duplicate it
//! per file rather than cross-importing.
//!
//! Request order (preserved, not redesigned): routing first (a bad-UUID
//! path param proxies to Django, whose resolver 404 precedes auth — the
//! `app_cycles` precedent), then API-key authentication, then the
//! slug→UUID rewrite (`api/views/base.py:51-98`, skipped for anonymous
//! callers so slugs cannot be probed via 404-vs-401), then
//! `check_permissions`, then the handler body.
//!
//! Ported bugs and deliberate warts (also listed in the PR):
//!
//! * The five grouped counts are `COUNT(DISTINCT "states"."group")`, so
//!   each renders 0 or 1, never a real count (db layer, FX-CYCMOD-05
//!   bug 1; live: 1 unstarted issue renders `unstarted_issues: 1`, a
//!   second would still render 1).
//! * The module-issues POST "move" path is dead: `str(module_issue.id)
//!   in issues` compares `str` against UUIDs and is always false
//!   (`views/module.py:684`), so every call is create-only and
//!   `updated_module_issues` is always `[]`. The loop is ported as its
//!   outcome (no updates), not its text.
//! * PATCH returns the *update-serializer* data (8 write fields, no `id`)
//!   instead of a re-serialised `ModuleSerializer`
//!   (`views/module.py:449`).
//! * POST external-dup answers the *clash row's* id while PATCH
//!   external-dup answers the *current module's* id (`:223` vs `:433`).
//! * `ModuleSerializer.to_representation` appends `members` after field
//!   filtering, so `?fields=name` still renders `members`
//!   (`serializers/module.py:203-206`); it also silently undoes
//!   `?expand=members` (the expanded list is overwritten with id
//!   strings).
//! * `?expand=<unknown>` overwrites the named key with `None`
//!   (`getattr(instance, f"{expand}_id", None)`); a map hit on a null FK
//!   renders `{}` (single-object `None` serialises empty).
//! * Instance `delete()` fires `soft_delete_related_objects` with
//!   `using=None` as a kwarg; queryset deletes do not fire it at all.
//! * `BaseModel.save` stamps `created_by` on create (leaving
//!   `updated_by` NULL) and `updated_by` on every later save, via CRUM.
//! * `validate()`'s `"Project not found"` branch is unreachable
//!   (`Project.objects.get` raises first); the gate 403s the missing
//!   project before the body runs anyway.
//! * The members rewrite and every default-ordered read use `-created_at`
//!   ordering, including the `str(queryset)` payload text.
//! * v1 `members` includes soft-deleted `ModuleMember` rows, as Django's
//!   unfiltered M2M read does (`serializers/module.py:203-206`,
//!   PIDASHCONV-1418).
//!
//! Fixture: `FX-CYCMOD-08`
//! (`rust-api/fixtures/v1_cycles_modules/handlers/module.golden.json`).
//!
//! Ported from `01a93e17216faea7bfc156b0f864cbbe420d1c52`.

use std::collections::BTreeMap;

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use chrono_tz::Tz;
use sea_orm::sea_query::{Expr, OnConflict, SelectStatement};
use sea_orm::{
    ColumnTrait, ConnectionTrait, DbBackend, DbErr, EntityTrait, FromQueryResult, JoinType,
    QueryFilter, QueryOrder, QuerySelect, QueryTrait, RelationTrait, Set,
};
use serde_json::Value;
use sqlx::PgPool;

use pidash_auth::permissions::project;
use pidash_db::entity::{
    api_tokens, dev_machine, estimate_points, file_assets, issue_assignees, issue_labels, issues,
    labels, machine_token, module_issues, module_members, modules, project_members, projects,
    states, users, workspace_members, workspaces,
};
use pidash_db::v1_cycles_modules::module_queries::{self as queries, TenantScope};

use crate::state::AppState;
use pidash_compat::datetime::{render_date_opt, render_datetime_opt, render_uuid, render_uuid_opt};
pub use pidash_compat::response::SERVER_ERROR_BODY;
use pidash_compat::response::{json_created, json_ok, no_content};

// ---------------------------------------------------------------------------
// Responses
// ---------------------------------------------------------------------------

/// Exact bytes of the DRF `NotAuthenticated` denial (anonymous on a guarded
/// endpoint: `APIKeyAuthentication.authenticate` returns `None`, so
/// `permission_denied` raises `NotAuthenticated`, not `PermissionDenied`).
pub const UNAUTHENTICATED_BODY: &str =
    r#"{"detail":"Authentication credentials were not provided."}"#;
/// `APIKeyAuthentication` failure (`api/middleware/api_authentication.py`):
/// every token rejection maps to this single 403 body.
pub const INVALID_TOKEN_BODY: &str = r#"{"detail":"Given API token is not valid"}"#;
/// `handle_exception`'s `ObjectDoesNotExist` branch
/// (`api/views/base.py:154-158`): `.get()` misses on detail/patch/delete/
/// archive/lookup paths.
pub const NOT_FOUND_BODY: &str = r#"{"error":"The requested resource does not exist."}"#;
/// DRF's `Http404` rendering with an explicit message: `Project.resolve`
/// misses raise `Http404("Project not found")`, which DRF's
/// `exception_handler` re-raises as `NotFound(*exc.args)`, so the message
/// survives instead of the `"Not found."` default
/// (`db/models/project.py:213-218`).
pub const PROJECT_NOT_FOUND_BODY: &str = r#"{"detail":"Project not found"}"#;
/// `handle_exception`'s Django-`ValidationError` branch
/// (`api/views/base.py:148-152`): invalid UUIDs inside `pk__in` lookups on
/// the module-issues POST path.
pub const INVALID_DETAIL_BODY: &str = r#"{"error":"Please provide valid detail"}"#;

/// Handler failure with its exact status + body.
#[derive(Debug)]
pub enum Denial {
    /// 401, DRF `NotAuthenticated` (no `X-Api-Key` header).
    Unauthorized,
    /// 403, invalid/expired/inactive API or machine token.
    InvalidToken,
    /// 403, the DRF-default `PermissionDenied` body (`ProjectEntityPermission`
    /// sets no `message`).
    Forbidden,
    /// 403 with an inline `{"error": ...}` body (the module DELETE
    /// creator-or-admin check answers its own message).
    ForbiddenError(String),
    /// 404, `ObjectDoesNotExist` branch.
    NotFound,
    /// 404, `{"detail":"Project not found"}` (identifier rewrite miss).
    ProjectNotFound,
    /// 400, `{"detail": ...}` lowercase (DRF `ParseError`: pagination, JSON).
    BadDetail(String),
    /// 415, `{"detail": ...}` lowercase (DRF `UnsupportedMediaType`: no
    /// parser for the request content type — PIDASHCONV-627).
    UnsupportedMediaType(String),
    /// 400, `{"error": ...}` (view-inline).
    BadError(String),
    /// 400, serializer `errors` dict (pre-rendered bytes, field order).
    FieldErrors(String),
    /// 409, `{"error": ...}` external-id clash (pre-rendered bytes).
    Conflict(String),
    /// 500, generic branch.
    ServerError,
    /// 500, the DRF renderer crashed encoding a top-level surrogate echo
    /// (the double fault escapes to wsgiref's plain 500 — exact bytes,
    /// `text/plain`, no JSON envelope; same arm as cycle's, PIDASHCONV-732).
    RendererCrash,
}

impl Denial {
    fn content_type(&self) -> &'static str {
        match self {
            Denial::RendererCrash => super::json::PLAIN_CRASH_CONTENT_TYPE,
            _ => "application/json",
        }
    }

    fn status_and_body(&self) -> (StatusCode, String) {
        match self {
            Denial::Unauthorized => (StatusCode::UNAUTHORIZED, UNAUTHENTICATED_BODY.to_owned()),
            Denial::InvalidToken => (StatusCode::FORBIDDEN, INVALID_TOKEN_BODY.to_owned()),
            Denial::Forbidden => (
                StatusCode::FORBIDDEN,
                super::gates::CLASS_DENIAL_BODY.to_owned(),
            ),
            Denial::ForbiddenError(message) => (
                StatusCode::FORBIDDEN,
                format!("{{\"error\":{}}}", json_string(message)),
            ),
            Denial::NotFound => (StatusCode::NOT_FOUND, NOT_FOUND_BODY.to_owned()),
            Denial::ProjectNotFound => (StatusCode::NOT_FOUND, PROJECT_NOT_FOUND_BODY.to_owned()),
            Denial::BadDetail(message) => (
                StatusCode::BAD_REQUEST,
                format!("{{\"detail\":{}}}", json_string(message)),
            ),
            Denial::UnsupportedMediaType(message) => (
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                format!("{{\"detail\":{}}}", json_string(message)),
            ),
            Denial::BadError(message) => (
                StatusCode::BAD_REQUEST,
                format!("{{\"error\":{}}}", json_string(message)),
            ),
            Denial::FieldErrors(body) => (StatusCode::BAD_REQUEST, body.clone()),
            Denial::Conflict(body) => (StatusCode::CONFLICT, body.clone()),
            Denial::ServerError => (
                StatusCode::INTERNAL_SERVER_ERROR,
                SERVER_ERROR_BODY.to_owned(),
            ),
            Denial::RendererCrash => (
                StatusCode::INTERNAL_SERVER_ERROR,
                super::json::PLAIN_CRASH_BODY.to_owned(),
            ),
        }
    }
}

impl IntoResponse for Denial {
    fn into_response(self) -> Response {
        let content_type = self.content_type();
        let (status, body) = self.status_and_body();
        Response::builder()
            .status(status)
            .header(axum::http::header::CONTENT_TYPE, content_type)
            .body(axum::body::Body::from(body))
            .expect("static denial response")
    }
}

fn json_string(value: &str) -> String {
    serde_json::to_string(value).expect("json string")
}

fn pool_of(state: &AppState) -> Result<PgPool, Denial> {
    state
        .pools()
        .map(|pools| pools.primary().clone())
        .ok_or(Denial::ServerError)
}

/// Map a database/driver failure to the generic 500 while logging the site
/// and error for operators (no secrets: messages never include tokens).
fn db_error<E: std::fmt::Display>(error: E, site: &str) -> Denial {
    tracing::warn!(%error, site, "v1_cycles_modules database failure");
    Denial::ServerError
}

/// Map a write-path database failure: SQLSTATE class 23 (integrity
/// constraint violation — FK, not-null, unique, check, exclusion) is
/// Django's `IntegrityError` → 400 `{"error":"The payload is not
/// valid"}` (`handle_exception`, `api/views/base.py:136-141`); anything
/// else (bad casts like `uuid_in`, driver faults) is the generic 500.
fn db_write_error(error: sqlx::Error, site: &str) -> Denial {
    let integrity = error
        .as_database_error()
        .and_then(|db| db.code())
        .is_some_and(|code| code.starts_with("23"));
    if integrity {
        tracing::warn!(%error, site, "v1_cycles_modules integrity failure");
        Denial::BadError("The payload is not valid".to_owned())
    } else {
        db_error(error, site)
    }
}

/// [`db_write_error`] for a SeaORM write: the driver error behind the
/// `DbErr` keeps its SQLSTATE, so the integrity mapping is unchanged.
fn orm_write_error(error: DbErr, site: &str) -> Denial {
    db_write_error(pidash_db::orm_tx::into_sqlx(error), site)
}

/// SeaORM over the request pool (a wrapper, no I/O).
fn orm(pool: &PgPool) -> sea_orm::DatabaseConnection {
    pidash_db::pool::sea_orm_connection(pool)
}

/// A row decoded by column name (SeaORM's `QueryResult`).
type Row = sea_orm::QueryResult;

/// Run a sea-query select (the db-layer builders) and keep every row.
async fn fetch_rows(pool: &PgPool, stmt: &SelectStatement, site: &str) -> Result<Vec<Row>, Denial> {
    orm(pool)
        .query_all(DbBackend::Postgres.build(stmt))
        .await
        .map_err(|error| db_error(error, site))
}

/// Run a sea-query select and keep its first row, if any.
async fn fetch_row(
    pool: &PgPool,
    stmt: &SelectStatement,
    site: &str,
) -> Result<Option<Row>, Denial> {
    orm(pool)
        .query_one(DbBackend::Postgres.build(stmt))
        .await
        .map_err(|error| db_error(error, site))
}

/// Run an entity select (`Entity::find()` keeps every column of the base
/// table under its plain name) and keep its first row, if any.
async fn fetch_entity_row<E: EntityTrait>(
    pool: &PgPool,
    select: sea_orm::Select<E>,
    site: &str,
) -> Result<Option<Row>, Denial> {
    orm(pool)
        .query_one(select.build(DbBackend::Postgres))
        .await
        .map_err(|error| db_error(error, site))
}

/// `ON CONFLICT DO NOTHING` insert columns for `module_members`
/// (`serializers/module.py:140-150`, `ignore_conflicts=True`).
fn members_on_conflict() -> OnConflict {
    OnConflict::new().do_nothing().to_owned()
}

// ---------------------------------------------------------------------------
// Cutover wiring
// ---------------------------------------------------------------------------

/// Route registration is the cutover granularity (the pilot `owned()`
/// pattern shared with the D-19 `v1_projects` family): the owned methods
/// serve from Rust, every other method on the path proxies to Django so its
/// 405-after-auth and metadata responses are preserved byte for byte.
fn owned(
    router: axum::routing::MethodRouter<AppState>,
    methods: &[&str],
) -> axum::routing::MethodRouter<AppState> {
    let mut router = router;
    for method in ["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"] {
        if !methods.contains(&method) {
            router = match method {
                "GET" => router.get(crate::edge::proxy),
                "POST" => router.post(crate::edge::proxy),
                "PUT" => router.put(crate::edge::proxy),
                "PATCH" => router.patch(crate::edge::proxy),
                "DELETE" => router.delete(crate::edge::proxy),
                "HEAD" => router.head(crate::edge::proxy),
                _ => router.options(crate::edge::proxy),
            };
        }
    }
    router
}

/// `.../modules/` owns GET+POST (`api/urls/module.py:15-20`).
pub fn owned_list(
    router: axum::routing::MethodRouter<AppState>,
) -> axum::routing::MethodRouter<AppState> {
    owned(router, &["GET", "POST"])
}

/// `.../modules/<pk>/` owns GET+PATCH+DELETE (`api/urls/module.py:21-25`).
pub fn owned_detail(
    router: axum::routing::MethodRouter<AppState>,
) -> axum::routing::MethodRouter<AppState> {
    owned(router, &["GET", "PATCH", "DELETE"])
}

/// `.../modules/<module_id>/module-issues/` owns GET+POST
/// (`api/urls/module.py:26-30`).
pub fn owned_issue_list(
    router: axum::routing::MethodRouter<AppState>,
) -> axum::routing::MethodRouter<AppState> {
    owned(router, &["GET", "POST"])
}

/// `.../module-issues/<issue_id>/` owns DELETE only
/// (`api/urls/module.py:31-35`): the view defines `get`
/// (`views/module.py:800`) but no route reaches it, so GET proxies to
/// Django and 405s after auth exactly as before.
pub fn owned_issue_detail(
    router: axum::routing::MethodRouter<AppState>,
) -> axum::routing::MethodRouter<AppState> {
    owned(router, &["DELETE"])
}

/// `.../modules/<pk>/archive/` owns POST (`api/urls/module.py:36-40`).
pub fn owned_archive(
    router: axum::routing::MethodRouter<AppState>,
) -> axum::routing::MethodRouter<AppState> {
    owned(router, &["POST"])
}

/// `.../archived-modules/` owns GET (`api/urls/module.py:41-45`).
pub fn owned_archived_list(
    router: axum::routing::MethodRouter<AppState>,
) -> axum::routing::MethodRouter<AppState> {
    owned(router, &["GET"])
}

/// `.../archived-modules/<pk>/unarchive/` owns DELETE
/// (`api/urls/module.py:46-50`).
pub fn owned_unarchive(
    router: axum::routing::MethodRouter<AppState>,
) -> axum::routing::MethodRouter<AppState> {
    owned(router, &["DELETE"])
}

// ---------------------------------------------------------------------------
// Query params
// ---------------------------------------------------------------------------

pub use pidash_compat::http::{fields_param, query_last, OneOrMany, QueryMap};

// ---------------------------------------------------------------------------
// Authentication
// ---------------------------------------------------------------------------

// The request preamble reads, on SeaORM. These mirror
// `v1_work_items::auth_reads` (same shapes and names) so the two can be
// folded together mechanically once both are on `main`.

/// The `api_tokens` columns the validator reads (`db/models/api.py:35-57`).
#[derive(Debug, Clone, PartialEq, FromQueryResult)]
struct ApiTokenLookup {
    token: String,
    is_active: bool,
    expired_at: Option<chrono::DateTime<chrono::Utc>>,
    user_id: uuid::Uuid,
}

/// The live `api_tokens` row with exactly this token (`deleted_at IS
/// NULL`, the `SoftDeletionManager` scope, `db/mixins.py:56-66`: a
/// soft-deleted token 403s instead of authenticating). `is_active` /
/// `expired_at` are judged by `pidash_auth::token::validate_api_token`.
async fn live_api_token<C: ConnectionTrait>(
    db: &C,
    presented: &str,
) -> Result<Option<ApiTokenLookup>, DbErr> {
    api_tokens::Entity::find()
        .select_only()
        .columns([
            api_tokens::Column::Token,
            api_tokens::Column::IsActive,
            api_tokens::Column::ExpiredAt,
            api_tokens::Column::UserId,
        ])
        .filter(api_tokens::Column::Token.eq(presented))
        .filter(api_tokens::Column::DeletedAt.is_null())
        .into_model::<ApiTokenLookup>()
        .one(db)
        .await
}

/// A `machine_token` row by hash plus the revocation bit of its device.
#[derive(Debug, Clone, PartialEq, FromQueryResult)]
struct MachineTokenLookup {
    token_hash: String,
    user_id: uuid::Uuid,
    dev_machine_id: Option<uuid::Uuid>,
    workspace_id: uuid::Uuid,
    revoked_at: Option<chrono::DateTime<chrono::Utc>>,
    /// 60-day idle expiry (#2910); `None` never expires.
    expires_at: Option<chrono::DateTime<chrono::Utc>>,
    /// `dev_machine.revoked_at IS NOT NULL` over the LEFT JOIN: `false`
    /// when the token has no device.
    dev_revoked: Option<bool>,
}

/// `MachineToken` by `token_hash`, LEFT JOIN `dev_machine` for its
/// revocation (`api_authentication.py:47-70`). No liveness scope: the
/// table has no soft delete.
async fn machine_token_with_device<C: ConnectionTrait>(
    db: &C,
    token_hash: &str,
) -> Result<Option<MachineTokenLookup>, DbErr> {
    machine_token::Entity::find()
        .select_only()
        .columns([
            machine_token::Column::TokenHash,
            machine_token::Column::UserId,
            machine_token::Column::DevMachineId,
            machine_token::Column::WorkspaceId,
            machine_token::Column::RevokedAt,
            machine_token::Column::ExpiresAt,
        ])
        .column_as(
            Expr::col((dev_machine::Entity, dev_machine::Column::RevokedAt)).is_not_null(),
            "dev_revoked",
        )
        .join(
            JoinType::LeftJoin,
            machine_token::Entity::belongs_to(dev_machine::Entity)
                .from(machine_token::Column::DevMachineId)
                .to(dev_machine::Column::Id)
                .into(),
        )
        .filter(machine_token::Column::TokenHash.eq(token_hash))
        .into_model::<MachineTokenLookup>()
        .one(db)
        .await
}

/// `is_workspace_member(user, workspace_id)` (`core/permissions.py:28`):
/// an active, live `workspace_members` row.
async fn is_active_workspace_member<C: ConnectionTrait>(
    db: &C,
    workspace_id: uuid::Uuid,
    user_id: uuid::Uuid,
) -> Result<bool, DbErr> {
    let hit: Option<uuid::Uuid> = workspace_members::Entity::find()
        .select_only()
        .column(workspace_members::Column::Id)
        .filter(workspace_members::Column::WorkspaceId.eq(workspace_id))
        .filter(workspace_members::Column::MemberId.eq(user_id))
        .filter(workspace_members::Column::IsActive.eq(true))
        .filter(workspace_members::Column::DeletedAt.is_null())
        .limit(1)
        .into_tuple()
        .one(db)
        .await?;
    Ok(hit.is_some())
}

/// The stored `users.user_timezone` name, unparsed (`None` when the user
/// row is missing).
async fn user_timezone<C: ConnectionTrait>(
    db: &C,
    user_id: uuid::Uuid,
) -> Result<Option<String>, DbErr> {
    users::Entity::find()
        .select_only()
        .column(users::Column::UserTimezone)
        .filter(users::Column::Id.eq(user_id))
        .into_tuple()
        .one(db)
        .await
}

/// The workspace id for a slug. No liveness predicate (the old read had
/// none either): an unknown slug is `None`, and every gate then denies.
async fn workspace_id_by_slug<C: ConnectionTrait>(
    db: &C,
    slug: &str,
) -> Result<Option<uuid::Uuid>, DbErr> {
    workspaces::Entity::find()
        .select_only()
        .column(workspaces::Column::Id)
        .filter(workspaces::Column::Slug.eq(slug))
        .into_tuple()
        .one(db)
        .await
}

/// The roles of the user's active, live `project_members` rows on the
/// project, workspace-scoped (`app/permissions/project.py:85-116`).
async fn project_member_roles<C: ConnectionTrait>(
    db: &C,
    workspace_id: uuid::Uuid,
    user_id: uuid::Uuid,
    project_id: uuid::Uuid,
) -> Result<Vec<i16>, DbErr> {
    project_members::Entity::find()
        .select_only()
        .column(project_members::Column::Role)
        .filter(project_members::Column::WorkspaceId.eq(workspace_id))
        .filter(project_members::Column::MemberId.eq(user_id))
        .filter(project_members::Column::ProjectId.eq(project_id))
        .filter(project_members::Column::IsActive.eq(true))
        .filter(project_members::Column::DeletedAt.is_null())
        .into_tuple()
        .all(db)
        .await
}

/// The `file_assets` columns `asset_url` resolves on.
#[derive(Debug, Clone, PartialEq, FromQueryResult)]
struct FileAssetLookup {
    entity_type: Option<String>,
    workspace_id: Option<uuid::Uuid>,
    project_id: Option<uuid::Uuid>,
    issue_id: Option<uuid::Uuid>,
}

/// Gate-table path keys (`super::gates::MATRIX`): the route shapes the
/// permission layer matches on.
pub const PATH_MODULES: &str = "workspaces/<slug>/projects/<id>/modules/";
pub const PATH_MODULE_DETAIL: &str = "workspaces/<slug>/projects/<id>/modules/<uuid>/";
pub const PATH_MODULE_ISSUES: &str =
    "workspaces/<slug>/projects/<id>/modules/<uuid>/module-issues/";
pub const PATH_MODULE_ISSUE_DETAIL: &str =
    "workspaces/<slug>/projects/<id>/modules/<uuid>/module-issues/<uuid>/";
pub const PATH_MODULE_ARCHIVE: &str = "workspaces/<slug>/projects/<id>/modules/<uuid>/archive/";
pub const PATH_ARCHIVED_LIST: &str = "workspaces/<slug>/projects/<id>/archived-modules/";
pub const PATH_MODULE_UNARCHIVE: &str =
    "workspaces/<slug>/projects/<id>/archived-modules/<uuid>/unarchive/";

/// The authenticated actor: user id plus the RAW stored time-zone name.
/// The zone is NOT parsed here — `TimezoneMixin.initial`
/// (`api/views/base.py:43-48`) calls `super().initial()`
/// (auth + permissions) first and only then activates the zone, so a
/// denying gate answers 403 even when the stored zone is unknown (which
/// 400s only for survivors, via [`activate_timezone`]).
pub struct Actor {
    pub id: uuid::Uuid,
    pub timezone: Option<String>,
}

/// `APIKeyAuthentication` (`api/middleware/api_authentication.py:19-88`):
/// the `X-Api-Key` header carries either an `api_tokens` token or an
/// `mt_`-prefixed machine token. No header means anonymous (`authenticate`
/// returns `None`); the permission layer then 401s before any view code.
pub async fn actor(pool: &PgPool, headers: &HeaderMap, secret_key: &[u8]) -> Result<Actor, Denial> {
    let raw = headers
        .get(pidash_auth::token::API_KEY_HEADER)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if raw.is_empty() {
        return Err(Denial::Unauthorized);
    }
    let user_id = match pidash_auth::token::classify_token(raw) {
        None => return Err(Denial::Unauthorized),
        Some(pidash_auth::token::TokenKind::Api) => resolve_api_token(pool, raw).await?,
        Some(pidash_auth::token::TokenKind::Machine) => {
            resolve_machine_token(pool, raw, secret_key).await?
        }
    };
    let timezone = load_timezone_name(pool, &user_id).await?;
    // `api_tokens.last_used` is stamped on every validated call
    // (`api_authentication.py:41-44`); machine tokens stamp `last_used_at`.
    // Best-effort: a failed stamp must not fail the request.
    if !raw.starts_with(pidash_auth::token::MACHINE_TOKEN_PREFIX) {
        let _ = pidash_services::domain::tokens::touch_api_token_last_used_by_token(
            &pidash_db::pool::sea_orm_connection(pool),
            raw,
        )
        .await;
    }
    // The token loggers stamp this id on the `process_logs` payload
    // (Django reads `request.user` post-view; PIDASHCONV-937).
    crate::middleware::publish_logger_user_id(&user_id.to_string());
    Ok(Actor {
        id: user_id,
        timezone,
    })
}

/// The `api_tokens` columns the validator reads (`db/models/api.py:35-57`).
/// The `deleted_at IS NULL` conjunct is the `SoftDeletionManager` scope
/// (`db/mixins.py:56-66`): `APIToken.objects` never sees soft-deleted
/// rows, so a soft-deleted token 403s instead of authenticating.
async fn resolve_api_token(pool: &PgPool, presented: &str) -> Result<uuid::Uuid, Denial> {
    let row = live_api_token(&orm(pool), presented)
        .await
        .map_err(|error| db_error(error, "api-token-lookup"))?;
    let Some(ApiTokenLookup {
        token,
        is_active,
        expired_at,
        user_id,
    }) = row
    else {
        return Err(Denial::InvalidToken);
    };
    let now_unix = chrono::Utc::now().timestamp();
    let row = pidash_auth::token::ApiTokenRow {
        token,
        is_active,
        expired_at_unix: expired_at.map(|dt| dt.timestamp()),
    };
    pidash_auth::token::validate_api_token(Some(&row), presented, now_unix)
        .map_err(|_| Denial::InvalidToken)?;
    if !pidash_services::read::is_user_active(pool, user_id)
        .await
        .map_err(|error| db_error(&error, error.site()))?
    {
        return Err(Denial::InvalidToken);
    }
    Ok(user_id)
}

/// The machine-token path (`api_authentication.py:47-70`, table
/// `machine_token`): HMAC lookup, revoke checks, dev-machine check, then
/// the workspace-membership check (revoke-then-deny like Python).
async fn resolve_machine_token(
    pool: &PgPool,
    presented: &str,
    secret_key: &[u8],
) -> Result<uuid::Uuid, Denial> {
    let presented_hash = pidash_auth::token::hash_token(presented, secret_key);
    let db = orm(pool);
    let row = machine_token_with_device(&db, &presented_hash)
        .await
        .map_err(|error| db_error(error, "machine-token-lookup"))?;
    let Some(MachineTokenLookup {
        token_hash,
        user_id,
        dev_machine_id: _,
        workspace_id,
        revoked_at,
        expires_at,
        dev_revoked,
    }) = row
    else {
        return Err(Denial::InvalidToken);
    };
    let static_row = pidash_auth::token::MachineTokenRow {
        token_hash,
        revoked_at_unix: revoked_at.map(|dt| dt.timestamp()),
        dev_machine_revoked: dev_revoked.unwrap_or(false),
        expires_at_unix: expires_at.map(|dt| dt.timestamp()),
    };
    // Hash match is implied by the lookup; the kernel still checks the
    // revocation arms.
    pidash_auth::token::validate_machine_token_static(
        Some(&static_row),
        &presented_hash,
        chrono::Utc::now().timestamp(),
    )
    .map_err(|_| Denial::InvalidToken)?;
    if !pidash_services::read::is_user_active(pool, user_id)
        .await
        .map_err(|error| db_error(&error, error.site()))?
    {
        return Err(Denial::InvalidToken);
    }
    // `is_workspace_member(user, workspace_id)` (`core/permissions.py:28`);
    // a `false` revokes the token, then denies.
    let member = is_active_workspace_member(&db, workspace_id, user_id)
        .await
        .map_err(|error| db_error(error, "machine-token-member"))?;
    if !member {
        // `revoke()` stamps `revoked_at` only (`runner/models.py:865-869`);
        // `last_used_at` is stamped on success only.
        let _ = pidash_services::domain::tokens::revoke_machine_token_by_hash(
            &pidash_db::pool::sea_orm_connection(pool),
            &presented_hash,
        )
        .await;
        return Err(Denial::InvalidToken);
    }
    let _ = pidash_services::domain::tokens::touch_machine_token_last_used_by_hash(
        &pidash_db::pool::sea_orm_connection(pool),
        &presented_hash,
    )
    .await;
    Ok(user_id)
}

/// The request time zone (`TimezoneMixin.initial`): the user's stored zone
/// name, loaded but NOT parsed — parsing happens after the gate in
/// [`activate_timezone`].
async fn load_timezone_name(pool: &PgPool, user_id: &uuid::Uuid) -> Result<Option<String>, Denial> {
    user_timezone(&orm(pool), *user_id)
        .await
        .map_err(|error| db_error(error, "request-timezone"))
}

/// Activate the actor's rendering timezone (`TimezoneMixin.initial` runs
/// after `super().initial()`). A missing zone defaults to UTC; an unknown
/// zone name 400s: `zoneinfo.ZoneInfo` raises `ZoneInfoNotFoundError`,
/// which subclasses `KeyError`, so `handle_exception` answers the
/// `KeyError` branch (`api/views/base.py:160-164`). An EMPTY zone 500s:
/// `ZoneInfo('')` raises `ValueError` (not `KeyError`), which falls
/// through to the generic 500 (`api/views/base.py:166-171`).
fn activate_timezone(timezone: Option<&str>) -> Result<Tz, Denial> {
    match timezone {
        None => Ok(chrono_tz::UTC),
        Some("") => Err(Denial::ServerError),
        Some(zone) => zone
            .parse()
            .map_err(|_| Denial::BadError("The required key does not exist.".to_owned())),
    }
}

// ---------------------------------------------------------------------------
// Identifier rewrite + permissions
// ---------------------------------------------------------------------------

/// Python `str.strip()` membership (`db/models/project.py:210`): Rust
/// `White_Space` plus U+001C-U+001F (verified by exhaustively diffing
/// `str.strip` against `char::is_whitespace` over all code points —
/// those four are the only differences).
fn is_py_strip_ws(ch: char) -> bool {
    ch.is_whitespace() || matches!(ch, '\u{1c}'..='\u{1f}')
}

/// Normalize a non-UUID identifier for the equality lookup
/// (`db/models/project.py:210`): `str(value).strip().upper()`.
fn normalize_resolve_identifier(raw: &str) -> String {
    raw.trim_matches(is_py_strip_ws).to_uppercase()
}

/// `_rewrite_project_kwarg` (`api/views/base.py:51-98`): a slug-or-UUID
/// `project_id` becomes the canonical project UUID before permission
/// checks. UUID-looking input passes through unverified (the view body
/// 404/403s it as before); identifier misses answer the
/// `{"detail":"Project not found"}` 404. The `pk`-rewrite arm only fires
/// for the `project` URL name, so module `pk` params never rewrite.
pub async fn rewrite_project_id(
    pool: &PgPool,
    workspace_slug: &str,
    raw: &str,
) -> Result<uuid::Uuid, Denial> {
    // `uuid.UUID(str(raw))` accepts hyphenated, plain-hex, braced and
    // `urn:uuid:` forms; `parse_str` accepts the same set.
    if let Ok(id) = raw.parse::<uuid::Uuid>() {
        return Ok(id);
    }
    // `Project.resolve` (`db/models/project.py:192-219`): upper-cased
    // identifier match on the live row, else `Http404("Project not found")`.
    let identifier = normalize_resolve_identifier(raw);
    let row: Option<uuid::Uuid> = projects::Entity::find()
        .select_only()
        .column(projects::Column::Id)
        .join(JoinType::InnerJoin, projects::Relation::Workspaces.def())
        .filter(workspaces::Column::Slug.eq(workspace_slug))
        .filter(projects::Column::Identifier.eq(identifier))
        .filter(projects::Column::DeletedAt.is_null())
        .into_tuple()
        .one(&orm(pool))
        .await
        .map_err(|error| db_error(error, "rewrite-project"))?;
    row.ok_or(Denial::ProjectNotFound)
}

/// Fetch the `ProjectEntityPermission` facts exactly as the guard filters
/// them (`app/permissions/project.py:85-116`): project membership (any
/// role, active, workspace-scoped) for safe methods, ADMIN/MEMBER-only for
/// writes. `role` is `smallint`: sqlx does not widen `INT2` into `i32` on
/// decode, so read `i16` and compare as integers (same hazard as the
/// `member_role` fix in PIDASHCONV-478).
pub async fn project_entity_facts(
    pool: &PgPool,
    workspace_id: &uuid::Uuid,
    workspace_slug: &str,
    user_id: &uuid::Uuid,
    project_id: &uuid::Uuid,
) -> Result<project::ProjectFacts, Denial> {
    let roles = project_member_roles(&orm(pool), *workspace_id, *user_id, *project_id)
        .await
        .map_err(|error| db_error(error, "entity-facts"))?;
    Ok(project::ProjectFacts {
        workspace: pidash_types::WorkspaceId::from(workspace_slug.to_owned()),
        project_id: pidash_types::ProjectId::from(project_id.to_string()),
        authenticated: true,
        is_workspace_member: true,
        has_workspace_admin_or_member: false,
        is_workspace_admin: false,
        is_project_member: !roles.is_empty(),
        is_project_admin: roles.contains(&20),
        has_project_admin_or_member: roles.iter().any(|r| *r == 20 || *r == 15),
        has_identifier_membership: false,
        // No D-20 view defines `project_identifier`, so the kernel's
        // identifier branch is dead here (gates FX-CYCMOD-06).
        has_project_identifier: false,
    })
}

/// Check the `ProjectEntityPermission` gate for one route+method through
/// `super::gates`; deny with the class body on failure.
pub async fn require_gate(
    pool: &PgPool,
    workspace_id: &uuid::Uuid,
    workspace_slug: &str,
    user_id: &uuid::Uuid,
    project_id: &uuid::Uuid,
    method: &str,
    path: &str,
) -> Result<(), Denial> {
    let row = super::gates::gate_for(method, path).ok_or(Denial::ServerError)?;
    let facts =
        project_entity_facts(pool, workspace_id, workspace_slug, user_id, project_id).await?;
    let scope = super::gates::tenant_context(workspace_slug);
    if super::gates::decide(&row.gate, method, &scope, &facts) {
        Ok(())
    } else {
        Err(Denial::Forbidden)
    }
}

// ---------------------------------------------------------------------------
// Shared handler plumbing
// ---------------------------------------------------------------------------

/// Request preamble: pool, actor and optional workspace id. An unknown slug
/// yields `None`: every gate then denies 403, exactly like the
/// slug-filtered membership checks missing in Python.
pub struct Preamble {
    pub pool: PgPool,
    pub actor: Actor,
    pub workspace_id: Option<uuid::Uuid>,
}

pub async fn preamble(
    state: &AppState,
    headers: &HeaderMap,
    slug: &str,
) -> Result<Preamble, Denial> {
    // Anonymous callers 401 before any pool or database access
    // (`APIKeyAuthentication.authenticate` returns `None` without a key).
    if headers
        .get(pidash_auth::token::API_KEY_HEADER)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .is_empty()
    {
        return Err(Denial::Unauthorized);
    }
    let pool = pool_of(state)?;
    let actor = actor(&pool, headers, state.settings().secret_key.as_bytes()).await?;
    let workspace_id = workspace_id_by_slug(&orm(&pool), slug)
        .await
        .map_err(|_| Denial::ServerError)?;
    Ok(Preamble {
        pool,
        actor,
        workspace_id,
    })
}

/// `base_host(request, is_app=True)` (`utils/host.py:17-67`): the app
/// origin for task kwargs, never the inbound host.
pub fn app_origin(state: &AppState) -> String {
    let urls = &state.settings().urls;
    if let Some(url) = urls.app_base_url.as_deref().filter(|s| !s.is_empty()) {
        return url.to_owned();
    }
    if let Some(url) = urls.web_url.as_deref().filter(|s| !s.is_empty()) {
        return url.to_owned();
    }
    "http://localhost".to_owned()
}

/// `web_base_url()` (`utils/host.py:70-86`): `WEB_URL` first, then
/// `APP_BASE_URL` (the opposite order from `base_host(is_app=True)`),
/// trailing slash stripped; `None` when neither is configured, in which
/// case callers omit the URL field rather than emitting a wrong one.
pub fn web_base_url(state: &AppState) -> Option<String> {
    let base = state
        .settings()
        .urls
        .web_url
        .clone()
        .or_else(|| state.settings().urls.app_base_url.clone())?;
    if base.is_empty() {
        return None;
    }
    Some(base.trim_end_matches('/').to_owned())
}

/// Best-effort post-commit task fan-out (the `.delay()` calls): without a
/// queue table the response still stands (same precedent as the D-19
/// project handlers). Python publishes to RabbitMQ outside any request
/// transaction, so best-effort-after-write is the faithful port.
pub async fn enqueue_best_effort(pool: &PgPool, job: &pidash_jobs::queue::NewJob) {
    if let Err(error) = pidash_jobs::queue::enqueue(pool, job).await {
        tracing::warn!(%error, task = job.task.as_str(), "task enqueue failed; response stands");
    }
}

/// Soft-delete fan-out (`db/mixins.py:72-78`): instance `delete()` stamps
/// `deleted_at` + `save()` (so `updated_at`/`updated_by` move) and enqueues
/// `soft_delete_related_objects(app_label, model_name, pk, using=None)` —
/// `using` as a null kwarg, exactly as Python's
/// `.delay(label, name, pk, using=using)` call sends it.
pub async fn enqueue_soft_delete(pool: &PgPool, model: &str, pk: &uuid::Uuid) {
    let mut kwargs = serde_json::Map::with_capacity(1);
    kwargs.insert("using".to_owned(), Value::Null);
    let job = pidash_jobs::queue::NewJob::new(
        pidash_jobs::tasks_cleanup::deletion::SOFT_DELETE_TASK,
        Value::Array(vec![
            Value::String("db".to_owned()),
            Value::String(model.to_owned()),
            Value::String(pk.to_string()),
        ]),
        Value::Object(kwargs),
    );
    enqueue_best_effort(pool, &job).await;
}

/// Truncate a timestamp to microseconds: Postgres `timestamptz` stores
/// micros, and Django's `timezone.now()` is microsecond-precise, so the
/// inserted value and every payload rendering of it agree.
pub fn micros_now() -> chrono::DateTime<chrono::Utc> {
    let now = chrono::Utc::now();
    now - chrono::Duration::nanoseconds(now.timestamp_subsec_nanos() as i64 % 1000)
}

// ---------------------------------------------------------------------------
// Row decoding + rendering primitives
// ---------------------------------------------------------------------------

fn row_uuid(row: &Row, column: &str, site: &str) -> Result<uuid::Uuid, Denial> {
    row.try_get::<uuid::Uuid>("", column)
        .map_err(|error| db_error(error, site))
}

fn row_uuid_opt(row: &Row, column: &str, site: &str) -> Result<Option<uuid::Uuid>, Denial> {
    row.try_get::<Option<uuid::Uuid>>("", column)
        .map_err(|error| db_error(error, site))
}

fn row_string(row: &Row, column: &str, site: &str) -> Result<String, Denial> {
    row.try_get::<String>("", column)
        .map_err(|error| db_error(error, site))
}

fn row_string_opt(row: &Row, column: &str, site: &str) -> Result<Option<String>, Denial> {
    row.try_get::<Option<String>>("", column)
        .map_err(|error| db_error(error, site))
}

fn row_datetime(
    row: &Row,
    column: &str,
    site: &str,
) -> Result<chrono::DateTime<chrono::Utc>, Denial> {
    row.try_get::<chrono::DateTime<chrono::Utc>>("", column)
        .map_err(|error| db_error(error, site))
}

fn row_datetime_opt(
    row: &Row,
    column: &str,
    site: &str,
) -> Result<Option<chrono::DateTime<chrono::Utc>>, Denial> {
    row.try_get::<Option<chrono::DateTime<chrono::Utc>>>("", column)
        .map_err(|error| db_error(error, site))
}

fn row_date_opt(row: &Row, column: &str, site: &str) -> Result<Option<chrono::NaiveDate>, Denial> {
    row.try_get::<Option<chrono::NaiveDate>>("", column)
        .map_err(|error| db_error(error, site))
}

fn row_i64(row: &Row, column: &str, site: &str) -> Result<i64, Denial> {
    row.try_get::<i64>("", column)
        .map_err(|error| db_error(error, site))
}

fn row_i32_opt(row: &Row, column: &str, site: &str) -> Result<Option<i32>, Denial> {
    row.try_get::<Option<i32>>("", column)
        .map_err(|error| db_error(error, site))
}

fn row_json(row: &Row, column: &str, site: &str) -> Result<Value, Denial> {
    row.try_get::<Value>("", column)
        .map_err(|error| db_error(error, site))
}

fn row_json_opt(row: &Row, column: &str, site: &str) -> Result<Option<Value>, Denial> {
    row.try_get::<Option<Value>>("", column)
        .map_err(|error| db_error(error, site))
}

/// `sort_order` is a `FloatField` (`float8`): decode `f64` and render with
/// `.0` for integral values exactly like Python's `repr(float)`.
fn render_f64(value: f64) -> Value {
    serde_json::Number::from_f64(value).map_or(Value::Null, Value::Number)
}

fn render_string_opt(value: &Option<String>) -> Value {
    value
        .as_ref()
        .map_or(Value::Null, |v| Value::String(v.clone()))
}

// ---------------------------------------------------------------------------
// Module read shape
// ---------------------------------------------------------------------------

/// `ModuleSerializer` wire order (verified against live Django):
/// DRF's `get_default_field_names` (declared fields, then concrete
/// non-relational fields in model order, then forward relations in model
/// order), with `members` appended by `to_representation`
/// (`serializers/module.py:203-206`). The six metric keys are present only
/// when the instance carries the list annotations.
pub const MODULE_READ_ORDER: [&str; 29] = [
    "id",
    "total_issues",
    "cancelled_issues",
    "completed_issues",
    "started_issues",
    "unstarted_issues",
    "backlog_issues",
    "created_at",
    "updated_at",
    "deleted_at",
    "name",
    "description",
    "description_text",
    "description_html",
    "start_date",
    "target_date",
    "status",
    "view_props",
    "sort_order",
    "external_source",
    "external_id",
    "archived_at",
    "logo_props",
    "created_by",
    "updated_by",
    "project",
    "workspace",
    "lead",
    "members",
];

/// The six annotation values of a list/detail/archived row, in wire order.
/// Each grouped count is `COUNT(DISTINCT "states"."group")` (0 or 1, never
/// a real count — the ported aggregation bug).
#[derive(Debug, Clone, Copy)]
pub struct ModuleAnnotations {
    pub total: i64,
    pub cancelled: i64,
    pub completed: i64,
    pub started: i64,
    pub unstarted: i64,
    pub backlog: i64,
}

/// Decoded module row: the 24 `module::Module::COLUMNS` plus optional list
/// annotations (`None` for bare re-reads, whose missing attributes DRF
/// skips per field).
#[derive(Debug, Clone)]
pub struct ModuleDetail {
    pub id: uuid::Uuid,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub updated_at: chrono::DateTime<chrono::Utc>,
    pub created_by: Option<uuid::Uuid>,
    pub updated_by: Option<uuid::Uuid>,
    pub deleted_at: Option<chrono::DateTime<chrono::Utc>>,
    pub project_id: uuid::Uuid,
    pub workspace_id: uuid::Uuid,
    pub name: String,
    pub description: String,
    pub description_text: Option<Value>,
    pub description_html: Option<Value>,
    pub start_date: Option<chrono::NaiveDate>,
    pub target_date: Option<chrono::NaiveDate>,
    pub status: String,
    pub lead_id: Option<uuid::Uuid>,
    pub view_props: Value,
    pub sort_order: f64,
    pub external_source: Option<String>,
    pub external_id: Option<String>,
    pub archived_at: Option<chrono::DateTime<chrono::Utc>>,
    pub logo_props: Value,
    pub annotations: Option<ModuleAnnotations>,
}

impl ModuleDetail {
    pub fn decode(row: &Row, site: &str) -> Result<Self, Denial> {
        Ok(ModuleDetail {
            id: row_uuid(row, "id", site)?,
            created_at: row_datetime(row, "created_at", site)?,
            updated_at: row_datetime(row, "updated_at", site)?,
            created_by: row_uuid_opt(row, "created_by_id", site)?,
            updated_by: row_uuid_opt(row, "updated_by_id", site)?,
            deleted_at: row_datetime_opt(row, "deleted_at", site)?,
            project_id: row_uuid(row, "project_id", site)?,
            workspace_id: row_uuid(row, "workspace_id", site)?,
            name: row_string(row, "name", site)?,
            description: row_string(row, "description", site)?,
            description_text: row_json_opt(row, "description_text", site)?,
            description_html: row_json_opt(row, "description_html", site)?,
            start_date: row_date_opt(row, "start_date", site)?,
            target_date: row_date_opt(row, "target_date", site)?,
            status: row_string(row, "status", site)?,
            lead_id: row_uuid_opt(row, "lead_id", site)?,
            view_props: row_json(row, "view_props", site)?,
            sort_order: row
                .try_get::<f64>("", "sort_order")
                .map_err(|error| db_error(error, site))?,
            external_source: row_string_opt(row, "external_source", site)?,
            external_id: row_string_opt(row, "external_id", site)?,
            archived_at: row_datetime_opt(row, "archived_at", site)?,
            logo_props: row_json(row, "logo_props", site)?,
            annotations: None,
        })
    }

    pub fn with_list_annotations(mut self, row: &Row, site: &str) -> Result<Self, Denial> {
        self.annotations = Some(ModuleAnnotations {
            total: row_i64(row, "total_issues", site)?,
            cancelled: row_i64(row, "cancelled_issues", site)?,
            completed: row_i64(row, "completed_issues", site)?,
            started: row_i64(row, "started_issues", site)?,
            unstarted: row_i64(row, "unstarted_issues", site)?,
            backlog: row_i64(row, "backlog_issues", site)?,
        });
        Ok(self)
    }

    /// Build a list row from the shared module-list loader's typed row.
    pub fn from_list_row(row: &pidash_services::read::module_list::ModuleListRow) -> Self {
        ModuleDetail {
            id: row.id,
            created_at: row.created_at,
            updated_at: row.updated_at,
            created_by: row.created_by_id,
            updated_by: row.updated_by_id,
            deleted_at: row.deleted_at,
            project_id: row.project_id,
            workspace_id: row.workspace_id,
            name: row.name.clone(),
            description: row.description.clone(),
            description_text: row.description_text.clone(),
            description_html: row.description_html.clone(),
            start_date: row.start_date,
            target_date: row.target_date,
            status: row.status.clone(),
            lead_id: row.lead_id,
            view_props: row.view_props.clone(),
            sort_order: row.sort_order,
            external_source: row.external_source.clone(),
            external_id: row.external_id.clone(),
            archived_at: row.archived_at,
            logo_props: row.logo_props.clone(),
            annotations: Some(ModuleAnnotations {
                total: row.total_issues,
                cancelled: row.cancelled_issues,
                completed: row.completed_issues,
                started: row.started_issues,
                unstarted: row.unstarted_issues,
                backlog: row.backlog_issues,
            }),
        }
    }
}

/// Render one module in `ModuleSerializer` wire order
/// (`serializers/module.py:172-206`). `members` is always appended, even
/// under `?fields=` (the `to_representation` quirk); `?expand=` applies to
/// the filtered keys before `members` is appended, so `expand=members` is
/// silently undone (verified live).
#[allow(clippy::too_many_arguments)]
pub async fn render_module(
    pool: &PgPool,
    detail: &ModuleDetail,
    members: &[uuid::Uuid],
    timezone: &Tz,
    fields: Option<&[String]>,
    expand: Option<&[String]>,
) -> Result<Value, Denial> {
    let mut map = build_module_map(detail, timezone, fields);
    // `BaseSerializer._expand_fields` (`serializers/base.py:130-143`):
    // expand runs on the filtered keys, before `members` is appended.
    if let Some(expand) = expand {
        apply_module_expand(pool, detail, &mut map, expand).await?;
    }
    insert_module_members(&mut map, members);
    Ok(Value::Object(map))
}

/// Render one list row loaded by the shared `module.list` operation. The
/// row carries the same base columns, list annotations and member ids as
/// the handler read; `?expand=` resolves through the operation's typed
/// expansion loader instead of handler-side queries.
pub async fn render_module_list_row(
    deps: &pidash_services::operations::deps::Deps,
    row: &pidash_services::read::module_list::ModuleListRow,
    timezone: &Tz,
    fields: Option<&[String]>,
    expand: Option<&[String]>,
) -> Result<Value, Denial> {
    use pidash_services::operations::module::list as module_list;
    use pidash_services::read::module_expand::ModuleExpandNeed;

    let detail = ModuleDetail::from_list_row(row);
    let mut map = build_module_map(&detail, timezone, fields);
    if let Some(expand) = expand {
        let mut need = ModuleExpandNeed::default();
        for name in expand {
            if !map.contains_key(name.as_str()) {
                continue;
            }
            match name.as_str() {
                "project" => need.project = true,
                "workspace" => need.workspace = true,
                "created_by" => need.created_by = true,
                "updated_by" => need.updated_by = true,
                _ => {}
            }
        }
        let rows = module_list::load_expansions(deps, row, need)
            .await
            .map_err(module_op_denial)?;
        apply_module_expand_rows(&detail, &mut map, expand, &rows);
    }
    insert_module_members(&mut map, row.members.as_deref().unwrap_or(&[]));
    Ok(Value::Object(map))
}

/// Insert the always-appended `members` id list last.
fn insert_module_members(map: &mut serde_json::Map<String, Value>, members: &[uuid::Uuid]) {
    map.insert(
        "members".to_owned(),
        Value::Array(
            members
                .iter()
                .map(|id| Value::String(id.to_string()))
                .collect(),
        ),
    );
}

/// Build the module row map up to (not including) `members`.
fn build_module_map(
    detail: &ModuleDetail,
    timezone: &Tz,
    fields: Option<&[String]>,
) -> serde_json::Map<String, Value> {
    let mut map = serde_json::Map::with_capacity(30);
    if let Some(ann) = detail.annotations {
        map.insert("id".to_owned(), render_uuid(&detail.id));
        map.insert("total_issues".to_owned(), Value::from(ann.total));
        map.insert("cancelled_issues".to_owned(), Value::from(ann.cancelled));
        map.insert("completed_issues".to_owned(), Value::from(ann.completed));
        map.insert("started_issues".to_owned(), Value::from(ann.started));
        map.insert("unstarted_issues".to_owned(), Value::from(ann.unstarted));
        map.insert("backlog_issues".to_owned(), Value::from(ann.backlog));
    } else {
        map.insert("id".to_owned(), render_uuid(&detail.id));
    }
    map.insert(
        "created_at".to_owned(),
        Value::String(crate::serializer::render_datetime_in(
            &detail.created_at,
            timezone,
        )),
    );
    map.insert(
        "updated_at".to_owned(),
        Value::String(crate::serializer::render_datetime_in(
            &detail.updated_at,
            timezone,
        )),
    );
    map.insert(
        "deleted_at".to_owned(),
        render_datetime_opt(&detail.deleted_at, timezone),
    );
    map.insert("name".to_owned(), Value::String(detail.name.clone()));
    map.insert(
        "description".to_owned(),
        Value::String(detail.description.clone()),
    );
    map.insert(
        "description_text".to_owned(),
        detail.description_text.clone().unwrap_or(Value::Null),
    );
    map.insert(
        "description_html".to_owned(),
        detail.description_html.clone().unwrap_or(Value::Null),
    );
    map.insert("start_date".to_owned(), render_date_opt(&detail.start_date));
    map.insert(
        "target_date".to_owned(),
        render_date_opt(&detail.target_date),
    );
    map.insert("status".to_owned(), Value::String(detail.status.clone()));
    map.insert("view_props".to_owned(), detail.view_props.clone());
    map.insert("sort_order".to_owned(), render_f64(detail.sort_order));
    map.insert(
        "external_source".to_owned(),
        render_string_opt(&detail.external_source),
    );
    map.insert(
        "external_id".to_owned(),
        render_string_opt(&detail.external_id),
    );
    map.insert(
        "archived_at".to_owned(),
        render_datetime_opt(&detail.archived_at, timezone),
    );
    map.insert("logo_props".to_owned(), detail.logo_props.clone());
    map.insert("created_by".to_owned(), render_uuid_opt(&detail.created_by));
    map.insert("updated_by".to_owned(), render_uuid_opt(&detail.updated_by));
    map.insert("project".to_owned(), render_uuid(&detail.project_id));
    map.insert("workspace".to_owned(), render_uuid(&detail.workspace_id));
    map.insert("lead".to_owned(), render_uuid_opt(&detail.lead_id));
    // `BaseSerializer._filter_fields` (`serializers/base.py:121-128`):
    // keep only the requested keys (order preserved).
    if let Some(fields) = fields {
        map.retain(|key, _| fields.iter().any(|f| f == key));
    }
    map
}

/// `?expand=` for module rows: the `BaseSerializer.expansion` map hits
/// (`project`, `workspace`, `created_by`, `updated_by`; every other key,
/// including `lead`, falls through to
/// `getattr(instance, f"{expand}_id", None)`). A map hit on a null FK
/// renders `{}` (single-object `None`); `expand=members` is skipped here
/// because `to_representation` overwrites it with id strings anyway.
pub async fn apply_module_expand(
    pool: &PgPool,
    detail: &ModuleDetail,
    map: &mut serde_json::Map<String, Value>,
    expand: &[String],
) -> Result<(), Denial> {
    for name in expand {
        if !map.contains_key(name.as_str()) {
            continue;
        }
        match name.as_str() {
            "project" => {
                map.insert(
                    "project".to_owned(),
                    expand_project(pool, &detail.project_id).await?,
                );
            }
            "workspace" => {
                map.insert(
                    "workspace".to_owned(),
                    expand_workspace(pool, &detail.workspace_id).await?,
                );
            }
            "created_by" => {
                map.insert(
                    "created_by".to_owned(),
                    expand_user_opt(pool, &detail.created_by).await?,
                );
            }
            "updated_by" => {
                map.insert(
                    "updated_by".to_owned(),
                    expand_user_opt(pool, &detail.updated_by).await?,
                );
            }
            "members" => {
                // Expanded then overwritten with id strings by
                // `ModuleSerializer.to_representation`; skip the query.
            }
            _ => {
                // `getattr(instance, f"{expand}_id", None)`: only `lead`
                // resolves (to the unchanged id); everything else nulls
                // the key (verified live: `expand=total_issues` renders
                // the metric null).
                if name == "lead" {
                    map.insert("lead".to_owned(), render_uuid_opt(&detail.lead_id));
                } else {
                    map.insert(name.clone(), Value::Null);
                }
            }
        }
    }
    Ok(())
}

/// Apply `?expand=` using rows preloaded by the shared operation.
fn apply_module_expand_rows(
    detail: &ModuleDetail,
    map: &mut serde_json::Map<String, Value>,
    expand: &[String],
    rows: &pidash_services::read::module_expand::ModuleExpandRows,
) {
    use pidash_services::read::module_expand::{ProjectLiteRow, UserLiteRow, WorkspaceLiteRow};

    fn user_value(row: Option<&UserLiteRow>) -> Value {
        let Some(row) = row else {
            return Value::Object(serde_json::Map::new());
        };
        let mut map = serde_json::Map::with_capacity(7);
        map.insert("id".to_owned(), render_uuid(&row.id));
        map.insert(
            "first_name".to_owned(),
            Value::String(row.first_name.clone()),
        );
        map.insert("last_name".to_owned(), Value::String(row.last_name.clone()));
        map.insert("email".to_owned(), render_string_opt(&row.email));
        map.insert("avatar".to_owned(), Value::String(row.avatar.clone()));
        map.insert("avatar_url".to_owned(), render_string_opt(&row.avatar_url));
        map.insert(
            "display_name".to_owned(),
            Value::String(row.display_name.clone()),
        );
        Value::Object(map)
    }

    fn workspace_value(row: Option<&WorkspaceLiteRow>) -> Value {
        let Some(row) = row else {
            return Value::Object(serde_json::Map::new());
        };
        let mut map = serde_json::Map::with_capacity(3);
        map.insert("name".to_owned(), Value::String(row.name.clone()));
        map.insert("slug".to_owned(), Value::String(row.slug.clone()));
        map.insert("id".to_owned(), render_uuid(&row.id));
        Value::Object(map)
    }

    fn project_value(row: Option<&ProjectLiteRow>) -> Value {
        let Some(row) = row else {
            return Value::Object(serde_json::Map::new());
        };
        let mut map = serde_json::Map::with_capacity(9);
        map.insert("id".to_owned(), render_uuid(&row.id));
        map.insert(
            "identifier".to_owned(),
            Value::String(row.identifier.clone()),
        );
        map.insert("name".to_owned(), Value::String(row.name.clone()));
        map.insert(
            "cover_image".to_owned(),
            render_string_opt(&row.cover_image),
        );
        map.insert(
            "icon_prop".to_owned(),
            row.icon_prop.clone().unwrap_or(Value::Null),
        );
        map.insert("emoji".to_owned(), render_string_opt(&row.emoji));
        map.insert(
            "description".to_owned(),
            Value::String(row.description.clone()),
        );
        map.insert("is_default".to_owned(), Value::Bool(row.is_default));
        map.insert(
            "cover_image_url".to_owned(),
            render_string_opt(&row.cover_image_url),
        );
        Value::Object(map)
    }

    for name in expand {
        if !map.contains_key(name.as_str()) {
            continue;
        }
        match name.as_str() {
            "project" => {
                map.insert("project".to_owned(), project_value(rows.project.as_ref()));
            }
            "workspace" => {
                map.insert(
                    "workspace".to_owned(),
                    workspace_value(rows.workspace.as_ref()),
                );
            }
            "created_by" => {
                map.insert(
                    "created_by".to_owned(),
                    user_value(rows.created_by.as_ref()),
                );
            }
            "updated_by" => {
                map.insert(
                    "updated_by".to_owned(),
                    user_value(rows.updated_by.as_ref()),
                );
            }
            "members" => {}
            _ => {
                if name == "lead" {
                    map.insert("lead".to_owned(), render_uuid_opt(&detail.lead_id));
                } else {
                    map.insert(name.clone(), Value::Null);
                }
            }
        }
    }
}

/// The PATCH 200 body: `ModuleUpdateSerializer.data`
/// (`views/module.py:449`) — the 8 write fields in `Meta.fields` order,
/// no `id`.
pub fn render_module_update_shape(detail: &ModuleDetail) -> Value {
    let mut map = serde_json::Map::with_capacity(8);
    map.insert("name".to_owned(), Value::String(detail.name.clone()));
    map.insert(
        "description".to_owned(),
        Value::String(detail.description.clone()),
    );
    map.insert("start_date".to_owned(), render_date_opt(&detail.start_date));
    map.insert(
        "target_date".to_owned(),
        render_date_opt(&detail.target_date),
    );
    map.insert("status".to_owned(), Value::String(detail.status.clone()));
    map.insert("lead".to_owned(), render_uuid_opt(&detail.lead_id));
    map.insert(
        "external_source".to_owned(),
        render_string_opt(&detail.external_source),
    );
    map.insert(
        "external_id".to_owned(),
        render_string_opt(&detail.external_id),
    );
    Value::Object(map)
}

// ---------------------------------------------------------------------------
// ModuleIssue (bridge) read shape
// ---------------------------------------------------------------------------

/// `ModuleIssueSerializer` wire order (verified live): declared `id` +
/// `sub_issues_count`, non-relational fields, forward relations.
#[derive(Debug, Clone)]
pub struct BridgeDetail {
    pub id: uuid::Uuid,
    pub sub_issues_count: i64,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub updated_at: chrono::DateTime<chrono::Utc>,
    pub deleted_at: Option<chrono::DateTime<chrono::Utc>>,
    pub created_by: Option<uuid::Uuid>,
    pub updated_by: Option<uuid::Uuid>,
    pub project_id: uuid::Uuid,
    pub workspace_id: uuid::Uuid,
    pub module_id: uuid::Uuid,
    pub issue_id: uuid::Uuid,
}

impl BridgeDetail {
    pub fn decode(row: &Row, site: &str) -> Result<Self, Denial> {
        Ok(BridgeDetail {
            id: row_uuid(row, "id", site)?,
            sub_issues_count: row_i64(row, "sub_issues_count", site)?,
            created_at: row_datetime(row, "created_at", site)?,
            updated_at: row_datetime(row, "updated_at", site)?,
            deleted_at: row_datetime_opt(row, "deleted_at", site)?,
            created_by: row_uuid_opt(row, "created_by_id", site)?,
            updated_by: row_uuid_opt(row, "updated_by_id", site)?,
            project_id: row_uuid(row, "project_id", site)?,
            workspace_id: row_uuid(row, "workspace_id", site)?,
            module_id: row_uuid(row, "module_id", site)?,
            issue_id: row_uuid(row, "issue_id", site)?,
        })
    }
}

/// Render one bridge row. Neither bridge call site passes `fields`/`expand`
/// (list queryset `ModuleIssueSerializer(queryset, many=True)` and the POST
/// response both omit them), so no filtering applies.
pub fn render_bridge(detail: &BridgeDetail, timezone: &Tz) -> Value {
    let mut map = serde_json::Map::with_capacity(11);
    map.insert("id".to_owned(), render_uuid(&detail.id));
    map.insert(
        "sub_issues_count".to_owned(),
        Value::from(detail.sub_issues_count),
    );
    map.insert(
        "created_at".to_owned(),
        Value::String(crate::serializer::render_datetime_in(
            &detail.created_at,
            timezone,
        )),
    );
    map.insert(
        "updated_at".to_owned(),
        Value::String(crate::serializer::render_datetime_in(
            &detail.updated_at,
            timezone,
        )),
    );
    map.insert(
        "deleted_at".to_owned(),
        render_datetime_opt(&detail.deleted_at, timezone),
    );
    map.insert("created_by".to_owned(), render_uuid_opt(&detail.created_by));
    map.insert("updated_by".to_owned(), render_uuid_opt(&detail.updated_by));
    map.insert("project".to_owned(), render_uuid(&detail.project_id));
    map.insert("workspace".to_owned(), render_uuid(&detail.workspace_id));
    map.insert("module".to_owned(), render_uuid(&detail.module_id));
    map.insert("issue".to_owned(), render_uuid(&detail.issue_id));
    Value::Object(map)
}

// ---------------------------------------------------------------------------
// Issue read shape (module-issues GET)
// ---------------------------------------------------------------------------

/// Decoded issue row for the module-issues GET: `IssueSerializer`
/// (`api/serializers/issue.py:109-261`) with `Meta.exclude =
/// [description_json, description_stripped, workpad]`, rendered through the
/// same DRF field order (declared first, then concrete non-relational in
/// model order, then forward relations in model order). The M4 GET
/// annotations (`sub_issues_count`, `bridge_id`, `link_count`,
/// `attachment_count`) exist only for ordering; the serializer never reads
/// them.
#[derive(Debug, Clone)]
pub struct IssueDetail {
    pub id: uuid::Uuid,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub updated_at: chrono::DateTime<chrono::Utc>,
    pub deleted_at: Option<chrono::DateTime<chrono::Utc>>,
    pub point: Option<i32>,
    pub name: String,
    pub description_html: String,
    pub description_binary: Option<Vec<u8>>,
    pub priority: Option<String>,
    pub complexity_score: Option<i32>,
    pub start_date: Option<chrono::NaiveDate>,
    pub target_date: Option<chrono::NaiveDate>,
    pub sequence_id: i32,
    pub sort_order: f64,
    pub completed_at: Option<chrono::DateTime<chrono::Utc>>,
    /// `archived_at` on `Issue` is a `DateField`, not a datetime.
    pub archived_at: Option<chrono::NaiveDate>,
    pub is_draft: bool,
    pub external_source: Option<String>,
    pub external_id: Option<String>,
    pub git_work_branch: String,
    pub created_via: Option<String>,
    pub agent_executor: Option<String>,
    pub work_type: Option<String>,
    pub created_by: Option<uuid::Uuid>,
    pub updated_by: Option<uuid::Uuid>,
    pub project_id: uuid::Uuid,
    pub workspace_id: uuid::Uuid,
    pub parent_id: Option<uuid::Uuid>,
    pub state_id: Option<uuid::Uuid>,
    pub estimate_point_id: Option<uuid::Uuid>,
    pub type_id: Option<uuid::Uuid>,
    pub assigned_pod_id: Option<uuid::Uuid>,
}

impl IssueDetail {
    pub fn decode(row: &Row, site: &str) -> Result<Self, Denial> {
        Ok(IssueDetail {
            id: row_uuid(row, "id", site)?,
            created_at: row_datetime(row, "created_at", site)?,
            updated_at: row_datetime(row, "updated_at", site)?,
            deleted_at: row_datetime_opt(row, "deleted_at", site)?,
            point: row_i32_opt(row, "point", site)?,
            name: row_string(row, "name", site)?,
            description_html: row_string(row, "description_html", site)?,
            description_binary: row
                .try_get::<Option<Vec<u8>>>("", "description_binary")
                .map_err(|error| db_error(error, site))?,
            priority: row_string_opt(row, "priority", site)?,
            complexity_score: row_i32_opt(row, "complexity_score", site)?,
            start_date: row_date_opt(row, "start_date", site)?,
            target_date: row_date_opt(row, "target_date", site)?,
            sequence_id: row
                .try_get::<i32>("", "sequence_id")
                .map_err(|error| db_error(error, site))?,
            sort_order: row
                .try_get::<f64>("", "sort_order")
                .map_err(|error| db_error(error, site))?,
            completed_at: row_datetime_opt(row, "completed_at", site)?,
            archived_at: row_date_opt(row, "archived_at", site)?,
            is_draft: row
                .try_get::<bool>("", "is_draft")
                .map_err(|error| db_error(error, site))?,
            external_source: row_string_opt(row, "external_source", site)?,
            external_id: row_string_opt(row, "external_id", site)?,
            git_work_branch: row_string(row, "git_work_branch", site)?,
            created_via: row_string_opt(row, "created_via", site)?,
            agent_executor: row_string_opt(row, "agent_executor", site)?,
            work_type: row_string_opt(row, "work_type", site)?,
            created_by: row_uuid_opt(row, "created_by_id", site)?,
            updated_by: row_uuid_opt(row, "updated_by_id", site)?,
            project_id: row_uuid(row, "project_id", site)?,
            workspace_id: row_uuid(row, "workspace_id", site)?,
            parent_id: row_uuid_opt(row, "parent_id", site)?,
            state_id: row_uuid_opt(row, "state_id", site)?,
            estimate_point_id: row_uuid_opt(row, "estimate_point_id", site)?,
            type_id: row_uuid_opt(row, "type_id", site)?,
            assigned_pod_id: row_uuid_opt(row, "assigned_pod_id", site)?,
        })
    }
}

/// A state's `(name, group)`: the parts of the `IssueSerializer`
/// `state_detail` object (PDASHOSS01-404).
pub type StateDetail = (String, String);

/// `state_detail` parts for a page of issue rows, in one `states` read
/// (Django `select_related`s nothing here, but each row reads
/// `obj.state` through the FK descriptor's base manager — no
/// `deleted_at` scope).
pub async fn fetch_state_details(
    pool: &PgPool,
    state_ids: impl IntoIterator<Item = uuid::Uuid>,
) -> Result<std::collections::HashMap<uuid::Uuid, StateDetail>, DbErr> {
    let ids: Vec<uuid::Uuid> = state_ids.into_iter().collect();
    if ids.is_empty() {
        return Ok(std::collections::HashMap::new());
    }
    let rows: Vec<(uuid::Uuid, String, String)> = states::Entity::find()
        .select_only()
        .columns([
            states::Column::Id,
            states::Column::Name,
            states::Column::Group,
        ])
        .filter(states::Column::Id.is_in(ids))
        .into_tuple()
        .all(&orm(pool))
        .await?;
    Ok(rows
        .into_iter()
        .map(|(id, name, group)| (id, (name, group)))
        .collect())
}

/// `state_detail` parts for one issue (single-item renders).
pub async fn fetch_state_detail(
    pool: &PgPool,
    state_id: Option<uuid::Uuid>,
) -> Result<Option<StateDetail>, DbErr> {
    pidash_services::read::work_items::fetch_state_detail_parts(&orm(pool), state_id).await
}

/// `IssueSerializer.get_state_detail`: `{name, group}`, or null when the
/// issue has no state.
pub fn render_state_detail(state_detail: Option<&StateDetail>) -> Value {
    match state_detail {
        None => Value::Null,
        Some((name, group)) => serde_json::json!({ "name": name, "group": group }),
    }
}

/// Render one issue in `IssueSerializer` wire order (verified live):
/// `id`, declared `type_id` + `url` (omitted when no base URL is
/// configured), concrete non-relational fields in model order, forward
/// relations in model order, then `assignees`/`labels` id lists appended
/// by `to_representation` only when the keys survived filtering
/// (`serializers/issue.py:242-248`).
#[allow(clippy::too_many_arguments)]
pub async fn render_issue(
    pool: &PgPool,
    detail: &IssueDetail,
    assignees: &[uuid::Uuid],
    labels: &[uuid::Uuid],
    state_detail: Option<&StateDetail>,
    url: Option<String>,
    timezone: &Tz,
    fields: Option<&[String]>,
    expand: Option<&[String]>,
) -> Result<Value, Denial> {
    let mut map = serde_json::Map::with_capacity(37);
    map.insert("id".to_owned(), render_uuid(&detail.id));
    map.insert("type_id".to_owned(), render_uuid_opt(&detail.type_id));
    if let Some(url) = url {
        map.insert("url".to_owned(), Value::String(url));
    }
    // Declared method field after `url` (PDASHOSS01-404).
    map.insert("state_detail".to_owned(), render_state_detail(state_detail));
    map.insert(
        "created_at".to_owned(),
        Value::String(crate::serializer::render_datetime_in(
            &detail.created_at,
            timezone,
        )),
    );
    map.insert(
        "updated_at".to_owned(),
        Value::String(crate::serializer::render_datetime_in(
            &detail.updated_at,
            timezone,
        )),
    );
    map.insert(
        "deleted_at".to_owned(),
        render_datetime_opt(&detail.deleted_at, timezone),
    );
    map.insert(
        "point".to_owned(),
        detail.point.map_or(Value::Null, Value::from),
    );
    map.insert("name".to_owned(), Value::String(detail.name.clone()));
    map.insert(
        "description_html".to_owned(),
        Value::String(detail.description_html.clone()),
    );
    // `description_binary` maps to DRF's `ModelField`, whose
    // `to_representation` answers `BinaryField.value_to_string` — standard
    // base64 ASCII (verified live: 200, never a 500). `None` renders null.
    map.insert(
        "description_binary".to_owned(),
        detail
            .description_binary
            .as_ref()
            .map_or(Value::Null, |bytes| {
                use base64::Engine as _;
                Value::String(base64::engine::general_purpose::STANDARD.encode(bytes))
            }),
    );
    map.insert("priority".to_owned(), render_string_opt(&detail.priority));
    map.insert(
        "complexity_score".to_owned(),
        detail.complexity_score.map_or(Value::Null, Value::from),
    );
    map.insert("start_date".to_owned(), render_date_opt(&detail.start_date));
    map.insert(
        "target_date".to_owned(),
        render_date_opt(&detail.target_date),
    );
    map.insert("sequence_id".to_owned(), Value::from(detail.sequence_id));
    map.insert("sort_order".to_owned(), render_f64(detail.sort_order));
    map.insert(
        "completed_at".to_owned(),
        render_datetime_opt(&detail.completed_at, timezone),
    );
    map.insert(
        "archived_at".to_owned(),
        render_date_opt(&detail.archived_at),
    );
    map.insert("is_draft".to_owned(), Value::Bool(detail.is_draft));
    map.insert(
        "external_source".to_owned(),
        render_string_opt(&detail.external_source),
    );
    map.insert(
        "external_id".to_owned(),
        render_string_opt(&detail.external_id),
    );
    map.insert(
        "git_work_branch".to_owned(),
        Value::String(detail.git_work_branch.clone()),
    );
    map.insert(
        "created_via".to_owned(),
        render_string_opt(&detail.created_via),
    );
    map.insert(
        "agent_executor".to_owned(),
        render_string_opt(&detail.agent_executor),
    );
    map.insert("work_type".to_owned(), render_string_opt(&detail.work_type));
    map.insert("created_by".to_owned(), render_uuid_opt(&detail.created_by));
    map.insert("updated_by".to_owned(), render_uuid_opt(&detail.updated_by));
    map.insert("project".to_owned(), render_uuid(&detail.project_id));
    map.insert("workspace".to_owned(), render_uuid(&detail.workspace_id));
    map.insert("parent".to_owned(), render_uuid_opt(&detail.parent_id));
    map.insert("state".to_owned(), render_uuid_opt(&detail.state_id));
    map.insert(
        "estimate_point".to_owned(),
        render_uuid_opt(&detail.estimate_point_id),
    );
    map.insert("type".to_owned(), render_uuid_opt(&detail.type_id));
    map.insert(
        "assigned_pod".to_owned(),
        render_uuid_opt(&detail.assigned_pod_id),
    );
    if let Some(fields) = fields {
        map.retain(|key, _| fields.iter().any(|f| f == key));
    }
    if let Some(expand) = expand {
        apply_issue_expand(pool, detail, &mut map, expand, timezone, fields).await?;
    }
    // Unlike modules, the issue appends are conditional on the keys
    // surviving filtering (`serializers/issue.py:242-248`).
    if let Some(fields) = fields {
        if fields.iter().any(|f| f == "assignees") {
            map.insert(
                "assignees".to_owned(),
                Value::Array(
                    assignees
                        .iter()
                        .map(|id| Value::String(id.to_string()))
                        .collect(),
                ),
            );
        }
        if fields.iter().any(|f| f == "labels") {
            map.insert(
                "labels".to_owned(),
                Value::Array(
                    labels
                        .iter()
                        .map(|id| Value::String(id.to_string()))
                        .collect(),
                ),
            );
        }
    } else {
        map.insert(
            "assignees".to_owned(),
            Value::Array(
                assignees
                    .iter()
                    .map(|id| Value::String(id.to_string()))
                    .collect(),
            ),
        );
        map.insert(
            "labels".to_owned(),
            Value::Array(
                labels
                    .iter()
                    .map(|id| Value::String(id.to_string()))
                    .collect(),
            ),
        );
    }
    // `?expand=assignees|labels` renders the full UserLite / Label lists
    // (verified live); applied after the id-list appends.
    if let Some(expand) = expand {
        apply_issue_list_expand(pool, detail, &mut map, expand, timezone).await?;
    }
    Ok(Value::Object(map))
}

/// Declared `IssueSerializer` write-only fields: present in `self.fields` so
/// `?expand=` reaches the fallthrough (`base.py:78,116`), which sets them to
/// `None`, yet never in the rendered body because DRF drops write-only fields.
/// (`assignees`/`labels` are write-only too, but the dedicated append path owns
/// them, so they are not listed here.)
const ISSUE_EXPAND_NULL_FIELDS: &[&str] = &["description_markdown"];

/// `?expand=` for scalar issue keys: map hits render the Lite shapes (null
/// FK → `{}`); every other key falls through to
/// `getattr(instance, f"{expand}_id", None)` — `type` resolves to the
/// unchanged id, everything else nulls the key. A declared write-only field
/// that the body never carried is set to null when it is in `self.fields`
/// (survives `?fields=`), and an expanded `url` is removed because Django
/// nulls it then pops the `None` (`serializers/issue.py:437-441`).
pub async fn apply_issue_expand(
    pool: &PgPool,
    detail: &IssueDetail,
    map: &mut serde_json::Map<String, Value>,
    expand: &[String],
    timezone: &Tz,
    fields: Option<&[String]>,
) -> Result<(), Denial> {
    for name in expand {
        if !map.contains_key(name.as_str()) {
            // `expand in self.fields` (`base.py:78`) is true for a declared
            // write-only field, so Django's fallthrough sets it to None even
            // though the body never rendered it.
            let survives_fields = match fields {
                Some(fields) => fields.iter().any(|field| field == name),
                None => true,
            };
            if survives_fields && ISSUE_EXPAND_NULL_FIELDS.contains(&name.as_str()) {
                map.insert(name.clone(), Value::Null);
            }
            continue;
        }
        match name.as_str() {
            "state" => {
                map.insert(
                    "state".to_owned(),
                    expand_state_opt(pool, &detail.state_id).await?,
                );
            }
            "project" => {
                map.insert(
                    "project".to_owned(),
                    expand_project(pool, &detail.project_id).await?,
                );
            }
            "workspace" => {
                map.insert(
                    "workspace".to_owned(),
                    expand_workspace(pool, &detail.workspace_id).await?,
                );
            }
            "parent" => {
                map.insert(
                    "parent".to_owned(),
                    expand_issue_lite_opt(pool, &detail.parent_id).await?,
                );
            }
            "created_by" => {
                map.insert(
                    "created_by".to_owned(),
                    expand_user_opt(pool, &detail.created_by).await?,
                );
            }
            "updated_by" => {
                map.insert(
                    "updated_by".to_owned(),
                    expand_user_opt(pool, &detail.updated_by).await?,
                );
            }
            "estimate_point" => {
                map.insert(
                    "estimate_point".to_owned(),
                    expand_estimate_point_opt(pool, &detail.estimate_point_id, timezone).await?,
                );
            }
            "assignees" | "labels" => {
                // Handled after the id-list appends (see `render_issue`).
            }
            "type" => {
                // Fallthrough `getattr(instance, "type_id")`: the unchanged id.
                map.insert("type".to_owned(), render_uuid_opt(&detail.type_id));
            }
            "assigned_pod" => {
                // Fallthrough `getattr(instance, "assigned_pod_id")`: the
                // column exists, so Django re-renders the unchanged id.
                map.insert(
                    "assigned_pod".to_owned(),
                    render_uuid_opt(&detail.assigned_pod_id),
                );
            }
            "url" => {
                // Django nulls `url` via the fallthrough, then
                // `IssueSerializer.to_representation` pops the None so the key
                // is absent, not null (`serializers/issue.py:437-441`).
                map.remove("url");
            }
            _ => {
                map.insert(name.clone(), Value::Null);
            }
        }
    }
    Ok(())
}

/// `?expand=assignees|labels` after the id lists are appended: full UserLite
/// / Label lists (verified live).
pub async fn apply_issue_list_expand(
    pool: &PgPool,
    detail: &IssueDetail,
    map: &mut serde_json::Map<String, Value>,
    expand: &[String],
    timezone: &Tz,
) -> Result<(), Denial> {
    for name in expand {
        if !map.contains_key(name.as_str()) {
            continue;
        }
        match name.as_str() {
            "assignees" => {
                map.insert(
                    "assignees".to_owned(),
                    expand_assignees(pool, &detail.id).await?,
                );
            }
            "labels" => {
                map.insert(
                    "labels".to_owned(),
                    expand_labels(pool, &detail.id, timezone).await?,
                );
            }
            _ => {}
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Expand (Lite) shapes
// ---------------------------------------------------------------------------

/// `projects.identifier` by pk, deliberately unfiltered (`_base_manager`
/// resolution through the FK): `None` only for a hard-missing row.
async fn project_identifier(
    pool: &PgPool,
    project_id: &uuid::Uuid,
    site: &str,
) -> Result<Option<String>, Denial> {
    projects::Entity::find()
        .select_only()
        .column(projects::Column::Identifier)
        .filter(projects::Column::Id.eq(*project_id))
        .into_tuple()
        .one(&orm(pool))
        .await
        .map_err(|error| db_error(error, site))
}

/// `workspaces.slug` by pk, unfiltered (`None` for a missing row).
async fn workspace_slug_opt(
    pool: &PgPool,
    workspace_id: &uuid::Uuid,
    site: &str,
) -> Result<Option<String>, Denial> {
    workspaces::Entity::find()
        .select_only()
        .column(workspaces::Column::Slug)
        .filter(workspaces::Column::Id.eq(*workspace_id))
        .into_tuple()
        .one(&orm(pool))
        .await
        .map_err(|error| db_error(error, site))
}

/// `FileAsset.asset_url` for one asset row (same resolution as the D-19
/// project handlers, which own this helper per file).
pub async fn file_asset_url(
    pool: &PgPool,
    asset_id: &uuid::Uuid,
) -> Result<Option<String>, Denial> {
    let row = file_assets::Entity::find()
        .select_only()
        .columns([
            file_assets::Column::EntityType,
            file_assets::Column::WorkspaceId,
            file_assets::Column::ProjectId,
            file_assets::Column::IssueId,
        ])
        .filter(file_assets::Column::Id.eq(*asset_id))
        .into_model::<FileAssetLookup>()
        .one(&orm(pool))
        .await
        .map_err(|error| db_error(error, "file-asset"))?;
    let Some(FileAssetLookup {
        entity_type,
        workspace_id,
        project_id,
        issue_id,
    }) = row
    else {
        return Ok(None);
    };
    match entity_type.as_deref() {
        Some("WORKSPACE_LOGO")
        | Some("USER_AVATAR")
        | Some("USER_COVER")
        | Some("PROJECT_COVER") => Ok(Some(format!("/api/assets/v2/static/{asset_id}/"))),
        Some("ISSUE_ATTACHMENT") => {
            let slug: Option<String> = match workspace_id {
                Some(id) => workspace_slug_opt(pool, &id, "file-asset-workspace").await?,
                None => None,
            };
            Ok(slug.map(|s| {
                format!(
                    "/api/assets/v2/workspaces/{s}/projects/{}/issues/{}/attachments/{asset_id}/",
                    project_id.map(|v| v.to_string()).unwrap_or_default(),
                    issue_id.map(|v| v.to_string()).unwrap_or_default(),
                )
            }))
        }
        Some("ISSUE_DESCRIPTION")
        | Some("COMMENT_DESCRIPTION")
        | Some("PAGE_DESCRIPTION")
        | Some("DRAFT_ISSUE_DESCRIPTION") => {
            let slug: Option<String> = match workspace_id {
                Some(id) => workspace_slug_opt(pool, &id, "file-asset-workspace").await?,
                None => None,
            };
            Ok(slug.map(|s| {
                format!(
                    "/api/assets/v2/workspaces/{s}/projects/{}/{asset_id}/",
                    project_id.map(|v| v.to_string()).unwrap_or_default(),
                )
            }))
        }
        _ => Ok(None),
    }
}

/// `avatar_url` property, text arm (`db/models/user.py:149-151`): the
/// `avatar` text when non-empty, else null. (The asset arm is DB-bound and
/// covered by the live differential battery, not unit tests.)
pub fn render_avatar_text(avatar: &str) -> Value {
    if avatar.is_empty() {
        Value::Null
    } else {
        Value::String(avatar.to_owned())
    }
}

/// `UserLiteSerializer` (`api/serializers/user.py`): `id`, `first_name`,
/// `last_name`, `email`, `avatar`, `avatar_url`, `display_name` (the
/// duplicated `email` in `Meta.fields` renders once).
///
/// `avatar_url` is a model property, not a column
/// (`db/models/user.py:142-151`): the asset URL when `avatar_asset` is set
/// (returned as-is, even when the asset type maps to no URL), else the
/// `avatar` text when non-empty, else null. `email` is nullable
/// (`CharField(null=True)`).
pub async fn expand_user(pool: &PgPool, user_id: &uuid::Uuid) -> Result<Value, Denial> {
    #[derive(FromQueryResult)]
    struct UserLiteRow {
        id: uuid::Uuid,
        first_name: String,
        last_name: String,
        email: Option<String>,
        avatar: String,
        avatar_asset_id: Option<uuid::Uuid>,
        display_name: String,
    }
    let row = users::Entity::find()
        .select_only()
        .columns([
            users::Column::Id,
            users::Column::FirstName,
            users::Column::LastName,
            users::Column::Email,
            users::Column::Avatar,
            users::Column::AvatarAssetId,
            users::Column::DisplayName,
        ])
        .filter(users::Column::Id.eq(*user_id))
        .into_model::<UserLiteRow>()
        .one(&orm(pool))
        .await
        .map_err(|error| db_error(error, "expand-user"))?;
    let Some(row) = row else {
        return Ok(Value::Object(serde_json::Map::new()));
    };
    let avatar_url = match row.avatar_asset_id {
        Some(asset_id) => file_asset_url(pool, &asset_id)
            .await?
            .map(Value::String)
            .unwrap_or(Value::Null),
        None => render_avatar_text(&row.avatar),
    };
    let mut map = serde_json::Map::with_capacity(7);
    map.insert("id".to_owned(), render_uuid(&row.id));
    map.insert("first_name".to_owned(), Value::String(row.first_name));
    map.insert("last_name".to_owned(), Value::String(row.last_name));
    map.insert("email".to_owned(), render_string_opt(&row.email));
    map.insert("avatar".to_owned(), Value::String(row.avatar));
    map.insert("avatar_url".to_owned(), avatar_url);
    map.insert("display_name".to_owned(), Value::String(row.display_name));
    Ok(Value::Object(map))
}

/// Map hit on a null FK renders `{}` (verified live).
pub async fn expand_user_opt(pool: &PgPool, user_id: &Option<uuid::Uuid>) -> Result<Value, Denial> {
    match user_id {
        None => Ok(Value::Object(serde_json::Map::new())),
        Some(id) => expand_user(pool, id).await,
    }
}

/// `WorkspaceLiteSerializer`: `name`, `slug`, `id`.
pub async fn expand_workspace(pool: &PgPool, workspace_id: &uuid::Uuid) -> Result<Value, Denial> {
    let row: Option<(String, String, uuid::Uuid)> = workspaces::Entity::find()
        .select_only()
        .columns([
            workspaces::Column::Name,
            workspaces::Column::Slug,
            workspaces::Column::Id,
        ])
        .filter(workspaces::Column::Id.eq(*workspace_id))
        .into_tuple()
        .one(&orm(pool))
        .await
        .map_err(|error| db_error(error, "expand-workspace"))?;
    let Some((name, slug, id)) = row else {
        return Ok(Value::Object(serde_json::Map::new()));
    };
    let mut map = serde_json::Map::with_capacity(3);
    map.insert("name".to_owned(), Value::String(name));
    map.insert("slug".to_owned(), Value::String(slug));
    map.insert("id".to_owned(), render_uuid(&id));
    Ok(Value::Object(map))
}

/// `ProjectLiteSerializer`: `id`, `identifier`, `name`, `cover_image`,
/// `icon_prop`, `emoji`, `description`, `is_default`, `cover_image_url`.
pub async fn expand_project(pool: &PgPool, project_id: &uuid::Uuid) -> Result<Value, Denial> {
    #[derive(FromQueryResult)]
    struct ProjectLiteRow {
        id: uuid::Uuid,
        identifier: String,
        name: String,
        cover_image: Option<String>,
        cover_image_asset_id: Option<uuid::Uuid>,
        icon_prop: Option<Value>,
        /// `CharField(null=True)`: a string on the wire, never JSON.
        emoji: Option<String>,
        description: String,
        is_default: bool,
    }
    let row = projects::Entity::find()
        .select_only()
        .columns([
            projects::Column::Id,
            projects::Column::Identifier,
            projects::Column::Name,
            projects::Column::CoverImage,
            projects::Column::CoverImageAssetId,
            projects::Column::IconProp,
            projects::Column::Emoji,
            projects::Column::Description,
            projects::Column::IsDefault,
        ])
        .filter(projects::Column::Id.eq(*project_id))
        .into_model::<ProjectLiteRow>()
        .one(&orm(pool))
        .await
        .map_err(|error| db_error(error, "expand-project"))?;
    let Some(row) = row else {
        return Ok(Value::Object(serde_json::Map::new()));
    };
    let mut cover_image_url = Value::Null;
    if let Some(asset_id) = row.cover_image_asset_id {
        cover_image_url = file_asset_url(pool, &asset_id)
            .await?
            .map(Value::String)
            .unwrap_or(Value::Null);
    }
    let mut map = serde_json::Map::with_capacity(9);
    map.insert("id".to_owned(), render_uuid(&row.id));
    map.insert("identifier".to_owned(), Value::String(row.identifier));
    map.insert("name".to_owned(), Value::String(row.name));
    map.insert(
        "cover_image".to_owned(),
        render_string_opt(&row.cover_image),
    );
    map.insert("icon_prop".to_owned(), row.icon_prop.unwrap_or(Value::Null));
    map.insert("emoji".to_owned(), render_string_opt(&row.emoji));
    map.insert("description".to_owned(), Value::String(row.description));
    map.insert("is_default".to_owned(), Value::Bool(row.is_default));
    map.insert("cover_image_url".to_owned(), cover_image_url);
    Ok(Value::Object(map))
}

/// `StateLiteSerializer` for a nullable state: null renders `{}`.
pub async fn expand_state_opt(
    pool: &PgPool,
    state_id: &Option<uuid::Uuid>,
) -> Result<Value, Denial> {
    match state_id {
        None => Ok(Value::Object(serde_json::Map::new())),
        Some(id) => expand_state(pool, id).await,
    }
}

/// `StateLiteSerializer`: `id`, `name`, `color`, `group`.
pub async fn expand_state(pool: &PgPool, state_id: &uuid::Uuid) -> Result<Value, Denial> {
    let row: Option<(uuid::Uuid, String, String, Option<String>)> = states::Entity::find()
        .select_only()
        .columns([
            states::Column::Id,
            states::Column::Name,
            states::Column::Color,
            states::Column::Group,
        ])
        .filter(states::Column::Id.eq(*state_id))
        .into_tuple()
        .one(&orm(pool))
        .await
        .map_err(|error| db_error(error, "expand-state"))?;
    let Some((id, name, color, group)) = row else {
        return Ok(Value::Object(serde_json::Map::new()));
    };
    let mut map = serde_json::Map::with_capacity(4);
    map.insert("id".to_owned(), render_uuid(&id));
    map.insert("name".to_owned(), Value::String(name));
    map.insert("color".to_owned(), Value::String(color));
    map.insert("group".to_owned(), render_string_opt(&group));
    Ok(Value::Object(map))
}

/// Render one `LabelSerializer` row (`__all__`, verified live): the full
/// label row with `workspace` before `project` (the `WorkspaceBaseModel`
/// field order), datetimes in the request time zone.
pub fn render_label_row(row: &labels::Model, timezone: &Tz) -> Value {
    let utc = |value: &chrono::DateTime<chrono::FixedOffset>| value.with_timezone(&chrono::Utc);
    let mut map = serde_json::Map::with_capacity(15);
    map.insert("id".to_owned(), render_uuid(&row.id));
    map.insert(
        "created_at".to_owned(),
        Value::String(crate::serializer::render_datetime_in(
            &utc(&row.created_at),
            timezone,
        )),
    );
    map.insert(
        "updated_at".to_owned(),
        Value::String(crate::serializer::render_datetime_in(
            &utc(&row.updated_at),
            timezone,
        )),
    );
    map.insert(
        "deleted_at".to_owned(),
        render_datetime_opt(&row.deleted_at.as_ref().map(utc), timezone),
    );
    map.insert("name".to_owned(), Value::String(row.name.clone()));
    map.insert(
        "description".to_owned(),
        Value::String(row.description.clone()),
    );
    map.insert("color".to_owned(), Value::String(row.color.clone()));
    map.insert("sort_order".to_owned(), render_f64(row.sort_order));
    map.insert(
        "external_source".to_owned(),
        render_string_opt(&row.external_source),
    );
    map.insert(
        "external_id".to_owned(),
        render_string_opt(&row.external_id),
    );
    map.insert("created_by".to_owned(), render_uuid_opt(&row.created_by_id));
    map.insert("updated_by".to_owned(), render_uuid_opt(&row.updated_by_id));
    map.insert("workspace".to_owned(), render_uuid(&row.workspace_id));
    map.insert("project".to_owned(), render_uuid_opt(&row.project_id));
    map.insert("parent".to_owned(), render_uuid_opt(&row.parent_id));
    Value::Object(map)
}

/// `IssueLiteSerializer`: `id`, `sequence_id`, `project_id` (the raw attname).
pub async fn expand_issue_lite_opt(
    pool: &PgPool,
    issue_id: &Option<uuid::Uuid>,
) -> Result<Value, Denial> {
    let Some(issue_id) = issue_id else {
        return Ok(Value::Object(serde_json::Map::new()));
    };
    let row: Option<(uuid::Uuid, i32, uuid::Uuid)> = issues::Entity::find()
        .select_only()
        .columns([
            issues::Column::Id,
            issues::Column::SequenceId,
            issues::Column::ProjectId,
        ])
        .filter(issues::Column::Id.eq(*issue_id))
        .into_tuple()
        .one(&orm(pool))
        .await
        .map_err(|error| db_error(error, "expand-issuelite"))?;
    let Some((id, sequence_id, project_id)) = row else {
        return Ok(Value::Object(serde_json::Map::new()));
    };
    let mut map = serde_json::Map::with_capacity(3);
    map.insert("id".to_owned(), render_uuid(&id));
    map.insert("sequence_id".to_owned(), Value::from(sequence_id));
    map.insert("project_id".to_owned(), render_uuid(&project_id));
    Ok(Value::Object(map))
}

/// `EstimatePointSerializer(None).data` (verified live): the null-FK
/// expand renders these six fields in this order — `id`, the timestamps,
/// and the relations are skipped.
pub fn estimate_point_none() -> Value {
    let mut map = serde_json::Map::with_capacity(6);
    map.insert("deleted_at".to_owned(), Value::Null);
    map.insert("key".to_owned(), Value::Null);
    map.insert("description".to_owned(), Value::String(String::new()));
    map.insert("value".to_owned(), Value::String(String::new()));
    map.insert("created_by".to_owned(), Value::Null);
    map.insert("updated_by".to_owned(), Value::Null);
    Value::Object(map)
}

/// `EstimatePointSerializer` (`__all__`): full row, declared `id` first,
/// then concrete fields, then forward relations.
pub async fn expand_estimate_point_opt(
    pool: &PgPool,
    estimate_point_id: &Option<uuid::Uuid>,
    timezone: &Tz,
) -> Result<Value, Denial> {
    let Some(estimate_point_id) = estimate_point_id else {
        // Unlike the Lite shapes (`{}`), the full `EstimatePointSerializer`
        // over `None` renders the fields that survive `get_attribute`
        // (verified live, in this order).
        return Ok(estimate_point_none());
    };
    let row = estimate_points::Entity::find_by_id(*estimate_point_id)
        .one(&orm(pool))
        .await
        .map_err(|error| db_error(error, "expand-estimate"))?;
    let Some(row) = row else {
        return Ok(Value::Object(serde_json::Map::new()));
    };
    let utc = |value: &chrono::DateTime<chrono::FixedOffset>| value.with_timezone(&chrono::Utc);
    let mut map = serde_json::Map::with_capacity(12);
    map.insert("id".to_owned(), render_uuid(&row.id));
    map.insert(
        "created_at".to_owned(),
        Value::String(crate::serializer::render_datetime_in(
            &utc(&row.created_at),
            timezone,
        )),
    );
    map.insert(
        "updated_at".to_owned(),
        Value::String(crate::serializer::render_datetime_in(
            &utc(&row.updated_at),
            timezone,
        )),
    );
    map.insert(
        "deleted_at".to_owned(),
        render_datetime_opt(&row.deleted_at.as_ref().map(utc), timezone),
    );
    // `key` is an `IntegerField` (`db/models/estimate.py:45`): a JSON
    // number, never null (no `null=True`).
    map.insert("key".to_owned(), Value::from(row.key));
    map.insert("description".to_owned(), Value::String(row.description));
    map.insert("value".to_owned(), Value::String(row.value));
    map.insert("created_by".to_owned(), render_uuid_opt(&row.created_by_id));
    map.insert("updated_by".to_owned(), render_uuid_opt(&row.updated_by_id));
    // Relation order follows the model: `ProjectBaseModel` declares
    // `project` before `workspace`, then the child's own `estimate` FK
    // (`__all__` serializer order, verified live).
    map.insert("project".to_owned(), render_uuid(&row.project_id));
    map.insert("workspace".to_owned(), render_uuid(&row.workspace_id));
    map.insert("estimate".to_owned(), render_uuid(&row.estimate_id));
    Ok(Value::Object(map))
}

/// `?expand=assignees`: the issue's assignees as a UserLite list, in User
/// `-created_at` order (the `pk__in` queryset's default ordering).
pub async fn expand_assignees(pool: &PgPool, issue_id: &uuid::Uuid) -> Result<Value, Denial> {
    let ids: Vec<uuid::Uuid> = users::Entity::find()
        .select_only()
        .column(users::Column::Id)
        .filter(
            users::Column::Id.in_subquery(
                issue_assignees::Entity::find()
                    .select_only()
                    .column(issue_assignees::Column::AssigneeId)
                    .filter(issue_assignees::Column::IssueId.eq(*issue_id))
                    .filter(issue_assignees::Column::DeletedAt.is_null())
                    .into_query(),
            ),
        )
        .order_by_desc(users::Column::CreatedAt)
        .into_tuple()
        .all(&orm(pool))
        .await
        .map_err(|error| db_error(error, "expand-assignees"))?;
    let mut items = Vec::with_capacity(ids.len());
    for id in &ids {
        items.push(expand_user(pool, id).await?);
    }
    Ok(Value::Array(items))
}

/// `?expand=labels`: the issue's labels as a full Label list, in Label
/// `-created_at` order.
pub async fn expand_labels(
    pool: &PgPool,
    issue_id: &uuid::Uuid,
    timezone: &Tz,
) -> Result<Value, Denial> {
    // `Label.objects.filter(...)` (`serializers/issue.py:456-461`) is an
    // explicit `objects` query, so the soft-deletion filter applies and
    // deleted labels are excluded (verified live; the id list in
    // `fetch_issue_labels` keeps them, matching `values_list` on the
    // bridge table alone).
    let rows = labels::Entity::find()
        .filter(
            labels::Column::Id.in_subquery(
                issue_labels::Entity::find()
                    .select_only()
                    .column(issue_labels::Column::LabelId)
                    .filter(issue_labels::Column::IssueId.eq(*issue_id))
                    .filter(issue_labels::Column::DeletedAt.is_null())
                    .into_query(),
            ),
        )
        .filter(labels::Column::DeletedAt.is_null())
        .order_by_desc(labels::Column::CreatedAt)
        .all(&orm(pool))
        .await
        .map_err(|error| db_error(error, "expand-labels"))?;
    Ok(Value::Array(
        rows.iter()
            .map(|row| render_label_row(row, timezone))
            .collect(),
    ))
}

// ---------------------------------------------------------------------------
// Request bodies + DRF field coercion
// ---------------------------------------------------------------------------

/// Parse the request body (`is_valid()` input stage): an empty body is `{}`,
/// malformed JSON is the DRF `ParseError` (with its `JSON parse error - `
/// prefix), and any non-object JSON value is the serializer
/// `non_field_errors` — with DRF's per-type names (`int`/`float`/`bool`/
/// `str`/`list`) and `null` answering `No data provided` (all verified live).
pub fn parse_body(raw: &[u8]) -> Result<serde_json::Map<String, Value>, Denial> {
    if raw.is_empty() {
        return Ok(serde_json::Map::new());
    }
    parse_json_map(raw)
}

/// Map a body-layer failure onto this module's denials (PIDASHCONV-627).
fn map_body_error(error: super::body::BodyError) -> Denial {
    match error {
        super::body::BodyError::UnsupportedMediaType(message) => {
            Denial::UnsupportedMediaType(message)
        }
        super::body::BodyError::ParseDetail(message) => Denial::BadDetail(message),
        super::body::BodyError::ServerError => Denial::ServerError,
    }
}

/// First-surrogate per dirty top-level field (PIDASHCONV-712): the
/// charset decode leaves U+FFFD placeholders in the text while the spans
/// carry the real surrogate values; coercion needs the value per field
/// for the `ProhibitSurrogateCharactersValidator` message.
pub type FieldSurr = BTreeMap<String, u16>;

/// Attribute JSON lone-surrogate spans to top-level fields (PIDASHCONV-712).
/// Serde stays the authority for structure and error text; this auxiliary
/// CPython parse only recovers which clean top-level string holds the
/// first surrogate (dirty keys never match, exactly as in Django, and the
/// object is last-wins like serde). Anything the auxiliary parse cannot
/// attribute (failure, non-object) yields no gate — the serde path below
/// already answered.
fn json_field_surr(text: &str, surr: &[(usize, u16)]) -> FieldSurr {
    let mut out = FieldSurr::new();
    if surr.is_empty() {
        return out;
    }
    let Ok(value) = super::json::parse_json_text_spans(text, surr) else {
        return out;
    };
    let Some(object) = value.into_object() else {
        return out;
    };
    for (key, value) in object.iter() {
        let super::json::JVal::Str(text) = value else {
            continue;
        };
        if let (Some(name), Some(unit)) = (key.to_clean_string(), text.first_surrogate()) {
            out.insert(name, unit);
        }
    }
    out
}

/// Attribute form/multipart lone-surrogate spans to top-level fields
/// (PIDASHCONV-712), mirroring cycle's `jobject_from_form_map`: scalars
/// read the first span list, arrays (member UUIDs, no `CharField` gate)
/// are skipped.
fn form_field_surr(
    map: &serde_json::Map<String, Value>,
    surr: &BTreeMap<String, Vec<Vec<(usize, u16)>>>,
) -> FieldSurr {
    let mut out = FieldSurr::new();
    if surr.is_empty() {
        return out;
    }
    for (key, value) in map.iter() {
        let Value::String(text) = value else {
            continue;
        };
        let spans = surr
            .get(key)
            .and_then(|lists| lists.first())
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        if spans.is_empty() {
            continue;
        }
        if let Some(unit) = super::json::JStr::from_dirty(text, spans).first_surrogate() {
            out.insert(key.clone(), unit);
        }
    }
    out
}

/// Per-element dirtiness for the `members` list (PIDASHCONV-732),
/// index-aligned with the coerced text items: each `members` child is its
/// own top-level string input to the UUID coercion, so a dirty element
/// echoes raw into its `is not a valid UUID.` message and crashes the
/// renderer exactly like a dirty `lead`.
pub type MembersDirty = Vec<bool>;

/// Attribute JSON lone-surrogate spans to `members` elements
/// (PIDASHCONV-732): the auxiliary CPython parse (same one 712 uses for
/// fields) recovers which array elements are dirty strings, last-wins like
/// serde; a non-array `members` (or anything unattributable) yields no
/// flags — its shape error carries no echo, so there is nothing to crash.
fn json_members_dirty(text: &str, surr: &[(usize, u16)]) -> MembersDirty {
    let mut out = MembersDirty::new();
    if surr.is_empty() {
        return out;
    }
    let Ok(value) = super::json::parse_json_text_spans(text, surr) else {
        return out;
    };
    let Some(object) = value.into_object() else {
        return out;
    };
    for (key, value) in object.iter() {
        if key.to_clean_string().as_deref() != Some("members") {
            continue;
        }
        if let super::json::JVal::Array(items) = value {
            out = items
                .iter()
                .map(|item| {
                    matches!(
                        item,
                        super::json::JVal::Str(text) if text.has_surrogate()
                    )
                })
                .collect();
        } else {
            out = MembersDirty::new();
        }
    }
    out
}

/// Attribute form/multipart lone-surrogate spans to `members` elements
/// (PIDASHCONV-732): `build_form_body` aligns the `members` span lists
/// with the array items (exact-key and indexed alike), so each string
/// element reads its own slot; indexed file placeholders and dict-form
/// slots carry no spans and stay clean (their echoes render filenames
/// and `MultiValueDict` text, never a raw surrogate).
fn form_members_dirty(
    map: &serde_json::Map<String, Value>,
    surr: &BTreeMap<String, Vec<Vec<(usize, u16)>>>,
) -> MembersDirty {
    let Some(Value::Array(items)) = map.get("members") else {
        return MembersDirty::new();
    };
    let lists = surr.get("members");
    items
        .iter()
        .enumerate()
        .map(|(index, item)| {
            let Value::String(text) = item else {
                return false;
            };
            let spans: &[(usize, u16)] = lists
                .and_then(|lists| lists.get(index))
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            if spans.is_empty() {
                return false;
            }
            super::json::JStr::from_dirty(text, spans).has_surrogate()
        })
        .collect()
}

/// Content-negotiated `parse_body` (PIDASHCONV-627): empty is `{}`, form /
/// multipart arrives as its text map, JSON keeps the existing serde path
/// over the decoded text (no empty shortcut: CL>0 with empty decoded text
/// is the EOF `ParseError`). The files map carries uploads per key, the
/// surr map the first surrogate per dirty field (PIDASHCONV-712), the
/// members flags the per-element dirtiness (PIDASHCONV-732).
/// The trailing flag reports HTML (form/multipart) input for the
/// `get_value` blank rules in coercion.
fn parse_body_ct(
    headers: &HeaderMap,
    body: &[u8],
) -> Result<(super::body::FormMaps, FieldSurr, MembersDirty, bool), Denial> {
    match super::body::negotiate_body(headers, body, &super::body::MODULE_BODY_SPEC)
        .map_err(map_body_error)?
    {
        super::body::NegotiatedBody::Empty => Ok((
            (serde_json::Map::new(), BTreeMap::new()),
            FieldSurr::new(),
            MembersDirty::new(),
            false,
        )),
        super::body::NegotiatedBody::JsonText { text, surr } => {
            let fields = json_field_surr(&text, &surr);
            let members = json_members_dirty(&text, &surr);
            Ok((
                (parse_json_map(text.as_bytes())?, BTreeMap::new()),
                fields,
                members,
                false,
            ))
        }
        super::body::NegotiatedBody::Form { map, files, surr } => {
            let fields = form_field_surr(&map, &surr);
            let members = form_members_dirty(&map, &surr);
            Ok(((map, files), fields, members, true))
        }
    }
}

/// The `parse_body` serde path without the empty shortcut (PIDASHCONV-627).
fn parse_json_map(raw: &[u8]) -> Result<serde_json::Map<String, Value>, Denial> {
    match serde_json::from_slice::<Value>(raw) {
        Ok(Value::Object(map)) => Ok(map),
        Ok(Value::Null) => Err(Denial::FieldErrors(
            r#"{"non_field_errors":["No data provided"]}"#.to_owned(),
        )),
        Ok(other) => {
            let kind = match &other {
                Value::Array(_) => "list",
                Value::String(_) => "str",
                // `arbitrary_precision`: int-vs-float is `is_f64` — plain
                // integer literals (even past u64) are Python `int`.
                Value::Number(n) => {
                    if n.is_f64() {
                        "float"
                    } else {
                        "int"
                    }
                }
                Value::Bool(_) => "bool",
                Value::Null | Value::Object(_) => unreachable!("handled above"),
            };
            Err(Denial::FieldErrors(format!(
                r#"{{"non_field_errors":["Invalid data. Expected a dictionary, but got {kind}."]}}"#
            )))
        }
        Err(error) => Err(Denial::BadDetail(format!("JSON parse error - {error}"))),
    }
}

/// Content-negotiated raw-object parse for the add-issues path
/// (PIDASHCONV-627): empty is `{}`, form/multipart arrives as its text map,
/// JSON keeps the full-value serde path (a non-object 500s on `.get`).
/// Lone-surrogate spans drop here on purpose (PIDASHCONV-712): the path
/// has no `CharField` gate and invalid UUIDs answer a constant `BadError`
/// (no echo), so placeholders and surrogates behave identically.
fn parse_object_or_500_ct(
    headers: &HeaderMap,
    body: &[u8],
) -> Result<super::body::FormMaps, Denial> {
    match super::body::negotiate_body(headers, body, &super::body::MODULE_BODY_SPEC)
        .map_err(map_body_error)?
    {
        super::body::NegotiatedBody::Empty => Ok((serde_json::Map::new(), BTreeMap::new())),
        super::body::NegotiatedBody::JsonText { text, surr: _ } => {
            let bytes = text.as_bytes();
            let value: Value = serde_json::from_slice(bytes)
                .map_err(|error| Denial::BadDetail(format!("JSON parse error - {error}")))?;
            match value {
                Value::Object(map) => Ok((map, BTreeMap::new())),
                _ => Err(Denial::ServerError),
            }
        }
        super::body::NegotiatedBody::Form {
            map,
            files,
            surr: _,
        } => Ok((map, files)),
    }
}

/// A single field-coercion failure: the pre-rendered message plus whether it
/// is a per-field list (the usual shape) or an index-keyed object (list
/// children, e.g. `members`).
#[derive(Debug, Clone)]
pub struct CoerceFail {
    pub body: String,
}

/// Python `str(value)` for error echoes, over JSON values: strings verbatim,
/// bools as `True`/`False`, null as `None`, floats via
/// `paginator::py_float_str`, containers recursively with single-quoted
/// strings (verified: `"['a']" is not a valid choice.`,
/// `"[]" is not a valid UUID.`).
pub fn py_repr(value: &Value) -> String {
    match value {
        Value::Null => "None".to_owned(),
        Value::Bool(true) => "True".to_owned(),
        Value::Bool(false) => "False".to_owned(),
        Value::Number(n) => {
            if n.is_i64() {
                n.as_i64().expect("i64").to_string()
            } else if n.is_u64() {
                n.as_u64().expect("u64").to_string()
            } else {
                // `arbitrary_precision`: integer literals beyond u64 keep
                // their exact text (Python ints are unbounded); fraction /
                // exponent literals render as floats.
                let text = n.as_str();
                if text.bytes().any(|b| b == b'.' || b == b'e' || b == b'E') {
                    crate::paginator::py_float_str(n.as_f64().unwrap_or(f64::NAN))
                } else {
                    text.to_owned()
                }
            }
        }
        Value::String(s) => s.clone(),
        Value::Array(items) => {
            let parts: Vec<String> = items.iter().map(py_repr_quoted).collect();
            format!("[{}]", parts.join(", "))
        }
        Value::Object(map) => {
            let parts: Vec<String> = map
                .iter()
                .map(|(k, v)| {
                    format!(
                        "{}: {}",
                        py_repr_quoted(&Value::String(k.clone())),
                        py_repr_quoted(v)
                    )
                })
                .collect();
            format!("{{{}}}", parts.join(", "))
        }
    }
}

/// Python `repr()` for a value nested inside a container echo: strings gain
/// single quotes (with `\'`/`\\` escapes); everything else is `py_repr`.
fn py_repr_quoted(value: &Value) -> String {
    match value {
        Value::String(s) => {
            let mut out = String::with_capacity(s.len() + 2);
            out.push('\'');
            for ch in s.chars() {
                match ch {
                    '\'' => out.push_str("\\'"),
                    '\\' => out.push_str("\\\\"),
                    '\n' => out.push_str("\\n"),
                    '\r' => out.push_str("\\r"),
                    '\t' => out.push_str("\\t"),
                    c => out.push(c),
                }
            }
            out.push('\'');
            out
        }
        other => py_repr(other),
    }
}

/// DRF `CharField` over one JSON value (verified live): `null` fails unless
/// `allow_null`; bools and containers fail `Not a valid string.`; numbers
/// stringify (`str(data)`); strings strip (`trim_whitespace`, the default —
/// whitespace counts as blank for `allow_blank=False`) and the stripped value
/// is stored after the validators run in append order — max-length, null
/// characters, surrogates — collecting every failure (the model validators
/// run through the `ModelSerializer`; `surr` is the field's first
/// lone-surrogate value from the charset decode, if any). Returns the
/// validated string, or `None` when explicitly null.
pub fn coerce_char(
    value: Option<&Value>,
    allow_blank: bool,
    allow_null: bool,
    max_length: Option<usize>,
    surr: Option<u16>,
) -> Result<Option<String>, CoerceFail> {
    let fail = |body: &str| CoerceFail {
        body: body.to_owned(),
    };
    let Some(value) = value else {
        return Err(fail(r#"["This field is required."]"#));
    };
    match value {
        Value::Null => {
            if allow_null {
                Ok(None)
            } else {
                Err(fail(r#"["This field may not be null."]"#))
            }
        }
        Value::Bool(_) | Value::Array(_) | Value::Object(_) => {
            Err(fail(r#"["Not a valid string."]"#))
        }
        Value::Number(n) => {
            let text = py_repr(&Value::Number(n.clone()));
            check_max_length(&text, max_length)?;
            Ok(Some(text))
        }
        Value::String(raw) => {
            if raw.is_empty() || raw.trim().is_empty() {
                if !allow_blank {
                    return Err(fail(r#"["This field may not be blank."]"#));
                }
                return Ok(Some(String::new()));
            }
            let trimmed = raw.trim().to_owned();
            char_validators(&trimmed, max_length, surr)?;
            Ok(Some(trimmed))
        }
    }
}

/// DRF `CharField` validators in append order, mirroring cycle's gate:
/// max-length, null characters, surrogates — collecting EVERY failure
/// (verified live on cycles: a long surrogate-bearing name answers both
/// messages, compact `["e1","e2"]` separators). Length counts `len(str)`
/// — a surrogate is one char, exactly like its U+FFFD placeholder here —
/// and a surrogate always survives the trim (never whitespace), so the
/// flag computed on the raw value still holds for the trimmed one.
fn char_validators(
    trimmed: &str,
    max_length: Option<usize>,
    surr: Option<u16>,
) -> Result<(), CoerceFail> {
    let mut errors: Vec<String> = Vec::new();
    if let Some(max) = max_length {
        if trimmed.chars().count() > max {
            errors.push(format!(
                "Ensure this field has no more than {max} characters."
            ));
        }
    }
    if trimmed.contains('\u{0}') {
        errors.push("Null characters are not allowed.".to_owned());
    }
    if let Some(unit) = surr {
        errors.push(format!("Surrogate characters are not allowed: U+{unit:X}."));
    }
    if errors.is_empty() {
        return Ok(());
    }
    // Fixed texts (digits + uppercase hex only) need no escaping.
    let body = errors
        .iter()
        .map(|message| format!("\"{message}\""))
        .collect::<Vec<_>>()
        .join(",");
    Err(CoerceFail {
        body: format!("[{body}]"),
    })
}

pub(crate) fn check_max_length(text: &str, max_length: Option<usize>) -> Result<(), CoerceFail> {
    if let Some(max) = max_length {
        // DRF counts Unicode scalar values (`len(str)`).
        if text.chars().count() > max {
            return Err(CoerceFail {
                body: format!(r#"["Ensure this field has no more than {max} characters."]"#),
            });
        }
    }
    Ok(())
}

/// DRF `ChoiceField` over one JSON value (verified live): `null` fails
/// unless `allow_null`; anything whose `str()` is not a valid choice fails
/// `"{input}" is not a valid choice.` with the Python rendering (not JSON:
/// `"['a']"`, `"True"`, `"1.5"`). `dirty` is true when the value is a
/// top-level string carrying a lone surrogate (PIDASHCONV-732): it echoes
/// raw into the choice message and crashes the renderer
/// ([`Denial::RendererCrash`]), aborting the request instead of
/// collecting, hence the nested result (same shape as cycle's).
pub fn coerce_choice(
    value: Option<&Value>,
    choices: &[&str],
    dirty: bool,
) -> Result<Result<Option<String>, CoerceFail>, Denial> {
    let fail = |body: String| CoerceFail { body };
    let Some(value) = value else {
        return Ok(Err(fail(r#"["This field is required."]"#.to_owned())));
    };
    if value.is_null() {
        return Ok(Err(fail(r#"["This field may not be null."]"#.to_owned())));
    }
    if dirty {
        // A dirty top-level string never matches a clean choice, so the
        // crash precedes the membership check (nested echoes repr-escape
        // and stay clean 400s — callers only flag top-level strings).
        return Err(Denial::RendererCrash);
    }
    let text = py_repr(value);
    if choices.contains(&text.as_str()) {
        Ok(Ok(Some(text)))
    } else {
        Ok(Err(fail(format!(
            "[{}]",
            json_string(&format!(r#""{text}" is not a valid choice."#))
        ))))
    }
}

/// The outcome of coercing one user-PK input (the `lead` field and each
/// `members` child): a validated user id, or explicit null (lead only).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PkValue {
    Id(uuid::Uuid),
    Null,
}

/// DRF user-PK coercion (verified live against every JSON scalar): the
/// `ModelSerializer`-built field routes through the UUID pk-field first,
/// then the existence check over `User.objects.all()` (no `is_active`
/// filter — inactive users validate, verified live):
///
/// * missing → required; `null` → null error unless `allow_null`;
/// * `""` → `None` for `allow_null` lead (proceeds), the null error for
///   `members` children (which declare no `allow_null`);
/// * bool → `Incorrect type. Expected pk value, received bool.`;
/// * int → `UUID(int=...)` (negative/huge fail the invalid-UUID message),
///   then existence (`Invalid pk "5" - object does not exist.`);
/// * float/list/dict/str → the UUID parse, failing
///   `“<value>” is not a valid UUID.` (DRF's curly quotes) with the Python
///   rendering, else the existence check with the raw echo.
///
/// `dirty` is true when the value is a top-level string carrying a lone
/// surrogate (PIDASHCONV-732): it echoes raw into the UUID message and
/// crashes the renderer ([`Denial::RendererCrash`]), aborting the request
/// instead of collecting, hence the nested result (same shape as cycle's).
pub fn coerce_pk_shape(
    value: &Value,
    allow_null: bool,
    dirty: bool,
) -> Result<Result<PkValue, CoerceFail>, Denial> {
    let fail = |body: String| CoerceFail { body };
    match value {
        Value::Null => {
            if allow_null {
                Ok(Ok(PkValue::Null))
            } else {
                Ok(Err(fail(r#"["This field may not be null."]"#.to_owned())))
            }
        }
        Value::Bool(_) => Ok(Err(fail(format!(
            "[{}]",
            json_string("Incorrect type. Expected pk value, received bool.")
        )))),
        Value::Number(n) => {
            // `UUID(int=...)` accepts the u128 range (negatives and huge
            // values fail); the digit echo is exact even past u64 thanks to
            // `arbitrary_precision`.
            let digits = py_repr(&Value::Number(n.clone()));
            match digits.parse::<u128>().map(uuid::Uuid::from_u128) {
                Ok(id) => Ok(Ok(PkValue::Id(id))),
                Err(_) => Ok(Err(fail(invalid_uuid_message(&digits)))),
            }
        }
        Value::String(raw) => {
            if dirty {
                // A dirty `request.data` string echoes raw into the UUID
                // message and crashes the renderer (verified live).
                return Err(Denial::RendererCrash);
            }
            // `RelatedField.run_validation` forces `''` to `None` on every
            // path (verified live: JSON and form blanks behave alike) —
            // so the empty arm is shared, not HTML-only.
            if raw.is_empty() {
                if allow_null {
                    return Ok(Ok(PkValue::Null));
                }
                return Ok(Err(fail(r#"["This field may not be null."]"#.to_owned())));
            }
            match raw.parse::<uuid::Uuid>() {
                Ok(id) => Ok(Ok(PkValue::Id(id))),
                Err(_) => Ok(Err(fail(invalid_uuid_message(raw)))),
            }
        }
        Value::Array(_) | Value::Object(_) => Ok(Err(fail(invalid_uuid_message(&py_repr(value))))),
    }
}

/// DRF UUID-field invalid message with curly quotes (verified live).
pub fn invalid_uuid_message(rendered: &str) -> String {
    format!(
        "[{}]",
        json_string(&format!("\u{201c}{rendered}\u{201d} is not a valid UUID."))
    )
}

/// Float UUID echo check: a float always fails the UUID parse (verified
/// live: `“1.5” is not a valid UUID.`). `coerce_pk_shape` routes numbers
/// through the int path, so floats need their own arm — handled by testing
/// `is_f64` before calling it. This helper keeps that decision in one place.
/// `dirty` passes through to [`coerce_pk_shape`] (floats are never dirty).
pub fn coerce_pk_value(
    value: &Value,
    allow_null: bool,
    dirty: bool,
) -> Result<Result<PkValue, CoerceFail>, Denial> {
    if let Value::Number(n) = value {
        if n.is_f64() {
            return Ok(Err(CoerceFail {
                body: invalid_uuid_message(&py_repr(value)),
            }));
        }
    }
    coerce_pk_shape(value, allow_null, dirty)
}

/// Check one coerced user id against `User.objects.all()`: the full `users`
/// table with no `is_active` filter (verified live: inactive users validate
/// as lead/members).
pub async fn check_user_exists(
    pool: &PgPool,
    id: &uuid::Uuid,
    raw_echo: &str,
    site: &str,
) -> Result<(), CoerceFail> {
    let hit: Option<uuid::Uuid> = users::Entity::find()
        .select_only()
        .column(users::Column::Id)
        .filter(users::Column::Id.eq(*id))
        .limit(1)
        .into_tuple()
        .one(&orm(pool))
        .await
        .map_err(|_| CoerceFail {
            body: String::new(),
        })?;
    if hit.is_some() {
        Ok(())
    } else {
        let _ = site;
        Err(CoerceFail {
            body: format!(
                "[{}]",
                json_string(&format!(
                    r#"Invalid pk "{raw_echo}" - object does not exist."#
                ))
            ),
        })
    }
}

/// Coerce the `members` list (`ListField(child=PK, write_only)`): missing
/// is absent (not an error); null fails; non-lists fail the type message;
/// children validate as user PKs (no `allow_null`), failing index-keyed
/// (`{"0": [...]}`).
/// Render an indexed dict-form members item (`members[N]suffix`) as
/// `str(MultiValueDict)`: `<MultiValueDict: {'k': ['v'], ...}>` with
/// first-seen suffix order (verified live). Null values pop the next
/// upload and render its file repr. Returns `None` when `item` is not a
/// scan-built dict (the caller falls back to scalar coercion).
fn render_indexed_dict(item: &Value, uploads: &mut &[super::body::FilePart]) -> Option<String> {
    let Value::Array(pairs) = item else {
        return None;
    };
    let mut rendered = Vec::with_capacity(pairs.len());
    for pair in pairs {
        let Value::Object(pair) = pair else {
            return None;
        };
        if pair.len() != 1 {
            return None;
        }
        let (suffix, values) = pair.iter().next().expect("single pair");
        let Value::Array(values) = values else {
            return None;
        };
        if values.len() != 1 {
            return None;
        }
        let value = match &values[0] {
            Value::String(text) => py_repr_quoted(&Value::String(text.clone())),
            Value::Null => match uploads.split_first() {
                Some((part, rest)) => {
                    *uploads = rest;
                    upload_repr(part)
                }
                None => return None,
            },
            _ => return None,
        };
        rendered.push(format!(
            "{}: [{}]",
            py_repr_quoted(&Value::String(suffix.clone())),
            value
        ));
    }
    Some(format!("<MultiValueDict: {{{}}}>", rendered.join(", ")))
}

/// `UploadedFile.__repr__`: `<Class: name (content_type)>` (verified live).
fn upload_repr(part: &super::body::FilePart) -> String {
    let class = if part.in_memory {
        "InMemoryUploadedFile"
    } else {
        "TemporaryUploadedFile"
    };
    format!("<{class}: {} ({})>", part.filename, part.content_type)
}

pub fn coerce_members_shape(value: Option<&Value>) -> Result<Option<Vec<Value>>, CoerceFail> {
    let Some(value) = value else {
        return Ok(None);
    };
    match value {
        Value::Null => Err(CoerceFail {
            body: r#"["This field may not be null."]"#.to_owned(),
        }),
        Value::Array(items) => Ok(Some(items.clone())),
        Value::Bool(_) => Err(CoerceFail {
            body: r#"["Expected a list of items but got type \"bool\"."]"#.to_owned(),
        }),
        // `type(data).__name__`: ints (even past u64) are `int`, fraction /
        // exponent literals are `float` — `is_f64`, not `as_i64`.
        Value::Number(n) => Err(CoerceFail {
            body: if n.is_f64() {
                r#"["Expected a list of items but got type \"float\"."]"#.to_owned()
            } else {
                r#"["Expected a list of items but got type \"int\"."]"#.to_owned()
            },
        }),
        Value::Object(_) => Err(CoerceFail {
            body: r#"["Expected a list of items but got type \"dict\"."]"#.to_owned(),
        }),
        Value::String(_) => Err(CoerceFail {
            body: r#"["Expected a list of items but got type \"str\"."]"#.to_owned(),
        }),
    }
}

/// Validated write fields for create/update, in `Meta.fields` order. `None`
/// means absent (PATCH leaves it); `Some(None)` means explicit null (PATCH
/// clears nullable fields).
#[derive(Debug, Clone, Default)]
pub struct ModuleWrite {
    pub name: Option<String>,
    pub description: Option<String>,
    pub start_date: Option<Option<chrono::NaiveDate>>,
    pub target_date: Option<Option<chrono::NaiveDate>>,
    pub status: Option<String>,
    pub lead: Option<Option<uuid::Uuid>>,
    pub members: Option<Vec<uuid::Uuid>>,
    pub external_source: Option<Option<String>>,
    pub external_id: Option<Option<String>>,
}

/// Django `parse_date` (the `iso-8601` input format DRF's `DateField`
/// uses): `date.fromisoformat` first, so besides `YYYY-MM-DD` it also
/// accepts basic `YYYYMMDD` and ISO week dates (`YYYY-Www[-D]` /
/// `YYYYWww[D]`, the day defaulting to Monday). Ordinal dates are rejected
/// by CPython and stay rejected here. Returns the parsed date for writes.
pub fn parse_module_date(text: &str) -> Option<chrono::NaiveDate> {
    parse_calendar_date(text)
        .or_else(|| parse_basic_date(text))
        .or_else(|| parse_week_date(text))
}

/// Extended calendar `YYYY-M-D`: 4-digit year, 1-2 digit ASCII month/day,
/// plus a real calendar day.
fn parse_calendar_date(text: &str) -> Option<chrono::NaiveDate> {
    let parts: Vec<&str> = text.split('-').collect();
    if parts.len() != 3 {
        return None;
    }
    let (year, month, day) = (parts[0], parts[1], parts[2]);
    if year.len() != 4
        || month.is_empty()
        || month.len() > 2
        || day.is_empty()
        || day.len() > 2
        || !year.bytes().all(|b| b.is_ascii_digit())
        || !month.bytes().all(|b| b.is_ascii_digit())
        || !day.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let year: i32 = year.parse().ok()?;
    let month: u32 = month.parse().ok()?;
    let day: u32 = day.parse().ok()?;
    chrono::NaiveDate::from_ymd_opt(year, month, day)
}

/// Basic calendar `YYYYMMDD`: exactly 8 ASCII digits (CPython rejects any
/// other width), year 1-9999, plus a real calendar day.
fn parse_basic_date(text: &str) -> Option<chrono::NaiveDate> {
    if text.len() != 8 || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let year: i32 = text[0..4].parse().ok()?;
    let month: u32 = text[4..6].parse().ok()?;
    let day: u32 = text[6..8].parse().ok()?;
    if !(1..=9999).contains(&year) {
        return None;
    }
    chrono::NaiveDate::from_ymd_opt(year, month, day)
}

/// ISO week dates: `YYYY-Www[-D]` and `YYYYWww[D]` (uppercase `W`,
/// zero-padded week, 1-digit day defaulting to Monday). Mixed dashes,
/// week 00, day 0/8, year 0, week 53 in short years, and results past
/// `9999-12-31` are all rejected, matching CPython.
fn parse_week_date(text: &str) -> Option<chrono::NaiveDate> {
    let bytes = text.as_bytes();
    // Fixed shapes only; unpadded weeks, 2-digit days, lowercase `w` and
    // mixed-dash forms fall out here.
    let (year, week, day): (&[u8], &[u8], &[u8]) = match bytes.len() {
        10 if bytes[4] == b'-' && bytes[5] == b'W' && bytes[8] == b'-' => {
            (&bytes[0..4], &bytes[6..8], &bytes[9..10])
        }
        8 if bytes[4] == b'-' && bytes[5] == b'W' => (&bytes[0..4], &bytes[6..8], b"1"),
        8 if bytes[4] == b'W' => (&bytes[0..4], &bytes[5..7], &bytes[7..8]),
        7 if bytes[4] == b'W' => (&bytes[0..4], &bytes[5..7], b"1"),
        _ => return None,
    };
    if !year.iter().all(|b| b.is_ascii_digit())
        || !week.iter().all(|b| b.is_ascii_digit())
        || !day.iter().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let year: i32 = std::str::from_utf8(year).ok()?.parse().ok()?;
    let week: u32 = std::str::from_utf8(week).ok()?.parse().ok()?;
    let day: u32 = std::str::from_utf8(day).ok()?.parse().ok()?;
    if !(1..=9999).contains(&year) || !(1..=53).contains(&week) {
        return None;
    }
    let weekday = match day {
        1 => chrono::Weekday::Mon,
        2 => chrono::Weekday::Tue,
        3 => chrono::Weekday::Wed,
        4 => chrono::Weekday::Thu,
        5 => chrono::Weekday::Fri,
        6 => chrono::Weekday::Sat,
        7 => chrono::Weekday::Sun,
        _ => return None,
    };
    let date = chrono::NaiveDate::from_isoywd_opt(year, week, weekday)?;
    // CPython overflows past year 9999 (e.g. `9999-W52-7` is out of range
    // for `date`); chrono's range is wider, so the cap is enforced here.
    use chrono::Datelike;
    if date.year() > 9999 {
        return None;
    }
    Some(date)
}

/// Coerce the create/update body field by field (DRF field order =
/// `Meta.fields` order; errors keyed the same way). `partial` selects PATCH
/// semantics (every field optional). Date failures reuse the services
/// layer's `DRF_DATE_FORMAT_MESSAGE` (verified against DRF's `DateField`).
/// `field_surr` carries the first surrogate per dirty field for the
/// `CharField` validator (PIDASHCONV-712) and the dirty flags for the
/// echoing `status` / `lead` coercions; `members_dirty` carries the
/// per-element flags for the `members` children (PIDASHCONV-732).
pub async fn coerce_write(
    pool: &PgPool,
    body: &serde_json::Map<String, Value>,
    partial: bool,
    files: &super::body::FilesMap,
    html: bool,
    field_surr: &FieldSurr,
    members_dirty: &MembersDirty,
) -> Result<ModuleWrite, Denial> {
    use pidash_services::v1_cycles_modules::module_shapes as shapes;
    let mut errors: Vec<(String, String)> = Vec::new();
    let mut write = ModuleWrite::default();

    // Uploads (PIDASHCONV-627): same file-wins shadowing as cycle.rs, except
    // `members` keeps its text list (list fields append files after texts)
    // and `status` receives the file's name (ChoiceField `str(data)`).
    let mut effective = body.clone();
    for key in files.keys() {
        if key != "members" {
            effective.remove(key);
        }
    }
    if let Some(parts) = files.get("status") {
        if let Some(last) = parts.last() {
            effective.insert("status".to_owned(), Value::String(last.filename.clone()));
        }
    }
    let body = &effective;
    // A dummy non-string for the file-is-not-a-string arms (bool fails
    // `CharField` exactly like an upload does).
    let file_marker = Value::Bool(true);
    // name: CharField(max 255, blank=False, null=False); required unless partial.
    if files.contains_key("name") {
        match coerce_char(Some(&file_marker), false, false, Some(255), None) {
            Err(fail) => errors.push(("name".to_owned(), fail.body)),
            Ok(_) => unreachable!("upload is never a valid string"),
        }
    }
    match body.get("name") {
        None if partial => {}
        // Filed keys were shadowed above and their error is already pushed.
        None if files.contains_key("name") => {}
        value => match coerce_char(
            value,
            false,
            false,
            Some(255),
            field_surr.get("name").copied(),
        ) {
            Ok(Some(name)) => write.name = Some(name),
            Ok(None) => {}
            Err(fail) => errors.push(("name".to_owned(), fail.body)),
        },
    }
    // description: CharField(blank=True); missing/None handled.
    if files.contains_key("description") {
        match coerce_char(Some(&file_marker), true, false, None, None) {
            Err(fail) => errors.push(("description".to_owned(), fail.body)),
            Ok(_) => unreachable!("upload is never a valid string"),
        }
    }
    match body.get("description") {
        None => {}
        Some(Value::Null) => errors.push((
            "description".to_owned(),
            r#"["This field may not be null."]"#.to_owned(),
        )),
        value => match coerce_char(
            value,
            true,
            false,
            None,
            field_surr.get("description").copied(),
        ) {
            Ok(Some(description)) => write.description = Some(description),
            Ok(None) => {}
            Err(fail) => errors.push(("description".to_owned(), fail.body)),
        },
    }
    // start_date / target_date: DateField(null=True); missing absent,
    // explicit null clears (PATCH distinguishes the two, so the null arm
    // runs before validation).
    for key in ["start_date", "target_date"] {
        if files.contains_key(key) {
            errors.push((
                key.to_owned(),
                format!("[{}]", json_string(shapes::DRF_DATE_FORMAT_MESSAGE)),
            ));
        }
        match body.get(key) {
            None => {}
            Some(Value::Null) => {
                if key == "start_date" {
                    write.start_date = Some(None);
                } else {
                    write.target_date = Some(None);
                }
            }
            // HTML blank dates are `None` (`Field.get_value`:
            // present-`''` + `allow_null`, no `allow_blank` — verified
            // live: PATCH clears). JSON `''` stays the invalid message.
            Some(Value::String(text)) if html && text.is_empty() => {
                if key == "start_date" {
                    write.start_date = Some(None);
                } else {
                    write.target_date = Some(None);
                }
            }
            Some(Value::String(text)) => match parse_module_date(text) {
                Some(date) => {
                    if key == "start_date" {
                        write.start_date = Some(Some(date));
                    } else {
                        write.target_date = Some(Some(date));
                    }
                }
                None => errors.push((
                    key.to_owned(),
                    format!("[{}]", json_string(shapes::DRF_DATE_FORMAT_MESSAGE)),
                )),
            },
            Some(_) => errors.push((
                key.to_owned(),
                format!("[{}]", json_string(shapes::DRF_DATE_FORMAT_MESSAGE)),
            )),
        }
    }
    // status: ChoiceField(6); missing absent. The choice list comes from
    // the types layer's `ModuleStatus::ALL` (single source of truth). An
    // upload shadows the text (the filename is coerced, never dirty), so
    // the dirty flag only applies to the text value (PIDASHCONV-732).
    match body.get("status") {
        None => {}
        value => {
            use pidash_types::v1_cycles_modules::module_shapes::ModuleStatus;
            let choices: [&str; 6] = std::array::from_fn(|index| ModuleStatus::ALL[index].as_str());
            let dirty = !files.contains_key("status") && field_surr.contains_key("status");
            match coerce_choice(value, &choices, dirty) {
                Ok(Ok(Some(status))) => write.status = Some(status),
                Ok(Ok(None)) => {}
                Ok(Err(fail)) => errors.push(("status".to_owned(), fail.body)),
                Err(denial) => return Err(denial),
            }
        }
    }
    // lead: user PK (allow_null); missing absent; "" -> None on every
    // path (`RelatedField.run_validation` forces empty strings to `None`
    // — verified live: JSON `{"lead": ""}` 201s like the form blank). A
    // file fails the UUID parse with the upload's name as the echo
    // (verified live; Django `UploadedFile.__str__` is the filename).
    if let Some(parts) = files.get("lead") {
        if let Some(last) = parts.last() {
            errors.push(("lead".to_owned(), invalid_uuid_message(&last.filename)));
        }
    }
    match body.get("lead") {
        None => {}
        // An upload shadows the text (removed above, so the text is never
        // coerced alongside a file); the dirty flag only ever marks the
        // text value (PIDASHCONV-732).
        Some(value) => match coerce_pk_value(value, true, field_surr.contains_key("lead")) {
            Ok(Ok(PkValue::Null)) => write.lead = Some(None),
            Ok(Ok(PkValue::Id(id))) => {
                let echo = match value {
                    Value::Number(_) => py_repr(value),
                    Value::String(s) => s.clone(),
                    _ => py_repr(value),
                };
                match check_user_exists(pool, &id, &echo, "lead-exists").await {
                    Ok(()) => write.lead = Some(Some(id)),
                    Err(fail) => {
                        if fail.body.is_empty() {
                            return Err(Denial::ServerError);
                        }
                        errors.push(("lead".to_owned(), fail.body));
                    }
                }
            }
            Ok(Err(fail)) => errors.push(("lead".to_owned(), fail.body)),
            Err(denial) => return Err(denial),
        },
    }
    // members: list of user PKs; missing absent. Uploads append after the
    // text values at shifted indexes (verified live: `{"1":[...]}` for one
    // text plus one file); each file echoes its own filename. Indexed keys
    // (`members[N]`, `members[N]suffix`) instead resolve positionally: a
    // null item is the next upload's filename echo, and a dict-form item
    // renders the `MultiValueDict` echo (form parsing otherwise never
    // emits nulls or nested arrays, so the shapes are unambiguous).
    let member_files = files.get("members");
    match coerce_members_shape(body.get("members")) {
        Ok(maybe_items) => {
            let texts: &[Value] = maybe_items.as_deref().unwrap_or(&[]);
            let mut uploads: &[super::body::FilePart] =
                member_files.map(Vec::as_slice).unwrap_or(&[]);
            if maybe_items.is_none() && uploads.is_empty() {
                // missing absent
            } else {
                let mut ids = Vec::with_capacity(texts.len());
                let mut child_errors: Vec<(usize, String)> = Vec::new();
                for (index, item) in texts.iter().enumerate() {
                    // Indexed-file placeholder (HTML only): the next upload
                    // echoes its filename at this list position.
                    if html && item.is_null() {
                        match uploads.split_first() {
                            Some((part, rest)) => {
                                uploads = rest;
                                child_errors.push((index, invalid_uuid_message(&part.filename)));
                            }
                            None => child_errors
                                .push((index, r#"["This field may not be null."]"#.to_owned())),
                        }
                        continue;
                    }
                    // Indexed dict-form (HTML only): `{suffix: [value]}`
                    // pairs render the `MultiValueDict` echo, popping
                    // uploads for null values.
                    if html {
                        if let Some(echo) = render_indexed_dict(item, &mut uploads) {
                            child_errors.push((index, invalid_uuid_message(&echo)));
                            continue;
                        }
                    }
                    // Each element carries its own dirty flag (PIDASHCONV-732);
                    // missing slots (unattributable input) read clean.
                    let dirty = members_dirty.get(index).copied().unwrap_or(false);
                    match coerce_pk_value(item, false, dirty) {
                        Ok(Ok(PkValue::Null)) => child_errors
                            .push((index, r#"["This field may not be null."]"#.to_owned())),
                        Ok(Ok(PkValue::Id(id))) => {
                            let echo = match item {
                                Value::Number(_) => py_repr(item),
                                Value::String(s) => s.clone(),
                                _ => py_repr(item),
                            };
                            match check_user_exists(pool, &id, &echo, "members-exists").await {
                                Ok(()) => ids.push(id),
                                Err(fail) => {
                                    if fail.body.is_empty() {
                                        return Err(Denial::ServerError);
                                    }
                                    child_errors.push((index, fail.body));
                                }
                            }
                        }
                        Ok(Err(fail)) => child_errors.push((index, fail.body)),
                        Err(denial) => return Err(denial),
                    }
                }
                for (offset, part) in uploads.iter().enumerate() {
                    child_errors.push((texts.len() + offset, invalid_uuid_message(&part.filename)));
                }
                if child_errors.is_empty() {
                    write.members = Some(ids);
                } else {
                    let parts: Vec<String> = child_errors
                        .iter()
                        .map(|(index, body)| format!("\"{index}\":{body}"))
                        .collect();
                    errors.push(("members".to_owned(), format!("{{{}}}", parts.join(","))));
                }
            }
        }
        Err(fail) => errors.push(("members".to_owned(), fail.body)),
    }
    // external_source / external_id: CharField(max 255, blank+null).
    for key in ["external_source", "external_id"] {
        if files.contains_key(key) {
            match coerce_char(Some(&file_marker), true, true, Some(255), None) {
                Err(fail) => errors.push((key.to_owned(), fail.body)),
                Ok(_) => unreachable!("upload is never a valid string"),
            }
        }
        match body.get(key) {
            None => {}
            Some(Value::Null) => {
                if key == "external_source" {
                    write.external_source = Some(None);
                } else {
                    write.external_id = Some(None);
                }
            }
            value => {
                match coerce_char(value, true, true, Some(255), field_surr.get(key).copied()) {
                    Ok(value) => {
                        if key == "external_source" {
                            write.external_source = Some(value);
                        } else {
                            write.external_id = Some(value);
                        }
                    }
                    Err(fail) => errors.push((key.to_owned(), fail.body)),
                }
            }
        }
    }

    if !errors.is_empty() {
        let parts: Vec<String> = errors
            .iter()
            .map(|(key, body)| format!("{}:{body}", json_string(key)))
            .collect();
        return Err(Denial::FieldErrors(format!("{{{}}}", parts.join(","))));
    }
    Ok(write)
}

// ---------------------------------------------------------------------------
// Pagination + ordering
// ---------------------------------------------------------------------------

/// One paginated window over a fully-fetched row list
/// (`utils/paginator.py:402-463`). Reads fetch the whole project-scoped
/// list like the D-19 handlers (bounded data, exact `total_count`), slice
/// the window, render the page rows (async: `?expand=` queries), then wrap
/// the envelope.
pub struct PageWindow {
    pub per_page: i64,
    pub cursor: crate::paginator::Cursor,
    pub start: usize,
    pub stop: usize,
    pub has_more: bool,
}

/// Parse `per_page`/`cursor` (400s) and slice the window (negative slices
/// 500, exactly like Django). `total` is the full row count.
pub fn page_window(query: &QueryMap, total: usize) -> Result<PageWindow, Denial> {
    use crate::paginator::{offset_window, parse_per_page, Cursor};
    let per_page = parse_per_page(query_last(query, "per_page").as_deref(), 1000, 1000)
        .map_err(page_denial)?;
    let cursor_raw = query_last(query, "cursor").unwrap_or_else(|| format!("{per_page}:0:0"));
    let cursor = Cursor::from_string(&cursor_raw).map_err(page_denial)?;
    let window = offset_window(per_page, cursor.offset, cursor.value, cursor.is_prev, None)
        .map_err(page_denial)?;
    // `queryset[offset:stop]` over the evaluated rows.
    let start = (window.offset as usize).min(total);
    let stop = (window.stop as usize).min(total);
    // Backwards walk with a mismatched cursor value reads nothing
    // (`results[-(limit+1):]` on the lazy queryset raises into the 500).
    if !cursor.value.equals_limit(per_page) && cursor.is_prev {
        return Err(Denial::ServerError);
    }
    let window_len = stop.saturating_sub(start);
    let has_more = window_len as i64 > per_page;
    // `results[:limit]` over the evaluated window (negative limits already
    // errored in `offset_window`).
    let trim = usize::try_from(per_page)
        .unwrap_or(usize::MAX)
        .min(window_len);
    Ok(PageWindow {
        per_page,
        cursor,
        start,
        stop: start.saturating_add(trim),
        has_more,
    })
}

/// Wrap rendered page rows in the 12-key envelope.
pub fn page_envelope(
    window: &PageWindow,
    total_count: usize,
    results: Vec<Value>,
) -> Result<Response, Denial> {
    use crate::paginator::{max_hits, next_cursor, prev_cursor, PageResponse};
    let total = i64::try_from(total_count).unwrap_or(i64::MAX);
    let total_pages = max_hits(total, window.per_page).map_err(page_denial)?;
    let next = next_cursor(window.per_page, window.cursor.offset, window.has_more);
    let prev = prev_cursor(window.per_page, window.cursor.offset);
    let body = PageResponse {
        grouped_by: None,
        sub_grouped_by: None,
        total_count: total,
        next_cursor: next.to_string(),
        prev_cursor: prev.to_string(),
        next_page_results: window.has_more,
        prev_page_results: window.cursor.offset > 0,
        count: results.len(),
        total_pages,
        total_results: total,
        extra_stats: None,
        results,
    };
    serde_json::to_string(&body)
        .map(json_ok)
        .map_err(|error| db_error(error, "page-render"))
}

/// Map paginator failures to the exact Django responses (same mapping as
/// the D-19 handlers): `ParseError` 400s for `per_page`/`cursor`/offset
/// errors, the generic 500 for zero limits and negative slices.
pub fn page_denial(error: crate::paginator::PageError) -> Denial {
    use crate::paginator::PageError as E;
    match error {
        E::InvalidPerPage
        | E::PerPageTooLarge(_)
        | E::InvalidCursor
        | E::OffsetTooLarge
        | E::NegativeOffset => Denial::BadDetail(error.detail()),
        E::ZeroLimit | E::NegativeSlice | E::NonFiniteCursor | E::MissingOrderKey => {
            Denial::ServerError
        }
    }
}

/// Resolve the module-issues GET `?order_by=` (default `created_at`,
/// ascending) against what Django's `.order_by()` accepts at
/// `views/module.py:618` (PIDASHCONV-510/511; every arm verified against
/// live `str(query)` output): the exact `?` (random — `-?` is a
/// `FieldError`, never random), the two annotations that exist at order
/// time (`sub_issues_count`, `bridge_id` — `link_count`/
/// `attachment_count` are annotated after and `FieldError`), bare-FK
/// names by the related model's `Meta.ordering` (`type` excepted:
/// `IssueType` has no ordering, so Django orders it by the local
/// `type_id`), bare-M2M names (`assignees`, `labels`), and
/// single-level traversals onto the already-joined tables. Anything
/// else runs quoted onto its table and fails at the database, exactly
/// like Django's `FieldError`-at-evaluation → generic 500.
pub fn resolve_issue_order(
    raw: Option<&str>,
) -> pidash_db::v1_cycles_modules::module_queries::OrderBy {
    use pidash_db::v1_cycles_modules::module_queries::{
        issue_traversal_table, M2MOrder, OrderBy, RelatedOrder,
    };
    if raw == Some("?") {
        return OrderBy::random();
    }
    const EARLY_ANNOTATIONS: [&str; 2] = ["sub_issues_count", "bridge_id"];
    let text = raw.unwrap_or("created_at");
    let (descending, column) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text),
    };
    if EARLY_ANNOTATIONS.contains(&column) {
        return OrderBy::alias(column, descending);
    }
    // `type` is the only FK Django orders by its local column:
    // `IssueType` has no `Meta.ordering`, so `order_by=type` renders
    // `ORDER BY "issues"."type_id"` with no join (live str(query)).
    if column == "type" {
        return OrderBy::new("type_id", descending);
    }
    // Bare FKs (and the reverse FK `issue_module`) order by the
    // related `Meta.ordering` (PIDASHCONV-511).
    if let Some(which) = match column {
        "state" => Some(RelatedOrder::State),
        "project" => Some(RelatedOrder::Project),
        "workspace" => Some(RelatedOrder::Workspace),
        "parent" => Some(RelatedOrder::Parent),
        "created_by" => Some(RelatedOrder::CreatedBy),
        "updated_by" => Some(RelatedOrder::UpdatedBy),
        "estimate_point" => Some(RelatedOrder::EstimatePoint),
        "assigned_pod" => Some(RelatedOrder::AssignedPod),
        "issue_module" => Some(RelatedOrder::IssueModule),
        _ => None,
    } {
        return OrderBy::related(which, descending);
    }
    if column == "assignees" {
        return OrderBy::m2m(M2MOrder::Assignees, descending);
    }
    if column == "labels" {
        return OrderBy::m2m(M2MOrder::Labels, descending);
    }
    if let Some((head, tail)) = column.split_once("__") {
        if let Some(table) = issue_traversal_table(head) {
            return OrderBy::table(table, tail, descending);
        }
    }
    OrderBy::new(column, descending)
}

/// Envelope totals for the module-issues page: `rows.len()` — except
/// the M2M orderings multiply rows per through-row while Django's
/// `queryset.count()` trims the ordering-only joins, so M2M totals
/// count distinct issue ids (PIDASHCONV-510; live bridges are unique
/// per issue+module, so only ordering joins can multiply here). The
/// PIDASHCONV-511 related-ordering joins are to-one `LEFT JOIN`s, so
/// they never multiply and keep `rows.len()`. The page window itself
/// still slices the multiplied rows, exactly like Django's
/// `queryset[offset:stop]`.
fn envelope_total(
    order: &pidash_db::v1_cycles_modules::module_queries::OrderBy,
    rows: &[Row],
) -> Result<usize, Denial> {
    use pidash_db::v1_cycles_modules::module_queries::OrderTarget;
    if !matches!(order.target, OrderTarget::M2M(_)) {
        return Ok(rows.len());
    }
    let mut ids = Vec::with_capacity(rows.len());
    for row in rows {
        ids.push(row_uuid(row, "id", "module-issues-total")?);
    }
    Ok(count_distinct(ids))
}

/// Count distinct values (the M2M envelope total).
fn count_distinct(ids: Vec<uuid::Uuid>) -> usize {
    use std::collections::HashSet;
    ids.into_iter().collect::<HashSet<_>>().len()
}

// ---------------------------------------------------------------------------
// Reads
// ---------------------------------------------------------------------------

/// The `Project` columns the module views touch (`module_view` gates
/// `validate()`; `workspace_id` re-stamps).
#[derive(Debug, Clone, FromQueryResult)]
pub struct ProjectRow {
    pub id: uuid::Uuid,
    pub workspace_id: uuid::Uuid,
    pub module_view: bool,
    pub identifier: String,
}

/// The live project row by pk, optionally pinned to a workspace
/// (`Project.objects.get(pk=..., workspace__slug=...)` /
/// `Project.objects.filter(pk=...).first()`).
async fn project_row(
    pool: &PgPool,
    project_id: &uuid::Uuid,
    workspace_id: Option<&uuid::Uuid>,
    site: &str,
) -> Result<Option<ProjectRow>, Denial> {
    let mut query = projects::Entity::find()
        .select_only()
        .columns([
            projects::Column::Id,
            projects::Column::WorkspaceId,
            projects::Column::ModuleView,
            projects::Column::Identifier,
        ])
        .filter(projects::Column::Id.eq(*project_id))
        .filter(projects::Column::DeletedAt.is_null());
    if let Some(workspace_id) = workspace_id {
        query = query.filter(projects::Column::WorkspaceId.eq(*workspace_id));
    }
    query
        .into_model::<ProjectRow>()
        .one(&orm(pool))
        .await
        .map_err(|error| db_error(error, site))
}

/// `Project.objects.get(pk=..., workspace__slug=...)`: the live project row
/// in this workspace, else the 404 branch.
pub async fn fetch_project(
    pool: &PgPool,
    project_id: &uuid::Uuid,
    workspace_id: &uuid::Uuid,
) -> Result<ProjectRow, Denial> {
    project_row(pool, project_id, Some(workspace_id), "project-get")
        .await?
        .ok_or(Denial::NotFound)
}

/// `instance.members.all()`: membership ids in `User` `-created_at`
/// order (the M2M queryset's default ordering, verified live), including
/// soft-deleted rows — Django's M2M manager joins the through table with
/// no soft-delete filter (`serializers/module.py:203-206`, PIDASHCONV-1418).
pub async fn fetch_members(
    pool: &PgPool,
    module_id: &uuid::Uuid,
) -> Result<Vec<uuid::Uuid>, Denial> {
    module_members::Entity::find()
        .select_only()
        .column(module_members::Column::MemberId)
        .join(
            JoinType::InnerJoin,
            module_members::Entity::belongs_to(users::Entity)
                .from(module_members::Column::MemberId)
                .to(users::Column::Id)
                .into(),
        )
        .filter(module_members::Column::ModuleId.eq(*module_id))
        .order_by_desc(users::Column::CreatedAt)
        .into_tuple()
        .all(&orm(pool))
        .await
        .map_err(|error| db_error(error, "members-list"))
}

/// `IssueAssignee` / `IssueLabel` id lists in `-created_at` order (both
/// models' default ordering).
pub async fn fetch_assignees(
    pool: &PgPool,
    issue_id: &uuid::Uuid,
) -> Result<Vec<uuid::Uuid>, Denial> {
    issue_assignees::Entity::find()
        .select_only()
        .column(issue_assignees::Column::AssigneeId)
        .filter(issue_assignees::Column::IssueId.eq(*issue_id))
        .filter(issue_assignees::Column::DeletedAt.is_null())
        .order_by_desc(issue_assignees::Column::CreatedAt)
        .into_tuple()
        .all(&orm(pool))
        .await
        .map_err(|error| db_error(error, "assignees-list"))
}

pub async fn fetch_issue_labels(
    pool: &PgPool,
    issue_id: &uuid::Uuid,
) -> Result<Vec<uuid::Uuid>, Denial> {
    issue_labels::Entity::find()
        .select_only()
        .column(issue_labels::Column::LabelId)
        .filter(issue_labels::Column::IssueId.eq(*issue_id))
        .filter(issue_labels::Column::DeletedAt.is_null())
        .order_by_desc(issue_labels::Column::CreatedAt)
        .into_tuple()
        .all(&orm(pool))
        .await
        .map_err(|error| db_error(error, "issue-labels-list"))
}

/// `Module.objects.get(pk=...)`: the live module row by pk, every column.
fn live_module_by_pk(pk: uuid::Uuid) -> sea_orm::Select<modules::Entity> {
    modules::Entity::find()
        .filter(modules::Column::Id.eq(pk))
        .filter(modules::Column::DeletedAt.is_null())
}

/// `Module.objects.get(workspace__slug=..., project_id=..., pk=...)`: the
/// live module row in this tenant, every module column (the `workspaces`
/// join adds none).
fn live_module_in_tenant(
    slug: &str,
    project_id: &uuid::Uuid,
    pk: &uuid::Uuid,
) -> sea_orm::Select<modules::Entity> {
    modules::Entity::find()
        .join(JoinType::InnerJoin, modules::Relation::Workspaces.def())
        .filter(workspaces::Column::Slug.eq(slug))
        .filter(modules::Column::ProjectId.eq(*project_id))
        .filter(modules::Column::Id.eq(*pk))
        .filter(modules::Column::DeletedAt.is_null())
}

/// `IssueSerializer.get_url` (`serializers/issue.py:126-137`):
/// `{base}/{slug}/browse/{identifier}-{sequence}`; omitted when neither
/// `WEB_URL` nor `APP_BASE_URL` is configured.
pub fn issue_url(
    state: &AppState,
    slug: &str,
    identifier: &str,
    sequence_id: i32,
) -> Option<String> {
    web_base_url(state).map(|base| format!("{base}/{slug}/browse/{identifier}-{sequence_id}"))
}

/// The rewrite for the members list (`validate()`): keep only ids that are
/// project members, in `ProjectMember` `-created_at` order (the queryset's
/// default ordering, verified live).
pub async fn rewrite_members(
    pool: &PgPool,
    project_id: &uuid::Uuid,
    member_ids: &[uuid::Uuid],
) -> Result<Vec<uuid::Uuid>, Denial> {
    if member_ids.is_empty() {
        return Ok(Vec::new());
    }
    project_members::Entity::find()
        .select_only()
        .column(project_members::Column::MemberId)
        .filter(project_members::Column::ProjectId.eq(*project_id))
        .filter(project_members::Column::MemberId.is_in(member_ids.iter().copied()))
        .filter(project_members::Column::DeletedAt.is_null())
        .order_by_desc(project_members::Column::CreatedAt)
        .into_tuple()
        .all(&orm(pool))
        .await
        .map_err(|error| db_error(error, "members-rewrite"))
}

// ---------------------------------------------------------------------------
// Reads: module list / detail / archived list
// ---------------------------------------------------------------------------

/// `GET .../modules/` (`views/module.py:76-132`): the gate runs before
/// pagination parsing (a denied caller gets 403 even with a bad cursor);
/// `?order_by=` is ignored (the queryset hardcodes `-created_at`).
pub async fn list_modules_inner(
    state: &AppState,
    headers: &HeaderMap,
    slug: &str,
    project_raw: &str,
    query: &QueryMap,
) -> Result<Response, Denial> {
    use crate::paginator::{parse_per_page, Cursor};
    use pidash_services::operations::authz::ProjectRef;
    use pidash_services::operations::module::list as module_list;

    let pre = preamble(state, headers, slug).await?;
    pre.workspace_id.ok_or(Denial::Forbidden)?;
    let deps = state.v1_deps().ok_or(Denial::ServerError)?;
    let op_actor = module_op_actor(&pre.actor, headers);
    let grant = module_list::authorize(&deps, &op_actor, ProjectRef::from_path(slug, project_raw))
        .await
        .map_err(module_op_denial)?;
    // Gate passed: activate the stored zone now (`TimezoneMixin.initial`
    // runs after permissions; an unknown zone 400s only for survivors).
    let timezone = activate_timezone(pre.actor.timezone.as_deref())?;
    let per_page = parse_per_page(query_last(query, "per_page").as_deref(), 1000, 1000)
        .map_err(page_denial)?;
    let cursor_raw = query_last(query, "cursor").unwrap_or_else(|| format!("{per_page}:0:0"));
    let cursor = Cursor::from_string(&cursor_raw).map_err(page_denial)?;
    let page = module_list::list_with_authz(
        &deps,
        &grant,
        &module_list::ModuleListQuery::v1(per_page, cursor),
    )
    .await
    .map_err(module_list_denial)?;
    let fields = fields_param(query, "fields");
    let expand = fields_param(query, "expand");
    let mut results = Vec::with_capacity(page.rows.len());
    for row in &page.rows {
        results.push(
            render_module_list_row(&deps, row, &timezone, fields.as_deref(), expand.as_deref())
                .await?,
        );
    }
    let window = PageWindow {
        per_page,
        cursor,
        start: 0,
        stop: page.rows.len(),
        has_more: page.has_more,
    };
    page_envelope(&window, page.total_count, results)
}

/// Map a shared module-list failure onto the v1 wire denial.
fn module_list_denial(error: pidash_services::operations::module::list::ModuleListError) -> Denial {
    use pidash_services::operations::module::list::ModuleListError as E;
    match error {
        E::Auth(error) => module_op_denial(error),
        E::BadDetail(message) => Denial::BadDetail(message),
        E::ServerError => Denial::ServerError,
    }
}

/// `GET .../modules/<pk>/` (`views/module.py:271-286`).
pub async fn retrieve_module_inner(
    state: &AppState,
    headers: &HeaderMap,
    slug: &str,
    project_raw: &str,
    pk: &uuid::Uuid,
    query: &QueryMap,
) -> Result<Response, Denial> {
    let pre = preamble(state, headers, slug).await?;
    let workspace_id = pre.workspace_id.ok_or(Denial::Forbidden)?;
    let project_id = rewrite_project_id(&pre.pool, slug, project_raw).await?;
    require_gate(
        &pre.pool,
        &workspace_id,
        slug,
        &pre.actor.id,
        &project_id,
        "GET",
        PATH_MODULE_DETAIL,
    )
    .await?;
    // Gate passed: activate the stored zone now (`TimezoneMixin.initial`
    // runs after permissions; an unknown zone 400s only for survivors).
    let timezone = activate_timezone(pre.actor.timezone.as_deref())?;
    let scope = TenantScope { slug, project_id };
    let stmt = queries::module_detail(&queries::OrderBy::default_module(), &scope, *pk);
    let row = fetch_row(&pre.pool, &stmt, "module-detail").await?;
    let Some(row) = row else {
        return Err(Denial::NotFound);
    };
    let detail = ModuleDetail::decode(&row, "module-detail")?
        .with_list_annotations(&row, "module-detail")?;
    let members = fetch_members(&pre.pool, &detail.id).await?;
    let fields = fields_param(query, "fields");
    let expand = fields_param(query, "expand");
    let value = render_module(
        &pre.pool,
        &detail,
        &members,
        &timezone,
        fields.as_deref(),
        expand.as_deref(),
    )
    .await?;
    serde_json::to_string(&value)
        .map(json_ok)
        .map_err(|error| db_error(error, "module-detail-render"))
}

/// `GET .../archived-modules/` (`views/module.py:990-993`).
pub async fn list_archived_modules_inner(
    state: &AppState,
    headers: &HeaderMap,
    slug: &str,
    project_raw: &str,
    query: &QueryMap,
) -> Result<Response, Denial> {
    let pre = preamble(state, headers, slug).await?;
    let workspace_id = pre.workspace_id.ok_or(Denial::Forbidden)?;
    let project_id = rewrite_project_id(&pre.pool, slug, project_raw).await?;
    require_gate(
        &pre.pool,
        &workspace_id,
        slug,
        &pre.actor.id,
        &project_id,
        "GET",
        PATH_ARCHIVED_LIST,
    )
    .await?;
    // Gate passed: activate the stored zone now (`TimezoneMixin.initial`
    // runs after permissions; an unknown zone 400s only for survivors).
    let timezone = activate_timezone(pre.actor.timezone.as_deref())?;
    let scope = TenantScope { slug, project_id };
    let stmt = queries::archived_module_list(&queries::OrderBy::default_module(), &scope);
    let rows = fetch_rows(&pre.pool, &stmt, "modules-archived").await?;
    let window = page_window(query, rows.len())?;
    let fields = fields_param(query, "fields");
    let expand = fields_param(query, "expand");
    let mut results = Vec::new();
    for row in &rows[window.start..window.stop] {
        let detail = ModuleDetail::decode(row, "modules-archived")?
            .with_list_annotations(row, "modules-archived")?;
        let members = fetch_members(&pre.pool, &detail.id).await?;
        results.push(
            render_module(
                &pre.pool,
                &detail,
                &members,
                &timezone,
                fields.as_deref(),
                expand.as_deref(),
            )
            .await?,
        );
    }
    page_envelope(&window, rows.len(), results)
}

// ---------------------------------------------------------------------------
// Writes: module create / patch / delete
// ---------------------------------------------------------------------------

/// Python truthiness over raw JSON request values (the external-dup checks
/// read `request.data`, not the coerced fields).
pub fn py_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                i != 0
            } else if let Some(u) = n.as_u64() {
                u != 0
            } else if let Some(f) = n.as_f64() {
                f != 0.0
            } else {
                true
            }
        }
        Value::String(s) => !s.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
    }
}

/// Django `CharField.get_prep_value` for filter values: only str/int/float
/// survive field coercion, and each stringifies.
pub fn prep_text(value: &Value) -> Option<String> {
    match value {
        Value::String(s) => Some(s.clone()),
        Value::Number(_) => Some(py_repr(value)),
        _ => None,
    }
}

/// `POST .../modules/` (`views/module.py:134-268`): gate → project 404 →
/// field coercion → `validate()` → external-dup 409 → dup-name 400 → insert
/// → members → `model_activity` → bare re-read → 201.
pub async fn create_module_inner(
    state: &AppState,
    headers: &HeaderMap,
    slug: &str,
    project_raw: &str,
    body: &[u8],
) -> Result<Response, Denial> {
    let pre = preamble(state, headers, slug).await?;
    let workspace_id = pre.workspace_id.ok_or(Denial::Forbidden)?;
    let project_id = rewrite_project_id(&pre.pool, slug, project_raw).await?;
    require_gate(
        &pre.pool,
        &workspace_id,
        slug,
        &pre.actor.id,
        &project_id,
        "POST",
        PATH_MODULES,
    )
    .await?;
    // Gate passed: activate the stored zone now (`TimezoneMixin.initial`
    // runs after permissions; an unknown zone 400s only for survivors).
    let timezone = activate_timezone(pre.actor.timezone.as_deref())?;
    let project = fetch_project(&pre.pool, &project_id, &workspace_id).await?;
    let ((mut raw, files), field_surr, members_dirty, html) = parse_body_ct(headers, body)?;
    let write = coerce_write(
        &pre.pool,
        &raw,
        false,
        &files,
        html,
        &field_surr,
        &members_dirty,
    )
    .await?;
    // `validate()`: the project gates (the context id is always present
    // and the row was just fetched; `module_view` is the live arm),
    // then the date order, then the members rewrite.
    if !project.module_view {
        return Err(Denial::FieldErrors(
            r#"{"non_field_errors":["Modules are not enabled for this project"]}"#.to_owned(),
        ));
    }
    if let (Some(Some(start)), Some(Some(target))) =
        (write.start_date.as_ref(), write.target_date.as_ref())
    {
        if start > target {
            return Err(Denial::FieldErrors(
                r#"{"non_field_errors":["Start date cannot exceed target date"]}"#.to_owned(),
            ));
        }
    }
    let members = match write.members {
        Some(ref ids) if !ids.is_empty() => rewrite_members(&pre.pool, &project_id, ids).await?,
        Some(_) => Vec::new(),
        None => Vec::new(),
    };
    let members_present = write.members.is_some();
    // External-dup check on the RAW body values (both truthy): answers the
    // clash row's id (`views/module.py:210-223`).
    if let (Some(raw_id), Some(raw_source)) = (raw.get("external_id"), raw.get("external_source")) {
        if py_truthy(raw_id) && py_truthy(raw_source) {
            if let (Some(external_id), Some(external_source)) =
                (prep_text(raw_id), prep_text(raw_source))
            {
                let clash: Option<uuid::Uuid> = modules::Entity::find()
                    .select_only()
                    .column(modules::Column::Id)
                    .join(JoinType::InnerJoin, modules::Relation::Workspaces.def())
                    .filter(workspaces::Column::Slug.eq(slug))
                    .filter(modules::Column::ProjectId.eq(project_id))
                    .filter(modules::Column::ExternalSource.eq(external_source))
                    .filter(modules::Column::ExternalId.eq(external_id))
                    .filter(modules::Column::DeletedAt.is_null())
                    .order_by_desc(modules::Column::CreatedAt)
                    .into_tuple()
                    .one(&orm(&pre.pool))
                    .await
                    .map_err(|error| db_error(error, "module-create-extdup"))?;
                if let Some(clash) = clash {
                    let body = format!(
                        "{{\"error\":{},\"id\":{}}}",
                        json_string(
                            "Module with the same external id and external source already exists"
                        ),
                        json_string(&clash.to_string()),
                    );
                    return Err(Denial::Conflict(body));
                }
            }
        }
    }
    // Dup-name check inside `create()` (`serializers/module.py:120-132`):
    // the four-key body.
    let name = write.name.clone().ok_or(Denial::ServerError)?;
    let clash: Option<uuid::Uuid> = modules::Entity::find()
        .select_only()
        .column(modules::Column::Id)
        .filter(modules::Column::Name.eq(name.clone()))
        .filter(modules::Column::ProjectId.eq(project_id))
        .filter(modules::Column::DeletedAt.is_null())
        .order_by_desc(modules::Column::CreatedAt)
        .into_tuple()
        .one(&orm(&pre.pool))
        .await
        .map_err(|error| db_error(error, "module-create-namedup"))?;
    if let Some(clash) = clash {
        let body = format!(
            "{{\"id\":{},\"code\":{},\"error\":{},\"message\":{}}}",
            json_string(&clash.to_string()),
            json_string("MODULE_NAME_ALREADY_EXISTS"),
            json_string("Module with this name already exists"),
            json_string("Module with this name already exists"),
        );
        return Err(Denial::FieldErrors(body));
    }
    // `Module.save`: `sort_order = min - 10000`, or the 65535 default for
    // the first module (`db/models/module.py:91-102`).
    let module_id = uuid::Uuid::new_v4();
    let min_sort: Option<Option<f64>> = modules::Entity::find()
        .select_only()
        .column_as(modules::Column::SortOrder.min(), "min")
        .filter(modules::Column::ProjectId.eq(project_id))
        .filter(modules::Column::DeletedAt.is_null())
        .into_tuple()
        .one(&orm(&pre.pool))
        .await
        .map_err(|error| db_error(error, "module-create-sort"))?;
    let min_sort = min_sort.flatten();
    let sort_order = min_sort.map_or(65535.0, |min| min - 10000.0);
    // `Module.objects.create(**validated_data, project_id=...)`: model
    // defaults fill the absent fields; `BaseModel.save` stamps
    // `created_by` and leaves `updated_by` NULL; `save` re-stamps the
    // workspace from the project (identical here).
    let status = write.status.clone().unwrap_or_else(|| "planned".to_owned());
    let created_at = micros_now();
    let updated_at = micros_now();
    let model = modules::ActiveModel {
        id: Set(module_id),
        created_at: Set(created_at.into()),
        updated_at: Set(updated_at.into()),
        created_by_id: Set(Some(pre.actor.id)),
        updated_by_id: Set(None),
        deleted_at: Set(None),
        project_id: Set(project_id),
        workspace_id: Set(project.workspace_id),
        name: Set(name),
        description: Set(write.description.clone().unwrap_or_default()),
        description_text: Set(None),
        description_html: Set(None),
        start_date: Set(write.start_date.flatten()),
        target_date: Set(write.target_date.flatten()),
        status: Set(status),
        lead_id: Set(write.lead.flatten()),
        view_props: Set(serde_json::json!({})),
        sort_order: Set(sort_order),
        external_source: Set(write.external_source.clone().flatten()),
        external_id: Set(write.external_id.clone().flatten()),
        archived_at: Set(None),
        logo_props: Set(serde_json::json!({})),
    };
    modules::Entity::insert(model)
        .exec_without_returning(&orm(&pre.pool))
        .await
        .map_err(|error| orm_write_error(error, "module-create-insert"))?;
    // `ModuleMember.objects.bulk_create(..., ignore_conflicts=True)` in
    // batches of 10 (`serializers/module.py:140-150`); one statement with
    // `ON CONFLICT DO NOTHING` is equivalent. `created_by` is the module's
    // creator (the actor), `updated_by` NULL.
    if members_present && !members.is_empty() {
        let member_rows: Vec<module_members::ActiveModel> = members
            .iter()
            .map(|member_id| module_members::ActiveModel {
                id: Set(uuid::Uuid::new_v4()),
                created_at: Set(created_at.into()),
                updated_at: Set(updated_at.into()),
                created_by_id: Set(Some(pre.actor.id)),
                updated_by_id: Set(None),
                deleted_at: Set(None),
                project_id: Set(project_id),
                workspace_id: Set(project.workspace_id),
                module_id: Set(module_id),
                member_id: Set(*member_id),
            })
            .collect();
        module_members::Entity::insert_many(member_rows)
            .on_conflict(members_on_conflict())
            .exec_without_returning(&orm(&pre.pool))
            .await
            .map_err(|error| orm_write_error(error, "module-create-members"))?;
    }
    // Uploads that survive validation fail `.delay()` argument
    // serialization *after* the insert, so the row persists and no
    // activity is captured (PIDASHCONV-627; mirrors cycle create).
    if !files.is_empty() {
        return Err(Denial::ServerError);
    }
    // Task bytes render the raw QueryDict (PIDASHCONV-763): form
    // `members` arrays project to last-wins scalars. In place — the map
    // can nest to the request cap and `Map::clone` recurses (626) — after
    // validation, which keeps the arrays (`raw` moves into the job).
    if html {
        super::body::project_list_scalars(&mut raw, super::body::MODULE_BODY_SPEC.list_fields);
    }
    let job = pidash_jobs::v1_cycles_modules::publish::model_created_job(
        "module",
        &module_id.to_string(),
        raw,
        &pre.actor.id.to_string(),
        slug,
        &app_origin(state),
    );
    enqueue_best_effort(&pre.pool, &job).await;
    // `Module.objects.get(pk=...)` + bare `ModuleSerializer` (no
    // annotations: the six metric keys are absent).
    let row = fetch_entity_row(
        &pre.pool,
        live_module_by_pk(module_id),
        "module-create-reread",
    )
    .await?;
    let Some(row) = row else {
        return Err(Denial::ServerError);
    };
    let detail = ModuleDetail::decode(&row, "module-create-reread")?;
    let members = fetch_members(&pre.pool, &detail.id).await?;
    let value = render_module(&pre.pool, &detail, &members, &timezone, None, None).await?;
    serde_json::to_string(&value)
        .map(json_created)
        .map_err(|error| db_error(error, "module-create-render"))
}

/// `PATCH .../modules/<pk>/` (`views/module.py:391-449`): plain `.get`
/// (no archived filter) → snapshot → archived 400 → field coercion →
/// `validate()` → external-dup 409 → dup-name 400 → members replace →
/// update → `model_activity` → the update-serializer data, 200.
pub async fn patch_module_inner(
    state: &AppState,
    headers: &HeaderMap,
    slug: &str,
    project_raw: &str,
    pk: &uuid::Uuid,
    body: &[u8],
) -> Result<Response, Denial> {
    let pre = preamble(state, headers, slug).await?;
    let workspace_id = pre.workspace_id.ok_or(Denial::Forbidden)?;
    let project_id = rewrite_project_id(&pre.pool, slug, project_raw).await?;
    require_gate(
        &pre.pool,
        &workspace_id,
        slug,
        &pre.actor.id,
        &project_id,
        "PATCH",
        PATH_MODULE_DETAIL,
    )
    .await?;
    // Gate passed: activate the stored zone now (`TimezoneMixin.initial`
    // runs after permissions; an unknown zone 400s only for survivors).
    let timezone = activate_timezone(pre.actor.timezone.as_deref())?;
    let row = fetch_entity_row(
        &pre.pool,
        live_module_in_tenant(slug, &project_id, pk),
        "module-patch-get",
    )
    .await?;
    let Some(row) = row else {
        return Err(Denial::NotFound);
    };
    let before = ModuleDetail::decode(&row, "module-patch-get")?;
    // `current_instance`: `json.dumps(ModuleSerializer(module).data)` of
    // the BARE pre-save instance (no annotations), Python separators.
    let before_members = fetch_members(&pre.pool, &before.id).await?;
    let snapshot =
        render_module(&pre.pool, &before, &before_members, &timezone, None, None).await?;
    let snapshot_text = pidash_jobs::tasks_webhooks::activity_dispatch::django_dumps(&snapshot);
    if before.archived_at.is_some() {
        return Err(Denial::BadError(
            "Archived module cannot be edited".to_owned(),
        ));
    }
    let ((mut raw, files), field_surr, members_dirty, html) = parse_body_ct(headers, body)?;
    let write = coerce_write(
        &pre.pool,
        &raw,
        true,
        &files,
        html,
        &field_surr,
        &members_dirty,
    )
    .await?;
    // `validate()`: the project must still be live (its soft-delete
    // between gate and body would 404 here, matching `DoesNotExist`), the
    // module view must be on, the provided dates ordered; the members list
    // rewrites through project membership.
    let project = fetch_project(&pre.pool, &project_id, &workspace_id).await?;
    if !project.module_view {
        return Err(Denial::FieldErrors(
            r#"{"non_field_errors":["Modules are not enabled for this project"]}"#.to_owned(),
        ));
    }
    if let (Some(Some(start)), Some(Some(target))) =
        (write.start_date.as_ref(), write.target_date.as_ref())
    {
        if start > target {
            return Err(Denial::FieldErrors(
                r#"{"non_field_errors":["Start date cannot exceed target date"]}"#.to_owned(),
            ));
        }
    }
    let members = match write.members {
        Some(ref ids) if !ids.is_empty() => rewrite_members(&pre.pool, &project_id, ids).await?,
        Some(_) => Vec::new(),
        None => Vec::new(),
    };
    // PATCH external-dup (`views/module.py:422-440`): the RAW external id
    // must be truthy and differ from the stored one (Python equality: a
    // stored `"5"` differs from a raw `5`); the source is the raw value
    // when the key is present (explicit null filters `IS NULL`) else the
    // stored one. Answers the CURRENT module's id.
    if let Some(raw_id) = raw.get("external_id") {
        if py_truthy(raw_id) && !py_equals_stored(&before.external_id, raw_id) {
            let source: Option<String> = match raw.get("external_source") {
                None => before.external_source.clone(),
                Some(Value::Null) => None,
                Some(value) => prep_text(value),
            };
            let clash: bool = match prep_text(raw_id) {
                Some(external_id) => {
                    let source_filter = match source {
                        Some(external_source) => {
                            modules::Column::ExternalSource.eq(external_source)
                        }
                        None => modules::Column::ExternalSource.is_null(),
                    };
                    let hit: Option<uuid::Uuid> = modules::Entity::find()
                        .select_only()
                        .column(modules::Column::Id)
                        .join(JoinType::InnerJoin, modules::Relation::Workspaces.def())
                        .filter(workspaces::Column::Slug.eq(slug))
                        .filter(modules::Column::ProjectId.eq(project_id))
                        .filter(source_filter)
                        .filter(modules::Column::ExternalId.eq(external_id))
                        .filter(modules::Column::DeletedAt.is_null())
                        .limit(1)
                        .into_tuple()
                        .one(&orm(&pre.pool))
                        .await
                        .map_err(|error| db_error(error, "module-patch-extdup"))?;
                    hit.is_some()
                }
                None => false,
            };
            if clash {
                let body = format!(
                    "{{\"error\":{},\"id\":{}}}",
                    json_string(
                        "Module with the same external id and external source already exists"
                    ),
                    json_string(&before.id.to_string()),
                );
                return Err(Denial::Conflict(body));
            }
        }
    }
    // Dup-name check inside `update()` (self excluded): the error-only body.
    if let Some(ref name) = write.name {
        let hit: Option<uuid::Uuid> = modules::Entity::find()
            .select_only()
            .column(modules::Column::Id)
            .filter(modules::Column::Name.eq(name.clone()))
            .filter(modules::Column::ProjectId.eq(project_id))
            .filter(modules::Column::Id.ne(*pk))
            .filter(modules::Column::DeletedAt.is_null())
            .limit(1)
            .into_tuple()
            .one(&orm(&pre.pool))
            .await
            .map_err(|error| db_error(error, "module-patch-namedup"))?;
        let clash = hit.is_some();
        if clash {
            return Err(Denial::BadError(
                "Module with this name already exists".to_owned(),
            ));
        }
    }
    // Members replace (`serializers/module.py:152-168`): soft-delete every
    // live row, then bulk-create the rewritten list (`created_by`/`updated_by`
    // from the module instance, possibly NULL).
    if write.members.is_some() {
        module_members::Entity::update_many()
            .col_expr(module_members::Column::DeletedAt, Expr::value(micros_now()))
            .filter(module_members::Column::ModuleId.eq(*pk))
            .filter(module_members::Column::DeletedAt.is_null())
            .exec(&orm(&pre.pool))
            .await
            .map_err(|error| orm_write_error(error, "module-patch-members-del"))?;
        if !members.is_empty() {
            let stamp = micros_now();
            let member_rows: Vec<module_members::ActiveModel> = members
                .iter()
                .map(|member_id| module_members::ActiveModel {
                    id: Set(uuid::Uuid::new_v4()),
                    created_at: Set(stamp.into()),
                    updated_at: Set(stamp.into()),
                    created_by_id: Set(before.created_by),
                    updated_by_id: Set(before.updated_by),
                    deleted_at: Set(None),
                    project_id: Set(project_id),
                    workspace_id: Set(project.workspace_id),
                    module_id: Set(*pk),
                    member_id: Set(*member_id),
                })
                .collect();
            module_members::Entity::insert_many(member_rows)
                .on_conflict(members_on_conflict())
                .exec_without_returning(&orm(&pre.pool))
                .await
                .map_err(|error| orm_write_error(error, "module-patch-members-add"))?;
        }
    }
    // `super().update` + `save()`: provided fields, `updated_at` auto,
    // `updated_by` stamped by CRUM.
    let now = micros_now();
    update_module_fields(
        &pre.pool,
        pk,
        &write,
        &pre.actor.id,
        &now,
        "module-patch-update",
    )
    .await?;
    // Uploads that survive validation fail `.delay()` argument
    // serialization *after* the update (PIDASHCONV-627).
    if !files.is_empty() {
        return Err(Denial::ServerError);
    }
    // Task bytes render the raw QueryDict (PIDASHCONV-763): form
    // `members` arrays project to last-wins scalars. In place — the map
    // can nest to the request cap and `Map::clone` recurses (626) — after
    // validation, which keeps the arrays (`raw` moves into the job).
    if html {
        super::body::project_list_scalars(&mut raw, super::body::MODULE_BODY_SPEC.list_fields);
    }
    let job = pidash_jobs::v1_cycles_modules::publish::model_updated_job(
        "module",
        &pk.to_string(),
        raw,
        &snapshot_text,
        &pre.actor.id.to_string(),
        slug,
        &app_origin(state),
    );
    enqueue_best_effort(&pre.pool, &job).await;
    // `serializer.data`: the update-serializer shape over the saved row.
    let row = fetch_entity_row(&pre.pool, live_module_by_pk(*pk), "module-patch-reread").await?;
    let Some(row) = row else {
        return Err(Denial::ServerError);
    };
    let after = ModuleDetail::decode(&row, "module-patch-reread")?;
    let value = render_module_update_shape(&after);
    serde_json::to_string(&value)
        .map(json_ok)
        .map_err(|error| db_error(error, "module-patch-render"))
}

/// Python `==` between a stored `Option<String>` and a raw JSON value: only
/// equal-type strings compare equal (`"5" != 5`).
pub fn py_equals_stored(stored: &Option<String>, raw: &Value) -> bool {
    match (stored, raw) {
        (None, Value::Null) => true,
        (Some(current), Value::String(next)) => current == next,
        _ => false,
    }
}

/// Apply the provided write fields (`super().update` semantics: only
/// present keys move) plus the `save()` stamps.
pub async fn update_module_fields(
    pool: &PgPool,
    pk: &uuid::Uuid,
    write: &ModuleWrite,
    actor: &uuid::Uuid,
    now: &chrono::DateTime<chrono::Utc>,
    site: &str,
) -> Result<(), Denial> {
    // One statement per field keeps the partial-update semantics obvious;
    // Django issues a single `UPDATE` with the same assignments.
    let db = orm(pool);
    let set = |column: modules::Column, value: sea_orm::Value| {
        modules::Entity::update_many()
            .col_expr(column, Expr::value(value))
            .filter(modules::Column::Id.eq(*pk))
    };
    if let Some(ref name) = write.name {
        set(modules::Column::Name, name.clone().into())
            .exec(&db)
            .await
            .map_err(|error| orm_write_error(error, site))?;
    }
    if let Some(ref description) = write.description {
        set(modules::Column::Description, description.clone().into())
            .exec(&db)
            .await
            .map_err(|error| orm_write_error(error, site))?;
    }
    if let Some(start) = write.start_date {
        // `Some(None)` is an explicit null: PATCH clears nullable fields.
        set(modules::Column::StartDate, start.into())
            .exec(&db)
            .await
            .map_err(|error| orm_write_error(error, site))?;
    }
    if let Some(target) = write.target_date {
        set(modules::Column::TargetDate, target.into())
            .exec(&db)
            .await
            .map_err(|error| orm_write_error(error, site))?;
    }
    if let Some(ref status) = write.status {
        set(modules::Column::Status, status.clone().into())
            .exec(&db)
            .await
            .map_err(|error| orm_write_error(error, site))?;
    }
    if let Some(lead) = write.lead {
        set(modules::Column::LeadId, lead.into())
            .exec(&db)
            .await
            .map_err(|error| orm_write_error(error, site))?;
    }
    if let Some(ref external_source) = write.external_source {
        set(
            modules::Column::ExternalSource,
            external_source.clone().into(),
        )
        .exec(&db)
        .await
        .map_err(|error| orm_write_error(error, site))?;
    }
    if let Some(ref external_id) = write.external_id {
        set(modules::Column::ExternalId, external_id.clone().into())
            .exec(&db)
            .await
            .map_err(|error| orm_write_error(error, site))?;
    }
    modules::Entity::update_many()
        .col_expr(modules::Column::UpdatedAt, Expr::value(*now))
        .col_expr(modules::Column::UpdatedById, Expr::value(*actor))
        .filter(modules::Column::Id.eq(*pk))
        .exec(&db)
        .await
        .map(|_| ())
        .map_err(|error| orm_write_error(error, site))
}

/// `DELETE .../modules/<pk>/` (`views/module.py:451-494`): shared
/// `module.delete` operation (ADMIN + creator fast-path + workspace-admin
/// authorization) → `issue_activity` → soft-delete (+ its fan-out task) →
/// bridge + favorite + recent-visit cleanup → 204.
pub async fn delete_module_inner(
    state: &AppState,
    headers: &HeaderMap,
    slug: &str,
    project_raw: &str,
    pk: &uuid::Uuid,
) -> Result<Response, Denial> {
    use pidash_services::operations::authz::ProjectRef;
    use pidash_services::operations::module::delete as module_delete;

    let pre = preamble(state, headers, slug).await?;
    pre.workspace_id.ok_or(Denial::Forbidden)?;
    let deps = state.v1_deps().ok_or(Denial::ServerError)?;
    let op_actor = module_op_actor(&pre.actor, headers);
    let grant = module_delete::authorize(
        &deps,
        &op_actor,
        ProjectRef::from_path(slug, project_raw),
        *pk,
    )
    .await
    .map_err(module_op_denial)?;
    let project_id = grant.project_id();
    // Gate passed: activate the stored zone now (`TimezoneMixin.initial`
    // runs after permissions; an unknown zone 400s only for survivors).
    activate_timezone(pre.actor.timezone.as_deref())?;
    let grant = module_delete::open_with_authz(&deps, grant, *pk)
        .await
        .map_err(module_op_denial)?;
    let outcome = module_delete::apply(&deps, grant)
        .await
        .map_err(module_op_denial)?;
    let issue_texts: Vec<String> = outcome
        .issue_ids
        .iter()
        .map(uuid::Uuid::to_string)
        .collect();
    let issue_refs: Vec<&str> = issue_texts.iter().map(String::as_str).collect();
    let job = pidash_jobs::v1_cycles_modules::publish::module_deleted_job(
        &pk.to_string(),
        &outcome.name,
        &issue_refs,
        &pre.actor.id.to_string(),
        &project_id.to_string(),
        outcome.deleted_at.timestamp(),
        &app_origin(state),
    );
    enqueue_best_effort(&pre.pool, &job).await;
    enqueue_soft_delete(&pre.pool, "module", pk).await;
    Ok(no_content())
}

// ---------------------------------------------------------------------------
// Module issues: list / add / remove
// ---------------------------------------------------------------------------

/// `GET .../modules/<module_id>/module-issues/` (`views/module.py:610-654`):
/// the M4 GET builder with `?order_by=` (default `created_at` ascending),
/// rendered as `IssueSerializer` rows.
pub async fn list_module_issues_inner(
    state: &AppState,
    headers: &HeaderMap,
    slug: &str,
    project_raw: &str,
    module_id: &uuid::Uuid,
    query: &QueryMap,
) -> Result<Response, Denial> {
    let pre = preamble(state, headers, slug).await?;
    let workspace_id = pre.workspace_id.ok_or(Denial::Forbidden)?;
    let project_id = rewrite_project_id(&pre.pool, slug, project_raw).await?;
    require_gate(
        &pre.pool,
        &workspace_id,
        slug,
        &pre.actor.id,
        &project_id,
        "GET",
        PATH_MODULE_ISSUES,
    )
    .await?;
    // Gate passed: activate the stored zone now (`TimezoneMixin.initial`
    // runs after permissions; an unknown zone 400s only for survivors).
    let timezone = activate_timezone(pre.actor.timezone.as_deref())?;
    let order = resolve_issue_order(query_last(query, "order_by").as_deref());
    let scope = TenantScope { slug, project_id };
    let stmt = queries::module_issue_list_get(&order, &scope, *module_id);
    let rows = fetch_rows(&pre.pool, &stmt, "module-issues-list").await?;
    // The `url` needs the project identifier (plain fetch: the M4 path
    // never 404s on the project itself).
    let identifier = project_identifier(&pre.pool, &project_id, "module-issues-identifier").await?;
    let total = envelope_total(&order, &rows)?;
    let window = page_window(query, rows.len())?;
    let fields = fields_param(query, "fields");
    let expand = fields_param(query, "expand");
    let details = rows[window.start..window.stop]
        .iter()
        .map(|row| IssueDetail::decode(row, "module-issues-list"))
        .collect::<Result<Vec<_>, _>>()?;
    // One `states` read for the page's `state_detail` objects.
    let state_details = fetch_state_details(
        &pre.pool,
        details.iter().filter_map(|detail| detail.state_id),
    )
    .await
    .map_err(|error| db_error(error, "state-detail"))?;
    let mut results = Vec::new();
    for detail in &details {
        let assignees = fetch_assignees(&pre.pool, &detail.id).await?;
        let labels = fetch_issue_labels(&pre.pool, &detail.id).await?;
        let url = identifier
            .as_deref()
            .and_then(|identifier| issue_url(state, slug, identifier, detail.sequence_id));
        let state_detail = detail
            .state_id
            .and_then(|state_id| state_details.get(&state_id));
        results.push(
            render_issue(
                &pre.pool,
                detail,
                &assignees,
                &labels,
                state_detail,
                url,
                &timezone,
                fields.as_deref(),
                expand.as_deref(),
            )
            .await?,
        );
    }
    page_envelope(&window, total, results)
}

/// One validated `pk__in` candidate for the module-issues POST re-query:
/// a UUID to match, or a JSON NULL (renders `IN (..., NULL)`, matching
/// nothing, exactly like Django).
#[derive(Debug, Clone, Copy)]
pub enum IssueCandidate {
    Id(uuid::Uuid),
    Null,
}

/// The pre-lookup `if not len(issues)` gate (`views/module.py:667-670`):
/// missing or empty (`[]`, `{}`, `""`) answers `"Issues are required."`;
/// null and non-sized scalars (`int`/`bool`/`float`) raise through `len()`
/// to the generic 500. Anything else (a non-empty string, array or object)
/// passes with **no** per-item validation, so it reaches the module lookup
/// and 404s when the module is missing — the per-item `pk__in` parse runs
/// only afterwards (see [`coerce_issue_candidates`]).
pub fn coerce_issue_shape(value: Option<&Value>) -> Result<(), Denial> {
    let required = || Denial::BadError("Issues are required".to_owned());
    let Some(value) = value else {
        return Err(required());
    };
    match value {
        Value::Null | Value::Number(_) | Value::Bool(_) => Err(Denial::ServerError),
        Value::String(text) if text.is_empty() => Err(required()),
        Value::Array(items) if items.is_empty() => Err(required()),
        Value::Object(map) if map.is_empty() => Err(required()),
        _ => Ok(()),
    }
}

/// The post-lookup `pk__in` coercion (`views/module.py:673`), run only after
/// the module 404: a non-empty string iterates into its chars and a dict
/// into its keys, where an invalid UUID answers `"Please provide valid
/// detail"`; arrays iterate into per-item candidates (see
/// [`coerce_issue_candidate`]).
pub fn coerce_issue_candidates(value: Option<&Value>) -> Result<Vec<IssueCandidate>, Denial> {
    let Some(value) = value else {
        // Unreachable after [`coerce_issue_shape`]; defensive empty.
        return Ok(Vec::new());
    };
    match value {
        Value::Null | Value::Number(_) | Value::Bool(_) => Err(Denial::ServerError),
        Value::String(text) => text
            .chars()
            .map(|unit| coerce_issue_candidate(&Value::String(unit.to_string())))
            .collect(),
        Value::Array(items) => items.iter().map(coerce_issue_candidate).collect(),
        Value::Object(map) => map
            .keys()
            .map(|key| coerce_issue_candidate(&Value::String(key.clone())))
            .collect(),
    }
}

/// Trimmed `{"error":...}` message shared with [`INVALID_DETAIL_BODY`].
const INVALID_DETAIL_BODY_TRIMMED: &str = "Please provide valid detail";

/// Validate one `pk__in` item: strings parse as UUIDs, ints/bools coerce
/// via `UUID(int=...)`, nulls pass through as NULL, floats and containers
/// fail the UUID parse (all verified live).
pub fn coerce_issue_candidate(value: &Value) -> Result<IssueCandidate, Denial> {
    let invalid = || Denial::BadError(INVALID_DETAIL_BODY_TRIMMED.to_owned());
    match value {
        Value::Null => Ok(IssueCandidate::Null),
        Value::Bool(b) => Ok(IssueCandidate::Id(uuid::Uuid::from_u128(u128::from(
            *b as u8,
        )))),
        Value::Number(n) => {
            if n.is_f64() {
                return Err(invalid());
            }
            match py_repr(value).parse::<u128>().map(uuid::Uuid::from_u128) {
                Ok(id) => Ok(IssueCandidate::Id(id)),
                Err(_) => Err(invalid()),
            }
        }
        Value::String(raw) => match raw.parse::<uuid::Uuid>() {
            Ok(id) => Ok(IssueCandidate::Id(id)),
            Err(_) => Err(invalid()),
        },
        Value::Array(_) | Value::Object(_) => Err(invalid()),
    }
}

/// `str(queryset)` for the `modules_list` payload: `<SoftDeletionQuerySet
/// [UUID('...'), ...]>` in the re-query order (verified live against the
/// `Issue.objects` manager).
pub fn render_queryset_str(ids: &[uuid::Uuid]) -> String {
    let parts: Vec<String> = ids.iter().map(|id| format!("UUID('{id}')")).collect();
    format!("<SoftDeletionQuerySet [{}]>", parts.join(", "))
}

/// Django `serializers.serialize("json", ...)` for created bridges
/// (verified live): one `{"model", "pk", "fields"}` object per row in list
/// order, Python separators, datetimes via `DjangoJSONEncoder`
/// (`isoformat` with `+00:00`, micros omitted when zero).
pub fn render_bridge_dump(bridges: &[CreatedBridge]) -> String {
    let mut out = String::from("[");
    for (index, bridge) in bridges.iter().enumerate() {
        if index > 0 {
            out.push_str(", ");
        }
        out.push_str(&format!(
            "{{\"model\": \"db.moduleissue\", \"pk\": \"{}\", \"fields\": {{\"created_at\": {}, \"updated_at\": {}, \"created_by\": \"{}\", \"updated_by\": \"{}\", \"deleted_at\": null, \"project\": \"{}\", \"workspace\": \"{}\", \"module\": \"{}\", \"issue\": \"{}\"}}}}",
            bridge.id,
            render_django_datetime(&bridge.created_at),
            render_django_datetime(&bridge.updated_at),
            bridge.created_by,
            bridge.updated_by,
            bridge.project_id,
            bridge.workspace_id,
            bridge.module_id,
            bridge.issue_id,
        ));
    }
    out.push(']');
    out
}

/// `DjangoJSONEncoder` datetime: `isoformat()` in UTC (aware), micros only
/// when nonzero — note `+00:00`, never DRF's `Z`.
pub fn render_django_datetime(value: &chrono::DateTime<chrono::Utc>) -> String {
    let micros = value.timestamp_subsec_micros();
    let base = value.format("%Y-%m-%dT%H:%M:%S").to_string();
    if micros == 0 {
        format!("\"{base}+00:00\"")
    } else {
        format!("\"{base}.{micros:06}+00:00\"")
    }
}

/// One bridge row staged for insert (ids + timestamps generated up front so
/// the `serialize("json", ...)` payload renders the inserted values).
#[derive(Debug, Clone)]
pub struct CreatedBridge {
    pub id: uuid::Uuid,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub updated_at: chrono::DateTime<chrono::Utc>,
    pub created_by: uuid::Uuid,
    pub updated_by: uuid::Uuid,
    pub project_id: uuid::Uuid,
    pub workspace_id: uuid::Uuid,
    pub module_id: uuid::Uuid,
    pub issue_id: uuid::Uuid,
}

/// `POST .../modules/<module_id>/module-issues/` (`views/module.py:656-735`):
/// issues-required → module 404 → re-query (invalid UUIDs 400) → create
/// (the "move" path is dead: the `str`-in-UUIDs comparison is always false,
/// so every call only creates and `updated_module_issues` is always `[]`)
/// → `issue_activity` → the FULL bridge list, 200. Note the view never runs
/// `ModuleIssueRequestSerializer`: the raw body drives everything, so a
/// non-object body 500s (`AttributeError` on `.get`) instead of answering
/// the serializer shape.
pub async fn add_module_issues_inner(
    state: &AppState,
    headers: &HeaderMap,
    slug: &str,
    project_raw: &str,
    module_id: &uuid::Uuid,
    body: &[u8],
) -> Result<Response, Denial> {
    let pre = preamble(state, headers, slug).await?;
    let workspace_id = pre.workspace_id.ok_or(Denial::Forbidden)?;
    let project_id = rewrite_project_id(&pre.pool, slug, project_raw).await?;
    require_gate(
        &pre.pool,
        &workspace_id,
        slug,
        &pre.actor.id,
        &project_id,
        "POST",
        PATH_MODULE_ISSUES,
    )
    .await?;
    // Gate passed: activate the stored zone now (`TimezoneMixin.initial`
    // runs after permissions; an unknown zone 400s only for survivors).
    let timezone = activate_timezone(pre.actor.timezone.as_deref())?;
    // Raw `request.data` (no serializer): empty is `{}`, unparseable is the
    // DRF `ParseError`, a non-object 500s on `.get`.
    let (raw, files) = parse_object_or_500_ct(headers, body)?;
    // An upload in `issues` is truthy, so it passes the required gate and
    // dies in the UUID filter below (500). The module 404 runs first.
    let issues_file = files.contains_key("issues");
    // Django runs `if not len(issues)` BEFORE `Module.objects.get` (404):
    // the gate is a length/shape check only, so a non-empty string/dict with
    // a bad UUID still reaches (and hits) the module 404. Per-item UUID
    // validation is deferred to after the 404. An upload is truthy and
    // passes the gate here, dying in the filter below (500).
    if !issues_file {
        coerce_issue_shape(raw.get("issues"))?;
    }
    #[derive(sea_orm::FromQueryResult)]
    struct ModuleWorkspaceRow {
        workspace_id: uuid::Uuid,
    }
    let row = live_module_in_tenant(slug, &project_id, module_id)
        .select_only()
        .column(modules::Column::WorkspaceId)
        .into_model::<ModuleWorkspaceRow>()
        .one(&orm(&pre.pool))
        .await
        .map_err(|error| db_error(error, "module-issues-add-module"))?;
    let Some(row) = row else {
        return Err(Denial::NotFound);
    };
    let module_workspace_id = row.workspace_id;
    // The UUID filter: an upload is not iterable-into-UUIDs (500).
    if issues_file {
        return Err(Denial::ServerError);
    }
    // The per-item parse (`pk__in`): runs only after the module 404.
    let candidates = coerce_issue_candidates(raw.get("issues"))?;
    // The re-query (`Issue.objects`: soft-delete scope only, so archived
    // and draft issues can be added): default `-created_at` order, which is
    // also the `str(queryset)` and creation order.
    let wanted: Vec<uuid::Uuid> = candidates
        .iter()
        .filter_map(|candidate| match candidate {
            IssueCandidate::Id(id) => Some(*id),
            IssueCandidate::Null => None,
        })
        .collect();
    let matched: Vec<uuid::Uuid> = if wanted.is_empty() {
        Vec::new()
    } else {
        issues::Entity::find()
            .select_only()
            .column(issues::Column::Id)
            .join(JoinType::InnerJoin, issues::Relation::Workspaces.def())
            .filter(workspaces::Column::Slug.eq(slug))
            .filter(issues::Column::ProjectId.eq(project_id))
            .filter(issues::Column::Id.is_in(wanted.iter().copied()))
            .filter(issues::Column::DeletedAt.is_null())
            .order_by_desc(issues::Column::CreatedAt)
            .into_tuple()
            .all(&orm(&pre.pool))
            .await
            .map_err(|error| db_error(error, "module-issues-add-requery"))?
    };
    // The existing-bridges lookup and the move comparison are dead code
    // (`views/module.py:681-707`): `str(...) in issues` is always false, so
    // `records_to_update` is always empty. Only the create list is built.
    let now = micros_now();
    let bridges: Vec<CreatedBridge> = matched
        .iter()
        .map(|issue_id| CreatedBridge {
            id: uuid::Uuid::new_v4(),
            created_at: now,
            updated_at: now,
            created_by: pre.actor.id,
            updated_by: pre.actor.id,
            project_id,
            workspace_id: module_workspace_id,
            module_id: *module_id,
            issue_id: *issue_id,
        })
        .collect();
    if !bridges.is_empty() {
        // `bulk_create(..., batch_size=10, ignore_conflicts=True)`:
        // ON CONFLICT DO NOTHING, one statement.
        let bridge_rows: Vec<module_issues::ActiveModel> = bridges
            .iter()
            .map(|b| module_issues::ActiveModel {
                id: Set(b.id),
                created_at: Set(b.created_at.into()),
                updated_at: Set(b.updated_at.into()),
                created_by_id: Set(Some(pre.actor.id)),
                updated_by_id: Set(Some(pre.actor.id)),
                deleted_at: Set(None),
                project_id: Set(project_id),
                workspace_id: Set(module_workspace_id),
                module_id: Set(*module_id),
                issue_id: Set(b.issue_id),
            })
            .collect();
        module_issues::Entity::insert_many(bridge_rows)
            .on_conflict(OnConflict::new().do_nothing().to_owned())
            .exec_without_returning(&orm(&pre.pool))
            .await
            .map_err(|error| orm_write_error(error, "module-issues-add-insert"))?;
    }
    // `issue_activity`: `requested_data` double-encodes the queryset text,
    // `current_instance` double-encodes the Django dump; `project_id` is the
    // rewritten UUID (`str(self.kwargs.get("project_id"))` renders the
    // canonical form).
    let requested_text =
        pidash_jobs::tasks_webhooks::activity_dispatch::django_dumps(&serde_json::json!({
            "modules_list": render_queryset_str(&matched),
        }));
    let dump_text = render_bridge_dump(&bridges);
    let current_text =
        pidash_jobs::tasks_webhooks::activity_dispatch::django_dumps(&serde_json::json!({
            "updated_module_issues": [],
            "created_module_issues": dump_text,
        }));
    let job = pidash_jobs::v1_cycles_modules::publish::module_issue_added_job(
        &requested_text,
        &pre.actor.id.to_string(),
        &project_id.to_string(),
        &current_text,
        now.timestamp(),
        &app_origin(state),
    );
    enqueue_best_effort(&pre.pool, &job).await;
    // The FULL bridge list (`self.get_queryset()`, including pre-existing
    // rows), 200.
    let scope = TenantScope { slug, project_id };
    let stmt = queries::module_issue_queryset(
        &queries::OrderBy::default_module(),
        &scope,
        *module_id,
        pre.actor.id,
    );
    let rows = fetch_rows(&pre.pool, &stmt, "module-issues-add-reread").await?;
    let mut results = Vec::with_capacity(rows.len());
    for row in &rows {
        let detail = BridgeDetail::decode(row, "module-issues-add-reread")?;
        results.push(render_bridge(&detail, &timezone));
    }
    serde_json::to_string(&Value::Array(results))
        .map(json_ok)
        .map_err(|error| db_error(error, "module-issues-add-render"))
}

/// `DELETE .../modules/<module_id>/module-issues/<issue_id>/`
/// (`views/module.py:803-868`): bridge `.get` → module-name read →
/// soft-delete (+ fan-out) → `issue_activity` → 204.
pub async fn remove_module_issue_inner(
    state: &AppState,
    headers: &HeaderMap,
    slug: &str,
    project_raw: &str,
    module_id: &uuid::Uuid,
    issue_id: &uuid::Uuid,
) -> Result<Response, Denial> {
    use pidash_services::operations::authz::ProjectRef;
    use pidash_services::operations::module::remove_issue as module_remove_issue;

    let pre = preamble(state, headers, slug).await?;
    pre.workspace_id.ok_or(Denial::Forbidden)?;
    let deps = state.v1_deps().ok_or(Denial::ServerError)?;
    let op_actor = module_op_actor(&pre.actor, headers);
    let grant =
        module_remove_issue::authorize(&deps, &op_actor, ProjectRef::from_path(slug, project_raw))
            .await
            .map_err(module_op_denial)?;
    // Gate passed: activate the stored zone now (`TimezoneMixin.initial`
    // runs after permissions; an unknown zone 400s only for survivors).
    activate_timezone(pre.actor.timezone.as_deref())?;
    let grant = module_remove_issue::open_with_authz(&deps, grant, *module_id, *issue_id)
        .await
        .map_err(module_op_denial)?;
    let Some(snapshot) = grant.snapshot().cloned() else {
        return Err(Denial::NotFound);
    };
    let outcome = module_remove_issue::apply(&deps, grant)
        .await
        .map_err(module_op_denial)?;
    let now = outcome
        .removed
        .as_ref()
        .map(|removed| removed.deleted_at)
        .unwrap_or_else(micros_now);
    enqueue_soft_delete(&pre.pool, "moduleissue", &snapshot.row.id).await;
    let job = pidash_jobs::v1_cycles_modules::publish::module_issue_removed_job(
        &module_id.to_string(),
        &snapshot.module_name,
        &issue_id.to_string(),
        &pre.actor.id.to_string(),
        &snapshot.row.project_id.to_string(),
        now.timestamp(),
    );
    enqueue_best_effort(&pre.pool, &job).await;
    Ok(no_content())
}

// ---------------------------------------------------------------------------
// Archive / unarchive
// ---------------------------------------------------------------------------

/// Map an operation error onto the v1 wire denial for the archive paths.
fn module_op_denial(error: pidash_services::operations::error::OpError) -> Denial {
    use pidash_services::operations::error::{Entity as ErrorEntity, OpError, RuleViolation};
    match error {
        OpError::Unauthenticated => Denial::Unauthorized,
        OpError::Forbidden(_) => Denial::Forbidden,
        OpError::NotFound(ErrorEntity::Project) => Denial::ProjectNotFound,
        OpError::NotFound(_) => Denial::NotFound,
        OpError::Rule(RuleViolation::Custom(message)) => Denial::BadError(message),
        _ => Denial::ServerError,
    }
}

/// The operation actor for this v1 request.
fn module_op_actor(
    actor: &Actor,
    headers: &HeaderMap,
) -> pidash_services::operations::actor::Actor {
    use pidash_services::operations::actor::{Actor as OpActor, Surface};
    OpActor {
        user_id: actor.id,
        timezone: actor.timezone.clone(),
        credential: crate::surface::v1::credential_from_headers(headers),
        surface: Surface::V1,
        run: None,
    }
}

/// `POST .../modules/<pk>/archive/` (`views/module.py:994-1021`): plain
/// `.get` → status must be completed/cancelled → stamp `archived_at` (+ the
/// `save()` stamps) → favorite queryset soft-delete → 204.
pub async fn archive_module_inner(
    state: &AppState,
    headers: &HeaderMap,
    slug: &str,
    project_raw: &str,
    pk: &uuid::Uuid,
) -> Result<Response, Denial> {
    use pidash_services::operations::authz::ProjectRef;
    use pidash_services::operations::module::archive as module_archive;

    let pre = preamble(state, headers, slug).await?;
    pre.workspace_id.ok_or(Denial::Forbidden)?;
    let deps = state.v1_deps().ok_or(Denial::ServerError)?;
    let op_actor = module_op_actor(&pre.actor, headers);
    let grant =
        module_archive::authorize(&deps, &op_actor, ProjectRef::from_path(slug, project_raw))
            .await
            .map_err(module_op_denial)?;
    // Gate passed: activate the stored zone now (`TimezoneMixin.initial`
    // runs after permissions; an unknown zone 400s only for survivors).
    activate_timezone(pre.actor.timezone.as_deref())?;
    let grant = module_archive::open_with_authz(&deps, grant, *pk)
        .await
        .map_err(module_op_denial)?;
    module_archive::apply(&deps, grant)
        .await
        .map_err(module_op_denial)?;
    Ok(no_content())
}

/// `DELETE .../archived-modules/<pk>/unarchive/` (`views/module.py:1040-1077`):
/// plain `.get` (no archived check: unarchiving a live module still 204s
/// and bumps `updated_at`) → clear `archived_at` (+ the `save()` stamps) →
/// 204.
pub async fn unarchive_module_inner(
    state: &AppState,
    headers: &HeaderMap,
    slug: &str,
    project_raw: &str,
    pk: &uuid::Uuid,
) -> Result<Response, Denial> {
    use pidash_services::operations::authz::ProjectRef;
    use pidash_services::operations::module::unarchive as module_unarchive;

    let pre = preamble(state, headers, slug).await?;
    pre.workspace_id.ok_or(Denial::Forbidden)?;
    let deps = state.v1_deps().ok_or(Denial::ServerError)?;
    let op_actor = module_op_actor(&pre.actor, headers);
    let grant =
        module_unarchive::authorize(&deps, &op_actor, ProjectRef::from_path(slug, project_raw))
            .await
            .map_err(module_op_denial)?;
    // Gate passed: activate the stored zone now (`TimezoneMixin.initial`
    // runs after permissions; an unknown zone 400s only for survivors).
    activate_timezone(pre.actor.timezone.as_deref())?;
    let grant = module_unarchive::open_with_authz(&deps, grant, *pk)
        .await
        .map_err(module_op_denial)?;
    module_unarchive::apply(&deps, grant)
        .await
        .map_err(module_op_denial)?;
    Ok(no_content())
}

// ---------------------------------------------------------------------------
// Axum handlers + routes
// ---------------------------------------------------------------------------

/// Rebuild the inbound request and proxy it to Django (bad-UUID path
/// params: routing precedes auth, so Django's resolver 404 answers before
/// any 401 — the `app_cycles` precedent).
async fn proxy_through(
    state: AppState,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let mut req = axum::http::Request::builder()
        .method(method)
        .uri(uri)
        .body(axum::body::Body::from(body))
        .expect("rebuild proxy request");
    *req.headers_mut() = headers;
    crate::edge::proxy(State(state), req).await
}

/// Parse one UUID path param, proxying to Django on failure (routing
/// precedes auth).
///
/// Django routes every module path param through its `<uuid:...>` converter
/// (`apps/api/pi_dash/api/urls/module.py`), whose regex is lowercase-hyphenated
/// only and compiled case-sensitively, so any other spelling resolver-404s
/// before auth. `Uuid::parse_str` also accepts uppercase, simple, braced and
/// `urn:uuid:` spellings, so gate on the raw segment and send every other
/// spelling down the proxy for Django's own resolver 404 (PIDASHCONV-1095 /
/// PIDASHCONV-1132 precedent, PIDASHCONV-1193).
fn path_uuid(raw: &str) -> Result<uuid::Uuid, ()> {
    if !is_canonical_uuid(raw) {
        return Err(());
    }
    raw.parse::<uuid::Uuid>().map_err(|_| ())
}

/// Whether a path segment is spelled the way Django's `UUIDConverter` routes
/// it: lowercase hex, hyphenated, exactly 36 characters
/// (`django/urls/converters.py`; the `v1_cli_auth` PIDASHCONV-1095, license
/// PIDASHCONV-1132 and `app_issues` PB-0340 precedents).
fn is_canonical_uuid(raw: &str) -> bool {
    if raw.len() != 36 {
        return false;
    }
    raw.bytes().enumerate().all(|(index, byte)| {
        if index == 8 || index == 13 || index == 18 || index == 23 {
            byte == b'-'
        } else {
            byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase()
        }
    })
}

/// `GET .../modules/`.
pub async fn list_modules(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((slug, project_id)): Path<(String, String)>,
    Query(query): Query<QueryMap>,
) -> Response {
    match list_modules_inner(&state, &headers, &slug, &project_id, &query).await {
        Ok(response) => response,
        Err(denial) => denial.into_response(),
    }
}

/// `POST .../modules/`.
pub async fn create_module(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((slug, project_id)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    match create_module_inner(&state, &headers, &slug, &project_id, &body).await {
        Ok(response) => response,
        Err(denial) => denial.into_response(),
    }
}

/// `GET .../modules/<pk>/`.
pub async fn retrieve_module(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Path((slug, project_id, pk)): Path<(String, String, String)>,
    Query(query): Query<QueryMap>,
) -> Response {
    let Ok(pk) = path_uuid(&pk) else {
        return proxy_through(state, method, uri, headers, Bytes::new()).await;
    };
    match retrieve_module_inner(&state, &headers, &slug, &project_id, &pk, &query).await {
        Ok(response) => response,
        Err(denial) => denial.into_response(),
    }
}

/// `PATCH .../modules/<pk>/`.
pub async fn patch_module(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Path((slug, project_id, pk)): Path<(String, String, String)>,
    body: Bytes,
) -> Response {
    let Ok(pk) = path_uuid(&pk) else {
        return proxy_through(state, method, uri, headers, body).await;
    };
    match patch_module_inner(&state, &headers, &slug, &project_id, &pk, &body).await {
        Ok(response) => response,
        Err(denial) => denial.into_response(),
    }
}

/// `DELETE .../modules/<pk>/`.
pub async fn delete_module(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Path((slug, project_id, pk)): Path<(String, String, String)>,
) -> Response {
    let Ok(pk) = path_uuid(&pk) else {
        return proxy_through(state, method, uri, headers, Bytes::new()).await;
    };
    match delete_module_inner(&state, &headers, &slug, &project_id, &pk).await {
        Ok(response) => response,
        Err(denial) => denial.into_response(),
    }
}

/// `GET .../modules/<module_id>/module-issues/`.
pub async fn list_module_issues(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Path((slug, project_id, module_id)): Path<(String, String, String)>,
    Query(query): Query<QueryMap>,
) -> Response {
    let Ok(module_id) = path_uuid(&module_id) else {
        return proxy_through(state, method, uri, headers, Bytes::new()).await;
    };
    match list_module_issues_inner(&state, &headers, &slug, &project_id, &module_id, &query).await {
        Ok(response) => response,
        Err(denial) => denial.into_response(),
    }
}

/// `POST .../modules/<module_id>/module-issues/`.
pub async fn add_module_issues(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Path((slug, project_id, module_id)): Path<(String, String, String)>,
    body: Bytes,
) -> Response {
    let Ok(module_id) = path_uuid(&module_id) else {
        return proxy_through(state, method, uri, headers, body).await;
    };
    match add_module_issues_inner(&state, &headers, &slug, &project_id, &module_id, &body).await {
        Ok(response) => response,
        Err(denial) => denial.into_response(),
    }
}

/// `DELETE .../modules/<module_id>/module-issues/<issue_id>/`.
pub async fn remove_module_issue(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Path((slug, project_id, module_id, issue_id)): Path<(String, String, String, String)>,
) -> Response {
    let (Ok(module_id), Ok(issue_id)) = (path_uuid(&module_id), path_uuid(&issue_id)) else {
        return proxy_through(state, method, uri, headers, Bytes::new()).await;
    };
    match remove_module_issue_inner(&state, &headers, &slug, &project_id, &module_id, &issue_id)
        .await
    {
        Ok(response) => response,
        Err(denial) => denial.into_response(),
    }
}

/// `POST .../modules/<pk>/archive/`.
pub async fn archive_module(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Path((slug, project_id, pk)): Path<(String, String, String)>,
    body: Bytes,
) -> Response {
    let Ok(pk) = path_uuid(&pk) else {
        return proxy_through(state, method, uri, headers, body).await;
    };
    // The archive body is ignored; drain it for the proxy path above.
    let _ = body;
    match archive_module_inner(&state, &headers, &slug, &project_id, &pk).await {
        Ok(response) => response,
        Err(denial) => denial.into_response(),
    }
}

/// `GET .../archived-modules/`.
pub async fn list_archived_modules(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((slug, project_id)): Path<(String, String)>,
    Query(query): Query<QueryMap>,
) -> Response {
    match list_archived_modules_inner(&state, &headers, &slug, &project_id, &query).await {
        Ok(response) => response,
        Err(denial) => denial.into_response(),
    }
}

/// `DELETE .../archived-modules/<pk>/unarchive/`.
pub async fn unarchive_module(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Path((slug, project_id, pk)): Path<(String, String, String)>,
) -> Response {
    let Ok(pk) = path_uuid(&pk) else {
        return proxy_through(state, method, uri, headers, Bytes::new()).await;
    };
    match unarchive_module_inner(&state, &headers, &slug, &project_id, &pk).await {
        Ok(response) => response,
        Err(denial) => denial.into_response(),
    }
}

/// The seven module paths (`api/urls/module.py:15-51`), each with
/// `owned()` cutover: owned methods serve from Rust, the rest proxy to
/// Django.
pub fn routes() -> axum::Router<AppState> {
    use axum::routing::{delete, get, post};
    axum::Router::new()
        .route(
            "/api/v1/workspaces/{slug}/projects/{project_id}/modules/",
            owned_list(get(list_modules).post(create_module)),
        )
        .route(
            "/api/v1/workspaces/{slug}/projects/{project_id}/modules/{pk}/",
            owned_detail(get(retrieve_module).patch(patch_module).delete(delete_module)),
        )
        .route(
            "/api/v1/workspaces/{slug}/projects/{project_id}/modules/{module_id}/module-issues/",
            owned_issue_list(get(list_module_issues).post(add_module_issues)),
        )
        .route(
            "/api/v1/workspaces/{slug}/projects/{project_id}/modules/{module_id}/module-issues/{issue_id}/",
            owned_issue_detail(delete(remove_module_issue)),
        )
        .route(
            "/api/v1/workspaces/{slug}/projects/{project_id}/modules/{pk}/archive/",
            owned_archive(post(archive_module)),
        )
        .route(
            "/api/v1/workspaces/{slug}/projects/{project_id}/archived-modules/",
            owned_archived_list(get(list_archived_modules)),
        )
        .route(
            "/api/v1/workspaces/{slug}/projects/{project_id}/archived-modules/{pk}/unarchive/",
            owned_unarchive(delete(unarchive_module)),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::StatusCode;
    use std::collections::HashMap;
    use tower::ServiceExt;

    /// PDASHOSS01-404: `state_detail` renders right after `url`, is `null`
    /// without a state, and `?fields=state_detail` keeps only that object.
    #[tokio::test]
    async fn render_issue_carries_state_detail() {
        let pool = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://unused@127.0.0.1:1/unused")
            .expect("lazy pool");
        let now = chrono::Utc::now();
        let detail = IssueDetail {
            id: uuid::Uuid::new_v4(),
            created_at: now,
            updated_at: now,
            deleted_at: None,
            point: None,
            name: "n".to_owned(),
            description_html: String::new(),
            description_binary: None,
            priority: None,
            complexity_score: None,
            start_date: None,
            target_date: None,
            sequence_id: 1,
            sort_order: 1.0,
            completed_at: None,
            archived_at: None,
            is_draft: false,
            external_source: None,
            external_id: None,
            git_work_branch: String::new(),
            created_via: None,
            agent_executor: None,
            work_type: None,
            created_by: None,
            updated_by: None,
            project_id: uuid::Uuid::new_v4(),
            workspace_id: uuid::Uuid::new_v4(),
            parent_id: None,
            state_id: Some(uuid::Uuid::new_v4()),
            estimate_point_id: None,
            type_id: None,
            assigned_pod_id: None,
        };
        let done: StateDetail = ("Done".to_owned(), "completed".to_owned());
        let tz = chrono_tz::Tz::UTC;
        let full = render_issue(
            &pool,
            &detail,
            &[],
            &[],
            Some(&done),
            Some("https://x/1".to_owned()),
            &tz,
            None,
            None,
        )
        .await
        .expect("render");
        let keys: Vec<&str> = full
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            &keys[..5],
            ["id", "type_id", "url", "state_detail", "created_at"]
        );
        assert_eq!(
            full["state_detail"],
            serde_json::json!({"name": "Done", "group": "completed"})
        );
        let fields = vec!["state_detail".to_owned()];
        let only = render_issue(
            &pool,
            &detail,
            &[],
            &[],
            Some(&done),
            None,
            &tz,
            Some(&fields),
            None,
        )
        .await
        .expect("render");
        assert_eq!(
            only,
            serde_json::json!({"state_detail": {"name": "Done", "group": "completed"}})
        );
        let stateless = render_issue(
            &pool,
            &detail,
            &[],
            &[],
            None,
            None,
            &tz,
            Some(&fields),
            None,
        )
        .await
        .expect("render");
        assert_eq!(stateless, serde_json::json!({"state_detail": null}));
    }

    fn origin_state(app_base_url: Option<&str>, web_url: Option<&str>) -> AppState {
        let mut settings = pidash_db::config::Settings::test_defaults();
        settings.urls.app_base_url = app_base_url.map(str::to_owned);
        settings.urls.web_url = web_url.map(str::to_owned);
        AppState::with_settings("test", settings)
    }

    /// `base_host(request, is_app=True)` treats `""` as missing
    /// (PIDASHCONV-1597): an empty `APP_BASE_URL` falls through to
    /// `WEB_URL`. (The localhost fallback for unset-everywhere is a
    /// separate, deliberate-looking deviation — out of scope.)
    #[test]
    fn app_origin_falls_through_empty_strings() {
        let web = "https://web.example.invalid";
        let state = origin_state(Some(""), Some(web));
        assert_eq!(app_origin(&state), web);
        let state = origin_state(Some("https://app.example.invalid"), Some(web));
        assert_eq!(app_origin(&state), "https://app.example.invalid");
        let state = origin_state(Some(""), Some(""));
        assert_eq!(app_origin(&state), "http://localhost");
    }

    #[test]
    fn activate_timezone_empty_zone_500s() {
        // `ZoneInfo('')` raises `ValueError` (not `KeyError`), so an
        // empty stored zone is the generic 500 while an unknown zone is
        // the `KeyError`-branch 400 (PIDASHCONV-747, live-probed).
        assert!(matches!(
            activate_timezone(Some("")),
            Err(Denial::ServerError)
        ));
        assert!(matches!(
            activate_timezone(Some("Not/AZone")),
            Err(Denial::BadError(_))
        ));
        assert_eq!(activate_timezone(None).expect("none"), chrono_tz::UTC);
        assert_eq!(activate_timezone(Some("UTC")).expect("utc"), chrono_tz::UTC);
    }

    #[test]
    fn path_uuid_accepts_canonical_spelling_only() {
        // PIDASHCONV-1193: every spelling Django's `<uuid:...>` converter
        // refuses must fall through to the proxy (routing precedes auth),
        // not reach a handler that binds the parsed UUID into SQL.
        assert!(path_uuid("12345678-1234-1234-1234-1234567890ab").is_ok());
        for raw in [
            "12345678-1234-1234-1234-1234567890AB",
            "123456781234123412341234567890ab",
            "{12345678-1234-1234-1234-1234567890ab}",
            "urn:uuid:12345678-1234-1234-1234-1234567890ab",
            "not-a-uuid",
            "",
        ] {
            assert!(path_uuid(raw).is_err(), "{raw}");
        }
    }

    fn app() -> axum::Router {
        // Port 1 is never bound, so proxied (unowned) methods fail closed
        // with 502 instead of reaching a dev server.
        crate::routes::with_routes(
            AppState::with_edge(
                "0.1.0",
                crate::edge::EdgeHandle::for_tests("http://127.0.0.1:1"),
            ),
            routes(),
        )
    }

    async fn status(method: &str, uri: &str) -> StatusCode {
        let request = axum::http::Request::builder()
            .method(method)
            .uri(uri)
            .body(axum::body::Body::empty())
            .expect("request");
        app().oneshot(request).await.expect("serve").status()
    }

    /// FX-CYCMOD-08 route table: the 7 module paths, owned methods only
    /// (anonymous callers 401 at the Rust auth layer, never a proxy 502).
    #[tokio::test]
    async fn owned_methods_answer_401_anonymous() {
        let pid = "11111111-1111-1111-1111-111111111111";
        let mid = "22222222-2222-2222-2222-222222222222";
        let iid = "33333333-3333-3333-3333-333333333333";
        let base = |suffix: &str| format!("/api/v1/workspaces/acme/projects/{pid}/{suffix}");
        for (method, uri) in [
            ("GET", base("modules/")),
            ("POST", base("modules/")),
            ("GET", base(&format!("modules/{mid}/"))),
            ("PATCH", base(&format!("modules/{mid}/"))),
            ("DELETE", base(&format!("modules/{mid}/"))),
            ("GET", base(&format!("modules/{mid}/module-issues/"))),
            ("POST", base(&format!("modules/{mid}/module-issues/"))),
            (
                "DELETE",
                base(&format!("modules/{mid}/module-issues/{iid}/")),
            ),
            ("POST", base(&format!("modules/{mid}/archive/"))),
            ("GET", base("archived-modules/")),
            (
                "DELETE",
                base(&format!("archived-modules/{mid}/unarchive/")),
            ),
        ] {
            assert_eq!(
                status(method, &uri).await,
                StatusCode::UNAUTHORIZED,
                "{method} {uri}"
            );
        }
    }

    /// Unowned methods proxy to Django (502 fail-closed with the test
    /// edge): the DELETE-only issue-detail GET, PUT/PATCH anywhere, and
    /// GET on the archive path.
    #[tokio::test]
    async fn unowned_methods_proxy() {
        let pid = "11111111-1111-1111-1111-111111111111";
        let mid = "22222222-2222-2222-2222-222222222222";
        let iid = "33333333-3333-3333-3333-333333333333";
        for (method, uri) in [
            (
                "PUT",
                format!("/api/v1/workspaces/acme/projects/{pid}/modules/"),
            ),
            (
                "POST",
                format!("/api/v1/workspaces/acme/projects/{pid}/modules/{mid}/"),
            ),
            (
                "GET",
                format!(
                    "/api/v1/workspaces/acme/projects/{pid}/modules/{mid}/module-issues/{iid}/"
                ),
            ),
            (
                "GET",
                format!("/api/v1/workspaces/acme/projects/{pid}/modules/{mid}/archive/"),
            ),
            (
                "POST",
                format!("/api/v1/workspaces/acme/projects/{pid}/archived-modules/"),
            ),
            (
                "GET",
                format!("/api/v1/workspaces/acme/projects/{pid}/archived-modules/{mid}/unarchive/"),
            ),
        ] {
            assert_eq!(
                status(method, &uri).await,
                StatusCode::BAD_GATEWAY,
                "{method} {uri}"
            );
        }
    }

    /// Bad-UUID path params proxy before auth (Django's resolver 404
    /// precedes any 401): 502 fail-closed with the test edge, anonymous or
    /// not.
    #[tokio::test]
    async fn bad_uuid_params_proxy_before_auth() {
        let pid = "11111111-1111-1111-1111-111111111111";
        for (method, uri) in [
            (
                "GET",
                format!("/api/v1/workspaces/acme/projects/{pid}/modules/not-a-uuid/"),
            ),
            (
                "PATCH",
                format!("/api/v1/workspaces/acme/projects/{pid}/modules/not-a-uuid/"),
            ),
            (
                "DELETE",
                format!("/api/v1/workspaces/acme/projects/{pid}/modules/not-a-uuid/"),
            ),
            (
                "GET",
                format!("/api/v1/workspaces/acme/projects/{pid}/modules/not-a-uuid/module-issues/"),
            ),
            (
                "POST",
                format!("/api/v1/workspaces/acme/projects/{pid}/modules/not-a-uuid/module-issues/"),
            ),
            (
                "DELETE",
                format!("/api/v1/workspaces/acme/projects/{pid}/modules/22222222-2222-2222-2222-222222222222/module-issues/not-a-uuid/"),
            ),
            (
                "POST",
                format!("/api/v1/workspaces/acme/projects/{pid}/modules/not-a-uuid/archive/"),
            ),
            (
                "DELETE",
                format!("/api/v1/workspaces/acme/projects/{pid}/archived-modules/not-a-uuid/unarchive/"),
            ),
        ] {
            assert_eq!(
                status(method, &uri).await,
                StatusCode::BAD_GATEWAY,
                "{method} {uri}"
            );
        }
    }

    #[test]
    fn denial_bodies_are_exact() {
        for (denial, status, body) in [
            (
                Denial::Unauthorized,
                StatusCode::UNAUTHORIZED,
                UNAUTHENTICATED_BODY,
            ),
            (
                Denial::InvalidToken,
                StatusCode::FORBIDDEN,
                INVALID_TOKEN_BODY,
            ),
            (
                Denial::Forbidden,
                StatusCode::FORBIDDEN,
                crate::v1_cycles_modules::gates::CLASS_DENIAL_BODY,
            ),
            (Denial::NotFound, StatusCode::NOT_FOUND, NOT_FOUND_BODY),
            (
                Denial::ProjectNotFound,
                StatusCode::NOT_FOUND,
                PROJECT_NOT_FOUND_BODY,
            ),
            (
                Denial::ServerError,
                StatusCode::INTERNAL_SERVER_ERROR,
                SERVER_ERROR_BODY,
            ),
        ] {
            let (actual_status, actual_body) = denial.status_and_body();
            assert_eq!(actual_status, status);
            assert_eq!(actual_body, body);
        }
        assert_eq!(
            Denial::BadDetail("Invalid per_page parameter.".to_owned()).status_and_body(),
            (
                StatusCode::BAD_REQUEST,
                r#"{"detail":"Invalid per_page parameter."}"#.to_owned()
            )
        );
        assert_eq!(
            Denial::BadError("Issues are required.".to_owned()).status_and_body(),
            (
                StatusCode::BAD_REQUEST,
                r#"{"error":"Issues are required."}"#.to_owned()
            )
        );
    }

    #[test]
    fn parse_body_shapes() {
        assert!(parse_body(b"").expect("empty").is_empty());
        let map = parse_body(br#"{"name":"x"}"#).expect("object");
        assert_eq!(map.get("name"), Some(&Value::String("x".to_owned())));
        // DRF per-type names, byte-exact (null has its own message).
        for (raw, kind) in [
            ("[1]", "list"),
            ("\"s\"", "str"),
            ("5", "int"),
            ("5.5", "float"),
            ("true", "bool"),
            // Huge ints are still Python `int`, not `float`.
            ("1361129467683753853853498429727072845824", "int"),
            ("5e3", "float"),
        ] {
            let body = match parse_body(raw.as_bytes()).expect_err(raw) {
                Denial::FieldErrors(body) => body,
                denial => panic!("{raw}: expected FieldErrors, got {denial:?}"),
            };
            assert_eq!(
                body,
                format!(
                    r#"{{"non_field_errors":["Invalid data. Expected a dictionary, but got {kind}."]}}"#
                ),
                "{raw}"
            );
        }
        let body = match parse_body(b"null").expect_err("null") {
            Denial::FieldErrors(body) => body,
            denial => panic!("null: expected FieldErrors, got {denial:?}"),
        };
        assert_eq!(body, r#"{"non_field_errors":["No data provided"]}"#);
        // Malformed JSON carries the DRF prefix.
        let message = match parse_body(b"{oops").expect_err("unparseable") {
            Denial::BadDetail(message) => message,
            denial => panic!("expected BadDetail, got {denial:?}"),
        };
        assert!(
            message.starts_with("JSON parse error - "),
            "missing prefix: {message}"
        );
    }

    #[test]
    fn python_repr_echoes() {
        assert_eq!(py_repr(&Value::Null), "None");
        assert_eq!(py_repr(&Value::Bool(true)), "True");
        assert_eq!(py_repr(&serde_json::json!(5)), "5");
        assert_eq!(py_repr(&serde_json::json!(1.5)), "1.5");
        assert_eq!(py_repr(&serde_json::json!(["a"])), "['a']");
        assert_eq!(py_repr(&serde_json::json!([])), "[]");
        assert_eq!(py_repr(&serde_json::json!({"a": 1})), "{'a': 1}");
        let huge: Value =
            serde_json::from_str("1361129467683753853853498429727072845824").expect("big int");
        assert_eq!(py_repr(&huge), "1361129467683753853853498429727072845824");
    }

    #[test]
    fn char_coercion_edges() {
        // Required.
        assert_eq!(
            coerce_char(None, false, false, Some(255), None)
                .expect_err("required")
                .body,
            r#"["This field is required."]"#
        );
        // Blank.
        assert_eq!(
            coerce_char(
                Some(&Value::String("   ".to_owned())),
                false,
                false,
                Some(255),
                None
            )
            .expect_err("blank")
            .body,
            r#"["This field may not be blank."]"#
        );
        // Blank allowed collapses to "".
        assert_eq!(
            coerce_char(
                Some(&Value::String("  ".to_owned())),
                true,
                false,
                None,
                None
            )
            .expect("blank-ok"),
            Some(String::new())
        );
        // Numbers stringify; bools fail.
        assert_eq!(
            coerce_char(Some(&serde_json::json!(123)), false, false, Some(255), None).expect("int"),
            Some("123".to_owned())
        );
        assert_eq!(
            coerce_char(Some(&Value::Bool(true)), false, false, Some(255), None)
                .expect_err("bool")
                .body,
            r#"["Not a valid string."]"#
        );
        // Max length counts chars.
        assert_eq!(
            coerce_char(
                Some(&Value::String("n".repeat(256))),
                false,
                false,
                Some(255),
                None
            )
            .expect_err("long")
            .body,
            r#"["Ensure this field has no more than 255 characters."]"#
        );
        // Values strip; max_length counts the stripped value.
        assert_eq!(
            coerce_char(
                Some(&Value::String("  ENG  ".to_owned())),
                false,
                false,
                Some(12),
                None
            )
            .expect("trim"),
            Some("ENG".to_owned())
        );
        assert_eq!(
            coerce_char(
                Some(&Value::String(format!("  {}  ", "n".repeat(255)))),
                false,
                false,
                Some(255),
                None
            )
            .expect("trimmed-fits"),
            Some("n".repeat(255))
        );
        // Embedded null chars fail (model validator via ModelSerializer).
        assert_eq!(
            coerce_char(
                Some(&Value::String("a\u{0}b".to_owned())),
                false,
                false,
                Some(255),
                None
            )
            .expect_err("null-char")
            .body,
            r#"["Null characters are not allowed."]"#
        );
    }

    #[test]
    fn char_surrogate_gate_712() {
        // A lone surrogate from the charset decode fails with its value.
        assert_eq!(
            coerce_char(
                Some(&Value::String("\u{FFFD}693".to_owned())),
                false,
                false,
                Some(255),
                Some(0xD801)
            )
            .expect_err("surrogate")
            .body,
            r#"["Surrogate characters are not allowed: U+D801."]"#
        );
        // A literal placeholder with no span stays literal text.
        assert_eq!(
            coerce_char(
                Some(&Value::String("\u{FFFD}693".to_owned())),
                false,
                false,
                Some(255),
                None
            )
            .expect("literal-fffd"),
            Some("\u{FFFD}693".to_owned())
        );
        // Validators collect: long + null + surrogate answers all three.
        assert_eq!(
            coerce_char(
                Some(&Value::String(format!("a\u{0}{}", "n".repeat(255)))),
                false,
                false,
                Some(255),
                Some(0xD801)
            )
            .expect_err("collected")
            .body,
            r#"["Ensure this field has no more than 255 characters.","Null characters are not allowed.","Surrogate characters are not allowed: U+D801."]"#
        );
        // Long + null without surrogate collects both (Django parity).
        assert_eq!(
            coerce_char(
                Some(&Value::String(format!("a\u{0}{}", "n".repeat(255)))),
                false,
                false,
                Some(255),
                None
            )
            .expect_err("collected-pair")
            .body,
            r#"["Ensure this field has no more than 255 characters.","Null characters are not allowed."]"#
        );
    }

    #[test]
    fn field_surr_attribution_712() {
        // Tier 3 since PIDASHCONV-1552/1555: spans are always empty (JSON
        // with spans 400s at parse; form spans never filled), so no field
        // ever attributes a surrogate. A literal placeholder stays text.
        assert!(json_field_surr("{\"name\": \"\u{fffd}693\"}", &[(10, 0xD801)]).is_empty());
        assert!(json_field_surr("{\"name\": \"\u{fffd}693\"}", &[]).is_empty());
        assert!(json_field_surr("{\"name\": ", &[(0, 0xD800)]).is_empty());
        let map: serde_json::Map<String, Value> =
            serde_json::from_str("{\"name\": \"\u{fffd}693\"}").expect("form map");
        let mut surr: BTreeMap<String, Vec<Vec<(usize, u16)>>> = BTreeMap::new();
        surr.insert("name".to_owned(), vec![vec![(0, 0xD801)]]);
        assert!(form_field_surr(&map, &surr).is_empty());
    }

    #[test]
    fn members_dirty_attribution_732() {
        // Tier 3 since PIDASHCONV-1552/1555: spans never attribute (see
        // field_surr_attribution_712); members flags stay all-clean.
        assert!(
            json_members_dirty("{\"members\": [\"\u{fffd}\", \"ok\"]}", &[(14, 0xD801)]).is_empty()
        );
        assert!(json_members_dirty("{\"members\": ", &[(0, 0xD800)]).is_empty());
        let map: serde_json::Map<String, Value> =
            serde_json::from_str("{\"members\": [\"\u{fffd}a\", \"ok\"]}").expect("form map");
        let mut surr: BTreeMap<String, Vec<Vec<(usize, u16)>>> = BTreeMap::new();
        surr.insert("members".to_owned(), vec![vec![(0, 0xD801)], Vec::new()]);
        assert_eq!(form_members_dirty(&map, &surr), vec![false, false]);
    }

    #[test]
    fn renderer_crash_denial_732() {
        // The crash answers the exact wsgiref plain-500 bytes (same consts
        // cycle uses), with `text/plain` and no JSON envelope.
        let denial = Denial::RendererCrash;
        assert_eq!(denial.content_type(), "text/plain");
        let (status, body) = denial.status_and_body();
        assert_eq!(status, axum::http::StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(body, super::super::json::PLAIN_CRASH_BODY.to_owned());
    }

    #[test]
    fn choice_coercion_echoes_python() {
        let choices = ["planned", "in-progress"];
        assert_eq!(
            coerce_choice(Some(&serde_json::json!(["a"])), &choices, false)
                .expect("shallow")
                .expect_err("list")
                .body,
            r#"["\"['a']\" is not a valid choice."]"#
        );
        assert_eq!(
            coerce_choice(Some(&Value::Bool(true)), &choices, false)
                .expect("shallow")
                .expect_err("bool")
                .body,
            r#"["\"True\" is not a valid choice."]"#
        );
        assert_eq!(
            coerce_choice(Some(&Value::Null), &choices, false)
                .expect("shallow")
                .expect_err("null")
                .body,
            r#"["This field may not be null."]"#
        );
        assert_eq!(
            coerce_choice(Some(&Value::String("planned".to_owned())), &choices, false)
                .expect("shallow")
                .expect("ok"),
            Some("planned".to_owned())
        );
        // A dirty top-level string echoes raw into the choice message,
        // which crashes the renderer (the oracle's plain 500); only nested
        // members stay clean 400s (callers never flag them dirty).
        assert!(matches!(
            coerce_choice(
                Some(&Value::String("\u{FFFD}732".to_owned())),
                &choices,
                true
            ),
            Err(Denial::RendererCrash)
        ));
        assert!(
            coerce_choice(Some(&serde_json::json!(["\u{FFFD}"])), &choices, false)
                .expect("shallow")
                .is_err()
        );
    }

    #[test]
    fn pk_coercion_edges() {
        // Bool is the only incorrect_type.
        assert_eq!(
            coerce_pk_value(&Value::Bool(true), true, false)
                .expect("shallow")
                .expect_err("bool")
                .body,
            r#"["Incorrect type. Expected pk value, received bool."]"#
        );
        // Empty string is None for lead, the null error for members children
        // (`RelatedField.run_validation` forces `''` to `None` before the
        // `allow_null` check — verified live against the real field classes).
        assert_eq!(
            coerce_pk_value(&Value::String(String::new()), true, false)
                .expect("shallow")
                .expect("lead-empty"),
            PkValue::Null
        );
        assert_eq!(
            coerce_pk_value(&Value::String(String::new()), false, false)
                .expect("shallow")
                .expect_err("child-empty")
                .body,
            r#"["This field may not be null."]"#
        );
        // Curly quotes on invalid UUIDs.
        assert_eq!(
            coerce_pk_value(&Value::String("not-a-uuid".to_owned()), true, false)
                .expect("shallow")
                .expect_err("bad-uuid")
                .body,
            "[\"\u{201c}not-a-uuid\u{201d} is not a valid UUID.\"]"
        );
        assert_eq!(
            coerce_pk_value(&serde_json::json!([]), true, false)
                .expect("shallow")
                .expect_err("list")
                .body,
            "[\"\u{201c}[]\u{201d} is not a valid UUID.\"]"
        );
        // Ints coerce via UUID(int=...).
        assert_eq!(
            coerce_pk_value(&serde_json::json!(5), true, false)
                .expect("shallow")
                .expect("int"),
            PkValue::Id(uuid::Uuid::from_u128(5))
        );
        assert!(coerce_pk_value(&serde_json::json!(-5), true, false)
            .expect("shallow")
            .is_err());
        // Floats always fail.
        assert!(coerce_pk_value(&serde_json::json!(1.5), true, false)
            .expect("shallow")
            .is_err());
        // Valid UUIDs pass through.
        let id = uuid::Uuid::parse_str("11111111-1111-1111-1111-111111111111").expect("uuid");
        assert_eq!(
            coerce_pk_value(&Value::String(id.to_string()), true, false)
                .expect("shallow")
                .expect("uuid"),
            PkValue::Id(id)
        );
        // A dirty top-level string echoes raw into the UUID message and
        // crashes the renderer (verified live on lead and members alike).
        assert!(matches!(
            coerce_pk_value(&Value::String("\u{FFFD}732".to_owned()), true, true),
            Err(Denial::RendererCrash)
        ));
        assert!(matches!(
            coerce_pk_value(&Value::String("\u{FFFD}732".to_owned()), false, true),
            Err(Denial::RendererCrash)
        ));
    }

    #[test]
    fn indexed_dict_echo_shapes() {
        // `str(MultiValueDict)`: insertion-ordered `{k: [v]}` pairs (P5).
        let item = serde_json::json!([{"x": ["1"]}, {"y": ["2"]}]);
        let mut uploads: &[super::super::body::FilePart] = &[];
        assert_eq!(
            render_indexed_dict(&item, &mut uploads).expect("dict"),
            "<MultiValueDict: {'x': ['1'], 'y': ['2']}>"
        );
        assert!(uploads.is_empty());
        // Null values pop the next upload and render its file repr (P2).
        let item = serde_json::json!([{"x": [null]}]);
        let part = super::super::body::FilePart {
            filename: "g.txt".to_owned(),
            content_type: "text/plain".to_owned(),
            bytes: b"hi".to_vec(),
            in_memory: true,
        };
        let mut uploads: &[super::super::body::FilePart] = std::slice::from_ref(&part);
        assert_eq!(
            render_indexed_dict(&item, &mut uploads).expect("dict-file"),
            "<MultiValueDict: {'x': [<InMemoryUploadedFile: g.txt (text/plain)>]}>"
        );
        assert!(uploads.is_empty());
        // Big bodies spill to temp storage (upload handler threshold).
        let big = super::super::body::FilePart {
            filename: "big.bin".to_owned(),
            content_type: String::new(),
            bytes: Vec::new(),
            in_memory: false,
        };
        assert_eq!(upload_repr(&big), "<TemporaryUploadedFile: big.bin ()>");
        // Non-dict shapes fall back to scalar coercion.
        let mut uploads: &[super::super::body::FilePart] = &[];
        assert!(render_indexed_dict(&serde_json::json!("x"), &mut uploads).is_none());
        assert!(
            render_indexed_dict(&serde_json::json!([{"x": ["1", "2"]}]), &mut uploads).is_none()
        );
        assert!(render_indexed_dict(&serde_json::json!([{"x": [null]}]), &mut uploads).is_none());
    }

    #[test]
    fn members_shape_edges() {
        assert_eq!(coerce_members_shape(None).expect("absent"), None);
        assert_eq!(
            coerce_members_shape(Some(&Value::Null))
                .expect_err("null")
                .body,
            r#"["This field may not be null."]"#
        );
        assert_eq!(
            coerce_members_shape(Some(&serde_json::json!({})))
                .expect_err("dict")
                .body,
            r#"["Expected a list of items but got type \"dict\"."]"#
        );
        // Numbers echo their Python type names.
        assert_eq!(
            coerce_members_shape(Some(&serde_json::json!(5)))
                .expect_err("int")
                .body,
            r#"["Expected a list of items but got type \"int\"."]"#
        );
        assert_eq!(
            coerce_members_shape(Some(&serde_json::json!(5.5)))
                .expect_err("float")
                .body,
            r#"["Expected a list of items but got type \"float\"."]"#
        );
        let items = coerce_members_shape(Some(&serde_json::json!(["a"]))).expect("list");
        assert_eq!(items, Some(vec![Value::String("a".to_owned())]));
    }

    #[test]
    fn estimate_point_none_shape() {
        // `EstimatePointSerializer(None).data`, byte-exact (key order kept).
        assert_eq!(
            serde_json::to_string(&estimate_point_none()).expect("json"),
            r#"{"deleted_at":null,"key":null,"description":"","value":"","created_by":null,"updated_by":null}"#
        );
    }

    #[test]
    fn avatar_text_arm_edges() {
        // `db/models/user.py:149-151`: `if self.avatar:` — only the empty
        // string is falsy; whitespace-only text renders as-is.
        assert_eq!(render_avatar_text(""), Value::Null);
        assert_eq!(
            render_avatar_text("https://cdn.example/x.png"),
            Value::String("https://cdn.example/x.png".to_owned())
        );
        assert_eq!(render_avatar_text("   "), Value::String("   ".to_owned()));
    }

    #[test]
    fn module_date_shapes() {
        // Django `parse_date` allows 1-2 digit month/day.
        assert_eq!(
            parse_module_date("2024-1-5"),
            chrono::NaiveDate::from_ymd_opt(2024, 1, 5)
        );
        assert_eq!(
            parse_module_date("2024-01-05"),
            chrono::NaiveDate::from_ymd_opt(2024, 1, 5)
        );
        // Calendar check + strict shape still apply.
        assert_eq!(parse_module_date("2024-13-5"), None);
        assert_eq!(parse_module_date("2024-02-30"), None);
        assert_eq!(parse_module_date("2024-1-5x"), None);
        assert_eq!(parse_module_date("24-01-05"), None);
        assert_eq!(parse_module_date("2024-001-05"), None);
        assert_eq!(parse_module_date("2024-01"), None);
    }

    #[test]
    fn module_date_iso_extras() {
        // `fromisoformat` extras Django accepts (every value verified live
        // vs Django 4.2.30): basic `YYYYMMDD`, week dates with and without
        // the day (dayless means Monday), extended and basic.
        let accepted = [
            ("2024-W05-6", (2024, 2, 3)),
            ("20240105", (2024, 1, 5)),
            ("2024-W05", (2024, 1, 29)),
            ("2024W05", (2024, 1, 29)),
            ("2024W056", (2024, 2, 3)),
            ("2024-W05-7", (2024, 2, 4)),
            ("2024-W01-1", (2024, 1, 1)),
            ("2023-W01-1", (2023, 1, 2)),
            ("2019-W01-1", (2018, 12, 31)),
            ("2021-W52-7", (2022, 1, 2)),
            ("2015-W52-7", (2015, 12, 27)),
            ("2020-W53-1", (2020, 12, 28)),
            ("2020-W53-7", (2021, 1, 3)),
            ("2015-W53-1", (2015, 12, 28)),
            ("0001-W01-1", (1, 1, 1)),
            ("0001W011", (1, 1, 1)),
            ("00010101", (1, 1, 1)),
            ("99991231", (9999, 12, 31)),
            ("9999-W52-1", (9999, 12, 27)),
            ("9999-W52-5", (9999, 12, 31)),
            ("9999W521", (9999, 12, 27)),
        ];
        for (text, (year, month, day)) in accepted {
            assert_eq!(
                parse_module_date(text),
                chrono::NaiveDate::from_ymd_opt(year, month, day),
                "{}",
                text
            );
        }
        // Rejected on both sides (verified live): ordinals, week 53 in
        // short years, week 00, day 0/8, unpadded or lowercase weeks,
        // mixed dashes, bad widths, year 0, overflow past 9999-12-31.
        let rejected = [
            "2024-036",
            "2024-060",
            "2024056",
            "2021-W53-1",
            "2024-W53-7",
            "9999W527",
            "9999-W52-6",
            "9999-W52-7",
            "2024-W05-0",
            "2024-W05-8",
            "2024-W00-1",
            "2024-W5-6",
            "2024-w05-6",
            "2024W05-6",
            "2024-W056",
            "2024-W05-06",
            "2024-W05-",
            "2024-W5",
            "2024W5",
            "2024-W",
            "2024W",
            "2024010",
            "202402031",
            "020240203",
            "20240010",
            "20240100",
            "20240230",
            "20241301",
            "00000101",
            "0000-W01-1",
            "20244-W05-6",
            "+2024-W05-6",
            "20240105\n",
            "2024-W05-6\n",
            "20240105 ",
            " 20240105",
            "2024-02-03T00:00:00",
            "",
        ];
        for text in rejected {
            assert_eq!(parse_module_date(text), None, "{}", text);
        }
    }

    #[test]
    fn issue_list_edges() {
        // Pre-lookup shape gate: missing / empty answer "required"; null and
        // non-sized scalars 500; non-empty payloads pass WITHOUT any UUID
        // check (PIDASHCONV-1194: the module 404 must run first).
        assert!(matches!(
            coerce_issue_shape(None).expect_err("missing"),
            Denial::BadError(_)
        ));
        for empty in [
            serde_json::json!([]),
            serde_json::json!({}),
            serde_json::json!(""),
        ] {
            assert!(matches!(
                coerce_issue_shape(Some(&empty)).expect_err("empty"),
                Denial::BadError(_)
            ));
        }
        assert!(matches!(
            coerce_issue_shape(Some(&Value::Null)).expect_err("null"),
            Denial::ServerError
        ));
        assert!(matches!(
            coerce_issue_shape(Some(&serde_json::json!(5))).expect_err("int"),
            Denial::ServerError
        ));
        assert!(coerce_issue_shape(Some(&serde_json::json!("abc"))).is_ok());
        assert!(coerce_issue_shape(Some(&serde_json::json!({"x": 1}))).is_ok());
        assert!(coerce_issue_shape(Some(&serde_json::json!(["nope"]))).is_ok());

        // Post-lookup candidates: bad UUIDs 400; strings iterate chars and
        // dicts iterate keys; null items pass through.
        assert!(matches!(
            coerce_issue_candidates(Some(&serde_json::json!(["nope"]))).expect_err("bad"),
            Denial::BadError(_)
        ));
        assert!(matches!(
            coerce_issue_candidates(Some(&serde_json::json!("abc"))).expect_err("bad-str"),
            Denial::BadError(_)
        ));
        let out =
            coerce_issue_candidates(Some(&Value::Array(vec![Value::Null]))).expect("null-item");
        assert!(matches!(out.as_slice(), [IssueCandidate::Null]));
        assert!(coerce_issue_candidates(Some(&serde_json::json!({"nope": 1}))).is_err());
    }

    #[test]
    fn issue_order_resolution() {
        use pidash_db::v1_cycles_modules::module_queries::{M2MOrder, OrderTarget, RelatedOrder};
        assert_eq!(resolve_issue_order(None).column, "created_at");
        assert!(!resolve_issue_order(None).descending);
        assert_eq!(resolve_issue_order(None).target, OrderTarget::Base);
        let order = resolve_issue_order(Some("-created_at"));
        assert!(order.descending);
        assert_eq!(order.column, "created_at");
        assert_eq!(order.target, OrderTarget::Base);
        // PIDASHCONV-511: bare FKs (and the reverse FK `issue_module`)
        // order by the related `Meta.ordering`, carrying the request
        // direction (the builder XORs it onto each term).
        for (name, which) in [
            ("state", RelatedOrder::State),
            ("project", RelatedOrder::Project),
            ("workspace", RelatedOrder::Workspace),
            ("parent", RelatedOrder::Parent),
            ("created_by", RelatedOrder::CreatedBy),
            ("updated_by", RelatedOrder::UpdatedBy),
            ("estimate_point", RelatedOrder::EstimatePoint),
            ("assigned_pod", RelatedOrder::AssignedPod),
            ("issue_module", RelatedOrder::IssueModule),
        ] {
            let order = resolve_issue_order(Some(name));
            assert_eq!(order.target, OrderTarget::Related(which), "{name}");
            assert_eq!(order.column, name);
            assert!(!order.descending);
            let negated = format!("-{name}");
            let order = resolve_issue_order(Some(&negated));
            assert_eq!(order.target, OrderTarget::Related(which), "{negated}");
            assert!(order.descending);
        }
        // `type` is the exception: `IssueType` has no `Meta.ordering`,
        // so Django orders by the local `type_id` with no join.
        let order = resolve_issue_order(Some("type"));
        assert_eq!(order.target, OrderTarget::Base);
        assert_eq!(order.column, "type_id");
        assert!(!order.descending);
        let order = resolve_issue_order(Some("-type"));
        assert_eq!(order.target, OrderTarget::Base);
        assert_eq!(order.column, "type_id");
        assert!(order.descending);
        // PIDASHCONV-510: exact `?` is random; `-?` passes through to
        // 500 exactly like Django's FieldError for it.
        let order = resolve_issue_order(Some("?"));
        assert_eq!(order.target, OrderTarget::Random);
        assert!(!order.descending);
        let order = resolve_issue_order(Some("-?"));
        assert_eq!(order.target, OrderTarget::Base);
        assert_eq!(order.column, "?");
        assert!(order.descending);
        // Only the annotations that exist at `.order_by()` time order by
        // alias; the late ones pass through (Django FieldErrors → 500).
        let order = resolve_issue_order(Some("sub_issues_count"));
        assert_eq!(order.target, OrderTarget::Alias);
        assert_eq!(order.column, "sub_issues_count");
        assert!(!order.descending);
        let order = resolve_issue_order(Some("-bridge_id"));
        assert_eq!(order.target, OrderTarget::Alias);
        assert!(order.descending);
        let order = resolve_issue_order(Some("link_count"));
        assert_eq!(order.target, OrderTarget::Base);
        assert_eq!(order.column, "link_count");
        let order = resolve_issue_order(Some("attachment_count"));
        assert_eq!(order.target, OrderTarget::Base);
        // Bare M2M names carry the request direction (the builder inverts
        // it onto the related `-created_at` ordering).
        let order = resolve_issue_order(Some("assignees"));
        assert_eq!(order.target, OrderTarget::M2M(M2MOrder::Assignees));
        assert!(!order.descending);
        let order = resolve_issue_order(Some("-assignees"));
        assert_eq!(order.target, OrderTarget::M2M(M2MOrder::Assignees));
        assert!(order.descending);
        let order = resolve_issue_order(Some("labels"));
        assert_eq!(order.target, OrderTarget::M2M(M2MOrder::Labels));
        // Single-level traversals onto already-joined tables; the tail
        // passes raw (bad tails 500 at the database like FieldError).
        let order = resolve_issue_order(Some("state__group"));
        assert_eq!(order.target, OrderTarget::Table("states"));
        assert_eq!(order.column, "group");
        assert!(!order.descending);
        let order = resolve_issue_order(Some("-state__group"));
        assert_eq!(order.target, OrderTarget::Table("states"));
        assert!(order.descending);
        let order = resolve_issue_order(Some("parent__created_at"));
        assert_eq!(order.target, OrderTarget::Table("T7"));
        let order = resolve_issue_order(Some("issue_module__id"));
        assert_eq!(order.target, OrderTarget::Table("module_issues"));
        let order = resolve_issue_order(Some("project__name"));
        assert_eq!(order.target, OrderTarget::Table("projects"));
        let order = resolve_issue_order(Some("workspace__slug"));
        assert_eq!(order.target, OrderTarget::Table("workspaces"));
        let order = resolve_issue_order(Some("state__nope"));
        assert_eq!(order.target, OrderTarget::Table("states"));
        assert_eq!(order.column, "nope");
        // Heads needing new joins pass through (residual divergences:
        // Django 200s, Rust 500s — documented in issue_traversal_table).
        let order = resolve_issue_order(Some("created_by__email"));
        assert_eq!(order.target, OrderTarget::Base);
        assert_eq!(order.column, "created_by__email");
        // Unknown and empty names pass through to the database 500.
        assert_eq!(resolve_issue_order(Some("bogus")).column, "bogus");
        assert_eq!(resolve_issue_order(Some("bogus")).target, OrderTarget::Base);
        let order = resolve_issue_order(Some(""));
        assert_eq!(order.target, OrderTarget::Base);
        assert_eq!(order.column, "");
    }

    #[test]
    fn m2m_envelope_total_counts_distinct() {
        // PIDASHCONV-510: M2M-multiplied rows collapse to distinct base
        // rows in the envelope totals (Django's count trims the
        // ordering-only joins).
        let a = uuid::Uuid::parse_str("aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa").expect("uuid");
        let b = uuid::Uuid::parse_str("bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb").expect("uuid");
        assert_eq!(count_distinct(vec![a, a, b]), 2);
        assert_eq!(count_distinct(vec![a, b]), 2);
        assert_eq!(count_distinct(vec![]), 0);
    }

    #[test]
    fn queryset_and_dump_rendering() {
        let id = uuid::Uuid::parse_str("aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa").expect("uuid");
        assert_eq!(
            render_queryset_str(&[id]),
            "<SoftDeletionQuerySet [UUID('aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa')]>"
        );
        assert_eq!(render_queryset_str(&[]), "<SoftDeletionQuerySet []>");
        assert_eq!(render_bridge_dump(&[]), "[]");
        let bridge = CreatedBridge {
            id,
            created_at: chrono::DateTime::parse_from_rfc3339("2026-10-01T07:07:25.057256+00:00")
                .expect("dt")
                .to_utc(),
            updated_at: chrono::DateTime::parse_from_rfc3339("2026-10-01T07:07:25+00:00")
                .expect("dt")
                .to_utc(),
            created_by: id,
            updated_by: id,
            project_id: id,
            workspace_id: id,
            module_id: id,
            issue_id: id,
        };
        let dump = render_bridge_dump(&[bridge]);
        assert!(dump.contains(r#""model": "db.moduleissue""#), "{dump}");
        assert!(
            dump.contains(r#""created_at": "2026-10-01T07:07:25.057256+00:00""#),
            "{dump}"
        );
        // Zero micros omit the fraction (Django `isoformat`).
        assert!(
            dump.contains(r#""updated_at": "2026-10-01T07:07:25+00:00""#),
            "{dump}"
        );
    }

    #[test]
    fn module_read_order_matches_fixture_shape() {
        // FX-CYCMOD-08 handler_shapes: 29 keys in wire order (7 declared +
        // 15 non-relational + 6 relations + members).
        assert_eq!(MODULE_READ_ORDER.len(), 29);
        assert_eq!(
            &MODULE_READ_ORDER[..7],
            [
                "id",
                "total_issues",
                "cancelled_issues",
                "completed_issues",
                "started_issues",
                "unstarted_issues",
                "backlog_issues"
            ]
        );
        assert_eq!(
            &MODULE_READ_ORDER[23..],
            [
                "created_by",
                "updated_by",
                "project",
                "workspace",
                "lead",
                "members"
            ]
        );
    }

    #[test]
    fn python_truthiness_and_stored_equality() {
        assert!(!py_truthy(&Value::Null));
        assert!(!py_truthy(&serde_json::json!("")));
        assert!(!py_truthy(&serde_json::json!(0)));
        assert!(py_truthy(&serde_json::json!(5)));
        assert!(py_truthy(&serde_json::json!("x")));
        assert!(py_equals_stored(
            &Some("5".to_owned()),
            &serde_json::json!("5")
        ));
        assert!(!py_equals_stored(
            &Some("5".to_owned()),
            &serde_json::json!(5)
        ));
        assert!(py_equals_stored(&None, &Value::Null));
    }

    #[test]
    fn fields_param_edges() {
        let query: QueryMap = HashMap::new();
        assert_eq!(fields_param(&query, "fields"), None);
        let mut query: QueryMap = HashMap::new();
        query.insert(
            "fields".to_owned(),
            OneOrMany::One("name,,status".to_owned()),
        );
        assert_eq!(
            fields_param(&query, "fields"),
            Some(vec!["name".to_owned(), "status".to_owned()])
        );
    }

    #[test]
    fn form_members_dump_as_querydict_scalars() {
        // Task payloads render the raw QueryDict (PIDASHCONV-763): the
        // module create/patch `model_activity` dumps project form
        // `members` arrays to last-wins scalars; validation keeps arrays.
        let raw = b"name=m&members=a&members=b";
        let mut headers = HeaderMap::new();
        headers.insert(
            "content-type",
            "application/x-www-form-urlencoded".parse().unwrap(),
        );
        headers.insert("content-length", raw.len().to_string().parse().unwrap());
        let ((mut map, _), _, _, html) = parse_body_ct(&headers, raw).expect("parses");
        assert!(html);
        assert_eq!(map["members"], serde_json::json!(["a", "b"]));
        crate::v1_cycles_modules::body::project_list_scalars(
            &mut map,
            crate::v1_cycles_modules::body::MODULE_BODY_SPEC.list_fields,
        );
        assert_eq!(map["members"], serde_json::json!("b"));
    }

    /// F-N1: quote-breakout payloads stay inside the identifier — the
    /// `pg_sleep` timing probe (200/2.04s) now 500s on the unknown column.
    /// PIDASHCONV-510/511 renders through sea-query identifiers (which double
    /// `"`), so this pins the final SQL, not the resolver string.
    #[test]
    fn order_by_injection_escaped() {
        use sea_orm::sea_query::PostgresQueryBuilder;
        for (raw, term) in [
            ("created_at", r#""issues"."created_at" ASC"#),
            ("-created_at", r#""issues"."created_at" DESC"#),
            (
                "created_at\", \"created_at",
                r#""issues"."created_at"", ""created_at" ASC"#,
            ),
            (
                "state__sequence\", \"sequence",
                r#""states"."sequence"", ""sequence" ASC"#,
            ),
            (
                "created_at\", (SELECT pg_sleep(2))::text--",
                r#""issues"."created_at"", (SELECT pg_sleep(2))::text--" ASC"#,
            ),
        ] {
            let order = resolve_issue_order(Some(raw));
            let sql = queries::module_issue_list_get(
                &order,
                &TenantScope {
                    slug: "acme",
                    project_id: uuid::Uuid::nil(),
                },
                uuid::Uuid::nil(),
            )
            .to_string(PostgresQueryBuilder);
            assert!(sql.contains(term), "{raw}: {sql}");
        }
    }

    /// Live module reads over seeded temp tables: the list builder counts
    /// and decodes through the SeaORM path (the same statements the
    /// handlers run).
    #[tokio::test]
    async fn live_module_list_reads() {
        let Ok(url) = std::env::var("DATABASE_URL") else {
            eprintln!("skipping live-db test: DATABASE_URL is not set");
            return;
        };
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(1)
            .connect(&url)
            .await
            .expect("connect");
        for table in [
            "workspaces",
            "projects",
            "project_members",
            "users",
            "modules",
            "module_issues",
            "issues",
            "states",
            "module_members",
        ] {
            sqlx::query(&format!(
                "CREATE TEMP TABLE {table} AS SELECT * FROM public.{table} WITH NO DATA"
            ))
            .execute(&pool)
            .await
            .expect("temp table");
        }
        sqlx::query("ALTER TABLE modules ADD PRIMARY KEY (id)")
            .execute(&pool)
            .await
            .expect("pk");
        let (ws, project, actor, module, done, started) = (
            uuid::Uuid::new_v4(),
            uuid::Uuid::new_v4(),
            uuid::Uuid::new_v4(),
            uuid::Uuid::new_v4(),
            uuid::Uuid::new_v4(),
            uuid::Uuid::new_v4(),
        );
        let (i_done, i_started) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
        let issue = |id: uuid::Uuid, state: uuid::Uuid, age: i32| {
            format!(
                "INSERT INTO issues (id, name, workspace_id, project_id, state_id, sort_order, priority, complexity_score, sequence_id, created_at, updated_at, is_draft, archived_at, description_html, description_json, git_work_branch, workpad) VALUES ('{id}', 'n', '{ws}', '{project}', '{state}', 1, 'none', 0, 1, now() - interval '{age} min', now(), false, NULL, '', '{{}}', '', '')"
            )
        };
        let bridge = |issue: uuid::Uuid, age: i32| {
            format!(
                "INSERT INTO module_issues (id, created_at, updated_at, project_id, workspace_id, module_id, issue_id) VALUES ('{}', now() - interval '{age} min', now(), '{project}', '{ws}', '{module}', '{issue}')",
                uuid::Uuid::new_v4()
            )
        };
        for sql in [
            format!("INSERT INTO workspaces (id, slug, name, created_at, updated_at, owner_id, timezone, background_color) VALUES ('{ws}', 'acme', 'Acme', now(), now(), '{actor}', 'UTC', '')"),
            format!("INSERT INTO projects (id, workspace_id, name, identifier, created_at, updated_at, cycle_view, module_view, timezone) VALUES ('{project}', '{ws}', 'P', 'P', now(), now(), true, true, 'UTC')"),
            format!("INSERT INTO project_members (id, workspace_id, project_id, member_id, role, is_active, created_at, updated_at) VALUES ('{}', '{ws}', '{project}', '{actor}', 20, true, now(), now())", uuid::Uuid::new_v4()),
            format!("INSERT INTO users (id, display_name, avatar, email, first_name, last_name, created_at, updated_at, username, password, date_joined, user_timezone) VALUES ('{actor}', 'Ada', 'http://a/x.png', 'ada@example.invalid', 'Ada', 'L', now(), now(), 'ada', '', now(), 'UTC')"),
            format!("INSERT INTO states (id, name, \"group\", created_at, updated_at, description, color, slug, project_id, workspace_id, sequence, \"default\", is_triage) VALUES ('{done}', 'Done', 'completed', now(), now(), '', '', 'done', '{project}', '{ws}', 1, false, false), ('{started}', 'Doing', 'started', now(), now(), '', '', 'doing', '{project}', '{ws}', 2, false, false)"),
            format!("INSERT INTO modules (id, created_at, updated_at, project_id, workspace_id, name, description, view_props, sort_order, logo_props, status) VALUES ('{module}', now(), now(), '{project}', '{ws}', 'Epic 1', '', '{{}}', 65535, '{{}}', 'planned')"),
            issue(i_done, done, 2),
            issue(i_started, started, 1),
            bridge(i_done, 2),
            bridge(i_started, 1),
            format!("INSERT INTO module_members (id, created_at, updated_at, project_id, workspace_id, module_id, member_id) VALUES ('{}', now(), now(), '{project}', '{ws}', '{module}', '{actor}')", uuid::Uuid::new_v4()),
        ] {
            sqlx::query(&sql).execute(&pool).await.expect("seed");
        }
        let scope = TenantScope {
            slug: "acme",
            project_id: project,
        };
        let stmt = queries::module_list(
            &queries::OrderBy::default_module(),
            queries::ArchivedFilter::Live,
            &scope,
        );
        let rows = fetch_rows(&pool, &stmt, "modules-list-live")
            .await
            .expect("list");
        assert_eq!(rows.len(), 1);
        let detail = ModuleDetail::decode(&rows[0], "modules-list-live")
            .expect("decode")
            .with_list_annotations(&rows[0], "modules-list-live")
            .expect("annotations");
        assert_eq!(detail.id, module);
        assert_eq!(detail.name, "Epic 1");
        let ann = detail.annotations.expect("annotations");
        assert_eq!(ann.total, 2);
        assert_eq!(ann.completed, 1);
        assert_eq!(ann.started, 1);
        let members = fetch_members(&pool, &module).await.expect("members");
        assert_eq!(members, vec![actor]);
    }
}

#[cfg(test)]
mod pidashconv_736_tests {
    use super::normalize_resolve_identifier;

    #[test]
    fn resolve_identifier_strips_py_whitespace() {
        assert_eq!(normalize_resolve_identifier("  eng "), "ENG");
        // Python `str.strip()` also strips U+001C-U+001F (PIDASHCONV-736):
        // `%1C`-padded identifiers must resolve, not 404.
        for sep in ['\u{1c}', '\u{1d}', '\u{1e}', '\u{1f}'] {
            let padded = format!("{sep}eng{sep}");
            assert_eq!(
                normalize_resolve_identifier(&padded),
                "ENG",
                "U+{:04X} padding must strip like Python",
                sep as u32
            );
        }
        // TAB and U+0085 padding already matched Django; pin the behavior.
        assert_eq!(normalize_resolve_identifier("\teng\t"), "ENG");
        assert_eq!(normalize_resolve_identifier("\u{85}eng\u{85}"), "ENG");
    }
}

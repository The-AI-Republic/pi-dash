//! Cycle handlers (D-20 handlers, PIDASHCONV-362).
//!
//! Ports `apps/api/pi_dash/api/views/cycle.py:80-1210` (6 view classes,
//! 8 wired routes) onto the merged D-20 foundation, registered by
//! [`routes`] at the eight `apps/api/pi_dash/api/urls/cycle.py:16-57`
//! paths.
//!
//! Layering (all foundation use is read-only): row SQL in
//! `pidash_db::v1_cycles_modules` (`cycle` models, `cycle_queries`
//! builders), read-choice + validation rules in
//! `pidash_services::v1_cycles_modules` (`cycle_shapes`,
//! `cycle_queries`), field lists + shapes in
//! `pidash_types::v1_cycles_modules::cycle_shapes`, gate decisions in
//! `super::gates` over the F-06 kernel (`pidash_auth::permissions`),
//! task kwargs in `pidash_jobs::v1_cycles_modules::publish`. This module
//! owns the HTTP shell: API-key auth, the slug→UUID rewrite, permission
//! wiring, DRF field coercion, the write statements, the read-shape
//! rendering and the paginated envelope. The shell mirrors the merged
//! D-20 `module.rs` handlers (PIDASHCONV-406) and the D-19 `v1_projects`
//! handlers (PIDASHCONV-369/371), which duplicate it per file rather
//! than cross-importing.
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
//! * `cycle_view=current` returns a bare list, not the paginated
//!   envelope every other view returns (`views/cycle.py:201-210`).
//! * Archiving a cycle with a null `end_date` compares `None >= now`,
//!   raising `TypeError` → the generic 500 envelope
//!   (`views/cycle.py:770`).
//! * PATCH on a completed cycle narrows the payload to `sort_order`,
//!   but the serializer is built from `request.data` and
//!   `CycleUpdateSerializer` has no `sort_order` field, so the edit is
//!   a 200 no-op (`views/cycle.py:512-527`); worse, a completed-cycle
//!   PATCH carrying `name`+`sort_order` edits the name.
//! * Transfer to a missing cycle dereferences `new_cycle.end_date` on
//!   the `None` from `.first()` → 500 (`utils/cycle_transfer_issues.py:
//!   59-62`); a null old-cycle `end_date` passes the completed check.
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
//! * The cycle-issues POST move path is live: `str(issue_id) in issues`
//!   compares `str` against the raw JSON strings, so cross-cycle
//!   bridges are re-pointed via `bulk_update(["cycle_id"])` (which
//!   touches only `cycle_id`, not `updated_at`/audit), and
//!   cross-project moves keep the bridge's old `project_id`
//!   (`views/cycle.py:946-987`).
//!
//! Request bodies parse through [`super::json`] (PIDASHCONV-626; serde
//! since PIDASHCONV-1555), the shared JSON layer behind DRF's envelope:
//!
//! * `NaN`/`Infinity`/`-Infinity` in value position are 400s (serde's
//!   text, not the strict-constant text); lone `\uD800-\uDFFF`
//!   surrogates are 400s too (tier 3; accepted before PIDASHCONV-1555).
//! * Nesting past serde's recursion limit (~128) is a 400 (tier 3; was
//!   the measured 9939-deep cap with Django's JSON 500 past it).
//!
//! Fixture: `FX-CYCMOD-08`
//! (`rust-api/fixtures/v1_cycles_modules/handlers/cycle.golden.json`).
//!
//! Ported from `01a93e17216faea7bfc156b0f864cbbe420d1c52`.

use std::collections::BTreeMap;

use axum::extract::{Path, Query as AxumQuery, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use chrono::{Datelike, LocalResult, TimeZone};
use chrono_tz::Tz;
use sea_orm::sea_query::{
    Alias, Asterisk, Condition, Expr, Func, OnConflict, Order, Query, SelectStatement, SimpleExpr,
};
use sea_orm::{
    ColumnTrait, ConnectionTrait, DbBackend, DbErr, EntityTrait, FromQueryResult, JoinType,
    QueryFilter, QueryOrder, QuerySelect, QueryTrait, RelationTrait, Set,
};
use serde_json::Value;
use sqlx::PgPool;

use super::module::{
    check_max_length, fetch_state_detail, fetch_state_details, render_state_detail, CoerceFail,
    StateDetail,
};
use pidash_auth::permissions::project;
use pidash_compat::response::{json_created, json_ok, no_content};
use pidash_db::entity::{
    api_tokens, cycle_issues, cycles, dev_machine, estimate_points, file_assets, issue_assignees,
    issue_labels, issues, labels, machine_token, project_members, projects, states, user_favorites,
    users, workspace_members, workspaces,
};
use pidash_db::v1_cycles_modules::cycle_queries::{self as queries, TenantScope};

#[cfg(test)]
use super::json::JNum;
use super::json::{
    to_serde_publish, to_serde_publish_map, JObject, JStr, JVal, JsonFail, PLAIN_CRASH_BODY,
    PLAIN_CRASH_CONTENT_TYPE,
};
use crate::state::AppState;
use pidash_compat::datetime::{render_date_opt, render_datetime_opt, render_uuid, render_uuid_opt};
pub use pidash_compat::response::SERVER_ERROR_BODY;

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
/// the cycle-issues POST path.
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
    /// 403 with an inline `{"error": ...}` body (the cycle DELETE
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
    /// `text/plain`, no JSON envelope).
    RendererCrash,
}

impl Denial {
    fn content_type(&self) -> &'static str {
        match self {
            Denial::RendererCrash => PLAIN_CRASH_CONTENT_TYPE,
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
                PLAIN_CRASH_BODY.to_owned(),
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

/// `.../cycles/` owns GET+POST (`api/urls/cycle.py:17-21`).
pub fn owned_list(
    router: axum::routing::MethodRouter<AppState>,
) -> axum::routing::MethodRouter<AppState> {
    owned(router, &["GET", "POST"])
}

/// `.../cycles/<pk>/` owns GET+PATCH+DELETE (`api/urls/cycle.py:22-26`).
pub fn owned_detail(
    router: axum::routing::MethodRouter<AppState>,
) -> axum::routing::MethodRouter<AppState> {
    owned(router, &["GET", "PATCH", "DELETE"])
}

/// `.../cycles/<cycle_id>/cycle-issues/` owns GET+POST
/// (`api/urls/cycle.py:27-31`).
pub fn owned_issue_list(
    router: axum::routing::MethodRouter<AppState>,
) -> axum::routing::MethodRouter<AppState> {
    owned(router, &["GET", "POST"])
}

/// `.../cycle-issues/<issue_id>/` owns GET+DELETE
/// (`api/urls/cycle.py:32-36`).
pub fn owned_issue_detail(
    router: axum::routing::MethodRouter<AppState>,
) -> axum::routing::MethodRouter<AppState> {
    owned(router, &["GET", "DELETE"])
}

/// `.../cycles/<cycle_id>/transfer-issues/` owns POST
/// (`api/urls/cycle.py:37-41`).
pub fn owned_transfer(
    router: axum::routing::MethodRouter<AppState>,
) -> axum::routing::MethodRouter<AppState> {
    owned(router, &["POST"])
}

/// `.../cycles/<cycle_id>/archive/` owns POST (`api/urls/cycle.py:42-46`).
pub fn owned_archive(
    router: axum::routing::MethodRouter<AppState>,
) -> axum::routing::MethodRouter<AppState> {
    owned(router, &["POST"])
}

/// `.../archived-cycles/` owns GET (`api/urls/cycle.py:47-51`).
pub fn owned_archived_list(
    router: axum::routing::MethodRouter<AppState>,
) -> axum::routing::MethodRouter<AppState> {
    owned(router, &["GET"])
}

/// `.../archived-cycles/<cycle_id>/unarchive/` owns DELETE
/// (`api/urls/cycle.py:52-56`).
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

/// Gate-table path keys (`super::gates::GATES`): the route shapes the
/// permission layer matches on.
pub const PATH_CYCLES: &str = "workspaces/<slug>/projects/<id>/cycles/";
pub const PATH_CYCLE_DETAIL: &str = "workspaces/<slug>/projects/<id>/cycles/<uuid>/";
pub const PATH_CYCLE_ISSUES: &str = "workspaces/<slug>/projects/<id>/cycles/<uuid>/cycle-issues/";
pub const PATH_CYCLE_ISSUE_DETAIL: &str =
    "workspaces/<slug>/projects/<id>/cycles/<uuid>/cycle-issues/<uuid>/";
pub const PATH_CYCLE_TRANSFER: &str =
    "workspaces/<slug>/projects/<id>/cycles/<uuid>/transfer-issues/";
pub const PATH_CYCLE_ARCHIVE: &str = "workspaces/<slug>/projects/<id>/cycles/<uuid>/archive/";
pub const PATH_ARCHIVED_LIST: &str = "workspaces/<slug>/projects/<id>/archived-cycles/";
pub const PATH_CYCLE_UNARCHIVE: &str =
    "workspaces/<slug>/projects/<id>/archived-cycles/<uuid>/unarchive/";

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
/// for the `project` URL name, so cycle `pk` params never rewrite.
pub async fn rewrite_project_id(
    pool: &PgPool,
    workspace_slug: &str,
    raw: &str,
) -> Result<uuid::Uuid, Denial> {
    // Callers run this BEFORE the workspace-None 403: `_rewrite_project_kwarg`
    // runs before permission checks (`api/views/base.py:104-111`), so an
    // identifier lookup under an unknown slug 404s (`Project not found`)
    // instead of 403ing. UUID inputs skip the lookup either way.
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

fn row_f64_opt(row: &Row, column: &str, site: &str) -> Result<Option<f64>, Denial> {
    row.try_get::<Option<f64>>("", column)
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

fn row_i32(row: &Row, column: &str, site: &str) -> Result<i32, Denial> {
    row.try_get::<i32>("", column)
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
// Cycle read shape
// ---------------------------------------------------------------------------

/// `CycleSerializer` wire order (types layer
/// `CYCLE_READ_FIELDS`, probed against live DRF): `id`, the 9 declared
/// metrics, concrete fields in model order, forward relations in model
/// order. The issue-count metrics are present only when the instance
/// carries the list annotations; the estimate metrics only on the
/// archived list, which is the sole annotator.
pub const CYCLE_READ_ORDER: [&str; 31] = [
    "id",
    "total_issues",
    "cancelled_issues",
    "completed_issues",
    "started_issues",
    "unstarted_issues",
    "backlog_issues",
    "total_estimates",
    "completed_estimates",
    "started_estimates",
    "created_at",
    "updated_at",
    "deleted_at",
    "name",
    "description",
    "start_date",
    "end_date",
    "view_props",
    "sort_order",
    "external_source",
    "external_id",
    "progress_snapshot",
    "archived_at",
    "logo_props",
    "timezone",
    "version",
    "created_by",
    "updated_by",
    "project",
    "workspace",
    "owned_by",
];

/// The annotation values of a list/detail/archived row, in wire order.
/// `estimates` is `Some` only on the archived list; the sums are integer
/// sums (`SUM("estimate_points"."key")`) rendered through DRF
/// `FloatField`, so `5` renders `5.0`.
#[derive(Debug, Clone, Copy)]
pub struct CycleAnnotations {
    pub total: i64,
    pub cancelled: i64,
    pub completed: i64,
    pub started: i64,
    pub unstarted: i64,
    pub backlog: i64,
    pub estimates: Option<CycleEstimateAnnotations>,
}

/// The three archived-list estimate sums (`None` = SQL NULL → JSON null).
#[derive(Debug, Clone, Copy)]
pub struct CycleEstimateAnnotations {
    pub total: Option<i64>,
    pub completed: Option<i64>,
    pub started: Option<i64>,
}

/// Decoded cycle row: the 22 `cycle::Cycle::COLUMNS` plus optional list
/// annotations (`None` for bare re-reads, whose missing attributes DRF
/// skips per field).
#[derive(Debug, Clone)]
pub struct CycleDetail {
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
    pub start_date: Option<chrono::DateTime<chrono::Utc>>,
    pub end_date: Option<chrono::DateTime<chrono::Utc>>,
    pub owned_by_id: uuid::Uuid,
    pub view_props: Value,
    pub sort_order: f64,
    pub external_source: Option<String>,
    pub external_id: Option<String>,
    pub progress_snapshot: Value,
    pub archived_at: Option<chrono::DateTime<chrono::Utc>>,
    pub logo_props: Value,
    pub timezone: String,
    pub version: i32,
    pub annotations: Option<CycleAnnotations>,
}

impl CycleDetail {
    pub fn decode(row: &Row, site: &str) -> Result<Self, Denial> {
        Ok(CycleDetail {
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
            start_date: row_datetime_opt(row, "start_date", site)?,
            end_date: row_datetime_opt(row, "end_date", site)?,
            owned_by_id: row_uuid(row, "owned_by_id", site)?,
            view_props: row_json(row, "view_props", site)?,
            sort_order: row
                .try_get::<f64>("", "sort_order")
                .map_err(|error| db_error(error, site))?,
            external_source: row_string_opt(row, "external_source", site)?,
            external_id: row_string_opt(row, "external_id", site)?,
            progress_snapshot: row_json(row, "progress_snapshot", site)?,
            archived_at: row_datetime_opt(row, "archived_at", site)?,
            logo_props: row_json(row, "logo_props", site)?,
            timezone: row_string(row, "timezone", site)?,
            version: row_i32(row, "version", site)?,
            annotations: None,
        })
    }

    pub fn with_list_annotations(mut self, row: &Row, site: &str) -> Result<Self, Denial> {
        self.annotations = Some(CycleAnnotations {
            total: row_i64(row, "total_issues", site)?,
            cancelled: row_i64(row, "cancelled_issues", site)?,
            completed: row_i64(row, "completed_issues", site)?,
            started: row_i64(row, "started_issues", site)?,
            unstarted: row_i64(row, "unstarted_issues", site)?,
            backlog: row_i64(row, "backlog_issues", site)?,
            estimates: None,
        });
        Ok(self)
    }

    pub fn with_archived_annotations(self, row: &Row, site: &str) -> Result<Self, Denial> {
        let mut detail = self.with_list_annotations(row, site)?;
        let estimates = CycleEstimateAnnotations {
            total: row
                .try_get::<Option<i64>>("", "total_estimates")
                .map_err(|error| db_error(error, site))?,
            completed: row
                .try_get::<Option<i64>>("", "completed_estimates")
                .map_err(|error| db_error(error, site))?,
            started: row
                .try_get::<Option<i64>>("", "started_estimates")
                .map_err(|error| db_error(error, site))?,
        };
        if let Some(annotations) = detail.annotations.as_mut() {
            annotations.estimates = Some(estimates);
        }
        Ok(detail)
    }
}

/// Render one cycle in `CycleSerializer` wire order
/// (`serializers/cycle.py:124-155`, [`CYCLE_READ_ORDER`]).
/// `?fields=` filters first (order preserved), then `?expand=` applies to
/// the surviving keys (`serializers/base.py:59-118`).
pub async fn render_cycle(
    pool: &PgPool,
    detail: &CycleDetail,
    timezone: &Tz,
    fields: Option<&[String]>,
    expand: Option<&[String]>,
) -> Result<Value, Denial> {
    let mut map = serde_json::Map::with_capacity(32);
    if let Some(ann) = detail.annotations {
        map.insert("id".to_owned(), render_uuid(&detail.id));
        map.insert("total_issues".to_owned(), Value::from(ann.total));
        map.insert("cancelled_issues".to_owned(), Value::from(ann.cancelled));
        map.insert("completed_issues".to_owned(), Value::from(ann.completed));
        map.insert("started_issues".to_owned(), Value::from(ann.started));
        map.insert("unstarted_issues".to_owned(), Value::from(ann.unstarted));
        map.insert("backlog_issues".to_owned(), Value::from(ann.backlog));
        if let Some(est) = ann.estimates {
            map.insert(
                "total_estimates".to_owned(),
                est.total.map_or(Value::Null, |v| render_f64(v as f64)),
            );
            map.insert(
                "completed_estimates".to_owned(),
                est.completed.map_or(Value::Null, |v| render_f64(v as f64)),
            );
            map.insert(
                "started_estimates".to_owned(),
                est.started.map_or(Value::Null, |v| render_f64(v as f64)),
            );
        }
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
        "start_date".to_owned(),
        render_datetime_opt(&detail.start_date, timezone),
    );
    map.insert(
        "end_date".to_owned(),
        render_datetime_opt(&detail.end_date, timezone),
    );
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
        "progress_snapshot".to_owned(),
        detail.progress_snapshot.clone(),
    );
    map.insert(
        "archived_at".to_owned(),
        render_datetime_opt(&detail.archived_at, timezone),
    );
    map.insert("logo_props".to_owned(), detail.logo_props.clone());
    map.insert(
        "timezone".to_owned(),
        Value::String(detail.timezone.clone()),
    );
    map.insert("version".to_owned(), Value::from(detail.version));
    map.insert("created_by".to_owned(), render_uuid_opt(&detail.created_by));
    map.insert("updated_by".to_owned(), render_uuid_opt(&detail.updated_by));
    map.insert("project".to_owned(), render_uuid(&detail.project_id));
    map.insert("workspace".to_owned(), render_uuid(&detail.workspace_id));
    map.insert("owned_by".to_owned(), render_uuid(&detail.owned_by_id));
    // `BaseSerializer._filter_fields` (`serializers/base.py:59-88`):
    // keep only the requested keys (order preserved).
    if let Some(fields) = fields {
        map.retain(|key, _| fields.iter().any(|f| f == key));
    }
    // `BaseSerializer.to_representation` (`serializers/base.py:90-118`):
    // expand runs on the filtered keys.
    if let Some(expand) = expand {
        apply_cycle_expand(pool, detail, &mut map, expand).await?;
    }
    Ok(Value::Object(map))
}

/// `?expand=` for cycle rows: the `BaseSerializer.expansion` map hits
/// (`project`, `workspace`, `created_by`, `updated_by`, `owned_by`;
/// every other key falls through to
/// `getattr(instance, f"{expand}_id", None)`). No cycle key outside the
/// map has an `{expand}_id` attribute, so every fallthrough nulls the
/// key (the `expand=total_issues` precedent, verified live on modules).
/// A map hit on a null FK renders `{}` (single-object `None`).
pub async fn apply_cycle_expand(
    pool: &PgPool,
    detail: &CycleDetail,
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
            "owned_by" => {
                map.insert(
                    "owned_by".to_owned(),
                    expand_user(pool, &detail.owned_by_id).await?,
                );
            }
            _ => {
                map.insert(name.clone(), Value::Null);
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// CycleIssue (bridge) read shape
// ---------------------------------------------------------------------------

/// `CycleIssueSerializer` wire order (types layer
/// `CYCLE_ISSUE_READ_FIELDS`, probed): declared `id` +
/// `sub_issues_count`, concrete fields, forward relations in model order
/// (`created_by`, `updated_by`, `project`, `workspace`, `issue`, `cycle`).
/// `sub_issues_count` is annotation-fed: the list queryset and the POST
/// response carry it, but the detail GET (a bare `.get()` with no
/// annotation, `views/cycle.py:1069-1074`) omits the key.
#[derive(Debug, Clone)]
pub struct BridgeDetail {
    pub id: uuid::Uuid,
    pub sub_issues_count: Option<i64>,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub updated_at: chrono::DateTime<chrono::Utc>,
    pub deleted_at: Option<chrono::DateTime<chrono::Utc>>,
    pub created_by: Option<uuid::Uuid>,
    pub updated_by: Option<uuid::Uuid>,
    pub project_id: uuid::Uuid,
    pub workspace_id: uuid::Uuid,
    pub cycle_id: uuid::Uuid,
    pub issue_id: uuid::Uuid,
}

impl BridgeDetail {
    pub fn decode(row: &Row, site: &str) -> Result<Self, Denial> {
        Ok(BridgeDetail {
            id: row_uuid(row, "id", site)?,
            sub_issues_count: None,
            created_at: row_datetime(row, "created_at", site)?,
            updated_at: row_datetime(row, "updated_at", site)?,
            deleted_at: row_datetime_opt(row, "deleted_at", site)?,
            created_by: row_uuid_opt(row, "created_by_id", site)?,
            updated_by: row_uuid_opt(row, "updated_by_id", site)?,
            project_id: row_uuid(row, "project_id", site)?,
            workspace_id: row_uuid(row, "workspace_id", site)?,
            cycle_id: row_uuid(row, "cycle_id", site)?,
            issue_id: row_uuid(row, "issue_id", site)?,
        })
    }

    pub fn with_sub_issues_count(mut self, row: &Row, site: &str) -> Result<Self, Denial> {
        self.sub_issues_count = Some(row_i64(row, "sub_issues_count", site)?);
        Ok(self)
    }
}

/// Render one bridge row in `CycleIssueSerializer` wire order
/// (`serializers/cycle.py:158-171`). The POST response passes no
/// `fields`/`expand`; the detail GET passes both
/// (`views/cycle.py:1075`).
pub async fn render_bridge(
    pool: &PgPool,
    state: &AppState,
    detail: &BridgeDetail,
    timezone: &Tz,
    fields: Option<&[String]>,
    expand: Option<&[String]>,
) -> Result<Value, Denial> {
    let mut map = serde_json::Map::with_capacity(11);
    map.insert("id".to_owned(), render_uuid(&detail.id));
    if let Some(count) = detail.sub_issues_count {
        map.insert("sub_issues_count".to_owned(), Value::from(count));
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
    map.insert("created_by".to_owned(), render_uuid_opt(&detail.created_by));
    map.insert("updated_by".to_owned(), render_uuid_opt(&detail.updated_by));
    map.insert("project".to_owned(), render_uuid(&detail.project_id));
    map.insert("workspace".to_owned(), render_uuid(&detail.workspace_id));
    map.insert("issue".to_owned(), render_uuid(&detail.issue_id));
    map.insert("cycle".to_owned(), render_uuid(&detail.cycle_id));
    // `BaseSerializer._filter_fields` (`serializers/base.py:59-88`).
    if let Some(fields) = fields {
        map.retain(|key, _| fields.iter().any(|f| f == key));
    }
    // `BaseSerializer.to_representation` (`serializers/base.py:90-118`).
    if let Some(expand) = expand {
        apply_bridge_expand(pool, state, detail, timezone, &mut map, expand).await?;
    }
    Ok(Value::Object(map))
}

/// `?expand=` for bridge rows: the `BaseSerializer.expansion` map hits
/// (`project`, `workspace`, `created_by`, `updated_by`, and `issue` →
/// the full `IssueSerializer`, not the lite one); `cycle` falls through
/// to `getattr(instance, "cycle_id")` (the unchanged id); every other
/// key nulls (`getattr(instance, f"{expand}_id", None)`).
pub async fn apply_bridge_expand(
    pool: &PgPool,
    state: &AppState,
    detail: &BridgeDetail,
    timezone: &Tz,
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
            "issue" => {
                map.insert(
                    "issue".to_owned(),
                    expand_issue_full(pool, state, &detail.issue_id, timezone).await?,
                );
            }
            "cycle" => {
                map.insert("cycle".to_owned(), render_uuid(&detail.cycle_id));
            }
            _ => {
                map.insert(name.clone(), Value::Null);
            }
        }
    }
    Ok(())
}

/// Bridge `expand=issue`: the full `IssueSerializer` rendering of the
/// linked issue (`serializers/base.py:105-109`), with no nested
/// `fields`/`expand` (the expansion call passes none).
pub async fn expand_issue_full(
    pool: &PgPool,
    state: &AppState,
    issue_id: &uuid::Uuid,
    timezone: &Tz,
) -> Result<Value, Denial> {
    // No `deleted_at` filter: `getattr(instance, "issue")` resolves through
    // `_base_manager` (unfiltered), so a soft-deleted issue still renders
    // 200 here (verified live against Django).
    let row = fetch_entity_row(
        pool,
        issues::Entity::find_by_id(*issue_id),
        "bridge-expand-issue",
    )
    .await?;
    let Some(row) = row else {
        return Err(Denial::NotFound);
    };
    let detail = IssueDetail::decode(&row, "bridge-expand-issue")?;
    let assignees = fetch_assignees(pool, issue_id).await?;
    let labels = fetch_issue_labels(pool, issue_id).await?;
    // The `url` identifier resolves through the unfiltered descriptor
    // (`_base_manager`, PK-only): a soft-deleted project still renders its
    // url (Django 200 — F-N6). Only a hard-missing row 404s (unreachable
    // via the FK; preserves the previous 404).
    let identifier =
        project_identifier(pool, &detail.project_id, "bridge-expand-identifier").await?;
    let Some(identifier) = identifier else {
        return Err(Denial::NotFound);
    };
    let slug = workspace_slug(pool, &detail.workspace_id).await?;
    let url = issue_url(state, &slug, &identifier, detail.sequence_id);
    let state_detail = fetch_state_detail(pool, detail.state_id)
        .await
        .map_err(|error| db_error(error, "state-detail"))?;
    let mut rendered = render_issue(
        pool,
        &detail,
        &assignees,
        &labels,
        state_detail.as_ref(),
        url,
        timezone,
        None,
        None,
    )
    .await?;
    // Single-item `IssueSerializer` appends the blocker keys
    // (`serializers/issue.py:474-481`; skipped only under `many=True`,
    // which the list path uses — this expansion is always single, with no
    // requested-fields gating and no relations viewer). The shared
    // `orchestration::blockers` read: both capped open-first lists plus
    // the full-set open check (3 statements, as before).
    if let Value::Object(ref mut map) = rendered {
        let summary = pidash_services::orchestration::blockers::fetch_relations_summary(
            &orm(pool),
            *issue_id,
        )
        .await
        .map_err(|error| db_error(error, "relations-summary"))?;
        map.insert(
            "relations_summary".to_owned(),
            serde_json::to_value(summary.relations_summary)
                .map_err(|error| db_error(error, "relations-summary"))?,
        );
        map.insert(
            "has_open_blockers".to_owned(),
            Value::Bool(summary.has_open_blockers),
        );
    }
    Ok(rendered)
}

/// `relations_summary` value for one issue (the `IssueSerializer`
/// single-item shape: both capped open-first lists).
///
/// Kept as the public seam for callers that render the full issue
/// shape (`v1_assets::intake`); delegates to the shared
/// `orchestration::blockers` read, which runs the same 3 statements.
pub async fn fetch_relations_summary(
    pool: &PgPool,
    issue_id: &uuid::Uuid,
) -> Result<Value, Denial> {
    let summary =
        pidash_services::orchestration::blockers::fetch_relations_summary(&orm(pool), *issue_id)
            .await
            .map_err(|error| db_error(error, "relations-summary"))?;
    serde_json::to_value(summary.relations_summary)
        .map_err(|error| db_error(error, "relations-summary"))
}

/// `has_open_blockers` over the FULL blocker set (never the capped
/// list): a live `blocked_by` target whose state group is neither
/// `completed` nor `cancelled` — a stateless target counts as open.
/// Same shared read as [`fetch_relations_summary`].
pub async fn has_open_blockers(pool: &PgPool, issue_id: &uuid::Uuid) -> Result<bool, Denial> {
    let summary =
        pidash_services::orchestration::blockers::fetch_relations_summary(&orm(pool), *issue_id)
            .await
            .map_err(|error| db_error(error, "has-open-blockers"))?;
    Ok(summary.has_open_blockers)
}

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

/// The workspace slug for `IssueSerializer.get_url`
/// (`serializers/issue.py:126-137`): `instance.workspace.slug`.
pub async fn workspace_slug(pool: &PgPool, workspace_id: &uuid::Uuid) -> Result<String, Denial> {
    // Deliberately unfiltered: `instance.workspace` resolves through
    // `_base_manager`, so a soft-deleted workspace still renders its slug.
    workspace_slug_opt(pool, workspace_id, "workspace-slug")
        .await?
        .ok_or(Denial::NotFound)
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

// ---------------------------------------------------------------------------
// Issue read shape (cycle-issues GET)
// ---------------------------------------------------------------------------

/// Decoded issue row for the cycle-issues GET: `IssueSerializer`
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
            sequence_id: row_i32(row, "sequence_id", site)?,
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
    // Unlike the module shape, the issue appends are conditional on the keys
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

/// Parse the request body into `request.data` through the shared
/// JSON layer ([`super::json`]): an empty body is `{}` (DRF's
/// empty-stream default); malformed JSON is the DRF `ParseError` with
/// serde's error text (tier 3 since PIDASHCONV-1555); past serde's depth
/// limit is a 400, never Django's JSON 500.
pub fn parse_body_value(raw: &[u8]) -> Result<JVal, Denial> {
    parse_body_value_spans(raw, &[])
}

/// [`parse_body_value`] over charset-decoded text carrying lone-surrogate
/// spans (exotic charsets, PIDASHCONV-693): any non-empty span list is a
/// 400 (tier 3 since PIDASHCONV-1555; spans were threaded into the
/// parsed strings before). Spans are always empty since PIDASHCONV-1552.
pub fn parse_body_value_spans(raw: &[u8], surr: &[(usize, u16)]) -> Result<JVal, Denial> {
    super::json::parse_request_data_spans(raw, surr).map_err(|fail| match fail {
        JsonFail::Message(detail) => {
            Denial::BadDetail(format!("{}{detail}", super::json::JSON_PARSE_PREFIX))
        }
        JsonFail::Recursion => Denial::ServerError,
    })
}

/// [`parse_body_value_spans`] over already-negotiated JSON text: no
/// empty shortcut. CL>0 with empty decoded text (a bytes transform or
/// tail-drop that yields `""`, e.g. base64 `!!!` or BOM + `\xe4`) is
/// the EOF `ParseError`, never `{}` — the module path (`parse_json_map`)
/// already works this way; verified live against Django.
pub fn parse_body_value_text_spans(raw: &[u8], surr: &[(usize, u16)]) -> Result<JVal, Denial> {
    super::json::parse_request_bytes_spans(raw, surr).map_err(|fail| match fail {
        JsonFail::Message(detail) => {
            Denial::BadDetail(format!("{}{detail}", super::json::JSON_PARSE_PREFIX))
        }
        JsonFail::Recursion => Denial::ServerError,
    })
}

/// Raw `request.data` object for the serializer-free views (create/add/
/// transfer): empty is `{}`, unparseable is the DRF `ParseError`, and a
/// non-object body 500s on `.get` (`AttributeError` — verified live for
/// `[]`/`null`/`"x"`/`5`/`true` on all three paths).
pub fn parse_object_or_500(raw: &[u8]) -> Result<JObject, Denial> {
    parse_object_or_500_spans(raw, &[])
}

/// [`parse_object_or_500`] over charset-decoded text carrying
/// lone-surrogate spans (exotic charsets, PIDASHCONV-693).
pub fn parse_object_or_500_spans(raw: &[u8], surr: &[(usize, u16)]) -> Result<JObject, Denial> {
    parse_body_value_spans(raw, surr)?
        .into_object()
        .ok_or(Denial::ServerError)
}

/// Parse the request body (`is_valid()` input stage): [`parse_body_value`]
/// plus the serializer `non_field_errors` for non-object JSON values —
/// with DRF's per-type names (`int`/`float`/`bool`/`str`/`list`) and
/// `null` answering `No data provided` (all verified live).
pub fn parse_body(raw: &[u8]) -> Result<JObject, Denial> {
    coerce_body_object(parse_body_value(raw)?)
}

/// The serializer input stage over an already-parsed value: objects pass
/// through, every other JSON type is its DRF `non_field_errors` shape.
/// (Split from [`parse_body`] so PATCH can run the completed gate on the
/// raw value first — `views/cycle.py:512-520`.)
pub fn coerce_body_object(value: JVal) -> Result<JObject, Denial> {
    if value.is_object() {
        return value.into_object().ok_or(Denial::ServerError);
    }
    match &value {
        JVal::Null => Err(Denial::FieldErrors(
            r#"{"non_field_errors":["No data provided"]}"#.to_owned(),
        )),
        other => {
            let kind = match other {
                JVal::Array(_) => "list",
                JVal::Str(_) => "str",
                // Int-vs-float is grammatical (the parser splits them):
                // plain integer literals (even past u64) are Python `int`.
                JVal::Num(number) => {
                    if number.is_float() {
                        "float"
                    } else {
                        "int"
                    }
                }
                JVal::Bool(_) => "bool",
                JVal::Null | JVal::Object(_) => unreachable!("handled above"),
            };
            Err(Denial::FieldErrors(format!(
                r#"{{"non_field_errors":["Invalid data. Expected a dictionary, but got {kind}."]}}"#
            )))
        }
    }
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

/// A form/multipart text map as a [`JObject`]: form producers only emit
/// strings and arrays of strings; exotic charsets add lone-surrogate
/// spans (aligned per key: scalars one entry, arrays one per item),
/// which become dirty units for the coerce layer's surrogate check.
fn jobject_from_form_map(
    map: &serde_json::Map<String, Value>,
    surr: &BTreeMap<String, Vec<Vec<(usize, u16)>>>,
) -> JObject {
    let mut object = JObject::new();
    for (key, value) in map.iter() {
        let spans = surr.get(key);
        let jval = match value {
            Value::String(text) => {
                let spans = spans
                    .and_then(|v| v.first())
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);
                JVal::Str(JStr::from_dirty(text, spans))
            }
            // Null placeholders (indexed-file members) never occur for
            // cycle (no list fields) but map totally anyway.
            Value::Null => JVal::Null,
            Value::Array(items) => JVal::Array(
                items
                    .iter()
                    .enumerate()
                    .map(|(i, item)| match item {
                        Value::String(text) => {
                            let spans = spans
                                .and_then(|v| v.get(i))
                                .map(Vec::as_slice)
                                .unwrap_or(&[]);
                            JVal::Str(JStr::from_dirty(text, spans))
                        }
                        Value::Null => JVal::Null,
                        _ => unreachable!("form lists hold strings and null placeholders"),
                    })
                    .collect(),
            ),
            _ => unreachable!("form maps hold strings, nulls and string arrays"),
        };
        object.insert(JStr::from_clean(key.clone()), jval);
    }
    object
}

/// Content-negotiated `parse_body_value` (PIDASHCONV-627): empty is JSON
/// `{}`, form/multipart arrives as its text map, JSON keeps the existing
/// CPython-envelope path over the decoded text. The files map carries
/// uploads per key (empty for JSON); `in` checks must consult both maps.
fn parse_body_value_ct(
    headers: &HeaderMap,
    body: &[u8],
) -> Result<(JVal, super::body::FilesMap, bool), Denial> {
    match super::body::negotiate_body(headers, body, &super::body::CYCLE_BODY_SPEC)
        .map_err(map_body_error)?
    {
        super::body::NegotiatedBody::Empty => {
            Ok((JVal::Object(JObject::new()), BTreeMap::new(), false))
        }
        super::body::NegotiatedBody::JsonText { text, surr } => {
            parse_body_value_text_spans(text.as_bytes(), &surr)
                .map(|value| (value, BTreeMap::new(), false))
        }
        super::body::NegotiatedBody::Form { map, files, surr } => Ok((
            JVal::Object(jobject_from_form_map(&map, &surr)),
            files,
            true,
        )),
    }
}

/// Content-negotiated `parse_object_or_500` (PIDASHCONV-627). The trailing
/// flag reports HTML (form/multipart) input for the `get_value` blank
/// rules in coercion.
fn parse_object_or_500_ct(
    headers: &HeaderMap,
    body: &[u8],
) -> Result<(JObject, super::body::FilesMap, bool), Denial> {
    match super::body::negotiate_body(headers, body, &super::body::CYCLE_BODY_SPEC)
        .map_err(map_body_error)?
    {
        super::body::NegotiatedBody::Empty => Ok((JObject::new(), BTreeMap::new(), false)),
        super::body::NegotiatedBody::JsonText { text, surr } => {
            parse_body_value_text_spans(text.as_bytes(), &surr)?
                .into_object()
                .ok_or(Denial::ServerError)
                .map(|object| (object, BTreeMap::new(), false))
        }
        super::body::NegotiatedBody::Form { map, files, surr } => {
            Ok((jobject_from_form_map(&map, &surr), files, true))
        }
    }
}

/// Python `str(value)` for error echoes, over parsed values: the shared
/// layer's [`super::json::py_str`] (strings verbatim, true `repr()`
/// quoting nested; values never nest past serde's recursion limit, so
/// the render cannot fail). The [`Denial::RendererCrash`] arm is dead
/// (tier 3 since PIDASHCONV-1555: lone surrogates are a 400 at parse,
/// so no dirty echo reaches the renderer).
pub fn py_repr(value: &JVal) -> Result<JStr, Denial> {
    super::json::py_str(value).map_err(|_| Denial::ServerError)
}

/// DRF `CharField` over one JSON value (verified live): `null` fails unless
/// `allow_null`; bools and containers fail `Not a valid string.`; numbers
/// stringify (`str(data)`); strings strip (`trim_whitespace`, the default —
/// whitespace counts as blank for `allow_blank=False`) and the stripped value
/// is stored. The validators then run in append order — max-length, null
/// characters, surrogates — COLLECTING every failure into one `["e1","e2"]`
/// body (verified live). Returns the validated string, or `None` when
/// explicitly null.
pub fn coerce_char(
    value: Option<&JVal>,
    allow_blank: bool,
    allow_null: bool,
    max_length: Option<usize>,
) -> Result<Option<String>, CoerceFail> {
    let fail = |body: &str| CoerceFail {
        body: body.to_owned(),
    };
    let Some(value) = value else {
        return Err(fail(r#"["This field is required."]"#));
    };
    match value {
        JVal::Null => {
            if allow_null {
                Ok(None)
            } else {
                Err(fail(r#"["This field may not be null."]"#))
            }
        }
        JVal::Bool(_) | JVal::Array(_) | JVal::Object(_) => Err(fail(r#"["Not a valid string."]"#)),
        JVal::Num(number) => {
            let text = number.py_string();
            check_max_length(&text, max_length)?;
            Ok(Some(text))
        }
        JVal::Str(raw) => {
            if raw.trim().is_empty() {
                if !allow_blank {
                    return Err(fail(r#"["This field may not be blank."]"#));
                }
                return Ok(Some(String::new()));
            }
            let trimmed = raw.trim();
            char_validators(&trimmed, max_length)?;
            Ok(Some(
                trimmed
                    .to_clean_string()
                    .expect("surrogate validator rejects dirty strings"),
            ))
        }
    }
}

/// DRF `CharField` validators in append order (`fields.py` `CharField` plus
/// DRF's `CharField.__init__`): max-length, null characters, surrogates —
/// collecting EVERY failure (verified live: a long surrogate-bearing name
/// answers both messages, compact `["e1","e2"]` separators).
fn char_validators(trimmed: &JStr, max_length: Option<usize>) -> Result<(), CoerceFail> {
    let mut errors: Vec<String> = Vec::new();
    if let Some(max) = max_length {
        // DRF counts `len(str)` — surrogates are one char each.
        if trimmed.len_chars() > max {
            errors.push(format!(
                "Ensure this field has no more than {max} characters."
            ));
        }
    }
    if trimmed.contains_nul() {
        errors.push("Null characters are not allowed.".to_owned());
    }
    if let Some(unit) = trimmed.first_surrogate() {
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

/// DRF `ChoiceField` over one JSON value (verified live): `null` fails
/// unless `allow_null`; anything whose `str()` is not a valid choice fails
/// `"{input}" is not a valid choice.` with the Python rendering (not JSON:
/// `"['a']"`, `"True"`, `"1.5"`). A top-level surrogate echo crashes the
/// renderer ([`Denial::RendererCrash`]); past the `str()` depth cap is
/// Django's JSON 500 — both abort the request instead of collecting,
/// hence the nested result.
pub fn coerce_choice(
    value: Option<&JVal>,
    choices: &[&str],
) -> Result<Result<Option<String>, CoerceFail>, Denial> {
    let fail = |body: String| CoerceFail { body };
    let Some(value) = value else {
        return Ok(Err(fail(r#"["This field is required."]"#.to_owned())));
    };
    if matches!(value, JVal::Null) {
        return Ok(Err(fail(r#"["This field may not be null."]"#.to_owned())));
    }
    let rendered = py_repr(value)?;
    let Some(clean) = rendered.to_clean_string() else {
        // Raw surrogates survive only in top-level string echoes (nested
        // ones repr-escape): the renderer crashes encoding them.
        return Err(Denial::RendererCrash);
    };
    if choices.contains(&clean.as_str()) {
        Ok(Ok(Some(clean)))
    } else {
        Ok(Err(fail(format!(
            "[{}]",
            json_string(&format!(r#""{clean}" is not a valid choice."#))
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
/// The nested result aborts the request on a renderer crash (dirty
/// strings) or past the `str()` depth cap, like [`coerce_choice`].
pub fn coerce_pk_shape(
    value: &JVal,
    allow_null: bool,
) -> Result<Result<PkValue, CoerceFail>, Denial> {
    let fail = |body: String| CoerceFail { body };
    match value {
        JVal::Null => {
            if allow_null {
                Ok(Ok(PkValue::Null))
            } else {
                Ok(Err(fail(r#"["This field may not be null."]"#.to_owned())))
            }
        }
        JVal::Bool(_) => Ok(Err(fail(format!(
            "[{}]",
            json_string("Incorrect type. Expected pk value, received bool.")
        )))),
        JVal::Num(number) => {
            // `UUID(int=...)` accepts the u128 range (negatives and huge
            // values fail); the digit echo is exact (Python ints are
            // unbounded). Floats never reach here (`coerce_pk_value`
            // diverts them first).
            debug_assert!(!number.is_float());
            let digits = number.py_string();
            match digits.parse::<u128>().map(uuid::Uuid::from_u128) {
                Ok(id) => Ok(Ok(PkValue::Id(id))),
                Err(_) => Ok(Err(fail(invalid_uuid_message(&digits)))),
            }
        }
        JVal::Str(raw) => {
            let Some(clean) = raw.to_clean_string() else {
                // A dirty `request.data` string echoes raw into the UUID
                // message and crashes the renderer (verified live).
                return Err(Denial::RendererCrash);
            };
            // `RelatedField.run_validation` forces `''` to `None` on every
            // path (verified live: JSON `{"owned_by": ""}` 201s like the
            // form blank) — so the empty arm is shared, not HTML-only.
            if clean.is_empty() {
                if allow_null {
                    return Ok(Ok(PkValue::Null));
                }
                return Ok(Err(fail(r#"["This field may not be null."]"#.to_owned())));
            }
            match clean.parse::<uuid::Uuid>() {
                Ok(id) => Ok(Ok(PkValue::Id(id))),
                Err(_) => Ok(Err(fail(invalid_uuid_message(&clean)))),
            }
        }
        JVal::Array(_) | JVal::Object(_) => {
            let rendered = py_repr(value)?;
            let clean = rendered
                .to_clean_string()
                .expect("container echoes escape surrogates");
            Ok(Err(fail(invalid_uuid_message(&clean))))
        }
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
/// `is_float` before calling it. This helper keeps that decision in one place.
pub fn coerce_pk_value(
    value: &JVal,
    allow_null: bool,
) -> Result<Result<PkValue, CoerceFail>, Denial> {
    if let JVal::Num(number) = value {
        if number.is_float() {
            return Ok(Err(CoerceFail {
                body: invalid_uuid_message(&number.py_string()),
            }));
        }
    }
    coerce_pk_shape(value, allow_null)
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
    let found = hit.is_some();
    if found {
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

/// Validated write fields for create/update, in `Meta.fields` order. `None`
/// means absent (PATCH leaves it); `Some(None)` means explicit null (PATCH
/// clears nullable fields).
#[derive(Debug, Clone, Default)]
pub struct CycleWrite {
    pub name: Option<String>,
    pub description: Option<String>,
    pub start_date: Option<Option<chrono::DateTime<chrono::Utc>>>,
    pub end_date: Option<Option<chrono::DateTime<chrono::Utc>>>,
    pub owned_by: Option<Option<uuid::Uuid>>,
    pub external_source: Option<Option<String>>,
    pub external_id: Option<Option<String>>,
    pub timezone: Option<String>,
}

/// DRF `DateTimeField` failure messages (DRF 3.15 `fields.py:1128-1133` +
/// `humanize_datetime.py:10`, oracle-pinned).
pub const DATETIME_INVALID_MESSAGE: &str = "Datetime has wrong format. Use one of these formats instead: YYYY-MM-DDThh:mm[:ss[.uuuuuu]][+HH:MM|-HH:MM|Z].";
pub const DATETIME_OVERFLOW_MESSAGE: &str = "Datetime value out of range.";
pub fn datetime_make_aware_message(timezone: &str) -> String {
    format!("Invalid datetime for the timezone \"{timezone}\".")
}

/// `TIMEZONE_CHOICES` (`db/models/cycle.py:78`, `pytz.common_timezones`, 433 entries):
/// exact-match membership for the `timezone` ChoiceField. Generated from the
/// oracle env pytz (no human transcription).
pub const PYTZ_COMMON_TIMEZONES: &[&str] = &[
    "Africa/Abidjan",
    "Africa/Accra",
    "Africa/Addis_Ababa",
    "Africa/Algiers",
    "Africa/Asmara",
    "Africa/Bamako",
    "Africa/Bangui",
    "Africa/Banjul",
    "Africa/Bissau",
    "Africa/Blantyre",
    "Africa/Brazzaville",
    "Africa/Bujumbura",
    "Africa/Cairo",
    "Africa/Casablanca",
    "Africa/Ceuta",
    "Africa/Conakry",
    "Africa/Dakar",
    "Africa/Dar_es_Salaam",
    "Africa/Djibouti",
    "Africa/Douala",
    "Africa/El_Aaiun",
    "Africa/Freetown",
    "Africa/Gaborone",
    "Africa/Harare",
    "Africa/Johannesburg",
    "Africa/Juba",
    "Africa/Kampala",
    "Africa/Khartoum",
    "Africa/Kigali",
    "Africa/Kinshasa",
    "Africa/Lagos",
    "Africa/Libreville",
    "Africa/Lome",
    "Africa/Luanda",
    "Africa/Lubumbashi",
    "Africa/Lusaka",
    "Africa/Malabo",
    "Africa/Maputo",
    "Africa/Maseru",
    "Africa/Mbabane",
    "Africa/Mogadishu",
    "Africa/Monrovia",
    "Africa/Nairobi",
    "Africa/Ndjamena",
    "Africa/Niamey",
    "Africa/Nouakchott",
    "Africa/Ouagadougou",
    "Africa/Porto-Novo",
    "Africa/Sao_Tome",
    "Africa/Tripoli",
    "Africa/Tunis",
    "Africa/Windhoek",
    "America/Adak",
    "America/Anchorage",
    "America/Anguilla",
    "America/Antigua",
    "America/Araguaina",
    "America/Argentina/Buenos_Aires",
    "America/Argentina/Catamarca",
    "America/Argentina/Cordoba",
    "America/Argentina/Jujuy",
    "America/Argentina/La_Rioja",
    "America/Argentina/Mendoza",
    "America/Argentina/Rio_Gallegos",
    "America/Argentina/Salta",
    "America/Argentina/San_Juan",
    "America/Argentina/San_Luis",
    "America/Argentina/Tucuman",
    "America/Argentina/Ushuaia",
    "America/Aruba",
    "America/Asuncion",
    "America/Atikokan",
    "America/Bahia",
    "America/Bahia_Banderas",
    "America/Barbados",
    "America/Belem",
    "America/Belize",
    "America/Blanc-Sablon",
    "America/Boa_Vista",
    "America/Bogota",
    "America/Boise",
    "America/Cambridge_Bay",
    "America/Campo_Grande",
    "America/Cancun",
    "America/Caracas",
    "America/Cayenne",
    "America/Cayman",
    "America/Chicago",
    "America/Chihuahua",
    "America/Ciudad_Juarez",
    "America/Costa_Rica",
    "America/Coyhaique",
    "America/Creston",
    "America/Cuiaba",
    "America/Curacao",
    "America/Danmarkshavn",
    "America/Dawson",
    "America/Dawson_Creek",
    "America/Denver",
    "America/Detroit",
    "America/Dominica",
    "America/Edmonton",
    "America/Eirunepe",
    "America/El_Salvador",
    "America/Fort_Nelson",
    "America/Fortaleza",
    "America/Glace_Bay",
    "America/Goose_Bay",
    "America/Grand_Turk",
    "America/Grenada",
    "America/Guadeloupe",
    "America/Guatemala",
    "America/Guayaquil",
    "America/Guyana",
    "America/Halifax",
    "America/Havana",
    "America/Hermosillo",
    "America/Indiana/Indianapolis",
    "America/Indiana/Knox",
    "America/Indiana/Marengo",
    "America/Indiana/Petersburg",
    "America/Indiana/Tell_City",
    "America/Indiana/Vevay",
    "America/Indiana/Vincennes",
    "America/Indiana/Winamac",
    "America/Inuvik",
    "America/Iqaluit",
    "America/Jamaica",
    "America/Juneau",
    "America/Kentucky/Louisville",
    "America/Kentucky/Monticello",
    "America/Kralendijk",
    "America/La_Paz",
    "America/Lima",
    "America/Los_Angeles",
    "America/Lower_Princes",
    "America/Maceio",
    "America/Managua",
    "America/Manaus",
    "America/Marigot",
    "America/Martinique",
    "America/Matamoros",
    "America/Mazatlan",
    "America/Menominee",
    "America/Merida",
    "America/Metlakatla",
    "America/Mexico_City",
    "America/Miquelon",
    "America/Moncton",
    "America/Monterrey",
    "America/Montevideo",
    "America/Montserrat",
    "America/Nassau",
    "America/New_York",
    "America/Nome",
    "America/Noronha",
    "America/North_Dakota/Beulah",
    "America/North_Dakota/Center",
    "America/North_Dakota/New_Salem",
    "America/Nuuk",
    "America/Ojinaga",
    "America/Panama",
    "America/Paramaribo",
    "America/Phoenix",
    "America/Port-au-Prince",
    "America/Port_of_Spain",
    "America/Porto_Velho",
    "America/Puerto_Rico",
    "America/Punta_Arenas",
    "America/Rankin_Inlet",
    "America/Recife",
    "America/Regina",
    "America/Resolute",
    "America/Rio_Branco",
    "America/Santarem",
    "America/Santiago",
    "America/Santo_Domingo",
    "America/Sao_Paulo",
    "America/Scoresbysund",
    "America/Sitka",
    "America/St_Barthelemy",
    "America/St_Johns",
    "America/St_Kitts",
    "America/St_Lucia",
    "America/St_Thomas",
    "America/St_Vincent",
    "America/Swift_Current",
    "America/Tegucigalpa",
    "America/Thule",
    "America/Tijuana",
    "America/Toronto",
    "America/Tortola",
    "America/Vancouver",
    "America/Whitehorse",
    "America/Winnipeg",
    "America/Yakutat",
    "Antarctica/Casey",
    "Antarctica/Davis",
    "Antarctica/DumontDUrville",
    "Antarctica/Macquarie",
    "Antarctica/Mawson",
    "Antarctica/McMurdo",
    "Antarctica/Palmer",
    "Antarctica/Rothera",
    "Antarctica/Syowa",
    "Antarctica/Troll",
    "Antarctica/Vostok",
    "Arctic/Longyearbyen",
    "Asia/Aden",
    "Asia/Almaty",
    "Asia/Amman",
    "Asia/Anadyr",
    "Asia/Aqtau",
    "Asia/Aqtobe",
    "Asia/Ashgabat",
    "Asia/Atyrau",
    "Asia/Baghdad",
    "Asia/Bahrain",
    "Asia/Baku",
    "Asia/Bangkok",
    "Asia/Barnaul",
    "Asia/Beirut",
    "Asia/Bishkek",
    "Asia/Brunei",
    "Asia/Chita",
    "Asia/Colombo",
    "Asia/Damascus",
    "Asia/Dhaka",
    "Asia/Dili",
    "Asia/Dubai",
    "Asia/Dushanbe",
    "Asia/Famagusta",
    "Asia/Gaza",
    "Asia/Hebron",
    "Asia/Ho_Chi_Minh",
    "Asia/Hong_Kong",
    "Asia/Hovd",
    "Asia/Irkutsk",
    "Asia/Jakarta",
    "Asia/Jayapura",
    "Asia/Jerusalem",
    "Asia/Kabul",
    "Asia/Kamchatka",
    "Asia/Karachi",
    "Asia/Kathmandu",
    "Asia/Khandyga",
    "Asia/Kolkata",
    "Asia/Krasnoyarsk",
    "Asia/Kuala_Lumpur",
    "Asia/Kuching",
    "Asia/Kuwait",
    "Asia/Macau",
    "Asia/Magadan",
    "Asia/Makassar",
    "Asia/Manila",
    "Asia/Muscat",
    "Asia/Nicosia",
    "Asia/Novokuznetsk",
    "Asia/Novosibirsk",
    "Asia/Omsk",
    "Asia/Oral",
    "Asia/Phnom_Penh",
    "Asia/Pontianak",
    "Asia/Pyongyang",
    "Asia/Qatar",
    "Asia/Qostanay",
    "Asia/Qyzylorda",
    "Asia/Riyadh",
    "Asia/Sakhalin",
    "Asia/Samarkand",
    "Asia/Seoul",
    "Asia/Shanghai",
    "Asia/Singapore",
    "Asia/Srednekolymsk",
    "Asia/Taipei",
    "Asia/Tashkent",
    "Asia/Tbilisi",
    "Asia/Tehran",
    "Asia/Thimphu",
    "Asia/Tokyo",
    "Asia/Tomsk",
    "Asia/Ulaanbaatar",
    "Asia/Urumqi",
    "Asia/Ust-Nera",
    "Asia/Vientiane",
    "Asia/Vladivostok",
    "Asia/Yakutsk",
    "Asia/Yangon",
    "Asia/Yekaterinburg",
    "Asia/Yerevan",
    "Atlantic/Azores",
    "Atlantic/Bermuda",
    "Atlantic/Canary",
    "Atlantic/Cape_Verde",
    "Atlantic/Faroe",
    "Atlantic/Madeira",
    "Atlantic/Reykjavik",
    "Atlantic/South_Georgia",
    "Atlantic/St_Helena",
    "Atlantic/Stanley",
    "Australia/Adelaide",
    "Australia/Brisbane",
    "Australia/Broken_Hill",
    "Australia/Darwin",
    "Australia/Eucla",
    "Australia/Hobart",
    "Australia/Lindeman",
    "Australia/Lord_Howe",
    "Australia/Melbourne",
    "Australia/Perth",
    "Australia/Sydney",
    "Canada/Atlantic",
    "Canada/Central",
    "Canada/Eastern",
    "Canada/Mountain",
    "Canada/Newfoundland",
    "Canada/Pacific",
    "Europe/Amsterdam",
    "Europe/Andorra",
    "Europe/Astrakhan",
    "Europe/Athens",
    "Europe/Belgrade",
    "Europe/Berlin",
    "Europe/Bratislava",
    "Europe/Brussels",
    "Europe/Bucharest",
    "Europe/Budapest",
    "Europe/Busingen",
    "Europe/Chisinau",
    "Europe/Copenhagen",
    "Europe/Dublin",
    "Europe/Gibraltar",
    "Europe/Guernsey",
    "Europe/Helsinki",
    "Europe/Isle_of_Man",
    "Europe/Istanbul",
    "Europe/Jersey",
    "Europe/Kaliningrad",
    "Europe/Kirov",
    "Europe/Kyiv",
    "Europe/Lisbon",
    "Europe/Ljubljana",
    "Europe/London",
    "Europe/Luxembourg",
    "Europe/Madrid",
    "Europe/Malta",
    "Europe/Mariehamn",
    "Europe/Minsk",
    "Europe/Monaco",
    "Europe/Moscow",
    "Europe/Oslo",
    "Europe/Paris",
    "Europe/Podgorica",
    "Europe/Prague",
    "Europe/Riga",
    "Europe/Rome",
    "Europe/Samara",
    "Europe/San_Marino",
    "Europe/Sarajevo",
    "Europe/Saratov",
    "Europe/Simferopol",
    "Europe/Skopje",
    "Europe/Sofia",
    "Europe/Stockholm",
    "Europe/Tallinn",
    "Europe/Tirane",
    "Europe/Ulyanovsk",
    "Europe/Vaduz",
    "Europe/Vatican",
    "Europe/Vienna",
    "Europe/Vilnius",
    "Europe/Volgograd",
    "Europe/Warsaw",
    "Europe/Zagreb",
    "Europe/Zurich",
    "GMT",
    "Indian/Antananarivo",
    "Indian/Chagos",
    "Indian/Christmas",
    "Indian/Cocos",
    "Indian/Comoro",
    "Indian/Kerguelen",
    "Indian/Mahe",
    "Indian/Maldives",
    "Indian/Mauritius",
    "Indian/Mayotte",
    "Indian/Reunion",
    "Pacific/Apia",
    "Pacific/Auckland",
    "Pacific/Bougainville",
    "Pacific/Chatham",
    "Pacific/Chuuk",
    "Pacific/Easter",
    "Pacific/Efate",
    "Pacific/Fakaofo",
    "Pacific/Fiji",
    "Pacific/Funafuti",
    "Pacific/Galapagos",
    "Pacific/Gambier",
    "Pacific/Guadalcanal",
    "Pacific/Guam",
    "Pacific/Honolulu",
    "Pacific/Kanton",
    "Pacific/Kiritimati",
    "Pacific/Kosrae",
    "Pacific/Kwajalein",
    "Pacific/Majuro",
    "Pacific/Marquesas",
    "Pacific/Midway",
    "Pacific/Nauru",
    "Pacific/Niue",
    "Pacific/Norfolk",
    "Pacific/Noumea",
    "Pacific/Pago_Pago",
    "Pacific/Palau",
    "Pacific/Pitcairn",
    "Pacific/Pohnpei",
    "Pacific/Port_Moresby",
    "Pacific/Rarotonga",
    "Pacific/Saipan",
    "Pacific/Tahiti",
    "Pacific/Tarawa",
    "Pacific/Tongatapu",
    "Pacific/Wake",
    "Pacific/Wallis",
    "US/Alaska",
    "US/Arizona",
    "US/Central",
    "US/Eastern",
    "US/Hawaii",
    "US/Mountain",
    "US/Pacific",
    "UTC",
];

/// Django `parse_datetime` + DRF `strptime` fallthrough — moved to its
/// canonical home `pidash_compat::datetime` by OVL-14 (PIDASHCONV-1649);
/// re-exported here so every existing path keeps working (the compat
/// name is `parse_django_datetime`; this module keeps the old name).
pub use pidash_compat::datetime::{
    parse_django_datetime as parse_iso_datetime, parse_django_datetime_re, parse_fromisoformat,
    ParsedDatetime,
};

/// DRF `DateTimeField.enforce_timezone` failure: an aware input whose
/// user-zone shift leaves years 1-9999, or (unreachable in practice) a
/// gap-probe underflow. Naive fold-hour inputs PASS at fold 0 — see
/// [`enforce_user_timezone`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnforceFail {
    Overflow,
    Ambiguous,
}

/// `DateTimeField.enforce_timezone` (DRF 3.15 `fields.py:1145-1171`): the
/// serializer's `__init__` timezone override never fires on these views
/// (no view passes `project` in context), so the field zone is always
/// `default_timezone()` = the active request zone = the actor's zone
/// (`TimezoneMixin`). Naive inputs attach there (`make_aware` +
/// `valid_datetime`, which ACCEPTS ambiguous folds at fold 0 and
/// imaginary gap times at the pre-transition offset); aware inputs
/// shift there (`astimezone`, whose `OverflowError` is the range check).
pub fn enforce_user_timezone(
    parsed: &ParsedDatetime,
    user_tz: &Tz,
) -> Result<chrono::DateTime<chrono::Utc>, EnforceFail> {
    match parsed.offset_micros {
        Some(offset) => {
            let naive = parsed
                .naive
                .checked_sub_signed(chrono::Duration::microseconds(offset))
                .ok_or(EnforceFail::Overflow)?;
            let local = user_tz.from_utc_datetime(&naive);
            if local.year() < 1 || local.year() > 9999 {
                return Err(EnforceFail::Overflow);
            }
            Ok(chrono::DateTime::from_naive_utc_and_offset(
                naive,
                chrono::Utc,
            ))
        }
        None => match user_tz.from_local_datetime(&parsed.naive) {
            LocalResult::Single(local) => Ok(local.with_timezone(&chrono::Utc)),
            // Fold-hour walls PASS at fold 0 (the pre-transition offset):
            // DRF's `valid_datetime` accepts them because CPython's
            // `datetime_exists` (`dt.astimezone(utc) == dt`) is False for
            // fold hours, so `datetime_ambiguous` is False and the value
            // passes (`rest_framework/utils/timezone.py`; verified live:
            // Django 201s `2026-11-01T01:30:00` in America/New_York).
            // Chrono's `early` is the first occurrence = Python fold 0.
            LocalResult::Ambiguous(early, _) => Ok(early.with_timezone(&chrono::Utc)),
            LocalResult::None => {
                // Imaginary gap time: Python's `replace(tzinfo=zone)`
                // keeps fold 0 (the pre-transition offset) and
                // `valid_datetime` accepts it.
                match pre_transition_offset(user_tz, &parsed.naive) {
                    Some(offset_secs) => shift_wall_to_utc(&parsed.naive, offset_secs),
                    None => Err(EnforceFail::Ambiguous),
                }
            }
        },
    }
}

/// The offset a gap wall takes: the pre-transition side. Walk back for
/// the nearest valid wall (real gaps run ≤ 24h; 72h is plenty) and take
/// its earliest offset.
fn pre_transition_offset(tz: &Tz, naive: &chrono::NaiveDateTime) -> Option<i64> {
    let mut probe = *naive;
    for _ in 0..144 {
        probe = probe.checked_sub_signed(chrono::Duration::minutes(30))?;
        match tz.from_local_datetime(&probe) {
            LocalResult::Single(local) => {
                return Some((local.naive_local() - local.naive_utc()).num_seconds());
            }
            LocalResult::Ambiguous(early, _) => {
                return Some((early.naive_local() - early.naive_utc()).num_seconds());
            }
            LocalResult::None => {}
        }
    }
    None
}

/// Shift a wall time into UTC by a whole-second zone offset (the fold-0
/// probe path of [`enforce_user_timezone`]).
fn shift_wall_to_utc(
    naive: &chrono::NaiveDateTime,
    offset_secs: i64,
) -> Result<chrono::DateTime<chrono::Utc>, EnforceFail> {
    naive
        .checked_sub_signed(chrono::Duration::seconds(offset_secs))
        .map(|shifted| chrono::DateTime::from_naive_utc_and_offset(shifted, chrono::Utc))
        .ok_or(EnforceFail::Ambiguous)
}

/// Coerce the create/update body field by field (DRF field order =
/// `Meta.fields` order; errors keyed the same way). `partial` selects PATCH
/// semantics (every field optional). Datetimes parse through
/// [`parse_iso_datetime`] and enforce into the actor's zone; unknown body
/// keys are ignored exactly like DRF.
pub async fn coerce_write(
    pool: &PgPool,
    body: &JObject,
    partial: bool,
    user_timezone: &Tz,
    files: &super::body::FilesMap,
    html: bool,
) -> Result<CycleWrite, Denial> {
    let mut errors: Vec<(String, String)> = Vec::new();
    let mut write = CycleWrite::default();

    // Uploads (PIDASHCONV-627): DRF appends files after data values, and
    // scalar fields read the last value, so a file in a key wins over any
    // text in it. Filed keys are shadowed out of the text map — except
    // `ChoiceField`s, which only ever touch `str(data)`, so a file there
    // is exactly its filename string (even a choice-named file validates).
    // Every other filed key fails below with its field type's exact error
    // (verified live), in field declaration order.
    let mut effective = JObject::new();
    for (key, value) in body.iter() {
        if !files.keys().any(|filed| key.eq_str(filed)) {
            effective.insert(key.clone(), value.clone());
        }
    }
    if let Some(parts) = files.get("timezone") {
        if let Some(last) = parts.last() {
            effective.insert(
                JStr::from_text("timezone"),
                JVal::Str(JStr::from_clean(last.filename.clone())),
            );
        }
    }
    let body = &effective;
    // A dummy non-string for the file-is-not-a-string arms (bool fails
    // `CharField` exactly like an upload does).
    let file_marker = JVal::Bool(true);
    // name: CharField(max 255, blank=False, null=False); required unless partial.
    // A file here fails exactly like a non-string (uploads shadow the text
    // map above, so the file and text arms never double-fire).
    if files.contains_key("name") {
        match coerce_char(Some(&file_marker), false, false, Some(255)) {
            Err(fail) => errors.push(("name".to_owned(), fail.body)),
            Ok(_) => unreachable!("upload is never a valid string"),
        }
    }
    match body.get("name") {
        None if partial => {}
        // Filed keys were shadowed above and their error is already pushed.
        None if files.contains_key("name") => {}
        value => match coerce_char(value, false, false, Some(255)) {
            Ok(Some(name)) => write.name = Some(name),
            Ok(None) => {}
            Err(fail) => errors.push(("name".to_owned(), fail.body)),
        },
    }
    // description: TextField(blank=True, null=False); missing absent.
    if files.contains_key("description") {
        match coerce_char(Some(&file_marker), true, false, None) {
            Err(fail) => errors.push(("description".to_owned(), fail.body)),
            Ok(_) => unreachable!("upload is never a valid string"),
        }
    }
    match body.get("description") {
        None => {}
        Some(JVal::Null) => errors.push((
            "description".to_owned(),
            r#"["This field may not be null."]"#.to_owned(),
        )),
        value => match coerce_char(value, true, false, None) {
            Ok(Some(description)) => write.description = Some(description),
            Ok(None) => {}
            Err(fail) => errors.push(("description".to_owned(), fail.body)),
        },
    }
    // start_date / end_date: DateTimeField(blank=True, null=True); missing
    // absent, explicit null clears, strings parse + enforce into the
    // actor's zone (every other JSON type is the invalid message —
    // `to_internal_value` only accepts strings).
    for key in ["start_date", "end_date"] {
        if files.contains_key(key) {
            errors.push((
                key.to_owned(),
                format!("[{}]", json_string(DATETIME_INVALID_MESSAGE)),
            ));
        }
        match body.get(key) {
            None => {}
            Some(JVal::Null) => {
                if key == "start_date" {
                    write.start_date = Some(None);
                } else {
                    write.end_date = Some(None);
                }
            }
            // HTML blank dates are `None` (`Field.get_value`: present-`''`
            // + `allow_null`, no `allow_blank` — verified live: PATCH
            // clears, create treats `''` as present-None). JSON `''`
            // stays the invalid message.
            Some(JVal::Str(raw))
                if html && raw.to_clean_string().is_some_and(|text| text.is_empty()) =>
            {
                if key == "start_date" {
                    write.start_date = Some(None);
                } else {
                    write.end_date = Some(None);
                }
            }
            // Dirty strings never parse (the invalid message has no echo,
            // so they share the garbage-string arm — verified live).
            Some(JVal::Str(raw)) => match raw
                .to_clean_string()
                .and_then(|text| parse_iso_datetime(&text))
            {
                Some(parsed) => match enforce_user_timezone(&parsed, user_timezone) {
                    Ok(instant) => {
                        if key == "start_date" {
                            write.start_date = Some(Some(instant));
                        } else {
                            write.end_date = Some(Some(instant));
                        }
                    }
                    Err(EnforceFail::Overflow) => errors.push((
                        key.to_owned(),
                        format!("[{}]", json_string(DATETIME_OVERFLOW_MESSAGE)),
                    )),
                    Err(EnforceFail::Ambiguous) => errors.push((
                        key.to_owned(),
                        format!(
                            "[{}]",
                            json_string(&datetime_make_aware_message(user_timezone.name()))
                        ),
                    )),
                },
                None => errors.push((
                    key.to_owned(),
                    format!("[{}]", json_string(DATETIME_INVALID_MESSAGE)),
                )),
            },
            Some(_) => errors.push((
                key.to_owned(),
                format!("[{}]", json_string(DATETIME_INVALID_MESSAGE)),
            )),
        }
    }
    // owned_by: user PK (required=False, allow_null=True); missing absent;
    // "" -> None on every path (`RelatedField.run_validation` forces empty
    // strings to `None`), then defaulted to the requester by `validate()`.
    // The UUID parse chokes on the object itself (`AttributeError` on
    // `.replace`), so a file never validates here — even when its
    // filename is uuid-shaped. The echo renders `str(file)`.
    if let Some(parts) = files.get("owned_by") {
        if let Some(last) = parts.last() {
            errors.push(("owned_by".to_owned(), invalid_uuid_message(&last.filename)));
        }
    }
    match body.get("owned_by") {
        None => {}
        Some(value) => match coerce_pk_value(value, true) {
            Ok(Ok(PkValue::Null)) => write.owned_by = Some(None),
            Ok(Ok(PkValue::Id(id))) => {
                let echo = match value {
                    JVal::Num(number) => number.py_string(),
                    JVal::Str(raw) => raw
                        .to_clean_string()
                        .expect("validated PK ids are surrogate-free"),
                    _ => unreachable!("only numbers and strings validate as ids"),
                };
                match check_user_exists(pool, &id, &echo, "owned-by-exists").await {
                    Ok(()) => write.owned_by = Some(Some(id)),
                    Err(fail) => {
                        if fail.body.is_empty() {
                            return Err(Denial::ServerError);
                        }
                        errors.push(("owned_by".to_owned(), fail.body));
                    }
                }
            }
            Ok(Err(fail)) => errors.push(("owned_by".to_owned(), fail.body)),
            Err(denial) => return Err(denial),
        },
    }
    // external_source / external_id: CharField(max 255, blank+null).
    for key in ["external_source", "external_id"] {
        if files.contains_key(key) {
            match coerce_char(Some(&file_marker), true, true, Some(255)) {
                Err(fail) => errors.push((key.to_owned(), fail.body)),
                Ok(_) => unreachable!("upload is never a valid string"),
            }
        }
        match body.get(key) {
            None => {}
            Some(JVal::Null) => {
                if key == "external_source" {
                    write.external_source = Some(None);
                } else {
                    write.external_id = Some(None);
                }
            }
            value => match coerce_char(value, true, true, Some(255)) {
                Ok(value) => {
                    if key == "external_source" {
                        write.external_source = Some(value);
                    } else {
                        write.external_id = Some(value);
                    }
                }
                Err(fail) => errors.push((key.to_owned(), fail.body)),
            },
        }
    }
    // timezone: ChoiceField(pytz.common_timezones, required=False via the
    // "UTC" model default, allow_null=False). Missing stays absent (the
    // caller applies the default on create); explicit null fails.
    match body.get("timezone") {
        None => {}
        value => match coerce_choice(value, PYTZ_COMMON_TIMEZONES) {
            Ok(Ok(Some(timezone))) => write.timezone = Some(timezone),
            Ok(Ok(None)) => {}
            Ok(Err(fail)) => errors.push(("timezone".to_owned(), fail.body)),
            Err(denial) => return Err(denial),
        },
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

/// Resolve the cycle-issues GET `?order_by=` (default `created_at`,
/// ascending) against what Django's `.order_by()` accepts at
/// `views/cycle.py:879` (PIDASHCONV-522; every arm verified against live
/// `str(query)` output — the PIDASHCONV-510/511 module precedent, plus
/// the traversal-with-join arms the module port left residual): the
/// exact `?` (random — `-?` is a `FieldError`, never random), the two
/// annotations that exist at order time (`sub_issues_count`, `bridge_id`
/// — `link_count`/`attachment_count` are annotated after and `FieldError`),
/// bare-FK names by the related model's `Meta.ordering` (`type` excepted:
/// `IssueType` has no ordering, so Django orders it by the local
/// `type_id`), bare-M2M names (`assignees`, `labels`), single-level
/// traversals onto the already-joined tables, and single-level
/// traversals needing a fresh join (`created_by__<col>` et al.,
/// `assignees__<col>`). Anything else runs quoted onto its table and
/// fails at the database, exactly like Django's `FieldError`-at-evaluation
/// → generic 500 — except reverse relations other than `issue_cycle`
/// (`parent_issue`, `issue_comments`, ...), which Django 200s via
/// their related ordering (verified `str(query)`): recorded residual,
/// out of scope here (neither listed arms nor the 510/511 shape).
pub fn resolve_cycle_issue_order(
    raw: Option<&str>,
) -> pidash_db::v1_cycles_modules::cycle_queries::OrderBy {
    use pidash_db::v1_cycles_modules::cycle_queries::{
        issue_join_traversal, issue_m2m_order, issue_traversal_table, OrderBy, RelatedOrder,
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
    // Bare FKs (and the reverse FK `issue_cycle`) order by the
    // related `Meta.ordering` (PIDASHCONV-522).
    if let Some(which) = match column {
        "state" => Some(RelatedOrder::State),
        "project" => Some(RelatedOrder::Project),
        "workspace" => Some(RelatedOrder::Workspace),
        "parent" => Some(RelatedOrder::Parent),
        "created_by" => Some(RelatedOrder::CreatedBy),
        "updated_by" => Some(RelatedOrder::UpdatedBy),
        "estimate_point" => Some(RelatedOrder::EstimatePoint),
        "assigned_pod" => Some(RelatedOrder::AssignedPod),
        "issue_cycle" => Some(RelatedOrder::IssueCycle),
        _ => None,
    } {
        return OrderBy::related(which, descending);
    }
    if let Some(which) = issue_m2m_order(column) {
        return OrderBy::m2m(which, descending);
    }
    if let Some((head, tail)) = column.split_once("__") {
        if let Some(table) = issue_traversal_table(head) {
            return OrderBy::table(table, tail, descending);
        }
        if let Some(which) = issue_join_traversal(head) {
            return OrderBy::traversal(which, tail, descending);
        }
        if let Some(which) = issue_m2m_order(head) {
            return OrderBy::m2m_traversal(which, tail, descending);
        }
    }
    OrderBy::new(column, descending)
}

// NOTE (PIDASHCONV-522 rebase): `order_term` (with the F-N1 quoter) is
// gone with the splice it served — sea-query identifiers double `"`.
/// Envelope totals for the cycle-issues page: `rows.len()` — except
/// the M2M orderings multiply rows per through-row while Django's
/// `queryset.count()` trims the ordering-only joins, so M2M totals
/// count distinct issue ids (PIDASHCONV-522; live bridges are unique
/// per issue+cycle, so only ordering joins can multiply here). The
/// PIDASHCONV-522 related-ordering and FK-traversal joins are to-one
/// `LEFT JOIN`s, so they never multiply and keep `rows.len()`. The page
/// window itself still slices the multiplied rows, exactly like Django's
/// `queryset[offset:stop]`.
fn envelope_total(order: &queries::OrderBy, rows: &[Row]) -> Result<usize, Denial> {
    use queries::OrderTarget;
    if !matches!(
        order.target,
        OrderTarget::M2M(_) | OrderTarget::M2MTraversal(_)
    ) {
        return Ok(rows.len());
    }
    let mut ids = Vec::with_capacity(rows.len());
    for row in rows {
        ids.push(row_uuid(row, "id", "cycle-issues-total")?);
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

/// The `Project` columns the cycle views touch: `cycle_view` gates
/// `validate()` (`serializers/cycle.py:83-84`), `timezone` drives the
/// `convert_to_utc` rewrite, `identifier` renders issue URLs.
#[derive(Debug, Clone, FromQueryResult)]
pub struct ProjectRow {
    pub id: uuid::Uuid,
    pub workspace_id: uuid::Uuid,
    pub cycle_view: bool,
    pub timezone: Option<String>,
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
            projects::Column::CycleView,
            projects::Column::Timezone,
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

// ---------------------------------------------------------------------------
// Reads: cycle list / detail / archived list
// ---------------------------------------------------------------------------

/// `GET .../cycles/` (`views/cycle.py:190-281`): gate → project 404 →
/// `cycle_view` filter → the `current` arm answers a bare list (ported
/// bug) while every other arm paginates. `?order_by=` is ignored (the
/// queryset hardcodes `-created_at` from kwargs). The `current` arm's two
/// `timezone.now()` samples become one bound instant (the builder's
/// single value; the microsecond skew between Django's two samples is
/// unobservable outside a boundary microsecond).
pub async fn list_cycles_inner(
    state: &AppState,
    headers: &HeaderMap,
    slug: &str,
    project_raw: &str,
    query: &QueryMap,
) -> Result<Response, Denial> {
    use pidash_services::v1_cycles_modules::cycle_queries as shapes;
    let pre = preamble(state, headers, slug).await?;
    let project_id = rewrite_project_id(&pre.pool, slug, project_raw).await?;
    let workspace_id = pre.workspace_id.ok_or(Denial::Forbidden)?;
    require_gate(
        &pre.pool,
        &workspace_id,
        slug,
        &pre.actor.id,
        &project_id,
        "GET",
        PATH_CYCLES,
    )
    .await?;
    // Gate passed: activate the stored zone now (`TimezoneMixin.initial`
    // runs after permissions; an unknown zone 400s only for survivors).
    let timezone = activate_timezone(pre.actor.timezone.as_deref())?;
    fetch_project(&pre.pool, &project_id, &workspace_id).await?;
    let view = shapes::parse_cycle_view(query_last(query, "cycle_view").as_deref());
    let scope = TenantScope { slug, project_id };
    let stmt = queries::cycle_list_filtered(
        &queries::OrderBy::default_cycle(),
        view,
        micros_now(),
        &scope,
        pre.actor.id,
    );
    let rows = fetch_rows(&pre.pool, &stmt, "cycles-list").await?;
    let fields = fields_param(query, "fields");
    let expand = fields_param(query, "expand");
    if !shapes::cycle_view_is_paginated(view) {
        let mut results = Vec::with_capacity(rows.len());
        for row in &rows {
            let detail = CycleDetail::decode(row, "cycles-list")?
                .with_list_annotations(row, "cycles-list")?;
            results.push(
                render_cycle(
                    &pre.pool,
                    &detail,
                    &timezone,
                    fields.as_deref(),
                    expand.as_deref(),
                )
                .await?,
            );
        }
        return serde_json::to_string(&Value::Array(results))
            .map(json_ok)
            .map_err(|error| db_error(error, "cycles-list-render"));
    }
    let window = page_window(query, rows.len())?;
    let mut results = Vec::new();
    for row in &rows[window.start..window.stop] {
        let detail =
            CycleDetail::decode(row, "cycles-list")?.with_list_annotations(row, "cycles-list")?;
        results.push(
            render_cycle(
                &pre.pool,
                &detail,
                &timezone,
                fields.as_deref(),
                expand.as_deref(),
            )
            .await?,
        );
    }
    page_envelope(&window, rows.len(), results)
}

/// `GET .../cycles/<pk>/` (`views/cycle.py:462-476`): live cycles only
/// (an archived pk 404s through the queryset filter).
pub async fn retrieve_cycle_inner(
    state: &AppState,
    headers: &HeaderMap,
    slug: &str,
    project_raw: &str,
    pk: &uuid::Uuid,
    query: &QueryMap,
) -> Result<Response, Denial> {
    let pre = preamble(state, headers, slug).await?;
    let project_id = rewrite_project_id(&pre.pool, slug, project_raw).await?;
    let workspace_id = pre.workspace_id.ok_or(Denial::Forbidden)?;
    require_gate(
        &pre.pool,
        &workspace_id,
        slug,
        &pre.actor.id,
        &project_id,
        "GET",
        PATH_CYCLE_DETAIL,
    )
    .await?;
    // Gate passed: activate the stored zone now (`TimezoneMixin.initial`
    // runs after permissions; an unknown zone 400s only for survivors).
    let timezone = activate_timezone(pre.actor.timezone.as_deref())?;
    fetch_project(&pre.pool, &project_id, &workspace_id).await?;
    let scope = TenantScope { slug, project_id };
    let stmt = queries::cycle_detail(
        &queries::OrderBy::default_cycle(),
        &scope,
        *pk,
        pre.actor.id,
    );
    let row = fetch_row(&pre.pool, &stmt, "cycle-detail").await?;
    let Some(row) = row else {
        return Err(Denial::NotFound);
    };
    let detail =
        CycleDetail::decode(&row, "cycle-detail")?.with_list_annotations(&row, "cycle-detail")?;
    let fields = fields_param(query, "fields");
    let expand = fields_param(query, "expand");
    let value = render_cycle(
        &pre.pool,
        &detail,
        &timezone,
        fields.as_deref(),
        expand.as_deref(),
    )
    .await?;
    serde_json::to_string(&value)
        .map(json_ok)
        .map_err(|error| db_error(error, "cycle-detail-render"))
}

/// `GET .../archived-cycles/` (`views/cycle.py:741-751`): the sole
/// estimate-sums annotator (all 9 metric keys render).
pub async fn list_archived_cycles_inner(
    state: &AppState,
    headers: &HeaderMap,
    slug: &str,
    project_raw: &str,
    query: &QueryMap,
) -> Result<Response, Denial> {
    let pre = preamble(state, headers, slug).await?;
    let project_id = rewrite_project_id(&pre.pool, slug, project_raw).await?;
    let workspace_id = pre.workspace_id.ok_or(Denial::Forbidden)?;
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
    let stmt =
        queries::archived_cycle_list(&queries::OrderBy::default_cycle(), &scope, pre.actor.id);
    let rows = fetch_rows(&pre.pool, &stmt, "cycles-archived").await?;
    let window = page_window(query, rows.len())?;
    let fields = fields_param(query, "fields");
    let expand = fields_param(query, "expand");
    let mut results = Vec::new();
    for row in &rows[window.start..window.stop] {
        let detail = CycleDetail::decode(row, "cycles-archived")?
            .with_archived_annotations(row, "cycles-archived")?;
        results.push(
            render_cycle(
                &pre.pool,
                &detail,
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
pub fn py_truthy(value: &JVal) -> bool {
    match value {
        JVal::Null => false,
        JVal::Bool(flag) => *flag,
        JVal::Num(number) => {
            if let Some(i) = number.as_i64() {
                i != 0
            } else if let Some(u) = number.as_u64() {
                u != 0
            } else {
                number.as_f64() != 0.0
            }
        }
        JVal::Str(text) => !text.is_empty(),
        JVal::Array(items) => !items.is_empty(),
        JVal::Object(object) => !object.is_empty(),
    }
}

/// Django `CharField.get_prep_value` for filter values: only str/int/float
/// survive field coercion, and each stringifies.
pub fn prep_text(value: &JVal) -> Option<String> {
    match value {
        // Dirty strings never reach here (the dup check runs post-`is_valid`,
        // and dirty `CharField` inputs fail validation) — fail closed.
        JVal::Str(raw) => raw.to_clean_string(),
        JVal::Num(number) => Some(number.py_string()),
        _ => None,
    }
}

/// `CycleCreateSerializer.validate` (`serializers/cycle.py:61-106`) over a
/// coerced write: project resolution (context → body → instance) + gates,
/// microsecond date ordering, the `convert_to_utc` rewrite (both dates
/// only), the `owned_by` default. Built from the granular types/services
/// fns (`resolve_create_project_id`, `validate_project_gate`,
/// `convert_start_to_utc`, `convert_end_to_utc`, `rewrite_inputs_present`,
/// `non_field_error_body`) rather than `run_create_validate`, whose epoch
/// seconds truncate three exact arms: the today-start arm returns
/// full-micros `now()`, lone dates pass through unmodified, and the order
/// check compares microsecond datetimes.
#[derive(Debug, Clone, Copy)]
pub struct ValidatedDates {
    pub start: Option<chrono::DateTime<chrono::Utc>>,
    pub end: Option<chrono::DateTime<chrono::Utc>>,
    pub owned_by: uuid::Uuid,
}

#[allow(clippy::too_many_arguments)]
pub fn run_validate(
    project_id: &uuid::Uuid,
    body_project_id: Option<&str>,
    instance_project_id: Option<&str>,
    project: Option<&ProjectRow>,
    start: Option<chrono::DateTime<chrono::Utc>>,
    end: Option<chrono::DateTime<chrono::Utc>>,
    owned_by: Option<uuid::Uuid>,
    actor: &uuid::Uuid,
    user_timezone: &Tz,
    now: &chrono::DateTime<chrono::Utc>,
) -> Result<ValidatedDates, Denial> {
    use pidash_types::v1_cycles_modules::cycle_shapes as shapes;
    // `cycle.py:67-84`: resolve + gates in raise order. The context id
    // (the rewritten URL kwarg) is always truthy on the wire, so the body
    // and instance arms below only matter structurally.
    let context_id = project_id.to_string();
    let resolved = shapes::resolve_create_project_id(
        Some(context_id.as_str()),
        body_project_id,
        instance_project_id,
    );
    if let Err(message) = shapes::validate_project_gate(resolved, project.map(|row| row.cycle_view))
    {
        return Err(Denial::FieldErrors(shapes::non_field_error_body(message)));
    }
    // `cycle.py:85-90`: both dates set and start > end (microsecond
    // datetimes, not epoch seconds).
    if let (Some(start), Some(end)) = (start, end) {
        if start > end {
            return Err(Denial::FieldErrors(shapes::non_field_error_body(
                shapes::START_AFTER_END_MESSAGE,
            )));
        }
    }
    // `cycle.py:92-101`: the rewrite fires only when BOTH dates are set; a
    // lone date passes through as parsed (reachable on PATCH, whose view
    // has no both-or-neither gate).
    let (start_out, end_out) = match (start, end) {
        (Some(start), Some(end)) => {
            let project = project.ok_or(Denial::ServerError)?;
            let project_tz_name = project.timezone.clone().unwrap_or_default();
            if !shapes::rewrite_inputs_present(Some("set"), Some(project_tz_name.as_str())) {
                // `convert_to_utc` raises `ValueError` → generic 500.
                return Err(Denial::ServerError);
            }
            let project_tz: Tz = project_tz_name.parse().map_err(|error| {
                tracing::warn!(%error, "unknown project timezone");
                Denial::ServerError
            })?;
            // The rewrite day is the ENFORCED date: the instant in the
            // actor's zone (`data["start_date"].date()` post-`enforce`).
            let start_day = start.with_timezone(user_timezone).date_naive();
            let end_day = end.with_timezone(user_timezone).date_naive();
            let start_midnight = project_midnight_utc(&project_tz, &start_day)?;
            let end_midnight = project_midnight_utc(&project_tz, &end_day)?;
            let now_project_day = now.with_timezone(&project_tz).date_naive();
            let start_out = if start_day == now_project_day {
                // Same-day arm (`timezone_converter.py:82-83`): the
                // current instant, micros and all.
                *now
            } else {
                let epoch = shapes::convert_start_to_utc(start_midnight.timestamp(), false, 0);
                chrono::DateTime::from_timestamp(epoch, 0).ok_or(Denial::ServerError)?
            };
            let end_out = {
                let epoch = shapes::convert_end_to_utc(end_midnight.timestamp());
                chrono::DateTime::from_timestamp(epoch, 0).ok_or(Denial::ServerError)?
            };
            (Some(start_out), Some(end_out))
        }
        (start, end) => (start, end),
    };
    // `cycle.py:103-104`: any provided owner wins, else the requester.
    Ok(ValidatedDates {
        start: start_out,
        end: end_out,
        owned_by: owned_by.unwrap_or(*actor),
    })
}

/// One project-zone midnight as UTC (`convert_to_utc`'s
/// `local_tz.localize(midnight)`, whose `is_dst` defaults to `False`):
/// folds take the late (standard) side, gaps the pre-transition offset —
/// pytz never raises here (fuzzed against every pytz fold/gap midnight,
/// 1990-2035, across `pytz.common_timezones`; see
/// `project_midnight_pytz_parity`).
pub fn project_midnight_utc(
    project_tz: &Tz,
    day: &chrono::NaiveDate,
) -> Result<chrono::DateTime<chrono::Utc>, Denial> {
    let midnight = day.and_hms_opt(0, 0, 0).ok_or(Denial::ServerError)?;
    match project_tz.from_local_datetime(&midnight) {
        LocalResult::Single(local) => Ok(local.with_timezone(&chrono::Utc)),
        LocalResult::Ambiguous(_, late) => Ok(late.with_timezone(&chrono::Utc)),
        LocalResult::None => {
            let offset_secs =
                pre_transition_offset(project_tz, &midnight).ok_or(Denial::ServerError)?;
            midnight
                .checked_sub_signed(chrono::Duration::seconds(offset_secs))
                .map(|shifted| chrono::DateTime::from_naive_utc_and_offset(shifted, chrono::Utc))
                .ok_or(Denial::ServerError)
        }
    }
}

/// `POST .../cycles/` (`views/cycle.py:299-356`): gate → both-or-neither
/// shape gate → field coercion → `validate()` → external-dup 409 → insert
/// → `model_activity` → bare re-read → 201.
pub async fn create_cycle_inner(
    state: &AppState,
    headers: &HeaderMap,
    slug: &str,
    project_raw: &str,
    body: &[u8],
) -> Result<Response, Denial> {
    use pidash_services::v1_cycles_modules::cycle_shapes as shapes;
    let pre = preamble(state, headers, slug).await?;
    let project_id = rewrite_project_id(&pre.pool, slug, project_raw).await?;
    let workspace_id = pre.workspace_id.ok_or(Denial::Forbidden)?;
    require_gate(
        &pre.pool,
        &workspace_id,
        slug,
        &pre.actor.id,
        &project_id,
        "POST",
        PATH_CYCLES,
    )
    .await?;
    // Gate passed: activate the stored zone now (`TimezoneMixin.initial`
    // runs after permissions; an unknown zone 400s only for survivors).
    // (Named `render_tz`: the cycle write below has its own `timezone`.)
    let render_tz = activate_timezone(pre.actor.timezone.as_deref())?;
    // The both-or-neither gate runs on `request.data` BEFORE any
    // serializer (`views/cycle.py:305`), so a non-object body 500s on
    // `.get` instead of answering serializer errors.
    let (raw, files, html) = parse_object_or_500_ct(headers, body)?;
    // Both-or-neither shape gate on the RAW body (`views/cycle.py:305-356`):
    // present means the key exists with a non-null value; uploaded files
    // are present too (a file is never null — PIDASHCONV-627).
    let start_present = raw
        .get("start_date")
        .is_some_and(|v| !matches!(v, JVal::Null))
        || files.contains_key("start_date");
    let end_present = raw
        .get("end_date")
        .is_some_and(|v| !matches!(v, JVal::Null))
        || files.contains_key("end_date");
    if !shapes::create_dates_shape_ok(start_present, end_present) {
        return Err(Denial::BadError(
            shapes::CREATE_DATES_SHAPE_MESSAGE.to_owned(),
        ));
    }
    let write = coerce_write(&pre.pool, &raw, false, &render_tz, &files, html).await?;
    // `validate()` (`serializers/cycle.py:61-106`): the project row comes
    // from `filter().first()` (missing → the 400 arm, unreachable past the
    // gate but ported), the legacy body id from the raw `project_id` key.
    let project = project_row(&pre.pool, &project_id, None, "cycle-create-project").await?;
    // A dirty body id falls through the `or` chain exactly like a missing
    // one (the legacy path is dead past the gate anyway — context wins).
    let body_project_id_owned = raw.get("project_id").and_then(|v| match v {
        JVal::Str(raw) => raw.to_clean_string(),
        _ => None,
    });
    let body_project_id = body_project_id_owned.as_deref();
    let now = micros_now();
    let validated = run_validate(
        &project_id,
        body_project_id,
        None,
        project.as_ref(),
        write.start_date.flatten(),
        write.end_date.flatten(),
        write.owned_by.flatten(),
        &pre.actor.id,
        &render_tz,
        &now,
    )?;
    let project = project.ok_or(Denial::ServerError)?;
    // External-dup check on the RAW body values (both truthy): answers the
    // clash row's id (`views/cycle.py:313-335`).
    if let (Some(raw_id), Some(raw_source)) = (raw.get("external_id"), raw.get("external_source")) {
        if py_truthy(raw_id) && py_truthy(raw_source) {
            if let (Some(external_id), Some(external_source)) =
                (prep_text(raw_id), prep_text(raw_source))
            {
                let clash: Option<uuid::Uuid> = cycles::Entity::find()
                    .select_only()
                    .column(cycles::Column::Id)
                    .join(JoinType::InnerJoin, cycles::Relation::Workspaces.def())
                    .filter(workspaces::Column::Slug.eq(slug))
                    .filter(cycles::Column::ProjectId.eq(project_id))
                    .filter(cycles::Column::ExternalSource.eq(external_source))
                    .filter(cycles::Column::ExternalId.eq(external_id))
                    .filter(cycles::Column::DeletedAt.is_null())
                    .order_by_desc(cycles::Column::CreatedAt)
                    .into_tuple()
                    .one(&orm(&pre.pool))
                    .await
                    .map_err(|error| db_error(error, "cycle-create-extdup"))?;
                if let Some(clash) = clash {
                    let body = format!(
                        "{{\"error\":{},\"id\":{}}}",
                        json_string(
                            "Cycle with the same external id and external source already exists"
                        ),
                        json_string(&clash.to_string()),
                    );
                    return Err(Denial::Conflict(body));
                }
            }
        }
    }
    // `Cycle.save`: `sort_order = min - 10000`, or the 65535 default for
    // the first cycle (`db/models/cycle.py:88-97`).
    let cycle_id = uuid::Uuid::new_v4();
    let min_sort: Option<Option<f64>> = cycles::Entity::find()
        .select_only()
        .column_as(cycles::Column::SortOrder.min(), "min")
        .filter(cycles::Column::ProjectId.eq(project_id))
        .filter(cycles::Column::DeletedAt.is_null())
        .into_tuple()
        .one(&orm(&pre.pool))
        .await
        .map_err(|error| db_error(error, "cycle-create-sort"))?;
    let min_sort = min_sort.flatten();
    let sort_order = min_sort.map_or(65535.0, |min| min - 10000.0);
    // `serializer.save(project_id=...)`: model defaults fill the absent
    // fields (`description` "", `timezone` "UTC", dates/externals NULL);
    // `BaseModel.save` stamps `created_by` and leaves `updated_by` NULL.
    // `auto_now_add`/`auto_now` sample separately, like Django's two
    // `pre_save` calls.
    let name = write.name.clone().ok_or(Denial::ServerError)?;
    let created_at = micros_now();
    let updated_at = micros_now();
    let timezone = write.timezone.clone().unwrap_or_else(|| "UTC".to_owned());
    let model = cycles::ActiveModel {
        id: Set(cycle_id),
        created_at: Set(created_at.into()),
        updated_at: Set(updated_at.into()),
        created_by_id: Set(Some(pre.actor.id)),
        updated_by_id: Set(None),
        deleted_at: Set(None),
        project_id: Set(project_id),
        workspace_id: Set(project.workspace_id),
        name: Set(name),
        description: Set(write.description.clone().unwrap_or_default()),
        start_date: Set(validated.start.map(Into::into)),
        end_date: Set(validated.end.map(Into::into)),
        owned_by_id: Set(validated.owned_by),
        view_props: Set(serde_json::json!({})),
        sort_order: Set(sort_order),
        external_source: Set(write.external_source.clone().flatten()),
        external_id: Set(write.external_id.clone().flatten()),
        progress_snapshot: Set(serde_json::json!({})),
        archived_at: Set(None),
        logo_props: Set(serde_json::json!({})),
        timezone: Set(timezone),
        version: Set(1),
    };
    cycles::Entity::insert(model)
        .exec_without_returning(&orm(&pre.pool))
        .await
        .map_err(|error| orm_write_error(error, "cycle-create-insert"))?;
    // Uploads that survive validation (unknown keys) fail `.delay()`
    // argument serialization *after* the insert, so the row persists and
    // no activity is captured (PIDASHCONV-627, `P2` probe).
    if !files.is_empty() {
        return Err(Denial::ServerError);
    }
    let job = pidash_jobs::v1_cycles_modules::publish::model_created_job(
        "cycle",
        &cycle_id.to_string(),
        to_serde_publish_map(&raw),
        &pre.actor.id.to_string(),
        slug,
        &app_origin(state),
    );
    enqueue_best_effort(&pre.pool, &job).await;
    // `Cycle.objects.get(pk=...)` + bare `CycleSerializer` (no annotations:
    // all 9 metric keys are absent).
    let row =
        fetch_entity_row(&pre.pool, live_cycle_by_pk(cycle_id), "cycle-create-reread").await?;
    let Some(row) = row else {
        return Err(Denial::ServerError);
    };
    let detail = CycleDetail::decode(&row, "cycle-create-reread")?;
    let value = render_cycle(&pre.pool, &detail, &render_tz, None, None).await?;
    serde_json::to_string(&value)
        .map(json_created)
        .map_err(|error| db_error(error, "cycle-create-render"))
}

/// `PATCH .../cycles/<pk>/` (`views/cycle.py:494-561`): plain `.get`
/// (no archived filter) → snapshot → archived 400 → completed gate →
/// field coercion → `validate()` → external-dup 409 → update →
/// `model_activity` → bare re-serialised `CycleSerializer`, 200.
///
/// The completed gate narrows a dead local (`request_data`); the
/// serializer, the dup check and the save all read the FULL `request.data`
/// — so a completed-cycle PATCH carrying `sort_order` proceeds, and one
/// carrying `name`+`sort_order` edits the name (ported bugs).
///
/// The gate itself runs Python `in` on the RAW value (`views/cycle.py:513`):
/// dicts test the key, lists test membership (`==`), strings test
/// substring — and a hit on a list/str 500s on the narrowing `.get`
/// (neither type has one). `in` on null/number/bool raises `TypeError` →
/// 500. (All six non-dict shapes verified live against Django.)
/// Content-negotiated [`completed_gate`]: dict bodies consult uploads
/// too for the `sort_order` membership check (PIDASHCONV-627).
fn completed_gate_ct(value: &JVal, files: &super::body::FilesMap) -> Result<(), Denial> {
    if matches!(value, JVal::Object(_)) && files.contains_key("sort_order") {
        return Ok(());
    }
    completed_gate(value)
}

pub fn completed_gate(value: &JVal) -> Result<(), Denial> {
    const MESSAGE: &str = "The Cycle has already been completed so it cannot be edited";
    let reject = || Denial::BadError(MESSAGE.to_owned());
    match value {
        JVal::Object(map) => {
            if map.contains_key("sort_order") {
                Ok(())
            } else {
                Err(reject())
            }
        }
        JVal::Array(items) => {
            // Python `==` against `"sort_order"`: only a clean equal string
            // hits (dirty strings never equal, verified live).
            if items.iter().any(|item| match item {
                JVal::Str(text) => text.eq_str("sort_order"),
                _ => false,
            }) {
                Err(Denial::ServerError)
            } else {
                Err(reject())
            }
        }
        JVal::Str(text) => {
            if text.contains_str("sort_order") {
                Err(Denial::ServerError)
            } else {
                Err(reject())
            }
        }
        JVal::Null | JVal::Num(_) | JVal::Bool(_) => Err(Denial::ServerError),
    }
}

pub async fn patch_cycle_inner(
    state: &AppState,
    headers: &HeaderMap,
    slug: &str,
    project_raw: &str,
    pk: &uuid::Uuid,
    body: &[u8],
) -> Result<Response, Denial> {
    let pre = preamble(state, headers, slug).await?;
    let project_id = rewrite_project_id(&pre.pool, slug, project_raw).await?;
    let workspace_id = pre.workspace_id.ok_or(Denial::Forbidden)?;
    require_gate(
        &pre.pool,
        &workspace_id,
        slug,
        &pre.actor.id,
        &project_id,
        "PATCH",
        PATH_CYCLE_DETAIL,
    )
    .await?;
    // Gate passed: activate the stored zone now (`TimezoneMixin.initial`
    // runs after permissions; an unknown zone 400s only for survivors).
    let timezone = activate_timezone(pre.actor.timezone.as_deref())?;
    let row = fetch_entity_row(
        &pre.pool,
        live_cycle_in_tenant(slug, &project_id, pk),
        "cycle-patch-get",
    )
    .await?;
    let Some(row) = row else {
        return Err(Denial::NotFound);
    };
    let before = CycleDetail::decode(&row, "cycle-patch-get")?;
    // `current_instance`: `json.dumps(CycleSerializer(cycle).data)` of the
    // BARE pre-save instance (no annotations), Python separators — taken
    // BEFORE the archived check (`views/cycle.py:502`).
    let snapshot = render_cycle(&pre.pool, &before, &timezone, None, None).await?;
    let snapshot_text = pidash_jobs::tasks_webhooks::activity_dispatch::django_dumps(&snapshot);
    if before.archived_at.is_some() {
        return Err(Denial::BadError(
            "Archived cycle cannot be edited".to_owned(),
        ));
    }
    let (value, files, html) = parse_body_value_ct(headers, body)?;
    // Completed gate (`views/cycle.py:512-520`) on the RAW value, before
    // the serializer: without `sort_order` in it the edit is rejected;
    // with it the (dead) narrowing runs and the FULL body proceeds below.
    // Uploaded files count for the `in` check (PIDASHCONV-627).
    if let Some(end_date) = before.end_date {
        if end_date < micros_now() {
            completed_gate_ct(&value, &files)?;
        }
    }
    let raw = coerce_body_object(value)?;
    let write = coerce_write(&pre.pool, &raw, true, &timezone, &files, html).await?;
    // `validate()`: the project row comes from `filter().first()`; the
    // instance arm carries the cycle's own project id (same value here).
    let project = project_row(&pre.pool, &project_id, None, "cycle-patch-project").await?;
    let body_project_id_owned = raw.get("project_id").and_then(|v| match v {
        JVal::Str(raw) => raw.to_clean_string(),
        _ => None,
    });
    let body_project_id = body_project_id_owned.as_deref();
    let instance_project_id = before.project_id.to_string();
    let now = micros_now();
    let validated = run_validate(
        &project_id,
        body_project_id,
        Some(instance_project_id.as_str()),
        project.as_ref(),
        write.start_date.flatten(),
        write.end_date.flatten(),
        write.owned_by.flatten(),
        &pre.actor.id,
        &timezone,
        &now,
    )?;
    // PATCH external-dup (`views/cycle.py:529-545`): the RAW external id
    // must be truthy and differ from the stored one (Python equality: a
    // stored `"5"` differs from a raw `5`); the source is the raw value
    // when the key is present (explicit null filters `IS NULL`) else the
    // stored one. Answers the CURRENT cycle's id (the POST/PATCH
    // asymmetry).
    if let Some(raw_id) = raw.get("external_id") {
        if py_truthy(raw_id) && !py_equals_stored(&before.external_id, raw_id) {
            let source: Option<String> = match raw.get("external_source") {
                None => before.external_source.clone(),
                Some(JVal::Null) => None,
                Some(value) => prep_text(value),
            };
            let clash: bool = match prep_text(raw_id) {
                Some(external_id) => {
                    // An explicit-null source filters `IS NULL`.
                    let source_filter = match source {
                        Some(external_source) => cycles::Column::ExternalSource.eq(external_source),
                        None => cycles::Column::ExternalSource.is_null(),
                    };
                    let hit: Option<uuid::Uuid> = cycles::Entity::find()
                        .select_only()
                        .column(cycles::Column::Id)
                        .join(JoinType::InnerJoin, cycles::Relation::Workspaces.def())
                        .filter(workspaces::Column::Slug.eq(slug))
                        .filter(cycles::Column::ProjectId.eq(project_id))
                        .filter(source_filter)
                        .filter(cycles::Column::ExternalId.eq(external_id))
                        .filter(cycles::Column::DeletedAt.is_null())
                        .limit(1)
                        .into_tuple()
                        .one(&orm(&pre.pool))
                        .await
                        .map_err(|error| db_error(error, "cycle-patch-extdup"))?;
                    hit.is_some()
                }
                None => false,
            };
            if clash {
                let body = format!(
                    "{{\"error\":{},\"id\":{}}}",
                    json_string(
                        "Cycle with the same external id and external source already exists"
                    ),
                    json_string(&before.id.to_string()),
                );
                return Err(Denial::Conflict(body));
            }
        }
    }
    // `super().update` + `save()`: provided fields plus `owned_by`
    // (`validate()` always sets it: submitted or the requester —
    // `serializers/cycle.py:103-104`), `updated_at` auto, `updated_by`
    // stamped by CRUM.
    let now = micros_now();
    update_cycle_fields(
        &pre.pool,
        pk,
        &write,
        &validated,
        &pre.actor.id,
        &now,
        "cycle-patch-update",
    )
    .await?;
    // Uploads surviving validation fail `.delay()` serialization after
    // the update, with no activity captured (PIDASHCONV-627, `V11` probe).
    if !files.is_empty() {
        return Err(Denial::ServerError);
    }
    let job = pidash_jobs::v1_cycles_modules::publish::model_updated_job(
        "cycle",
        &pk.to_string(),
        to_serde_publish_map(&raw),
        &snapshot_text,
        &pre.actor.id.to_string(),
        slug,
        &app_origin(state),
    );
    enqueue_best_effort(&pre.pool, &job).await;
    // `Cycle.objects.get(pk=...)` + bare `CycleSerializer` (no annotations).
    let row = fetch_entity_row(&pre.pool, live_cycle_by_pk(*pk), "cycle-patch-reread").await?;
    let Some(row) = row else {
        return Err(Denial::ServerError);
    };
    let after = CycleDetail::decode(&row, "cycle-patch-reread")?;
    let value = render_cycle(&pre.pool, &after, &timezone, None, None).await?;
    serde_json::to_string(&value)
        .map(json_ok)
        .map_err(|error| db_error(error, "cycle-patch-render"))
}

/// Python `==` between a stored `Option<String>` and a raw JSON value: only
/// equal-type strings compare equal (`"5" != 5`).
pub fn py_equals_stored(stored: &Option<String>, raw: &JVal) -> bool {
    match (stored, raw) {
        (None, JVal::Null) => true,
        (Some(current), JVal::Str(next)) => next.eq_str(current),
        _ => false,
    }
}

/// Apply the provided write fields (`super().update` semantics: only
/// present keys move) plus the `save()` stamps. Dates move only when
/// submitted, in their validated (possibly rewritten) form; `owned_by`
/// ALWAYS moves (`validate()` defaults it to the requester).
pub async fn update_cycle_fields(
    pool: &PgPool,
    pk: &uuid::Uuid,
    write: &CycleWrite,
    validated: &ValidatedDates,
    actor: &uuid::Uuid,
    now: &chrono::DateTime<chrono::Utc>,
    site: &str,
) -> Result<(), Denial> {
    // One statement per field keeps the partial-update semantics obvious;
    // Django issues a single `UPDATE` with the same assignments.
    let db = orm(pool);
    let set = |column: cycles::Column, value: sea_orm::Value| {
        cycles::Entity::update_many()
            .col_expr(column, Expr::value(value))
            .filter(cycles::Column::Id.eq(*pk))
    };
    if let Some(ref name) = write.name {
        set(cycles::Column::Name, name.clone().into())
            .exec(&db)
            .await
            .map_err(|error| orm_write_error(error, site))?;
    }
    if let Some(ref description) = write.description {
        set(cycles::Column::Description, description.clone().into())
            .exec(&db)
            .await
            .map_err(|error| orm_write_error(error, site))?;
    }
    if write.start_date.is_some() {
        set(cycles::Column::StartDate, validated.start.into())
            .exec(&db)
            .await
            .map_err(|error| orm_write_error(error, site))?;
    }
    if write.end_date.is_some() {
        set(cycles::Column::EndDate, validated.end.into())
            .exec(&db)
            .await
            .map_err(|error| orm_write_error(error, site))?;
    }
    if let Some(ref external_source) = write.external_source {
        set(
            cycles::Column::ExternalSource,
            external_source.clone().into(),
        )
        .exec(&db)
        .await
        .map_err(|error| orm_write_error(error, site))?;
    }
    if let Some(ref external_id) = write.external_id {
        set(cycles::Column::ExternalId, external_id.clone().into())
            .exec(&db)
            .await
            .map_err(|error| orm_write_error(error, site))?;
    }
    if let Some(ref timezone) = write.timezone {
        set(cycles::Column::Timezone, timezone.clone().into())
            .exec(&db)
            .await
            .map_err(|error| orm_write_error(error, site))?;
    }
    // `validate()` always sets `owned_by` (submitted or the requester), so
    // every PATCH re-stamps the owner (`serializers/cycle.py:103-104`).
    cycles::Entity::update_many()
        .col_expr(cycles::Column::OwnedById, Expr::value(validated.owned_by))
        .col_expr(cycles::Column::UpdatedAt, Expr::value(*now))
        .col_expr(cycles::Column::UpdatedById, Expr::value(*actor))
        .filter(cycles::Column::Id.eq(*pk))
        .exec(&db)
        .await
        .map_err(|error| orm_write_error(error, site))?;
    Ok(())
}

/// `Cycle.objects.get(pk=...)`: the live cycle row by pk, every column.
fn live_cycle_by_pk(pk: uuid::Uuid) -> sea_orm::Select<cycles::Entity> {
    cycles::Entity::find()
        .filter(cycles::Column::Id.eq(pk))
        .filter(cycles::Column::DeletedAt.is_null())
}

/// `Cycle.objects.get(workspace__slug=..., project_id=..., pk=...)`: the
/// live cycle row in this tenant, every cycle column (the `workspaces`
/// join adds none).
fn live_cycle_in_tenant(
    slug: &str,
    project_id: &uuid::Uuid,
    pk: &uuid::Uuid,
) -> sea_orm::Select<cycles::Entity> {
    cycles::Entity::find()
        .join(JoinType::InnerJoin, cycles::Relation::Workspaces.def())
        .filter(workspaces::Column::Slug.eq(slug))
        .filter(cycles::Column::ProjectId.eq(*project_id))
        .filter(cycles::Column::Id.eq(*pk))
        .filter(cycles::Column::DeletedAt.is_null())
}

/// The `cycles` columns the plain `.get` paths read before a write
/// (`end_date` for the completed gates, `name`/`owned_by_id` for the
/// delete).
#[derive(Debug, Clone, FromQueryResult)]
struct CycleGetRow {
    workspace_id: uuid::Uuid,
    name: String,
    owned_by_id: uuid::Uuid,
    end_date: Option<chrono::DateTime<chrono::Utc>>,
}

/// `Cycle.objects.get(workspace__slug=..., project_id=..., pk=...)` for the
/// write paths: the live row's gate columns, else `None` (the 404).
async fn cycle_get(
    pool: &PgPool,
    slug: &str,
    project_id: &uuid::Uuid,
    pk: &uuid::Uuid,
    site: &str,
) -> Result<Option<CycleGetRow>, Denial> {
    live_cycle_in_tenant(slug, project_id, pk)
        .select_only()
        .columns([
            cycles::Column::WorkspaceId,
            cycles::Column::Name,
            cycles::Column::OwnedById,
            cycles::Column::EndDate,
        ])
        .into_model::<CycleGetRow>()
        .one(&orm(pool))
        .await
        .map_err(|error| db_error(error, site))
}

/// Soft-delete / archive stamps on one `cycles` row: the instance
/// `save()` columns (`updated_at` + the CRUM `updated_by`) plus the
/// stamped column.
async fn stamp_cycle(
    pool: &PgPool,
    pk: &uuid::Uuid,
    column: cycles::Column,
    value: Option<chrono::DateTime<chrono::Utc>>,
    updated_at: chrono::DateTime<chrono::Utc>,
    actor: &uuid::Uuid,
    site: &str,
) -> Result<(), Denial> {
    cycles::Entity::update_many()
        .col_expr(column, Expr::value(value))
        .col_expr(cycles::Column::UpdatedAt, Expr::value(updated_at))
        .col_expr(cycles::Column::UpdatedById, Expr::value(*actor))
        .filter(cycles::Column::Id.eq(*pk))
        .exec(&orm(pool))
        .await
        .map(|_| ())
        .map_err(|error| orm_write_error(error, site))
}

/// The `UserFavorite` queryset soft-delete of a cycle's favorites
/// (`views/cycle.py:612,:790`): `entity_type='cycle'`, this pk, this
/// project, live rows; `workspace_slug` adds the archive path's
/// `workspace__slug` traversal.
async fn soft_delete_cycle_favorites(
    pool: &PgPool,
    pk: &uuid::Uuid,
    project_id: &uuid::Uuid,
    workspace_slug: Option<&str>,
    site: &str,
) -> Result<(), Denial> {
    let mut update = user_favorites::Entity::update_many()
        .col_expr(user_favorites::Column::DeletedAt, Expr::value(micros_now()))
        .filter(user_favorites::Column::EntityType.eq("cycle"))
        .filter(user_favorites::Column::EntityIdentifier.eq(*pk))
        .filter(user_favorites::Column::ProjectId.eq(*project_id))
        .filter(user_favorites::Column::DeletedAt.is_null());
    if let Some(slug) = workspace_slug {
        update = update.filter(
            user_favorites::Column::WorkspaceId.in_subquery(
                Query::select()
                    .column(workspaces::Column::Id)
                    .from(workspaces::Entity)
                    .and_where(workspaces::Column::Slug.eq(slug))
                    .to_owned(),
            ),
        );
    }
    update
        .exec(&orm(pool))
        .await
        .map(|_| ())
        .map_err(|error| orm_write_error(error, site))
}

/// `DELETE .../cycles/<pk>/` (`views/cycle.py:571-613`): plain `.get` →
/// owner-or-project-admin 403 → collect live bridge issue ids →
/// `issue_activity` → soft-delete (+ its fan-out task) → bridge + favorite
/// queryset soft-deletes → 204.
pub async fn delete_cycle_inner(
    state: &AppState,
    headers: &HeaderMap,
    slug: &str,
    project_raw: &str,
    pk: &uuid::Uuid,
) -> Result<Response, Denial> {
    let pre = preamble(state, headers, slug).await?;
    let project_id = rewrite_project_id(&pre.pool, slug, project_raw).await?;
    let workspace_id = pre.workspace_id.ok_or(Denial::Forbidden)?;
    require_gate(
        &pre.pool,
        &workspace_id,
        slug,
        &pre.actor.id,
        &project_id,
        "DELETE",
        PATH_CYCLE_DETAIL,
    )
    .await?;
    // Gate passed: activate the stored zone now (`TimezoneMixin.initial`
    // runs after permissions; an unknown zone 400s only for survivors).
    activate_timezone(pre.actor.timezone.as_deref())?;
    let row = cycle_get(&pre.pool, slug, &project_id, pk, "cycle-delete-get").await?;
    let Some(row) = row else {
        return Err(Denial::NotFound);
    };
    let name = row.name;
    let owned_by = row.owned_by_id;
    // Owner or project admin (role 20), else the view's own inline
    // 403 (`views/cycle.py:578-584` — a `Response`, not `PermissionDenied`,
    // so the `{"error": ...}` key, not the class body).
    if owned_by != pre.actor.id {
        let admin: Option<uuid::Uuid> = project_members::Entity::find()
            .select_only()
            .column(project_members::Column::Id)
            .filter(project_members::Column::WorkspaceId.eq(workspace_id))
            .filter(project_members::Column::MemberId.eq(pre.actor.id))
            .filter(project_members::Column::Role.eq(20i16))
            .filter(project_members::Column::ProjectId.eq(project_id))
            .filter(project_members::Column::IsActive.eq(true))
            .filter(project_members::Column::DeletedAt.is_null())
            .limit(1)
            .into_tuple()
            .one(&orm(&pre.pool))
            .await
            .map_err(|error| db_error(error, "cycle-delete-admin"))?;
        if admin.is_none() {
            return Err(Denial::ForbiddenError(
                "Only admin or creator can delete the cycle".to_owned(),
            ));
        }
    }
    // The payload reads the LIVE bridge issue ids before the delete
    // (`views/cycle.py:586-590`, default `-created_at` order).
    let issues: Vec<uuid::Uuid> = cycle_issues::Entity::find()
        .select_only()
        .column(cycle_issues::Column::IssueId)
        .filter(cycle_issues::Column::CycleId.eq(*pk))
        .filter(cycle_issues::Column::DeletedAt.is_null())
        .order_by_desc(cycle_issues::Column::CreatedAt)
        .into_tuple()
        .all(&orm(&pre.pool))
        .await
        .map_err(|error| db_error(error, "cycle-delete-issues"))?;
    let now = micros_now();
    let issue_texts: Vec<String> = issues.iter().map(|id| id.to_string()).collect();
    let issue_refs: Vec<&str> = issue_texts.iter().map(String::as_str).collect();
    let job = pidash_jobs::v1_cycles_modules::publish::cycle_deleted_job(
        &pk.to_string(),
        &name,
        &issue_refs,
        &pre.actor.id.to_string(),
        &project_id.to_string(),
        now.timestamp(),
    );
    enqueue_best_effort(&pre.pool, &job).await;
    // Instance `delete()`: `deleted_at = now()` then `save()` (whose
    // `auto_now` samples again) plus the CRUM `updated_by`.
    let deleted_at = micros_now();
    let updated_at = micros_now();
    stamp_cycle(
        &pre.pool,
        pk,
        cycles::Column::DeletedAt,
        Some(deleted_at),
        updated_at,
        &pre.actor.id,
        "cycle-delete-soft",
    )
    .await?;
    enqueue_soft_delete(&pre.pool, "cycle", pk).await;
    // The eager `soft_delete_related_objects` cascade (`cycle.delete()`
    // at `views/cycle.py:610` → `bgtasks/deletion_task.py:18-97`): the
    // reverse-FK manager filters by `cycle_id` only, so moved bridges
    // keeping an old `project_id` die too — no project scope. The cascade
    // `.save()` would re-stamp `updated_at`, but no read observes a
    // soft-deleted bridge (all filter `deleted_at IS NULL`), so a
    // `deleted_at`-only stamp is equivalent. (The `UserFavorite` cleanup
    // below IS project-scoped, per `views/cycle.py:612`.)
    cycle_issues::Entity::update_many()
        .col_expr(cycle_issues::Column::DeletedAt, Expr::value(micros_now()))
        .filter(cycle_issues::Column::CycleId.eq(*pk))
        .filter(cycle_issues::Column::DeletedAt.is_null())
        .exec(&orm(&pre.pool))
        .await
        .map_err(|error| orm_write_error(error, "cycle-delete-bridges"))?;
    soft_delete_cycle_favorites(&pre.pool, pk, &project_id, None, "cycle-delete-favorites").await?;
    Ok(no_content())
}

// ---------------------------------------------------------------------------
// Cycle issues: list / add / detail / remove
// ---------------------------------------------------------------------------

/// `GET .../cycles/<cycle_id>/cycle-issues/` (`views/cycle.py:803-856`):
/// the Q4 GET builder with `?order_by=` (default `created_at` ascending,
/// resolved by [`resolve_cycle_issue_order`] into the builder's
/// [`OrderBy`](pidash_db::v1_cycles_modules::cycle_queries::OrderBy)),
/// rendered as `IssueSerializer` rows. One row per live bridge (the
/// bridge unique constraint forbids fan-out) — except the M2M orderings
/// multiply rows per through-row, so the envelope total counts distinct
/// issue ids there.
pub async fn list_cycle_issues_inner(
    state: &AppState,
    headers: &HeaderMap,
    slug: &str,
    project_raw: &str,
    cycle_id: &uuid::Uuid,
    query: &QueryMap,
) -> Result<Response, Denial> {
    let pre = preamble(state, headers, slug).await?;
    let project_id = rewrite_project_id(&pre.pool, slug, project_raw).await?;
    let workspace_id = pre.workspace_id.ok_or(Denial::Forbidden)?;
    require_gate(
        &pre.pool,
        &workspace_id,
        slug,
        &pre.actor.id,
        &project_id,
        "GET",
        PATH_CYCLE_ISSUES,
    )
    .await?;
    // Gate passed: activate the stored zone now (`TimezoneMixin.initial`
    // runs after permissions; an unknown zone 400s only for survivors).
    let timezone = activate_timezone(pre.actor.timezone.as_deref())?;
    let order = resolve_cycle_issue_order(query_last(query, "order_by").as_deref());
    let scope = TenantScope { slug, project_id };
    let stmt = queries::cycle_issue_list_get(&order, &scope, *cycle_id);
    let rows = fetch_rows(&pre.pool, &stmt, "cycle-issues-list").await?;
    // The `url` needs the project identifier (plain fetch, deliberately
    // unfiltered: the list queryset `select_related("project")` caches the
    // row, so a soft-deleted project still renders its url — verified live
    // 200 against Django).
    let identifier = project_identifier(&pre.pool, &project_id, "cycle-issues-identifier").await?;
    let total = envelope_total(&order, &rows)?;
    let window = page_window(query, rows.len())?;
    let fields = fields_param(query, "fields");
    let expand = fields_param(query, "expand");
    let details = rows[window.start..window.stop]
        .iter()
        .map(|row| IssueDetail::decode(row, "cycle-issues-list"))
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

/// One validated `pk__in` candidate for the cycle-issues POST re-query:
/// a UUID to match, or a JSON NULL (renders `IN (..., NULL)`, matching
/// nothing, exactly like Django).
#[derive(Debug, Clone, Copy)]
pub enum IssueCandidate {
    Id(uuid::Uuid),
    Null,
}

/// Validate a truthy raw `issues` value for the add path
/// (`views/cycle.py:946`): truthy scalars (`int`/`bool`/`float`) raise
/// through the `__in` iteration to the generic 500; strings iterate into
/// chars and dicts into keys, where an invalid UUID answers
/// `"Please provide valid detail"`. The falsy gate (missing/empty/null/
/// 0/false → the two-key 400) runs in the caller.
pub fn coerce_add_issues(value: &JVal) -> Result<Vec<IssueCandidate>, Denial> {
    match value {
        JVal::Null | JVal::Num(_) | JVal::Bool(_) => Err(Denial::ServerError),
        JVal::Str(text) => text
            .singletons()
            .iter()
            .map(|unit| coerce_issue_candidate(&JVal::Str(unit.clone())))
            .collect(),
        JVal::Array(items) => items.iter().map(coerce_issue_candidate).collect(),
        JVal::Object(object) => object
            .iter()
            .map(|(key, _)| coerce_issue_candidate(&JVal::Str(key.clone())))
            .collect(),
    }
}

/// Trimmed `{"error":...}` message shared with [`INVALID_DETAIL_BODY`].
const INVALID_DETAIL_BODY_TRIMMED: &str = "Please provide valid detail";

/// Validate one `pk__in` item: strings parse as UUIDs, ints/bools coerce
/// via `UUID(int=...)`, nulls pass through as NULL, floats and containers
/// fail the UUID parse (all verified live).
pub fn coerce_issue_candidate(value: &JVal) -> Result<IssueCandidate, Denial> {
    let invalid = || Denial::BadError(INVALID_DETAIL_BODY_TRIMMED.to_owned());
    match value {
        JVal::Null => Ok(IssueCandidate::Null),
        JVal::Bool(flag) => Ok(IssueCandidate::Id(uuid::Uuid::from_u128(u128::from(
            *flag as u8,
        )))),
        JVal::Num(number) => {
            if number.is_float() {
                return Err(invalid());
            }
            match number.to_u128().map(uuid::Uuid::from_u128) {
                Some(id) => Ok(IssueCandidate::Id(id)),
                None => Err(invalid()),
            }
        }
        // Dirty strings never parse as UUIDs (the invalid message has no
        // echo, so they share the garbage-string arm — verified live).
        JVal::Str(raw) => match raw
            .to_clean_string()
            .and_then(|text| text.parse::<uuid::Uuid>().ok())
        {
            Some(id) => Ok(IssueCandidate::Id(id)),
            None => Err(invalid()),
        },
        JVal::Array(_) | JVal::Object(_) => Err(invalid()),
    }
}

/// Django `serializers.serialize("json", ...)` for created bridges: one
/// `{"model", "pk", "fields"}` object per row in list order, Python
/// separators (`", "`, `": "`), datetimes via `DjangoJSONEncoder`
/// (`isoformat` with `+00:00`, micros omitted when zero). The audit pair
/// renders `null`: `bulk_create` skips `save()`, and unlike the module
/// view the cycle view passes no `created_by`/`updated_by`
/// (`views/cycle.py:953-965` vs `views/module.py:697-707`). Field order
/// follows the model (`issue` before `cycle`, `db/models/cycle.py:104`).
/// `issue` renders the RAW request value, not the folded id: the instance
/// attribute is never folded (only the SQL prep is), so protected types
/// pass through as-is (`5`, `true`) and strings verbatim (an uppercase
/// UUID stays uppercase — `handle_field`/`is_protected_type`).
pub fn render_bridge_dump(bridges: &[CreatedBridge]) -> String {
    let mut out = String::from("[");
    for (index, bridge) in bridges.iter().enumerate() {
        if index > 0 {
            out.push_str(", ");
        }
        // Only validated candidates reach here (null/bool/int/clean-string
        // render exactly as before; anything else fails validation first).
        let issue = serde_json::to_string(&to_serde_publish(&bridge.issue_raw))
            .unwrap_or_else(|_| "null".to_owned());
        out.push_str(&format!(
            "{{\"model\": \"db.cycleissue\", \"pk\": \"{}\", \"fields\": {{\"created_at\": {}, \"updated_at\": {}, \"created_by\": {}, \"updated_by\": {}, \"deleted_at\": null, \"project\": \"{}\", \"workspace\": \"{}\", \"issue\": {}, \"cycle\": \"{}\"}}}}",
            bridge.id,
            render_django_datetime(&bridge.created_at),
            render_django_datetime(&bridge.updated_at),
            render_uuid_opt(&bridge.created_by),
            render_uuid_opt(&bridge.updated_by),
            bridge.project_id,
            bridge.workspace_id,
            issue,
            bridge.cycle_id,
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
/// `issue_id` is the FOLDED id (what the ORM's `to_python` binds at both
/// the filter and the insert); `issue_raw` is the RAW request value, which
/// the dump renders verbatim (the instance attribute is never folded).
#[derive(Debug, Clone)]
pub struct CreatedBridge {
    pub id: uuid::Uuid,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub updated_at: chrono::DateTime<chrono::Utc>,
    pub created_by: Option<uuid::Uuid>,
    pub updated_by: Option<uuid::Uuid>,
    pub project_id: uuid::Uuid,
    pub workspace_id: uuid::Uuid,
    pub cycle_id: uuid::Uuid,
    pub issue_id: uuid::Uuid,
    pub issue_raw: JVal,
}

/// One live bridge fetched for the move path (`views/cycle.py:946`).
#[derive(Debug, Clone, FromQueryResult)]
pub struct ExistingBridge {
    pub id: uuid::Uuid,
    pub issue_id: uuid::Uuid,
    pub cycle_id: uuid::Uuid,
}

/// `POST .../cycles/<cycle_id>/cycle-issues/` (`views/cycle.py:920-1010`):
/// truthiness gate → cycle 404 → completed 400 → existing-bridges lookup
/// (invalid UUIDs 400) → create the new (batches of 10,
/// `ignore_conflicts`) → move the existing (`bulk_update(["cycle_id"])`,
/// audit untouched) → `issue_activity` → the FULL bridge list, 200.
///
/// Unlike the module view (whose move path is dead), the cycle move path
/// is LIVE: `str(issue_id) in issues` compares against the raw JSON
/// strings. Cross-project bridges move keeping their old `project_id`
/// (the update touches only `cycle_id`). The view never runs
/// `CycleIssueRequestSerializer`: the raw body drives everything, so a
/// non-object body 500s (`AttributeError` on `.get`).
///
/// `new_issues` is a `list(set(...))`: multi-issue hash order varies per
/// Django process (unmatchable in principle — Django disagrees with
/// itself across restarts), so the port keeps first-seen order. The
/// single-issue contract path is deterministic either way.
pub async fn add_cycle_issues_inner(
    state: &AppState,
    headers: &HeaderMap,
    slug: &str,
    project_raw: &str,
    cycle_id: &uuid::Uuid,
    body: &[u8],
) -> Result<Response, Denial> {
    let pre = preamble(state, headers, slug).await?;
    let project_id = rewrite_project_id(&pre.pool, slug, project_raw).await?;
    let workspace_id = pre.workspace_id.ok_or(Denial::Forbidden)?;
    require_gate(
        &pre.pool,
        &workspace_id,
        slug,
        &pre.actor.id,
        &project_id,
        "POST",
        PATH_CYCLE_ISSUES,
    )
    .await?;
    // Gate passed: activate the stored zone now (`TimezoneMixin.initial`
    // runs after permissions; an unknown zone 400s only for survivors).
    let timezone = activate_timezone(pre.actor.timezone.as_deref())?;
    // Raw `request.data` (no serializer): empty is `{}`, unparseable is the
    // DRF `ParseError`, a non-object 500s on `.get`.
    let (raw, files, _) = parse_object_or_500_ct(headers, body)?;
    // An upload in `issues` is truthy, so it passes the falsy gate and
    // dies in the UUID filter below (`D11` probe). Uploads in other keys
    // never reach a serializer here and are ignored.
    let issues_file = files.contains_key("issues");
    // `if not issues:` — truthiness, not length: missing/empty/null/0/false
    // share the two-key 400 (`views/cycle.py:928-932`).
    let issues_value = raw.get("issues");
    if !issues_file && !issues_value.is_some_and(py_truthy) {
        let body = format!(
            "{{\"error\":{},\"code\":{}}}",
            json_string("Work items are required"),
            json_string("MISSING_WORK_ITEMS"),
        );
        return Err(Denial::FieldErrors(body));
    }
    // A dummy truthy stand-in: only the file flag matters downstream (the
    // 404 + completed checks run first, then the UUID filter 500s).
    let file_truthy = JVal::Bool(true);
    let issues_value = issues_value.unwrap_or(&file_truthy);
    // Order matters: Python runs `Cycle.objects.get` (404) and the
    // completed gate BEFORE the `issue_id__in` filter validates UUIDs
    // (400), so the coercion runs after both (`views/cycle.py:934-946`).
    let row = cycle_get(
        &pre.pool,
        slug,
        &project_id,
        cycle_id,
        "cycle-issues-add-cycle",
    )
    .await?;
    let Some(row) = row else {
        return Err(Denial::NotFound);
    };
    let cycle_workspace_id = row.workspace_id;
    if let Some(end_date) = row.end_date {
        if end_date < micros_now() {
            let body = format!(
                "{{\"code\":{},\"message\":{}}}",
                json_string("CYCLE_COMPLETED"),
                json_string("The Cycle has already been completed so no new issues can be added"),
            );
            return Err(Denial::FieldErrors(body));
        }
    }
    // The upload dies here: iterating it for `issue_id__in` feeds bytes
    // into the UUID parse (`TypeError` → generic 500, `D11`/`V13a`).
    if issues_file {
        return Err(Denial::ServerError);
    }
    let candidates: Vec<IssueCandidate> = coerce_add_issues(issues_value)?;
    // Existing bridges anywhere but this cycle (`~Q(cycle_id)`, no
    // project/workspace scope, default `-created_at` order).
    let wanted: Vec<uuid::Uuid> = candidates
        .iter()
        .filter_map(|candidate| match candidate {
            IssueCandidate::Id(id) => Some(*id),
            IssueCandidate::Null => None,
        })
        .collect();
    let existing: Vec<ExistingBridge> = if wanted.is_empty() {
        Vec::new()
    } else {
        cycle_issues::Entity::find()
            .select_only()
            .columns([
                cycle_issues::Column::Id,
                cycle_issues::Column::IssueId,
                cycle_issues::Column::CycleId,
            ])
            .filter(cycle_issues::Column::CycleId.ne(*cycle_id))
            .filter(cycle_issues::Column::IssueId.is_in(wanted.iter().copied()))
            .filter(cycle_issues::Column::DeletedAt.is_null())
            .order_by_desc(cycle_issues::Column::CreatedAt)
            .into_model::<ExistingBridge>()
            .all(&orm(&pre.pool))
            .await
            .map_err(|error| db_error(error, "cycle-issues-add-existing"))?
    };
    // `existing_issues`: the bridge issue ids whose `str()` is `in` the raw
    // `issues` (Python `==`: strings only — a raw `5` never matches).
    let existing_ids: Vec<String> = existing
        .iter()
        .map(|bridge| bridge.issue_id.to_string())
        .filter(|text| raw_contains(issues_value, text))
        .collect();
    // `new_issues`: the raw values minus the existing strings, deduped in
    // first-seen order (Django's `set()` order is hash-random per process).
    // Dict `issues` iterate into KEYS for the set difference too.
    // Borrowed, never cloned: `issues` may nest to the 9939 cap and
    // `Clone` recurses per level (only the flat key strings materialize).
    let owned_keys: Vec<JVal> = match issues_value {
        JVal::Object(object) => object
            .iter()
            .map(|(key, _)| JVal::Str(key.clone()))
            .collect(),
        _ => Vec::new(),
    };
    let raw_items: Vec<&JVal> = match issues_value {
        JVal::Array(items) => items.iter().collect(),
        JVal::Object(_) => owned_keys.iter().collect(),
        _ => Vec::new(),
    };
    let mut seen: Vec<&JVal> = Vec::new();
    let mut new_values: Vec<&JVal> = Vec::new();
    for value in raw_items.iter().copied() {
        if seen.iter().any(|known| json_value_eq(known, value)) {
            continue;
        }
        seen.push(value);
        let dropped = match value {
            JVal::Str(text) => existing_ids.iter().any(|known| text.eq_str(known)),
            _ => false,
        };
        if !dropped {
            new_values.push(value);
        }
    }
    // `bulk_create(..., batch_size=10, ignore_conflicts=True)`: per-row
    // `pre_save` stamps, NULL audit (no `save()`/CRUM), the URL project id,
    // the CYCLE's workspace. Batches commit independently (a later batch's
    // bad row 500s with earlier batches already in).
    let mut bridges: Vec<CreatedBridge> = Vec::with_capacity(new_values.len());
    for value in &new_values {
        bridges.push(CreatedBridge {
            id: uuid::Uuid::new_v4(),
            created_at: micros_now(),
            updated_at: micros_now(),
            created_by: None,
            updated_by: None,
            project_id,
            workspace_id: cycle_workspace_id,
            cycle_id: *cycle_id,
            issue_id: coerce_new_issue_id(value)?,
            issue_raw: (*value).clone(),
        });
    }
    for batch in bridges.chunks(10) {
        let insert = bridge_insert_batch(batch, &project_id, &cycle_workspace_id, cycle_id);
        orm(&pre.pool)
            .execute(DbBackend::Postgres.build(&insert))
            .await
            .map_err(|error| orm_write_error(error, "cycle-issues-add-insert"))?;
    }
    // The move: EVERY fetched bridge re-points at this cycle
    // (`bulk_update(["cycle_id"])` touches only `cycle_id`, not
    // `updated_at`/audit), in `-created_at` fetch order.
    let mut activity: Vec<String> = Vec::with_capacity(existing.len());
    if !existing.is_empty() {
        let move_ids: Vec<uuid::Uuid> = existing.iter().map(|b| b.id).collect();
        move_bridges(&pre.pool, &move_ids, cycle_id, "cycle-issues-add-move").await?;
        for bridge in &existing {
            activity.push(format!(
                "{{\"old_cycle_id\": {}, \"new_cycle_id\": {}, \"issue_id\": {}}}",
                json_string(&bridge.cycle_id.to_string()),
                json_string(&cycle_id.to_string()),
                json_string(&bridge.issue_id.to_string()),
            ));
        }
    }
    // `issue_activity`: `requested_data` echoes the RAW `issues` value under
    // `cycles_list`; `project_id` is the rewritten UUID. Epoch whole
    // seconds, like `int(now().timestamp())`.
    let now = micros_now();
    // The `cycles_list` echo can nest to the 9939 request cap (a dict
    // `issues` with deep values passes validation on its keys): dismantle
    // iteratively — serde's `Map` drop recurses per level.
    let requested_text = {
        let wrapper = serde_json::Value::Object(serde_json::Map::from_iter([(
            "cycles_list".to_owned(),
            to_serde_publish(issues_value),
        )]));
        let text = pidash_jobs::tasks_webhooks::activity_dispatch::django_dumps(&wrapper);
        pidash_jobs::json_compact::drop_value_deep(wrapper);
        text
    };
    let dump_text = render_bridge_dump(&bridges);
    let current_text =
        pidash_jobs::tasks_webhooks::activity_dispatch::django_dumps(&serde_json::json!({
            "updated_cycle_issues": activity_raw(&activity),
            "created_cycle_issues": dump_text,
        }));
    let job = pidash_jobs::v1_cycles_modules::publish::cycle_issue_added_job(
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
    let stmt = queries::cycle_issue_queryset(
        &queries::OrderBy::default_cycle(),
        &scope,
        *cycle_id,
        pre.actor.id,
    );
    let rows = fetch_rows(&pre.pool, &stmt, "cycle-issues-add-reread").await?;
    let mut results = Vec::with_capacity(rows.len());
    for row in &rows {
        let detail = BridgeDetail::decode(row, "cycle-issues-add-reread")?
            .with_sub_issues_count(row, "cycle-issues-add-reread")?;
        results.push(render_bridge(&pre.pool, state, &detail, &timezone, None, None).await?);
    }
    serde_json::to_string(&Value::Array(results))
        .map(json_ok)
        .map_err(|error| db_error(error, "cycle-issues-add-render"))
}

/// One `bulk_create(..., ignore_conflicts=True)` batch as a multi-row
/// `INSERT ... ON CONFLICT DO NOTHING`: per-row `pre_save` stamps, NULL
/// audit (no `save()`/CRUM), the URL project id, the CYCLE's workspace.
///
/// The ORM compiles `issue_id=<raw>` through
/// `UUIDField.get_db_prep_value` → `to_python` at INSERT as well as at
/// the filter, so ints/bools arrive folded (`UUID(int=...)`): a folded
/// miss is an FK 400, a live clash is ignored — never a `uuid_in` 500.
/// A JSON null binds NULL (not-null → the same 400), which is why this is
/// a sea-query insert and not an `ActiveModel` (whose `issue_id` cannot be
/// null).
fn bridge_insert_batch(
    batch: &[CreatedBridge],
    project_id: &uuid::Uuid,
    workspace_id: &uuid::Uuid,
    cycle_id: &uuid::Uuid,
) -> sea_orm::sea_query::InsertStatement {
    let mut insert = Query::insert();
    insert
        .into_table(cycle_issues::Entity)
        .columns([
            cycle_issues::Column::Id,
            cycle_issues::Column::CreatedAt,
            cycle_issues::Column::UpdatedAt,
            cycle_issues::Column::CreatedById,
            cycle_issues::Column::UpdatedById,
            cycle_issues::Column::DeletedAt,
            cycle_issues::Column::ProjectId,
            cycle_issues::Column::WorkspaceId,
            cycle_issues::Column::CycleId,
            cycle_issues::Column::IssueId,
        ])
        .on_conflict(OnConflict::new().do_nothing().to_owned());
    for bridge in batch {
        let issue_id: Option<uuid::Uuid> = match &bridge.issue_raw {
            JVal::Null => None,
            _ => Some(bridge.issue_id),
        };
        insert.values_panic([
            bridge.id.into(),
            bridge.created_at.into(),
            bridge.updated_at.into(),
            Option::<uuid::Uuid>::None.into(),
            Option::<uuid::Uuid>::None.into(),
            Option::<chrono::DateTime<chrono::Utc>>::None.into(),
            (*project_id).into(),
            (*workspace_id).into(),
            (*cycle_id).into(),
            issue_id.into(),
        ]);
    }
    insert
}

/// `bulk_update(["cycle_id"])`: re-point the given bridges at `cycle_id`,
/// touching only that column (no `updated_at`/audit).
async fn move_bridges(
    pool: &PgPool,
    bridge_ids: &[uuid::Uuid],
    cycle_id: &uuid::Uuid,
    site: &str,
) -> Result<(), Denial> {
    cycle_issues::Entity::update_many()
        .col_expr(cycle_issues::Column::CycleId, Expr::value(*cycle_id))
        .filter(cycle_issues::Column::Id.is_in(bridge_ids.iter().copied()))
        .exec(&orm(pool))
        .await
        .map(|_| ())
        .map_err(|error| orm_write_error(error, site))
}

/// Python `in` of a `str()` bridge id against the raw `issues` value:
/// list elements (type-strict `==`), dict keys, or string substring.
pub fn raw_contains(issues: &JVal, text: &str) -> bool {
    match issues {
        JVal::Array(items) => items
            .iter()
            .any(|item| matches!(item, JVal::Str(s) if s.eq_str(text))),
        JVal::Object(object) => object.contains_key(text),
        JVal::Str(raw) => raw.contains_str(text),
        _ => false,
    }
}

/// Python `==` between two raw JSON values (for the `set(issues)`
/// dedupe): `True == 1` and `1 == 1.0` in Python, but JSON ints and
/// floats stay distinct here — the only dedupe that matters in practice
/// is string identity, and Python string equality is exact equality.
/// Iterative over an explicit stack: the dedupe runs on RAW values, which
/// may nest to the 9939 cap.
pub fn json_value_eq(left: &JVal, right: &JVal) -> bool {
    fn scalar_eq(left: &JVal, right: &JVal) -> Option<bool> {
        match (left, right) {
            (JVal::Null, JVal::Null) => Some(true),
            (JVal::Bool(a), JVal::Bool(b)) => Some(a == b),
            (JVal::Bool(a), JVal::Num(n)) | (JVal::Num(n), JVal::Bool(a)) => {
                let bit = i64::from(*a);
                Some(
                    n.as_i64().is_some_and(|v| v == bit)
                        || n.as_u64().is_some_and(|v| v == bit as u64)
                        || n.as_f64() == bit as f64,
                )
            }
            (JVal::Num(a), JVal::Num(b)) => Some(
                a.as_i64().zip(b.as_i64()).is_some_and(|(x, y)| x == y)
                    || a.as_u64().zip(b.as_u64()).is_some_and(|(x, y)| x == y)
                    || a.as_f64() == b.as_f64(),
            ),
            (JVal::Str(a), JVal::Str(b)) => Some(a == b),
            (JVal::Array(_), JVal::Array(_)) => None,
            _ => Some(false),
        }
    }
    let mut stack: Vec<(&JVal, &JVal)> = vec![(left, right)];
    while let Some((left, right)) = stack.pop() {
        match scalar_eq(left, right) {
            Some(equal) => {
                if !equal {
                    return false;
                }
            }
            None => {
                let (JVal::Array(a), JVal::Array(b)) = (left, right) else {
                    unreachable!("arrays only")
                };
                if a.len() != b.len() {
                    return false;
                }
                stack.extend(a.iter().zip(b.iter()));
            }
        }
    }
    true
}

/// The coerced issue id for a new raw value (the filter already validated
/// every value: strings parse, ints/bools fold via `UUID(int=...)`, null
/// stays null — but null never reaches the dump, it fails the insert).
pub fn coerce_new_issue_id(value: &JVal) -> Result<uuid::Uuid, Denial> {
    match coerce_issue_candidate(value)? {
        IssueCandidate::Id(id) => Ok(id),
        IssueCandidate::Null => Ok(uuid::Uuid::nil()),
    }
}

/// Python `str()` of a raw id value, for activity payloads that stringify
/// the request value rather than the folded id (`str(new_cycle_id)` in the
/// transfer move entries): strings verbatim, ints/bools in `str()` form
/// (`True`, not `true`).
pub fn raw_id_text(value: &JVal) -> Result<String, Denial> {
    match value {
        JVal::Null => Ok("None".to_owned()),
        // Dirty strings fail validation first (the transfer 400); the move
        // entries only ever stringify validated targets — fail closed.
        JVal::Str(raw) => raw.to_clean_string().ok_or(Denial::ServerError),
        JVal::Bool(true) => Ok("True".to_owned()),
        JVal::Bool(false) => Ok("False".to_owned()),
        JVal::Num(number) => Ok(number.py_string()),
        // Containers never validate as targets either.
        JVal::Array(_) | JVal::Object(_) => Ok(py_repr(value)?
            .to_clean_string()
            .ok_or(Denial::ServerError)?),
    }
}

/// Splice pre-rendered activity objects into the `current_instance` JSON
/// (each entry already carries Python separators).
pub fn activity_raw(entries: &[String]) -> Value {
    let text = format!("[{}]", entries.join(", "));
    serde_json::from_str(&text).unwrap_or(Value::Array(Vec::new()))
}

/// `GET .../cycles/<cycle_id>/cycle-issues/<issue_id>/`
/// (`views/cycle.py:1063-1083`): the bridge `.get` (scoped by workspace
/// slug + project id + cycle id + issue id) rendered WITHOUT the
/// `sub_issues_count` annotation (a bare `.get()` carries none), with the
/// request `fields`/`expand`.
pub async fn get_cycle_issue_inner(
    state: &AppState,
    headers: &HeaderMap,
    slug: &str,
    project_raw: &str,
    cycle_id: &uuid::Uuid,
    issue_id: &uuid::Uuid,
    query: &QueryMap,
) -> Result<Response, Denial> {
    let pre = preamble(state, headers, slug).await?;
    let project_id = rewrite_project_id(&pre.pool, slug, project_raw).await?;
    let workspace_id = pre.workspace_id.ok_or(Denial::Forbidden)?;
    require_gate(
        &pre.pool,
        &workspace_id,
        slug,
        &pre.actor.id,
        &project_id,
        "GET",
        PATH_CYCLE_ISSUE_DETAIL,
    )
    .await?;
    // Gate passed: activate the stored zone now (`TimezoneMixin.initial`
    // runs after permissions; an unknown zone 400s only for survivors).
    let timezone = activate_timezone(pre.actor.timezone.as_deref())?;
    let scope = TenantScope { slug, project_id };
    let stmt = queries::cycle_issue_detail_lookup(&scope, *cycle_id, *issue_id);
    let row = fetch_row(&pre.pool, &stmt, "cycle-issue-detail-get").await?;
    let Some(row) = row else {
        return Err(Denial::NotFound);
    };
    // No annotation: the detail GET omits `sub_issues_count` entirely.
    let detail = BridgeDetail::decode(&row, "cycle-issue-detail-get")?;
    let fields = fields_param(query, "fields");
    let expand = fields_param(query, "expand");
    let value = render_bridge(
        &pre.pool,
        state,
        &detail,
        &timezone,
        fields.as_deref(),
        expand.as_deref(),
    )
    .await?;
    serde_json::to_string(&value)
        .map(json_ok)
        .map_err(|error| db_error(error, "cycle-issue-detail-render"))
}

/// `DELETE .../cycles/<cycle_id>/cycle-issues/<issue_id>/`
/// (`views/cycle.py:1084-1136`): bridge `.get` → soft-delete
/// (+ fan-out) → `issue_activity` → 204. The delete never reads the
/// cycle itself, so a missing cycle name cannot 404 here.
pub async fn remove_cycle_issue_inner(
    state: &AppState,
    headers: &HeaderMap,
    slug: &str,
    project_raw: &str,
    cycle_id: &uuid::Uuid,
    issue_id: &uuid::Uuid,
) -> Result<Response, Denial> {
    let pre = preamble(state, headers, slug).await?;
    let project_id = rewrite_project_id(&pre.pool, slug, project_raw).await?;
    let workspace_id = pre.workspace_id.ok_or(Denial::Forbidden)?;
    require_gate(
        &pre.pool,
        &workspace_id,
        slug,
        &pre.actor.id,
        &project_id,
        "DELETE",
        PATH_CYCLE_ISSUE_DETAIL,
    )
    .await?;
    // Gate passed: activate the stored zone now (`TimezoneMixin.initial`
    // runs after permissions; an unknown zone 400s only for survivors).
    activate_timezone(pre.actor.timezone.as_deref())?;
    let scope = TenantScope { slug, project_id };
    let stmt = queries::cycle_issue_detail_lookup(&scope, *cycle_id, *issue_id);
    let row = fetch_row(&pre.pool, &stmt, "cycle-issue-remove-get").await?;
    let Some(row) = row else {
        return Err(Denial::NotFound);
    };
    let bridge_id = row_uuid(&row, "id", "cycle-issue-remove-get")?;
    // The view never touches `.cycle` (`views/cycle.py:1086-1114`): the
    // activity payload carries URL kwargs only, so a missing or
    // soft-deleted cycle row still 204s (verified live).
    // Instance `delete()`: `deleted_at = now()` then `save()` (whose
    // `auto_now` samples again) plus the CRUM `updated_by`.
    let deleted_at = micros_now();
    let updated_at = micros_now();
    cycle_issues::Entity::update_many()
        .col_expr(cycle_issues::Column::DeletedAt, Expr::value(deleted_at))
        .col_expr(cycle_issues::Column::UpdatedAt, Expr::value(updated_at))
        .col_expr(cycle_issues::Column::UpdatedById, Expr::value(pre.actor.id))
        .filter(cycle_issues::Column::Id.eq(bridge_id))
        .exec(&orm(&pre.pool))
        .await
        .map_err(|error| orm_write_error(error, "cycle-issue-remove-soft"))?;
    enqueue_soft_delete(&pre.pool, "cycleissue", &bridge_id).await;
    let job = pidash_jobs::v1_cycles_modules::publish::cycle_issue_removed_job(
        &cycle_id.to_string(),
        &issue_id.to_string(),
        &pre.actor.id.to_string(),
        &project_id.to_string(),
        micros_now().timestamp(),
    );
    enqueue_best_effort(&pre.pool, &job).await;
    Ok(no_content())
}

// ---------------------------------------------------------------------------
// Archive / unarchive
// ---------------------------------------------------------------------------

/// Map an operation error onto the v1 wire denial for the archive paths.
fn archive_op_denial(error: pidash_services::operations::error::OpError) -> Denial {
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
fn archive_op_actor(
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

/// `POST .../cycles/<pk>/archive/` (`views/cycle.py:765-792`): plain
/// `.get` → completed check (a null `end_date` raises `TypeError` → the
/// generic 500, ported) → stamp `archived_at` (+ the `save()` stamps) →
/// favorite queryset soft-delete → 204.
pub async fn archive_cycle_inner(
    state: &AppState,
    headers: &HeaderMap,
    slug: &str,
    project_raw: &str,
    pk: &uuid::Uuid,
) -> Result<Response, Denial> {
    use pidash_services::operations::authz::ProjectRef;
    use pidash_services::operations::cycle::archive as cycle_archive;

    let pre = preamble(state, headers, slug).await?;
    let deps = state.v1_deps().ok_or(Denial::ServerError)?;
    let op_actor = archive_op_actor(&pre.actor, headers);
    let grant =
        cycle_archive::authorize(&deps, &op_actor, ProjectRef::from_path(slug, project_raw))
            .await
            .map_err(archive_op_denial)?;
    // Gate passed: activate the stored zone now (`TimezoneMixin.initial`
    // runs after permissions; an unknown zone 400s only for survivors).
    activate_timezone(pre.actor.timezone.as_deref())?;
    let grant = cycle_archive::open_with_authz(&deps, grant, *pk)
        .await
        .map_err(archive_op_denial)?;
    cycle_archive::apply(&deps, grant)
        .await
        .map_err(archive_op_denial)?;
    Ok(no_content())
}

/// `DELETE .../archived-cycles/<pk>/unarchive/` (`views/cycle.py:794-802`):
/// plain `.get` (no archived check: unarchiving a live cycle still 204s
/// and bumps `updated_at`) → clear `archived_at` (+ the `save()` stamps) →
/// 204.
pub async fn unarchive_cycle_inner(
    state: &AppState,
    headers: &HeaderMap,
    slug: &str,
    project_raw: &str,
    pk: &uuid::Uuid,
) -> Result<Response, Denial> {
    use pidash_services::operations::authz::ProjectRef;
    use pidash_services::operations::cycle::unarchive as cycle_unarchive;

    let pre = preamble(state, headers, slug).await?;
    let deps = state.v1_deps().ok_or(Denial::ServerError)?;
    let op_actor = archive_op_actor(&pre.actor, headers);
    let grant =
        cycle_unarchive::authorize(&deps, &op_actor, ProjectRef::from_path(slug, project_raw))
            .await
            .map_err(archive_op_denial)?;
    // Gate passed: activate the stored zone now (`TimezoneMixin.initial`
    // runs after permissions; an unknown zone 400s only for survivors).
    activate_timezone(pre.actor.timezone.as_deref())?;
    let grant = cycle_unarchive::open_with_authz(&deps, grant, *pk)
        .await
        .map_err(archive_op_denial)?;
    cycle_unarchive::apply(&deps, grant)
        .await
        .map_err(archive_op_denial)?;
    Ok(no_content())
}

// ---------------------------------------------------------------------------
// Transfer + burndown
// ---------------------------------------------------------------------------

/// Python number typing for the burndown chart: `sum([])` is int `0` while
/// any non-empty float sum is float (the D-27 `ChartValue` precedent).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ChartNumber {
    Int(i64),
    Float(f64),
}

pub fn chart_add(left: ChartNumber, right: ChartNumber) -> ChartNumber {
    match (left, right) {
        (ChartNumber::Int(left), ChartNumber::Int(right)) => ChartNumber::Int(left + right),
        (ChartNumber::Int(left), ChartNumber::Float(right)) => {
            ChartNumber::Float(left as f64 + right)
        }
        (ChartNumber::Float(left), ChartNumber::Int(right)) => {
            ChartNumber::Float(left + right as f64)
        }
        (ChartNumber::Float(left), ChartNumber::Float(right)) => ChartNumber::Float(left + right),
    }
}

pub fn chart_sub(total: ChartNumber, completed: ChartNumber) -> ChartNumber {
    match (total, completed) {
        (ChartNumber::Int(left), ChartNumber::Int(right)) => ChartNumber::Int(left - right),
        (ChartNumber::Int(left), ChartNumber::Float(right)) => {
            ChartNumber::Float(left as f64 - right)
        }
        (ChartNumber::Float(left), ChartNumber::Int(right)) => {
            ChartNumber::Float(left - right as f64)
        }
        (ChartNumber::Float(left), ChartNumber::Float(right)) => ChartNumber::Float(left - right),
    }
}

pub fn chart_number_value(number: ChartNumber) -> Value {
    match number {
        ChartNumber::Int(value) => Value::from(value),
        ChartNumber::Float(value) => serde_json::json!(value),
    }
}

/// `burndown_plot` (`utils/analytics_plot.py:157-264`, cycle branch):
/// cumulative pending per date over the inclusive UTC date range
/// (`(end.date() - start.date()).days + 1` days; empty when either end is
/// missing). `completed` carries one entry per completion in distribution
/// order (date-ascending, physical ties); `None` dates are uncompleted
/// rows, skipped like Python's `is not None` guard. Future dates (past
/// `today`, the UTC day — see the caller) render `null`.
pub fn burndown_chart(
    total: ChartNumber,
    completed: &[(Option<chrono::NaiveDate>, ChartNumber)],
    start: Option<chrono::DateTime<chrono::Utc>>,
    end: Option<chrono::DateTime<chrono::Utc>>,
    today: chrono::NaiveDate,
) -> Value {
    let mut map = serde_json::Map::new();
    let (Some(start), Some(end)) = (start, end) else {
        return Value::Object(map);
    };
    let (start_day, end_day) = (start.date_naive(), end.date_naive());
    let count = (end_day - start_day).num_days() + 1;
    let mut day = start_day;
    for _ in 0..count.max(0) {
        // Python sums left to right from int 0; the accumulator below
        // reproduces the int-until-first-float typing exactly.
        let mut done = ChartNumber::Int(0);
        for (when, value) in completed {
            if let Some(done_day) = when {
                if *done_day <= day {
                    done = chart_add(done, *value);
                }
            }
        }
        let pending = chart_sub(total, done);
        let key = day.to_string();
        if day > today {
            map.insert(key, Value::Null);
        } else {
            map.insert(key, chart_number_value(pending));
        }
        day = day.succ_opt().unwrap_or(day);
    }
    Value::Object(map)
}

/// The burndown scope: `Issue.issue_objects` (live, non-triage,
/// non-archived, project-live, non-draft) bridged live to this cycle in
/// this project/workspace (`analytics_plot.py:171-196`).
fn burndown_col(table: &str, column: &str) -> Expr {
    Expr::col((Alias::new(table), Alias::new(column)))
}

/// Actor-zone truncating date of `completed_at`:
/// `timezone(CAST(<tz> AS text), "i"."completed_at")::date`.
fn burndown_day_expr(actor_tz: &str) -> SimpleExpr {
    let timezone: SimpleExpr = Func::cust(Alias::new("timezone"))
        .args([
            Expr::val(actor_tz).cast_as(Alias::new("text")),
            burndown_col("i", "completed_at").into(),
        ])
        .into();
    timezone.cast_as(Alias::new("date"))
}

/// `estimate_points."value"` cast to double (the estimate math casts the
/// `value` CharField to float; `::double precision` is the same type).
fn burndown_value_expr() -> SimpleExpr {
    burndown_col("ep", "value").cast_as(Alias::new("double precision"))
}

/// Shared `FROM`/`WHERE` of the three burndown reads: outer scope
/// (`"issues" AS "i"`, live bridge in this cycle) plus the tenant
/// scope. The `cycle_id`/`deleted_at` bridge predicates ride in the
/// `WHERE` (the `FROM` they came from was an inner join, so the
/// placement is equivalent).
fn burndown_select(
    slug: &str,
    project_id: &uuid::Uuid,
    cycle_id: &uuid::Uuid,
    with_estimate: bool,
) -> SelectStatement {
    let mut sel = Query::select();
    sel.from_as(Alias::new("issues"), Alias::new("i"));
    sel.join_as(
        JoinType::InnerJoin,
        Alias::new("cycle_issues"),
        Alias::new("ci"),
        burndown_col("ci", "issue_id").equals((Alias::new("i"), Alias::new("id"))),
    );
    sel.join_as(
        JoinType::InnerJoin,
        Alias::new("workspaces"),
        Alias::new("w"),
        burndown_col("w", "id").equals((Alias::new("i"), Alias::new("workspace_id"))),
    );
    sel.join_as(
        JoinType::InnerJoin,
        Alias::new("projects"),
        Alias::new("p"),
        burndown_col("p", "id").equals((Alias::new("i"), Alias::new("project_id"))),
    );
    sel.join_as(
        JoinType::LeftJoin,
        Alias::new("states"),
        Alias::new("st"),
        burndown_col("st", "id").equals((Alias::new("i"), Alias::new("state_id"))),
    );
    if with_estimate {
        sel.join_as(
            JoinType::InnerJoin,
            Alias::new("estimate_points"),
            Alias::new("ep"),
            burndown_col("ep", "id").equals((Alias::new("i"), Alias::new("estimate_point_id"))),
        );
    }
    sel.cond_where(
        Condition::all()
            .add(burndown_col("i", "deleted_at").is_null())
            .add(
                Condition::all()
                    .add(burndown_col("st", "group").eq("triage"))
                    .add(burndown_col("st", "group").is_not_null())
                    .not(),
            )
            .add(burndown_col("i", "archived_at").is_null())
            .add(burndown_col("p", "archived_at").is_null())
            .add(burndown_col("i", "is_draft").not())
            .add(burndown_col("i", "project_id").eq(*project_id))
            .add(burndown_col("w", "slug").eq(slug))
            .add(burndown_col("ci", "cycle_id").eq(*cycle_id))
            .add(burndown_col("ci", "deleted_at").is_null()),
    );
    sel
}

/// Points distribution: one `(date, value)` per estimated issue, date
/// ascending with physical ties (Django's `.order_by("date")` over the
/// `TruncDate`, which renders in the ACTIVE request zone — the actor's,
/// via `TimezoneMixin`, `datetime.py:27-38`). `CAST(... AS FLOAT)` matches
/// Python's `float(value)` (correctly rounded both sides).
pub async fn fetch_burndown_points(
    pool: &PgPool,
    slug: &str,
    project_id: &uuid::Uuid,
    cycle_id: &uuid::Uuid,
    actor_tz: &Tz,
) -> Result<Vec<(Option<chrono::NaiveDate>, ChartNumber)>, Denial> {
    let day = burndown_day_expr(actor_tz.name());
    let mut sel = burndown_select(slug, project_id, cycle_id, true);
    sel.expr_as(day.clone(), Alias::new("d"));
    sel.expr_as(burndown_value_expr(), Alias::new("v"));
    sel.order_by_expr(day, Order::Asc);
    sel.order_by((Alias::new("i"), Alias::new("ctid")), Order::Asc);
    let rows = fetch_rows(pool, &sel, "burndown-points").await?;
    let mut out = Vec::with_capacity(rows.len());
    for row in &rows {
        let day = row_date_opt(row, "d", "burndown-points")?;
        let value = row_f64_opt(row, "v", "burndown-points")?;
        if let Some(number) = value {
            out.push((day, ChartNumber::Float(number)));
        }
    }
    Ok(out)
}

/// Points total: `sum(float(v))` in `Issue.Meta.ordering` order
/// (`-created_at`, carried by the `values_list` — `db/models/issue.py`;
/// NOT the D-27 `ctid` precedent, which is app-path-specific). Empty
/// sums to int `0`, exactly like Python's `sum([])`.
pub async fn fetch_burndown_points_total(
    pool: &PgPool,
    slug: &str,
    project_id: &uuid::Uuid,
    cycle_id: &uuid::Uuid,
) -> Result<ChartNumber, Denial> {
    let mut sel = burndown_select(slug, project_id, cycle_id, true);
    sel.expr_as(burndown_value_expr(), Alias::new("v"));
    sel.order_by((Alias::new("i"), Alias::new("created_at")), Order::Desc);
    let rows = fetch_rows(pool, &sel, "burndown-points-total").await?;
    let mut total = ChartNumber::Int(0);
    let mut seen = false;
    for row in &rows {
        let value = row_f64_opt(row, "v", "burndown-points-total")?;
        if let Some(number) = value {
            total = chart_add(total, ChartNumber::Float(number));
            seen = true;
        }
    }
    if seen {
        Ok(total)
    } else {
        Ok(ChartNumber::Int(0))
    }
}

/// Issues distribution: completed counts per actor-zone date (uncompleted
/// rows excluded — Python fetches the null group but skips it in every
/// sum, so the outcome is identical).
pub async fn fetch_burndown_issues(
    pool: &PgPool,
    slug: &str,
    project_id: &uuid::Uuid,
    cycle_id: &uuid::Uuid,
    actor_tz: &Tz,
) -> Result<Vec<(Option<chrono::NaiveDate>, ChartNumber)>, Denial> {
    let day = burndown_day_expr(actor_tz.name());
    let mut sel = burndown_select(slug, project_id, cycle_id, false);
    sel.expr_as(day.clone(), Alias::new("d"));
    sel.expr_as(
        SimpleExpr::from(Func::count(Expr::col(Asterisk))),
        Alias::new("n"),
    );
    sel.cond_where(burndown_col("i", "completed_at").is_not_null());
    // `GROUP BY "d"` (the output alias), not the day expression: the
    // bound zone repeats per appearance as a distinct parameter, so
    // grouping by the expression copy fails expression matching.
    sel.add_group_by([SimpleExpr::from(Expr::col(Alias::new("d")))]);
    sel.order_by_expr(SimpleExpr::from(Expr::col(Alias::new("d"))), Order::Asc);
    let rows = fetch_rows(pool, &sel, "burndown-issues").await?;
    let mut out = Vec::with_capacity(rows.len());
    for row in &rows {
        let day = row_date_opt(row, "d", "burndown-issues")?;
        let count: i64 = row_i64(row, "n", "burndown-issues")?;
        out.push((day, ChartNumber::Int(count)));
    }
    Ok(out)
}

/// `POST .../cycles/<cycle_id>/transfer-issues/` (view
/// `views/cycle.py:1167-1210` plus `utils/cycle_transfer_issues.py`):
/// new-cycle required, old cycle 404, old-cycle completion gate, target
/// guard (missing target 500s, ended target 400s), source recount
/// (missing 400s), estimate-gated distributions + burndown, snapshot save
/// (no stamps), move the open bridges (`bulk_update(["cycle_id"])`),
/// `issue_activity`, then 200 `{"message": "Success"}`.
pub async fn transfer_cycle_issues_inner(
    state: &AppState,
    headers: &HeaderMap,
    slug: &str,
    project_raw: &str,
    cycle_id: &uuid::Uuid,
    body: &[u8],
) -> Result<Response, Denial> {
    use pidash_db::v1_cycles_modules::cycle_queries as queries;
    use pidash_services::v1_cycles_modules::cycle_queries as shapes;
    let pre = preamble(state, headers, slug).await?;
    let project_id = rewrite_project_id(&pre.pool, slug, project_raw).await?;
    let workspace_id = pre.workspace_id.ok_or(Denial::Forbidden)?;
    require_gate(
        &pre.pool,
        &workspace_id,
        slug,
        &pre.actor.id,
        &project_id,
        "POST",
        PATH_CYCLE_TRANSFER,
    )
    .await?;
    // Gate passed: activate the stored zone now (`TimezoneMixin.initial`
    // runs after permissions; an unknown zone 400s only for survivors).
    let timezone = activate_timezone(pre.actor.timezone.as_deref())?;
    // Raw `request.data` (no serializer): `.get("new_cycle_id", False)`
    // 500s on a non-object body; falsy answers the 400.
    let (raw, files, _) = parse_object_or_500_ct(headers, body)?;
    // An upload here is truthy and dies in the target `pk` filter
    // (`ValidationError` → the valid-detail 400, `P3`/`V14` probes).
    let target_file = files.contains_key("new_cycle_id");
    let new_raw = raw.get("new_cycle_id");
    if !target_file && !new_raw.is_some_and(py_truthy) {
        return Err(Denial::BadError("New Cycle Id is required".to_owned()));
    }
    let file_truthy = JVal::Bool(true);
    let new_raw = new_raw.unwrap_or(&file_truthy);
    let row = fetch_entity_row(
        &pre.pool,
        live_cycle_in_tenant(slug, &project_id, cycle_id)
            .select_only()
            .columns([cycles::Column::Id, cycles::Column::EndDate]),
        "transfer-old-get",
    )
    .await?;
    let Some(row) = row else {
        return Err(Denial::NotFound);
    };
    // `if old_cycle.end_date is not None and old_cycle.end_date > now():`
    // a dateless source transfers freely (the archive asymmetry).
    if let Some(end_date) = row_datetime_opt(&row, "end_date", "transfer-old-get")? {
        if end_date > micros_now() {
            return Err(Denial::BadError(
                "The old cycle is not completed yet".to_owned(),
            ));
        }
    }
    // `transfer_cycle_issues`: the target id coerces like a `pk` lookup
    // (strings parse, ints/bools fold via `UUID(int=...)`, everything else
    // 400s through the `ValidationError` branch).
    if target_file {
        return Err(Denial::BadError("Please provide valid detail".to_owned()));
    }
    let new_cycle_id = match coerce_transfer_target(new_raw)? {
        Some(id) => id,
        None => return Err(Denial::ServerError),
    };
    // The move activity stringifies the RAW request value
    // (`str(new_cycle_id)`), not the folded lookup id: an uppercase UUID
    // stays uppercase, an int/bool renders in `str()` form.
    let new_cycle_text = raw_id_text(new_raw)?;
    // Target lookup + guard (`:59-66`): missing → 500 (ported bug T1),
    // ended → 400, dateless → proceeds.
    let scope = TenantScope { slug, project_id };
    let target = fetch_row(
        &pre.pool,
        &queries::transfer_cycle_lookup(&scope, new_cycle_id),
        "transfer-target",
    )
    .await?;
    let facts = shapes::NewCycleFacts {
        exists: target.is_some(),
        end_epoch_micros: match target {
            Some(ref row) => row_datetime_opt(row, "end_date", "transfer-target")?
                .map(|end| end.timestamp_micros()),
            None => None,
        },
    };
    if let Err(block) = shapes::check_new_cycle(&facts, micros_now().timestamp_micros()) {
        return Err(match block.message() {
            Some(message) => Denial::BadError(message.to_owned()),
            None => Denial::ServerError,
        });
    }
    // Source recount (`:68-143`): missing → the 400 (unreachable past the
    // view's `.get`, but ported).
    let recount = fetch_row(
        &pre.pool,
        &queries::transfer_old_cycle(&scope, *cycle_id),
        "transfer-recount",
    )
    .await?;
    let Some(recount) = recount else {
        return Err(Denial::BadError(
            shapes::TRANSFER_SOURCE_CYCLE_NOT_FOUND_ERROR.to_owned(),
        ));
    };
    let counts = shapes::TransferCounts {
        total: row_i64(&recount, "total_issues", "transfer-recount")?,
        completed: row_i64(&recount, "completed_issues", "transfer-recount")?,
        cancelled: row_i64(&recount, "cancelled_issues", "transfer-recount")?,
        started: row_i64(&recount, "started_issues", "transfer-recount")?,
        unstarted: row_i64(&recount, "unstarted_issues", "transfer-recount")?,
        backlog: row_i64(&recount, "backlog_issues", "transfer-recount")?,
    };
    let start_date = row_datetime_opt(&recount, "start_date", "transfer-recount")?;
    let end_date = row_datetime_opt(&recount, "end_date", "transfer-recount")?;
    // `burndown_plot` compares each chart day against
    // `timezone.now().date()`, which is always the UTC day under
    // `USE_TZ=True` — `TimezoneMixin` activation has no effect on it
    // (`analytics_plot.py:246,260`).
    let today = micros_now().date_naive();
    // Estimate gate (`:153-159`): the EXISTS the snapshot branch reads.
    let estimate_type: bool = fetch_row(
        &pre.pool,
        &queries::transfer_estimate_type(&scope),
        "transfer-estimate-gate",
    )
    .await?
    .is_some();
    // Issue distributions (`:338-410`, always loaded).
    let label_issues = fetch_label_issue_rows(
        &pre.pool,
        slug,
        &project_id,
        cycle_id,
        queries::transfer_distribution(
            &scope,
            *cycle_id,
            queries::Distribution::Label,
            queries::Measure::Issues,
        ),
    )
    .await?;
    let assignee_issues = fetch_assignee_issue_rows(
        &pre.pool,
        slug,
        &project_id,
        cycle_id,
        queries::transfer_distribution(
            &scope,
            *cycle_id,
            queries::Distribution::Assignee,
            queries::Measure::Issues,
        ),
    )
    .await?;
    let issues_burndown =
        fetch_burndown_issues(&pre.pool, slug, &project_id, cycle_id, &timezone).await?;
    let completion_chart = burndown_chart(
        ChartNumber::Int(counts.total),
        &issues_burndown,
        start_date,
        end_date,
        today,
    );
    // Estimate branch (`:164-336`, gated): owned vectors that outlive
    // the snapshot build.
    let label_estimates = if estimate_type {
        fetch_label_estimate_rows(
            &pre.pool,
            slug,
            &project_id,
            cycle_id,
            queries::transfer_distribution(
                &scope,
                *cycle_id,
                queries::Distribution::Label,
                queries::Measure::Estimates,
            ),
        )
        .await?
    } else {
        Vec::new()
    };
    let assignee_estimates = if estimate_type {
        fetch_assignee_estimate_rows(
            &pre.pool,
            slug,
            &project_id,
            cycle_id,
            queries::transfer_distribution(
                &scope,
                *cycle_id,
                queries::Distribution::Assignee,
                queries::Measure::Estimates,
            ),
        )
        .await?
    } else {
        Vec::new()
    };
    let points_chart = if estimate_type {
        let points_burndown =
            fetch_burndown_points(&pre.pool, slug, &project_id, cycle_id, &timezone).await?;
        let points_total =
            fetch_burndown_points_total(&pre.pool, slug, &project_id, cycle_id).await?;
        burndown_chart(points_total, &points_burndown, start_date, end_date, today)
    } else {
        Value::Object(serde_json::Map::new())
    };
    let estimates = if estimate_type {
        Some(shapes::EstimateBranch {
            label_estimates: &label_estimates,
            assignee_estimates: &assignee_estimates,
            completion_chart: points_chart,
        })
    } else {
        None
    };
    let snapshot = shapes::build_progress_snapshot(&shapes::ProgressSnapshotInput {
        counts,
        label_issues: &label_issues,
        assignee_issues: &assignee_issues,
        completion_chart,
        estimates,
    });
    // `current_cycle.save(update_fields=["progress_snapshot"])`: the column
    // alone — `updated_at`/`updated_by` do NOT move.
    cycles::Entity::update_many()
        .col_expr(cycles::Column::ProgressSnapshot, Expr::value(snapshot))
        .filter(cycles::Column::Id.eq(*cycle_id))
        .exec(&orm(&pre.pool))
        .await
        .map_err(|error| orm_write_error(error, "transfer-snapshot"))?;
    // The move (`:437-456`): open-state bridges re-point at the target in
    // `-created_at` select order; `bulk_update(["cycle_id"])` touches only
    // `cycle_id`.
    let moves = fetch_rows(
        &pre.pool,
        &queries::transfer_move_select(&scope, *cycle_id),
        "transfer-moves",
    )
    .await?;
    let mut move_ids: Vec<uuid::Uuid> = Vec::with_capacity(moves.len());
    let mut activity: Vec<pidash_jobs::v1_cycles_modules::publish::CycleMove> =
        Vec::with_capacity(moves.len());
    for row in &moves {
        let bridge_id = row_uuid(row, "id", "transfer-moves")?;
        let issue_id = row_uuid(row, "issue_id", "transfer-moves")?;
        move_ids.push(bridge_id);
        activity.push(pidash_jobs::v1_cycles_modules::publish::CycleMove::new(
            &cycle_id.to_string(),
            &new_cycle_text,
            &issue_id.to_string(),
        ));
    }
    if !move_ids.is_empty() {
        move_bridges(&pre.pool, &move_ids, &new_cycle_id, "transfer-move-update").await?;
    }
    let job = pidash_jobs::v1_cycles_modules::publish::cycle_issues_transferred_job(
        &pre.actor.id.to_string(),
        &project_id.to_string(),
        &activity,
        micros_now().timestamp(),
        &app_origin(state),
    );
    enqueue_best_effort(&pre.pool, &job).await;
    serde_json::to_string(&serde_json::json!({"message": "Success"}))
        .map(json_ok)
        .map_err(|error| db_error(error, "transfer-render"))
}

/// Coerce the raw `new_cycle_id` like the `pk=new_cycle_id` lookup:
/// strings parse as UUIDs, ints/bools fold via `UUID(int=...)`,
/// everything else 400s through the `ValidationError` branch.
pub fn coerce_transfer_target(value: &JVal) -> Result<Option<uuid::Uuid>, Denial> {
    match coerce_issue_candidate(value)? {
        IssueCandidate::Id(id) => Ok(Some(id)),
        IssueCandidate::Null => Err(Denial::BadError(INVALID_DETAIL_BODY_TRIMMED.to_owned())),
    }
}

/// One transfer distribution fetch: label issue rows.
pub async fn fetch_label_issue_rows(
    pool: &PgPool,
    _slug: &str,
    _project_id: &uuid::Uuid,
    _cycle_id: &uuid::Uuid,
    stmt: SelectStatement,
) -> Result<Vec<pidash_services::v1_cycles_modules::cycle_queries::LabelIssueRow>, Denial> {
    use pidash_services::v1_cycles_modules::cycle_queries::LabelIssueRow;
    let rows = fetch_rows(pool, &stmt, "transfer-dist").await?;
    let mut out = Vec::with_capacity(rows.len());
    for row in &rows {
        out.push(LabelIssueRow {
            label_name: row_string_opt(row, "label_name", "transfer-dist")?,
            color: row_string_opt(row, "color", "transfer-dist")?,
            label_id: row_uuid_opt(row, "label_id", "transfer-dist")?.map(|id| id.to_string()),
            total_issues: row_i64(row, "total_issues", "transfer-dist")?,
            completed_issues: row_i64(row, "completed_issues", "transfer-dist")?,
            pending_issues: row_i64(row, "pending_issues", "transfer-dist")?,
        });
    }
    Ok(out)
}

/// One transfer distribution fetch: assignee issue rows.
pub async fn fetch_assignee_issue_rows(
    pool: &PgPool,
    _slug: &str,
    _project_id: &uuid::Uuid,
    _cycle_id: &uuid::Uuid,
    stmt: SelectStatement,
) -> Result<Vec<pidash_services::v1_cycles_modules::cycle_queries::AssigneeIssueRow>, Denial> {
    use pidash_services::v1_cycles_modules::cycle_queries::AssigneeIssueRow;
    let rows = fetch_rows(pool, &stmt, "transfer-dist").await?;
    let mut out = Vec::with_capacity(rows.len());
    for row in &rows {
        out.push(AssigneeIssueRow {
            display_name: row_string_opt(row, "display_name", "transfer-dist")?,
            assignee_id: row_uuid_opt(row, "assignee_id", "transfer-dist")?
                .map(|id| id.to_string()),
            avatar_url: row_string_opt(row, "avatar_url", "transfer-dist")?,
            total_issues: row_i64(row, "total_issues", "transfer-dist")?,
            completed_issues: row_i64(row, "completed_issues", "transfer-dist")?,
            pending_issues: row_i64(row, "pending_issues", "transfer-dist")?,
        });
    }
    Ok(out)
}

/// One transfer distribution fetch: label estimate rows.
pub async fn fetch_label_estimate_rows(
    pool: &PgPool,
    _slug: &str,
    _project_id: &uuid::Uuid,
    _cycle_id: &uuid::Uuid,
    stmt: SelectStatement,
) -> Result<Vec<pidash_services::v1_cycles_modules::cycle_queries::LabelEstimateRow>, Denial> {
    use pidash_services::v1_cycles_modules::cycle_queries::LabelEstimateRow;
    let rows = fetch_rows(pool, &stmt, "transfer-dist").await?;
    let mut out = Vec::with_capacity(rows.len());
    for row in &rows {
        out.push(LabelEstimateRow {
            label_name: row_string_opt(row, "label_name", "transfer-dist")?,
            color: row_string_opt(row, "color", "transfer-dist")?,
            label_id: row_uuid_opt(row, "label_id", "transfer-dist")?.map(|id| id.to_string()),
            total_estimates: row_f64_opt(row, "total_estimates", "transfer-dist")?,
            completed_estimates: row_f64_opt(row, "completed_estimates", "transfer-dist")?,
            pending_estimates: row_f64_opt(row, "pending_estimates", "transfer-dist")?,
        });
    }
    Ok(out)
}

/// One transfer distribution fetch: assignee estimate rows.
pub async fn fetch_assignee_estimate_rows(
    pool: &PgPool,
    _slug: &str,
    _project_id: &uuid::Uuid,
    _cycle_id: &uuid::Uuid,
    stmt: SelectStatement,
) -> Result<Vec<pidash_services::v1_cycles_modules::cycle_queries::AssigneeEstimateRow>, Denial> {
    use pidash_services::v1_cycles_modules::cycle_queries::AssigneeEstimateRow;
    let rows = fetch_rows(pool, &stmt, "transfer-dist").await?;
    let mut out = Vec::with_capacity(rows.len());
    for row in &rows {
        out.push(AssigneeEstimateRow {
            display_name: row_string_opt(row, "display_name", "transfer-dist")?,
            assignee_id: row_uuid_opt(row, "assignee_id", "transfer-dist")?
                .map(|id| id.to_string()),
            avatar_url: row_string_opt(row, "avatar_url", "transfer-dist")?,
            total_estimates: row_f64_opt(row, "total_estimates", "transfer-dist")?,
            completed_estimates: row_f64_opt(row, "completed_estimates", "transfer-dist")?,
            pending_estimates: row_f64_opt(row, "pending_estimates", "transfer-dist")?,
        });
    }
    Ok(out)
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
/// Django routes every cycle path param through its `<uuid:...>` converter
/// (`apps/api/pi_dash/api/urls/cycle.py`), whose regex is lowercase-hyphenated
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

/// `GET .../cycles/`.
pub async fn list_cycles(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((slug, project_id)): Path<(String, String)>,
    AxumQuery(query): AxumQuery<QueryMap>,
) -> Response {
    match list_cycles_inner(&state, &headers, &slug, &project_id, &query).await {
        Ok(response) => response,
        Err(denial) => denial.into_response(),
    }
}

/// `POST .../cycles/`.
pub async fn create_cycle(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((slug, project_id)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    match create_cycle_inner(&state, &headers, &slug, &project_id, &body).await {
        Ok(response) => response,
        Err(denial) => denial.into_response(),
    }
}

/// `GET .../cycles/<pk>/`.
pub async fn retrieve_cycle(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Path((slug, project_id, pk)): Path<(String, String, String)>,
    AxumQuery(query): AxumQuery<QueryMap>,
) -> Response {
    let Ok(pk) = path_uuid(&pk) else {
        return proxy_through(state, method, uri, headers, Bytes::new()).await;
    };
    match retrieve_cycle_inner(&state, &headers, &slug, &project_id, &pk, &query).await {
        Ok(response) => response,
        Err(denial) => denial.into_response(),
    }
}

/// `PATCH .../cycles/<pk>/`.
pub async fn patch_cycle(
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
    match patch_cycle_inner(&state, &headers, &slug, &project_id, &pk, &body).await {
        Ok(response) => response,
        Err(denial) => denial.into_response(),
    }
}

/// `DELETE .../cycles/<pk>/`.
pub async fn delete_cycle(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Path((slug, project_id, pk)): Path<(String, String, String)>,
) -> Response {
    let Ok(pk) = path_uuid(&pk) else {
        return proxy_through(state, method, uri, headers, Bytes::new()).await;
    };
    match delete_cycle_inner(&state, &headers, &slug, &project_id, &pk).await {
        Ok(response) => response,
        Err(denial) => denial.into_response(),
    }
}

/// `GET .../cycles/<cycle_id>/cycle-issues/`.
pub async fn list_cycle_issues(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Path((slug, project_id, cycle_id)): Path<(String, String, String)>,
    AxumQuery(query): AxumQuery<QueryMap>,
) -> Response {
    let Ok(cycle_id) = path_uuid(&cycle_id) else {
        return proxy_through(state, method, uri, headers, Bytes::new()).await;
    };
    match list_cycle_issues_inner(&state, &headers, &slug, &project_id, &cycle_id, &query).await {
        Ok(response) => response,
        Err(denial) => denial.into_response(),
    }
}

/// `POST .../cycles/<cycle_id>/cycle-issues/`.
pub async fn add_cycle_issues(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Path((slug, project_id, cycle_id)): Path<(String, String, String)>,
    body: Bytes,
) -> Response {
    let Ok(cycle_id) = path_uuid(&cycle_id) else {
        return proxy_through(state, method, uri, headers, body).await;
    };
    match add_cycle_issues_inner(&state, &headers, &slug, &project_id, &cycle_id, &body).await {
        Ok(response) => response,
        Err(denial) => denial.into_response(),
    }
}

/// `GET .../cycles/<cycle_id>/cycle-issues/<issue_id>/`.
pub async fn get_cycle_issue(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Path((slug, project_id, cycle_id, issue_id)): Path<(String, String, String, String)>,
    AxumQuery(query): AxumQuery<QueryMap>,
) -> Response {
    let (Ok(cycle_id), Ok(issue_id)) = (path_uuid(&cycle_id), path_uuid(&issue_id)) else {
        return proxy_through(state, method, uri, headers, Bytes::new()).await;
    };
    match get_cycle_issue_inner(
        &state,
        &headers,
        &slug,
        &project_id,
        &cycle_id,
        &issue_id,
        &query,
    )
    .await
    {
        Ok(response) => response,
        Err(denial) => denial.into_response(),
    }
}

/// `DELETE .../cycles/<cycle_id>/cycle-issues/<issue_id>/`.
pub async fn remove_cycle_issue(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Path((slug, project_id, cycle_id, issue_id)): Path<(String, String, String, String)>,
) -> Response {
    let (Ok(cycle_id), Ok(issue_id)) = (path_uuid(&cycle_id), path_uuid(&issue_id)) else {
        return proxy_through(state, method, uri, headers, Bytes::new()).await;
    };
    match remove_cycle_issue_inner(&state, &headers, &slug, &project_id, &cycle_id, &issue_id).await
    {
        Ok(response) => response,
        Err(denial) => denial.into_response(),
    }
}

/// `POST .../cycles/<cycle_id>/transfer-issues/`.
pub async fn transfer_cycle_issues(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Path((slug, project_id, cycle_id)): Path<(String, String, String)>,
    body: Bytes,
) -> Response {
    let Ok(cycle_id) = path_uuid(&cycle_id) else {
        return proxy_through(state, method, uri, headers, body).await;
    };
    match transfer_cycle_issues_inner(&state, &headers, &slug, &project_id, &cycle_id, &body).await
    {
        Ok(response) => response,
        Err(denial) => denial.into_response(),
    }
}

/// `POST .../cycles/<pk>/archive/`.
pub async fn archive_cycle(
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
    match archive_cycle_inner(&state, &headers, &slug, &project_id, &pk).await {
        Ok(response) => response,
        Err(denial) => denial.into_response(),
    }
}

/// `GET .../archived-cycles/`.
pub async fn list_archived_cycles(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((slug, project_id)): Path<(String, String)>,
    AxumQuery(query): AxumQuery<QueryMap>,
) -> Response {
    match list_archived_cycles_inner(&state, &headers, &slug, &project_id, &query).await {
        Ok(response) => response,
        Err(denial) => denial.into_response(),
    }
}

/// `DELETE .../archived-cycles/<pk>/unarchive/`.
pub async fn unarchive_cycle(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Path((slug, project_id, pk)): Path<(String, String, String)>,
) -> Response {
    let Ok(pk) = path_uuid(&pk) else {
        return proxy_through(state, method, uri, headers, Bytes::new()).await;
    };
    match unarchive_cycle_inner(&state, &headers, &slug, &project_id, &pk).await {
        Ok(response) => response,
        Err(denial) => denial.into_response(),
    }
}

/// The eight cycle paths (`api/urls/cycle.py:16-57`), each with
/// `owned()` cutover: owned methods serve from Rust, the rest proxy to
/// Django.
pub fn routes() -> axum::Router<AppState> {
    use axum::routing::{delete, get, post};
    axum::Router::new()
        .route(
            "/api/v1/workspaces/{slug}/projects/{project_id}/cycles/",
            owned_list(get(list_cycles).post(create_cycle)),
        )
        .route(
            "/api/v1/workspaces/{slug}/projects/{project_id}/cycles/{pk}/",
            owned_detail(get(retrieve_cycle).patch(patch_cycle).delete(delete_cycle)),
        )
        .route(
            "/api/v1/workspaces/{slug}/projects/{project_id}/cycles/{cycle_id}/cycle-issues/",
            owned_issue_list(get(list_cycle_issues).post(add_cycle_issues)),
        )
        .route(
            "/api/v1/workspaces/{slug}/projects/{project_id}/cycles/{cycle_id}/cycle-issues/{issue_id}/",
            owned_issue_detail(get(get_cycle_issue).delete(remove_cycle_issue)),
        )
        .route(
            "/api/v1/workspaces/{slug}/projects/{project_id}/cycles/{cycle_id}/transfer-issues/",
            owned_transfer(post(transfer_cycle_issues)),
        )
        .route(
            "/api/v1/workspaces/{slug}/projects/{project_id}/cycles/{pk}/archive/",
            owned_archive(post(archive_cycle)),
        )
        .route(
            "/api/v1/workspaces/{slug}/projects/{project_id}/archived-cycles/",
            owned_archived_list(get(list_archived_cycles)),
        )
        .route(
            "/api/v1/workspaces/{slug}/projects/{project_id}/archived-cycles/{pk}/unarchive/",
            owned_unarchive(delete(unarchive_cycle)),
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

    /// FX-CYCMOD-08 route table: the 8 cycle paths, owned methods only
    /// (anonymous callers 401 at the Rust auth layer, never a proxy 502).
    #[tokio::test]
    async fn owned_methods_answer_401_anonymous() {
        let pid = "11111111-1111-1111-1111-111111111111";
        let cid = "22222222-2222-2222-2222-222222222222";
        let iid = "33333333-3333-3333-3333-333333333333";
        let base = |suffix: &str| format!("/api/v1/workspaces/acme/projects/{pid}/{suffix}");
        for (method, uri) in [
            ("GET", base("cycles/")),
            ("POST", base("cycles/")),
            ("GET", base(&format!("cycles/{cid}/"))),
            ("PATCH", base(&format!("cycles/{cid}/"))),
            ("DELETE", base(&format!("cycles/{cid}/"))),
            ("GET", base(&format!("cycles/{cid}/cycle-issues/"))),
            ("POST", base(&format!("cycles/{cid}/cycle-issues/"))),
            ("GET", base(&format!("cycles/{cid}/cycle-issues/{iid}/"))),
            ("DELETE", base(&format!("cycles/{cid}/cycle-issues/{iid}/"))),
            ("POST", base(&format!("cycles/{cid}/transfer-issues/"))),
            ("POST", base(&format!("cycles/{cid}/archive/"))),
            ("GET", base("archived-cycles/")),
            ("DELETE", base(&format!("archived-cycles/{cid}/unarchive/"))),
        ] {
            assert_eq!(
                status(method, &uri).await,
                StatusCode::UNAUTHORIZED,
                "{method} {uri}"
            );
        }
    }

    /// Unowned methods proxy to Django (502 fail-closed with the test
    /// edge): PUT/PATCH anywhere unowned, POST on detail paths, GET on
    /// write-only paths.
    #[tokio::test]
    async fn unowned_methods_proxy() {
        let pid = "11111111-1111-1111-1111-111111111111";
        let cid = "22222222-2222-2222-2222-222222222222";
        let iid = "33333333-3333-3333-3333-333333333333";
        for (method, uri) in [
            (
                "PUT",
                format!("/api/v1/workspaces/acme/projects/{pid}/cycles/"),
            ),
            (
                "POST",
                format!("/api/v1/workspaces/acme/projects/{pid}/cycles/{cid}/"),
            ),
            (
                "PUT",
                format!("/api/v1/workspaces/acme/projects/{pid}/cycles/{cid}/cycle-issues/"),
            ),
            (
                "PATCH",
                format!("/api/v1/workspaces/acme/projects/{pid}/cycles/{cid}/cycle-issues/{iid}/"),
            ),
            (
                "GET",
                format!("/api/v1/workspaces/acme/projects/{pid}/cycles/{cid}/transfer-issues/"),
            ),
            (
                "GET",
                format!("/api/v1/workspaces/acme/projects/{pid}/cycles/{cid}/archive/"),
            ),
            (
                "POST",
                format!("/api/v1/workspaces/acme/projects/{pid}/archived-cycles/"),
            ),
            (
                "GET",
                format!("/api/v1/workspaces/acme/projects/{pid}/archived-cycles/{cid}/unarchive/"),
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
                format!("/api/v1/workspaces/acme/projects/{pid}/cycles/not-a-uuid/"),
            ),
            (
                "PATCH",
                format!("/api/v1/workspaces/acme/projects/{pid}/cycles/not-a-uuid/"),
            ),
            (
                "DELETE",
                format!("/api/v1/workspaces/acme/projects/{pid}/cycles/not-a-uuid/"),
            ),
            (
                "GET",
                format!("/api/v1/workspaces/acme/projects/{pid}/cycles/not-a-uuid/cycle-issues/"),
            ),
            (
                "POST",
                format!("/api/v1/workspaces/acme/projects/{pid}/cycles/not-a-uuid/cycle-issues/"),
            ),
            (
                "GET",
                format!("/api/v1/workspaces/acme/projects/{pid}/cycles/22222222-2222-2222-2222-222222222222/cycle-issues/not-a-uuid/"),
            ),
            (
                "DELETE",
                format!("/api/v1/workspaces/acme/projects/{pid}/cycles/22222222-2222-2222-2222-222222222222/cycle-issues/not-a-uuid/"),
            ),
            (
                "POST",
                format!("/api/v1/workspaces/acme/projects/{pid}/cycles/not-a-uuid/transfer-issues/"),
            ),
            (
                "POST",
                format!("/api/v1/workspaces/acme/projects/{pid}/cycles/not-a-uuid/archive/"),
            ),
            (
                "DELETE",
                format!("/api/v1/workspaces/acme/projects/{pid}/archived-cycles/not-a-uuid/unarchive/"),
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
            Denial::BadError("Work items are required".to_owned()).status_and_body(),
            (
                StatusCode::BAD_REQUEST,
                r#"{"error":"Work items are required"}"#.to_owned()
            )
        );
    }

    #[test]
    fn parse_body_shapes() {
        assert!(parse_body(b"").expect("empty").is_empty());
        let map = parse_body(br#"{"name":"x"}"#).expect("object");
        assert!(map
            .get("name")
            .is_some_and(|value| matches!(value, JVal::Str(text) if text.eq_str("x"))));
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

    /// F-N1: quote-breakout payloads stay inside the identifier — the
    /// `pg_sleep` timing probe (200/2.04s) now 500s on the unknown column.
    /// PIDASHCONV-522 renders through sea-query identifiers (which double
    /// `"`), so this pins the final SQL, not the resolver string.
    #[test]
    fn order_by_injection_escaped() {
        use sea_query::PostgresQueryBuilder;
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
            let order = resolve_cycle_issue_order(Some(raw));
            let sql = pidash_db::v1_cycles_modules::cycle_queries::cycle_issue_list_get(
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

    /// F-N2: the serializer-free create path 500s on non-object bodies
    /// (`.get` on `request.data`); malformed JSON stays the DRF ParseError.
    #[test]
    fn raw_object_parse_shapes() {
        assert!(parse_object_or_500(b"").expect("empty").is_empty());
        for raw in [b"[]".as_slice(), b"null", b"\"x\"", b"5", b"true"] {
            match parse_object_or_500(raw).expect_err("non-object 500s") {
                Denial::ServerError => {}
                denial => panic!("{raw:?}: expected 500, got {denial:?}"),
            }
        }
        match parse_object_or_500(b"{bad").expect_err("malformed") {
            // Tier 3 since PIDASHCONV-1555: serde's text, not CPython's.
            Denial::BadDetail(message) => assert!(
                message.starts_with("JSON parse error - ") && message.len() > 19,
                "envelope + serde text, got {message:?}"
            ),
            denial => panic!("expected BadDetail, got {denial:?}"),
        }
    }

    /// Negotiated JSON text (PIDASHCONV-693): CL>0 with empty decoded
    /// text is the EOF `ParseError`, never `{}` (raw `parse_body(b"")`
    /// keeps the empty shortcut — that is the CL:0 path).
    #[test]
    fn negotiated_json_text_empty_is_eof() {
        match parse_body_value_text_spans(b"", &[]).expect_err("decoded-empty 400s") {
            // Tier 3 since PIDASHCONV-1555: serde's EOF text, not CPython's.
            Denial::BadDetail(message) => assert!(
                message.starts_with("JSON parse error - ") && message.len() > 19,
                "envelope + serde text, got {message:?}"
            ),
            denial => panic!("expected BadDetail, got {denial:?}"),
        }
    }

    /// F-N3: the completed gate runs Python `in` on the raw JSON value —
    /// dict keys, list membership, string substring (a hit 500s on the
    /// narrowing `.get`); `in` on null/number/bool raises → 500.
    #[test]
    fn completed_gate_shapes() {
        const GATE: &str = "The Cycle has already been completed so it cannot be edited";
        fn gate_value(raw: &[u8]) -> JVal {
            parse_body_value(raw).expect("gate value")
        }
        assert!(completed_gate(&gate_value(br#"{"sort_order": 1}"#)).is_ok());
        for raw in [
            br#"{}"#.as_slice(),
            br#"{"name": "x"}"#,
            br#"["x"]"#,
            br#"[["sort_order"]]"#,
        ] {
            let value = gate_value(raw);
            match completed_gate(&value).expect_err("gate rejects") {
                Denial::BadError(message) => assert_eq!(message, GATE),
                denial => panic!("{raw:?}: expected gate 400, got {denial:?}"),
            }
        }
        for raw in [
            br#"["sort_order"]"#.as_slice(),
            br#"["sort_order", 0]"#,
            br#""sort_order""#,
            br#""xxsort_orderxx""#,
            br#"null"#,
            br#"5"#,
            br#"5.5"#,
            br#"true"#,
        ] {
            let value = gate_value(raw);
            assert!(
                matches!(completed_gate(&value), Err(Denial::ServerError)),
                "{raw:?}: expected 500"
            );
        }
        match completed_gate(&gate_value(br#""x""#)).expect_err("miss rejects") {
            Denial::BadError(message) => assert_eq!(message, GATE),
            denial => panic!("expected gate 400, got {denial:?}"),
        }
    }

    /// F-N5: project-midnight UTC parity with pytz `localize(midnight)`
    /// (`is_dst=False` default): folds take the late side, gaps the
    /// pre-transition offset, pytz never raises. Oracle pytz 2026.4 over
    /// every fold/gap midnight 1990-2035 across `common_timezones` (1126
    /// rows, 0 mismatches); this table pins the review cases plus a
    /// stratified sample (the old pytz 2024.1 disagreed on 20 rows where
    /// its tzdata predates IANA revisions — Asuncion permanent -03,
    /// Mongolia 1990s; Django now pins pytz 2025.2, PDASHOSS01-331).
    #[test]
    fn project_midnight_pytz_parity() {
        for (zone, day, expected) in [
            (
                "America/Santiago",
                "2023-09-03",
                "2023-09-03T04:00:00+00:00",
            ), // gap
            (
                "America/Scoresbysund",
                "2023-10-29",
                "2023-10-29T01:00:00+00:00",
            ), // fold
            ("Africa/Tunis", "1990-09-30", "1990-09-29T23:00:00+00:00"), // fold
            (
                "America/Goose_Bay",
                "1990-10-28",
                "1990-10-28T04:00:00+00:00",
            ), // fold
            (
                "America/Goose_Bay",
                "1991-10-27",
                "1991-10-27T04:00:00+00:00",
            ), // fold
            (
                "America/Goose_Bay",
                "1992-10-25",
                "1992-10-25T04:00:00+00:00",
            ), // fold
            (
                "America/Goose_Bay",
                "1993-10-31",
                "1993-10-31T04:00:00+00:00",
            ), // fold
            (
                "America/Goose_Bay",
                "1994-10-30",
                "1994-10-30T04:00:00+00:00",
            ), // fold
            (
                "America/Goose_Bay",
                "1995-10-29",
                "1995-10-29T04:00:00+00:00",
            ), // fold
            (
                "America/Goose_Bay",
                "1996-10-27",
                "1996-10-27T04:00:00+00:00",
            ), // fold
            (
                "America/Goose_Bay",
                "1997-10-26",
                "1997-10-26T04:00:00+00:00",
            ), // fold
            ("Africa/Cairo", "1995-04-28", "1995-04-27T22:00:00+00:00"), // gap
            ("Africa/Cairo", "1996-04-26", "1996-04-25T22:00:00+00:00"), // gap
            ("Africa/Cairo", "1997-04-25", "1997-04-24T22:00:00+00:00"), // gap
            ("Africa/Cairo", "1998-04-24", "1998-04-23T22:00:00+00:00"), // gap
            ("Africa/Cairo", "1999-04-30", "1999-04-29T22:00:00+00:00"), // gap
            ("Africa/Cairo", "2000-04-28", "2000-04-27T22:00:00+00:00"), // gap
            ("Africa/Cairo", "2001-04-27", "2001-04-26T22:00:00+00:00"), // gap
            ("Africa/Cairo", "2002-04-26", "2002-04-25T22:00:00+00:00"), // gap
            ("Africa/Cairo", "2003-04-25", "2003-04-24T22:00:00+00:00"), // gap
            ("Pacific/Apia", "2010-09-26", "2010-09-26T11:00:00+00:00"), // gap
            ("Asia/Gaza", "1990-03-25", "1990-03-24T22:00:00+00:00"),    // gap
            ("America/Havana", "1990-04-01", "1990-04-01T05:00:00+00:00"), // gap
            ("Atlantic/Azores", "1990-03-25", "1990-03-25T01:00:00+00:00"), // gap
            ("Africa/Cairo", "2004-04-30", "2004-04-29T22:00:00+00:00"), // gap
            (
                "America/Asuncion",
                "1990-10-01",
                "1990-10-01T04:00:00+00:00",
            ), // gap
            ("Asia/Beirut", "1990-05-01", "1990-04-30T22:00:00+00:00"),  // gap
            ("Asia/Choibalsan", "1990-03-25", "1990-03-24T16:00:00+00:00"), // gap (tzdata-revised Mongolia; new-pytz-verified)
        ] {
            let tz: chrono_tz::Tz = zone.parse().expect("zone");
            let date: chrono::NaiveDate = day.parse().expect("day");
            let got = project_midnight_utc(&tz, &date).expect("never raises");
            assert_eq!(
                got.to_rfc3339_opts(chrono::SecondsFormat::Secs, false),
                expected,
                "{zone} {day}"
            );
        }
    }

    #[test]
    fn python_repr_echoes() {
        fn rendered(raw: &[u8]) -> String {
            let value = parse_body_value(raw).expect("echo value");
            py_repr(&value)
                .expect("shallow")
                .to_clean_string()
                .expect("clean echo")
        }
        assert_eq!(rendered(b"null"), "None");
        assert_eq!(rendered(b"true"), "True");
        assert_eq!(rendered(b"5"), "5");
        assert_eq!(rendered(b"1.5"), "1.5");
        assert_eq!(rendered(br#"["a"]"#), "['a']");
        assert_eq!(rendered(b"[]"), "[]");
        assert_eq!(rendered(br#"{"a": 1}"#), "{'a': 1}");
        assert_eq!(
            rendered(b"1361129467683753853853498429727072845824"),
            "1361129467683753853853498429727072845824"
        );
        // True `repr()` quoting: `'`-only strings take double quotes,
        // controls take `\xXX`, astral stays verbatim (all verified live).
        assert_eq!(rendered(br#"["a'b"]"#), "[\"a'b\"]");
        assert_eq!(rendered(br#"["a'b\"c"]"#), "['a\\'b\"c']");
        assert_eq!(rendered(b"[\"\\u0001\"]"), "['\\x01']");
        assert_eq!(rendered(r#"["é"]"#.as_bytes()), "['é']");
        // Tier 3 since PIDASHCONV-1555: lone surrogates are a 400 at
        // parse now (were accepted, with repr-escape / renderer-crash
        // arms downstream).
        for raw in [b"[\"\\ud800\"]".as_slice(), b"\"\\ud800\""] {
            assert!(
                matches!(
                    parse_body_value(raw),
                    Err(Denial::BadDetail(message))
                        if message.starts_with("JSON parse error - ")
                ),
                "{raw:?}: surrogate JSON 400s"
            );
        }
    }

    #[test]
    fn char_coercion_edges() {
        fn jstr(text: &str) -> JVal {
            JVal::Str(JStr::from_text(text))
        }
        // Required.
        assert_eq!(
            coerce_char(None, false, false, Some(255))
                .expect_err("required")
                .body,
            r#"["This field is required."]"#
        );
        // Blank.
        assert_eq!(
            coerce_char(Some(&jstr("   ")), false, false, Some(255))
                .expect_err("blank")
                .body,
            r#"["This field may not be blank."]"#
        );
        // Blank allowed collapses to "".
        assert_eq!(
            coerce_char(Some(&jstr("  ")), true, false, None).expect("blank-ok"),
            Some(String::new())
        );
        // Numbers stringify; bools fail. `-0` folds to `0` (`int()`
        // canonicalizes the only non-canonical int spelling).
        assert_eq!(
            coerce_char(
                Some(&JVal::Num(JNum::int("-0".to_owned()))),
                false,
                false,
                Some(255)
            )
            .expect("minus zero")
            .as_deref(),
            Some("0")
        );
        assert_eq!(
            coerce_char(
                Some(&JVal::Num(JNum::int("123".to_owned()))),
                false,
                false,
                Some(255)
            )
            .expect("int"),
            Some("123".to_owned())
        );
        assert_eq!(
            coerce_char(Some(&JVal::Bool(true)), false, false, Some(255))
                .expect_err("bool")
                .body,
            r#"["Not a valid string."]"#
        );
        // Max length counts chars.
        assert_eq!(
            coerce_char(Some(&jstr(&"n".repeat(256))), false, false, Some(255))
                .expect_err("long")
                .body,
            r#"["Ensure this field has no more than 255 characters."]"#
        );
        // Values strip; max_length counts the stripped value.
        assert_eq!(
            coerce_char(Some(&jstr("  ENG  ")), false, false, Some(12)).expect("trim"),
            Some("ENG".to_owned())
        );
        assert_eq!(
            coerce_char(
                Some(&jstr(&format!("  {}  ", "n".repeat(255)))),
                false,
                false,
                Some(255)
            )
            .expect("trimmed-fits"),
            Some("n".repeat(255))
        );
        // Embedded null chars fail (model validator via ModelSerializer).
        assert_eq!(
            coerce_char(Some(&jstr("a\u{0}b")), false, false, Some(255))
                .expect_err("null-char")
                .body,
            r#"["Null characters are not allowed."]"#
        );
        // Tier 3 since PIDASHCONV-1555: lone surrogates are a 400 at
        // parse now (were validator 400s after an accepting parse).
        let long_dirty = format!("\"{}\\ud800\"", "n".repeat(300));
        for raw in [b"\"\\ud800\"".as_slice(), long_dirty.as_bytes()] {
            assert!(
                matches!(
                    parse_body_value(raw),
                    Err(Denial::BadDetail(message))
                        if message.starts_with("JSON parse error - ")
                ),
                "{raw:?}: surrogate JSON 400s"
            );
        }
    }

    #[test]
    fn choice_coercion_echoes_python() {
        let choices = ["planned", "in-progress"];
        assert_eq!(
            coerce_choice(
                Some(&JVal::Array(vec![JVal::Str(JStr::from_text("a"))])),
                &choices
            )
            .expect("shallow")
            .expect_err("list")
            .body,
            r#"["\"['a']\" is not a valid choice."]"#
        );
        assert_eq!(
            coerce_choice(Some(&JVal::Bool(true)), &choices)
                .expect("shallow")
                .expect_err("bool")
                .body,
            r#"["\"True\" is not a valid choice."]"#
        );
        assert_eq!(
            coerce_choice(Some(&JVal::Null), &choices)
                .expect("shallow")
                .expect_err("null")
                .body,
            r#"["This field may not be null."]"#
        );
        assert_eq!(
            coerce_choice(Some(&JVal::Str(JStr::from_text("planned"))), &choices)
                .expect("shallow")
                .expect("ok"),
            Some("planned".to_owned())
        );
        // Tier 3 since PIDASHCONV-1555: lone surrogates are a 400 at
        // parse now (were renderer-crash 500s top-level and repr-escaped
        // 400s nested).
        for raw in [b"\"\\ud800\"".as_slice(), b"[\"\\ud800\"]"] {
            assert!(
                matches!(
                    parse_body_value(raw),
                    Err(Denial::BadDetail(message))
                        if message.starts_with("JSON parse error - ")
                ),
                "{raw:?}: surrogate JSON 400s"
            );
        }
    }

    #[test]
    fn timezone_membership_is_exact() {
        // The embedded `pytz.common_timezones` (433 entries, oracle dump):
        // exact-match membership, case-sensitive.
        assert_eq!(PYTZ_COMMON_TIMEZONES.len(), 433);
        for zone in ["UTC", "America/New_York", "US/Eastern", "Asia/Kathmandu"] {
            assert!(
                PYTZ_COMMON_TIMEZONES.contains(&zone),
                "{zone} should be a valid choice"
            );
        }
        for zone in ["Etc/UTC", "EST", "utc", "Mars/Olympus"] {
            assert!(
                !PYTZ_COMMON_TIMEZONES.contains(&zone),
                "{zone} should be an invalid choice"
            );
        }
        assert_eq!(
            coerce_choice(
                Some(&JVal::Str(JStr::from_text("Etc/UTC"))),
                PYTZ_COMMON_TIMEZONES
            )
            .expect("shallow")
            .expect_err("invalid-choice")
            .body,
            r#"["\"Etc/UTC\" is not a valid choice."]"#
        );
    }

    #[test]
    fn pk_coercion_edges() {
        // Bool is the only incorrect_type.
        assert_eq!(
            coerce_pk_value(&JVal::Bool(true), true)
                .expect("shallow")
                .expect_err("bool")
                .body,
            r#"["Incorrect type. Expected pk value, received bool."]"#
        );
        // Empty string is None when nulls are allowed (owned_by), the null
        // error otherwise.
        assert_eq!(
            coerce_pk_value(&JVal::Str(JStr::from_text("")), true)
                .expect("shallow")
                .expect("owned-by-empty"),
            PkValue::Null
        );
        assert_eq!(
            coerce_pk_value(&JVal::Str(JStr::from_text("")), false)
                .expect("shallow")
                .expect_err("no-null")
                .body,
            r#"["This field may not be null."]"#
        );
        // Curly quotes on invalid UUIDs.
        assert_eq!(
            coerce_pk_value(&JVal::Str(JStr::from_text("not-a-uuid")), true)
                .expect("shallow")
                .expect_err("bad-uuid")
                .body,
            "[\"\u{201c}not-a-uuid\u{201d} is not a valid UUID.\"]"
        );
        assert_eq!(
            coerce_pk_value(&JVal::Array(Vec::new()), true)
                .expect("shallow")
                .expect_err("list")
                .body,
            "[\"\u{201c}[]\u{201d} is not a valid UUID.\"]"
        );
        // Ints coerce via UUID(int=...).
        assert_eq!(
            coerce_pk_value(&JVal::Num(JNum::int("5".to_owned())), true)
                .expect("shallow")
                .expect("int"),
            PkValue::Id(uuid::Uuid::from_u128(5))
        );
        assert!(
            coerce_pk_value(&JVal::Num(JNum::int("-5".to_owned())), true)
                .expect("shallow")
                .is_err()
        );
        // Floats always fail.
        assert!(
            coerce_pk_value(&JVal::Num(JNum::float("1.5".to_owned())), true)
                .expect("shallow")
                .is_err()
        );
        // Valid UUIDs pass through.
        let id = uuid::Uuid::parse_str("11111111-1111-1111-1111-111111111111").expect("uuid");
        assert_eq!(
            coerce_pk_value(&JVal::Str(JStr::from_text(&id.to_string())), true)
                .expect("shallow")
                .expect("uuid"),
            PkValue::Id(id)
        );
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
    fn iso8601_literal_fallback() {
        // PIDASHCONV-773: DRF `to_internal_value` falls through to
        // `strptime(value, 'iso-8601')` when `parse_datetime` returns None;
        // the literal matches case-insensitively and yields naive
        // 1900-01-01 in the request zone (probed live both backends).
        let utc: chrono_tz::Tz = "UTC".parse().expect("utc");
        for text in [
            "iso-8601", "ISO-8601", "Iso-8601", "iSo-8601", "isO-8601", "ISo-8601", "IsO-8601",
            "iSO-8601",
        ] {
            let parsed = parse_iso_datetime(text).expect(text);
            assert_eq!(
                parsed.naive.format("%Y-%m-%dT%H:%M:%S").to_string(),
                "1900-01-01T00:00:00",
                "{text:?}"
            );
            assert_eq!(parsed.offset_micros, None, "{text:?}");
            let instant = enforce_user_timezone(&parsed, &utc).expect("enforces");
            assert_eq!(
                instant.to_rfc3339(),
                "1900-01-01T00:00:00+00:00",
                "{text:?}"
            );
        }
        // Near-misses stay invalid (exact match, both sides probed).
        for text in [
            "iso8601",
            "xiso-8601",
            "iso-8601x",
            " iso-8601",
            "iso-8601 ",
            "iso-8601\n",
            "\tiso-8601",
        ] {
            assert!(parse_iso_datetime(text).is_none(), "{text:?}");
        }
    }

    #[test]
    fn datetime_parser_shapes() {
        // Every vector below is probed against Django 4.2
        // `parse_datetime` on Python 3.12 (the oracle).
        let utc = |text: &str| {
            let parsed = parse_iso_datetime(text).expect(text);
            let naive = parsed.naive;
            let offset = parsed.offset_micros.unwrap_or(0);
            naive
                .checked_sub_signed(chrono::Duration::microseconds(offset))
                .map(|shifted| {
                    chrono::DateTime::<chrono::Utc>::from_naive_utc_and_offset(shifted, chrono::Utc)
                })
        };
        // Canonical inputs.
        assert_eq!(
            utc("2026-10-01T00:00:00Z").expect("z").to_rfc3339(),
            "2026-10-01T00:00:00+00:00"
        );
        assert_eq!(
            utc("2026-10-01 10:30:00")
                .expect("space")
                .format("%Y-%m-%dT%H:%M:%S")
                .to_string(),
            "2026-10-01T10:30:00"
        );
        // Date-only means midnight.
        assert_eq!(
            utc("2026-10-01").expect("date-only").to_rfc3339(),
            "2026-10-01T00:00:00+00:00"
        );
        // Basic + week dates.
        assert_eq!(
            utc("20261001T103000")
                .expect("basic")
                .format("%Y-%m-%dT%H:%M:%S")
                .to_string(),
            "2026-10-01T10:30:00"
        );
        assert_eq!(
            utc("2026-W40-4")
                .expect("week")
                .format("%Y-%m-%d")
                .to_string(),
            "2026-10-01"
        );
        assert_eq!(
            utc("2026W404")
                .expect("week-basic")
                .format("%Y-%m-%d")
                .to_string(),
            "2026-10-01"
        );
        // Bare week means Monday.
        assert_eq!(
            utc("2026-W40")
                .expect("bare-week")
                .format("%Y-%m-%d")
                .to_string(),
            "2026-09-28"
        );
        // Fractions truncate to micros (any length); comma works.
        assert_eq!(
            utc("2026-10-01T10:30:00.12345678901234567890123")
                .expect("long-frac")
                .timestamp_subsec_micros(),
            123456
        );
        assert_eq!(
            utc("2026-10-01T10:30:00,123")
                .expect("comma")
                .timestamp_subsec_micros(),
            123000
        );
        // A fraction after any time unit is sub-second.
        assert_eq!(
            utc("2026-10-01T10:30.5")
                .expect("min-frac")
                .format("%H:%M:%S%.6f")
                .to_string(),
            "10:30:00.500000"
        );
        assert_eq!(
            utc("2026-10-01T10.5")
                .expect("hour-frac")
                .format("%H:%M:%S%.6f")
                .to_string(),
            "10:00:00.500000"
        );
        // Hour-only and minute times.
        assert_eq!(
            utc("2026-10-01T10")
                .expect("hour-only")
                .format("%H:%M:%S")
                .to_string(),
            "10:00:00"
        );
        // Any single char separates date and time, digits included.
        assert!(parse_iso_datetime("2026-10-01X10:30:00").is_some());
        assert!(parse_iso_datetime("2026-10-01t10:30:00Z").is_some());
        assert!(parse_iso_datetime("20261001110:30:00").is_some());
        assert!(parse_iso_datetime("2026-10-01110:30:00").is_some());
        // ... but the char after it must still start a time.
        assert!(parse_iso_datetime("2026-10-0110:30:00").is_none());
        // Skips before the tz depend on the fraction: none → one skip,
        // 1-5 digits → none, 6+ digits → unlimited; never after a marker.
        assert!(parse_iso_datetime("2026-10-01T10:30:00X+05:30").is_some());
        assert!(parse_iso_datetime("2026-10-01T10:30:00.+00:00").is_some());
        assert!(parse_iso_datetime("2026-10-01T10Z").is_some());
        assert!(parse_iso_datetime("2026-10-01T10:30:00Z+00:00").is_none());
        assert!(parse_iso_datetime("2026-10-01T10:30:00XY+05:30").is_none());
        assert!(parse_iso_datetime("2026-10-01T10:30:00+05X+06:00").is_none());
        assert!(parse_iso_datetime("2026-10-01T10:30:00.5X+05:30").is_none());
        assert!(parse_iso_datetime("2026-10-01T10:30:00.00000X+05:30").is_none());
        assert!(parse_iso_datetime("2026-10-01T10:30:00.000000X+05:30").is_some());
        assert!(parse_iso_datetime("2026-10-01T10:30:00.000000XY+05:30").is_some());
        assert!(parse_iso_datetime("2026-10-01T10:30:00.000000XYW+05:30").is_some());
        assert!(parse_iso_datetime("2026-10-01T10:30:00.000000ABCDEFG+05:30").is_some());
        // ... but a Z reached by skipping poisons the parse (Z with junk).
        assert!(parse_iso_datetime("2026-10-01T10:30:00.000000XYZ+05:30").is_none());
        assert!(parse_iso_datetime("2026-10-01T10:30:00.000000QQZ+05:30").is_none());
        assert!(parse_iso_datetime("2026-10-01T10:30:00.000000QQZ").is_some());
        assert!(parse_iso_datetime("2026-10-01T10:30:00.000000X").is_none());
        assert!(parse_iso_datetime("2026-10-01T10:30.000000X+05:30").is_some());
        assert!(parse_iso_datetime("2026-10-01T10.000000X+05:30").is_some());
        assert!(parse_iso_datetime("2026-10-01T103000000000X+05:30").is_some());
        assert!(parse_iso_datetime("2026-10-01T10300000000X+05:30").is_none());
        assert!(parse_iso_datetime("2026-10-01T103000000000Z+05:30").is_none());
        // Trailing NULs are tolerated up to the skip allowance.
        let nul = parse_iso_datetime("2026-10-01T10:30:00\0").expect("nul naive");
        assert_eq!(
            nul.naive.format("%Y-%m-%dT%H:%M:%S").to_string(),
            "2026-10-01T10:30:00"
        );
        assert_eq!(nul.offset_micros, None);
        assert!(parse_iso_datetime("2026-10-01T10:30:00\0\0").is_none());
        assert!(parse_iso_datetime("2026-10-01T10:30:00.5\0").is_none());
        assert!(parse_iso_datetime("2026-10-01T10:30:00.000000\0\0\0").is_some());
        assert!(parse_iso_datetime("2026-10-01T10:30:00.000000Q\0").is_none());
        assert!(parse_iso_datetime("2026-1-1T1:1\0").is_none());
        assert!(parse_iso_datetime("2026-10-01\0").is_none());
        // Basic dotless fraction: 2+ digits; one digit ends the time.
        assert_eq!(
            utc("20261001T103340040")
                .expect("dotless frac")
                .format("%H:%M:%S%.6f")
                .to_string(),
            "10:33:40.040000"
        );
        assert!(parse_iso_datetime("20261001T1033404").is_none());
        // No colon backtrack in fromisoformat — but the Django regex saves
        // one-digit seconds at the parse_datetime layer.
        assert!(parse_fromisoformat("2026-10-01T10:30:0+00:00").is_none());
        assert!(parse_iso_datetime("2026-10-01T10:30:0+00:00").is_some());
        // The weekday backtracks: with-day first, then bare-week Monday.
        let backtrack = parse_iso_datetime("2026W404110Z").expect("week backtrack");
        assert_eq!(
            backtrack.naive.format("%Y-%m-%dT%H:%M:%S").to_string(),
            "2026-10-01T10:00:00"
        );
        assert_eq!(backtrack.offset_micros, Some(0));
        let ext_fallback = parse_iso_datetime("2026-W40-11:30:00").expect("ext fallback");
        assert_eq!(
            ext_fallback.naive.format("%Y-%m-%d").to_string(),
            "2026-09-28"
        );
        assert!(parse_iso_datetime("2026W404X10:30").is_some());
        assert!(parse_iso_datetime("2026-W40-4T10:30").is_some());
        assert!(parse_iso_datetime("2026W40610:30").is_some());
        assert!(parse_iso_datetime("2026-W40610:30:00").is_some());
        // The basic `D` wins only with an even digit count (or an
        // extended time): odd counts go Monday even when fully valid.
        let even_valid = parse_iso_datetime("2026W4041200000+05:30").expect("even valid");
        assert_eq!(
            even_valid.naive.format("%Y-%m-%dT%H:%M:%S").to_string(),
            "2026-10-01T20:00:00"
        );
        let odd_valid = parse_iso_datetime("2026W404103340Z").expect("odd valid");
        assert_eq!(
            odd_valid.naive.format("%Y-%m-%dT%H:%M:%S").to_string(),
            "2026-09-28T10:33:40"
        );
        assert!(parse_iso_datetime("2026W40630000000+05:30").is_none());
        assert!(parse_iso_datetime("2026W404300000Z").is_none());
        assert!(parse_iso_datetime("2026W4043000+05:30").is_none());
        // On an odd count a Monday grammar failure keeps the with-day
        // parse, but a Monday range failure fails hard.
        let odd_kept = parse_iso_datetime("2026W404Z103+05.5").expect("odd kept");
        assert_eq!(
            odd_kept.naive.format("%Y-%m-%dT%H:%M:%S").to_string(),
            "2026-10-01T10:00:00"
        );
        assert_eq!(odd_kept.offset_micros, Some(18_000_500_000));
        assert!(parse_iso_datetime("2026W404 103340040").is_some());
        // ... while an even with-day parse wins outright, whatever
        // Monday does.
        assert!(parse_iso_datetime("2026W4041192359+05:30").is_some());
        assert!(parse_iso_datetime("2026W404Z100000+05:30").is_some());
        // A well-formed but out-of-range with-day rest fails hard —
        // unless the basic time has an odd digit count.
        assert!(parse_iso_datetime("2026W401030:00").is_none());
        assert!(parse_iso_datetime("2026W401030:00+05:30").is_none());
        assert!(parse_iso_datetime("2026W404130000000").is_none());
        assert!(parse_iso_datetime("2026W404110990000").is_none());
        assert!(parse_iso_datetime("2026W404110339900").is_none());
        assert!(parse_iso_datetime("2026W40113334+05:30").is_none());
        assert!(parse_iso_datetime("2026W401130:00.000+05:30").is_none());
        assert!(parse_iso_datetime("2026W401130.00000+05:30").is_none());
        assert!(parse_iso_datetime("2026W40103340040Z").is_some());
        assert!(parse_iso_datetime("2026W40103340040+05:30").is_some());
        assert!(parse_iso_datetime("2026W401133334+05:30").is_some());
        assert!(parse_iso_datetime("2026W4010300000000+05:30").is_some());
        assert!(parse_iso_datetime("2026W4011334.00000+05:30").is_some());
        assert!(parse_iso_datetime("2026-10-01W10:30:00").is_some());
        // ... while grammar failures (even tz-structural ones) fall back.
        let tz_fallback =
            parse_iso_datetime("2026W404103000X+05:30").expect("tz-structural fallback");
        assert_eq!(
            tz_fallback.naive.format("%Y-%m-%dT%H:%M:%S").to_string(),
            "2026-09-28T10:30:00"
        );
        assert!(parse_iso_datetime("2026W40610:30+05:30").is_some());
        assert!(parse_iso_datetime("2026-W40-4110:30:00").is_none());
        let dash_fallback = parse_iso_datetime("2026-W40-20:30:00").expect("dash fallback");
        assert_eq!(
            dash_fallback.naive.format("%Y-%m-%dT%H:%M:%S").to_string(),
            "2026-09-28T20:30:00"
        );
        assert!(parse_iso_datetime("2026W4011:30:00").is_none());
        assert!(parse_iso_datetime("2026W400").is_none());
        // Year zero fails everywhere.
        assert!(parse_iso_datetime("0000-10-01T10:30:00").is_none());
        assert!(parse_iso_datetime("00001001T103000").is_none());
        // Mixed basic/extended times never parse.
        assert!(parse_iso_datetime("2026-10-01T10:3000").is_none());
        assert!(parse_iso_datetime("2026-10-01T1030:00").is_none());
        // Lowercase z never parses; uppercase Z does.
        assert!(parse_iso_datetime("2026-10-01T10:30:00z").is_none());
        // Offsets: hours, hours+minutes, +seconds, fractions (sub-second).
        let off = |text: &str| {
            parse_iso_datetime(&format!("2026-10-01T10:30:00{text}"))
                .expect(text)
                .offset_micros
        };
        assert_eq!(off("Z"), Some(0));
        assert_eq!(off("+05"), Some(5 * 3_600_000_000));
        assert_eq!(off("+0530"), Some((5 * 3600 + 30 * 60) * 1_000_000));
        assert_eq!(off("+05:30"), Some((5 * 3600 + 30 * 60) * 1_000_000));
        assert_eq!(
            off("+05:30:15"),
            Some((5 * 3600 + 30 * 60 + 15) * 1_000_000)
        );
        assert_eq!(off("+05.5"), Some(5 * 3_600_000_000 + 500_000));
        // A zero whole part drops the fraction; the sign covers the rest.
        assert_eq!(off("+00:00:00.5"), Some(0));
        assert_eq!(off("+00.5"), Some(0));
        assert_eq!(off("-00:00:01.5"), Some(-1_500_000));
        // Basic offsets take seconds too; mixed basic/extended never parse.
        assert_eq!(off("+053015"), Some((5 * 3600 + 30 * 60 + 15) * 1_000_000));
        assert!(parse_iso_datetime("2026-10-01T10:30:00+0530:15").is_none());
        assert!(parse_iso_datetime("2026-10-01T10:30:00+05:3015").is_none());
        // Tz components are never range-checked (they normalise); only the
        // ±24h total matters.
        assert_eq!(
            off("+05:30:99"),
            Some((5 * 3600 + 30 * 60 + 99) * 1_000_000)
        );
        assert_eq!(off("+05:99"), Some((5 * 3600 + 99 * 60) * 1_000_000));
        assert_eq!(off("+23:59"), Some((23 * 3600 + 59 * 60) * 1_000_000));
        assert!(parse_iso_datetime("2026-10-01T10:30:00+24:00").is_none());
        assert!(parse_iso_datetime("2026-10-01T10:30:00+99:99").is_none());
        assert!(parse_iso_datetime("2026-10-01T10:30:00+05:3").is_none());
        // Bad calendars fail (Django raises, DRF suppresses → invalid).
        assert!(parse_iso_datetime("2026-10-01T25:00:00").is_none());
        assert!(parse_iso_datetime("2026-13-01T10:00:00").is_none());
        assert!(parse_iso_datetime("2026-02-30T10:00:00").is_none());
        assert!(parse_iso_datetime("2026-10-01T10:30:60").is_none());
        assert!(parse_iso_datetime("2026-10-01T24:00:00").is_none());
        // The Django-regex fallback: non-padded dates and trailing space.
        assert!(parse_iso_datetime("2026-1-1T1:1").is_some());
        assert!(parse_iso_datetime("2026-10-01T10:30:00   ").is_some());
        // Ordinal dates fail both grammars; time-only fails.
        assert!(parse_iso_datetime("2026-275").is_none());
        assert!(parse_iso_datetime("2026275").is_none());
        assert!(parse_iso_datetime("12:30:00").is_none());
        // Trailing dots/commas fail.
        assert!(parse_iso_datetime("2026-10-01T10:30:00.").is_none());
        assert!(parse_iso_datetime("2026-10-01T10:30:00,").is_none());
        assert!(parse_iso_datetime("").is_none());
    }

    #[test]
    fn enforce_user_timezone_edges() {
        use chrono_tz::Tz;
        let utc: Tz = "UTC".parse().expect("utc");
        let eastern: Tz = "America/New_York".parse().expect("eastern");
        // Naive attaches to the actor zone (EST, UTC-5 in January).
        let parsed = parse_iso_datetime("2026-01-15T10:30:00").expect("naive");
        assert_eq!(
            enforce_user_timezone(&parsed, &eastern)
                .expect("enforce")
                .to_rfc3339(),
            "2026-01-15T15:30:00+00:00"
        );
        assert_eq!(
            enforce_user_timezone(&parsed, &utc)
                .expect("enforce-utc")
                .to_rfc3339(),
            "2026-01-15T10:30:00+00:00"
        );
        // Aware shifts through the instant (offset math is exact).
        let parsed = parse_iso_datetime("2026-10-01T00:30:00+05:30").expect("aware");
        assert_eq!(
            enforce_user_timezone(&parsed, &utc)
                .expect("aware")
                .to_rfc3339(),
            "2026-09-30T19:00:00+00:00"
        );
        // Ambiguous folds PASS at fold 0 (the pre-transition offset):
        // 2026-11-01 01:30 in New York is EDT (-4) on first occurrence.
        let parsed = parse_iso_datetime("2026-11-01T01:30:00").expect("fold");
        assert_eq!(
            enforce_user_timezone(&parsed, &eastern)
                .expect("fold-ok")
                .to_rfc3339(),
            "2026-11-01T05:30:00+00:00"
        );
        assert_eq!(
            datetime_make_aware_message(eastern.name()),
            "Invalid datetime for the timezone \"America/New_York\"."
        );
        // Imaginary gap times pass at fold 0 (pre-transition offset):
        // 2026-03-08 02:30 never happened in New York; EST (-5) applies.
        let parsed = parse_iso_datetime("2026-03-08T02:30:00").expect("gap");
        assert_eq!(
            enforce_user_timezone(&parsed, &eastern)
                .expect("gap-ok")
                .to_rfc3339(),
            "2026-03-08T07:30:00+00:00"
        );
        // Aware extremes whose user-zone shift leaves years 1-9999 fail.
        let parsed = parse_iso_datetime("0001-01-01T00:00:00Z").expect("min");
        assert_eq!(
            enforce_user_timezone(&parsed, &eastern).expect_err("overflow"),
            EnforceFail::Overflow
        );
        assert!(enforce_user_timezone(&parsed, &utc).is_ok());
    }

    #[test]
    fn add_issues_coercion_edges() {
        // Truthy scalars 500 (the `__in` iteration raises `TypeError`).
        assert!(matches!(
            coerce_add_issues(&JVal::Num(JNum::int("5".to_owned()))).expect_err("int"),
            Denial::ServerError
        ));
        assert!(matches!(
            coerce_add_issues(&JVal::Bool(true)).expect_err("bool"),
            Denial::ServerError
        ));
        // Bad UUIDs 400.
        assert!(matches!(
            coerce_add_issues(&JVal::Array(vec![JVal::Str(JStr::from_text("nope"))]))
                .expect_err("bad"),
            Denial::BadError(_)
        ));
        // Null items pass through; dicts iterate keys; strings iterate
        // chars (each fails UUID → 400).
        let out = coerce_add_issues(&JVal::Array(vec![JVal::Null])).expect("null-item");
        assert!(matches!(out.as_slice(), [IssueCandidate::Null]));
        let dict = parse_body_value(br#"{"nope": 1}"#).expect("dict value");
        assert!(coerce_add_issues(&dict).is_err());
        assert!(coerce_add_issues(&JVal::Str(JStr::from_text("abc"))).is_err());
        // Ints fold via UUID(int=...), like Django's `to_python`.
        let out = coerce_add_issues(&JVal::Array(vec![JVal::Num(JNum::int("5".to_owned()))]))
            .expect("int-item");
        assert!(matches!(
            out.as_slice(),
            [IssueCandidate::Id(id)] if *id == uuid::Uuid::from_u128(5)
        ));
    }

    /// Minimal `DatabaseError` carrying just a SQLSTATE code, for the
    /// write-error mapping test.
    #[derive(Debug)]
    struct CodedDbError {
        code: &'static str,
    }

    impl std::fmt::Display for CodedDbError {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "coded {}", self.code)
        }
    }

    impl std::error::Error for CodedDbError {}

    impl sqlx::error::DatabaseError for CodedDbError {
        fn message(&self) -> &str {
            "coded"
        }

        fn code(&self) -> Option<std::borrow::Cow<'_, str>> {
            Some(std::borrow::Cow::Borrowed(self.code))
        }

        fn as_error(&self) -> &(dyn std::error::Error + Send + Sync + 'static) {
            self
        }

        fn as_error_mut(&mut self) -> &mut (dyn std::error::Error + Send + Sync + 'static) {
            self
        }

        fn into_error(self: Box<Self>) -> Box<dyn std::error::Error + Send + Sync + 'static> {
            self
        }

        fn kind(&self) -> sqlx::error::ErrorKind {
            sqlx::error::ErrorKind::Other
        }
    }

    #[test]
    fn write_error_integrity_mapping() {
        // SQLSTATE class 23 (FK / not-null / unique) answers Django's
        // `IntegrityError` branch: 400 "The payload is not valid".
        for code in ["23503", "23502", "23505", "23514"] {
            let denial = db_write_error(
                sqlx::Error::Database(Box::new(CodedDbError { code })),
                "test",
            );
            assert!(
                matches!(denial, Denial::BadError(message) if message == "The payload is not valid"),
                "code {code}"
            );
        }
        // Anything else (bad casts, driver faults, un-coded errors) stays
        // the generic 500.
        let denial = db_write_error(
            sqlx::Error::Database(Box::new(CodedDbError { code: "22P02" })),
            "test",
        );
        assert!(matches!(denial, Denial::ServerError));
        let denial = db_write_error(sqlx::Error::RowNotFound, "test");
        assert!(matches!(denial, Denial::ServerError));
    }

    #[test]
    fn cycle_issue_order_resolution() {
        use pidash_db::v1_cycles_modules::cycle_queries::{
            M2MOrder, OrderTarget, RelatedOrder, TraversalOrder,
        };
        assert_eq!(resolve_cycle_issue_order(None).column, "created_at");
        assert!(!resolve_cycle_issue_order(None).descending);
        assert_eq!(resolve_cycle_issue_order(None).target, OrderTarget::Base);
        let order = resolve_cycle_issue_order(Some("-created_at"));
        assert!(order.descending);
        assert_eq!(order.column, "created_at");
        assert_eq!(order.target, OrderTarget::Base);
        // PIDASHCONV-522: bare FKs (and the reverse FK `issue_cycle`)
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
            ("issue_cycle", RelatedOrder::IssueCycle),
        ] {
            let order = resolve_cycle_issue_order(Some(name));
            assert_eq!(order.target, OrderTarget::Related(which), "{name}");
            assert_eq!(order.column, name);
            assert!(!order.descending);
            let negated = format!("-{name}");
            let order = resolve_cycle_issue_order(Some(&negated));
            assert_eq!(order.target, OrderTarget::Related(which), "{negated}");
            assert!(order.descending);
        }
        // `type` is the exception: `IssueType` has no `Meta.ordering`,
        // so Django orders by the local `type_id` with no join.
        let order = resolve_cycle_issue_order(Some("type"));
        assert_eq!(order.target, OrderTarget::Base);
        assert_eq!(order.column, "type_id");
        assert!(!order.descending);
        let order = resolve_cycle_issue_order(Some("-type"));
        assert_eq!(order.target, OrderTarget::Base);
        assert_eq!(order.column, "type_id");
        assert!(order.descending);
        // Exact `?` is random; `-?` passes through to 500 exactly like
        // Django's FieldError for it.
        let order = resolve_cycle_issue_order(Some("?"));
        assert_eq!(order.target, OrderTarget::Random);
        assert!(!order.descending);
        let order = resolve_cycle_issue_order(Some("-?"));
        assert_eq!(order.target, OrderTarget::Base);
        assert_eq!(order.column, "?");
        assert!(order.descending);
        // Only the annotations that exist at `.order_by()` time order by
        // alias; the late ones pass through (Django FieldErrors → 500).
        let order = resolve_cycle_issue_order(Some("sub_issues_count"));
        assert_eq!(order.target, OrderTarget::Alias);
        assert_eq!(order.column, "sub_issues_count");
        assert!(!order.descending);
        let order = resolve_cycle_issue_order(Some("-bridge_id"));
        assert_eq!(order.target, OrderTarget::Alias);
        assert!(order.descending);
        let order = resolve_cycle_issue_order(Some("link_count"));
        assert_eq!(order.target, OrderTarget::Base);
        assert_eq!(order.column, "link_count");
        let order = resolve_cycle_issue_order(Some("attachment_count"));
        assert_eq!(order.target, OrderTarget::Base);
        // Bare M2M names carry the request direction (the builder inverts
        // it onto the related `-created_at` ordering).
        let order = resolve_cycle_issue_order(Some("assignees"));
        assert_eq!(order.target, OrderTarget::M2M(M2MOrder::Assignees));
        assert!(!order.descending);
        let order = resolve_cycle_issue_order(Some("-assignees"));
        assert_eq!(order.target, OrderTarget::M2M(M2MOrder::Assignees));
        assert!(order.descending);
        let order = resolve_cycle_issue_order(Some("labels"));
        assert_eq!(order.target, OrderTarget::M2M(M2MOrder::Labels));
        // Single-level traversals onto already-joined tables; the tail
        // passes raw (bad tails 500 at the database like FieldError).
        let order = resolve_cycle_issue_order(Some("state__group"));
        assert_eq!(order.target, OrderTarget::Table("states"));
        assert_eq!(order.column, "group");
        assert!(!order.descending);
        let order = resolve_cycle_issue_order(Some("-state__group"));
        assert_eq!(order.target, OrderTarget::Table("states"));
        assert!(order.descending);
        let order = resolve_cycle_issue_order(Some("parent__created_at"));
        assert_eq!(order.target, OrderTarget::Table("T7"));
        let order = resolve_cycle_issue_order(Some("issue_cycle__id"));
        assert_eq!(order.target, OrderTarget::Table("cycle_issues"));
        let order = resolve_cycle_issue_order(Some("project__name"));
        assert_eq!(order.target, OrderTarget::Table("projects"));
        let order = resolve_cycle_issue_order(Some("workspace__slug"));
        assert_eq!(order.target, OrderTarget::Table("workspaces"));
        let order = resolve_cycle_issue_order(Some("state__nope"));
        assert_eq!(order.target, OrderTarget::Table("states"));
        assert_eq!(order.column, "nope");
        // PIDASHCONV-522: traversals needing a fresh to-one join.
        for (name, tail, which) in [
            ("created_by__email", "email", TraversalOrder::CreatedBy),
            ("updated_by__email", "email", TraversalOrder::UpdatedBy),
            (
                "estimate_point__value",
                "value",
                TraversalOrder::EstimatePoint,
            ),
            ("assigned_pod__name", "name", TraversalOrder::AssignedPod),
        ] {
            let order = resolve_cycle_issue_order(Some(name));
            assert_eq!(order.target, OrderTarget::Traversal(which), "{name}");
            assert_eq!(order.column, tail);
            assert!(!order.descending);
            let negated = format!("-{name}");
            let order = resolve_cycle_issue_order(Some(&negated));
            assert_eq!(order.target, OrderTarget::Traversal(which), "{negated}");
            assert!(order.descending);
        }
        // PIDASHCONV-522: M2M traversals share the bare arm's joins.
        let order = resolve_cycle_issue_order(Some("assignees__email"));
        assert_eq!(order.target, OrderTarget::M2MTraversal(M2MOrder::Assignees));
        assert_eq!(order.column, "email");
        assert!(!order.descending);
        let order = resolve_cycle_issue_order(Some("-labels__name"));
        assert_eq!(order.target, OrderTarget::M2MTraversal(M2MOrder::Labels));
        assert_eq!(order.column, "name");
        assert!(order.descending);
        // Unknown and empty names pass through to the database 500.
        assert_eq!(resolve_cycle_issue_order(Some("bogus")).column, "bogus");
        assert_eq!(
            resolve_cycle_issue_order(Some("bogus")).target,
            OrderTarget::Base
        );
        let order = resolve_cycle_issue_order(Some(""));
        assert_eq!(order.target, OrderTarget::Base);
        assert_eq!(order.column, "");
    }

    #[test]
    fn m2m_envelope_total_counts_distinct() {
        // PIDASHCONV-522: M2M-multiplied rows collapse to distinct base
        // rows in the envelope totals (Django's count trims the
        // ordering-only joins).
        let a = uuid::Uuid::parse_str("aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa").expect("uuid");
        let b = uuid::Uuid::parse_str("bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb").expect("uuid");
        assert_eq!(count_distinct(vec![a, a, b]), 2);
        assert_eq!(count_distinct(vec![a, b]), 2);
        assert_eq!(count_distinct(vec![]), 0);
    }

    #[test]
    fn bridge_dump_rendering() {
        assert_eq!(render_bridge_dump(&[]), "[]");
        let id = uuid::Uuid::parse_str("aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa").expect("uuid");
        let bridge = CreatedBridge {
            id,
            created_at: chrono::DateTime::parse_from_rfc3339("2026-10-01T07:07:25.057256+00:00")
                .expect("dt")
                .to_utc(),
            updated_at: chrono::DateTime::parse_from_rfc3339("2026-10-01T07:07:25+00:00")
                .expect("dt")
                .to_utc(),
            created_by: None,
            updated_by: None,
            project_id: id,
            workspace_id: id,
            cycle_id: id,
            issue_id: id,
            issue_raw: JVal::Str(JStr::from_text(&id.to_string())),
        };
        let dump = render_bridge_dump(&[bridge]);
        assert!(dump.contains(r#""model": "db.cycleissue""#), "{dump}");
        // Audit renders null (bulk_create skips save()/CRUM).
        assert!(dump.contains(r#""created_by": null"#), "{dump}");
        assert!(dump.contains(r#""updated_by": null"#), "{dump}");
        // Model field order: issue before cycle.
        let issue_pos = dump.find(r#""issue":"#).expect("issue key");
        let cycle_pos = dump.find(r#""cycle":"#).expect("cycle key");
        assert!(issue_pos < cycle_pos, "{dump}");
        // Zero micros omit the fraction (Django `isoformat`).
        assert!(
            dump.contains(r#""created_at": "2026-10-01T07:07:25.057256+00:00""#),
            "{dump}"
        );
        assert!(
            dump.contains(r#""updated_at": "2026-10-01T07:07:25+00:00""#),
            "{dump}"
        );
    }

    #[test]
    fn bridge_dump_renders_raw_issue_value() {
        // The dump stringifies the RAW request value, not the folded id:
        // protected types pass through as-is, strings verbatim.
        let mk = |raw: JVal| CreatedBridge {
            id: uuid::Uuid::nil(),
            created_at: chrono::DateTime::from_timestamp(0, 0)
                .expect("epoch")
                .to_utc(),
            updated_at: chrono::DateTime::from_timestamp(0, 0)
                .expect("epoch")
                .to_utc(),
            created_by: None,
            updated_by: None,
            project_id: uuid::Uuid::nil(),
            workspace_id: uuid::Uuid::nil(),
            cycle_id: uuid::Uuid::nil(),
            issue_id: uuid::Uuid::from_u128(5),
            issue_raw: raw,
        };
        let dump = render_bridge_dump(&[mk(JVal::Num(JNum::int("5".to_owned())))]);
        assert!(dump.contains(r#""issue": 5"#), "{dump}");
        let dump = render_bridge_dump(&[mk(JVal::Bool(true))]);
        assert!(dump.contains(r#""issue": true"#), "{dump}");
        let dump = render_bridge_dump(&[mk(JVal::Str(JStr::from_text(
            "AAAAAAAA-AAAA-AAAA-AAAA-AAAAAAAAAAAA",
        )))]);
        assert!(
            dump.contains(r#""issue": "AAAAAAAA-AAAA-AAAA-AAAA-AAAAAAAAAAAA""#),
            "{dump}"
        );
    }

    #[test]
    fn raw_id_text_matches_python_str() {
        assert_eq!(
            raw_id_text(&JVal::Num(JNum::int("5".to_owned()))).expect("int"),
            "5"
        );
        assert_eq!(raw_id_text(&JVal::Bool(true)).expect("true"), "True");
        assert_eq!(raw_id_text(&JVal::Bool(false)).expect("false"), "False");
        assert_eq!(raw_id_text(&JVal::Null).expect("null"), "None");
        assert_eq!(
            raw_id_text(&JVal::Str(JStr::from_text("C000-URL"))).expect("str"),
            "C000-URL"
        );
    }

    #[test]
    fn cycle_read_order_matches_fixture_shape() {
        // FX-CYCMOD-08 handler_shapes: 31 keys in wire order (1 id + 9
        // declared metrics + 15 concrete fields + 6 forward relations).
        assert_eq!(CYCLE_READ_ORDER.len(), 31);
        assert_eq!(
            &CYCLE_READ_ORDER[..11],
            [
                "id",
                "total_issues",
                "cancelled_issues",
                "completed_issues",
                "started_issues",
                "unstarted_issues",
                "backlog_issues",
                "total_estimates",
                "completed_estimates",
                "started_estimates",
                "created_at"
            ]
        );
        assert_eq!(
            &CYCLE_READ_ORDER[25..],
            [
                "version",
                "created_by",
                "updated_by",
                "project",
                "workspace",
                "owned_by"
            ]
        );
    }

    #[test]
    fn python_truthiness_and_raw_membership() {
        assert!(!py_truthy(&JVal::Null));
        assert!(!py_truthy(&JVal::Str(JStr::from_text(""))));
        assert!(!py_truthy(&JVal::Num(JNum::int("0".to_owned()))));
        assert!(!py_truthy(&JVal::Array(Vec::new())));
        assert!(!py_truthy(&JVal::Object(JObject::default())));
        assert!(py_truthy(&JVal::Num(JNum::int("5".to_owned()))));
        assert!(py_truthy(&JVal::Str(JStr::from_text("x"))));
        assert!(py_equals_stored(
            &Some("5".to_owned()),
            &JVal::Str(JStr::from_text("5"))
        ));
        assert!(!py_equals_stored(
            &Some("5".to_owned()),
            &JVal::Num(JNum::int("5".to_owned()))
        ));
        assert!(py_equals_stored(&None, &JVal::Null));
        // `str(issue_id) in issues`: type-strict list membership, dict keys,
        // string substring. A raw `5` never matches its UUID text.
        let id = "00000000-0000-0000-0000-000000000005";
        assert!(raw_contains(
            &JVal::Array(vec![JVal::Str(JStr::from_text(id))]),
            id
        ));
        assert!(!raw_contains(
            &JVal::Array(vec![JVal::Num(JNum::int("5".to_owned()))]),
            id
        ));
        let dict = parse_body_value(br#"{"a": 1}"#).expect("dict value");
        assert!(raw_contains(&dict, "a"));
        // JSON dedupe follows Python equality (True == 1, 1 == 1.0).
        assert!(json_value_eq(
            &JVal::Bool(true),
            &JVal::Num(JNum::int("1".to_owned()))
        ));
        assert!(json_value_eq(
            &JVal::Num(JNum::int("1".to_owned())),
            &JVal::Num(JNum::float("1.0".to_owned()))
        ));
        assert!(!json_value_eq(
            &JVal::Str(JStr::from_text("5")),
            &JVal::Num(JNum::int("5".to_owned()))
        ));
    }

    #[test]
    fn json_value_eq_deep_survives_small_stack() {
        // The add-path dedupe comparison must not recurse (a recursive
        // walk aborts the 2MB worker). Values are built programmatically:
        // serde 400s 9938-deep parses since PIDASHCONV-1555 (tier 3).
        let deep = format!("{}1{}", "[".repeat(9938), "]".repeat(9938));
        assert!(
            matches!(
                parse_body_value(deep.as_bytes()),
                Err(Denial::BadDetail(message))
                    if message.starts_with("JSON parse error - ")
            ),
            "9938-deep JSON 400s"
        );
        fn nest(depth: usize) -> JVal {
            let mut value = JVal::Num(JNum::int("1".to_owned()));
            for _ in 0..depth {
                value = JVal::Array(vec![value]);
            }
            value
        }
        let left = nest(5000);
        let right = nest(5000);
        let shallow = parse_body_value(b"[1]").expect("shallow");
        // Values move back out so the deep drops land on the main test
        // stack, not the 2MB probe stack.
        let (equal, unequal, _left, _right, _shallow) = std::thread::Builder::new()
            .stack_size(2 * 1024 * 1024)
            .spawn(move || {
                let equal = json_value_eq(&left, &right);
                let unequal = json_value_eq(&left, &shallow);
                (equal, unequal, left, right, shallow)
            })
            .expect("spawn")
            .join()
            .expect("no stack overflow");
        assert!(equal);
        assert!(!unequal);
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
    fn burndown_chart_edges() {
        let day = |text: &str| chrono::NaiveDate::parse_from_str(text, "%Y-%m-%d").expect("date");
        let dt = |text: &str| {
            chrono::DateTime::parse_from_rfc3339(text)
                .expect("dt")
                .to_utc()
        };
        // Issues chart: ints throughout; future dates null.
        let chart = burndown_chart(
            ChartNumber::Int(3),
            &[
                (Some(day("2026-10-02")), ChartNumber::Int(1)),
                (Some(day("2026-10-03")), ChartNumber::Int(2)),
                (None, ChartNumber::Int(99)),
            ],
            Some(dt("2026-10-01T00:00:00Z")),
            Some(dt("2026-10-04T00:00:00Z")),
            day("2026-10-03"),
        );
        assert_eq!(
            serde_json::to_string(&chart).expect("json"),
            r#"{"2026-10-01":3,"2026-10-02":2,"2026-10-03":0,"2026-10-04":null}"#
        );
        // Points chart: int 0 until the first float lands.
        let chart = burndown_chart(
            ChartNumber::Float(5.0),
            &[(Some(day("2026-10-02")), ChartNumber::Float(2.5))],
            Some(dt("2026-10-01T00:00:00Z")),
            Some(dt("2026-10-02T00:00:00Z")),
            day("2026-10-02"),
        );
        assert_eq!(
            serde_json::to_string(&chart).expect("json"),
            r#"{"2026-10-01":5.0,"2026-10-02":2.5}"#
        );
        // Missing ends or reversed ranges render empty.
        assert_eq!(
            burndown_chart(ChartNumber::Int(3), &[], None, None, day("2026-10-03")),
            Value::Object(serde_json::Map::new())
        );
        assert_eq!(
            burndown_chart(
                ChartNumber::Int(3),
                &[],
                Some(dt("2026-10-05T00:00:00Z")),
                Some(dt("2026-10-01T00:00:00Z")),
                day("2026-10-03")
            ),
            Value::Object(serde_json::Map::new())
        );
        // Same-day reversed ends still cover the one day.
        let chart = burndown_chart(
            ChartNumber::Int(3),
            &[],
            Some(dt("2026-10-01T10:00:00Z")),
            Some(dt("2026-10-01T09:00:00Z")),
            day("2026-10-01"),
        );
        assert_eq!(
            serde_json::to_string(&chart).expect("json"),
            r#"{"2026-10-01":3}"#
        );
    }

    #[test]
    fn burndown_today_actor_zone_split() {
        // The transfer caller derives `today` as the UTC day
        // (`timezone.now().date()`, `analytics_plot.py:246,260`), not the
        // actor-zone day: `timezone.now()` is always UTC under
        // `USE_TZ=True`, whatever zone `TimezoneMixin` activated. At
        // 2026-10-02T00:30:00Z the UTC day is 10-02 while
        // America/New_York still sits on 10-01, and the 10-02 chart
        // entry must stay a number (pending), not flip to `null`.
        use chrono_tz::Tz;
        let ny: Tz = "America/New_York".parse().expect("tz");
        let now = chrono::DateTime::parse_from_rfc3339("2026-10-02T00:30:00Z")
            .expect("dt")
            .to_utc();
        let today = now.date_naive();
        assert_eq!(today.to_string(), "2026-10-02");
        // The split-window scenario still holds: the actor sits a day behind.
        assert_eq!(
            now.with_timezone(&ny).date_naive().to_string(),
            "2026-10-01"
        );
        let start = Some(
            chrono::DateTime::parse_from_rfc3339("2026-10-01T00:00:00Z")
                .expect("dt")
                .to_utc(),
        );
        let end = Some(
            chrono::DateTime::parse_from_rfc3339("2026-10-02T00:00:00Z")
                .expect("dt")
                .to_utc(),
        );
        let chart = burndown_chart(ChartNumber::Int(3), &[], start, end, today);
        assert_eq!(
            serde_json::to_string(&chart).expect("json"),
            r#"{"2026-10-01":3,"2026-10-02":3}"#
        );
    }

    #[test]
    fn run_validate_edges() {
        use chrono_tz::Tz;
        let utc: Tz = "UTC".parse().expect("utc");
        let actor = uuid::Uuid::parse_str("aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa").expect("uuid");
        let project_id =
            uuid::Uuid::parse_str("bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb").expect("uuid");
        let project = ProjectRow {
            id: project_id,
            workspace_id: uuid::Uuid::nil(),
            cycle_view: true,
            timezone: Some("UTC".to_owned()),
            identifier: "ENG".to_owned(),
        };
        let dt = |text: &str| {
            chrono::DateTime::parse_from_rfc3339(text)
                .expect("dt")
                .to_utc()
        };
        let now = dt("2026-10-05T12:00:00Z");
        // Both dates rewrite to project-midnight boundaries.
        let validated = run_validate(
            &project_id,
            None,
            None,
            Some(&project),
            Some(dt("2026-10-01T10:00:00Z")),
            Some(dt("2026-10-08T10:00:00Z")),
            None,
            &actor,
            &utc,
            &now,
        )
        .expect("valid");
        assert_eq!(
            validated.start.expect("start").to_rfc3339(),
            "2026-10-01T00:00:01+00:00"
        );
        assert_eq!(
            validated.end.expect("end").to_rfc3339(),
            "2026-10-08T23:59:00+00:00"
        );
        assert_eq!(validated.owned_by, actor);
        // Same-day starts arm to the current instant, micros and all.
        let now = dt("2026-10-01T12:34:56.123456Z");
        let validated = run_validate(
            &project_id,
            None,
            None,
            Some(&project),
            Some(dt("2026-10-01T10:00:00Z")),
            Some(dt("2026-10-08T10:00:00Z")),
            None,
            &actor,
            &utc,
            &now,
        )
        .expect("today");
        assert_eq!(validated.start.expect("today-start"), now);
        // Reversed ends fail even within one second (micros, not secs).
        let err = run_validate(
            &project_id,
            None,
            None,
            Some(&project),
            Some(dt("2026-10-01T00:00:00.500000Z")),
            Some(dt("2026-10-01T00:00:00.100000Z")),
            None,
            &actor,
            &utc,
            &now,
        )
        .expect_err("reversed");
        assert!(matches!(err, Denial::FieldErrors(_)));
        // Lone dates pass through byte-identical.
        let lone = dt("2026-10-01T10:20:30.400000Z");
        let validated = run_validate(
            &project_id,
            None,
            None,
            Some(&project),
            Some(lone),
            None,
            None,
            &actor,
            &utc,
            &now,
        )
        .expect("lone");
        assert_eq!(validated.start.expect("lone-start"), lone);
        assert_eq!(validated.end, None);
        // Disabled views and missing projects gate in order.
        let off = ProjectRow {
            cycle_view: false,
            ..project.clone()
        };
        assert!(matches!(
            run_validate(
                &project_id,
                None,
                None,
                Some(&off),
                None,
                None,
                None,
                &actor,
                &utc,
                &now
            )
            .expect_err("view-off"),
            Denial::FieldErrors(_)
        ));
        assert!(matches!(
            run_validate(
                &project_id,
                None,
                None,
                None,
                None,
                None,
                None,
                &actor,
                &utc,
                &now
            )
            .expect_err("project-missing"),
            Denial::FieldErrors(_)
        ));
        // A provided owner wins over the requester.
        let owner = uuid::Uuid::parse_str("cccccccc-cccc-cccc-cccc-cccccccccccc").expect("uuid");
        let validated = run_validate(
            &project_id,
            None,
            None,
            Some(&project),
            None,
            None,
            Some(owner),
            &actor,
            &utc,
            &now,
        )
        .expect("owner");
        assert_eq!(validated.owned_by, owner);
    }

    /// Live burndown reads over seeded temp tables: one completed
    /// estimated issue counts; a draft and a triage issue never count.
    #[tokio::test]
    async fn live_burndown_reads() {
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
            "issues",
            "states",
            "workspaces",
            "projects",
            "cycle_issues",
            "estimate_points",
        ] {
            sqlx::query(&format!(
                "CREATE TEMP TABLE {table} AS SELECT * FROM public.{table} WITH NO DATA"
            ))
            .execute(&pool)
            .await
            .expect("temp table");
        }
        let (ws, project, cycle, done, started, backlog, triage, point) = (
            uuid::Uuid::new_v4(),
            uuid::Uuid::new_v4(),
            uuid::Uuid::new_v4(),
            uuid::Uuid::new_v4(),
            uuid::Uuid::new_v4(),
            uuid::Uuid::new_v4(),
            uuid::Uuid::new_v4(),
            uuid::Uuid::new_v4(),
        );
        let (i_done, i_started, i_draft, i_triage) = (
            uuid::Uuid::new_v4(),
            uuid::Uuid::new_v4(),
            uuid::Uuid::new_v4(),
            uuid::Uuid::new_v4(),
        );
        let issue = |id: uuid::Uuid,
                     state: uuid::Uuid,
                     draft: bool,
                     with_point: bool,
                     completed: bool,
                     age: i32| {
            format!(
                "INSERT INTO issues (id, name, workspace_id, project_id, state_id, sort_order, priority, complexity_score, sequence_id, created_at, updated_at, is_draft, archived_at, completed_at, estimate_point_id, description_html, description_json, git_work_branch, workpad) VALUES ('{id}', 'n', '{ws}', '{project}', '{state}', 1, 'none', 0, 1, now() - interval '{age} min', now(), {draft}, NULL, {}, {}, '', '{{}}', '', '')",
                if completed { "now()" } else { "NULL" },
                if with_point {
                    format!("'{point}'")
                } else {
                    "NULL".to_owned()
                },
            )
        };
        let bridge = |issue: uuid::Uuid| {
            format!(
                "INSERT INTO cycle_issues (id, created_at, updated_at, project_id, workspace_id, cycle_id, issue_id) VALUES ('{}', now(), now(), '{project}', '{ws}', '{cycle}', '{issue}')",
                uuid::Uuid::new_v4()
            )
        };
        for sql in [
            format!("INSERT INTO workspaces (id, slug) VALUES ('{ws}', 'acme')"),
            format!("INSERT INTO projects (id, archived_at) VALUES ('{project}', NULL)"),
            format!("INSERT INTO states (id, name, \"group\", created_at, updated_at, description, color, slug, project_id, workspace_id, sequence, \"default\", is_triage) VALUES ('{done}', 'Done', 'completed', now(), now(), '', '', 'done', '{project}', '{ws}', 1, false, false), ('{started}', 'Doing', 'started', now(), now(), '', '', 'doing', '{project}', '{ws}', 2, false, false), ('{backlog}', 'Backlog', 'backlog', now(), now(), '', '', 'backlog', '{project}', '{ws}', 3, true, false), ('{triage}', 'Triage', 'triage', now(), now(), '', '', 'triage', '{project}', '{ws}', 4, false, true)"),
            format!("INSERT INTO estimate_points (id, value) VALUES ('{point}', '3')"),
            issue(i_done, done, false, true, true, 5),
            issue(i_started, started, false, false, false, 4),
            issue(i_draft, backlog, true, true, false, 3),
            issue(i_triage, triage, false, true, false, 2),
            bridge(i_done),
            bridge(i_started),
            bridge(i_draft),
            bridge(i_triage),
        ] {
            sqlx::query(&sql).execute(&pool).await.expect("seed");
        }
        let utc = chrono_tz::Tz::UTC;
        let points = fetch_burndown_points(&pool, "acme", &project, &cycle, &utc)
            .await
            .expect("points");
        assert_eq!(points.len(), 1);
        assert!(points[0].0.is_some());
        assert_eq!(points[0].1, ChartNumber::Float(3.0));
        let total = fetch_burndown_points_total(&pool, "acme", &project, &cycle)
            .await
            .expect("total");
        assert_eq!(total, ChartNumber::Float(3.0));
        let issues = fetch_burndown_issues(&pool, "acme", &project, &cycle, &utc)
            .await
            .expect("issues");
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].1, ChartNumber::Int(1));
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

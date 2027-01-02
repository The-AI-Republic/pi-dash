//! Project handlers (D-19 handlers A, PIDASHCONV-369).
//!
//! Ports `apps/api/pi_dash/api/views/project.py:163-285` (list/create),
//! `:373-509` (detail get/patch/delete with identifier routing), `:528-574`
//! (archive/unarchive) and `:580-677` (summary with
//! `_get_all_summary_counts`), registered by [`super::routes`] at the four
//! `apps/api/pi_dash/api/urls/project.py:15-33` paths.
//!
//! Layering (all foundation use is read-only): row SQL + pure transforms in
//! `pidash_db::v1_projects` (`models`, `queries_projmem`), shapes and check
//! order in `pidash_services::v1_projects::ser_project`, gate decisions in
//! `super::perms` over the F-06 kernel (`pidash_auth::permissions`), task
//! kwargs in `pidash_services::v1_projects::tasks`. This module owns the
//! HTTP shell: API-key auth, the slug→UUID rewrite, permission wiring,
//! DRF field coercion, the write transactions, the read-shape rendering and
//! the paginated envelope.
//!
//! Request order (preserved, not redesigned): API-key authentication, then
//! the slug→UUID rewrite (`api/views/base.py:51-98`, skipped for anonymous
//! callers so slugs cannot be probed via 404-vs-401), then
//! `check_permissions`, then the handler body.
//!
//! Ported bugs and deliberate warts (also listed in the PR):
//!
//! * BUG-1 (`serializers/project.py:174-175,187-194`): a taken identifier
//!   usually answers the NAME conflict body, because
//!   `ProjectCreateSerializer.create` never writes the `ProjectIdentifier`
//!   row its own pre-check reads, so the clash trips the `projects` unique
//!   index instead. Only a clash against a `project_identifiers` row
//!   answers the identifier body (fixture `handlers/project.golden.json`,
//!   contract `test_create_conflicts`).
//! * `update()`-raised `ValidationError`s (default-state/estimate scope,
//!   unset-default, identifier-chars on the update path —
//!   `serializers/project.py:214-248`) are caught by the view's generic
//!   `except ValidationError` and answer the identifier-taken 409 body
//!   (`views/project.py:463-467`), not their own message.
//! * The model `save()` backstop (`db/models/project.py:274-290`) raises
//!   Django's `ValidationError`, which is a different class from DRF's, so
//!   it escapes the view's `except` chain into the base
//!   `handle_exception` 400 (`api/views/base.py:148-152`).
//! * The summary `counts` dict is built from a `set`
//!   (`views/project.py:589-595`), so its key order varies per process;
//!   the port emits `ALLOWED_PROJECT_SUMMARY_FIELDS` order deterministically.
//! * The PATCH before-image (`views/project.py:412`) serializes a plain
//!   (annotation-less) instance; missing annotation attributes render null.
//!
//! Content negotiation (PIDASHCONV-1149): both write bodies route through
//! `v1_cycles_modules::body::negotiate_body`. The project views spread
//! `{**request.data}` into a plain dict, so a form/multipart body reaches
//! the serializer as the raw `QueryDict` storage (`{key: [values]}`) and
//! always fails field validation with type errors — status and body match
//! Django. Unsupported or missing content types 415. Multipart *file* parts
//! are dropped (no project field is a file field). The `model_activity`
//! `requested_data` argument then project-form-last-wins scalarizes the form
//! map (Django's `QueryDict` JSON rendering), while validation keeps the
//! arrays.
//!
//! Fixture: `FX-H-PROJ`
//! (`rust-api/fixtures/v1_projects/handlers/project.golden.json`).
//!
//! Ported from `01a93e17216faea7bfc156b0f864cbbe420d1c52`.

use std::collections::HashMap;

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use chrono_tz::Tz;
use sea_orm::sea_query::{Alias, Condition, Expr, Func, SelectStatement, SimpleExpr};
use sea_orm::{
    ColumnTrait, ConnectionTrait, DbBackend, EntityTrait, FromQueryResult, JoinType, QueryFilter,
    QuerySelect, QueryTrait, Set,
};
use serde_json::Value;
use sqlx::PgPool;

use pidash_auth::permissions::{project, workspace};
use pidash_auth::scope::TenantScope;

use pidash_db::entity::{
    api_tokens, dev_machine, estimates, file_assets, intakes, machine_token, project_identifiers,
    project_members, project_user_properties, projects, states, user_favorites, users,
    workspace_members, workspaces,
};

use crate::license::AssetUrl;
use crate::state::AppState;
use pidash_compat::datetime::{render_datetime_opt, render_uuid, render_uuid_opt};
pub use pidash_compat::response::SERVER_ERROR_BODY;
use pidash_compat::response::{json_created, json_ok, no_content};
pub use pidash_compat::validate::{
    BLANK_MSG, INVALID_BOOL_MSG, INVALID_STR_MSG, NULL_MSG, REQUIRED_MSG,
};

// ---------------------------------------------------------------------------
// Responses
// ---------------------------------------------------------------------------

/// Exact bytes of the DRF `IsAuthenticated` denial (anonymous on a guarded
/// endpoint: `APIKeyAuthentication.authenticate` returns `None`, so
/// `permission_denied` raises `NotAuthenticated`, not `PermissionDenied`).
pub const UNAUTHENTICATED_BODY: &str =
    r#"{"detail":"Authentication credentials were not provided."}"#;
/// `APIKeyAuthentication` failure (`api/middleware/api_authentication.py`):
/// every token rejection maps to this single 403 body.
pub const INVALID_TOKEN_BODY: &str = r#"{"detail":"Given API token is not valid"}"#;
/// `handle_exception`'s `ObjectDoesNotExist` branch
/// (`api/views/base.py:154-158`): `.get()` misses on detail/archive/delete.
pub const NOT_FOUND_BODY: &str = r#"{"error":"The requested resource does not exist."}"#;
/// DRF's `Http404` rendering with an explicit message: `Project.resolve`
/// misses raise `Http404("Project not found")`, which DRF's
/// `exception_handler` re-raises as `NotFound(*exc.args)`, so the message
/// survives instead of the `"Not found."` default
/// (`db/models/project.py:213-218`).
pub const PROJECT_NOT_FOUND_BODY: &str = r#"{"detail":"Project not found"}"#;

/// Map a settings PATCH failure to the v1 denial shapes: 400s are
/// the serializer field-errors body, 403s the `{"error": ...}` view
/// body, a corrupt stored blob the generic 500.
pub fn settings_patch_denial(
    error: pidash_services::domain::project_settings::SettingsError,
) -> Denial {
    match error.status() {
        403 => Denial::ForbiddenError("You don't have the required permissions.".to_owned()),
        500 => Denial::ServerError,
        _ => Denial::FieldErrors(error.body()),
    }
}

/// NEWPIDASH-409 column/list sync for a v1 project write: the settings
/// fragment's `repos` list is authoritative for membership while a
/// legacy `repo_url`/`base_branch` change updates the matching entry,
/// refusing the write when it would duplicate another entry. The
/// duplicate refusal answers the `repo_url` field body.
fn plan_repo_sync_v1(
    instance_settings: &Value,
    instance_repo_url: &str,
    instance_base_branch: &str,
    fragment_repos: Option<&Value>,
    new_repo_url: Option<&str>,
    new_base_branch: Option<&str>,
) -> Result<pidash_services::domain::project_repos::RepoSyncPlan, Denial> {
    use pidash_services::domain::project_repos as repos;
    match repos::plan_repo_sync(
        instance_settings,
        instance_repo_url,
        instance_base_branch,
        fragment_repos,
        new_repo_url,
        new_base_branch,
    ) {
        Ok(plan) => Ok(plan),
        Err(repos::RepoSyncError::DuplicateLegacyUrl) => Err(Denial::FieldErrors(
            r#"{"repo_url":["This repository is already in the project's repository list."]}"#
                .to_owned(),
        )),
        Err(repos::RepoSyncError::InvalidFragment) => Err(Denial::ServerError),
    }
}

/// Handler failure with its exact status + body.
#[derive(Debug)]
pub enum Denial {
    /// 401, DRF `NotAuthenticated` (no `X-Api-Key` header).
    Unauthorized,
    /// 403, invalid/expired/inactive API or machine token.
    InvalidToken,
    /// 403, the DRF-default `PermissionDenied` body (no D-19 guard class
    /// sets `message`).
    Forbidden,
    /// 404, `ObjectDoesNotExist` branch.
    NotFound,
    /// 404, `{"detail":"Project not found"}` (identifier rewrite miss).
    ProjectNotFound,
    /// 400, `{"detail": ...}` (DRF `ParseError`: pagination, JSON).
    BadDetail(String),
    /// 415, DRF `select_parser` (`{"detail": ...}`): reached only by the
    /// write paths that read `request.data` (PIDASHCONV-1149).
    UnsupportedMediaType(String),
    /// 400, `{"error": ...}` (view-inline).
    BadError(String),
    /// 400, serializer `errors` dict (pre-rendered bytes, field order).
    FieldErrors(String),
    /// 404, view-inline `{"error": ...}` with a custom message.
    NotFoundError(String),
    /// 403, view-inline `{"error": ...}` (the agent-run
    /// `default_work_type` lock).
    ForbiddenError(String),
    /// 409, `{"name": ...}` / `{"identifier": ...}` (pre-rendered bytes).
    Conflict(String),
    /// 500, generic branch.
    ServerError,
}

impl Denial {
    fn status_and_body(&self) -> (StatusCode, String) {
        match self {
            Denial::Unauthorized => (StatusCode::UNAUTHORIZED, UNAUTHENTICATED_BODY.to_owned()),
            Denial::InvalidToken => (StatusCode::FORBIDDEN, INVALID_TOKEN_BODY.to_owned()),
            Denial::Forbidden => (
                StatusCode::FORBIDDEN,
                super::perms::CLASS_DENIAL_BODY.to_owned(),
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
            Denial::FieldErrors(body) | Denial::Conflict(body) => {
                let status = match self {
                    Denial::Conflict(_) => StatusCode::CONFLICT,
                    _ => StatusCode::BAD_REQUEST,
                };
                (status, body.clone())
            }
            Denial::NotFoundError(message) => (
                StatusCode::NOT_FOUND,
                format!("{{\"error\":{}}}", json_string(message)),
            ),
            Denial::ForbiddenError(message) => (
                StatusCode::FORBIDDEN,
                format!("{{\"error\":{}}}", json_string(message)),
            ),
            Denial::ServerError => (
                StatusCode::INTERNAL_SERVER_ERROR,
                SERVER_ERROR_BODY.to_owned(),
            ),
        }
    }
}

impl IntoResponse for Denial {
    fn into_response(self) -> Response {
        let (status, body) = self.status_and_body();
        Response::builder()
            .status(status)
            .header(axum::http::header::CONTENT_TYPE, "application/json")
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

// ---------------------------------------------------------------------------
// Cutover wiring
// ---------------------------------------------------------------------------

/// Route registration is the cutover granularity (the pilot `owned()`
/// pattern shared with the D-26 `app_issues` family): the owned methods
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

/// `workspaces/<slug>/projects/` owns GET+POST (`urls/project.py:16-20`).
#[allow(dead_code)]
pub fn owned_list(
    router: axum::routing::MethodRouter<AppState>,
) -> axum::routing::MethodRouter<AppState> {
    owned(router, &["GET", "POST"])
}

/// `workspaces/<slug>/projects/<pk>/` owns GET+PATCH+DELETE
/// (`urls/project.py:21-25`).
#[allow(dead_code)]
pub fn owned_detail(
    router: axum::routing::MethodRouter<AppState>,
) -> axum::routing::MethodRouter<AppState> {
    owned(router, &["GET", "PATCH", "DELETE"])
}

/// `.../<project_id>/archive/` owns POST+DELETE (`urls/project.py:26-30`).
#[allow(dead_code)]
pub fn owned_archive(
    router: axum::routing::MethodRouter<AppState>,
) -> axum::routing::MethodRouter<AppState> {
    owned(router, &["POST", "DELETE"])
}

/// `.../<project_id>/summary/` owns GET (`urls/project.py:31-35`).
#[allow(dead_code)]
pub fn owned_summary(
    router: axum::routing::MethodRouter<AppState>,
) -> axum::routing::MethodRouter<AppState> {
    owned(router, &["GET"])
}

// ---------------------------------------------------------------------------
// Query params
// ---------------------------------------------------------------------------

pub use pidash_compat::http::{fields_param, query_last, OneOrMany, QueryMap};

// ---------------------------------------------------------------------------
// Authentication
// ---------------------------------------------------------------------------

/// Decoded `api_tokens` row for [`resolve_api_token`].
/// The `api_tokens` columns the validator reads (`db/models/api.py:35-57`).
#[derive(Debug, Clone, PartialEq, FromQueryResult)]
struct ApiTokenLookup {
    token: String,
    is_active: bool,
    expired_at: Option<chrono::DateTime<chrono::Utc>>,
    user_id: uuid::Uuid,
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

/// The `file_assets` columns `asset_url` resolves on.
#[derive(Debug, Clone, PartialEq, FromQueryResult)]
struct FileAssetLookup {
    entity_type: Option<String>,
    workspace_id: Option<uuid::Uuid>,
    project_id: Option<uuid::Uuid>,
    issue_id: Option<uuid::Uuid>,
}

/// Decoded user row for [`expand_user`]: names, nullable `email`
/// (`db/models/user.py:61`), `avatar` text, avatar-asset FK, display name.
#[derive(Debug, Clone, PartialEq, FromQueryResult)]
struct ExpandUserLookup {
    first_name: String,
    last_name: String,
    email: Option<String>,
    avatar: String,
    avatar_asset_id: Option<uuid::Uuid>,
    display_name: String,
}

/// SeaORM over the request pool (a wrapper, no I/O).
fn orm(pool: &PgPool) -> sea_orm::DatabaseConnection {
    pidash_db::pool::sea_orm_connection(pool)
}

/// A row decoded by column name (SeaORM's `QueryResult`).
type Row = sea_orm::QueryResult;

/// The live `api_tokens` row with exactly this token (`deleted_at IS
/// NULL`, the `SoftDeletionManager` scope, `db/mixins.py:56-66`: a
/// soft-deleted token 403s instead of authenticating). `is_active` /
/// `expired_at` are judged by `pidash_auth::token::validate_api_token`.
async fn live_api_token<C: ConnectionTrait>(
    db: &C,
    presented: &str,
) -> Result<Option<ApiTokenLookup>, sea_orm::DbErr> {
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

/// `MachineToken` by `token_hash`, LEFT JOIN `dev_machine` for its
/// revocation (`api_authentication.py:47-70`). No liveness scope: the
/// table has no soft delete.
async fn machine_token_with_device<C: ConnectionTrait>(
    db: &C,
    token_hash: &str,
) -> Result<Option<MachineTokenLookup>, sea_orm::DbErr> {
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
) -> Result<bool, sea_orm::DbErr> {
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
) -> Result<Option<String>, sea_orm::DbErr> {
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
) -> Result<Option<uuid::Uuid>, sea_orm::DbErr> {
    workspaces::Entity::find()
        .select_only()
        .column(workspaces::Column::Id)
        .filter(workspaces::Column::Slug.eq(slug))
        .into_tuple()
        .one(db)
        .await
}

/// Map a database/driver failure to the generic 500 while logging the site
/// and error for operators (no secrets: messages never include tokens).
fn db_error<E: std::fmt::Display>(error: E, site: &str) -> Denial {
    tracing::warn!(%error, site, "v1_projects database failure");
    Denial::ServerError
}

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

/// `_rewrite_project_kwarg` (`api/views/base.py:51-98`): a slug-or-UUID
/// `project_id` (or `pk` on the `project` URL name) becomes the canonical
/// project UUID before permission checks. UUID-looking input passes through
/// unverified (the view body 404/403s it as before); misses answer the
/// `{"detail":"Project not found"}` 404. Only the detail/archive/summary
/// routes rewrite; the list route has no project kwarg.
pub async fn rewrite_project_id(
    pool: &PgPool,
    workspace_slug: &str,
    raw: &str,
) -> Result<uuid::Uuid, Denial> {
    use pidash_db::v1_projects::models::project::{classify_lookup, ProjectLookup};
    use pidash_db::v1_projects::queries_projmem as q;
    let scope = q::TenantScope {
        workspace_slug,
        actor_id: uuid::Uuid::nil(),
    };
    match classify_lookup(raw) {
        ProjectLookup::Pk(id) => Ok(id),
        ProjectLookup::Identifier(_) => q::fetch_project_id(&orm(pool), &scope, raw)
            .await
            .map_err(|error| db_error(error, "ws-role"))?
            .ok_or(Denial::ProjectNotFound),
    }
}

/// Fetch the `ProjectBasePermission` facts for `(workspace, user,
/// project)` exactly as the guard filters them
/// (`app/permissions/project.py:13-55`): workspace membership (any role,
/// active), workspace admin-or-member, workspace admin, project membership
/// (any role / admin, active, workspace-scoped).
pub async fn project_base_facts(
    pool: &PgPool,
    workspace_id: &uuid::Uuid,
    workspace_slug: &str,
    user_id: &uuid::Uuid,
    project_id: &uuid::Uuid,
) -> Result<project::ProjectFacts, Denial> {
    let ws_member: bool = ws_has_role(pool, workspace_id, user_id, &[20, 15, 5]).await?;
    let ws_admin_or_member: bool = ws_has_role(pool, workspace_id, user_id, &[20, 15]).await?;
    let ws_admin: bool = ws_has_role(pool, workspace_id, user_id, &[20]).await?;
    let (proj_member, proj_admin, proj_admin_or_member) =
        project_roles(pool, workspace_id, user_id, project_id).await?;
    Ok(project::ProjectFacts {
        workspace: pidash_types::WorkspaceId::from(workspace_slug.to_owned()),
        project_id: pidash_types::ProjectId::from(project_id.to_string()),
        authenticated: true,
        is_workspace_member: ws_member,
        has_workspace_admin_or_member: ws_admin_or_member,
        is_workspace_admin: ws_admin,
        is_project_member: proj_member,
        is_project_admin: proj_admin,
        has_project_admin_or_member: proj_admin_or_member,
        has_identifier_membership: false,
        has_project_identifier: false,
    })
}

async fn ws_has_role(
    pool: &PgPool,
    workspace_id: &uuid::Uuid,
    user_id: &uuid::Uuid,
    roles: &[i32],
) -> Result<bool, Denial> {
    // `role` is `smallint` (`PositiveSmallIntegerField`); SeaORM reads it
    // as `i16`, so narrow the `i32` call-site values.
    let roles_i16: Vec<i16> = roles
        .iter()
        .map(|r| i16::try_from(*r).unwrap_or(i16::MAX))
        .collect();
    let hit: Option<uuid::Uuid> = workspace_members::Entity::find()
        .select_only()
        .column(workspace_members::Column::Id)
        .filter(workspace_members::Column::WorkspaceId.eq(*workspace_id))
        .filter(workspace_members::Column::MemberId.eq(*user_id))
        .filter(workspace_members::Column::Role.is_in(roles_i16))
        .filter(workspace_members::Column::IsActive.eq(true))
        .filter(workspace_members::Column::DeletedAt.is_null())
        .limit(1)
        .into_tuple()
        .one(&orm(pool))
        .await
        .map_err(|error| db_error(error, "project-roles"))?;
    Ok(hit.is_some())
}

async fn project_roles(
    pool: &PgPool,
    workspace_id: &uuid::Uuid,
    user_id: &uuid::Uuid,
    project_id: &uuid::Uuid,
) -> Result<(bool, bool, bool), Denial> {
    // `role` is `smallint`: read `i16` and compare as integers.
    let roles: Vec<i16> = project_members::Entity::find()
        .select_only()
        .column(project_members::Column::Role)
        .filter(project_members::Column::WorkspaceId.eq(*workspace_id))
        .filter(project_members::Column::MemberId.eq(*user_id))
        .filter(project_members::Column::ProjectId.eq(*project_id))
        .filter(project_members::Column::IsActive.eq(true))
        .filter(project_members::Column::DeletedAt.is_null())
        .into_tuple()
        .all(&orm(pool))
        .await
        .map_err(|error| db_error(error, "project-roles"))?;
    Ok((
        !roles.is_empty(),
        roles.contains(&20),
        roles.iter().any(|r| *r == 20 || *r == 15),
    ))
}

/// Fetch the `WorkSpaceAdminPermission` facts (`workspace.py:61-71`):
/// active workspace membership with role ADMIN or MEMBER.
pub async fn workspace_admin_facts(
    pool: &PgPool,
    workspace_slug: &str,
    workspace_id: &uuid::Uuid,
    user_id: &uuid::Uuid,
) -> Result<workspace::WorkspaceFacts, Denial> {
    let admin_or_member = ws_has_role(pool, workspace_id, user_id, &[20, 15]).await?;
    let admin = ws_has_role(pool, workspace_id, user_id, &[20]).await?;
    let member = ws_has_role(pool, workspace_id, user_id, &[20, 15, 5]).await?;
    Ok(workspace::WorkspaceFacts {
        workspace: pidash_types::WorkspaceId::from(workspace_slug.to_owned()),
        authenticated: true,
        has_admin_or_member_role: admin_or_member,
        has_admin_role: admin,
        is_member: member,
        is_admin_unfiltered: admin,
    })
}

// ---------------------------------------------------------------------------
// Read-shape rendering (`ProjectSerializer`, serializers/project.py:251-353)
// ---------------------------------------------------------------------------

/// Canonical wire order: `[pk] + declared annotation fields + concrete
/// model fields + forward relations` (DRF `get_default_field_names`,
/// verified against DRF 3.18.1). The renderer walks this order and keeps
/// the `fields` subset, so `?fields=` answers stay in declaration order
/// exactly like `_filter_fields` popping from the ordered field dict.
const READ_FIELD_ORDER: &[&str] = &[
    "id",
    "total_members",
    "total_cycles",
    "total_modules",
    "is_member",
    "sort_order",
    "member_role",
    "is_deployed",
    "cover_image_url",
    "created_at",
    "updated_at",
    "deleted_at",
    "name",
    "description",
    "project_context",
    "description_text",
    "description_html",
    "network",
    "identifier",
    "emoji",
    "icon_prop",
    "module_view",
    "cycle_view",
    "issue_views_view",
    "page_view",
    "intake_view",
    "is_time_tracking_enabled",
    "is_issue_type_enabled",
    "is_default",
    "guest_view_all_features",
    "members_can_edit_states",
    "cover_image",
    "archive_in",
    "close_in",
    "logo_props",
    "archived_at",
    "timezone",
    "external_source",
    "external_id",
    "repo_url",
    "base_branch",
    // NEWPIDASH-409: merged `settings.repos` + legacy columns. Django
    // renders no `repos` key (differences ledger).
    "repos",
    "agent_default_interval_seconds",
    "agent_default_max_ticks",
    "agent_review_default_interval_seconds",
    "agent_test_default_interval_seconds",
    "agent_ticking_enabled",
    "default_agent_executor",
    "dedicated_runner_lost_action",
    "default_work_type",
    "settings",
    "created_by",
    "updated_by",
    "workspace",
    "default_assignee",
    "project_lead",
    "cover_image_asset",
    "estimate",
    "default_state",
];

/// Annotation values for one project row. `sort_order` is `Some` only on
/// the list-GET statement; every other response reads null (fixture
/// `FX-PROJ-SER`, `ser_project::READ_ANNOTATION_FIELDS`).
pub struct ReadAnnotations {
    pub total_members: i64,
    pub total_cycles: i64,
    pub total_modules: i64,
    pub is_member: bool,
    pub sort_order: Option<f64>,
    pub member_role: Option<i32>,
    pub is_deployed: bool,
}

fn row_string(row: &Row, col: &str) -> Result<String, Denial> {
    row.try_get("", col).map_err(|_| Denial::ServerError)
}

fn row_string_opt(row: &Row, col: &str) -> Result<Option<String>, Denial> {
    row.try_get("", col).map_err(|_| Denial::ServerError)
}

fn row_uuid_opt(row: &Row, col: &str) -> Result<Option<uuid::Uuid>, Denial> {
    row.try_get("", col).map_err(|_| Denial::ServerError)
}

fn row_bool(row: &Row, col: &str) -> Result<bool, Denial> {
    row.try_get("", col).map_err(|_| Denial::ServerError)
}

fn row_i32(row: &Row, col: &str) -> Result<i32, Denial> {
    row.try_get("", col).map_err(|_| Denial::ServerError)
}

/// `projects.network` is `PositiveSmallIntegerField` (INT2); decode i16
/// and widen (same hazard as the `member_role` fix in PIDASHCONV-478).
fn row_i16_as_i32(row: &Row, col: &str) -> Result<i32, Denial> {
    let v: i16 = row.try_get("", col).map_err(|_| Denial::ServerError)?;
    Ok(i32::from(v))
}

fn row_json_opt(row: &Row, col: &str) -> Result<Value, Denial> {
    let value: Option<Value> = row.try_get("", col).map_err(|_| Denial::ServerError)?;
    Ok(value.unwrap_or(Value::Null))
}

/// `Project.cover_image_url` (`db/models/project.py:175-185`): the cover
/// asset's URL when an asset is attached — used *verbatim*, so an unmapped
/// entity type renders `null` and a NULL-workspace attachment/description
/// omits the key — else the `cover_image` text when non-empty, else `None`.
/// The asset branch applies `FileAsset.asset_url` (`db/models/asset.py:80-98`)
/// through [`file_asset_url`].
async fn cover_image_url(
    pool: &PgPool,
    asset_id: Option<uuid::Uuid>,
    cover_image: Option<&str>,
) -> Result<AssetUrl, Denial> {
    if let Some(id) = asset_id {
        return file_asset_url(pool, &id).await;
    }
    Ok(AssetUrl::Present(
        cover_image.filter(|s| !s.is_empty()).map(str::to_owned),
    ))
}

/// `FileAsset.asset_url` for one asset row, resolved unscoped (the forward-FK
/// descriptor reads through `_base_manager`). The entity-type map lives once,
/// in [`crate::license::file_asset_url`]: `Present(Some(url))` renders the
/// URL, `Present(None)` renders JSON null (a NULL/unmapped `entity_type`),
/// and `Skip` drops the key — the plain `AttributeError` from `None.slug` on
/// an attachment/description asset with a NULL workspace, which DRF's
/// `Field.get_attribute` (`fields.py:445-451`) turns into `SkipField` for a
/// read-only field.
async fn file_asset_url(pool: &PgPool, asset_id: &uuid::Uuid) -> Result<AssetUrl, Denial> {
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
        .map_err(|_| Denial::ServerError)?;
    let Some(FileAssetLookup {
        entity_type,
        workspace_id,
        project_id,
        issue_id,
    }) = row
    else {
        // Forward-FK row gone (FK-unreachable in practice): the missing
        // attribute reads as null.
        return Ok(AssetUrl::Present(None));
    };
    let workspace_slug: Option<String> = match workspace_id {
        Some(id) => workspaces::Entity::find()
            .select_only()
            .column(workspaces::Column::Slug)
            .filter(workspaces::Column::Id.eq(id))
            .into_tuple()
            .one(&orm(pool))
            .await
            .map_err(|_| Denial::ServerError)?,
        None => None,
    };
    Ok(crate::license::file_asset_url(
        asset_id,
        entity_type.as_deref(),
        workspace_id.as_ref(),
        project_id.as_ref(),
        issue_id.as_ref(),
        workspace_slug.as_deref(),
    ))
}

/// Render one project row in `ProjectSerializer` bytes: annotations, then
/// every model field, FKs as pk strings, datetimes in the request zone,
/// `fields`-filtered in declaration order, `expand` applied afterwards.
///
/// Annotation presence (`Field.get_attribute` → `SkipField` on missing
/// attributes, `fields.py:448-453`): `ann=None` (the PATCH before-image
/// over a plain instance) omits all 8 annotation keys;
/// `with_sort_order=false` (detail/create/update querysets, which never
/// annotate it) omits only `sort_order`; the list GET renders all 8
/// (`sort_order` null when the caller holds no membership row).
#[allow(clippy::too_many_arguments)]
pub async fn render_project(
    pool: &PgPool,
    row: &Row,
    ann: Option<&ReadAnnotations>,
    with_sort_order: bool,
    tz: &Tz,
    fields: Option<&[String]>,
    expand: Option<&[String]>,
    actor: &uuid::Uuid,
) -> Result<String, Denial> {
    let keep = |key: &str| fields.map(|f| f.iter().any(|v| v == key)).unwrap_or(true);
    let mut map = serde_json::Map::with_capacity(READ_FIELD_ORDER.len());
    let put = |map: &mut serde_json::Map<String, Value>, key: &str, value: Value| {
        if keep(key) {
            map.insert(key.to_owned(), value);
        }
    };

    let id: uuid::Uuid = row.try_get("", "id").map_err(|_| Denial::ServerError)?;
    put(&mut map, "id", render_uuid(&id));
    if let Some(ann) = ann {
        put(&mut map, "total_members", Value::from(ann.total_members));
        put(&mut map, "total_cycles", Value::from(ann.total_cycles));
        put(&mut map, "total_modules", Value::from(ann.total_modules));
        put(&mut map, "is_member", Value::from(ann.is_member));
        if with_sort_order {
            put(
                &mut map,
                "sort_order",
                ann.sort_order
                    .map(|v| {
                        serde_json::Number::from_f64(v)
                            .map(Value::Number)
                            .unwrap_or(Value::Null)
                    })
                    .unwrap_or(Value::Null),
            );
        }
        put(
            &mut map,
            "member_role",
            ann.member_role.map(Value::from).unwrap_or(Value::Null),
        );
        put(&mut map, "is_deployed", Value::from(ann.is_deployed));
    }
    let asset_id: Option<uuid::Uuid> = row_uuid_opt(row, "cover_image_asset_id")?;
    let cover_text: Option<String> = row_string_opt(row, "cover_image")?;
    match cover_image_url(pool, asset_id, cover_text.as_deref()).await? {
        AssetUrl::Present(url) => put(
            &mut map,
            "cover_image_url",
            url.map(Value::String).unwrap_or(Value::Null),
        ),
        // DRF `SkipField`: a read-only field whose source raises a plain
        // `AttributeError` leaves its key out of the response entirely.
        AssetUrl::Skip => {}
    }

    let created_at: chrono::DateTime<chrono::Utc> = row
        .try_get("", "created_at")
        .map_err(|_| Denial::ServerError)?;
    let updated_at: chrono::DateTime<chrono::Utc> = row
        .try_get("", "updated_at")
        .map_err(|_| Denial::ServerError)?;
    let deleted_at: Option<chrono::DateTime<chrono::Utc>> = row
        .try_get("", "deleted_at")
        .map_err(|_| Denial::ServerError)?;
    let archived_at: Option<chrono::DateTime<chrono::Utc>> = row
        .try_get("", "archived_at")
        .map_err(|_| Denial::ServerError)?;
    put(
        &mut map,
        "created_at",
        Value::String(crate::serializer::render_datetime_in(&created_at, tz)),
    );
    put(
        &mut map,
        "updated_at",
        Value::String(crate::serializer::render_datetime_in(&updated_at, tz)),
    );
    put(&mut map, "deleted_at", render_datetime_opt(&deleted_at, tz));
    let settings_raw: Value = row
        .try_get("", "settings")
        .map_err(|_| Denial::ServerError)?;
    put(&mut map, "name", Value::String(row_string(row, "name")?));
    let project_description = row_string_opt(row, "description")?.unwrap_or_default();
    put(
        &mut map,
        "description",
        Value::String(project_description.clone()),
    );
    // PDASHOSS01-294: the stored agent-facing context (empty while
    // unset); detail/create/update only (list rows omit it).
    if !with_sort_order {
        put(
            &mut map,
            "project_context",
            Value::String(
                pidash_services::domain::project_settings::project_context_of(&settings_raw)
                    .unwrap_or_default(),
            ),
        );
    }
    put(
        &mut map,
        "description_text",
        row_json_opt(row, "description_text")?,
    );
    put(
        &mut map,
        "description_html",
        row_json_opt(row, "description_html")?,
    );
    put(
        &mut map,
        "network",
        Value::from(row_i16_as_i32(row, "network")?),
    );
    put(
        &mut map,
        "identifier",
        Value::String(row_string(row, "identifier")?),
    );
    put(
        &mut map,
        "emoji",
        row_string_opt(row, "emoji")?
            .map(Value::String)
            .unwrap_or(Value::Null),
    );
    put(&mut map, "icon_prop", row_json_opt(row, "icon_prop")?);
    for key in [
        "module_view",
        "cycle_view",
        "issue_views_view",
        "page_view",
        "intake_view",
        "is_time_tracking_enabled",
        "is_issue_type_enabled",
        "is_default",
        "guest_view_all_features",
        "members_can_edit_states",
    ] {
        put(&mut map, key, Value::from(row_bool(row, key)?));
    }
    put(
        &mut map,
        "cover_image",
        cover_text.map(Value::String).unwrap_or(Value::Null),
    );
    put(
        &mut map,
        "archive_in",
        Value::from(row_i32(row, "archive_in")?),
    );
    put(&mut map, "close_in", Value::from(row_i32(row, "close_in")?));
    put(&mut map, "logo_props", row_json_opt(row, "logo_props")?);
    put(
        &mut map,
        "archived_at",
        render_datetime_opt(&archived_at, tz),
    );
    put(
        &mut map,
        "timezone",
        Value::String(row_string(row, "timezone")?),
    );
    put(
        &mut map,
        "external_source",
        row_string_opt(row, "external_source")?
            .map(Value::String)
            .unwrap_or(Value::Null),
    );
    put(
        &mut map,
        "external_id",
        row_string_opt(row, "external_id")?
            .map(Value::String)
            .unwrap_or(Value::Null),
    );
    put(
        &mut map,
        "repo_url",
        Value::String(row_string_opt(row, "repo_url")?.unwrap_or_default()),
    );
    put(
        &mut map,
        "base_branch",
        Value::String(row_string_opt(row, "base_branch")?.unwrap_or("main".to_owned())),
    );
    // NEWPIDASH-409: merged `settings.repos` + legacy columns. Any
    // reader triggers the temporary copy when the legacy repo is
    // otherwise unlisted; every other case writes nothing.
    let repo_url_value: String = row_string_opt(row, "repo_url")?.unwrap_or_default();
    let stored_repos = pidash_services::domain::project_repos::repos_from_stored(&settings_raw);
    let merged_repos = pidash_services::domain::project_repos::merged_project_repos(
        pool,
        id,
        &stored_repos,
        &repo_url_value,
        *actor,
        chrono::Utc::now(),
    )
    .await
    .map_err(|_| Denial::ServerError)?;
    put(
        &mut map,
        "repos",
        serde_json::to_value(pidash_services::domain::project_repos::render_repos(
            &merged_repos,
        ))
        .map_err(|_| Denial::ServerError)?,
    );
    for key in [
        "agent_default_interval_seconds",
        "agent_default_max_ticks",
        "agent_review_default_interval_seconds",
        "agent_test_default_interval_seconds",
    ] {
        let v: i32 = row.try_get("", key).map_err(|_| Denial::ServerError)?;
        put(&mut map, key, Value::from(v));
    }
    put(
        &mut map,
        "agent_ticking_enabled",
        Value::from(row_bool(row, "agent_ticking_enabled")?),
    );
    put(
        &mut map,
        "default_agent_executor",
        Value::String(row_string(row, "default_agent_executor")?),
    );
    put(
        &mut map,
        "dedicated_runner_lost_action",
        Value::String(row_string(row, "dedicated_runner_lost_action")?),
    );
    // PDASHOSS01-234: the resolved work-type key (`ProjectSerializer`
    // `fields="__all__"` renders the model column verbatim, right after
    // `dedicated_runner_lost_action` in model definition order).
    put(
        &mut map,
        "default_work_type",
        Value::String(row_string(row, "default_work_type")?),
    );
    // NEWPIDASH-278: validated settings with defaults filled in.
    let mut settings = pidash_services::domain::project_settings::parse_row_settings(&settings_raw)
        .map(|parsed| pidash_services::domain::project_settings::render(&parsed.settings))
        .map_err(|_| Denial::ServerError)?;
    if with_sort_order {
        // PDASHOSS01-294: keep `project_context` out of list payloads,
        // including the nested settings bag.
        if let Some(object) = settings.as_object_mut() {
            object.remove("project_context");
        }
    }
    put(&mut map, "settings", settings);
    put(
        &mut map,
        "created_by",
        render_uuid_opt(&row_uuid_opt(row, "created_by_id")?),
    );
    put(
        &mut map,
        "updated_by",
        render_uuid_opt(&row_uuid_opt(row, "updated_by_id")?),
    );
    let workspace_id: uuid::Uuid = row
        .try_get("", "workspace_id")
        .map_err(|_| Denial::ServerError)?;
    put(&mut map, "workspace", render_uuid(&workspace_id));
    put(
        &mut map,
        "default_assignee",
        render_uuid_opt(&row_uuid_opt(row, "default_assignee_id")?),
    );
    put(
        &mut map,
        "project_lead",
        render_uuid_opt(&row_uuid_opt(row, "project_lead_id")?),
    );
    put(&mut map, "cover_image_asset", render_uuid_opt(&asset_id));
    put(
        &mut map,
        "estimate",
        render_uuid_opt(&row_uuid_opt(row, "estimate_id")?),
    );
    put(
        &mut map,
        "default_state",
        render_uuid_opt(&row_uuid_opt(row, "default_state_id")?),
    );

    // `BaseSerializer.to_representation` expand (`serializers/base.py:71+`):
    // gated on `expand in self.fields` — the fields-filtered serializer
    // field set — not on presence in the rendered output. Mapped FKs render
    // their lite serializer in place, anything else reads the `<key>_id`
    // attribute (null when absent); declared-but-skipped keys (`sort_order`
    // on detail, `SkipField` keys) are appended, like the Django dict
    // assignment (`serializers/base.py:108-116`).
    if let Some(keys) = expand {
        for key in keys {
            // Unknown keys, and keys cut by `?fields=`, are ignored —
            // never appended (`_filter_fields` pops them from the ordered
            // field dict, `serializers/base.py:28-30,62-68`).
            let declared = READ_FIELD_ORDER.contains(&key.as_str()) && keep(key);
            if !declared {
                continue;
            }
            let expanded = match key.as_str() {
                "workspace" => expand_workspace(pool, &workspace_id).await?,
                "default_assignee" | "project_lead" | "created_by" | "updated_by" => {
                    let col = format!("{key}_id");
                    // `created_by`/`updated_by` share the audit attnames.
                    let attname = match key.as_str() {
                        "created_by" => "created_by_id",
                        "updated_by" => "updated_by_id",
                        _ => col.as_str(),
                    };
                    match row_uuid_opt(row, attname)? {
                        Some(uid) => expand_user(pool, &uid).await?,
                        // `expansion[expand](None).data` renders `{}` for a
                        // null FK (`serializers/base.py:108-113`, probed:
                        // `UserLiteSerializer(None).data == {}`).
                        None => Value::Object(serde_json::Map::new()),
                    }
                }
                _ => {
                    let attname = format!("{key}_id");
                    match row.try_get::<Option<uuid::Uuid>>("", attname.as_str()) {
                        Ok(v) => render_uuid_opt(&v),
                        // `getattr(instance, f"{expand}_id", None)`:
                        // plain columns have no `<key>_id` attribute, so
                        // they render null — never the column text.
                        Err(_) => Value::Null,
                    }
                }
            };
            map.insert(key.clone(), expanded);
        }
    }

    serde_json::to_string(&Value::Object(map)).map_err(|_| Denial::ServerError)
}

/// `expand=workspace`: `WorkspaceLiteSerializer` (`workspace.py:10-21`):
/// `{"name", "slug", "id"}` in field order.
async fn expand_workspace(pool: &PgPool, workspace_id: &uuid::Uuid) -> Result<Value, Denial> {
    let row: Option<(String, String)> = workspaces::Entity::find()
        .select_only()
        .columns([workspaces::Column::Name, workspaces::Column::Slug])
        .filter(workspaces::Column::Id.eq(*workspace_id))
        .into_tuple()
        .one(&orm(pool))
        .await
        .map_err(|_| Denial::ServerError)?;
    Ok(match row {
        Some((name, slug)) => {
            let mut map = serde_json::Map::with_capacity(3);
            map.insert("name".to_owned(), Value::String(name));
            map.insert("slug".to_owned(), Value::String(slug));
            map.insert("id".to_owned(), render_uuid(workspace_id));
            Value::Object(map)
        }
        None => Value::Null,
    })
}

/// `expand=<user fk>`: `UserLiteSerializer` via the ported
/// `user_lite_to_representation` kernel (FX-COLLAB-SER); a missing user
/// row renders null like `getattr` on a dead FK. `email` is nullable
/// (`CharField(null=True)`, `db/models/user.py:61`); `None` renders null.
async fn expand_user(pool: &PgPool, user_id: &uuid::Uuid) -> Result<Value, Denial> {
    let row = users::Entity::find()
        .select_only()
        .columns([
            users::Column::FirstName,
            users::Column::LastName,
            users::Column::Email,
            users::Column::Avatar,
            users::Column::AvatarAssetId,
            users::Column::DisplayName,
        ])
        .filter(users::Column::Id.eq(*user_id))
        .into_model::<ExpandUserLookup>()
        .one(&orm(pool))
        .await
        .map_err(|_| Denial::ServerError)?;
    let Some(ExpandUserLookup {
        first_name,
        last_name,
        email,
        avatar,
        avatar_asset_id: avatar_asset,
        display_name,
    }) = row
    else {
        return Ok(Value::Null);
    };
    let avatar_url = match avatar_asset {
        Some(id) => match file_asset_url(pool, &id).await? {
            AssetUrl::Present(url) => url,
            // `UserLiteSerializer` renders a fixed `avatar_url` slot (a
            // foundation-crate kernel cannot drop the key), so a
            // NULL-workspace attachment/description asset keeps rendering
            // null here; the pinned contract
            // `test_expand_user_avatar_asset_unresolvable_renders_null`
            // fixes this slot's shape.
            AssetUrl::Skip => None,
        },
        None => None,
    };
    let avatar_url = pidash_services::v1_projects::ser_collab::resolve_avatar_url(
        avatar_asset.is_some(),
        avatar_url.as_deref(),
        &avatar,
    );
    let id = user_id.to_string();
    let lite_row = pidash_services::v1_projects::ser_collab::UserLiteRow {
        id: &id,
        first_name: &first_name,
        last_name: &last_name,
        email: email.as_deref(),
        avatar: &avatar,
        avatar_url,
        display_name: &display_name,
    };
    let view = pidash_services::v1_projects::ser_collab::user_lite_to_representation(&lite_row);
    serde_json::to_value(&view).map_err(|_| Denial::ServerError)
}

/// Check the `ProjectBasePermission` gate for `method`; deny with the
/// class body on failure.
pub async fn require_project_base(
    pool: &PgPool,
    workspace_id: &uuid::Uuid,
    workspace_slug: &str,
    user_id: &uuid::Uuid,
    project_id: Option<&uuid::Uuid>,
    method: &str,
) -> Result<(), Denial> {
    use super::perms::{decide, gate_for, V1Route};
    // The gate needs a project id; list/create carry none, so the POST
    // branch (workspace-scoped only) decides on empty project facts.
    let nil = uuid::Uuid::nil();
    let pid = project_id.unwrap_or(&nil);
    let facts = project_base_facts(pool, workspace_id, workspace_slug, user_id, pid).await?;
    let scope = TenantScope::new(pidash_types::WorkspaceId::from(workspace_slug.to_owned()));
    // Route identity only selects the gate family here; all four project
    // routes carry `ProjectBasePermission`.
    let gate = gate_for(V1Route::ProjectList, method);
    let mutation = project::StateMutationFacts {
        authenticated: true,
        project_role: None,
        members_can_edit_states: false,
        is_workspace_admin: false,
    };
    if decide(
        gate,
        method,
        &scope,
        &facts,
        &workspace::WorkspaceFacts {
            workspace: pidash_types::WorkspaceId::from(workspace_slug.to_owned()),
            authenticated: true,
            has_admin_or_member_role: false,
            has_admin_role: false,
            is_member: false,
            is_admin_unfiltered: false,
        },
        &mutation,
    ) {
        Ok(())
    } else {
        Err(Denial::Forbidden)
    }
}

// ---------------------------------------------------------------------------
// Request bodies + DRF field coercion
// ---------------------------------------------------------------------------

/// Parse the request body the way DRF's `JSONParser` does for these views:
/// empty → `{}`; malformed → `ParseError` 400; non-object JSON → the
/// `non_field_errors` shape `is_valid` answers for non-dict data (DRF type
/// names). The text after `JSON parse error - ` comes from this engine's
/// scanner, not CPython's — status and key are the contract (same precedent
/// as the assistant config handlers).
pub fn parse_body(raw: &[u8]) -> Result<serde_json::Map<String, Value>, Denial> {
    if raw.is_empty() {
        return Ok(serde_json::Map::new());
    }
    match serde_json::from_slice::<Value>(raw) {
        Ok(Value::Object(map)) => Ok(map),
        Ok(other) => {
            let kind = match &other {
                Value::Array(_) => "list",
                Value::String(_) => "str",
                Value::Number(_) => {
                    if other.as_i64().is_some() {
                        "int"
                    } else {
                        "float"
                    }
                }
                Value::Bool(_) => "bool",
                Value::Null => "NoneType",
                Value::Object(_) => unreachable!("matched above"),
            };
            Err(Denial::FieldErrors(format!(
                "{{\"non_field_errors\":[\"Invalid data. Expected a dictionary, but got {kind}.\"]}}"
            )))
        }
        Err(error) => Err(Denial::BadDetail(format!("JSON parse error - {error}"))),
    }
}

/// Every writable project field (`ProjectCreateSerializer.Meta.fields` plus
/// the update-only extras). The project views build the serializer input as
/// `data={**request.data}` — a *plain* dict — so a form/multipart body
/// arrives as the raw `QueryDict` storage: every key is its list of raw
/// values, not DRF's per-field `get_value` shape the cycle/module views see
/// (they pass `request.data` itself). Listing every writable field here
/// makes the shared layer hand back those lists; unknown keys never reach
/// `coerce_write`, which iterates the field order only.
const PROJECT_LIST_FIELDS: &[&str] = &[
    "name",
    "description",
    "project_context",
    "project_lead",
    "default_assignee",
    "identifier",
    "icon_prop",
    "emoji",
    "cover_image",
    "module_view",
    "cycle_view",
    "issue_views_view",
    "page_view",
    "intake_view",
    "guest_view_all_features",
    "members_can_edit_states",
    "archive_in",
    "close_in",
    "timezone",
    "external_source",
    "external_id",
    "is_issue_type_enabled",
    "is_time_tracking_enabled",
    "is_default",
    "repo_url",
    "base_branch",
    "default_agent_executor",
    "default_work_type",
    "default_state",
    "estimate",
];

/// Project write-path body spec: all fields arrive as arrays (the
/// `{**request.data}` spread), no blank-input skips.
const PROJECT_BODY_SPEC: crate::v1_cycles_modules::body::BodySpec =
    crate::v1_cycles_modules::body::BodySpec {
        list_fields: PROJECT_LIST_FIELDS,
        skip_blank_fields: &[],
    };

/// Content-negotiated project write body (PIDASHCONV-1149): empty bodies are
/// `{}`, form/multipart arrives as the raw value map (`{key: [values]}`),
/// JSON keeps the existing serde + `JSON parse error` mapping over the
/// decoded text, and a media type no DRF parser accepts (or a missing
/// `Content-Type` with a body) is the 415. The trailing flag reports HTML
/// (form/multipart) input for the PATCH `intake_view` `.get` rule.
///
/// Multipart *file* parts are dropped: no project field is a file field, so
/// a text-only multipart request is the whole named surface (see PR notes).
fn parse_write_body(
    headers: &HeaderMap,
    body: &[u8],
) -> Result<(serde_json::Map<String, Value>, bool), Denial> {
    use crate::v1_cycles_modules::body::{negotiate_body, BodyError, NegotiatedBody};
    match negotiate_body(headers, body, &PROJECT_BODY_SPEC) {
        Err(BodyError::UnsupportedMediaType(detail)) => Err(Denial::UnsupportedMediaType(detail)),
        Err(BodyError::ParseDetail(detail)) => Err(Denial::BadDetail(detail)),
        Err(BodyError::ServerError) => Err(Denial::ServerError),
        Ok(NegotiatedBody::Empty) => Ok((serde_json::Map::new(), false)),
        Ok(NegotiatedBody::JsonText { text, .. }) => Ok((parse_body(text.as_bytes())?, false)),
        Ok(NegotiatedBody::Form { map, .. }) => Ok((map, true)),
    }
}

/// The `model_activity.delay(...)` `requested_data` argument built from the
/// negotiated write map (PIDASHCONV-1149).
///
/// Django passes `requested_data=request.data`, which is a `QueryDict` for a
/// form body; Celery's JSON serializer renders that as one scalar per key
/// (last value wins), while the negotiated map still holds the raw lists the
/// serializer validated against. Form input therefore projects each project
/// field to its final value here — after validation, which keeps the arrays.
/// In place: the map can nest to the request cap and `Map::clone` recurses.
fn activity_requested(mut map: serde_json::Map<String, Value>, from_form: bool) -> Value {
    if from_form {
        crate::v1_cycles_modules::body::project_list_scalars(
            &mut map,
            PROJECT_BODY_SPEC.list_fields,
        );
    }
    Value::Object(map)
}

/// How a field failed coercion.
#[derive(Debug)]
enum CoerceFail {
    /// A field error message for the errors dict.
    Msg(String),
}

/// One coerced value.
#[derive(Debug, Clone)]
pub enum FieldValue {
    Str(String),
    OptStr(Option<String>),
    Bool(bool),
    Int(i32),
    Fk(Option<uuid::Uuid>),
    Json(Value),
}

pub const INVALID_INT_MSG: &str = "A valid integer is required.";
pub const INVALID_JSON_MSG: &str = "Value must be valid JSON.";
pub const NULL_CHAR_MSG: &str = "Null characters are not allowed.";

fn max_length_msg(max: usize) -> String {
    format!("Ensure this field has no more than {max} characters.")
}

fn min_value_msg(min: i32) -> String {
    format!("Ensure this value is greater than or equal to {min}.")
}

fn max_value_msg(max: i32) -> String {
    format!("Ensure this value is less than or equal to {max}.")
}

fn invalid_choice_msg(input: &str) -> String {
    format!("\"{input}\" is not a valid choice.")
}

/// `CharField.run_validation` + `to_internal_value` (DRF `fields.py`):
/// whitespace-only input fails `blank` first (when not allowed), numbers
/// coerce to strings, bools/composites fail, over-long values fail after
/// trimming, then the null/surrogate guards run as validators.
fn coerce_char(
    value: &Value,
    allow_blank: bool,
    max_length: Option<usize>,
) -> Result<String, CoerceFail> {
    let raw = match value {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        _ => return Err(CoerceFail::Msg(INVALID_STR_MSG.to_owned())),
    };
    if raw.is_empty() || raw.trim().is_empty() {
        if !allow_blank {
            return Err(CoerceFail::Msg(BLANK_MSG.to_owned()));
        }
        return Ok(String::new());
    }
    let trimmed = raw.trim().to_owned();
    if let Some(max) = max_length {
        if trimmed.chars().count() > max {
            return Err(CoerceFail::Msg(max_length_msg(max)));
        }
    }
    if trimmed.contains('\u{0}') {
        return Err(CoerceFail::Msg(NULL_CHAR_MSG.to_owned()));
    }
    if let Some(ch) = trimmed
        .chars()
        .find(|c| (0xD800..=0xDFFF).contains(&(*c as u32)))
    {
        return Err(CoerceFail::Msg(format!(
            "Surrogate characters are not allowed: U+{:X}.",
            ch as u32
        )));
    }
    Ok(trimmed)
}

/// `BooleanField.to_internal_value`: the `TRUE_VALUES` / `FALSE_VALUES`
/// sets (case-insensitive for strings); `1`/`1.0` count as true,
/// `0`/`0.0` as false; null and everything else fail.
fn coerce_bool(value: &Value) -> Result<bool, CoerceFail> {
    const TRUES: &[&str] = &["t", "y", "yes", "true", "on", "1"];
    const FALSES: &[&str] = &["f", "n", "no", "false", "off", "0"];
    match value {
        Value::Bool(b) => Ok(*b),
        Value::Number(n) => {
            if n.as_i64() == Some(1) || n.as_f64() == Some(1.0) {
                Ok(true)
            } else if n.as_i64() == Some(0) || n.as_f64() == Some(0.0) {
                Ok(false)
            } else {
                Err(CoerceFail::Msg(INVALID_BOOL_MSG.to_owned()))
            }
        }
        Value::String(s) => {
            let lower = s.to_lowercase();
            if TRUES.contains(&lower.as_str()) {
                Ok(true)
            } else if FALSES.contains(&lower.as_str()) {
                Ok(false)
            } else {
                Err(CoerceFail::Msg(INVALID_BOOL_MSG.to_owned()))
            }
        }
        _ => Err(CoerceFail::Msg(INVALID_BOOL_MSG.to_owned())),
    }
}

/// `IntegerField.to_internal_value` + min/max validators: `int()` over the
/// decimal-stripped string form (`"1.0"` passes, `"1.2"` fails), bools
/// fail, over-1000-char strings fail, then the range validators run.
fn coerce_int(value: &Value, min: i32, max: i32) -> Result<i32, CoerceFail> {
    if value.is_boolean() {
        return Err(CoerceFail::Msg(INVALID_INT_MSG.to_owned()));
    }
    let text = match value {
        Value::Number(n) => n.to_string(),
        Value::String(s) => {
            if s.len() > 1000 {
                return Err(CoerceFail::Msg("String value too large.".to_owned()));
            }
            s.clone()
        }
        _ => return Err(CoerceFail::Msg(INVALID_INT_MSG.to_owned())),
    };
    // `re_decimal = re.compile(r'\.0*\s*$')`: trailing `.0…` (+ spaces)
    // stripped before `int()`.
    let stripped = strip_decimal_suffix(&text);
    let parsed: i64 = stripped
        .trim()
        .parse()
        .map_err(|_| CoerceFail::Msg(INVALID_INT_MSG.to_owned()))?;
    if parsed < i64::from(min) {
        return Err(CoerceFail::Msg(min_value_msg(min)));
    }
    if parsed > i64::from(max) {
        return Err(CoerceFail::Msg(max_value_msg(max)));
    }
    i32::try_from(parsed).map_err(|_| CoerceFail::Msg(INVALID_INT_MSG.to_owned()))
}

fn strip_decimal_suffix(text: &str) -> String {
    let trimmed = text.trim_end();
    let bytes = trimmed.as_bytes();
    let mut end = bytes.len();
    // Strip trailing whitespace already done; strip `.0*` run.
    let mut i = end;
    while i > 0 && bytes[i - 1] == b'0' {
        i -= 1;
    }
    if i > 0 && bytes[i - 1] == b'.' && i != end {
        end = i - 1;
    }
    trimmed[..end].to_owned()
}

/// `PrimaryKeyRelatedField.to_internal_value` without `pk_field`
/// (`relations.py`, which is what `ModelSerializer` builds for these FKs):
/// bools fail `incorrect_type`; lists/dicts and other scalars go to
/// `queryset.get(pk=data)`, where unparseable input raises Django's
/// `ValidationError` (`"..." is not a valid UUID.`, curly quotes,
/// `db/models/fields/__init__.py`) — caught per-field by
/// `Serializer.to_internal_value` into a field error, *not* the
/// base-handler 400. Misses fail `does_not_exist` with the raw input
/// echoed.
async fn coerce_fk_user(
    pool: &PgPool,
    field: &str,
    value: &Value,
) -> Result<Option<uuid::Uuid>, CoerceFail> {
    if value.is_null() {
        return Ok(None);
    }
    if value.is_boolean() {
        return Err(CoerceFail::Msg(
            "Incorrect type. Expected pk value, received bool.".to_owned(),
        ));
    }
    if value.is_array() || value.is_object() {
        // `queryset.get(pk=data)` pushes the composite through the target
        // model's `UUIDField.to_python`, whose miss renders the value inside
        // curly quotes (Django `UUIDField.default_error_messages['invalid']`).
        return Err(CoerceFail::Msg(format!(
            "\u{201c}{}\u{201d} is not a valid UUID.",
            python_str(value)
        )));
    }
    let text = match value {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        _ => {
            return Err(CoerceFail::Msg(
                "Incorrect type. Expected pk value, received str.".to_owned(),
            ));
        }
    };
    let parsed = match text.parse::<uuid::Uuid>() {
        Ok(id) => id,
        Err(_) => {
            return Err(CoerceFail::Msg(format!("“{text}” is not a valid UUID.")));
        }
    };
    // Each FK reads its own queryset: leads/assignees are users;
    // `default_state` goes through the default `StateManager` (triage
    // excluded, `db/models/state.py:82-83`); estimates use their plain
    // soft-delete manager.
    let db = orm(pool);
    let exists: bool = match field {
        "default_state" => {
            let hit: Option<uuid::Uuid> = states::Entity::find()
                .select_only()
                .column(states::Column::Id)
                .filter(states::Column::Id.eq(parsed))
                .filter(states::Column::Group.ne("triage"))
                .filter(states::Column::DeletedAt.is_null())
                .limit(1)
                .into_tuple()
                .one(&db)
                .await
                .map_err(|_| CoerceFail::Msg("Invalid pk.".to_owned()))?;
            hit.is_some()
        }
        "estimate" => {
            let hit: Option<uuid::Uuid> = estimates::Entity::find()
                .select_only()
                .column(estimates::Column::Id)
                .filter(estimates::Column::Id.eq(parsed))
                .filter(estimates::Column::DeletedAt.is_null())
                .limit(1)
                .into_tuple()
                .one(&db)
                .await
                .map_err(|_| CoerceFail::Msg("Invalid pk.".to_owned()))?;
            hit.is_some()
        }
        // No `is_active` predicate: the lead/assignee `PrimaryKeyRelatedField`s
        // read through the stock `UserManager` (`db/models/user.py:131`), and
        // deactivation leaves the member assignable (PIDASHCONV-1394).
        _ => {
            let hit: Option<uuid::Uuid> = users::Entity::find()
                .select_only()
                .column(users::Column::Id)
                .filter(users::Column::Id.eq(parsed))
                .limit(1)
                .into_tuple()
                .one(&db)
                .await
                .map_err(|_| CoerceFail::Msg("Invalid pk.".to_owned()))?;
            hit.is_some()
        }
    };
    if !exists {
        return Err(CoerceFail::Msg(format!(
            "Invalid pk \"{text}\" - object does not exist."
        )));
    }
    Ok(Some(parsed))
}

/// `JSONField.to_internal_value` (non-binary): any JSON value passes as-is
/// (strings must already be parsed — the transport gives values, and
/// `json.dumps` round-trips everything JSON holds).
fn coerce_json(value: &Value) -> Result<Value, CoerceFail> {
    match serde_json::to_string(value) {
        Ok(_) => Ok(value.clone()),
        Err(_) => Err(CoerceFail::Msg(INVALID_JSON_MSG.to_owned())),
    }
}

/// CPython ``str`` for a JSON value: a bare string is itself; containers
/// and scalars render through the shared CPython ``repr`` implementation.
fn python_str(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        _ => pidash_jobs::py_repr(value),
    }
}

/// `ChoiceField.to_internal_value`: `str(data)` (CPython semantics) looked
/// up in the choice strings; a miss echoes that same `str(data)`. Lists and
/// dicts therefore surface as their Python repr, not their JSON repr.
fn coerce_choice(value: &Value, choices: &[&str]) -> Result<String, CoerceFail> {
    let text = python_str(value);
    if choices.contains(&text.as_str()) {
        Ok(text)
    } else {
        Err(CoerceFail::Msg(invalid_choice_msg(&text)))
    }
}

/// Validated write data: one entry per writable field that was present
/// (partial updates) or defaulted (creates).
#[derive(Debug, Default, Clone)]
pub struct WriteData {
    pub fields: HashMap<String, FieldValue>,
}

/// `ProjectCreateSerializer.Meta.fields` in source order
/// (`serializers/project.py:100-127`); field errors render in this order.
pub const CREATE_FIELD_ORDER: &[&str] = &[
    "name",
    "description",
    "project_context",
    "project_lead",
    "default_assignee",
    "identifier",
    "icon_prop",
    "emoji",
    "cover_image",
    "module_view",
    "cycle_view",
    "issue_views_view",
    "page_view",
    "intake_view",
    "guest_view_all_features",
    "members_can_edit_states",
    "archive_in",
    "close_in",
    "timezone",
    "external_source",
    "external_id",
    "is_issue_type_enabled",
    "is_time_tracking_enabled",
    "is_default",
    "repo_url",
    "base_branch",
    "default_agent_executor",
    "dedicated_runner_lost_action",
    "default_work_type",
];

/// `ProjectUpdateSerializer` extra writable fields
/// (`serializers/project.py:207-210`), validated after the create fields.
pub const UPDATE_EXTRA_ORDER: &[&str] = &["default_state", "estimate"];

/// Coerce one writable field. `partial` skips absent fields (PATCH);
/// creates fail them when required. Returns the Django-branch signal for
/// FK garbage separately so the caller answers the base-handler 400.
async fn coerce_field(
    pool: &PgPool,
    field: &str,
    input: &serde_json::Map<String, Value>,
) -> Result<Option<FieldValue>, CoerceFail> {
    let raw = input.get(field);
    // Read-only fields are dropped from input (`Meta.read_only_fields`);
    // unknown fields are ignored by `ModelSerializer`.
    let Some(value) = raw else {
        return Ok(None);
    };
    if value.is_null() {
        return Ok(Some(match field {
            "project_lead" | "default_assignee" | "default_state" | "estimate" => {
                FieldValue::Fk(None)
            }
            "icon_prop" => FieldValue::Json(Value::Null),
            "emoji" | "cover_image" | "external_source" | "external_id" => FieldValue::OptStr(None),
            _ => return Err(CoerceFail::Msg(NULL_MSG.to_owned())),
        }));
    }
    Ok(Some(match field {
        "name" => FieldValue::Str(coerce_char(value, false, Some(255))?),
        "identifier" => FieldValue::Str(coerce_char(value, false, Some(12))?),
        "description" | "project_context" => FieldValue::Str(coerce_char(value, true, None)?),
        "project_lead" | "default_assignee" | "default_state" | "estimate" => {
            FieldValue::Fk(coerce_fk_user(pool, field, value).await?)
        }
        "icon_prop" => FieldValue::Json(coerce_json(value)?),
        "emoji" | "external_source" | "external_id" => {
            FieldValue::OptStr(Some(coerce_char(value, true, Some(255))?))
        }
        "cover_image" => FieldValue::OptStr(Some(coerce_char(value, true, None)?)),
        "module_view"
        | "cycle_view"
        | "issue_views_view"
        | "page_view"
        | "intake_view"
        | "guest_view_all_features"
        | "is_issue_type_enabled"
        | "is_time_tracking_enabled"
        | "is_default"
        | "members_can_edit_states" => FieldValue::Bool(coerce_bool(value)?),
        "archive_in" | "close_in" => FieldValue::Int(coerce_int(value, 0, 12)?),
        "timezone" => FieldValue::Str(coerce_choice(
            value,
            super::tz_zones::PYTZ_COMMON_TIMEZONES,
        )?),
        "repo_url" => FieldValue::Str(coerce_char(value, true, Some(512))?),
        "base_branch" => {
            let text = coerce_char(value, true, Some(128))?;
            if !text
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '/' || c == '-')
            {
                return Err(CoerceFail::Msg(
                    "Branch name may contain only letters, numbers, and . _ / -".to_owned(),
                ));
            }
            FieldValue::Str(text)
        }
        "default_agent_executor" => FieldValue::Str(coerce_choice(
            value,
            &["local_runner", "cloud_agent", "managed_runner"],
        )?),
        "dedicated_runner_lost_action" => {
            FieldValue::Str(coerce_choice(value, &["fail_to_backlog", "fall_back"])?)
        }
        // PDASHOSS01-234: blank passes (`Project.save` resolves it on
        // create); overlong answers the field `max_length` message before
        // `validate()` runs the registry check, exactly like DRF.
        "default_work_type" => FieldValue::Str(coerce_char(value, true, Some(32))?),
        _ => return Ok(None),
    }))
}

/// Run field coercion over the write fields in declaration order,
/// collecting the first failure per field (`serializers/project.py` field
/// machinery). Missing required fields fail `required` on creates.
pub async fn coerce_write(
    pool: &PgPool,
    input: &serde_json::Map<String, Value>,
    partial: bool,
    for_update: bool,
) -> Result<WriteData, Denial> {
    let mut errors: Vec<(String, Vec<String>)> = Vec::new();
    let mut data = WriteData::default();
    let mut order: Vec<&str> = CREATE_FIELD_ORDER.to_vec();
    if for_update {
        order.extend_from_slice(UPDATE_EXTRA_ORDER);
    }
    for field in order {
        // `default_state`/`estimate` exist only on the update serializer.
        if !for_update && (field == "default_state" || field == "estimate") {
            continue;
        }
        let present = input.contains_key(field);
        if !present {
            if !partial && (field == "name" || field == "identifier") {
                errors.push((field.to_owned(), vec![REQUIRED_MSG.to_owned()]));
            }
            continue;
        }
        match coerce_field(pool, field, input).await {
            Ok(Some(value)) => {
                data.fields.insert(field.to_owned(), value);
            }
            Ok(None) => {}
            Err(CoerceFail::Msg(message)) => {
                errors.push((field.to_owned(), vec![message]));
            }
        }
    }
    if !errors.is_empty() {
        let mut map = serde_json::Map::with_capacity(errors.len());
        for (field, messages) in errors {
            map.insert(
                field,
                Value::Array(messages.into_iter().map(Value::String).collect()),
            );
        }
        let body = serde_json::to_string(&Value::Object(map)).map_err(|_| Denial::ServerError)?;
        return Err(Denial::FieldErrors(body));
    }
    Ok(data)
}

// ---------------------------------------------------------------------------
// Shared handler plumbing
// ---------------------------------------------------------------------------

/// Request preamble: pool, actor and optional workspace id. An unknown slug
/// yields `None`: every gate then denies 403, exactly like the
/// slug-filtered membership checks missing in Python (the create path's
/// `Workspace.DoesNotExist` 404 is unreachable for the same reason, and is
/// still ported where Python has it).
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
    if let Some(url) = state.settings().urls.app_base_url.clone() {
        return url;
    }
    if let Some(url) = state.settings().urls.web_url.clone() {
        return url;
    }
    "http://localhost".to_owned()
}

/// Best-effort post-commit task fan-out (the `.delay()` calls): without a
/// queue table the response still stands (same precedent as the space
/// intake handlers).
pub async fn enqueue_best_effort(
    pool: &PgPool,
    task: &str,
    kwargs: serde_json::Map<String, Value>,
) {
    let message = pidash_jobs::TaskMessage::new(task, vec![], kwargs);
    let job = pidash_jobs::queue::NewJob::new(
        message.task.clone(),
        Value::Array(message.args.clone()),
        Value::Object(message.kwargs.clone()),
    );
    if let Err(error) = pidash_jobs::queue::enqueue(pool, &job).await {
        tracing::warn!(%error, task, "task enqueue failed; response stands");
    }
}

/// `POST .../<project_id>/archive/` (`views/project.py:528-538`): stamp
/// `archived_at`, soft-delete the workspace's project favorites, answer
/// 204. Misses raise `DoesNotExist` into the base-handler 404.
/// NEWPIDASH-239: the same transaction also sets `enabled = false` on
/// every live scheduler binding of the project (the ticker and
/// `run-now` guards cover re-enabled or pre-existing archives).
pub async fn archive_project_inner(
    state: &AppState,
    headers: &HeaderMap,
    slug: &str,
    project_id_raw: &str,
) -> Result<Response, Denial> {
    let pre = preamble(state, headers, slug).await?;
    let project_id = rewrite_project_id(&pre.pool, slug, project_id_raw).await?;
    let workspace_id = pre.workspace_id.ok_or(Denial::Forbidden)?;
    // Archive is a POST: the workspace admin-or-member branch.
    require_project_base(
        &pre.pool,
        &workspace_id,
        slug,
        &pre.actor.id,
        Some(&project_id),
        "POST",
    )
    .await?;
    // Gate passed: activate the stored zone now (`TimezoneMixin.initial`
    // runs after permissions; an unknown zone 400s only for survivors).
    activate_timezone(pre.actor.timezone.as_deref())?;
    let now = chrono::Utc::now();
    let mut tx = pre.pool.begin().await.map_err(|_| Denial::ServerError)?;
    let updated: u64 = pidash_services::domain::projects::archive_v1_project(
        &pidash_db::orm_tx::TxConn::new(&mut tx),
        project_id,
        workspace_id,
        pre.actor.id,
        now,
    )
    .await
    .map_err(|_| Denial::ServerError)?;
    if updated == 0 {
        return Err(Denial::NotFound);
    }
    pidash_services::domain::projects::disable_project_bindings(
        &pidash_db::orm_tx::TxConn::new(&mut tx),
        project_id,
        now,
        pre.actor.id,
    )
    .await
    .map_err(|_| Denial::ServerError)?;
    // `UserFavorite` cleanup (`views/project.py:537`): every favorite of
    // the project in this workspace soft-deletes (no `entity_type`
    // predicate on this path, exactly as written).
    // `user_favorites` is not a write-guard covered table, so the write
    // goes directly through SeaORM.
    {
        let conn = pidash_db::orm_tx::TxConn::new(&mut tx);
        user_favorites::Entity::update_many()
            .col_expr(user_favorites::Column::DeletedAt, Expr::value(now))
            .filter(user_favorites::Column::WorkspaceId.eq(workspace_id))
            .filter(user_favorites::Column::ProjectId.eq(project_id))
            .filter(user_favorites::Column::DeletedAt.is_null())
            .exec(&conn)
            .await
            .map_err(|_| Denial::ServerError)?;
    }
    tx.commit().await.map_err(|_| Denial::ServerError)?;
    Ok(no_content())
}

/// `DELETE .../<project_id>/archive/` (`views/project.py:552-561`):
/// clear `archived_at`, answer 204.
pub async fn unarchive_project_inner(
    state: &AppState,
    headers: &HeaderMap,
    slug: &str,
    project_id_raw: &str,
) -> Result<Response, Denial> {
    let pre = preamble(state, headers, slug).await?;
    let project_id = rewrite_project_id(&pre.pool, slug, project_id_raw).await?;
    let workspace_id = pre.workspace_id.ok_or(Denial::Forbidden)?;
    require_project_base(
        &pre.pool,
        &workspace_id,
        slug,
        &pre.actor.id,
        Some(&project_id),
        "DELETE",
    )
    .await?;
    // Gate passed: activate the stored zone now (`TimezoneMixin.initial`
    // runs after permissions; an unknown zone 400s only for survivors).
    activate_timezone(pre.actor.timezone.as_deref())?;
    let now = chrono::Utc::now();
    let updated: u64 = pidash_services::domain::projects::unarchive_v1_project(
        &pidash_db::pool::sea_orm_connection(&pre.pool),
        project_id,
        workspace_id,
        pre.actor.id,
        now,
    )
    .await
    .map_err(|_| Denial::ServerError)?;
    if updated == 0 {
        return Err(Denial::NotFound);
    }
    Ok(no_content())
}

/// Allowed `?fields=` names for the summary (`views/project.py:564-573`),
/// in source order (the response dict follows this order; Python builds it
/// from a set, so its order varies per process).
pub const ALLOWED_SUMMARY_FIELDS: &[&str] = &[
    "members", "states", "labels", "cycles", "modules", "issues", "intakes", "pages",
];

/// `GET .../<project_id>/summary/` (`views/project.py:580-603`) with
/// `_get_all_summary_counts` (`:605-677`): one round trip with a
/// `Coalesce(Subquery, 0)` count per requested field.
pub async fn summary_inner(
    state: &AppState,
    headers: &HeaderMap,
    slug: &str,
    project_id_raw: &str,
    query: &QueryMap,
) -> Result<Response, Denial> {
    let pre = preamble(state, headers, slug).await?;
    // The slug->UUID rewrite runs in `initial()` before `check_permissions`
    // (`api/views/base.py:110`), so identifier misses 404 even for callers
    // the admin gate would deny.
    let project_id = rewrite_project_id(&pre.pool, slug, project_id_raw).await?;
    let workspace_id = pre.workspace_id.ok_or(Denial::Forbidden)?;
    // `WorkSpaceAdminPermission`: workspace ADMIN or MEMBER, active.
    {
        use super::perms::{decide, gate_for, V1Route};
        use pidash_auth::permissions::project as kernel;
        let facts = workspace_admin_facts(&pre.pool, slug, &workspace_id, &pre.actor.id).await?;
        let scope = TenantScope::new(pidash_types::WorkspaceId::from(slug));
        let mutation = kernel::StateMutationFacts {
            authenticated: true,
            project_role: None,
            members_can_edit_states: false,
            is_workspace_admin: false,
        };
        // The summary route has no project kwarg for the gate; the facts
        // decide it alone.
        let ws_project_facts = kernel::ProjectFacts {
            workspace: pidash_types::WorkspaceId::from(slug),
            project_id: pidash_types::ProjectId::from(""),
            authenticated: true,
            is_workspace_member: facts.is_member,
            has_workspace_admin_or_member: facts.has_admin_or_member_role,
            is_workspace_admin: facts.has_admin_role,
            is_project_member: false,
            is_project_admin: false,
            has_project_admin_or_member: false,
            has_identifier_membership: false,
            has_project_identifier: false,
        };
        if !decide(
            gate_for(V1Route::ProjectSummary, "GET"),
            "GET",
            &scope,
            &ws_project_facts,
            &facts,
            &mutation,
        ) {
            return Err(Denial::Forbidden);
        }
    }
    // Gate passed: activate the stored zone now (`TimezoneMixin.initial`
    // runs after permissions; an unknown zone 400s only for survivors).
    activate_timezone(pre.actor.timezone.as_deref())?;
    let row: Option<(uuid::Uuid, String, String)> = projects::Entity::find()
        .select_only()
        .columns([
            projects::Column::Id,
            projects::Column::Name,
            projects::Column::Identifier,
        ])
        .filter(projects::Column::Id.eq(project_id))
        .filter(projects::Column::WorkspaceId.eq(workspace_id))
        .filter(projects::Column::DeletedAt.is_null())
        .into_tuple()
        .one(&orm(&pre.pool))
        .await
        .map_err(|_| Denial::ServerError)?;
    let Some((id, name, identifier)) = row else {
        return Err(Denial::NotFoundError("Project not found".to_owned()));
    };
    // `?fields=` intersected with the allowed names; empty/unknown → all.
    let raw_fields = query_last(query, "fields").unwrap_or_default();
    let mut requested: Vec<&str> = raw_fields
        .split(',')
        .map(str::trim)
        .filter(|f| ALLOWED_SUMMARY_FIELDS.contains(f))
        .collect();
    if requested.is_empty() {
        requested = ALLOWED_SUMMARY_FIELDS.to_vec();
    }
    let counts = summary_counts(&pre.pool, &project_id, &requested).await?;
    let mut counts_map = serde_json::Map::with_capacity(requested.len());
    for field in ALLOWED_SUMMARY_FIELDS.iter() {
        if let Some(value) = counts.get(*field) {
            counts_map.insert((*field).to_owned(), Value::from(*value));
        }
    }
    let mut body = serde_json::Map::with_capacity(4);
    body.insert("id".to_owned(), render_uuid(&id));
    body.insert("name".to_owned(), Value::String(name));
    body.insert("identifier".to_owned(), Value::String(identifier));
    body.insert("counts".to_owned(), Value::Object(counts_map));
    let text = serde_json::to_string(&Value::Object(body)).map_err(|_| Denial::ServerError)?;
    Ok(json_ok(text))
}

/// One `COUNT(*)` scalar subquery for [`summary_counts`]: the table
/// predicate is `project_id = <pid> AND deleted_at IS NULL` (the
/// default-manager scope); `members` adds `is_active` and `issues` joins
/// `states` for the triage-group exclusion. Values stay on the builder
/// (no [`Expr::cust`] placeholders).
fn summary_count_subquery(field: &str, pid: uuid::Uuid) -> SimpleExpr {
    fn col(table: &str, column: &str) -> Expr {
        Expr::col((Alias::new(table), Alias::new(column)))
    }
    fn count_for(table: &str, pid: uuid::Uuid, extra: Option<Condition>) -> SelectStatement {
        let mut sub = sea_orm::sea_query::Query::select();
        sub.expr(Func::count(col(table, "id")));
        sub.from(Alias::new(table));
        let mut cond = Condition::all()
            .add(col(table, "project_id").eq(pid))
            .add(col(table, "deleted_at").is_null());
        if let Some(extra) = extra {
            cond = cond.add(extra);
        }
        sub.cond_where(cond);
        sub
    }
    let sub = match field {
        "members" => count_for(
            "project_members",
            pid,
            Some(Condition::all().add(col("project_members", "is_active").eq(true))),
        ),
        "states" => count_for("states", pid, None),
        "labels" => count_for("labels", pid, None),
        "cycles" => count_for("cycles", pid, None),
        "modules" => count_for("modules", pid, None),
        "issues" => {
            let mut sub = sea_orm::sea_query::Query::select();
            sub.expr(Func::count(col("i", "id")));
            sub.from_as(Alias::new("issues"), Alias::new("i"));
            sub.join_as(
                JoinType::InnerJoin,
                Alias::new("states"),
                Alias::new("s"),
                col("s", "id").equals((Alias::new("i"), Alias::new("state_id"))),
            );
            sub.cond_where(
                Condition::all()
                    .add(col("i", "project_id").eq(pid))
                    .add(col("i", "deleted_at").is_null())
                    .add(col("s", "group").ne("triage")),
            );
            sub
        }
        "intakes" => count_for("intake_issues", pid, None),
        "pages" => count_for("project_pages", pid, None),
        _ => {
            // Unreachable: callers iterate `ALLOWED_SUMMARY_FIELDS`.
            // Fall back to a constant zero subquery `(SELECT 0)`.
            let mut sub = sea_orm::sea_query::Query::select();
            sub.expr(Expr::value(0));
            sub
        }
    };
    SimpleExpr::SubQuery(None, Box::new(sub.into_sub_query_statement()))
}

/// Annotation alias is `pages_count` for `pages` (the `Project.pages`
/// M2M clash, `views/project.py:608-610`).
fn summary_alias(field: &str) -> &str {
    if field == "pages" {
        "pages_count"
    } else {
        field
    }
}

/// One statement with one `COUNT(*)` scalar subquery column per
/// requested field, in sorted order. Empty in, `None` out (no query).
fn summary_statement(project_id: uuid::Uuid, requested: &[&str]) -> Option<SelectStatement> {
    let mut ordered: Vec<&str> = ALLOWED_SUMMARY_FIELDS
        .iter()
        .filter(|f| requested.contains(f))
        .copied()
        .collect();
    ordered.sort();
    if ordered.is_empty() {
        return None;
    }
    let mut stmt = sea_orm::sea_query::Query::select();
    for field in &ordered {
        stmt.expr_as(
            summary_count_subquery(field, project_id),
            Alias::new(summary_alias(field).to_owned()),
        );
    }
    Some(stmt)
}

/// One-round-trip summary counts (`_get_all_summary_counts`): a
/// `COALESCE(subquery, 0)` column per requested field. Soft-deleted rows
/// never count (the default managers); issues exclude the triage
/// state-group (`views/project.py:643-649`).
pub async fn summary_counts(
    pool: &PgPool,
    project_id: &uuid::Uuid,
    requested: &[&str],
) -> Result<HashMap<String, i64>, Denial> {
    let Some(stmt) = summary_statement(*project_id, requested) else {
        return Ok(HashMap::new());
    };
    let mut ordered: Vec<&str> = ALLOWED_SUMMARY_FIELDS
        .iter()
        .filter(|f| requested.contains(f))
        .copied()
        .collect();
    ordered.sort();
    let row = orm(pool)
        .query_one(DbBackend::Postgres.build(&stmt))
        .await
        .map_err(|_| Denial::ServerError)?
        .ok_or(Denial::ServerError)?;
    let mut out = HashMap::with_capacity(ordered.len());
    for field in ordered {
        let value: i64 = row
            .try_get("", summary_alias(field))
            .map_err(|_| Denial::ServerError)?;
        out.insert(field.to_owned(), value);
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Axum entry points
// ---------------------------------------------------------------------------

/// `GET workspaces/<slug>/projects/`.
pub async fn list_projects(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(slug): Path<String>,
    Query(query): Query<QueryMap>,
) -> Response {
    match list_projects_inner(&state, &headers, &slug, &query, &[]).await {
        Ok(response) => response,
        Err(denial) => denial.into_response(),
    }
}

/// `POST workspaces/<slug>/projects/`.
pub async fn create_project(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(slug): Path<String>,
    body: axum::body::Bytes,
) -> Response {
    match create_project_inner(&state, &headers, &slug, &body).await {
        Ok(response) => response,
        Err(denial) => denial.into_response(),
    }
}

/// `GET workspaces/<slug>/projects/<pk>/`.
pub async fn retrieve_project(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((slug, pk)): Path<(String, String)>,
    Query(query): Query<QueryMap>,
) -> Response {
    match retrieve_project_inner(&state, &headers, &slug, &pk, &query).await {
        Ok(response) => response,
        Err(denial) => denial.into_response(),
    }
}

/// `PATCH workspaces/<slug>/projects/<pk>/`.
pub async fn patch_project(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((slug, pk)): Path<(String, String)>,
    body: axum::body::Bytes,
) -> Response {
    match patch_project_inner(&state, &headers, &slug, &pk, &body).await {
        Ok(response) => response,
        Err(denial) => denial.into_response(),
    }
}

/// `DELETE workspaces/<slug>/projects/<pk>/`.
pub async fn delete_project(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((slug, pk)): Path<(String, String)>,
) -> Response {
    match delete_project_inner(&state, &headers, &slug, &pk).await {
        Ok(response) => response,
        Err(denial) => denial.into_response(),
    }
}

/// `POST .../<project_id>/archive/`.
pub async fn archive_project(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((slug, project_id)): Path<(String, String)>,
    body: axum::body::Bytes,
) -> Response {
    let _ = body;
    match archive_project_inner(&state, &headers, &slug, &project_id).await {
        Ok(response) => response,
        Err(denial) => denial.into_response(),
    }
}

/// `DELETE .../<project_id>/archive/`.
pub async fn unarchive_project(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((slug, project_id)): Path<(String, String)>,
) -> Response {
    match unarchive_project_inner(&state, &headers, &slug, &project_id).await {
        Ok(response) => response,
        Err(denial) => denial.into_response(),
    }
}

/// `GET .../<project_id>/summary/`.
pub async fn summary(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((slug, project_id)): Path<(String, String)>,
    Query(query): Query<QueryMap>,
) -> Response {
    match summary_inner(&state, &headers, &slug, &project_id, &query).await {
        Ok(response) => response,
        Err(denial) => denial.into_response(),
    }
}

/// Soft-delete fan-out (`db/mixins.py:72-78`): instance `delete()` stamps
/// `deleted_at` + `save()` (so `updated_at`/`updated_by` move) and enqueues
/// `soft_delete_related_objects("db", <model>, <pk>, using=None)` — three
/// positional args, `using` as a null kwarg, exactly as Python's
/// `.delay(label, name, pk, using=using)` call sends it.
fn soft_delete_message(model: &str, pk: &uuid::Uuid) -> pidash_jobs::TaskMessage {
    let mut kwargs = serde_json::Map::new();
    kwargs.insert("using".to_owned(), Value::Null);
    pidash_jobs::TaskMessage::new(
        pidash_jobs::tasks_cleanup::deletion::SOFT_DELETE_TASK,
        vec![
            Value::String("db".to_owned()),
            Value::String(model.to_owned()),
            Value::String(pk.to_string()),
        ],
        kwargs,
    )
}

pub async fn enqueue_soft_delete(pool: &PgPool, model: &str, pk: &uuid::Uuid) {
    let message = soft_delete_message(model, pk);
    let job = pidash_jobs::queue::NewJob::new(
        message.task.clone(),
        Value::Array(message.args.clone()),
        Value::Object(message.kwargs.clone()),
    );
    if let Err(error) = pidash_jobs::queue::enqueue(pool, &job).await {
        tracing::warn!(%error, task = message.task.as_str(), "task enqueue failed; response stands");
    }
}

fn page_denial(error: crate::paginator::PageError) -> Denial {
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

/// Envelope metadata for the 12-key `BasePaginator.paginate` body
/// (`utils/paginator.py:714-731`), keys in order via the kernel.
pub fn envelope(
    total_count: i64,
    per_page: i64,
    next: &crate::paginator::Cursor,
    prev: &crate::paginator::Cursor,
    results: Value,
) -> Result<Response, Denial> {
    use crate::paginator::{max_hits, PageResponse};
    // `max_hits = ceil(count / limit)` with the request `per_page`
    // (`utils/paginator.py:183`); `0` divides by zero into the 500.
    let total_pages = max_hits(total_count, per_page).map_err(page_denial)?;
    let page = PageResponse {
        grouped_by: None,
        sub_grouped_by: None,
        total_count,
        next_cursor: next.to_string(),
        prev_cursor: prev.to_string(),
        next_page_results: next.has_results_or_false(),
        prev_page_results: prev.has_results_or_false(),
        count: results.as_array().map(|a| a.len()).unwrap_or(0),
        total_pages,
        total_results: total_count,
        extra_stats: None,
        results,
    };
    let body = serde_json::to_string(&page).map_err(|_| Denial::ServerError)?;
    Ok(json_ok(body))
}

/// Validate the list-GET `order_by` key and return its `ORDER BY`
/// fragment. Django resolves it against the queryset (annotations
/// included); unknown keys raise `FieldError` into the generic 500. The
/// eight queryset arms render through the queries kernel; any other
/// concrete project column orders directly.
pub fn resolve_list_order(key: &str) -> Result<String, Denial> {
    use pidash_db::v1_projects::queries_projmem as q;
    const ANNOTATIONS: &[&str] = &[
        "total_members",
        "total_cycles",
        "total_modules",
        "is_member",
        "sort_order",
        "member_role",
        "is_deployed",
    ];
    const KNOWN: &[&str] = &[
        "sort_order",
        "-sort_order",
        "created_at",
        "-created_at",
        "updated_at",
        "-updated_at",
        "name",
        "-name",
    ];
    if KNOWN.contains(&key) {
        return Ok(q::order_by_sql(key).to_owned());
    }
    let (desc, name) = match key.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, key),
    };
    if ANNOTATIONS.contains(&name)
        || pidash_db::v1_projects::models::project::COLUMNS.contains(&name)
    {
        let direction = if desc { "DESC" } else { "ASC" };
        return Ok(format!("ORDER BY \"{name}\" {direction}"));
    }
    Err(Denial::ServerError)
}

/// Fetch one project row with the detail queryset (annotations, no
/// `sort_order`), or `None`.
pub async fn fetch_detail_row(
    pool: &PgPool,
    slug: &str,
    actor_id: &uuid::Uuid,
    project_id: &uuid::Uuid,
) -> Result<Option<Row>, Denial> {
    use pidash_db::v1_projects::queries_projmem as q;
    let scope = q::TenantScope::new(slug, *actor_id);
    let mut stmt = q::project_detail(&scope);
    stmt.cond_where(
        Condition::all().add(Expr::col((Alias::new("p"), Alias::new("id"))).eq(*project_id)),
    );
    let row = orm(pool)
        .query_one(DbBackend::Postgres.build(&stmt))
        .await
        .map_err(|_| Denial::ServerError)?;
    Ok(row)
}

pub fn detail_annotations(row: &Row) -> Result<ReadAnnotations, Denial> {
    use pidash_db::v1_projects::queries_projmem as q;
    let mapped =
        q::map_project_annotations(row).map_err(|error| db_error(error, "map-annotations"))?;
    Ok(ReadAnnotations {
        total_members: mapped.total_members,
        total_cycles: mapped.total_cycles,
        total_modules: mapped.total_modules,
        is_member: mapped.is_member,
        sort_order: None,
        member_role: mapped.member_role,
        is_deployed: mapped.is_deployed,
    })
}

// ---------------------------------------------------------------------------
// GET + POST `workspaces/<slug>/projects/`
// ---------------------------------------------------------------------------

/// `GET workspaces/<slug>/projects/` (`views/project.py:163-194`): the
/// member-scoped queryset with the `sort_order` annotation, ordered by
/// `?order_by=` (default `sort_order`), paginated through the shared
/// envelope with `ProjectSerializer(many, fields, expand)` rows.
pub async fn list_projects_inner(
    state: &AppState,
    headers: &HeaderMap,
    slug: &str,
    query: &QueryMap,
    body: &[u8],
) -> Result<Response, Denial> {
    let _ = body;
    let pre = preamble(state, headers, slug).await?;
    let workspace_id = pre.workspace_id.ok_or(Denial::Forbidden)?;
    require_project_base(&pre.pool, &workspace_id, slug, &pre.actor.id, None, "GET").await?;
    // Gate passed: activate the stored zone now (`TimezoneMixin.initial`
    // runs after permissions; an unknown zone 400s only for survivors).
    let timezone = activate_timezone(pre.actor.timezone.as_deref())?;
    let per_page =
        crate::paginator::parse_per_page(query_last(query, "per_page").as_deref(), 1000, 1000)
            .map_err(page_denial)?;
    let cursor_raw = query_last(query, "cursor").unwrap_or_else(|| format!("{per_page}:0:0"));
    let cursor = crate::paginator::Cursor::from_string(&cursor_raw).map_err(page_denial)?;
    let order_key = query_last(query, "order_by").unwrap_or_else(|| "sort_order".to_owned());
    resolve_list_order(&order_key)?;
    let window = crate::paginator::offset_window(
        per_page,
        cursor.offset,
        cursor.value,
        cursor.is_prev,
        None,
    )
    .map_err(page_denial)?;
    let scope = pidash_db::v1_projects::queries_projmem::TenantScope::new(slug, pre.actor.id);
    const KNOWN_ORDER: &[&str] = &[
        "sort_order",
        "-sort_order",
        "created_at",
        "-created_at",
        "updated_at",
        "-updated_at",
        "name",
        "-name",
    ];
    // The eight queryset arms use the list-GET builder (with the
    // `sort_order` annotation); any other validated key uses the custom
    // builder, which also carries `sort_order` and replaces the default
    // ordering with exactly the one requested key (Django
    // `order_by(request.GET order_by)`, PIDASHCONV-1720).
    let stmt = if KNOWN_ORDER.contains(&order_key.as_str()) {
        pidash_db::v1_projects::queries_projmem::project_list_get(&scope, &order_key)
    } else {
        let (desc, name) = match order_key.strip_prefix('-') {
            Some(rest) => (true, rest),
            None => (false, order_key.as_str()),
        };
        let direction = if desc {
            sea_query::Order::Desc
        } else {
            sea_query::Order::Asc
        };
        pidash_db::v1_projects::queries_projmem::project_list_get_custom(&scope, name, direction)
    };
    let rows: Vec<Row> = orm(&pre.pool)
        .query_all(DbBackend::Postgres.build(&stmt))
        .await
        .map_err(|_| Denial::ServerError)?;
    let total_count = rows.len() as i64;
    // `queryset[offset:stop]` over the evaluated rows.
    let start = (window.offset as usize).min(rows.len());
    let stop = (window.stop as usize).min(rows.len());
    let window_rows = &rows[start..stop];
    // Backwards walk with a mismatched cursor value reads nothing
    // (`results[-(limit+1):]` on the lazy queryset raises into the 500).
    if !cursor.value.equals_limit(per_page) && cursor.is_prev {
        return Err(Denial::ServerError);
    }
    let has_more = window_rows.len() as i64 > per_page;
    // `results[:limit]` over the evaluated window (negative limits already
    // errored in `offset_window`).
    let trim = usize::try_from(per_page)
        .unwrap_or(usize::MAX)
        .min(window_rows.len());
    let page_rows = &window_rows[..trim];
    let fields = fields_param(query, "fields");
    let expand = fields_param(query, "expand");
    let mut rendered: Vec<Value> = Vec::with_capacity(page_rows.len());
    for row in page_rows {
        use pidash_db::v1_projects::queries_projmem as q;
        let mapped =
            q::map_project_annotations(row).map_err(|error| db_error(error, "map-annotations"))?;
        let ann = ReadAnnotations {
            total_members: mapped.total_members,
            total_cycles: mapped.total_cycles,
            total_modules: mapped.total_modules,
            is_member: mapped.is_member,
            sort_order: mapped.sort_order,
            member_role: mapped.member_role,
            is_deployed: mapped.is_deployed,
        };
        let text = render_project(
            &pre.pool,
            row,
            Some(&ann),
            true,
            &timezone,
            fields.as_deref(),
            expand.as_deref(),
            &pre.actor.id,
        )
        .await?;
        rendered.push(serde_json::from_str(&text).map_err(|_| Denial::ServerError)?);
    }
    let next = crate::paginator::next_cursor(per_page, cursor.offset, has_more);
    let prev = crate::paginator::prev_cursor(per_page, cursor.offset);
    envelope(total_count, per_page, &next, &prev, Value::Array(rendered))
}

/// Map a serializer-layer failure to its HTTP shape on the create/update
/// paths: the `validate()` phase answers the error's own status/body;
/// failures raised inside `create()`/`update()` are swallowed by the
/// view's `except ValidationError` into the identifier-taken 409
/// (`views/project.py:280-284,463-467` — the ported BUG-2 surface).
pub fn ser_denial(error: pidash_services::v1_projects::ser_project::ProjectSerError) -> Denial {
    match error.status() {
        409 => Denial::Conflict(error.body().to_owned()),
        _ => Denial::FieldErrors(error.body().to_owned()),
    }
}

/// `WorkspaceMember` existence for the lead/assignee checks
/// (`serializers/project.py:152-156,160-164`): filtered on
/// `(workspace_id, member_id)` with no `is_active` predicate, exactly as
/// written.
pub async fn workspace_has_member(
    pool: &PgPool,
    workspace_id: &uuid::Uuid,
    member_id: &uuid::Uuid,
) -> Result<bool, Denial> {
    let hit: Option<uuid::Uuid> = workspace_members::Entity::find()
        .select_only()
        .column(workspace_members::Column::Id)
        .filter(workspace_members::Column::WorkspaceId.eq(*workspace_id))
        .filter(workspace_members::Column::MemberId.eq(*member_id))
        .filter(workspace_members::Column::DeletedAt.is_null())
        .limit(1)
        .into_tuple()
        .one(&orm(pool))
        .await
        .map_err(|_| Denial::ServerError)?;
    Ok(hit.is_some())
}

fn field_str(data: &WriteData, field: &str) -> Option<String> {
    match data.fields.get(field) {
        Some(FieldValue::Str(s)) => Some(s.clone()),
        _ => None,
    }
}

fn field_opt_str(data: &WriteData, field: &str) -> Option<Option<String>> {
    match data.fields.get(field) {
        Some(FieldValue::OptStr(v)) => Some(v.clone()),
        _ => None,
    }
}

fn field_bool(data: &WriteData, field: &str) -> Option<bool> {
    match data.fields.get(field) {
        Some(FieldValue::Bool(b)) => Some(*b),
        _ => None,
    }
}

fn field_int(data: &WriteData, field: &str) -> Option<i32> {
    match data.fields.get(field) {
        Some(FieldValue::Int(v)) => Some(*v),
        _ => None,
    }
}

fn field_fk(data: &WriteData, field: &str) -> Option<Option<uuid::Uuid>> {
    match data.fields.get(field) {
        Some(FieldValue::Fk(v)) => Some(*v),
        _ => None,
    }
}

fn field_json(data: &WriteData, field: &str) -> Option<Value> {
    match data.fields.get(field) {
        Some(FieldValue::Json(v)) => Some(v.clone()),
        _ => None,
    }
}

/// Default `view_props`/`default_props` document
/// (`db/models/project.py:43-65`, `get_default_props`).
pub fn default_props_json() -> Value {
    serde_json::json!({
        "filters": {
            "priority": null, "state": null, "state_group": null,
            "assignees": null, "created_by": null, "labels": null,
            "start_date": null, "target_date": null, "subscriber": null
        },
        "display_filters": {
            "group_by": null, "order_by": "-created_at", "type": null,
            "sub_issue": true, "show_empty_groups": true,
            "layout": "list", "calendar_date_range": ""
        }
    })
}

/// Default `preferences` document (`get_default_preferences`,
/// `db/models/project.py:66-67`).
pub fn default_preferences_json() -> Value {
    serde_json::json!({
        "pages": {"block_display": true},
        "navigation": {"default_tab": "work_items", "hide_in_more_menu": []}
    })
}

/// `ProjectUserProperty` JSON defaults (`db/models/issue.py:50-88`).
pub fn user_property_defaults() -> (Value, Value, Value) {
    (
        serde_json::json!({
            "priority": null, "state": null, "state_group": null,
            "assignees": null, "created_by": null, "labels": null,
            "start_date": null, "target_date": null, "subscriber": null
        }),
        serde_json::json!({
            "group_by": null, "order_by": "-created_at", "type": null,
            "sub_issue": true, "show_empty_groups": true,
            "layout": "list", "calendar_date_range": ""
        }),
        serde_json::json!({
            "assignee": true, "attachment_count": true, "created_on": true,
            "due_date": true, "estimate": true, "key": true, "labels": true,
            "link": true, "priority": true, "start_date": true, "state": true,
            "sub_issue_count": true, "updated_on": true
        }),
    )
}

/// Pick a pseudo-random logo icon+color (`serializers/project.py:177-185`
/// uses `random.choice`; values are unobservable beyond shape, so a
/// time-seeded pick keeps the bytes valid without a `rand` dependency).
pub fn random_logo_props() -> Value {
    use pidash_services::v1_projects::ser_project as ser;
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos() as usize)
        .unwrap_or(0);
    let icons = ser::PROJECT_ICON_DEFAULT_ICONS;
    let colors = ser::PROJECT_ICON_DEFAULT_COLORS;
    let icon = icons[(nanos / 7) % icons.len().max(1)];
    let color = colors[nanos % colors.len().max(1)];
    serde_json::to_value(ser::logo_props_default(icon, color)).unwrap_or(Value::Null)
}

/// `POST workspaces/<slug>/projects/` (`views/project.py:214-285`).
pub async fn create_project_inner(
    state: &AppState,
    headers: &HeaderMap,
    slug: &str,
    raw_body: &[u8],
) -> Result<Response, Denial> {
    use pidash_services::v1_projects::ser_project as ser;
    let pre = preamble(state, headers, slug).await?;
    let workspace_id = pre.workspace_id.ok_or(Denial::Forbidden)?;
    require_project_base(&pre.pool, &workspace_id, slug, &pre.actor.id, None, "POST").await?;
    // Gate passed: activate the stored zone now (`TimezoneMixin.initial`
    // runs after permissions; an unknown zone 400s only for survivors).
    // (Named `render_tz`: the write body below has its own `timezone`.)
    let render_tz = activate_timezone(pre.actor.timezone.as_deref())?;
    // `Workspace.objects.get(slug=slug)` — unreachable after a passing
    // permission (membership implies the row), still ported.
    let ws_exists = {
        let hit: Option<uuid::Uuid> = workspaces::Entity::find()
            .select_only()
            .column(workspaces::Column::Id)
            .filter(workspaces::Column::Id.eq(workspace_id))
            .limit(1)
            .into_tuple()
            .one(&orm(&pre.pool))
            .await
            .map_err(|_| Denial::ServerError)?;
        hit.is_some()
    };
    if !ws_exists {
        return Err(Denial::NotFoundError("Workspace does not exist".to_owned()));
    }
    let (input, from_form) = parse_write_body(headers, raw_body)?;
    let data = coerce_write(&pre.pool, &input, false, false).await?;
    // `validate()` (`serializers/project.py:139-166`).
    let name = field_str(&data, "name");
    let identifier_raw = field_str(&data, "identifier");
    let executor = field_str(&data, "default_agent_executor");
    let work_type = field_str(&data, "default_work_type");
    let lead = field_fk(&data, "project_lead").unwrap_or(None);
    let assignee = field_fk(&data, "default_assignee").unwrap_or(None);
    let lead_member = match lead {
        Some(id) => Some(workspace_has_member(&pre.pool, &workspace_id, &id).await?),
        None => None,
    };
    let assignee_member = match assignee {
        Some(id) => Some(workspace_has_member(&pre.pool, &workspace_id, &id).await?),
        None => None,
    };
    let shared = ser::SharedChecks {
        executor: executor.as_deref(),
        work_type: work_type.as_deref(),
        managed_enabled: state.settings().pidash_agent.enabled,
        name: name.as_deref(),
        identifier: identifier_raw.as_deref(),
        project_lead_is_member: lead_member,
        default_assignee_is_member: assignee_member,
    };
    ser::validate_shared(&shared).map_err(ser_denial)?;
    // `create()` (`serializers/project.py:168-194`).
    let identifier = ser::normalize_identifier(identifier_raw.as_deref().unwrap_or(""));
    ser::require_identifier(&identifier).map_err(ser_denial)?;
    let ident_taken = {
        let hit: Option<i64> = project_identifiers::Entity::find()
            .select_only()
            .column(project_identifiers::Column::Id)
            .filter(project_identifiers::Column::Name.eq(identifier.clone()))
            .filter(project_identifiers::Column::WorkspaceId.eq(workspace_id))
            .filter(project_identifiers::Column::DeletedAt.is_null())
            .limit(1)
            .into_tuple()
            .one(&orm(&pre.pool))
            .await
            .map_err(|_| Denial::ServerError)?;
        hit.is_some()
    };
    ser::check_identifier_taken(ident_taken).map_err(ser_denial)?;
    let logo_props = field_json(&data, "logo_props").unwrap_or_else(random_logo_props);
    let requested_default = field_bool(&data, "is_default").unwrap_or(false);
    let ws_tz: Option<String> = workspaces::Entity::find()
        .select_only()
        .column(workspaces::Column::Timezone)
        .filter(workspaces::Column::Id.eq(workspace_id))
        .into_tuple()
        .one(&orm(&pre.pool))
        .await
        .map_err(|_| Denial::ServerError)?;
    let timezone = field_str(&data, "timezone")
        .or(ws_tz)
        .unwrap_or_else(|| "UTC".to_owned());
    let default_executor = {
        // #2903: `default_agent_executor`, when present, is normalized
        // (deprecated choices become local_runner). An absent key falls
        // back to the instance default (always local_runner since #2903).
        match field_str(&data, "default_agent_executor") {
            Some(written) => match pidash_types::agent_runs::normalize_executor_write(&written) {
                Some(kind) => kind.value().to_owned(),
                None => "local_runner".to_owned(),
            },
            None => pidash_types::agent_runs::get_default_agent_executor()
                .value()
                .to_owned(),
        }
    };
    // NEWPIDASH-409: create accepts a validated settings bag (Django
    // stores it; Rust type-checks it with the PATCH rules but no role
    // gate — the creator owns the initial settings).
    let mut create_settings = match input.get("settings") {
        None => None,
        Some(fragment) => {
            match pidash_services::domain::project_settings::validate_update(fragment) {
                Ok(merge) => Some(merge),
                Err(error) => return Err(settings_patch_denial(error)),
            }
        }
    };
    // PDASHOSS01-294: top-level `project_context` rides the same settings
    // merge into `projects.settings.project_context`.
    if let Some(text) = field_str(&data, "project_context") {
        create_settings
            .get_or_insert_with(|| Value::Object(serde_json::Map::new()))
            .as_object_mut()
            .expect("validated settings fragment is an object")
            .insert("project_context".to_owned(), Value::String(text));
    }
    // `Project.save()` on create: a blank `default_work_type` resolves from
    // the repo binding (`db/models/project.py`, PDASHOSS01-234);
    // NEWPIDASH-409 counts a non-empty `settings.repos` like a `repo_url`.
    let repo_url = field_str(&data, "repo_url").unwrap_or_default();
    let default_work_type = match work_type.as_deref() {
        Some(wt) if !wt.is_empty() => wt.to_owned(),
        _ => pidash_services::prompting::work_types::default_for_new_project(
            pidash_services::domain::project_repos::create_request_has_repo(
                Some(repo_url.as_str()),
                create_settings.as_ref(),
            ),
        )
        .to_owned(),
    };
    // `save()` auto-default (`db/models/project.py:261-270`): the first
    // project of a workspace becomes default.
    let has_default = {
        let hit: Option<uuid::Uuid> = projects::Entity::find()
            .select_only()
            .column(projects::Column::Id)
            .filter(projects::Column::WorkspaceId.eq(workspace_id))
            .filter(projects::Column::IsDefault.eq(true))
            .filter(projects::Column::DeletedAt.is_null())
            .limit(1)
            .into_tuple()
            .one(&orm(&pre.pool))
            .await
            .map_err(|_| Denial::ServerError)?;
        hit.is_some()
    };
    let is_default = requested_default || !has_default;
    let now = chrono::Utc::now();
    let description = field_str(&data, "description").unwrap_or_default();
    // `transaction.atomic()`: unset-others + insert (`:187-194`, plus the
    // `save()` unset arm `:277-284`).
    let v1_name = name.clone().unwrap_or_default();
    let v1_icon = field_json(&data, "icon_prop").unwrap_or(Value::Null);
    let v1_emoji = field_opt_str(&data, "emoji").unwrap_or(None);
    let v1_cover = field_opt_str(&data, "cover_image").unwrap_or(None);
    let v1_ext_source = field_opt_str(&data, "external_source").unwrap_or(None);
    let v1_ext_id = field_opt_str(&data, "external_id").unwrap_or(None);
    let v1_branch = field_str(&data, "base_branch").unwrap_or_else(|| "main".to_owned());
    let v1_lost_action = field_str(&data, "dedicated_runner_lost_action").unwrap_or_else(|| {
        pidash_services::domain::projects::DEDICATED_RUNNER_LOST_ACTION_DEFAULT.to_owned()
    });
    let project_id = pidash_services::domain::projects::create(
        &pre.pool,
        &pidash_services::domain::projects::NewProject {
            name: &v1_name,
            description: &description,
            description_text: None,
            description_html: None,
            network: 2,
            workspace_id,
            identifier: &identifier,
            default_assignee: assignee,
            project_lead: lead,
            emoji: v1_emoji.as_deref(),
            icon_prop: Some(&v1_icon),
            module_view: field_bool(&data, "module_view").unwrap_or(false),
            cycle_view: field_bool(&data, "cycle_view").unwrap_or(false),
            issue_views_view: field_bool(&data, "issue_views_view").unwrap_or(false),
            page_view: field_bool(&data, "page_view").unwrap_or(true),
            intake_view: field_bool(&data, "intake_view").unwrap_or(false),
            is_time_tracking_enabled: field_bool(&data, "is_time_tracking_enabled")
                .unwrap_or(false),
            is_issue_type_enabled: field_bool(&data, "is_issue_type_enabled").unwrap_or(false),
            guest_view_all_features: field_bool(&data, "guest_view_all_features").unwrap_or(false),
            cover_image: v1_cover.as_deref(),
            cover_image_asset: None,
            estimate: None,
            archive_in: field_int(&data, "archive_in").unwrap_or(0),
            close_in: field_int(&data, "close_in").unwrap_or(0),
            logo_props: &logo_props,
            default_state: None,
            archived_at: None,
            is_default,
            clear_others: ser::unsets_other_defaults(Some(requested_default)) || is_default,
            timezone: &timezone,
            external_source: v1_ext_source.as_deref(),
            external_id: v1_ext_id.as_deref(),
            repo_url: &repo_url,
            base_branch: &v1_branch,
            agent_interval: 10800,
            agent_max_ticks: 10,
            agent_review: 10800,
            agent_test: 10800,
            agent_ticking: true,
            default_executor: &default_executor,
            dedicated_runner_lost_action: &v1_lost_action,
            members_can_edit_states: field_bool(&data, "members_can_edit_states").unwrap_or(true),
            default_work_type: &default_work_type,
            created_by: pre.actor.id,
            created_at: now,
            updated_at: now,
        },
    )
    .await;
    let project_id = match project_id {
        Ok(id) => id,
        Err(sqlx::Error::Database(db)) if db.code().as_deref() == Some("23505") => {
            // `DETAIL: Key (...) already exists.` — the 409 name body,
            // which also swallows identifier clashes (BUG-1).
            return Err(Denial::Conflict(ser::NAME_TAKEN_BODY.to_owned()));
        }
        Err(_) => return Err(Denial::ServerError),
    };
    // `create_default_pod_for_new_project` (`runner/signals.py:31-66`): the
    // `post_save` handler fires on `Project.objects.create`, before the
    // admins/states below. Best-effort + idempotent — never fails creation.
    pidash_services::runner_runs::signals::create_default_pod_for_new_project(
        &pre.pool,
        &pidash_services::runner_runs::signals::NewProject {
            id: project_id,
            workspace_id,
            identifier: identifier.clone(),
            created: true,
            project_lead: lead,
            default_assignee: assignee,
        },
    )
    .await;
    // Creator (+ differing lead) become project admins
    // (`views/project.py:228-238`); each membership stamps its
    // `ProjectUserProperty` row (`db/models/project.py:348-364`).
    add_project_admin(
        &pre.pool,
        &workspace_id,
        &project_id,
        &pre.actor.id,
        &pre.actor.id,
    )
    .await?;
    // Ported Django bug (PB-2023, `views/project.py:230-238`): the guard
    // compares `str(serializer.instance.project_lead)` — a `User` rendering
    // `"<username> <email>"` (`db/models/user.py:139-140`) — against
    // `str(request.user.id)`, a bare UUID. The two can never be equal, so the
    // lead branch runs for *every* supplied lead, and it hands the `User`
    // object to `ProjectMember(member_id=…)`, whose `UUIDField.to_python`
    // raises `django.core.exceptions.ValidationError`. The view catches only
    // DRF `ValidationError`, so that escapes to `handle_exception` → 400
    // `{"error":"Please provide valid detail"}` — with no `ATOMIC_REQUESTS`,
    // the project row, its pod and the creator membership are already
    // committed, while the lead membership, the 10 `DEFAULT_STATES` and
    // `model_activity` never happen. Ported verbatim: any validated
    // `project_lead` (the creator included) ends the request here.
    if lead.is_some() {
        return Err(Denial::BadError("Please provide valid detail".to_owned()));
    }
    // The 10 `DEFAULT_STATES` (`views/project.py:240-256`): `bulk_create`
    // calls no `save()`, so every row keeps `slug ""`.
    for (name, color, sequence, group, default, is_hidden) in
        pidash_db::v1_projects::models::state::DEFAULT_STATES.iter()
    {
        insert_default_state(
            &pre.pool,
            &project_id,
            &workspace_id,
            &pre.actor.id,
            name,
            color,
            *sequence,
            group,
            *default,
            *is_hidden,
            &now,
        )
        .await?;
    }
    // NEWPIDASH-409: store a validated create-time settings bag right
    // after the row (the creator owns the initial settings).
    if let Some(settings) = &create_settings {
        pidash_services::domain::project_settings::apply_settings_merge(
            &orm(&pre.pool),
            settings,
            chrono::Utc::now(),
            pre.actor.id,
            project_id,
        )
        .await
        .map_err(|_| Denial::ServerError)?;
    }
    let row = fetch_detail_row(&pre.pool, slug, &pre.actor.id, &project_id)
        .await?
        .ok_or(Denial::ServerError)?;
    let ann = detail_annotations(&row)?;
    // `model_activity.delay(...)` (`views/project.py:258-267`):
    // `requested_data` is the raw body, `current_instance` is null.
    let requested = activity_requested(input, from_form);
    let kwargs = pidash_services::v1_projects::tasks::create_kwargs(
        &project_id.to_string(),
        requested,
        &pre.actor.id.to_string(),
        slug,
        &app_origin(state),
    );
    enqueue_best_effort(
        &pre.pool,
        pidash_services::v1_projects::tasks::MODEL_ACTIVITY_TASK,
        kwargs,
    )
    .await;
    let text = render_project(
        &pre.pool,
        &row,
        Some(&ann),
        false,
        &render_tz,
        None,
        None,
        &pre.actor.id,
    )
    .await?;
    Ok(json_created(text))
}

/// Add a `role=20` membership row plus its `ProjectUserProperty` row
/// (`views/project.py:229` + `db/models/project.py:348-364`).
pub async fn add_project_admin(
    pool: &PgPool,
    workspace_id: &uuid::Uuid,
    project_id: &uuid::Uuid,
    member_id: &uuid::Uuid,
    actor_id: &uuid::Uuid,
) -> Result<(), Denial> {
    let now = chrono::Utc::now();
    let props = default_props_json();
    let prefs = default_preferences_json();
    pidash_services::domain::projects::members::add(
        &pidash_db::pool::sea_orm_connection(pool),
        &pidash_services::domain::projects::members::NewProjectMember {
            workspace_id: *workspace_id,
            project_id: Some(*project_id),
            user_id: Some(*member_id),
            role: 20,
            created_by: Some(*actor_id),
            view_props: &props,
            default_props: &props,
            preferences: &prefs,
            now,
            ignore_conflicts: false,
            db_now: false,
        },
    )
    .await
    .map_err(|_| Denial::ServerError)?;
    let min_sort: Option<f64> = {
        let hit: Option<Option<f64>> = project_user_properties::Entity::find()
            .select_only()
            .column_as(project_user_properties::Column::SortOrder.min(), "min")
            .filter(project_user_properties::Column::WorkspaceId.eq(*workspace_id))
            .filter(project_user_properties::Column::UserId.eq(*member_id))
            .filter(project_user_properties::Column::DeletedAt.is_null())
            .into_tuple()
            .one(&orm(pool))
            .await
            .map_err(|_| Denial::ServerError)?;
        hit.flatten()
    };
    let sort_order = min_sort.map(|m| m - 10000.0).unwrap_or(65535.0);
    let (filters, display_filters, display_properties) = user_property_defaults();
    let rich = serde_json::json!({});
    pidash_services::domain::projects::members::add_property(
        &pidash_db::pool::sea_orm_connection(pool),
        &pidash_services::domain::projects::members::NewMemberProperty {
            workspace_id: *workspace_id,
            project_id: *project_id,
            user_id: *member_id,
            filters: &filters,
            display_filters: &display_filters,
            display_properties: &display_properties,
            rich_filters: &rich,
            preferences: &prefs,
            sort_order,
            created_by: Some(*actor_id),
            now,
        },
    )
    .await
    .map_err(|_| Denial::ServerError)?;
    Ok(())
}

/// `GET workspaces/<slug>/projects/<pk>/` (`views/project.py:373-380`):
/// the identifier is rewritten pre-permissions; the detail queryset
/// renders through `ProjectSerializer(fields, expand)`.
pub async fn retrieve_project_inner(
    state: &AppState,
    headers: &HeaderMap,
    slug: &str,
    pk: &str,
    query: &QueryMap,
) -> Result<Response, Denial> {
    let pre = preamble(state, headers, slug).await?;
    let project_id = rewrite_project_id(&pre.pool, slug, pk).await?;
    let workspace_id = pre.workspace_id.ok_or(Denial::Forbidden)?;
    require_project_base(
        &pre.pool,
        &workspace_id,
        slug,
        &pre.actor.id,
        Some(&project_id),
        "GET",
    )
    .await?;
    // Gate passed: activate the stored zone now (`TimezoneMixin.initial`
    // runs after permissions; an unknown zone 400s only for survivors).
    let timezone = activate_timezone(pre.actor.timezone.as_deref())?;
    // `.get()` misses raise `DoesNotExist` into the base-handler 404.
    let row = fetch_detail_row(&pre.pool, slug, &pre.actor.id, &project_id)
        .await?
        .ok_or(Denial::NotFound)?;
    let ann = detail_annotations(&row)?;
    let fields = fields_param(query, "fields");
    let expand = fields_param(query, "expand");
    let text = render_project(
        &pre.pool,
        &row,
        Some(&ann),
        false,
        &timezone,
        fields.as_deref(),
        expand.as_deref(),
        &pre.actor.id,
    )
    .await?;
    Ok(json_ok(text))
}

/// 403 message of the agent-run `default_work_type` lock
/// (`views/project.py` patch, PDASHOSS01-234).
pub const DEFAULT_WORK_TYPE_LOCKED_MESSAGE: &str =
    "default_work_type is locked for agent runs; only a human can change it";

/// Python truthiness of a JSON value (`x or ""`).
fn json_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

/// Ports the patch view's lock: a non-blank `X-Pi-Dash-Run-Id` header plus
/// a `default_work_type` key whose `request.data.get(...) or ""` differs
/// from the stored value. A form body's `QueryDict.get` reads the last raw
/// value; any truthy non-string never equals the stored string.
fn default_work_type_locked(
    headers: &HeaderMap,
    input: &serde_json::Map<String, Value>,
    from_form: bool,
    stored: &str,
) -> bool {
    let run_id = crate::v1_work_items::perms::run_id_header(headers)
        .map(|v| String::from_utf8_lossy(v.as_bytes()).into_owned())
        .unwrap_or_default();
    if run_id.trim().is_empty() {
        return false;
    }
    let Some(raw) = input.get("default_work_type") else {
        return false;
    };
    let value = match raw {
        Value::Array(items) if from_form => items.last().cloned().unwrap_or(Value::Null),
        other => other.clone(),
    };
    if !json_truthy(&value) {
        return !stored.is_empty();
    }
    match value {
        Value::String(s) => s != stored,
        _ => true,
    }
}

/// `PATCH workspaces/<slug>/projects/<pk>/` (`views/project.py:403-467`).
pub async fn patch_project_inner(
    state: &AppState,
    headers: &HeaderMap,
    slug: &str,
    pk: &str,
    raw_body: &[u8],
) -> Result<Response, Denial> {
    use pidash_services::v1_projects::ser_project as ser;
    let pre = preamble(state, headers, slug).await?;
    let project_id = rewrite_project_id(&pre.pool, slug, pk).await?;
    let workspace_id = pre.workspace_id.ok_or(Denial::Forbidden)?;
    require_project_base(
        &pre.pool,
        &workspace_id,
        slug,
        &pre.actor.id,
        Some(&project_id),
        "PATCH",
    )
    .await?;
    // Gate passed: activate the stored zone now (`TimezoneMixin.initial`
    // runs after permissions; an unknown zone 400s only for survivors).
    let timezone = activate_timezone(pre.actor.timezone.as_deref())?;
    // `Workspace.objects.get` then `Project.objects.get(pk=pk)` — either
    // miss answers `{"error":"Project does not exist"}`.
    let ws_exists = {
        let hit: Option<uuid::Uuid> = workspaces::Entity::find()
            .select_only()
            .column(workspaces::Column::Id)
            .filter(workspaces::Column::Id.eq(workspace_id))
            .limit(1)
            .into_tuple()
            .one(&orm(&pre.pool))
            .await
            .map_err(|_| Denial::ServerError)?;
        hit.is_some()
    };
    // Plain-instance before-image (`Project.objects.get` shape): the full
    // project row, soft-delete-guarded, rendered without annotations.
    let plain: Option<Row> = ConnectionTrait::query_one(
        &orm(&pre.pool),
        projects::Entity::find()
            .filter(projects::Column::Id.eq(project_id))
            .filter(projects::Column::DeletedAt.is_null())
            .build(DbBackend::Postgres),
    )
    .await
    .map_err(|_| Denial::ServerError)?;
    let Some(plain) = plain else {
        return Err(Denial::NotFoundError("Project does not exist".to_owned()));
    };
    if !ws_exists {
        return Err(Denial::NotFoundError("Project does not exist".to_owned()));
    }
    // Before-image for the activity call (`views/project.py:412`): a plain
    // instance, so the annotation keys are absent (`SkipField`).
    let snapshot = render_project(
        &pre.pool,
        &plain,
        None,
        false,
        &timezone,
        None,
        None,
        &pre.actor.id,
    )
    .await?;
    let project_name: String = plain.try_get("", "name").map_err(|_| Denial::ServerError)?;
    let was_default: bool = plain
        .try_get("", "is_default")
        .map_err(|_| Denial::ServerError)?;
    let was_archived: Option<chrono::DateTime<chrono::Utc>> = plain
        .try_get("", "archived_at")
        .map_err(|_| Denial::ServerError)?;
    // `intake_view` defaults to the stored value (`views/project.py:414`).
    // The merge only feeds the serializer: `requested_data` below stays the
    // raw body exactly as sent.
    let (input, from_form) = parse_write_body(headers, raw_body)?;
    let mut merged = input.clone();
    // Django `request.data.get("intake_view", project.intake_view)`: a
    // QueryDict `.get` returns the last raw value, so for a form body the
    // `**` spread's list is replaced by its final element (PIDASHCONV-1149).
    if from_form {
        if let Some(Value::Array(items)) = merged.get("intake_view") {
            if let Some(last) = items.last() {
                let last = last.clone();
                merged.insert("intake_view".to_owned(), last);
            }
        }
    }
    if !merged.contains_key("intake_view") {
        let current: bool = plain
            .try_get("", "intake_view")
            .map_err(|_| Denial::ServerError)?;
        merged.insert("intake_view".to_owned(), Value::Bool(current));
    }
    if was_archived.is_some() {
        return Err(Denial::BadError(
            "Archived project cannot be updated".to_owned(),
        ));
    }
    // Agent-run lock on the project's default work type
    // (`views/project.py` patch, PDASHOSS01-234): after the archived guard,
    // before the serializer.
    let stored_work_type: String = plain
        .try_get("", "default_work_type")
        .map_err(|_| Denial::ServerError)?;
    if default_work_type_locked(headers, &input, from_form, &stored_work_type) {
        return Err(Denial::ForbiddenError(
            DEFAULT_WORK_TYPE_LOCKED_MESSAGE.to_owned(),
        ));
    }
    // NEWPIDASH-278: nested `settings` partial update. Not a v1
    // serializer field — `coerce_write` ignores the key — so it is
    // handled here: per-key permission (403), strict validation
    // (400), then the atomic merge after the update write below.
    let mut settings_merge = match merged.get("settings") {
        None => None,
        Some(fragment) => {
            let facts =
                project_base_facts(&pre.pool, &workspace_id, slug, &pre.actor.id, &project_id)
                    .await?;
            let project_role = if facts.is_project_admin {
                pidash_auth::permissions::ROLE_ADMIN
            } else {
                pidash_auth::permissions::ROLE_GUEST
            };
            let workspace_role = if facts.is_workspace_admin {
                pidash_auth::permissions::ROLE_ADMIN
            } else {
                pidash_auth::permissions::ROLE_GUEST
            };
            match pidash_services::domain::project_settings::authorize_and_validate(
                fragment,
                project_role,
                workspace_role,
            ) {
                Ok(merge) => Some(merge),
                Err(error) => return Err(settings_patch_denial(error)),
            }
        }
    };
    let mut data = coerce_write(&pre.pool, &merged, true, true).await?;
    // Inherited `validate()` first (`ProjectCreateSerializer.validate`).
    let name = field_str(&data, "name");
    let identifier_raw = field_str(&data, "identifier");
    let executor = field_str(&data, "default_agent_executor");
    let work_type = field_str(&data, "default_work_type");
    let lead = field_fk(&data, "project_lead").unwrap_or(None);
    let assignee = field_fk(&data, "default_assignee").unwrap_or(None);
    let lead_member = match lead {
        Some(id) => Some(workspace_has_member(&pre.pool, &workspace_id, &id).await?),
        None => None,
    };
    let assignee_member = match assignee {
        Some(id) => Some(workspace_has_member(&pre.pool, &workspace_id, &id).await?),
        None => None,
    };
    let shared = ser::SharedChecks {
        executor: executor.as_deref(),
        work_type: work_type.as_deref(),
        managed_enabled: state.settings().pidash_agent.enabled,
        name: name.as_deref(),
        identifier: identifier_raw.as_deref(),
        project_lead_is_member: lead_member,
        default_assignee_is_member: assignee_member,
    };
    ser::validate_shared(&shared).map_err(ser_denial)?;
    // `update()` tail (`serializers/project.py:214-248`), probed against
    // live Django rather than read:
    // * `default_state` was provided (field validation already proved the
    //   row exists): the scope filter passes the State *instance* as the
    //   UUID lookup (`:227`), so Django's `ValidationError` escapes the
    //   view's DRF-only `except` into the base-handler 400 — for a
    //   same-project state as well as a foreign one.
    // * `estimate` outside the project misses the scope filter (`:234`,
    //   correct `.id` usage) → DRF `ValidationError` → the view's generic
    //   `except` → the identifier-taken 409 (ported bug).
    // * Unsetting the default without a replacement (`:238`) → DRF
    //   `ValidationError` → the same 409.
    // * The name/identifier rechecks (`:218-222`) repeat values `validate()`
    //   already passed — unreachable.
    let default_state = field_fk(&data, "default_state").unwrap_or(None);
    if default_state.is_some() {
        return Err(Denial::BadError("Please provide valid detail".to_owned()));
    }
    let estimate = field_fk(&data, "estimate").unwrap_or(None);
    if let Some(id) = estimate {
        if !estimate_in_project(&pre.pool, &project_id, &id).await? {
            return Err(Denial::Conflict(
                pidash_services::v1_projects::ser_project::IDENTIFIER_TAKEN_BODY.to_owned(),
            ));
        }
    }
    let wants_default = field_bool(&data, "is_default");
    if was_default && wants_default == Some(false) {
        return Err(Denial::Conflict(
            pidash_services::v1_projects::ser_project::IDENTIFIER_TAKEN_BODY.to_owned(),
        ));
    }
    // NEWPIDASH-409: the `repos` fragment is authoritative for list
    // membership while a legacy `repo_url`/`base_branch` change updates
    // the matching entry; the columns follow a rename or clear on
    // remove (double delete).
    // Re-read: the `snapshot` render above may have copied a legacy-only
    // repo into `settings.repos`, so `plain` is stale for planning (else
    // a `repo_url` change keeps the old repo too).
    let current: Row = ConnectionTrait::query_one(
        &orm(&pre.pool),
        projects::Entity::find()
            .filter(projects::Column::Id.eq(project_id))
            .filter(projects::Column::DeletedAt.is_null())
            .build(DbBackend::Postgres),
    )
    .await
    .map_err(|_| Denial::ServerError)?
    .ok_or_else(|| Denial::NotFoundError("Project does not exist".to_owned()))?;
    let instance_settings: Value = current
        .try_get("", "settings")
        .map_err(|_| Denial::ServerError)?;
    let instance_repo_url: String = current
        .try_get("", "repo_url")
        .map_err(|_| Denial::ServerError)?;
    let instance_base_branch: String = current
        .try_get("", "base_branch")
        .map_err(|_| Denial::ServerError)?;
    let repo_plan = plan_repo_sync_v1(
        &instance_settings,
        &instance_repo_url,
        &instance_base_branch,
        settings_merge.as_ref().and_then(|merge| merge.get("repos")),
        field_str(&data, "repo_url").as_deref(),
        field_str(&data, "base_branch").as_deref(),
    )?;
    if let Some(url) = repo_plan.repo_url {
        data.fields
            .insert("repo_url".to_owned(), FieldValue::Str(url));
    }
    if let Some(branch) = repo_plan.base_branch {
        data.fields
            .insert("base_branch".to_owned(), FieldValue::Str(branch));
    }
    if let Some(fragment) = repo_plan.repos_fragment {
        settings_merge
            .get_or_insert_with(|| Value::Object(serde_json::Map::new()))
            .as_object_mut()
            .expect("settings merge is an object")
            .insert("repos".to_owned(), fragment);
    }
    if let Some(text) = field_str(&data, "project_context") {
        settings_merge
            .get_or_insert_with(|| Value::Object(serde_json::Map::new()))
            .as_object_mut()
            .expect("settings merge is an object")
            .insert("project_context".to_owned(), Value::String(text));
    }
    apply_project_update(
        &pre.pool,
        &project_id,
        &workspace_id,
        &pre.actor.id,
        &data,
        was_default,
    )
    .await?;
    if let Some(merge) = &settings_merge {
        pidash_services::domain::project_settings::apply_settings_merge(
            &orm(&pre.pool),
            merge,
            chrono::Utc::now(),
            pre.actor.id,
            project_id,
        )
        .await
        .map_err(|_| Denial::ServerError)?;
    }
    // `intake_view` newly truthy + no default `Intake` → create it
    // (`views/project.py:431-438`, pre-save name in the title).
    let intake_view_now: bool = {
        let hit: Option<bool> = projects::Entity::find()
            .select_only()
            .column(projects::Column::IntakeView)
            .filter(projects::Column::Id.eq(project_id))
            .into_tuple()
            .one(&orm(&pre.pool))
            .await
            .map_err(|_| Denial::ServerError)?;
        hit.unwrap_or(false)
    };
    if intake_view_now {
        let has_default_intake = {
            let hit: Option<uuid::Uuid> = intakes::Entity::find()
                .select_only()
                .column(intakes::Column::Id)
                .filter(intakes::Column::ProjectId.eq(project_id))
                .filter(intakes::Column::IsDefault.eq(true))
                .filter(intakes::Column::DeletedAt.is_null())
                .limit(1)
                .into_tuple()
                .one(&orm(&pre.pool))
                .await
                .map_err(|_| Denial::ServerError)?;
            hit.is_some()
        };
        if !has_default_intake {
            let now = chrono::Utc::now();
            // `intakes` is not a write-guard covered table, so the write
            // goes directly through SeaORM.
            let model = intakes::ActiveModel {
                id: Set(uuid::Uuid::new_v4()),
                created_at: Set(now.into()),
                updated_at: Set(now.into()),
                name: Set(format!("{project_name} Intake")),
                description: Set(String::new()),
                is_default: Set(true),
                view_props: Set(serde_json::json!({})),
                created_by_id: Set(Some(pre.actor.id)),
                project_id: Set(project_id),
                updated_by_id: Set(None),
                workspace_id: Set(workspace_id),
                logo_props: Set(serde_json::json!({})),
                deleted_at: Set(None),
            };
            intakes::Entity::insert(model)
                .exec_without_returning(&orm(&pre.pool))
                .await
                .map_err(|_| Denial::ServerError)?;
        }
    }
    let row = fetch_detail_row(&pre.pool, slug, &pre.actor.id, &project_id)
        .await?
        .ok_or(Denial::ServerError)?;
    let ann = detail_annotations(&row)?;
    let requested = activity_requested(input, from_form);
    let kwargs = pidash_services::v1_projects::tasks::update_kwargs(
        &project_id.to_string(),
        requested,
        &snapshot,
        &pre.actor.id.to_string(),
        slug,
        &app_origin(state),
    );
    enqueue_best_effort(
        &pre.pool,
        pidash_services::v1_projects::tasks::MODEL_ACTIVITY_TASK,
        kwargs,
    )
    .await;
    let text = render_project(
        &pre.pool,
        &row,
        Some(&ann),
        false,
        &timezone,
        None,
        None,
        &pre.actor.id,
    )
    .await?;
    Ok(json_ok(text))
}

/// `Estimate.objects.filter(project=instance, id=...)`.
pub async fn estimate_in_project(
    pool: &PgPool,
    project_id: &uuid::Uuid,
    estimate_id: &uuid::Uuid,
) -> Result<bool, Denial> {
    let hit: Option<uuid::Uuid> = estimates::Entity::find()
        .select_only()
        .column(estimates::Column::Id)
        .filter(estimates::Column::Id.eq(*estimate_id))
        .filter(estimates::Column::ProjectId.eq(*project_id))
        .filter(estimates::Column::DeletedAt.is_null())
        .limit(1)
        .into_tuple()
        .one(&orm(pool))
        .await
        .map_err(|_| Denial::ServerError)?;
    Ok(hit.is_some())
}

/// Apply the PATCH writes (`ProjectUpdateSerializer.update` +
/// `Project.save`): only provided fields, identifier re-normalised, the
/// `is_default` atomic unset, the model backstop, `updated_by` stamping.
/// Unique violations answer the 409 name body.
pub async fn apply_project_update(
    pool: &PgPool,
    project_id: &uuid::Uuid,
    workspace_id: &uuid::Uuid,
    actor_id: &uuid::Uuid,
    data: &WriteData,
    was_default: bool,
) -> Result<(), Denial> {
    use pidash_services::v1_projects::ser_project as ser;
    let now = chrono::Utc::now();
    // One assignment per provided field, in order; the domain stamps the
    // audit pair (`updated_at`, `updated_by_id`) ahead of them.
    use pidash_services::domain::projects::{ProjectPatchBind, ProjectPatchSet};
    let mut sets: Vec<ProjectPatchSet> = Vec::new();
    let push = |sets: &mut Vec<ProjectPatchSet>, col: &str, value: ProjectPatchBind| {
        sets.push(ProjectPatchSet {
            column: col.to_owned(),
            value,
        });
    };
    if let Some(v) = field_str(data, "name") {
        push(&mut sets, "name", ProjectPatchBind::Str(v));
    }
    if let Some(v) = field_str(data, "description") {
        push(&mut sets, "description", ProjectPatchBind::Str(v));
    }
    for key in [
        "project_lead_id",
        "default_assignee_id",
        "default_state_id",
        "estimate_id",
    ] {
        let field = match key {
            "project_lead_id" => "project_lead",
            "default_assignee_id" => "default_assignee",
            "default_state_id" => "default_state",
            _ => "estimate",
        };
        if let Some(v) = field_fk(data, field) {
            push(&mut sets, key, ProjectPatchBind::OptUuid(v));
        }
    }
    if let Some(v) = field_str(data, "identifier") {
        push(
            &mut sets,
            "identifier",
            ProjectPatchBind::Str(ser::normalize_identifier(&v)),
        );
    }
    if let Some(v) = field_json(data, "icon_prop") {
        push(&mut sets, "icon_prop", ProjectPatchBind::Json(v));
    }
    for key in ["emoji", "cover_image", "external_source", "external_id"] {
        if let Some(v) = field_opt_str(data, key) {
            push(&mut sets, key, ProjectPatchBind::OptStr(v));
        }
    }
    for key in [
        "module_view",
        "cycle_view",
        "issue_views_view",
        "page_view",
        "intake_view",
        "guest_view_all_features",
        "members_can_edit_states",
        "is_issue_type_enabled",
        "is_time_tracking_enabled",
        "is_default",
    ] {
        if let Some(v) = field_bool(data, key) {
            push(&mut sets, key, ProjectPatchBind::Bool(v));
        }
    }
    for key in ["archive_in", "close_in"] {
        if let Some(v) = field_int(data, key) {
            push(&mut sets, key, ProjectPatchBind::Int(v));
        }
    }
    if let Some(v) = field_str(data, "timezone") {
        push(&mut sets, "timezone", ProjectPatchBind::Str(v));
    }
    if let Some(v) = field_str(data, "repo_url") {
        push(&mut sets, "repo_url", ProjectPatchBind::Str(v));
    }
    if let Some(v) = field_str(data, "base_branch") {
        push(&mut sets, "base_branch", ProjectPatchBind::Str(v));
    }
    if let Some(v) = field_str(data, "default_agent_executor") {
        // #2903: deprecated choices translate to local_runner on write.
        let stored = match pidash_types::agent_runs::normalize_executor_write(&v) {
            Some(kind) => kind.value().to_owned(),
            None => v,
        };
        push(
            &mut sets,
            "default_agent_executor",
            ProjectPatchBind::Str(stored),
        );
    }
    if let Some(v) = field_str(data, "dedicated_runner_lost_action") {
        push(
            &mut sets,
            "dedicated_runner_lost_action",
            ProjectPatchBind::Str(v),
        );
    }
    if let Some(v) = field_str(data, "default_work_type") {
        push(&mut sets, "default_work_type", ProjectPatchBind::Str(v));
    }
    // New `is_default` value (or the stored one when untouched).
    let new_default: bool = field_bool(data, "is_default").unwrap_or(was_default);
    // Model backstop (`db/models/project.py:274-290`): unsetting the last
    // default raises Django's `ValidationError` → the base-handler 400.
    if !new_default && was_default {
        let replacement = {
            let hit: Option<uuid::Uuid> = projects::Entity::find()
                .select_only()
                .column(projects::Column::Id)
                .filter(projects::Column::WorkspaceId.eq(*workspace_id))
                .filter(projects::Column::IsDefault.eq(true))
                .filter(projects::Column::Id.ne(*project_id))
                .filter(projects::Column::DeletedAt.is_null())
                .limit(1)
                .into_tuple()
                .one(&orm(pool))
                .await
                .map_err(|_| Denial::ServerError)?;
            hit.is_some()
        };
        if !replacement {
            return Err(Denial::BadError("Please provide valid detail".to_owned()));
        }
    }
    let mut tx = pool.begin().await.map_err(|_| Denial::ServerError)?;
    if ser::unsets_other_defaults(field_bool(data, "is_default")) {
        pidash_services::domain::projects::unset_other_project_defaults(
            &pidash_db::orm_tx::TxConn::new(&mut tx),
            *workspace_id,
            *project_id,
        )
        .await
        .map_err(|_| Denial::ServerError)?;
    }
    match pidash_services::domain::projects::apply_project_patch(
        &pidash_db::orm_tx::TxConn::new(&mut tx),
        &sets,
        now,
        *actor_id,
        *project_id,
    )
    .await
    {
        Ok(_) => {}
        Err(sqlx::Error::Database(db)) if db.code().as_deref() == Some("23505") => {
            return Err(Denial::Conflict(ser::NAME_TAKEN_BODY.to_owned()));
        }
        Err(_) => return Err(Denial::ServerError),
    }
    tx.commit().await.map_err(|_| Denial::ServerError)?;
    Ok(())
}

/// `DELETE workspaces/<slug>/projects/<pk>/`
/// (`views/project.py:480-508`): default projects refuse with 400,
/// favorites soft-delete by the triple filter, then the project
/// soft-deletes (with its related-objects fan-out) and the webhook
/// activity fires.
pub async fn delete_project_inner(
    state: &AppState,
    headers: &HeaderMap,
    slug: &str,
    pk: &str,
) -> Result<Response, Denial> {
    let pre = preamble(state, headers, slug).await?;
    let project_id = rewrite_project_id(&pre.pool, slug, pk).await?;
    let workspace_id = pre.workspace_id.ok_or(Denial::Forbidden)?;
    require_project_base(
        &pre.pool,
        &workspace_id,
        slug,
        &pre.actor.id,
        Some(&project_id),
        "DELETE",
    )
    .await?;
    // Gate passed: activate the stored zone now (`TimezoneMixin.initial`
    // runs after permissions; an unknown zone 400s only for survivors).
    activate_timezone(pre.actor.timezone.as_deref())?;
    let row: Option<bool> = projects::Entity::find()
        .select_only()
        .column(projects::Column::IsDefault)
        .filter(projects::Column::Id.eq(project_id))
        .filter(projects::Column::WorkspaceId.eq(workspace_id))
        .filter(projects::Column::DeletedAt.is_null())
        .into_tuple()
        .one(&orm(&pre.pool))
        .await
        .map_err(|_| Denial::ServerError)?;
    let Some(is_default) = row else {
        return Err(Denial::NotFound);
    };
    if is_default {
        return Err(Denial::BadError(
            "Default project cannot be deleted".to_owned(),
        ));
    }
    let now = chrono::Utc::now();
    // `UserFavorite` cascade (`views/project.py:493`): queryset
    // soft-delete over the triple filter.
    // `user_favorites` is not a write-guard covered table, so the write
    // goes directly through SeaORM.
    user_favorites::Entity::update_many()
        .col_expr(user_favorites::Column::DeletedAt, Expr::value(now))
        .filter(user_favorites::Column::EntityType.eq("project"))
        .filter(user_favorites::Column::EntityIdentifier.eq(project_id))
        .filter(user_favorites::Column::ProjectId.eq(project_id))
        .filter(user_favorites::Column::DeletedAt.is_null())
        .exec(&orm(&pre.pool))
        .await
        .map_err(|_| Denial::ServerError)?;
    // Instance `delete()` → `save()`: `deleted_at` + `updated_*`.
    pidash_services::domain::projects::soft_delete_v1_project(
        &pidash_db::pool::sea_orm_connection(&pre.pool),
        project_id,
        pre.actor.id,
        now,
    )
    .await
    .map_err(|_| Denial::ServerError)?;
    enqueue_soft_delete(&pre.pool, "project", &project_id).await;
    // `webhook_activity.delay(...)` (`views/project.py:495-507`).
    let kwargs = pidash_services::v1_projects::tasks::delete_kwargs(
        &pre.actor.id.to_string(),
        slug,
        &app_origin(state),
        &project_id.to_string(),
    );
    enqueue_best_effort(
        &pre.pool,
        pidash_services::v1_projects::tasks::WEBHOOK_ACTIVITY_TASK,
        kwargs,
    )
    .await;
    Ok(no_content())
}

/// One `DEFAULT_STATES` row (`views/project.py:240-256`).
/// `bulk_create` calls no `save()`, so `slug` keeps the field default
/// `""` (`db/models/state.py:124`) — the `save()` slugification (`:160`)
/// never runs on this path (PIDASHCONV-893).
#[allow(clippy::too_many_arguments)]
pub async fn insert_default_state(
    pool: &PgPool,
    project_id: &uuid::Uuid,
    workspace_id: &uuid::Uuid,
    actor_id: &uuid::Uuid,
    name: &str,
    color: &str,
    sequence: f64,
    group: &str,
    default: bool,
    is_hidden: bool,
    now: &chrono::DateTime<chrono::Utc>,
) -> Result<(), Denial> {
    pidash_services::domain::projects::states::add_default(
        &pidash_db::pool::sea_orm_connection(pool),
        &pidash_services::domain::projects::states::NewDefaultState {
            project_id: *project_id,
            workspace_id: *workspace_id,
            name,
            color,
            sequence,
            group,
            default,
            is_hidden,
            created_by: *actor_id,
            now: *now,
        },
    )
    .await
    .map_err(|_| Denial::ServerError)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use sea_orm::sea_query::PostgresQueryBuilder;

    #[test]
    fn summary_statement_is_one_statement_with_count_columns() {
        // `summary_counts` stays one round-trip: one `COUNT(*)` scalar
        // subquery column per field, sorted, `pages` aliased `pages_count`.
        // Empty in, `None` out (no query).
        let pid = uuid::Uuid::parse_str("11111111-1111-1111-1111-111111111111").unwrap();
        assert!(summary_statement(pid, &[]).is_none());
        assert!(summary_statement(pid, &["bogus"]).is_none());
        let sql = summary_statement(pid, ALLOWED_SUMMARY_FIELDS)
            .expect("full statement")
            .to_string(PostgresQueryBuilder);
        // One outer SELECT (subqueries are nested, not extra statements).
        assert_eq!(sql.matches("SELECT").count(), 9, "{sql}");
        assert!(!sql.contains(';'), "{sql}");
        for alias in [
            r#"AS "members""#,
            r#"AS "states""#,
            r#"AS "labels""#,
            r#"AS "cycles""#,
            r#"AS "modules""#,
            r#"AS "issues""#,
            r#"AS "intakes""#,
            r#"AS "pages_count""#,
        ] {
            assert!(sql.contains(alias), "{sql}");
        }
        // Sorted column order (old `ordered.sort()`).
        let members_at = sql.find(r#"AS "members""#).unwrap();
        let pages_at = sql.find(r#"AS "pages_count""#).unwrap();
        assert!(members_at < pages_at, "{sql}");
        // Subquery predicates: soft-delete scope on every table,
        // `is_active` only on members, triage-group only on issues.
        assert!(
            sql.contains(
                r#"FROM "project_members" WHERE "project_members"."project_id" = '11111111-1111-1111-1111-111111111111' AND "project_members"."deleted_at" IS NULL AND "project_members"."is_active" = TRUE"#
            ),
            "{sql}"
        );
        assert!(sql.contains(r#"FROM "states" WHERE "states"."project_id" = '11111111-1111-1111-1111-111111111111' AND "states"."deleted_at" IS NULL"#), "{sql}");
        assert!(
            sql.contains(r#"INNER JOIN "states" AS "s" ON "s"."id" = "i"."state_id""#),
            "{sql}"
        );
        assert!(sql.contains(r#""s"."group" <> 'triage'"#), "{sql}");
        assert!(sql.contains(r#"FROM "intake_issues""#), "{sql}");
        assert!(sql.contains(r#"FROM "project_pages""#), "{sql}");
        // Narrow request renders only that column.
        let narrow = summary_statement(pid, &["states"])
            .expect("narrow statement")
            .to_string(PostgresQueryBuilder);
        assert!(narrow.contains(r#"AS "states""#), "{narrow}");
        assert!(!narrow.contains(r#"AS "members""#), "{narrow}");
    }

    #[test]
    fn soft_delete_message_shape() {
        let id = uuid::Uuid::nil();
        let message = soft_delete_message("project", &id);
        assert_eq!(
            message.task,
            pidash_jobs::tasks_cleanup::deletion::SOFT_DELETE_TASK
        );
        assert_eq!(
            message.args,
            vec![
                Value::String("db".to_owned()),
                Value::String("project".to_owned()),
                Value::String(id.to_string()),
            ]
        );
        assert_eq!(message.kwargs.get("using"), Some(&Value::Null));
        assert_eq!(message.kwargs.len(), 1);
    }

    #[test]
    fn user_property_defaults_match_python() {
        // Exact dicts from issue.py:50-91. The display_properties dict
        // carries sub_issue_count (not the display_filters key sub_issue;
        // PIDASHCONV-892).
        let (filters, display_filters, display_properties) = user_property_defaults();
        assert_eq!(
            filters,
            serde_json::json!({
                "priority": null, "state": null, "state_group": null,
                "assignees": null, "created_by": null, "labels": null,
                "start_date": null, "target_date": null, "subscriber": null
            })
        );
        assert_eq!(
            display_filters,
            serde_json::json!({
                "group_by": null, "order_by": "-created_at", "type": null,
                "sub_issue": true, "show_empty_groups": true,
                "layout": "list", "calendar_date_range": ""
            })
        );
        assert_eq!(
            display_properties,
            serde_json::json!({
                "assignee": true, "attachment_count": true, "created_on": true,
                "due_date": true, "estimate": true, "key": true, "labels": true,
                "link": true, "priority": true, "start_date": true, "state": true,
                "sub_issue_count": true, "updated_on": true
            })
        );
    }

    #[test]
    fn python_str_matches_cpython() {
        // A bare string is `str`, not `repr`; containers use the shared
        // CPython `repr` (quote choice, control escapes, float formatting).
        assert_eq!(python_str(&serde_json::json!("UTC")), "UTC");
        assert_eq!(python_str(&serde_json::json!(["UTC"])), "['UTC']");
        assert_eq!(python_str(&serde_json::json!(["it's"])), r#"["it's"]"#);
        assert_eq!(python_str(&serde_json::json!(["a\nb"])), r#"['a\nb']"#);
        assert_eq!(
            python_str(&serde_json::json!({ "a": true, "b": null })),
            "{'a': True, 'b': None}"
        );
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

    fn denial_body(denial: Denial) -> (u16, String) {
        let (status, body) = denial.status_and_body();
        (status.as_u16(), body)
    }

    #[test]
    fn denial_bodies_are_byte_identical() {
        assert_eq!(
            denial_body(Denial::Unauthorized),
            (
                401,
                r#"{"detail":"Authentication credentials were not provided."}"#.to_owned()
            )
        );
        assert_eq!(
            denial_body(Denial::InvalidToken),
            (
                403,
                r#"{"detail":"Given API token is not valid"}"#.to_owned()
            )
        );
        assert_eq!(
            denial_body(Denial::Forbidden),
            (
                403,
                r#"{"detail":"You do not have permission to perform this action."}"#.to_owned()
            )
        );
        assert_eq!(
            denial_body(Denial::NotFound),
            (
                404,
                r#"{"error":"The requested resource does not exist."}"#.to_owned()
            )
        );
        assert_eq!(
            denial_body(Denial::ProjectNotFound),
            (404, r#"{"detail":"Project not found"}"#.to_owned())
        );
        assert_eq!(
            denial_body(Denial::ServerError),
            (
                500,
                r#"{"error":"Something went wrong please try again later"}"#.to_owned()
            )
        );
        assert_eq!(
            denial_body(Denial::BadError(
                "Archived project cannot be updated".to_owned()
            )),
            (
                400,
                r#"{"error":"Archived project cannot be updated"}"#.to_owned()
            )
        );
        assert_eq!(
            denial_body(Denial::NotFoundError("Project not found".to_owned())),
            (404, r#"{"error":"Project not found"}"#.to_owned())
        );
        assert_eq!(
            denial_body(Denial::Conflict(
                r#"{"identifier":"The project identifier is already taken"}"#.to_owned()
            )),
            (
                409,
                r#"{"identifier":"The project identifier is already taken"}"#.to_owned()
            )
        );
    }

    #[test]
    fn parse_body_shapes() {
        assert!(parse_body(b"").expect("empty").is_empty());
        let map = parse_body(br#"{"name":"N"}"#).expect("object");
        assert_eq!(map.get("name"), Some(&Value::String("N".to_owned())));
        let Err(Denial::FieldErrors(body)) = parse_body(b"[1]") else {
            panic!("non-object is a field error");
        };
        assert_eq!(
            body,
            r#"{"non_field_errors":["Invalid data. Expected a dictionary, but got list."]}"#
        );
        let Err(Denial::BadDetail(_)) = parse_body(b"{oops") else {
            panic!("malformed json is a parse error");
        };
    }

    #[test]
    fn write_body_negotiates() {
        let form = |body: &[u8], len: usize| {
            let mut headers = HeaderMap::new();
            headers.insert(
                "content-type",
                "application/x-www-form-urlencoded".parse().unwrap(),
            );
            headers.insert("content-length", len.to_string().parse().unwrap());
            parse_write_body(&headers, body)
        };
        let body = b"name=F&identifier=F1";
        let (map, from_form) = form(body, body.len()).expect("form");
        assert!(from_form);
        // `{**request.data}` spreads the QueryDict: every key is a list.
        assert_eq!(
            map.get("name"),
            Some(&Value::Array(vec![Value::String("F".to_owned())]))
        );
        assert_eq!(
            map.get("identifier"),
            Some(&Value::Array(vec![Value::String("F1".to_owned())]))
        );
        let mut headers = HeaderMap::new();
        headers.insert("content-type", "text/plain".parse().unwrap());
        headers.insert("content-length", "1".parse().unwrap());
        let err = parse_write_body(&headers, b"x").expect_err("415");
        assert!(matches!(err, Denial::UnsupportedMediaType(_)));
        let mut headers = HeaderMap::new();
        headers.insert("content-type", "application/json".parse().unwrap());
        headers.insert("content-length", "22".parse().unwrap());
        let (map, from_form) =
            parse_write_body(&headers, br#"{"name":"N","identifier":"I"}"#).expect("json");
        assert!(!from_form);
        assert_eq!(map.get("name"), Some(&Value::String("N".to_owned())));
    }

    #[test]
    fn activity_requested_scalarizes_form_lists() {
        // Form bodies validate as `{key: [values]}` but the enqueued
        // `model_activity` payload renders Django's `json.dumps(QueryDict)`:
        // last value wins per key (PIDASHCONV-1149).
        let mut map = serde_json::Map::new();
        map.insert(
            "intake_view".to_owned(),
            Value::Array(vec![Value::String("1".to_owned())]),
        );
        map.insert(
            "name".to_owned(),
            Value::Array(vec![
                Value::String("a".to_owned()),
                Value::String("b".to_owned()),
            ]),
        );
        assert_eq!(
            activity_requested(map.clone(), true),
            serde_json::json!({"intake_view": "1", "name": "b"})
        );
        // JSON input is passed through untouched (no scalarization).
        assert_eq!(
            activity_requested(map, false),
            serde_json::json!({"intake_view": ["1"], "name": ["a", "b"]})
        );
    }

    #[test]
    fn char_coercion_trims_and_guards() {
        assert_eq!(
            coerce_char(&Value::String("  ENG  ".to_owned()), false, Some(12)).expect("trim"),
            "ENG"
        );
        assert_eq!(
            coerce_char(&Value::from(5), false, Some(255)).expect("number"),
            "5"
        );
        let Err(CoerceFail::Msg(message)) =
            coerce_char(&Value::String("   ".to_owned()), false, Some(255))
        else {
            panic!("whitespace-only is blank");
        };
        assert_eq!(message, "This field may not be blank.");
        let long = "x".repeat(13);
        let Err(CoerceFail::Msg(message)) = coerce_char(&Value::String(long), false, Some(12))
        else {
            panic!("over-long fails");
        };
        assert_eq!(message, "Ensure this field has no more than 12 characters.");
        // Booleans never coerce to strings.
        assert!(matches!(
            coerce_char(&Value::Bool(true), false, Some(255)),
            Err(CoerceFail::Msg(_))
        ));
    }

    #[test]
    fn bool_coercion_sets() {
        assert!(coerce_bool(&Value::Bool(true)).expect("bool"));
        assert!(coerce_bool(&Value::String("YES".to_owned())).expect("yes"));
        assert!(!coerce_bool(&Value::from(0)).expect("zero"));
        assert!(coerce_bool(&Value::from(1)).expect("one"));
        assert!(matches!(
            coerce_bool(&Value::String("maybe".to_owned())),
            Err(CoerceFail::Msg(_))
        ));
        assert!(matches!(coerce_bool(&Value::Null), Err(CoerceFail::Msg(_))));
    }

    #[test]
    fn int_coercion_decimal_suffix_and_range() {
        assert_eq!(coerce_int(&Value::from(3), 0, 12).expect("int"), 3);
        assert_eq!(
            coerce_int(&Value::String("1.0".to_owned()), 0, 12).expect("decimal"),
            1
        );
        assert!(matches!(
            coerce_int(&Value::String("1.2".to_owned()), 0, 12),
            Err(CoerceFail::Msg(_))
        ));
        assert!(matches!(
            coerce_int(&Value::Bool(true), 0, 12),
            Err(CoerceFail::Msg(_))
        ));
        let Err(CoerceFail::Msg(message)) = coerce_int(&Value::from(13), 0, 12) else {
            panic!("max validator fires");
        };
        assert_eq!(message, "Ensure this value is less than or equal to 12.");
        let Err(CoerceFail::Msg(message)) = coerce_int(&Value::from(-1), 0, 12) else {
            panic!("min validator fires");
        };
        assert_eq!(message, "Ensure this value is greater than or equal to 0.");
    }

    #[test]
    fn choice_and_timezone_membership() {
        assert_eq!(
            coerce_choice(
                &Value::String("cloud_agent".to_owned()),
                &["local_runner", "cloud_agent", "managed_runner"]
            )
            .expect("member"),
            "cloud_agent"
        );
        let Err(CoerceFail::Msg(message)) =
            coerce_choice(&Value::String("hyper".to_owned()), &["local_runner"])
        else {
            panic!("non-member fails");
        };
        assert_eq!(message, "\"hyper\" is not a valid choice.");
        assert!(
            super::super::tz_zones::PYTZ_COMMON_TIMEZONES
                .windows(2)
                .all(|w| w[0] < w[1]),
            "zone list stays sorted for binary search"
        );
        assert!(super::super::tz_zones::PYTZ_COMMON_TIMEZONES
            .binary_search(&"UTC")
            .is_ok());
    }

    #[test]
    fn list_order_validation() {
        // Known queryset arms render SQL.
        for key in ["sort_order", "-created_at", "name"] {
            assert!(
                resolve_list_order(key).expect("known").contains("ORDER BY"),
                "{key}"
            );
        }
        // Concrete columns and annotations order directly.
        assert!(resolve_list_order("-identifier")
            .expect("column")
            .contains("ORDER BY \"identifier\" DESC"));
        // Unknown keys are Django's `FieldError` → the generic 500.
        assert!(matches!(
            resolve_list_order("nope"),
            Err(Denial::ServerError)
        ));
    }

    #[test]
    fn read_field_order_pins_wire_order() {
        // `[pk] + declared annotations + concrete fields + forward relations`.
        assert_eq!(
            &READ_FIELD_ORDER[..9],
            &[
                "id",
                "total_members",
                "total_cycles",
                "total_modules",
                "is_member",
                "sort_order",
                "member_role",
                "is_deployed",
                "cover_image_url",
            ]
        );
        assert_eq!(
            &READ_FIELD_ORDER[9..13],
            &["created_at", "updated_at", "deleted_at", "name",]
        );
        assert_eq!(
            &READ_FIELD_ORDER[READ_FIELD_ORDER.len() - 8..],
            &[
                "created_by",
                "updated_by",
                "workspace",
                "default_assignee",
                "project_lead",
                "cover_image_asset",
                "estimate",
                "default_state",
            ]
        );
        // `settings` (NEWPIDASH-278): Django renders it after
        // `default_work_type`, which follows `dedicated_runner_lost_action`
        // (NEWPIDASH-313: model definition order).
        let dedicated_at = READ_FIELD_ORDER
            .iter()
            .position(|key| *key == "dedicated_runner_lost_action")
            .expect("dedicated_runner_lost_action");
        let work_type_at = READ_FIELD_ORDER
            .iter()
            .position(|key| *key == "default_work_type")
            .expect("default_work_type");
        assert_eq!(work_type_at, dedicated_at + 1);
        let settings_at = READ_FIELD_ORDER
            .iter()
            .position(|key| *key == "settings")
            .expect("settings");
        assert_eq!(READ_FIELD_ORDER[settings_at - 1], "default_work_type");
        assert_eq!(ALLOWED_SUMMARY_FIELDS.len(), 8);
    }

    #[test]
    fn ser_error_mapping_keeps_phases() {
        use pidash_services::v1_projects::ser_project::ProjectSerError as E;
        // `validate()`-phase failures keep their own bodies.
        assert!(matches!(
            ser_denial(E::NameForbidden),
            Denial::FieldErrors(_)
        ));
        // #2903: retired refusal; the variant now maps to 400.
        assert!(matches!(
            ser_denial(E::CloudAgentUnavailable),
            Denial::FieldErrors(_)
        ));
        // `update()`-tail failures: estimate-scope and unset-default
        // collapse into the identifier 409 (probed against live Django);
        // a provided `default_state` escapes into the base-handler 400
        // because the scope filter passes the State instance as the UUID.
        assert_eq!(
            denial_body(Denial::Conflict(
                pidash_services::v1_projects::ser_project::IDENTIFIER_TAKEN_BODY.to_owned()
            )),
            (
                409,
                r#"{"identifier":"The project identifier is already taken"}"#.to_owned()
            )
        );
        assert_eq!(
            denial_body(Denial::BadError("Please provide valid detail".to_owned())),
            (400, r#"{"error":"Please provide valid detail"}"#.to_owned())
        );
    }
}

/// Live scratch-DB render (env-gated, the `handlers_members::live_tests`
/// precedent): without `DATABASE_URL` (plain `cargo test`) this skips; the
/// runbook sets `export DATABASE_URL=postgresql://…` for the real check.
/// The row is a synthetic single-row projection (no seeding, no teardown);
/// with no cover asset and no `expand`, the pool is never touched.
#[cfg(test)]
mod live_tests {
    use super::*;
    use chrono_tz::Tz;
    use sea_query::{Alias, Expr, Query};

    async fn live_pool() -> Option<sqlx::PgPool> {
        match std::env::var("DATABASE_URL") {
            Ok(url) => Some(
                sqlx::postgres::PgPoolOptions::new()
                    .max_connections(1)
                    .connect(&url)
                    .await
                    .expect("connect to scratch DATABASE_URL"),
            ),
            Err(_) => {
                eprintln!("skipping live-db test: DATABASE_URL is not set");
                None
            }
        }
    }

    #[tokio::test]
    async fn render_project_with_annotations_pins_list_shape() {
        // OVL-10 (PIDASHCONV-1656): the MCP `list_project`/`get_project`
        // combination — an annotated row renders all 8 annotation keys in
        // order, `sort_order` only for the list queryset; the v1 handlers
        // and `pidash_sdk::read::render_project` share this one renderer.
        let Some(pool) = live_pool().await else {
            return;
        };
        let row_id = uuid::Uuid::parse_str("11111111-1111-1111-1111-111111111111").unwrap();
        let ws_id = uuid::Uuid::parse_str("22222222-2222-2222-2222-222222222222").unwrap();
        let at = chrono::DateTime::parse_from_rfc3339("2026-01-02T03:04:05Z").unwrap();
        let at2 = chrono::DateTime::parse_from_rfc3339("2026-01-03T04:05:06Z").unwrap();
        let mut sel = Query::select();
        sel.expr_as(Expr::value(row_id), Alias::new("id"));
        sel.expr_as(
            Expr::value(None::<uuid::Uuid>),
            Alias::new("cover_image_asset_id"),
        );
        sel.expr_as(Expr::value(None::<String>), Alias::new("cover_image"));
        sel.expr_as(Expr::value(at), Alias::new("created_at"));
        sel.expr_as(Expr::value(at2), Alias::new("updated_at"));
        sel.expr_as(
            Expr::value(None::<chrono::DateTime<chrono::FixedOffset>>),
            Alias::new("deleted_at"),
        );
        sel.expr_as(Expr::value("CT Project"), Alias::new("name"));
        sel.expr_as(Expr::value(None::<String>), Alias::new("description"));
        sel.expr_as(Expr::value(None::<Value>), Alias::new("description_text"));
        sel.expr_as(Expr::value(None::<Value>), Alias::new("description_html"));
        sel.expr_as(Expr::value(2_i16), Alias::new("network"));
        sel.expr_as(Expr::value("CT"), Alias::new("identifier"));
        sel.expr_as(Expr::value(None::<String>), Alias::new("emoji"));
        sel.expr_as(Expr::value(None::<Value>), Alias::new("icon_prop"));
        sel.expr_as(Expr::value(false), Alias::new("module_view"));
        sel.expr_as(Expr::value(false), Alias::new("cycle_view"));
        sel.expr_as(Expr::value(false), Alias::new("issue_views_view"));
        sel.expr_as(Expr::value(false), Alias::new("page_view"));
        sel.expr_as(Expr::value(false), Alias::new("intake_view"));
        sel.expr_as(Expr::value(true), Alias::new("is_time_tracking_enabled"));
        sel.expr_as(Expr::value(true), Alias::new("is_issue_type_enabled"));
        sel.expr_as(Expr::value(false), Alias::new("is_default"));
        sel.expr_as(Expr::value(false), Alias::new("guest_view_all_features"));
        sel.expr_as(Expr::value(true), Alias::new("members_can_edit_states"));
        sel.expr_as(Expr::value(1_i32), Alias::new("archive_in"));
        sel.expr_as(Expr::value(2_i32), Alias::new("close_in"));
        sel.expr_as(Expr::value(None::<Value>), Alias::new("logo_props"));
        sel.expr_as(
            Expr::value(None::<chrono::DateTime<chrono::FixedOffset>>),
            Alias::new("archived_at"),
        );
        sel.expr_as(Expr::value("UTC"), Alias::new("timezone"));
        sel.expr_as(Expr::value(None::<String>), Alias::new("external_source"));
        sel.expr_as(Expr::value(None::<String>), Alias::new("external_id"));
        sel.expr_as(Expr::value(None::<String>), Alias::new("repo_url"));
        sel.expr_as(Expr::value(None::<String>), Alias::new("base_branch"));
        sel.expr_as(
            Expr::value(300_i32),
            Alias::new("agent_default_interval_seconds"),
        );
        sel.expr_as(Expr::value(10_i32), Alias::new("agent_default_max_ticks"));
        sel.expr_as(
            Expr::value(300_i32),
            Alias::new("agent_review_default_interval_seconds"),
        );
        sel.expr_as(
            Expr::value(300_i32),
            Alias::new("agent_test_default_interval_seconds"),
        );
        sel.expr_as(Expr::value(true), Alias::new("agent_ticking_enabled"));
        sel.expr_as(Expr::value("codex"), Alias::new("default_agent_executor"));
        sel.expr_as(
            Expr::value("fail_to_backlog"),
            Alias::new("dedicated_runner_lost_action"),
        );
        sel.expr_as(Expr::value("general"), Alias::new("default_work_type"));
        sel.expr_as(Expr::value(None::<uuid::Uuid>), Alias::new("created_by_id"));
        sel.expr_as(Expr::value(None::<uuid::Uuid>), Alias::new("updated_by_id"));
        sel.expr_as(Expr::value(ws_id), Alias::new("workspace_id"));
        sel.expr_as(
            Expr::value(None::<uuid::Uuid>),
            Alias::new("default_assignee_id"),
        );
        sel.expr_as(
            Expr::value(None::<uuid::Uuid>),
            Alias::new("project_lead_id"),
        );
        sel.expr_as(Expr::value(None::<uuid::Uuid>), Alias::new("estimate_id"));
        sel.expr_as(
            Expr::value(None::<uuid::Uuid>),
            Alias::new("default_state_id"),
        );
        sel.expr_as(Expr::value(serde_json::json!({})), Alias::new("settings"));
        let row: Row =
            sea_orm::ConnectionTrait::query_one(&orm(&pool), DbBackend::Postgres.build(&sel))
                .await
                .expect("synthetic row")
                .expect("synthetic row present");
        let ann = ReadAnnotations {
            total_members: 7,
            total_cycles: 3,
            total_modules: 2,
            is_member: true,
            sort_order: Some(15000.0),
            member_role: Some(20),
            is_deployed: false,
        };
        let tz: Tz = chrono_tz::UTC;

        // List combination: all 8 annotation keys, in wire order.
        let text = render_project(
            &pool,
            &row,
            Some(&ann),
            true,
            &tz,
            None,
            None,
            &uuid::Uuid::nil(),
        )
        .await
        .expect("renders");
        let body: serde_json::Value = serde_json::from_str(&text).expect("json");
        let obj = body.as_object().expect("object");
        let keys: Vec<&str> = obj.keys().map(String::as_str).collect();
        assert_eq!(
            &keys[..9],
            &[
                "id",
                "total_members",
                "total_cycles",
                "total_modules",
                "is_member",
                "sort_order",
                "member_role",
                "is_deployed",
                "cover_image_url",
            ]
        );
        assert_eq!(obj["total_members"], serde_json::json!(7));
        assert_eq!(obj["is_member"], serde_json::Value::Bool(true));
        assert_eq!(obj["sort_order"], serde_json::json!(15000.0));
        assert_eq!(obj["member_role"], serde_json::json!(20));
        assert_eq!(obj["cover_image_url"], serde_json::Value::Null);
        assert_eq!(obj["network"], serde_json::json!(2));
        assert_eq!(
            obj["workspace"],
            serde_json::Value::String("22222222-2222-2222-2222-222222222222".to_owned())
        );

        // Detail combination (`get_project`): `sort_order` omitted, the
        // other 7 annotation keys kept.
        let text = render_project(
            &pool,
            &row,
            Some(&ann),
            false,
            &tz,
            None,
            None,
            &uuid::Uuid::nil(),
        )
        .await
        .expect("renders");
        let body: serde_json::Value = serde_json::from_str(&text).expect("json");
        let obj = body.as_object().expect("object");
        assert!(!obj.contains_key("sort_order"));
        assert_eq!(obj["total_members"], serde_json::json!(7));
    }
}

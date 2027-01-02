#![forbid(unsafe_code)]

//! State / estimate route handlers (D-19, stage 5, PIDASHCONV-372).
//!
//! Ports `apps/api/pi_dash/api/views/state.py` (all of it: `StateListCreateAPIEndpoint`
//! L39-159, `StateDetailAPIEndpoint` L162-300) and the URL table
//! `apps/api/pi_dash/api/urls/state.py` (2 entries) plus
//! `apps/api/pi_dash/api/urls/estimate.py` (3 entries, defined but never registered).
//! Fixture: `rust-api/fixtures/v1_projects/handlers/workflow.golden.json`
//! (FX-H-STATEEST; trace: `rust-api/fixtures/v1_projects/TRACE.md`).
//!
//! Owned paths (registered by [`routes`], cutover granularity — everything else,
//! including every estimate path, stays unmatched and proxies to Django):
//!
//! * `GET+POST /api/v1/workspaces/<slug>/projects/<project_id>/states/`
//!   (`StateListCreateAPIEndpoint`, `views/state.py:39-159`).
//! * `GET+PATCH+DELETE .../states/<uuid:state_id>/`
//!   (`StateDetailAPIEndpoint`, `views/state.py:162-300`).
//!
//! Non-owned methods on those paths proxy to Django through the edge fallback
//! (sibling actions and metadata live there); `HEAD`/`TRACE` are owned and
//! answer DRF's JSON 405 after auth (see [`routes`]); `OPTIONS` proxies so
//! DRF metadata (401 anon / 200 authed) is preserved. Same precedent as
//! `license::owned`.
//!
//! Layering: permission gates come from [`super::perms`] (PIDASHCONV-367, Done);
//! the read shapes and validators from `opendash_services::v1_projects::ser_workflow`
//! (PIDASHCONV-351, Done); the queryset SQL from
//! `opendash_db::v1_projects::queries_stateest` (PIDASHCONV-366, Done); the row types
//! from `opendash_db::v1_projects::models` (PIDASHCONV-352, Done); cursor math and the
//! 12-key envelope from [`crate::paginator`]; datetime rendering from
//! [`crate::serializer`]. This module owns the HTTP shell (routes, API-key auth,
//! the state gate, identifier routing), the write SQL, and the row fetching.
//!
//! Request edge order (mirrors `BaseAPIView.initial`, `views/base.py:107-111`,
//! plus `TimezoneMixin`): API-key authentication first (missing → 401, invalid →
//! 403; only the token row's `is_active` is checked, never the user's), then the
//! slug→UUID rewrite (anonymous callers skip it so slugs cannot be probed), then
//! `check_permissions` (the `ProjectStateEntityPermission` gate → 403), and only
//! then timezone activation for survivors (`TimezoneMixin.initial` runs after
//! `super().initial()`), then the handler body. An unknown stored zone 500s for
//! survivors only — never ahead of a denial.
//!
//! Ported bugs (translate, don't redesign; also listed in the PR):
//!
//! * BUG-EST-404 — the estimate URL patterns (`api/urls/estimate.py`, 3 entries) are
//!   never registered in `api/urls/__init__.py`, so every estimate route answers
//!   Django's default 404 for authenticated AND anonymous callers alike (URL
//!   resolution precedes auth, so no 401/403 oracle). Reproduced by NOT registering
//!   them: unmatched paths fall through to the edge proxy, which serves Django's own
//!   404 byte-for-byte until a follow-up registers the routes.
//! * State create answers 200, not 201 (`views/state.py:113-114`). Ported as-is.
//! * `StateSerializer.validate` runs the default-flip UPDATE before the triage
//!   rejection (`serializers/state.py:19-27`, BUG-4a): a rejected triage payload still
//!   clears its siblings' defaults — on POST only. PATCH builds the serializer
//!   with no context (`views/state.py:279`), so `filter(project_id=None)`
//!   matches zero rows and the flip is a no-op there; the triage rejection
//!   still applies. The flip runs via
//!   [`opendash_services::v1_projects::ser_workflow::state_validate`], which returns the
//!   flip flag alongside the error so callers execute it even on rejection — but only
//!   when field validation passed (DRF never calls `validate()` after field errors).
//! * A caller-supplied `sequence` is overwritten by `State.save()` with
//!   max(sibling sequence)+15000 whenever siblings exist (`db/models/state.py:131-139`,
//!   BUG-4b); the max runs over the triage-excluding default manager.
//! * PATCH external-id clash echoes `str(state.id)` of the TARGET row, not the
//!   conflicting row (`views/state.py:291-297`) — the conflicting id is available but
//!   the code echoes the target. Ported as-is.
//! * PATCH/DELETE direct gets (`views/state.py:231,278`) skip the archived-project
//!   guard (no `projects` join) while list/detail scopes hide archived projects' states.
//!   The DELETE get additionally filters `is_triage=False` (`state.py:231`); the
//!   PATCH get does not (`state.py:278`) — separate scopes, same missing guard.
//! * A name-clash 409 whose lookup misses the holder raises through the generic 500
//!   branch (Python `AttributeError` on `None.id`); a PATCH `save()` unique violation
//!   answers 400 `{"error": "The payload is not valid"}` (uncaught `IntegrityError` →
//!   `handle_exception` branch).
//! * `expand=<unmapped field>` overwrites that field with `null`
//!   (`getattr(instance, f"{expand}_id", None)`, `serializers/base.py`).
//!
//! Ported from `01a93e17216faea7bfc156b0f864cbbe420d1c52`.

use axum::body::Bytes;
use axum::extract::{Path, Query, State as AxumState};
use axum::http::{header, HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::Router;
use chrono_tz::Tz;
use serde_json::Value;
use uuid::Uuid;

use sea_orm::{ColumnTrait, EntityTrait, FromQueryResult, JoinType, QueryFilter, QuerySelect};

use opendash_auth::permissions::is_safe_method;
use opendash_auth::permissions::project as perm_project;
use opendash_auth::permissions::workspace as perm_workspace;
use opendash_auth::scope::TenantScope;
use opendash_auth::token as token_kernel;
use opendash_db::entity::{
    api_tokens, dev_machine, file_assets, issues, machine_token, project_members, projects, states,
    users, workspace_members, workspaces,
};
use opendash_db::v1_projects::models::state as state_model;
use opendash_db::v1_projects::queries_stateest as state_q;
use opendash_services::domain::projects as domain_projects;
use opendash_services::v1_projects::ser_workflow as ser;
use opendash_types::{ProjectId, WorkspaceId};

use super::perms::{decide, gate_for, V1ProjectsGate, V1Route, CLASS_DENIAL_BODY};
use crate::license::AssetUrl;
use crate::paginator::{self, Cursor, PageResponse};
use crate::state::AppState;
use crate::uuid_path::{classify_uuid_segment, UuidSegment};
use opendash_compat::db::is_unique_violation;
use opendash_compat::response::json_ok;
pub use opendash_compat::response::SERVER_ERROR_BODY;

/// The `api_tokens` columns the validator reads (liveness, expiry).
/// `token` is the presented value, not read back.
#[derive(Debug, FromQueryResult)]
struct ApiTokenLookup {
    is_active: bool,
    expired_at: Option<chrono::DateTime<chrono::Utc>>,
    user_id: Uuid,
}

/// One `machine_token` auth lookup row: user, workspace, dev-machine, revocation.
#[derive(Debug, FromQueryResult)]
struct MachineTokenLookup {
    user_id: Uuid,
    workspace_id: Uuid,
    dev_machine_id: Option<Uuid>,
    revoked_at: Option<chrono::DateTime<chrono::Utc>>,
    /// 60-day idle expiry (#2910); `None` never expires.
    expires_at: Option<chrono::DateTime<chrono::Utc>>,
}

/// One project lite row for `expand=project` (direct columns + cover asset FK).
#[derive(Debug, FromQueryResult)]
struct ProjectLiteLookup {
    id: Uuid,
    identifier: Option<String>,
    name: Option<String>,
    cover_image: Option<String>,
    icon_prop: Option<serde_json::Value>,
    emoji: Option<String>,
    description: Option<String>,
    is_default: bool,
    cover_image_asset_id: Option<Uuid>,
}

/// One user lite row for `expand=created_by/updated_by` (+ avatar asset FK).
#[derive(Debug, FromQueryResult)]
struct UserLiteLookup {
    id: Uuid,
    first_name: String,
    last_name: String,
    email: Option<String>,
    avatar: String,
    display_name: String,
    avatar_asset_id: Option<Uuid>,
}

/// One `file_assets` row for [`file_asset_url`]: `entity_type` is nullable
/// (`db/models/asset.py:54`), so a NULL row must decode — never 500.
#[derive(Debug, FromQueryResult)]
struct AssetLookup {
    entity_type: Option<String>,
    workspace_id: Option<Uuid>,
    project_id: Option<Uuid>,
    issue_id: Option<Uuid>,
}

/// One `workspaces` row for `expand=workspace` and the `file_asset_url`
/// workspace-slug lookup (direct columns only).
#[derive(Debug, FromQueryResult)]
struct WorkspaceLiteLookup {
    id: Uuid,
    name: String,
    slug: String,
}

/// One project-membership row joined to its project: the membership role
/// plus the project's `members_can_edit_states` flag (`can_mutate_states`).
#[derive(Debug, FromQueryResult)]
struct StateMutationLookup {
    role: i16,
    members_can_edit_states: bool,
}

/// SeaORM over the request pool (a wrapper, no I/O).
fn orm(pool: &sqlx::PgPool) -> sea_orm::DatabaseConnection {
    opendash_db::pool::sea_orm_connection(pool)
}

// ---------------------------------------------------------------------------
// Routes
// ---------------------------------------------------------------------------

/// Register the two owned state paths. Estimate paths are deliberately absent
/// (BUG-EST-404, see module docs): they proxy to Django, which 404s.
///
/// `HEAD` proxies (Django 405s it after auth; axum would auto-serve it
/// from `get`). `TRACE` is owned explicitly (not axum's empty-body 405):
/// DRF checks `http_method_names` only after `initial()`, so
/// auth/permission denials win and survivors answer the JSON 405.
/// `OPTIONS` proxies so DRF metadata (401 anon / 200 authed) is preserved.
pub fn routes() -> Router<AppState> {
    Router::new()
        .route(
            "/api/v1/workspaces/{slug}/projects/{project_id}/states/",
            axum::routing::get(list_states)
                .post(create_state)
                .put(crate::edge::proxy)
                .patch(crate::edge::proxy)
                .delete(crate::edge::proxy)
                .options(crate::edge::proxy)
                .head(crate::edge::proxy)
                .trace(trace_state_list),
        )
        .route(
            "/api/v1/workspaces/{slug}/projects/{project_id}/states/{state_id}/",
            axum::routing::get(retrieve_state)
                .patch(patch_state)
                .delete(delete_state)
                .post(crate::edge::proxy)
                .put(crate::edge::proxy)
                .options(crate::edge::proxy)
                .head(crate::edge::proxy)
                .trace(trace_state_detail),
        )
}

/// Owned-path unowned methods (`TRACE`; `HEAD` proxies): run the full
/// prelude (auth → rewrite → gate) and answer DRF's `MethodNotAllowed`
/// JSON only for survivors — denials keep their 401/403/404.
async fn method_not_allowed(
    state: &AppState,
    headers: &HeaderMap,
    slug: &str,
    project_raw: &str,
    route: V1Route,
    method: &str,
) -> Response {
    match authorize(state, headers, slug, project_raw, route, method).await {
        Ok(_) => Response::builder()
            .status(StatusCode::METHOD_NOT_ALLOWED)
            .header(header::CONTENT_TYPE, "application/json")
            .body(axum::body::Body::from(method_not_allowed_body(method)))
            .expect("405 response"),
        Err(error) => error.into_response(),
    }
}

/// DRF `MethodNotAllowed` detail (`APIView.http_method_not_allowed`):
/// `Method "<METHOD>" not allowed.`, compact-rendered.
fn method_not_allowed_body(method: &str) -> String {
    format!(
        "{{\"detail\":{}}}",
        json_string(&format!("Method \"{method}\" not allowed."))
    )
}

async fn trace_state_list(
    AxumState(state): AxumState<AppState>,
    Path((slug, project_raw)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    method_not_allowed(
        &state,
        &headers,
        &slug,
        &project_raw,
        V1Route::StateList,
        "TRACE",
    )
    .await
}

/// Detail-path unowned methods: same prelude as the owned handlers
/// (auth → id parse → 405), so an authed non-UUID `state_id` 404s exactly
/// like `GET`/`PATCH`/`DELETE` instead of 405ing.
async fn method_not_allowed_detail(
    state: &AppState,
    headers: &HeaderMap,
    slug: &str,
    project_raw: &str,
    state_id_raw: &str,
    method: &str,
) -> Response {
    match authorize(
        state,
        headers,
        slug,
        project_raw,
        V1Route::StateDetail,
        method,
    )
    .await
    {
        Ok(_) => match parse_state_id(state_id_raw) {
            Ok(_) => Response::builder()
                .status(StatusCode::METHOD_NOT_ALLOWED)
                .header(header::CONTENT_TYPE, "application/json")
                .body(axum::body::Body::from(method_not_allowed_body(method)))
                .expect("405 response"),
            Err(error) => error.into_response(),
        },
        Err(error) => error.into_response(),
    }
}

async fn trace_state_detail(
    AxumState(state): AxumState<AppState>,
    Path((slug, project_raw, state_id)): Path<(String, String, String)>,
    headers: HeaderMap,
) -> Response {
    method_not_allowed_detail(&state, &headers, &slug, &project_raw, &state_id, "TRACE").await
}

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

/// Exact wire bodies (DRF defaults + `views/base.py` handle-exception matrix +
/// the view-inline `{"error": ...}` bodies).
pub const UNAUTHENTICATED_BODY: &str =
    r#"{"detail":"Authentication credentials were not provided."}"#;
/// `AuthenticationFailed("Given API token is not valid")`
/// (`api/middleware/api_authentication.py`).
pub const INVALID_TOKEN_BODY: &str = r#"{"detail":"Given API token is not valid"}"#;
/// `handle_exception`'s `ObjectDoesNotExist` branch (`views/base.py:138-143`).
pub const NOT_FOUND_BODY: &str = r#"{"error":"The requested resource does not exist."}"#;
/// `handle_exception`'s `IntegrityError` branch (`views/base.py:134-137`).
pub const INVALID_PAYLOAD_BODY: &str = r#"{"error":"The payload is not valid"}"#;

/// Handler failure with its exact status + body, mirroring the `handle_exception`
/// matrix plus the DRF denials these views inherit.
#[derive(Debug)]
enum HandlerError {
    /// 401, DRF `NotAuthenticated` (no API key on a guarded route).
    Unauthorized,
    /// 403, invalid API/machine token (`AuthenticationFailed`).
    InvalidToken,
    /// 403, gate denial (`CLASS_DENIAL_BODY`, the DRF-default `PermissionDenied`).
    Forbidden,
    /// 404, `ObjectDoesNotExist` branch (detail `.get()` misses, direct gets).
    NotFound,
    /// 404, `Http404("Project not found")` (unresolvable project identifier —
    ///   DRF propagates the args: `NotFound("Project not found")`).
    ProjectNotFound,
    /// 400, `{"detail": ...}` (`ParseError`: bad per_page/cursor/JSON).
    BadDetail(String),
    /// 415, DRF `select_parser` (`{"detail": ...}`): the state writes read
    /// `request.data` (PIDASHCONV-1391).
    UnsupportedMediaType(String),
    /// 400, serializer `errors` dict (already rendered).
    FieldErrors(String),
    /// 400, view-inline `{"error": ...}` bodies.
    BadError(String),
    /// 409, view-inline conflict bodies (already rendered).
    Conflict(String),
    /// 400, `IntegrityError` branch (PATCH save collision).
    InvalidPayload,
    /// 500, generic branch.
    ServerError,
}

impl HandlerError {
    fn status_and_body(&self) -> (StatusCode, String) {
        match self {
            HandlerError::Unauthorized => {
                (StatusCode::UNAUTHORIZED, UNAUTHENTICATED_BODY.to_owned())
            }
            HandlerError::InvalidToken => (StatusCode::FORBIDDEN, INVALID_TOKEN_BODY.to_owned()),
            HandlerError::Forbidden => (StatusCode::FORBIDDEN, CLASS_DENIAL_BODY.to_owned()),
            HandlerError::NotFound => (StatusCode::NOT_FOUND, NOT_FOUND_BODY.to_owned()),
            HandlerError::ProjectNotFound => (
                StatusCode::NOT_FOUND,
                r#"{"detail":"Project not found"}"#.to_owned(),
            ),
            HandlerError::BadDetail(message) => (
                StatusCode::BAD_REQUEST,
                format!("{{\"detail\":{}}}", json_string(message)),
            ),
            HandlerError::UnsupportedMediaType(message) => (
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                format!("{{\"detail\":{}}}", json_string(message)),
            ),
            HandlerError::FieldErrors(body) | HandlerError::Conflict(body) => {
                let status = match self {
                    HandlerError::Conflict(_) => StatusCode::CONFLICT,
                    _ => StatusCode::BAD_REQUEST,
                };
                (status, body.clone())
            }
            HandlerError::BadError(message) => (
                StatusCode::BAD_REQUEST,
                format!("{{\"error\":{}}}", json_string(message)),
            ),
            HandlerError::InvalidPayload => {
                (StatusCode::BAD_REQUEST, INVALID_PAYLOAD_BODY.to_owned())
            }
            HandlerError::ServerError => (
                StatusCode::INTERNAL_SERVER_ERROR,
                SERVER_ERROR_BODY.to_owned(),
            ),
        }
    }
}

impl IntoResponse for HandlerError {
    fn into_response(self) -> Response {
        if matches!(self, HandlerError::ServerError) {
            tracing::warn!("v1 state handler: internal error");
        }
        let (status, body) = self.status_and_body();
        Response::builder()
            .status(status)
            .header(header::CONTENT_TYPE, "application/json")
            .body(axum::body::Body::from(body))
            .expect("handler error response")
    }
}

fn json_string(value: &str) -> String {
    serde_json::to_string(value).expect("json string")
}

// ---------------------------------------------------------------------------
// Authentication (`APIKeyAuthentication`, `api/middleware/api_authentication.py`)
// ---------------------------------------------------------------------------

/// The authenticated actor: user id plus rendering timezone
/// (`TimezoneMixin.initial`, `views/base.py:50-58`).
#[derive(Debug, Clone, Copy)]
struct Actor {
    id: Uuid,
    timezone: Tz,
}

fn pool_of(state: &AppState) -> Result<&sqlx::PgPool, HandlerError> {
    state
        .pools()
        .map(|pools| pools.primary())
        .ok_or(HandlerError::ServerError)
}

/// The validated token identity: the user id plus the raw stored timezone.
/// The timezone string is NOT parsed here — `TimezoneMixin.initial`
/// (`views/base.py:43-48`) calls `super().initial()` (auth+permissions)
/// first and only then activates the zone, so a denying gate answers 403
/// even when the stored zone is unknown (which 500s only for survivors).
#[derive(Debug, Clone)]
struct Identity {
    id: Uuid,
    timezone: Option<String>,
}

/// Authenticate `X-Api-Key` (`APIKeyAuthentication.authenticate`): missing/empty →
/// `None` (later 401s via the permission layer); `mt_`-prefixed → machine-token
/// path; otherwise the `api_tokens` path. Any validation failure raises
/// `AuthenticationFailed("Given API token is not valid")` → 403.
async fn authenticate(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<Option<Identity>, HandlerError> {
    let pool = pool_of(state)?;
    let raw = headers
        .get(token_kernel::API_KEY_HEADER)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    match token_kernel::classify_token(raw) {
        None => Ok(None),
        Some(token_kernel::TokenKind::Api) => authenticate_api_token(pool, raw).await.map(Some),
        Some(token_kernel::TokenKind::Machine) => {
            authenticate_machine_token(state, pool, raw).await.map(Some)
        }
    }
}

/// `validate_api_token`: exact token match, `is_active`, unexpired
/// (`expired_at__gt=now OR expired_at IS NULL`), and active owner
/// (`users.is_active`, OPENDASH-512); then stamps `last_used`.
async fn authenticate_api_token(pool: &sqlx::PgPool, raw: &str) -> Result<Identity, HandlerError> {
    // `deleted_at IS NULL` is the `SoftDeletionManager` scope
    // (`db/mixins.py:56-66`): `APIToken.objects` never sees soft-deleted
    // rows, so a soft-deleted token 403s instead of authenticating.
    let row = api_tokens::Entity::find()
        .select_only()
        .columns([
            api_tokens::Column::UserId,
            api_tokens::Column::IsActive,
            api_tokens::Column::ExpiredAt,
        ])
        .filter(api_tokens::Column::Token.eq(raw))
        .filter(api_tokens::Column::DeletedAt.is_null())
        .into_model::<ApiTokenLookup>()
        .one(&orm(pool))
        .await
        .map_err(|_| HandlerError::ServerError)?;
    let Some(ApiTokenLookup {
        user_id,
        is_active,
        expired_at,
    }) = row
    else {
        return Err(HandlerError::InvalidToken);
    };
    let now_unix = chrono::Utc::now().timestamp();
    let kernel_row = token_kernel::ApiTokenRow {
        token: raw.to_owned(),
        is_active,
        expired_at_unix: expired_at.map(|dt| dt.timestamp()),
    };
    // Same predicates as the kernel documents; every arm is the same 403.
    token_kernel::validate_api_token(Some(&kernel_row), raw, now_unix)
        .map_err(|_| HandlerError::InvalidToken)?;
    if !opendash_services::read::is_user_active(pool, user_id)
        .await
        .map_err(|_| HandlerError::ServerError)?
    {
        return Err(HandlerError::InvalidToken);
    }
    // `api_token.save(update_fields=["last_used"])`: operational failures 500
    // through the generic branch, like Python.
    opendash_services::domain::tokens::touch_api_token_last_used_by_token(
        &opendash_db::pool::sea_orm_connection(pool),
        raw,
    )
    .await
    .map_err(|_| HandlerError::ServerError)?;
    load_identity(pool, user_id).await
}

/// `validate_machine_token`: hash match, unrevoked token, unrevoked dev-machine,
/// workspace membership (revoke-then-deny otherwise); stamps `last_used_at`.
async fn authenticate_machine_token(
    state: &AppState,
    pool: &sqlx::PgPool,
    raw: &str,
) -> Result<Identity, HandlerError> {
    let secret = state.settings().secret_key.clone();
    let presented_hash = token_kernel::hash_token(raw, secret.as_bytes());
    let row = machine_token::Entity::find()
        .select_only()
        .columns([
            machine_token::Column::UserId,
            machine_token::Column::WorkspaceId,
            machine_token::Column::DevMachineId,
            machine_token::Column::RevokedAt,
            machine_token::Column::ExpiresAt,
        ])
        .filter(machine_token::Column::TokenHash.eq(presented_hash.clone()))
        .into_model::<MachineTokenLookup>()
        .one(&orm(pool))
        .await
        .map_err(|_| HandlerError::ServerError)?;
    let Some(MachineTokenLookup {
        user_id,
        workspace_id,
        dev_machine_id,
        revoked_at,
        expires_at,
    }) = row
    else {
        return Err(HandlerError::InvalidToken);
    };
    let dev_revoked = match dev_machine_id {
        None => false,
        Some(dm) => {
            let machine = dev_machine::Entity::find_by_id(dm)
                .one(&orm(pool))
                .await
                .map_err(|_| HandlerError::ServerError)?;
            machine.and_then(|m| m.revoked_at).is_some()
        }
    };
    let kernel_row = token_kernel::MachineTokenRow {
        token_hash: presented_hash.clone(),
        revoked_at_unix: revoked_at.map(|dt| dt.timestamp()),
        dev_machine_revoked: dev_revoked,
        expires_at_unix: expires_at.map(|dt| dt.timestamp()),
    };
    token_kernel::validate_machine_token_static(
        Some(&kernel_row),
        &presented_hash,
        chrono::Utc::now().timestamp(),
    )
    .map_err(|_| HandlerError::InvalidToken)?;
    if !opendash_services::read::is_user_active(pool, user_id)
        .await
        .map_err(|_| HandlerError::ServerError)?
    {
        return Err(HandlerError::InvalidToken);
    }
    // `is_workspace_member(user, workspace_id)`: any active membership row.
    // A non-member is revoked first, then denied (`core/permissions.py:28-36`).
    let member: Option<Uuid> = workspace_members::Entity::find()
        .select_only()
        .column(workspace_members::Column::Id)
        .filter(workspace_members::Column::WorkspaceId.eq(workspace_id))
        .filter(workspace_members::Column::MemberId.eq(user_id))
        .filter(workspace_members::Column::IsActive.eq(true))
        .filter(workspace_members::Column::DeletedAt.is_null())
        .limit(1)
        .into_tuple()
        .one(&orm(pool))
        .await
        .map_err(|_| HandlerError::ServerError)?;
    if member.is_none() {
        opendash_services::domain::tokens::revoke_machine_token_by_hash(
            &opendash_db::pool::sea_orm_connection(pool),
            &presented_hash,
        )
        .await
        .map_err(|_| HandlerError::ServerError)?;
        return Err(HandlerError::InvalidToken);
    }
    opendash_services::domain::tokens::touch_machine_token_last_used_by_hash(
        &opendash_db::pool::sea_orm_connection(pool),
        &presented_hash,
    )
    .await
    .map_err(|_| HandlerError::ServerError)?;
    load_identity(pool, user_id).await
}

/// Load the token owner's identity. An unknown user id 401s (unreachable in
/// practice — both token tables FK to users); an INACTIVE user authenticates
/// normally (see `authenticate_api_token`). The timezone string is returned
/// raw; parsing happens after the gate in [`authorize`].
async fn load_identity(pool: &sqlx::PgPool, user_id: Uuid) -> Result<Identity, HandlerError> {
    let row: Option<Option<String>> = users::Entity::find()
        .select_only()
        .column(users::Column::UserTimezone)
        .filter(users::Column::Id.eq(user_id))
        .into_tuple()
        .one(&orm(pool))
        .await
        .map_err(|_| HandlerError::ServerError)?;
    match row {
        Some(timezone) => {
            // The token loggers stamp this id on the `process_logs`
            // payload (Django reads `request.user` post-view;
            // PIDASHCONV-937).
            crate::middleware::publish_logger_user_id(&user_id.to_string());
            Ok(Identity {
                id: user_id,
                timezone,
            })
        }
        None => Err(HandlerError::Unauthorized),
    }
}

/// Activate the actor's rendering timezone (`TimezoneMixin.initial` runs
/// after `super().initial()`). A missing zone defaults to UTC; an unknown
/// zone name 400s: `zoneinfo.ZoneInfo` raises `ZoneInfoNotFoundError`,
/// which subclasses `KeyError`, so `handle_exception` answers the
/// `KeyError` branch (`api/views/base.py:160-164`). An EMPTY zone 500s:
/// `ZoneInfo('')` raises `ValueError` (not `KeyError`), which falls
/// through to the generic 500 (`api/views/base.py:166-171`).
fn activate_timezone(timezone: Option<&str>) -> Result<Tz, HandlerError> {
    match timezone {
        None => Ok(chrono_tz::UTC),
        Some("") => Err(HandlerError::ServerError),
        Some(zone) => zone
            .parse()
            .map_err(|_| HandlerError::BadError("The required key does not exist.".to_owned())),
    }
}

// ---------------------------------------------------------------------------
// Tenant + gate (`_rewrite_project_kwarg`, `ProjectStateEntityPermission`)
// ---------------------------------------------------------------------------

/// The authorized request context: who acts, in which project.
struct Gate {
    actor: Actor,
    project_id: Uuid,
}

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

/// Resolve the slug-or-UUID `project_id` kwarg (`_rewrite_project_kwarg`,
/// `views/base.py:52-104`, via `Project.resolve`, `db/models/project.py:191-224`):
/// UUIDs pass through unverified (the view body 404s/403s them as before);
/// other identifiers match `UPPER(identifier)` in the workspace; misses raise
/// `Http404("Project not found")`, which DRF renders as
/// `{"detail": "Project not found"}`. Anonymous callers skip the rewrite
/// (slug-existence oracle stays closed) and 401 below.
async fn resolve_project_id(
    pool: &sqlx::PgPool,
    slug: &str,
    raw: &str,
) -> Result<Uuid, HandlerError> {
    if let Ok(id) = raw.parse::<Uuid>() {
        return Ok(id);
    }
    let upper = normalize_resolve_identifier(raw);
    let row: Option<Uuid> = projects::Entity::find()
        .select_only()
        .column(projects::Column::Id)
        .join(
            JoinType::InnerJoin,
            projects::Entity::belongs_to(workspaces::Entity)
                .from(projects::Column::WorkspaceId)
                .to(workspaces::Column::Id)
                .into(),
        )
        .filter(workspaces::Column::Slug.eq(slug))
        .filter(projects::Column::Identifier.eq(upper))
        .filter(projects::Column::DeletedAt.is_null())
        .limit(1)
        .into_tuple()
        .one(&orm(pool))
        .await
        .map_err(|_| HandlerError::ServerError)?;
    row.ok_or(HandlerError::ProjectNotFound)
}

/// Fetch the `ProjectStateEntityPermission` facts and decide
/// (`app/permissions/project.py:146-206`): SAFE methods need any active project row
/// on `view.project_id`; writes go through `can_mutate_states` (project ADMIN, or
/// MEMBER on a `members_can_edit_states` project, or workspace ADMIN holding a
/// project row). Denials answer [`CLASS_DENIAL_BODY`].
async fn resolve_state_gate(
    pool: &sqlx::PgPool,
    slug: &str,
    project_id: Uuid,
    actor_id: Option<Uuid>,
    route: V1Route,
    method: &str,
) -> Result<Uuid, HandlerError> {
    let actor_id = actor_id.ok_or(HandlerError::Unauthorized)?;
    let scope = TenantScope::new(WorkspaceId::from(slug));
    // Active project membership on this project (soft-deleted rows excluded,
    // like every other `ProjectMember.objects` read). `role` is `smallint`.
    let membership: Option<i16> = project_members::Entity::find()
        .select_only()
        .column(project_members::Column::Role)
        .join(
            JoinType::InnerJoin,
            project_members::Entity::belongs_to(workspaces::Entity)
                .from(project_members::Column::WorkspaceId)
                .to(workspaces::Column::Id)
                .into(),
        )
        .filter(workspaces::Column::Slug.eq(slug))
        .filter(project_members::Column::ProjectId.eq(project_id))
        .filter(project_members::Column::MemberId.eq(actor_id))
        .filter(project_members::Column::IsActive.eq(true))
        .filter(project_members::Column::DeletedAt.is_null())
        .limit(1)
        .into_tuple()
        .one(&orm(pool))
        .await
        .map_err(|_| HandlerError::ServerError)?;
    let project_facts = perm_project::ProjectFacts {
        workspace: WorkspaceId::from(slug),
        project_id: ProjectId::from(project_id.to_string()),
        authenticated: true,
        is_workspace_member: false,
        has_workspace_admin_or_member: false,
        is_workspace_admin: false,
        is_project_member: membership.is_some(),
        is_project_admin: false,
        has_project_admin_or_member: false,
        has_identifier_membership: false,
        has_project_identifier: false,
    };
    // `can_mutate_states`: one membership row (role + the project's flag) plus
    // one workspace-admin check; a missing row denies before the admin override.
    let mutation = if is_safe_method(method) {
        perm_project::StateMutationFacts {
            authenticated: true,
            project_role: None,
            members_can_edit_states: false,
            is_workspace_admin: false,
        }
    } else {
        let row = project_members::Entity::find()
            .select_only()
            .column(project_members::Column::Role)
            .column_as(
                projects::Column::MembersCanEditStates,
                "members_can_edit_states",
            )
            .join(
                JoinType::InnerJoin,
                project_members::Entity::belongs_to(workspaces::Entity)
                    .from(project_members::Column::WorkspaceId)
                    .to(workspaces::Column::Id)
                    .into(),
            )
            .join(
                JoinType::InnerJoin,
                project_members::Entity::belongs_to(projects::Entity)
                    .from(project_members::Column::ProjectId)
                    .to(projects::Column::Id)
                    .into(),
            )
            .filter(workspaces::Column::Slug.eq(slug))
            .filter(project_members::Column::ProjectId.eq(project_id))
            .filter(project_members::Column::MemberId.eq(actor_id))
            .filter(project_members::Column::IsActive.eq(true))
            .filter(project_members::Column::DeletedAt.is_null())
            .limit(1)
            .into_model::<StateMutationLookup>()
            .one(&orm(pool))
            .await
            .map_err(|_| HandlerError::ServerError)?;
        let (role, flag) = match row {
            Some(StateMutationLookup {
                role,
                members_can_edit_states: flag,
            }) => (Some(i32::from(role)), flag),
            None => (None, false),
        };
        let ws_admin: Option<Uuid> = workspace_members::Entity::find()
            .select_only()
            .column(workspace_members::Column::Id)
            .join(
                JoinType::InnerJoin,
                workspace_members::Entity::belongs_to(workspaces::Entity)
                    .from(workspace_members::Column::WorkspaceId)
                    .to(workspaces::Column::Id)
                    .into(),
            )
            .filter(workspaces::Column::Slug.eq(slug))
            .filter(workspace_members::Column::MemberId.eq(actor_id))
            .filter(workspace_members::Column::Role.eq(20_i16))
            .filter(workspace_members::Column::IsActive.eq(true))
            .filter(workspace_members::Column::DeletedAt.is_null())
            .limit(1)
            .into_tuple()
            .one(&orm(pool))
            .await
            .map_err(|_| HandlerError::ServerError)?;
        perm_project::StateMutationFacts {
            authenticated: true,
            project_role: role,
            members_can_edit_states: flag,
            is_workspace_admin: ws_admin.is_some(),
        }
    };
    let gate = gate_for(route, method);
    debug_assert!(
        gate == V1ProjectsGate::ProjectStateEntity,
        "state routes carry ProjectStateEntityPermission"
    );
    let workspace_facts = perm_workspace::WorkspaceFacts {
        workspace: WorkspaceId::from(slug),
        authenticated: true,
        has_admin_or_member_role: false,
        has_admin_role: false,
        is_member: false,
        is_admin_unfiltered: false,
    };
    if decide(
        gate,
        method,
        &scope,
        &project_facts,
        &workspace_facts,
        &mutation,
    ) {
        Ok(actor_id)
    } else {
        Err(HandlerError::Forbidden)
    }
}

// ---------------------------------------------------------------------------
// Query params, `fields` / `expand`, rendering
// ---------------------------------------------------------------------------

use opendash_compat::http::{query_last, QueryMap};

/// `BaseAPIView.fields` / `.expand` (`views/base.py:203-211`): comma-split,
/// empties dropped, `None` when empty.
fn csv_param(raw: Option<String>) -> Option<Vec<String>> {
    let items: Vec<String> = raw
        .unwrap_or_default()
        .split(',')
        .filter(|part| !part.is_empty())
        .map(str::to_owned)
        .collect();
    if items.is_empty() {
        None
    } else {
        Some(items)
    }
}

/// Expansion map applicable to states (`serializers/base.py:53-94`):
/// `project` → `ProjectLiteSerializer`, `workspace` → `WorkspaceLiteSerializer`,
/// `created_by` / `updated_by` → `UserLiteSerializer`.
fn expand_lite_kind(name: &str) -> Option<&'static str> {
    match name {
        "project" => Some("project"),
        "workspace" => Some("workspace"),
        "created_by" | "updated_by" => Some("user"),
        _ => None,
    }
}

/// Render one state row (`StateSerializer.to_representation`, `state.py:11-41`):
/// datetimes in the actor's zone, UUIDs/FKs as strings, then `fields` filtering
/// (`serializers/base.py:27-61` — unknown names ignored) and `expand`
/// (`base.py:62-94` — mapped names nest lite shapes, unmapped names present in
/// the fields overwrite with `null`).
#[allow(clippy::too_many_arguments)]
async fn render_state(
    pool: &sqlx::PgPool,
    row: &state_model::State,
    tz: &Tz,
    fields: Option<&[String]>,
    expand: Option<&[String]>,
) -> Result<Value, HandlerError> {
    let created_at = crate::serializer::render_datetime_in(&row.created_at, tz);
    let updated_at = crate::serializer::render_datetime_in(&row.updated_at, tz);
    let deleted_at = row
        .deleted_at
        .as_ref()
        .map(|dt| crate::serializer::render_datetime_in(dt, tz));
    let mut map = ser::state_base_map(
        &row.id.to_string(),
        &created_at,
        &updated_at,
        row.created_by_id.map(|id| id.to_string()),
        row.updated_by_id.map(|id| id.to_string()),
        deleted_at,
        &row.project_id.to_string(),
        &row.workspace_id.to_string(),
        &row.name,
        &row.description,
        &row.color,
        &row.slug,
        row.sequence,
        &row.group,
        row.is_triage,
        row.is_hidden,
        row.default,
        row.external_source.as_deref(),
        row.external_id.as_deref(),
    );
    if let Some(wanted) = fields {
        let allowed: std::collections::HashSet<&str> = wanted.iter().map(String::as_str).collect();
        map.retain(|key, _| allowed.contains(key.as_str()));
    }
    if let Some(expands) = expand {
        for name in expands {
            if !map.contains_key(name) {
                continue;
            }
            match expand_lite_kind(name) {
                Some("project") => {
                    map.insert(name.clone(), expand_project(pool, &row.project_id).await?);
                }
                Some("workspace") => {
                    map.insert(
                        name.clone(),
                        expand_workspace(pool, &row.workspace_id).await?,
                    );
                }
                Some("user") => {
                    let user_id = if name == "created_by" {
                        row.created_by_id
                    } else {
                        row.updated_by_id
                    };
                    let nested = match user_id {
                        Some(id) => expand_user(pool, &id).await?,
                        // `expansion[expand](None).data` renders `{}` for a
                        // null FK (`serializers/base.py:108-113`, probed:
                        // `UserLiteSerializer(None).data == {}`).
                        None => Value::Object(serde_json::Map::new()),
                    };
                    map.insert(name.clone(), nested);
                }
                _ => {
                    // Unmapped expand present in the fields: `getattr(instance,
                    // f"{expand}_id", None)` — every state field misses, so null.
                    map.insert(name.clone(), Value::Null);
                }
            }
        }
    }
    Ok(Value::Object(map))
}

/// `ProjectLiteSerializer` (`serializers/project.py:354-377`): wire order is the
/// `Meta.fields` list order (probed: `id, identifier, name, cover_image, icon_prop,
/// emoji, description, is_default, cover_image_url`).
async fn expand_project(pool: &sqlx::PgPool, project_id: &Uuid) -> Result<Value, HandlerError> {
    let row = projects::Entity::find()
        .select_only()
        .columns([
            projects::Column::Id,
            projects::Column::Identifier,
            projects::Column::Name,
            projects::Column::CoverImage,
            projects::Column::IconProp,
            projects::Column::Emoji,
            projects::Column::Description,
            projects::Column::IsDefault,
            projects::Column::CoverImageAssetId,
        ])
        .filter(projects::Column::Id.eq(*project_id))
        .into_model::<ProjectLiteLookup>()
        .one(&orm(pool))
        .await
        .map_err(|_| HandlerError::ServerError)?;
    let Some(ProjectLiteLookup {
        id,
        identifier,
        name,
        cover_image,
        icon_prop,
        emoji,
        description,
        is_default,
        cover_image_asset_id: cover_asset,
    }) = row
    else {
        return Ok(Value::Null);
    };
    // `cover_image_url` (`db/models/project.py:176-185`): the asset URL when a
    // cover asset exists — used verbatim, so an unmapped entity type renders
    // null and a NULL-workspace attachment/description omits the key — else
    // the raw value when truthy; else null.
    let cover_url = match cover_asset {
        Some(aid) => file_asset_url(pool, &aid).await?,
        None => AssetUrl::Present(cover_image.clone().filter(|raw| !raw.is_empty())),
    };
    let mut map = serde_json::Map::with_capacity(9);
    map.insert("id".to_owned(), Value::String(id.to_string()));
    map.insert(
        "identifier".to_owned(),
        identifier.map(Value::String).unwrap_or(Value::Null),
    );
    map.insert(
        "name".to_owned(),
        name.map(Value::String).unwrap_or(Value::Null),
    );
    map.insert(
        "cover_image".to_owned(),
        cover_image.map(Value::String).unwrap_or(Value::Null),
    );
    map.insert("icon_prop".to_owned(), icon_prop.unwrap_or(Value::Null));
    map.insert(
        "emoji".to_owned(),
        emoji.map(Value::String).unwrap_or(Value::Null),
    );
    map.insert(
        "description".to_owned(),
        description.map(Value::String).unwrap_or(Value::Null),
    );
    map.insert("is_default".to_owned(), Value::Bool(is_default));
    // DRF `SkipField`: a read-only field whose source raises a plain
    // `AttributeError` leaves its key out of the response entirely.
    if let AssetUrl::Present(url) = cover_url {
        map.insert(
            "cover_image_url".to_owned(),
            url.map(Value::String).unwrap_or(Value::Null),
        );
    }
    Ok(Value::Object(map))
}

/// `WorkspaceLiteSerializer` (`serializers/workspace.py:10-21`): wire order is the
/// `Meta.fields` list order (probed: `name, slug, id`).
async fn expand_workspace(pool: &sqlx::PgPool, workspace_id: &Uuid) -> Result<Value, HandlerError> {
    let row = workspaces::Entity::find()
        .select_only()
        .columns([
            workspaces::Column::Id,
            workspaces::Column::Name,
            workspaces::Column::Slug,
        ])
        .filter(workspaces::Column::Id.eq(*workspace_id))
        .into_model::<WorkspaceLiteLookup>()
        .one(&orm(pool))
        .await
        .map_err(|_| HandlerError::ServerError)?;
    match row {
        Some(WorkspaceLiteLookup { id, name, slug }) => {
            let mut map = serde_json::Map::with_capacity(3);
            map.insert("name".to_owned(), Value::String(name));
            map.insert("slug".to_owned(), Value::String(slug));
            map.insert("id".to_owned(), Value::String(id.to_string()));
            Ok(Value::Object(map))
        }
        None => Ok(Value::Null),
    }
}

/// `UserLiteSerializer` (`serializers/user.py:13-38`): declared `id` first, then
/// the model fields in `Meta.fields` order (`first_name`, `last_name`, `email`,
/// `avatar`, `avatar_url`, `display_name` — the duplicated `email` collapses).
async fn expand_user(pool: &sqlx::PgPool, user_id: &Uuid) -> Result<Value, HandlerError> {
    let row = users::Entity::find()
        .select_only()
        .columns([
            users::Column::Id,
            users::Column::FirstName,
            users::Column::LastName,
            users::Column::Email,
            users::Column::Avatar,
            users::Column::DisplayName,
            users::Column::AvatarAssetId,
        ])
        .filter(users::Column::Id.eq(*user_id))
        .into_model::<UserLiteLookup>()
        .one(&orm(pool))
        .await
        .map_err(|_| HandlerError::ServerError)?;
    let Some(UserLiteLookup {
        id,
        first_name: first,
        last_name: last,
        email,
        avatar,
        display_name: display,
        avatar_asset_id: avatar_asset,
    }) = row
    else {
        return Ok(Value::Null);
    };
    // `avatar_url` (`db/models/user.py:142-151`): the asset URL when an avatar
    // asset exists — used verbatim, so an unmapped entity type renders null
    // and a NULL-workspace attachment/description omits the key — else the
    // raw value when truthy; else null.
    let avatar_url = match avatar_asset {
        Some(aid) => file_asset_url(pool, &aid).await?,
        None if !avatar.is_empty() => AssetUrl::Present(Some(avatar.clone())),
        None => AssetUrl::Present(None),
    };
    let mut map = serde_json::Map::with_capacity(7);
    map.insert("id".to_owned(), Value::String(id.to_string()));
    map.insert("first_name".to_owned(), Value::String(first));
    map.insert("last_name".to_owned(), Value::String(last));
    map.insert(
        "email".to_owned(),
        email.map(Value::String).unwrap_or(Value::Null),
    );
    map.insert("avatar".to_owned(), Value::String(avatar));
    // DRF `SkipField`: a read-only field whose source raises a plain
    // `AttributeError` leaves its key out of the response entirely.
    if let AssetUrl::Present(url) = avatar_url {
        map.insert(
            "avatar_url".to_owned(),
            url.map(Value::String).unwrap_or(Value::Null),
        );
    }
    map.insert("display_name".to_owned(), Value::String(display));
    Ok(Value::Object(map))
}

/// `FileAsset.asset_url` for one asset row, resolved unscoped (the forward-FK
/// descriptor reads through `_base_manager`). The entity-type map lives once,
/// in [`crate::license::file_asset_url`]: `Present(Some(url))` renders the
/// URL, `Present(None)` renders JSON null (a NULL/unmapped `entity_type`, or
/// a dangling asset FK — the descriptor's `RelatedObjectDoesNotExist` is
/// caught as `ObjectDoesNotExist` by DRF's module-level `get_attribute` and
/// reads as null), and `Skip` drops the key — the plain `AttributeError`
/// from `None.slug` on an attachment/description asset with a NULL
/// workspace, which DRF's `Field.get_attribute` (`fields.py:445-451`) turns
/// into `SkipField` for a read-only field.
async fn file_asset_url(pool: &sqlx::PgPool, asset_id: &Uuid) -> Result<AssetUrl, HandlerError> {
    let row = file_assets::Entity::find()
        .select_only()
        .columns([
            file_assets::Column::EntityType,
            file_assets::Column::WorkspaceId,
            file_assets::Column::ProjectId,
            file_assets::Column::IssueId,
        ])
        .filter(file_assets::Column::Id.eq(*asset_id))
        .into_model::<AssetLookup>()
        .one(&orm(pool))
        .await
        .map_err(|_| HandlerError::ServerError)?;
    let Some(AssetLookup {
        entity_type,
        workspace_id,
        project_id,
        issue_id,
    }) = row
    else {
        return Ok(AssetUrl::Present(None));
    };
    let workspace_slug: Option<String> = match workspace_id {
        Some(ws) => workspaces::Entity::find()
            .select_only()
            .column(workspaces::Column::Slug)
            .filter(workspaces::Column::Id.eq(ws))
            .into_tuple()
            .one(&orm(pool))
            .await
            .map_err(|_| HandlerError::ServerError)?,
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

// ---------------------------------------------------------------------------
// Request bodies + field validation (`StateSerializer`, `state.py:11-41`)
// ---------------------------------------------------------------------------

/// DRF type names for the non-object body error (`serializers/base.py` via
/// `ValidationError("Invalid data. Expected a dictionary, but got ...")`).
fn drf_type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(n) => {
            if n.is_i64() || n.is_u64() {
                "int"
            } else {
                "float"
            }
        }
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

/// State write-path body spec: no list fields; blank `sequence`/`group`/
/// `is_triage`/`default` form values behave as absent (all verified live).
/// `description`/`external_*` keep `''` (`allow_blank`, stored verbatim).
const STATE_BODY_SPEC: crate::v1_cycles_modules::body::BodySpec =
    crate::v1_cycles_modules::body::BodySpec {
        list_fields: &[],
        skip_blank_fields: &["sequence", "group", "is_triage", "default"],
    };

/// Content-negotiated state write body (PIDASHCONV-1391): empty bodies are
/// `{}`, form/multipart arrives as the HTML-input map (last value wins,
/// blank optionals skipped per [`STATE_BODY_SPEC`]), JSON keeps the existing
/// serde + `JSON parse error` mapping over the decoded text, and a media type
/// no DRF parser accepts (or a missing `Content-Type` with a body) is the 415.
///
/// Multipart *file* parts are dropped: no state field is a file field, so a
/// text-only multipart request is the whole named surface (same convention as
/// PIDASHCONV-1149).
fn parse_write_body(
    headers: &HeaderMap,
    body: &[u8],
) -> Result<serde_json::Map<String, Value>, HandlerError> {
    use crate::v1_cycles_modules::body::{negotiate_body, BodyError, NegotiatedBody};
    match negotiate_body(headers, body, &STATE_BODY_SPEC) {
        Err(BodyError::UnsupportedMediaType(detail)) => {
            Err(HandlerError::UnsupportedMediaType(detail))
        }
        Err(BodyError::ParseDetail(detail)) => Err(HandlerError::BadDetail(detail)),
        Err(BodyError::ServerError) => Err(HandlerError::ServerError),
        Ok(NegotiatedBody::Empty) => Ok(serde_json::Map::new()),
        Ok(NegotiatedBody::JsonText { text, .. }) => read_json_object(text.as_bytes()),
        Ok(NegotiatedBody::Form { map, .. }) => Ok(map),
    }
}

/// Parse decoded JSON source text the way DRF's parsers do for these views:
/// malformed → 400 `{"detail": ...}`; a non-object JSON value answers 400
/// `non_field_errors`.
fn read_json_object(body: &[u8]) -> Result<serde_json::Map<String, Value>, HandlerError> {
    let value: Value = serde_json::from_slice(body)
        .map_err(|e| HandlerError::BadDetail(format!("JSON parse error - {e}")))?;
    match value {
        Value::Object(map) => Ok(map),
        other => Err(HandlerError::FieldErrors(
            serde_json::to_string(&ser::non_field_errors(&format!(
                "Invalid data. Expected a dictionary, but got {}.",
                drf_type_name(&other)
            )))
            .expect("error body serializes"),
        )),
    }
}

/// Python `str()` over a raw JSON scalar: the ORM filters receive the raw
/// request value, and psycopg3 adapts numbers so Postgres infers `varchar`
/// and casts implicitly — the filter behaves exactly as if the value were
/// stringified (probed: numeric re-post 409s with the holder id, numeric
/// external values filter as their string form, never a 500). Null is safe
/// (`IS NULL`); arrays/objects never reach the filters (field validation
/// 400s first); bools are rejected by the `CharField` shape like DRF.
fn py_str_of(value: &Value) -> Option<String> {
    match value {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(true) => Some("True".to_owned()),
        Value::Bool(false) => Some("False".to_owned()),
        Value::Null => Some("None".to_owned()),
        _ => None,
    }
}

/// Python truthiness of a raw input value (`request.data.get(...)` guards).
fn py_truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => {
            if let Some(i) = n.as_i64() {
                i != 0
            } else if let Some(u) = n.as_u64() {
                u != 0
            } else {
                n.as_f64().is_some_and(|f| f != 0.0)
            }
        }
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
    }
}

/// Validated state write fields (every `StateSerializer` writable field).
#[derive(Debug, Default, Clone)]
struct StateInput {
    name: Option<String>,
    description: Option<String>,
    color: Option<String>,
    sequence: Option<f64>,
    group: Option<String>,
    is_triage: Option<bool>,
    is_hidden: Option<bool>,
    default: Option<bool>,
    external_source: Option<Option<String>>,
    external_id: Option<Option<String>>,
}

/// One field error, in field order at render time.
type FieldErrorList = Vec<(String, Vec<String>)>;

/// DRF `CharField` (no `allow_blank`, no `allow_null`): required-ness and
/// blank/null/length checks (`serializers/state.py` name/color). `required` is
/// false for partial (PATCH) updates, where absent fields are untouched.
fn check_required_str(
    errors: &mut FieldErrorList,
    field: &str,
    required: bool,
    value: Option<&Value>,
    max_length: usize,
) -> Option<String> {
    let Some(value) = value else {
        if required {
            errors.push((field.to_owned(), vec!["This field is required.".to_owned()]));
        }
        return None;
    };
    match value {
        Value::Null => {
            errors.push((
                field.to_owned(),
                vec!["This field may not be null.".to_owned()],
            ));
            None
        }
        // DRF `CharField` strips surrounding whitespace (`trim_whitespace`)
        // before the blank/length checks; the stored value is the stripped one
        // (probed: `"Padded X "` stores `"Padded X"`, `"   "` blanks).
        Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                errors.push((
                    field.to_owned(),
                    vec!["This field may not be blank.".to_owned()],
                ));
                return None;
            }
            if trimmed.chars().count() > max_length {
                errors.push((
                    field.to_owned(),
                    vec![format!(
                        "Ensure this field has no more than {max_length} characters."
                    )],
                ));
                return None;
            }
            Some(trimmed.to_owned())
        }
        Value::Number(n) => {
            let coerced = n.to_string();
            if coerced.chars().count() > max_length {
                errors.push((
                    field.to_owned(),
                    vec![format!(
                        "Ensure this field has no more than {max_length} characters."
                    )],
                ));
                return None;
            }
            Some(coerced)
        }
        _ => {
            errors.push((field.to_owned(), vec!["Not a valid string.".to_owned()]));
            None
        }
    }
}

/// DRF optional text (`blank=True`, no `null`): missing → `None` (the model
/// default `""` applies at save); blank allowed; null rejected.
fn check_optional_text(
    errors: &mut FieldErrorList,
    field: &str,
    value: Option<&Value>,
    max_length: Option<usize>,
) -> Option<Option<String>> {
    let value = value?;
    match value {
        Value::Null => {
            errors.push((
                field.to_owned(),
                vec!["This field may not be null.".to_owned()],
            ));
            None
        }
        // Stripped like every `CharField` (probed: `"  hi  "` stores `"hi"`).
        Value::String(s) => {
            let trimmed = s.trim();
            if let Some(max) = max_length {
                if trimmed.chars().count() > max {
                    errors.push((
                        field.to_owned(),
                        vec![format!(
                            "Ensure this field has no more than {max} characters."
                        )],
                    ));
                    return None;
                }
            }
            Some(Some(trimmed.to_owned()))
        }
        Value::Number(n) => Some(Some(n.to_string())),
        _ => {
            errors.push((field.to_owned(), vec!["Not a valid string.".to_owned()]));
            None
        }
    }
}

/// DRF optional text with `null=True, blank=True` (`external_*`): missing →
/// `None` (stays null); explicit null → `None`; blank allowed; stored stripped
/// (probed: `"  E9  "` stores `"E9"`).
fn check_nullable_text(
    errors: &mut FieldErrorList,
    field: &str,
    value: Option<&Value>,
) -> Option<Option<String>> {
    let value = value?;
    match value {
        Value::Null => Some(None),
        Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.chars().count() > 255 {
                errors.push((
                    field.to_owned(),
                    vec!["Ensure this field has no more than 255 characters.".to_owned()],
                ));
                return None;
            }
            Some(Some(trimmed.to_owned()))
        }
        Value::Number(n) => Some(Some(n.to_string())),
        _ => {
            errors.push((field.to_owned(), vec!["Not a valid string.".to_owned()]));
            None
        }
    }
}

/// DRF `FloatField` (`sequence`, `rest_framework/fields.py`): missing → `None`
/// (the `65535` default applies at save); overlong strings fail
/// `max_string_length` (`"String value too large."`); anything else unparseable
/// fails `"A valid number is required."`. Non-finite values (`inf`/`nan`/`1e999`)
/// are ACCEPTED — probed live against the repo's DRF 3.15.2, whose
/// `to_internal_value` is just `float(data)` with no `isfinite` gate — so no
/// finiteness check is mirrored here.
fn check_optional_float(
    errors: &mut FieldErrorList,
    field: &str,
    value: Option<&Value>,
) -> Option<Option<f64>> {
    let value = value?;
    match value {
        Value::Null => {
            errors.push((
                field.to_owned(),
                vec!["This field may not be null.".to_owned()],
            ));
            None
        }
        Value::Number(n) => match n.as_f64() {
            Some(f) => Some(Some(f)),
            None => {
                errors.push((
                    field.to_owned(),
                    vec!["A valid number is required.".to_owned()],
                ));
                None
            }
        },
        Value::String(s) => {
            // `FloatField.MAX_STRING_LENGTH = 1000`: the length gate runs
            // before the float cast (`len(data)` counts chars, hence
            // `chars().count()` rather than byte `.len()`).
            if s.chars().count() > 1000 {
                errors.push((field.to_owned(), vec!["String value too large.".to_owned()]));
                return None;
            }
            match s.trim().parse::<f64>() {
                Ok(f) => Some(Some(f)),
                Err(_) => {
                    errors.push((
                        field.to_owned(),
                        vec!["A valid number is required.".to_owned()],
                    ));
                    None
                }
            }
        }
        Value::Bool(true) => Some(Some(1.0)),
        Value::Bool(false) => Some(Some(0.0)),
        _ => {
            errors.push((
                field.to_owned(),
                vec!["A valid number is required.".to_owned()],
            ));
            None
        }
    }
}

/// DRF `ChoiceField` (`group`, `serializers/state.py` over `StateGroup.choices`):
/// missing → `None` (the `backlog` default applies); anything outside the seven
/// values (plus triage, which passes here and is rejected by `validate()`) fails.
fn check_optional_group(
    errors: &mut FieldErrorList,
    field: &str,
    value: Option<&Value>,
) -> Option<Option<String>> {
    let value = value?;
    if matches!(value, Value::Null) {
        errors.push((
            field.to_owned(),
            vec!["This field may not be null.".to_owned()],
        ));
        return None;
    }
    let text = match value {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(true) => "True".to_owned(),
        Value::Bool(false) => "False".to_owned(),
        _ => {
            errors.push((
                field.to_owned(),
                vec![format!(
                    "\"{}\" is not a valid choice.",
                    drf_choice_input(value)
                )],
            ));
            return None;
        }
    };
    if state_model::StateGroup::ALL.contains(&text.as_str()) {
        Some(Some(text))
    } else {
        errors.push((
            field.to_owned(),
            vec![format!("\"{text}\" is not a valid choice.")],
        ));
        None
    }
}

/// Python `str()` of a list/dict input for the `ChoiceField`
/// `"..." is not a valid choice.` message (`ChoiceField.to_internal_value`
/// fails with `input=data`, formatted via `str()` — probed:
/// `"['backlog']' is not a valid choice."`). Only arrays/objects reach
/// here; every scalar is stringified before the choice check.
fn drf_choice_input(value: &Value) -> String {
    py_repr_of(value)
}

/// Python `repr()` over a JSON value (single-quoted strings, `True` /
/// `False` / `None`, `[...]` / `{...}` nesting), for error messages that
/// echo the raw input.
fn py_repr_of(value: &Value) -> String {
    match value {
        Value::Null => "None".to_owned(),
        Value::Bool(true) => "True".to_owned(),
        Value::Bool(false) => "False".to_owned(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => format!("'{}'", s.replace('\\', "\\\\").replace('\'', "\\'")),
        Value::Array(items) => {
            let inner = items.iter().map(py_repr_of).collect::<Vec<_>>().join(", ");
            format!("[{inner}]")
        }
        Value::Object(map) => {
            let inner = map
                .iter()
                .map(|(key, item)| {
                    format!(
                        "{}: {}",
                        py_repr_of(&Value::String(key.clone())),
                        py_repr_of(item)
                    )
                })
                .collect::<Vec<_>>()
                .join(", ");
            format!("{{{inner}}}")
        }
    }
}

/// DRF `BooleanField` (`is_triage`, `default`): missing → `None` (the `False`
/// default applies); the usual truthy/falsy spellings coerce.
fn check_optional_bool(
    errors: &mut FieldErrorList,
    field: &str,
    value: Option<&Value>,
) -> Option<Option<bool>> {
    const TRUTHY: &[&str] = &[
        "t", "T", "y", "Y", "yes", "Yes", "YES", "true", "True", "TRUE", "on", "On", "ON", "1",
    ];
    const FALSY: &[&str] = &[
        "f", "F", "n", "N", "no", "No", "NO", "false", "False", "FALSE", "off", "Off", "OFF", "0",
    ];
    let value = value?;
    match value {
        Value::Null => {
            errors.push((
                field.to_owned(),
                vec!["This field may not be null.".to_owned()],
            ));
            None
        }
        Value::Bool(b) => Some(Some(*b)),
        Value::Number(n) => {
            // DRF `BooleanField` tests membership with `in` (i.e. `==`), so
            // `1.0 == 1` and `0.0 == 0` coerce (probed: `{"default": 1.0}`
            // arms the flip in Python).
            match n.as_f64() {
                Some(1.0) => Some(Some(true)),
                Some(0.0) => Some(Some(false)),
                _ => {
                    errors.push((
                        field.to_owned(),
                        vec!["Must be a valid boolean.".to_owned()],
                    ));
                    None
                }
            }
        }
        Value::String(s) => {
            if TRUTHY.contains(&s.as_str()) {
                Some(Some(true))
            } else if FALSY.contains(&s.as_str()) {
                Some(Some(false))
            } else {
                errors.push((
                    field.to_owned(),
                    vec!["Must be a valid boolean.".to_owned()],
                ));
                None
            }
        }
        _ => {
            errors.push((
                field.to_owned(),
                vec!["Must be a valid boolean.".to_owned()],
            ));
            None
        }
    }
}

/// Validate one state write body. `partial` mirrors DRF partial updates (PATCH):
/// only supplied writable fields validate; required-ness is skipped. Unknown and
/// read-only keys are silently dropped, exactly like `ModelSerializer`.
fn validate_state_input(
    body: &serde_json::Map<String, Value>,
    partial: bool,
) -> Result<StateInput, FieldErrorList> {
    const READ_ONLY: &[&str] = &[
        "id",
        "created_by",
        "updated_by",
        "created_at",
        "updated_at",
        "workspace",
        "project",
        "deleted_at",
        "slug",
    ];
    let get = |field: &str| {
        let value = body.get(field).filter(|_| !READ_ONLY.contains(&field));
        (
            body.contains_key(field) && !READ_ONLY.contains(&field),
            value,
        )
    };
    let mut errors: FieldErrorList = Vec::new();
    let (_, name_raw) = get("name");
    let (_, color_raw) = get("color");
    let name = check_required_str(&mut errors, "name", !partial, name_raw, 255);
    let color = check_required_str(&mut errors, "color", !partial, color_raw, 255);
    let description =
        check_optional_text(&mut errors, "description", body.get("description"), None).flatten();
    let sequence = check_optional_float(&mut errors, "sequence", body.get("sequence")).flatten();
    let group = check_optional_group(&mut errors, "group", body.get("group")).flatten();
    let is_triage = check_optional_bool(&mut errors, "is_triage", body.get("is_triage")).flatten();
    let is_hidden = check_optional_bool(&mut errors, "is_hidden", body.get("is_hidden")).flatten();
    let default = check_optional_bool(&mut errors, "default", body.get("default")).flatten();
    let external_source =
        check_nullable_text(&mut errors, "external_source", body.get("external_source"));
    let external_id = check_nullable_text(&mut errors, "external_id", body.get("external_id"));
    if errors.is_empty() {
        Ok(StateInput {
            name,
            description,
            color,
            sequence,
            group,
            is_triage,
            is_hidden,
            default,
            external_source,
            external_id,
        })
    } else {
        // Error order is serializer field order (DRF `errors` dict).
        let order = |name: &str| {
            ser::STATE_FIELDS
                .iter()
                .position(|f| *f == name)
                .unwrap_or(99)
        };
        errors.sort_by_key(|(name, _)| order(name));
        Err(errors)
    }
}

/// Render a field-error list as the compact `{"field": ["msg"]}` body.
fn field_errors_body(errors: &FieldErrorList) -> String {
    let mut map = serde_json::Map::with_capacity(errors.len());
    for (field, messages) in errors {
        map.insert(
            field.clone(),
            Value::Array(messages.iter().map(|m| Value::String(m.clone())).collect()),
        );
    }
    serde_json::to_string(&Value::Object(map)).expect("error body serializes")
}

/// Map a paginator-kernel error to its HTTP fate (same split as the space
/// handlers' `page_denial`: 400-class variants are `ParseError` details, the
/// rest are uncaught-Python-exception 500s).
fn page_denial(error: paginator::PageError) -> HandlerError {
    use paginator::PageError as E;
    match error {
        E::InvalidCursor
        | E::InvalidPerPage
        | E::PerPageTooLarge(_)
        | E::OffsetTooLarge
        | E::NegativeOffset => HandlerError::BadDetail(error.detail()),
        E::NegativeSlice | E::ZeroLimit | E::NonFiniteCursor | E::MissingOrderKey => {
            HandlerError::ServerError
        }
    }
}

// ---------------------------------------------------------------------------
// Shared request prelude (auth → rewrite → gate)
// ---------------------------------------------------------------------------

/// Authenticate, rewrite the project kwarg (for authenticated callers only),
/// and enforce the state gate — in `BaseAPIView.initial` order — and only
/// then activate the rendering timezone (`TimezoneMixin.initial` runs after
/// `super().initial()`, so denials win over an unknown stored zone).
async fn authorize(
    state: &AppState,
    headers: &HeaderMap,
    slug: &str,
    project_raw: &str,
    route: V1Route,
    method: &str,
) -> Result<(sqlx::PgPool, Gate), HandlerError> {
    let pool = pool_of(state)?.clone();
    let identity = authenticate(state, headers).await?;
    let project_id = match &identity {
        Some(_) => resolve_project_id(&pool, slug, project_raw).await?,
        None => Uuid::nil(),
    };
    let actor_id = resolve_state_gate(
        &pool,
        slug,
        project_id,
        identity.as_ref().map(|identity| identity.id),
        route,
        method,
    )
    .await?;
    let timezone = activate_timezone(
        identity
            .as_ref()
            .and_then(|identity| identity.timezone.as_deref()),
    )?;
    let gate = Gate {
        actor: Actor {
            id: actor_id,
            timezone,
        },
        project_id,
    };
    Ok((pool, gate))
}

// ---------------------------------------------------------------------------
// GET states/ — `StateListCreateAPIEndpoint.get` (`views/state.py:149-159`)
// ---------------------------------------------------------------------------

/// List states: `paginate(queryset, on_results=StateSerializer(many, fields,
/// expand))`. Ordering is the model's `Meta.ordering` (`sequence`).
async fn list_states(
    AxumState(state): AxumState<AppState>,
    Path((slug, project_raw)): Path<(String, String)>,
    Query(query): Query<QueryMap>,
    headers: HeaderMap,
) -> Response {
    match list_states_inner(&state, &headers, &slug, &project_raw, &query).await {
        Ok(response) => response,
        Err(error) => error.into_response(),
    }
}

async fn list_states_inner(
    state: &AppState,
    headers: &HeaderMap,
    slug: &str,
    project_raw: &str,
    query: &QueryMap,
) -> Result<Response, HandlerError> {
    let (pool, gate) =
        authorize(state, headers, slug, project_raw, V1Route::StateList, "GET").await?;
    let fields = csv_param(query_last(query, "fields"));
    let expand = csv_param(query_last(query, "expand"));
    let per_page = paginator::parse_per_page(query_last(query, "per_page").as_deref(), 1000, 1000)
        .map_err(page_denial)?;
    let limit = paginator::clamp_limit(per_page, 1000);
    let cursor_raw = query_last(query, "cursor").unwrap_or_else(|| format!("{per_page}:0:0"));
    let cursor = Cursor::from_string(&cursor_raw).map_err(page_denial)?;

    let mut rows = state_q::fetch_state_list(&orm(&pool), slug, gate.project_id, gate.actor.id)
        .await
        .map_err(|_| HandlerError::ServerError)?;
    // `Meta.ordering = ("sequence",)`: ascending, nulls last (never null here).
    rows.sort_by(|a, b| {
        a.sequence
            .partial_cmp(&b.sequence)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let total = rows.len() as i64;
    let window = paginator::offset_window(limit, cursor.offset, cursor.value, cursor.is_prev, None)
        .map_err(page_denial)?;
    let start = (window.offset as usize).min(rows.len());
    let end = (window.stop as usize).min(rows.len());
    let has_more = (end.saturating_sub(start) as i64) > limit;
    let page_rows =
        paginator::apply_offset_window(&rows[start..end], limit).map_err(page_denial)?;
    let next = paginator::next_cursor(limit, window.page, has_more);
    let prev = paginator::prev_cursor(limit, window.page);
    let total_pages = paginator::max_hits(total, limit).map_err(page_denial)?;

    let mut rendered = Vec::with_capacity(page_rows.len());
    for row in &page_rows {
        rendered.push(
            render_state(
                &pool,
                row,
                &gate.actor.timezone,
                fields.as_deref(),
                expand.as_deref(),
            )
            .await?,
        );
    }
    let page = PageResponse {
        grouped_by: None,
        sub_grouped_by: None,
        total_count: total,
        next_cursor: next.to_string(),
        prev_cursor: prev.to_string(),
        next_page_results: next.has_results_or_false(),
        prev_page_results: prev.has_results_or_false(),
        count: rendered.len(),
        total_pages,
        total_results: total,
        extra_stats: None,
        results: Value::Array(rendered),
    };
    Ok(json_ok(
        serde_json::to_string(&page).expect("envelope serializes"),
    ))
}

// ---------------------------------------------------------------------------
// POST states/ — `StateListCreateAPIEndpoint.post` (`views/state.py:80-128`)
// ---------------------------------------------------------------------------

/// Create a state: field validation, then `StateSerializer.validate` (the
/// default-flip side effect runs before the triage rejection), then the
/// external-id 409 check, then `save(project_id=...)` — answering 200, not 201.
/// `IntegrityError` maps to the name-clash 409 (whose holder miss 500s).
async fn create_state(
    AxumState(state): AxumState<AppState>,
    Path((slug, project_raw)): Path<(String, String)>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    match create_state_inner(&state, &headers, &slug, &project_raw, body).await {
        Ok(response) => response,
        Err(error) => error.into_response(),
    }
}

async fn create_state_inner(
    state: &AppState,
    headers: &HeaderMap,
    slug: &str,
    project_raw: &str,
    body: Bytes,
) -> Result<Response, HandlerError> {
    let (pool, gate) = authorize(
        state,
        headers,
        slug,
        project_raw,
        V1Route::StateList,
        "POST",
    )
    .await?;
    let raw = parse_write_body(headers, &body)?;
    // Field validation first: DRF never calls `validate()` after field errors,
    // so the default-flip stays dormant on this path.
    let input = validate_state_input(&raw, false)
        .map_err(|errors| HandlerError::FieldErrors(field_errors_body(&errors)))?;
    // `StateSerializer.validate`: the flip flag is computed first because the
    // UPDATE runs before the triage check (BUG-4a).
    let group = input
        .group
        .clone()
        .unwrap_or_else(|| state_model::DEFAULT_GROUP.to_owned());
    let (flip_armed, validation_error) = ser::state_validate(input.default, Some(group.as_str()));
    if flip_armed {
        run_default_flip(&pool, gate.project_id).await?;
    }
    if let Some(error_body) = validation_error {
        return Err(HandlerError::FieldErrors(
            serde_json::to_string(&error_body).expect("error body serializes"),
        ));
    }
    // External-id pre-check (`views/state.py:89-111`).
    if py_truthy(raw.get("external_id")) && py_truthy(raw.get("external_source")) {
        let external_id = raw
            .get("external_id")
            .and_then(py_str_of)
            .unwrap_or_default();
        let external_source = raw
            .get("external_source")
            .and_then(py_str_of)
            .unwrap_or_default();
        if let Some(existing) =
            fetch_state_by_external(&pool, slug, gate.project_id, &external_source, &external_id)
                .await?
        {
            return Err(HandlerError::Conflict(state_conflict_body(
                "State with the same external id and external source already exists",
                &existing.id.to_string(),
            )));
        }
    }
    // `serializer.save(project_id=...)`: slugify, the add-time sequence rule,
    // workspace backfill from the project; `created_by` stamps the actor
    // (`BaseModel.save` via crum), `updated_by` stays null.
    let name = input.name.clone().expect("name validated");
    let color = input.color.clone().expect("color validated");
    let now = micros_now();
    let workspace_id = fetch_project_workspace(&pool, gate.project_id).await?;
    let sequence = match input.sequence {
        Some(caller) => match max_sibling_sequence(&pool, gate.project_id).await? {
            Some(max) => state_model::sequence_on_add(Some(max)).expect("max present"),
            None => caller,
        },
        None => match max_sibling_sequence(&pool, gate.project_id).await? {
            Some(max) => state_model::sequence_on_add(Some(max)).expect("max present"),
            None => state_model::DEFAULT_SEQUENCE,
        },
    };
    let slug_value = state_model::slugify_name(&name);
    let description = input.description.clone().unwrap_or_default();
    let is_triage = input.is_triage.unwrap_or(state_model::DEFAULT_IS_TRIAGE);
    let is_hidden = input.is_hidden.unwrap_or(state_model::DEFAULT_IS_HIDDEN);
    let default = input.default.unwrap_or(state_model::DEFAULT_IS_DEFAULT);
    // Each external field saves independently (missing or explicit null → null).
    let external_source = input.external_source.clone().flatten();
    let external_id = input.external_id.clone().flatten();
    let insert = opendash_services::domain::projects::states::create(
        &opendash_db::pool::sea_orm_connection(&pool),
        &opendash_services::domain::projects::states::NewState {
            project_id: gate.project_id,
            workspace_id,
            name: &name,
            description: &description,
            color: &color,
            slug: &slug_value,
            sequence,
            group: &group,
            is_triage,
            is_hidden,
            default,
            external_source: external_source.as_deref(),
            external_id: external_id.as_deref(),
            created_by: gate.actor.id,
            updated_by: None,
            now,
        },
    )
    .await;
    let id = match insert {
        Ok(id) => id,
        Err(e) if is_unique_violation(&e) => {
            // Name clash: echo the surviving row's id; a lookup miss 500s
            // (Python `AttributeError` on `None.id` → generic branch). The lookup
            // uses the RAW input (`request.data.get("name")`, unstripped): a padded
            // re-post collides at the DB but misses here → 500 (probed). A
            // numeric raw name filters as its string form (psycopg3
            // adaptation, probed: re-post 409s with the holder id).
            let raw_name = raw.get("name").and_then(py_str_of).unwrap_or_default();
            let holder = fetch_state_by_name(&pool, slug, gate.project_id, &raw_name).await?;
            let Some(holder) = holder else {
                return Err(HandlerError::ServerError);
            };
            return Err(HandlerError::Conflict(state_conflict_body(
                "State with the same name already exists in the project",
                &holder.id.to_string(),
            )));
        }
        Err(_) => return Err(HandlerError::ServerError),
    };
    let created = state_model::State {
        id,
        created_at: now,
        updated_at: now,
        created_by_id: Some(gate.actor.id),
        updated_by_id: None,
        deleted_at: None,
        project_id: gate.project_id,
        workspace_id,
        name,
        description,
        color,
        slug: slug_value,
        sequence,
        group,
        is_triage,
        is_hidden,
        default,
        external_source,
        external_id,
    };
    let rendered = render_state(&pool, &created, &gate.actor.timezone, None, None).await?;
    Ok(json_ok(
        serde_json::to_string(&rendered).expect("state serializes"),
    ))
}

/// `timezone.now()` at microsecond precision (Django datetimes carry micros;
/// Postgres `timestamptz` stores micros, so the rendered value must be the
/// stored value, not a nanosecond reading).
fn micros_now() -> chrono::DateTime<chrono::Utc> {
    let now = chrono::Utc::now();
    chrono::DateTime::from_timestamp_micros(now.timestamp_micros()).expect("valid micros")
}

/// The default-flip side effect (`serializers/state.py:21-22`): clear `default`
/// on every sibling in the project (soft-deleted and triage rows keep theirs,
/// via the default-manager scope in the domain twin).
async fn run_default_flip(pool: &sqlx::PgPool, project_id: Uuid) -> Result<(), HandlerError> {
    domain_projects::states::clear_project_defaults(
        &opendash_db::pool::sea_orm_connection(pool),
        project_id,
    )
    .await
    .map_err(|_| HandlerError::ServerError)?;
    Ok(())
}

/// Project workspace backfill (`ProjectBaseModel.save`, `db/models/project.py:309-311`).
/// A missing project row surfaces as a foreign-key failure at INSERT (→ 500 via
/// the 409-lookup miss), exactly like Python.
async fn fetch_project_workspace(
    pool: &sqlx::PgPool,
    project_id: Uuid,
) -> Result<Uuid, HandlerError> {
    let row: Option<Uuid> = projects::Entity::find()
        .select_only()
        .column(projects::Column::WorkspaceId)
        .filter(projects::Column::Id.eq(project_id))
        .into_tuple()
        .one(&orm(pool))
        .await
        .map_err(|_| HandlerError::ServerError)?;
    // `None` is preserved as a NULL workspace bind would violate NOT NULL; the
    // INSERT below fails the FK/requirement instead — but a UUID is required, so
    // carry a sentinel that fails the same way. In practice the FK fails first.
    row.ok_or(HandlerError::ServerError)
}

/// Max sibling sequence over the default-manager scope (soft-deleted,
/// triage and hidden rows excluded):
/// `State.objects.filter(project=...).aggregate(Max("sequence"))`
/// (`db/models/state.py:159-166`).
async fn max_sibling_sequence(
    pool: &sqlx::PgPool,
    project_id: Uuid,
) -> Result<Option<f64>, HandlerError> {
    let row: Option<Option<f64>> = states::Entity::find()
        .select_only()
        .column_as(states::Column::Sequence.max(), "max_sequence")
        .filter(states::Column::ProjectId.eq(project_id))
        .filter(states::Column::DeletedAt.is_null())
        .filter(states::Column::Group.ne(state_model::TRIAGE_GROUP))
        .filter(states::Column::IsHidden.eq(false))
        .into_tuple()
        .one(&orm(pool))
        .await
        .map_err(|_| HandlerError::ServerError)?;
    Ok(row.flatten())
}

/// Map one `states` entity row onto the D-19 model (name-based, UTC datetimes).
fn state_from_entity(row: states::Model) -> state_model::State {
    state_model::State {
        id: row.id,
        created_at: row.created_at.with_timezone(&chrono::Utc),
        updated_at: row.updated_at.with_timezone(&chrono::Utc),
        created_by_id: row.created_by_id,
        updated_by_id: row.updated_by_id,
        project_id: row.project_id,
        workspace_id: row.workspace_id,
        name: row.name,
        description: row.description,
        color: row.color,
        slug: row.slug,
        sequence: row.sequence,
        group: row.group,
        is_triage: row.is_triage,
        is_hidden: row.is_hidden,
        default: row.default,
        external_source: row.external_source,
        external_id: row.external_id,
        deleted_at: row.deleted_at.map(|d| d.with_timezone(&chrono::Utc)),
    }
}

/// The create-time external-id lookup (`views/state.py:92-104`): `State.objects`
/// scope (soft-deleted, triage and hidden rows excluded) with no scope on
/// the joined workspace, exactly like the Django filter.
async fn fetch_state_by_external(
    pool: &sqlx::PgPool,
    slug: &str,
    project_id: Uuid,
    external_source: &str,
    external_id: &str,
) -> Result<Option<state_model::State>, HandlerError> {
    let row = states::Entity::find()
        .join(
            JoinType::InnerJoin,
            states::Entity::belongs_to(workspaces::Entity)
                .from(states::Column::WorkspaceId)
                .to(workspaces::Column::Id)
                .into(),
        )
        .filter(states::Column::ProjectId.eq(project_id))
        .filter(workspaces::Column::Slug.eq(slug))
        .filter(states::Column::ExternalSource.eq(external_source))
        .filter(states::Column::ExternalId.eq(external_id))
        .filter(states::Column::DeletedAt.is_null())
        .filter(states::Column::Group.ne(state_model::TRIAGE_GROUP))
        .filter(states::Column::IsHidden.eq(false))
        .limit(1)
        .one(&orm(pool))
        .await
        .map_err(|_| HandlerError::ServerError)?;
    Ok(row.map(state_from_entity))
}

/// The 409 name-holder lookup (`views/state.py:117-121`): same `State.objects`
/// scope as above.
async fn fetch_state_by_name(
    pool: &sqlx::PgPool,
    slug: &str,
    project_id: Uuid,
    name: &str,
) -> Result<Option<state_model::State>, HandlerError> {
    let row = states::Entity::find()
        .join(
            JoinType::InnerJoin,
            states::Entity::belongs_to(workspaces::Entity)
                .from(states::Column::WorkspaceId)
                .to(workspaces::Column::Id)
                .into(),
        )
        .filter(workspaces::Column::Slug.eq(slug))
        .filter(states::Column::ProjectId.eq(project_id))
        .filter(states::Column::Name.eq(name))
        .filter(states::Column::DeletedAt.is_null())
        .filter(states::Column::Group.ne(state_model::TRIAGE_GROUP))
        .filter(states::Column::IsHidden.eq(false))
        .limit(1)
        .one(&orm(pool))
        .await
        .map_err(|_| HandlerError::ServerError)?;
    Ok(row.map(state_from_entity))
}

fn state_conflict_body(error: &str, id: &str) -> String {
    serde_json::to_string(&serde_json::json!({"error": error, "id": id}))
        .expect("conflict body serializes")
}

/// Rebuild a request from its parts and proxy it to Django (the resolver
/// 404 for a `state_id` spelling Django itself would never route to the
/// view).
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
    crate::edge::proxy(AxumState(state), req).await
}

// ---------------------------------------------------------------------------
// GET states/<state_id>/ — `StateDetailAPIEndpoint.get` (`views/state.py:200-211`)
// ---------------------------------------------------------------------------

/// Retrieve one state through the list scope (member visibility + archived
/// guard); a miss answers the `ObjectDoesNotExist` 404.
async fn retrieve_state(
    AxumState(state): AxumState<AppState>,
    Path((slug, project_raw, state_id)): Path<(String, String, String)>,
    Query(query): Query<QueryMap>,
    headers: HeaderMap,
    method: Method,
    uri: Uri,
    body: Bytes,
) -> Response {
    // Django routes this segment through the `<uuid:state_id>` converter
    // (`api/urls/state.py:19`), whose regex is lowercase-hyphenated
    // canonical form only, matched case-sensitively — every other spelling
    // resolver-404s before auth. `Uuid::parse_str` also accepts uppercase,
    // simple, braced and `urn:uuid:` spellings, so proxy the
    // parseable-but-non-canonical ones for Django's own resolver 404
    // before auth runs (PIDASHCONV-1095 / -1132 / -1162 / -1193 / -1205
    // precedent, PIDASHCONV-1393). Garbage keeps the existing auth-first
    // path (`parse_state_id`).
    if matches!(classify_uuid_segment(&state_id), UuidSegment::NonCanonical) {
        return proxy_through(state, method, uri, headers, body).await;
    }
    match retrieve_state_inner(&state, &headers, &slug, &project_raw, &state_id, &query).await {
        Ok(response) => response,
        Err(error) => error.into_response(),
    }
}

async fn retrieve_state_inner(
    state: &AppState,
    headers: &HeaderMap,
    slug: &str,
    project_raw: &str,
    state_id_raw: &str,
    query: &QueryMap,
) -> Result<Response, HandlerError> {
    let (pool, gate) = authorize(
        state,
        headers,
        slug,
        project_raw,
        V1Route::StateDetail,
        "GET",
    )
    .await?;
    let state_id = parse_state_id(state_id_raw)?;
    let fields = csv_param(query_last(query, "fields"));
    let expand = csv_param(query_last(query, "expand"));
    let row =
        state_q::fetch_state_detail(&orm(&pool), slug, gate.project_id, gate.actor.id, state_id)
            .await
            .map_err(|_| HandlerError::ServerError)?
            .ok_or(HandlerError::NotFound)?;
    let rendered = render_state(
        &pool,
        &row,
        &gate.actor.timezone,
        fields.as_deref(),
        expand.as_deref(),
    )
    .await?;
    Ok(json_ok(
        serde_json::to_string(&rendered).expect("state serializes"),
    ))
}

/// Parse the `<uuid:state_id>` converter value. Django answers a resolver 404
/// (HTML) for non-UUIDs *before* auth; here auth runs first (matching every
/// handler's `authorize`-then-parse order, including the HEAD/TRACE detail
/// handlers), so anonymous bad-id answers 401 and only survivors reach this
/// 404. The JSON (not HTML) shape is the documented assumption here.
fn parse_state_id(raw: &str) -> Result<Uuid, HandlerError> {
    raw.parse::<Uuid>().map_err(|_| HandlerError::NotFound)
}

// ---------------------------------------------------------------------------
// PATCH states/<state_id>/ — `StateDetailAPIEndpoint.patch` (`views/state.py:272-300`)
// ---------------------------------------------------------------------------

/// Partial update: partial field validation, then `validate()` (flip runs, triage
/// rejects), then the external-id clash check — which echoes the TARGET row's id
/// on conflict (ported bug) — then `save()`, whose unique violation answers 400
/// `{"error": "The payload is not valid"}`.
async fn patch_state(
    AxumState(state): AxumState<AppState>,
    Path((slug, project_raw, state_id)): Path<(String, String, String)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    // Same canonical-spelling gate as the GET handler: a
    // parseable-but-non-canonical segment proxies for Django's resolver
    // 404 before auth; garbage keeps the auth-first path (PIDASHCONV-1393).
    if matches!(classify_uuid_segment(&state_id), UuidSegment::NonCanonical) {
        return proxy_through(state, method, uri, headers, body).await;
    }
    match patch_state_inner(&state, &headers, &slug, &project_raw, &state_id, body).await {
        Ok(response) => response,
        Err(error) => error.into_response(),
    }
}

async fn patch_state_inner(
    state: &AppState,
    headers: &HeaderMap,
    slug: &str,
    project_raw: &str,
    state_id_raw: &str,
    body: Bytes,
) -> Result<Response, HandlerError> {
    let (pool, gate) = authorize(
        state,
        headers,
        slug,
        project_raw,
        V1Route::StateDetail,
        "PATCH",
    )
    .await?;
    let state_id = parse_state_id(state_id_raw)?;
    // Direct get (`views/state.py:278`): default-manager scope but NO
    // archived-project guard and NO `is_triage` filter (only DELETE has one) —
    // the PATCH-specific scope, not the shared direct scope.
    let mut row =
        state_q::fetch_state_direct_for_patch(&orm(&pool), slug, gate.project_id, state_id)
            .await
            .map_err(|_| HandlerError::ServerError)?
            .ok_or(HandlerError::NotFound)?;
    let raw = parse_write_body(headers, &body)?;
    let input = validate_state_input(&raw, true)
        .map_err(|errors| HandlerError::FieldErrors(field_errors_body(&errors)))?;
    // Partial `validate()`: the triage check sees the supplied group (or
    // nothing). The default-flip NEVER runs here: PATCH builds the serializer
    // with no context (`views/state.py:279`), so `filter(project_id=None)`
    // matches zero rows — a no-op in Python (`serializers/state.py:22`).
    let (_, validation_error) = ser::state_validate(input.default, input.group.as_deref());
    if let Some(error_body) = validation_error {
        return Err(HandlerError::FieldErrors(
            serde_json::to_string(&error_body).expect("error body serializes"),
        ));
    }
    // External-id clash (`views/state.py:281-297`): only when a new external_id
    // is supplied AND differs from the row's (`str()`-compared), AND a row with
    // the (possibly defaulted) source + id exists. The 409 echoes the TARGET id.
    if py_truthy(raw.get("external_id")) {
        let supplied_raw = raw.get("external_id").expect("truthy external_id");
        let current = row.external_id.clone().unwrap_or_else(|| "None".to_owned());
        let supplied = py_str_of(supplied_raw).unwrap_or_default();
        if current != supplied {
            // `request.data.get("external_source", state.external_source)`:
            // absent → the row's own (possibly NULL → `IS NULL`); explicit
            // null → NULL (`IS NULL`); the columns are nullable.
            let source: Option<String> = match raw.get("external_source") {
                None => row.external_source.clone(),
                Some(Value::Null) => None,
                Some(value) => py_str_of(value),
            };
            if state_external_exists(&pool, slug, gate.project_id, source.as_deref(), &supplied)
                .await?
            {
                return Err(HandlerError::Conflict(state_conflict_body(
                    "State with the same external id and external source already exists",
                    &row.id.to_string(),
                )));
            }
        }
    }
    // Apply the patch: supplied fields only; `save()` recomputes the slug
    // unconditionally (`db/models/state.py:132`) and stamps `updated_by`
    // (crum) + `updated_at` (auto_now).
    if let Some(name) = input.name {
        row.name = name;
    }
    if let Some(description) = input.description {
        row.description = description;
    }
    if let Some(color) = input.color {
        row.color = color;
    }
    if let Some(sequence) = input.sequence {
        row.sequence = sequence;
    }
    if let Some(group) = input.group {
        row.group = group;
    }
    if let Some(is_triage) = input.is_triage {
        row.is_triage = is_triage;
    }
    if let Some(is_hidden) = input.is_hidden {
        row.is_hidden = is_hidden;
    }
    if let Some(default) = input.default {
        row.default = default;
    }
    if let Some(external_source) = input.external_source {
        row.external_source = external_source;
    }
    if let Some(external_id) = input.external_id {
        row.external_id = external_id;
    }
    row.slug = state_model::slugify_name(&row.name);
    row.updated_at = micros_now();
    row.updated_by_id = Some(gate.actor.id);
    match opendash_services::domain::projects::states::save(
        &opendash_db::pool::sea_orm_connection(&pool),
        &opendash_services::domain::projects::states::SaveState {
            id: row.id,
            updated_at: row.updated_at,
            updated_by: row.updated_by_id,
            name: &row.name,
            description: &row.description,
            color: &row.color,
            slug: &row.slug,
            sequence: row.sequence,
            group: &row.group,
            is_triage: row.is_triage,
            is_hidden: row.is_hidden,
            default: row.default,
            external_source: row.external_source.as_deref(),
            external_id: row.external_id.as_deref(),
        },
    )
    .await
    {
        Ok(_) => {}
        // Uncaught `IntegrityError` → `handle_exception` 400 branch.
        Err(e) if is_unique_violation(&e) => return Err(HandlerError::InvalidPayload),
        Err(_) => return Err(HandlerError::ServerError),
    }
    let rendered = render_state(&pool, &row, &gate.actor.timezone, None, None).await?;
    Ok(json_ok(
        serde_json::to_string(&rendered).expect("state serializes"),
    ))
}

/// The PATCH-time external clash probe (`views/state.py:284-289`): `State.objects`
/// scope (soft-deleted, triage-group and hidden rows excluded). The source is
/// `request.data.get("external_source", state.external_source)` — a NULL
/// source (absent key on a NULL-source row, or explicit null) filters as
/// `IS NULL`, exactly like Django's `filter(external_source=None)`.
async fn state_external_exists(
    pool: &sqlx::PgPool,
    slug: &str,
    project_id: Uuid,
    external_source: Option<&str>,
    external_id: &str,
) -> Result<bool, HandlerError> {
    let mut query = states::Entity::find()
        .select_only()
        .column(states::Column::Id)
        .join(
            JoinType::InnerJoin,
            states::Entity::belongs_to(workspaces::Entity)
                .from(states::Column::WorkspaceId)
                .to(workspaces::Column::Id)
                .into(),
        )
        .filter(states::Column::ProjectId.eq(project_id))
        .filter(workspaces::Column::Slug.eq(slug))
        .filter(states::Column::ExternalId.eq(external_id))
        .filter(states::Column::DeletedAt.is_null())
        .filter(states::Column::Group.ne(state_model::TRIAGE_GROUP))
        .filter(states::Column::IsHidden.eq(false))
        .limit(1);
    query = match external_source {
        None => query.filter(states::Column::ExternalSource.is_null()),
        Some(source) => query.filter(states::Column::ExternalSource.eq(source)),
    };
    let hit: Option<Uuid> = query
        .into_tuple()
        .one(&orm(pool))
        .await
        .map_err(|_| HandlerError::ServerError)?;
    Ok(hit.is_some())
}

// ---------------------------------------------------------------------------
// DELETE states/<state_id>/ — `StateDetailAPIEndpoint.delete` (`views/state.py:225-249`)
// ---------------------------------------------------------------------------

/// Delete a state: default states and non-empty states (any non-soft-deleted
/// issue points at them — `Issue.objects`, soft-delete scope only) answer 400;
/// otherwise the row is soft-deleted, the deferred related-object sweep is
/// enqueued, and the response is an empty 204. The sweep is
/// `soft_delete_related_objects("db", "state", pk, using=None)`, fired
/// unconditionally by `SoftDeleteModel.delete()` (`db/mixins.py:72-78`); it is
/// a functional no-op here (nothing references an empty state) but the port
/// contract is identical enqueued jobs. `updated_by` stamps the actor like
/// `BaseModel.save` does.
async fn delete_state(
    AxumState(state): AxumState<AppState>,
    Path((slug, project_raw, state_id)): Path<(String, String, String)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    // Same canonical-spelling gate as the GET handler: a
    // parseable-but-non-canonical segment proxies for Django's resolver
    // 404 before auth; garbage keeps the auth-first path (PIDASHCONV-1393).
    if matches!(classify_uuid_segment(&state_id), UuidSegment::NonCanonical) {
        return proxy_through(state, method, uri, headers, body).await;
    }
    match delete_state_inner(&state, &headers, &slug, &project_raw, &state_id).await {
        Ok(response) => response,
        Err(error) => error.into_response(),
    }
}

async fn delete_state_inner(
    state: &AppState,
    headers: &HeaderMap,
    slug: &str,
    project_raw: &str,
    state_id_raw: &str,
) -> Result<Response, HandlerError> {
    let (pool, gate) = authorize(
        state,
        headers,
        slug,
        project_raw,
        V1Route::StateDetail,
        "DELETE",
    )
    .await?;
    let state_id = parse_state_id(state_id_raw)?;
    let row = state_q::fetch_state_direct(&orm(&pool), slug, gate.project_id, state_id)
        .await
        .map_err(|_| HandlerError::ServerError)?
        .ok_or(HandlerError::NotFound)?;
    if row.default {
        return Err(HandlerError::BadError(
            "Default state cannot be deleted".to_owned(),
        ));
    }
    let used: Option<Uuid> = issues::Entity::find()
        .select_only()
        .column(issues::Column::Id)
        .filter(issues::Column::StateId.eq(state_id))
        .filter(issues::Column::DeletedAt.is_null())
        .limit(1)
        .into_tuple()
        .one(&orm(&pool))
        .await
        .map_err(|_| HandlerError::ServerError)?;
    if used.is_some() {
        return Err(HandlerError::BadError(
            "The state is not empty, only empty states can be deleted".to_owned(),
        ));
    }
    let now = micros_now();
    opendash_services::domain::projects::states::soft_delete(
        &opendash_db::pool::sea_orm_connection(&pool),
        state_id,
        gate.actor.id,
        now,
    )
    .await
    .map_err(|_| HandlerError::ServerError)?;
    // Instance `delete()` → `.delay(...)` (`db/mixins.py:77-78`): stamp,
    // then enqueue — same order as the mixin, shared helper.
    super::handlers_project::enqueue_soft_delete(&pool, "state", &state_id).await;
    Ok(Response::builder()
        .status(StatusCode::NO_CONTENT)
        .body(axum::body::Body::empty())
        .expect("204 response"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn activate_timezone_empty_zone_500s() {
        // `ZoneInfo('')` raises `ValueError` (not `KeyError`), so an
        // empty stored zone is the generic 500 while an unknown zone is
        // the `KeyError`-branch 400 (PIDASHCONV-747, live-probed).
        assert!(matches!(
            activate_timezone(Some("")),
            Err(HandlerError::ServerError)
        ));
        assert!(matches!(
            activate_timezone(Some("Not/AZone")),
            Err(HandlerError::BadError(_))
        ));
        assert_eq!(activate_timezone(None).expect("none"), chrono_tz::UTC);
        assert_eq!(activate_timezone(Some("UTC")).expect("utc"), chrono_tz::UTC);
    }

    #[test]
    fn denial_bodies_are_byte_identical() {
        assert_eq!(
            UNAUTHENTICATED_BODY,
            r#"{"detail":"Authentication credentials were not provided."}"#
        );
        assert_eq!(
            INVALID_TOKEN_BODY,
            r#"{"detail":"Given API token is not valid"}"#
        );
        assert_eq!(
            NOT_FOUND_BODY,
            r#"{"error":"The requested resource does not exist."}"#
        );
        assert_eq!(
            INVALID_PAYLOAD_BODY,
            r#"{"error":"The payload is not valid"}"#
        );
        assert_eq!(
            SERVER_ERROR_BODY,
            r#"{"error":"Something went wrong please try again later"}"#
        );
    }

    #[test]
    fn state_routes_carry_the_state_entity_gate() {
        // Every owned method on both state paths maps to ProjectStateEntityPermission.
        for method in ["GET", "POST", "PATCH", "DELETE", "HEAD", "OPTIONS"] {
            assert_eq!(
                gate_for(V1Route::StateList, method),
                V1ProjectsGate::ProjectStateEntity,
                "{method}"
            );
            assert_eq!(
                gate_for(V1Route::StateDetail, method),
                V1ProjectsGate::ProjectStateEntity,
                "{method}"
            );
        }
    }

    #[test]
    fn conflict_bodies_carry_error_plus_id_in_order() {
        let body = state_conflict_body(
            "State with the same name already exists in the project",
            "8a38a0e2-1111-4222-8333-444455556666",
        );
        assert_eq!(
            body,
            r#"{"error":"State with the same name already exists in the project","id":"8a38a0e2-1111-4222-8333-444455556666"}"#
        );
    }

    #[test]
    fn triage_create_rejected_with_flip_armed() {
        // BUG-4a: the flip flag is set even though validation fails — the caller
        // must run the UPDATE before answering 400.
        let (flip, error) = ser::state_validate(Some(false), Some("triage"));
        assert!(!flip);
        assert_eq!(
            error.expect("triage rejected"),
            serde_json::json!({"non_field_errors": ["Cannot create triage state"]})
        );
        let (flip, error) = ser::state_validate(Some(true), Some("triage"));
        assert!(flip);
        assert!(error.is_some());
    }

    #[test]
    fn create_requires_name_and_color() {
        let body = serde_json::Map::new();
        let errors = validate_state_input(&body, false).expect_err("missing required");
        let rendered = field_errors_body(&errors);
        assert_eq!(
            rendered,
            r#"{"name":["This field is required."],"color":["This field is required."]}"#
        );
    }

    #[test]
    fn patch_validates_only_supplied_fields() {
        let body: serde_json::Map<String, Value> =
            serde_json::from_value(serde_json::json!({"color": "#0000ff"})).expect("map");
        let input = validate_state_input(&body, true).expect("valid partial");
        assert_eq!(input.color.as_deref(), Some("#0000ff"));
        assert_eq!(input.name, None);
        assert_eq!(input.description, None);
    }

    #[test]
    fn read_only_and_unknown_keys_are_dropped() {
        let body: serde_json::Map<String, Value> = serde_json::from_value(serde_json::json!({
            "name": "N",
            "color": "#fff",
            "id": "8a38a0e2-1111-4222-8333-444455556666",
            "slug": "forged",
            "bogus": 1,
        }))
        .expect("map");
        let input = validate_state_input(&body, false).expect("valid");
        assert_eq!(input.name.as_deref(), Some("N"));
    }

    #[test]
    fn invalid_group_choice_message() {
        let body: serde_json::Map<String, Value> =
            serde_json::from_value(serde_json::json!({"group": "nope"})).expect("map");
        let errors = validate_state_input(&body, true).expect_err("bad choice");
        assert_eq!(
            field_errors_body(&errors),
            r#"{"group":["\"nope\" is not a valid choice."]}"#
        );
    }

    #[test]
    fn raw_truthiness_matches_python_guards() {
        assert!(!py_truthy(None));
        assert!(!py_truthy(Some(&Value::Null)));
        assert!(!py_truthy(Some(&serde_json::json!(""))));
        assert!(py_truthy(Some(&serde_json::json!("GH"))));
        assert!(!py_truthy(Some(&serde_json::json!(0))));
        assert!(py_truthy(Some(&serde_json::json!(1))));
        assert!(!py_truthy(Some(&serde_json::json!(false))));
    }

    #[test]
    fn invalid_state_id_is_a_404() {
        assert!(matches!(
            parse_state_id("not-a-uuid"),
            Err(HandlerError::NotFound)
        ));
    }

    #[test]
    fn state_wire_field_order_is_drf_order() {
        // Probed live order: id, created_at, updated_at, deleted_at, then the
        // plain model fields, then the four FKs last.
        assert_eq!(
            ser::STATE_FIELDS,
            &[
                "id",
                "created_at",
                "updated_at",
                "deleted_at",
                "name",
                "description",
                "color",
                "slug",
                "sequence",
                "group",
                "is_triage",
                "is_hidden",
                "default",
                "external_source",
                "external_id",
                "created_by",
                "updated_by",
                "project",
                "workspace",
            ]
        );
    }

    #[test]
    fn char_fields_store_trimmed() {
        // Probed: `"Padded X "` stores `"Padded X"`; `"   "` blanks.
        let body: serde_json::Map<String, Value> = serde_json::from_value(serde_json::json!({
            "name": "  Padded  ",
            "color": "#fff",
            "description": "  hi  ",
        }))
        .expect("map");
        let input = validate_state_input(&body, false).expect("valid");
        assert_eq!(input.name.as_deref(), Some("Padded"));
        assert_eq!(input.description.as_deref(), Some("hi"));
        let body: serde_json::Map<String, Value> =
            serde_json::from_value(serde_json::json!({"name": "   ", "color": "#fff"}))
                .expect("map");
        let errors = validate_state_input(&body, false).expect_err("blank");
        assert_eq!(
            field_errors_body(&errors),
            r#"{"name":["This field may not be blank."]}"#
        );
    }

    #[test]
    fn boolean_field_coerces_unit_floats() {
        // DRF `BooleanField` tests `in` (i.e. `==`): `1.0 == 1` and
        // `0.0 == 0` coerce; anything else 400s.
        let mut errors = FieldErrorList::new();
        assert_eq!(
            check_optional_bool(&mut errors, "default", Some(&serde_json::json!(1.0))),
            Some(Some(true))
        );
        assert_eq!(
            check_optional_bool(&mut errors, "default", Some(&serde_json::json!(0.0))),
            Some(Some(false))
        );
        assert!(errors.is_empty());
        assert_eq!(
            check_optional_bool(&mut errors, "default", Some(&serde_json::json!(1.5))),
            None
        );
        assert_eq!(
            field_errors_body(&errors),
            r#"{"default":["Must be a valid boolean."]}"#
        );
    }

    #[test]
    fn choice_message_echoes_python_repr() {
        // Probed: `"['backlog']' is not a valid choice."` — `str(input)`,
        // not the JSON rendering.
        assert_eq!(
            drf_choice_input(&serde_json::json!(["backlog"])),
            "['backlog']"
        );
        assert_eq!(drf_choice_input(&serde_json::json!([])), "[]");
        assert_eq!(drf_choice_input(&serde_json::json!({"a": 1})), "{'a': 1}");
        let body: serde_json::Map<String, Value> =
            serde_json::from_value(serde_json::json!({"group": ["backlog"]})).expect("map");
        let errors = validate_state_input(&body, true).expect_err("bad choice");
        assert_eq!(
            field_errors_body(&errors),
            r#"{"group":["\"['backlog']\" is not a valid choice."]}"#
        );
    }

    #[test]
    fn float_field_rejects_overlong_strings() {
        // DRF `FloatField.MAX_STRING_LENGTH = 1000` fails before the cast:
        // probed live (`rest_framework.exceptions.ValidationError:
        // [ErrorDetail(string='String value too large.',
        // code='max_string_length')]` for `'x' * 1001`).
        let mut errors = FieldErrorList::new();
        let long = "x".repeat(1001);
        assert_eq!(
            check_optional_float(&mut errors, "sequence", Some(&Value::String(long))),
            None
        );
        assert_eq!(
            field_errors_body(&errors),
            r#"{"sequence":["String value too large."]}"#
        );
    }

    #[test]
    fn float_field_accepts_non_finite_like_drf() {
        // No `isfinite` gate exists in this stack's DRF (`to_internal_value`
        // is just `float(data)` in 3.15.2/3.16.1 — probed: `'inf'`, `'nan'`,
        // `'1e999'` all validate), so these must stay accepted here too.
        let mut errors = FieldErrorList::new();
        for raw in ["inf", "-inf", "nan", "1e999"] {
            let got = check_optional_float(
                &mut errors,
                "sequence",
                Some(&Value::String(raw.to_owned())),
            );
            assert!(matches!(got, Some(Some(f)) if !f.is_finite()), "{raw}");
        }
        assert!(errors.is_empty());
        assert_eq!(
            check_optional_float(&mut errors, "sequence", Some(&serde_json::json!(1e308)),),
            Some(Some(1e308))
        );
        assert!(errors.is_empty());
    }

    #[test]
    fn method_not_allowed_body_is_drf_bytes() {
        assert_eq!(
            method_not_allowed_body("HEAD"),
            r#"{"detail":"Method \"HEAD\" not allowed."}"#
        );
        assert_eq!(
            method_not_allowed_body("TRACE"),
            r#"{"detail":"Method \"TRACE\" not allowed."}"#
        );
    }

    #[test]
    fn raw_scalars_filter_as_their_string_form() {
        // psycopg3 adapts numbers so the ORM filter casts implicitly
        // (probed live: numeric re-post 409s with the holder id) — the
        // coercion below is the behavior, not a shortcut.
        assert_eq!(py_str_of(&serde_json::json!(5)).as_deref(), Some("5"));
        assert_eq!(py_str_of(&serde_json::json!(5.0)).as_deref(), Some("5.0"));
        assert_eq!(py_str_of(&serde_json::json!("5")).as_deref(), Some("5"));
    }

    #[test]
    fn timezone_parses_after_the_gate() {
        // Missing zone defaults to UTC; unknown zones 400 through the
        // `KeyError` branch (`ZoneInfoNotFoundError` subclasses
        // `KeyError`; verified live against Django) — never ahead of a
        // denial (ordering lives in `authorize`, this only pins the
        // parse itself).
        assert!(activate_timezone(None).is_ok());
        assert!(activate_timezone(Some("UTC")).is_ok());
        assert!(matches!(
            activate_timezone(Some("Not/AZone")),
            Err(HandlerError::BadError(message))
            if message == "The required key does not exist."
        ));
    }

    #[test]
    fn write_body_negotiates() {
        let headers_for = |content_type: &str, len: usize| {
            let mut headers = HeaderMap::new();
            headers.insert("content-type", content_type.parse().unwrap());
            headers.insert("content-length", len.to_string().parse().unwrap());
            headers
        };
        // Form input: text values arrive as scalars, blank optionals behave
        // as absent, blank text stays in the map.
        let body = b"name=S1&color=%23fff&sequence=&description=";
        let headers = headers_for("application/x-www-form-urlencoded", body.len());
        let map = parse_write_body(&headers, body).expect("form");
        assert_eq!(map.get("name"), Some(&Value::String("S1".to_owned())));
        assert!(!map.contains_key("sequence"));
        assert_eq!(map.get("description"), Some(&Value::String(String::new())));
        // Unknown media types 415 with the DRF detail.
        let text_body = b"{\"description\": \"x\"}";
        let headers = headers_for("text/plain", text_body.len());
        let err = parse_write_body(&headers, text_body).expect_err("415");
        let (status, body) = err.status_and_body();
        assert_eq!(status, StatusCode::UNSUPPORTED_MEDIA_TYPE);
        assert_eq!(
            body,
            r#"{"detail":"Unsupported media type \"text/plain\" in request."}"#
        );
        assert!(matches!(err, HandlerError::UnsupportedMediaType(_)));
        // Empty bodies are `{}`.
        let map = parse_write_body(&HeaderMap::new(), b"").expect("empty");
        assert!(map.is_empty());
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

/// Live scratch-DB probes for the SeaORM-converted helpers (env-gated):
/// without `DATABASE_URL` these skip. Seeds use fresh ids/slugs, so
/// parallel tests never share rows.
#[cfg(test)]
mod state_estimate_live {
    use super::*;

    async fn live_pool() -> Option<sqlx::PgPool> {
        match std::env::var("DATABASE_URL") {
            Ok(url) => Some(
                sqlx::postgres::PgPoolOptions::new()
                    .max_connections(5)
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

    struct SeedWorld {
        user_id: Uuid,
        workspace_id: Uuid,
        slug: String,
        project_id: Uuid,
        token: String,
    }

    async fn seed_user(pool: &sqlx::PgPool, id: Uuid) {
        let username = format!("se-{id}");
        let email = format!("{username}@example.com");
        sqlx::query(
            "INSERT INTO users (id, password, username, email, first_name, last_name, avatar,\
             date_joined, created_at, updated_at, last_location, created_location,\
             is_superuser, is_managed, is_password_expired, is_active, is_staff,\
             is_email_verified, is_password_autoset, token, user_timezone,\
             last_login_ip, last_logout_ip, last_login_medium, last_login_uagent,\
             is_bot, display_name, is_email_valid, is_password_reset_required)\
             VALUES ($1,'pbkdf2_sha256$600000$x$y',$2,$3,'Seed','User','',\
             now(), now(), now(), '','', false,false,false,true,false,false,false,'','UTC',\
             '','','email','',false,'Seed User',false,false)",
        )
        .bind(id)
        .bind(&username)
        .bind(&email)
        .execute(pool)
        .await
        .expect("seed user");
    }

    #[allow(clippy::too_many_arguments)]
    async fn seed_state_row(
        pool: &sqlx::PgPool,
        id: Uuid,
        project_id: Uuid,
        workspace_id: Uuid,
        name: &str,
        group: &str,
        sequence: f64,
        external_source: Option<&str>,
        external_id: Option<&str>,
        deleted: bool,
    ) {
        sqlx::query(
            "INSERT INTO states (id, created_at, updated_at, name, description, color, slug,\
             project_id, workspace_id, sequence, \"group\", \"default\", is_triage,\
             external_source, external_id, deleted_at)\
             VALUES ($1, now(), now(), $2, '', '#ff0000', $2, $3, $4, $5, $6, false, false,\
             $7, $8, $9)",
        )
        .bind(id)
        .bind(name)
        .bind(project_id)
        .bind(workspace_id)
        .bind(sequence)
        .bind(group)
        .bind(external_source)
        .bind(external_id)
        .bind(if deleted {
            Some(chrono::Utc::now())
        } else {
            None
        })
        .execute(pool)
        .await
        .expect("seed state");
    }

    async fn seed_world(pool: &sqlx::PgPool) -> SeedWorld {
        let user_id = Uuid::new_v4();
        let workspace_id = Uuid::new_v4();
        let slug = format!("se-{}", workspace_id.simple().to_string().get(..8).unwrap());
        let project_id = Uuid::new_v4();
        let token = format!("se-token-{user_id}");
        seed_user(pool, user_id).await;
        sqlx::query(
            "INSERT INTO workspaces (id, name, slug, owner_id, timezone, background_color,\
             created_at, updated_at) VALUES ($1,'Seed WS',$2,$3,'UTC','#ffffff', now(), now())",
        )
        .bind(workspace_id)
        .bind(&slug)
        .bind(user_id)
        .execute(pool)
        .await
        .expect("seed workspace");
        sqlx::query(
            "INSERT INTO projects (id, created_at, updated_at, name, description, network,\
             identifier, workspace_id, cycle_view, module_view, issue_views_view, page_view,\
             intake_view, archive_in, close_in, logo_props, is_time_tracking_enabled,\
             is_issue_type_enabled, guest_view_all_features, timezone, members_can_edit_states,\
             repo_url, base_branch, agent_default_interval_seconds, agent_default_max_ticks,\
             agent_ticking_enabled, is_default, agent_review_default_interval_seconds,\
             default_agent_executor, agent_test_default_interval_seconds)\
             VALUES ($1, now(), now(), 'Seed Project', '', 0, 'SEED', $2, true, true, true, true,\
             true, 0, 0, '{}', false, false, false, 'UTC', true, '', '', 0, 0, false, false,\
             0, '', 0)",
        )
        .bind(project_id)
        .bind(workspace_id)
        .execute(pool)
        .await
        .expect("seed project");
        sqlx::query(
            "INSERT INTO project_members (id, role, project_id, workspace_id, member_id,\
             view_props, default_props, sort_order, preferences, is_active, created_at, updated_at)\
             VALUES ($1, 20, $2, $3, $4, '{}', '{}', 65535, '{}', true, now(), now())",
        )
        .bind(Uuid::new_v4())
        .bind(project_id)
        .bind(workspace_id)
        .bind(user_id)
        .execute(pool)
        .await
        .expect("seed project member");
        sqlx::query(
            "INSERT INTO workspace_members (id, workspace_id, member_id, role,\
             is_active, view_props, default_props, issue_props,\
             explored_features, getting_started_checklist, tips,\
             created_at, updated_at)\
             VALUES ($1, $2, $3, 20, true, '{}', '{}', '{}', '{}', '{}', '{}', now(), now())",
        )
        .bind(Uuid::new_v4())
        .bind(workspace_id)
        .bind(user_id)
        .execute(pool)
        .await
        .expect("seed workspace member");
        sqlx::query(
            "INSERT INTO api_tokens (id, token, label, user_type, user_id,\
             description, is_active, is_service, allowed_rate_limit, created_at, updated_at)\
             VALUES ($1, $2, 'se', 0, $3, '', true, false, '', now(), now())",
        )
        .bind(Uuid::new_v4())
        .bind(&token)
        .bind(user_id)
        .execute(pool)
        .await
        .expect("seed token");
        SeedWorld {
            user_id,
            workspace_id,
            slug,
            project_id,
            token,
        }
    }

    #[tokio::test]
    async fn live_api_token_auth_and_resolve() {
        let Some(pool) = live_pool().await else {
            return;
        };
        let w = seed_world(&pool).await;
        let ident = authenticate_api_token(&pool, &w.token)
            .await
            .expect("api token authenticates");
        assert_eq!(ident.id, w.user_id);
        assert!(matches!(
            authenticate_api_token(&pool, "se-no-such-token").await,
            Err(HandlerError::InvalidToken)
        ));
        // Identifier resolves through the workspace; uuids pass through.
        assert_eq!(
            resolve_project_id(&pool, &w.slug, " seed ")
                .await
                .expect("resolve seed"),
            w.project_id
        );
        assert_eq!(
            resolve_project_id(&pool, &w.slug, &w.project_id.to_string())
                .await
                .expect("uuid passthrough"),
            w.project_id
        );
        assert!(matches!(
            resolve_project_id(&pool, &w.slug, "NOPE").await,
            Err(HandlerError::ProjectNotFound)
        ));
        assert_eq!(
            fetch_project_workspace(&pool, w.project_id)
                .await
                .expect("workspace"),
            w.workspace_id
        );
    }

    #[tokio::test]
    async fn live_expands_max_external_and_gate() {
        let Some(pool) = live_pool().await else {
            return;
        };
        let w = seed_world(&pool).await;
        // Seeded states: one backlog with external ids, one triage, one deleted.
        seed_state_row(
            &pool,
            Uuid::new_v4(),
            w.project_id,
            w.workspace_id,
            "Backlog",
            "backlog",
            10000.0,
            Some("GH"),
            Some("E1"),
            false,
        )
        .await;
        seed_state_row(
            &pool,
            Uuid::new_v4(),
            w.project_id,
            w.workspace_id,
            "Review",
            "review",
            20000.0,
            None,
            Some("E2"),
            false,
        )
        .await;
        seed_state_row(
            &pool,
            Uuid::new_v4(),
            w.project_id,
            w.workspace_id,
            "Triage",
            "triage",
            90000.0,
            None,
            None,
            false,
        )
        .await;
        seed_state_row(
            &pool,
            Uuid::new_v4(),
            w.project_id,
            w.workspace_id,
            "Gone",
            "backlog",
            95000.0,
            None,
            None,
            true,
        )
        .await;
        // Max over the default-manager scope ignores triage + soft-deleted.
        assert_eq!(
            max_sibling_sequence(&pool, w.project_id)
                .await
                .expect("max"),
            Some(20000.0)
        );
        let by_name = fetch_state_by_name(&pool, &w.slug, w.project_id, "Backlog")
            .await
            .expect("by name")
            .expect("found");
        assert_eq!(by_name.name, "Backlog");
        assert!(fetch_state_by_name(&pool, &w.slug, w.project_id, "Triage")
            .await
            .expect("triage")
            .is_none());
        let by_external = fetch_state_by_external(&pool, &w.slug, w.project_id, "GH", "E1")
            .await
            .expect("by external")
            .expect("found");
        assert_eq!(by_external.name, "Backlog");
        assert!(
            state_external_exists(&pool, &w.slug, w.project_id, Some("GH"), "E1")
                .await
                .expect("exists")
        );
        assert!(
            !state_external_exists(&pool, &w.slug, w.project_id, None, "E1")
                .await
                .expect("null source misses")
        );
        assert!(
            state_external_exists(&pool, &w.slug, w.project_id, None, "E2")
                .await
                .expect("null source hits")
        );
        // Expands decode against the live tables.
        let proj = expand_project(&pool, &w.project_id).await.expect("project");
        assert_eq!(proj["identifier"], serde_json::json!("SEED"));
        let ws = expand_workspace(&pool, &w.workspace_id)
            .await
            .expect("workspace");
        assert_eq!(ws["slug"], serde_json::json!(w.slug));
        let user = expand_user(&pool, &w.user_id).await.expect("user");
        assert_eq!(user["id"], serde_json::json!(w.user_id.to_string()));
        assert!(matches!(
            file_asset_url(&pool, &Uuid::new_v4())
                .await
                .expect("missing asset"),
            crate::license::AssetUrl::Present(None)
        ));
        // Gate: seeded admin member passes safe GET and write POST.
        assert_eq!(
            resolve_state_gate(
                &pool,
                &w.slug,
                w.project_id,
                Some(w.user_id),
                V1Route::StateList,
                "GET"
            )
            .await
            .expect("safe gate"),
            w.user_id
        );
        assert_eq!(
            resolve_state_gate(
                &pool,
                &w.slug,
                w.project_id,
                Some(w.user_id),
                V1Route::StateList,
                "POST"
            )
            .await
            .expect("write gate"),
            w.user_id
        );
        // A stranger with no membership row is denied on both.
        let stranger = Uuid::new_v4();
        seed_user(&pool, stranger).await;
        assert!(matches!(
            resolve_state_gate(
                &pool,
                &w.slug,
                w.project_id,
                Some(stranger),
                V1Route::StateList,
                "GET"
            )
            .await,
            Err(HandlerError::Forbidden)
        ));
    }
}

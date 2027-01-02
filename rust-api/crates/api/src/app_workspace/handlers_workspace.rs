#![forbid(unsafe_code)]

//! Workspace CRUD + member-workspaces + slug-check + themes + activity-export handlers (D-24, stage 5, PIDASHCONV-615).
//!
//! Ports `apps/api/pi_dash/app/views/workspace/base.py:55-254,351-420`:
//!
//! - `WorkSpaceViewSet` (`:55-201`): `get_queryset` (`:65-81`, member scope +
//!   `total_members` annotation, R1) + `create` (`:83-166`) + the pinned LIST
//!   400 (`:168-170`) + `partial_update` (`:172-174`, ADMIN) + `destroy`
//!   (`:183-201`, ADMIN, profile-pointer cleanup + track) + the inherited
//!   stock `retrieve` and PUT `update`, all over `get_queryset`.
//! - `UserWorkSpacesEndpoint.get` (`:209-240`, R2: role + total_members
//!   annotations, member prefetch, distinct) and
//!   `WorkSpaceAvailabilityCheckEndpoint.get` (`:244-254`).
//! - `WorkspaceThemeViewSet` (`:351-365`): Admin-gated list + create
//!   (201/400) + stock retrieve/patch/delete.
//! - `ExportWorkspaceUserActivityEndpoint.post` (`:379-420`, R5): CSV
//!   (`csv.QUOTE_ALL`, sanitized rows, 9-column header, `text/csv` +
//!   Content-Disposition).
//!
//! Routes (`app/urls/workspace.py:45-66,148-172`, `app/urls/user.py:67`,
//! mounted under `/api/`): `workspace-slug-check/` (W01),
//! `workspaces/` (W02: GET list, POST create),
//! `workspaces/<slug>/` (W03: GET/PUT/PATCH/DELETE),
//! `users/me/workspaces/` (U13),
//! `workspaces/<slug>/workspace-themes/` (W19: GET/POST),
//! `workspaces/<slug>/workspace-themes/<pk>/` (W20: GET/PATCH/DELETE),
//! `workspaces/<slug>/user-activity/<user_id>/export/` (W23: POST).
//! Every other method on those paths replays the view's auth/gate
//! prelude first (DRF answers 401/403 before the 405 lookup) and
//! answers DRF's 405 only for survivors, except OPTIONS which proxies
//! (DRF metadata is unportable).
//!
//! Fixture ids: F-W24-15
//! (`rust-api/fixtures/app_workspace/handlers/routes.golden.json`);
//! consumed F-W24-01 (via `ser_workspace`), F-W24-09 (via `queries_core`),
//! F-W24-13 (via `super::gates`), F-W24-14 (via `tasks`).
//! `WorkspaceThemeSerializer` shapes come from SER-B (`ser_invite`,
//! PIDASHCONV-601); `DISABLE_WORKSPACE_CREATION` resolves through the D-01
//! legacy config shim (`opendash_db::config::legacy`); the workspace
//! `timezone` choice list is `v1_projects::tz_zones` (single owner, never
//! forked); `RESTRICTED_WORKSPACE_SLUGS` is the foundation port.
//!
//! # Ported bugs (translate, don't redesign — also listed in the PR)
//!
//! * W02 list always 400s: the `@allow_permission(level="WORKSPACE")`
//!   decorator reads `kwargs["slug"]`, absent on the collection route, so
//!   `handle_exception` answers `{"error": "The required key does not
//!   exist."}` for every authenticated caller.
//! * PUT update is looser than PATCH: PUT runs under
//!   `permission_classes` only (Admin/Member) while PATCH adds the ADMIN
//!   decorator.
//! * The create 201 appends `total_members`/`role` AFTER `owner` (dict
//!   insertion order), while list/detail rows carry them in wire position;
//!   R1 rows have no `role` key at all (unannotated `SkipField`).
//! * The custom slug-charset message is unreachable: DRF's own slug regex
//!   (same charset) runs first, so charset failures render DRF's `Enter a
//!   valid "slug" ...` message; the restricted message survives via the
//!   model validator with identical bytes.
//! * Theme `deleted_at` is forced required (DRF uniqueness forcing from
//!   `unique_together`), unlike the workspace serializer where it is
//!   optional — same model field, different serializer.
//! * Soft delete rewrites the slug to `{slug}__{epoch}` and re-stamps
//!   `updated_by` on the deleted row.
//! * Export silently caps at 10000 rows with no truncation marker.
//! * `?search=` splits on commas and honors quotes (`search_smart_split`);
//!   `?owner=` 400s on unknown users (ModelChoice semantics), not just bad
//!   UUIDs.
//! * `logo_asset=""` validates to None; integer PKs look up `UUID(int)` and
//!   miss with `does_not_exist`; naive `deleted_at` input attaches the
//!   request user's zone.
//!
//! # Deliberate approximations (unreachable by the contract suite)
//!
//! * Bodies are JSON or urlencoded/multipart forms; exotic JSON charsets
//!   (utf-16/32) answer 500, and malformed-JSON `ParseError` detail text
//!   follows serde, not CPython.
//! * A non-`"already exists"` IntegrityError inside create answers the
//!   computed JSON 500 (Django's dispatch bug discards it for an HTML 500).
//! * Python-`repr` float edges in error strings.
//!
//! Ported from `01a93e17216faea7bfc156b0f864cbbe420d1c52`.

use std::collections::BTreeMap;

use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Router;
use chrono::{Datelike, TimeZone};
use chrono_tz::Tz;
use serde_json::{Map, Value};

use opendash_auth::permissions::allow::AllowFacts;
use opendash_auth::permissions::workspace::WorkspaceFacts;
use opendash_auth::permissions::{ROLE_ADMIN, ROLE_MEMBER};
use opendash_db::entity::{
    file_assets, issue_activities, issues, project_members, projects, users, workspace_members,
    workspace_themes, workspaces,
};
use opendash_services::app_workspace::{models_workspace, ser_invite, ser_workspace, tasks};
use opendash_services::domain::identity;
use opendash_services::domain::workspaces::{self as domain_workspaces, members};
use opendash_types::license::serializers_workspace::RESTRICTED_WORKSPACE_SLUGS;
use opendash_types::WorkspaceId;
use sea_orm::prelude::DateTimeWithTimeZone;
use sea_orm::sea_query::{
    Alias, BinOper, Expr, Func, Order, Query as SqlQuery, SelectStatement, SimpleExpr,
};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, Condition, ConnectionTrait, DbBackend, DbErr, EntityTrait,
    FromQueryResult, JoinType, PaginatorTrait, QueryFilter, QueryOrder, QueryResult, QuerySelect,
    RelationTrait, Set,
};

use super::gates;
use crate::app_issues::{query_last, Denial, QueryMap};
use crate::serializer::render_datetime_in;
use crate::state::AppState;
use crate::v1_projects::tz_zones::PYTZ_COMMON_TIMEZONES;
use opendash_compat::db::{is_integrity_error, is_unique_violation};
pub(crate) use opendash_compat::response::{empty_response, json_response};

/// `workspace-slug-check/` (`urls/workspace.py:45-49`, W01).
pub const SLUG_CHECK_PATH: &str = "/api/workspace-slug-check/";
/// `workspaces/` (`urls/workspace.py:50-54`, W02).
pub const WORKSPACES_PATH: &str = "/api/workspaces/";
/// `workspaces/<slug>/` (`urls/workspace.py:55-66`, W03).
pub const WORKSPACE_PATH: &str = "/api/workspaces/{slug}/";
/// `users/me/workspaces/` (`urls/user.py:67`, U13).
pub const ME_WORKSPACES_PATH: &str = "/api/users/me/workspaces/";
/// `workspaces/<slug>/workspace-themes/` (`urls/workspace.py:148-152`, W19).
pub const THEMES_PATH: &str = "/api/workspaces/{slug}/workspace-themes/";
/// `workspaces/<slug>/workspace-themes/<pk>/` (`urls/workspace.py:153-157`, W20).
pub const THEME_PATH: &str = "/api/workspaces/{slug}/workspace-themes/{pk}/";
/// `workspaces/<slug>/user-activity/<user_id>/export/`
/// (`urls/workspace.py:168-172`, W23).
pub const EXPORT_PATH: &str = "/api/workspaces/{slug}/user-activity/{user_id}/export/";

/// DRF `Allow` values (`APIView.default_response_headers`, stamped on
/// error responses too via `finalize_response`): each view's
/// `allowed_methods` in `http_method_names` order. HEAD rides with GET
/// (Django's `View.setup` binds `head = get`), OPTIONS always served.
const ALLOW_SLUG_CHECK: &str = "GET, HEAD, OPTIONS";
const ALLOW_WORKSPACES: &str = "GET, POST, HEAD, OPTIONS";
const ALLOW_WORKSPACE: &str = "GET, PUT, PATCH, DELETE, HEAD, OPTIONS";
const ALLOW_ME_WORKSPACES: &str = "GET, HEAD, OPTIONS";
const ALLOW_THEMES: &str = "GET, POST, HEAD, OPTIONS";
const ALLOW_THEME: &str = "GET, PATCH, DELETE, HEAD, OPTIONS";
const ALLOW_EXPORT: &str = "POST, OPTIONS";

/// DRF `MethodNotAllowed` (`exceptions.py:194-199`): unmapped methods on
/// owned paths answer it inline (byte-identical, Django-independent),
/// with the view's `Allow` value; OPTIONS proxies (DRF metadata is
/// unportable).
fn method_not_allowed_response(method: &str, allow: &'static str) -> Response {
    Response::builder()
        .status(StatusCode::METHOD_NOT_ALLOWED)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::ALLOW, HeaderValue::from_static(allow))
        .body(axum::body::Body::from(format!(
            "{{\"detail\":\"Method \\\"{method}\\\" not allowed.\"}}"
        )))
        .expect("view response")
}

/// Stamp a view's `Allow` on a denial built without one. The shared
/// `Denial` variants render no `Allow`; the `*_not_allowed` handlers
/// own their wire shape, so they add it at the return site.
fn with_allow(mut response: Response, allow: &'static str) -> Response {
    response
        .headers_mut()
        .insert(header::ALLOW, HeaderValue::from_static(allow));
    response
}

/// `request.user` or the view's 401-with-`Allow` (DRF stamps `Allow` on
/// `NotAuthenticated` too): the `*_not_allowed` prelude entry point.
#[allow(clippy::result_large_err)]
fn actor_or_401(
    extension: Option<axum::Extension<crate::middleware::SessionHandle>>,
    allow: &'static str,
) -> Result<uuid::Uuid, Response> {
    actor_user_id(extension).map_err(|denial| with_allow(denial.into_response(), allow))
}

/// Unowned methods on owned paths: DRF's `dispatch` runs `initial()`
/// (authentication + `check_permissions`) *before* the handler lookup
/// that produces the 405 (`rest_framework/views.py:497-504`), so each
/// route below replays its view's exact prelude — the actor first (401
/// when anonymous), then that view's `permission_classes` entry with
/// the actual request method — and answers the 405 bytes only for
/// survivors (the `v1_projects::handlers_state_estimate` precedent).
/// Every denial carries the view's `Allow` (`finalize_response`
/// stamps it on error responses too). HEAD never reaches these
/// handlers on GET routes: Django's `View.setup` binds `head = get`,
/// so HEAD runs the GET handler (routed explicitly below); only the
/// POST-only export route 405s HEAD here. The `@allow_permission`
/// decorators never run here: they wrap dispatched actions, and no
/// action dispatches on an unowned method. Object lookups never run
/// either (`get_object` lives inside the actions), so bogus slugs/pks
/// still 405 for survivors, never 404.
async fn slug_check_not_allowed(
    extension: Option<axum::Extension<crate::middleware::SessionHandle>>,
    method: axum::http::Method,
) -> HandlerResult {
    // `WorkSpaceAvailabilityCheckEndpoint` keeps the default
    // `[IsAuthenticated]`: any login survives.
    let _user_id = match actor_or_401(extension, ALLOW_SLUG_CHECK) {
        Ok(id) => id,
        Err(response) => return Ok(response),
    };
    Ok(method_not_allowed_response(
        method.as_str(),
        ALLOW_SLUG_CHECK,
    ))
}

async fn workspaces_not_allowed(
    State(state): State<AppState>,
    extension: Option<axum::Extension<crate::middleware::SessionHandle>>,
    method: axum::http::Method,
) -> HandlerResult {
    // `WorkSpaceViewSet.permission_classes = [WorkSpaceBasePermission]`
    // with `workspace_slug=None` on the collection: PUT/PATCH/DELETE
    // deny (no membership row can match a null slug), POST and the
    // safe methods pass any login. The list-action decorator never
    // runs (no action dispatches), so no 400 here.
    let user_id = match actor_or_401(extension, ALLOW_WORKSPACES) {
        Ok(id) => id,
        Err(response) => return Ok(response),
    };
    let pool = pool_of(&state)?;
    if let Err(response) = check_class_base(&pool, None, &user_id, method.as_str()).await {
        return Ok(with_allow(response, ALLOW_WORKSPACES));
    }
    Ok(method_not_allowed_response(
        method.as_str(),
        ALLOW_WORKSPACES,
    ))
}

async fn workspace_not_allowed(
    State(state): State<AppState>,
    Path(slug): Path<String>,
    extension: Option<axum::Extension<crate::middleware::SessionHandle>>,
    method: axum::http::Method,
) -> HandlerResult {
    // Same class with the URL slug; POST passes any login (HEAD serves
    // via `retrieve_workspace`: Django binds `head = get`). No object
    // lookup: `get_object` never runs before the 405.
    let user_id = match actor_or_401(extension, ALLOW_WORKSPACE) {
        Ok(id) => id,
        Err(response) => return Ok(response),
    };
    let pool = pool_of(&state)?;
    if let Err(response) = check_class_base(&pool, Some(&slug), &user_id, method.as_str()).await {
        return Ok(with_allow(response, ALLOW_WORKSPACE));
    }
    Ok(method_not_allowed_response(
        method.as_str(),
        ALLOW_WORKSPACE,
    ))
}

async fn my_workspaces_not_allowed(
    extension: Option<axum::Extension<crate::middleware::SessionHandle>>,
    method: axum::http::Method,
) -> HandlerResult {
    // `UserWorkSpacesEndpoint` keeps the default `[IsAuthenticated]`:
    // any login survives.
    let _user_id = match actor_or_401(extension, ALLOW_ME_WORKSPACES) {
        Ok(id) => id,
        Err(response) => return Ok(response),
    };
    Ok(method_not_allowed_response(
        method.as_str(),
        ALLOW_ME_WORKSPACES,
    ))
}

async fn themes_not_allowed(
    State(state): State<AppState>,
    Path(slug): Path<String>,
    extension: Option<axum::Extension<crate::middleware::SessionHandle>>,
    method: axum::http::Method,
) -> HandlerResult {
    // `WorkspaceThemeViewSet.permission_classes =
    // [WorkSpaceAdminPermission]`, active Admin/Member, every method.
    let user_id = match actor_or_401(extension, ALLOW_THEMES) {
        Ok(id) => id,
        Err(response) => return Ok(response),
    };
    let pool = pool_of(&state)?;
    if let Err(response) = check_class_admin(&pool, &slug, &user_id).await {
        return Ok(with_allow(response, ALLOW_THEMES));
    }
    Ok(method_not_allowed_response(method.as_str(), ALLOW_THEMES))
}

async fn theme_not_allowed(
    State(state): State<AppState>,
    Path((slug, _pk)): Path<(String, String)>,
    extension: Option<axum::Extension<crate::middleware::SessionHandle>>,
    method: axum::http::Method,
) -> HandlerResult {
    // Same admin class; the pk is unread (no lookup before the 405).
    let user_id = match actor_or_401(extension, ALLOW_THEME) {
        Ok(id) => id,
        Err(response) => return Ok(response),
    };
    let pool = pool_of(&state)?;
    if let Err(response) = check_class_admin(&pool, &slug, &user_id).await {
        return Ok(with_allow(response, ALLOW_THEME));
    }
    Ok(method_not_allowed_response(method.as_str(), ALLOW_THEME))
}

async fn export_not_allowed(
    State(state): State<AppState>,
    Path((slug, _user_id_text)): Path<(String, String)>,
    extension: Option<axum::Extension<crate::middleware::SessionHandle>>,
    method: axum::http::Method,
) -> HandlerResult {
    // `ExportWorkspaceUserActivityEndpoint.permission_classes =
    // [WorkspaceEntityPermission]` with the actual method: safe
    // methods need any active membership, writes need Admin/Member.
    // No user lookup before the 405.
    let user_id = match actor_or_401(extension, ALLOW_EXPORT) {
        Ok(id) => id,
        Err(response) => return Ok(response),
    };
    let pool = pool_of(&state)?;
    if let Err(response) = check_class_entity(&pool, &slug, &user_id, method.as_str()).await {
        return Ok(with_allow(response, ALLOW_EXPORT));
    }
    Ok(method_not_allowed_response(method.as_str(), ALLOW_EXPORT))
}

/// Owned methods per route; anything else replays the view's prelude
/// and 405s for survivors. HEAD runs the GET handler wherever GET is
/// owned (Django's `View.setup` binds `head = get`); only the
/// POST-only export route 405s HEAD. OPTIONS proxies everywhere.
pub fn routes() -> Router<AppState> {
    use axum::routing::{get, post};
    Router::new()
        .route(
            SLUG_CHECK_PATH,
            get(slug_check)
                .post(slug_check_not_allowed)
                .put(slug_check_not_allowed)
                .patch(slug_check_not_allowed)
                .delete(slug_check_not_allowed)
                .head(slug_check)
                .options(crate::edge::proxy),
        )
        .route(
            WORKSPACES_PATH,
            get(list_workspaces)
                .post(create_workspace)
                .put(workspaces_not_allowed)
                .patch(workspaces_not_allowed)
                .delete(workspaces_not_allowed)
                .head(list_workspaces)
                .options(crate::edge::proxy),
        )
        .route(
            WORKSPACE_PATH,
            get(retrieve_workspace)
                .put(update_workspace)
                .patch(partial_update_workspace)
                .delete(destroy_workspace)
                .post(workspace_not_allowed)
                .head(retrieve_workspace)
                .options(crate::edge::proxy),
        )
        .route(
            ME_WORKSPACES_PATH,
            get(my_workspaces)
                .post(my_workspaces_not_allowed)
                .put(my_workspaces_not_allowed)
                .patch(my_workspaces_not_allowed)
                .delete(my_workspaces_not_allowed)
                .head(my_workspaces)
                .options(crate::edge::proxy),
        )
        .route(
            THEMES_PATH,
            get(list_themes)
                .post(create_theme)
                .put(themes_not_allowed)
                .patch(themes_not_allowed)
                .delete(themes_not_allowed)
                .head(list_themes)
                .options(crate::edge::proxy),
        )
        .route(
            THEME_PATH,
            get(retrieve_theme)
                .patch(partial_update_theme)
                .delete(destroy_theme)
                .post(theme_not_allowed)
                .put(theme_not_allowed)
                .head(retrieve_theme)
                .options(crate::edge::proxy),
        )
        .route(
            EXPORT_PATH,
            post(export_activity)
                .get(export_not_allowed)
                .put(export_not_allowed)
                .patch(export_not_allowed)
                .delete(export_not_allowed)
                .head(export_not_allowed)
                .options(crate::edge::proxy),
        )
}

fn gate_for_list() -> &'static gates::Gate {
    &gates::gate_for("GET", "workspaces/")
        .expect("workspace list gate")
        .gate
}

fn gate_for_create() -> &'static gates::Gate {
    &gates::gate_for("POST", "workspaces/")
        .expect("workspace create gate")
        .gate
}

fn gate_for_retrieve() -> &'static gates::Gate {
    &gates::gate_for("GET", "workspaces/<slug>/")
        .expect("workspace retrieve gate")
        .gate
}

fn gate_for_update() -> &'static gates::Gate {
    &gates::gate_for("PUT", "workspaces/<slug>/")
        .expect("workspace update gate")
        .gate
}

fn gate_for_partial_update() -> &'static gates::Gate {
    &gates::gate_for("PATCH", "workspaces/<slug>/")
        .expect("workspace partial_update gate")
        .gate
}

fn gate_for_destroy() -> &'static gates::Gate {
    &gates::gate_for("DELETE", "workspaces/<slug>/")
        .expect("workspace destroy gate")
        .gate
}

fn gate_for_slug_check() -> &'static gates::Gate {
    &gates::gate_for("GET", "workspace-slug-check/")
        .expect("slug check gate")
        .gate
}

fn gate_for_my_workspaces() -> &'static gates::Gate {
    &gates::gate_for("GET", "users/me/workspaces/")
        .expect("my workspaces gate")
        .gate
}

fn gate_for_theme_list() -> &'static gates::Gate {
    &gates::gate_for("GET", "workspaces/<slug>/workspace-themes/")
        .expect("theme list gate")
        .gate
}

fn gate_for_theme_create() -> &'static gates::Gate {
    &gates::gate_for("POST", "workspaces/<slug>/workspace-themes/")
        .expect("theme create gate")
        .gate
}

fn gate_for_theme_detail(method: &str) -> &'static gates::Gate {
    &gates::gate_for(method, "workspaces/<slug>/workspace-themes/<pk>/")
        .expect("theme detail gate")
        .gate
}

fn gate_for_export() -> &'static gates::Gate {
    &gates::gate_for("POST", "workspaces/<slug>/user-activity/<user_id>/export/")
        .expect("export gate")
        .gate
}

// ---------------------------------------------------------------------------
// Shared request plumbing (pilot-2 / D-27 / D-28 precedent)
// ---------------------------------------------------------------------------

pub(crate) type HandlerResult = Result<Response, Denial>;

/// `request.user` from the Django session: missing session, missing key,
/// or a non-UUID id is anonymous → 401.
pub(crate) fn actor_user_id(
    extension: Option<axum::Extension<crate::middleware::SessionHandle>>,
) -> Result<uuid::Uuid, Denial> {
    let handle = extension.ok_or(Denial::Unauthorized)?.0;
    let mut session = handle.snapshot();
    session
        .get("_auth_user_id")
        .and_then(|value| value.as_str())
        .and_then(|raw| raw.parse::<uuid::Uuid>().ok())
        .ok_or(Denial::Unauthorized)
}

pub(crate) fn pool_of(state: &AppState) -> Result<sqlx::PgPool, Denial> {
    state
        .pools()
        .map(|pools| pools.primary().clone())
        .ok_or(Denial::ServerError)
}

/// The SeaORM connection over a pool (a wrapper; no I/O).
fn orm(pool: &sqlx::PgPool) -> sea_orm::DatabaseConnection {
    opendash_db::pool::sea_orm_connection(pool)
}

/// `request.user.user_timezone` (`TimezoneMixin`): unknown zones 500
/// through the same branch Django's `zoneinfo` activation raises into.
pub(crate) async fn actor_timezone(
    pool: &sqlx::PgPool,
    user_id: &uuid::Uuid,
) -> Result<Tz, Denial> {
    let name: Option<String> = users::Entity::find()
        .select_only()
        .column(users::Column::UserTimezone)
        .filter(users::Column::Id.eq(*user_id))
        .into_tuple()
        .one(&orm(pool))
        .await
        .map_err(|_| Denial::ServerError)?;
    let name = name.ok_or(Denial::ServerError)?;
    name.parse().map_err(|_| Denial::ServerError)
}

/// Best-effort deferred publish of a `.delay(...)` call (handlers
/// precedent): enqueue failures never change the response.
pub(crate) async fn enqueue_task(
    pool: &sqlx::PgPool,
    task: &str,
    args: Vec<Value>,
    kwargs: Map<String, Value>,
) {
    let message = opendash_jobs::TaskMessage::new(task, args, kwargs);
    let job = opendash_jobs::queue::NewJob::new(
        message.task.clone(),
        Value::Array(message.args.clone()),
        Value::Object(message.kwargs.clone()),
    );
    if let Err(error) = opendash_jobs::queue::enqueue(pool, &job).await {
        tracing::warn!(%error, task, "task enqueue failed; response stands");
    }
}

/// Badly-formed UUIDs in paths render the `ValidationError` branch
/// (`app/views/base.py:126-130`): 400 `{"error": "Please provide valid
/// detail"}` (D-28 precedent for `<uuid:>` path params).
pub(crate) const INVALID_DETAIL_MSG: &str = "Please provide valid detail";

/// Parse a `<uuid:...>` path segment the way Django's converter routes it:
/// only the canonical lowercase hyphenated spelling reaches the view;
/// anything else is the resolver 404 before auth (`UUIDConverter`
/// matches `[0-9a-f]{8}-…` lowercase-only, PIDASHCONV-1713).
pub(crate) fn parse_uuid_path(raw: &str) -> Result<uuid::Uuid, Denial> {
    match crate::uuid_path::classify_uuid_segment(raw) {
        crate::uuid_path::UuidSegment::Canonical(id) => Ok(id),
        crate::uuid_path::UuidSegment::NonCanonical | crate::uuid_path::UuidSegment::Garbage => {
            Err(Denial::PageNotFound)
        }
    }
}

/// The authenticated 403 of the `permission_classes` entries
/// (`APIView.permission_denied` with `message=None`): no `Denial`
/// variant renders it, so handlers answer it directly.
pub(crate) fn class_denied_response() -> Response {
    json_response(StatusCode::FORBIDDEN, gates::CLASS_DENIED_BODY.to_owned())
}

/// Map one gate outcome onto the wire: `Allow` runs the body, anything
/// else answers the exact denial bytes.
#[allow(clippy::result_large_err)]
pub(crate) fn apply_outcome(outcome: gates::GateOutcome) -> Result<(), Response> {
    match outcome {
        gates::GateOutcome::Allow => Ok(()),
        gates::GateOutcome::Deny => Err(Denial::Forbidden.into_response()),
        gates::GateOutcome::DenyClass => Err(class_denied_response()),
        gates::GateOutcome::MissingSlug => Err(json_response(
            StatusCode::BAD_REQUEST,
            gates::MISSING_KEY_BODY.to_owned(),
        )),
        gates::GateOutcome::Unauthenticated => Err(Denial::Unauthorized.into_response()),
    }
}

/// The caller's live membership role for one slug, plus whether any
/// (active or not) Admin row exists: the exact `(user, slug)` facts the
/// Python gates read — the workspace join is deliberately unscoped
/// (Django never scopes join tables), the member rows are live-scoped,
/// and the unfiltered Admin check drops `is_active` (the Owner
/// omission, ported even though no gate on these routes reads it).
fn membership_role_scalar(slug: &str, user_id: uuid::Uuid) -> SimpleExpr {
    let wm = Alias::new("wm");
    let w = Alias::new("w");
    let stmt = SqlQuery::select()
        .column((wm.clone(), workspace_members::Column::Role))
        .from_as(workspace_members::Entity, wm.clone())
        .join_as(
            JoinType::InnerJoin,
            workspaces::Entity,
            w.clone(),
            Expr::col((w.clone(), workspaces::Column::Id))
                .equals((wm.clone(), workspace_members::Column::WorkspaceId)),
        )
        .and_where(Expr::col((w.clone(), workspaces::Column::Slug)).eq(slug))
        .and_where(Expr::col((wm.clone(), workspace_members::Column::MemberId)).eq(user_id))
        .and_where(Expr::col((wm.clone(), workspace_members::Column::IsActive)).eq(true))
        .and_where(Expr::col((wm.clone(), workspace_members::Column::DeletedAt)).is_null())
        .to_owned();
    SimpleExpr::SubQuery(None, Box::new(stmt.into_sub_query_statement()))
}

fn membership_admin_exists(slug: &str, user_id: uuid::Uuid) -> SimpleExpr {
    let wm = Alias::new("wm");
    let w = Alias::new("w");
    let stmt = SqlQuery::select()
        .expr(Expr::val(1))
        .from_as(workspace_members::Entity, wm.clone())
        .join_as(
            JoinType::InnerJoin,
            workspaces::Entity,
            w.clone(),
            Expr::col((w.clone(), workspaces::Column::Id))
                .equals((wm.clone(), workspace_members::Column::WorkspaceId)),
        )
        .and_where(Expr::col((w.clone(), workspaces::Column::Slug)).eq(slug))
        .and_where(Expr::col((wm.clone(), workspace_members::Column::MemberId)).eq(user_id))
        .and_where(Expr::col((wm.clone(), workspace_members::Column::Role)).eq(20i16))
        .and_where(Expr::col((wm.clone(), workspace_members::Column::DeletedAt)).is_null())
        .limit(1)
        .to_owned();
    Expr::exists(stmt)
}

#[derive(Debug, FromQueryResult)]
struct MembershipFactsRow {
    role: Option<i16>,
    admin_unfiltered: bool,
}

async fn membership_facts(
    pool: &sqlx::PgPool,
    slug: &str,
    user_id: &uuid::Uuid,
) -> Result<(Option<i32>, bool), Denial> {
    let db = orm(pool);
    let outer = SqlQuery::select()
        .expr_as(membership_role_scalar(slug, *user_id), Alias::new("role"))
        .expr_as(
            membership_admin_exists(slug, *user_id),
            Alias::new("admin_unfiltered"),
        )
        .to_owned();
    let row = db
        .query_one(DbBackend::Postgres.build(&outer))
        .await
        .map_err(|_| Denial::ServerError)?;
    let Some(row) = row else {
        return Ok((None, false));
    };
    let decoded =
        MembershipFactsRow::from_query_result(&row, "").map_err(|_| Denial::ServerError)?;
    Ok((decoded.role.map(i32::from), decoded.admin_unfiltered))
}

fn allow_facts_for(slug: &str, role: Option<i32>, allowed: &[i32]) -> AllowFacts {
    AllowFacts {
        workspace: WorkspaceId::from(slug),
        authenticated: true,
        is_workspace_member: role.is_some(),
        has_allowed_workspace_role: role.map(|role| allowed.contains(&role)).unwrap_or(false),
        is_creator: false,
        has_allowed_project_role: false,
        is_project_member: false,
        is_workspace_admin: role == Some(ROLE_ADMIN),
    }
}

fn class_facts_for(slug: &str, role: Option<i32>, admin_unfiltered: bool) -> WorkspaceFacts {
    WorkspaceFacts {
        workspace: WorkspaceId::from(slug),
        authenticated: true,
        has_admin_or_member_role: role
            .map(|role| role == ROLE_ADMIN || role == ROLE_MEMBER)
            .unwrap_or(false),
        has_admin_role: role == Some(ROLE_ADMIN),
        is_member: role.is_some(),
        is_admin_unfiltered: admin_unfiltered,
    }
}

/// Run `WorkSpaceBasePermission` for one method (W02 create, W03
/// retrieve/update): anonymous already 401'd.
#[allow(clippy::result_large_err)]
async fn check_class_base(
    pool: &sqlx::PgPool,
    slug: Option<&str>,
    user_id: &uuid::Uuid,
    method: &str,
) -> Result<(), Response> {
    let scope = gates::tenant_context(slug.unwrap_or_default());
    let facts = match slug {
        Some(slug) => {
            let (role, admin_unfiltered) = membership_facts(pool, slug, user_id)
                .await
                .map_err(|denial| denial.into_response())?;
            class_facts_for(slug, role, admin_unfiltered)
        }
        None => class_facts_for("", None, false),
    };
    apply_outcome(gates::decide_class_base(method, &scope, &facts))
}

/// Run the composed PATCH/DELETE gates on `workspaces/<slug>/`
/// (class step, then the ADMIN decorator).
#[allow(clippy::result_large_err)]
async fn check_base_then_allow(
    pool: &sqlx::PgPool,
    slug: &str,
    user_id: &uuid::Uuid,
    method: &str,
) -> Result<(), Response> {
    let (role, admin_unfiltered) = membership_facts(pool, slug, user_id)
        .await
        .map_err(|denial| denial.into_response())?;
    let scope = gates::tenant_context(slug);
    let allow = allow_facts_for(slug, role, &[ROLE_ADMIN]);
    let class = class_facts_for(slug, role, admin_unfiltered);
    apply_outcome(gates::decide_base_then_allow(
        method, &scope, &allow, &class,
    ))
}

/// Run `WorkSpaceAdminPermission` (themes, every method).
#[allow(clippy::result_large_err)]
async fn check_class_admin(
    pool: &sqlx::PgPool,
    slug: &str,
    user_id: &uuid::Uuid,
) -> Result<(), Response> {
    let (role, admin_unfiltered) = membership_facts(pool, slug, user_id)
        .await
        .map_err(|denial| denial.into_response())?;
    let scope = gates::tenant_context(slug);
    let facts = class_facts_for(slug, role, admin_unfiltered);
    apply_outcome(gates::decide_class_admin(&scope, &facts))
}

/// Run `WorkspaceEntityPermission` (export POST: a write).
#[allow(clippy::result_large_err)]
async fn check_class_entity(
    pool: &sqlx::PgPool,
    slug: &str,
    user_id: &uuid::Uuid,
    method: &str,
) -> Result<(), Response> {
    let (role, admin_unfiltered) = membership_facts(pool, slug, user_id)
        .await
        .map_err(|denial| denial.into_response())?;
    let scope = gates::tenant_context(slug);
    let facts = class_facts_for(slug, role, admin_unfiltered);
    apply_outcome(gates::decide_class_entity(method, &scope, &facts))
}

// ---------------------------------------------------------------------------
// Body negotiation (`Request._load_stream` + `_parse` + `select_parser`)
// ---------------------------------------------------------------------------

/// Django's upload caps (`settings/common.py` sets none, so the Django
/// defaults rule): past them the parsers raise into the generic 500.
const MAX_FORM_FIELDS: usize = 1000;
const MAX_FORM_FILES: usize = 1000;

/// One negotiated request body: decoded JSON, or form/multipart texts
/// with file presence per key (DRF merges files into `request.data`,
/// file-wins per key).
#[derive(Debug)]
pub(crate) struct InputBody {
    /// True for urlencoded/multipart (HTML-input blank + JSONString rules).
    pub is_html: bool,
    /// Last-wins values: the JSON object, or form texts (present-`''`
    /// kept unless the route spec skips the key).
    pub map: Map<String, Value>,
    /// Multipart keys carrying uploads (last filename wins): presence
    /// plus the name (some messages render it).
    pub files: BTreeMap<String, String>,
    /// The whole non-object JSON value (`null`, list, scalar) for the
    /// top-level arms. Stored separately (never as a map entry) so a
    /// genuine object containing an `""` key still validates as one.
    pub scalar: Option<Value>,
}

impl InputBody {
    fn json(value: Value) -> Self {
        match value {
            Value::Object(map) => Self {
                is_html: false,
                map,
                files: BTreeMap::new(),
                scalar: None,
            },
            other => Self {
                is_html: false,
                map: Map::new(),
                files: BTreeMap::new(),
                scalar: Some(other),
            },
        }
    }

    /// Whether the JSON body decoded to an object (non-objects take the
    /// `non_field_errors` / manual-`.get` arms, never field validation).
    fn json_is_object(&self) -> bool {
        !self.is_html && self.scalar.is_none()
    }

    /// The whole non-object JSON value (`null`, list, scalar) for the
    /// top-level arms. Only called when `json_is_object` is false.
    fn json_scalar(&self) -> &Value {
        self.scalar.as_ref().expect("non-object body")
    }

    /// DRF `request.data.get(key)`: the file wins when the key carries
    /// one, else the last text value, else missing.
    pub fn get(&self, key: &str) -> InputValue<'_> {
        if let Some(name) = self.files.get(key) {
            return InputValue::File(name);
        }
        match self.map.get(key) {
            Some(value) => InputValue::Value(value),
            None => InputValue::Missing,
        }
    }
}

/// One field lookup: missing, a JSON/form value, or a winning upload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum InputValue<'a> {
    Missing,
    Value(&'a Value),
    File(&'a str),
}

/// Negotiate + parse the request body. Empty bytes decode to `{}` whatever
/// the content type is; a missing/unknown content type with a body 415s;
/// JSON (exact `application/json`, `*/*`, `application/*`) parses with the
/// charset applied; urlencoded and multipart forms parse last-wins.
/// `skip_blank` names the scalar fields where a present-but-empty form
/// value behaves as absent (`Field.get_value`: not required, no
/// `allow_blank`, no `allow_null`).
#[allow(clippy::result_large_err)]
pub(crate) fn negotiate_body(
    headers: &HeaderMap,
    bytes: &[u8],
    skip_blank: &[&str],
) -> Result<InputBody, Response> {
    if bytes.is_empty() {
        return Ok(InputBody {
            is_html: false,
            map: Map::new(),
            files: BTreeMap::new(),
            scalar: None,
        });
    }
    let content_type: String = headers
        .get(header::CONTENT_TYPE)
        .map(|value| value.as_bytes().iter().map(|byte| *byte as char).collect())
        .unwrap_or_default();
    if content_type.is_empty() {
        return Err(unsupported_media_type(""));
    }
    let (base, params) = split_content_type(&content_type);
    if base_matches_json(&base) {
        let text = decode_json_bytes(bytes, params.get("charset").map(String::as_str))
            .map_err(map_decode_error)?;
        let value: Value = serde_json::from_str(&text)
            .map_err(|error| parse_error_response(format!("JSON parse error - {error}")))?;
        return Ok(InputBody::json(value));
    }
    if base == "application/x-www-form-urlencoded" {
        let map = parse_urlencoded(bytes, skip_blank).map_err(|()| server_error_response())?;
        return Ok(InputBody {
            is_html: true,
            map,
            files: BTreeMap::new(),
            scalar: None,
        });
    }
    if base == "multipart/form-data" {
        let (map, files) = parse_multipart(
            bytes,
            params.get("boundary").map(String::as_str),
            skip_blank,
        )
        .map_err(|()| server_error_response())?;
        return Ok(InputBody {
            is_html: true,
            map,
            files,
            scalar: None,
        });
    }
    Err(unsupported_media_type(&content_type))
}

fn unsupported_media_type(content_type: &str) -> Response {
    // The content type is attacker-controlled: serde-escape it like the
    // parse-error arm (DRF's `JSONRenderer` escapes the same way).
    let message = format!("Unsupported media type \"{content_type}\" in request.");
    json_response(
        StatusCode::UNSUPPORTED_MEDIA_TYPE,
        format!(
            "{{\"detail\":{}}}",
            serde_json::to_string(&message).expect("415 string")
        ),
    )
}

fn parse_error_response(detail: String) -> Response {
    json_response(
        StatusCode::BAD_REQUEST,
        format!(
            "{{\"detail\":{}}}",
            serde_json::to_string(&detail).expect("detail string")
        ),
    )
}

fn server_error_response() -> Response {
    Denial::ServerError.into_response()
}

/// Split `type/subtype; p=v; ...` into the lowercased base and unquoted
/// params (DRF `parse_header_parameters` half).
fn split_content_type(content_type: &str) -> (String, BTreeMap<String, String>) {
    let mut parts = content_type.split(';');
    let base = parts.next().unwrap_or_default().trim().to_ascii_lowercase();
    let mut params = BTreeMap::new();
    for part in parts {
        let (key, value) = match part.split_once('=') {
            Some(pair) => pair,
            None => continue,
        };
        let key = key.trim().to_ascii_lowercase();
        let mut value = value.trim();
        if value.len() >= 2 && value.starts_with('"') && value.ends_with('"') {
            value = &value[1..value.len() - 1];
        }
        params.insert(key, value.to_owned());
    }
    (base, params)
}

/// `media_type_matches(parser, request)` for the JSON parser:
/// `application/json` exactly, or a request-side wildcard (`*/*`,
/// `application/*` — verified live by the v1 negotiation port).
fn base_matches_json(base: &str) -> bool {
    matches!(base, "application/json" | "*/*" | "application/*")
}

/// JSON stream decode: utf-8/utf8/ascii strict, latin-1 total; any other
/// charset label is a `LookupError` 500 (exotic-but-valid labels like
/// utf-16 share the arm — documented approximation).
fn decode_json_bytes(bytes: &[u8], charset: Option<&str>) -> Result<String, String> {
    let label = charset.unwrap_or("utf-8").trim().to_ascii_lowercase();
    // `charset=""` (empty param) falls back to the default in CPython.
    let label = if label.is_empty() { "utf-8" } else { &label };
    match label {
        "utf-8" | "utf8" => std::str::from_utf8(bytes)
            .map(str::to_owned)
            .map_err(|error| {
                format!("JSON parse error - 'utf-8' codec can't decode bytes: {error}")
            }),
        "ascii" => {
            if bytes.is_ascii() {
                Ok(bytes.iter().map(|byte| *byte as char).collect())
            } else {
                Err("JSON parse error - 'ascii' codec can't decode bytes".to_owned())
            }
        }
        "latin-1" | "latin1" | "iso-8859-1" | "iso8859-1" => {
            Ok(bytes.iter().map(|byte| *byte as char).collect())
        }
        _ => Err("LOOKUP_ERROR".to_owned()),
    }
}

/// Translate a decode failure: the `LookupError` arm 500s, anything else
/// is the `ParseError` 400.
fn map_decode_error(error: String) -> Response {
    if error == "LOOKUP_ERROR" {
        server_error_response()
    } else {
        parse_error_response(error)
    }
}

/// Parse urlencoded bodies last-wins (`QueryDict`): `+` is a space,
/// `%XX` decodes UTF-8 lossily, bare keys carry `''`, past
/// `DATA_UPLOAD_MAX_NUMBER_OF_FIELDS` pairs the 500 arm fires.
fn parse_urlencoded(bytes: &[u8], skip_blank: &[&str]) -> Result<Map<String, Value>, ()> {
    let text = String::from_utf8_lossy(bytes);
    let mut map = Map::new();
    let mut count = 0usize;
    for pair in text.split('&') {
        count += 1;
        if count > MAX_FORM_FIELDS {
            return Err(());
        }
        let (raw_key, raw_value) = match pair.split_once('=') {
            Some(pair) => pair,
            None => (pair, ""),
        };
        let key = unquote_plus(raw_key);
        let value = unquote_plus(raw_value);
        if value.is_empty() && skip_blank.contains(&key.as_str()) {
            map.remove(&key);
            continue;
        }
        map.insert(key, Value::String(value));
    }
    Ok(map)
}

fn unquote_plus(raw: &str) -> String {
    let mut bytes_out: Vec<u8> = Vec::with_capacity(raw.len());
    let bytes = raw.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'+' => {
                bytes_out.push(b' ');
                index += 1;
            }
            b'%' if index + 2 < bytes.len() + 1 => {
                let hex = &raw[index + 1..];
                let digits: String = hex.chars().take(2).collect();
                if digits.len() == 2 {
                    if let Ok(byte) = u8::from_str_radix(&digits, 16) {
                        bytes_out.push(byte);
                        index += 1 + digits.len();
                        continue;
                    }
                }
                bytes_out.push(b'%');
                index += 1;
            }
            byte => {
                bytes_out.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8_lossy(&bytes_out).into_owned()
}

/// Parsed multipart body: text fields plus files.
type MultipartParts = (Map<String, Value>, BTreeMap<String, String>);

/// Parse multipart fields (Django `MultiPartParser`, fields-only half):
/// text parts last-wins with the skip-blank rule, file parts record
/// presence + filename (file-wins at lookup). A missing boundary or a
/// malformed frame is the `MultiPartParserError` 500 arm.
fn parse_multipart(
    bytes: &[u8],
    boundary: Option<&str>,
    skip_blank: &[&str],
) -> Result<MultipartParts, ()> {
    let boundary = boundary.unwrap_or_default();
    if boundary.is_empty() || boundary.len() > 200 {
        return Err(());
    }
    let delimiter = format!("--{boundary}");
    let text = String::from_utf8_lossy(bytes);
    let mut map = Map::new();
    let mut files = BTreeMap::new();
    let mut field_count = 0usize;
    let mut file_count = 0usize;
    // Split on boundary lines; the preamble precedes the first one and
    // the `--` suffixed delimiter closes the body.
    let mut parts = text.split(&delimiter).peekable();
    let _preamble = parts.next().ok_or(())?;
    for part in parts {
        let part = part
            .strip_prefix("\r\n")
            .or_else(|| part.strip_prefix('\n'))
            .unwrap_or(part);
        if part.starts_with("--") {
            break;
        }
        let (raw_headers, body) = split_part(part).ok_or(())?;
        let mut name: Option<String> = None;
        let mut filename: Option<String> = None;
        for header_line in raw_headers.lines() {
            let header_line = header_line.trim_end_matches('\r');
            let Some((key, value)) = header_line.split_once(':') else {
                continue;
            };
            if !key.trim().eq_ignore_ascii_case("content-disposition") {
                continue;
            }
            for param in value.split(';').skip(1) {
                let Some((param_key, param_value)) = param.split_once('=') else {
                    continue;
                };
                let mut param_value = param_value.trim();
                if param_value.len() >= 2
                    && param_value.starts_with('"')
                    && param_value.ends_with('"')
                {
                    param_value = &param_value[1..param_value.len() - 1];
                }
                match param_key.trim().to_ascii_lowercase().as_str() {
                    "name" => name = Some(param_value.to_owned()),
                    "filename" => filename = Some(param_value.to_owned()),
                    _ => {}
                }
            }
        }
        let Some(name) = name else {
            return Err(());
        };
        if name.is_empty() {
            return Err(());
        }
        if let Some(filename) = filename {
            file_count += 1;
            if file_count > MAX_FORM_FILES {
                return Err(());
            }
            files.insert(name, filename);
        } else {
            field_count += 1;
            if field_count > MAX_FORM_FIELDS {
                return Err(());
            }
            let value = body.to_owned();
            if value.is_empty() && skip_blank.contains(&name.as_str()) {
                map.remove(&name);
                continue;
            }
            map.insert(name, Value::String(value));
        }
    }
    Ok((map, files))
}

/// Split one part into headers + body (the body keeps its bytes minus the
/// framing CRLF).
fn split_part(part: &str) -> Option<(&str, String)> {
    let (raw_headers, body) = part
        .split_once("\r\n\r\n")
        .or_else(|| part.split_once("\n\n"))?;
    let body = body
        .strip_suffix("\r\n")
        .or_else(|| body.strip_suffix('\n'))
        .unwrap_or(body);
    Some((raw_headers, body.to_owned()))
}

// ---------------------------------------------------------------------------
// Python value kernels (truthiness, len, str, strip)
// ---------------------------------------------------------------------------

/// Python truthiness over JSON values (`if not name or not slug`,
/// `if not request.data.get("date")`).
pub(crate) fn py_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => {
            if let Some(int) = number.as_i64() {
                int != 0
            } else if let Some(uint) = number.as_u64() {
                uint != 0
            } else {
                number.as_f64().map(|float| float != 0.0).unwrap_or(true)
            }
        }
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
    }
}

/// Python `len()` over JSON values: strings count code points, arrays
/// and objects count items; anything else is a `TypeError` (the 500
/// arm on the manual paths).
pub(crate) fn py_len(value: &Value) -> Option<usize> {
    match value {
        Value::String(text) => Some(text.chars().count()),
        Value::Array(items) => Some(items.len()),
        Value::Object(map) => Some(map.len()),
        _ => None,
    }
}

/// Python `str()` over JSON values (coercions, `ChoiceField` keys,
/// `company_role`, error strings).
pub(crate) fn py_str(value: &Value) -> String {
    match value {
        Value::Null => "None".to_owned(),
        Value::Bool(true) => "True".to_owned(),
        Value::Bool(false) => "False".to_owned(),
        Value::Number(number) => py_num_str(number),
        Value::String(text) => text.clone(),
        Value::Array(_) | Value::Object(_) => py_repr(value),
    }
}

/// Python `str()` over JSON numbers: integers echo decimally, floats
/// render shortest-round-trip (`repr` rules: exponent iff the decimal
/// exponent is < -4 or >= 16, signed zero-padded 2-digit exponents).
pub(crate) fn py_num_str(number: &serde_json::Number) -> String {
    if let Some(int) = number.as_i64() {
        return int.to_string();
    }
    if let Some(uint) = number.as_u64() {
        return uint.to_string();
    }
    // Beyond i64/u64. A digit-only literal is a Python `int`, and
    // `str()` echoes its exact digits, however many. Float-syntax
    // tokens (`.`, `e`, `E`) render through the `repr` path below.
    let token = number.to_string();
    let is_float = token.bytes().any(|byte| matches!(byte, b'.' | b'e' | b'E'));
    match number.as_f64() {
        Some(float) if is_float => py_float_str(float),
        // `as_f64` drops non-finite overflow spellings; a float-syntax
        // token past f64 range is ±inf for Python, a bigint keeps its
        // digits.
        Some(_) => token,
        None if is_float => {
            if token.starts_with('-') {
                "-inf".to_owned()
            } else {
                "inf".to_owned()
            }
        }
        None => token,
    }
}

pub(crate) fn py_float_str(float: f64) -> String {
    if float == 0.0 {
        if float.is_sign_negative() {
            return "-0.0".to_owned();
        }
        return "0.0".to_owned();
    }
    let debug = format!("{float:?}");
    let (mantissa, exponent) = match debug.split_once('e') {
        Some(pair) => pair,
        None => return debug,
    };
    let exponent: i32 = exponent.parse().unwrap_or(0);
    if !(-4..16).contains(&exponent) {
        let sign = if exponent < 0 { '-' } else { '+' };
        return format!("{mantissa}e{sign}{:02}", exponent.abs());
    }
    // Rust `{:?}` already expands these; normalize `-0.0`-style edges.
    if mantissa == "-0" || mantissa == "-0.0" {
        return "-0.0".to_owned();
    }
    debug
}

/// Python `repr()` over JSON values (container error strings): single
/// quotes unless the string holds one, C0/C1 escapes, `', '` item gaps.
pub(crate) fn py_repr(value: &Value) -> String {
    match value {
        Value::Null => "None".to_owned(),
        Value::Bool(true) => "True".to_owned(),
        Value::Bool(false) => "False".to_owned(),
        Value::Number(number) => py_num_str(number),
        Value::String(text) => py_repr_str(text),
        Value::Array(items) => {
            let inner: Vec<String> = items.iter().map(py_repr).collect();
            format!("[{}]", inner.join(", "))
        }
        Value::Object(map) => {
            let inner: Vec<String> = map
                .iter()
                .map(|(key, item)| format!("{}: {}", py_repr_str(key), py_repr(item)))
                .collect();
            format!("{{{}}}", inner.join(", "))
        }
    }
}

fn py_repr_str(text: &str) -> String {
    let quote = if text.contains('\'') && !text.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::with_capacity(text.len() + 2);
    out.push(quote);
    for ch in text.chars() {
        match ch {
            _ if ch == quote => {
                out.push('\\');
                out.push(ch);
            }
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            _ if (ch as u32) < 0x20 || (0x7f..0xa0).contains(&(ch as u32)) => {
                out.push_str(&format!("\\x{:02x}", ch as u32));
            }
            _ => out.push(ch),
        }
    }
    out.push(quote);
    out
}

/// Python `str.strip()` (no args): Rust `trim()` plus `\x1c-\x1f`/`\x85`
/// (stripped by CPython, not `White_Space`).
pub(crate) fn py_strip(text: &str) -> &str {
    text.trim_matches(|ch: char| ch.is_whitespace() || matches!(ch, '\u{1c}'..='\u{1f}' | '\u{85}'))
}

/// A JSON string holding `\x00` (Django's
/// `ProhibitNullCharactersValidator`). Surrogates cannot occur in Rust
/// strings, so that validator is vacuous here.
fn has_null_char(text: &str) -> bool {
    text.contains('\x00')
}

// ---------------------------------------------------------------------------
// DRF field validators (verified live against DRF 3.15)
// ---------------------------------------------------------------------------

/// Collected serializer errors in field order: `{"field": ["message"]}`.
pub(crate) type FieldErrors = Vec<(String, Vec<String>)>;

pub(crate) fn field_errors_response(errors: FieldErrors) -> Response {
    let mut map = Map::with_capacity(errors.len());
    for (field, messages) in errors {
        map.insert(
            field,
            Value::Array(messages.into_iter().map(Value::String).collect()),
        );
    }
    json_response(StatusCode::BAD_REQUEST, Value::Object(map).to_string())
}

pub(crate) fn single_field_error(field: &str, message: String) -> Response {
    field_errors_response(vec![(field.to_owned(), vec![message])])
}

/// The top-level arms for non-object JSON bodies: `null` is `No data
/// provided`, anything else names its `type().__name__`.
pub(crate) fn non_object_body_response(value: &Value) -> Response {
    if value.is_null() {
        return single_field_error("non_field_errors", "No data provided".to_owned());
    }
    let datatype = match value {
        Value::Bool(_) => "bool",
        Value::Number(number) => {
            if number.is_i64() || number.is_u64() {
                "int"
            } else {
                "float"
            }
        }
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Null | Value::Object(_) => unreachable!("non-object arm"),
    };
    single_field_error(
        "non_field_errors",
        format!("Invalid data. Expected a dictionary, but got {datatype}."),
    )
}

/// `CharField` through `to_internal_value` + blank/max-length/null-char:
/// `Required`/`Null`/`Invalid`/`Blank`/`TooLong`/`NullChar`, else the
/// trimmed value. `is_html_empty_means` handles the HTML `''` mapping
/// the caller resolved (`None` for `allow_null` fields).
pub(crate) enum CharOutcome {
    /// Missing and not required (partial update, or an optional field).
    Skip,
    /// Validated string (trimmed).
    Value(String),
    /// HTML `''` on an `allow_null` field.
    Null,
    /// Field error message.
    Error(String),
}

pub(crate) fn validate_char_field(
    input: InputValue<'_>,
    required: bool,
    allow_blank: bool,
    allow_null: bool,
    max_length: Option<usize>,
) -> CharOutcome {
    let value = match input {
        InputValue::Missing | InputValue::File(_) => {
            // Uploads fail the type check below; missing honors required.
            if matches!(input, InputValue::Missing) {
                if required {
                    return CharOutcome::Error("This field is required.".to_owned());
                }
                return CharOutcome::Skip;
            }
            return CharOutcome::Error("Not a valid string.".to_owned());
        }
        InputValue::Value(value) => value,
    };
    if value.is_null() {
        if allow_null {
            return CharOutcome::Null;
        }
        return CharOutcome::Error("This field may not be null.".to_owned());
    }
    // `run_validation` tests the empty string first (pre-trim and trim).
    if let Value::String(text) = value {
        if text.is_empty() || py_strip(text).is_empty() {
            if !allow_blank {
                return CharOutcome::Error("This field may not be blank.".to_owned());
            }
            return CharOutcome::Value(String::new());
        }
    }
    // `to_internal_value`: bools and composites fail, numerics coerce.
    let coerced = match value {
        Value::Bool(_) | Value::Array(_) | Value::Object(_) => {
            return CharOutcome::Error("Not a valid string.".to_owned());
        }
        Value::Number(number) => py_num_str(number),
        Value::String(text) => text.clone(),
        Value::Null => unreachable!("null handled above"),
    };
    let trimmed = py_strip(&coerced).to_owned();
    if let Some(max) = max_length {
        if trimmed.chars().count() > max {
            return CharOutcome::Error(format!(
                "Ensure this field has no more than {max} characters."
            ));
        }
    }
    if has_null_char(&trimmed) {
        return CharOutcome::Error("Null characters are not allowed.".to_owned());
    }
    CharOutcome::Value(trimmed)
}

/// `ChoiceField` (`timezone`, `TIMEZONE_CHOICES`): `str()` the input,
/// then membership — no trim, no blank arm.
pub(crate) fn validate_choice_field(input: InputValue<'_>, required: bool) -> CharOutcome {
    let value = match input {
        InputValue::Missing => {
            if required {
                return CharOutcome::Error("This field is required.".to_owned());
            }
            return CharOutcome::Skip;
        }
        // Uploads stringify to their name, then miss the choices.
        InputValue::File(name) => {
            return CharOutcome::Error(format!("\"{name}\" is not a valid choice."));
        }
        InputValue::Value(value) => value,
    };
    if value.is_null() {
        return CharOutcome::Error("This field may not be null.".to_owned());
    }
    let key = py_str(value);
    if PYTZ_COMMON_TIMEZONES.contains(&key.as_str()) {
        CharOutcome::Value(key)
    } else {
        CharOutcome::Error(format!("\"{key}\" is not a valid choice."))
    }
}

/// DRF `DateTimeField` input (`deleted_at`): strings parse ISO-8601
/// (naive attaches the request zone), anything else is `invalid`.
/// Returns the UTC instant, or `None` for JSON/form null. Accepted
/// gap: DST-gap naive inputs 400 here, while Django 200s them
/// (probed: `DateTimeField.run_validation("2026-03-08 02:30:00")` with
/// `America/New_York` active resolves the pre-transition offset —
/// `zoneinfo.make_aware` never raises and `valid_datetime` passes).
/// `chrono-tz` exposes no pre-transition offset, so the gap stays a
/// 400 — pinned by `datetime_inputs_attach_the_actor_zone`. Second
/// accepted gap (pathological, not chased): year-9999/0001 datetimes
/// near the `datetime` range edge — Django 400s aware inputs whose
/// `astimezone` to the request zone overflows (`overflow` arm,
/// including a year-1 positive-zone quirk that resists wall-year
/// gating) and 500s naive inputs whose `valid_datetime` UTC
/// roundtrip overflows (raw `OverflowError` through the generic arm);
/// chrono's wide range accepts all of them (all probed).
pub(crate) enum DateTimeOutcome {
    Skip,
    Value(chrono::DateTime<chrono::Utc>),
    Null,
    Error(String),
}

pub(crate) const DATETIME_INVALID_MSG: &str =
    "Datetime has wrong format. Use one of these formats instead: YYYY-MM-DDThh:mm[:ss[.uuuuuu]][+HH:MM|-HH:MM|Z].";

pub(crate) fn validate_datetime_field(
    input: InputValue<'_>,
    required: bool,
    allow_null: bool,
    zone: &Tz,
) -> DateTimeOutcome {
    let value = match input {
        InputValue::Missing => {
            if required {
                return DateTimeOutcome::Error("This field is required.".to_owned());
            }
            return DateTimeOutcome::Skip;
        }
        // Uploads are not strings: the `invalid` arm.
        InputValue::File(_) => return DateTimeOutcome::Error(DATETIME_INVALID_MSG.to_owned()),
        InputValue::Value(value) => value,
    };
    if value.is_null() {
        if allow_null {
            return DateTimeOutcome::Null;
        }
        return DateTimeOutcome::Error("This field may not be null.".to_owned());
    }
    let Value::String(text) = value else {
        return DateTimeOutcome::Error(DATETIME_INVALID_MSG.to_owned());
    };
    match parse_drf_datetime(text) {
        None => DateTimeOutcome::Error(DATETIME_INVALID_MSG.to_owned()),
        Some(ParsedDateTime::Naive(naive)) => match zone.from_local_datetime(&naive) {
            chrono::MappedLocalTime::Single(aware) => {
                DateTimeOutcome::Value(aware.with_timezone(&chrono::Utc))
            }
            chrono::MappedLocalTime::Ambiguous(first, _) => {
                DateTimeOutcome::Value(first.with_timezone(&chrono::Utc))
            }
            chrono::MappedLocalTime::None => {
                DateTimeOutcome::Error(format!("Invalid datetime for the timezone \"{zone}\"."))
            }
        },
        Some(ParsedDateTime::Aware(instant)) => DateTimeOutcome::Value(instant),
    }
}

enum ParsedDateTime {
    Naive(chrono::NaiveDateTime),
    Aware(chrono::DateTime<chrono::Utc>),
}

/// `django.utils.dateparse.parse_datetime` = 3.12 `fromisoformat`
/// first, `datetime_re` fallback second (every shape below probed,
/// Django 4.2.30): the strict arm takes padded/basic/week dates, any
/// single-char separator, 2-digit times with hour-only and fractions
/// anywhere last (unlimited digits, truncated to micros); the regex
/// arm takes extended dates (1-2 digit fields) with `[T ]HH:MM`,
/// 1-2 digit fields, fractions on seconds only (at most 12 digits),
/// optional trailing whitespace and an optional zone. Anything else —
/// or an impossible calendar — is `None`. Accepted gaps (all probed,
/// pinned by `datetime_accepted_gaps_stay_pinned`): a single trailing
/// `\n` after a zone (the regex `$` matches before it — same quirk
/// as the export-date `\n` gap), and `fromisoformat` junk tolerance
/// before the zone (a trailing colon, stray letters/digits, or
/// non-space chars after a 6+ digit fraction are skipped).
fn parse_drf_datetime(text: &str) -> Option<ParsedDateTime> {
    // DRF's `strptime(value, 'iso-8601')` fallthrough (`to_internal_value`
    // runs it when `parse_datetime` returns `None` — PIDASHCONV-773):
    // the literal matches case-insensitively and yields naive
    // 1900-01-01 (the caller attaches the request zone). Every core arm
    // below needs leading date digits, which the letter-led literal
    // never has, so checking it first is order-exact. Exact match:
    // padding fails on both sides (probed); ASCII-only (765
    // unicode-gap family).
    if text.eq_ignore_ascii_case("iso-8601") {
        let naive = chrono::NaiveDate::from_ymd_opt(1900, 1, 1)
            .and_then(|date| date.and_hms_opt(0, 0, 0))
            .expect("1900-01-01 valid");
        return Some(ParsedDateTime::Naive(naive));
    }
    // Week dates first (strict arm only: the regex needs dashes).
    if let Some(parsed) = parse_week_datetime(text) {
        return Some(parsed);
    }
    // Split the trailing zone (`Z`, `+HH`, `+HHMM`, `+HH:MM`). A sigil
    // at 11+ always starts a zone: the separator sits at 8 (basic) or
    // 10 (extended), so 9-10 hold time digits that never contain one.
    let (head, offset_secs) = split_datetime_zone(text, 11)?;
    // Cursor-parse the extended date (`YYYY-M-D`, 1-2 digit fields).
    let bytes = head.as_bytes();
    if bytes.len() < 8 || !bytes[0..4].iter().all(|byte| byte.is_ascii_digit()) || bytes[4] != b'-'
    {
        // Basic `YYYYMMDD` (+ optional strict time) instead.
        return parse_basic_datetime(head, offset_secs);
    }
    let mut cursor = 5;
    let month_start = cursor;
    let month = take_digits(head, &mut cursor, 2)?;
    let month_len = cursor - month_start;
    if head.as_bytes().get(cursor) != Some(&b'-') {
        return None;
    }
    cursor += 1;
    let day_start = cursor;
    let day = take_digits(head, &mut cursor, 2)?;
    let day_len = cursor - day_start;
    let year: i32 = head[0..4].parse().ok()?;
    // `datetime` caps years at 1-9999 (the constructor rejects 0);
    // chrono would accept it.
    if !(1..=9999).contains(&year) {
        return None;
    }
    let date = chrono::NaiveDate::from_ymd_opt(year, month, day)?;
    let padded = month_len == 2 && day_len == 2;
    if cursor == head.len() {
        // Date-only means midnight — padded only (`fromisoformat`
        // rejects non-padded; the regex needs a time), and never with
        // a zone (`Z`-after-date 400s).
        if !padded || offset_secs.is_some() {
            return None;
        }
        return Some(attach_offset(date.and_hms_opt(0, 0, 0)?, offset_secs));
    }
    // Any single char separates date and time (`T`, space, `+`, `X`, ...):
    // a `±HH:MM` tail after the date is separator + naive time, not a
    // zone (`2026-09-24+05:00` is naive 05:00, probed).
    let separator = head[cursor..].chars().next()?;
    let time_part = &head[cursor + separator.len_utf8()..];
    if time_part.is_empty() {
        return None;
    }
    if !padded && !matches!(separator, 'T' | ' ') {
        // Non-padded dates only parse via the regex fallback, which
        // needs `[T ]`.
        return None;
    }
    // Trailing whitespace is a regex-arm shape (`\s*(tz)?$`): it is only
    // valid after `[T ]`, and it forces the regex arm (a stripped
    // hour-only or fraction still 400s).
    let mut time_core = time_part;
    let mut had_ws = false;
    if matches!(separator, 'T' | ' ') {
        // Python `\s` (not Rust's narrower `is_whitespace`, which drops
        // `\x1c`-`\x1f`): space, ASCII controls, NEL, NBSP, all Zs.
        let stripped = time_part
            .trim_end_matches(|ch: char| ch.is_whitespace() || matches!(ch, '\u{1c}'..='\u{1f}'));
        had_ws = stripped.len() != time_part.len();
        if stripped.is_empty() {
            return None;
        }
        time_core = stripped;
    }
    let parsed = if !padded || had_ws {
        parse_hms_mode(time_core, TimeMode::Regex)
    } else {
        // Padded extended dates mix freely: `T0500` after dashes parses
        // (probed), like `T05:00` after `YYYYMMDD` on the basic path.
        parse_hms_mode(time_core, TimeMode::Union).or_else(|| parse_hms_basic(time_core))
    };
    let (hour, minute, second, micros) = parsed?;
    let naive = date.and_hms_micro_opt(hour, minute, second, micros)?;
    Some(attach_offset(naive, offset_secs))
}

/// Take 1-2 ASCII digits at the cursor (advancing past them).
fn take_digits(text: &str, cursor: &mut usize, max: usize) -> Option<u32> {
    let bytes = text.as_bytes();
    let mut end = *cursor;
    while end < bytes.len() && end - *cursor < max && bytes[end].is_ascii_digit() {
        end += 1;
    }
    if end == *cursor {
        return None;
    }
    let value = text[*cursor..end].parse().ok()?;
    *cursor = end;
    Some(value)
}

/// Basic-format datetimes (strict arm only: the regex needs dashes,
/// so no 1-digit fields and no trailing whitespace; extended times mix
/// in — `20260924T05:00` parses, probed).
fn parse_basic_datetime(head: &str, offset_secs: Option<i32>) -> Option<ParsedDateTime> {
    if head.len() < 8 || !head.bytes().take(8).all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let year: i32 = head[0..4].parse().ok()?;
    // `datetime` caps years at 1-9999 (the constructor rejects 0);
    // chrono would accept it.
    if !(1..=9999).contains(&year) {
        return None;
    }
    let date =
        chrono::NaiveDate::from_ymd_opt(year, head[4..6].parse().ok()?, head[6..8].parse().ok()?)?;
    let rest = &head[8..];
    if rest.is_empty() {
        // Date-only: never with a zone (`Z`-after-date 400s).
        if offset_secs.is_some() {
            return None;
        }
        return Some(attach_offset(date.and_hms_opt(0, 0, 0)?, offset_secs));
    }
    // A single separator char, then a strict time in either form.
    let separator = rest.chars().next()?;
    let time_part = &rest[separator.len_utf8()..];
    if time_part.is_empty() {
        return None;
    }
    let (hour, minute, second, micros) =
        parse_hms_basic(time_part).or_else(|| parse_hms_mode(time_part, TimeMode::Strict))?;
    let naive = date.and_hms_micro_opt(hour, minute, second, micros)?;
    Some(attach_offset(naive, offset_secs))
}

/// Which `parse_datetime` arm an extended time must satisfy.
#[derive(Clone, Copy, PartialEq, Eq)]
enum TimeMode {
    /// `fromisoformat` only: 2-digit fields, hour-only OK, fraction
    /// after any last component, unlimited fraction digits.
    Strict,
    /// `datetime_re` only: 1-2 digit fields, minute required, fraction
    /// on seconds only, at most 12 fraction digits.
    Regex,
    /// Either arm (padded extended dates): strict shapes take
    /// unlimited fractions, regex-only shapes cap at 12.
    Union,
}

/// A 1-2 char ASCII-digit run (Rust's int parser would also take `+`,
/// which Django's `\d` never matches).
fn is_digit_run(segment: &str, min: usize, max: usize) -> bool {
    (min..=max).contains(&segment.len()) && segment.bytes().all(|byte| byte.is_ascii_digit())
}

/// Extended time `HH[:MM[:SS]][.fraction]` (probed `parse_datetime`):
/// a fraction after hour-only or minute counts as seconds micros
/// (`T10.5` is 10:00:00.500000), hour-only needs 2 digits (`T1`
/// 400s), and 3-digit or `+`-prefixed segments 400. Range checks
/// (hour 24+, minute 60+) happen at the `and_hms_micro_opt` caller.
fn parse_hms_mode(text: &str, mode: TimeMode) -> Option<(u32, u32, u32, u32)> {
    // The fraction trails the last component, whichever it is.
    let (core, fraction) = match text.find(['.', ',']) {
        Some(dot) => (text.get(..dot)?, Some(text.get(dot + 1..)?)),
        None => (text, None),
    };
    if let Some(digits) = fraction {
        if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
    }
    let mut parts = core.split(':');
    let hour_seg = parts.next()?;
    let minute_seg = parts.next();
    let second_seg = parts.next();
    if parts.next().is_some() {
        return None;
    }
    if !is_digit_run(hour_seg, 1, 2) {
        return None;
    }
    if mode == TimeMode::Strict && hour_seg.len() != 2 {
        return None;
    }
    let mut all_two = hour_seg.len() == 2;
    let mut minute = 0;
    if let Some(seg) = minute_seg {
        if !is_digit_run(seg, 1, 2) {
            return None;
        }
        if mode == TimeMode::Strict && seg.len() != 2 {
            return None;
        }
        all_two &= seg.len() == 2;
        minute = seg.parse().ok()?;
    } else if mode == TimeMode::Regex {
        // The regex fallback requires `HH:MM`.
        return None;
    } else if hour_seg.len() != 2 {
        // Hour-only is strict-only: `fromisoformat` needs `HH`.
        return None;
    }
    let mut second = 0;
    if let Some(seg) = second_seg {
        if !is_digit_run(seg, 1, 2) {
            return None;
        }
        if mode == TimeMode::Strict && seg.len() != 2 {
            return None;
        }
        all_two &= seg.len() == 2;
        second = seg.parse().ok()?;
    } else if fraction.is_some() && mode == TimeMode::Regex {
        // The regex only fractions seconds.
        return None;
    }
    if mode == TimeMode::Union {
        // Strict accepts everything above; the regex arm needs `HH:MM`
        // with fractions on seconds only (`T1:00.5` and `T10:0.5` 400).
        let regex_ok = minute_seg.is_some() && (fraction.is_none() || second_seg.is_some());
        if !regex_ok && !all_two {
            return None;
        }
    }
    let micros = match fraction {
        None => 0,
        Some(digits) => {
            // Strict (`fromisoformat`) truncates any length; the regex
            // fallback caps at 12 (`\d{1,6}\d{0,6}` in `dateparse.py`).
            let strict_shape = mode != TimeMode::Regex && all_two;
            if !strict_shape && digits.len() > 12 {
                return None;
            }
            let mut padded = digits.to_owned();
            padded.truncate(6);
            while padded.len() < 6 {
                padded.push('0');
            }
            padded.parse().ok()?
        }
    };
    let hour: u32 = hour_seg.parse().ok()?;
    Some((hour, minute, second, micros))
}

/// Basic time `HH[MM[SS]][.fraction]` (`fromisoformat` strict:
/// 2-digit hour-only, fixed widths, fractions truncated; `+`-prefixed
/// or 1-digit heads 400, probed).
fn parse_hms_basic(text: &str) -> Option<(u32, u32, u32, u32)> {
    let (head, fraction) = match text.find(['.', ',']) {
        Some(dot) => (text.get(..dot)?, Some(text.get(dot + 1..)?)),
        None => (text, None),
    };
    if head.len() != 2 && head.len() != 4 && head.len() != 6 {
        return None;
    }
    if !head.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let hour: u32 = head.get(0..2)?.parse().ok()?;
    let minute: u32 = if head.len() >= 4 {
        head.get(2..4)?.parse().ok()?
    } else {
        0
    };
    let second: u32 = if head.len() == 6 {
        head.get(4..6)?.parse().ok()?
    } else {
        0
    };
    let micros = match fraction {
        None => 0,
        Some(digits) => {
            if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
                return None;
            }
            let mut padded = digits.to_owned();
            padded.truncate(6);
            while padded.len() < 6 {
                padded.push('0');
            }
            padded.parse().ok()?
        }
    };
    Some((hour, minute, second, micros))
}

/// Split an ISO week date prefix (`YYYY-Www-D`, `YYYYWwwD`,
/// `YYYY-Www`, `YYYYWww`) from its remainder: strict uppercase `W`,
/// 2-digit week, day `1-7` (absent means Monday), year `1-9999`, no
/// mixed forms (`2026-W011` and `2026W01-1` 400, probed). The
/// remainder (separator + time, zone, or junk) is left unvalidated
/// for the caller. Greedy day first; the datetime path backtracks to
/// no-day below (the export path never backtracks: its remainder
/// must be empty).
fn split_week_date(text: &str) -> Option<(chrono::NaiveDate, &str)> {
    split_week_date_inner(text, true)
}

/// No-day re-read for backtracking: same week, Monday, the day chars
/// (if any) left in the remainder for separator + time duty.
fn split_week_date_noday(text: &str) -> Option<(chrono::NaiveDate, &str)> {
    split_week_date_inner(text, false)
}

fn split_week_date_inner(text: &str, greedy_day: bool) -> Option<(chrono::NaiveDate, &str)> {
    let bytes = text.as_bytes();
    if bytes.len() < 7 || !bytes[0..4].iter().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let year: i32 = text.get(0..4)?.parse().ok()?;
    if !(1..=9999).contains(&year) {
        return None;
    }
    // Dashed (`-Www`) or basic (`Www`) — the day form must match.
    let dashed = bytes[4] == b'-';
    let (week_text, after_week) = if dashed {
        if bytes.get(5) != Some(&b'W') {
            return None;
        }
        (text.get(6..8)?, text.get(8..)?)
    } else if bytes[4] == b'W' {
        (text.get(5..7)?, text.get(7..)?)
    } else {
        return None;
    };
    if week_text.len() != 2 || !week_text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let week: u32 = week_text.parse().ok()?;
    // Day: `-D` (dashed) or bare `D` (basic); absent means Monday.
    // Anything else starts the remainder (a separator, a zone, junk).
    let (weekday, rest) = if !greedy_day {
        (1, after_week)
    } else if dashed {
        match after_week.as_bytes().first() {
            Some(b'-') => {
                let weekday: u32 = after_week.get(1..2)?.parse().ok()?;
                (weekday, after_week.get(2..)?)
            }
            _ => (1, after_week),
        }
    } else {
        match after_week.as_bytes().first() {
            Some(b'0'..=b'9') => {
                let weekday: u32 = after_week.get(0..1)?.parse().ok()?;
                (weekday, after_week.get(1..)?)
            }
            _ => (1, after_week),
        }
    };
    if !(1..=7).contains(&weekday) {
        return None;
    }
    let weekday = chrono::Weekday::try_from(weekday as u8 - 1).ok()?;
    let date = chrono::NaiveDate::from_isoywd_opt(year, week, weekday)?;
    // `fromisoformat` builds a `date`, which caps at year 9999: ISO
    // weeks spilling past it (`9999-W52-6/7` land in year 10000,
    // probed) 400, while chrono would accept them.
    if !(1..=9999).contains(&date.year()) {
        return None;
    }
    Some((date, rest))
}

/// `Www` week datetimes (strict arm only: the regex needs dashes, so
/// no 1-digit time fields and no trailing whitespace; basic times and
/// hour-only mix in — `2026-W01-1T100000` parses, probed). Greedy day
/// first, backtracking to no-day when the greedy rest fails
/// (`2026-W01-15:00` is Monday 15:00, but `2026-W01-5:00` is Friday
/// 00:00 — greedy wins ties, all probed).
fn parse_week_datetime(text: &str) -> Option<ParsedDateTime> {
    split_week_date(text)
        .and_then(|(date, rest)| finish_week_datetime(date, rest))
        .or_else(|| {
            split_week_date_noday(text).and_then(|(date, rest)| finish_week_datetime(date, rest))
        })
}

/// Monday midnight for bare week dates, else separator + strict time
/// with an optional zone, over a split week date.
fn finish_week_datetime(date: chrono::NaiveDate, rest: &str) -> Option<ParsedDateTime> {
    if rest.is_empty() {
        return Some(ParsedDateTime::Naive(date.and_hms_opt(0, 0, 0)?));
    }
    // The zone splits off the remainder (the separator sits at
    // rest[0], so a sigil at rest[3]+ always starts a zone tail).
    let (time_head, offset_secs) = split_datetime_zone(rest, 3)?;
    if time_head.is_empty() {
        // Bare `Z`/zone with no time (`Z`-after-date 400s).
        return None;
    }
    // Any single char separates date and time here too (`2026-W01+05:00`
    // is naive Monday 05:00, probed).
    let separator = time_head.chars().next()?;
    let time_part = &time_head[separator.len_utf8()..];
    if time_part.is_empty() {
        return None;
    }
    let (hour, minute, second, micros) =
        parse_hms_mode(time_part, TimeMode::Strict).or_else(|| parse_hms_basic(time_part))?;
    let naive = date.and_hms_micro_opt(hour, minute, second, micros)?;
    Some(attach_offset(naive, offset_secs))
}

/// Split the trailing zone designator: `Z` is UTC (lowercase `z` is
/// rejected — verified live), `±HH[:MM]` / `±HHMM` / `±HH` under 24h
/// are offsets, anything else is naive. Returns `None` when the tail
/// is a malformed offset. Only sigils at `min_sigil_pos`+ count (the
/// caller excludes its separator slot: 11 on the main path, 3 on the
/// week remainder).
/// Strip whitespace between time and zone (probed `fromisoformat`):
/// after a fraction-free time, exactly one of space, `\t\n\r`,
/// `\x0b\x0c`, `\x1c`-`\x1f` (`\x85`/NBSP/Unicode spaces and second
/// chars 400); after a fraction shorter than 6 digits, none at all
/// (`T10.5 +05:00` 400s); after 6+ fraction digits, the whole run.
/// Anything else in that slot (`X`, `:`, extra digits, `\x85` after
/// a long fraction — `fromisoformat` skips one junk char there) is a
/// documented pathological gap, not chased.
fn strip_zone_space(head: &str) -> &str {
    fn is_zone_space(ch: char) -> bool {
        matches!(
            ch,
            ' ' | '\t' | '\n' | '\r' | '\x0b' | '\x0c' | '\u{1c}'..='\u{1f}'
        )
    }
    let stripped = head.trim_end_matches(is_zone_space);
    if stripped.len() == head.len() {
        return head;
    }
    // Fraction digits immediately before the space run (if any).
    let bytes = stripped.as_bytes();
    let mut index = bytes.len();
    while index > 0 && bytes[index - 1].is_ascii_digit() {
        index -= 1;
    }
    let fraction_len = bytes.len() - index;
    let has_fraction =
        fraction_len > 0 && index > 0 && (bytes[index - 1] == b'.' || bytes[index - 1] == b',');
    if has_fraction {
        // Long fractions shed the whole run; short ones shed nothing.
        if fraction_len >= 6 {
            return stripped;
        }
        return head;
    }
    // Fraction-free: exactly one char goes (a second stays for the
    // time parsers to reject, or the regex arm to strip).
    let last = head.chars().next_back().expect("trailing space");
    &head[..head.len() - last.len_utf8()]
}

fn split_datetime_zone(text: &str, min_sigil_pos: usize) -> Option<(&str, Option<i32>)> {
    if let Some(head) = text.strip_suffix('Z') {
        // A zone tail under the `Z` (`+05:00Z`, `ZZ`) is junk in both
        // arms — but the recursion only inspects the shorter head, so
        // it always terminates.
        let (_, inner) = split_datetime_zone(head, min_sigil_pos)?;
        if inner.is_some() {
            return None;
        }
        return Some((strip_zone_space(head), Some(0)));
    }
    // A zone sigil can only follow the time (the caller guards dates).
    let bytes = text.as_bytes();
    let mut sigil_at: Option<usize> = None;
    for (index, byte) in bytes.iter().enumerate() {
        if index < min_sigil_pos {
            continue;
        }
        if *byte == b'+' || *byte == b'-' {
            sigil_at = Some(index);
        }
    }
    let Some(at) = sigil_at else {
        return Some((text, None));
    };
    let (head, tail) = text.split_at(at);
    let sign = if tail.starts_with('+') { 1 } else { -1 };
    let digits = tail[1..].replace(':', "");
    if digits.len() != 2 && digits.len() != 4 {
        return None;
    }
    if !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let hours: i32 = digits[0..2].parse().ok()?;
    let minutes: i32 = if digits.len() == 4 {
        digits[2..4].parse().ok()?
    } else {
        0
    };
    if hours > 23 || minutes > 59 {
        return None;
    }
    Some((
        strip_zone_space(head),
        Some(sign * (hours * 3600 + minutes * 60)),
    ))
}

fn attach_offset(naive: chrono::NaiveDateTime, offset_secs: Option<i32>) -> ParsedDateTime {
    match offset_secs {
        None => ParsedDateTime::Naive(naive),
        Some(offset) => {
            let instant =
                chrono::DateTime::<chrono::Utc>::from_naive_utc_and_offset(naive, chrono::Utc)
                    - chrono::TimeDelta::seconds(i64::from(offset));
            ParsedDateTime::Aware(instant)
        }
    }
}

/// `PrimaryKeyRelatedField` (`logo_asset`): `''`/missing/null first,
/// then UUID prep (curly `not a valid UUID`), then the live-row lookup
/// (`does_not_exist`). Ints ride `UUID(int)` into the lookup (too big
/// for 128 bits is `invalid`); every other shape is `invalid` with the
/// Python `str()` of the value.
pub(crate) enum PrimaryKeyOutcome {
    Skip,
    Value(Option<uuid::Uuid>),
    Error(String),
}

pub(crate) fn invalid_uuid_message(rendered: &str) -> String {
    format!("\u{201c}{rendered}\u{201d} is not a valid UUID.")
}

pub(crate) async fn validate_pk_field(
    pool: &sqlx::PgPool,
    input: InputValue<'_>,
    required: bool,
) -> Result<PrimaryKeyOutcome, Denial> {
    let value = match input {
        InputValue::Missing => {
            if required {
                return Ok(PrimaryKeyOutcome::Error(
                    "This field is required.".to_owned(),
                ));
            }
            return Ok(PrimaryKeyOutcome::Skip);
        }
        InputValue::File(name) => {
            return Ok(PrimaryKeyOutcome::Error(invalid_uuid_message(name)));
        }
        InputValue::Value(value) => value,
    };
    if value.is_null() {
        return Ok(PrimaryKeyOutcome::Value(None));
    }
    if let Value::String(text) = value {
        if text.is_empty() {
            return Ok(PrimaryKeyOutcome::Value(None));
        }
    }
    if let Value::Bool(_) = value {
        return Ok(PrimaryKeyOutcome::Error(
            "Incorrect type. Expected pk value, received bool.".to_owned(),
        ));
    }
    // UUID prep: ints ride `UUID(int)`, strings parse as hex, everything
    // else (floats, composites) is `invalid`.
    let candidate: uuid::Uuid = match value {
        Value::Number(number) => {
            if let Some(int) = number.as_i64() {
                if int < 0 {
                    return Ok(PrimaryKeyOutcome::Error(invalid_uuid_message(&py_str(
                        value,
                    ))));
                }
                uuid::Uuid::from_u128(int as u128)
            } else if let Some(uint) = number.as_u64() {
                uuid::Uuid::from_u128(u128::from(uint))
            } else {
                return Ok(PrimaryKeyOutcome::Error(invalid_uuid_message(&py_str(
                    value,
                ))));
            }
        }
        Value::String(text) => match text.parse::<uuid::Uuid>() {
            Ok(parsed) => parsed,
            Err(_) => return Ok(PrimaryKeyOutcome::Error(invalid_uuid_message(text))),
        },
        _ => {
            return Ok(PrimaryKeyOutcome::Error(invalid_uuid_message(&py_str(
                value,
            ))))
        }
    };
    // Huge ints (past u64) parse as f64, so they take the `invalid` arm
    // above exactly like `UUID(int)` overflow.
    let row: Option<uuid::Uuid> = file_assets::Entity::find_by_id(candidate)
        .filter(file_assets::Column::DeletedAt.is_null())
        .select_only()
        .column(file_assets::Column::Id)
        .into_tuple()
        .one(&orm(pool))
        .await
        .map_err(|_| Denial::ServerError)?;
    match row {
        Some(id) => Ok(PrimaryKeyOutcome::Value(Some(id))),
        None => Ok(PrimaryKeyOutcome::Error(format!(
            "Invalid pk \"{}\" - object does not exist.",
            py_pk_display(value, &candidate)
        ))),
    }
}

/// The `pk_value` rendering in `does_not_exist`: ints echo via `py_str`,
/// strings echo the pre-prep input verbatim (DRF fails with `data`, so
/// uppercase/URN spellings are never normalized).
fn py_pk_display(value: &Value, candidate: &uuid::Uuid) -> String {
    match value {
        Value::Number(_) => py_str(value),
        Value::String(text) => text.clone(),
        _ => candidate.to_string(),
    }
}

// ---------------------------------------------------------------------------
// List filters (`filter_queryset`: DjangoFilterBackend, then SearchFilter)
// ---------------------------------------------------------------------------

/// Parsed R1/R2 filters: ANDed LIKE patterns plus an optional owner id.
pub(crate) struct ListFilters {
    pub search_patterns: Vec<String>,
    pub owner_id: Option<uuid::Uuid>,
}

/// Parse `?owner=` (ModelChoice: unknown users 400 with `invalid_choice`,
/// malformed UUIDs 400 with the UUID message, empties ignored, repeats
/// last-win like `QueryDict.get`) and `?search=` (smart-split terms, ANDed).
#[allow(clippy::result_large_err)]
pub(crate) async fn parse_list_filters(
    pool: &sqlx::PgPool,
    query: &QueryMap,
) -> Result<ListFilters, Response> {
    let mut owner_id: Option<uuid::Uuid> = None;
    if let Some(raw) = query_last(query, "owner") {
        if !raw.is_empty() {
            match raw.parse::<uuid::Uuid>() {
                Ok(parsed) => {
                    let exists: Option<uuid::Uuid> = users::Entity::find_by_id(parsed)
                        .select_only()
                        .column(users::Column::Id)
                        .into_tuple()
                        .one(&orm(pool))
                        .await
                        .map_err(|_| Denial::ServerError.into_response())?;
                    if exists.is_none() {
                        return Err(single_field_error(
                            "owner",
                            "Select a valid choice. That choice is not one of the available choices."
                                .to_owned(),
                        ));
                    }
                    owner_id = Some(parsed);
                }
                Err(_) => {
                    return Err(single_field_error("owner", invalid_uuid_message(&raw)));
                }
            }
        }
    }
    let mut search_patterns = Vec::new();
    if let Some(raw) = query_last(query, "search") {
        for term in search_terms(&raw)? {
            search_patterns.push(format!("%{}%", escape_like(&term)));
        }
    }
    Ok(ListFilters {
        search_patterns,
        owner_id,
    })
}

/// `SearchFilter.get_search_terms`: the raw value runs through
/// `CharField.run_validation` first, whose
/// `ProhibitNullCharactersValidator` rejects NULs before `smart_split`
/// ever runs (probed: 400 with the bare message list); survivors
/// split on commas with quotes grouping (`search_smart_split`).
#[allow(clippy::result_large_err)]
pub(crate) fn search_terms(raw: &str) -> Result<Vec<String>, Response> {
    if raw.contains('\x00') {
        return Err(json_response(
            StatusCode::BAD_REQUEST,
            r#"["Null characters are not allowed."]"#.to_owned(),
        ));
    }
    let mut terms = Vec::new();
    for bit in django_smart_split(raw) {
        let stripped = bit.trim_matches(',').trim();
        if stripped.is_empty() {
            continue;
        }
        let mut chars = stripped.chars();
        let first = chars.next().expect("non-empty term");
        if (first == '"' || first == '\'') && stripped.ends_with(first) {
            terms.push(unescape_string_literal(stripped));
        } else {
            for piece in stripped.split(',') {
                let piece = piece.trim();
                if !piece.is_empty() {
                    terms.push(piece.to_owned());
                }
            }
        }
    }
    Ok(terms)
}

/// Django `smart_split`: whitespace splits, quoted phrases (either
/// quote, backslash escapes) stay whole; an unterminated quote degrades
/// to a bare `\S+` run.
pub(crate) fn django_smart_split(text: &str) -> Vec<String> {
    fn is_split_ws(ch: char) -> bool {
        ch.is_whitespace() || matches!(ch, '\u{1c}'..='\u{1f}' | '\u{85}')
    }
    let chars: Vec<char> = text.chars().collect();
    let mut bits = Vec::new();
    let mut index = 0;
    while index < chars.len() {
        while index < chars.len() && is_split_ws(chars[index]) {
            index += 1;
        }
        if index >= chars.len() {
            break;
        }
        let start = index;
        let mut cursor = index;
        let mut saw_quoted = false;
        // First alternative: bare runs punctuated by quoted groups.
        loop {
            while cursor < chars.len()
                && !is_split_ws(chars[cursor])
                && chars[cursor] != '"'
                && chars[cursor] != '\''
            {
                cursor += 1;
            }
            if cursor < chars.len() && (chars[cursor] == '"' || chars[cursor] == '\'') {
                let quote = chars[cursor];
                cursor += 1;
                let mut closed = false;
                while cursor < chars.len() {
                    if chars[cursor] == '\\' {
                        cursor += 2;
                        continue;
                    }
                    if chars[cursor] == quote {
                        cursor += 1;
                        closed = true;
                        break;
                    }
                    cursor += 1;
                }
                if !closed {
                    cursor = start;
                    break;
                }
                saw_quoted = true;
                continue;
            }
            break;
        }
        if saw_quoted {
            bits.push(chars[start..cursor].iter().collect());
        } else {
            // Bare `\S+` run (also the unterminated-quote fallback).
            while cursor < chars.len() && !is_split_ws(chars[cursor]) {
                cursor += 1;
            }
            bits.push(chars[start..cursor].iter().collect());
        }
        index = cursor;
    }
    bits
}

/// Django `unescape_string_literal`: strip the quotes, unescape
/// quote-backslashes, then double backslashes.
pub(crate) fn unescape_string_literal(term: &str) -> String {
    if term.len() < 2 {
        return String::new();
    }
    let quote = term.chars().next().expect("quoted term");
    let inner = &term[quote.len_utf8()..term.len() - quote.len_utf8()];
    let escaped_quote = format!("\\{quote}");
    inner
        .replace(&escaped_quote, &quote.to_string())
        .replace("\\\\", "\\")
}

/// `connection.ops.prep_for_like_query`: backslash first, then `%`/`_`.
pub(crate) fn escape_like(term: &str) -> String {
    let mut out = String::with_capacity(term.len());
    for ch in term.chars() {
        if matches!(ch, '\\' | '%' | '_') {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

// ---------------------------------------------------------------------------
// Workspace rows + SeaORM selects (R1/R2)
// ---------------------------------------------------------------------------

/// The outer row's `workspaces.id`, the correlation key of the
/// `total_members`/`role` annotations.
fn outer_workspace_id() -> SimpleExpr {
    Expr::col((workspaces::Entity, workspaces::Column::Id)).into()
}

fn scalar_subquery(stmt: SelectStatement) -> SimpleExpr {
    SimpleExpr::SubQuery(None, Box::new(stmt.into_sub_query_statement()))
}

/// `total_members` count subquery (`base.py:66-71`): live, active,
/// non-bot members of the outer workspace. No `GROUP BY`, so zero
/// members is `0`, never `NULL`.
fn workspace_member_count_expr() -> SimpleExpr {
    let wm = Alias::new("wm");
    let m = Alias::new("m");
    let stmt = SqlQuery::select()
        .expr(Func::count(Expr::col((
            wm.clone(),
            workspace_members::Column::Id,
        ))))
        .from_as(workspace_members::Entity, wm.clone())
        .join_as(
            JoinType::InnerJoin,
            users::Entity,
            m.clone(),
            Expr::col((m.clone(), users::Column::Id))
                .equals((wm.clone(), workspace_members::Column::MemberId)),
        )
        .and_where(Expr::col((wm.clone(), workspace_members::Column::DeletedAt)).is_null())
        .and_where(Expr::col((wm.clone(), workspace_members::Column::IsActive)).eq(true))
        .and_where(Expr::col((m.clone(), users::Column::IsBot)).eq(false))
        .and_where(
            Expr::col((wm.clone(), workspace_members::Column::WorkspaceId))
                .eq(outer_workspace_id()),
        )
        .to_owned();
    scalar_subquery(stmt)
}

/// `role` scalar subquery (`base.py:218-220`): the caller's live role
/// on the outer workspace, `NULL` when they hold no live row. The dead
/// `ORDER BY created_at DESC` is ported verbatim (no `LIMIT`).
fn workspace_role_expr(user_id: uuid::Uuid) -> SimpleExpr {
    let wm2 = Alias::new("wm2");
    let stmt = SqlQuery::select()
        .column((wm2.clone(), workspace_members::Column::Role))
        .from_as(workspace_members::Entity, wm2.clone())
        .and_where(Expr::col((wm2.clone(), workspace_members::Column::DeletedAt)).is_null())
        .and_where(Expr::col((wm2.clone(), workspace_members::Column::IsActive)).eq(true))
        .and_where(Expr::col((wm2.clone(), workspace_members::Column::MemberId)).eq(user_id))
        .and_where(
            Expr::col((wm2.clone(), workspace_members::Column::WorkspaceId))
                .eq(outer_workspace_id()),
        )
        .order_by(
            (wm2.clone(), workspace_members::Column::CreatedAt),
            Order::Desc,
        )
        .to_owned();
    scalar_subquery(stmt)
}

/// `UPPER(workspaces.name::TEXT) LIKE UPPER(<pattern>)` (`SearchFilter`
/// over `search_fields = ["name"]`: Django compiles `icontains` to
/// `UPPER`-`LIKE`, not `ILIKE`).
fn search_name_expr(pattern: &str) -> SimpleExpr {
    let upper_col = Func::upper(
        Expr::col((workspaces::Entity, workspaces::Column::Name)).cast_as(Alias::new("text")),
    );
    Expr::expr(upper_col).binary(
        BinOper::Like,
        SimpleExpr::from(Func::upper(Expr::val(pattern.to_owned()))),
    )
}

/// One fetched workspace list row, decoded by name: the model plus the
/// `total_members`/`role` annotations. `role` is absent on R1 (NULL
/// `SkipField`); the `try_get(...).ok()` fallback decodes the missing
/// column to `None` exactly like the old `NULL::SMALLINT` column.
#[derive(Debug)]
struct WorkspaceListRow {
    workspace: workspaces::Model,
    total_members: Option<i64>,
    role: Option<i16>,
}

impl FromQueryResult for WorkspaceListRow {
    fn from_query_result(res: &QueryResult, pre: &str) -> Result<Self, DbErr> {
        Ok(Self {
            workspace: workspaces::Model::from_query_result(res, pre)?,
            total_members: res.try_get::<Option<i64>>(pre, "total_members")?,
            role: res.try_get::<Option<i16>>(pre, "role").ok().flatten(),
        })
    }
}

/// The R1 select (`get_queryset` + `filter_queryset`): member scope,
/// owner join, `total_members` annotation (no `role` — the `SkipField`
/// key stays absent), name order. The membership join deliberately
/// carries no `deleted_at` guard (Django never scopes join tables);
/// extra search terms AND as additional conjuncts.
fn workspace_detail_select(
    filters: &ListFilters,
    by_slug: bool,
    user_id: uuid::Uuid,
    slug: Option<&str>,
) -> sea_orm::Select<workspaces::Entity> {
    let mut select = workspaces::Entity::find();
    select = select
        .join(JoinType::InnerJoin, workspaces::Relation::Users2.def())
        .join(
            JoinType::InnerJoin,
            workspaces::Relation::WorkspaceMembers.def(),
        )
        .expr_as(workspace_member_count_expr(), "total_members")
        .filter(workspaces::Column::DeletedAt.is_null())
        .filter(workspace_members::Column::MemberId.eq(user_id))
        .filter(workspace_members::Column::IsActive.eq(true));
    for pattern in &filters.search_patterns {
        select = select.filter(search_name_expr(pattern));
    }
    if let Some(owner_id) = filters.owner_id {
        select = select.filter(workspaces::Column::OwnerId.eq(owner_id));
    }
    if by_slug {
        if let Some(slug) = slug {
            select = select.filter(workspaces::Column::Slug.eq(slug));
        }
    }
    select.order_by_asc(workspaces::Column::Name)
}

/// The R2 select (`UserWorkSpacesEndpoint.get`): member scope,
/// `role` + `total_members` annotations, `DISTINCT`, newest first.
fn my_workspaces_select(
    filters: &ListFilters,
    user_id: uuid::Uuid,
) -> sea_orm::Select<workspaces::Entity> {
    let mut select = workspaces::Entity::find();
    select = select
        .join(
            JoinType::InnerJoin,
            workspaces::Relation::WorkspaceMembers.def(),
        )
        .expr_as(workspace_member_count_expr(), "total_members")
        .expr_as(workspace_role_expr(user_id), "role")
        .filter(workspaces::Column::DeletedAt.is_null())
        .filter(workspace_members::Column::MemberId.eq(user_id))
        .filter(workspace_members::Column::IsActive.eq(true));
    for pattern in &filters.search_patterns {
        select = select.filter(search_name_expr(pattern));
    }
    if let Some(owner_id) = filters.owner_id {
        select = select.filter(workspaces::Column::OwnerId.eq(owner_id));
    }
    select
        .distinct()
        .order_by_desc(workspaces::Column::CreatedAt)
}

async fn fetch_workspace_rows(
    pool: &sqlx::PgPool,
    select: sea_orm::Select<workspaces::Entity>,
) -> Result<Vec<WorkspaceRowData>, Denial> {
    let rows = select
        .into_model::<WorkspaceListRow>()
        .all(&orm(pool))
        .await
        .map_err(|_| Denial::ServerError)?;
    Ok(rows.into_iter().map(workspace_list_row_data).collect())
}

/// One fetched workspace row with its annotations.
pub(crate) struct WorkspaceRowData {
    pub id: uuid::Uuid,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub updated_at: chrono::DateTime<chrono::Utc>,
    pub deleted_at: Option<chrono::DateTime<chrono::Utc>>,
    pub name: String,
    pub logo: Option<String>,
    pub slug: String,
    pub organization_size: Option<String>,
    pub timezone: String,
    pub background_color: String,
    pub created_by_id: Option<uuid::Uuid>,
    pub updated_by_id: Option<uuid::Uuid>,
    pub logo_asset_id: Option<uuid::Uuid>,
    pub owner_id: uuid::Uuid,
    pub total_members: Option<i64>,
    pub role: Option<i64>,
}

fn workspace_list_row_data(row: WorkspaceListRow) -> WorkspaceRowData {
    let model = row.workspace;
    WorkspaceRowData {
        id: model.id,
        created_at: model.created_at.with_timezone(&chrono::Utc),
        updated_at: model.updated_at.with_timezone(&chrono::Utc),
        deleted_at: model
            .deleted_at
            .map(|instant| instant.with_timezone(&chrono::Utc)),
        name: model.name,
        logo: model.logo,
        slug: model.slug,
        organization_size: model.organization_size,
        timezone: model.timezone,
        background_color: model.background_color,
        created_by_id: model.created_by_id,
        updated_by_id: model.updated_by_id,
        logo_asset_id: model.logo_asset_id,
        owner_id: model.owner_id,
        total_members: row.total_members,
        role: row.role.map(i64::from),
    }
}

/// Render one R1/R2 row: datetimes in the actor zone, `total_members`
/// from the annotation, `role` only when the statement annotates it
/// (R1 omits it — the key stays absent, exactly like DRF's `SkipField`).
async fn render_workspace_row(
    pool: &sqlx::PgPool,
    data: &WorkspaceRowData,
    zone: &Tz,
) -> Result<Value, Denial> {
    let logo_url = resolve_logo_url(pool, data.logo.as_deref(), data.logo_asset_id).await?;
    render_workspace_data(data, logo_url.as_deref(), zone)
}

/// Render one row from pre-resolved parts (shared by reads and the
/// create/update envelopes).
fn render_workspace_data(
    data: &WorkspaceRowData,
    logo_url: Option<&str>,
    zone: &Tz,
) -> Result<Value, Denial> {
    let id = data.id.to_string();
    let created_at = render_datetime_in(&data.created_at, zone);
    let updated_at = render_datetime_in(&data.updated_at, zone);
    let deleted_at = data
        .deleted_at
        .map(|instant| render_datetime_in(&instant, zone));
    let created_by = data.created_by_id.map(|id| id.to_string());
    let updated_by = data.updated_by_id.map(|id| id.to_string());
    let logo_asset = data.logo_asset_id.map(|id| id.to_string());
    let owner = data.owner_id.to_string();
    let row = ser_workspace::WorkspaceRow {
        id: &id,
        total_members: data.total_members.map(Some),
        logo_url,
        role: data.role.map(Some),
        created_at: &created_at,
        updated_at: &updated_at,
        deleted_at: deleted_at.as_deref(),
        name: &data.name,
        logo: data.logo.as_deref(),
        slug: &data.slug,
        organization_size: data.organization_size.as_deref(),
        timezone: &data.timezone,
        background_color: &data.background_color,
        created_by: created_by.as_deref(),
        updated_by: updated_by.as_deref(),
        logo_asset: logo_asset.as_deref(),
        owner: &owner,
    };
    let rendered = ser_workspace::workspace_to_representation(&row);
    serde_json::to_value(&rendered).map_err(|_| Denial::ServerError)
}

/// One `file_assets` scope row for logo resolution.
#[derive(Debug, FromQueryResult)]
struct AssetScopeRow {
    entity_type: Option<String>,
    workspace_id: Option<uuid::Uuid>,
    project_id: Option<uuid::Uuid>,
    issue_id: Option<uuid::Uuid>,
}

/// `logo_url`: the asset URL of `logo_asset_id` wins when set, else
/// the truthy explicit `logo`, else null (forward FK derefs use the
/// unfiltered base manager — soft-deleted assets still resolve).
async fn resolve_logo_url(
    pool: &sqlx::PgPool,
    logo: Option<&str>,
    logo_asset_id: Option<uuid::Uuid>,
) -> Result<Option<String>, Denial> {
    // `logo_url` (`db/models/workspace.py:146-154`): the asset wins when
    // set, else the truthy explicit logo, else `None` (an explicit `""`
    // is falsy, not a URL).
    let Some(asset_id) = logo_asset_id else {
        return match logo {
            Some(text) if !text.is_empty() => Ok(Some(text.to_owned())),
            _ => Ok(None),
        };
    };
    let asset: Option<AssetScopeRow> = file_assets::Entity::find_by_id(asset_id)
        .select_only()
        .columns([
            file_assets::Column::EntityType,
            file_assets::Column::WorkspaceId,
            file_assets::Column::ProjectId,
            file_assets::Column::IssueId,
        ])
        .into_model::<AssetScopeRow>()
        .one(&orm(pool))
        .await
        .map_err(|_| Denial::ServerError)?;
    let Some(asset) = asset else {
        // A dangling FK raises `DoesNotExist` into the 500 arm.
        return Err(Denial::ServerError);
    };
    let entity_type = asset.entity_type.unwrap_or_default();
    let workspace_id = asset.workspace_id;
    let project_id = asset.project_id;
    let issue_id = asset.issue_id;
    if matches!(
        entity_type.as_str(),
        "WORKSPACE_LOGO" | "USER_AVATAR" | "USER_COVER" | "PROJECT_COVER"
    ) {
        return Ok(Some(format!("/api/assets/v2/static/{asset_id}/")));
    }
    if entity_type == "ISSUE_ATTACHMENT" {
        let slug = asset_workspace_slug(pool, workspace_id).await?;
        return Ok(Some(format!(
            "/api/assets/v2/workspaces/{slug}/projects/{}/issues/{}/attachments/{asset_id}/",
            project_id
                .map(|id| id.to_string())
                .unwrap_or_else(|| "None".to_owned()),
            issue_id
                .map(|id| id.to_string())
                .unwrap_or_else(|| "None".to_owned()),
        )));
    }
    if matches!(
        entity_type.as_str(),
        "ISSUE_DESCRIPTION"
            | "COMMENT_DESCRIPTION"
            | "PAGE_DESCRIPTION"
            | "DRAFT_ISSUE_DESCRIPTION"
    ) {
        let slug = asset_workspace_slug(pool, workspace_id).await?;
        return Ok(Some(format!(
            "/api/assets/v2/workspaces/{slug}/projects/{}/{asset_id}/",
            project_id
                .map(|id| id.to_string())
                .unwrap_or_else(|| "None".to_owned()),
        )));
    }
    Ok(None)
}

/// The workspace slug behind an asset link (`workspace.slug` on a null
/// workspace is the `AttributeError` 500 arm; the lookup itself is
/// unfiltered like every forward FK deref).
async fn asset_workspace_slug(
    pool: &sqlx::PgPool,
    workspace_id: Option<uuid::Uuid>,
) -> Result<String, Denial> {
    let Some(workspace_id) = workspace_id else {
        return Err(Denial::ServerError);
    };
    let row: Option<String> = workspaces::Entity::find_by_id(workspace_id)
        .select_only()
        .column(workspaces::Column::Slug)
        .into_tuple()
        .one(&orm(pool))
        .await
        .map_err(|_| Denial::ServerError)?;
    row.ok_or(Denial::ServerError)
}

// ---------------------------------------------------------------------------
// Workspace write validation (`WorkSpaceSerializer`, field order)
// ---------------------------------------------------------------------------

/// Validated workspace input: `None` fields were absent (create applies
/// model defaults; update leaves the row alone).
#[derive(Debug)]
pub(crate) struct ValidatedWorkspace {
    pub deleted_at: Option<Option<chrono::DateTime<chrono::Utc>>>,
    pub name: Option<String>,
    pub logo: Option<Option<String>>,
    pub slug: Option<String>,
    pub organization_size: Option<Option<String>>,
    pub timezone: Option<String>,
    pub background_color: Option<String>,
    pub logo_asset_id: Option<Option<uuid::Uuid>>,
}

/// Validate one workspace write in serializer field order
/// (`deleted_at`, `name`, `logo`, `slug`, `organization_size`,
/// `timezone`, `background_color`, `logo_asset`), collecting every
/// field's first error. `exclude_id` scopes the slug `UniqueValidator`
/// (update excludes itself). HTML `''` on `deleted_at`/`logo_asset`
/// means null (`Field.get_value`); the route spec already dropped the
/// skip-blank keys.
pub(crate) async fn validate_workspace_input(
    pool: &sqlx::PgPool,
    body: &InputBody,
    zone: &Tz,
    partial: bool,
    exclude_id: Option<&uuid::Uuid>,
) -> Result<Result<ValidatedWorkspace, FieldErrors>, Denial> {
    let mut errors: FieldErrors = Vec::new();
    let required = !partial;

    let mut deleted_at = match validate_datetime_field(body.get("deleted_at"), false, true, zone) {
        DateTimeOutcome::Skip => None,
        DateTimeOutcome::Value(instant) => Some(Some(instant)),
        DateTimeOutcome::Null => Some(None),
        DateTimeOutcome::Error(message) => {
            errors.push(("deleted_at".to_owned(), vec![message]));
            None
        }
    };
    // HTML `''` on `allow_null` fields reads as null, not `invalid`.
    if body.is_html {
        if let InputValue::Value(Value::String(text)) = body.get("deleted_at") {
            if text.is_empty() {
                deleted_at = Some(None);
                errors.retain(|(field, _)| field != "deleted_at");
            }
        }
    }

    let name = match validate_char_field(body.get("name"), required, false, false, Some(80)) {
        CharOutcome::Skip => None,
        CharOutcome::Value(text) => match ser_workspace::validate_name(&text) {
            Ok(_) => Some(text),
            Err(error) => {
                errors.push(("name".to_owned(), vec![error.to_string()]));
                None
            }
        },
        CharOutcome::Null => {
            errors.push((
                "name".to_owned(),
                vec!["This field may not be null.".to_owned()],
            ));
            None
        }
        CharOutcome::Error(message) => {
            errors.push(("name".to_owned(), vec![message]));
            None
        }
    };

    let logo = match validate_char_field(body.get("logo"), false, true, true, None) {
        CharOutcome::Skip => None,
        CharOutcome::Value(text) => Some(Some(text)),
        CharOutcome::Null => Some(None),
        CharOutcome::Error(message) => {
            errors.push(("logo".to_owned(), vec![message]));
            None
        }
    };

    let slug = match validate_slug_field(pool, body, required, exclude_id).await? {
        Ok(slug) => slug,
        Err(message) => {
            errors.push(("slug".to_owned(), vec![message]));
            None
        }
    };

    let organization_size =
        match validate_char_field(body.get("organization_size"), false, true, true, Some(20)) {
            CharOutcome::Skip => None,
            CharOutcome::Value(text) => Some(Some(text)),
            CharOutcome::Null => Some(None),
            CharOutcome::Error(message) => {
                errors.push(("organization_size".to_owned(), vec![message]));
                None
            }
        };

    let timezone = match validate_choice_field(body.get("timezone"), false) {
        CharOutcome::Skip => None,
        CharOutcome::Value(text) => Some(text),
        // `ChoiceField` has no null arm of its own: nulls and misses
        // both surface as errors from the single call above.
        CharOutcome::Null => {
            errors.push((
                "timezone".to_owned(),
                vec!["This field may not be null.".to_owned()],
            ));
            None
        }
        CharOutcome::Error(message) => {
            errors.push(("timezone".to_owned(), vec![message]));
            None
        }
    };

    let background_color =
        match validate_char_field(body.get("background_color"), false, false, false, Some(255)) {
            CharOutcome::Skip => None,
            CharOutcome::Value(text) => Some(text),
            CharOutcome::Null => {
                errors.push((
                    "background_color".to_owned(),
                    vec!["This field may not be null.".to_owned()],
                ));
                None
            }
            CharOutcome::Error(message) => {
                errors.push(("background_color".to_owned(), vec![message]));
                None
            }
        };

    let logo_asset_id = match validate_pk_field(pool, body.get("logo_asset"), false).await? {
        PrimaryKeyOutcome::Skip => None,
        PrimaryKeyOutcome::Value(id) => Some(id),
        PrimaryKeyOutcome::Error(message) => {
            errors.push(("logo_asset".to_owned(), vec![message]));
            None
        }
    };

    if !errors.is_empty() {
        return Ok(Err(errors));
    }
    Ok(Ok(ValidatedWorkspace {
        deleted_at,
        name,
        logo,
        slug,
        organization_size,
        timezone,
        background_color,
        logo_asset_id,
    }))
}

/// The slug pipeline in validator order: required/null/type/trim/blank,
/// then the restricted check, then the live-row `UniqueValidator`
/// (self-excluded on update), then max-length, null-char, and DRF's own
/// slug regex. The custom charset message is unreachable (DRF's regex
/// covers the same charset first — verified live), so the restricted
/// arm reuses the SER validator and the charset arm renders DRF's text.
async fn validate_slug_field(
    pool: &sqlx::PgPool,
    body: &InputBody,
    required: bool,
    exclude_id: Option<&uuid::Uuid>,
) -> Result<Result<Option<String>, String>, Denial> {
    let trimmed = match validate_char_field(body.get("slug"), required, false, false, None) {
        CharOutcome::Skip => return Ok(Ok(None)),
        CharOutcome::Value(text) => text,
        CharOutcome::Null => return Ok(Err("This field may not be null.".to_owned())),
        CharOutcome::Error(message) => return Ok(Err(message)),
    };
    if RESTRICTED_WORKSPACE_SLUGS.contains(&trimmed.as_str()) {
        return Ok(Err(ser_workspace::SlugError::Restricted.to_string()));
    }
    let mut conflict_query = workspaces::Entity::find();
    conflict_query = conflict_query
        .select_only()
        .column(workspaces::Column::Id)
        .filter(workspaces::Column::Slug.eq(trimmed.as_str()))
        .filter(workspaces::Column::DeletedAt.is_null());
    if let Some(exclude) = exclude_id {
        conflict_query = conflict_query.filter(workspaces::Column::Id.ne(*exclude));
    }
    let conflict: Option<uuid::Uuid> = conflict_query
        .into_tuple()
        .one(&orm(pool))
        .await
        .map_err(|_| Denial::ServerError)?;
    if conflict.is_some() {
        return Ok(Err("Workspace with this slug already exists.".to_owned()));
    }
    if trimmed.chars().count() > 48 {
        return Ok(Err(
            "Ensure this field has no more than 48 characters.".to_owned()
        ));
    }
    if has_null_char(&trimmed) {
        return Ok(Err("Null characters are not allowed.".to_owned()));
    }
    if !is_drf_slug(&trimmed) {
        return Ok(Err(
            "Enter a valid \"slug\" consisting of letters, numbers, underscores or hyphens."
                .to_owned(),
        ));
    }
    Ok(Ok(Some(trimmed)))
}

/// DRF `SlugField` regex `^[-a-zA-Z0-9_]+$`: the input is already
/// trimmed, so the `$`-before-newline quirk cannot trigger.
fn is_drf_slug(text: &str) -> bool {
    !text.is_empty()
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

/// `get_random_color` (`db/models/workspace.py:14-16`): `#` + six draws
/// from `string.hexdigits` (`0-9a-fA-F`, mixed case).
pub(crate) fn random_background_color() -> String {
    use rand::seq::IndexedRandom;
    const HEXDIGITS: &[u8] = b"0123456789abcdefABCDEF";
    let mut rng = rand::rng();
    let mut color = String::with_capacity(7);
    color.push('#');
    for _ in 0..6 {
        color.push(*HEXDIGITS.choose(&mut rng).expect("hexdigits") as char);
    }
    color
}

// ---------------------------------------------------------------------------
// Theme write validation (`WorkspaceThemeSerializer`, field order)
// ---------------------------------------------------------------------------

#[derive(Debug)]
pub(crate) struct ValidatedTheme {
    pub deleted_at: Option<Option<chrono::DateTime<chrono::Utc>>>,
    pub name: Option<String>,
    pub colors: Option<Value>,
}

/// Validate one theme write (`deleted_at`, `name`, `colors`):
/// `deleted_at` is forced required on create (DRF uniqueness forcing),
/// optional on partial; `colors` accepts any non-null JSON (raw), and
/// parses `JSONString` input on HTML forms.
pub(crate) fn validate_theme_input(
    body: &InputBody,
    zone: &Tz,
    partial: bool,
) -> Result<Result<ValidatedTheme, FieldErrors>, Denial> {
    let mut errors: FieldErrors = Vec::new();
    let required = !partial;

    let mut deleted_at = match validate_datetime_field(body.get("deleted_at"), required, true, zone)
    {
        DateTimeOutcome::Skip => None,
        DateTimeOutcome::Value(instant) => Some(Some(instant)),
        DateTimeOutcome::Null => Some(None),
        DateTimeOutcome::Error(message) => {
            errors.push(("deleted_at".to_owned(), vec![message]));
            None
        }
    };
    // HTML `''` on `allow_null` fields reads as null — which also
    // satisfies the forced required on create (verified live).
    if body.is_html {
        if let InputValue::Value(Value::String(text)) = body.get("deleted_at") {
            if text.is_empty() {
                deleted_at = Some(None);
                errors.retain(|(field, _)| field != "deleted_at");
            }
        }
    }

    let name = match validate_char_field(body.get("name"), required, false, false, Some(300)) {
        CharOutcome::Skip => None,
        CharOutcome::Value(text) => Some(text),
        CharOutcome::Null => {
            errors.push((
                "name".to_owned(),
                vec!["This field may not be null.".to_owned()],
            ));
            None
        }
        CharOutcome::Error(message) => {
            errors.push(("name".to_owned(), vec![message]));
            None
        }
    };

    let colors = match validate_colors_field(body) {
        Ok(colors) => colors,
        Err(ColorsFailure::Message(message)) => {
            errors.push(("colors".to_owned(), vec![message]));
            None
        }
        // `jsonb` cannot store infinities: Django's `DataError` escapes
        // into the 500 arm.
        Err(ColorsFailure::NonFinite) => return Err(Denial::ServerError),
    };

    if !errors.is_empty() {
        return Ok(Err(errors));
    }
    Ok(Ok(ValidatedTheme {
        deleted_at,
        name,
        colors,
    }))
}

enum ColorsFailure {
    Message(String),
    NonFinite,
}

/// `colors` (`JSONField`, `default=dict`): JSON bodies pass any non-null
/// value through untouched; HTML forms parse the text as JSON
/// (`JSONString`); uploads fail the `dumps` check.
fn validate_colors_field(body: &InputBody) -> Result<Option<Value>, ColorsFailure> {
    match body.get("colors") {
        InputValue::Missing => Ok(None),
        InputValue::File(_) => Err(ColorsFailure::Message(
            "Value must be valid JSON.".to_owned(),
        )),
        InputValue::Value(value) => {
            if value.is_null() {
                return Err(ColorsFailure::Message(
                    "This field may not be null.".to_owned(),
                ));
            }
            if !body.is_html {
                if !json_floats_finite(value) {
                    return Err(ColorsFailure::NonFinite);
                }
                return Ok(Some(value.clone()));
            }
            let Value::String(text) = value else {
                return Err(ColorsFailure::Message(
                    "Value must be valid JSON.".to_owned(),
                ));
            };
            match serde_json::from_str::<Value>(text) {
                Ok(parsed) => {
                    if !json_floats_finite(&parsed) {
                        return Err(ColorsFailure::NonFinite);
                    }
                    Ok(Some(parsed))
                }
                Err(_) => Err(ColorsFailure::Message(
                    "Value must be valid JSON.".to_owned(),
                )),
            }
        }
    }
}

/// Reject non-finite floats anywhere in a JSON value (unrepresentable
/// in `jsonb`; Django 500s on the `DataError`).
fn json_floats_finite(value: &Value) -> bool {
    match value {
        Value::Number(number) => number
            .as_f64()
            .map(|float| float.is_finite())
            .unwrap_or(true),
        Value::Array(items) => items.iter().all(json_floats_finite),
        Value::Object(map) => map.values().all(json_floats_finite),
        _ => true,
    }
}

// ---------------------------------------------------------------------------
// Theme rows + SeaORM selects (T1/T2)
// ---------------------------------------------------------------------------

type ThemeRowTuple = (
    uuid::Uuid,
    chrono::DateTime<chrono::Utc>,
    chrono::DateTime<chrono::Utc>,
    Option<chrono::DateTime<chrono::Utc>>,
    String,
    Value,
    Option<uuid::Uuid>,
    Option<uuid::Uuid>,
    uuid::Uuid,
    uuid::Uuid,
);

fn theme_select(
    slug: &str,
    theme_id: Option<uuid::Uuid>,
) -> sea_orm::Select<workspace_themes::Entity> {
    let mut select = workspace_themes::Entity::find();
    select = select
        .join(
            JoinType::InnerJoin,
            workspace_themes::Relation::Workspaces.def(),
        )
        .filter(workspace_themes::Column::DeletedAt.is_null())
        .filter(workspaces::Column::Slug.eq(slug));
    if let Some(theme_id) = theme_id {
        select = select.filter(workspace_themes::Column::Id.eq(theme_id));
    }
    select.order_by_desc(workspace_themes::Column::CreatedAt)
}

fn theme_model_to_tuple(model: workspace_themes::Model) -> ThemeRowTuple {
    (
        model.id,
        model.created_at.with_timezone(&chrono::Utc),
        model.updated_at.with_timezone(&chrono::Utc),
        model
            .deleted_at
            .map(|instant| instant.with_timezone(&chrono::Utc)),
        model.name,
        model.colors,
        model.created_by_id,
        model.updated_by_id,
        model.workspace_id,
        model.actor_id,
    )
}

async fn fetch_theme_rows(
    pool: &sqlx::PgPool,
    slug: &str,
    theme_id: Option<uuid::Uuid>,
) -> Result<Vec<ThemeRowTuple>, Denial> {
    let models = theme_select(slug, theme_id)
        .all(&orm(pool))
        .await
        .map_err(|_| Denial::ServerError)?;
    Ok(models.into_iter().map(theme_model_to_tuple).collect())
}

fn render_theme_row(tuple: &ThemeRowTuple, zone: &Tz) -> Result<Value, Denial> {
    let (
        id,
        created_at,
        updated_at,
        deleted_at,
        name,
        colors,
        created_by_id,
        updated_by_id,
        workspace_id,
        actor_id,
    ) = tuple;
    let id_text = id.to_string();
    let created_at_text = render_datetime_in(created_at, zone);
    let updated_at_text = render_datetime_in(updated_at, zone);
    let deleted_at_text = deleted_at.map(|instant| render_datetime_in(&instant, zone));
    let created_by_text = created_by_id.map(|id| id.to_string());
    let updated_by_text = updated_by_id.map(|id| id.to_string());
    let workspace_text = workspace_id.to_string();
    let actor_text = actor_id.to_string();
    let row = ser_invite::ThemeRow {
        id: &id_text,
        created_at: &created_at_text,
        updated_at: &updated_at_text,
        deleted_at: deleted_at_text.as_deref(),
        name,
        colors,
        created_by: created_by_text.as_deref(),
        updated_by: updated_by_text.as_deref(),
        workspace: &workspace_text,
        actor: &actor_text,
    };
    let rendered = ser_invite::theme_to_representation(&row);
    serde_json::to_value(&rendered).map_err(|_| Denial::ServerError)
}

// ---------------------------------------------------------------------------
// Export rows + CSV (R5 over SeaORM)
// ---------------------------------------------------------------------------

type ExportRowTuple = (
    String,
    String,
    String,
    Option<i32>,
    chrono::DateTime<chrono::Utc>,
    chrono::DateTime<chrono::Utc>,
    String,
    Option<String>,
    Option<String>,
    Option<String>,
);

/// One export row, decoded by name: the activity columns plus the
/// joined actor/project/issue aliases (unique output names by
/// construction).
#[derive(Debug, FromQueryResult)]
struct ExportSeaRow {
    display_name: String,
    identifier: String,
    project_name: String,
    sequence_id: Option<i32>,
    created_at: DateTimeWithTimeZone,
    updated_at: DateTimeWithTimeZone,
    verb: String,
    field: Option<String>,
    old_value: Option<String>,
    new_value: Option<String>,
}

/// The export-date predicate: `(created_at AT TIME ZONE <zone>)::date
/// = <date>` (Django `__date` under the activated actor zone).
fn export_date_expr(zone_name: &str, date: chrono::NaiveDate) -> SimpleExpr {
    let left = Expr::col((
        issue_activities::Entity,
        issue_activities::Column::CreatedAt,
    ))
    .binary(
        BinOper::Custom("AT TIME ZONE"),
        SimpleExpr::from(Expr::val(zone_name.to_owned())),
    )
    .cast_as(Alias::new("date"));
    let right = Expr::val(date.to_string()).cast_as(Alias::new("date"));
    left.eq(right)
}

/// The export select (R5): actor/project/members/workspace `INNER`,
/// issue `LEFT OUTER` (nullable, unconstrained). No `deleted_at`
/// guard on any joined table; `[:10000]` cap, model-default order.
fn export_select(
    slug: &str,
    requester: uuid::Uuid,
    target: uuid::Uuid,
    zone_name: &str,
    date: chrono::NaiveDate,
) -> sea_orm::Select<issue_activities::Entity> {
    let field_exclusion = Condition::all()
        .add(issue_activities::Column::Field.is_in(["comment", "vote", "reaction", "draft"]))
        .add(issue_activities::Column::Field.is_not_null())
        .not();
    issue_activities::Entity::find()
        .select_only()
        .columns([
            issue_activities::Column::CreatedAt,
            issue_activities::Column::UpdatedAt,
            issue_activities::Column::Verb,
            issue_activities::Column::Field,
            issue_activities::Column::OldValue,
            issue_activities::Column::NewValue,
        ])
        .column_as(users::Column::DisplayName, "display_name")
        .column_as(projects::Column::Identifier, "identifier")
        .column_as(projects::Column::Name, "project_name")
        .column_as(issues::Column::SequenceId, "sequence_id")
        .join(
            JoinType::InnerJoin,
            issue_activities::Relation::Users3.def(),
        )
        .join(
            JoinType::InnerJoin,
            issue_activities::Relation::Projects.def(),
        )
        .join(
            JoinType::InnerJoin,
            projects::Relation::ProjectMembers.def(),
        )
        .join(
            JoinType::InnerJoin,
            issue_activities::Relation::Workspaces.def(),
        )
        .join(JoinType::LeftJoin, issue_activities::Relation::Issues.def())
        .filter(issue_activities::Column::DeletedAt.is_null())
        .filter(field_exclusion)
        .filter(issue_activities::Column::ActorId.eq(target))
        .filter(export_date_expr(zone_name, date))
        .filter(project_members::Column::IsActive.eq(true))
        .filter(project_members::Column::MemberId.eq(requester))
        .filter(workspaces::Column::Slug.eq(slug))
        .order_by_desc(issue_activities::Column::CreatedAt)
        .limit(10_000)
}

fn export_sea_to_tuple(row: ExportSeaRow) -> ExportRowTuple {
    (
        row.display_name,
        row.identifier,
        row.project_name,
        row.sequence_id,
        row.created_at.with_timezone(&chrono::Utc),
        row.updated_at.with_timezone(&chrono::Utc),
        row.verb,
        row.field,
        row.old_value,
        row.new_value,
    )
}

/// `parse_date` for the export `date` (every shape below probed
/// through `DateField.to_python`, Django 4.2.30): dashed
/// `YYYY-M-D` with a 4-digit year 1-9999 and 1-2 digit month/day,
/// basic `YYYYMMDD` with year >= 1, or ISO week dates (`YYYY-Www-D`,
/// `YYYYWwwD`, `YYYY-Www`, `YYYYWww` — strict, Monday default, no
/// mixed forms); anything else is the `ValidationError` 400.
/// Non-string truthy input is the `TypeError` 500 arm (handled by the
/// caller via `py_str` gating). Accepted gap: a trailing `\n` is
/// valid in Django for plain dashed dates (the regex `$` matches
/// before it) but rejected here — pathological, not chased.
pub(crate) fn parse_export_date(text: &str) -> Option<chrono::NaiveDate> {
    if text.bytes().any(|byte| byte == b'W') {
        // Any `W` means week-intent: strict week date or nothing
        // (`fromisoformat` fails anything else with a `W`, and the
        // `date_re` fallback has no `W` arm).
        return match split_week_date(text) {
            Some((date, "")) => Some(date),
            _ => None,
        };
    }
    if text.len() == 8 && text.bytes().all(|byte| byte.is_ascii_digit()) {
        let year: i32 = text[0..4].parse().ok()?;
        if year < 1 {
            return None;
        }
        return chrono::NaiveDate::from_ymd_opt(
            year,
            text[4..6].parse().ok()?,
            text[6..8].parse().ok()?,
        );
    }
    let mut parts = text.split('-');
    let (year_seg, month_seg, day_seg) = (parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some() {
        return None;
    }
    // Rust's int parser accepts a leading `+`, which Django's `\d`
    // never matches, so the segments must be pure ASCII digits first.
    if year_seg.len() != 4
        || !(1..=2).contains(&month_seg.len())
        || !(1..=2).contains(&day_seg.len())
    {
        return None;
    }
    if !year_seg.bytes().all(|byte| byte.is_ascii_digit())
        || !month_seg.bytes().all(|byte| byte.is_ascii_digit())
        || !day_seg.bytes().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    let year: i32 = year_seg.parse().ok()?;
    let month: u32 = month_seg.parse().ok()?;
    let day: u32 = day_seg.parse().ok()?;
    if !(1..=9999).contains(&year) {
        return None;
    }
    chrono::NaiveDate::from_ymd_opt(year, month, day)
}

/// Render the export CSV: `QUOTE_ALL`, sanitized cells, 9-column header,
/// `\r\n` line ends.
pub(crate) fn render_export_csv(rows: &[ExportRowTuple], zone: &Tz) -> String {
    let mut out = String::new();
    let header = [
        "Actor name",
        "Issue ID",
        "Project",
        "Created at",
        "Updated at",
        "Action",
        "Field",
        "Old value",
        "New value",
    ];
    write_csv_row(&mut out, &header.map(Some));
    for row in rows {
        let (
            display_name,
            identifier,
            project_name,
            sequence_id,
            created_at,
            updated_at,
            verb,
            field,
            old_value,
            new_value,
        ) = row;
        let issue = format!(
            "{identifier} - {}",
            sequence_id
                .map(|sequence| sequence.to_string())
                .unwrap_or_default()
        );
        let cells: [Option<String>; 9] = [
            Some(display_name.clone()),
            Some(issue),
            Some(project_name.clone()),
            Some(format_csv_datetime(created_at, zone)),
            Some(format_csv_datetime(updated_at, zone)),
            Some(verb.clone()),
            field.clone(),
            old_value.clone(),
            new_value.clone(),
        ];
        let borrowed: Vec<Option<&str>> = cells.iter().map(|cell| cell.as_deref()).collect();
        write_csv_row_ref(&mut out, &borrowed);
    }
    out
}

/// One CSV row, `QUOTE_ALL`: every cell quoted, `"` doubled, `None`
/// renders empty, `\r\n` terminated. Sanitizing runs first and only
/// touches strings (datetimes stringify after, like the writer's
/// `str()`).
fn write_csv_row(out: &mut String, cells: &[Option<&str>; 9]) {
    let rendered: Vec<String> = cells
        .iter()
        .map(|cell| match cell {
            None => "\"\"".to_owned(),
            Some(text) => format!("\"{}\"", sanitize_csv_value(text).replace('"', "\"\"")),
        })
        .collect();
    out.push_str(&rendered.join(","));
    out.push_str("\r\n");
}

fn write_csv_row_ref(out: &mut String, cells: &[Option<&str>]) {
    let rendered: Vec<String> = cells
        .iter()
        .map(|cell| match cell {
            None => "\"\"".to_owned(),
            Some(text) => format!("\"{}\"", sanitize_csv_value(text).replace('"', "\"\"")),
        })
        .collect();
    out.push_str(&rendered.join(","));
    out.push_str("\r\n");
}

/// `sanitize_csv_value` (`utils/csv_utils.py:31-38`): prefix `'` when a
/// leading `=`, `+`, `-`, `@`, tab, CR, or LF would formula-inject.
pub(crate) fn sanitize_csv_value(value: &str) -> String {
    const TRIGGERS: &[char] = &['=', '+', '-', '@', '\t', '\r', '\n'];
    match value.chars().next() {
        Some(first) if TRIGGERS.contains(&first) => format!("'{value}"),
        _ => value.to_owned(),
    }
}

/// Python `str()` over the UTC-aware export instant: `csv.writer`
/// stringifies the datetime object as the ORM returned it (UTC, so the
/// offset is always `+00:00`) — `TimezoneMixin.activate` never affects
/// `str()`. Micros iff nonzero. The zone rides along for the call
/// shape; only the `AT TIME ZONE` *filter* is zoned.
pub(crate) fn format_csv_datetime(instant: &chrono::DateTime<chrono::Utc>, _zone: &Tz) -> String {
    use chrono::{Datelike, Timelike};
    let mut text = format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        instant.year(),
        instant.month(),
        instant.day(),
        instant.hour(),
        instant.minute(),
        instant.second()
    );
    let micros = instant.nanosecond() / 1000;
    if micros != 0 {
        text.push_str(&format!(".{micros:06}"));
    }
    text.push_str("+00:00");
    text
}

// ---------------------------------------------------------------------------
// Integrity mapping (`handle_exception`, create's own `except`)
// ---------------------------------------------------------------------------

/// Stock `get_object` miss: `get_object_or_404` raises `Http404("No <Model>
/// matches the given query.")`, rewrapped by DRF as `NotFound` — 404
/// `{"detail":"No <Model> matches the given query."}` (DRF `NotFound`).
fn detail_not_found_response(model: &str) -> Response {
    json_response(
        StatusCode::NOT_FOUND,
        format!("{{\"detail\":\"No {model} matches the given query.\"}}"),
    )
}
/// One `soft_delete_related_objects.delay(app_label, model_name, pk,
/// using=None)` enqueue (`db/mixins.py:78`): positional triple plus the
/// explicit null `using` kwarg, exactly as `.delay()` serializes it.
pub(crate) async fn enqueue_soft_delete_related(
    pool: &sqlx::PgPool,
    app_label: &str,
    model_name: &str,
    instance_pk: &uuid::Uuid,
) {
    let mut kwargs = Map::with_capacity(1);
    kwargs.insert("using".to_owned(), Value::Null);
    enqueue_task(
        pool,
        opendash_jobs::tasks_cleanup::deletion::SOFT_DELETE_TASK,
        vec![
            Value::String(app_label.to_owned()),
            Value::String(model_name.to_owned()),
            Value::String(instance_pk.to_string()),
        ],
        kwargs,
    )
    .await;
}

// ---------------------------------------------------------------------------
// Handlers: `WorkSpaceViewSet`
// ---------------------------------------------------------------------------

/// GET `workspaces/` — the pinned LIST bug (`:168-170`): the
/// collection route carries `Allow(WORKSPACE)`, whose `kwargs["slug"]`
/// lookup raises `KeyError` for every authenticated caller.
pub async fn list_workspaces(
    State(_state): State<AppState>,
    extension: Option<axum::Extension<crate::middleware::SessionHandle>>,
) -> HandlerResult {
    let _user_id = actor_user_id(extension)?;
    debug_assert!(matches!(*gate_for_list(), gates::Gate::CollectionList));
    let scope = gates::tenant_context("");
    let facts = allow_facts_for("", None, &[]);
    match apply_outcome(gates::decide_gate(gate_for_list(), &scope, &facts)) {
        Ok(()) => Err(Denial::ServerError),
        // Every gate denial is a view-rendered 4xx (DRF stamps `Allow`
        // on all of them via `finalize_response`), including the
        // missing-key 400.
        Err(response) => Ok(with_allow(response, ALLOW_WORKSPACES)),
    }
}

/// Form blank specs (`Field.get_value`): keys where a present-but-empty
/// form value behaves as absent.
const WORKSPACE_SKIP_BLANK: &[&str] = &["timezone", "background_color"];
const THEME_SKIP_BLANK: &[&str] = &["colors"];
const NO_SKIP_BLANK: &[&str] = &[];

/// POST `workspaces/` (`:83-166`).
pub async fn create_workspace(
    State(state): State<AppState>,
    extension: Option<axum::Extension<crate::middleware::SessionHandle>>,
    headers: HeaderMap,
    body: bytes::Bytes,
) -> HandlerResult {
    let user_id = actor_user_id(extension)?;
    let pool = pool_of(&state)?;
    debug_assert!(matches!(*gate_for_create(), gates::Gate::ClassBase));
    if let Err(response) = check_class_base(&pool, None, &user_id, "POST").await {
        return Ok(response);
    }
    // `DISABLE_WORKSPACE_CREATION` gates before `request.data` is touched
    // (`base.py:85-100`): disabled+malformed still 403s.
    if workspace_creation_disabled(&state, &pool).await? {
        return Ok(json_response(
            StatusCode::FORBIDDEN,
            "{\"error\":\"Workspace creation is not allowed\"}".to_owned(),
        ));
    }
    let input = match negotiate_body(&headers, &body, WORKSPACE_SKIP_BLANK) {
        Ok(input) => input,
        Err(response) => return Ok(response),
    };
    // `request.data.get("name", False)` on a non-object body is the
    // `AttributeError` 500 arm (the manual reads run before validation).
    if !input.json_is_object() && !input.is_html {
        return Err(Denial::ServerError);
    }
    let name_value = match input.get("name") {
        InputValue::Missing => None,
        InputValue::File(_) => return Err(Denial::ServerError),
        InputValue::Value(value) => Some(value),
    };
    let slug_value = match input.get("slug") {
        InputValue::Missing => None,
        InputValue::File(_) => return Err(Denial::ServerError),
        InputValue::Value(value) => Some(value),
    };
    if !name_value.map(py_truthy).unwrap_or(false) || !slug_value.map(py_truthy).unwrap_or(false) {
        return Ok(json_response(
            StatusCode::BAD_REQUEST,
            "{\"error\":\"Both name and slug are required\"}".to_owned(),
        ));
    }
    let (name_value, slug_value) = (
        name_value.expect("truthy name"),
        slug_value.expect("truthy slug"),
    );
    let (Some(name_len), Some(slug_len)) = (py_len(name_value), py_len(slug_value)) else {
        // `len()` on a number/bool is the `TypeError` 500 arm.
        return Err(Denial::ServerError);
    };
    if name_len > 80 || slug_len > 48 {
        return Ok(json_response(
            StatusCode::BAD_REQUEST,
            "{\"error\":\"The maximum length for name is 80 and for slug is 48\"}".to_owned(),
        ));
    }
    let Value::String(name_text) = name_value else {
        // `contains_url` calls `.split` — composites are the 500 arm.
        return Err(Denial::ServerError);
    };
    if ser_workspace::contains_url(name_text) {
        return Ok(json_response(
            StatusCode::BAD_REQUEST,
            "{\"error\":\"Name cannot contain a URL\"}".to_owned(),
        ));
    }
    let zone = actor_timezone(&pool, &user_id).await?;
    let validated = match validate_workspace_input(&pool, &input, &zone, false, None).await? {
        Ok(validated) => validated,
        Err(errors) => return Ok(field_errors_response(errors)),
    };
    // The manual gates above guarantee both; the serializer agrees.
    let (Some(name), Some(slug)) = (validated.name, validated.slug) else {
        return Err(Denial::ServerError);
    };
    let background_color = validated
        .background_color
        .unwrap_or_else(random_background_color);
    let timezone = validated.timezone.unwrap_or_else(|| "UTC".to_owned());
    let logo = validated.logo.flatten();
    let organization_size = validated.organization_size.flatten();
    let workspace_id = uuid::Uuid::new_v4();
    let now = chrono::Utc::now();
    let insert = domain_workspaces::create(
        &pool,
        &domain_workspaces::NewWorkspace {
            id: workspace_id,
            name: &name,
            slug: &slug,
            owner_id: user_id,
            created_by: Some(user_id),
            logo: logo.as_deref(),
            logo_asset_id: validated.logo_asset_id.flatten(),
            organization_size: organization_size.as_deref(),
            timezone: &timezone,
            background_color: &background_color,
            deleted_at: validated.deleted_at.flatten(),
            created_at: now,
            updated_at: now,
            seed_created_by: Some(user_id),
        },
    )
    .await;
    let (created_at, updated_at) = match insert {
        Ok(Some(stamps)) => (stamps.created_at, stamps.updated_at),
        Ok(None) => return Err(Denial::ServerError),
        Err(error) if is_unique_violation(&error) => {
            return Ok(json_response(
                StatusCode::CONFLICT,
                "{\"slug\":\"The workspace with the slug already exists\"}".to_owned(),
            ));
        }
        Err(_) => return Err(Denial::ServerError),
    };
    // `WorkspaceMember.objects.create(...)` (`:126-132`): the `company_role`
    // echo (`:127`) renders through Python `str()` (null stays null).
    let company_role = match input.get("company_role") {
        InputValue::Missing => Some(String::new()),
        InputValue::File(_) => return Err(Denial::ServerError),
        InputValue::Value(Value::Null) => None,
        InputValue::Value(value) => Some(py_str(value)),
    };
    // `default_props` shares `get_default_props` with `view_props`
    // (`workspace.py:207-208`), so the one ported default serves both.
    let view_props =
        member_default_json(models_workspace::workspace_member::DEFAULT_VIEW_PROPS_JSON)?;
    let issue_props =
        member_default_json(models_workspace::workspace_member::DEFAULT_ISSUE_PROPS_JSON)?;
    if let Err(error) = members::add(
        &opendash_db::pool::sea_orm_connection(&pool),
        &members::NewMember {
            workspace_id,
            user_id: Some(user_id),
            role: 20,
            company_role: company_role.as_deref(),
            created_by: Some(user_id),
            view_props: &view_props,
            default_props: &view_props,
            issue_props: &issue_props,
            now,
            ignore_conflicts: false,
            db_now: false,
        },
    )
    .await
    {
        // Any unique violation (even the member row's) answers the 409:
        // Postgres renders every one with "already exists".
        if is_unique_violation(&error) {
            return Ok(json_response(
                StatusCode::CONFLICT,
                "{\"slug\":\"The workspace with the slug already exists\"}".to_owned(),
            ));
        }
        return Err(Denial::ServerError);
    }
    let total_members = workspace_members::Entity::find()
        .filter(workspace_members::Column::WorkspaceId.eq(workspace_id))
        .filter(workspace_members::Column::DeletedAt.is_null())
        .count(&orm(&pool))
        .await
        .map_err(|_| Denial::ServerError)?;
    let total_members = i64::try_from(total_members).unwrap_or(0);
    // The 201 envelope appends `total_members`/`role` AFTER `owner`
    // (dict insertion order — `:161-163`).
    let data = WorkspaceRowData {
        id: workspace_id,
        created_at,
        updated_at,
        deleted_at: validated.deleted_at.flatten(),
        name: name.clone(),
        logo,
        slug: slug.clone(),
        organization_size,
        timezone: timezone.clone(),
        background_color: background_color.clone(),
        created_by_id: Some(user_id),
        updated_by_id: None,
        logo_asset_id: validated.logo_asset_id.flatten(),
        owner_id: user_id,
        total_members: None,
        role: None,
    };
    let logo_url = resolve_logo_url(&pool, data.logo.as_deref(), data.logo_asset_id).await?;
    let mut rendered = render_workspace_data(&data, logo_url.as_deref(), &zone)?;
    rendered
        .as_object_mut()
        .expect("workspace object")
        .insert("total_members".to_owned(), Value::from(total_members));
    rendered
        .as_object_mut()
        .expect("workspace object")
        .insert("role".to_owned(), Value::from(ROLE_ADMIN));
    let created_at_text = render_datetime_in(&created_at, &zone);
    let seed = tasks::workspace_seed_emit(&workspace_id.to_string());
    enqueue_task(
        &pool,
        seed.task_name(),
        vec![Value::String(seed.workspace_id.clone())],
        Map::new(),
    )
    .await;
    let created = tasks::workspace_created_event(
        &user_id.to_string(),
        &workspace_id.to_string(),
        &slug,
        &name,
        &created_at_text,
    );
    enqueue_task(&pool, created.task_name(), Vec::new(), created.kwargs()).await;
    Ok(json_response(StatusCode::CREATED, rendered.to_string()))
}

/// Parse one member JSON default fresh per row (callable defaults —
/// shared references would alias the same object).
fn member_default_json(text: &str) -> Result<Value, Denial> {
    serde_json::from_str(text).map_err(|_| Denial::ServerError)
}

/// `get_configuration_value("DISABLE_WORKSPACE_CREATION", "db",
/// default=os.environ.get(..., "0")) == "1"` (D-01 legacy shim).
async fn workspace_creation_disabled(
    state: &AppState,
    pool: &sqlx::PgPool,
) -> Result<bool, Denial> {
    use opendash_db::config::accessor::PgConfigStore;
    use opendash_db::config::encryption::Keyring;
    use opendash_db::config::legacy::{get_configuration_values, LegacyItem};
    use opendash_db::config::{registry, value::ConfigValue};
    let store = PgConfigStore::new(pool.clone());
    let keyring = Keyring::from_secret(&state.settings().secret_key);
    let default = std::env::var("DISABLE_WORKSPACE_CREATION").unwrap_or_else(|_| "0".to_owned());
    let items = vec![LegacyItem::new(
        "DISABLE_WORKSPACE_CREATION",
        ConfigValue::Str(default),
    )];
    let values = get_configuration_values(registry::global(), &store, &keyring, &items)
        .await
        .map_err(|_| Denial::ServerError)?;
    Ok(matches!(values.first(), Some(ConfigValue::Str(flag)) if flag == "1"))
}

/// Fetch one R1 row for the stock detail actions (`get_object` over the
/// member scope + `filter_queryset`): miss renders DRF's `NotFound`.
#[allow(clippy::result_large_err)]
async fn get_workspace_object(
    pool: &sqlx::PgPool,
    slug: &str,
    user_id: &uuid::Uuid,
    filters: &ListFilters,
) -> Result<WorkspaceRowData, Response> {
    let select = workspace_detail_select(filters, true, *user_id, Some(slug));
    let rows = fetch_workspace_rows(pool, select)
        .await
        .map_err(|denial| denial.into_response())?;
    rows.into_iter()
        .next()
        .ok_or_else(|| detail_not_found_response("Workspace"))
}

/// GET `workspaces/<slug>/` (stock retrieve).
pub async fn retrieve_workspace(
    State(state): State<AppState>,
    Path(slug): Path<String>,
    Query(query): Query<QueryMap>,
    extension: Option<axum::Extension<crate::middleware::SessionHandle>>,
) -> HandlerResult {
    let user_id = actor_user_id(extension)?;
    let pool = pool_of(&state)?;
    debug_assert!(matches!(*gate_for_retrieve(), gates::Gate::ClassBase));
    if let Err(response) = check_class_base(&pool, Some(&slug), &user_id, "GET").await {
        return Ok(response);
    }
    let filters = match parse_list_filters(&pool, &query).await {
        Ok(filters) => filters,
        Err(response) => return Ok(response),
    };
    let data = match get_workspace_object(&pool, &slug, &user_id, &filters).await {
        Ok(data) => data,
        Err(response) => return Ok(response),
    };
    let zone = actor_timezone(&pool, &user_id).await?;
    let rendered = render_workspace_row(&pool, &data, &zone).await?;
    Ok(json_response(StatusCode::OK, rendered.to_string()))
}

/// PUT `workspaces/<slug>/` (stock full update, Admin/Member gate).
pub async fn update_workspace(
    State(state): State<AppState>,
    Path(slug): Path<String>,
    Query(query): Query<QueryMap>,
    extension: Option<axum::Extension<crate::middleware::SessionHandle>>,
    headers: HeaderMap,
    body: bytes::Bytes,
) -> HandlerResult {
    update_workspace_inner(state, slug, query, extension, headers, body, false).await
}

/// PATCH `workspaces/<slug>/` (`:172-174`, Admin/Member class step then
/// the ADMIN decorator).
pub async fn partial_update_workspace(
    State(state): State<AppState>,
    Path(slug): Path<String>,
    Query(query): Query<QueryMap>,
    extension: Option<axum::Extension<crate::middleware::SessionHandle>>,
    headers: HeaderMap,
    body: bytes::Bytes,
) -> HandlerResult {
    update_workspace_inner(state, slug, query, extension, headers, body, true).await
}

async fn update_workspace_inner(
    state: AppState,
    slug: String,
    query: QueryMap,
    extension: Option<axum::Extension<crate::middleware::SessionHandle>>,
    headers: HeaderMap,
    body: bytes::Bytes,
    partial: bool,
) -> HandlerResult {
    let user_id = actor_user_id(extension)?;
    let pool = pool_of(&state)?;
    if partial {
        debug_assert!(matches!(
            *gate_for_partial_update(),
            gates::Gate::BaseThenAllow { .. }
        ));
        if let Err(response) = check_base_then_allow(&pool, &slug, &user_id, "PATCH").await {
            return Ok(response);
        }
    } else {
        debug_assert!(matches!(*gate_for_update(), gates::Gate::ClassBase));
        if let Err(response) = check_class_base(&pool, Some(&slug), &user_id, "PUT").await {
            return Ok(response);
        }
    }
    let input = match negotiate_body(&headers, &body, WORKSPACE_SKIP_BLANK) {
        Ok(input) => input,
        Err(response) => return Ok(response),
    };
    if !input.json_is_object() && !input.is_html {
        let scalar = input.json_scalar().clone();
        return Ok(non_object_body_response(&scalar));
    }
    let filters = match parse_list_filters(&pool, &query).await {
        Ok(filters) => filters,
        Err(response) => return Ok(response),
    };
    let mut data = match get_workspace_object(&pool, &slug, &user_id, &filters).await {
        Ok(data) => data,
        Err(response) => return Ok(response),
    };
    let zone = actor_timezone(&pool, &user_id).await?;
    let validated =
        match validate_workspace_input(&pool, &input, &zone, partial, Some(&data.id)).await? {
            Ok(validated) => validated,
            Err(errors) => return Ok(field_errors_response(errors)),
        };
    // `update()`: validated attrs land on the row, `save()` re-stamps
    // `updated_at`/`updated_by` even when nothing changed.
    let now = chrono::Utc::now();
    let mut sets: Vec<String> = Vec::new();
    if let Some(deleted_at) = validated.deleted_at {
        data.deleted_at = deleted_at;
        sets.push("deleted_at".to_owned());
    }
    if let Some(name) = validated.name {
        data.name = name;
        sets.push("name".to_owned());
    }
    if let Some(logo) = validated.logo {
        data.logo = logo;
        sets.push("logo".to_owned());
    }
    if let Some(slug) = validated.slug {
        data.slug = slug;
        sets.push("slug".to_owned());
    }
    if let Some(organization_size) = validated.organization_size {
        data.organization_size = organization_size;
        sets.push("organization_size".to_owned());
    }
    if let Some(timezone) = validated.timezone {
        data.timezone = timezone;
        sets.push("timezone".to_owned());
    }
    if let Some(background_color) = validated.background_color {
        data.background_color = background_color;
        sets.push("background_color".to_owned());
    }
    if let Some(logo_asset_id) = validated.logo_asset_id {
        data.logo_asset_id = logo_asset_id;
        sets.push("logo_asset_id".to_owned());
    }
    let outcome = apply_workspace_update(&pool, &data, &sets, &user_id, now).await;
    if let Err(error) = outcome {
        // Unhandled `IntegrityError` (a lost unique race): the
        // `payload is not valid` 400 arm.
        if is_integrity_error(&error) {
            return Ok(json_response(
                StatusCode::BAD_REQUEST,
                "{\"error\":\"The payload is not valid\"}".to_owned(),
            ));
        }
        return Err(Denial::ServerError);
    }
    data.updated_at = now;
    data.updated_by_id = Some(user_id);
    let rendered = render_workspace_row(&pool, &data, &zone).await?;
    Ok(json_response(StatusCode::OK, rendered.to_string()))
}

/// The stock `update()` write: validated columns plus the
/// `updated_at`/`updated_by` re-stamp
/// (`domain::workspaces::patch` renders the statement).
async fn apply_workspace_update(
    pool: &sqlx::PgPool,
    data: &WorkspaceRowData,
    sets: &[String],
    user_id: &uuid::Uuid,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<(), sqlx::Error> {
    let cols: Vec<&str> = sets.iter().map(String::as_str).collect();
    let patch = domain_workspaces::WorkspacePatch {
        deleted_at: data.deleted_at,
        name: &data.name,
        logo: data.logo.as_deref(),
        slug: &data.slug,
        organization_size: data.organization_size.as_deref(),
        timezone: &data.timezone,
        background_color: &data.background_color,
        logo_asset_id: data.logo_asset_id,
    };
    domain_workspaces::patch(
        &opendash_db::pool::sea_orm_connection(pool),
        data.id,
        &cols,
        &patch,
        user_id,
        now,
    )
    .await
}

/// DELETE `workspaces/<slug>/` (`:183-201`): profile-pointer cleanup,
/// the track enqueue, then the soft delete + slug rename + related
/// soft-delete fan-out.
pub async fn destroy_workspace(
    State(state): State<AppState>,
    Path(slug): Path<String>,
    Query(query): Query<QueryMap>,
    extension: Option<axum::Extension<crate::middleware::SessionHandle>>,
) -> HandlerResult {
    let user_id = actor_user_id(extension)?;
    let pool = pool_of(&state)?;
    debug_assert!(matches!(
        *gate_for_destroy(),
        gates::Gate::BaseThenAllow { .. }
    ));
    if let Err(response) = check_base_then_allow(&pool, &slug, &user_id, "DELETE").await {
        return Ok(response);
    }
    let filters = match parse_list_filters(&pool, &query).await {
        Ok(filters) => filters,
        Err(response) => return Ok(response),
    };
    let data = match get_workspace_object(&pool, &slug, &user_id, &filters).await {
        Ok(data) => data,
        Err(response) => return Ok(response),
    };
    // `remove_last_workspace_ids_from_user_settings` (`:187`).
    identity::clear_last_workspace(&opendash_db::pool::sea_orm_connection(&pool), data.id)
        .await
        .map_err(|_| Denial::ServerError)?;
    // `str(timezone.now().isoformat())`: micros-truncated UTC, `+00:00`.
    let now_micros = chrono::Utc::now().timestamp_micros();
    let now = chrono::DateTime::from_timestamp_micros(now_micros).expect("micros in range");
    let deleted_at_text = now.to_rfc3339_opts(chrono::SecondsFormat::AutoSi, false);
    let deleted = tasks::workspace_deleted_event(
        &user_id.to_string(),
        &data.id.to_string(),
        &data.slug,
        &data.name,
        &deleted_at_text,
    );
    enqueue_task(&pool, deleted.task_name(), Vec::new(), deleted.kwargs()).await;
    // `super().destroy()` (`mixins.py:72-78` + `workspace.py:107-118`):
    // soft delete, slug tombstone, `updated_by` re-stamp, fan-out.
    let tombstone = models_workspace::workspace::soft_deleted_slug(&data.slug, now);
    domain_workspaces::soft_delete(
        &opendash_db::pool::sea_orm_connection(&pool),
        data.id,
        now,
        user_id,
        &tombstone,
    )
    .await
    .map_err(|_| Denial::ServerError)?;
    enqueue_soft_delete_related(&pool, "db", "workspace", &data.id).await;
    Ok(empty_response(StatusCode::NO_CONTENT))
}

// ---------------------------------------------------------------------------
// Handlers: `UserWorkSpacesEndpoint`, `WorkSpaceAvailabilityCheckEndpoint`
// ---------------------------------------------------------------------------

/// GET `users/me/workspaces/` (`:209-240`, R2): the `?fields=` param is
/// dead (full shape always), then search/owner filters, newest first.
pub async fn my_workspaces(
    State(state): State<AppState>,
    Query(query): Query<QueryMap>,
    extension: Option<axum::Extension<crate::middleware::SessionHandle>>,
) -> HandlerResult {
    let user_id = actor_user_id(extension)?;
    let pool = pool_of(&state)?;
    debug_assert!(matches!(
        *gate_for_my_workspaces(),
        gates::Gate::Authenticated
    ));
    let scope = gates::tenant_context("");
    let facts = allow_facts_for("", None, &[]);
    debug_assert!(
        apply_outcome(gates::decide_gate(gate_for_my_workspaces(), &scope, &facts)).is_ok()
    );
    let filters = match parse_list_filters(&pool, &query).await {
        Ok(filters) => filters,
        Err(response) => return Ok(response),
    };
    let rows = fetch_workspace_rows(&pool, my_workspaces_select(&filters, user_id)).await?;
    let zone = actor_timezone(&pool, &user_id).await?;
    let mut rendered = Vec::with_capacity(rows.len());
    for data in &rows {
        rendered.push(render_workspace_row(&pool, data, &zone).await?);
    }
    Ok(json_response(
        StatusCode::OK,
        Value::Array(rendered).to_string(),
    ))
}

/// GET `workspace-slug-check/` (`:244-254`): missing `?slug=` 400s, a
/// live row or a restricted slug answers `{"status": false}`.
pub async fn slug_check(
    State(state): State<AppState>,
    Query(query): Query<QueryMap>,
    extension: Option<axum::Extension<crate::middleware::SessionHandle>>,
) -> HandlerResult {
    let _user_id = actor_user_id(extension)?;
    let pool = pool_of(&state)?;
    debug_assert!(matches!(*gate_for_slug_check(), gates::Gate::Authenticated));
    let scope = gates::tenant_context("");
    let facts = allow_facts_for("", None, &[]);
    debug_assert!(apply_outcome(gates::decide_gate(gate_for_slug_check(), &scope, &facts)).is_ok());
    let Some(slug) = query_last(&query, "slug") else {
        return Ok(json_response(
            StatusCode::BAD_REQUEST,
            "{\"error\":\"Workspace Slug is required\"}".to_owned(),
        ));
    };
    if slug.is_empty() {
        return Ok(json_response(
            StatusCode::BAD_REQUEST,
            "{\"error\":\"Workspace Slug is required\"}".to_owned(),
        ));
    }
    let row: Option<uuid::Uuid> = workspaces::Entity::find()
        .select_only()
        .column(workspaces::Column::Id)
        .filter(workspaces::Column::Slug.eq(slug.as_str()))
        .filter(workspaces::Column::DeletedAt.is_null())
        .into_tuple()
        .one(&orm(&pool))
        .await
        .map_err(|_| Denial::ServerError)?;
    let taken = row.is_some() || RESTRICTED_WORKSPACE_SLUGS.contains(&slug.as_str());
    Ok(json_response(
        StatusCode::OK,
        format!("{{\"status\":{}}}", if taken { "false" } else { "true" }),
    ))
}

// ---------------------------------------------------------------------------
// Handlers: `WorkspaceThemeViewSet`
// ---------------------------------------------------------------------------

/// GET `workspaces/<slug>/workspace-themes/` (Admin/Member, newest first).
pub async fn list_themes(
    State(state): State<AppState>,
    Path(slug): Path<String>,
    extension: Option<axum::Extension<crate::middleware::SessionHandle>>,
) -> HandlerResult {
    let user_id = actor_user_id(extension)?;
    let pool = pool_of(&state)?;
    debug_assert!(matches!(*gate_for_theme_list(), gates::Gate::ClassAdmin));
    if let Err(response) = check_class_admin(&pool, &slug, &user_id).await {
        return Ok(response);
    }
    let rows = fetch_theme_rows(&pool, &slug, None).await?;
    let zone = actor_timezone(&pool, &user_id).await?;
    let mut rendered = Vec::with_capacity(rows.len());
    for tuple in &rows {
        rendered.push(render_theme_row(tuple, &zone)?);
    }
    Ok(json_response(
        StatusCode::OK,
        Value::Array(rendered).to_string(),
    ))
}

/// POST `workspaces/<slug>/workspace-themes/` (`:356-365`): the workspace
/// lookup 404s before validation; a lost `(workspace, name)` race 400s
/// through the `IntegrityError` arm.
pub async fn create_theme(
    State(state): State<AppState>,
    Path(slug): Path<String>,
    extension: Option<axum::Extension<crate::middleware::SessionHandle>>,
    headers: HeaderMap,
    body: bytes::Bytes,
) -> HandlerResult {
    let user_id = actor_user_id(extension)?;
    let pool = pool_of(&state)?;
    debug_assert!(matches!(*gate_for_theme_create(), gates::Gate::ClassAdmin));
    if let Err(response) = check_class_admin(&pool, &slug, &user_id).await {
        return Ok(response);
    }
    let input = match negotiate_body(&headers, &body, THEME_SKIP_BLANK) {
        Ok(input) => input,
        Err(response) => return Ok(response),
    };
    if !input.json_is_object() && !input.is_html {
        let scalar = input.json_scalar().clone();
        return Ok(non_object_body_response(&scalar));
    }
    let workspace_id: Option<uuid::Uuid> = workspaces::Entity::find()
        .select_only()
        .column(workspaces::Column::Id)
        .filter(workspaces::Column::Slug.eq(slug.as_str()))
        .filter(workspaces::Column::DeletedAt.is_null())
        .into_tuple()
        .one(&orm(&pool))
        .await
        .map_err(|_| Denial::ServerError)?;
    let Some(workspace_id) = workspace_id else {
        return Err(Denial::NotFound);
    };
    let zone = actor_timezone(&pool, &user_id).await?;
    let validated = match validate_theme_input(&input, &zone, false)? {
        Ok(validated) => validated,
        Err(errors) => return Ok(field_errors_response(errors)),
    };
    let (Some(deleted_at), Some(name)) = (validated.deleted_at, validated.name) else {
        return Err(Denial::ServerError);
    };
    let colors = validated
        .colors
        .unwrap_or_else(|| Value::Object(Map::new()));
    let theme_id = uuid::Uuid::new_v4();
    let now = chrono::Utc::now();
    let now_aware: DateTimeWithTimeZone = now.into();
    let active = workspace_themes::ActiveModel {
        id: Set(theme_id),
        created_at: Set(now_aware),
        updated_at: Set(now_aware),
        name: Set(name.clone()),
        colors: Set(colors.clone()),
        actor_id: Set(user_id),
        created_by_id: Set(Some(user_id)),
        updated_by_id: Set(None),
        workspace_id: Set(workspace_id),
        deleted_at: Set(deleted_at.map(|instant| instant.into())),
    };
    let inserted = active.insert(&orm(&pool)).await;
    let (created_at, updated_at) = match inserted {
        Ok(model) => (
            model.created_at.with_timezone(&chrono::Utc),
            model.updated_at.with_timezone(&chrono::Utc),
        ),
        Err(error) if opendash_db::orm_tx::is_integrity_violation(&error) => {
            return Ok(json_response(
                StatusCode::BAD_REQUEST,
                "{\"error\":\"The payload is not valid\"}".to_owned(),
            ));
        }
        Err(_) => return Err(Denial::ServerError),
    };
    let tuple: ThemeRowTuple = (
        theme_id,
        created_at,
        updated_at,
        deleted_at,
        name,
        colors,
        Some(user_id),
        None,
        workspace_id,
        user_id,
    );
    let rendered = render_theme_row(&tuple, &zone)?;
    Ok(json_response(StatusCode::CREATED, rendered.to_string()))
}

/// Fetch one slug-scoped theme (`get_object`): miss renders DRF's
/// `NotFound`. The `pk` is already classified at the route boundary
/// (PIDASHCONV-1713), so a malformed segment never reaches here.
#[allow(clippy::result_large_err)]
async fn get_theme_object(
    pool: &sqlx::PgPool,
    slug: &str,
    theme_id: uuid::Uuid,
) -> Result<ThemeRowTuple, Response> {
    let rows = fetch_theme_rows(pool, slug, Some(theme_id))
        .await
        .map_err(|denial| denial.into_response())?;
    rows.into_iter()
        .next()
        .ok_or_else(|| detail_not_found_response("WorkspaceTheme"))
}

/// GET `workspaces/<slug>/workspace-themes/<pk>/` (stock retrieve).
pub async fn retrieve_theme(
    State(state): State<AppState>,
    Path((slug, pk)): Path<(String, String)>,
    extension: Option<axum::Extension<crate::middleware::SessionHandle>>,
) -> HandlerResult {
    // The `<uuid:pk>` converter runs at URL resolution, before auth.
    let theme_id = parse_uuid_path(&pk)?;
    let user_id = actor_user_id(extension)?;
    let pool = pool_of(&state)?;
    debug_assert!(matches!(
        *gate_for_theme_detail("GET"),
        gates::Gate::ClassAdmin
    ));
    if let Err(response) = check_class_admin(&pool, &slug, &user_id).await {
        return Ok(response);
    }
    let tuple = match get_theme_object(&pool, &slug, theme_id).await {
        Ok(tuple) => tuple,
        Err(response) => return Ok(response),
    };
    let zone = actor_timezone(&pool, &user_id).await?;
    let rendered = render_theme_row(&tuple, &zone)?;
    Ok(json_response(StatusCode::OK, rendered.to_string()))
}

/// PATCH `workspaces/<slug>/workspace-themes/<pk>/` (stock partial
/// update): the re-stamp runs even when nothing changed.
pub async fn partial_update_theme(
    State(state): State<AppState>,
    Path((slug, pk)): Path<(String, String)>,
    extension: Option<axum::Extension<crate::middleware::SessionHandle>>,
    headers: HeaderMap,
    body: bytes::Bytes,
) -> HandlerResult {
    // The `<uuid:pk>` converter runs at URL resolution, before auth.
    let theme_id = parse_uuid_path(&pk)?;
    let user_id = actor_user_id(extension)?;
    let pool = pool_of(&state)?;
    debug_assert!(matches!(
        *gate_for_theme_detail("PATCH"),
        gates::Gate::ClassAdmin
    ));
    if let Err(response) = check_class_admin(&pool, &slug, &user_id).await {
        return Ok(response);
    }
    let input = match negotiate_body(&headers, &body, THEME_SKIP_BLANK) {
        Ok(input) => input,
        Err(response) => return Ok(response),
    };
    if !input.json_is_object() && !input.is_html {
        let scalar = input.json_scalar().clone();
        return Ok(non_object_body_response(&scalar));
    }
    let mut tuple = match get_theme_object(&pool, &slug, theme_id).await {
        Ok(tuple) => tuple,
        Err(response) => return Ok(response),
    };
    let zone = actor_timezone(&pool, &user_id).await?;
    let validated = match validate_theme_input(&input, &zone, true)? {
        Ok(validated) => validated,
        Err(errors) => return Ok(field_errors_response(errors)),
    };
    let now = chrono::Utc::now();
    let outcome = apply_theme_update(&pool, &mut tuple, &validated, &user_id, now).await;
    if let Err(error) = outcome {
        if opendash_db::orm_tx::is_integrity_violation(&error) {
            return Ok(json_response(
                StatusCode::BAD_REQUEST,
                "{\"error\":\"The payload is not valid\"}".to_owned(),
            ));
        }
        return Err(Denial::ServerError);
    }
    tuple.2 = now;
    tuple.7 = Some(user_id);
    let rendered = render_theme_row(&tuple, &zone)?;
    Ok(json_response(StatusCode::OK, rendered.to_string()))
}

async fn apply_theme_update(
    pool: &sqlx::PgPool,
    tuple: &mut ThemeRowTuple,
    validated: &ValidatedTheme,
    user_id: &uuid::Uuid,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<(), DbErr> {
    if let Some(deleted_at) = validated.deleted_at {
        tuple.3 = deleted_at;
    }
    if let Some(name) = validated.name.clone() {
        tuple.4 = name;
    }
    if let Some(colors) = validated.colors.clone() {
        tuple.5 = colors;
    }
    let mut update = workspace_themes::Entity::update_many();
    if let Some(deleted_at) = validated.deleted_at {
        update = update.col_expr(workspace_themes::Column::DeletedAt, Expr::value(deleted_at));
    }
    if let Some(name) = validated.name.as_deref() {
        update = update.col_expr(workspace_themes::Column::Name, Expr::value(name));
    }
    if let Some(colors) = validated.colors.as_ref() {
        update = update.col_expr(
            workspace_themes::Column::Colors,
            Expr::value(colors.clone()),
        );
    }
    update = update
        .col_expr(workspace_themes::Column::UpdatedAt, Expr::value(now))
        .col_expr(
            workspace_themes::Column::UpdatedById,
            Expr::value(Some(*user_id)),
        )
        .filter(workspace_themes::Column::Id.eq(tuple.0));
    update.exec(&orm(pool)).await.map(|_| ())
}

/// DELETE `workspaces/<slug>/workspace-themes/<pk>/` (stock destroy):
/// soft delete + related fan-out, 204.
pub async fn destroy_theme(
    State(state): State<AppState>,
    Path((slug, pk)): Path<(String, String)>,
    extension: Option<axum::Extension<crate::middleware::SessionHandle>>,
) -> HandlerResult {
    // The `<uuid:pk>` converter runs at URL resolution, before auth.
    let theme_id = parse_uuid_path(&pk)?;
    let user_id = actor_user_id(extension)?;
    let pool = pool_of(&state)?;
    debug_assert!(matches!(
        *gate_for_theme_detail("DELETE"),
        gates::Gate::ClassAdmin
    ));
    if let Err(response) = check_class_admin(&pool, &slug, &user_id).await {
        return Ok(response);
    }
    let tuple = match get_theme_object(&pool, &slug, theme_id).await {
        Ok(tuple) => tuple,
        Err(response) => return Ok(response),
    };
    let now = chrono::Utc::now();
    workspace_themes::Entity::update_many()
        .col_expr(workspace_themes::Column::DeletedAt, Expr::value(now))
        .col_expr(workspace_themes::Column::UpdatedAt, Expr::value(now))
        .col_expr(
            workspace_themes::Column::UpdatedById,
            Expr::value(Some(user_id)),
        )
        .filter(workspace_themes::Column::Id.eq(tuple.0))
        .exec(&orm(&pool))
        .await
        .map_err(|_| Denial::ServerError)?;
    enqueue_soft_delete_related(&pool, "db", "workspacetheme", &tuple.0).await;
    Ok(empty_response(StatusCode::NO_CONTENT))
}

// ---------------------------------------------------------------------------
// Handler: `ExportWorkspaceUserActivityEndpoint`
// ---------------------------------------------------------------------------

/// POST `workspaces/<slug>/user-activity/<user_id>/export/` (`:379-420`):
/// `date`-required, then the R5 CSV (`text/csv` + Content-Disposition).
pub async fn export_activity(
    State(state): State<AppState>,
    Path((slug, user_id_text)): Path<(String, String)>,
    extension: Option<axum::Extension<crate::middleware::SessionHandle>>,
    headers: HeaderMap,
    body: bytes::Bytes,
) -> HandlerResult {
    // The `<uuid:user_id>` converter runs at URL resolution, before auth.
    let target_id = parse_uuid_path(&user_id_text)?;
    let user_id = actor_user_id(extension)?;
    let pool = pool_of(&state)?;
    debug_assert!(matches!(*gate_for_export(), gates::Gate::ClassEntity));
    if let Err(response) = check_class_entity(&pool, &slug, &user_id, "POST").await {
        return Ok(response);
    }
    let input = match negotiate_body(&headers, &body, NO_SKIP_BLANK) {
        Ok(input) => input,
        Err(response) => return Ok(response),
    };
    // `request.data.get("date")` on a non-object body is the
    // `AttributeError` 500 arm.
    if !input.json_is_object() && !input.is_html {
        return Err(Denial::ServerError);
    }
    let date_value = match input.get("date") {
        InputValue::Missing => None,
        InputValue::File(_) => return Err(Denial::ServerError),
        InputValue::Value(value) => Some(value),
    };
    if !date_value.map(py_truthy).unwrap_or(false) {
        return Ok(json_response(
            StatusCode::BAD_REQUEST,
            "{\"error\":\"Date is required\"}".to_owned(),
        ));
    }
    let date_value = date_value.expect("truthy date");
    let Value::String(date_text) = date_value else {
        // Non-string truthy input is the `TypeError` 500 arm.
        return Err(Denial::ServerError);
    };
    let Some(date) = parse_export_date(date_text) else {
        return Err(Denial::BadError(INVALID_DETAIL_MSG.to_owned()));
    };
    let zone = actor_timezone(&pool, &user_id).await?;
    let zone_name = zone.name().to_owned();
    let sea_rows = export_select(&slug, user_id, target_id, &zone_name, date)
        .into_model::<ExportSeaRow>()
        .all(&orm(&pool))
        .await
        .map_err(|_| Denial::ServerError)?;
    let rows: Vec<ExportRowTuple> = sea_rows.into_iter().map(export_sea_to_tuple).collect();
    let csv = render_export_csv(&rows, &zone);
    Ok(Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/csv")
        .header(
            header::CONTENT_DISPOSITION,
            "attachment; filename=\"workspace-user-activity.csv\"",
        )
        .body(axum::body::Body::from(csv))
        .expect("csv response"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::header::HeaderValue;
    use opendash_auth::permissions::ROLE_GUEST;

    const FIXTURE_ROUTES: &str = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../fixtures/app_workspace/handlers/routes.golden.json"
    );

    fn fixture() -> Value {
        let text = std::fs::read_to_string(FIXTURE_ROUTES).expect("F-W24-15 fixture");
        serde_json::from_str(&text).expect("fixture JSON")
    }

    /// Fixture error entries: `(status, body, source)`.
    fn fixture_errors() -> Vec<(u64, Value, String)> {
        let loaded = fixture();
        loaded["errors"]
            .as_array()
            .expect("errors array")
            .iter()
            .map(|entry| {
                (
                    entry["status"].as_u64().unwrap_or_default(),
                    entry["body"].clone(),
                    entry["source"].as_str().unwrap_or_default().to_owned(),
                )
            })
            .collect()
    }

    fn assert_fixture_error(status: u64, body: Value, source_part: &str) {
        let entries = fixture_errors();
        assert!(
            entries
                .iter()
                .any(|(entry_status, entry_body, entry_source)| {
                    *entry_status == status
                        && *entry_body == body
                        && entry_source.contains(source_part)
                }),
            "fixture pins {status} {body} ({source_part})"
        );
    }

    fn json_body(pairs: &[(&str, Value)]) -> InputBody {
        let mut map = Map::new();
        for (key, value) in pairs {
            map.insert((*key).to_owned(), value.clone());
        }
        InputBody {
            is_html: false,
            map,
            files: BTreeMap::new(),
            scalar: None,
        }
    }

    fn str_value(text: &str) -> Value {
        Value::String(text.to_owned())
    }

    fn utc_zone() -> Tz {
        "UTC".parse().expect("UTC zone")
    }

    // -- fixture cross-checks (F-W24-15) ------------------------------------

    #[test]
    fn fixture_pins_my_error_bodies() {
        for (status, body, source) in [
            (
                403,
                serde_json::json!({"error": "Workspace creation is not allowed"}),
                "workspace/base.py:94-98",
            ),
            (
                400,
                serde_json::json!({"error": "Both name and slug are required"}),
                "workspace/base.py:105-109",
            ),
            (
                400,
                serde_json::json!({"error": "The maximum length for name is 80 and for slug is 48"}),
                "workspace/base.py:111-115",
            ),
            (
                400,
                serde_json::json!({"error": "Name cannot contain a URL"}),
                "workspace/base.py:117-121",
            ),
            (
                409,
                serde_json::json!({"slug": "The workspace with the slug already exists"}),
                "workspace/base.py:161-166",
            ),
            (
                400,
                serde_json::json!({"error": "Workspace Slug is required"}),
                "workspace/base.py:247-251",
            ),
            (
                400,
                serde_json::json!({"error": "The required key does not exist."}),
                "workspace/base.py:168-170",
            ),
            (
                400,
                serde_json::json!({"error": "Date is required"}),
                "workspace/base.py:380-381",
            ),
            (
                404,
                serde_json::json!({"error": "The required object does not exist."}),
                "draft.py:190-194",
            ),
        ] {
            assert_fixture_error(status, body, source);
        }
    }

    #[test]
    fn fixture_pins_export_csv_shape() {
        let loaded = fixture();
        let csv = loaded["csv"].as_object().expect("csv notes");
        assert_eq!(
            csv["header"],
            serde_json::json!([
                "Actor name",
                "Issue ID",
                "Project",
                "Created at",
                "Updated at",
                "Action",
                "Field",
                "Old value",
                "New value"
            ])
        );
        assert_eq!(csv["content_type"], "text/csv");
        assert!(csv["filename"]
            .as_str()
            .expect("filename")
            .contains("workspace-user-activity.csv"));
    }

    #[test]
    fn route_paths_match_fixture_table() {
        let loaded = fixture();
        let routes = loaded["routes"].as_array().expect("routes");
        let table: Vec<String> = routes
            .iter()
            .filter_map(|entry| entry.as_str().map(str::to_owned))
            .collect();
        for needle in [
            "W01 GET workspace-slug-check/ -> WorkSpaceAvailabilityCheckEndpoint:get",
            "W02 GET workspaces/ -> WorkSpaceViewSet:list [400 BUG] + POST -> :create",
            "W03 workspaces/<slug>/ -> WorkSpaceViewSet:retrieve+update+partial_update+destroy GET+PUT+PATCH+DELETE",
            "W19 GET+POST workspaces/<slug>/workspace-themes/ -> WorkspaceThemeViewSet:list+create",
            "W20 workspaces/<slug>/workspace-themes/<pk>/ -> WorkspaceThemeViewSet:retrieve+partial_update+destroy GET+PATCH+DELETE",
            "W23 POST workspaces/<slug>/user-activity/<user_id>/export/ -> ExportWorkspaceUserActivityEndpoint:post (CSV;",
        ] {
            assert!(
                table.iter().any(|entry| entry.contains(needle)),
                "fixture pins {needle}"
            );
        }
        assert_eq!(SLUG_CHECK_PATH, "/api/workspace-slug-check/");
        assert_eq!(WORKSPACES_PATH, "/api/workspaces/");
        assert_eq!(THEME_PATH, "/api/workspaces/{slug}/workspace-themes/{pk}/");
        assert_eq!(
            EXPORT_PATH,
            "/api/workspaces/{slug}/user-activity/{user_id}/export/"
        );
    }

    #[test]
    fn uuid_spelling_follows_the_converter() {
        // PIDASHCONV-1713: only the canonical lowercase hyphenated spelling
        // routes; uppercase/simple/braced/urn/garbage 404 at resolution.
        let canonical = "12345678-1234-1234-1234-1234567890ab";
        assert_eq!(
            parse_uuid_path(canonical).unwrap(),
            uuid::Uuid::parse_str(canonical).unwrap()
        );
        for raw in [
            "12345678-1234-1234-1234-1234567890AB",
            "123456781234123412341234567890ab",
            "{12345678-1234-1234-1234-1234567890ab}",
            "urn:uuid:12345678-1234-1234-1234-1234567890ab",
            "xyz",
            "",
        ] {
            assert!(
                matches!(parse_uuid_path(raw), Err(Denial::PageNotFound)),
                "{raw}"
            );
        }
    }

    // -- gate rows + outcomes ------------------------------------------------

    #[test]
    fn gate_rows_cover_all_twelve_routes() {
        assert!(matches!(*gate_for_list(), gates::Gate::CollectionList));
        assert!(matches!(*gate_for_create(), gates::Gate::ClassBase));
        assert!(matches!(*gate_for_retrieve(), gates::Gate::ClassBase));
        assert!(matches!(*gate_for_update(), gates::Gate::ClassBase));
        assert!(matches!(
            *gate_for_partial_update(),
            gates::Gate::BaseThenAllow { .. }
        ));
        assert!(matches!(
            *gate_for_destroy(),
            gates::Gate::BaseThenAllow { .. }
        ));
        assert!(matches!(*gate_for_slug_check(), gates::Gate::Authenticated));
        assert!(matches!(
            *gate_for_my_workspaces(),
            gates::Gate::Authenticated
        ));
        assert!(matches!(*gate_for_theme_list(), gates::Gate::ClassAdmin));
        assert!(matches!(*gate_for_theme_create(), gates::Gate::ClassAdmin));
        assert!(matches!(
            *gate_for_theme_detail("GET"),
            gates::Gate::ClassAdmin
        ));
        assert!(matches!(
            *gate_for_theme_detail("PATCH"),
            gates::Gate::ClassAdmin
        ));
        assert!(matches!(
            *gate_for_theme_detail("DELETE"),
            gates::Gate::ClassAdmin
        ));
        assert!(matches!(*gate_for_export(), gates::Gate::ClassEntity));
        // No PUT row on the theme detail: PUT 405s.
        assert!(gates::gate_for("PUT", "workspaces/<slug>/workspace-themes/<pk>/").is_none());
    }

    #[test]
    fn list_bug_missing_slug_without_membership_consult() {
        let scope = gates::tenant_context("");
        let facts = allow_facts_for("", None, &[]);
        assert!(matches!(
            gates::decide_gate(gate_for_list(), &scope, &facts),
            gates::GateOutcome::MissingSlug
        ));
        assert_eq!(
            gates::MISSING_KEY_BODY,
            "{\"error\":\"The required key does not exist.\"}"
        );
    }

    #[test]
    fn class_outcomes_follow_python_matrix() {
        let scope = gates::tenant_context("acme");
        let member = class_facts_for("acme", Some(ROLE_MEMBER), false);
        let guest = class_facts_for("acme", Some(ROLE_GUEST), false);
        let outsider = class_facts_for("acme", None, false);
        // Create POST passes any login.
        assert!(matches!(
            gates::decide_class_base("POST", &scope, &outsider),
            gates::GateOutcome::Allow
        ));
        // Retrieve GET passes any login (the member scope 404s later).
        assert!(matches!(
            gates::decide_class_base("GET", &scope, &outsider),
            gates::GateOutcome::Allow
        ));
        // PUT: Admin/Member only.
        assert!(matches!(
            gates::decide_class_base("PUT", &scope, &member),
            gates::GateOutcome::Allow
        ));
        assert!(matches!(
            gates::decide_class_base("PUT", &scope, &guest),
            gates::GateOutcome::DenyClass
        ));
        // Class-level bodies differ from decorator bodies.
        assert_eq!(
            gates::CLASS_DENIED_BODY,
            "{\"detail\":\"You do not have permission to perform this action.\"}"
        );
        assert_eq!(
            gates::FORBIDDEN_BODY,
            "{\"error\":\"You don't have the required permissions.\"}"
        );
    }

    #[test]
    fn patch_delete_compose_class_then_admin() {
        let scope = gates::tenant_context("acme");
        let member_allow = allow_facts_for("acme", Some(ROLE_MEMBER), &[ROLE_ADMIN]);
        let member_class = class_facts_for("acme", Some(ROLE_MEMBER), false);
        // Member clears the class step, then the ADMIN decorator denies.
        assert!(matches!(
            gates::decide_base_then_allow("PATCH", &scope, &member_allow, &member_class),
            gates::GateOutcome::Deny
        ));
        let admin_allow = allow_facts_for("acme", Some(ROLE_ADMIN), &[ROLE_ADMIN]);
        let admin_class = class_facts_for("acme", Some(ROLE_ADMIN), true);
        assert!(matches!(
            gates::decide_base_then_allow("DELETE", &scope, &admin_allow, &admin_class),
            gates::GateOutcome::Allow
        ));
        let guest_allow = allow_facts_for("acme", Some(ROLE_GUEST), &[ROLE_ADMIN]);
        let guest_class = class_facts_for("acme", Some(ROLE_GUEST), false);
        assert!(matches!(
            gates::decide_base_then_allow("DELETE", &scope, &guest_allow, &guest_class),
            gates::GateOutcome::DenyClass
        ));
    }

    #[test]
    fn theme_and_export_gates() {
        let scope = gates::tenant_context("acme");
        let member = class_facts_for("acme", Some(ROLE_MEMBER), false);
        let guest = class_facts_for("acme", Some(ROLE_GUEST), false);
        assert!(matches!(
            gates::decide_class_admin(&scope, &member),
            gates::GateOutcome::Allow
        ));
        assert!(matches!(
            gates::decide_class_admin(&scope, &guest),
            gates::GateOutcome::DenyClass
        ));
        // Export POST is a write: Admin/Member only.
        assert!(matches!(
            gates::decide_class_entity("POST", &scope, &member),
            gates::GateOutcome::Allow
        ));
        assert!(matches!(
            gates::decide_class_entity("POST", &scope, &guest),
            gates::GateOutcome::DenyClass
        ));
    }

    #[tokio::test]
    async fn not_allowed_preludes_deny_before_405() {
        // DRF runs initial() before the 405 lookup, so unowned methods
        // deny first: anonymous 401s everywhere, denied members 403,
        // and only survivors see the 405 bytes. The class checks below
        // are the exact calls the per-route 405 handlers make (pool
        // access makes the handlers themselves untestable without a
        // live database). Both denial bodies are lowercase today via
        // the shared consts — PIDASHCONV-708 owns the capital fix, so
        // these literals pin the current bytes truthfully.
        assert!(matches!(actor_user_id(None), Err(Denial::Unauthorized)));
        let response = Denial::Unauthorized.into_response();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(
            response_text(response).await,
            "{\"detail\":\"Authentication credentials were not provided.\"}"
        );
        // Authed PUT/PATCH/DELETE on the collection: the class check
        // runs with workspace_slug=None, so every caller denies ...
        let collection_scope = gates::tenant_context("");
        let no_facts = class_facts_for("", None, false);
        for method in ["PUT", "PATCH", "DELETE"] {
            assert!(
                matches!(
                    gates::decide_class_base(method, &collection_scope, &no_facts),
                    gates::GateOutcome::DenyClass
                ),
                "{method} on the collection denies"
            );
        }
        // ... while POST and the safe methods pass any login ...
        for method in ["POST", "GET", "HEAD"] {
            assert!(
                matches!(
                    gates::decide_class_base(method, &collection_scope, &no_facts),
                    gates::GateOutcome::Allow
                ),
                "{method} on the collection survives to the 405"
            );
        }
        // ... and the denial renders the shared class-denial bytes.
        let denied =
            apply_outcome(gates::GateOutcome::DenyClass).expect_err("deny maps to a response");
        assert_eq!(denied.status(), StatusCode::FORBIDDEN);
        assert_eq!(
            response_text(denied).await,
            "{\"detail\":\"You do not have permission to perform this action.\"}"
        );
        // Outsider GET on export hits the entity safe arm (any
        // membership), outsider writes hit the Admin/Member arm;
        // members survive both.
        let scope = gates::tenant_context("acme");
        let member = class_facts_for("acme", Some(ROLE_MEMBER), false);
        let outsider = class_facts_for("acme", None, false);
        assert!(matches!(
            gates::decide_class_entity("GET", &scope, &outsider),
            gates::GateOutcome::DenyClass
        ));
        assert!(matches!(
            gates::decide_class_entity("PUT", &scope, &outsider),
            gates::GateOutcome::DenyClass
        ));
        assert!(matches!(
            gates::decide_class_entity("GET", &scope, &member),
            gates::GateOutcome::Allow
        ));
        assert!(matches!(
            gates::decide_class_entity("DELETE", &scope, &member),
            gates::GateOutcome::Allow
        ));
        // Guests read but do not write under the entity permission.
        let guest = class_facts_for("acme", Some(ROLE_GUEST), false);
        assert!(matches!(
            gates::decide_class_entity("GET", &scope, &guest),
            gates::GateOutcome::Allow
        ));
        assert!(matches!(
            gates::decide_class_entity("PATCH", &scope, &guest),
            gates::GateOutcome::DenyClass
        ));
        // Theme routes: outsiders deny on every method, members survive.
        assert!(matches!(
            gates::decide_class_admin(&scope, &outsider),
            gates::GateOutcome::DenyClass
        ));
        assert!(matches!(
            gates::decide_class_admin(&scope, &member),
            gates::GateOutcome::Allow
        ));
        // Detail POST/HEAD pass any login (no lookup precedes them).
        assert!(matches!(
            gates::decide_class_base("POST", &scope, &outsider),
            gates::GateOutcome::Allow
        ));
        assert!(matches!(
            gates::decide_class_base("HEAD", &scope, &outsider),
            gates::GateOutcome::Allow
        ));
    }

    #[tokio::test]
    async fn anon_unowned_methods_answer_401_on_every_route() {
        use axum::http::Request;
        use tower::ServiceExt;
        // One unowned method per route (each 405 handler runs at least
        // once): anonymous callers 401 through the router without ever
        // touching the database, so no pool is attached.
        let app = Router::new()
            .merge(routes())
            .with_state(AppState::new("test"));
        for (method, uri) in [
            ("POST", "/api/workspace-slug-check/"),
            ("PUT", "/api/workspaces/"),
            ("POST", "/api/workspaces/acme/"),
            ("DELETE", "/api/users/me/workspaces/"),
            ("PUT", "/api/workspaces/acme/workspace-themes/"),
            (
                "POST",
                "/api/workspaces/acme/workspace-themes/11111111-1111-1111-1111-111111111111/",
            ),
            (
                "GET",
                "/api/workspaces/acme/user-activity/11111111-1111-1111-1111-111111111111/export/",
            ),
            (
                "HEAD",
                "/api/workspaces/acme/user-activity/11111111-1111-1111-1111-111111111111/export/",
            ),
        ] {
            let request = Request::builder()
                .method(method)
                .uri(uri)
                .body(axum::body::Body::empty())
                .expect("test request");
            let response = app.clone().oneshot(request).await.expect("route serves");
            assert_eq!(
                response.status(),
                StatusCode::UNAUTHORIZED,
                "{method} {uri}"
            );
            // Axum strips the body for HEAD (wire-correct: the status
            // and headers still answer); every other method serves it.
            let expected = if method == "HEAD" {
                String::new()
            } else {
                "{\"detail\":\"Authentication credentials were not provided.\"}".to_owned()
            };
            assert_eq!(response_text(response).await, expected, "{method} {uri}");
        }
    }

    // -- body negotiation ----------------------------------------------------

    fn json_headers() -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
        headers
    }

    #[test]
    fn empty_body_decodes_to_empty_object() {
        let input = negotiate_body(&json_headers(), b"", NO_SKIP_BLANK).expect("empty body");
        assert!(!input.is_html);
        assert!(input.json_is_object());
        assert!(input.map.is_empty());
        // Whatever the content type claims.
        let mut headers = HeaderMap::new();
        headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/plain"));
        let input = negotiate_body(&headers, b"", NO_SKIP_BLANK).expect("empty body");
        assert!(input.map.is_empty());
    }

    #[test]
    fn missing_or_unknown_content_type_415s() {
        let response = negotiate_body(&HeaderMap::new(), b"{}", NO_SKIP_BLANK).expect_err("415");
        assert_eq!(response.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);
        let mut headers = HeaderMap::new();
        headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/csv"));
        let response = negotiate_body(&headers, b"a,b", NO_SKIP_BLANK).expect_err("415");
        assert_eq!(response.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);
    }

    #[test]
    fn malformed_json_is_parse_error_400() {
        let response =
            negotiate_body(&json_headers(), b"{oops", NO_SKIP_BLANK).expect_err("parse error");
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }

    #[test]
    fn json_bodies_keep_whole_values() {
        let input =
            negotiate_body(&json_headers(), br#"{"name":"X"}"#, NO_SKIP_BLANK).expect("object");
        assert!(input.json_is_object());
        let input = negotiate_body(&json_headers(), b"[1]", NO_SKIP_BLANK).expect("list");
        assert!(!input.json_is_object());
        assert_eq!(*input.json_scalar(), serde_json::json!([1]));
        let input = negotiate_body(&json_headers(), b"null", NO_SKIP_BLANK).expect("null");
        assert!(input.json_scalar().is_null());
    }

    #[test]
    fn empty_key_objects_stay_objects() {
        // A genuine object containing an "" key is still an object (the
        // non-object sentinel must not collide with it).
        let input = negotiate_body(&json_headers(), br#"{"":1,"name":"X"}"#, NO_SKIP_BLANK)
            .expect("object");
        assert!(input.json_is_object());
        assert_eq!(input.map.len(), 2);
    }

    #[test]
    fn urlencoded_parses_last_wins_with_skip_blank() {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/x-www-form-urlencoded"),
        );
        let input = negotiate_body(
            &headers,
            b"name=A&name=B&timezone=&background_color=&logo=",
            WORKSPACE_SKIP_BLANK,
        )
        .expect("form");
        assert!(input.is_html);
        assert_eq!(input.map["name"], str_value("B"));
        assert!(!input.map.contains_key("timezone"));
        assert!(!input.map.contains_key("background_color"));
        assert_eq!(input.map["logo"], str_value(""));
        assert_eq!(unquote_plus("a+b%20c%2F"), "a b c/");
        assert_eq!(unquote_plus("100%25"), "100%");
    }

    #[test]
    fn multipart_parses_fields_and_file_presence() {
        let boundary = "BOUNDARY";
        let mut headers = HeaderMap::new();
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_str(&format!("multipart/form-data; boundary={boundary}"))
                .expect("ct"),
        );
        let body = format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"name\"\r\n\r\nX\r\n\
             --{boundary}\r\nContent-Disposition: form-data; name=\"colors\"\r\n\r\n\r\n\
             --{boundary}\r\nContent-Disposition: form-data; name=\"logo\"; filename=\"l.png\"\r\nContent-Type: image/png\r\n\r\nBYTES\r\n\
             --{boundary}--\r\n"
        );
        let input = negotiate_body(&headers, body.as_bytes(), THEME_SKIP_BLANK).expect("multipart");
        assert!(input.is_html);
        assert_eq!(input.map["name"], str_value("X"));
        assert!(!input.map.contains_key("colors"));
        assert_eq!(input.files["logo"], "l.png");
        assert!(matches!(input.get("logo"), InputValue::File("l.png")));
        // A missing boundary is the parser-error 500 arm.
        let mut headers = HeaderMap::new();
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("multipart/form-data"),
        );
        let response =
            negotiate_body(&headers, b"--x\r\n\r\n", NO_SKIP_BLANK).expect_err("no boundary");
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    }

    #[test]
    fn json_charset_matrix() {
        assert_eq!(
            decode_json_bytes("{}".as_bytes(), None).expect("default utf-8"),
            "{}"
        );
        assert!(decode_json_bytes(b"\xff", None).is_err());
        assert_eq!(
            decode_json_bytes(b"caf\xe9", Some("latin-1")).expect("latin-1"),
            "caf\u{e9}"
        );
        let lookup = decode_json_bytes(b"{}", Some("utf-16")).expect_err("lookup");
        assert_eq!(lookup, "LOOKUP_ERROR");
        let response = map_decode_error(lookup);
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    }

    // -- Python kernels --------------------------------------------------------

    #[test]
    fn truthiness_matches_python() {
        assert!(!py_truthy(&Value::Null));
        assert!(!py_truthy(&serde_json::json!(false)));
        assert!(py_truthy(&serde_json::json!(true)));
        assert!(!py_truthy(&serde_json::json!(0)));
        assert!(py_truthy(&serde_json::json!(5)));
        assert!(!py_truthy(&serde_json::json!("")));
        assert!(py_truthy(&serde_json::json!("x")));
        assert!(!py_truthy(&serde_json::json!([])));
        assert!(py_truthy(&serde_json::json!([0])));
        assert!(!py_truthy(&serde_json::json!({})));
        assert_eq!(py_len(&serde_json::json!("héllo")), Some(5));
        assert_eq!(py_len(&serde_json::json!([1, 2])), Some(2));
        assert_eq!(py_len(&serde_json::json!(5)), None);
        assert_eq!(py_len(&serde_json::json!(true)), None);
    }

    #[test]
    fn number_strings_match_python_repr() {
        assert_eq!(py_str(&serde_json::json!(5)), "5");
        assert_eq!(py_str(&serde_json::json!(-5)), "-5");
        assert_eq!(py_str(&serde_json::json!(5.5)), "5.5");
        assert_eq!(py_str(&serde_json::json!(1e20)), "1e+20");
        assert_eq!(py_str(&serde_json::json!(0.00001)), "1e-05");
        assert_eq!(py_str(&serde_json::json!(0.0001)), "0.0001");
        assert_eq!(py_str(&serde_json::json!(true)), "True");
        assert_eq!(py_str(&serde_json::json!(null)), "None");
        assert_eq!(py_str(&serde_json::json!([1, "a"])), "[1, 'a']");
        assert_eq!(py_str(&serde_json::json!({"a": 1})), "{'a': 1}");
        assert_eq!(py_repr(&str_value("it's")), "\"it's\"");
        assert_eq!(py_repr(&str_value("a\nb")), "'a\\nb'");
    }

    #[test]
    fn number_strings_echo_big_integers_exactly() {
        // Beyond i64/u64 a digit-only token is a Python `int`, rendered
        // by `str()` exactly; a float-syntax token past f64 range is
        // `inf` (PIDASHCONV-1134).
        let big: Value = serde_json::from_str("1267650600228229401496703205376").unwrap();
        assert_eq!(py_str(&big), "1267650600228229401496703205376");
        let overflow: Value = serde_json::from_str("1e999").unwrap();
        assert_eq!(py_str(&overflow), "inf");
    }

    #[test]
    fn strip_matches_python_on_controls() {
        assert_eq!(py_strip("  x  "), "x");
        assert_eq!(py_strip("\u{1c}\u{85}\u{a0}x\u{85}"), "x");
        assert_eq!(py_strip("   "), "");
    }

    // -- DRF fields ------------------------------------------------------------

    #[test]
    fn char_field_matrix() {
        let missing = validate_char_field(InputValue::Missing, true, false, false, Some(80));
        assert!(matches!(missing, CharOutcome::Error(_)));
        let missing = validate_char_field(InputValue::Missing, false, false, false, Some(80));
        assert!(matches!(missing, CharOutcome::Skip));
        let null = validate_char_field(
            InputValue::Value(&Value::Null),
            false,
            false,
            false,
            Some(80),
        );
        assert!(matches!(null, CharOutcome::Error(_)));
        let blank = validate_char_field(
            InputValue::Value(&str_value("   ")),
            true,
            false,
            false,
            Some(80),
        );
        assert!(matches!(blank, CharOutcome::Error(_)));
        let coerced = validate_char_field(
            InputValue::Value(&serde_json::json!(123)),
            true,
            false,
            false,
            Some(80),
        );
        assert!(matches!(coerced, CharOutcome::Value(text) if text == "123"));
        let trimmed = validate_char_field(
            InputValue::Value(&str_value("  x  ")),
            true,
            false,
            false,
            Some(80),
        );
        assert!(matches!(trimmed, CharOutcome::Value(text) if text == "x"));
        let long = "n".repeat(81);
        let too_long = validate_char_field(
            InputValue::Value(&str_value(&long)),
            true,
            false,
            false,
            Some(80),
        );
        assert!(
            matches!(too_long, CharOutcome::Error(message) if message.contains("no more than 80"))
        );
        let nul = validate_char_field(
            InputValue::Value(&str_value("a\x00b")),
            true,
            false,
            false,
            Some(80),
        );
        assert!(
            matches!(nul, CharOutcome::Error(message) if message == "Null characters are not allowed.")
        );
        let boolean = validate_char_field(
            InputValue::Value(&serde_json::json!(true)),
            true,
            false,
            false,
            Some(80),
        );
        assert!(matches!(boolean, CharOutcome::Error(message) if message == "Not a valid string."));
        let file = validate_char_field(InputValue::File("a.png"), true, false, false, Some(80));
        assert!(matches!(file, CharOutcome::Error(message) if message == "Not a valid string."));
    }

    #[test]
    fn choice_field_has_no_trim_or_blank() {
        let zone = "America/New_York";
        assert!(PYTZ_COMMON_TIMEZONES.contains(&zone));
        let valid = validate_choice_field(InputValue::Value(&str_value(zone)), false);
        assert!(matches!(valid, CharOutcome::Value(_)));
        let padded = validate_choice_field(InputValue::Value(&str_value(" UTC")), false);
        assert!(
            matches!(padded, CharOutcome::Error(message) if message == "\" UTC\" is not a valid choice.")
        );
        let missing = validate_choice_field(InputValue::Missing, false);
        assert!(matches!(missing, CharOutcome::Skip));
    }

    #[test]
    fn datetime_inputs_attach_the_actor_zone() {
        let zone: Tz = "America/New_York".parse().expect("zone");
        let naive = validate_datetime_field(
            InputValue::Value(&str_value("2026-01-01T00:00:00")),
            false,
            true,
            &zone,
        );
        match naive {
            DateTimeOutcome::Value(instant) => {
                assert_eq!(instant.to_rfc3339(), "2026-01-01T05:00:00+00:00");
            }
            _ => panic!("naive parses"),
        }
        let aware = validate_datetime_field(
            InputValue::Value(&str_value("2026-01-01T00:00:00+02:00")),
            false,
            true,
            &zone,
        );
        match aware {
            DateTimeOutcome::Value(instant) => {
                assert_eq!(instant.to_rfc3339(), "2025-12-31T22:00:00+00:00");
            }
            _ => panic!("aware parses"),
        }
        let bad = validate_datetime_field(
            InputValue::Value(&str_value("not-a-date")),
            false,
            true,
            &zone,
        );
        assert!(matches!(bad, DateTimeOutcome::Error(message) if message == DATETIME_INVALID_MSG));
        let gap = validate_datetime_field(
            InputValue::Value(&str_value("2026-03-08T02:30:00")),
            false,
            true,
            &zone,
        );
        assert!(
            matches!(gap, DateTimeOutcome::Error(message) if message == "Invalid datetime for the timezone \"America/New_York\".")
        );
    }

    #[test]
    fn datetime_grammar_covers_verified_live_cases() {
        for text in [
            "2026-01-01T00:00:00",
            "2026-01-01 00:00:00",
            "2026-1-1T1:2",
            "2026-01-01T00:00:00.123456789",
            "2026-01-01T00:00:00,5",
            "20260101T000000",
            "2026-01-01T00:00:00Z",
            "2026-01-01T00:00:00+0200",
            "2026-01-01T00:00:00+02",
            "2026-01-01",
            "2026-01-01x00:00:00",
            "2026-01-01T00:00:00+23:59",
            "2026-W05-3",
            // Hour-only + basic hour-only (strict arm).
            "2026-09-24T10",
            "20260924T10",
            "2026-W01-1T10",
            // Fractions after hour/minute count as seconds micros.
            "2026-09-24T10.5",
            "2026-09-24T10,5",
            "2026-09-24T10:00.5",
            // Hour-only + zone composes.
            "2026-09-24T10+05:00",
            "20260924T10+05:00",
            "2026-09-24T10Z",
            "2026-W01-1T10Z",
            "2026-W01-1T10+05:00",
            "2026W01T10+05:00",
            // Date/time form mixing (strict arm).
            "20260924T05:00",
            "2026-09-24T0500",
            "2026W011T10:00:00",
            "2026-W01-1T100000",
            "2026-W01-1T1000",
            // Week forms: basic + no-day + space sep.
            "2026W011",
            "2026-W01",
            "2026W01",
            "2026-W01T10:00:00",
            "2026W01T100000",
            "2026-W01-1 10:00:00",
            "2026-W01-1T10:00:00+05:00",
            // Any single char separates date and time.
            "2026-09-24.05:00",
            "2026-09-24/05:00",
            "2026-09-24_05:00:00",
            // Trailing whitespace is a regex-arm shape (after `[T ]`).
            "2026-09-24T05:00 ",
            "2026-09-24T05:00\t",
            "2026-09-24T05:00\n",
            "2026-09-24T05:00\r\n",
            "2026-09-24T05:00\u{85}",
            "2026-09-24T05:00\u{1c}",
            "2026-09-24T05:00\u{a0}",
            "2026-09-24T05:00\u{2000}",
            "2026-09-24T05:00 +05:00",
            // Non-padded dates parse via the regex arm (`[T ]` + colon).
            "2026-9-1T05:00",
            "2026-9-1 05:00",
            // Week backtracking: greedy day first, no-day on failure.
            "2026-W01-15:00",
            "2026-W01-12",
            "2026-W01-05:00",
            "2026W01010:00",
            "2026W01500:00",
            "2026-W01-5:00",
            "2026-W01-1-05:00",
            "2026-W01-1X10:00",
            // Single space between fraction-free time and zone.
            "2026-09-24T10 +05:00",
            "20260924T100000 +05:00",
            "2026-W01-1T10 +05:00",
            "2026-09-24T10\t+05:00",
            "2026-09-24T10 Z",
            "2026-09-24X10:00 +05:00",
            // 6+ digit fractions shed a whole space run before the zone.
            "2026-09-24T10:00:00.555555 +05:00",
            "2026-09-24T10:00:00.555555  +05:00",
            "20260924T100000.555555  +05:00",
            "2026-W01-1T10:00:00.555555 +05:00",
            "2026-09-24T10.555555 +05:00",
        ] {
            assert!(parse_drf_datetime(text).is_some(), "{text} parses");
        }
        for text in [
            "2026-13-01T00:00:00",
            "2026-01-01T25:00:00",
            "2026-W5-3",
            "2026-01-01T00:00:00+24:00",
            "2026-01-01t00:00:00z",
            "2026/01/01",
            "not-a-date",
            "",
            "2026-024",
            // Hour-only needs 2 digits; 3-digit and `+` segments 400.
            "2026-09-24T1",
            "20260924T1",
            "2026-09-24T007:00:00",
            "2026-09-24T+1:00:00",
            "2026-09-24T10:+1:00",
            "2026-09-24T10:00:+1",
            "2026-09-24T+10+05:00",
            // Empty segments and fractions 400.
            "2026-09-24T10:",
            "2026-09-24T10:00:",
            "2026-09-24T:00",
            "2026-09-24T10:00:00.",
            "2026-09-24T.5",
            // Mixed 1-digit/strict shapes match neither arm.
            "2026-09-24T1:00.5",
            "2026-09-24T10:0.5",
            // Non-padded date-only and non-padded + non-`[T ]` time 400.
            "2026-9-1",
            "2026-9-1+05:00",
            "2026-9-1X05:00",
            "2026-9-1T0500",
            "2026-9-1T10",
            "2026-9-1T10+05:00",
            "2026-9-1T1:00.5",
            // `Z`-after-date 400s; date-only never carries a zone.
            "2026-09-24Z",
            "2026-W01-1Z",
            "20260924Z",
            // Week times are strict-only (no 1-digit fields).
            "2026-W01-1T1:2:3",
            "2026-W01-1T1:00",
            // Mixed week forms 400.
            "9999-W52-7",
            "9999-W52-6",
            "2026-W011",
            "2026W01-1",
            "2026-W011T10:00:00",
            "2026W01-1T10:00:00",
            // Trailing whitespace outside the regex arm 400s.
            "20260924T100000 ",
            "2026-09-24X05:00 ",
            "2026-W01-1T10:00:00 ",
            "2026-09-24 ",
            "2026-09-24T10 ",
            " 2026-09-24T05:00",
            "2026-09-24T 05:00",
            "2026-09-24T05:00+05:00 ",
            // Zones: malformed tails and unparseable heads 400.
            "2026-09-24T05:00+05:00Z",
            "2026-09-24T10:00:00ZZ",
            "2026-09-24T10:00+9",
            "2026-09-24T10:00+999",
            // Short fractions forbid the space before the zone
            // (strict-only shapes; `T`-colon ones pass via regex).
            "2026-09-24T10.5 +05:00",
            "20260924T100000.55555 +05:00",
            "2026-W01-1T10:00:00.55555 +05:00",
            // Week backtracking still rejects garbage.
            "2026-W01-010:00",
            "2026-W01-50:00",
            // Year 0: `datetime` rejects it (DRF `invalid` arm, probed);
            // chrono would accept it.
            "0000-01-01T10:00",
            "0000-01-01",
            "0000-01-01T10:00Z",
            "0000-01-01T10:00+05:00",
            "00000101T10:00",
            "00000101",
        ] {
            assert!(parse_drf_datetime(text).is_none(), "{text} rejects");
        }
        // Fractions truncate to micros, like CPython.
        match parse_drf_datetime("2026-01-01T00:00:00.123456789").expect("fraction") {
            ParsedDateTime::Naive(naive) => {
                assert_eq!(naive.and_utc().timestamp_subsec_micros(), 123456);
            }
            _ => panic!("naive"),
        }
        // Strict shapes truncate any fraction length; regex-only shapes
        // (a 1-digit field forces the regex) cap at 12 digits (probed).
        assert!(parse_drf_datetime("2026-09-24T10.12345678901234").is_some());
        assert!(parse_drf_datetime("2026-09-24T1:00:00.111111111111").is_some());
        assert!(parse_drf_datetime("2026-09-24T1:00:00.1111111111111").is_none());
    }

    #[test]
    fn datetime_values_match_parse_datetime() {
        // (input, expected naive `YYYY-MM-DDTHH:MM:SS.ffffff` or aware RFC 3339)
        for (text, want) in [
            // `±HH:MM` after the date is separator + naive time, not a zone.
            ("2026-09-24+05:00", "2026-09-24T05:00:00.000000"),
            ("2026-09-24+05:30", "2026-09-24T05:30:00.000000"),
            ("2026-09-24-05:00", "2026-09-24T05:00:00.000000"),
            ("2026-09-24+05", "2026-09-24T05:00:00.000000"),
            ("2026-09-24+0500", "2026-09-24T05:00:00.000000"),
            ("2026-09-24X05:00", "2026-09-24T05:00:00.000000"),
            ("20260924+05:00", "2026-09-24T05:00:00.000000"),
            ("20260924-05:00", "2026-09-24T05:00:00.000000"),
            ("2026-W01-1+05:00", "2025-12-29T05:00:00.000000"),
            ("2026-W01-1-05:00", "2025-12-29T05:00:00.000000"),
            ("2026-W01+05:00", "2025-12-29T05:00:00.000000"),
            ("2026W011+05:00", "2025-12-29T05:00:00.000000"),
            ("2026-09-24+00:00", "2026-09-24T00:00:00.000000"),
            // Monday default for no-day weeks.
            ("2026-W01", "2025-12-29T00:00:00.000000"),
            ("2026W01", "2025-12-29T00:00:00.000000"),
            ("2026W01T10", "2025-12-29T10:00:00.000000"),
            ("2026-W01T10", "2025-12-29T10:00:00.000000"),
            // Fractions after hour/minute are seconds micros.
            ("2026-09-24T10.5", "2026-09-24T10:00:00.500000"),
            ("2026-09-24T10,5", "2026-09-24T10:00:00.500000"),
            ("2026-09-24T10:00.5", "2026-09-24T10:00:00.500000"),
            ("20260924T1000.5", "2026-09-24T10:00:00.500000"),
            ("2026-W01-1T10.5", "2025-12-29T10:00:00.500000"),
            // Week backtracking values (greedy wins ties).
            ("2026-W01-15:00", "2025-12-29T15:00:00.000000"),
            ("2026-W01-12", "2025-12-29T12:00:00.000000"),
            ("2026W01010:00", "2025-12-29T10:00:00.000000"),
            ("2026W01500:00", "2025-12-29T00:00:00.000000"),
            ("2026-W01-5:00", "2026-01-02T00:00:00.000000"),
        ] {
            match parse_drf_datetime(text).expect("parses") {
                ParsedDateTime::Naive(naive) => {
                    assert_eq!(
                        naive.format("%Y-%m-%dT%H:%M:%S%.6f").to_string(),
                        want,
                        "{text}"
                    );
                }
                ParsedDateTime::Aware(_) => panic!("{text} is naive"),
            }
        }
        for (text, want) in [
            ("2026-09-24T10+05:00", "2026-09-24T05:00:00+00:00"),
            ("2026-09-24T10Z", "2026-09-24T10:00:00+00:00"),
            ("2026-09-24+05:00Z", "2026-09-24T05:00:00+00:00"),
            ("2026-W01-1T10Z", "2025-12-29T10:00:00+00:00"),
            ("2026-09-24T05:00.5+05:00", "2026-09-24T00:00:00.500+00:00"),
            ("2026-09-24T05:00 +05:00", "2026-09-24T00:00:00+00:00"),
        ] {
            match parse_drf_datetime(text).expect("parses") {
                ParsedDateTime::Aware(instant) => {
                    assert_eq!(
                        instant.to_rfc3339_opts(chrono::SecondsFormat::AutoSi, false),
                        want,
                        "{text}"
                    );
                }
                ParsedDateTime::Naive(_) => panic!("{text} is aware"),
            }
        }
    }

    #[test]
    fn datetime_accepted_gaps_stay_pinned() {
        // Probed Django-200 shapes this port answers 400, each an
        // accepted pathological gap (see `parse_drf_datetime` docs).
        // Pinned so they cannot drift silently.
        for text in [
            // Regex `$` matches before a single trailing `\n` after a
            // zone (same quirk as the export-date `\n` gap).
            "2026-09-24T10:00Z\n",
            "2026-09-24T10:00+05:00\n",
            "2026-9-1T1:2:3 +05:00\n",
            // `fromisoformat` junk-before-zone tolerance: a trailing
            // colon, stray letters/digits, or non-space chars after a
            // long fraction are skipped before the zone.
            "2026-09-24T10:Z",
            "2026-09-24T10:+05:00",
            "2026-09-24T10X+05:00",
            "2026-09-24T105+05:00",
            "2026-09-24T10:00:00.555555X+05:00",
            "2026-W01-1T10:00:00.555555\u{85}+05:00",
            "2026-W01-1T10:Z",
        ] {
            assert!(parse_drf_datetime(text).is_none(), "{text} gap stays 400");
        }
        // Export twin of the `\n` gap (D2): `date_re$` matches before
        // it, so Django 200s; this port 400s.
        assert!(parse_export_date("2026-09-24\n").is_none());
    }

    #[test]
    fn datetime_iso8601_literal_fallback() {
        // PIDASHCONV-773: DRF `to_internal_value` falls through to
        // `strptime(value, 'iso-8601')` when `parse_datetime` returns None;
        // the literal matches case-insensitively and yields naive
        // 1900-01-01 (the caller attaches the request zone; probed live
        // both backends).
        let utc = chrono_tz::UTC;
        for text in [
            "iso-8601", "ISO-8601", "Iso-8601", "iSo-8601", "isO-8601", "ISo-8601", "IsO-8601",
            "iSO-8601",
        ] {
            match parse_drf_datetime(text).expect(text) {
                ParsedDateTime::Naive(naive) => assert_eq!(
                    naive.format("%Y-%m-%dT%H:%M:%S").to_string(),
                    "1900-01-01T00:00:00",
                    "{text:?}"
                ),
                ParsedDateTime::Aware(_) => panic!("{text:?} is naive"),
            }
            let value = Value::String(text.to_owned());
            match validate_datetime_field(InputValue::Value(&value), false, true, &utc) {
                DateTimeOutcome::Value(instant) => assert_eq!(
                    instant.to_rfc3339(),
                    "1900-01-01T00:00:00+00:00",
                    "{text:?}"
                ),
                _ => panic!("{text:?} validates"),
            }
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
            assert!(parse_drf_datetime(text).is_none(), "{text:?}");
        }
    }

    #[test]
    fn datetime_multibyte_inputs_reject_without_panic() {
        // Multibyte chars at slicing positions reject (Django 400s), never panic.
        assert!(parse_drf_datetime("20260101Taéa").is_none());
        assert!(parse_drf_datetime("2026-W05-éa").is_none());
        assert!(parse_hms_basic("aéa").is_none());
        assert!(parse_week_datetime("2026-W05-éa").is_none());
    }

    #[test]
    fn pk_miss_echoes_original_string() {
        // UUID misses echo the pre-prep input verbatim (DRF `does_not_exist`
        // renders `pk_value=data`), never normalized lowercase.
        let upper = "AAAAAAAA-1111-1111-1111-111111111111";
        let candidate: uuid::Uuid = upper.parse().expect("uuid");
        assert_eq!(
            py_pk_display(&Value::String(upper.to_owned()), &candidate),
            upper
        );
        let urn = "urn:uuid:aaaaaaaa-1111-1111-1111-111111111111";
        let candidate: uuid::Uuid = urn.parse().expect("urn uuid");
        assert_eq!(
            py_pk_display(&Value::String(urn.to_owned()), &candidate),
            urn
        );
        assert_eq!(
            py_pk_display(&serde_json::json!(7), &uuid::Uuid::nil()),
            "7"
        );
    }

    #[test]
    fn theme_validation_matches_contract_bodies() {
        let zone = utc_zone();
        // `{}`: `deleted_at` first, then `name` (field order).
        let errors = validate_theme_input(&json_body(&[]), &zone, false)
            .expect("no transport")
            .expect_err("missing fields");
        assert_eq!(
            errors,
            vec![
                (
                    "deleted_at".to_owned(),
                    vec!["This field is required.".to_owned()]
                ),
                (
                    "name".to_owned(),
                    vec!["This field is required.".to_owned()]
                ),
            ]
        );
        // Name alone still needs `deleted_at` (uniqueness forcing).
        let errors = validate_theme_input(&json_body(&[("name", str_value("T"))]), &zone, false)
            .expect("no transport")
            .expect_err("deleted_at required");
        assert_eq!(
            errors,
            vec![(
                "deleted_at".to_owned(),
                vec!["This field is required.".to_owned()]
            )]
        );
        // Partial skips the forcing.
        let valid = validate_theme_input(&json_body(&[("name", str_value("T"))]), &zone, true)
            .expect("no transport")
            .expect("partial valid");
        assert_eq!(valid.name, Some("T".to_owned()));
        assert!(valid.deleted_at.is_none());
        // `colors` passes JSON through raw, rejects null.
        let valid = validate_theme_input(
            &json_body(&[
                ("name", str_value("T")),
                ("deleted_at", Value::Null),
                ("colors", str_value("x")),
            ]),
            &zone,
            false,
        )
        .expect("no transport")
        .expect("colors passthrough");
        assert_eq!(valid.colors, Some(str_value("x")));
        let errors = validate_theme_input(
            &json_body(&[
                ("name", str_value("T")),
                ("deleted_at", Value::Null),
                ("colors", Value::Null),
            ]),
            &zone,
            false,
        )
        .expect("no transport")
        .expect_err("colors null");
        assert_eq!(
            errors,
            vec![(
                "colors".to_owned(),
                vec!["This field may not be null.".to_owned()]
            )]
        );
    }

    #[test]
    fn theme_form_colors_parse_json_strings() {
        let zone = utc_zone();
        let mut map = Map::new();
        map.insert("name".to_owned(), str_value("T"));
        map.insert("deleted_at".to_owned(), str_value(""));
        map.insert("colors".to_owned(), str_value("{\"a\": 1}"));
        let body = InputBody {
            is_html: true,
            map,
            files: BTreeMap::new(),
            scalar: None,
        };
        let valid = validate_theme_input(&body, &zone, false)
            .expect("no transport")
            .expect("form valid");
        assert_eq!(valid.deleted_at, Some(None));
        assert_eq!(valid.colors, Some(serde_json::json!({"a": 1})));
    }

    // -- top-level bodies ------------------------------------------------------

    async fn response_text(response: Response) -> String {
        let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
            .await
            .expect("body bytes");
        String::from_utf8(bytes.to_vec()).expect("body text")
    }

    #[tokio::test]
    async fn non_object_body_messages() {
        for (value, expected) in [
            (
                serde_json::json!(null),
                "{\"non_field_errors\":[\"No data provided\"]}",
            ),
            (
                serde_json::json!([1]),
                "{\"non_field_errors\":[\"Invalid data. Expected a dictionary, but got list.\"]}",
            ),
            (
                serde_json::json!("x"),
                "{\"non_field_errors\":[\"Invalid data. Expected a dictionary, but got str.\"]}",
            ),
            (
                serde_json::json!(5),
                "{\"non_field_errors\":[\"Invalid data. Expected a dictionary, but got int.\"]}",
            ),
            (
                serde_json::json!(5.5),
                "{\"non_field_errors\":[\"Invalid data. Expected a dictionary, but got float.\"]}",
            ),
            (
                serde_json::json!(true),
                "{\"non_field_errors\":[\"Invalid data. Expected a dictionary, but got bool.\"]}",
            ),
        ] {
            let response = non_object_body_response(&value);
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
            assert_eq!(response_text(response).await, expected);
        }
    }

    #[tokio::test]
    async fn method_not_allowed_names_the_method() {
        let response = method_not_allowed_response("GET", ALLOW_EXPORT);
        assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
        assert_eq!(
            response.headers()[header::ALLOW],
            HeaderValue::from_static(ALLOW_EXPORT)
        );
        let body = response_text(response).await;
        assert_eq!(body, "{\"detail\":\"Method \\\"GET\\\" not allowed.\"}");
        // Glyph-proof guard: the DRF key is lowercase-d (byte 100, not
        // 68) — letter-case glyphs misled four runs here (PIDASHCONV-708).
        assert_eq!(body.as_bytes()[2], 100);
        let response = unsupported_media_type("text/csv");
        assert_eq!(response.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);
        assert_eq!(
            response_text(response).await,
            "{\"detail\":\"Unsupported media type \\\"text/csv\\\" in request.\"}"
        );
        // Attacker-controlled content types escape like the renderer.
        let response = unsupported_media_type("a\"b\\c");
        assert_eq!(response.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);
        assert_eq!(
            response_text(response).await,
            "{\"detail\":\"Unsupported media type \\\"a\\\"b\\\\c\\\" in request.\"}"
        );
        for (model, want) in [
            ("Workspace", "No Workspace matches the given query."),
            (
                "WorkspaceTheme",
                "No WorkspaceTheme matches the given query.",
            ),
        ] {
            let response = detail_not_found_response(model);
            assert_eq!(response.status(), StatusCode::NOT_FOUND);
            assert_eq!(
                response_text(response).await,
                format!("{{{:?}:{:?}}}", "detail", want)
            );
        }
        let response = class_denied_response();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }

    // -- search ----------------------------------------------------------------

    #[test]
    fn search_terms_follow_smart_split() {
        let terms = |raw: &str| search_terms(raw).expect("terms");
        assert_eq!(terms("Acme"), vec!["Acme".to_owned()]);
        assert_eq!(terms(""), Vec::<String>::new());
        assert_eq!(terms("  , ,"), Vec::<String>::new());
        assert_eq!(
            terms("foo,bar  baz"),
            vec!["foo".to_owned(), "bar".to_owned(), "baz".to_owned()]
        );
        assert_eq!(
            terms("\"foo bar\" baz"),
            vec!["foo bar".to_owned(), "baz".to_owned()]
        );
        assert_eq!(terms("'it\\'s'"), vec!["it's".to_owned()]);
        assert_eq!(escape_like("100%_x\\y"), "100\\%\\_x\\\\y");
    }

    #[tokio::test]
    async fn search_terms_reject_nul_like_drf() {
        // Probed: stock `SearchFilter.get_search_terms` raises through
        // `ProhibitNullCharactersValidator` before `smart_split` runs —
        // 400 with the bare message list, never a 500 and never a
        // NUL-stripped 200.
        for raw in ["a\x00b", "\x00"] {
            let response = search_terms(raw).expect_err("NUL rejects");
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
            assert_eq!(
                response_text(response).await,
                "[\"Null characters are not allowed.\"]"
            );
        }
    }

    // -- export ----------------------------------------------------------------

    #[test]
    fn export_date_parsing_matches_parse_date() {
        assert!(parse_export_date("2026-09-24").is_some());
        assert!(parse_export_date("2026-9-4").is_some());
        assert!(parse_export_date("20260924").is_some());
        assert!(parse_export_date("2026-13-01").is_none());
        assert!(parse_export_date("2026-02-30").is_none());
        assert!(parse_export_date("xyz").is_none());
        assert!(parse_export_date("").is_none());
        assert!(parse_export_date("2026-09-24T00:00").is_none());
        // Grammar gaps (every shape probed via `DateField.to_python`,
        // Django 4.2.30): dashed years 1-999 are valid ...
        assert!(parse_export_date("0001-01-01").is_some());
        assert!(parse_export_date("0001-1-1").is_some());
        assert!(parse_export_date("00010101").is_some());
        // ... 3-digit month/day segments are not ...
        assert!(parse_export_date("2026-007-04").is_none());
        assert!(parse_export_date("2026-07-004").is_none());
        assert!(parse_export_date("2026-1-111").is_none());
        // ... and year 0 is not, in either arm.
        assert!(parse_export_date("0000-01-01").is_none());
        assert!(parse_export_date("00000101").is_none());
        // Still rejected: non-4-digit years, `+` (Rust's int parser
        // would accept it, Django's `\d` never does), padding.
        assert!(parse_export_date("999-01-01").is_none());
        assert!(parse_export_date("10000-01-01").is_none());
        assert!(parse_export_date("+2026-01-01").is_none());
        assert!(parse_export_date("2026-+1-01").is_none());
        assert!(parse_export_date(" 2026-01-01").is_none());
        assert!(parse_export_date("2026-01-01 ").is_none());
        assert!(parse_export_date("2026-00-10").is_none());
        assert!(parse_export_date("2026-01-00").is_none());
        // ISO week dates (every shape probed via model
        // `DateField.to_python`, Django 4.2.30): all four forms parse
        // to the ISO Monday-anchored date ...
        for text in ["2026-W01-1", "2026W011", "2026-W01", "2026W01"] {
            assert_eq!(
                parse_export_date(text),
                chrono::NaiveDate::from_ymd_opt(2025, 12, 29),
                "{text}"
            );
        }
        assert_eq!(
            parse_export_date("2026-W52-7"),
            chrono::NaiveDate::from_ymd_opt(2026, 12, 27)
        );
        // ... and every malformed week shape 400s.
        for text in [
            "2026-w01-1",
            "2026-W1-1",
            "2026-W00-1",
            "2026-W01-0",
            "2026-W01-8",
            "0000-W01-1",
            "9999-W52-7",
            "9999-W52-6",
            "2026-W011",
            "2026W01-1",
            "2026-W01-1 ",
            "2026-W01-1x",
        ] {
            assert!(parse_export_date(text).is_none(), "{text} rejects");
        }
    }

    #[test]
    fn csv_rendering_is_quote_all_crlf() {
        let zone = utc_zone();
        let created = chrono::DateTime::parse_from_rfc3339("2026-09-24T10:11:12.500000+00:00")
            .expect("csv instant")
            .with_timezone(&chrono::Utc);
        let rows: Vec<ExportRowTuple> = vec![(
            "=cmd|'/c calc'!A0".to_owned(),
            "ENG".to_owned(),
            "Pro\"ject".to_owned(),
            Some(7),
            created,
            created,
            "created".to_owned(),
            None,
            Some("-5".to_owned()),
            Some("a\"b".to_owned()),
        )];
        let csv = render_export_csv(&rows, &zone);
        let expected = concat!(
            "\"Actor name\",\"Issue ID\",\"Project\",\"Created at\",\"Updated at\",\"Action\",\"Field\",\"Old value\",\"New value\"\r\n",
            "\"'=cmd|'/c calc'!A0\",\"ENG - 7\",\"Pro\"\"ject\",\"2026-09-24 10:11:12.500000+00:00\",\"2026-09-24 10:11:12.500000+00:00\",\"created\",\"\",\"'-5\",\"a\"\"b\"\r\n",
        );
        assert_eq!(csv, expected);
    }

    #[test]
    fn csv_datetimes_render_utc_regardless_of_zone() {
        let zone: Tz = "America/New_York".parse().expect("zone");
        let instant = chrono::DateTime::parse_from_rfc3339("2026-01-01T05:00:00+00:00")
            .expect("instant")
            .with_timezone(&chrono::Utc);
        assert_eq!(
            format_csv_datetime(&instant, &zone),
            "2026-01-01 05:00:00+00:00"
        );
        assert_eq!(sanitize_csv_value("+1"), "'+1");
        assert_eq!(sanitize_csv_value("ok"), "ok");
    }

    // -- SeaORM statement shapes (no database) --------------------------------

    fn sql_of<E: sea_orm::EntityTrait>(select: sea_orm::Select<E>) -> String {
        use sea_orm::QueryTrait;
        select.build(DbBackend::Postgres).to_string()
    }

    #[test]
    fn workspace_detail_select_keeps_joins_and_annotations() {
        let user = uuid::Uuid::nil();
        let filters = ListFilters {
            search_patterns: vec!["%acme%".to_owned()],
            owner_id: Some(user),
        };
        let sql = sql_of(workspace_detail_select(&filters, true, user, Some("acme")));
        assert!(sql.contains(r#"INNER JOIN "users""#), "{sql}");
        assert!(sql.contains(r#"INNER JOIN "workspace_members""#), "{sql}");
        assert!(sql.contains(r#""total_members""#), "{sql}");
        assert!(sql.contains("UPPER("), "{sql}");
        assert!(sql.contains("LIKE"), "{sql}");
        // No DISTINCT on R1; the membership join carries no
        // `deleted_at` guard (Django never scopes join tables).
        assert!(!sql.contains("DISTINCT"), "{sql}");
        assert!(sql.contains(r#""workspaces"."slug""#), "{sql}");
        assert!(sql.contains(r#""workspaces"."name" ASC"#), "{sql}");
        assert!(sql.contains(r#""workspace_members"."is_active""#), "{sql}");
        assert!(
            !sql.contains(r#""workspace_members"."deleted_at" IS NULL"#),
            "{sql}"
        );
    }

    #[test]
    fn my_workspaces_select_keeps_distinct_and_role() {
        let user = uuid::Uuid::nil();
        let filters = ListFilters {
            search_patterns: Vec::new(),
            owner_id: None,
        };
        let sql = sql_of(my_workspaces_select(&filters, user));
        assert!(sql.contains("DISTINCT"), "{sql}");
        assert!(sql.contains(r#""total_members""#), "{sql}");
        assert!(sql.contains(r#""role""#), "{sql}");
        assert!(sql.contains(r#""workspaces"."created_at" DESC"#), "{sql}");
        // R2 has no owner join.
        assert!(
            !sql.contains(r#"INNER JOIN "users" ON "workspaces"."owner_id""#),
            "{sql}"
        );
    }

    #[test]
    fn theme_select_keeps_slug_join_and_order() {
        let list = sql_of(theme_select("acme", None));
        assert!(list.contains(r#"INNER JOIN "workspaces""#), "{list}");
        assert!(
            list.contains(r#""workspace_themes"."deleted_at" IS NULL"#),
            "{list}"
        );
        assert!(list.contains(r#""workspaces"."slug""#), "{list}");
        assert!(
            list.contains(r#""workspace_themes"."created_at" DESC"#),
            "{list}"
        );
        let detail = sql_of(theme_select("acme", Some(uuid::Uuid::nil())));
        assert!(detail.contains(r#""workspace_themes"."id""#), "{detail}");
    }

    #[test]
    fn export_select_keeps_joins_aliases_and_cap() {
        let date = chrono::NaiveDate::from_ymd_opt(2026, 9, 24).unwrap();
        let sql = sql_of(export_select(
            "acme",
            uuid::Uuid::nil(),
            uuid::Uuid::nil(),
            "UTC",
            date,
        ));
        for needle in [
            r#"INNER JOIN "users""#,
            r#"INNER JOIN "projects""#,
            r#"INNER JOIN "project_members""#,
            r#"INNER JOIN "workspaces""#,
            r#"LEFT JOIN "issues""#,
            r#""display_name""#,
            r#""identifier""#,
            r#""project_name""#,
            r#""sequence_id""#,
            "AT TIME ZONE",
            r#""issue_activities"."deleted_at" IS NULL"#,
            r#""issue_activities"."created_at" DESC"#,
            "LIMIT 10000",
        ] {
            assert!(sql.contains(needle), "{needle} in {sql}");
        }
    }

    #[test]
    fn membership_scalars_keep_live_scope() {
        let user = uuid::Uuid::nil();
        let outer = SqlQuery::select()
            .expr_as(membership_role_scalar("acme", user), Alias::new("role"))
            .expr_as(
                membership_admin_exists("acme", user),
                Alias::new("admin_unfiltered"),
            )
            .to_owned();
        let sql = DbBackend::Postgres.build(&outer).to_string();
        assert!(sql.contains(r#""workspace_members""#), "{sql}");
        assert!(sql.contains(r#""workspaces""#), "{sql}");
        assert!(sql.contains(r#""is_active""#), "{sql}");
        assert!(sql.contains("EXISTS"), "{sql}");
        assert!(sql.contains(r#""role""#), "{sql}");
        assert!(sql.contains(r#""admin_unfiltered""#), "{sql}");
    }

    #[test]
    fn invalid_uuid_message_uses_curly_quotes() {
        assert_eq!(
            invalid_uuid_message("xyz"),
            "\u{201c}xyz\u{201d} is not a valid UUID."
        );
    }

    #[test]
    fn random_colors_match_hexdigits_shape() {
        for _ in 0..50 {
            let color = random_background_color();
            assert_eq!(color.len(), 7);
            assert!(color.starts_with('#'));
            assert!(color[1..]
                .bytes()
                .all(|byte| "0123456789abcdefABCDEF".contains(byte as char)));
        }
    }

    #[test]
    fn create_envelope_appends_annotations_last() {
        let zone = utc_zone();
        let instant = chrono::DateTime::parse_from_rfc3339("2026-01-01T00:00:00+00:00")
            .expect("instant")
            .with_timezone(&chrono::Utc);
        let id = uuid::Uuid::nil();
        let data = WorkspaceRowData {
            id,
            created_at: instant,
            updated_at: instant,
            deleted_at: None,
            name: "Acme".to_owned(),
            logo: None,
            slug: "acme".to_owned(),
            organization_size: None,
            timezone: "UTC".to_owned(),
            background_color: "#FF0000".to_owned(),
            created_by_id: Some(id),
            updated_by_id: None,
            logo_asset_id: None,
            owner_id: id,
            total_members: None,
            role: None,
        };
        let mut rendered = render_workspace_data(&data, None, &zone).expect("render");
        let keys_before: Vec<String> = rendered
            .as_object()
            .expect("object")
            .keys()
            .cloned()
            .collect();
        assert!(!keys_before.contains(&"total_members".to_owned()));
        assert!(!keys_before.contains(&"role".to_owned()));
        rendered
            .as_object_mut()
            .expect("object")
            .insert("total_members".to_owned(), Value::from(1));
        rendered
            .as_object_mut()
            .expect("object")
            .insert("role".to_owned(), Value::from(20));
        let keys: Vec<String> = rendered
            .as_object()
            .expect("object")
            .keys()
            .cloned()
            .collect();
        assert_eq!(keys[keys.len() - 2], "total_members");
        assert_eq!(keys[keys.len() - 1], "role");
    }

    #[test]
    fn detail_rows_carry_total_members_without_role() {
        let zone = utc_zone();
        let instant = chrono::DateTime::parse_from_rfc3339("2026-01-01T00:00:00+00:00")
            .expect("instant")
            .with_timezone(&chrono::Utc);
        let id = uuid::Uuid::nil();
        let data = WorkspaceRowData {
            id,
            created_at: instant,
            updated_at: instant,
            deleted_at: None,
            name: "Acme".to_owned(),
            logo: None,
            slug: "acme".to_owned(),
            organization_size: None,
            timezone: "UTC".to_owned(),
            background_color: "#FF0000".to_owned(),
            created_by_id: Some(id),
            updated_by_id: None,
            logo_asset_id: None,
            owner_id: id,
            total_members: Some(3),
            role: None,
        };
        let rendered = render_workspace_data(&data, None, &zone).expect("render");
        let object = rendered.as_object().expect("object");
        assert_eq!(object["total_members"], serde_json::json!(3));
        assert!(!object.contains_key("role"));
    }

    // -- Live SeaORM queries (temp tables on a one-connection pool) -----------

    async fn exec(pool: &sqlx::PgPool, sql: &str) {
        sqlx::query(sql).execute(pool).await.expect("exec");
    }

    /// Every migrated read/write on one-connection-pool temp copies.
    #[tokio::test]
    async fn live_workspace_queries() {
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
            "users",
            "workspaces",
            "workspace_members",
            "workspace_themes",
            "file_assets",
            "projects",
            "project_members",
            "issues",
            "issue_activities",
        ] {
            exec(
                &pool,
                &format!("CREATE TEMP TABLE {table} AS SELECT * FROM public.{table} WITH NO DATA"),
            )
            .await;
        }
        let (ws, owner, member, bot, ghost, dead) = (
            uuid::Uuid::new_v4(),
            uuid::Uuid::new_v4(),
            uuid::Uuid::new_v4(),
            uuid::Uuid::new_v4(),
            uuid::Uuid::new_v4(),
            uuid::Uuid::new_v4(),
        );
        let (project, issue, theme_live, theme_dead) = (
            uuid::Uuid::new_v4(),
            uuid::Uuid::new_v4(),
            uuid::Uuid::new_v4(),
            uuid::Uuid::new_v4(),
        );
        let asset_logo = uuid::Uuid::new_v4();
        // Seed users: owner/member/bot/ghost/dead; ghost is inactive,
        // dead is soft-deleted-but-active, bot is excluded from counts.
        for sql in [
            format!("INSERT INTO users (id, user_timezone, is_bot, display_name) VALUES ('{owner}', 'UTC', false, 'Owner'), ('{member}', 'Asia/Tokyo', false, 'Member'), ('{bot}', 'UTC', true, 'Bot')"),
            format!("INSERT INTO workspaces (id, created_at, updated_at, name, logo, slug, organization_size, timezone, background_color, created_by_id, owner_id, updated_by_id) VALUES ('{ws}', now(), now(), 'Acme', NULL, 'acme', NULL, 'UTC', '#FF0000', '{owner}', '{owner}', NULL), (gen_random_uuid(), now(), now(), 'Gone', NULL, 'gone', NULL, 'UTC', '#000000', '{owner}', '{owner}', NULL)"),
        ] {
            exec(&pool, &sql).await;
        }
        // Memberships: owner (20 live), member (15 live), bot (20 live
        // but bot), ghost (20 inactive -> role miss, admin hit via the
        // `is_active`-dropping EXISTS), dead (20 active but
        // soft-deleted -> both miss).
        for sql in [
            format!("INSERT INTO workspace_members (id, workspace_id, member_id, role, is_active, deleted_at) VALUES (gen_random_uuid(), '{ws}', '{owner}', 20, true, NULL), (gen_random_uuid(), '{ws}', '{member}', 15, true, NULL), (gen_random_uuid(), '{ws}', '{bot}', 20, true, NULL), (gen_random_uuid(), '{ws}', '{ghost}', 20, false, NULL), (gen_random_uuid(), '{ws}', '{dead}', 20, true, now())"),
            format!("INSERT INTO file_assets (id, entity_type, workspace_id, project_id, issue_id, deleted_at) VALUES ('{asset_logo}', 'WORKSPACE_LOGO', '{ws}', NULL, NULL, NULL)"),
            format!("INSERT INTO workspace_themes (id, created_at, updated_at, name, colors, actor_id, created_by_id, updated_by_id, workspace_id, deleted_at) VALUES ('{theme_live}', now(), now(), 'Live', '{{}}'::jsonb, '{owner}', '{owner}', NULL, '{ws}', NULL), ('{theme_dead}', now(), now(), 'Dead', '{{}}'::jsonb, '{owner}', '{owner}', NULL, '{ws}', now())"),
            format!("INSERT INTO projects (id, identifier, name, workspace_id) VALUES ('{project}', 'ENG', 'Eng', '{ws}')"),
            format!("INSERT INTO project_members (id, project_id, member_id, is_active, deleted_at) VALUES (gen_random_uuid(), '{project}', '{member}', true, NULL)"),
            format!("INSERT INTO issues (id, sequence_id) VALUES ('{issue}', 7)"),
            format!("INSERT INTO issue_activities (id, created_at, updated_at, verb, field, old_value, new_value, project_id, workspace_id, actor_id, issue_id, deleted_at) VALUES (gen_random_uuid(), '2026-09-24T12:00:00Z', now(), 'created', 'state', 'a', 'b', '{project}', '{ws}', '{member}', '{issue}', NULL), (gen_random_uuid(), '2026-09-24T12:00:00Z', now(), 'created', 'comment', NULL, NULL, '{project}', '{ws}', '{member}', '{issue}', NULL), (gen_random_uuid(), '2026-08-01T12:00:00Z', now(), 'created', NULL, NULL, NULL, '{project}', '{ws}', '{member}', '{issue}', NULL)"),
        ] {
            exec(&pool, &sql).await;
        }
        // Timezone + membership gates.
        assert_eq!(
            actor_timezone(&pool, &member).await.expect("tz").name(),
            "Asia/Tokyo"
        );
        assert_eq!(
            membership_facts(&pool, "acme", &member)
                .await
                .expect("facts"),
            (Some(15), false)
        );
        assert_eq!(
            membership_facts(&pool, "acme", &ghost)
                .await
                .expect("facts"),
            (None, true)
        );
        assert_eq!(
            membership_facts(&pool, "acme", &dead).await.expect("facts"),
            (None, false)
        );
        assert!(actor_timezone(&pool, &uuid::Uuid::new_v4()).await.is_err());
        // R1 detail: one row, count excludes bot/inactive/soft-deleted
        // (owner + member only), role key absent (None).
        let bare = ListFilters {
            search_patterns: Vec::new(),
            owner_id: None,
        };
        let detail = fetch_workspace_rows(
            &pool,
            workspace_detail_select(&bare, true, member, Some("acme")),
        )
        .await
        .expect("detail");
        assert_eq!(detail.len(), 1);
        assert_eq!(detail[0].slug, "acme");
        assert_eq!(detail[0].total_members, Some(2));
        assert_eq!(detail[0].role, None);
        // R2: distinct newest-first with role annotation.
        let mine = fetch_workspace_rows(&pool, my_workspaces_select(&bare, member))
            .await
            .expect("mine");
        assert_eq!(mine.len(), 1);
        assert_eq!(mine[0].role, Some(15));
        // `?search=` upper-LIKE + `?owner=` filters via parse.
        let mut search_q = QueryMap::new();
        search_q.insert(
            "search".to_owned(),
            opendash_compat::http::OneOrMany::One("acm".to_owned()),
        );
        let filters = parse_list_filters(&pool, &search_q).await.expect("search");
        assert_eq!(filters.search_patterns.len(), 1);
        let hit = fetch_workspace_rows(
            &pool,
            workspace_detail_select(&filters, true, member, Some("acme")),
        )
        .await
        .expect("search hit");
        assert_eq!(hit.len(), 1);
        let mut miss_q = QueryMap::new();
        miss_q.insert(
            "search".to_owned(),
            opendash_compat::http::OneOrMany::One("zzz".to_owned()),
        );
        let filters = parse_list_filters(&pool, &miss_q).await.expect("search");
        let miss = fetch_workspace_rows(
            &pool,
            workspace_detail_select(&filters, true, member, Some("acme")),
        )
        .await
        .expect("search miss");
        assert!(miss.is_empty());
        let mut owner_q = QueryMap::new();
        owner_q.insert(
            "owner".to_owned(),
            opendash_compat::http::OneOrMany::One(owner.to_string()),
        );
        let filters = parse_list_filters(&pool, &owner_q).await.expect("owner");
        assert_eq!(filters.owner_id, Some(owner));
        let mut bad_owner = QueryMap::new();
        bad_owner.insert(
            "owner".to_owned(),
            opendash_compat::http::OneOrMany::One(uuid::Uuid::new_v4().to_string()),
        );
        assert!(parse_list_filters(&pool, &bad_owner).await.is_err());
        // Themes: live only, slug join, detail by id.
        let themes = fetch_theme_rows(&pool, "acme", None).await.expect("themes");
        assert_eq!(themes.len(), 1);
        assert_eq!(themes[0].4, "Live");
        let det = fetch_theme_rows(&pool, "acme", Some(theme_live))
            .await
            .expect("theme");
        assert_eq!(det.len(), 1);
        assert!(fetch_theme_rows(&pool, "acme", Some(theme_dead))
            .await
            .expect("dead")
            .is_empty());
        // Export: 2026-09-24 UTC keeps the `state` row only (the
        // `comment` field drops, the August row is out of date).
        let date = chrono::NaiveDate::from_ymd_opt(2026, 9, 24).unwrap();
        let exported = export_select("acme", member, member, "UTC", date)
            .into_model::<ExportSeaRow>()
            .all(&orm(&pool))
            .await
            .expect("export");
        assert_eq!(exported.len(), 1);
        assert_eq!(exported[0].identifier, "ENG");
        assert_eq!(exported[0].project_name, "Eng");
        assert_eq!(exported[0].sequence_id, Some(7));
        // Logo: asset wins; dangling FK 500s.
        assert_eq!(
            resolve_logo_url(&pool, None, Some(asset_logo))
                .await
                .expect("logo"),
            Some(format!("/api/assets/v2/static/{asset_logo}/"))
        );
        assert!(resolve_logo_url(&pool, None, Some(uuid::Uuid::new_v4()))
            .await
            .is_err());
        // FK validation: live asset resolves, missing misses.
        let ok = validate_pk_field(
            &pool,
            InputValue::Value(&Value::String(asset_logo.to_string())),
            false,
        )
        .await
        .expect("pk");
        assert!(matches!(ok, PrimaryKeyOutcome::Value(Some(id)) if id == asset_logo));
        // Theme write round-trip via the entity (create already
        // covered by handlers; update/delete run here).
        let now = chrono::Utc::now();
        let mut tuple = det[0].clone();
        let validated = ValidatedTheme {
            deleted_at: Some(None),
            name: Some("Renamed".to_owned()),
            colors: None,
        };
        apply_theme_update(&pool, &mut tuple, &validated, &member, now)
            .await
            .expect("theme update");
        assert_eq!(tuple.4, "Renamed");
        // Soft-delete the theme via update_many, then it disappears.
        workspace_themes::Entity::update_many()
            .col_expr(workspace_themes::Column::DeletedAt, Expr::value(now))
            .col_expr(workspace_themes::Column::UpdatedAt, Expr::value(now))
            .col_expr(
                workspace_themes::Column::UpdatedById,
                Expr::value(Some(member)),
            )
            .filter(workspace_themes::Column::Id.eq(theme_live))
            .exec(&orm(&pool))
            .await
            .expect("theme delete");
        assert!(fetch_theme_rows(&pool, "acme", Some(theme_live))
            .await
            .expect("gone")
            .is_empty());
        // Slug uniqueness probe (validate_slug_field inner shape).
        let taken: Option<uuid::Uuid> = workspaces::Entity::find()
            .select_only()
            .column(workspaces::Column::Id)
            .filter(workspaces::Column::Slug.eq("acme"))
            .filter(workspaces::Column::DeletedAt.is_null())
            .into_tuple()
            .one(&orm(&pool))
            .await
            .expect("slug");
        assert_eq!(taken, Some(ws));
    }
}

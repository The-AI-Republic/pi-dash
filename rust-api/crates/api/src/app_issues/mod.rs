#![forbid(unsafe_code)]

//! Project issue-list family handlers (pilot 2 of D-26).
//!
//! Ports the read slice of `app/views/issue/base.py` onto the foundation
//! crates:
//! - `GET .../issues/` (`IssueViewSet.list`)
//! - `GET .../issues/list/` (`IssueListEndpoint.get`)
//! - `GET .../issues-detail/` (`IssueDetailEndpoint.get`)
//! - `GET .../v2/issues/` (`IssuePaginatedViewSet.list`)
//! - `GET .../deleted-issues/` (`DeletedIssuesListViewSet.get`)
//!
//! Only these four GET paths are registered, so the edge serves exactly
//! this family from Rust while every sibling path (detail, create, …)
//! keeps proxying to Django — route registration is the cutover
//! granularity, no flag needed.
//!
//! Layering: query-param parsing, ordering and shapes live in
//! `pidash_services::app_issues`; the filter compilers in
//! `pidash_db::{filter, filterset, issue_filters}`; cursor math in
//! [`crate::paginator`]; datetime rendering in [`crate::serializer`].
//! This module owns the HTTP shell (routes, session auth, the
//! `@allow_permission` gate), the SQL text, and the row fetching.
//!
//! SQL reads go through `row_to_json`: Postgres renders every column
//! (uuids, timestamptz, dates, arrays) and the handlers re-render only
//! the datetime keys through the serializer kernel, so key order and
//! scalar bytes stay under handler control.
//!
//! Ported bugs (also listed in the PR):
//! - `recent_visited_task.delay` is a deferred publish the suite
//!   environment never consumes, so the handlers perform no write
//!   (an inline upsert broke the gate's teardown with rows Django never
//!   produces); faithful deferral belongs to the tasks layer.
//! - `order_by=priority` / `-priority` both sort ascending (the queryset
//!   `.order_by("priority_order", "-created_at")` is unconditional; only
//!   the echoed param differs) — see `pidash_services::app_issues`.
//! - ascending `state__group` uses the forward state order (the
//!   `[::-1]` branch is dead) — same module.
//! - grouped totals count a zero-count group as one
//!   (`1 if count == 0 else count` in `__get_total_dict`).
//! - the manager's triage exclusion keeps NULL-state rows (Django
//!   negates null-safely: `NOT (group = 'triage' AND group IS NOT NULL)`).

pub(crate) mod access;
pub mod expand;
pub mod handlers_archive;
pub mod handlers_bulk;
pub mod handlers_core;
pub mod handlers_engage;
pub mod handlers_issue_types;
pub mod handlers_labels_attachments;
pub mod handlers_reads;
pub mod handlers_relations;
pub mod handlers_versions_move;
pub mod list_engine;
#[cfg(test)]
mod list_oracle;
pub mod queries_core;
pub mod queries_engage;
#[cfg(test)]
mod reads_oracle;
pub mod render;

use std::collections::HashMap;

use axum::extract::{Path, Query, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::Router;
use chrono_tz::Tz;
use sea_query::backend::PostgresQueryBuilder;
use sea_query::{Condition, Expr, SelectStatement};
use serde_json::{Map, Value};
use sqlx::postgres::PgArguments;
use sqlx::{Postgres, Row};

use crate::state::AppState;

use pidash_services::app_issues::{
    deleted_ids_body, envelope, on_results_fields, raw_group_mismatch, v2_fields, ListParams,
    ParseOptions, DETAIL_FIELDS, LIST_VALUES_FIELDS, PRIORITY_VALUES, STATE_GROUP_VALUES,
};

use pidash_compat::response::json_ok as json_response;

/// Register the app-issues routes: the five list-family GETs, the
/// engage-handler routes, the misc-reads/sub-issue routes, the D-26 core
/// write/read set (`POST issues/`, the detail GET/PUT/PATCH/DELETE,
/// `DELETE bulk-delete-issues/`), the labels/attachments splits' routes,
/// the issue-types pair (PIDASHCONV-1679),
/// and the three archive paths (PIDASHCONV-656). Sibling paths stay
/// unmatched and proxy to Django.
///
/// Non-GET methods on owned paths proxy too. DRF authenticates before it
/// checks the method, so Django owns the verdict on unowned methods
/// (`POST issues/list/` is Django's own 405-after-auth; `POST issues/`
/// used to proxy to Django's create before handlers A took it over) —
/// answering 405 in Rust would break both. `HEAD` proxies explicitly:
/// axum would auto-serve it from `get`, but Django defines no `head` and
/// 405s after auth.
pub fn routes() -> Router<AppState> {
    let proxy = crate::edge::proxy;
    Router::new()
        .route(
            "/api/workspaces/{slug}/projects/{project_id}/issues/",
            get(list_issues)
                .post(handlers_core::create_issue)
                .put(proxy)
                .patch(proxy)
                .delete(proxy)
                .head(proxy)
                .options(proxy)
                .trace(proxy)
                .fallback(proxy),
        )
        .route(
            handlers_core::CORE_DETAIL_PATH,
            get(handlers_core::retrieve_issue)
                .put(handlers_core::put_update_issue)
                .patch(handlers_core::partial_update_issue)
                .delete(handlers_core::destroy_issue)
                .head(proxy)
                .post(proxy)
                .options(proxy)
                .trace(proxy)
                .fallback(proxy),
        )
        .route(
            handlers_core::BULK_DELETE_PATH,
            delete(handlers_core::bulk_delete_issues)
                .get(proxy)
                .put(proxy)
                .patch(proxy)
                .post(proxy)
                .options(proxy)
                .trace(proxy)
                .fallback(proxy),
        )
        .route(
            handlers_core::EPIC_COLLECTION_PATH,
            get(epic_list_issues)
                .post(handlers_core::epic_create)
                .put(proxy)
                .patch(proxy)
                .delete(proxy)
                .head(proxy)
                .options(proxy)
                .trace(proxy)
                .fallback(proxy),
        )
        .route(
            handlers_core::EPIC_DETAIL_PATH,
            get(handlers_core::epic_retrieve)
                .patch(handlers_core::epic_partial_update)
                .delete(handlers_core::epic_destroy)
                .put(proxy)
                .head(proxy)
                .post(proxy)
                .options(proxy)
                .trace(proxy)
                .fallback(proxy),
        )
        .route(
            "/api/workspaces/{slug}/projects/{project_id}/issues/list/",
            owned(get(flat_list)),
        )
        .route(
            "/api/workspaces/{slug}/projects/{project_id}/issues-detail/",
            owned(get(detail_list)),
        )
        .route(
            "/api/workspaces/{slug}/projects/{project_id}/v2/issues/",
            owned(get(v2_list)),
        )
        .route(
            "/api/workspaces/{slug}/projects/{project_id}/deleted-issues/",
            owned(get(deleted_list)),
        )
        .route(
            handlers_labels_attachments::LABELS_PATH,
            get(handlers_labels_attachments::label_list)
                .post(handlers_labels_attachments::label_create)
                .put(proxy)
                .patch(proxy)
                .delete(proxy)
                .head(proxy)
                .options(proxy)
                .trace(proxy)
                .fallback(proxy),
        )
        .route(
            handlers_labels_attachments::LABEL_PATH,
            get(handlers_labels_attachments::label_retrieve)
                .put(handlers_labels_attachments::label_update)
                .patch(handlers_labels_attachments::label_partial_update)
                .delete(handlers_labels_attachments::label_destroy)
                .head(proxy)
                .post(proxy)
                .options(proxy)
                .trace(proxy)
                .fallback(proxy),
        )
        .route(
            handlers_labels_attachments::BULK_LABELS_PATH,
            post(handlers_labels_attachments::bulk_create_labels)
                .get(proxy)
                .put(proxy)
                .patch(proxy)
                .delete(proxy)
                .options(proxy)
                .trace(proxy)
                .fallback(proxy),
        )
        .route(
            handlers_labels_attachments::V1_ATTACHMENTS_PATH,
            get(handlers_labels_attachments::v1_list)
                .post(handlers_labels_attachments::v1_create)
                .put(proxy)
                .patch(proxy)
                .delete(proxy)
                .head(proxy)
                .options(proxy)
                .trace(proxy)
                .fallback(proxy),
        )
        .route(
            handlers_labels_attachments::V1_ATTACHMENT_PATH,
            delete(handlers_labels_attachments::v1_delete)
                .get(proxy)
                .post(proxy)
                .put(proxy)
                .patch(proxy)
                .options(proxy)
                .trace(proxy)
                .fallback(proxy),
        )
        .route(
            handlers_labels_attachments::V2_ATTACHMENTS_PATH,
            get(handlers_labels_attachments::v2_list)
                .post(handlers_labels_attachments::v2_create)
                .put(proxy)
                .patch(proxy)
                .delete(proxy)
                .head(proxy)
                .options(proxy)
                .trace(proxy)
                .fallback(proxy),
        )
        .route(
            handlers_labels_attachments::V2_ATTACHMENT_PATH,
            get(handlers_labels_attachments::v2_detail)
                .patch(handlers_labels_attachments::v2_patch)
                .delete(handlers_labels_attachments::v2_delete)
                .head(proxy)
                .post(proxy)
                .put(proxy)
                .options(proxy)
                .trace(proxy)
                .fallback(proxy),
        )
        .route(
            handlers_issue_types::ISSUE_TYPES_PATH,
            get(handlers_issue_types::issue_type_list)
                .post(handlers_issue_types::issue_type_create)
                .put(proxy)
                .patch(proxy)
                .delete(proxy)
                .head(proxy)
                .options(proxy)
                .trace(proxy)
                .fallback(proxy),
        )
        .merge(handlers_engage::routes())
        // Misc reads + sub-issues (handlers-B): sibling handler issues
        // merge their routers here the same way; merges keep both sides.
        .merge(handlers_reads::routes())
        .merge(handlers_relations::routes())
        .route(
            handlers_archive::ARCHIVED_ISSUES_PATH,
            owned(get(handlers_archive::archived_list)),
        )
        .route(
            handlers_archive::ISSUE_ARCHIVE_PATH,
            get(handlers_archive::archive_retrieve)
                .post(handlers_archive::archive_issue)
                .delete(handlers_archive::unarchive_issue)
                .head(crate::edge::proxy)
                .put(crate::edge::proxy)
                .patch(crate::edge::proxy)
                .options(crate::edge::proxy),
        )
        .route(
            handlers_archive::BULK_ARCHIVE_PATH,
            post(handlers_archive::bulk_archive)
                .get(crate::edge::proxy)
                .put(crate::edge::proxy)
                .patch(crate::edge::proxy)
                .delete(crate::edge::proxy)
                .head(crate::edge::proxy)
                .options(crate::edge::proxy),
        )
        .route(
            handlers_bulk::BULK_OPERATION_PATH,
            post(handlers_bulk::bulk_operation)
                .get(crate::edge::proxy)
                .put(crate::edge::proxy)
                .patch(crate::edge::proxy)
                .delete(crate::edge::proxy)
                .head(crate::edge::proxy)
                .options(crate::edge::proxy),
        )
        .route(
            handlers_bulk::BULK_SUBSCRIBE_PATH,
            post(handlers_bulk::bulk_subscribe)
                .get(crate::edge::proxy)
                .put(crate::edge::proxy)
                .patch(crate::edge::proxy)
                .delete(crate::edge::proxy)
                .head(crate::edge::proxy)
                .options(crate::edge::proxy),
        )
        .merge(handlers_versions_move::routes())
}

/// A list-family path: the GET handler owns reads, everything else falls
/// through to Django (its create/update/delete/405s live there). OPTIONS
/// proxies too: DRF answers metadata (401 anon / 200 authed) where axum
/// would 405.
fn owned(
    get_handler: axum::routing::MethodRouter<AppState>,
) -> axum::routing::MethodRouter<AppState> {
    get_handler
        .post(crate::edge::proxy)
        .put(crate::edge::proxy)
        .patch(crate::edge::proxy)
        .delete(crate::edge::proxy)
        .head(crate::edge::proxy)
        .options(crate::edge::proxy)
}

/// Exact bytes of the DRF `IsAuthenticated` denial.
pub const UNAUTHENTICATED_BODY: &str =
    r#"{"detail":"Authentication credentials were not provided."}"#;
/// `handle_exception`'s `ObjectDoesNotExist` branch.
pub const NOT_FOUND_BODY: &str = r#"{"error":"The required object does not exist."}"#;
/// DRF `exception_handler` maps `Http404(*args)` to `NotFound(*args)`, so
/// the `_rewrite_project_kwarg` miss (`Project.resolve`, "Project not
/// found") renders with the resolve message — verified against live
/// Django, not the bare default.
pub const PROJECT_NOT_FOUND_BODY: &str = r#"{"detail":"Project not found"}"#;
/// `handle_exception`'s `ValidationError` branch (bad UUID in `issues=`).
pub const INVALID_DETAIL_BODY: &str = r#"{"error":"Please provide valid detail"}"#;
/// Resolver 404 for a `<uuid:...>` segment that misses the converter
/// (global `handler404`, `pi_dash/urls.py:15` → `custom_404_view`):
/// `JsonResponse` bytes, i.e. `json.dumps` defaults with the space after
/// the colon (PIDASHCONV-1713).
pub const PAGE_NOT_FOUND_BODY: &str = r#"{"error": "Page not found."}"#;

pub use pidash_compat::http::{query_last, OneOrMany, QueryMap};

/// All values for `key`, in order; `None` when absent.
pub fn query_values(query: &QueryMap, key: &str) -> Option<Vec<String>> {
    query.get(key).map(|value| match value {
        OneOrMany::One(one) => vec![one.clone()],
        OneOrMany::Many(many) => many.clone(),
    })
}

/// Plain multi-map for the services layer (pure, axum-free).
pub fn multi_map(query: &QueryMap) -> HashMap<String, Vec<String>> {
    query
        .keys()
        .filter_map(|key| query_values(query, key).map(|values| (key.clone(), values)))
        .collect()
}

/// Handler failure with its exact status + body.
#[derive(Debug)]
pub enum Denial {
    /// 401, DRF `NotAuthenticated`.
    Unauthorized,
    /// 403, `@allow_permission` / view-inline body.
    Forbidden,
    /// 404, `ObjectDoesNotExist` branch.
    NotFound,
    /// 404, `{"detail":"Project not found"}` (project-kwarg rewrite miss).
    ProjectNotFound,
    /// 404, the URL resolver (`<uuid:...>` converter miss → `handler404`).
    PageNotFound,
    /// 400, `{"detail": ...}` (`ParseError`, filter validation).
    BadDetail(String),
    /// 415, unsupported media type (DRF `UnsupportedMediaType`); the body
    /// decode for the D-26/D-27 write paths that read `request.data`.
    UnsupportedMediaType(String),
    /// 400, `{"error": ...}` (view-inline).
    BadError(String),
    /// 400, `{"message": ..., "code": ...}` (filter validation).
    BadFilter(String, String),
    /// 502, truncated request-body read (the shared bad-gateway shape).
    TruncatedBody,
    /// 403, `{"error": ..., "reason": "not_issue_runner"}` (NEWPIDASH-261:
    /// a human who may not move the issue's state under the project's
    /// `issue_run_policy`).
    NotIssueRunner,
    /// 409, archived project (NEWPIDASH-236, pre-rendered body).
    ProjectArchived(String),
    /// 500, generic branch.
    ServerError,
}

impl Denial {
    fn status_and_body(&self) -> (StatusCode, String) {
        match self {
            Denial::Unauthorized => (StatusCode::UNAUTHORIZED, UNAUTHENTICATED_BODY.to_owned()),
            Denial::Forbidden => (
                StatusCode::FORBIDDEN,
                crate::permissions::PERMISSION_DENIED_BODY.to_owned(),
            ),
            Denial::NotFound => (StatusCode::NOT_FOUND, NOT_FOUND_BODY.to_owned()),
            Denial::ProjectNotFound => (StatusCode::NOT_FOUND, PROJECT_NOT_FOUND_BODY.to_owned()),
            Denial::PageNotFound => (StatusCode::NOT_FOUND, PAGE_NOT_FOUND_BODY.to_owned()),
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
            Denial::BadFilter(message, code) => (
                StatusCode::BAD_REQUEST,
                format!(
                    "{{\"message\":{},\"code\":{}}}",
                    json_string(message),
                    json_string(code)
                ),
            ),
            Denial::TruncatedBody => (
                StatusCode::BAD_GATEWAY,
                crate::edge::BAD_GATEWAY_BODY.to_owned(),
            ),
            Denial::NotIssueRunner => (
                StatusCode::FORBIDDEN,
                pidash_services::domain::project_settings::not_issue_runner_body(),
            ),
            Denial::ProjectArchived(body) => (StatusCode::CONFLICT, body.clone()),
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
            .header(header::CONTENT_TYPE, "application/json")
            .body(axum::body::Body::from(body))
            .expect("static denial response")
    }
}

fn json_string(value: &str) -> String {
    serde_json::to_string(value).expect("json string")
}

/// The authenticated, authorized request context: who acts, in which
/// tenant, with which list scoping.
#[derive(Debug, Clone, Copy)]
pub struct Gate {
    pub user_id: uuid::Uuid,
    pub timezone: Tz,
    pub workspace_id: uuid::Uuid,
    pub project_id: uuid::Uuid,
    /// `created_by = user` scoping for guests without view-all.
    pub guest_scoped: bool,
}

/// Session auth + `_rewrite_project_kwarg` + `@allow_permission([ADMIN,
/// MEMBER, GUEST])` + guest scoping, in Django's order: anonymous skips
/// the identifier rewrite (the slug-existence oracle stays closed) and is
/// rejected 401 before anything else; the rewrite 404s unresolvable
/// identifiers with `{"detail":"Project not found"}`; the role gate 403s before the
/// view body runs, so a missing project row for a valid UUID answers 403
/// (no membership) rather than 404.
pub async fn resolve_gate(
    state: &AppState,
    slug: &str,
    project_raw: &str,
    extension: Option<axum::Extension<crate::middleware::SessionHandle>>,
) -> Result<Gate, Denial> {
    let pool = state
        .pools()
        .map(|pools| pools.primary())
        .ok_or(Denial::ServerError)?;
    let user_id = actor_user_id(extension).ok_or(Denial::Unauthorized)?;
    let project_id = resolve_project_id(pool, slug, project_raw).await?;
    allow_project(pool, slug, &project_id, &user_id).await?;
    if let Some(info) = crate::project_archived::archived_by_id(pool, project_id)
        .await
        .map_err(|_| Denial::ServerError)?
    {
        return Err(Denial::ProjectArchived(
            crate::project_archived::archived_body(&info),
        ));
    }
    let tenant = tenant_context(pool, &project_id, &user_id).await?;
    Ok(Gate {
        user_id,
        timezone: tenant.timezone,
        workspace_id: tenant.workspace_id,
        project_id,
        guest_scoped: tenant.guest_scoped,
    })
}

/// `request.user` from the Django session (`_auth_user_id`). No session,
/// no key, or a non-UUID id means anonymous → 401. (Django PKs are UUIDs;
/// a session id that is not a UUID cannot be a user.)
fn actor_user_id(
    extension: Option<axum::Extension<crate::middleware::SessionHandle>>,
) -> Option<uuid::Uuid> {
    let handle = extension?.0;
    let mut session = handle.snapshot();
    let raw = session.get("_auth_user_id")?.as_str()?.to_owned();
    raw.parse::<uuid::Uuid>().ok()
}

struct TenantContext {
    workspace_id: uuid::Uuid,
    timezone: Tz,
    guest_scoped: bool,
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

/// `Project.resolve(workspace_slug, value)`: UUIDs pass through (the row
/// check happens in the view body); other identifiers match
/// `UPPER(identifier)` in the workspace; misses raise `Http404`.
async fn resolve_project_id(
    pool: &sqlx::PgPool,
    slug: &str,
    raw: &str,
) -> Result<uuid::Uuid, Denial> {
    if let Ok(id) = raw.parse::<uuid::Uuid>() {
        return Ok(id);
    }
    let upper = normalize_resolve_identifier(raw);
    access::project_id_by_identifier(&pidash_db::pool::sea_orm_connection(pool), slug, &upper)
        .await
        .map_err(|_| Denial::ServerError)?
        .ok_or(Denial::ProjectNotFound)
}

/// `allow_permission([ADMIN, MEMBER, GUEST])` at `PROJECT` level: an
/// active project membership with role 20/15/5, or any active project
/// membership plus an active workspace ADMIN membership. Everything else
/// (including a valid UUID with no membership row) is the allow-style
/// 403. Soft-deleted memberships do not count (`SoftDeletionManager`).
async fn allow_project(
    pool: &sqlx::PgPool,
    slug: &str,
    project_id: &uuid::Uuid,
    user_id: &uuid::Uuid,
) -> Result<(), Denial> {
    let db = pidash_db::pool::sea_orm_connection(pool);
    let role = access::project_role(&db, slug, *project_id, *user_id)
        .await
        .map_err(|_| Denial::ServerError)?;
    if matches!(role, Some(20 | 15 | 5)) {
        return Ok(());
    }
    // The fallback's "any active project membership" is the role row.
    let admin = access::is_workspace_admin(&db, slug, *user_id)
        .await
        .map_err(|_| Denial::ServerError)?;
    if role.is_some() && admin {
        Ok(())
    } else {
        Err(Denial::Forbidden)
    }
}

/// View-body tenant facts: the project row must exist in the workspace
/// (`Project.objects.get` → 404 error body), plus the actor's timezone
/// and the guest `created_by` scoping
/// (`role == 5 and not project.guest_view_all_features`).
async fn tenant_context(
    pool: &sqlx::PgPool,
    project_id: &uuid::Uuid,
    user_id: &uuid::Uuid,
) -> Result<TenantContext, Denial> {
    let db = pidash_db::pool::sea_orm_connection(pool);
    let (workspace_id, guest_view_all) = access::project_tenant(&db, *project_id)
        .await
        .map_err(|_| Denial::ServerError)?
        .ok_or(Denial::NotFound)?;
    let timezone_name = access::user_timezone(&db, *user_id)
        .await
        .map_err(|_| Denial::ServerError)?
        .ok_or(Denial::ServerError)?;
    // The actor is a project member past the gates; a missing membership
    // (a NULL role off the old LEFT JOIN) stays the 500 it was.
    let role = access::project_role_any_slug(&db, *project_id, *user_id)
        .await
        .map_err(|_| Denial::ServerError)?
        .ok_or(Denial::ServerError)?;
    let timezone: Tz = timezone_name.parse().map_err(|_| Denial::ServerError)?;
    let guest_scoped = role == 5 && !guest_view_all;
    Ok(TenantContext {
        workspace_id,
        timezone,
        guest_scoped,
    })
}

// ---- SQL assembly ---------------------------------------------------------

/// Ordered bind parameters. Placeholders are `$1…`; [`Binder::splice`]
/// merges a pre-rendered fragment (kernel conditions) by shifting its
/// `$k` references past the parameters already bound.
#[derive(Default)]
pub struct Binder {
    values: Vec<sea_query::Value>,
}

impl Binder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn bind(&mut self, value: sea_query::Value) -> String {
        self.values.push(value);
        format!("${}", self.values.len())
    }

    pub fn bind_uuid(&mut self, id: uuid::Uuid) -> String {
        self.bind(sea_query::Value::Uuid(Some(Box::new(id))))
    }

    pub fn bind_string(&mut self, text: String) -> String {
        self.bind(sea_query::Value::String(Some(Box::new(text))))
    }

    /// Splice a `(sql, values)` fragment in, renumbering `$k`.
    pub fn splice(&mut self, sql: &str, values: Vec<sea_query::Value>) -> String {
        let offset = self.values.len();
        self.values.extend(values);
        if offset == 0 {
            return sql.to_owned();
        }
        let mut out = String::with_capacity(sql.len());
        let mut chars = sql.chars().peekable();
        while let Some(char) = chars.next() {
            if char == '$' {
                let mut digits = String::new();
                while let Some(next) = chars.peek() {
                    if next.is_ascii_digit() {
                        digits.push(*next);
                        chars.next();
                    } else {
                        break;
                    }
                }
                if digits.is_empty() {
                    out.push('$');
                } else {
                    let shifted: usize = digits.parse().unwrap_or(0) + offset;
                    out.push('$');
                    out.push_str(&shifted.to_string());
                }
            } else {
                out.push(char);
            }
        }
        out
    }

    pub fn values(self) -> Vec<sea_query::Value> {
        self.values
    }
}

/// Render a kernel [`Condition`] to a `WHERE`-ready fragment plus binds.
/// The `SELECT 1 WHERE` shell keeps user placeholders numbered from `$1`;
/// the shell literal is a custom keyword — sea-query renders it bind-free,
/// so no placeholder of its own leaks into the fragment.
pub fn render_condition(cond: &Condition) -> (String, Vec<sea_query::Value>) {
    let mut stmt = SelectStatement::new();
    stmt.expr(Expr::custom_keyword("1"))
        .cond_where(cond.clone());
    let (sql, values) = stmt.build(PostgresQueryBuilder);
    let fragment = sql
        .strip_prefix("SELECT 1 WHERE ")
        .expect("condition shell")
        .to_owned();
    (fragment, values.0)
}

/// Bind a `sea_query::Value` vec to raw SQL: the canonical binder now
/// lives in `pidash_compat::db` (OVL-04); this wrapper only maps its
/// error to the local 500, exactly as the previous inline copy did.
fn bind_all<'a>(
    sql: &'a str,
    values: Vec<sea_query::Value>,
) -> Result<sqlx::query::Query<'a, Postgres, PgArguments>, Denial> {
    pidash_compat::db::bind_all(sql, values).map_err(|_| Denial::ServerError)
}

/// Fetch every row of `inner_sql` as a JSON map each, via `row_to_json`.
/// Numbers, strings, bools, nulls and arrays splice verbatim downstream;
/// only the datetime keys are re-rendered by the caller.
pub async fn fetch_json_rows(
    pool: &sqlx::PgPool,
    inner_sql: &str,
    values: Vec<sea_query::Value>,
) -> Result<Vec<Map<String, Value>>, Denial> {
    let sql = format!("SELECT row_to_json(__r)::text AS __row FROM ({inner_sql}) AS __r");
    let query = bind_all(&sql, values)?;
    let rows = query
        .fetch_all(pool)
        .await
        .map_err(|_| Denial::ServerError)?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let text: String = row.try_get("__row").map_err(|_| Denial::ServerError)?;
        let value: Value = serde_json::from_str(&text).map_err(|_| Denial::ServerError)?;
        match value {
            Value::Object(map) => out.push(map),
            _ => return Err(Denial::ServerError),
        }
    }
    Ok(out)
}

pub async fn fetch_count(
    pool: &sqlx::PgPool,
    sql: &str,
    values: Vec<sea_query::Value>,
) -> Result<i64, Denial> {
    let query = bind_all(sql, values)?;
    let row = query
        .fetch_one(pool)
        .await
        .map_err(|_| Denial::ServerError)?;
    // Every caller runs a COUNT aggregate; Postgres names it `count`.
    // Decode by name, never by position (orm-migration.md §1).
    row.try_get::<i64, _>("count")
        .map_err(|_| Denial::ServerError)
}

// ---- filter stack -----------------------------------------------------------

/// Map a kernel [`pidash_db::filter::FilterError`] to the exact
/// `{"message", "code"}` 400 the Python backend renders. Messages that
/// embed runtime values the kernel does not carry (operator names, field
/// names) fall back to the kernel's own text with the Python code.
pub fn filter_denial(error: pidash_db::filter::FilterError) -> Denial {
    use pidash_db::filter::FilterError as E;
    let (message, code) = match &error {
        E::InvalidJson => (
            "Invalid JSON for 'filter'. Expected a valid JSON object.".to_owned(),
            "invalid_json",
        ),
        E::InvalidNode => (
            "Each filter node must be a JSON object".to_owned(),
            "invalid_filter_node",
        ),
        E::EmptyNode => (
            "Filter objects must not be empty".to_owned(),
            "empty_filter_object",
        ),
        E::MaxDepthExceeded(max) => (
            format!(
                "Filter nesting is too deep (max {max}); found depth {}",
                max + 1
            ),
            "max_depth_exceeded",
        ),
        E::MultipleOperators => (
            "A filter object cannot contain multiple logical operators at the same level"
                .to_owned(),
            "multiple_logical_operators",
        ),
        E::MixedOperatorAndFields => (error.to_string(), "mixed_operator_and_fields"),
        E::InvalidOperatorChildren => (error.to_string(), "invalid_operator_children"),
        E::InvalidNotChild => (
            "'not' must be a single JSON object".to_owned(),
            "invalid_not_child",
        ),
        E::OperatorInLeaf => (
            "Logical operators cannot appear in a leaf filter object".to_owned(),
            "operator_in_leaf",
        ),
        E::EmptyListValue => (error.to_string(), "empty_list_value"),
        E::InvalidValue => (error.to_string(), "invalid_value_type"),
        E::FilteringNotEnabled => (
            "Filtering is not enabled for this endpoint (missing filterset_class)".to_owned(),
            "filtering_not_enabled",
        ),
        E::InvalidField(field) => (
            format!("Filtering on field '{field}' is not allowed"),
            "invalid_filter_field",
        ),
        E::InvalidLookupValue(field) => (
            format!("Invalid value for lookup on field '{field}'"),
            "invalid_filterset",
        ),
        E::EmptyRangeBounds(_) => return Denial::ServerError,
    };
    Denial::BadFilter(message, code.to_owned())
}

/// Compile one `filters`-param tree against `IssueFilterSet`, Django's
/// way: a relation leaf under an odd `not` becomes `NOT EXISTS` (the
/// `_build_leaf_q` leaf through the FilterSet, negated via
/// `split_exclude`), relation leaves under `or` stay join predicates over
/// LEFT joins, and plain occurrences are join predicates over INNER
/// joins. Only the condition is returned here; kernels that promote
/// joins call [`pidash_db::filterset::compile_tree`] directly for the
/// per-alias INNER/LEFT classification. `tz` is the request user's zone,
/// for naive datetime inputs.
pub fn compile_filter_tree(
    tree: &pidash_db::filter::FilterTree,
    tz: &chrono_tz::Tz,
) -> Result<Condition, pidash_db::filter::FilterError> {
    Ok(pidash_db::filterset::compile_tree(tree, tz)?.condition)
}

/// The `filters` query param compiled to a [`Condition`], or `None` when
/// absent/empty (the backend returns the queryset unchanged then).
/// Python parses `request.query_params.get("filters")` — the last value
/// wins for repeats. `tz` is the request user's zone, for naive datetime
/// inputs.
pub fn complex_filter(query: &QueryMap, tz: &chrono_tz::Tz) -> Result<Option<Condition>, Denial> {
    let raw = query_last(query, "filters").unwrap_or_default();
    if raw.is_empty() {
        return Ok(None);
    }
    match pidash_db::filter::FilterTree::parse_param_opt(&raw).map_err(filter_denial)? {
        Some(tree) => compile_filter_tree(&tree, tz)
            .map(Some)
            .map_err(filter_denial),
        None => Ok(None),
    }
}

/// The relation aliases a rich filter tree references with a plain
/// positive occurrence (outside any `or`/`not`) — the aliases whose join
/// must be INNER. Text kernels call this alongside `complex_filter`
/// (same `query`, same `tz`): `complex_filter` already surfaced every
/// parse/compile error as a 400 before join emission runs, so a reparse
/// failure here is unreachable in practice and yields the empty set.
/// Aliases under `or` only take LEFT; aliases under an odd `not` are
/// compiled to `NOT EXISTS` and need no join.
pub fn rich_inner_aliases(
    query: &QueryMap,
    tz: &chrono_tz::Tz,
) -> std::collections::BTreeSet<&'static str> {
    let raw = query_last(query, "filters").unwrap_or_default();
    if raw.is_empty() {
        return std::collections::BTreeSet::new();
    }
    match pidash_db::filter::FilterTree::parse_param_opt(&raw) {
        Ok(Some(tree)) => pidash_db::filterset::compile_tree(&tree, tz)
            .map(|compiled| compiled.inner)
            .unwrap_or_default(),
        _ => std::collections::BTreeSet::new(),
    }
}

/// The request user's zone for rich-filter compilation, for callers whose
/// gate does not already carry one (cycle / module / profile lists).
/// Loaded when a `filters` param is present, or when any legacy
/// `__date` filter (created_at / updated_at / completed_at) is present,
/// since those truncate in the actor zone (`TimezoneMixin`). Unfiltered
/// requests keep their current behavior. A bad zone or a missing user
/// row is a 500 — Django blows up the same way in
/// `TimezoneMixin.initial`, before the view body runs.
pub async fn filters_timezone(
    pool: &sqlx::PgPool,
    user_id: &uuid::Uuid,
    query: &QueryMap,
) -> Result<chrono_tz::Tz, Denial> {
    let need_rich = query_last(query, "filters")
        .map(|raw| !raw.is_empty())
        .unwrap_or(false);
    let need_legacy = ["created_at", "updated_at", "completed_at"]
        .iter()
        .any(|key| {
            query_last(query, key)
                .map(|raw| !raw.is_empty())
                .unwrap_or(false)
        });
    if !need_rich && !need_legacy {
        return Ok(chrono_tz::UTC);
    }
    let name = access::user_timezone(&pidash_db::pool::sea_orm_connection(pool), *user_id)
        .await
        .map_err(|_| Denial::ServerError)?
        .ok_or(Denial::ServerError)?;
    name.parse().map_err(|_| Denial::ServerError)
}

// ---- legacy predicates --------------------------------------------------------
// Compile the `issue_filters(query_params, "GET")` predicates to SQL.
// Predicate names are Django ORM paths; the alias table mirrors the
// kernel conditions (`issue` for the base table, `state` for states,
// the relation aliases for the m2m joins).

pub use pidash_compat::response::SERVER_ERROR_BODY;
use pidash_db::issue_filters::FilterValue;

/// A legacy predicate compiled to SQL text (placeholders bound inline).
/// Shared `pub(crate)` with the views handlers (D-29), whose view-issues
/// list applies the same `issue_filters(params, "GET")` stack over the
/// same `issue` alias — referenced, never re-ported. Visibility only; no
/// behavior change.
/// `timezone` is the truncation zone for the `__date` terms: Django's
/// `__date` lookup is `TruncDate`, whose `get_tzname()` returns the
/// `TimezoneMixin`-activated actor zone. Callers whose slice still
/// truncates in UTC pass `chrono_tz::UTC` until their own actor-zone
/// fix lands (identical wherever the session zone is UTC).
pub(crate) fn legacy_sql(
    binder: &mut Binder,
    name: &str,
    value: &FilterValue,
    timezone: &Tz,
) -> Result<String, Denial> {
    // `__isnull` flags.
    if let Some(path) = name.strip_suffix("__isnull") {
        let column = isnull_column(path).ok_or(Denial::ServerError)?;
        let flag = match value {
            FilterValue::Flag(flag) => *flag,
            _ => return Err(Denial::ServerError),
        };
        return Ok(if flag {
            format!("{column} IS NULL")
        } else {
            format!("{column} IS NOT NULL")
        });
    }
    // `issue_cycle__deleted_at__isnull`-style guards arrive here too
    // (same suffix, relation column).
    match value {
        FilterValue::Uuids(ids) => {
            let column = uuid_in_column(name).ok_or(Denial::ServerError)?;
            if ids.is_empty() {
                return Ok("FALSE".to_owned());
            }
            let mut holders = Vec::with_capacity(ids.len());
            for id in ids {
                holders.push(binder.bind_uuid(*id));
            }
            Ok(format!("{column} IN ({})", holders.join(",")))
        }
        FilterValue::Strings(items) => {
            let column = strings_in_column(name).ok_or(Denial::ServerError)?;
            if items.is_empty() {
                return Ok("FALSE".to_owned());
            }
            if name == "issue_intake__status__in" {
                let mut numbers = Vec::with_capacity(items.len());
                for item in items {
                    numbers.push(
                        item.parse::<i32>()
                            .map_err(|_| Denial::BadError(INVALID_DETAIL_BODY_MSG.to_owned()))?,
                    );
                }
                let mut holders = Vec::with_capacity(numbers.len());
                for number in numbers {
                    holders.push(binder.bind(sea_query::Value::Int(Some(number))));
                }
                return Ok(format!("{column} IN ({})", holders.join(",")));
            }
            if name == "estimate_point__in" {
                // UUID PKs compared to strings: Django coerces via
                // `UUIDField.get_prep_value`; garbage is a ValidationError.
                let mut holders = Vec::with_capacity(items.len());
                for item in items {
                    let id: uuid::Uuid = item
                        .parse()
                        .map_err(|_| Denial::BadError(INVALID_DETAIL_BODY_MSG.to_owned()))?;
                    holders.push(binder.bind_uuid(id));
                }
                return Ok(format!("{column} IN ({})", holders.join(",")));
            }
            let mut holders = Vec::with_capacity(items.len());
            for item in items {
                holders.push(binder.bind_string(item.clone()));
            }
            Ok(format!("{column} IN ({})", holders.join(",")))
        }
        FilterValue::Text(text) => legacy_text_sql(binder, name, text, timezone),
        FilterValue::Flag(_) => Err(Denial::ServerError),
        FilterValue::Day(day) => {
            let (column, operator) =
                day_comparison(binder, name, timezone).ok_or(Denial::ServerError)?;
            let holder = binder.bind_string(day.to_string());
            Ok(format!("{column} {operator} {holder}::date"))
        }
        FilterValue::Null => {
            let column = isnull_column(name).ok_or(Denial::ServerError)?;
            Ok(format!("{column} IS NULL"))
        }
    }
}

const INVALID_DETAIL_BODY_MSG: &str = "Please provide valid detail";

/// Columns for `__isnull` predicates (and bare `Null` values).
fn isnull_column(path: &str) -> Option<&'static str> {
    Some(match path {
        "parent" => "issue.parent_id",
        "labels" => "label_issue.label_id",
        "assignees" => "issue_assignee.assignee_id",
        "created_by" => "issue.created_by_id",
        "issue_cycle__cycle_id" => "issue_cycle.cycle_id",
        "issue_module__module_id" => "issue_module.module_id",
        "label_issue__deleted_at" => "label_issue.deleted_at",
        "issue_assignee__deleted_at" => "issue_assignee.deleted_at",
        "issue_cycle__deleted_at" => "issue_cycle.deleted_at",
        "issue_module__deleted_at" => "issue_module.deleted_at",
        "issue_subscribers__deleted_at" => "issue_subscribers.deleted_at",
        "target_date" => "issue.target_date",
        "start_date" => "issue.start_date",
        _ => return None,
    })
}

/// Columns for UUID `__in` predicates. `logged_by` has no model field:
/// Django raises `FieldError` (generic 500).
fn uuid_in_column(name: &str) -> Option<&'static str> {
    Some(match name {
        "state__in" => "issue.state_id",
        "parent__in" => "issue.parent_id",
        "labels__in" => "label_issue.label_id",
        "assignees__in" => "issue_assignee.assignee_id",
        "issue_mention__mention__id__in" => "issue_mention.mention_id",
        "created_by__in" => "issue.created_by_id",
        "project__in" => "issue.project_id",
        "issue_cycle__cycle_id__in" => "issue_cycle.cycle_id",
        "issue_module__module_id__in" => "issue_module.module_id",
        "issue_subscribers__subscriber_id__in" => "issue_subscribers.subscriber_id",
        _ => return None,
    })
}

/// Columns for string `__in` predicates.
fn strings_in_column(name: &str) -> Option<&'static str> {
    Some(match name {
        "state__group__in" => "state.\"group\"",
        "estimate_point__in" => "issue.estimate_point_id",
        "priority__in" => "issue.priority",
        "issue_intake__status__in" => "issue_intake.status",
        _ => return None,
    })
}

/// A `__date` term truncated in `timezone`: `(issue.<column> AT TIME
/// ZONE $N)::date` with the zone bound as a parameter (it comes from a
/// parsed `Tz`, so it is a valid IANA name either way). Django's
/// `__date` lookup is `TruncDate`, whose `get_tzname()` returns the
/// `TimezoneMixin`-activated actor zone.
fn zoned_date_column(binder: &mut Binder, column: &str, timezone: &Tz) -> String {
    let holder = binder.bind_string(timezone.name().to_owned());
    format!("(issue.{column} AT TIME ZONE {holder})::date")
}

/// `(column, operator)` for `Day` predicates (`__gte` / `__lte`).
/// The `__date` terms truncate in `timezone`; `start_date` /
/// `target_date` are plain date columns and need no truncation.
fn day_comparison(
    binder: &mut Binder,
    name: &str,
    timezone: &Tz,
) -> Option<(String, &'static str)> {
    let (term, operator) = name.rsplit_once("__")?;
    let column = match term {
        "created_at__date" => zoned_date_column(binder, "created_at", timezone),
        "updated_at__date" => zoned_date_column(binder, "updated_at", timezone),
        "completed_at__date" => zoned_date_column(binder, "completed_at", timezone),
        "start_date" => "issue.start_date".to_owned(),
        "target_date" => "issue.target_date".to_owned(),
        _ => return None,
    };
    let operator = match operator {
        "gte" => ">=",
        "lte" => "<=",
        _ => return None,
    };
    Some((column, operator))
}

/// Text predicates: `name__icontains`, explicit date bounds
/// (`__gte`/`__lte` on a `__date` term or plain date term), and the
/// single-value `__contains` form. The `__date` terms truncate in
/// `timezone` (Django `TruncDate` under the activated actor zone).
fn legacy_text_sql(
    binder: &mut Binder,
    name: &str,
    text: &str,
    timezone: &Tz,
) -> Result<String, Denial> {
    if name == "name__icontains" {
        // Django `icontains`: LIKE with `\`, `%`, `_` escaped.
        let escaped = text
            .replace('\\', "\\\\")
            .replace('%', "\\%")
            .replace('_', "\\_");
        let holder = binder.bind_string(format!("%{escaped}%"));
        return Ok(format!("issue.name ILIKE {holder}"));
    }
    let Some((term, operator)) = name.rsplit_once("__") else {
        return Err(Denial::ServerError);
    };
    {
        let operator = match operator {
            "gte" => ">=",
            "lte" => "<=",
            "contains" => "=",
            _ => return Err(Denial::ServerError),
        };
        let column = match term {
            "created_at__date" => zoned_date_column(binder, "created_at", timezone),
            "updated_at__date" => zoned_date_column(binder, "updated_at", timezone),
            "completed_at__date" => zoned_date_column(binder, "completed_at", timezone),
            "start_date" => "issue.start_date".to_owned(),
            "target_date" => "issue.target_date".to_owned(),
            _ => return Err(Denial::ServerError),
        };
        if operator == "=" {
            // Single-value form on a date term: Django's `contains`
            // lookup, i.e. LIKE with metacharacters escaped. No date
            // validation: Django stores `<term>__contains=<token>` for a
            // bare token and the ORM renders a text LIKE (Django 200),
            // so garbage and partial dates such as `2026-11` match as
            // text, not as a date.
            let escaped = text
                .replace('\\', "\\\\")
                .replace('%', "\\%")
                .replace('_', "\\_");
            let holder = binder.bind_string(format!("%{escaped}%"));
            return Ok(format!("{column}::text LIKE {holder}"));
        }
        // Explicit bounds must parse as dates: Django's `get_prep_value`
        // raises `ValidationError` (400 invalid detail) on garbage.
        if text.parse::<chrono::NaiveDate>().is_err() && parse_datetime_param(text).is_none() {
            return Err(Denial::BadError(INVALID_DETAIL_BODY_MSG.to_owned()));
        }
        let holder = binder.bind_string(text.to_owned());
        let operator = if operator == ">=" { ">=" } else { "<=" };
        Ok(format!("{column} {operator} {holder}::date"))
    }
}

/// Parse an `updated_at__gt`-style datetime param the way Django's
/// `DateTimeField.get_prep_value` does (naive values attach UTC).
/// Garbage is a `ValidationError`, not SQL text.
/// `updated_at__gt` parsing: RFC-3339 (with offsets) plus Django's
/// `DATETIME_INPUT_FORMATS` naive shapes, interpreted as UTC exactly like
/// the naive datetimes Django compares in `__gt` lookups. Anything else is
/// a `ValidationError`.
fn parse_datetime_param(text: &str) -> Option<chrono::DateTime<chrono::Utc>> {
    if let Ok(aware) = chrono::DateTime::parse_from_rfc3339(text) {
        return Some(aware.with_timezone(&chrono::Utc));
    }
    for format in [
        "%Y-%m-%d %H:%M:%S%.f",
        "%Y-%m-%d %H:%M:%S",
        "%Y-%m-%d %H:%M",
        "%Y-%m-%dT%H:%M:%S%.f",
        "%Y-%m-%dT%H:%M:%S",
        "%Y-%m-%dT%H:%M",
        "%m/%d/%Y %H:%M:%S",
        "%m/%d/%Y %H:%M",
        "%m/%d/%y %H:%M:%S",
        "%m/%d/%y %H:%M",
        "%Y-%m-%d",
        "%m/%d/%Y",
        "%m/%d/%y",
    ] {
        if let Ok(naive) = chrono::NaiveDateTime::parse_from_str(text, format) {
            return Some(naive.and_utc());
        }
        if let Ok(date) = chrono::NaiveDate::parse_from_str(text, format) {
            return Some(date.and_hms_opt(0, 0, 0)?.and_utc());
        }
    }
    None
}

// ---- main query ---------------------------------------------------------------
// FROM/JOIN/WHERE shared by the list paths. Alias contract (set by the
// kernels): `issue` (issues), `state` (states), `issue_assignee`,
// `issue_cycle`, `issue_module`, `issue_mention`, `label_issue`,
// `issue_subscribers`, `issue_intake`. A relation join is INNER when a
// compiled condition references it or the m2m group filter needs it
// (Django's `filter()` join), else LEFT (Django's `__isnull` join).
// Joined tables carry no soft-delete guard: `filter()` never applies a
// related manager to a join. (The annotation subqueries are different —
// those query `.objects` managers directly, so they keep their guards.)

/// Full FROM…WHERE for the filtered issue set. Returns the SQL through
/// `LIMIT/OFFSET`-free (callers add windows, counts, ordering) and
/// reports which relation aliases render in the filter SQL (for the
/// INNER/LEFT join decision).
pub struct FilteredSet {
    pub from_where: String,
    pub values: Vec<sea_query::Value>,
    pub referenced: Vec<&'static str>,
}

/// Which filter layers a path applies. The main list, flat endpoint and
/// detail endpoint apply the rich (`ComplexFilterBackend` +
/// `IssueFilterSet`) and legacy (`issue_filters`) stacks; the v2 cursor
/// page reads only `cursor`, `description` and `updated_at__gt` in Python
/// and must skip both stacks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FilterLayers {
    /// Rich filters (`ComplexFilterBackend` + `IssueFilterSet`).
    pub rich: bool,
    /// Legacy `issue_filters` predicates.
    pub legacy: bool,
    /// Guest `created_by` scoping (false on flat/detail paths, which never
    /// check it in Python).
    pub guest_scope: bool,
}

impl FilterLayers {
    /// Main list, flat `.values()` branch and detail endpoint: everything.
    pub const FULL: Self = Self {
        rich: true,
        legacy: true,
        guest_scope: true,
    };
    /// v2 cursor page: tenant + guest + `updated_at__gt` only.
    pub const V2: Self = Self {
        rich: false,
        legacy: false,
        guest_scope: true,
    };
    /// Flat endpoint and detail endpoint: no guest scoping in Python.
    pub const NO_GUEST: Self = Self {
        rich: true,
        legacy: true,
        guest_scope: false,
    };
    /// Flat `fields=`/`expand=` branch: the view serializes the
    /// rich-filtered `queryset` — the legacy `issue_filters` never run on
    /// it (a ported bug).
    pub const SERIALIZER: Self = Self {
        rich: true,
        legacy: false,
        guest_scope: false,
    };
}

// ---- ordering ---------------------------------------------------------------
// The paginator re-orders by the *rewritten* `order_by` param with
// `NULLS LAST` plus a `-created_at` tiebreak (`OffsetPaginator.get_result`
// and the grouped variants). This resolves the rewritten key to SQL.

/// The resolved `ORDER BY` key: the value expression, the direction, and
/// any extra `FROM`-clause joins the expression needs. Only
/// `issue_cycle__cycle__name` needs joins; every other key is a column or
/// a self-contained scalar subquery over the base tables.
pub struct OrderKey {
    pub expr: String,
    pub descending: bool,
    pub joins: String,
}

/// The resolved `ORDER BY` key for the rewritten `order_by` param.
/// The default branch of `order_issue_queryset` orders by the raw param,
/// so any valid ORM path works in Python and only a truly invalid path
/// raises `FieldError` (generic 500). FK names order by their id column
/// (`estimate_point` → `estimate_point_id`, `project` → `project_id`,
/// `parent` → `parent_id`, `state` → `state_id`); `state__name` resolves
/// through the state join.
/// `link_count` / `attachment_count` / `sub_issues_count` are the
/// `Count` subquery annotations the issue lists apply
/// (`apply_annotations`). Most lists use the plain `Func(Count)` form:
/// the bare `COUNT(*)` always returns one row, so an empty set orders
/// as `0`, never `NULL`. The project list (`IssueViewSet.list`) uses the
/// grouped `Subquery` form instead, which yields no row — SQL `NULL` —
/// when empty, so empties sort `NULLS LAST` in both directions (pinned
/// live); its callers pass `null_counts`. The sub-issue scope is the
/// `IssueManager` one either way: `NULL`-state children count, triage
/// children do not — even when the triage state row itself is
/// soft-deleted, because joins never apply the related manager's guard
/// (pinned live).
/// `estimate_point__key` is the forward-FK value (`NULL` when the issue
/// has no estimate; the FK join filters nothing).
/// `issue_cycle__cycle__name` is Django's plain join, not an annotation:
/// `LEFT JOIN` over the bridge and the cycle with no `deleted_at` guard
/// on either (soft-deleted bridge rows and soft-deleted cycles both
/// sort), which fans a multi-linked issue out into one row per link
/// (pinned live: identical dicts, flat totals stay distinct-issue
/// counts). Callers splice [`OrderKey::joins`] into the row query's
/// `FROM` only — never into the flat totals. `cycle_bridge` carries an
/// already-joined bridge alias to resolve over instead of joining fresh:
/// Django reuses a same-path join for the traversal, scope included
/// (pinned live: the cycle list reuses its filtered `bridge`, so no
/// extra fan-out there; a cycle filter's `issue_cycle` join wins over
/// the base one; a filtered module sort stays within the filter).
/// Callers whose `FROM` has no bridge join pass `None`. Deeper relation
/// traversals beyond these stay a 500.
pub fn order_key(
    out_param: &str,
    orig_param: &str,
    cycle_bridge: Option<&str>,
    null_counts: bool,
) -> Result<OrderKey, Denial> {
    let descending = out_param.starts_with('-');
    let key = out_param.trim_start_matches('-');
    let mut joins = String::new();
    let count = if null_counts {
        "NULLIF(COUNT(*), 0)"
    } else {
        "COUNT(*)"
    };
    let expr = match key {
        "priority_order" => pidash_services::app_issues::ordering::priority_case_sql(),
        "state_order" => {
            pidash_services::app_issues::ordering::state_case_sql("state.\"group\"")
        }
        "min_values" => min_order_subquery(orig_param.trim_start_matches('-'))?,
        "cycle_id" => "(SELECT ci.cycle_id FROM cycle_issues ci WHERE ci.issue_id = issue.id AND ci.deleted_at IS NULL LIMIT 1)".to_owned(),
        "created_at" | "updated_at" | "sort_order" | "sequence_id" | "name" | "start_date"
        | "target_date" | "completed_at" | "id" | "is_draft" | "archived_at"
        | "deleted_at" => {
            format!("issue.\"{key}\"")
        }
        "estimate_point" => "issue.estimate_point_id".to_owned(),
        "project" => "issue.project_id".to_owned(),
        "parent" => "issue.parent_id".to_owned(),
        "state" => "issue.state_id".to_owned(),
        "state__name" => "state.name".to_owned(),
        "created_by" => "issue.created_by_id".to_owned(),
        "updated_by" => "issue.updated_by_id".to_owned(),
        "link_count" => format!(
            "(SELECT {count} FROM issue_links il WHERE il.issue_id = issue.id AND il.deleted_at IS NULL)"
        ),
        "attachment_count" => format!(
            "(SELECT {count} FROM file_assets fa WHERE fa.issue_id = issue.id AND fa.entity_type = 'ISSUE_ATTACHMENT' AND fa.deleted_at IS NULL)"
        ),
        "sub_issues_count" => format!(
            "(SELECT {count} FROM issues c LEFT JOIN states cs ON cs.id = c.state_id JOIN projects cp ON cp.id = c.project_id WHERE c.parent_id = issue.id AND c.deleted_at IS NULL AND NOT (cs.\"group\" = 'triage' AND cs.\"group\" IS NOT NULL) AND c.archived_at IS NULL AND cp.archived_at IS NULL AND c.is_draft = FALSE)"
        ),
        "estimate_point__key" => {
            "(SELECT ep.key FROM estimate_points ep WHERE ep.id = issue.estimate_point_id)".to_owned()
        }
        "issue_cycle__cycle__name" => {
            joins = match cycle_bridge {
                Some(alias) => format!(
                    "LEFT JOIN cycles AS __order_c ON __order_c.id = {alias}.cycle_id"
                ),
                None => "LEFT JOIN cycle_issues AS __order_ci ON __order_ci.issue_id = issue.id LEFT JOIN cycles AS __order_c ON __order_c.id = __order_ci.cycle_id".to_owned(),
            };
            "__order_c.name".to_owned()
        }
        _ => return Err(Denial::ServerError),
    };
    Ok(OrderKey {
        expr,
        descending,
        joins,
    })
}

/// The `Min(...)` annotation for the assignee/label/module order branch,
/// as a scalar subquery (equivalent over the joined set; NULL when empty,
/// which sorts with `NULLS LAST` like Django).
fn min_order_subquery(relation: &str) -> Result<String, Denial> {
    match relation {
        "labels__name" => Ok("(SELECT MIN(l.name) FROM issue_labels il JOIN labels l ON l.id = il.label_id AND l.deleted_at IS NULL WHERE il.issue_id = issue.id AND il.deleted_at IS NULL)".to_owned()),
        "assignees__first_name" => Ok("(SELECT MIN(u.first_name) FROM issue_assignees ia JOIN users u ON u.id = ia.assignee_id WHERE ia.issue_id = issue.id AND ia.deleted_at IS NULL)".to_owned()),
        "issue_module__module__name" => Ok("(SELECT MIN(m.name) FROM module_issues mi JOIN modules m ON m.id = mi.module_id AND m.deleted_at IS NULL WHERE mi.issue_id = issue.id AND mi.deleted_at IS NULL)".to_owned()),
        _ => Err(Denial::ServerError),
    }
}

/// True when a `FROM ... WHERE ...` fragment already joins the cycle
/// bridge as `issue_cycle` (a filter or group key referenced it). Django
/// reuses that same-path join for the cycle-name traversal instead of
/// joining again — including the filter's scope (pinned live: a filtered
/// sort does not fan out beyond the filter) — so the order key resolves
/// over it. Matches only the join clause, never filter markers (those
/// quote the alias: `"issue_cycle".`).
pub fn has_issue_cycle_join(from_where: &str) -> bool {
    from_where.contains("cycle_issues AS issue_cycle ON")
}

/// Splice [`OrderKey::joins`] into a row query's `FROM ... WHERE ...`
/// fragment, ahead of the top-level `WHERE`. Empty joins return the
/// fragment untouched, so every existing key renders byte-identical SQL.
pub fn with_order_joins(from_where: &str, order_joins: &str) -> String {
    if order_joins.is_empty() {
        return from_where.to_owned();
    }
    match from_where.find(" WHERE ") {
        Some(at) => format!(
            "{} {order_joins} {}",
            &from_where[..at],
            &from_where[at + 1..]
        ),
        None => format!("{from_where} {order_joins}"),
    }
}

// ---- row rendering ------------------------------------------------------------
// Shape a `row_to_json` record into the response object: keys in the
// view's `.values()` order, datetimes re-rendered through the serializer
// kernel, `sort_order` through Python-float formatting (Postgres JSON
// drops the `.0` DRF renders).

/// Render one row's selected keys in order as a compact JSON object.
/// `shift` selects the datetime rule: the flat `issues/list/` `.values()`
/// branch (via `user_timezone_converter`), the v2 page and the
/// `IssueSerializer` branch (via DRF `enforce_timezone` against the
/// activated actor tz) render `created_at`/`updated_at` in the actor's
/// zone; the main `issues/` list and `issues-detail/` render `.values()`
/// dicts / raw serializer dicts through the plain JSON encoder, i.e. as
/// stored (UTC).
pub fn shape_row(
    row: &Map<String, Value>,
    fields: &[String],
    timezone: &Tz,
    shift: bool,
) -> String {
    let mut out = String::from("{");
    for (index, field) in fields.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        out.push('"');
        out.push_str(field);
        out.push_str("\":");
        out.push_str(&shape_value(
            field,
            row.get(field).unwrap_or(&Value::Null),
            timezone,
            shift,
        ));
    }
    out.push('}');
    out
}

/// [`shape_row`]'s values as an insertion-ordered map (same trick as
/// [`serializer_row_map`]): the fragments are parsed back so the base keys
/// stay byte-identical while `?expand=` appends relation arrays.
fn shape_row_map(
    row: &Map<String, Value>,
    fields: &[String],
    timezone: &Tz,
    shift: bool,
) -> Result<Map<String, Value>, Denial> {
    let mut map = Map::new();
    for field in fields {
        let fragment = shape_value(
            field,
            row.get(field).unwrap_or(&Value::Null),
            timezone,
            shift,
        );
        let value = serde_json::from_str(&fragment).map_err(|_| Denial::ServerError)?;
        map.insert(field.clone(), value);
    }
    Ok(map)
}

fn shape_value(field: &str, value: &Value, timezone: &Tz, shift: bool) -> String {
    match field {
        "created_at" | "updated_at" if shift => shift_datetime(value, timezone),
        "created_at" | "updated_at" | "completed_at" | "deleted_at" => utc_datetime(value),
        "sort_order" => match value {
            Value::Number(number) => {
                let float = number.as_f64().unwrap_or(f64::NAN);
                crate::paginator::py_float_str(float)
            }
            _ => serde_json::to_string(value).unwrap_or("null".to_owned()),
        },
        _ => serde_json::to_string(value).unwrap_or("null".to_owned()),
    }
}

/// `user_timezone_converter` + DRF rendering for one value.
fn shift_datetime(value: &Value, timezone: &Tz) -> String {
    let text = match value {
        Value::String(text) => text,
        _ => return serde_json::to_string(value).unwrap_or("null".to_owned()),
    };
    match chrono::DateTime::parse_from_rfc3339(text) {
        Ok(aware) => crate::serializer::render_datetime_in(&aware, timezone),
        Err(_) => serde_json::to_string(value).unwrap_or("null".to_owned()),
    }
    .pipe(quote_json)
}

/// DRF UTC rendering (`Z` suffix) for one value.
fn utc_datetime(value: &Value) -> String {
    let text = match value {
        Value::String(text) => text,
        _ => return serde_json::to_string(value).unwrap_or("null".to_owned()),
    };
    match chrono::DateTime::parse_from_rfc3339(text) {
        Ok(aware) => crate::serializer::render_datetime(&aware.with_timezone(&chrono::Utc)),
        Err(_) => serde_json::to_string(value).unwrap_or("null".to_owned()),
    }
    .pipe(quote_json)
}

trait Pipe: Sized {
    fn pipe<F, T>(self, f: F) -> T
    where
        F: FnOnce(Self) -> T,
    {
        f(self)
    }
}

impl Pipe for String {}

fn quote_json(rendered: String) -> String {
    serde_json::to_string(&rendered).unwrap_or("null".to_owned())
}

// ---- group values ---------------------------------------------------------------
// Port of `issue_group_values`: the known group buckets per field.

/// `SELECT` for the `target_date`/`start_date`/`created_by` group-values
/// branches (`utils/grouper.py::issue_group_values`):
/// `SELECT DISTINCT {column}, issue.created_at ... ORDER BY issue.created_at DESC`.
/// The extra `created_at` select is Django's `get_extra_select`
/// (`db/models/sql/compiler.py`): plain `DISTINCT` over the value column
/// with the default `-created_at` ordering would be rejected by Postgres
/// ("ORDER BY expressions must appear in select list"), so Django selects
/// the ordering column too — `DISTINCT` then applies to the PAIR, values
/// duplicate, and NULLs are kept (no `IS NOT NULL`). Callers read column
/// 0 (`values_list(flat=True)` yields `row[0]`); NULL reads as `"None"`
/// (Python `str(None)`, `paginator.py::__get_field_dict`). `from_where` is
/// the filtered-set fragment (from/joins/where, binds first).
fn distinct_group_values_sql(column: &str, from_where: &str) -> String {
    format!(
        "SELECT DISTINCT {column} AS bucket, issue.created_at AS ordering_created_at \
         {from_where} \
         ORDER BY issue.created_at DESC"
    )
}

pub async fn group_values(
    pool: &sqlx::PgPool,
    field: &str,
    slug: &str,
    project_id: &uuid::Uuid,
    filtered: &FilteredSet,
) -> Result<Vec<String>, Denial> {
    match field {
        "target_date" | "start_date" | "created_by" => {
            let column = match field {
                "target_date" => "issue.target_date::text",
                "start_date" => "issue.start_date::text",
                _ => "issue.created_by_id::text",
            };
            let sql = distinct_group_values_sql(column, &filtered.from_where);
            let query = bind_all(&sql, filtered.values.clone())?;
            let rows = query
                .fetch_all(pool)
                .await
                .map_err(|_| Denial::ServerError)?;
            let mut out = Vec::new();
            for row in rows {
                let bucket: Option<String> =
                    row.try_get("bucket").map_err(|_| Denial::ServerError)?;
                out.push(bucket.unwrap_or_else(|| "None".to_owned()));
            }
            Ok(out)
        }
        _ => known_group_values(pool, field, slug, project_id).await,
    }
}

/// The group buckets that do not depend on the filtered set (every field
/// but `target_date` / `start_date` / `created_by`); unknown fields have
/// none.
pub async fn known_group_values(
    pool: &sqlx::PgPool,
    field: &str,
    slug: &str,
    project_id: &uuid::Uuid,
) -> Result<Vec<String>, Denial> {
    match field {
        "state_id" => {
            let rows = access::non_triage_state_ids(
                &pidash_db::pool::sea_orm_connection(pool),
                slug,
                *project_id,
            )
            .await
            .map_err(|_| Denial::ServerError)?;
            Ok(rows.into_iter().map(|id| id.to_string()).collect())
        }
        "labels__id" => {
            let rows = access::label_ids(
                &pidash_db::pool::sea_orm_connection(pool),
                slug,
                *project_id,
            )
            .await
            .map_err(|_| Denial::ServerError)?;
            let mut out: Vec<String> = rows.into_iter().map(|id| id.to_string()).collect();
            out.push("None".to_owned());
            Ok(out)
        }
        "assignees__id" => {
            let rows = access::member_ids(
                &pidash_db::pool::sea_orm_connection(pool),
                slug,
                *project_id,
            )
            .await
            .map_err(|_| Denial::ServerError)?;
            Ok(rows
                .into_iter()
                .flatten()
                .map(|id| id.to_string())
                .collect())
        }
        "issue_module__module_id" => {
            let rows = access::module_ids(
                &pidash_db::pool::sea_orm_connection(pool),
                slug,
                *project_id,
            )
            .await
            .map_err(|_| Denial::ServerError)?;
            let mut out: Vec<String> = rows.into_iter().map(|id| id.to_string()).collect();
            out.push("None".to_owned());
            Ok(out)
        }
        "cycle_id" => {
            let rows = access::cycle_ids(
                &pidash_db::pool::sea_orm_connection(pool),
                slug,
                *project_id,
            )
            .await
            .map_err(|_| Denial::ServerError)?;
            let mut out: Vec<String> = rows.into_iter().map(|id| id.to_string()).collect();
            out.push("None".to_owned());
            Ok(out)
        }
        "project_id" => {
            let rows =
                access::workspace_project_ids(&pidash_db::pool::sea_orm_connection(pool), slug)
                    .await
                    .map_err(|_| Denial::ServerError)?;
            let out: Vec<String> = rows.into_iter().map(|id| id.to_string()).collect();
            Ok(out)
        }
        "priority" => Ok(PRIORITY_VALUES
            .iter()
            .map(|value| (*value).to_owned())
            .collect()),
        "state__group" => Ok(STATE_GROUP_VALUES
            .iter()
            .map(|value| (*value).to_owned())
            .collect()),
        _ => Ok(Vec::new()),
    }
}

// ---- handlers ---------------------------------------------------------------

type HandlerResult = Result<Response, Denial>;

/// Parse the list-family query params without touching the database; auth
/// and tenant resolution run inside the shared list operation.
fn parse_list_params(query: &QueryMap, mode: ListMode) -> Result<ListParams, Denial> {
    let (require_issues, strict_per_page, check_mismatch) = match mode {
        ListMode::Main => (false, true, true),
        ListMode::Detail => (false, true, false),
        ListMode::Flat => (true, false, false),
        ListMode::Lenient => (false, false, false),
    };
    if check_mismatch {
        let multi = multi_map(query);
        let group_by = multi
            .get("group_by")
            .and_then(|values| values.last().map(String::as_str));
        let sub_group_by = multi
            .get("sub_group_by")
            .and_then(|values| values.last().map(String::as_str));
        if let Some(mismatch) = raw_group_mismatch(group_by, sub_group_by) {
            return Err(denial_from_param(mismatch));
        }
    }
    let options = ParseOptions {
        require_issues,
        strict_per_page,
    };
    let params = ListParams::parse_with(&multi_map(query), options).map_err(denial_from_param)?;
    if check_mismatch {
        if let Some(mismatch) = params.group_mismatch() {
            return Err(Denial::BadError(mismatch.message));
        }
    }
    Ok(params)
}

/// Frontend query adapter: parses the wire query into the operation's
/// typed filters/query. No HTTP shape leaves this function.
fn build_list_query(
    params: &ListParams,
    query: &QueryMap,
    include: pidash_services::operations::issue::IssueListInclude,
) -> Result<pidash_services::operations::issue::IssueListQuery, Denial> {
    use pidash_services::operations::issue::IssueListInclude as I;
    use pidash_services::read::issue_list_engine::{
        filter_error, parse_datetime_param, FilterLayers, IssueListFilters,
    };
    let layers = match include {
        I::Main { .. } => FilterLayers::FULL,
        I::Detail | I::FlatValues => FilterLayers::NO_GUEST,
        I::FlatSerializer => FilterLayers::SERIALIZER,
        I::V2 => FilterLayers::V2,
        _ => FilterLayers::FULL,
    };
    let rich = if layers.rich {
        let raw = query_last(query, "filters").unwrap_or_default();
        if raw.is_empty() {
            None
        } else {
            pidash_db::filter::FilterTree::parse_param_opt(&raw).map_err(
                |error| match filter_error(error) {
                    pidash_services::read::issue_list_engine::ListError::BadFilter(m, c) => {
                        Denial::BadFilter(m, c)
                    }
                    _ => Denial::ServerError,
                },
            )?
        }
    } else {
        None
    };
    let legacy = if layers.legacy {
        let flat: HashMap<String, String> = query
            .keys()
            .filter_map(|key| query_last(query, key).map(|last| (key.clone(), last)))
            .collect();
        let today = chrono::Utc::now().date_naive();
        Some(
            pidash_db::issue_filters::issue_filters_get(&flat, "", today)
                .map_err(|_| Denial::ServerError)?,
        )
    } else {
        None
    };
    let updated_at_gt = match include {
        I::Main { .. } | I::V2 => match params.updated_at_gt.as_deref() {
            Some(raw) => Some(
                parse_datetime_param(raw)
                    .ok_or_else(|| Denial::BadError(INVALID_DETAIL_BODY_MSG.to_owned()))?,
            ),
            None => None,
        },
        _ => None,
    };
    let (group_by, sub_group_by, expand) = match include {
        I::Main { .. } | I::FlatValues => {
            (params.group_by.clone(), params.sub_group_by.clone(), None)
        }
        I::Detail => (None, None, params.expand.clone()),
        I::FlatSerializer => (None, None, params.expand.clone()),
        _ => (None, None, None),
    };
    Ok(pidash_services::operations::issue::IssueListQuery {
        filters: IssueListFilters {
            rich,
            legacy,
            updated_at_gt,
        },
        order_by: params.order_by.clone(),
        group_by,
        sub_group_by,
        per_page: params.per_page,
        cursor: Some(params.cursor_raw.clone()),
        issue_ids: None,
        description: params.description,
        expand,
        work_item_filters: None,
        external_lookup: None,
    })
}

pub(crate) fn list_error_response(
    error: pidash_services::operations::issue::IssueListError,
) -> Response {
    use pidash_services::operations::issue::IssueListError as E;
    match error {
        E::Auth(op) => crate::surface::web::render_error(op),
        E::BadDetail(message) => Denial::BadDetail(message).into_response(),
        E::BadRequest(message) => Denial::BadError(message).into_response(),
        E::BadFilter(message, code) => Denial::BadFilter(message, code).into_response(),
        E::ServerError => Denial::ServerError.into_response(),
    }
}

/// Render a loaded flat page (main list or detail list) from the shared
/// operation's rows; no query runs here.
fn render_flat_page(
    page: &pidash_services::operations::issue::list::IssueFlatPage,
    fields: &[String],
    timezone: &Tz,
    shift: bool,
    expands_requested: bool,
) -> Result<Response, Denial> {
    let shaped: Vec<String> = if expands_requested {
        let mut out = Vec::with_capacity(page.rows.len());
        for (index, row) in page.rows.iter().enumerate() {
            let mut body = shape_row_map(row, fields, timezone, shift)?;
            if let Some(extra) = page.expand_rows.get(index) {
                for (key, value) in extra {
                    body.insert(key.clone(), value.clone());
                }
            }
            out.push(serde_json::to_string(&Value::Object(body)).map_err(|_| Denial::ServerError)?);
        }
        out
    } else {
        page.rows
            .iter()
            .map(|row| shape_row(row, fields, timezone, shift))
            .collect()
    };
    Ok(json_response(envelope(
        None,
        None,
        page.total_count,
        &page.next.to_string(),
        &page.prev.to_string(),
        page.next.has_results_or_false(),
        page.prev.has_results_or_false(),
        shaped.len(),
        page.max_hits,
        page.total_count,
        &format!("[{}]", shaped.join(",")),
    )))
}

/// Render a loaded grouped page from the shared operation's rows/totals.
fn render_grouped_page(
    page: &pidash_services::operations::issue::list::IssueGroupedPage,
    group_by: &str,
    sub_group_by: Option<&str>,
    timezone: &Tz,
) -> Result<Response, Denial> {
    use crate::paginator::{
        process_grouped_results, process_sub_grouped_results, sub_field_dict, sub_total_dicts,
        total_dict,
    };
    let totals = total_dict(&page.group_totals);
    let fields = on_results_fields(Some(group_by), sub_group_by);
    let shaped: Vec<Map<String, Value>> = page
        .rows
        .iter()
        .map(|row| shape_map(row, &fields, timezone, false))
        .collect();
    let results_value = match sub_group_by {
        Some(sub) => {
            let (_, sub_totals_map) = sub_total_dicts(&page.group_totals, &page.sub_totals);
            let seeded = sub_field_dict(&page.group_fields, &totals, &sub_totals_map)
                .map_err(|_| Denial::ServerError)?;
            let Value::Object(cells) = seeded else {
                return Err(Denial::ServerError);
            };
            process_sub_grouped_results(&shaped, group_by, sub, cells)
                .map_err(|_| Denial::ServerError)?
        }
        None => process_grouped_results(&shaped, group_by, &page.group_fields, &totals)
            .map_err(|_| Denial::ServerError)?,
    };
    let results_json = serde_json::to_string(&results_value).map_err(|_| Denial::ServerError)?;
    Ok(json_response(envelope(
        Some(group_by),
        sub_group_by,
        page.total_count,
        &page.next.to_string(),
        &page.prev.to_string(),
        page.next.has_results_or_false(),
        page.prev.has_results_or_false(),
        page.window_len,
        page.max_hits,
        page.total_count,
        &results_json,
    )))
}

/// Run the shared list operation for a web project list endpoint.
///
/// Authorization runs before the frontend adapter parses the query, matching
/// the old handler order (gate before params), and only once: the proof from
/// `authorize_scope` is handed straight to `list_with_auth`.
#[allow(clippy::result_large_err)]
async fn run_web_list<P>(
    state: &AppState,
    slug: &str,
    project_raw: &str,
    extension: Option<axum::Extension<crate::middleware::SessionHandle>>,
    include: pidash_services::operations::issue::IssueListInclude,
    parse: impl FnOnce() -> Result<(P, pidash_services::operations::issue::IssueListQuery), Denial>,
) -> Result<
    (
        pidash_services::operations::issue::list::IssueListPage,
        Tz,
        P,
    ),
    Response,
> {
    use pidash_services::operations::authz::ProjectRef;
    let deps = state.web_deps().ok_or_else(|| {
        crate::surface::web::render_error(pidash_services::operations::error::OpError::Internal)
    })?;
    let session =
        crate::surface::web::WebSession::resolve(state, extension.as_ref().map(|value| &value.0))
            .await
            .map_err(axum::response::IntoResponse::into_response)?;
    let auth = pidash_services::operations::issue::authorize_scope(
        &deps,
        session.as_actor(),
        pidash_services::operations::issue::IssueListScope::Project(ProjectRef::from_path(
            slug,
            project_raw,
        )),
    )
    .await
    .map_err(list_error_response)?;
    let (parsed, typed) = parse().map_err(Denial::into_response)?;
    let timezone = session.timezone();
    let page = pidash_services::operations::issue::list_with_auth(&deps, auth, typed, include)
        .await
        .map_err(list_error_response)?;
    Ok((page, timezone, parsed))
}

/// Shared preamble: gate + parsed params + filtered set + order key.
/// `extra_where` carries path-specific predicates (`updated_at__gt`,
/// `pk__in`); callers splice their binds through `extra_binds`.
pub struct ListContext {
    pub gate: Gate,
    pub params: ListParams,
    pub pool: sqlx::PgPool,
    pub slug: String,
}

/// Which list-family path a [`list_context`] call serves. The main
/// `issues/` list validates `per_page` and the group mismatch; the detail
/// endpoint validates `per_page` (through its paginator) but never the
/// mismatch; the flat, v2 and deleted paths read neither param in Python,
/// so they parse leniently (a strict parse would 400 where Django 200s).
/// The flat path additionally checks `issues`-required first, before any
/// `per_page` handling.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListMode {
    Main,
    Detail,
    Flat,
    Lenient,
}

fn denial_from_param(error: pidash_services::app_issues::ParamError) -> Denial {
    if error.key == "detail" {
        Denial::BadDetail(error.message)
    } else {
        Denial::BadError(error.message)
    }
}

pub async fn list_context(
    state: AppState,
    slug: String,
    project_id: String,
    query: &QueryMap,
    extension: Option<axum::Extension<crate::middleware::SessionHandle>>,
    mode: ListMode,
) -> Result<ListContext, Denial> {
    let gate = resolve_gate(&state, &slug, &project_id, extension).await?;
    let (require_issues, strict_per_page, check_mismatch) = match mode {
        ListMode::Main => (false, true, true),
        ListMode::Detail => (false, true, false),
        ListMode::Flat => (true, false, false),
        ListMode::Lenient => (false, false, false),
    };
    // Main-list order: the group mismatch is checked in-view before
    // `paginate` parses `per_page`/cursor.
    if check_mismatch {
        let multi = multi_map(query);
        let group_by = multi
            .get("group_by")
            .and_then(|values| values.last().map(String::as_str));
        let sub_group_by = multi
            .get("sub_group_by")
            .and_then(|values| values.last().map(String::as_str));
        if let Some(mismatch) = raw_group_mismatch(group_by, sub_group_by) {
            return Err(denial_from_param(mismatch));
        }
    }
    let options = ParseOptions {
        require_issues,
        strict_per_page,
    };
    let params = ListParams::parse_with(&multi_map(query), options).map_err(denial_from_param)?;
    if check_mismatch {
        if let Some(mismatch) = params.group_mismatch() {
            return Err(Denial::BadError(mismatch.message));
        }
    }
    let pool = state
        .pools()
        .map(|pools| pools.primary().clone())
        .ok_or(Denial::ServerError)?;
    Ok(ListContext {
        gate,
        params,
        pool,
        slug,
    })
}

/// `GET .../issues/`: grouped / sub-grouped / flat paginated list.
#[allow(clippy::result_large_err)]
pub async fn list_issues(
    State(state): State<AppState>,
    Path((slug, project_id)): Path<(String, String)>,
    Query(query): Query<QueryMap>,
    extension: Option<axum::Extension<crate::middleware::SessionHandle>>,
) -> Result<Response, Response> {
    list_issues_inner(state, slug, project_id, &query, extension, false).await
}

/// `GET .../epics/` (`epics.py:65-66` + the inherited list): the issues
/// list pipeline over the epic-filtered queryset — `IssueViewSet.list`
/// with `type__is_epic=True`, so grouping, pagination, rich filters, and
/// the guest rule all behave identically.
#[allow(clippy::result_large_err)]
pub async fn epic_list_issues(
    State(state): State<AppState>,
    Path((slug, project_id)): Path<(String, String)>,
    Query(query): Query<QueryMap>,
    extension: Option<axum::Extension<crate::middleware::SessionHandle>>,
) -> Result<Response, Response> {
    list_issues_inner(state, slug, project_id, &query, extension, true).await
}

/// The `IssueViewSet.list` pipeline after extraction: `epic_only`
/// adds the epic boundary to the filtered set (`epics.py:65-66`).
#[allow(clippy::result_large_err)]
async fn list_issues_inner(
    state: AppState,
    slug: String,
    project_id: String,
    query: &QueryMap,
    extension: Option<axum::Extension<crate::middleware::SessionHandle>>,
    epic_only: bool,
) -> Result<Response, Response> {
    let include = pidash_services::operations::issue::IssueListInclude::Main { epic_only };
    let (page, timezone, params) =
        run_web_list(&state, &slug, &project_id, extension, include, || {
            let params = parse_list_params(query, ListMode::Main)?;
            let typed = build_list_query(&params, query, include)?;
            Ok((params, typed))
        })
        .await?;
    let group_by = params.group_by.clone();
    let sub_group_by = params.sub_group_by.clone();
    match page {
        pidash_services::operations::issue::list::IssueListPage::Grouped(grouped) => {
            let group = group_by
                .as_deref()
                .ok_or_else(|| Denial::ServerError.into_response())?;
            render_grouped_page(&grouped, group, sub_group_by.as_deref(), &timezone)
                .map_err(IntoResponse::into_response)
        }
        pidash_services::operations::issue::list::IssueListPage::Flat(flat) => {
            let fields: Vec<String> = on_results_fields(None, None);
            render_flat_page(&flat, &fields, &timezone, false, false)
                .map_err(IntoResponse::into_response)
        }
        _ => Err(Denial::ServerError.into_response()),
    }
}

/// The project list's annotations (`IssueViewSet.apply_annotations`):
/// grouped `Count` subqueries (empty → `NULL`), guarded arrays with the
/// archived-module guard.
pub(crate) const LIST_ANNOTATIONS: list_engine::Annotations = list_engine::Annotations {
    arrays: true,
    skip_array: None,
    assignee_active_member: false,
    module_archived_guard: true,
    scalar_counts: false,
};

/// The flat (non-grouped) branch of `IssueViewSet.list`, through
/// `issue_on_results` (hence `state__group`, no `deleted_at`) — shared
/// with `issues-detail/`, which passes the `IssueListDetailSerializer`
/// annotations (no archived-module guard, scalar counts) and field list
/// (no `state__group`).
#[allow(clippy::too_many_arguments)]
pub(crate) async fn flat_paginated_response(
    context: &ListContext,
    set: &list_engine::IssueSet,
    key: &list_engine::OrderExpr,
    per_page: i64,
    cursor: crate::paginator::Cursor,
    annotations: list_engine::Annotations,
    fields: Vec<String>,
    shift: bool,
    expands: Option<&[String]>,
) -> HandlerResult {
    use crate::paginator::{
        apply_offset_window, max_hits, next_cursor, offset_window, prev_cursor,
    };
    let limit = per_page.min(1000);
    let window = offset_window(limit, cursor.offset, cursor.value, cursor.is_prev, None)
        .map_err(page_denial)?;
    // The cycle-name traversal joins ride on the row query only: fan-out
    // rows differ in `__order_key`, so `DISTINCT` keeps one row per link
    // like Django, while the totals below stay distinct-issue counts.
    let page_stmt = list_engine::flat_page(
        set,
        annotations,
        key,
        window.stop - window.offset,
        window.offset,
    )?;
    let rows = list_engine::fetch_rows(&context.pool, page_stmt).await?;
    let has_more = rows.len() as i64 > limit;
    let page: Vec<Map<String, Value>> = apply_offset_window(&rows, limit)
        .map_err(page_denial)?
        .into_iter()
        .collect();
    let total_count =
        list_engine::fetch_n(&context.pool, &list_engine::count_distinct(set)).await?;
    let next = next_cursor(limit, window.page, has_more);
    let prev = prev_cursor(limit, window.page);
    let shaped: Vec<String> = match expands {
        None => page
            .iter()
            .map(|row| shape_row(row, &fields, &context.gate.timezone, shift))
            .collect::<Vec<_>>(),
        Some(names) => {
            let mut out = Vec::with_capacity(page.len());
            for row in &page {
                let mut body = shape_row_map(row, &fields, &context.gate.timezone, shift)?;
                let issue_id = expand::row_uuid(row, "id")?.ok_or(Denial::ServerError)?;
                expand::append_detail_list_expand(&context.pool, issue_id, names, &mut body)
                    .await?;
                out.push(
                    serde_json::to_string(&Value::Object(body)).map_err(|_| Denial::ServerError)?,
                );
            }
            out
        }
    };
    Ok(json_response(envelope(
        None,
        None,
        total_count,
        &next.to_string(),
        &prev.to_string(),
        next.has_results_or_false(),
        prev.has_results_or_false(),
        shaped.len(),
        max_hits(total_count, limit).map_err(page_denial)?,
        total_count,
        &format!("[{}]", shaped.join(",")),
    )))
}

/// Map a paginator-kernel error to its HTTP fate: `BadPaginationError`
/// subclasses become `ParseError` 400s; lazy-queryset `ValueError`s and
/// arithmetic errors propagate to the generic 500.
pub fn page_denial(error: crate::paginator::PageError) -> Denial {
    use crate::paginator::PageError as E;
    match error {
        E::InvalidCursor
        | E::InvalidPerPage
        | E::PerPageTooLarge(_)
        | E::OffsetTooLarge
        | E::NegativeOffset => Denial::BadDetail(error.detail()),
        E::NegativeSlice | E::ZeroLimit | E::NonFiniteCursor | E::MissingOrderKey => {
            Denial::ServerError
        }
    }
}

/// Grouped / sub-grouped branch with the window-function paginators.
/// Grouping itself runs through the F-07 kernel groupers
/// (`process_grouped_results` / `process_sub_grouped_results`); `count`
/// is the pre-grouping window length, exactly like `CursorResult.__len__`.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn grouped_response(
    context: &ListContext,
    set: &list_engine::IssueSet,
    group_by: &str,
    sub_group_by: Option<String>,
    key: &list_engine::OrderExpr,
    per_page: i64,
    cursor: crate::paginator::Cursor,
    // True for the archive list: group totals count archived rows
    // (`archived_at IS NOT NULL`) instead of live rows (DIFF-58).
    count_archived: bool,
) -> HandlerResult {
    use crate::paginator::{
        grouped_max_hits, grouped_window, next_cursor, prev_cursor, process_grouped_results,
        process_sub_grouped_results, sub_field_dict, sub_total_dicts, total_dict,
    };
    let limit = per_page.min(1000);
    let window = grouped_window(limit, cursor.offset, cursor.value, None).map_err(page_denial)?;
    // Grouped `Count` annotations: empty counts render NULL.
    let annotations = list_engine::Annotations {
        skip_array: skip_array_for(group_by),
        ..LIST_ANNOTATIONS
    };
    // The cycle-name traversal joins ride on the row query: the window
    // numbers fan-out rows like Django's, and the final order is global.
    let page_stmt = list_engine::grouped_page(
        set,
        group_by,
        sub_group_by.as_deref(),
        annotations,
        key,
        window.offset,
        window.stop,
    )?;
    let rows = list_engine::fetch_rows(&context.pool, page_stmt).await?;
    let has_more = rows.iter().any(|row| {
        row.get("__rn")
            .and_then(|value| value.as_i64())
            .map(|rn| rn >= window.stop)
            .unwrap_or(false)
    });
    let page: Vec<Map<String, Value>> = rows
        .into_iter()
        .filter(|row| {
            row.get("__rn")
                .and_then(|value| value.as_i64())
                .map(|rn| rn < window.stop)
                .unwrap_or(false)
        })
        .collect();
    // `if results:` tests the window, and `count` is its length.
    let window_empty = page.is_empty();
    let window_len = page.len();
    // Totals over the filtered set with the intake/archived/draft count filter.
    let group_totals = list_engine::fetch_group_totals(
        &context.pool,
        &list_engine::group_totals(set, group_by, count_archived)?,
    )
    .await?;
    if !window_empty && group_totals.is_empty() {
        // `...order_by("-count")[0]` on an empty group list: IndexError.
        return Err(Denial::ServerError);
    }
    let totals = total_dict(&group_totals);
    let next = next_cursor(limit, window.page, has_more);
    let prev = prev_cursor(limit, window.page);
    // Grouped `total_count`/`total_results` are `queryset.count()` over
    // the order-joined rows (pinned live: fan-out links count, so a
    // 5-issue list with two doubled issues answers 7). Without traversal
    // joins the sets coincide and the distinct count stands.
    let total_stmt = if key.joins.is_empty() {
        list_engine::count_distinct(set)
    } else {
        list_engine::count_rows(set, key.joins)
    };
    let total_count = list_engine::fetch_n(&context.pool, &total_stmt).await?;
    let fields = on_results_fields(Some(group_by), sub_group_by.as_deref());
    let shaped: Vec<Map<String, Value>> = page
        .iter()
        .map(|row| shape_map(row, &fields, &context.gate.timezone, false))
        .collect();
    let group_fields = list_engine::group_values(
        &context.pool,
        group_by,
        &context.slug,
        &context.gate.project_id,
        set,
    )
    .await?;
    let results_value = match &sub_group_by {
        Some(sub) => {
            let sub_pairs = list_engine::fetch_sub_totals(
                &context.pool,
                &list_engine::sub_totals(set, group_by, sub, count_archived)?,
            )
            .await?;
            let (group_totals_map, sub_totals_map) = sub_total_dicts(&group_totals, &sub_pairs);
            let _ = group_totals_map;
            let seeded = sub_field_dict(&group_fields, &totals, &sub_totals_map)
                .map_err(|_| Denial::ServerError)?;
            let Value::Object(cells) = seeded else {
                return Err(Denial::ServerError);
            };
            process_sub_grouped_results(&shaped, group_by, sub, cells)
                .map_err(|_| Denial::ServerError)?
        }
        None => process_grouped_results(&shaped, group_by, &group_fields, &totals)
            .map_err(|_| Denial::ServerError)?,
    };
    let results_json = serde_json::to_string(&results_value).map_err(|_| Denial::ServerError)?;
    Ok(json_response(envelope(
        Some(group_by),
        sub_group_by.as_deref(),
        total_count,
        &next.to_string(),
        &prev.to_string(),
        next.has_results_or_false(),
        prev.has_results_or_false(),
        window_len,
        grouped_max_hits(window_empty, top_group_count(&group_totals), limit)
            .map_err(page_denial)?,
        total_count,
        &results_json,
    )))
}

/// Largest raw group count, for grouped `max_hits`.
fn top_group_count(pairs: &[(String, i64)]) -> i64 {
    pairs.iter().map(|(_, count)| *count).max().unwrap_or(0)
}

/// Shape a row into an ordered map (for grouping). Grouped main-list rows
/// render datetimes as stored (no `user_timezone_converter` on that path).
fn shape_map(
    row: &Map<String, Value>,
    fields: &[String],
    timezone: &Tz,
    shift: bool,
) -> Map<String, Value> {
    let mut out = Map::new();
    for field in fields {
        let value = row.get(field).unwrap_or(&Value::Null);
        out.insert(
            field.clone(),
            shape_json_value(field, value, timezone, shift),
        );
    }
    // Group raw keys ride along for the grouper (not in the field list
    // for m2m groups they are appended by on_results_fields already).
    for (key, value) in row {
        if (key == "labels__id" || key == "assignees__id" || key == "issue_module__module_id")
            && !out.contains_key(key)
        {
            out.insert(key.clone(), value.clone());
        }
    }
    out
}

fn shape_json_value(field: &str, value: &Value, timezone: &Tz, shift: bool) -> Value {
    match field {
        "created_at" | "updated_at" if shift => match value {
            Value::String(text) => match chrono::DateTime::parse_from_rfc3339(text) {
                Ok(aware) => Value::String(crate::serializer::render_datetime_in(&aware, timezone)),
                Err(_) => value.clone(),
            },
            _ => value.clone(),
        },
        "created_at" | "updated_at" | "completed_at" | "deleted_at" => match value {
            Value::String(text) => match chrono::DateTime::parse_from_rfc3339(text) {
                Ok(aware) => Value::String(crate::serializer::render_datetime(
                    &aware.with_timezone(&chrono::Utc),
                )),
                Err(_) => value.clone(),
            },
            _ => value.clone(),
        },
        "sort_order" => match value {
            Value::Number(number) => {
                let float = number.as_f64().unwrap_or(f64::NAN);
                serde_json::Number::from_f64(float)
                    .map(Value::Number)
                    .unwrap_or_else(|| value.clone())
            }
            _ => value.clone(),
        },
        _ => value.clone(),
    }
}

/// The array annotation the grouper skips for an m2m group field.
fn skip_array_for(group_by: &str) -> Option<&'static str> {
    match group_by {
        "labels__id" => Some("label_ids"),
        "assignees__id" => Some("assignee_ids"),
        "issue_module__module_id" => Some("module_ids"),
        _ => None,
    }
}

/// Whether the pagination window itself is empty (`if results:` in
/// `get_result` guards `max_hits`).
/// `GET .../issues/list/`: flat fetch of an explicit id set. With
/// `fields`/`expand` present the view returns `IssueSerializer` rows over
/// the rich-filtered `queryset` instead of the `.values()` list; otherwise
/// the `.values()` branch runs.
/// Both branches apply the DR-73 guest scope through the operation.
#[allow(clippy::result_large_err)]
pub async fn flat_list(
    State(state): State<AppState>,
    Path((slug, project_id)): Path<(String, String)>,
    Query(query): Query<QueryMap>,
    extension: Option<axum::Extension<crate::middleware::SessionHandle>>,
) -> Result<Response, Response> {
    let serializer_shape =
        raw_has_list_values(&query, "fields") || raw_has_list_values(&query, "expand");
    let include = if serializer_shape {
        pidash_services::operations::issue::IssueListInclude::FlatSerializer
    } else {
        pidash_services::operations::issue::IssueListInclude::FlatValues
    };
    let parse = || -> Result<_, Denial> {
        let params = parse_list_params(&query, ListMode::Flat)?;
        let raw_ids = params.issue_ids.clone().unwrap_or_default();
        let mut validated = Vec::with_capacity(raw_ids.len());
        for id in &raw_ids {
            validated.push(
                id.parse::<uuid::Uuid>()
                    .map_err(|_| Denial::BadError(INVALID_DETAIL_BODY_MSG.to_owned()))?,
            );
        }
        let mut typed = build_list_query(&params, &query, include)?;
        typed.issue_ids = Some(validated);
        Ok((params, typed))
    };
    let (page, timezone, params) =
        run_web_list(&state, &slug, &project_id, extension, include, parse).await?;
    if serializer_shape {
        let pidash_services::operations::issue::list::IssueListPage::Rows(rows) = page else {
            return Err(Denial::ServerError.into_response());
        };
        let fields: Vec<String> = SERIALIZER_FIELDS
            .iter()
            .map(|name| (*name).to_owned())
            .collect();
        let mut shaped = Vec::with_capacity(rows.rows.len());
        for (index, row) in rows.rows.iter().enumerate() {
            let mut body =
                serializer_row_map(row, &fields, &timezone).map_err(IntoResponse::into_response)?;
            if let Some(values) = rows.expand_values.get(index) {
                for (key, value) in values {
                    body.insert(key.clone(), value.clone());
                }
            }
            shaped.push(
                serde_json::to_string(&Value::Object(body))
                    .map_err(|_| Denial::ServerError.into_response())?,
            );
        }
        return Ok(json_response(format!("[{}]", shaped.join(","))));
    }
    let pidash_services::operations::issue::list::IssueListPage::Rows(rows) = page else {
        return Err(Denial::ServerError.into_response());
    };
    let _ = params;
    let fields: Vec<String> = LIST_VALUES_FIELDS
        .iter()
        .map(|name| (*name).to_owned())
        .collect();
    let shaped: Vec<String> = rows
        .rows
        .iter()
        .map(|row| shape_row(row, &fields, &timezone, true))
        .collect();
    Ok(json_response(format!("[{}]", shaped.join(","))))
}

/// Whether a list-shaped query parameter carries at least one non-empty item
/// after `app_issues::split_list`.
fn raw_has_list_values(query: &QueryMap, name: &str) -> bool {
    query_last(query, name)
        .map(|raw| raw.split(',').any(|part| !part.is_empty()))
        .unwrap_or(false)
}

/// `IssueSerializer` keys present on the flat `fields=`/`expand=` branch,
/// in `Meta.fields` order. Annotation-backed keys (`cycle_id`,
/// `module_ids`, `label_ids`, `assignee_ids`, `sub_issues_count`,
/// `attachment_count`, `link_count`) are absent: the view serializes the
/// un-annotated `queryset`, so DRF's missing-attribute rule (`SkipField`
/// on non-required fields) omits them. `type_id` (a model column) and
/// `is_epic` (a `SerializerMethodField`) always render.
const SERIALIZER_FIELDS: &[&str] = &[
    "id",
    "name",
    "state_id",
    "sort_order",
    "completed_at",
    "estimate_point",
    "priority",
    "complexity_score",
    "start_date",
    "target_date",
    "sequence_id",
    "project_id",
    "parent_id",
    "type_id",
    "is_epic",
    "assigned_pod_id",
    "assigned_runner_id",
    "agent_executor",
    "work_type",
    "created_at",
    "updated_at",
    "created_by",
    "updated_by",
    "is_draft",
    "archived_at",
    "is_synced",
];

/// One `IssueSerializer` row: model fields in `Meta.fields` order with
/// every DRF `DateTimeField` shifted into the actor's zone
/// (`enforce_timezone` against the activated tz, `Z`-normalized like the
/// flat `.values()` converter path).
/// One `IssueSerializer` field rendered as a JSON fragment.
fn serializer_shape_value(field: &str, value: &Value, timezone: &Tz) -> String {
    match field {
        "created_at" | "updated_at" | "completed_at" | "archived_at" => {
            shift_datetime(value, timezone)
        }
        "sort_order" => match value {
            Value::Number(number) => {
                let float = number.as_f64().unwrap_or(f64::NAN);
                crate::paginator::py_float_str(float)
            }
            _ => serde_json::to_string(value).unwrap_or("null".to_owned()),
        },
        _ => serde_json::to_string(value).unwrap_or("null".to_owned()),
    }
}

/// The same row as an insertion-ordered map: each fragment is parsed back to
/// its value, so the base keys stay byte-identical while `?expand=` can
/// append or clobber keys in DRF's positions.
fn serializer_row_map(
    row: &Map<String, Value>,
    fields: &[String],
    timezone: &Tz,
) -> Result<Map<String, Value>, Denial> {
    let mut map = Map::new();
    for field in fields {
        let fragment =
            serializer_shape_value(field, row.get(field).unwrap_or(&Value::Null), timezone);
        let value = serde_json::from_str(&fragment).map_err(|_| Denial::ServerError)?;
        map.insert(field.clone(), value);
    }
    Ok(map)
}

/// `GET .../issues-detail/`: `IssueDetailEndpoint.get` — the permission
/// `Exists` subquery over the same filtered set, the prefetch-equivalent
/// arrays (manager-deleted-guarded, no archived-module guard),
/// `order_issue_queryset`, and the plain `OffsetPaginator` shaping rows
/// with `IssueListDetailSerializer`.
///
/// Differences from [`list_issues`], all literal from base.py:
/// - no `updated_at__gt` and no `group_by`/`sub_group_by` (those params
///   are parsed for `per_page`/`cursor`/`order_by` only; they never
///   mismatch here),
/// - no `recent_visited_task` side effect (the view never fires it),
/// - rows render datetimes as stored (the hand-written `to_representation`
///   returns raw values; no `user_timezone_converter` runs here),
/// - `fields=` is ignored by the serializer and `expand=` only appends
///   relation arrays, so with no `expand` the shape is [`DETAIL_FIELDS`].
///   `expand=issue_relation|issue_related` appends the inline relation dicts
///   ([`expand::append_detail_list_expand`]); every other name — including
///   `sub_issues` — is silently ignored.
#[allow(clippy::result_large_err)]
pub async fn detail_list(
    State(state): State<AppState>,
    Path((slug, project_id)): Path<(String, String)>,
    Query(query): Query<QueryMap>,
    extension: Option<axum::Extension<crate::middleware::SessionHandle>>,
) -> Result<Response, Response> {
    let include = pidash_services::operations::issue::IssueListInclude::Detail;
    let (page, timezone, params) =
        run_web_list(&state, &slug, &project_id, extension, include, || {
            let params = parse_list_params(&query, ListMode::Detail)?;
            let typed = build_list_query(&params, &query, include)?;
            Ok((params, typed))
        })
        .await?;
    let expands_requested = params.expand.is_some();
    let pidash_services::operations::issue::list::IssueListPage::Flat(flat) = page else {
        return Err(Denial::ServerError.into_response());
    };
    let fields: Vec<String> = DETAIL_FIELDS
        .iter()
        .map(|name| (*name).to_owned())
        .collect();
    render_flat_page(&flat, &fields, &timezone, false, expands_requested)
        .map_err(IntoResponse::into_response)
}

/// `GET .../v2/issues/`: cursor page over `updated_at`.
#[allow(clippy::result_large_err)]
pub async fn v2_list(
    State(state): State<AppState>,
    Path((slug, project_id)): Path<(String, String)>,
    Query(query): Query<QueryMap>,
    extension: Option<axum::Extension<crate::middleware::SessionHandle>>,
) -> Result<Response, Response> {
    let include = pidash_services::operations::issue::IssueListInclude::V2;
    let (page, timezone, params) =
        run_web_list(&state, &slug, &project_id, extension, include, || {
            let params = parse_list_params(&query, ListMode::Lenient)?;
            let typed = build_list_query(&params, &query, include)?;
            Ok((params, typed))
        })
        .await?;
    let pidash_services::operations::issue::list::IssueListPage::V2(v2) = page else {
        return Err(Denial::ServerError.into_response());
    };
    let fields: Vec<String> = v2_fields(params.description)
        .into_iter()
        .map(str::to_owned)
        .collect();
    let shaped: Vec<String> = v2
        .rows
        .iter()
        .map(|row| shape_row(row, &fields, &timezone, true))
        .collect();
    let next_cursor = v2
        .page
        .next_cursor
        .map(|cursor| format!("\"{cursor}\""))
        .unwrap_or_else(|| "null".to_owned());
    let body = format!(
        "{{\"prev_cursor\":\"{}\",\"cursor\":\"{}\",\"next_cursor\":{},\"prev_page_results\":{},\"next_page_results\":{},\"page_count\":{},\"total_results\":{},\"total_pages\":{},\"results\":[{}]}}",
        v2.page.prev_cursor,
        v2.page.cursor,
        next_cursor,
        v2.page.prev_page_results,
        v2.page.next_page_results,
        shaped.len(),
        v2.total_results,
        v2.page.total_pages,
        shaped.join(","),
    );
    Ok(json_response(body))
}

/// `GET .../deleted-issues/`: bare id array of archived-or-deleted issues.
pub async fn deleted_list(
    State(state): State<AppState>,
    Path((slug, project_id)): Path<(String, String)>,
    Query(query): Query<QueryMap>,
    extension: Option<axum::Extension<crate::middleware::SessionHandle>>,
) -> HandlerResult {
    // Lenient params: deleted-issues never reads `per_page` in Python.
    let context = list_context(
        state,
        slug,
        project_id,
        &query,
        extension,
        ListMode::Lenient,
    )
    .await?;
    // `all_objects`: no soft-delete scope, no manager exclusions, and —
    // note — no guest `created_by` scoping either (the view never applies
    // it). The allow gate already ran; deleted-issues has no rich/legacy
    // filters, only `updated_at__gt`. `Issue.Meta.ordering =
    // ("-created_at",)`: newest first, byte for byte.
    let stmt = list_engine::deleted_ids(
        &context.gate,
        &context.slug,
        list_engine::updated_at_gt(&query)?,
    );
    let ids = list_engine::fetch_ids(&context.pool, &stmt).await?;
    Ok(json_response(deleted_ids_body(&ids)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tower::ServiceExt;

    fn app() -> Router {
        // Unreachable upstream: proxied siblings fail closed with 502.
        crate::routes::with_routes(
            AppState::with_edge(
                "0.1.0",
                crate::edge::EdgeHandle::for_tests("http://127.0.0.1:1"),
            ),
            routes(),
        )
    }

    async fn status(app: Router, path: &str) -> StatusCode {
        app.oneshot(
            axum::http::Request::get(path)
                .body(axum::body::Body::empty())
                .expect("request"),
        )
        .await
        .expect("serve")
        .status()
    }

    async fn method_status(app: Router, method: &str, path: &str) -> StatusCode {
        app.oneshot(
            axum::http::Request::builder()
                .method(method)
                .uri(path)
                .body(axum::body::Body::empty())
                .expect("request"),
        )
        .await
        .expect("serve")
        .status()
    }

    /// Non-GET methods on owned paths proxy (502 fail-closed with no
    /// upstream) instead of answering 405: DRF authenticates before it
    /// checks the method, so Django owns the verdict. `POST issues/` is
    /// Rust's create now (D-26 handlers A), so it is NOT in this list —
    /// the owned-method pins live in the routed test below.
    #[tokio::test]
    async fn non_get_methods_proxy_instead_of_405() {
        for (method, path) in [
            (
                "PUT",
                "/api/workspaces/w/projects/00000000-0000-0000-0000-000000000000/issues/",
            ),
            (
                "POST",
                "/api/workspaces/w/projects/00000000-0000-0000-0000-000000000000/issues/list/",
            ),
            (
                "DELETE",
                "/api/workspaces/w/projects/00000000-0000-0000-0000-000000000000/issues-detail/",
            ),
            (
                "POST",
                "/api/workspaces/w/projects/00000000-0000-0000-0000-000000000000/issues/00000000-0000-0000-0000-000000000001/",
            ),
        ] {
            let response = app()
                .oneshot(
                    axum::http::Request::builder()
                        .method(method)
                        .uri(path)
                        .body(axum::body::Body::empty())
                        .expect("request"),
                )
                .await
                .expect("serve");
            assert_eq!(
                response.status(),
                StatusCode::BAD_GATEWAY,
                "{method} {path}"
            );
        }
    }

    /// The five list paths plus the D-26 core set (detail GET, create,
    /// bulk delete) are Rust-owned (they reach the handlers: 500 here only
    /// because the test state carries no pools), while still-unowned
    /// methods keep proxying (502 fail-closed with no upstream).
    #[tokio::test]
    async fn list_and_core_paths_are_routed_and_bulk_get_proxies() {
        for path in [
            "/api/workspaces/w/projects/00000000-0000-0000-0000-000000000000/issues/",
            "/api/workspaces/w/projects/00000000-0000-0000-0000-000000000000/issues/list/?issues=1",
            "/api/workspaces/w/projects/00000000-0000-0000-0000-000000000000/issues-detail/",
            "/api/workspaces/w/projects/00000000-0000-0000-0000-000000000000/v2/issues/",
            "/api/workspaces/w/projects/00000000-0000-0000-0000-000000000000/deleted-issues/",
            "/api/workspaces/w/projects/00000000-0000-0000-0000-000000000000/issues/00000000-0000-0000-0000-000000000001/",
        ] {
            assert_eq!(
                status(app(), path).await,
                StatusCode::INTERNAL_SERVER_ERROR,
                "{path}"
            );
        }
        for (method, path) in [
            (
                "POST",
                "/api/workspaces/w/projects/00000000-0000-0000-0000-000000000000/issues/",
            ),
            (
                "DELETE",
                "/api/workspaces/w/projects/00000000-0000-0000-0000-000000000000/bulk-delete-issues/",
            ),
            (
                "POST",
                "/api/workspaces/w/projects/00000000-0000-0000-0000-000000000000/bulk-operation-issues/",
            ),
            (
                "POST",
                "/api/workspaces/w/projects/00000000-0000-0000-0000-000000000000/bulk-subscribe-issues/",
            ),
        ] {
            assert_eq!(
                method_status(app(), method, path).await,
                StatusCode::INTERNAL_SERVER_ERROR,
                "{method} {path}"
            );
        }
        assert_eq!(
            status(
                app(),
                "/api/workspaces/w/projects/00000000-0000-0000-0000-000000000000/bulk-delete-issues/"
            )
            .await,
            StatusCode::BAD_GATEWAY
        );
    }

    #[test]
    fn grouped_rows_render_like_ungrouped() {
        // PIDASHCONV-1510: Django serves grouped rows through the same
        // `issue_on_results` `.values()` dicts as the flat list, so
        // `sort_order` is a JSON number and datetimes carry `Z` — not the
        // `row_to_json` string/`+00:00` spellings.
        let mut row = Map::new();
        row.insert(
            "sort_order".to_owned(),
            Value::Number(serde_json::Number::from(10000)),
        );
        row.insert(
            "created_at".to_owned(),
            Value::String("2026-10-26T06:51:00.235877+00:00".to_owned()),
        );
        row.insert(
            "updated_at".to_owned(),
            Value::String("2026-10-26T06:51:00.235877+00:00".to_owned()),
        );
        let fields = vec![
            "sort_order".to_owned(),
            "created_at".to_owned(),
            "updated_at".to_owned(),
        ];
        let shaped = shape_map(&row, &fields, &chrono_tz::UTC, false);
        assert_eq!(
            serde_json::to_string(&shaped["sort_order"]).unwrap(),
            "10000.0"
        );
        assert_eq!(
            shaped["created_at"],
            Value::String("2026-10-26T06:51:00.235877Z".to_owned())
        );
        assert_eq!(
            shaped["updated_at"],
            Value::String("2026-10-26T06:51:00.235877Z".to_owned())
        );
    }

    #[test]
    fn distinct_group_values_keep_django_extra_select() {
        // `values_list(field, flat=True).distinct()` with the default
        // `-created_at` ordering: Django selects the ordering column too
        // (`get_extra_select`), orders by it, and keeps NULLs.
        let sql = distinct_group_values_sql("issue.target_date::text", "FROM issues issue");
        assert!(sql.contains("SELECT DISTINCT issue.target_date::text AS bucket"));
        assert!(sql.contains("issue.created_at AS ordering_created_at"));
        assert!(sql.contains("ORDER BY issue.created_at DESC"));
        assert!(!sql.contains("IS NOT NULL"));
    }

    #[test]
    fn order_key_resolves_fk_and_state_names() {
        let key = order_key("estimate_point", "estimate_point", None, false).expect("key");
        assert_eq!(key.expr, "issue.estimate_point_id");
        assert!(!key.descending);
        assert!(key.joins.is_empty());
        let key = order_key("-project", "-project", None, false).expect("key");
        assert_eq!(key.expr, "issue.project_id");
        let key = order_key("parent", "parent", None, false).expect("key");
        assert_eq!(key.expr, "issue.parent_id");
        let key = order_key("-deleted_at", "-deleted_at", None, false).expect("key");
        assert_eq!(key.expr, "issue.\"deleted_at\"");
        let key = order_key("state__name", "state__name", None, false).expect("key");
        assert_eq!(key.expr, "state.name");
    }

    #[test]
    fn denial_bodies_are_byte_exact() {
        assert_eq!(
            Denial::Unauthorized.status_and_body().1,
            r#"{"detail":"Authentication credentials were not provided."}"#
        );
        assert_eq!(
            Denial::Forbidden.status_and_body().1,
            r#"{"error":"You don't have the required permissions."}"#
        );
        assert_eq!(
            Denial::NotFound.status_and_body().1,
            r#"{"error":"The required object does not exist."}"#
        );
        assert_eq!(
            Denial::ProjectNotFound.status_and_body().1,
            r#"{"detail":"Project not found"}"#
        );
    }

    #[test]
    fn binder_splices_with_shifted_placeholders() {
        let mut binder = Binder::new();
        let first = binder.bind_string("a".to_owned());
        assert_eq!(first, "$1");
        let merged = binder.splice(
            "x = $1 AND y = $2",
            vec![sea_query::Value::Bool(Some(true))],
        );
        assert_eq!(merged, "x = $2 AND y = $3");
    }

    #[test]
    fn legacy_isnull_and_in_predicates() {
        let mut binder = Binder::new();
        let sql = legacy_sql(
            &mut binder,
            "labels__isnull",
            &FilterValue::Flag(true),
            &chrono_tz::UTC,
        )
        .expect("sql");
        assert_eq!(sql, "label_issue.label_id IS NULL");
        let id = uuid::Uuid::nil();
        let sql = legacy_sql(
            &mut binder,
            "state__in",
            &FilterValue::Uuids(vec![id]),
            &chrono_tz::UTC,
        )
        .expect("sql");
        assert!(sql.starts_with("issue.state_id IN ($"));
    }

    #[test]
    fn legacy_updated_at_predicates_hit_the_updated_column() {
        let mut binder = Binder::new();
        let day = chrono::NaiveDate::from_ymd_opt(2026, 1, 12).expect("day");
        let sql = legacy_sql(
            &mut binder,
            "updated_at__date__gte",
            &FilterValue::Day(day),
            &chrono_tz::UTC,
        )
        .expect("sql");
        assert!(sql.starts_with("(issue.updated_at AT TIME ZONE $"), "{sql}");
        assert!(sql.contains(")::date >= "), "{sql}");
        let text = FilterValue::Text("2026-01-12".to_owned());
        let sql =
            legacy_sql(&mut binder, "updated_at__date__lte", &text, &chrono_tz::UTC).expect("sql");
        assert!(sql.contains("issue.updated_at"), "{sql}");
        assert!(!sql.contains("created_at"), "{sql}");
    }

    #[test]
    fn logged_by_is_a_server_error_like_djangos_field_error() {
        let mut binder = Binder::new();
        let denial = legacy_sql(
            &mut binder,
            "logged_by__in",
            &FilterValue::Uuids(vec![uuid::Uuid::nil()]),
            &chrono_tz::UTC,
        )
        .unwrap_err();
        assert!(matches!(denial, Denial::ServerError));
    }

    #[test]
    fn legacy_date_terms_truncate_in_the_actor_zone() {
        // Django's `__date` lookup is `TruncDate` in the activated actor
        // zone; the zone rides as a bound parameter, never interpolated.
        let mut binder = Binder::new();
        let tokyo: Tz = "Asia/Tokyo".parse().expect("tz");
        let sql = legacy_sql(
            &mut binder,
            "created_at__date__gte",
            &FilterValue::Text("2026-01-02".to_owned()),
            &tokyo,
        )
        .expect("sql");
        assert_eq!(sql, "(issue.created_at AT TIME ZONE $1)::date >= $2::date");
        assert_eq!(binder.values().len(), 2);
        // Plain date columns truncate nothing and bind no zone.
        let mut binder = Binder::new();
        let sql = legacy_sql(
            &mut binder,
            "start_date__lte",
            &FilterValue::Text("2026-01-02".to_owned()),
            &tokyo,
        )
        .expect("sql");
        assert_eq!(sql, "issue.start_date <= $1::date");
        // The single-value `__contains` form LIKEs the zoned date text.
        let mut binder = Binder::new();
        let sql = legacy_sql(
            &mut binder,
            "created_at__date__contains",
            &FilterValue::Text("2026-01-02".to_owned()),
            &tokyo,
        )
        .expect("sql");
        assert_eq!(
            sql,
            "(issue.created_at AT TIME ZONE $1)::date::text LIKE $2"
        );
    }

    #[test]
    fn legacy_contains_bare_token_is_text_like_not_validated() {
        // NEWPIDASH-196: bare tokens (no `;`) are `<term>__contains` and
        // Django renders them as text LIKE (200), even for garbage or
        // partial dates. Only explicit bounds validate.
        for token in ["2026-11", "garbage", "2026", ""] {
            let mut binder = Binder::new();
            let sql = legacy_sql(
                &mut binder,
                "target_date__contains",
                &FilterValue::Text(token.to_owned()),
                &chrono_tz::UTC,
            )
            .expect("contains must not validate");
            assert!(sql.contains("::text LIKE"), "contains should LIKE: {sql}");
        }
        // Explicit bounds still validate.
        let mut binder = Binder::new();
        let denial = legacy_sql(
            &mut binder,
            "target_date__gte",
            &FilterValue::Text("garbage".to_owned()),
            &chrono_tz::UTC,
        )
        .unwrap_err();
        assert!(matches!(denial, Denial::BadError(_)));
        let mut binder = Binder::new();
        let denial = legacy_sql(
            &mut binder,
            "target_date__gte",
            &FilterValue::Text("".to_owned()),
            &chrono_tz::UTC,
        )
        .unwrap_err();
        assert!(matches!(denial, Denial::BadError(_)));
    }

    #[test]
    fn order_key_resolves_rewritten_params() {
        let key = order_key("-created_at", "-created_at", None, false).expect("key");
        assert_eq!(key.expr, "issue.\"created_at\"");
        assert!(key.descending);
        assert!(key.joins.is_empty());
        let key = order_key("priority_order", "-priority", None, false).expect("key");
        assert!(key.expr.contains("CASE"));
        assert!(!key.descending);
        assert!(order_key("nope", "nope", None, false).is_err());
    }

    #[test]
    fn order_key_resolves_spreadsheet_sort_keys() {
        // Plain `Func(Count)` form: bare `COUNT(*)`, `0` on empty.
        let key = order_key("link_count", "link_count", None, false).expect("key");
        assert!(key.expr.contains("COUNT(*) FROM issue_links"));
        assert!(!key.expr.contains("NULLIF"));
        assert!(!key.descending);
        assert!(key.joins.is_empty());
        let key = order_key("-attachment_count", "-attachment_count", None, false).expect("key");
        assert!(key.expr.contains("COUNT(*) FROM file_assets"));
        assert!(key.expr.contains("entity_type = 'ISSUE_ATTACHMENT'"));
        assert!(key.descending);
        // The `IssueManager` scope: triage excluded, `NULL` states kept.
        let key = order_key("sub_issues_count", "sub_issues_count", None, false).expect("key");
        assert!(key.expr.contains("COUNT(*) FROM issues c"));
        assert!(key.expr.contains("NOT (cs.\"group\" = 'triage'"));
        // Project-list form: grouped `Subquery`, `NULL` on empty.
        let key = order_key("-link_count", "-link_count", None, true).expect("key");
        assert!(key.expr.contains("NULLIF(COUNT(*), 0) FROM issue_links"));
        assert!(key.descending);
        // The estimate traversal is a forward-FK scalar, `NULL` when unset.
        let key =
            order_key("estimate_point__key", "estimate_point__key", None, false).expect("key");
        assert_eq!(
            key.expr,
            "(SELECT ep.key FROM estimate_points ep WHERE ep.id = issue.estimate_point_id)"
        );
        assert!(!key.descending);
        assert!(key.joins.is_empty());
    }

    #[test]
    fn order_key_cycle_name_joins_plain_and_scoped() {
        // The default traversal joins the bridge and the cycle with no
        // guards, so soft-deleted rows sort and multi-linked issues fan out.
        let key = order_key(
            "-issue_cycle__cycle__name",
            "-issue_cycle__cycle__name",
            None,
            false,
        )
        .expect("key");
        assert_eq!(key.expr, "__order_c.name");
        assert!(key.descending);
        assert!(key
            .joins
            .contains("LEFT JOIN cycle_issues AS __order_ci ON __order_ci.issue_id = issue.id"));
        assert!(key
            .joins
            .contains("LEFT JOIN cycles AS __order_c ON __order_c.id = __order_ci.cycle_id"));
        assert!(!key.joins.contains("deleted_at"));
        // The cycle-issue list reuses its filtered bridge alias instead.
        let key = order_key(
            "issue_cycle__cycle__name",
            "issue_cycle__cycle__name",
            Some("bridge"),
            false,
        )
        .expect("key");
        assert_eq!(key.expr, "__order_c.name");
        assert!(!key.joins.contains("__order_ci"));
        assert!(key
            .joins
            .contains("LEFT JOIN cycles AS __order_c ON __order_c.id = bridge.cycle_id"));
    }

    #[test]
    fn has_issue_cycle_join_matches_join_clause_only() {
        assert!(has_issue_cycle_join(
            "FROM issues AS issue LEFT JOIN cycle_issues AS issue_cycle ON issue_cycle.issue_id = issue.id WHERE x = $1"
        ));
        assert!(has_issue_cycle_join(
            "FROM issues AS issue INNER JOIN cycle_issues AS issue_cycle ON issue_cycle.issue_id = issue.id WHERE x = $1"
        ));
        // A filter marker quoting the alias is not a join clause.
        assert!(!has_issue_cycle_join(
            "FROM issues AS issue WHERE \"issue_cycle\".cycle_id = $1"
        ));
        assert!(!has_issue_cycle_join("FROM issues AS issue WHERE x = $1"));
    }

    #[test]
    fn with_order_joins_splices_ahead_of_where() {
        let base = "FROM issues AS issue WHERE issue.id = $1";
        assert_eq!(with_order_joins(base, ""), base);
        assert_eq!(
            with_order_joins(base, "LEFT JOIN t AS x ON x.id = issue.id"),
            "FROM issues AS issue LEFT JOIN t AS x ON x.id = issue.id WHERE issue.id = $1"
        );
    }

    #[test]
    fn filter_error_maps_to_python_bodies() {
        use pidash_db::filter::FilterError as E;
        let denial = filter_denial(E::InvalidField("zzz".to_owned()));
        match denial {
            Denial::BadFilter(message, code) => {
                assert_eq!(message, "Filtering on field 'zzz' is not allowed");
                assert_eq!(code, "invalid_filter_field");
            }
            _ => panic!("wrong denial"),
        }
        assert!(matches!(
            filter_denial(E::EmptyRangeBounds("x".to_owned())),
            Denial::ServerError
        ));
    }

    #[test]
    fn page_not_found_pins_the_resolver_404_bytes() {
        // `custom_404_view` (`app/views/error_404.py`) returns
        // `JsonResponse({"error": "Page not found."})`: `json.dumps`
        // defaults, i.e. the space after the colon (PIDASHCONV-1713).
        let (status, body) = Denial::PageNotFound.status_and_body();
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(body, r#"{"error": "Page not found."}"#);
        assert_eq!(PAGE_NOT_FOUND_BODY, r#"{"error": "Page not found."}"#);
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

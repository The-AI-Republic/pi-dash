#![forbid(unsafe_code)]

//! Module-issue handlers (D-28, stage 5, PIDASHCONV-397).
//!
//! Ports `ModuleIssueViewSet` from
//! `apps/api/pi_dash/app/views/module/issue.py:46-353`:
//!
//! - `list` (`:95-223`): the issue-list pipeline scoped to one module —
//!   legacy `issue_filters(params, 'GET')` (`:98`),
//!   `ComplexFilterBackend` + `IssueFilterSet` (`:51-52, :102`), the
//!   `apply_annotations` columns (`:54-83`), `order_issue_queryset`
//!   (`:113-118`), the grouped / sub-grouped / plain paginators
//!   (`:142-223`) with `issue_on_results` shaping.
//! - `create_module_issues` (`:225-262`): `issues` required (`:228-230`),
//!   `bulk_create(ignore_conflicts)` (`:232-246`, batches of 10),
//!   one `issue_activity` publish per input issue (`:248-261`),
//!   201 `{"message": "success"}` (`:262`).
//! - `create_issue_modules` (`:264-331`): `modules` adds (`:271-301`) +
//!   `removed_modules` removals with per-removal `activity.deleted`
//!   publish then delete (`:303-329`), 201 `{"message": "success"}`
//!   (`:331`).
//! - `destroy` (`:333-353`): the `activity.deleted` publish fires before
//!   the delete and unconditionally (`:341-351`); the bridge
//!   `filter().delete()` is a soft delete (`:352`); 204 (`:353`).
//!
//! Fixture ids: FX-MOD-06
//! (`rust-api/fixtures/app_modules/handlers/module_issues_links.golden.json`);
//! FX-MOD-05 enqueues (`tasks/enqueue_payloads.golden.json`) via
//! `super::handlers_modules::enqueue_task`; gates via `super::gates`
//! (FX-MOD-04, PIDASHCONV-379).
//!
//! Layering: the list pipeline composes the shared kernels —
//! `pidash_db::{filter, filterset, issue_filters}`, the D-26
//! `crate::app_issues` list helpers, `pidash_services::app_issues`
//! ordering/params/shape, and `crate::paginator` — exactly like the
//! cycle-issue port (`app_cycles::handlers_cycle_issues`, PIDASHCONV-323),
//! whose `apply_annotations` is line-identical to this view's (`:54-83`)
//! once the `SoftDeletionManager` (`db/mixins.py:56-58`, automatic
//! `deleted_at IS NULL` on the `IssueLink` / `FileAsset` `.objects`
//! managers) is accounted for. Module-specific SQL (bridge scope, the
//! create/remove/destroy writes) lives here; the D-26 helpers are
//! referenced, never re-ported.
//!
//! # Ported bugs (translate, don't redesign — also listed in the PR)
//!
//! * `retrieve` / `update` / `partial_update` on the detail route fall
//!   through to the undecorated `ModelViewSet` defaults, which die with a
//!   500 for every caller (the route names its kwargs
//!   `module_id`/`issue_id` but the defaults look for `pk`; contract
//!   `test_detail_get_put_patch_are_server_errors`). Those methods proxy
//!   to Django, which reproduces the 500 itself (cycle-issue precedent).
//! * `destroy` of a missing bridge answers 500: `None.module`
//!   (`AttributeError`) at `:347` (no `None` guard there — unlike the
//!   removal path at `:320`, which falls back to a null module name and
//!   answers 201).
//! * Detaching from a soft-deleted module still publishes its name: the
//!   forward-FK fetch sees soft-deleted rows (verified live).
//! * UUID prep per item (`UUIDField.to_python` + the FK save-prep
//!   `""→None` rule): `create_module_issues` `str()`-coerces items, so a
//!   non-UUID spelling is `ValidationError` → 400 detail and `""` inserts
//!   `NULL` → 400 payload (unlike the cycle create, whose `__in` filter
//!   renders 400 detail for every bad spelling). `create_issue_modules`
//!   passes items raw: `null`/ints/`""` die at the `NOT NULL` column or
//!   the FK → 400 payload, while bad strings/floats/containers/out-of-range
//!   ints are `ValidationError` → 400 detail; on the removal (lookup) path
//!   there is no `""→None` rule, so `null`/in-range ints simply match no
//!   bridge → 201 with a null name.
//! * `create_issue_modules` serializes the *raw* `modules` item into
//!   `requested_data` (`json.dumps({"module_id": module})` at `:291` —
//!   non-string items render unstringified), while the removal payload
//!   uses `str(module_id)` (`:312`) and the destroy payload `str()` of the
//!   URL kwarg (canonical).
//! * Non-UUID path segments: Django's `<uuid:>` converter rejects them at
//!   URL resolve (HTML 404, unreachable through the JSON edge); here they
//!   answer the `ValidationError` 400, the same body the kernels render
//!   for badly-formed UUIDs inside filters (cycle-issue precedent).
//!
//! Ported from `01a93e17216faea7bfc156b0f864cbbe420d1c52`.

use std::collections::HashMap;

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::Response;
use axum::Router;
use serde_json::{Map, Value};
use sqlx::{Postgres, Row};

use pidash_services::app_modules::tasks;
use pidash_services::operations::actor::{Actor as OpActor, Credential, Surface};
use pidash_services::operations::authz::ProjectRef;
use pidash_services::operations::module::remove_issue as module_remove_issue;

use super::gates;
use crate::app_issues::{
    complex_filter, fetch_count, fetch_json_rows, filters_timezone, group_values, legacy_sql,
    multi_map, order_key, page_denial, query_last, render_condition, rich_inner_aliases, shape_row,
    Binder, Denial, FilteredSet, QueryMap,
};
use pidash_db::entity::{module_issues, modules, project_members, projects, workspaces};
use sea_orm::sea_query::{Expr, Query as SeaQuery};
use sea_orm::{
    ColumnTrait, EntityTrait, FromQueryResult, JoinType, QueryFilter, QuerySelect, RelationTrait,
};

use super::handlers_modules::{is_noncanonical_uuid, proxy_segment};
pub(crate) use crate::paginator::unquote_sort_order;
use crate::state::AppState;
use pidash_auth::permissions::allow::AllowFacts;
pub(crate) use pidash_compat::response::{empty_response, json_response};

/// `GET` + `POST` on the module-issues collection path, `POST` on the
/// issue-modules path, `DELETE` on the detail path. Every other method
/// falls through to Django: the detail retrieve/update/partial_update are
/// undecorated `ModelViewSet` defaults (500 upstream), which the proxy
/// reproduces byte-identically.
pub fn routes() -> Router<AppState> {
    Router::new()
        .route(
            "/api/workspaces/{slug}/projects/{project_id}/modules/{module_id}/issues/",
            axum::routing::get(module_issue_list)
                .post(create_module_issues)
                .put(crate::edge::proxy)
                .patch(crate::edge::proxy)
                .delete(crate::edge::proxy)
                .head(crate::edge::proxy)
                .options(crate::edge::proxy),
        )
        .route(
            "/api/workspaces/{slug}/projects/{project_id}/issues/{issue_id}/modules/",
            axum::routing::post(create_issue_modules)
                .get(crate::edge::proxy)
                .put(crate::edge::proxy)
                .patch(crate::edge::proxy)
                .delete(crate::edge::proxy)
                .options(crate::edge::proxy),
        )
        .route(
            "/api/workspaces/{slug}/projects/{project_id}/modules/{module_id}/issues/{issue_id}/",
            axum::routing::delete(module_issue_destroy)
                .get(crate::edge::proxy)
                .put(crate::edge::proxy)
                .patch(crate::edge::proxy)
                .post(crate::edge::proxy)
                .options(crate::edge::proxy),
        )
}

/// Collection path in `app/urls/module.py:41-45` form.
pub const MODULE_ISSUES_PATH: &str =
    "/api/workspaces/{slug}/projects/{project_id}/modules/{module_id}/issues/";
/// Reverse path in `app/urls/module.py:36-40` form.
pub const ISSUE_MODULES_PATH: &str =
    "/api/workspaces/{slug}/projects/{project_id}/issues/{issue_id}/modules/";
/// Detail path in `app/urls/module.py:46-57` form.
pub const MODULE_ISSUE_PATH: &str =
    "/api/workspaces/{slug}/projects/{project_id}/modules/{module_id}/issues/{issue_id}/";

/// 400 `{"error": "Issues are required"}` (`issue.py:229-230`).
pub const ISSUES_REQUIRED_BODY: &str = r#"{"error":"Issues are required"}"#;
/// 201 success envelope (`issue.py:262,331`).
pub const MODULE_ISSUE_CREATE_BODY: &str = r#"{"message":"success"}"#;
/// Group-clash message (`issue.py:145-149`).
pub const GROUP_CLASH_MESSAGE: &str = "Group by and sub group by cannot have same parameters";

// ---------------------------------------------------------------------------
// Shared request plumbing (cycle-issue / handlers_modules precedent)
// ---------------------------------------------------------------------------

pub(crate) type HandlerResult = Result<Response, Denial>;

#[cfg(test)]
fn json_string(value: &str) -> String {
    serde_json::to_string(value).expect("json string")
}

/// `request.user` from the Django session (`app_issues` actor rule):
/// missing session, missing key, or a non-UUID id is anonymous → 401.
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

/// Python `str.strip()` membership (`db/models/project.py:210`): Rust
/// `White_Space` plus U+001C-U+001F (verified by exhaustively diffing
/// `str.strip` against `char::is_whitespace` over all code points —
/// those four are the only differences).
/// Delegated resolve lives in `handlers_modules`; kept here with the
/// exhaustive property test below (same-batch duplicate).
#[allow(dead_code)]
fn is_py_strip_ws(ch: char) -> bool {
    ch.is_whitespace() || matches!(ch, '\u{1c}'..='\u{1f}')
}

/// Normalize a non-UUID identifier for the equality lookup
/// (`db/models/project.py:210`): `str(value).strip().upper()`.
/// Delegated resolve lives in `handlers_modules`; kept for the unit test.
#[allow(dead_code)]
fn normalize_resolve_identifier(raw: &str) -> String {
    raw.trim_matches(is_py_strip_ws).to_uppercase()
}

/// `_rewrite_project_kwarg` (`app/views/base.py:49-80`): authenticated
/// callers only (anonymous already 401'd); UUIDs pass through unchecked;
/// other identifiers resolve `UPPER(identifier)` in the workspace, else
/// `Http404` (detail 404). Delegates to the SeaORM implementation in
/// `handlers_modules` (same batch, identical predicates).
pub(crate) async fn resolve_project_id(
    pool: &sqlx::PgPool,
    slug: &str,
    raw: &str,
) -> Result<uuid::Uuid, Denial> {
    super::handlers_modules::resolve_project_id(pool, slug, raw).await
}

/// Badly-formed UUIDs in paths render the `ValidationError` branch
/// (`app/views/base.py:126-130`): 400 `{"error": "Please provide valid
/// detail"}`.
pub(crate) const INVALID_DETAIL_MSG: &str = "Please provide valid detail";

pub(crate) fn parse_uuid_or_invalid(raw: &str) -> Result<uuid::Uuid, Denial> {
    raw.parse::<uuid::Uuid>()
        .map_err(|_| Denial::BadError(INVALID_DETAIL_MSG.to_owned()))
}

/// Membership facts for one `(user, slug, project)` over the same rows the
/// decorator reads (`app/permissions/base.py:19-86`): active project and
/// workspace memberships scoped by slug/project, soft-deleted rows excluded,
/// with the allowed-role flags computed against the calling gate's roles.
/// Delegates to the SeaORM implementation in `handlers_modules` (same batch).
pub(crate) async fn fetch_allow_facts(
    pool: &sqlx::PgPool,
    slug: &str,
    project_id: &uuid::Uuid,
    user_id: &uuid::Uuid,
    allowed: &[i32],
) -> Result<AllowFacts, Denial> {
    super::handlers_modules::fetch_allow_facts(pool, slug, project_id, user_id, allowed).await
}

/// Run one `super::gates` row: anonymous already 401'd; `Allow` runs the
/// body, `Deny` answers the decorator 403.
pub(crate) fn check_gate(gate: &gates::Gate, slug: &str, facts: &AllowFacts) -> Result<(), Denial> {
    match gates::decide_gate(gate, &gates::tenant_context(slug), facts) {
        gates::GateOutcome::Allow => Ok(()),
        gates::GateOutcome::Deny => Err(Denial::Forbidden),
        gates::GateOutcome::Unauthenticated => Err(Denial::Unauthorized),
    }
}

pub(crate) fn pool_of(state: &AppState) -> Result<sqlx::PgPool, Denial> {
    state
        .pools()
        .map(|pools| pools.primary().clone())
        .ok_or(Denial::ServerError)
}

/// `base_host(request, is_app=True)` (`utils/host.py:17-66`):
/// `APP_BASE_URL` wins when set, else `WEB_URL`; unset is
/// `ImproperlyConfigured` → 500. Empty strings fall through like
/// Python's `or` (PIDASHCONV-1597).
/// (`handlers_modules::request_origin`, same settings seam).
fn request_origin(state: &AppState) -> Result<String, Denial> {
    let urls = &state.settings().urls;
    urls.app_base_url
        .clone()
        .filter(|s| !s.is_empty())
        .or_else(|| urls.web_url.clone().filter(|s| !s.is_empty()))
        .ok_or(Denial::ServerError)
}

/// Common preamble for the module-issue actions: session auth, project
/// rewrite, the route's role gate. Returns `(pool, user_id,
/// project_id)`.
async fn module_issue_context(
    state: &AppState,
    slug: &str,
    project_raw: &str,
    gate: &gates::Gate,
    extension: Option<axum::Extension<crate::middleware::SessionHandle>>,
) -> Result<(sqlx::PgPool, uuid::Uuid, uuid::Uuid), Denial> {
    let pool = pool_of(state)?;
    let user_id = actor_user_id(extension)?;
    let project_id = resolve_project_id(&pool, slug, project_raw).await?;
    let facts = fetch_allow_facts(
        &pool,
        slug,
        &project_id,
        &user_id,
        super::handlers_modules::gate_roles(gate),
    )
    .await?;
    check_gate(gate, slug, &facts)?;
    Ok((pool, user_id, project_id))
}

/// The guest half of `ModuleIssueViewSet.list` (`issue.py:127-141`,
/// NEWFRONT-334): an active GUEST project membership on a project
/// without `guest_view_all_features` sees only the work items it
/// created — the same issue-list rule the cycle-issue list ports
/// (`app_cycles::handlers_cycle_issues::guest_creator_scope`). Returns
/// the creator to scope to.
/// The fused single-statement form of the guest scope (one round trip):
/// `EXISTS` active guest membership `AND NOT EXISTS` the view-all flag,
/// decoded by name (`list_engine::query_built` precedent).
#[derive(Debug, FromQueryResult)]
struct GuestScopeRow {
    scoped: bool,
}

/// The guest-scope predicate as one statement: an active role-5
/// membership without the project `guest_view_all_features` flag.
fn guest_scope_statement(
    slug: &str,
    project_id: &uuid::Uuid,
    user_id: &uuid::Uuid,
) -> sea_orm::sea_query::SelectStatement {
    let guest_membership = SeaQuery::select()
        .from(project_members::Entity)
        .columns([project_members::Column::Id])
        .and_where(project_members::Column::MemberId.eq(*user_id))
        .and_where(project_members::Column::ProjectId.eq(*project_id))
        .and_where(project_members::Column::Role.eq(5))
        .and_where(project_members::Column::IsActive.eq(true))
        .and_where(project_members::Column::DeletedAt.is_null())
        .and_where(
            Expr::col((
                project_members::Entity,
                project_members::Column::WorkspaceId,
            ))
            .in_subquery(
                SeaQuery::select()
                    .from(workspaces::Entity)
                    .columns([workspaces::Column::Id])
                    .and_where(workspaces::Column::Slug.eq(slug))
                    .to_owned(),
            ),
        )
        .to_owned();
    let view_all_flag = SeaQuery::select()
        .from(projects::Entity)
        .columns([projects::Column::Id])
        .and_where(projects::Column::Id.eq(*project_id))
        .and_where(projects::Column::GuestViewAllFeatures.eq(true))
        .and_where(projects::Column::DeletedAt.is_null())
        .and_where(
            Expr::col((projects::Entity, projects::Column::WorkspaceId)).in_subquery(
                SeaQuery::select()
                    .from(workspaces::Entity)
                    .columns([workspaces::Column::Id])
                    .and_where(workspaces::Column::Slug.eq(slug))
                    .to_owned(),
            ),
        )
        .to_owned();
    let mut stmt = SeaQuery::select();
    stmt.expr_as(
        Expr::exists(guest_membership).and(Expr::exists(view_all_flag).not()),
        "scoped",
    );
    stmt
}

/// SeaORM twin of the bridge writes' 23503-only mapping: a dangling
/// issue/module id violates the FK → 400; anything else 500s (the
/// `ON CONFLICT DO NOTHING` insert cannot reach its own 23505).
fn orm_fk_denial(error: sea_orm::DbErr) -> Denial {
    match error {
        sea_orm::DbErr::Exec(sea_orm::RuntimeErr::SqlxError(sqlx::Error::Database(db_error)))
        | sea_orm::DbErr::Query(sea_orm::RuntimeErr::SqlxError(sqlx::Error::Database(db_error)))
            if db_error.code().as_deref() == Some("23503") =>
        {
            Denial::BadError("The payload is not valid".to_owned())
        }
        _ => Denial::ServerError,
    }
}

/// One multi-row `INSERT ... ON CONFLICT DO NOTHING` over a values list
/// (the old `gen_random_uuid()` + `unnest($N::uuid[])` twin, still one
/// statement; `replace_members` precedent).
///
/// `exec_without_returning` is required: `exec()` maps the Postgres
/// 0-row statement (every row conflicted on the partial unique)
/// to `DbErr::RecordNotInserted`, which `orm_fk_denial` would turn
/// into 500. Django's `bulk_create(ignore_conflicts=True)` at
/// `issue.py:232-246 / 272-286` instead returns 201 and keeps
/// enqueueing activity per input id. Only `ON CONFLICT DO NOTHING`'s
/// 0-row case is a no-op here; 23503 FK failures still map to 400.
async fn insert_bridge_rows(
    pool: &sqlx::PgPool,
    project_id: &uuid::Uuid,
    workspace_id: &uuid::Uuid,
    user_id: &uuid::Uuid,
    module_ids: &[uuid::Uuid],
    issue_ids: &[uuid::Uuid],
    now: chrono::DateTime<chrono::Utc>,
) -> Result<(), Denial> {
    let models: Vec<module_issues::ActiveModel> = issue_ids
        .iter()
        .zip(module_ids.iter())
        .map(|(issue_id, module_id)| module_issues::ActiveModel {
            id: sea_orm::Set(uuid::Uuid::new_v4()),
            project_id: sea_orm::Set(*project_id),
            workspace_id: sea_orm::Set(*workspace_id),
            created_by_id: sea_orm::Set(Some(*user_id)),
            updated_by_id: sea_orm::Set(Some(*user_id)),
            module_id: sea_orm::Set(*module_id),
            issue_id: sea_orm::Set(*issue_id),
            created_at: sea_orm::Set(now.fixed_offset()),
            updated_at: sea_orm::Set(now.fixed_offset()),
            deleted_at: sea_orm::Set(None),
        })
        .collect();
    module_issues::Entity::insert_many(models)
        .on_conflict(
            sea_orm::sea_query::OnConflict::new()
                .do_nothing()
                .to_owned(),
        )
        .exec_without_returning(&pidash_db::pool::sea_orm_connection(pool))
        .await
        .map_err(orm_fk_denial)?;
    Ok(())
}

async fn guest_creator_scope(
    pool: &sqlx::PgPool,
    slug: &str,
    project_id: &uuid::Uuid,
    user_id: &uuid::Uuid,
) -> Result<Option<uuid::Uuid>, Denial> {
    let db = pidash_db::pool::sea_orm_connection(pool);
    let rows = crate::app_issues::list_engine::query_built::<GuestScopeRow>(
        &db,
        &guest_scope_statement(slug, project_id, user_id),
    )
    .await?;
    let scoped = rows.into_iter().next().is_some_and(|row| row.scoped);
    Ok(scoped.then_some(*user_id))
}

fn gate_for_list() -> &'static gates::Gate {
    &gates::gate_for(
        "GET",
        "workspaces/<slug>/projects/<project_id>/modules/<module_id>/issues/",
    )
    .expect("module-issues list gate")
    .gate
}

fn gate_for_create_module_issues() -> &'static gates::Gate {
    &gates::gate_for(
        "POST",
        "workspaces/<slug>/projects/<project_id>/modules/<module_id>/issues/",
    )
    .expect("module-issues create gate")
    .gate
}

fn gate_for_create_issue_modules() -> &'static gates::Gate {
    &gates::gate_for(
        "POST",
        "workspaces/<slug>/projects/<project_id>/issues/<issue_id>/modules/",
    )
    .expect("issue-modules create gate")
    .gate
}

// ---------------------------------------------------------------------------
// List
// ---------------------------------------------------------------------------

/// The m2m group field to its array annotation.
const M2M_ARRAYS: &[(&str, &str)] = &[
    ("labels__id", "label_ids"),
    ("assignees__id", "assignee_ids"),
    ("issue_module__module_id", "module_ids"),
];

/// The array annotation an m2m group field swaps out, if any.
fn skip_array_for(group_by: &str) -> Option<&'static str> {
    M2M_ARRAYS
        .iter()
        .find(|(key, _)| *key == group_by)
        .map(|(_, array)| *array)
}

/// Row key order on the wire, pinned live across flat/grouped/sub-grouped
/// responses: the 18 concrete columns in `required_fields` order, then
/// `state__group`, then the m2m group/sub keys (group first), then the
/// four scalar annotations in annotation order, then the surviving arrays
/// in grouper order with the swapped ones re-appended by the grouping
/// kernels (group first, then sub — the kernels `insert` them, which lands
/// at the end of the insertion-ordered map, exactly like Django's
/// processors assigning new dict keys).
///
/// So this vec carries the swapped arrays REMOVED on grouped paths (the
/// kernels re-add them); the flat path keeps all three.
fn wire_row_fields(group_by: Option<&str>, sub_group_by: Option<&str>) -> Vec<String> {
    let mut fields = vec![
        "id",
        "name",
        "state_id",
        "sort_order",
        "completed_at",
        "estimate_point",
        "priority",
        "start_date",
        "target_date",
        "sequence_id",
        "project_id",
        "parent_id",
        "created_at",
        "updated_at",
        "created_by",
        "updated_by",
        "is_draft",
        "archived_at",
        "state__group",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect::<Vec<_>>();
    for group in [group_by, sub_group_by].into_iter().flatten() {
        if M2M_ARRAYS.iter().any(|(key, _)| *key == group) {
            fields.push(group.to_owned());
        }
    }
    fields.extend(
        [
            "cycle_id",
            "link_count",
            "attachment_count",
            "sub_issues_count",
        ]
        .into_iter()
        .map(str::to_owned),
    );
    let swapped: Vec<&str> = [group_by, sub_group_by]
        .into_iter()
        .flatten()
        .filter_map(skip_array_for)
        .collect();
    for array in ["assignee_ids", "label_ids", "module_ids"] {
        if !swapped.contains(&array) {
            fields.push(array.to_owned());
        }
    }
    fields
}

/// Scalar selects for the list rows: `apply_annotations` (`issue.py:54-83`)
/// as re-annotated by `issue_queryset_grouper` (`utils/grouper.py:30-92`,
/// which runs after and owns the three array columns).
///
/// - The count subqueries are bare `COUNT`s with no grouping: they always
///   return one row, so an empty set renders `0`, never `null` (no
///   `NULLIF`). The `IssueLink` / `FileAsset` `.objects` managers are
///   `SoftDeletionManager`s (`db/mixins.py:56-58`), so their implicit
///   `deleted_at IS NULL` is spelled out here.
/// - The array columns are the grouper's `Coalesce(ArrayAgg…)` subqueries:
///   assignees/labels guarded by bridge `deleted_at IS NULL` only;
///   modules guarded by bridge `deleted_at IS NULL` plus
///   `module__archived_at IS NULL` — with NO module `deleted_at` guard, so
///   soft-deleted (but unarchived) modules still list (pinned live).
///
/// `skip_arrays` drops the swapped arrays for the m2m group/sub paths
/// (the grouper skips both; the grouping kernels re-add them at the end).
fn module_row_selects(skip_arrays: &[&str]) -> String {
    let mut selects = String::from(
        r#"issue.id, issue.name, issue.state_id, issue.sort_order, issue.completed_at,
        issue.estimate_point_id AS estimate_point, issue.priority, issue.start_date,
        issue.target_date, issue.sequence_id, issue.project_id, issue.parent_id,
        (SELECT ci.cycle_id FROM cycle_issues ci
          WHERE ci.issue_id = issue.id AND ci.deleted_at IS NULL LIMIT 1) AS cycle_id,
        (SELECT COUNT(*) FROM issue_links il
          WHERE il.issue_id = issue.id AND il.deleted_at IS NULL) AS link_count,
        (SELECT COUNT(*) FROM file_assets fa
          WHERE fa.issue_id = issue.id AND fa.entity_type = 'ISSUE_ATTACHMENT'
            AND fa.deleted_at IS NULL) AS attachment_count,
        (SELECT COUNT(*) FROM issues c
           LEFT JOIN states cs ON cs.id = c.state_id AND cs.deleted_at IS NULL
           JOIN projects cp ON cp.id = c.project_id
          WHERE c.parent_id = issue.id AND c.deleted_at IS NULL
            AND (cs."group" IS NULL OR NOT (cs."group" = 'triage'))
            AND c.archived_at IS NULL AND cp.archived_at IS NULL AND c.is_draft = FALSE
        ) AS sub_issues_count,
        issue.created_at, issue.updated_at, issue.created_by_id AS created_by,
        issue.updated_by_id AS updated_by, issue.is_draft, issue.archived_at,
        state."group" AS "state__group""#,
    );
    if !skip_arrays.contains(&"label_ids") {
        selects.push_str(
            r#",
        (SELECT COALESCE(ARRAY_AGG(DISTINCT il.label_id), '{}'::uuid[])
           FROM issue_labels il
          WHERE il.issue_id = issue.id AND il.deleted_at IS NULL) AS label_ids"#,
        );
    }
    if !skip_arrays.contains(&"assignee_ids") {
        selects.push_str(
            r#",
        (SELECT COALESCE(ARRAY_AGG(DISTINCT ia.assignee_id), '{}'::uuid[])
           FROM issue_assignees ia
          WHERE ia.issue_id = issue.id AND ia.deleted_at IS NULL) AS assignee_ids"#,
        );
    }
    if !skip_arrays.contains(&"module_ids") {
        selects.push_str(
            r#",
        (SELECT COALESCE(ARRAY_AGG(DISTINCT mi.module_id), '{}'::uuid[])
           FROM module_issues mi JOIN modules m ON m.id = mi.module_id
          WHERE mi.issue_id = issue.id AND mi.deleted_at IS NULL
            AND m.archived_at IS NULL) AS module_ids"#,
        );
    }
    selects
}

/// Relation joins the module list can use: same alias contract as the D-26
/// list (`issue_assignee`, `issue_cycle`, `issue_module`, `issue_mention`,
/// `label_issue`, `issue_subscribers`, `issue_intake`).
const RELATION_JOINS: &[(&str, &str)] = &[
    ("issue_assignees", "issue_assignee"),
    ("cycle_issues", "issue_cycle"),
    ("module_issues", "issue_module"),
    ("issue_mentions", "issue_mention"),
    ("issue_labels", "label_issue"),
    ("issue_subscribers", "issue_subscribers"),
];

/// True when the filter SQL references the relation `alias`, quoted
/// (`"alias".`, complex filters and the group guards below) or unquoted
/// (`alias.`, legacy predicates, which never quote the alias).
/// Ported from `app_cycles::handlers_cycle_issues` (PIDASHCONV-1504,
/// NEWPIDASH-284): the legacy surface must join the link table or
/// Postgres rejects the query with "missing FROM-clause entry".
fn alias_mentioned(where_sql: &str, alias: &str) -> bool {
    if where_sql.contains(&format!("\"{alias}\".")) {
        return true;
    }
    alias_unquoted_offsets(where_sql, alias).next().is_some()
}

/// Byte offsets of unquoted `alias.` references. The alias must start on
/// an identifier boundary so a longer name never matches.
fn alias_unquoted_offsets<'a>(where_sql: &'a str, alias: &str) -> impl Iterator<Item = usize> + 'a {
    let needle = format!("{alias}.");
    let mut offsets = Vec::new();
    let mut base = 0;
    while let Some(at) = where_sql[base..].find(&needle) {
        let absolute = base + at;
        let boundary = absolute == 0 || {
            let prev = where_sql.as_bytes()[absolute - 1];
            !prev.is_ascii_alphanumeric() && prev != b'_'
        };
        if boundary {
            offsets.push(absolute);
        }
        base = absolute + 1;
    }
    offsets.into_iter()
}

/// True when the identifier after an alias reference is followed by an
/// `IS NULL` / `IS NOT NULL` test.
fn is_null_test(after: &str) -> bool {
    let ident_len = after
        .chars()
        .take_while(|char| char.is_alphanumeric() || *char == '_' || *char == '"')
        .map(|char| char.len_utf8())
        .sum::<usize>();
    let tail = after[ident_len..].trim_start();
    tail.starts_with("IS NULL") || tail.starts_with("IS NOT NULL")
}

/// True when every reference to `alias` in the filter SQL — quoted or
/// unquoted — is an `IS NULL` / `IS NOT NULL` test (the `__isnull`
/// predicates take the LEFT join).
fn alias_nullable_only(where_sql: &str, alias: &str) -> bool {
    let marker = format!("\"{alias}\".");
    let mut rest = where_sql;
    while let Some(start) = rest.find(&marker) {
        if !is_null_test(&rest[start + marker.len()..]) {
            return false;
        }
        rest = &rest[start + marker.len()..];
    }
    for absolute in alias_unquoted_offsets(where_sql, alias) {
        if !is_null_test(&where_sql[absolute + alias.len() + 1..]) {
            return false;
        }
    }
    true
}

/// Rewrite every `alias.` reference in the filter SQL (both spellings,
/// see [`alias_mentioned`]) to `replacement.`. Used to give the legacy
/// stack its own copy of a relation join (NEWPIDASH-195).
fn rename_alias_refs(sql: &str, alias: &str, replacement: &str) -> String {
    let mut starts: Vec<usize> = Vec::new();
    let quoted = format!("\"{alias}\".");
    let mut base = 0;
    while let Some(at) = sql[base..].find(&quoted) {
        starts.push(base + at);
        base += at + 1;
    }
    starts.extend(alias_unquoted_offsets(sql, alias));
    if starts.is_empty() {
        return sql.to_owned();
    }
    starts.sort_unstable();
    let mut out = String::with_capacity(sql.len() + starts.len() * replacement.len());
    let mut cursor = 0;
    for start in starts {
        if start < cursor {
            continue;
        }
        let quoted_ref = sql[start..].starts_with('"');
        let marker_len = if quoted_ref {
            alias.len() + 3
        } else {
            alias.len() + 1
        };
        out.push_str(&sql[cursor..start]);
        if quoted_ref {
            out.push('"');
        }
        out.push_str(replacement);
        if quoted_ref {
            out.push('"');
        }
        out.push('.');
        cursor = start + marker_len;
    }
    out.push_str(&sql[cursor..]);
    out
}

/// M2M group keys LEFT-join their bridge with an
/// `alias."deleted_at" IS NULL` guard (`GROUP_FILTER_MAPPER` in
/// `utils/grouper.py:41-49` is Django's LEFT OUTER JOIN + `isnull`
/// filter, so linkless rows keep the NULL group key that feeds the
/// "None" bucket — NEWPIDASH-151).
fn group_join_alias(group_by: Option<&str>, sub_group_by: Option<&str>, alias: &str) -> bool {
    let raw = match alias {
        "issue_assignee" => "assignees__id",
        "label_issue" => "labels__id",
        "issue_module" => "issue_module__module_id",
        _ => return false,
    };
    group_by == Some(raw) || sub_group_by == Some(raw)
}

/// The SQL expression a group field partitions by (D-26 `group_expression`
/// over the shared `issue` / `state` aliases).
fn group_expression(field: &str) -> Result<String, Denial> {
    Ok(match field {
        "labels__id" => "label_issue.label_id".to_owned(),
        "assignees__id" => "issue_assignee.assignee_id".to_owned(),
        "issue_module__module_id" => "issue_module.module_id".to_owned(),
        "state_id" => "issue.state_id".to_owned(),
        "priority" => "issue.priority".to_owned(),
        "cycle_id" => "(SELECT ci.cycle_id FROM cycle_issues ci WHERE ci.issue_id = issue.id AND ci.deleted_at IS NULL LIMIT 1)".to_owned(),
        "project_id" => "issue.project_id".to_owned(),
        "state__group" => "state.\"group\"".to_owned(),
        "target_date" => "issue.target_date".to_owned(),
        "start_date" => "issue.start_date".to_owned(),
        "created_by" => "issue.created_by_id".to_owned(),
        _ => return Err(Denial::ServerError),
    })
}

/// Extra selects carrying the raw m2m group/sub keys per joined row (the
/// window partitions by them, and the rows must carry both).
fn group_member_selects(group_by: Option<&str>, sub_group_by: Option<&str>) -> String {
    let mut out = String::new();
    for group in [group_by, sub_group_by].into_iter().flatten() {
        out.push_str(match group {
            "labels__id" => ", label_issue.label_id AS \"labels__id\"",
            "assignees__id" => ", issue_assignee.assignee_id AS \"assignees__id\"",
            "issue_module__module_id" => ", issue_module.module_id AS \"issue_module__module_id\"",
            _ => "",
        });
    }
    out
}

/// Bind a `sea_query::Value` vec to raw SQL, over this endpoint's
/// placeholders. The mapping is the canonical `pidash_compat::db`
/// binder (OVL-04); this wrapper only maps its error to the local 500.
fn bind_values<'a>(
    sql: &'a str,
    values: Vec<sea_query::Value>,
) -> Result<sqlx::query::Query<'a, Postgres, sqlx::postgres::PgArguments>, Denial> {
    pidash_compat::db::bind_all(sql, values).map_err(|_| Denial::ServerError)
}

/// Filtered `FROM … WHERE` for the module-issue list (`issue.py:98-108`):
/// the `Issue.issue_objects` manager (`deleted_at`, triage-state,
/// archived, project-archived, draft exclusions) + the module bridge scope
/// (`issue_module__module_id`, bridge live, `get_queryset` `:85-93`) +
/// tenant (workspace slug, project, active membership) + the
/// `ComplexFilterBackend` tree + the legacy `issue_filters(params, 'GET')`
/// predicates + the guest `created_by` scoping (`:139-140`) when
/// `creator_scope` is `Some`.
#[allow(clippy::too_many_arguments)]
fn module_filtered_set(
    slug: &str,
    project_id: &uuid::Uuid,
    user_id: &uuid::Uuid,
    module_id: &uuid::Uuid,
    query: &QueryMap,
    group_by: Option<&str>,
    sub_group_by: Option<&str>,
    tz: &chrono_tz::Tz,
    creator_scope: Option<uuid::Uuid>,
) -> Result<FilteredSet, Denial> {
    let mut binder = Binder::new();
    let slug_holder = binder.bind_string(slug.to_owned());
    let project_holder = binder.bind_uuid(*project_id);
    let user_holder = binder.bind_uuid(*user_id);
    let module_holder = binder.bind_uuid(*module_id);
    let mut fragments = vec![format!(
        r#"workspaces.slug = {slug_holder} AND issue.project_id = {project_holder}
        AND issue.deleted_at IS NULL
        AND (state."group" IS NULL OR NOT (state."group" = 'triage'))
        AND issue.archived_at IS NULL AND project.archived_at IS NULL
        AND issue.is_draft = FALSE
        AND bridge.module_id = {module_holder} AND bridge.deleted_at IS NULL
        AND EXISTS (SELECT 1 FROM project_members pm
                     WHERE pm.member_id = {user_holder} AND pm.project_id = {project_holder}
                       AND pm.is_active AND pm.deleted_at IS NULL)"#
    )];
    let mut complex_sql_text = String::new();
    if let Some(cond) = complex_filter(query, tz)? {
        let (fragment, values) = render_condition(&cond);
        complex_sql_text = binder.splice(&fragment, values);
        // NEWPIDASH-280: the rendered tree can hold a top-level `OR`
        // (`A OR B`). Spliced raw, the WHERE reads `scope AND A OR B` =
        // `(scope AND A) OR B` and rows matching B in any workspace leak
        // in. Django applies the tree via `.filter(Q)`, which
        // parenthesises it — do the same so the scope always applies.
        complex_sql_text = format!("({complex_sql_text})");
        fragments.push(complex_sql_text.clone());
    }
    let flat: HashMap<String, String> = query
        .keys()
        .filter_map(|key| query_last(query, key).map(|last| (key.clone(), last)))
        .collect();
    let today = chrono::Utc::now().date_naive();
    let legacy = pidash_db::issue_filters::issue_filters_get(&flat, "", today)
        .map_err(|_| Denial::ServerError)?;
    let mut legacy_sql_text = String::new();
    for (name, value) in legacy.predicates() {
        // UTC keeps this slice's current truncation; its own actor-zone
        // fix follows the app_issues pattern separately.
        let fragment = legacy_sql(&mut binder, name, value, &chrono_tz::UTC)?;
        if legacy_sql_text.is_empty() {
            legacy_sql_text = fragment;
        } else {
            legacy_sql_text = format!("{legacy_sql_text} AND {fragment}");
        }
    }
    // NEWPIDASH-195: Django applies the rich `filters` tree and the
    // legacy predicates as two separate `.filter()` calls, so a
    // relation filtered by BOTH stacks joins the link table twice
    // and an issue linked to both rows matches. Give the legacy
    // stack's copy of each shared relation its own alias
    // (`<alias>_legacy`) — otherwise one link row must satisfy both
    // predicates and the result is empty whenever the two sides
    // name different rows. Ported from
    // `app_cycles::handlers_cycle_issues` (NEWPIDASH-284).
    let mut legacy_joins: Vec<(&str, String, bool)> = Vec::new();
    if !complex_sql_text.is_empty() && !legacy_sql_text.is_empty() {
        let mut renamed = legacy_sql_text.clone();
        for (table, alias) in RELATION_JOINS {
            if alias_mentioned(&complex_sql_text, alias) && alias_mentioned(&renamed, alias) {
                let nullable_only = alias_nullable_only(&renamed, alias);
                let legacy_alias = format!("{alias}_legacy");
                renamed = rename_alias_refs(&renamed, alias, &legacy_alias);
                legacy_joins.push((*table, legacy_alias, nullable_only));
            }
        }
        legacy_sql_text = renamed;
    }
    if !legacy_sql_text.is_empty() {
        fragments.push(legacy_sql_text.clone());
    }
    // Guest creator scoping (`issue.py:139-140`): one `WHERE` fragment
    // covers the rows and every total (flat and grouped), like Django's
    // `.filter(created_by=…)` on both the issue and total querysets.
    if let Some(creator) = creator_scope {
        let holder = binder.bind_uuid(creator);
        fragments.push(format!("issue.created_by_id = {holder}"));
    }
    // `GROUP_FILTER_MAPPER` (`utils/grouper.py:41-49`): a canonical m2m
    // group key — group or sub — filters its join's `deleted_at`. The
    // predicate sits in WHERE over the LEFT join, so issues whose links
    // are all soft-deleted drop out while linkless issues stay NULL (the
    // short aliases carry no guard). Quoted so the nullable scan below
    // sees the `IS NULL` test (cycle-handler precedent).
    for group in [group_by, sub_group_by].into_iter().flatten() {
        let alias = match group {
            "assignees__id" => "issue_assignee",
            "labels__id" => "label_issue",
            "issue_module__module_id" => "issue_module",
            _ => continue,
        };
        fragments.push(format!("\"{alias}\".\"deleted_at\" IS NULL"));
    }
    let where_sql = fragments.join(" AND ");
    // The scope bridge always joins (one live row per issue in scope: the
    // partial unique on `(issue_id, module_id)` where `deleted_at IS NULL`).
    // Every other relation joins ONLY when referenced — by a filter or by a
    // group key — exactly like Django's `filter()`/window partition, which
    // never join unreferenced relations. An unreferenced `LEFT JOIN` would
    // fan out (one row per bridge) and defeat the grouped `DISTINCT` (the
    // window `__rn` differs per fanned row), inflating the window.
    let mut joins = String::from(" JOIN module_issues AS bridge ON bridge.issue_id = issue.id");
    let mut referenced = vec!["bridge"];
    // INNER only on a plain positive reference (rich positive occurrence
    // or positive legacy predicate); a rich `or`-only alias joins LEFT
    // (Django LEFT-OUTERs disjuncts) and a `not`'d alias stays in
    // `NOT EXISTS` with no join.
    let rich_inner = rich_inner_aliases(query, tz);
    for (table, alias) in RELATION_JOINS {
        // `legacy_sql` spells relation aliases unquoted (`label_issue.`)
        // while complex filters and the group guards quote them
        // (`"label_issue".`) — `alias_mentioned` sees both (NEWPIDASH-284).
        let mentioned = alias_mentioned(&where_sql, alias);
        let legacy_positive = alias_mentioned(&legacy_sql_text, alias)
            && !alias_nullable_only(&legacy_sql_text, alias);
        let used = mentioned || group_join_alias(group_by, sub_group_by, alias);
        if !used {
            continue;
        }
        referenced.push(*alias);
        let inner = rich_inner.contains(alias) || legacy_positive;
        let kind = if inner { "INNER JOIN" } else { "LEFT JOIN" };
        joins.push_str(&format!(
            " {kind} {table} AS {alias} ON {alias}.issue_id = issue.id"
        ));
    }
    // The legacy stacks' own copy of each shared relation join
    // (NEWPIDASH-195); the probe above only sees the primary
    // aliases because the renamed fragment spells these
    // `<alias>_legacy`.
    for (table, legacy_alias, nullable_only) in &legacy_joins {
        let kind = if *nullable_only {
            "LEFT JOIN"
        } else {
            "INNER JOIN"
        };
        joins.push_str(&format!(
            " {kind} {table} AS {legacy_alias} ON {legacy_alias}.issue_id = issue.id"
        ));
    }
    // `issue_intake` always joins: the grouped totals carry the intake
    // `count_filter` over this same `from_where`, so the alias must resolve
    // there even when no filter names it (Django's totals `filter()` adds
    // the join on demand). Pure `__isnull` predicates take the `LEFT` join,
    // like every other relation. The `deleted_at` guard is the
    // `SoftDeletionManager` on `IntakeIssue.objects`; at most one live row
    // per issue exists in practice, so the join cannot fan out.
    let intake_used = alias_mentioned(&where_sql, "issue_intake");
    let intake_kind = if !intake_used || alias_nullable_only(&where_sql, "issue_intake") {
        "LEFT JOIN"
    } else {
        "INNER JOIN"
    };
    joins.push_str(&format!(
        " {intake_kind} intake_issues AS issue_intake ON issue_intake.issue_id = issue.id AND issue_intake.deleted_at IS NULL"
    ));
    if intake_used {
        referenced.push("issue_intake");
    }
    let from_where = format!(
        r#"FROM issues AS issue
        JOIN projects AS project ON project.id = issue.project_id
        JOIN workspaces ON workspaces.id = issue.workspace_id
        LEFT JOIN states AS state ON state.id = issue.state_id AND state.deleted_at IS NULL
        {joins}
        WHERE {where_sql}"#
    );
    Ok(FilteredSet {
        from_where,
        values: binder.values(),
        referenced,
    })
}

/// `ModuleIssueViewSet.list` (`issue.py:95-223`).
async fn module_issue_list(
    State(state): State<AppState>,
    Path((slug, project_raw, module_raw)): Path<(String, String, String)>,
    Query(query): Query<QueryMap>,
    extension: Option<axum::Extension<crate::middleware::SessionHandle>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> HandlerResult {
    // Routing first (Django's `<uuid:module_id>` 404 precedes auth).
    if is_noncanonical_uuid(&module_raw) {
        return Ok(proxy_segment(state, method, uri, headers).await);
    }
    let (pool, user_id, project_id) =
        module_issue_context(&state, &slug, &project_raw, gate_for_list(), extension).await?;
    let module_id = parse_uuid_or_invalid(&module_raw)?;
    // Group clash is checked in-view before `paginate` parses per_page
    // (`issue.py:142-149`): 400 `{"error": "Group by and sub group by
    // cannot have same parameters"}`.
    if let (Some(group), Some(sub)) = (
        query_last(&query, "group_by"),
        query_last(&query, "sub_group_by"),
    ) {
        if !group.is_empty() && group == sub {
            return Err(Denial::BadError(GROUP_CLASH_MESSAGE.to_owned()));
        }
    }
    let params = pidash_services::app_issues::params::ListParams::parse_with(
        &multi_map(&query),
        pidash_services::app_issues::params::ParseOptions {
            require_issues: false,
            strict_per_page: true,
        },
    )
    .map_err(|error| {
        if error.key == "detail" {
            Denial::BadDetail(error.message)
        } else {
            Denial::BadError(error.message)
        }
    })?;
    if let Some(mismatch) = params.group_mismatch() {
        return Err(Denial::BadError(mismatch.message));
    }
    let group_by = params.group_by.as_deref();
    let sub_group_by = params.sub_group_by.as_deref();
    let timezone = filters_timezone(&pool, &user_id, &query).await?;
    let creator_scope = guest_creator_scope(&pool, &slug, &project_id, &user_id).await?;
    let filtered = module_filtered_set(
        &slug,
        &project_id,
        &user_id,
        &module_id,
        &query,
        group_by,
        sub_group_by,
        &timezone,
        creator_scope,
    )?;
    // `order_issue_queryset` (`:113-118`), default `created_at`
    // (`request.GET.get("order_by", "created_at")` at `:113`): unlike the
    // cycle/project lists, an absent `order_by` sorts oldest-first, so the
    // shared `-created_at` default in `params.rs` must not apply here.
    // The module list annotates the plain `Func(Count)` form (empty counts
    // render `0`), so its count keys order `0`-style. A filter that
    // referenced the cycle bridge lends its join to the cycle-name
    // traversal (Django reuses it, scope included, instead of joining
    // again); otherwise the traversal joins fresh.
    let order_by = query_last(&query, "order_by").unwrap_or_else(|| "created_at".to_owned());
    let order_spec =
        pidash_services::app_issues::ordering::order_sql(&order_by, "state.\"group\"", |name| {
            format!("min_{}", name.replace("__", "_"))
        });
    let cycle_bridge =
        crate::app_issues::has_issue_cycle_join(&filtered.from_where).then_some("issue_cycle");
    let key = order_key(&order_spec.out_param, &order_by, cycle_bridge, false)?;
    let direction = if key.descending { "DESC" } else { "ASC" };
    // Total count over the pre-annotation set (the `deepcopy` at `:108`).
    // The flat branch keeps the distinct-issue count; the grouped branch
    // counts `queryset.count()` over the order-joined rows (pinned live:
    // fan-out links count).
    let total_sql = if group_by.is_some() && !key.joins.is_empty() {
        format!(
            "SELECT COUNT(*) {}",
            crate::app_issues::with_order_joins(&filtered.from_where, &key.joins)
        )
    } else {
        format!("SELECT COUNT(DISTINCT issue.id) {}", filtered.from_where)
    };
    let total_count = fetch_count(&pool, &total_sql, filtered.values.clone()).await?;
    let per_page = params.per_page;
    let cursor = crate::paginator::Cursor::from_string(&params.cursor_raw).map_err(page_denial)?;
    if group_by.is_some() {
        return module_grouped_response(
            &pool,
            &slug,
            &project_id,
            &filtered,
            group_by.unwrap_or_default(),
            sub_group_by.map(str::to_owned),
            &key.expr,
            direction,
            per_page,
            cursor,
            total_count,
            &key.joins,
        )
        .await;
    }
    module_flat_response(
        &pool, &filtered, &key.expr, direction, per_page, cursor, &key.joins,
    )
    .await
}

/// Plain `paginate` branch (`issue.py:215-223`): distinct rows, the
/// rewritten order key `NULLS LAST` plus `-created_at`, offset window.
async fn module_flat_response(
    pool: &sqlx::PgPool,
    filtered: &FilteredSet,
    key_expr: &str,
    direction: &str,
    per_page: i64,
    cursor: crate::paginator::Cursor,
    order_joins: &str,
) -> HandlerResult {
    use crate::paginator::{
        apply_offset_window, max_hits, next_cursor, offset_window, prev_cursor,
    };
    use pidash_services::app_issues::shape::envelope;
    let limit = per_page.min(1000);
    let window = offset_window(limit, cursor.offset, cursor.value, cursor.is_prev, None)
        .map_err(page_denial)?;
    let selects = module_row_selects(&[]);
    // The cycle-name traversal joins ride on the row query only: fan-out
    // rows differ in `__order_key`, so `DISTINCT` keeps one row per link
    // like Django, while the totals below stay distinct-issue counts.
    let row_where = crate::app_issues::with_order_joins(&filtered.from_where, order_joins);
    let inner = format!(
        "SELECT DISTINCT {selects}, ({key_expr}) AS __order_key {row_where} ORDER BY __order_key {direction} NULLS LAST, issue.created_at DESC LIMIT {} OFFSET {}",
        window.stop - window.offset,
        window.offset
    );
    let rows = fetch_json_rows(pool, &inner, filtered.values.clone()).await?;
    let has_more = rows.len() as i64 > limit;
    let page: Vec<Map<String, Value>> = apply_offset_window(&rows, limit)
        .map_err(page_denial)?
        .into_iter()
        .collect();
    let total_count = {
        let sql = format!("SELECT COUNT(DISTINCT issue.id) {}", filtered.from_where);
        fetch_count(pool, &sql, filtered.values.clone()).await?
    };
    let next = next_cursor(limit, window.page, has_more);
    let prev = prev_cursor(limit, window.page);
    let timezone = chrono_tz::UTC;
    let fields = wire_row_fields(None, None);
    let shaped: Vec<String> = page
        .iter()
        .map(|row| shape_row(row, &fields, &timezone, false))
        .collect();
    Ok(json_response(
        StatusCode::OK,
        envelope(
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
        ),
    ))
}

/// `(group, filtered count)` pairs for the totals dict
/// (`GroupedOffsetPaginator.__get_total_queryset`, `paginator.py:299-303`).
async fn module_group_total_pairs(
    pool: &sqlx::PgPool,
    filtered: &FilteredSet,
    group_expr: &str,
    count_filter: &str,
) -> Result<Vec<(String, i64)>, Denial> {
    let sql = format!(
        "SELECT COALESCE(({group_expr})::text, 'None') AS bucket, COUNT(DISTINCT issue.id) FILTER (WHERE {strip_and}) AS n {} GROUP BY 1",
        filtered.from_where,
        strip_and = count_filter.strip_prefix("AND ").unwrap_or(count_filter),
    );
    let rows = bind_values(&sql, filtered.values.clone())?
        .fetch_all(pool)
        .await
        .map_err(|_| Denial::ServerError)?;
    let mut out = Vec::new();
    for row in rows {
        let bucket: String = row.try_get("bucket").map_err(|_| Denial::ServerError)?;
        let count: i64 = row.try_get("n").map_err(|_| Denial::ServerError)?;
        out.push((bucket, count));
    }
    Ok(out)
}

/// `(group, sub, count)` pairs for the nested sub-totals.
async fn module_sub_total_pairs(
    pool: &sqlx::PgPool,
    filtered: &FilteredSet,
    group_expr: &str,
    sub_expr: &str,
    count_filter: &str,
) -> Result<Vec<(String, String, i64)>, Denial> {
    let sql = format!(
        "SELECT COALESCE(({group_expr})::text, 'None') AS bucket, COALESCE(({sub_expr})::text, 'None') AS sub, COUNT(DISTINCT issue.id) FILTER (WHERE {strip_and}) AS n {} GROUP BY 1, 2",
        filtered.from_where,
        strip_and = count_filter.strip_prefix("AND ").unwrap_or(count_filter),
    );
    let rows = bind_values(&sql, filtered.values.clone())?
        .fetch_all(pool)
        .await
        .map_err(|_| Denial::ServerError)?;
    let mut out = Vec::new();
    for row in rows {
        let bucket: String = row.try_get("bucket").map_err(|_| Denial::ServerError)?;
        let sub: String = row.try_get("sub").map_err(|_| Denial::ServerError)?;
        out.push((
            bucket,
            sub,
            row.try_get("n").map_err(|_| Denial::ServerError)?,
        ));
    }
    Ok(out)
}

/// Shape one row into an ordered map for the groupers. `fields` is the
/// exact wire order (`wire_row_fields`): the m2m group/sub keys ride in
/// their pinned positions, and the swapped arrays stay out (the grouping
/// kernels re-append them at the end, like Django's processors assigning
/// new dict keys).
fn module_shape_map(row: &Map<String, Value>, fields: &[String]) -> Map<String, Value> {
    let timezone = chrono_tz::UTC;
    let mut out = Map::new();
    for field in fields {
        let value = row.get(field).unwrap_or(&Value::Null);
        out.insert(
            field.clone(),
            module_shape_json_value(field, value, &timezone),
        );
    }
    out
}

/// DRF UTC (`Z`) rendering for one stored datetime string, passthrough
/// otherwise (null stays null).
fn module_render_datetime(value: &Value) -> Value {
    match value {
        Value::String(text) => match chrono::DateTime::parse_from_rfc3339(text) {
            Ok(aware) => Value::String(crate::serializer::render_datetime(
                &aware.with_timezone(&chrono::Utc),
            )),
            Err(_) => value.clone(),
        },
        _ => value.clone(),
    }
}

fn module_shape_json_value(field: &str, value: &Value, timezone: &chrono_tz::Tz) -> Value {
    let _ = timezone;
    match field {
        // Timestamps render DRF-style on every path. Flat rows go through
        // the shared `shape_row`, which renders created/updated/completed
        // itself (archived_at is always null here — the manager excludes
        // archived rows — so its passthrough matches too).
        "completed_at" | "created_at" | "updated_at" | "archived_at" => {
            module_render_datetime(value)
        }
        "sort_order" => match value {
            Value::Number(number) => {
                let float = number.as_f64().unwrap_or(f64::NAN);
                Value::String(crate::paginator::py_float_str(float))
            }
            _ => value.clone(),
        },
        _ => value.clone(),
    }
}

/// Grouped / sub-grouped branch (`issue.py:142-214`): window-function
/// pagination over the group partition, totals with the intake /
/// archived / draft `count_filter`, buckets from `issue_group_values`.
#[allow(clippy::too_many_arguments)]
async fn module_grouped_response(
    pool: &sqlx::PgPool,
    slug: &str,
    project_id: &uuid::Uuid,
    filtered: &FilteredSet,
    group_by: &str,
    sub_group_by: Option<String>,
    key_expr: &str,
    direction: &str,
    per_page: i64,
    cursor: crate::paginator::Cursor,
    total_count: i64,
    order_joins: &str,
) -> HandlerResult {
    use crate::paginator::{
        grouped_max_hits, grouped_window, next_cursor, prev_cursor, process_grouped_results,
        process_sub_grouped_results, sub_field_dict, sub_total_dicts, total_dict,
    };
    use pidash_services::app_issues::shape::envelope;
    let limit = per_page.min(1000);
    let window = grouped_window(limit, cursor.offset, cursor.value, None).map_err(page_denial)?;
    let group_expr = group_expression(group_by)?;
    // The grouper skips the swapped arrays for the group AND the sub
    // (`utils/grouper.py:86-92`); the grouping kernels re-add them.
    let skip: Vec<&str> = [Some(group_by), sub_group_by.as_deref()]
        .into_iter()
        .flatten()
        .filter_map(skip_array_for)
        .collect();
    let selects = module_row_selects(&skip);
    let member_selects = group_member_selects(Some(group_by), sub_group_by.as_deref());
    let sub_expr = match &sub_group_by {
        Some(sub) => Some(group_expression(sub)?),
        None => None,
    };
    let partition = match &sub_expr {
        Some(sub) => format!("{group_expr}, {sub}"),
        None => group_expr.clone(),
    };
    // The cycle-name traversal joins ride on the row query: the window
    // numbers fan-out rows like Django's, and the final order is global.
    let row_where = crate::app_issues::with_order_joins(&filtered.from_where, order_joins);
    let inner = format!(
        "SELECT * FROM (SELECT DISTINCT {selects}{member_selects}, ({key_expr}) AS __order_key,
         ROW_NUMBER() OVER (PARTITION BY {partition} ORDER BY ({key_expr}) {direction} NULLS LAST, issue.created_at DESC) AS __rn
         {row_where}) __w
         WHERE __w.__rn > {offset} AND __w.__rn <= {stop}
         ORDER BY __w.__order_key {direction} NULLS LAST, __w.created_at DESC",
        offset = window.offset,
        stop = window.stop,
    );
    let rows = fetch_json_rows(pool, &inner, filtered.values.clone()).await?;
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
    let window_empty = page.is_empty();
    // `count_filter` for grouped pagination (`issue.py:177-184`).
    let count_filter =
        "((issue_intake.status = ANY('{1,-1,2}')) OR issue_intake.id IS NULL) AND issue.archived_at IS NULL AND issue.is_draft = FALSE";
    let group_totals = module_group_total_pairs(pool, filtered, &group_expr, count_filter).await?;
    if !window_empty && group_totals.is_empty() {
        // `...order_by("-count")[0]` on an empty group list: IndexError.
        return Err(Denial::ServerError);
    }
    let totals = total_dict(&group_totals);
    let next = next_cursor(limit, window.page, has_more);
    let prev = prev_cursor(limit, window.page);
    let fields = wire_row_fields(Some(group_by), sub_group_by.as_deref());
    let shaped: Vec<Map<String, Value>> = page
        .iter()
        .map(|row| module_shape_map(row, &fields))
        .collect();
    let group_fields = group_values(pool, group_by, slug, project_id, filtered).await?;
    let results_value = match &sub_expr {
        Some(_) => {
            let sub_pairs = module_sub_total_pairs(
                pool,
                filtered,
                &group_expr,
                sub_expr.as_deref().unwrap_or_default(),
                count_filter,
            )
            .await?;
            let (group_totals_map, sub_totals_map) = sub_total_dicts(&group_totals, &sub_pairs);
            let _ = group_totals_map;
            let seeded = sub_field_dict(&group_fields, &totals, &sub_totals_map)
                .map_err(|_| Denial::ServerError)?;
            let Value::Object(cells) = seeded else {
                return Err(Denial::ServerError);
            };
            process_sub_grouped_results(
                &shaped,
                group_by,
                &sub_group_by.clone().unwrap_or_default(),
                cells,
            )
            .map_err(|_| Denial::ServerError)?
        }
        None => process_grouped_results(&shaped, group_by, &group_fields, &totals)
            .map_err(|_| Denial::ServerError)?,
    };
    let results_json = serde_json::to_string(&results_value).map_err(|_| Denial::ServerError)?;
    let results_json = unquote_sort_order(&results_json);
    let top_group = group_totals
        .iter()
        .map(|(_, count)| *count)
        .max()
        .unwrap_or(0);
    // Grouped `count` is the fanout-collapsed window length: one row per
    // distinct issue on this page, however many (issue, member) fanout rows
    // the window holds (pinned live: a 2-label issue answers count 1 on
    // page 0; a 3-issue list with `per_page=1` answers count 1 on page 0
    // and count 1 on page 1). `total_count`/`total_results` stay the full
    // distinct-issue count.
    // The cycle-name traversal is the exception: Django's grouped `count`
    // is the raw window length (`CursorResult.__len__`), fan-out links
    // included (pinned live), so the collapse is skipped while its joins
    // are present.
    let mut seen_issues = std::collections::HashSet::new();
    let page_issue_count = if order_joins.is_empty() {
        page.iter()
            .filter(|row| {
                row.get("id")
                    .map(|id| seen_issues.insert(id.to_string()))
                    .unwrap_or(false)
            })
            .count()
    } else {
        page.len()
    };
    Ok(json_response(
        StatusCode::OK,
        envelope(
            Some(group_by),
            sub_group_by.as_deref(),
            total_count,
            &next.to_string(),
            &prev.to_string(),
            next.has_results_or_false(),
            prev.has_results_or_false(),
            page_issue_count,
            grouped_max_hits(window_empty, top_group, limit).map_err(page_denial)?,
            total_count,
            &results_json,
        ),
    ))
}

// ---------------------------------------------------------------------------
// Creates
// ---------------------------------------------------------------------------

/// Python truthiness over a decoded JSON value for `if not issues:` /
/// `if modules:` (`issue.py:229,271`): `null`, `false`, `0`/`0.0`, `""`,
/// `[]` and `{}` are falsy; every other value — non-empty strings/arrays/
/// objects, non-zero numbers, `true` — is truthy.
fn is_falsy_json(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::Bool(flag) => !flag,
        Value::Number(number) => number.as_f64().map(|n| n == 0.0).unwrap_or(false),
        Value::String(text) => text.is_empty(),
        Value::Array(items) => items.is_empty(),
        Value::Object(fields) => fields.is_empty(),
    }
}

/// `str(item)` over one decoded JSON item (`issue_id=str(issue)` at
/// `issue.py:235`, `str(module_id)` at `:312`): strings pass through,
/// `true`/`false` render `True`/`False`, `null` renders `None`, numbers
/// render in shortest form. The text feeds the UUID prep (`prep_coerced_str`
/// / `prep_raw_item`), which decides 400-payload vs 400-detail vs proceed.
fn py_str_item(item: &Value) -> String {
    match item {
        Value::String(text) => text.clone(),
        Value::Bool(true) => "True".to_owned(),
        Value::Bool(false) => "False".to_owned(),
        Value::Null => "None".to_owned(),
        Value::Number(number) => number.to_string(),
        Value::Array(_) | Value::Object(_) => serde_json::to_string(item).expect("item renders"),
    }
}

/// Classify the decoded `issues` member for `create_module_issues`
/// (`issue.py:227-235`).
///
/// Falsy values answer 400 `{"error": "Issues are required"}`. Of the
/// truthy values, arrays yield their `str()` items and non-empty strings
/// iterate their chars and non-empty objects iterate their keys (each
/// `str()`-coerced downstream) — while truthy numbers/bools are not
/// iterable → `TypeError` → generic 500.
fn extract_create_strings(value: &Value) -> Result<Vec<String>, Denial> {
    if is_falsy_json(value) {
        return Err(Denial::BadError("Issues are required".to_owned()));
    }
    match value {
        Value::Array(items) => Ok(items.iter().map(py_str_item).collect()),
        Value::String(text) => Ok(text.chars().map(|c| c.to_string()).collect()),
        Value::Object(fields) => Ok(fields.keys().cloned().collect()),
        _ => Err(Denial::ServerError),
    }
}

/// `Project.objects.get(pk=project_id)` (`issue.py:231,269`): the workspace
/// id for the new bridge rows. A missing project is `DoesNotExist` → 404.
async fn project_workspace_id(
    pool: &sqlx::PgPool,
    project_id: &uuid::Uuid,
) -> Result<uuid::Uuid, Denial> {
    // By id alone — no slug or soft-delete filter, exactly as the old
    // statement (a miss is the `DoesNotExist` 404).
    let db = pidash_db::pool::sea_orm_connection(pool);
    let row: Option<uuid::Uuid> = projects::Entity::find()
        .select_only()
        .column(projects::Column::WorkspaceId)
        .filter(projects::Column::Id.eq(*project_id))
        .into_tuple()
        .one(&db)
        .await
        .map_err(|_| Denial::ServerError)?;
    row.ok_or(Denial::NotFound)
}

/// One `issue_activity.delay(...)` kwargs map for a module membership
/// change: `type="module.activity.created"` (`issue.py:248-261,288-301`).
/// `requested_data` carries the module side verbatim — `str(module_id)`
/// on the `create_module_issues` path (`:250`), the *raw* item on the
/// `create_issue_modules` path (`json.dumps({"module_id": module})`,
/// `:291`).
fn activity_created_kwargs(
    module_wire: Value,
    actor_id: &uuid::Uuid,
    issue_id: &uuid::Uuid,
    project_id: &uuid::Uuid,
    origin: &str,
) -> Map<String, Value> {
    let mut kwargs = Map::new();
    kwargs.insert(
        "type".to_owned(),
        Value::String("module.activity.created".to_owned()),
    );
    kwargs.insert(
        "requested_data".to_owned(),
        Value::String(serde_json::json!({"module_id": module_wire}).to_string()),
    );
    kwargs.insert("actor_id".to_owned(), Value::String(actor_id.to_string()));
    kwargs.insert("issue_id".to_owned(), Value::String(issue_id.to_string()));
    kwargs.insert(
        "project_id".to_owned(),
        Value::String(project_id.to_string()),
    );
    kwargs.insert("current_instance".to_owned(), Value::Null);
    kwargs.insert(
        "epoch".to_owned(),
        Value::Number(chrono::Utc::now().timestamp().into()),
    );
    kwargs.insert("notification".to_owned(), Value::Bool(true));
    kwargs.insert("origin".to_owned(), Value::String(origin.to_owned()));
    kwargs
}

/// Outcome of coercing one JSON item through the module/issue UUID field
/// prep (`UUIDField.to_python`, `fields/__init__.py:2684-2695`, plus the
/// FK save-prep `""→None` rule, `related.py:1119-1128`).
enum Prep {
    /// A concrete UUID to insert or look up.
    Uuid(uuid::Uuid),
    /// A null lookup (removals only): `filter(module_id=None)` matches no
    /// live bridge, so the removal answers 201 with a null module name.
    Null,
    /// 400 `{"error": "The payload is not valid"}` (`IntegrityError`).
    Payload,
    /// 400 `{"error": "Please provide valid detail"}` (`ValidationError`).
    Detail,
}

/// Coerce one *raw* JSON item through the UUID prep (`create_issue_modules`
/// adds with `save=true`, removals with `save=false`; `issue.py:273-275`
/// vs `:304-312`):
///
/// - `null` → `None`: on the save path the `NOT NULL` column dies with
///   `IntegrityError` (400 payload); on the lookup path it queries
///   `IS NULL` and matches nothing (201 with a null name).
/// - bools/ints → `uuid.UUID(int=v)`: in-range values are always valid
///   UUIDs (the FK decides: dangling → 400 payload); out-of-range values
///   (`< 0`, `>= 2^128`) die with `ValueError` → 400 detail. Note
///   `isinstance(True, int)`: `int(True) == 1`.
/// - `""` → `None` on the save path only (`related.py:1119-1128`; the
///   lookup path has no such rule) → 400 payload vs 400 detail.
/// - other strings → `uuid.UUID(hex=s)`: valid spellings proceed,
///   anything else is `ValueError` → 400 detail.
/// - floats/arrays/objects → `AttributeError` → 400 detail.
/// - JSON integers above `u64::MAX` already lost precision in `serde_json`
///   (no `arbitrary_precision`): they answer 400 detail here while Django
///   (unbounded ints) answers payload for values `< 2^128`. Absurd edge
///   (40-digit ints as module ids); no suite sends them.
fn prep_raw_item(item: &Value, save: bool) -> Prep {
    match item {
        Value::Null => {
            if save {
                Prep::Payload
            } else {
                Prep::Null
            }
        }
        Value::Bool(flag) => Prep::Uuid(uuid::Uuid::from_u128(*flag as u128)),
        Value::Number(number) => {
            if let Some(signed) = number.as_i64() {
                if signed >= 0 {
                    return Prep::Uuid(uuid::Uuid::from_u128(signed as u128));
                }
                return Prep::Detail;
            }
            if let Some(unsigned) = number.as_u64() {
                return Prep::Uuid(uuid::Uuid::from_u128(unsigned as u128));
            }
            Prep::Detail
        }
        Value::String(text) => {
            if text.is_empty() {
                if save {
                    return Prep::Payload;
                }
                return Prep::Detail;
            }
            match text.parse::<uuid::Uuid>() {
                Ok(id) => Prep::Uuid(id),
                Err(_) => Prep::Detail,
            }
        }
        Value::Array(_) | Value::Object(_) => Prep::Detail,
    }
}

/// Coerce one `str()`-coerced item (`create_module_issues`,
/// `issue_id=str(issue)`, `issue.py:235`): `""` inserts `NULL` (400
/// payload); a parseable spelling proceeds; anything else is
/// `ValidationError` (400 detail).
fn prep_coerced_str(raw: &str) -> Prep {
    if raw.is_empty() {
        return Prep::Payload;
    }
    match raw.parse::<uuid::Uuid>() {
        Ok(id) => Prep::Uuid(id),
        Err(_) => Prep::Detail,
    }
}

fn denial_for_prep(prep: Prep) -> Denial {
    match prep {
        Prep::Payload => Denial::BadError("The payload is not valid".to_owned()),
        Prep::Detail => Denial::BadError(INVALID_DETAIL_MSG.to_owned()),
        Prep::Uuid(_) | Prep::Null => Denial::ServerError,
    }
}

/// `ModuleIssueViewSet.create_module_issues` (`issue.py:225-262`).
async fn create_module_issues(
    State(state): State<AppState>,
    Path((slug, project_raw, module_raw)): Path<(String, String, String)>,
    extension: Option<axum::Extension<crate::middleware::SessionHandle>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: axum::Json<Value>,
) -> HandlerResult {
    // Routing first (Django's `<uuid:module_id>` 404 precedes auth).
    if is_noncanonical_uuid(&module_raw) {
        return Ok(proxy_segment(state, method, uri, headers).await);
    }
    let (pool, user_id, project_id) = module_issue_context(
        &state,
        &slug,
        &project_raw,
        gate_for_create_module_issues(),
        extension,
    )
    .await?;
    let module_id = parse_uuid_or_invalid(&module_raw)?;
    // `request.data.get("issues", [])` (`:227`): a non-object body has no
    // `.get` (AttributeError → 500); objects fall through to the
    // truthiness check below.
    let issues_value = match body.0.as_object() {
        Some(_) => body.0.get("issues").cloned().unwrap_or(Value::Null),
        None => return Err(Denial::ServerError),
    };
    let issue_strings = extract_create_strings(&issues_value)?;
    let workspace_id = project_workspace_id(&pool, &project_id).await?;
    // UUID coercion happens at the `UUIDField` prep inside `bulk_create`
    // (`:232-246`): `""` inserts `NULL` → 400 payload, an unparseable
    // spelling dies with `ValidationError` → 400 detail (there is no
    // `__in` filter here, unlike the cycle create).
    let mut issue_ids = Vec::with_capacity(issue_strings.len());
    for raw in &issue_strings {
        match prep_coerced_str(raw) {
            Prep::Uuid(id) => issue_ids.push(id),
            prep => return Err(denial_for_prep(prep)),
        }
    }
    // `bulk_create(..., batch_size=10, ignore_conflicts=True)` (`:232-246`);
    // batching is unobservable, one multi-row `INSERT ... ON CONFLICT DO
    // NOTHING` (the partial unique on `(issue_id, module_id)` where
    // `deleted_at IS NULL`). A dangling issue id violates the FK →
    // `IntegrityError` → 400 `The payload is not valid`.
    if !issue_ids.is_empty() {
        let now = chrono::Utc::now();
        let modules = vec![module_id; issue_ids.len()];
        insert_bridge_rows(
            &pool,
            &project_id,
            &workspace_id,
            &user_id,
            &modules,
            &issue_ids,
            now,
        )
        .await?;
    }
    // Bulk activity: one publish per *input* issue, even for already-linked
    // rows (`:248-261` iterates `issues`, not the created records).
    let origin = request_origin(&state)?;
    for issue_id in &issue_ids {
        super::handlers_modules::enqueue_task(
            &pool,
            tasks::ISSUE_ACTIVITY_TASK,
            activity_created_kwargs(
                Value::String(module_id.to_string()),
                &user_id,
                issue_id,
                &project_id,
                &origin,
            ),
        )
        .await;
    }
    Ok(json_response(
        StatusCode::CREATED,
        MODULE_ISSUE_CREATE_BODY.to_owned(),
    ))
}

/// `ModuleIssueViewSet.create_issue_modules` (`issue.py:264-331`).
async fn create_issue_modules(
    State(state): State<AppState>,
    Path((slug, project_raw, issue_raw)): Path<(String, String, String)>,
    extension: Option<axum::Extension<crate::middleware::SessionHandle>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: axum::Json<Value>,
) -> HandlerResult {
    // Routing first (Django's `<uuid:issue_id>` 404 precedes auth).
    if is_noncanonical_uuid(&issue_raw) {
        return Ok(proxy_segment(state, method, uri, headers).await);
    }
    let (pool, user_id, project_id) = module_issue_context(
        &state,
        &slug,
        &project_raw,
        gate_for_create_issue_modules(),
        extension,
    )
    .await?;
    let issue_id = parse_uuid_or_invalid(&issue_raw)?;
    // `request.data.get(...)` (`:267-268`): a non-object body has no `.get`
    // (AttributeError → 500).
    let body_map = match body.0.as_object() {
        Some(map) => map.clone(),
        None => return Err(Denial::ServerError),
    };
    let workspace_id = project_workspace_id(&pool, &project_id).await?;
    let origin = request_origin(&state)?;
    // Adds (`:271-301`): only when `modules` is truthy — a missing, null,
    // empty or falsy member skips the block with no 400. Each iteration
    // unit carries its `str()` coercion (for the bridge row) alongside its
    // raw wire value (for `requested_data`, `:291`). Truthy non-arrays
    // iterate too: strings yield chars, objects yield keys (`for module
    // in modules`); truthy numbers/bools are not iterable → `TypeError`
    // → 500.
    if let Some(modules_value) = body_map.get("modules") {
        if !is_falsy_json(modules_value) {
            let raws: Vec<Value> = match modules_value {
                Value::Array(items) => items.clone(),
                Value::String(text) => text.chars().map(|c| Value::String(c.to_string())).collect(),
                Value::Object(fields) => fields
                    .keys()
                    .map(|key| Value::String(key.clone()))
                    .collect(),
                _ => return Err(Denial::ServerError),
            };
            // UUID coercion at the `UUIDField` prep inside `bulk_create`
            // (`:272-286`): `null`/`""`/ints die at the `NOT NULL` column
            // or the FK (400 payload); unparseable spellings and
            // floats/containers die with `ValidationError` (400 detail).
            let mut ids = Vec::with_capacity(raws.len());
            for wire in &raws {
                match prep_raw_item(wire, true) {
                    Prep::Uuid(id) => ids.push(id),
                    prep => return Err(denial_for_prep(prep)),
                }
            }
            insert_module_bridges(&pool, &project_id, &workspace_id, &user_id, &issue_id, &ids)
                .await?;
            for wire in &raws {
                super::handlers_modules::enqueue_task(
                    &pool,
                    tasks::ISSUE_ACTIVITY_TASK,
                    activity_created_kwargs(
                        wire.clone(),
                        &user_id,
                        &issue_id,
                        &project_id,
                        &origin,
                    ),
                )
                .await;
            }
        }
    }
    finish_issue_modules(
        &pool,
        &slug,
        &project_id,
        &user_id,
        &issue_id,
        &body_map,
        &origin,
    )
    .await
}

/// Shared tail of `create_issue_modules`: removals (`:303-329`) + 201.
async fn finish_issue_modules(
    pool: &sqlx::PgPool,
    slug: &str,
    project_id: &uuid::Uuid,
    user_id: &uuid::Uuid,
    issue_id: &uuid::Uuid,
    body_map: &Map<String, Value>,
    origin: &str,
) -> HandlerResult {
    // `removed_modules` defaults to `[]` when absent (`:268`); an explicit
    // non-list iterates too (strings yield chars, objects yield keys;
    // truthy numbers/bools/`null` are not iterable → `TypeError` → 500 —
    // note an explicit `null` member *inside* the list is fine, it just
    // matches no bridge).
    let removed_value = body_map
        .get("removed_modules")
        .cloned()
        .unwrap_or(Value::Array(vec![]));
    let removed_items: Vec<Value> = match &removed_value {
        Value::Array(items) => items.clone(),
        Value::String(text) => text.chars().map(|c| Value::String(c.to_string())).collect(),
        Value::Object(fields) => fields
            .keys()
            .map(|key| Value::String(key.clone()))
            .collect(),
        _ => return Err(Denial::ServerError),
    };
    for item in &removed_items {
        // `ModuleIssue.objects.filter(...)` (`:304-309`): the UUID lookup
        // prep renders `ValidationError` → 400 for unparseable spellings
        // (`""`, bad strings, floats, containers, out-of-range ints);
        // `null`/in-range ints coerce and match nothing (201 with a null
        // name). `requested_data` carries `str()` of the *raw* item
        // (`:312`), not the normalized UUID.
        let wire = py_str_item(item);
        match prep_raw_item(item, false) {
            Prep::Uuid(module_id) => {
                detach_module_bridge(
                    pool,
                    slug,
                    project_id,
                    user_id,
                    issue_id,
                    &wire,
                    Some(module_id),
                    origin,
                )
                .await?;
            }
            Prep::Null => {
                detach_module_bridge(
                    pool, slug, project_id, user_id, issue_id, &wire, None, origin,
                )
                .await?;
            }
            prep => return Err(denial_for_prep(prep)),
        }
    }
    Ok(json_response(
        StatusCode::CREATED,
        MODULE_ISSUE_CREATE_BODY.to_owned(),
    ))
}

/// One `bulk_create(ignore_conflicts)` for the adds path.
async fn insert_module_bridges(
    pool: &sqlx::PgPool,
    project_id: &uuid::Uuid,
    workspace_id: &uuid::Uuid,
    user_id: &uuid::Uuid,
    issue_id: &uuid::Uuid,
    module_ids: &[uuid::Uuid],
) -> Result<(), Denial> {
    if module_ids.is_empty() {
        return Ok(());
    }
    let now = chrono::Utc::now();
    let issues = vec![*issue_id; module_ids.len()];
    insert_bridge_rows(
        pool,
        project_id,
        workspace_id,
        user_id,
        module_ids,
        &issues,
        now,
    )
    .await?;
    Ok(())
}

/// The live bridge's module name for a detachment, if the bridge exists.
/// `module_issue.first().module.name` (`:318-323, :347`): the forward-FK
/// fetch sees soft-deleted modules too (verified live: detaching from a
/// soft-deleted module still publishes its name with 204/201). A missing
/// module row is unreachable (the FK), surfaced as 404.
async fn bridge_module_name(
    pool: &sqlx::PgPool,
    slug: &str,
    project_id: &uuid::Uuid,
    module_id: &uuid::Uuid,
    issue_id: &uuid::Uuid,
) -> Result<Option<Value>, Denial> {
    let db = pidash_db::pool::sea_orm_connection(pool);
    let bridge: Option<uuid::Uuid> = module_issues::Entity::find()
        .select_only()
        .column(module_issues::Column::Id)
        .join(
            JoinType::InnerJoin,
            module_issues::Relation::Workspaces.def(),
        )
        .filter(workspaces::Column::Slug.eq(slug))
        .filter(module_issues::Column::ProjectId.eq(*project_id))
        .filter(module_issues::Column::ModuleId.eq(*module_id))
        .filter(module_issues::Column::IssueId.eq(*issue_id))
        .filter(module_issues::Column::DeletedAt.is_null())
        .into_tuple()
        .one(&db)
        .await
        .map_err(|_| Denial::ServerError)?;
    if bridge.is_none() {
        return Ok(None);
    }
    // No soft-delete filter: the forward-FK fetch sees soft-deleted
    // modules (documented above).
    let module_row: Option<Option<String>> = modules::Entity::find()
        .select_only()
        .column(modules::Column::Name)
        .filter(modules::Column::Id.eq(*module_id))
        .into_tuple()
        .one(&db)
        .await
        .map_err(|_| Denial::ServerError)?;
    match module_row {
        Some(name) => Ok(Some(name.map(Value::String).unwrap_or(Value::Null))),
        None => Err(Denial::NotFound),
    }
}

/// Publish the `module.activity.deleted` task for one bridge removal.
#[allow(clippy::too_many_arguments)]
async fn publish_module_deleted_activity(
    pool: &sqlx::PgPool,
    project_id: &uuid::Uuid,
    user_id: &uuid::Uuid,
    issue_id: &uuid::Uuid,
    module_wire: &str,
    module_name: Value,
    origin: &str,
) {
    let mut kwargs = Map::new();
    kwargs.insert(
        "type".to_owned(),
        Value::String("module.activity.deleted".to_owned()),
    );
    kwargs.insert(
        "requested_data".to_owned(),
        Value::String(serde_json::json!({"module_id": module_wire}).to_string()),
    );
    kwargs.insert("actor_id".to_owned(), Value::String(user_id.to_string()));
    kwargs.insert("issue_id".to_owned(), Value::String(issue_id.to_string()));
    kwargs.insert(
        "project_id".to_owned(),
        Value::String(project_id.to_string()),
    );
    kwargs.insert(
        "current_instance".to_owned(),
        Value::String(serde_json::json!({"module_name": module_name}).to_string()),
    );
    kwargs.insert(
        "epoch".to_owned(),
        Value::Number(chrono::Utc::now().timestamp().into()),
    );
    kwargs.insert("notification".to_owned(), Value::Bool(true));
    kwargs.insert("origin".to_owned(), Value::String(origin.to_owned()));
    super::handlers_modules::enqueue_task(pool, tasks::ISSUE_ACTIVITY_TASK, kwargs).await;
}

/// One detachment: the `activity.deleted` publish fires before the bridge
/// soft delete (`issue.py:303-329` removals, `:341-352` destroy).
/// `module_wire` is `str()` of the raw item (`:312`); `module_id=None`
/// matches no bridge (the `null`-item removal); `module_name=None` is the
/// missing-bridge publish (removals only — `destroy` 500s before this on
/// a missing bridge, `:347` has no `None` guard).
#[allow(clippy::too_many_arguments)]
async fn detach_module_bridge(
    pool: &sqlx::PgPool,
    slug: &str,
    project_id: &uuid::Uuid,
    user_id: &uuid::Uuid,
    issue_id: &uuid::Uuid,
    module_wire: &str,
    module_id: Option<uuid::Uuid>,
    origin: &str,
) -> Result<(), Denial> {
    let module_name = match module_id {
        Some(id) => match bridge_module_name(pool, slug, project_id, &id, issue_id).await? {
            Some(name) => name,
            None => Value::Null,
        },
        None => Value::Null,
    };
    publish_module_deleted_activity(
        pool,
        project_id,
        user_id,
        issue_id,
        module_wire,
        module_name,
        origin,
    )
    .await;
    // `module_id` is `Option` (`None` on the null-item removal): binding
    // NULL matches nothing under `= NULL`, and the `NOT NULL` column
    // cannot match `IS NULL` either — either spelling answers the same.
    let workspace_scope = SeaQuery::select()
        .from(workspaces::Entity)
        .columns([workspaces::Column::Id])
        .and_where(workspaces::Column::Slug.eq(slug))
        .to_owned();
    module_issues::Entity::update_many()
        .col_expr(
            module_issues::Column::DeletedAt,
            Expr::value(chrono::Utc::now().fixed_offset()),
        )
        .filter(module_issues::Column::ProjectId.eq(*project_id))
        .filter(module_issues::Column::ModuleId.eq(module_id))
        .filter(module_issues::Column::IssueId.eq(*issue_id))
        .filter(
            Expr::col((module_issues::Entity, module_issues::Column::WorkspaceId))
                .in_subquery(workspace_scope),
        )
        .filter(module_issues::Column::DeletedAt.is_null())
        .exec(&pidash_db::pool::sea_orm_connection(pool))
        .await
        .map_err(|_| Denial::ServerError)?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Destroy
// ---------------------------------------------------------------------------

/// `ModuleIssueViewSet.destroy` (`issue.py:333-353`): the activity publish
/// fires before the delete and unconditionally; the bridge
/// `filter().delete()` is a soft delete; a missing bridge still 500s on
/// the `.first().module` dereference; 204 on success.
async fn module_issue_destroy(
    State(state): State<AppState>,
    Path((slug, project_raw, module_raw, issue_raw)): Path<(String, String, String, String)>,
    extension: Option<axum::Extension<crate::middleware::SessionHandle>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> HandlerResult {
    // Routing first (Django's `<uuid:module_id>`/`<uuid:issue_id>` 404s).
    if is_noncanonical_uuid(&module_raw) || is_noncanonical_uuid(&issue_raw) {
        return Ok(proxy_segment(state, method, uri, headers).await);
    }
    let deps = state.web_deps().ok_or(Denial::ServerError)?;
    let user_id = actor_user_id(extension)?;
    let op_actor = OpActor {
        user_id,
        timezone: None,
        credential: Credential::Session,
        surface: Surface::Web,
        run: None,
    };
    let grant = match module_remove_issue::authorize(
        &deps,
        &op_actor,
        ProjectRef::from_path(&slug, &project_raw),
    )
    .await
    {
        Ok(grant) => grant,
        Err(error) => return Ok(crate::surface::web::render_error(error)),
    };
    let project_id = grant.project_id();
    let module_id = parse_uuid_or_invalid(&module_raw)?;
    let issue_id = parse_uuid_or_invalid(&issue_raw)?;
    let origin = request_origin(&state)?;
    let grant = match module_remove_issue::open_with_authz(&deps, grant, module_id, issue_id).await
    {
        Ok(grant) => grant,
        Err(error) => return Ok(crate::surface::web::render_error(error)),
    };
    let Some(snapshot) = grant.snapshot().cloned() else {
        // `:347` has no `None` guard: a missing bridge is `None.module`
        // (`AttributeError`) -> 500 before anything is published.
        return Err(Denial::ServerError);
    };
    publish_module_deleted_activity(
        deps.pool(),
        &project_id,
        &user_id,
        &issue_id,
        &module_id.to_string(),
        Value::String(snapshot.module_name.clone()),
        &origin,
    )
    .await;
    match module_remove_issue::apply(&deps, grant).await {
        Ok(_) => Ok(empty_response(StatusCode::NO_CONTENT)),
        Err(error) => Ok(crate::surface::web::render_error(error)),
    }
}

#[cfg(test)]
mod module_issues1_seaorm_tests {
    use super::*;
    use sea_orm::sea_query::PostgresQueryBuilder;

    #[test]
    fn guest_scope_statement_pins_fused_exists() {
        let pid = uuid::Uuid::nil();
        let uid = uuid::Uuid::nil();
        let (sql, _values) = guest_scope_statement("acme", &pid, &uid).build(PostgresQueryBuilder);
        assert!(sql.contains("EXISTS"), "{sql}");
        assert!(sql.contains(r#""project_members""#), "{sql}");
        // sea-query binds values as placeholders in this rendering.
        assert!(sql.contains(r#""project_members"."role" = $"#), "{sql}");
        assert!(
            sql.contains(r#""project_members"."is_active" = $"#),
            "{sql}"
        );
        assert!(
            sql.contains(r#""project_members"."deleted_at" IS NULL"#),
            "{sql}"
        );
        assert!(sql.contains(r#""projects""#), "{sql}");
        assert!(
            sql.contains(r#""projects"."guest_view_all_features" = $"#),
            "{sql}"
        );
        assert!(sql.contains(r#""projects"."deleted_at" IS NULL"#), "{sql}");
        assert!(sql.contains("NOT EXISTS"), "{sql}");
        assert!(sql.contains(r#"AS "scoped""#), "{sql}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app_issues::OneOrMany;

    fn empty_query() -> QueryMap {
        HashMap::new()
    }

    fn origin_state(app_base_url: Option<&str>, web_url: Option<&str>) -> AppState {
        let mut settings = pidash_db::config::Settings::test_defaults();
        settings.urls.app_base_url = app_base_url.map(str::to_owned);
        settings.urls.web_url = web_url.map(str::to_owned);
        AppState::with_settings("test", settings)
    }

    /// `base_host(request, is_app=True)` (`utils/host.py:17-66`):
    /// `APP_BASE_URL` wins when truthy, else `WEB_URL`; unset is
    /// `ImproperlyConfigured` → 500. Empty strings fall through like
    /// Python's `or` (PIDASHCONV-1597, PIDASHCONV-1648).
    #[test]
    fn request_origin_falls_through_empty_strings() {
        let app = "https://app.example.invalid";
        let web = "https://web.example.invalid";
        let state = origin_state(Some(app), Some(web));
        assert_eq!(request_origin(&state).expect("app base wins"), app);
        let state = origin_state(None, Some(web));
        assert_eq!(request_origin(&state).expect("falls through"), web);
        let state = origin_state(Some(""), Some(web));
        assert_eq!(request_origin(&state).expect("empty falls through"), web);
        let state = origin_state(Some(app), Some(""));
        assert_eq!(request_origin(&state).expect("app wins"), app);
        let state = origin_state(Some(""), Some(""));
        assert!(matches!(request_origin(&state), Err(Denial::ServerError)));
        let state = origin_state(None, None);
        assert!(matches!(request_origin(&state), Err(Denial::ServerError)));
    }

    #[test]
    fn gates_cover_the_owned_actions() {
        let list = gates::gate_for(
            "GET",
            "workspaces/<slug>/projects/<project_id>/modules/<module_id>/issues/",
        )
        .expect("list gate");
        assert_eq!(
            list.source,
            "issue.py:96 (ModuleIssueViewSet.list; NEWFRONT-334 adds GUEST)"
        );
        let create = gates::gate_for(
            "POST",
            "workspaces/<slug>/projects/<project_id>/modules/<module_id>/issues/",
        )
        .expect("create gate");
        assert_eq!(
            create.source,
            "issue.py:225 (ModuleIssueViewSet.create_module_issues)"
        );
        let reverse = gates::gate_for(
            "POST",
            "workspaces/<slug>/projects/<project_id>/issues/<issue_id>/modules/",
        )
        .expect("reverse create gate");
        assert_eq!(
            reverse.source,
            "issue.py:264 (ModuleIssueViewSet.create_issue_modules)"
        );
        let destroy = gates::gate_for(
            "DELETE",
            "workspaces/<slug>/projects/<project_id>/modules/<module_id>/issues/<issue_id>/",
        )
        .expect("destroy gate");
        assert_eq!(destroy.source, "issue.py:333 (ModuleIssueViewSet.destroy)");
        for row in [list, create, reverse, destroy] {
            assert!(matches!(row.gate, gates::Gate::Project { .. }));
        }
        // The detail GET/PUT/PATCH fall through to the undecorated
        // `ModelViewSet` defaults (500 upstream): `IsAuthenticated` only.
        for method in ["GET", "PUT", "PATCH"] {
            let row = gates::gate_for(
                method,
                "workspaces/<slug>/projects/<project_id>/modules/<module_id>/issues/<issue_id>/",
            )
            .expect("detail gate");
            assert!(matches!(row.gate, gates::Gate::Open));
        }
    }

    #[test]
    fn clash_body_matches_the_contract() {
        assert_eq!(
            GROUP_CLASH_MESSAGE,
            "Group by and sub group by cannot have same parameters"
        );
    }

    #[test]
    fn fixture_bodies_are_byte_exact() {
        assert_eq!(ISSUES_REQUIRED_BODY, r#"{"error":"Issues are required"}"#);
        assert_eq!(MODULE_ISSUE_CREATE_BODY, r#"{"message":"success"}"#);
        assert_eq!(INVALID_DETAIL_MSG, "Please provide valid detail");
    }

    #[test]
    fn query_map_helpers_stay_wired() {
        // Keep the `QueryMap` / `OneOrMany` imports live: the list handler
        // reads multi-value params through them.
        let mut query = empty_query();
        query.insert("group_by".to_owned(), OneOrMany::One("priority".to_owned()));
        assert_eq!(query_last(&query, "group_by").as_deref(), Some("priority"));
        assert_eq!(multi_map(&query)["group_by"], vec!["priority".to_owned()]);
    }

    /// Render a classifier outcome as `(status, body)` for exact comparison.
    fn outcome_strings(result: Result<Vec<String>, Denial>) -> (u16, String) {
        match result {
            Ok(strings) => (201, strings.join(",")),
            Err(Denial::BadError(message)) => {
                (400, format!("{{\"error\":{}}}", json_string(&message)))
            }
            Err(Denial::ServerError) => (500, "server-error".to_owned()),
            Err(other) => panic!("unexpected denial: {other:?}"),
        }
    }

    #[test]
    fn falsy_issues_answer_400() {
        // `if not issues:` (`issue.py:228-230`).
        for raw in [
            serde_json::json!(null),
            serde_json::json!(false),
            serde_json::json!(0),
            serde_json::json!(""),
            serde_json::json!([]),
            serde_json::json!({}),
        ] {
            assert_eq!(
                outcome_strings(extract_create_strings(&raw)),
                (400, r#"{"error":"Issues are required"}"#.to_owned()),
                "input: {raw}"
            );
        }
    }

    #[test]
    fn truthy_non_iterables_answer_500() {
        // Truthy numbers/bools are not iterable (`TypeError` → 500).
        for raw in [
            serde_json::json!(5),
            serde_json::json!(1.5),
            serde_json::json!(true),
        ] {
            assert_eq!(
                outcome_strings(extract_create_strings(&raw)),
                (500, "server-error".to_owned()),
                "input: {raw}"
            );
        }
    }

    #[test]
    fn containers_iterate_their_units() {
        // Arrays yield items, strings yield chars, objects yield keys.
        assert_eq!(
            extract_create_strings(&serde_json::json!(["a", "b"])).expect("array"),
            vec!["a".to_owned(), "b".to_owned()]
        );
        assert_eq!(
            extract_create_strings(&serde_json::json!("ab")).expect("string"),
            vec!["a".to_owned(), "b".to_owned()]
        );
        assert_eq!(
            extract_create_strings(&serde_json::json!({"k": 1})).expect("object"),
            vec!["k".to_owned()]
        );
    }

    #[test]
    fn python_str_coercions_match() {
        assert_eq!(py_str_item(&serde_json::json!(true)), "True");
        assert_eq!(py_str_item(&serde_json::json!(false)), "False");
        assert_eq!(py_str_item(&serde_json::json!(null)), "None");
        assert_eq!(py_str_item(&serde_json::json!(5)), "5");
        assert_eq!(py_str_item(&serde_json::json!("x")), "x");
    }

    fn prep_outcome(prep: Prep) -> &'static str {
        match prep {
            Prep::Uuid(_) => "uuid",
            Prep::Null => "null",
            Prep::Payload => "payload",
            Prep::Detail => "detail",
        }
    }

    #[test]
    fn raw_prep_matches_django_field_prep() {
        // Save path (`bulk_create`): null/""/ints → 400 payload (NOT NULL
        // or FK); bad strings/floats/containers/out-of-range ints → 400
        // detail (ValidationError). All pinned live against Django.
        let cases = [
            (serde_json::json!(null), true, "payload"),
            (serde_json::json!(""), true, "payload"),
            (serde_json::json!(0), true, "uuid"),
            (serde_json::json!(5), true, "uuid"),
            (serde_json::json!(true), true, "uuid"),
            (serde_json::json!(false), true, "uuid"),
            (serde_json::json!(-5), true, "detail"),
            (serde_json::json!(5.5), true, "detail"),
            (serde_json::json!("xyz"), true, "detail"),
            (serde_json::json!(" "), true, "detail"),
            (serde_json::json!({"a": 1}), true, "detail"),
            (serde_json::json!([1]), true, "detail"),
            (
                serde_json::json!("12345678-1234-1234-1234-123456789012"),
                true,
                "uuid",
            ),
        ];
        for (raw, save, want) in cases {
            assert_eq!(
                prep_outcome(prep_raw_item(&raw, save)),
                want,
                "input: {raw}"
            );
        }
        // Lookup path (removals): no ""→None rule — "" is 400 detail and
        // null coerces to a null lookup (201 with a null name).
        let cases = [
            (serde_json::json!(null), false, "null"),
            (serde_json::json!(""), false, "detail"),
            (serde_json::json!(5), false, "uuid"),
            (serde_json::json!(true), false, "uuid"),
            (serde_json::json!(-5), false, "detail"),
            (serde_json::json!("xyz"), false, "detail"),
            (serde_json::json!(5.5), false, "detail"),
        ];
        for (raw, save, want) in cases {
            assert_eq!(
                prep_outcome(prep_raw_item(&raw, save)),
                want,
                "input: {raw}"
            );
        }
    }

    #[test]
    fn coerced_prep_matches_django_save_prep() {
        // `str()`-coerced items (`create_module_issues`): "" → payload,
        // parseable → uuid, everything else → detail.
        assert_eq!(prep_outcome(prep_coerced_str("")), "payload");
        assert_eq!(prep_outcome(prep_coerced_str("None")), "detail");
        assert_eq!(prep_outcome(prep_coerced_str("5")), "detail");
        assert_eq!(
            prep_outcome(prep_coerced_str("12345678-1234-1234-1234-123456789012")),
            "uuid"
        );
        // The denial each prep maps to.
        assert!(matches!(
            denial_for_prep(Prep::Payload),
            Denial::BadError(_)
        ));
        assert!(matches!(denial_for_prep(Prep::Detail), Denial::BadError(_)));
    }

    #[test]
    fn falsy_classifier_matches() {
        assert!(is_falsy_json(&serde_json::json!(null)));
        assert!(is_falsy_json(&serde_json::json!([])));
        assert!(!is_falsy_json(&serde_json::json!([1])));
        assert!(!is_falsy_json(&serde_json::json!("x")));
    }

    #[test]
    fn wire_order_matches_django() {
        // Pinned live: concrete columns, then the m2m keys, then the
        // scalar annotations, then the surviving arrays.
        let base = vec![
            "id",
            "name",
            "state_id",
            "sort_order",
            "completed_at",
            "estimate_point",
            "priority",
            "start_date",
            "target_date",
            "sequence_id",
            "project_id",
            "parent_id",
            "created_at",
            "updated_at",
            "created_by",
            "updated_by",
            "is_draft",
            "archived_at",
            "state__group",
        ];
        let flat = wire_row_fields(None, None);
        let mut want = base.clone();
        want.extend([
            "cycle_id",
            "link_count",
            "attachment_count",
            "sub_issues_count",
            "assignee_ids",
            "label_ids",
            "module_ids",
        ]);
        assert_eq!(flat, want);
        // m2m group: key at 19, swapped array re-added last by the kernel.
        let grouped = wire_row_fields(Some("labels__id"), None);
        assert_eq!(
            &grouped[18..24],
            &[
                "state__group",
                "labels__id",
                "cycle_id",
                "link_count",
                "attachment_count",
                "sub_issues_count"
            ]
        );
        assert_eq!(&grouped[24..], &["assignee_ids", "module_ids"]);
        // group + sub m2m: both keys, both arrays out.
        let sub = wire_row_fields(Some("labels__id"), Some("assignees__id"));
        assert_eq!(
            &sub[18..25],
            &[
                "state__group",
                "labels__id",
                "assignees__id",
                "cycle_id",
                "link_count",
                "attachment_count",
                "sub_issues_count"
            ]
        );
        assert_eq!(&sub[25..], &["module_ids"]);
    }

    #[test]
    fn legacy_relation_filters_join_their_link_table() {
        // NEWPIDASH-284: `legacy_sql` renders relation aliases
        // unquoted (`label_issue.label_id`); the join loop must see
        // unquoted refs (cycle-handler `alias_mentioned` port) or
        // Postgres rejects the query ("missing FROM-clause entry" →
        // 500). Positive legacy predicates take the INNER join.
        let cases: &[(&str, &str, &str)] = &[
            (
                "labels",
                "JOIN issue_labels AS label_issue ON",
                "label_issue.label_id IN",
            ),
            (
                "assignees",
                "JOIN issue_assignees AS issue_assignee ON",
                "issue_assignee.assignee_id IN",
            ),
            (
                "cycle",
                "JOIN cycle_issues AS issue_cycle ON",
                "issue_cycle.cycle_id IN",
            ),
            (
                "module",
                "JOIN module_issues AS issue_module ON",
                "issue_module.module_id IN",
            ),
            (
                "subscriber",
                "JOIN issue_subscribers AS issue_subscribers ON",
                "issue_subscribers.subscriber_id IN",
            ),
            (
                "mentions",
                "JOIN issue_mentions AS issue_mention ON",
                "issue_mention.mention_id IN",
            ),
        ];
        for (param, join, predicate) in cases {
            let mut query = empty_query();
            query.insert(
                (*param).to_owned(),
                OneOrMany::One("00000000-0000-0000-0000-000000000001".to_owned()),
            );
            let filtered = module_filtered_set(
                "slug",
                &uuid::Uuid::nil(),
                &uuid::Uuid::nil(),
                &uuid::Uuid::nil(),
                &query,
                None,
                None,
                &chrono_tz::UTC,
                None,
            )
            .expect("scope");
            assert!(
                filtered.from_where.contains(predicate),
                "{param} predicate missing: {}",
                filtered.from_where
            );
            assert!(
                filtered.from_where.contains(join),
                "{param} join missing: {}",
                filtered.from_where
            );
            assert!(
                filtered.from_where.contains(&format!("INNER {join}")),
                "{param} positive predicate must join INNER: {}",
                filtered.from_where
            );
        }
    }

    #[test]
    fn legacy_none_filters_take_the_left_join() {
        // NEWPIDASH-284: `?labels=None` / `?assignees=None` render
        // `alias.id IS NULL` — the join must still exist (LEFT, like
        // Django's `__isnull` annotation join) or the query 500s.
        let cases: &[(&str, &str, &str)] = &[
            ("labels", "label_issue.label_id IS NULL", "label_issue"),
            (
                "assignees",
                "issue_assignee.assignee_id IS NULL",
                "issue_assignee",
            ),
            ("cycle", "issue_cycle.cycle_id IS NULL", "issue_cycle"),
            ("module", "issue_module.module_id IS NULL", "issue_module"),
        ];
        for (param, predicate, alias) in cases {
            let mut query = empty_query();
            query.insert((*param).to_owned(), OneOrMany::One("None".to_owned()));
            let filtered = module_filtered_set(
                "slug",
                &uuid::Uuid::nil(),
                &uuid::Uuid::nil(),
                &uuid::Uuid::nil(),
                &query,
                None,
                None,
                &chrono_tz::UTC,
                None,
            )
            .expect("scope");
            assert!(
                filtered.from_where.contains(predicate),
                "{param} predicate missing: {}",
                filtered.from_where
            );
            assert!(
                filtered.from_where.contains("LEFT JOIN"),
                "{param} nullable-only predicate must join LEFT: {}",
                filtered.from_where
            );
            assert!(
                filtered.from_where.contains(alias),
                "{param} alias must resolve: {}",
                filtered.from_where
            );
        }
    }

    #[test]
    fn shared_relation_gets_a_second_legacy_join() {
        // NEWPIDASH-284 (NEWPIDASH-195 twin): a rich assignee leaf AND
        // a legacy `assignees=` key on the same relation must join the
        // link table twice (Django applies two `.filter()` calls); the
        // legacy predicates resolve over `issue_assignee_legacy`.
        let mut query = empty_query();
        query.insert(
            "filters".to_owned(),
            OneOrMany::One(
                r#"{"assignee_id__in":"00000000-0000-0000-0000-000000000001"}"#.to_owned(),
            ),
        );
        query.insert(
            "assignees".to_owned(),
            OneOrMany::One("00000000-0000-0000-0000-000000000002".to_owned()),
        );
        let filtered = module_filtered_set(
            "slug",
            &uuid::Uuid::nil(),
            &uuid::Uuid::nil(),
            &uuid::Uuid::nil(),
            &query,
            None,
            None,
            &chrono_tz::UTC,
            None,
        )
        .expect("scope");
        assert!(
            filtered
                .from_where
                .contains("INNER JOIN issue_assignees AS issue_assignee ON"),
            "primary join missing: {}",
            filtered.from_where
        );
        assert!(
            filtered
                .from_where
                .contains("INNER JOIN issue_assignees AS issue_assignee_legacy ON"),
            "legacy join missing: {}",
            filtered.from_where
        );
        assert!(
            filtered
                .from_where
                .contains("issue_assignee_legacy.assignee_id IN"),
            "legacy predicate must resolve over the legacy alias: {}",
            filtered.from_where
        );
        assert!(
            filtered
                .from_where
                .contains("\"issue_assignee\".\"assignee_id\" IN"),
            "rich leaf must stay on the primary alias: {}",
            filtered.from_where
        );
        assert!(
            !filtered.from_where.contains("label_issue_legacy"),
            "unrelated relations gain no legacy copy: {}",
            filtered.from_where
        );
    }

    #[test]
    fn rich_or_keeps_tenant_scope() {
        // NEWPIDASH-280: a top-level `or` in the rich `filters` tree
        // renders as `A OR B`. Spliced unparenthesised after the scope
        // fragment, the WHERE becomes `scope AND A OR B`, which SQL
        // reads as `(scope AND A) OR B` — every row matching B in any
        // workspace leaks in. Django applies the tree via `.filter(Q)`,
        // which parenthesises it. The fragment must sit in parens.
        let mut query = empty_query();
        query.insert(
            "filters".to_owned(),
            OneOrMany::One(
                r#"{"or":[{"label_id__in":["00000000-0000-0000-0000-000000000001"]},{"priority__in":["urgent"]}]}"#
                    .to_owned(),
            ),
        );
        let filtered = module_filtered_set(
            "slug",
            &uuid::Uuid::nil(),
            &uuid::Uuid::nil(),
            &uuid::Uuid::nil(),
            &query,
            None,
            None,
            &chrono_tz::UTC,
            None,
        )
        .expect("scope");
        // The rendered tree is `("label.." ..) OR (.. priority ..)`: each
        // disjunct carries its own parens, so asserting the first `(` only
        // proves nothing — the unfixed `scope AND (A) OR (B)` passed that.
        // The outer guard is the second `(` and the final `))`.
        assert!(
            filtered
                .from_where
                .contains(" AND ((\"label_issue\".\"label_id\""),
            "rich or-tree must sit in its own parens against the scope: {}",
            filtered.from_where
        );
        assert!(
            filtered.from_where.contains("OR \"issue\".\"priority\" IN"),
            "expected the priority disjunct in the WHERE: {}",
            filtered.from_where
        );
        assert!(
            filtered.from_where.ends_with("))"),
            "rich fragment must close its outer paren at the end of the WHERE: {}",
            filtered.from_where
        );
    }

    #[test]
    fn sort_order_unquotes_exactly() {
        assert_eq!(
            unquote_sort_order(r#"{"a":1,"sort_order":"65535.0","b":[]}"#),
            r#"{"a":1,"sort_order":65535.0,"b":[]}"#
        );
        assert_eq!(
            unquote_sort_order(r#"[{"sort_order":"1e+20"}]"#),
            r#"[{"sort_order":1e+20}]"#
        );
        assert_eq!(unquote_sort_order(r#"{"x":"y"}"#), r#"{"x":"y"}"#);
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

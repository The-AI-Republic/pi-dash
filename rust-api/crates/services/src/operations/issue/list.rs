//! The shared "list issues" operation, used by the web project lists and
//! (in the same step) the workspace list and v1 list.
//!
//! Authorization runs through [`Action::IssueList`] for the requested
//! [`IssueListScope`]: a project scope returns a [`ProjectGrant`] whose
//! [`IssueListAccess`] carries the guest scope; a workspace scope returns a
//! [`WorkspaceGrant`] whose access leaves the per-project rule to the
//! loader. The operation compiles ordering, paging and the row scope,
//! calls the shared read engine and returns loaded rows plus paging data —
//! never a rendered body or a wire field name.

use std::cell::RefCell;
use std::collections::HashMap;

use chrono_tz::Tz;
use serde_json::{Map, Value};
use uuid::Uuid;

use crate::operations::actor::Actor;
use crate::operations::authz::{
    authorize_project, authorize_workspace, Action, IssueListAccess, WorkspaceRef,
};
use crate::operations::deps::Deps;
use crate::operations::error::OpError;
use crate::operations::issue::query::{
    layers_for, IssueListInclude, IssueListQuery, IssueListScope,
};
use crate::paginator::{
    apply_offset_window, grouped_max_hits, grouped_window, max_hits, next_cursor, offset_window,
    prev_cursor, v2_page, Cursor, PageError, V2Page,
};
use crate::read::issue_expand as expand;
use crate::read::issue_list_engine as engine;
use crate::read::issue_list_engine::{Annotations, ListError, ListGate};
use crate::read::issue_ordering::order_sql;
use crate::read::v1_issue_filters as core_queries;
use crate::read::v1_issue_reads;
use crate::read::workspace_issue_list::{load_workspace_list, WorkspaceListRequest};
use crate::read::DecodedIssue;

/// Error from a list operation; the frontend maps it onto its own
/// denial/status shape.
#[derive(Debug)]
pub enum IssueListError {
    /// Authorization or existence failure.
    Auth(OpError),
    /// A paging parameter was rejected (`BadPaginationError` detail).
    BadDetail(String),
    /// A filter value failed validation (`{"error": ...}` in web).
    BadRequest(String),
    /// A rich filter tree failed parsing/compilation.
    BadFilter(String, String),
    /// Generic backend failure.
    ServerError,
}

impl From<OpError> for IssueListError {
    fn from(error: OpError) -> Self {
        IssueListError::Auth(error)
    }
}

impl From<crate::read::Error> for IssueListError {
    fn from(_: crate::read::Error) -> Self {
        IssueListError::ServerError
    }
}

impl From<ListError> for IssueListError {
    fn from(error: ListError) -> Self {
        match error {
            ListError::BadRequest(message) => IssueListError::BadRequest(message),
            ListError::BadFilter(message, code) => IssueListError::BadFilter(message, code),
            ListError::ServerError => IssueListError::ServerError,
        }
    }
}

fn page_error(error: PageError) -> IssueListError {
    use PageError as E;
    match error {
        E::InvalidCursor
        | E::InvalidPerPage
        | E::PerPageTooLarge(_)
        | E::OffsetTooLarge
        | E::NegativeOffset => IssueListError::BadDetail(error.detail()),
        E::NegativeSlice | E::ZeroLimit | E::NonFiniteCursor | E::MissingOrderKey => {
            IssueListError::ServerError
        }
    }
}

fn actor_timezone(actor: &Actor) -> Result<Tz, IssueListError> {
    match actor.timezone.as_deref() {
        Some(name) => name.parse().map_err(|_| IssueListError::ServerError),
        None => Ok(Tz::UTC),
    }
}

fn project_gate(access: &IssueListAccess, timezone: Tz) -> Result<ListGate, IssueListError> {
    let Some(workspace_id) = access.workspace_id() else {
        return Err(IssueListError::ServerError);
    };
    let Some(project_id) = access.project_id() else {
        return Err(IssueListError::ServerError);
    };
    Ok(ListGate {
        user_id: access.actor_id(),
        timezone,
        workspace_id,
        project_id,
        guest_scoped: access.is_guest_scoped(),
    })
}

/// The flat page data for `issues/`, `issues-detail/`.
#[derive(Debug)]
pub struct IssueFlatPage {
    pub rows: Vec<Map<String, Value>>,
    pub total_count: i64,
    pub limit: i64,
    pub next: Cursor,
    pub prev: Cursor,
    pub max_hits: i64,
    /// Per-row extra keys from a detail-list expansion (`issue_relation` /
    /// `issue_related`); empty when no expansion was requested.
    pub expand_rows: Vec<Map<String, Value>>,
}

/// The grouped page data for `issues/` (and the epics collection).
#[derive(Debug)]
pub struct IssueGroupedPage {
    pub rows: Vec<Map<String, Value>>,
    pub total_count: i64,
    pub group_totals: Vec<(String, i64)>,
    pub sub_totals: Vec<(String, String, i64)>,
    pub group_fields: Vec<String>,
    pub limit: i64,
    pub next: Cursor,
    pub prev: Cursor,
    pub max_hits: i64,
    pub window_len: usize,
    pub window_empty: bool,
}

/// Unpaginated rows (`issues/list/` values branch, or serializer branch).
#[derive(Debug)]
pub struct IssueRows {
    pub rows: Vec<Map<String, Value>>,
    /// Per-row expansion values for the serializer branch, in insertion
    /// order; empty when no expansion was requested.
    pub expand_values: Vec<Vec<(String, Value)>>,
}

/// The v2 cursor page.
#[derive(Debug)]
pub struct IssueV2Page {
    pub rows: Vec<Map<String, Value>>,
    pub total_results: i64,
    pub page: V2Page,
}

/// The workspace-wide view list page across readable projects.
#[derive(Debug)]
pub struct IssueWorkspacePage {
    pub rows: Vec<Map<String, Value>>,
    pub assignees: HashMap<String, Vec<String>>,
    pub labels: HashMap<String, Vec<String>>,
    pub modules: HashMap<String, Vec<String>>,
    pub total_count: i64,
    pub limit: i64,
    pub next: Cursor,
    pub prev: Cursor,
    pub max_hits: i64,
    pub window_len: usize,
}

/// The v1 work-item list page.
#[derive(Debug)]
pub struct IssueV1Page {
    pub rows: Vec<DecodedIssue>,
    pub total_count: i64,
    pub per_page: i64,
    pub next: Cursor,
    pub prev: Cursor,
}

/// The decoded issue list page: ordered loaded rows plus the fixed
/// assignee/label prefetches.
#[derive(Debug)]
pub struct IssueDecodedPage {
    pub rows: Vec<DecodedIssue>,
    pub assignees: HashMap<String, Vec<String>>,
    pub labels: HashMap<String, Vec<String>>,
    pub total_count: i64,
    pub limit: i64,
}

/// Loaded list data returned to the frontend renderer.
#[derive(Debug)]
pub enum IssueListPage {
    Flat(IssueFlatPage),
    Grouped(IssueGroupedPage),
    Rows(IssueRows),
    V2(IssueV2Page),
    Workspace(IssueWorkspacePage),
    V1(IssueV1Page),
    Decoded(IssueDecodedPage),
    External(Vec<DecodedIssue>),
}

/// Authorization proof for a list scope, produced by [`authorize_scope`].
///
/// The fields are private: the authorized row scope can only come from the
/// authz grant. Frontends that must parse their query params after
/// authorization (Django's gate-before-params order) call
/// [`authorize_scope`] first and hand the proof to [`list_with_auth`].
#[derive(Debug)]
pub struct IssueListAuth {
    scope: AuthorizedScope,
    timezone: Tz,
}

#[derive(Debug)]
enum AuthorizedScope {
    Project {
        gate: ListGate,
        slug: String,
    },
    Workspace {
        access: IssueListAccess,
        slug: String,
    },
}

/// Authorize a list scope through [`Action::IssueList`].
pub async fn authorize_scope(
    deps: &Deps,
    actor: &Actor,
    scope: IssueListScope<'_>,
) -> Result<IssueListAuth, IssueListError> {
    let timezone = actor_timezone(actor)?;
    let scope = match scope {
        IssueListScope::Project(project) => {
            let grant = authorize_project(deps, actor, Action::IssueList, project, None).await?;
            let slug = grant.workspace_slug().to_owned();
            let access = grant.list_access();
            let gate = project_gate(&access, timezone)?;
            AuthorizedScope::Project { gate, slug }
        }
        IssueListScope::Workspace(workspace) => {
            let grant = authorize_workspace(
                deps,
                actor,
                Action::IssueList,
                WorkspaceRef::new(workspace.slug()),
            )
            .await?;
            let slug = grant.workspace_slug().to_owned();
            let access = grant.list_access();
            AuthorizedScope::Workspace { access, slug }
        }
    };
    Ok(IssueListAuth { scope, timezone })
}

/// Run a list under an authorization proof from [`authorize_scope`].
pub async fn list_with_auth(
    deps: &Deps,
    auth: IssueListAuth,
    query: IssueListQuery,
    include: IssueListInclude,
) -> Result<IssueListPage, IssueListError> {
    match auth.scope {
        AuthorizedScope::Project { gate, slug } => match include {
            IssueListInclude::Workspace => Err(IssueListError::ServerError),
            IssueListInclude::V1 => v1_list(deps, &gate, &slug, &query, auth.timezone).await,
            IssueListInclude::Decoded => {
                decoded_list(
                    deps,
                    Some(gate.project_id),
                    &slug,
                    gate.user_id,
                    &query,
                    auth.timezone,
                )
                .await
            }
            _ => list_project_rows(deps, &gate, &slug, &query, include).await,
        },
        AuthorizedScope::Workspace { access, slug } => match include {
            IssueListInclude::Workspace => {
                workspace_list(deps, &access, &slug, &query, auth.timezone).await
            }
            IssueListInclude::Decoded => {
                decoded_list(deps, None, &slug, access.actor_id(), &query, auth.timezone).await
            }
            _ => Err(IssueListError::ServerError),
        },
    }
}

async fn decoded_list(
    deps: &Deps,
    project_id: Option<Uuid>,
    slug: &str,
    user_id: Uuid,
    query: &IssueListQuery,
    timezone: Tz,
) -> Result<IssueListPage, IssueListError> {
    let limit = query.per_page;
    if limit <= 0 {
        return Err(IssueListError::ServerError);
    }
    let request = crate::read::issue_decoded_list::DecodedListRequest {
        workspace_slug: slug,
        project_id,
        user_id,
        order_by: &query.order_by,
        limit: limit.min(1000),
        offset: 0,
    };
    let page = crate::read::issue_decoded_list::load_decoded_page(deps.pool(), &request, &timezone)
        .await
        .map_err(|_| IssueListError::ServerError)?;
    Ok(IssueListPage::Decoded(IssueDecodedPage {
        rows: page.rows,
        assignees: page.assignees,
        labels: page.labels,
        total_count: page.total_count,
        limit: limit.min(1000),
    }))
}

/// The shared "list issues" operation.
pub async fn list(
    deps: &Deps,
    actor: &Actor,
    scope: IssueListScope<'_>,
    query: IssueListQuery,
    include: IssueListInclude,
) -> Result<IssueListPage, IssueListError> {
    let auth = authorize_scope(deps, actor, scope).await?;
    list_with_auth(deps, auth, query, include).await
}

async fn list_project_rows(
    deps: &Deps,
    gate: &ListGate,
    slug: &str,
    query: &IssueListQuery,
    include: IssueListInclude,
) -> Result<IssueListPage, IssueListError> {
    let pool = deps.pool();
    let detail = matches!(include, IssueListInclude::Detail);
    let extra = match include {
        IssueListInclude::Main { epic_only } => {
            let updated = engine::updated_at_gt(&query.filters);
            match (updated, epic_only) {
                (Some(updated), true) => Some(updated.and(engine::epic_only())),
                (Some(updated), false) => Some(updated),
                (None, true) => Some(engine::epic_only()),
                (None, false) => None,
            }
        }
        IssueListInclude::Detail => Some(engine::permission_exists(gate)),
        IssueListInclude::FlatValues | IssueListInclude::FlatSerializer => {
            let ids = query.issue_ids.clone().unwrap_or_default();
            Some(engine::id_in(ids))
        }
        IssueListInclude::V2 => engine::updated_at_gt(&query.filters),
        _ => None,
    };
    let set = engine::issue_set(
        gate,
        slug,
        &query.filters,
        query.group_by.as_deref(),
        query.sub_group_by.as_deref(),
        extra,
        detail,
        layers_for(include),
    )?;
    let order_spec = order_sql(&query.order_by, "state.\"group\"", |name| {
        format!("min_{}", name.replace("__", "_"))
    });
    match include {
        IssueListInclude::Main { .. } => {
            if let Some(group_by) = query.group_by.clone() {
                return grouped_page(
                    deps,
                    gate,
                    slug,
                    &set,
                    &order_spec.out_param,
                    query,
                    &group_by,
                )
                .await;
            }
            let key = engine::order_expr(
                &order_spec.out_param,
                &query.order_by,
                Some("issue_cycle"),
                true,
            )?;
            let page = flat_page(
                deps,
                &set,
                &key,
                query.per_page,
                query.cursor.as_deref(),
                Annotations {
                    arrays: true,
                    skip_array: None,
                    assignee_active_member: false,
                    module_archived_guard: true,
                    scalar_counts: false,
                },
                None,
            )
            .await?;
            Ok(IssueListPage::Flat(page))
        }
        IssueListInclude::Detail => {
            let key = engine::order_expr(
                &order_spec.out_param,
                &query.order_by,
                Some("issue_cycle"),
                false,
            )?;
            let page = flat_page(
                deps,
                &set,
                &key,
                query.per_page,
                query.cursor.as_deref(),
                Annotations {
                    arrays: true,
                    skip_array: None,
                    assignee_active_member: false,
                    module_archived_guard: false,
                    scalar_counts: true,
                },
                query.expand.as_deref(),
            )
            .await?;
            Ok(IssueListPage::Flat(page))
        }
        IssueListInclude::FlatValues => {
            if let Some(group) = query.group_by.as_deref() {
                if skip_array_for(group).is_some() {
                    return Err(IssueListError::ServerError);
                }
            }
            let rows_stmt = engine::flat_list_rows(&set, &order_spec.out_param, &query.order_by)?;
            let rows = engine::fetch_rows(pool, rows_stmt).await?;
            Ok(IssueListPage::Rows(IssueRows {
                rows,
                expand_values: Vec::new(),
            }))
        }
        IssueListInclude::FlatSerializer => {
            let mut rows = engine::fetch_rows(pool, engine::serializer_rows(&set)).await?;
            let expands = query.expand.as_deref();
            let mut expand_values = Vec::with_capacity(rows.len());
            for row in &mut rows {
                let epic = serializer_is_epic(pool, row.get("type_id")).await?;
                row.insert("is_epic".to_owned(), Value::Bool(epic));
                if let Some(names) = expands {
                    let anchor = expand::ExpandAnchor {
                        issue_id: expand::row_uuid(row, "id")?
                            .ok_or(IssueListError::ServerError)?,
                        workspace_id: expand::row_uuid(row, "workspace_id")?
                            .ok_or(IssueListError::ServerError)?,
                        project_id: expand::row_uuid(row, "project_id")?
                            .ok_or(IssueListError::ServerError)?,
                        created_by_id: expand::row_uuid(row, "created_by")?,
                        updated_by_id: expand::row_uuid(row, "updated_by")?,
                        state_id: expand::row_uuid(row, "state_id")?,
                        parent_id: expand::row_uuid(row, "parent_id")?,
                        estimate_point_id: expand::row_uuid(row, "estimate_point")?,
                    };
                    let values = expand::load_dynamic_expand(
                        pool,
                        &anchor,
                        &gate.timezone,
                        expand::FLAT_EXPAND_FIELDS,
                        names,
                    )
                    .await
                    .map_err(|_| IssueListError::ServerError)?;
                    expand_values.push(values);
                }
            }
            Ok(IssueListPage::Rows(IssueRows {
                rows,
                expand_values,
            }))
        }
        IssueListInclude::V2 => {
            let total_results = engine::fetch_n(pool, &engine::count_distinct(&set)).await?;
            let page = v2_page(query.cursor.as_deref(), total_results)
                .map_err(|_| IssueListError::ServerError)?;
            let rows_stmt = engine::v2_rows(&set, page.end - page.start, page.start)?;
            let rows = engine::fetch_rows(pool, rows_stmt).await?;
            Ok(IssueListPage::V2(IssueV2Page {
                rows,
                total_results,
                page,
            }))
        }
        _ => Err(IssueListError::ServerError),
    }
}

fn skip_array_for(group_by: &str) -> Option<&'static str> {
    match group_by {
        "labels__id" => Some("label_ids"),
        "assignees__id" => Some("assignee_ids"),
        "issue_module__module_id" => Some("module_ids"),
        _ => None,
    }
}

async fn serializer_is_epic(
    pool: &sqlx::PgPool,
    raw: Option<&Value>,
) -> Result<bool, IssueListError> {
    let Some(Value::String(text)) = raw else {
        return Ok(false);
    };
    let id = text
        .parse::<Uuid>()
        .map_err(|_| IssueListError::ServerError)?;
    crate::read::issue_type_is_epic(pool, id)
        .await
        .map_err(|_| IssueListError::ServerError)?
        .ok_or(IssueListError::ServerError)
}

#[allow(clippy::too_many_arguments)]
async fn flat_page(
    deps: &Deps,
    set: &engine::IssueSet,
    key: &engine::OrderExpr,
    per_page: i64,
    cursor_raw: Option<&str>,
    annotations: Annotations,
    expands: Option<&[String]>,
) -> Result<IssueFlatPage, IssueListError> {
    let pool = deps.pool();
    let limit = per_page.min(1000);
    let default_cursor;
    let raw = match cursor_raw {
        Some(raw) => raw,
        None => {
            default_cursor = format!("{per_page}:0:0");
            &default_cursor
        }
    };
    let cursor =
        Cursor::from_string(raw).map_err(|error| IssueListError::BadDetail(error.detail()))?;
    let window = offset_window(limit, cursor.offset, cursor.value, cursor.is_prev, None)
        .map_err(page_error)?;
    let page_stmt = engine::flat_page(
        set,
        annotations,
        key,
        window.stop - window.offset,
        window.offset,
    )?;
    let rows = engine::fetch_rows(pool, page_stmt).await?;
    let has_more = rows.len() as i64 > limit;
    let page: Vec<Map<String, Value>> = apply_offset_window(&rows, limit).map_err(page_error)?;
    let total_count = engine::fetch_n(pool, &engine::count_distinct(set)).await?;
    let next = next_cursor(limit, window.page, has_more);
    let prev = prev_cursor(limit, window.page);
    let max_hits_value = max_hits(total_count, limit).map_err(page_error)?;
    let mut expand_rows = Vec::new();
    if let Some(names) = expands {
        let mut out = Vec::with_capacity(page.len());
        for row in &page {
            let issue_id = expand::row_uuid(row, "id")?.ok_or(IssueListError::ServerError)?;
            let mut body = Map::new();
            expand::append_detail_list_expand(pool, issue_id, names, &mut body)
                .await
                .map_err(|_| IssueListError::ServerError)?;
            out.push(body);
        }
        expand_rows = out;
    }
    Ok(IssueFlatPage {
        rows: page,
        total_count,
        limit,
        next,
        prev,
        max_hits: max_hits_value,
        expand_rows,
    })
}

#[allow(clippy::too_many_arguments)]
async fn grouped_page(
    deps: &Deps,
    gate: &ListGate,
    slug: &str,
    set: &engine::IssueSet,
    out_param: &str,
    query: &IssueListQuery,
    group_by: &str,
) -> Result<IssueListPage, IssueListError> {
    let pool = deps.pool();
    let key = engine::order_expr(out_param, &query.order_by, Some("issue_cycle"), true)?;
    let limit = query.per_page.min(1000);
    let default_cursor;
    let raw = match query.cursor.as_deref() {
        Some(raw) => raw,
        None => {
            default_cursor = format!("{}:0:0", query.per_page);
            &default_cursor
        }
    };
    let cursor =
        Cursor::from_string(raw).map_err(|error| IssueListError::BadDetail(error.detail()))?;
    let window = grouped_window(limit, cursor.offset, cursor.value, None).map_err(page_error)?;
    let annotations = Annotations {
        skip_array: skip_array_for(group_by),
        ..Annotations {
            arrays: true,
            skip_array: None,
            assignee_active_member: false,
            module_archived_guard: true,
            scalar_counts: false,
        }
    };
    let page_stmt = engine::grouped_page(
        set,
        group_by,
        query.sub_group_by.as_deref(),
        annotations,
        &key,
        window.offset,
        window.stop,
    )?;
    let rows = engine::fetch_rows(pool, page_stmt).await?;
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
    let window_len = page.len();
    let group_totals =
        engine::fetch_group_totals(pool, &engine::group_totals(set, group_by, false)?).await?;
    if !window_empty && group_totals.is_empty() {
        return Err(IssueListError::ServerError);
    }
    let next = next_cursor(limit, window.page, has_more);
    let prev = prev_cursor(limit, window.page);
    let total_stmt = if key.joins.is_empty() {
        engine::count_distinct(set)
    } else {
        engine::count_rows(set, key.joins)
    };
    let total_count = engine::fetch_n(pool, &total_stmt).await?;
    let group_fields = engine::group_values(pool, group_by, slug, &gate.project_id, set).await?;
    let sub_totals = match query.sub_group_by.as_deref() {
        Some(sub) => {
            engine::fetch_sub_totals(pool, &engine::sub_totals(set, group_by, sub, false)?).await?
        }
        None => Vec::new(),
    };
    let top = group_totals
        .iter()
        .map(|(_, count)| *count)
        .max()
        .unwrap_or(0);
    let max_hits_value = grouped_max_hits(window_empty, top, limit).map_err(page_error)?;
    Ok(IssueListPage::Grouped(IssueGroupedPage {
        rows: page,
        total_count,
        group_totals,
        sub_totals,
        group_fields,
        limit,
        next,
        prev,
        max_hits: max_hits_value,
        window_len,
        window_empty,
    }))
}

async fn workspace_list(
    deps: &Deps,
    access: &IssueListAccess,
    slug: &str,
    query: &IssueListQuery,
    timezone: Tz,
) -> Result<IssueListPage, IssueListError> {
    let limit = query.per_page.min(1000);
    let cursor = match query.cursor.as_deref() {
        None => Cursor::default_for(query.per_page),
        Some(raw) => Cursor::from_string(raw).map_err(page_error)?,
    };
    let window = offset_window(limit, cursor.offset, cursor.value, cursor.is_prev, None)
        .map_err(page_error)?;
    let request = WorkspaceListRequest {
        workspace_slug: slug.to_owned(),
        user_id: access.actor_id(),
        filters: query.filters.clone(),
        order_by: query.order_by.clone(),
        timezone,
        limit,
        offset: window.offset,
        stop: window.stop,
    };
    let loaded = load_workspace_list(deps.pool(), &request).await?;
    let next = next_cursor(limit, window.page, loaded.has_more);
    let prev = prev_cursor(limit, window.page);
    let max_hits_value = max_hits(loaded.total_count, limit).map_err(page_error)?;
    let window_len = loaded.rows.len();
    Ok(IssueListPage::Workspace(IssueWorkspacePage {
        rows: loaded.rows,
        assignees: loaded.assignees,
        labels: loaded.labels,
        modules: loaded.modules,
        total_count: loaded.total_count,
        limit,
        next,
        prev,
        max_hits: max_hits_value,
        window_len,
    }))
}

fn work_item_filter_error(error: core_queries::WorkItemFilterError) -> IssueListError {
    match error {
        core_queries::WorkItemFilterError::Message(text) => IssueListError::BadRequest(text),
        core_queries::WorkItemFilterError::DateOverflow => IssueListError::ServerError,
    }
}

async fn compile_v1_filters(
    deps: &Deps,
    gate: &ListGate,
    slug: &str,
    query: &IssueListQuery,
) -> Result<pidash_db::issue_filters::IssueFilter, IssueListError> {
    let filters = query.work_item_filters.clone().unwrap_or_default();
    let mut params: HashMap<String, String> = HashMap::new();
    for (key, value) in [
        ("state", filters.state),
        ("state_group", filters.state_group),
        ("parent", filters.parent),
        ("labels", filters.labels),
        ("priority", filters.priority),
        ("assignees", filters.assignees),
    ] {
        if let Some(value) = value {
            params.insert(key.to_owned(), value);
        }
    }
    let db = pidash_db::pool::sea_orm_connection(deps.pool());
    let state_rows = v1_issue_reads::filter_states(&db, gate.project_id)
        .await
        .map_err(|_| IssueListError::ServerError)?;
    let label_rows = v1_issue_reads::filter_labels(&db, gate.project_id, slug)
        .await
        .map_err(|_| IssueListError::ServerError)?;
    let states: Vec<(String, String)> = state_rows
        .into_iter()
        .map(|(id, name)| (id.to_string(), name))
        .collect();
    let labels: Vec<(String, String)> = label_rows
        .into_iter()
        .map(|(id, name)| (id.to_string(), name))
        .collect();
    let parent_tokens = core_queries::split_tokens(params.get("parent").map(String::as_str));
    let pairs = RefCell::new(Vec::<(String, i64)>::new());
    core_queries::resolve_parents(&parent_tokens, |identifier: &str, sequence: i64| {
        pairs.borrow_mut().push((identifier.to_owned(), sequence));
        Some(String::new())
    })
    .map_err(work_item_filter_error)?;
    let pairs = pairs.into_inner();
    let mut resolved: HashMap<(String, i64), Option<String>> = HashMap::new();
    for (identifier, sequence) in &pairs {
        if resolved.contains_key(&(identifier.clone(), *sequence)) {
            continue;
        }
        let found = v1_issue_reads::resolve_parent(&db, slug, identifier, *sequence)
            .await
            .map_err(|_| IssueListError::ServerError)?;
        resolved.insert(
            (identifier.clone(), *sequence),
            found.map(|id| id.to_string()),
        );
    }
    let today = chrono::Utc::now().date_naive();
    core_queries::compile_work_item_filters(
        &params,
        &states,
        &labels,
        |identifier: &str, sequence: i64| {
            resolved
                .get(&(identifier.to_owned(), sequence))
                .cloned()
                .flatten()
        },
        today,
    )
    .map_err(work_item_filter_error)
}

async fn v1_list(
    deps: &Deps,
    gate: &ListGate,
    slug: &str,
    query: &IssueListQuery,
    timezone: Tz,
) -> Result<IssueListPage, IssueListError> {
    let pool = deps.pool();
    let guest_scope = if gate.guest_scoped {
        Some(gate.user_id)
    } else {
        None
    };
    if let Some((external_id, external_source)) = query.external_lookup.as_ref() {
        let db = pidash_db::pool::sea_orm_connection(pool);
        let stmt = v1_issue_reads::lookup_statement_scoped(
            v1_issue_reads::Lookup::ExternalId {
                external_id,
                external_source,
                project_id: gate.project_id,
                slug,
            },
            guest_scope,
        );
        let rows = v1_issue_reads::fetch_issues(&db, &stmt, &timezone)
            .await
            .map_err(|_| IssueListError::ServerError)?;
        return match rows.len() {
            1 => Ok(IssueListPage::External(rows)),
            0 => Err(IssueListError::Auth(OpError::NotFound(
                crate::operations::error::Entity::Issue,
            ))),
            _ => Err(IssueListError::ServerError),
        };
    }
    let filters = compile_v1_filters(deps, gate, slug, query).await?;
    let per_page = query.per_page;
    let cursor_raw = match query.cursor.as_deref() {
        Some(raw) => raw.to_owned(),
        None => format!("{per_page}:0:0"),
    };
    let cursor = Cursor::from_string(&cursor_raw).map_err(page_error)?;
    let window = offset_window(per_page, cursor.offset, cursor.value, cursor.is_prev, None)
        .map_err(page_error)?;
    let db = pidash_db::pool::sea_orm_connection(pool);
    let page_stmt = v1_issue_reads::page_statement_scoped(
        slug,
        gate.project_id,
        &filters,
        &query.order_by,
        window.offset,
        window.stop,
        guest_scope,
    )
    .map_err(|_| IssueListError::ServerError)?;
    let rows = v1_issue_reads::fetch_issues(&db, &page_stmt, &timezone)
        .await
        .map_err(|_| IssueListError::ServerError)?;
    let count_stmt =
        v1_issue_reads::count_statement_scoped(slug, gate.project_id, &filters, guest_scope)
            .map_err(|_| IssueListError::ServerError)?;
    let total = v1_issue_reads::fetch_count(&db, &count_stmt)
        .await
        .map_err(|_| IssueListError::ServerError)?;
    let has_more = rows.len() as i64 > per_page;
    let trim = (per_page as usize).min(rows.len());
    let mut rows = rows;
    rows.truncate(trim);
    let next = next_cursor(per_page, window.page, has_more);
    let prev = prev_cursor(per_page, window.page);
    Ok(IssueListPage::V1(IssueV1Page {
        rows,
        total_count: total,
        per_page,
        next,
        prev,
    }))
}

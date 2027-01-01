//! API-side compatibility shim over the shared issue-list engine in
//! `pidash_services::read::issue_list_engine` (UOP-89).
//!
//! The shared engine takes typed filters (`IssueListFilters`) and the
//! authorization row scope (`ListGate`); the migrated `issue.list` paths
//! call it through `operations::issue::list`. The remaining list-family
//! paths (archive, deleted, oracle tests) still pass their `Gate` and
//! `QueryMap`, so this module builds the typed filters from the legacy
//! wire map and maps the shared error onto [`Denial`]. No SQL lives here.

use std::collections::HashMap;

use sea_query::SimpleExpr;

use pidash_services::read::issue_list_engine as shared;

use super::{query_last, Denial, FilterLayers, Gate, QueryMap, INVALID_DETAIL_BODY_MSG};

pub use shared::{
    a, annotate, attachment_count, col, count_distinct, count_rows, cycle_id_subquery,
    distinct_bucket_values, epic_only, id_array, id_in, issue, label_ids, link_count, not_triage,
    priority_case, select_one_from, serializer_columns, serializer_rows, state_case, sub,
    sub_issues_count, text, Annotations, IssueSet, ListError, OrderExpr, OrderJoins,
};

fn denial_from_list(error: shared::ListError) -> Denial {
    match error {
        shared::ListError::BadRequest(message) => Denial::BadError(message),
        shared::ListError::BadFilter(message, code) => Denial::BadFilter(message, code),
        shared::ListError::ServerError => Denial::ServerError,
    }
}

fn gate_from(gate: &Gate) -> shared::ListGate {
    shared::ListGate {
        user_id: gate.user_id,
        timezone: gate.timezone,
        workspace_id: gate.workspace_id,
        project_id: gate.project_id,
        guest_scoped: gate.guest_scoped,
    }
}

fn filters_from_query(query: &QueryMap) -> Result<shared::IssueListFilters, Denial> {
    let raw = query_last(query, "filters").unwrap_or_default();
    let rich = if raw.is_empty() {
        None
    } else {
        pidash_db::filter::FilterTree::parse_param_opt(&raw)
            .map_err(|error| denial_from_list(shared::filter_error(error)))?
    };
    let flat: HashMap<String, String> = query
        .keys()
        .filter_map(|key| query_last(query, key).map(|last| (key.clone(), last)))
        .collect();
    let today = chrono::Utc::now().date_naive();
    let legacy = pidash_db::issue_filters::issue_filters_get(&flat, "", today)
        .map_err(|_| Denial::ServerError)?;
    Ok(shared::IssueListFilters {
        rich,
        legacy: Some(legacy),
        updated_at_gt: None,
    })
}

#[allow(clippy::too_many_arguments)]
pub fn issue_set(
    gate: &Gate,
    slug: &str,
    query: &QueryMap,
    group_by: Option<&str>,
    sub_group_by: Option<&str>,
    extra: Option<SimpleExpr>,
    detail: bool,
    layers: FilterLayers,
) -> Result<IssueSet, Denial> {
    let filters = filters_from_query(query)?;
    shared::issue_set(
        &gate_from(gate),
        slug,
        &filters,
        group_by,
        sub_group_by,
        extra,
        detail,
        shared::FilterLayers {
            rich: layers.rich,
            legacy: layers.legacy,
            guest_scope: layers.guest_scope,
        },
    )
    .map_err(denial_from_list)
}

#[allow(clippy::too_many_arguments)]
pub fn archive_issue_set(
    gate: &Gate,
    slug: &str,
    query: &QueryMap,
    group_by: Option<&str>,
    sub_group_by: Option<&str>,
    show_sub_issues: bool,
) -> Result<IssueSet, Denial> {
    let filters = filters_from_query(query)?;
    shared::archive_issue_set(
        &gate_from(gate),
        slug,
        &filters,
        group_by,
        sub_group_by,
        show_sub_issues,
    )
    .map_err(denial_from_list)
}

pub fn updated_at_gt(query: &QueryMap) -> Result<Option<SimpleExpr>, Denial> {
    let Some(raw) = query_last(query, "updated_at__gt") else {
        return Ok(None);
    };
    let parsed = shared::parse_datetime_param(&raw)
        .ok_or_else(|| Denial::BadError(INVALID_DETAIL_BODY_MSG.to_owned()))?;
    Ok(shared::updated_at_gt(&shared::IssueListFilters {
        updated_at_gt: Some(parsed),
        ..Default::default()
    }))
}

pub fn permission_exists(gate: &Gate) -> SimpleExpr {
    shared::permission_exists(&gate_from(gate))
}

pub fn deleted_ids(
    gate: &Gate,
    slug: &str,
    updated_gt: Option<SimpleExpr>,
) -> sea_query::SelectStatement {
    shared::deleted_ids(&gate_from(gate), slug, updated_gt)
}

pub fn order_expr(
    out_param: &str,
    order_by: &str,
    cycle_bridge: Option<&'static str>,
    grouped: bool,
) -> Result<OrderExpr, Denial> {
    shared::order_expr(out_param, order_by, cycle_bridge, grouped).map_err(denial_from_list)
}

pub fn legacy_expr(
    name: &str,
    value: &pidash_db::issue_filters::FilterValue,
    tz: &chrono_tz::Tz,
    shared_aliases: &std::collections::BTreeSet<&'static str>,
) -> Result<SimpleExpr, Denial> {
    shared::legacy_expr(name, value, tz, shared_aliases).map_err(denial_from_list)
}

pub fn min_order_subquery(relation: &str) -> Result<SimpleExpr, Denial> {
    shared::min_order_subquery(relation).map_err(denial_from_list)
}

pub fn flat_order_key(
    out_param: &str,
    orig_param: &str,
) -> Result<(SimpleExpr, sea_query::Order, bool, OrderJoins), Denial> {
    shared::flat_order_key(out_param, orig_param).map_err(denial_from_list)
}

pub fn flat_order(
    stmt: &mut sea_query::SelectStatement,
    out_param: &str,
    orig_param: &str,
) -> Result<OrderJoins, Denial> {
    shared::flat_order(stmt, out_param, orig_param).map_err(denial_from_list)
}

pub fn group_expr(field: &str) -> Result<SimpleExpr, Denial> {
    shared::group_expr(field).map_err(denial_from_list)
}

pub fn flat_page(
    set: &IssueSet,
    annotations: Annotations,
    key: &OrderExpr,
    limit: i64,
    offset: i64,
) -> Result<sea_query::SelectStatement, Denial> {
    shared::flat_page(set, annotations, key, limit, offset).map_err(denial_from_list)
}

pub fn grouped_page(
    set: &IssueSet,
    group_by: &str,
    sub_group_by: Option<&str>,
    annotations: Annotations,
    key: &OrderExpr,
    offset: i64,
    stop: i64,
) -> Result<sea_query::SelectStatement, Denial> {
    shared::grouped_page(set, group_by, sub_group_by, annotations, key, offset, stop)
        .map_err(denial_from_list)
}

pub fn group_totals(
    set: &IssueSet,
    group_by: &str,
    count_archived: bool,
) -> Result<sea_query::SelectStatement, Denial> {
    shared::group_totals(set, group_by, count_archived).map_err(denial_from_list)
}

pub fn sub_totals(
    set: &IssueSet,
    group_by: &str,
    sub_group_by: &str,
    count_archived: bool,
) -> Result<sea_query::SelectStatement, Denial> {
    shared::sub_totals(set, group_by, sub_group_by, count_archived).map_err(denial_from_list)
}

pub fn v2_rows(
    set: &IssueSet,
    limit: i64,
    offset: i64,
) -> Result<sea_query::SelectStatement, Denial> {
    shared::v2_rows(set, limit, offset).map_err(denial_from_list)
}

pub async fn fetch_rows(
    pool: &sqlx::PgPool,
    inner: sea_query::SelectStatement,
) -> Result<Vec<serde_json::Map<String, serde_json::Value>>, Denial> {
    shared::fetch_rows(pool, inner)
        .await
        .map_err(denial_from_list)
}

pub(crate) async fn query_built<T: sea_orm::FromQueryResult>(
    db: &sea_orm::DatabaseConnection,
    stmt: &sea_query::SelectStatement,
) -> Result<Vec<T>, Denial> {
    shared::query_built(db, stmt)
        .await
        .map_err(denial_from_list)
}

pub async fn fetch_n(
    pool: &sqlx::PgPool,
    stmt: &sea_query::SelectStatement,
) -> Result<i64, Denial> {
    shared::fetch_n(pool, stmt).await.map_err(denial_from_list)
}

pub async fn fetch_group_totals(
    pool: &sqlx::PgPool,
    stmt: &sea_query::SelectStatement,
) -> Result<Vec<(String, i64)>, Denial> {
    shared::fetch_group_totals(pool, stmt)
        .await
        .map_err(denial_from_list)
}

pub async fn fetch_sub_totals(
    pool: &sqlx::PgPool,
    stmt: &sea_query::SelectStatement,
) -> Result<Vec<(String, String, i64)>, Denial> {
    shared::fetch_sub_totals(pool, stmt)
        .await
        .map_err(denial_from_list)
}

pub async fn fetch_buckets(
    pool: &sqlx::PgPool,
    stmt: &sea_query::SelectStatement,
) -> Result<Vec<String>, Denial> {
    shared::fetch_buckets(pool, stmt)
        .await
        .map_err(denial_from_list)
}

pub async fn fetch_ids(
    pool: &sqlx::PgPool,
    stmt: &sea_query::SelectStatement,
) -> Result<Vec<String>, Denial> {
    shared::fetch_ids(pool, stmt)
        .await
        .map_err(denial_from_list)
}

pub async fn group_values(
    pool: &sqlx::PgPool,
    field: &str,
    slug: &str,
    project_id: &uuid::Uuid,
    set: &IssueSet,
) -> Result<Vec<String>, Denial> {
    shared::group_values(pool, field, slug, project_id, set)
        .await
        .map_err(denial_from_list)
}

pub fn flat_list_rows(
    set: &IssueSet,
    out_param: &str,
    order_by: &str,
) -> Result<sea_query::SelectStatement, Denial> {
    shared::flat_list_rows(set, out_param, order_by).map_err(denial_from_list)
}

// Keep the old private helper name available to sibling modules that
// referenced it through this module.
pub fn parse_datetime_param(text: &str) -> Option<chrono::DateTime<chrono::Utc>> {
    shared::parse_datetime_param(text)
}

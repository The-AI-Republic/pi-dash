//! Read loader for the workspace-wide "view issues" list
//! (`GET /api/workspaces/<slug>/issues/`).
//!
//! The operation authorizes the workspace scope, compiles the filter
//! stack and paging window, then calls this loader to execute the one
//! ordered, limited query (including the per-project permission scope)
//! and the three relation prefetches.

use std::collections::{BTreeSet, HashMap};

use chrono_tz::Tz;
use serde_json::{Map, Value};
use sqlx::PgPool;
use uuid::Uuid;

use crate::app_views_search::queries_views;
use crate::operations::issue::sql::{self, Binder};
use crate::read::issue_list_engine::{filter_error, IssueListFilters, ListError};

/// Relation joins the rich/legacy filter fragments may reference (the
/// app_issues table verbatim: Django's `filter()` join aliases over the
/// `issue` base alias, with no soft-delete guard on the joined tables).
pub const FILTER_JOINS: &[(&str, &str)] = &[
    ("issue_assignees", "issue_assignee"),
    ("cycle_issues", "issue_cycle"),
    ("module_issues", "issue_module"),
    ("issue_mentions", "issue_mention"),
    ("issue_labels", "label_issue"),
    ("issue_subscribers", "issue_subscribers"),
];

fn ref_is_null_test(after: &str) -> bool {
    let ident_len = after
        .chars()
        .take_while(|char| char.is_alphanumeric() || *char == '_' || *char == '"')
        .map(|char| char.len_utf8())
        .sum::<usize>();
    let tail = after[ident_len..].trim_start();
    tail.starts_with("IS NULL") || tail.starts_with("IS NOT NULL")
}

fn alias_ref_starts(where_sql: &str, alias: &str) -> Vec<usize> {
    let mut starts = Vec::new();
    let quoted = format!("\"{alias}\".");
    let mut rest = where_sql;
    let mut offset = 0;
    while let Some(start) = rest.find(&quoted) {
        starts.push(offset + start);
        let consumed = start + quoted.len();
        rest = &rest[consumed..];
        offset += consumed;
    }
    let bare = format!("{alias}.");
    let mut rest = where_sql;
    let mut offset = 0;
    while let Some(start) = rest.find(&bare) {
        let absolute = offset + start;
        let boundary = absolute == 0
            || !matches!(
                where_sql[..absolute].chars().next_back(),
                Some(char) if char.is_alphanumeric() || char == '_'
            );
        if boundary {
            starts.push(absolute);
        }
        let consumed = start + bare.len();
        rest = &rest[consumed..];
        offset += consumed;
    }
    starts
}

pub fn alias_referenced(where_sql: &str, alias: &str) -> bool {
    !alias_ref_starts(where_sql, alias).is_empty()
}

fn alias_nullable_only(where_sql: &str, alias: &str) -> bool {
    alias_ref_starts(where_sql, alias).iter().all(|start| {
        let marker_len = if where_sql[*start..].starts_with('"') {
            alias.len() + 3
        } else {
            alias.len() + 1
        };
        ref_is_null_test(&where_sql[start + marker_len..])
    })
}

fn rename_alias_refs(sql: &str, alias: &str, replacement: &str) -> String {
    let mut starts = alias_ref_starts(sql, alias);
    if starts.is_empty() {
        return sql.to_owned();
    }
    starts.sort_unstable();
    let mut out = String::with_capacity(sql.len() + starts.len() * replacement.len());
    let mut cursor = 0;
    for start in starts {
        let quoted = sql[start..].starts_with('"');
        let marker_len = if quoted {
            alias.len() + 3
        } else {
            alias.len() + 1
        };
        out.push_str(&sql[cursor..start]);
        if quoted {
            out.push('"');
        }
        out.push_str(replacement);
        if quoted {
            out.push('"');
        }
        out.push('.');
        cursor = start + marker_len;
    }
    out.push_str(&sql[cursor..]);
    out
}

/// Typed request for the workspace list loader. The operation has already
/// authorized the scope, compiled the filters and computed the window.
pub struct WorkspaceListRequest {
    pub workspace_slug: String,
    pub user_id: Uuid,
    pub filters: IssueListFilters,
    pub order_by: String,
    /// The actor's zone for the rich `filters` tree (legacy predicates
    /// keep their UTC truncation).
    pub timezone: Tz,
    pub limit: i64,
    pub offset: i64,
    pub stop: i64,
}

/// Loaded rows plus the relation prefetch maps and paging facts.
pub struct WorkspaceLoadedRows {
    pub rows: Vec<Map<String, Value>>,
    pub assignees: HashMap<String, Vec<String>>,
    pub labels: HashMap<String, Vec<String>>,
    pub modules: HashMap<String, Vec<String>>,
    pub total_count: i64,
    pub has_more: bool,
}

pub async fn load_workspace_list(
    pool: &PgPool,
    request: &WorkspaceListRequest,
) -> Result<WorkspaceLoadedRows, ListError> {
    // Filter stack: the rich `filter=` tree plus the legacy GET
    // predicates, ANDed. Binds run through one renumbering binder seeded
    // with the base statement's own `$1`/`$2`.
    let mut binder = Binder::new();
    binder.bind(sea_query::Value::String(Some(Box::new(
        request.workspace_slug.clone(),
    ))));
    binder.bind(sea_query::Value::Uuid(Some(Box::new(request.user_id))));
    let tree = request.filters.rich.as_ref();
    let rich_inner: BTreeSet<&'static str> = tree
        .map(|tree| {
            pidash_db::filterset::compile_tree(tree, &request.timezone)
                .map(|compiled| compiled.inner)
                .unwrap_or_default()
        })
        .unwrap_or_default();
    let complex_where = match tree {
        None => None,
        Some(tree) => {
            let condition =
                sql::compile_filter_tree(tree, &request.timezone).map_err(filter_error)?;
            let (fragment, values) = sql::render_condition(&condition);
            Some(binder.splice(&fragment, values))
        }
    };
    let mut legacy_parts: Vec<String> = Vec::new();
    if let Some(legacy) = request.filters.legacy.as_ref() {
        for (name, value) in legacy.predicates() {
            // UTC keeps this slice's current truncation; its own
            // actor-zone fix follows the app_issues pattern separately.
            let fragment = sql::legacy_sql(&mut binder, name, value, &chrono_tz::UTC)?;
            legacy_parts.push(fragment);
        }
    }
    let legacy_where = if legacy_parts.is_empty() {
        None
    } else {
        Some(legacy_parts.join(" AND "))
    };
    // NEWPIDASH-195: give the legacy stack's copy of each shared relation
    // its own alias (`<alias>_legacy`).
    let mut legacy_where = legacy_where;
    let mut legacy_joins: Vec<(&str, String, bool)> = Vec::new();
    if let (Some(complex), Some(legacy)) = (complex_where.as_deref(), legacy_where.clone()) {
        let mut renamed = legacy;
        for (table, alias) in FILTER_JOINS {
            if alias_referenced(complex, alias) && alias_referenced(&renamed, alias) {
                let nullable_only = alias_nullable_only(&renamed, alias);
                let legacy_alias = format!("{alias}_legacy");
                renamed = rename_alias_refs(&renamed, alias, &legacy_alias);
                legacy_joins.push((*table, legacy_alias, nullable_only));
            }
        }
        legacy_where = Some(renamed);
    }

    let spec = queries_views::view_issues_order_sql(&request.order_by);
    let filter_sql = format!(
        "{} {}",
        complex_where.as_deref().unwrap_or(""),
        legacy_where.as_deref().unwrap_or(""),
    );
    let cycle_bridge = if alias_referenced(&filter_sql, "issue_cycle") {
        Some("issue_cycle")
    } else if alias_referenced(&filter_sql, "issue_cycle_legacy") {
        Some("issue_cycle_legacy")
    } else {
        None
    };
    let key = sql::order_key(&spec.out_param, &request.order_by, cycle_bridge, false)?;
    let direction = if key.descending { "DESC" } else { "ASC" };
    let order_by_sql = format!(
        "({expr}) {direction} NULLS LAST, issue.created_at DESC",
        expr = key.expr,
    );

    let mut filter_probe = String::new();
    if let Some(complex) = complex_where.as_deref() {
        filter_probe.push_str(complex);
        filter_probe.push(' ');
    }
    if let Some(legacy) = legacy_where.as_deref() {
        filter_probe.push_str(legacy);
    }
    let mut joins = String::new();
    for (table, alias) in FILTER_JOINS {
        if !alias_referenced(&filter_probe, alias) {
            continue;
        }
        let legacy_positive = legacy_where.as_deref().is_some_and(|legacy| {
            alias_referenced(legacy, alias) && !alias_nullable_only(legacy, alias)
        });
        let inner = rich_inner.contains(alias) || legacy_positive;
        let kind = if inner { "INNER JOIN" } else { "LEFT JOIN" };
        joins.push_str(&format!(
            " {kind} {table} AS {alias} ON {alias}.issue_id = issue.id"
        ));
    }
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
    if alias_referenced(&filter_probe, "issue_intake") {
        joins.push_str(
            " INNER JOIN intake_issues AS issue_intake ON issue_intake.issue_id = issue.id",
        );
    }
    let mut list_sql = queries_views::view_issues_list_sql(
        complex_where.as_deref(),
        legacy_where.as_deref(),
        &order_by_sql,
        &joins,
    );
    if !key.joins.is_empty() {
        list_sql = list_sql.replacen(
            "WHERE w.slug = ($1)",
            &format!("{} WHERE w.slug = ($1)", key.joins),
            1,
        );
    }
    let count_sql = queries_views::view_issues_count_sql(
        complex_where.as_deref(),
        legacy_where.as_deref(),
        &joins,
    );
    let list_sql = list_sql.replace("i.created_by_id", "issue.created_by_id");
    let count_sql = count_sql.replace("i.created_by_id", "issue.created_by_id");

    let values = binder.values();
    let page_sql = format!(
        "{} LIMIT {} OFFSET {}",
        list_sql,
        request.stop - request.offset,
        request.offset
    );
    let rows = sql::fetch_json_rows(pool, &page_sql, values.clone()).await?;
    let has_more = rows.len() as i64 > request.limit;
    let page: Vec<Map<String, Value>> = rows
        .into_iter()
        .take(request.limit.max(0) as usize)
        .collect();
    let total_count = sql::fetch_count(pool, &count_sql, values).await?;

    // Prefetches: three separate ANY($1) queries over the page's issue
    // ids, each ordered newest-created first (Django Meta.ordering).
    let page_ids: Vec<Uuid> = page
        .iter()
        .filter_map(|row| {
            row.get("id")
                .and_then(|value| value.as_str())
                .and_then(|raw| raw.parse::<Uuid>().ok())
        })
        .collect();
    let mut assignee_map: HashMap<String, Vec<String>> = HashMap::new();
    let mut label_map: HashMap<String, Vec<String>> = HashMap::new();
    let mut module_map: HashMap<String, Vec<String>> = HashMap::new();
    if !page_ids.is_empty() {
        use pidash_db::entity::{issue_assignees, issue_labels, module_issues};
        use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QueryOrder, QuerySelect};
        let db = pidash_db::pool::sea_orm_connection(pool);
        let assignee_rows: Vec<(Uuid, Uuid)> = issue_assignees::Entity::find()
            .select_only()
            .columns([
                issue_assignees::Column::IssueId,
                issue_assignees::Column::AssigneeId,
            ])
            .filter(issue_assignees::Column::IssueId.is_in(page_ids.clone()))
            .filter(issue_assignees::Column::DeletedAt.is_null())
            .order_by_desc(issue_assignees::Column::CreatedAt)
            .into_tuple()
            .all(&db)
            .await
            .map_err(|_| ListError::ServerError)?;
        for (issue_id, assignee_id) in assignee_rows {
            assignee_map
                .entry(issue_id.to_string())
                .or_default()
                .push(assignee_id.to_string());
        }
        let label_rows: Vec<(Uuid, Uuid)> = issue_labels::Entity::find()
            .select_only()
            .columns([issue_labels::Column::IssueId, issue_labels::Column::LabelId])
            .filter(issue_labels::Column::IssueId.is_in(page_ids.clone()))
            .filter(issue_labels::Column::DeletedAt.is_null())
            .order_by_desc(issue_labels::Column::CreatedAt)
            .into_tuple()
            .all(&db)
            .await
            .map_err(|_| ListError::ServerError)?;
        for (issue_id, label_id) in label_rows {
            label_map
                .entry(issue_id.to_string())
                .or_default()
                .push(label_id.to_string());
        }
        let module_rows: Vec<(Uuid, Uuid)> = module_issues::Entity::find()
            .select_only()
            .columns([
                module_issues::Column::IssueId,
                module_issues::Column::ModuleId,
            ])
            .filter(module_issues::Column::IssueId.is_in(page_ids.clone()))
            .filter(module_issues::Column::DeletedAt.is_null())
            .order_by_desc(module_issues::Column::CreatedAt)
            .into_tuple()
            .all(&db)
            .await
            .map_err(|_| ListError::ServerError)?;
        for (issue_id, module_id) in module_rows {
            module_map
                .entry(issue_id.to_string())
                .or_default()
                .push(module_id.to_string());
        }
    }

    Ok(WorkspaceLoadedRows {
        rows: page,
        assignees: assignee_map,
        labels: label_map,
        modules: module_map,
        total_count,
        has_more,
    })
}

#[cfg(test)]
mod tests {
    use super::{alias_nullable_only, alias_referenced};

    #[test]
    fn alias_detection_covers_quoted_and_unquoted_spellings() {
        assert!(alias_referenced(
            "\"issue_assignee\".\"assignee_id\" = 'x'",
            "issue_assignee"
        ));
        assert!(alias_referenced(
            "issue_assignee.assignee_id IN ($3)",
            "issue_assignee"
        ));
        assert!(alias_referenced(
            "(issue_subscribers.subscriber_id IN ($3))",
            "issue_subscribers"
        ));
        assert!(!alias_referenced(
            "issue.state_id IN ($3)",
            "issue_assignee"
        ));
        assert!(!alias_referenced(
            "SELECT 1 FROM issue_mentions WHERE issue_id = $1",
            "issue_mention"
        ));
        assert!(!alias_referenced(
            "x_issue_assignee.assignee_id IN ($3)",
            "issue_assignee"
        ));
    }

    #[test]
    fn nullable_only_covers_both_spellings() {
        assert!(alias_nullable_only(
            "issue_assignee.assignee_id IS NULL",
            "issue_assignee"
        ));
        assert!(alias_nullable_only(
            "\"issue_assignee\".\"deleted_at\" IS NOT NULL",
            "issue_assignee"
        ));
        assert!(!alias_nullable_only(
            "issue_assignee.assignee_id IN ($3)",
            "issue_assignee"
        ));
        assert!(!alias_nullable_only(
            "\"issue_assignee\".\"assignee_id\" = 'x'",
            "issue_assignee"
        ));
        assert!(!alias_nullable_only(
            "issue_assignee.assignee_id IS NULL AND issue_assignee.assignee_id IN ($3)",
            "issue_assignee"
        ));
    }
}

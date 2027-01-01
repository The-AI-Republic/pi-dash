//! Raw SQL compile helpers shared by the list operations and the API
//! frontend shims: bind numbering, rich/legacy filter SQL and ORDER BY
//! resolution. Kept in services so the operations, not handlers, own the
//! filter/order compilation.

use chrono_tz::Tz;
use sea_query::backend::PostgresQueryBuilder;
use sea_query::{Condition, Expr, SelectStatement};
use serde_json::{Map, Value};
use sqlx::postgres::PgArguments;
use sqlx::{Postgres, Row};

use pidash_db::issue_filters::FilterValue;

use crate::read::issue_list_engine::{parse_datetime_param, ListError};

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

/// Compile one `filters`-param tree against `IssueFilterSet`.
pub fn compile_filter_tree(
    tree: &pidash_db::filter::FilterTree,
    tz: &chrono_tz::Tz,
) -> Result<sea_query::Condition, pidash_db::filter::FilterError> {
    Ok(pidash_db::filterset::compile_tree(tree, tz)?.condition)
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
) -> Result<sqlx::query::Query<'a, Postgres, PgArguments>, ListError> {
    pidash_compat::db::bind_all(sql, values).map_err(|_| ListError::ServerError)
}

/// Fetch every row of `inner_sql` as a JSON map each, via `row_to_json`.
/// Numbers, strings, bools, nulls and arrays splice verbatim downstream;
/// only the datetime keys are re-rendered by the caller.
pub async fn fetch_json_rows(
    pool: &sqlx::PgPool,
    inner_sql: &str,
    values: Vec<sea_query::Value>,
) -> Result<Vec<Map<String, Value>>, ListError> {
    let sql = format!("SELECT row_to_json(__r)::text AS __row FROM ({inner_sql}) AS __r");
    let query = bind_all(&sql, values)?;
    let rows = query
        .fetch_all(pool)
        .await
        .map_err(|_| ListError::ServerError)?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let text: String = row.try_get("__row").map_err(|_| ListError::ServerError)?;
        let value: Value = serde_json::from_str(&text).map_err(|_| ListError::ServerError)?;
        match value {
            Value::Object(map) => out.push(map),
            _ => return Err(ListError::ServerError),
        }
    }
    Ok(out)
}

pub async fn fetch_count(
    pool: &sqlx::PgPool,
    sql: &str,
    values: Vec<sea_query::Value>,
) -> Result<i64, ListError> {
    let query = bind_all(sql, values)?;
    let row = query
        .fetch_one(pool)
        .await
        .map_err(|_| ListError::ServerError)?;
    // Every caller runs a COUNT aggregate; Postgres names it `count`.
    // Decode by name, never by position (orm-migration.md §1).
    row.try_get::<i64, _>("count")
        .map_err(|_| ListError::ServerError)
}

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
pub fn legacy_sql(
    binder: &mut Binder,
    name: &str,
    value: &FilterValue,
    timezone: &Tz,
) -> Result<String, ListError> {
    // `__isnull` flags.
    if let Some(path) = name.strip_suffix("__isnull") {
        let column = isnull_column(path).ok_or(ListError::ServerError)?;
        let flag = match value {
            FilterValue::Flag(flag) => *flag,
            _ => return Err(ListError::ServerError),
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
            let column = uuid_in_column(name).ok_or(ListError::ServerError)?;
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
            let column = strings_in_column(name).ok_or(ListError::ServerError)?;
            if items.is_empty() {
                return Ok("FALSE".to_owned());
            }
            if name == "issue_intake__status__in" {
                let mut numbers = Vec::with_capacity(items.len());
                for item in items {
                    numbers.push(
                        item.parse::<i32>().map_err(|_| {
                            ListError::BadRequest(INVALID_DETAIL_BODY_MSG.to_owned())
                        })?,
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
                        .map_err(|_| ListError::BadRequest(INVALID_DETAIL_BODY_MSG.to_owned()))?;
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
        FilterValue::Flag(_) => Err(ListError::ServerError),
        FilterValue::Day(day) => {
            let (column, operator) =
                day_comparison(binder, name, timezone).ok_or(ListError::ServerError)?;
            let holder = binder.bind_string(day.to_string());
            Ok(format!("{column} {operator} {holder}::date"))
        }
        FilterValue::Null => {
            let column = isnull_column(name).ok_or(ListError::ServerError)?;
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
) -> Result<String, ListError> {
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
        return Err(ListError::ServerError);
    };
    {
        let operator = match operator {
            "gte" => ">=",
            "lte" => "<=",
            "contains" => "=",
            _ => return Err(ListError::ServerError),
        };
        let column = match term {
            "created_at__date" => zoned_date_column(binder, "created_at", timezone),
            "updated_at__date" => zoned_date_column(binder, "updated_at", timezone),
            "completed_at__date" => zoned_date_column(binder, "completed_at", timezone),
            "start_date" => "issue.start_date".to_owned(),
            "target_date" => "issue.target_date".to_owned(),
            _ => return Err(ListError::ServerError),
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
            return Err(ListError::BadRequest(INVALID_DETAIL_BODY_MSG.to_owned()));
        }
        let holder = binder.bind_string(text.to_owned());
        let operator = if operator == ">=" { ">=" } else { "<=" };
        Ok(format!("{column} {operator} {holder}::date"))
    }
}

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
) -> Result<OrderKey, ListError> {
    let descending = out_param.starts_with('-');
    let key = out_param.trim_start_matches('-');
    let mut joins = String::new();
    let count = if null_counts {
        "NULLIF(COUNT(*), 0)"
    } else {
        "COUNT(*)"
    };
    let expr = match key {
        "priority_order" => crate::read::issue_ordering::priority_case_sql(),
        "state_order" => {
            crate::read::issue_ordering::state_case_sql("state.\"group\"")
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
        _ => return Err(ListError::ServerError),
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
fn min_order_subquery(relation: &str) -> Result<String, ListError> {
    match relation {
        "labels__name" => Ok("(SELECT MIN(l.name) FROM issue_labels il JOIN labels l ON l.id = il.label_id AND l.deleted_at IS NULL WHERE il.issue_id = issue.id AND il.deleted_at IS NULL)".to_owned()),
        "assignees__first_name" => Ok("(SELECT MIN(u.first_name) FROM issue_assignees ia JOIN users u ON u.id = ia.assignee_id WHERE ia.issue_id = issue.id AND ia.deleted_at IS NULL)".to_owned()),
        "issue_module__module__name" => Ok("(SELECT MIN(m.name) FROM module_issues mi JOIN modules m ON m.id = mi.module_id AND m.deleted_at IS NULL WHERE mi.issue_id = issue.id AND mi.deleted_at IS NULL)".to_owned()),
        _ => Err(ListError::ServerError),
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

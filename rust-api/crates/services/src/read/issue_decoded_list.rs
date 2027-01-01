//! Read loader for the decoded issue list shape: one ordered, limited
//! page of [`DecodedIssue`] rows under the project- or workspace-wide
//! membership scope, plus the fixed assignee and label prefetches.
//!
//! The operation authorizes the scope and passes the typed request; rows
//! stay loaded entities and the frontend renders them in its own shape.

use std::collections::HashMap;

use chrono_tz::Tz;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QueryOrder, QuerySelect};
use sqlx::PgPool;
use uuid::Uuid;

use crate::read::v1_issue_reads;
use crate::read::DecodedIssue;

/// Typed request for the decoded list loader. A `Some(project_id)` is a
/// project-scoped list; `None` is workspace-wide.
pub struct DecodedListRequest<'a> {
    pub workspace_slug: &'a str,
    pub project_id: Option<Uuid>,
    pub user_id: Uuid,
    pub order_by: &'a str,
    pub limit: i64,
    pub offset: i64,
}

/// Loaded decoded rows plus the fixed assignee/label prefetches and the
/// page total.
pub struct DecodedIssuePage {
    pub rows: Vec<DecodedIssue>,
    pub assignees: HashMap<String, Vec<String>>,
    pub labels: HashMap<String, Vec<String>>,
    pub total_count: i64,
}

/// Why the decoded page could not be built or loaded.
#[derive(Debug)]
pub enum DecodedPageError {
    UnsupportedOrder,
    Server,
}

impl From<v1_issue_reads::ListError> for DecodedPageError {
    fn from(error: v1_issue_reads::ListError) -> Self {
        match error {
            v1_issue_reads::ListError::UnsupportedOrder => DecodedPageError::UnsupportedOrder,
            _ => DecodedPageError::Server,
        }
    }
}

impl From<sea_orm::DbErr> for DecodedPageError {
    fn from(_: sea_orm::DbErr) -> Self {
        DecodedPageError::Server
    }
}

/// Load one decoded list page and its prefetches.
pub async fn load_decoded_page(
    pool: &PgPool,
    request: &DecodedListRequest<'_>,
    tz: &Tz,
) -> Result<DecodedIssuePage, DecodedPageError> {
    let stmt = v1_issue_reads::plain_page_statement(
        request.workspace_slug,
        request.project_id,
        request.user_id,
        request.order_by,
        request.limit,
        request.offset,
    )?;
    let db = pidash_db::pool::sea_orm_connection(pool);
    let rows = v1_issue_reads::fetch_issues(&db, &stmt, tz)
        .await
        .map_err(|_| DecodedPageError::Server)?;
    let count_stmt = v1_issue_reads::plain_count_statement(
        request.workspace_slug,
        request.project_id,
        request.user_id,
    )?;
    let total_count = v1_issue_reads::fetch_count(&db, &count_stmt)
        .await
        .map_err(|_| DecodedPageError::Server)?;
    let ids: Vec<Uuid> = rows
        .iter()
        .filter_map(|row| Uuid::parse_str(&row.id).ok())
        .collect();
    let (assignees, labels) = prefetch_assignees_labels(pool, &ids).await?;
    Ok(DecodedIssuePage {
        rows,
        assignees,
        labels,
        total_count,
    })
}

async fn prefetch_assignees_labels(
    pool: &PgPool,
    issue_ids: &[Uuid],
) -> Result<(HashMap<String, Vec<String>>, HashMap<String, Vec<String>>), DecodedPageError> {
    let mut assignees: HashMap<String, Vec<String>> = HashMap::new();
    let mut labels: HashMap<String, Vec<String>> = HashMap::new();
    if issue_ids.is_empty() {
        return Ok((assignees, labels));
    }
    use pidash_db::entity::{issue_assignees, issue_labels};
    let db = pidash_db::pool::sea_orm_connection(pool);
    let assignee_rows: Vec<(Uuid, Uuid)> = issue_assignees::Entity::find()
        .select_only()
        .columns([
            issue_assignees::Column::IssueId,
            issue_assignees::Column::AssigneeId,
        ])
        .filter(issue_assignees::Column::IssueId.is_in(issue_ids.to_vec()))
        .filter(issue_assignees::Column::DeletedAt.is_null())
        .order_by_desc(issue_assignees::Column::CreatedAt)
        .into_tuple()
        .all(&db)
        .await
        .map_err(|_| DecodedPageError::Server)?;
    for (issue_id, assignee_id) in assignee_rows {
        assignees
            .entry(issue_id.to_string())
            .or_default()
            .push(assignee_id.to_string());
    }
    let label_rows: Vec<(Uuid, Uuid)> = issue_labels::Entity::find()
        .select_only()
        .columns([issue_labels::Column::IssueId, issue_labels::Column::LabelId])
        .filter(issue_labels::Column::IssueId.is_in(issue_ids.to_vec()))
        .filter(issue_labels::Column::DeletedAt.is_null())
        .order_by_desc(issue_labels::Column::CreatedAt)
        .into_tuple()
        .all(&db)
        .await
        .map_err(|_| DecodedPageError::Server)?;
    for (issue_id, label_id) in label_rows {
        labels
            .entry(issue_id.to_string())
            .or_default()
            .push(label_id.to_string());
    }
    Ok((assignees, labels))
}

/// SQL for a decoded page statement (test/inspection helper).
#[cfg(test)]
fn page_sql(request: &DecodedListRequest<'_>) -> Result<String, DecodedPageError> {
    use sea_orm::sea_query::PostgresQueryBuilder;
    let stmt = v1_issue_reads::plain_page_statement(
        request.workspace_slug,
        request.project_id,
        request.user_id,
        request.order_by,
        request.limit,
        request.offset,
    )?;
    Ok(stmt.to_string(PostgresQueryBuilder))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request<'a>(project_id: Option<Uuid>, order_by: &'a str) -> DecodedListRequest<'a> {
        DecodedListRequest {
            workspace_slug: "acme",
            project_id,
            user_id: Uuid::nil(),
            order_by,
            limit: 10,
            offset: 0,
        }
    }

    #[test]
    fn workspace_page_orders_plain_and_filters_membership() {
        let sql = page_sql(&request(None, "state__name")).expect("sql");
        assert!(sql.contains(r#""workspaces"."slug" = 'acme'"#), "{sql}");
        assert!(sql.contains(r#""project_members""#), "{sql}");
        assert!(
            sql.contains(r#""_read_pp"."guest_view_all_features""#),
            "{sql}"
        );
        assert!(sql.contains(r#"ORDER BY "states"."name" ASC"#), "{sql}");
        assert!(
            !sql.contains(r#""issues"."project_id" = '00000000"#),
            "{sql}"
        );
    }

    #[test]
    fn project_page_scopes_to_project_and_rejects_unknown_order() {
        let project = Uuid::from_u128(7);
        let sql = page_sql(&request(Some(project), "-created_at")).expect("sql");
        assert!(
            sql.contains(&format!(r#""issues"."project_id" = '{project}'"#)),
            "{sql}"
        );
        assert!(
            sql.contains(r#"ORDER BY "issues"."created_at" DESC"#),
            "{sql}"
        );
        assert!(matches!(
            page_sql(&request(None, "identifier")),
            Err(DecodedPageError::UnsupportedOrder)
        ));
    }
}

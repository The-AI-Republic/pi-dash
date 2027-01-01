//! Issue loaders: one query returns the issue model, its joined references
//! (project identifier, workspace slug, state name and group) and, when
//! asked for, the scalar/id-list annotations.
//!
//! `IssueScope` makes Django's two managers explicit: `Live` is the
//! `SoftDeletionManager` scope (`deleted_at IS NULL` only), `IssueObjects`
//! is the issue-objects scope (non-triage, unarchived issue and project,
//! non-draft). The loader is one parameterized statement; frontend views
//! such as [`DecodedIssue`](super::work_items::DecodedIssue) derive from
//! [`LoadedIssue`] at render time.

use sea_orm::sea_query::extension::postgres::PgFunc;
use sea_orm::sea_query::{
    Alias, Asterisk, Expr, Func, LockType, Query, SelectStatement, SimpleExpr,
};
use sea_orm::{
    ColumnTrait, Condition, ConnectionTrait, DbErr, EntityTrait, FromQueryResult, JoinType,
    QueryFilter, QueryOrder, QueryResult, QuerySelect, QueryTrait, RelationTrait,
};
use sqlx::PgPool;
use uuid::Uuid;

use pidash_db::entity::{
    cycle_issues, file_assets, issue_assignees, issue_labels, issue_links, issue_subscribers,
    issues, module_issues, modules, project_members, projects, states, users, workspaces,
};

use super::{DbError, Error};

/// Which Django manager's scope the lookup uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IssueScope {
    /// `Issue.objects` (`SoftDeletionManager`): only `deleted_at IS NULL`.
    Live,
    /// `issue_objects`: live rows in a non-triage state (NULL states kept),
    /// with an unarchived issue and project and `is_draft = false`.
    IssueObjects,
}

/// The joined references an issue renders with: the URL parts and the
/// state pair from the `states` LEFT JOIN.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssueRefs {
    pub project_identifier: String,
    pub workspace_slug: String,
    pub state_name: Option<String>,
    pub state_group: Option<String>,
}

/// The scalar and id-list annotations of one issue. Counts are `None` when
/// zero (Django's grouped count subquery yields no row); ids are sorted
/// distinct. `is_subscribed` is `None` when the leg was not selected (not
/// live, no viewer, or annotations not requested).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct IssueAnnotations {
    pub cycle_id: Option<Uuid>,
    pub link_count: Option<i64>,
    pub attachment_count: Option<i64>,
    pub sub_issues_count: Option<i64>,
    pub label_ids: Vec<Uuid>,
    pub assignee_ids: Vec<Uuid>,
    pub module_ids: Vec<Uuid>,
    pub is_subscribed: Option<bool>,
}

/// One loaded issue: the entity model, its joined references, and the
/// optional annotations.
#[derive(Debug, Clone)]
pub struct LoadedIssue {
    pub model: issues::Model,
    pub refs: IssueRefs,
    pub annotations: Option<IssueAnnotations>,
}

/// Load one issue in this workspace slug, project and issue id under
/// `scope`. When `with_annotations` is true the scalar/id-list annotations
/// are selected in the same statement; `is_subscribed` is selected only
/// for the live scope with a `viewer`.
///
/// `None` when no row matches the scope (including a deleted, draft,
/// triage, or archived row under `IssueObjects`).
#[allow(clippy::too_many_arguments)]
pub async fn load_issue(
    pool: &PgPool,
    workspace_slug: &str,
    project_id: Uuid,
    issue_id: Uuid,
    scope: IssueScope,
    with_annotations: bool,
    viewer: Option<Uuid>,
) -> Result<Option<LoadedIssue>, Error> {
    let db = pidash_db::pool::sea_orm_connection(pool);
    load_issue_on(
        &db,
        workspace_slug,
        project_id,
        issue_id,
        scope,
        with_annotations,
        viewer,
    )
    .await
}

/// [`load_issue`] on a caller-supplied connection, so a transaction can read
/// through its own connection.
#[allow(clippy::too_many_arguments)]
pub async fn load_issue_on<C: ConnectionTrait>(
    db: &C,
    workspace_slug: &str,
    project_id: Uuid,
    issue_id: Uuid,
    scope: IssueScope,
    with_annotations: bool,
    viewer: Option<Uuid>,
) -> Result<Option<LoadedIssue>, Error> {
    let row = issue_load_select(
        workspace_slug,
        project_id,
        IssueKey::Id(issue_id),
        scope,
        with_annotations,
        viewer,
    )
    .into_model::<LoadedIssueRow>()
    .one(db)
    .await
    .map_err(|error| DbError::from_orm("load-issue", error))?;
    Ok(row.map(|row| LoadedIssue {
        model: row.model,
        refs: row.refs,
        annotations: with_annotations.then_some(row.annotations),
    }))
}

/// [`load_issue_on`] holding the issue row under `FOR NO KEY UPDATE OF issues`
/// until the surrounding transaction ends.
#[allow(clippy::too_many_arguments)]
pub async fn lock_issue_on<C: ConnectionTrait>(
    db: &C,
    workspace_slug: &str,
    project_id: Uuid,
    issue_id: Uuid,
    scope: IssueScope,
    with_annotations: bool,
    viewer: Option<Uuid>,
) -> Result<Option<LoadedIssue>, Error> {
    let mut select = issue_load_select(
        workspace_slug,
        project_id,
        IssueKey::Id(issue_id),
        scope,
        with_annotations,
        viewer,
    );
    QueryTrait::query(&mut select).lock_with_tables(LockType::NoKeyUpdate, [issues::Entity]);
    let row = select
        .into_model::<LoadedIssueRow>()
        .one(db)
        .await
        .map_err(|error| DbError::from_orm("lock-issue", error))?;
    Ok(row.map(|row| LoadedIssue {
        model: row.model,
        refs: row.refs,
        annotations: with_annotations.then_some(row.annotations),
    }))
}

/// The `issue_objects` conjuncts past `deleted_at` (needs the `states`
/// LEFT JOIN and the `projects` INNER JOIN).
fn issue_objects_condition() -> Condition {
    Condition::all()
        .add(
            Condition::all()
                .add(states::Column::Group.eq("triage"))
                .add(states::Column::Group.is_not_null())
                .not(),
        )
        .add(issues::Column::ArchivedAt.is_null())
        .add(projects::Column::ArchivedAt.is_null())
        .add(issues::Column::IsDraft.eq(false))
}

/// Load the issue with `sequence` in this workspace slug and project under
/// `scope`, newest first (the first row when duplicates exist, matching the
/// identifier lookups' `LIMIT 1` query).
///
/// `None` when no row matches the scope.
#[allow(clippy::too_many_arguments)]
pub async fn load_issue_by_sequence(
    pool: &PgPool,
    workspace_slug: &str,
    project_id: Uuid,
    sequence: i64,
    scope: IssueScope,
    with_annotations: bool,
    viewer: Option<Uuid>,
) -> Result<Option<LoadedIssue>, Error> {
    Ok(load_issue_by_sequence_rows(
        pool,
        workspace_slug,
        project_id,
        sequence,
        scope,
        with_annotations,
        viewer,
    )
    .await?
    .into_iter()
    .next())
}

/// Every issue with `sequence` in this workspace slug and project under
/// `scope`, newest first (the frontends decide whether duplicates are a
/// first-row read or a cardinality failure).
#[allow(clippy::too_many_arguments)]
pub async fn load_issue_by_sequence_rows(
    pool: &PgPool,
    workspace_slug: &str,
    project_id: Uuid,
    sequence: i64,
    scope: IssueScope,
    with_annotations: bool,
    viewer: Option<Uuid>,
) -> Result<Vec<LoadedIssue>, Error> {
    let db = pidash_db::pool::sea_orm_connection(pool);
    load_issue_by_sequence_rows_on(
        &db,
        workspace_slug,
        project_id,
        sequence,
        scope,
        with_annotations,
        viewer,
    )
    .await
}

/// [`load_issue_by_sequence_rows`] on a caller-supplied connection.
#[allow(clippy::too_many_arguments)]
pub async fn load_issue_by_sequence_rows_on<C: ConnectionTrait>(
    db: &C,
    workspace_slug: &str,
    project_id: Uuid,
    sequence: i64,
    scope: IssueScope,
    with_annotations: bool,
    viewer: Option<Uuid>,
) -> Result<Vec<LoadedIssue>, Error> {
    let rows = issue_load_select(
        workspace_slug,
        project_id,
        IssueKey::Sequence(sequence),
        scope,
        with_annotations,
        viewer,
    )
    .into_model::<LoadedIssueRow>()
    .all(db)
    .await
    .map_err(|error| DbError::from_orm("load-issue-by-sequence", error))?;
    Ok(rows
        .into_iter()
        .map(|row| LoadedIssue {
            model: row.model,
            refs: row.refs,
            annotations: with_annotations.then_some(row.annotations),
        })
        .collect())
}

/// How an issue row is keyed inside its project.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum IssueKey {
    Id(Uuid),
    Sequence(i64),
}

/// The issue lookup statement: the issue row in its workspace slug and
/// project under `scope` by id or sequence, plus the joined reference
/// columns and optional annotations.
fn issue_load_select(
    workspace_slug: &str,
    project_id: Uuid,
    key: IssueKey,
    scope: IssueScope,
    with_annotations: bool,
    viewer: Option<Uuid>,
) -> sea_orm::Select<issues::Entity> {
    let mut query = issues::Entity::find()
        .join(JoinType::InnerJoin, issues::Relation::Workspaces.def())
        .join(JoinType::LeftJoin, issues::Relation::States.def())
        .join(JoinType::InnerJoin, issues::Relation::Projects.def())
        .filter(issues::Column::DeletedAt.is_null())
        .filter(issues::Column::ProjectId.eq(project_id))
        .filter(workspaces::Column::Slug.eq(workspace_slug));
    query = match key {
        IssueKey::Id(issue_id) => query.filter(issues::Column::Id.eq(issue_id)),
        IssueKey::Sequence(sequence) => query.filter(issues::Column::SequenceId.eq(sequence)),
    };
    if scope == IssueScope::IssueObjects {
        query = query.filter(issue_objects_condition());
    }
    let mut query = query
        .order_by_desc(issues::Column::CreatedAt)
        .select_only()
        .columns([
            issues::Column::CreatedAt,
            issues::Column::UpdatedAt,
            issues::Column::Id,
            issues::Column::Name,
            issues::Column::DescriptionJson,
            issues::Column::Priority,
            issues::Column::StartDate,
            issues::Column::TargetDate,
            issues::Column::SequenceId,
            issues::Column::CreatedById,
            issues::Column::ParentId,
            issues::Column::ProjectId,
            issues::Column::StateId,
            issues::Column::UpdatedById,
            issues::Column::WorkspaceId,
            issues::Column::DescriptionHtml,
            issues::Column::DescriptionStripped,
            issues::Column::CompletedAt,
            issues::Column::SortOrder,
            issues::Column::Point,
            issues::Column::ArchivedAt,
            issues::Column::IsDraft,
            issues::Column::ExternalId,
            issues::Column::ExternalSource,
            issues::Column::DescriptionBinary,
            issues::Column::EstimatePointId,
            issues::Column::TypeId,
            issues::Column::DeletedAt,
            issues::Column::GitWorkBranch,
            issues::Column::AssignedPodId,
            issues::Column::AssignedRunnerId,
            issues::Column::Workpad,
            issues::Column::CreatedVia,
            issues::Column::AgentExecutor,
            issues::Column::ComplexityScore,
            issues::Column::WorkType,
        ])
        .column_as(projects::Column::Identifier, "project_identifier")
        .column_as(workspaces::Column::Slug, "workspace_slug")
        .column_as(states::Column::Group, "state_group")
        .column_as(states::Column::Name, "state_name");
    if with_annotations {
        query = annotate_issue_select(query);
        if scope == IssueScope::Live {
            if let Some(user_id) = viewer {
                query = query.expr_as(
                    is_subscribed_expr(workspace_slug, project_id, user_id),
                    "is_subscribed",
                );
            }
        }
    }
    query
}

/// Django's grouped `COUNT(id)` subquery yields no row (SQL `NULL`) when
/// nothing matches; the subquery here counts, and zero reads as `None`.
fn null_if_zero(count: i64) -> Option<i64> {
    (count > 0).then_some(count)
}

/// `ArrayAgg(..., distinct=True)` with the empty-array default: an empty
/// aggregate is SQL `NULL` → `[]`. Postgres sorts a `DISTINCT` aggregate's
/// input; the re-sort pins that order without relying on the executor.
fn distinct_ids(ids: Option<Vec<Uuid>>) -> Vec<Uuid> {
    ids.unwrap_or_default()
        .into_iter()
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect()
}

/// The outer row's `issues.id`, the correlation key of every annotation.
fn outer_issue_id() -> SimpleExpr {
    Expr::col((issues::Entity, issues::Column::Id)).into()
}

fn scalar(query: SelectStatement) -> SimpleExpr {
    SimpleExpr::SubQuery(None, Box::new(query.into_sub_query_statement()))
}

/// `(SELECT COUNT(*) FROM <query>)` as a scalar subquery.
fn count_of(mut query: SelectStatement) -> SimpleExpr {
    query.expr(Func::count(Expr::col(Asterisk)));
    scalar(query)
}

/// `(SELECT ARRAY_AGG(DISTINCT <column>) FROM <query>)`.
fn distinct_array_of(mut query: SelectStatement, column: SimpleExpr) -> SimpleExpr {
    query.expr(PgFunc::array_agg_distinct(column));
    scalar(query)
}

/// Appends the seven annotations to an issue select as correlated
/// subqueries on the outer `issues.id`, so the lookup stays one statement.
/// The assignee leg is the active-member leg (same as the annotated web
/// lookups).
fn annotate_issue_select(
    query: sea_orm::Select<issues::Entity>,
) -> sea_orm::Select<issues::Entity> {
    let cycle_id = scalar(
        Query::select()
            .column((cycle_issues::Entity, cycle_issues::Column::CycleId))
            .from(cycle_issues::Entity)
            .and_where(
                Expr::col((cycle_issues::Entity, cycle_issues::Column::IssueId))
                    .eq(outer_issue_id()),
            )
            .and_where(Expr::col((cycle_issues::Entity, cycle_issues::Column::DeletedAt)).is_null())
            .limit(1)
            .to_owned(),
    );
    let link_count = count_of(
        Query::select()
            .from(issue_links::Entity)
            .and_where(
                Expr::col((issue_links::Entity, issue_links::Column::IssueId)).eq(outer_issue_id()),
            )
            .and_where(Expr::col((issue_links::Entity, issue_links::Column::DeletedAt)).is_null())
            .to_owned(),
    );
    let attachment_count = count_of(
        Query::select()
            .from(file_assets::Entity)
            .and_where(
                Expr::col((file_assets::Entity, file_assets::Column::IssueId)).eq(outer_issue_id()),
            )
            .and_where(
                Expr::col((file_assets::Entity, file_assets::Column::EntityType))
                    .eq("ISSUE_ATTACHMENT"),
            )
            .and_where(Expr::col((file_assets::Entity, file_assets::Column::DeletedAt)).is_null())
            .to_owned(),
    );
    let (child, child_state, child_project) = (Alias::new("c"), Alias::new("cs"), Alias::new("cp"));
    let sub_issues_count = count_of(
        Query::select()
            .from_as(issues::Entity, child.clone())
            .join_as(
                JoinType::LeftJoin,
                states::Entity,
                child_state.clone(),
                Expr::col((child_state.clone(), states::Column::Id))
                    .equals((child.clone(), issues::Column::StateId)),
            )
            .join_as(
                JoinType::InnerJoin,
                projects::Entity,
                child_project.clone(),
                Expr::col((child_project.clone(), projects::Column::Id))
                    .equals((child.clone(), issues::Column::ProjectId)),
            )
            .and_where(Expr::col((child.clone(), issues::Column::ParentId)).eq(outer_issue_id()))
            .and_where(Expr::col((child.clone(), issues::Column::DeletedAt)).is_null())
            .cond_where(
                Condition::all()
                    .add(
                        Condition::all()
                            .add(
                                Expr::col((child_state.clone(), states::Column::Group))
                                    .eq("triage"),
                            )
                            .add(
                                Expr::col((child_state.clone(), states::Column::Group))
                                    .is_not_null(),
                            )
                            .not(),
                    )
                    .add(Expr::col((child.clone(), issues::Column::ArchivedAt)).is_null())
                    .add(Expr::col((child_project, projects::Column::ArchivedAt)).is_null())
                    .add(Expr::col((child, issues::Column::IsDraft)).eq(false)),
            )
            .to_owned(),
    );
    let label_ids = distinct_array_of(
        Query::select()
            .from(issue_labels::Entity)
            .and_where(
                Expr::col((issue_labels::Entity, issue_labels::Column::IssueId))
                    .eq(outer_issue_id()),
            )
            .and_where(Expr::col((issue_labels::Entity, issue_labels::Column::DeletedAt)).is_null())
            .to_owned(),
        Expr::col((issue_labels::Entity, issue_labels::Column::LabelId)).into(),
    );
    let assignee_ids = distinct_array_of(
        Query::select()
            .from(issue_assignees::Entity)
            .inner_join(
                users::Entity,
                Expr::col((users::Entity, users::Column::Id))
                    .equals((issue_assignees::Entity, issue_assignees::Column::AssigneeId)),
            )
            .inner_join(
                project_members::Entity,
                Expr::col((project_members::Entity, project_members::Column::MemberId))
                    .equals((users::Entity, users::Column::Id)),
            )
            .and_where(
                Expr::col((issue_assignees::Entity, issue_assignees::Column::IssueId))
                    .eq(outer_issue_id()),
            )
            .and_where(
                Expr::col((issue_assignees::Entity, issue_assignees::Column::DeletedAt)).is_null(),
            )
            .and_where(
                Expr::col((project_members::Entity, project_members::Column::IsActive)).eq(true),
            )
            .to_owned(),
        Expr::col((issue_assignees::Entity, issue_assignees::Column::AssigneeId)).into(),
    );
    let module_ids = distinct_array_of(
        Query::select()
            .from(module_issues::Entity)
            .inner_join(
                modules::Entity,
                Expr::col((modules::Entity, modules::Column::Id))
                    .equals((module_issues::Entity, module_issues::Column::ModuleId)),
            )
            .and_where(
                Expr::col((module_issues::Entity, module_issues::Column::IssueId))
                    .eq(outer_issue_id()),
            )
            .and_where(
                Expr::col((module_issues::Entity, module_issues::Column::DeletedAt)).is_null(),
            )
            .and_where(Expr::col((modules::Entity, modules::Column::ArchivedAt)).is_null())
            .to_owned(),
        Expr::col((module_issues::Entity, module_issues::Column::ModuleId)).into(),
    );
    query
        .expr_as(cycle_id, "cycle_id")
        .expr_as(link_count, "link_count")
        .expr_as(attachment_count, "attachment_count")
        .expr_as(sub_issues_count, "sub_issues_count")
        .expr_as(label_ids, "label_ids")
        .expr_as(assignee_ids, "assignee_ids")
        .expr_as(module_ids, "module_ids")
}

/// Retrieve's `is_subscribed` `Exists`: a live subscription in this project
/// and workspace slug, correlated on the outer issue.
fn is_subscribed_expr(workspace_slug: &str, project_id: Uuid, user_id: Uuid) -> SimpleExpr {
    let sub_ws = Alias::new("sw");
    Expr::exists(
        Query::select()
            .expr(Expr::val(1))
            .from(issue_subscribers::Entity)
            .join_as(
                JoinType::InnerJoin,
                workspaces::Entity,
                sub_ws.clone(),
                Expr::col((sub_ws.clone(), workspaces::Column::Id)).equals((
                    issue_subscribers::Entity,
                    issue_subscribers::Column::WorkspaceId,
                )),
            )
            .and_where(
                Expr::col((
                    issue_subscribers::Entity,
                    issue_subscribers::Column::DeletedAt,
                ))
                .is_null(),
            )
            .and_where(
                Expr::col((
                    issue_subscribers::Entity,
                    issue_subscribers::Column::IssueId,
                ))
                .eq(outer_issue_id()),
            )
            .and_where(
                Expr::col((
                    issue_subscribers::Entity,
                    issue_subscribers::Column::ProjectId,
                ))
                .eq(project_id),
            )
            .and_where(
                Expr::col((
                    issue_subscribers::Entity,
                    issue_subscribers::Column::SubscriberId,
                ))
                .eq(user_id),
            )
            .and_where(Expr::col((sub_ws, workspaces::Column::Slug)).eq(workspace_slug))
            .limit(1)
            .to_owned(),
    )
}

struct LoadedIssueRow {
    model: issues::Model,
    refs: IssueRefs,
    annotations: IssueAnnotations,
}

impl FromQueryResult for LoadedIssueRow {
    fn from_query_result(res: &QueryResult, pre: &str) -> Result<Self, DbErr> {
        let count = |name: &str| -> Option<i64> {
            res.try_get::<Option<i64>>(pre, name)
                .ok()
                .flatten()
                .and_then(null_if_zero)
        };
        let ids = |name: &str| -> Vec<Uuid> {
            distinct_ids(res.try_get::<Option<Vec<Uuid>>>(pre, name).ok().flatten())
        };
        Ok(Self {
            model: issues::Model::from_query_result(res, pre)?,
            refs: IssueRefs {
                project_identifier: res.try_get(pre, "project_identifier")?,
                workspace_slug: res.try_get(pre, "workspace_slug")?,
                state_group: res
                    .try_get::<Option<String>>(pre, "state_group")
                    .ok()
                    .flatten(),
                state_name: res
                    .try_get::<Option<String>>(pre, "state_name")
                    .ok()
                    .flatten(),
            },
            annotations: IssueAnnotations {
                cycle_id: res.try_get::<Option<Uuid>>(pre, "cycle_id").ok().flatten(),
                link_count: count("link_count"),
                attachment_count: count("attachment_count"),
                sub_issues_count: count("sub_issues_count"),
                label_ids: ids("label_ids"),
                assignee_ids: ids("assignee_ids"),
                module_ids: ids("module_ids"),
                is_subscribed: res
                    .try_get::<Option<bool>>(pre, "is_subscribed")
                    .ok()
                    .flatten(),
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sql_for(scope: IssueScope, with_annotations: bool, viewer: Option<Uuid>) -> String {
        sea_orm::QueryTrait::build(
            &issue_load_select(
                "acme",
                Uuid::nil(),
                IssueKey::Id(Uuid::nil()),
                scope,
                with_annotations,
                viewer,
            ),
            sea_orm::DbBackend::Postgres,
        )
        .to_string()
    }

    #[test]
    fn live_select_has_refs_and_no_issue_objects_filters() {
        let sql = sql_for(IssueScope::Live, false, None);
        assert!(sql.contains(r#"INNER JOIN "workspaces""#), "{sql}");
        assert!(sql.contains(r#"LEFT JOIN "states""#), "{sql}");
        assert!(sql.contains(r#"INNER JOIN "projects""#), "{sql}");
        assert!(sql.contains(r#""issues"."deleted_at" IS NULL"#), "{sql}");
        assert!(sql.contains(r#""project_identifier""#), "{sql}");
        assert!(sql.contains(r#""workspace_slug""#), "{sql}");
        assert!(sql.contains(r#""state_group""#), "{sql}");
        assert!(sql.contains(r#""state_name""#), "{sql}");
        assert!(!sql.contains("triage"), "{sql}");
        assert!(!sql.contains(r#""is_draft" = FALSE"#), "{sql}");
        assert!(!sql.contains(r#""cycle_id""#), "{sql}");
        assert!(!sql.contains(r#""is_subscribed""#), "{sql}");
        assert!(
            sql.ends_with(r#"ORDER BY "issues"."created_at" DESC"#),
            "{sql}"
        );
    }

    #[test]
    fn issue_objects_select_adds_scope_filters() {
        let sql = sql_for(IssueScope::IssueObjects, false, None);
        assert!(sql.contains("triage"), "{sql}");
        assert!(sql.contains(r#""issues"."archived_at" IS NULL"#), "{sql}");
        assert!(sql.contains(r#""projects"."archived_at" IS NULL"#), "{sql}");
        assert!(sql.contains(r#""issues"."is_draft" = FALSE"#), "{sql}");
    }

    #[test]
    fn annotated_select_adds_annotation_subqueries() {
        let sql = sql_for(IssueScope::Live, true, Some(Uuid::nil()));
        assert!(sql.contains(r#""cycle_id""#), "{sql}");
        assert!(sql.contains(r#""link_count""#), "{sql}");
        assert!(sql.contains(r#""attachment_count""#), "{sql}");
        assert!(sql.contains(r#""sub_issues_count""#), "{sql}");
        assert!(sql.contains(r#""label_ids""#), "{sql}");
        assert!(sql.contains(r#""assignee_ids""#), "{sql}");
        assert!(sql.contains(r#""module_ids""#), "{sql}");
        assert!(sql.contains(r#""is_subscribed""#), "{sql}");
        assert!(sql.contains("ISSUE_ATTACHMENT"), "{sql}");
        assert!(
            sql.contains("PROJECT_MEMBERS") || sql.contains("project_members"),
            "{sql}"
        );
        assert!(sql.contains("ARRAY_AGG"), "{sql}");
    }

    #[test]
    fn subscribed_only_for_live_with_viewer() {
        let live_no_viewer = sql_for(IssueScope::Live, true, None);
        assert!(
            !live_no_viewer.contains(r#""is_subscribed""#),
            "{live_no_viewer}"
        );
        let objects_with_viewer = sql_for(IssueScope::IssueObjects, true, Some(Uuid::nil()));
        assert!(
            !objects_with_viewer.contains(r#""is_subscribed""#),
            "{objects_with_viewer}"
        );
        assert!(
            objects_with_viewer.contains(r#""cycle_id""#),
            "{objects_with_viewer}"
        );
    }

    #[cfg(test)]
    mod live {
        use super::*;
        use crate::read::test_support::{pool, seed_world};

        #[tokio::test]
        async fn load_issue_live_and_issue_objects_scopes() {
            let Some(db) = pool().await else { return };
            let world = seed_world(&db).await;

            let loaded = load_issue(
                &db,
                &world.workspace_slug,
                world.project_id,
                world.issue_id,
                IssueScope::Live,
                true,
                Some(world.user_id),
            )
            .await
            .expect("load")
            .expect("present");
            assert_eq!(loaded.model.id, world.issue_id);
            assert_eq!(loaded.model.name, "Seed issue");
            assert_eq!(loaded.refs.project_identifier, "SEED");
            assert_eq!(loaded.refs.workspace_slug, world.workspace_slug);
            assert_eq!(loaded.refs.state_name.as_deref(), Some("Seed Backlog"));
            assert_eq!(loaded.refs.state_group.as_deref(), Some("backlog"));
            let annotations = loaded.annotations.expect("annotations");
            assert_eq!(annotations.cycle_id, None);
            assert_eq!(annotations.link_count, None);
            assert_eq!(annotations.attachment_count, None);
            assert_eq!(annotations.sub_issues_count, None);
            assert!(annotations.label_ids.is_empty());
            assert!(annotations.assignee_ids.is_empty());
            assert!(annotations.module_ids.is_empty());
            assert_eq!(annotations.is_subscribed, Some(false));

            let plain = load_issue(
                &db,
                &world.workspace_slug,
                world.project_id,
                world.issue_id,
                IssueScope::Live,
                false,
                Some(world.user_id),
            )
            .await
            .expect("load")
            .expect("present");
            assert!(plain.annotations.is_none());

            let no_viewer = load_issue(
                &db,
                &world.workspace_slug,
                world.project_id,
                world.issue_id,
                IssueScope::Live,
                true,
                None,
            )
            .await
            .expect("load")
            .expect("present");
            assert_eq!(
                no_viewer.annotations.expect("annotations").is_subscribed,
                None
            );

            // Wrong project, wrong slug, and missing issue all miss.
            assert!(load_issue(
                &db,
                &world.workspace_slug,
                Uuid::new_v4(),
                world.issue_id,
                IssueScope::Live,
                false,
                None,
            )
            .await
            .expect("miss")
            .is_none());
            assert!(load_issue(
                &db,
                "wrong-slug",
                world.project_id,
                world.issue_id,
                IssueScope::Live,
                false,
                None,
            )
            .await
            .expect("miss")
            .is_none());

            // Draft: Live keeps it, IssueObjects hides it.
            sqlx::query("UPDATE issues SET is_draft = true WHERE id = $1")
                .bind(world.issue_id)
                .execute(&db)
                .await
                .expect("draft issue");
            assert!(load_issue(
                &db,
                &world.workspace_slug,
                world.project_id,
                world.issue_id,
                IssueScope::Live,
                false,
                None,
            )
            .await
            .expect("live draft")
            .is_some());
            assert!(load_issue(
                &db,
                &world.workspace_slug,
                world.project_id,
                world.issue_id,
                IssueScope::IssueObjects,
                false,
                None,
            )
            .await
            .expect("objects draft")
            .is_none());
            sqlx::query("UPDATE issues SET is_draft = false WHERE id = $1")
                .bind(world.issue_id)
                .execute(&db)
                .await
                .expect("undraft");

            // Triage state: only IssueObjects hides it.
            sqlx::query("UPDATE states SET \"group\" = 'triage' WHERE id = $1")
                .bind(world.state_id)
                .execute(&db)
                .await
                .expect("triage state");
            assert!(load_issue(
                &db,
                &world.workspace_slug,
                world.project_id,
                world.issue_id,
                IssueScope::IssueObjects,
                false,
                None,
            )
            .await
            .expect("objects triage")
            .is_none());
            sqlx::query("UPDATE states SET \"group\" = 'backlog' WHERE id = $1")
                .bind(world.state_id)
                .execute(&db)
                .await
                .expect("restore state");

            // Archived project: only IssueObjects hides it.
            sqlx::query("UPDATE projects SET archived_at = CURRENT_DATE WHERE id = $1")
                .bind(world.project_id)
                .execute(&db)
                .await
                .expect("archive project");
            assert!(load_issue(
                &db,
                &world.workspace_slug,
                world.project_id,
                world.issue_id,
                IssueScope::IssueObjects,
                false,
                None,
            )
            .await
            .expect("objects archived")
            .is_none());
            sqlx::query("UPDATE projects SET archived_at = NULL WHERE id = $1")
                .bind(world.project_id)
                .execute(&db)
                .await
                .expect("unarchive project");

            // Soft-deleted issue misses in both scopes.
            sqlx::query("UPDATE issues SET deleted_at = now() WHERE id = $1")
                .bind(world.issue_id)
                .execute(&db)
                .await
                .expect("delete issue");
            assert!(load_issue(
                &db,
                &world.workspace_slug,
                world.project_id,
                world.issue_id,
                IssueScope::Live,
                false,
                None,
            )
            .await
            .expect("live deleted")
            .is_none());
            assert!(load_issue(
                &db,
                &world.workspace_slug,
                world.project_id,
                world.issue_id,
                IssueScope::IssueObjects,
                false,
                None,
            )
            .await
            .expect("objects deleted")
            .is_none());
        }
    }
}

//! Module list read loaders: the annotated web rows (per-row favorite,
//! estimate sums and live member ids over the correlated count subqueries)
//! and the v1 rows (base columns plus the Django count annotations) with
//! the page's member ids.
//!
//! The two frontends keep their existing queries and count semantics; the
//! operation picks one through its typed include option and returns the
//! loaded rows.

use chrono::{NaiveDate, Utc};
use sea_orm::sea_query::{Alias, Condition, Expr, Func, JoinType, Order, Query as SeaQuery};
use sea_orm::{
    ColumnTrait, ConnectionTrait, DbBackend, EntityTrait, FromQueryResult, QueryFilter, QueryOrder,
    QuerySelect,
};
use serde_json::Value;
use sqlx::PgPool;
use uuid::Uuid;

use pidash_db::entity::{
    estimate_points, estimates, issues, module_issues, module_members, modules, projects, states,
    user_favorites, users, workspaces,
};
use pidash_db::v1_cycles_modules::module_queries::{
    module_list as v1_module_list_query, ArchivedFilter, OrderBy, TenantScope,
};

use super::issue_list_engine::{id_array, sub};
use super::{DbError, Error};

/// Which module rows a list read returns (`archived_at` guard).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModuleListScope {
    Live,
    Archived,
}

/// The web rows' query-only annotations (favorite flag, estimate sums and
/// the live member ids).
#[derive(Debug, Clone, PartialEq)]
pub struct WebModuleExtras {
    pub is_favorite: bool,
    pub backlog_estimate_points: Option<f64>,
    pub unstarted_estimate_points: Option<f64>,
    pub started_estimate_points: Option<f64>,
    pub cancelled_estimate_points: Option<f64>,
    pub completed_estimate_points: Option<f64>,
    pub total_estimate_points: Option<f64>,
    pub member_ids: Vec<Uuid>,
}

/// One loaded module list row, shared by both frontend responses.
#[derive(Debug, Clone, PartialEq)]
pub struct ModuleListRow {
    pub id: Uuid,
    pub workspace_id: Uuid,
    pub project_id: Uuid,
    pub created_by_id: Option<Uuid>,
    pub updated_by_id: Option<Uuid>,
    pub deleted_at: Option<chrono::DateTime<Utc>>,
    pub name: String,
    pub description: String,
    pub description_text: Option<Value>,
    pub description_html: Option<Value>,
    pub start_date: Option<NaiveDate>,
    pub target_date: Option<NaiveDate>,
    pub status: String,
    pub lead_id: Option<Uuid>,
    pub view_props: Value,
    pub sort_order: f64,
    pub external_source: Option<String>,
    pub external_id: Option<String>,
    pub logo_props: Value,
    pub archived_at: Option<chrono::DateTime<Utc>>,
    pub created_at: chrono::DateTime<Utc>,
    pub updated_at: chrono::DateTime<Utc>,
    pub completed_issues: i64,
    pub cancelled_issues: i64,
    pub started_issues: i64,
    pub unstarted_issues: i64,
    pub backlog_issues: i64,
    pub total_issues: i64,
    /// Web annotations, present when the web include was requested.
    pub web_extras: Option<WebModuleExtras>,
    /// v1 member ids (including soft-deleted rows, in users.created_at
    /// descending order), present when the v1 include was requested.
    pub members: Option<Vec<Uuid>>,
}

#[derive(Debug, FromQueryResult)]
struct WebModuleRowData {
    id: Uuid,
    workspace_id: Uuid,
    project_id: Uuid,
    created_by_id: Option<Uuid>,
    updated_by_id: Option<Uuid>,
    deleted_at: Option<sea_orm::prelude::DateTimeWithTimeZone>,
    name: String,
    description: String,
    description_text: Option<Value>,
    description_html: Option<Value>,
    start_date: Option<NaiveDate>,
    target_date: Option<NaiveDate>,
    status: String,
    lead_id: Option<Uuid>,
    view_props: Value,
    sort_order: f64,
    external_source: Option<String>,
    external_id: Option<String>,
    logo_props: Value,
    archived_at: Option<sea_orm::prelude::DateTimeWithTimeZone>,
    created_at: sea_orm::prelude::DateTimeWithTimeZone,
    updated_at: sea_orm::prelude::DateTimeWithTimeZone,
    is_favorite: bool,
    completed_issues: i64,
    cancelled_issues: i64,
    started_issues: i64,
    unstarted_issues: i64,
    backlog_issues: i64,
    total_issues: i64,
    backlog_estimate_points: Option<f64>,
    unstarted_estimate_points: Option<f64>,
    started_estimate_points: Option<f64>,
    cancelled_estimate_points: Option<f64>,
    completed_estimate_points: Option<f64>,
    total_estimate_points: Option<f64>,
    member_ids: Vec<Uuid>,
}

impl WebModuleRowData {
    fn into_row(self) -> ModuleListRow {
        ModuleListRow {
            id: self.id,
            workspace_id: self.workspace_id,
            project_id: self.project_id,
            created_by_id: self.created_by_id,
            updated_by_id: self.updated_by_id,
            deleted_at: self.deleted_at.map(|dt| dt.with_timezone(&Utc)),
            name: self.name,
            description: self.description,
            description_text: self.description_text,
            description_html: self.description_html,
            start_date: self.start_date,
            target_date: self.target_date,
            status: self.status,
            lead_id: self.lead_id,
            view_props: self.view_props,
            sort_order: self.sort_order,
            external_source: self.external_source,
            external_id: self.external_id,
            logo_props: self.logo_props,
            archived_at: self.archived_at.map(|dt| dt.with_timezone(&Utc)),
            created_at: self.created_at.with_timezone(&Utc),
            updated_at: self.updated_at.with_timezone(&Utc),
            completed_issues: self.completed_issues,
            cancelled_issues: self.cancelled_issues,
            started_issues: self.started_issues,
            unstarted_issues: self.unstarted_issues,
            backlog_issues: self.backlog_issues,
            total_issues: self.total_issues,
            web_extras: Some(WebModuleExtras {
                is_favorite: self.is_favorite,
                backlog_estimate_points: self.backlog_estimate_points,
                unstarted_estimate_points: self.unstarted_estimate_points,
                started_estimate_points: self.started_estimate_points,
                cancelled_estimate_points: self.cancelled_estimate_points,
                completed_estimate_points: self.completed_estimate_points,
                total_estimate_points: self.total_estimate_points,
                member_ids: self.member_ids,
            }),
            members: None,
        }
    }
}

#[derive(Debug, FromQueryResult)]
struct V1ModuleRowData {
    id: Uuid,
    created_at: sea_orm::prelude::DateTimeWithTimeZone,
    updated_at: sea_orm::prelude::DateTimeWithTimeZone,
    created_by_id: Option<Uuid>,
    updated_by_id: Option<Uuid>,
    deleted_at: Option<sea_orm::prelude::DateTimeWithTimeZone>,
    project_id: Uuid,
    workspace_id: Uuid,
    name: String,
    description: String,
    description_text: Option<Value>,
    description_html: Option<Value>,
    start_date: Option<NaiveDate>,
    target_date: Option<NaiveDate>,
    status: String,
    lead_id: Option<Uuid>,
    view_props: Value,
    sort_order: f64,
    external_source: Option<String>,
    external_id: Option<String>,
    archived_at: Option<sea_orm::prelude::DateTimeWithTimeZone>,
    logo_props: Value,
    total_issues: i64,
    cancelled_issues: i64,
    completed_issues: i64,
    started_issues: i64,
    unstarted_issues: i64,
    backlog_issues: i64,
}

impl V1ModuleRowData {
    fn into_row(self) -> ModuleListRow {
        ModuleListRow {
            id: self.id,
            workspace_id: self.workspace_id,
            project_id: self.project_id,
            created_by_id: self.created_by_id,
            updated_by_id: self.updated_by_id,
            deleted_at: self.deleted_at.map(|dt| dt.with_timezone(&Utc)),
            name: self.name,
            description: self.description,
            description_text: self.description_text,
            description_html: self.description_html,
            start_date: self.start_date,
            target_date: self.target_date,
            status: self.status,
            lead_id: self.lead_id,
            view_props: self.view_props,
            sort_order: self.sort_order,
            external_source: self.external_source,
            external_id: self.external_id,
            logo_props: self.logo_props,
            archived_at: self.archived_at.map(|dt| dt.with_timezone(&Utc)),
            created_at: self.created_at.with_timezone(&Utc),
            updated_at: self.updated_at.with_timezone(&Utc),
            completed_issues: self.completed_issues,
            cancelled_issues: self.cancelled_issues,
            started_issues: self.started_issues,
            unstarted_issues: self.unstarted_issues,
            backlog_issues: self.backlog_issues,
            total_issues: self.total_issues,
            web_extras: None,
            members: None,
        }
    }
}

/// `"alias"."column"` expression.
fn mcol<C: sea_orm::sea_query::IntoIden + 'static>(alias: &'static str, column: C) -> Expr {
    Expr::col((Alias::new(alias), column))
}

/// `"alias"."column"` column reference.
fn mref<C: sea_orm::sea_query::IntoIden + 'static>(alias: &'static str, column: C) -> (Alias, C) {
    (Alias::new(alias), column)
}

fn msub(stmt: sea_orm::sea_query::SelectStatement) -> sea_orm::sea_query::SimpleExpr {
    sub(stmt)
}

fn annotation_guards() -> Vec<sea_orm::sea_query::SimpleExpr> {
    vec![
        mcol("issues", issues::Column::DeletedAt).is_null(),
        Condition::all()
            .add(mcol("states", states::Column::Group).eq("triage"))
            .add(mcol("states", states::Column::Group).is_not_null())
            .not()
            .into(),
        mcol("issues", issues::Column::ArchivedAt).is_null(),
        mcol("projects", projects::Column::ArchivedAt).is_null(),
        mcol("issues", issues::Column::IsDraft).eq(false),
    ]
}

fn favorite_exists_stmt(
    slug: &str,
    project_id: &Uuid,
    user_id: &Uuid,
) -> sea_orm::sea_query::SelectStatement {
    let mut stmt = SeaQuery::select();
    stmt.expr(Expr::val(1))
        .from_as(user_favorites::Entity, Alias::new("uf"))
        .join_as(
            JoinType::InnerJoin,
            workspaces::Entity,
            Alias::new("w"),
            mcol("uf", user_favorites::Column::WorkspaceId)
                .equals(mref("w", workspaces::Column::Id)),
        )
        .and_where(mcol("uf", user_favorites::Column::DeletedAt).is_null())
        .and_where(
            mcol("uf", user_favorites::Column::EntityIdentifier)
                .equals(mref("m", modules::Column::Id)),
        )
        .and_where(mcol("uf", user_favorites::Column::EntityType).eq("module"))
        .and_where(mcol("uf", user_favorites::Column::ProjectId).eq(*project_id))
        .and_where(mcol("uf", user_favorites::Column::UserId).eq(*user_id))
        .and_where(mcol("w", workspaces::Column::Slug).eq(slug))
        .limit(1);
    stmt.to_owned()
}

fn count_annotation(group: Option<&str>) -> sea_orm::sea_query::SimpleExpr {
    let mut stmt = SeaQuery::select();
    stmt.expr(mcol("issues", issues::Column::Id).count())
        .from_as(issues::Entity, Alias::new("issues"))
        .join_as(
            match group {
                Some(_) => JoinType::InnerJoin,
                None => JoinType::LeftJoin,
            },
            states::Entity,
            Alias::new("states"),
            mcol("issues", issues::Column::StateId).equals(mref("states", states::Column::Id)),
        )
        .join_as(
            JoinType::InnerJoin,
            projects::Entity,
            Alias::new("projects"),
            mcol("issues", issues::Column::ProjectId)
                .equals(mref("projects", projects::Column::Id)),
        )
        .join_as(
            JoinType::InnerJoin,
            module_issues::Entity,
            Alias::new("module_issues"),
            mcol("issues", issues::Column::Id)
                .equals(mref("module_issues", module_issues::Column::IssueId)),
        );
    for condition in annotation_guards() {
        stmt.and_where(condition);
    }
    stmt.and_where(mcol("module_issues", module_issues::Column::DeletedAt).is_null())
        .and_where(
            mcol("module_issues", module_issues::Column::ModuleId)
                .equals(mref("m", modules::Column::Id)),
        );
    if let Some(group) = group {
        stmt.and_where(mcol("states", states::Column::Group).eq(group));
    }
    let mut cell = stmt.to_owned();
    cell.group_by_col(mref("module_issues", module_issues::Column::ModuleId));
    cell.limit(1);
    msub(cell)
}

fn estimate_annotation(group: Option<&str>) -> sea_orm::sea_query::SimpleExpr {
    let mut stmt = SeaQuery::select();
    stmt.expr(Func::sum(
        mcol("estimate_points", estimate_points::Column::Value)
            .cast_as(Alias::new("double precision")),
    ))
    .from_as(issues::Entity, Alias::new("issues"))
    .join_as(
        JoinType::InnerJoin,
        states::Entity,
        Alias::new("states"),
        mcol("issues", issues::Column::StateId).equals(mref("states", states::Column::Id)),
    )
    .join_as(
        JoinType::InnerJoin,
        projects::Entity,
        Alias::new("projects"),
        mcol("issues", issues::Column::ProjectId).equals(mref("projects", projects::Column::Id)),
    )
    .join_as(
        JoinType::InnerJoin,
        estimate_points::Entity,
        Alias::new("estimate_points"),
        mcol("issues", issues::Column::EstimatePointId)
            .equals(mref("estimate_points", estimate_points::Column::Id)),
    )
    .join_as(
        JoinType::InnerJoin,
        estimates::Entity,
        Alias::new("estimates"),
        mcol("estimate_points", estimate_points::Column::EstimateId)
            .equals(mref("estimates", estimates::Column::Id)),
    )
    .join_as(
        JoinType::InnerJoin,
        module_issues::Entity,
        Alias::new("module_issues"),
        mcol("issues", issues::Column::Id)
            .equals(mref("module_issues", module_issues::Column::IssueId)),
    );
    for condition in annotation_guards() {
        stmt.and_where(condition);
    }
    stmt.and_where(mcol("estimates", estimates::Column::Type).eq("points"))
        .and_where(mcol("module_issues", module_issues::Column::DeletedAt).is_null())
        .and_where(
            mcol("module_issues", module_issues::Column::ModuleId)
                .equals(mref("m", modules::Column::Id)),
        );
    if let Some(group) = group {
        stmt.and_where(mcol("states", states::Column::Group).eq(group));
    }
    let mut cell = stmt.to_owned();
    cell.group_by_col(mref("module_issues", module_issues::Column::ModuleId));
    cell.limit(1);
    msub(cell)
}

fn member_ids_select(member_deleted_guard: bool) -> sea_orm::sea_query::SelectStatement {
    let mut stmt = SeaQuery::select();
    stmt.expr(id_array(mcol("mm", module_members::Column::MemberId)))
        .from_as(module_members::Entity, Alias::new("mm"))
        .and_where(
            mcol("mm", module_members::Column::ModuleId).equals(mref("m", modules::Column::Id)),
        );
    if member_deleted_guard {
        stmt.and_where(mcol("mm", module_members::Column::DeletedAt).is_null());
    }
    stmt.to_owned()
}

fn member_ids_annotation(member_deleted_guard: bool) -> sea_orm::sea_query::SimpleExpr {
    msub(member_ids_select(member_deleted_guard))
}

/// The annotated web module-row statement, copied unchanged from the
/// handler so the list operation owns it; the extra base columns
/// (`created_by_id`/`updated_by_id`/`deleted_at`) feed the shared row
/// without changing the rendered map.
#[allow(clippy::too_many_arguments)]
fn web_module_rows_statement(
    slug: &str,
    project_id: &Uuid,
    user_id: &Uuid,
    module_id: Option<&Uuid>,
    archived_null: bool,
    archived_only: bool,
    member_deleted_guard: bool,
) -> sea_orm::sea_query::SelectStatement {
    let mut stmt = SeaQuery::select();
    stmt.expr_as(mcol("m", modules::Column::Id), Alias::new("id"))
        .expr_as(
            mcol("m", modules::Column::WorkspaceId),
            Alias::new("workspace_id"),
        )
        .expr_as(
            mcol("m", modules::Column::ProjectId),
            Alias::new("project_id"),
        )
        .expr_as(
            mcol("m", modules::Column::CreatedById),
            Alias::new("created_by_id"),
        )
        .expr_as(
            mcol("m", modules::Column::UpdatedById),
            Alias::new("updated_by_id"),
        )
        .expr_as(
            mcol("m", modules::Column::DeletedAt),
            Alias::new("deleted_at"),
        )
        .expr_as(mcol("m", modules::Column::Name), Alias::new("name"))
        .expr_as(
            mcol("m", modules::Column::Description),
            Alias::new("description"),
        )
        .expr_as(
            mcol("m", modules::Column::DescriptionText),
            Alias::new("description_text"),
        )
        .expr_as(
            mcol("m", modules::Column::DescriptionHtml),
            Alias::new("description_html"),
        )
        .expr_as(
            mcol("m", modules::Column::StartDate),
            Alias::new("start_date"),
        )
        .expr_as(
            mcol("m", modules::Column::TargetDate),
            Alias::new("target_date"),
        )
        .expr_as(mcol("m", modules::Column::Status), Alias::new("status"))
        .expr_as(mcol("m", modules::Column::LeadId), Alias::new("lead_id"))
        .expr_as(
            mcol("m", modules::Column::ViewProps),
            Alias::new("view_props"),
        )
        .expr_as(
            mcol("m", modules::Column::SortOrder),
            Alias::new("sort_order"),
        )
        .expr_as(
            mcol("m", modules::Column::ExternalSource),
            Alias::new("external_source"),
        )
        .expr_as(
            mcol("m", modules::Column::ExternalId),
            Alias::new("external_id"),
        )
        .expr_as(
            mcol("m", modules::Column::LogoProps),
            Alias::new("logo_props"),
        )
        .expr_as(
            mcol("m", modules::Column::ArchivedAt),
            Alias::new("archived_at"),
        )
        .expr_as(
            mcol("m", modules::Column::CreatedAt),
            Alias::new("created_at"),
        )
        .expr_as(
            mcol("m", modules::Column::UpdatedAt),
            Alias::new("updated_at"),
        )
        .expr_as(
            Expr::exists(favorite_exists_stmt(slug, project_id, user_id)),
            Alias::new("is_favorite"),
        );
    for (alias, group) in [
        ("completed_issues", Some("completed")),
        ("cancelled_issues", Some("cancelled")),
        ("started_issues", Some("started")),
        ("unstarted_issues", Some("unstarted")),
        ("backlog_issues", Some("backlog")),
        ("total_issues", None),
    ] {
        stmt.expr_as(
            Func::coalesce([count_annotation(group), Expr::val(0).into()]),
            Alias::new(alias),
        );
    }
    for (alias, group) in [
        ("backlog_estimate_points", Some("backlog")),
        ("unstarted_estimate_points", Some("unstarted")),
        ("started_estimate_points", Some("started")),
        ("cancelled_estimate_points", Some("cancelled")),
        ("completed_estimate_points", Some("completed")),
        ("total_estimate_points", None),
    ] {
        stmt.expr_as(
            Func::coalesce([estimate_annotation(group), Expr::val(0.0).into()]),
            Alias::new(alias),
        );
    }
    stmt.expr_as(
        member_ids_annotation(member_deleted_guard),
        Alias::new("member_ids"),
    )
    .from_as(modules::Entity, Alias::new("m"))
    .join_as(
        JoinType::InnerJoin,
        workspaces::Entity,
        Alias::new("w"),
        mcol("m", modules::Column::WorkspaceId).equals(mref("w", workspaces::Column::Id)),
    )
    .and_where(mcol("m", modules::Column::ProjectId).eq(*project_id))
    .and_where(mcol("w", workspaces::Column::Slug).eq(slug))
    .and_where(mcol("m", modules::Column::DeletedAt).is_null())
    .group_by_col(mref("m", modules::Column::Id))
    .order_by(Alias::new("is_favorite"), Order::Desc)
    .order_by(mref("m", modules::Column::CreatedAt), Order::Desc);
    if archived_only {
        stmt.and_where(mcol("m", modules::Column::ArchivedAt).is_not_null());
    } else if archived_null {
        stmt.and_where(mcol("m", modules::Column::ArchivedAt).is_null());
    }
    if let Some(id) = module_id {
        stmt.and_where(mcol("m", modules::Column::Id).eq(*id));
    }
    stmt
}

/// Load the web annotated module rows: live modules (or archived) ordered
/// favorite-first then newest, with the live member-id guard.
pub async fn load_web_module_list(
    pool: &PgPool,
    slug: &str,
    project_id: Uuid,
    user_id: Uuid,
    scope: ModuleListScope,
) -> Result<Vec<ModuleListRow>, Error> {
    let db = pidash_db::pool::sea_orm_connection(pool);
    let archived = matches!(scope, ModuleListScope::Archived);
    let stmt =
        web_module_rows_statement(slug, &project_id, &user_id, None, !archived, archived, true);
    let rows = db
        .query_all(DbBackend::Postgres.build(&stmt))
        .await
        .map_err(|error| DbError::from_orm("load-web-module-list", error))?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let data = WebModuleRowData::from_query_result(&row, "")
            .map_err(|error| DbError::from_orm("load-web-module-list", error))?;
        out.push(data.into_row());
    }
    Ok(out)
}

/// Load the v1 module rows: base columns plus the shared count
/// annotations over the tenant scope, ordered `-created_at`.
pub async fn load_v1_module_list(
    pool: &PgPool,
    slug: &str,
    project_id: Uuid,
    scope: ModuleListScope,
) -> Result<Vec<ModuleListRow>, Error> {
    let db = pidash_db::pool::sea_orm_connection(pool);
    let tenant = TenantScope { slug, project_id };
    let archived = match scope {
        ModuleListScope::Live => ArchivedFilter::Live,
        ModuleListScope::Archived => ArchivedFilter::Archived,
    };
    let stmt = v1_module_list_query(&OrderBy::default_module(), archived, &tenant);
    let rows = db
        .query_all(DbBackend::Postgres.build(&stmt))
        .await
        .map_err(|error| DbError::from_orm("load-v1-module-list", error))?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let data = V1ModuleRowData::from_query_result(&row, "")
            .map_err(|error| DbError::from_orm("load-v1-module-list", error))?;
        out.push(data.into_row());
    }
    Ok(out)
}

/// The v1 member ids of one module: `module_members` joined to users in
/// `users.created_at DESC` order, including soft-deleted bridge rows.
pub async fn load_v1_module_members(pool: &PgPool, module_id: Uuid) -> Result<Vec<Uuid>, Error> {
    let db = pidash_db::pool::sea_orm_connection(pool);
    module_members::Entity::find()
        .select_only()
        .column(module_members::Column::MemberId)
        .join(
            JoinType::InnerJoin,
            module_members::Entity::belongs_to(users::Entity)
                .from(module_members::Column::MemberId)
                .to(users::Column::Id)
                .into(),
        )
        .filter(module_members::Column::ModuleId.eq(module_id))
        .order_by_desc(users::Column::CreatedAt)
        .into_tuple()
        .all(&db)
        .await
        .map_err(|error| DbError::from_orm("load-v1-module-members", error).into())
}

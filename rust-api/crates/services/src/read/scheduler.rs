//! Scheduler read loaders: the shared queries the web scheduler list, the
//! v1 workspace list and their operations read.
//!
//! Each function keeps the SQL semantics of the handler copies it replaces:
//! live schedulers ordered by name, the workspace list's visible bindings
//! (soft-delete scope, `select_related` legs, active project membership,
//! non-archived projects) and the workspace-lite row the v1 `expand=workspace`
//! renders.

use std::collections::HashMap;

use chrono::{DateTime, Utc};
use sea_orm::sea_query::{Condition, Expr, Query as SeaQuery};
use sea_orm::{
    ColumnTrait, EntityTrait, FromQueryResult, JoinType, PaginatorTrait, QueryFilter, QueryOrder,
    QuerySelect, RelationTrait,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::PgPool;
use uuid::Uuid;

use pidash_db::entity::{
    agent_run, agent_run_tool_call, issue_comments, issues, pod, project_members, projects, runner,
    scheduler_bindings, schedulers, workspaces,
};
use pidash_db::runner_runs::{AgentRun, AgentRunToolCall};
use pidash_db::tasks_ticker::models::{scheduler, scheduler_binding};
use pidash_types::agent_runs::AgentExecutorKind;
use pidash_types::runner_runs::{AgentRunStatus, ToolCallStatus};

use crate::runner_enroll::serializers::shapes::PodMiniRow;
use crate::runner_runs::shape::SchedulerBindingDetailRow;

use super::{DbError, Error};

/// One `schedulers` row: the columns the scheduler serializers render.
#[derive(Debug, Clone, PartialEq, FromQueryResult)]
pub struct SchedulerRow {
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub id: Uuid,
    pub workspace_id: Uuid,
    pub slug: String,
    pub name: String,
    pub description: String,
    pub prompt: String,
    pub source: String,
    pub is_enabled: bool,
    pub color: String,
}

/// One binding row with its `select_related("scheduler", "last_run", "pod")`
/// legs: the columns the binding serializer renders.
#[derive(Debug, Clone, PartialEq, FromQueryResult)]
pub struct BindingRow {
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub id: Uuid,
    pub workspace_id: Uuid,
    pub project_id: Uuid,
    pub scheduler_id: Uuid,
    pub dtstart: DateTime<Utc>,
    pub tzid: String,
    pub rrule: String,
    pub rdates: Value,
    pub exdates: Value,
    pub extra_context: String,
    pub enabled: bool,
    pub outcome_mode: String,
    pub next_run_at: Option<DateTime<Utc>>,
    pub last_run_id: Option<Uuid>,
    pub last_error: String,
    pub pod_id: Option<Uuid>,
    pub scheduler_slug: String,
    pub scheduler_name: String,
    pub pod_name: Option<String>,
    pub last_run_status: Option<String>,
    pub last_run_started_at: Option<DateTime<Utc>>,
    pub last_run_ended_at: Option<DateTime<Utc>>,
}

/// The workspace-lite row (`WorkspaceLiteSerializer`): name and slug, with
/// the id supplied by the caller's grant.
#[derive(Debug, Clone, PartialEq, Eq, FromQueryResult)]
pub struct WorkspaceLiteRow {
    pub name: String,
    pub slug: String,
}

/// One `pod` row as selected by the web binding list (F36-06 columns;
/// table-level read — the Pod model port belongs elsewhere). Field names
/// match the columns exactly.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PodRow {
    pub id: Uuid,
    pub workspace_id: Uuid,
    pub project_id: Uuid,
    pub name: String,
    pub description: String,
    pub created_by_id: Option<Uuid>,
    pub is_default: bool,
    pub deleted_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// One `agent_run` row as selected by the web binding list (F36-06
/// columns; table-level read — the AgentRun model port belongs to
/// dispatch, not this module). Field names match the columns exactly.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentRunRow {
    pub id: Uuid,
    pub workspace_id: Uuid,
    pub owner_id: Option<Uuid>,
    pub created_by_id: Uuid,
    pub pod_id: Uuid,
    pub runner_id: Option<Uuid>,
    pub pinned_runner_id: Option<Uuid>,
    pub work_item_id: Option<Uuid>,
    pub scheduler_binding_id: Option<Uuid>,
    pub parent_run_id: Option<Uuid>,
    pub status: String,
    pub executor_kind: String,
    pub dispatch_attempts: i32,
    pub cancel_requested_at: Option<DateTime<Utc>>,
    pub cancel_reason: String,
    pub tool_plan: Value,
    pub terminal_hooks_applied_at: Option<DateTime<Utc>>,
    pub terminal_capacity_released_at: Option<DateTime<Utc>>,
    pub prompt: String,
    pub trigger: String,
    pub prompt_manifest: Option<Value>,
    pub phase_kind: String,
    pub work_type: String,
    pub run_config: Value,
    pub required_capabilities: Value,
    pub thread_id: String,
    pub agent_metadata: Value,
    pub lease_expires_at: Option<DateTime<Utc>>,
    pub done_payload: Option<Value>,
    pub error_details: Value,
    pub refusal_category: String,
    pub llm_model: String,
    pub usage: Value,
    pub input_tokens: Option<i64>,
    pub output_tokens: Option<i64>,
    pub total_tokens: Option<i64>,
    pub created_at: DateTime<Utc>,
    pub assigned_at: Option<DateTime<Utc>>,
    pub started_at: Option<DateTime<Utc>>,
    pub ended_at: Option<DateTime<Utc>>,
}

/// One joined web binding-list row: the reused
/// [`scheduler_binding::SchedulerBinding`] plus its INNER-joined
/// [`scheduler::Scheduler`] and the LEFT-joined last run / pod (each
/// `None` exactly when its FK is NULL — every joined column is NULL
/// then).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BindingListRow {
    /// The binding columns, in fixture SELECT order.
    pub binding: scheduler_binding::SchedulerBinding,
    /// INNER-joined scheduler (non-null FK — always present).
    pub scheduler: scheduler::Scheduler,
    /// LEFT-joined last run (`None` iff `binding.last_run_id` is NULL).
    pub last_run: Option<AgentRunRow>,
    /// LEFT-joined pod (`None` iff `binding.pod_id` is NULL).
    pub pod: Option<PodRow>,
}

/// The `schedulers` columns every read projects.
const SCHEDULER_COLUMNS: [schedulers::Column; 11] = [
    schedulers::Column::CreatedAt,
    schedulers::Column::UpdatedAt,
    schedulers::Column::Id,
    schedulers::Column::WorkspaceId,
    schedulers::Column::Slug,
    schedulers::Column::Name,
    schedulers::Column::Description,
    schedulers::Column::Prompt,
    schedulers::Column::Source,
    schedulers::Column::IsEnabled,
    schedulers::Column::Color,
];

/// The `scheduler_bindings` columns every binding render projects.
const BINDING_COLUMNS: [scheduler_bindings::Column; 18] = [
    scheduler_bindings::Column::CreatedAt,
    scheduler_bindings::Column::UpdatedAt,
    scheduler_bindings::Column::Id,
    scheduler_bindings::Column::WorkspaceId,
    scheduler_bindings::Column::ProjectId,
    scheduler_bindings::Column::SchedulerId,
    scheduler_bindings::Column::Dtstart,
    scheduler_bindings::Column::Tzid,
    scheduler_bindings::Column::Rrule,
    scheduler_bindings::Column::Rdates,
    scheduler_bindings::Column::Exdates,
    scheduler_bindings::Column::ExtraContext,
    scheduler_bindings::Column::Enabled,
    scheduler_bindings::Column::OutcomeMode,
    scheduler_bindings::Column::NextRunAt,
    scheduler_bindings::Column::LastRunId,
    scheduler_bindings::Column::LastError,
    scheduler_bindings::Column::PodId,
];

/// The workspace list's scheduler statement: live schedulers of one
/// workspace ordered by name.
pub fn workspace_schedulers_query(workspace_id: Uuid) -> sea_orm::Select<schedulers::Entity> {
    schedulers::Entity::find()
        .select_only()
        .columns(SCHEDULER_COLUMNS)
        .filter(schedulers::Column::DeletedAt.is_null())
        .filter(schedulers::Column::WorkspaceId.eq(workspace_id))
        .order_by_asc(schedulers::Column::Name)
}

/// The binding render select with its `select_related` legs (`scheduler`,
/// `last_run`, `pod`): every output name is unique by construction.
pub fn binding_select() -> sea_orm::Select<scheduler_bindings::Entity> {
    scheduler_bindings::Entity::find()
        .select_only()
        .columns(BINDING_COLUMNS)
        .column_as(
            Expr::col((schedulers::Entity, schedulers::Column::Slug)),
            "scheduler_slug",
        )
        .column_as(
            Expr::col((schedulers::Entity, schedulers::Column::Name)),
            "scheduler_name",
        )
        .column_as(Expr::col((pod::Entity, pod::Column::Name)), "pod_name")
        .column_as(
            Expr::col((agent_run::Entity, agent_run::Column::Status)),
            "last_run_status",
        )
        .column_as(
            Expr::col((agent_run::Entity, agent_run::Column::StartedAt)),
            "last_run_started_at",
        )
        .column_as(
            Expr::col((agent_run::Entity, agent_run::Column::EndedAt)),
            "last_run_ended_at",
        )
        .join(
            JoinType::InnerJoin,
            scheduler_bindings::Relation::Schedulers.def(),
        )
        .join(JoinType::LeftJoin, scheduler_bindings::Relation::Pod.def())
        .join(
            JoinType::LeftJoin,
            scheduler_bindings::Relation::AgentRun.def(),
        )
}

/// The workspace-list visible bindings: live bindings of the given
/// schedulers on non-archived projects where the caller holds an active
/// project membership (the membership span is a plain join, as in the
/// handler query), newest first.
pub fn workspace_bindings_query(
    scheduler_ids: &[Uuid],
    actor_id: Uuid,
) -> sea_orm::Select<scheduler_bindings::Entity> {
    binding_select()
        .join(
            JoinType::InnerJoin,
            scheduler_bindings::Relation::Projects.def(),
        )
        .join(
            JoinType::InnerJoin,
            projects::Entity::belongs_to(project_members::Entity)
                .from(projects::Column::Id)
                .to(project_members::Column::ProjectId)
                .into(),
        )
        .filter(scheduler_bindings::Column::DeletedAt.is_null())
        .filter(scheduler_bindings::Column::SchedulerId.is_in(scheduler_ids.iter().copied()))
        .filter(projects::Column::ArchivedAt.is_null())
        .filter(project_members::Column::MemberId.eq(actor_id))
        .filter(project_members::Column::IsActive.eq(true))
        .order_by_desc(scheduler_bindings::Column::CreatedAt)
}

/// Load the live schedulers of a workspace ordered by name.
pub async fn load_workspace_schedulers(
    pool: &PgPool,
    workspace_id: Uuid,
) -> Result<Vec<SchedulerRow>, Error> {
    let db = pidash_db::pool::sea_orm_connection(pool);
    Ok(workspace_schedulers_query(workspace_id)
        .into_model::<SchedulerRow>()
        .all(&db)
        .await
        .map_err(|error| DbError::from_orm("schedulers-list", error))?)
}

/// Load the caller-visible workspace bindings for the given schedulers,
/// newest first. An empty scheduler set reads no bindings rows.
pub async fn load_visible_workspace_bindings(
    pool: &PgPool,
    scheduler_ids: &[Uuid],
    actor_id: Uuid,
) -> Result<Vec<BindingRow>, Error> {
    if scheduler_ids.is_empty() {
        return Ok(Vec::new());
    }
    let db = pidash_db::pool::sea_orm_connection(pool);
    Ok(workspace_bindings_query(scheduler_ids, actor_id)
        .into_model::<BindingRow>()
        .all(&db)
        .await
        .map_err(|error| DbError::from_orm("bindings-list", error))?)
}

/// Load the workspace name and slug for the v1 `expand=workspace` value.
pub async fn load_workspace_lite(
    pool: &PgPool,
    workspace_id: Uuid,
) -> Result<Option<WorkspaceLiteRow>, Error> {
    let db = pidash_db::pool::sea_orm_connection(pool);
    workspaces::Entity::find_by_id(workspace_id)
        .select_only()
        .columns([workspaces::Column::Name, workspaces::Column::Slug])
        .into_model::<WorkspaceLiteRow>()
        .one(&db)
        .await
        .map_err(|error| DbError::from_orm("expand-workspace", error))
        .map_err(Error::from)
}

pub fn project_binding_list_query(
    project_id: Uuid,
    slug: &str,
) -> sea_orm::Select<scheduler_bindings::Entity> {
    scheduler_bindings::Entity::find()
        .select_only()
        .columns(binding_row_columns())
        .column_as(schedulers::Column::CreatedAt, "s_created_at")
        .column_as(schedulers::Column::UpdatedAt, "s_updated_at")
        .column_as(schedulers::Column::CreatedById, "s_created_by_id")
        .column_as(schedulers::Column::UpdatedById, "s_updated_by_id")
        .column_as(schedulers::Column::DeletedAt, "s_deleted_at")
        .column_as(schedulers::Column::Id, "s_id")
        .column_as(schedulers::Column::WorkspaceId, "s_workspace_id")
        .column_as(schedulers::Column::Slug, "s_slug")
        .column_as(schedulers::Column::Name, "s_name")
        .column_as(schedulers::Column::Description, "s_description")
        .column_as(schedulers::Column::Prompt, "s_prompt")
        .column_as(schedulers::Column::Source, "s_source")
        .column_as(schedulers::Column::IsEnabled, "s_is_enabled")
        .column_as(schedulers::Column::Color, "s_color")
        .column_as(agent_run::Column::Id, "r_id")
        .column_as(agent_run::Column::WorkspaceId, "r_workspace_id")
        .column_as(agent_run::Column::OwnerId, "r_owner_id")
        .column_as(agent_run::Column::CreatedById, "r_created_by_id")
        .column_as(agent_run::Column::PodId, "r_pod_id")
        .column_as(agent_run::Column::RunnerId, "r_runner_id")
        .column_as(agent_run::Column::PinnedRunnerId, "r_pinned_runner_id")
        .column_as(agent_run::Column::WorkItemId, "r_work_item_id")
        .column_as(
            agent_run::Column::SchedulerBindingId,
            "r_scheduler_binding_id",
        )
        .column_as(agent_run::Column::ParentRunId, "r_parent_run_id")
        .column_as(agent_run::Column::Status, "r_status")
        .column_as(agent_run::Column::ExecutorKind, "r_executor_kind")
        .column_as(agent_run::Column::DispatchAttempts, "r_dispatch_attempts")
        .column_as(
            agent_run::Column::CancelRequestedAt,
            "r_cancel_requested_at",
        )
        .column_as(agent_run::Column::CancelReason, "r_cancel_reason")
        .column_as(agent_run::Column::ToolPlan, "r_tool_plan")
        .column_as(
            agent_run::Column::TerminalHooksAppliedAt,
            "r_terminal_hooks_applied_at",
        )
        .column_as(
            agent_run::Column::TerminalCapacityReleasedAt,
            "r_terminal_capacity_released_at",
        )
        .column_as(agent_run::Column::Prompt, "r_prompt")
        .column_as(agent_run::Column::Trigger, "r_trigger")
        .column_as(agent_run::Column::PromptManifest, "r_prompt_manifest")
        .column_as(agent_run::Column::PhaseKind, "r_phase_kind")
        .column_as(agent_run::Column::WorkType, "r_work_type")
        .column_as(agent_run::Column::RunConfig, "r_run_config")
        .column_as(
            agent_run::Column::RequiredCapabilities,
            "r_required_capabilities",
        )
        .column_as(agent_run::Column::ThreadId, "r_thread_id")
        .column_as(agent_run::Column::AgentMetadata, "r_agent_metadata")
        .column_as(agent_run::Column::LeaseExpiresAt, "r_lease_expires_at")
        .column_as(agent_run::Column::DonePayload, "r_done_payload")
        .column_as(agent_run::Column::ErrorDetails, "r_error_details")
        .column_as(agent_run::Column::RefusalCategory, "r_refusal_category")
        .column_as(agent_run::Column::LlmModel, "r_llm_model")
        .column_as(agent_run::Column::Usage, "r_usage")
        .column_as(agent_run::Column::InputTokens, "r_input_tokens")
        .column_as(agent_run::Column::OutputTokens, "r_output_tokens")
        .column_as(agent_run::Column::TotalTokens, "r_total_tokens")
        .column_as(agent_run::Column::CreatedAt, "r_created_at")
        .column_as(agent_run::Column::AssignedAt, "r_assigned_at")
        .column_as(agent_run::Column::StartedAt, "r_started_at")
        .column_as(agent_run::Column::EndedAt, "r_ended_at")
        .column_as(pod::Column::Id, "p_id")
        .column_as(pod::Column::WorkspaceId, "p_workspace_id")
        .column_as(pod::Column::ProjectId, "p_project_id")
        .column_as(pod::Column::Name, "p_name")
        .column_as(pod::Column::Description, "p_description")
        .column_as(pod::Column::CreatedById, "p_created_by_id")
        .column_as(pod::Column::IsDefault, "p_is_default")
        .column_as(pod::Column::DeletedAt, "p_deleted_at")
        .column_as(pod::Column::CreatedAt, "p_created_at")
        .column_as(pod::Column::UpdatedAt, "p_updated_at")
        .join(
            JoinType::InnerJoin,
            scheduler_bindings::Relation::Workspaces.def(),
        )
        .join(
            JoinType::InnerJoin,
            scheduler_bindings::Relation::Schedulers.def(),
        )
        .join(
            JoinType::LeftJoin,
            scheduler_bindings::Relation::AgentRun.def(),
        )
        .join(JoinType::LeftJoin, scheduler_bindings::Relation::Pod.def())
        .filter(scheduler_bindings::Column::DeletedAt.is_null())
        .filter(scheduler_bindings::Column::ProjectId.eq(project_id))
        .filter(workspaces::Column::Slug.eq(slug))
        .order_by_desc(scheduler_bindings::Column::CreatedAt)
}

/// The 22 `scheduler_bindings` columns every binding read projects, in
/// the old SQL's SELECT order (decode is by name, so order is cosmetic).
fn binding_row_columns() -> [scheduler_bindings::Column; 22] {
    use scheduler_bindings::Column;
    [
        Column::CreatedAt,
        Column::UpdatedAt,
        Column::CreatedById,
        Column::UpdatedById,
        Column::DeletedAt,
        Column::Id,
        Column::WorkspaceId,
        Column::ProjectId,
        Column::SchedulerId,
        Column::Dtstart,
        Column::Tzid,
        Column::Rrule,
        Column::Rdates,
        Column::Exdates,
        Column::ExtraContext,
        Column::Enabled,
        Column::OutcomeMode,
        Column::NextRunAt,
        Column::LastRunId,
        Column::LastError,
        Column::ActorId,
        Column::PodId,
    ]
}

/// One BR1 list row decoded by name: the binding columns plain, the
/// joined columns aliased (`s_`/`r_`/`p_` — every output name is unique
/// by construction, so no joined column can overwrite another's; the
/// old positional layout's `#2850` class cannot recur). `last_run` /
/// `pod` stay `Some` exactly when their joined `id` is non-NULL — the
/// LEFT-join miss carries all-NULL legs.
#[derive(Debug, Clone, FromQueryResult)]
struct BindingListDecoded {
    created_at: sea_orm::prelude::DateTimeWithTimeZone,
    updated_at: sea_orm::prelude::DateTimeWithTimeZone,
    created_by_id: Option<uuid::Uuid>,
    updated_by_id: Option<uuid::Uuid>,
    deleted_at: Option<sea_orm::prelude::DateTimeWithTimeZone>,
    id: uuid::Uuid,
    workspace_id: Option<uuid::Uuid>,
    project_id: Option<uuid::Uuid>,
    scheduler_id: uuid::Uuid,
    dtstart: sea_orm::prelude::DateTimeWithTimeZone,
    tzid: String,
    rrule: String,
    rdates: serde_json::Value,
    exdates: serde_json::Value,
    extra_context: String,
    enabled: bool,
    outcome_mode: String,
    next_run_at: Option<sea_orm::prelude::DateTimeWithTimeZone>,
    last_run_id: Option<uuid::Uuid>,
    last_error: String,
    actor_id: Option<uuid::Uuid>,
    pod_id: Option<uuid::Uuid>,
    s_created_at: sea_orm::prelude::DateTimeWithTimeZone,
    s_updated_at: sea_orm::prelude::DateTimeWithTimeZone,
    s_created_by_id: Option<uuid::Uuid>,
    s_updated_by_id: Option<uuid::Uuid>,
    s_deleted_at: Option<sea_orm::prelude::DateTimeWithTimeZone>,
    s_id: uuid::Uuid,
    s_workspace_id: uuid::Uuid,
    s_slug: String,
    s_name: String,
    s_description: String,
    s_prompt: String,
    s_source: String,
    s_is_enabled: bool,
    s_color: String,
    r_id: Option<uuid::Uuid>,
    r_workspace_id: Option<uuid::Uuid>,
    r_owner_id: Option<uuid::Uuid>,
    r_created_by_id: Option<uuid::Uuid>,
    r_pod_id: Option<uuid::Uuid>,
    r_runner_id: Option<uuid::Uuid>,
    r_pinned_runner_id: Option<uuid::Uuid>,
    r_work_item_id: Option<uuid::Uuid>,
    r_scheduler_binding_id: Option<uuid::Uuid>,
    r_parent_run_id: Option<uuid::Uuid>,
    r_status: Option<String>,
    r_executor_kind: Option<String>,
    r_dispatch_attempts: Option<i32>,
    r_cancel_requested_at: Option<sea_orm::prelude::DateTimeWithTimeZone>,
    r_cancel_reason: Option<String>,
    r_tool_plan: Option<serde_json::Value>,
    r_terminal_hooks_applied_at: Option<sea_orm::prelude::DateTimeWithTimeZone>,
    r_terminal_capacity_released_at: Option<sea_orm::prelude::DateTimeWithTimeZone>,
    r_prompt: Option<String>,
    r_trigger: Option<String>,
    r_prompt_manifest: Option<serde_json::Value>,
    r_phase_kind: Option<String>,
    r_work_type: Option<String>,
    r_run_config: Option<serde_json::Value>,
    r_required_capabilities: Option<serde_json::Value>,
    r_thread_id: Option<String>,
    r_agent_metadata: Option<serde_json::Value>,
    r_lease_expires_at: Option<sea_orm::prelude::DateTimeWithTimeZone>,
    r_done_payload: Option<serde_json::Value>,
    r_error_details: Option<serde_json::Value>,
    r_refusal_category: Option<String>,
    r_llm_model: Option<String>,
    r_usage: Option<serde_json::Value>,
    r_input_tokens: Option<i64>,
    r_output_tokens: Option<i64>,
    r_total_tokens: Option<i64>,
    r_created_at: Option<sea_orm::prelude::DateTimeWithTimeZone>,
    r_assigned_at: Option<sea_orm::prelude::DateTimeWithTimeZone>,
    r_started_at: Option<sea_orm::prelude::DateTimeWithTimeZone>,
    r_ended_at: Option<sea_orm::prelude::DateTimeWithTimeZone>,
    p_id: Option<uuid::Uuid>,
    p_workspace_id: Option<uuid::Uuid>,
    p_project_id: Option<uuid::Uuid>,
    p_name: Option<String>,
    p_description: Option<String>,
    p_created_by_id: Option<uuid::Uuid>,
    p_is_default: Option<bool>,
    p_deleted_at: Option<sea_orm::prelude::DateTimeWithTimeZone>,
    p_created_at: Option<sea_orm::prelude::DateTimeWithTimeZone>,
    p_updated_at: Option<sea_orm::prelude::DateTimeWithTimeZone>,
}

impl BindingListDecoded {
    fn into_row(self) -> Result<BindingListRow, Error> {
        let Self {
            r_id,
            r_workspace_id,
            r_owner_id,
            r_created_by_id,
            r_pod_id,
            r_runner_id,
            r_pinned_runner_id,
            r_work_item_id,
            r_scheduler_binding_id,
            r_parent_run_id,
            r_status,
            r_executor_kind,
            r_dispatch_attempts,
            r_cancel_requested_at,
            r_cancel_reason,
            r_tool_plan,
            r_terminal_hooks_applied_at,
            r_terminal_capacity_released_at,
            r_prompt,
            r_trigger,
            r_prompt_manifest,
            r_phase_kind,
            r_work_type,
            r_run_config,
            r_required_capabilities,
            r_thread_id,
            r_agent_metadata,
            r_lease_expires_at,
            r_done_payload,
            r_error_details,
            r_refusal_category,
            r_llm_model,
            r_usage,
            r_input_tokens,
            r_output_tokens,
            r_total_tokens,
            r_created_at,
            r_assigned_at,
            r_started_at,
            r_ended_at,
            p_id,
            p_workspace_id,
            p_project_id,
            p_name,
            p_description,
            p_created_by_id,
            p_is_default,
            p_deleted_at,
            p_created_at,
            p_updated_at,
            ..
        } = self;
        let binding = scheduler_binding::SchedulerBinding {
            created_at: self.created_at.with_timezone(&Utc),
            updated_at: self.updated_at.with_timezone(&Utc),
            created_by_id: self.created_by_id,
            updated_by_id: self.updated_by_id,
            deleted_at: self.deleted_at.map(|stamp| stamp.with_timezone(&Utc)),
            id: self.id,
            workspace_id: self
                .workspace_id
                .ok_or(Error::Failed("binding-list-decode"))?,
            project_id: self.project_id,
            scheduler_id: self.scheduler_id,
            dtstart: self.dtstart.with_timezone(&Utc),
            tzid: self.tzid,
            rrule: self.rrule,
            rdates: self.rdates,
            exdates: self.exdates,
            extra_context: self.extra_context,
            enabled: self.enabled,
            outcome_mode: self.outcome_mode,
            next_run_at: self.next_run_at.map(|stamp| stamp.with_timezone(&Utc)),
            last_run_id: self.last_run_id,
            last_error: self.last_error,
            actor_id: self.actor_id,
            pod_id: self.pod_id,
        };
        let scheduler = scheduler::Scheduler {
            created_at: self.s_created_at.with_timezone(&Utc),
            updated_at: self.s_updated_at.with_timezone(&Utc),
            created_by_id: self.s_created_by_id,
            updated_by_id: self.s_updated_by_id,
            deleted_at: self.s_deleted_at.map(|stamp| stamp.with_timezone(&Utc)),
            id: self.s_id,
            workspace_id: self.s_workspace_id,
            slug: self.s_slug,
            name: self.s_name,
            description: self.s_description,
            prompt: self.s_prompt,
            source: self.s_source,
            is_enabled: self.s_is_enabled,
            color: self.s_color,
        };
        let last_run = match r_id {
            Some(_) => Some(AgentRunRow {
                id: r_id.ok_or(Error::Failed("binding-list-decode"))?,
                workspace_id: r_workspace_id.ok_or(Error::Failed("binding-list-decode"))?,
                owner_id: r_owner_id,
                created_by_id: r_created_by_id.ok_or(Error::Failed("binding-list-decode"))?,
                pod_id: r_pod_id.ok_or(Error::Failed("binding-list-decode"))?,
                runner_id: r_runner_id,
                pinned_runner_id: r_pinned_runner_id,
                work_item_id: r_work_item_id,
                scheduler_binding_id: r_scheduler_binding_id,
                parent_run_id: r_parent_run_id,
                status: r_status.ok_or(Error::Failed("binding-list-decode"))?,
                executor_kind: r_executor_kind.ok_or(Error::Failed("binding-list-decode"))?,
                dispatch_attempts: r_dispatch_attempts
                    .ok_or(Error::Failed("binding-list-decode"))?,
                cancel_requested_at: r_cancel_requested_at.map(|stamp| stamp.with_timezone(&Utc)),
                cancel_reason: r_cancel_reason.ok_or(Error::Failed("binding-list-decode"))?,
                tool_plan: r_tool_plan.ok_or(Error::Failed("binding-list-decode"))?,
                terminal_hooks_applied_at: r_terminal_hooks_applied_at
                    .map(|stamp| stamp.with_timezone(&Utc)),
                terminal_capacity_released_at: r_terminal_capacity_released_at
                    .map(|stamp| stamp.with_timezone(&Utc)),
                prompt: r_prompt.ok_or(Error::Failed("binding-list-decode"))?,
                trigger: r_trigger.ok_or(Error::Failed("binding-list-decode"))?,
                prompt_manifest: r_prompt_manifest,
                phase_kind: r_phase_kind.ok_or(Error::Failed("binding-list-decode"))?,
                work_type: r_work_type.ok_or(Error::Failed("binding-list-decode"))?,
                run_config: r_run_config.ok_or(Error::Failed("binding-list-decode"))?,
                required_capabilities: r_required_capabilities
                    .ok_or(Error::Failed("binding-list-decode"))?,
                thread_id: r_thread_id.ok_or(Error::Failed("binding-list-decode"))?,
                agent_metadata: r_agent_metadata.ok_or(Error::Failed("binding-list-decode"))?,
                lease_expires_at: r_lease_expires_at.map(|stamp| stamp.with_timezone(&Utc)),
                done_payload: r_done_payload,
                error_details: r_error_details.ok_or(Error::Failed("binding-list-decode"))?,
                refusal_category: r_refusal_category.ok_or(Error::Failed("binding-list-decode"))?,
                llm_model: r_llm_model.ok_or(Error::Failed("binding-list-decode"))?,
                usage: r_usage.ok_or(Error::Failed("binding-list-decode"))?,
                input_tokens: r_input_tokens,
                output_tokens: r_output_tokens,
                total_tokens: r_total_tokens,
                created_at: r_created_at
                    .ok_or(Error::Failed("binding-list-decode"))?
                    .with_timezone(&Utc),
                assigned_at: r_assigned_at.map(|stamp| stamp.with_timezone(&Utc)),
                started_at: r_started_at.map(|stamp| stamp.with_timezone(&Utc)),
                ended_at: r_ended_at.map(|stamp| stamp.with_timezone(&Utc)),
            }),
            None => None,
        };
        let pod = match p_id {
            Some(_) => Some(PodRow {
                id: p_id.ok_or(Error::Failed("binding-list-decode"))?,
                workspace_id: p_workspace_id.ok_or(Error::Failed("binding-list-decode"))?,
                project_id: p_project_id.ok_or(Error::Failed("binding-list-decode"))?,
                name: p_name.ok_or(Error::Failed("binding-list-decode"))?,
                description: p_description.ok_or(Error::Failed("binding-list-decode"))?,
                created_by_id: p_created_by_id,
                is_default: p_is_default.ok_or(Error::Failed("binding-list-decode"))?,
                deleted_at: p_deleted_at.map(|stamp| stamp.with_timezone(&Utc)),
                created_at: p_created_at
                    .ok_or(Error::Failed("binding-list-decode"))?
                    .with_timezone(&Utc),
                updated_at: p_updated_at
                    .ok_or(Error::Failed("binding-list-decode"))?
                    .with_timezone(&Utc),
            }),
            None => None,
        };
        Ok(BindingListRow {
            binding,
            scheduler,
            last_run,
            pod,
        })
    }
}

/// The project scheduler-list statement: live schedulers installed on
/// `project_id` in the workspace `slug`, ordered by name. The `EXISTS`
/// leg requires a live binding on the project (no archived-project
/// filter, matching the existing frontend behaviour).
pub fn project_schedulers_query(
    slug: &str,
    project_id: Uuid,
) -> sea_orm::Select<schedulers::Entity> {
    schedulers::Entity::find()
        .select_only()
        .columns(SCHEDULER_COLUMNS)
        .join(JoinType::InnerJoin, schedulers::Relation::Workspaces.def())
        .filter(schedulers::Column::DeletedAt.is_null())
        .filter(workspaces::Column::Slug.eq(slug.to_owned()))
        .filter(binding_exists(project_id))
        .order_by_asc(schedulers::Column::Name)
}

/// The `EXISTS` leg: a live binding of this scheduler on the project.
fn binding_exists(project_id: Uuid) -> sea_orm::sea_query::SimpleExpr {
    let mut sub = SeaQuery::select();
    sub.expr(Expr::val(1))
        .from(scheduler_bindings::Entity)
        .and_where(
            Expr::col((
                scheduler_bindings::Entity,
                scheduler_bindings::Column::SchedulerId,
            ))
            .equals((schedulers::Entity, schedulers::Column::Id)),
        )
        .and_where(scheduler_bindings::Column::ProjectId.eq(project_id))
        .and_where(scheduler_bindings::Column::DeletedAt.is_null());
    Expr::exists(sub.to_owned())
}

/// The project binding-list statement: live bindings of the given
/// schedulers on the project, newest first (no archived-project filter).
pub fn project_bindings_query(
    scheduler_ids: &[Uuid],
    project_id: Uuid,
) -> sea_orm::Select<scheduler_bindings::Entity> {
    binding_select()
        .filter(scheduler_bindings::Column::DeletedAt.is_null())
        .filter(scheduler_bindings::Column::SchedulerId.is_in(scheduler_ids.iter().copied()))
        .filter(scheduler_bindings::Column::ProjectId.eq(project_id))
        .order_by_desc(scheduler_bindings::Column::CreatedAt)
}

/// Load the live schedulers installed on a project, ordered by name.
pub async fn load_project_schedulers(
    pool: &PgPool,
    slug: &str,
    project_id: Uuid,
) -> Result<Vec<SchedulerRow>, Error> {
    let db = pidash_db::pool::sea_orm_connection(pool);
    Ok(project_schedulers_query(slug, project_id)
        .into_model::<SchedulerRow>()
        .all(&db)
        .await
        .map_err(|error| DbError::from_orm("schedulers-list", error))?)
}

/// Load the project bindings of the given schedulers, newest first. An
/// empty scheduler set reads no binding rows.
pub async fn load_project_bindings(
    pool: &PgPool,
    scheduler_ids: &[Uuid],
    project_id: Uuid,
) -> Result<Vec<BindingRow>, Error> {
    if scheduler_ids.is_empty() {
        return Ok(Vec::new());
    }
    let db = pidash_db::pool::sea_orm_connection(pool);
    Ok(project_bindings_query(scheduler_ids, project_id)
        .into_model::<BindingRow>()
        .all(&db)
        .await
        .map_err(|error| DbError::from_orm("bindings-list", error))?)
}

/// Load the web project binding list: live bindings of the project with
/// their scheduler, last run and pod legs, newest first.
pub async fn load_project_binding_list(
    pool: &PgPool,
    project_id: Uuid,
    slug: &str,
) -> Result<Vec<BindingListRow>, Error> {
    let db = pidash_db::pool::sea_orm_connection(pool);
    let rows: Vec<BindingListDecoded> = project_binding_list_query(project_id, slug)
        .into_model::<BindingListDecoded>()
        .all(&db)
        .await
        .map_err(|error| DbError::from_orm("bindings-list", error))?;
    rows.into_iter().map(BindingListDecoded::into_row).collect()
}

/// One list page row: the full run image plus the pod-mini columns.
#[derive(Debug, Clone, PartialEq, FromQueryResult)]
pub struct SchedulerRunPageRow {
    #[sea_orm(nested)]
    pub run: agent_run::Model,
    pub mini_id: Uuid,
    pub mini_name: String,
    pub mini_is_default: bool,
    pub mini_project_id: Uuid,
    pub mini_project_identifier: String,
}

/// Pod-mini strings backing one [`PodMiniRow`]: UUIDs render to owned
/// text first (the L3 view borrows `&str`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PodMiniStrings {
    pub id: String,
    pub name: String,
    pub is_default: bool,
    pub project: String,
    pub project_identifier: String,
}

impl PodMiniStrings {
    /// Borrow as the L3 pod-mini shape row.
    pub fn as_row(&self) -> PodMiniRow<'_> {
        PodMiniRow {
            id: &self.id,
            name: &self.name,
            is_default: self.is_default,
            project: &self.project,
            project_identifier: &self.project_identifier,
        }
    }
}

/// Binding-detail strings backing one [`SchedulerBindingDetailRow`]:
/// UUIDs render to owned text first (the L3 view borrows `&str`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SchedulerBindingStrings {
    pub id: String,
    pub scheduler_name: String,
    pub scheduler_slug: String,
    pub project_id: Option<String>,
}

impl SchedulerBindingStrings {
    /// Borrow as the L3 binding-detail shape row.
    pub fn as_row(&self) -> SchedulerBindingDetailRow<'_> {
        SchedulerBindingDetailRow {
            id: &self.id,
            scheduler_name: &self.scheduler_name,
            scheduler_slug: &self.scheduler_slug,
            project_id: self.project_id.as_deref(),
        }
    }
}

/// The raw row behind [`SchedulerBindingStrings`].
#[derive(Debug, Clone, PartialEq, FromQueryResult)]
pub struct BindingDetailDbRow {
    pub id: Uuid,
    pub scheduler_name: String,
    pub scheduler_slug: String,
    pub project_id: Option<Uuid>,
}

/// A model column outside its enum domain (the handler's 500 branch).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunDecodeError {
    pub column: &'static str,
    pub value: String,
}

/// Decode the L2 run image from an `agent_run` model: the choice
/// columns parse to their enums, the trigger rides through raw, and the
/// datetimes come back as UTC.
pub fn agent_run_from_model(model: agent_run::Model) -> Result<AgentRun, RunDecodeError> {
    let status = AgentRunStatus::from_value(&model.status).ok_or_else(|| RunDecodeError {
        column: "status",
        value: model.status.clone(),
    })?;
    let executor_kind =
        AgentExecutorKind::from_value(&model.executor_kind).ok_or_else(|| RunDecodeError {
            column: "executor_kind",
            value: model.executor_kind.clone(),
        })?;
    let utc = |at: sea_orm::prelude::DateTimeWithTimeZone| at.with_timezone(&Utc);
    Ok(AgentRun {
        id: model.id,
        workspace_id: model.workspace_id,
        owner_id: model.owner_id,
        created_by_id: model.created_by_id,
        pod_id: model.pod_id,
        runner_id: model.runner_id,
        pinned_runner_id: model.pinned_runner_id,
        pin_kind: model.pin_kind,
        work_item_id: model.work_item_id,
        scheduler_binding_id: model.scheduler_binding_id,
        parent_run_id: model.parent_run_id,
        status,
        executor_kind,
        dispatch_attempts: model.dispatch_attempts,
        cancel_requested_at: model.cancel_requested_at.map(utc),
        cancel_reason: model.cancel_reason,
        tool_plan: model.tool_plan,
        terminal_hooks_applied_at: model.terminal_hooks_applied_at.map(utc),
        terminal_capacity_released_at: model.terminal_capacity_released_at.map(utc),
        prompt: model.prompt,
        // The trigger rides through unparsed: Django's `TextChoices`
        // are choices-only (no DB check), so the stored value may sit
        // outside the trigger enum (runner migration 0029) and every
        // read path must tolerate it.
        trigger: model.trigger,
        prompt_manifest: model.prompt_manifest,
        phase_kind: model.phase_kind,
        work_type: model.work_type,
        run_config: model.run_config,
        required_capabilities: model.required_capabilities,
        thread_id: model.thread_id,
        agent_metadata: model.agent_metadata,
        lease_expires_at: model.lease_expires_at.map(utc),
        done_payload: model.done_payload,
        error_details: model.error_details,
        // The generated column `COALESCE`s to `""`: never NULL on the
        // real table.
        refusal_category: model.refusal_category.unwrap_or_default(),
        failure_reason: model.failure_reason,
        llm_model: model.llm_model,
        usage: model.usage,
        input_tokens: model.input_tokens,
        output_tokens: model.output_tokens,
        total_tokens: model.total_tokens,
        created_at: utc(model.created_at),
        assigned_at: model.assigned_at.map(utc),
        started_at: model.started_at.map(utc),
        ended_at: model.ended_at.map(utc),
        assignment_token: model.assignment_token,
        assignment_protocol: model.assignment_protocol,
        capacity_wait: model.capacity_wait,
    })
}

/// Decode one L2 tool-call row off its SeaORM model.
pub fn tool_call_from_model(
    model: agent_run_tool_call::Model,
) -> Result<AgentRunToolCall, RunDecodeError> {
    let status = ToolCallStatus::from_value(&model.status).ok_or_else(|| RunDecodeError {
        column: "tool_call.status",
        value: model.status.clone(),
    })?;
    Ok(AgentRunToolCall {
        id: model.id,
        agent_run_id: model.agent_run_id,
        tool_call_id: model.tool_call_id,
        source: model.source,
        server_key: model.server_key,
        tool_name: model.tool_name,
        risk: model.risk,
        status,
        request_fingerprint: model.request_fingerprint,
        result_fingerprint: model.result_fingerprint,
        idempotency_key_hash: model.idempotency_key_hash,
        external_operation_id: model.external_operation_id,
        safe_replay_result: model.safe_replay_result,
        error_code: model.error_code,
        prepared_at: model.prepared_at.with_timezone(&Utc),
        submitted_at: model.submitted_at.map(|at| at.with_timezone(&Utc)),
        completed_at: model.completed_at.map(|at| at.with_timezone(&Utc)),
    })
}

/// The web binding-runs base: this binding's runs passing the
/// private-runner gate (`runner IS NULL OR runner.owner = me OR
/// created_by = me`). The runner leg survives the count.
pub fn binding_runs_base_query(
    binding_id: Uuid,
    user_id: Uuid,
) -> sea_orm::Select<agent_run::Entity> {
    let gate = Condition::any()
        .add(agent_run::Column::RunnerId.is_null())
        .add(runner::Column::OwnerId.eq(user_id))
        .add(agent_run::Column::CreatedById.eq(user_id));
    agent_run::Entity::find()
        .join(JoinType::LeftJoin, agent_run::Relation::Runner.def())
        .filter(agent_run::Column::SchedulerBindingId.eq(binding_id))
        .filter(gate)
}

/// The web binding-runs page: the run image plus the pod-mini columns,
/// newest first, `LIMIT` / `OFFSET`.
pub fn binding_runs_page_query(
    binding_id: Uuid,
    user_id: Uuid,
    limit: u64,
    offset: u64,
) -> sea_orm::Selector<sea_orm::SelectModel<SchedulerRunPageRow>> {
    let pod_relation = agent_run::Entity::belongs_to(pod::Entity)
        .from(agent_run::Column::PodId)
        .to(pod::Column::Id)
        .into();
    binding_runs_base_query(binding_id, user_id)
        .join(JoinType::InnerJoin, pod_relation)
        .join(JoinType::InnerJoin, pod::Relation::Projects.def())
        .column_as(pod::Column::Id, "mini_id")
        .column_as(pod::Column::Name, "mini_name")
        .column_as(pod::Column::IsDefault, "mini_is_default")
        .column_as(pod::Column::ProjectId, "mini_project_id")
        .column_as(projects::Column::Identifier, "mini_project_identifier")
        .order_by_desc(agent_run::Column::CreatedAt)
        .limit(limit)
        .offset(offset)
        .into_model::<SchedulerRunPageRow>()
}

/// One resolved row behind the web binding-runs list.
pub type SchedulerRunPage = (AgentRun, PodMiniStrings);

/// Count this binding's runs passing the private-runner gate.
pub async fn load_binding_runs_count(
    pool: &PgPool,
    binding_id: Uuid,
    user_id: Uuid,
) -> Result<i64, Error> {
    let db = pidash_db::pool::sea_orm_connection(pool);
    let count = binding_runs_base_query(binding_id, user_id)
        .count(&db)
        .await
        .map_err(|error| DbError::from_orm("binding-runs-count", error))?;
    Ok(count as i64)
}

/// Load one page of the web binding runs: decoded run image plus its
/// pod-mini strings, newest first.
pub async fn load_binding_runs_page(
    pool: &PgPool,
    binding_id: Uuid,
    user_id: Uuid,
    limit: u64,
    offset: u64,
) -> Result<Vec<SchedulerRunPage>, Error> {
    let db = pidash_db::pool::sea_orm_connection(pool);
    let rows = binding_runs_page_query(binding_id, user_id, limit, offset)
        .all(&db)
        .await
        .map_err(|error| DbError::from_orm("binding-runs-list", error))?;
    rows.into_iter()
        .map(|row| {
            let SchedulerRunPageRow {
                run,
                mini_id,
                mini_name,
                mini_is_default,
                mini_project_id,
                mini_project_identifier,
            } = row;
            let run = agent_run_from_model(run).map_err(|_| Error::Failed("run-decode"))?;
            Ok((
                run,
                PodMiniStrings {
                    id: mini_id.to_string(),
                    name: mini_name,
                    is_default: mini_is_default,
                    project: mini_project_id.to_string(),
                    project_identifier: mini_project_identifier,
                },
            ))
        })
        .collect()
}

/// The binding lookup for the web runs endpoint: a live binding of the
/// rewritten project in the slug's workspace.
pub fn web_binding_exists_query(
    binding_id: Uuid,
    project_id: Uuid,
    slug: &str,
) -> sea_orm::Select<scheduler_bindings::Entity> {
    scheduler_bindings::Entity::find()
        .join(
            JoinType::InnerJoin,
            scheduler_bindings::Relation::Workspaces.def(),
        )
        .filter(scheduler_bindings::Column::DeletedAt.is_null())
        .filter(scheduler_bindings::Column::Id.eq(binding_id))
        .filter(scheduler_bindings::Column::ProjectId.eq(project_id))
        .filter(workspaces::Column::Slug.eq(slug.to_owned()))
}

/// Whether the web runs endpoint's binding exists in the project and
/// workspace.
pub async fn load_web_binding_exists(
    pool: &PgPool,
    binding_id: Uuid,
    project_id: Uuid,
    slug: &str,
) -> Result<bool, Error> {
    let db = pidash_db::pool::sea_orm_connection(pool);
    web_binding_exists_query(binding_id, project_id, slug)
        .exists(&db)
        .await
        .map_err(|error| DbError::from_orm("runs-guard", error).into())
}

/// `scheduler_binding_detail` prefetch: one query for the page's
/// bindings with their scheduler (no soft-delete scope on either leg,
/// inner join on the scheduler).
pub fn binding_details_query(
    binding_ids: &[Uuid],
) -> sea_orm::Selector<sea_orm::SelectModel<BindingDetailDbRow>> {
    scheduler_bindings::Entity::find()
        .select_only()
        .columns([
            scheduler_bindings::Column::Id,
            scheduler_bindings::Column::ProjectId,
        ])
        .column_as(schedulers::Column::Name, "scheduler_name")
        .column_as(schedulers::Column::Slug, "scheduler_slug")
        .join(
            JoinType::InnerJoin,
            scheduler_bindings::Relation::Schedulers.def(),
        )
        .filter(scheduler_bindings::Column::Id.is_in(binding_ids.iter().copied()))
        .into_model::<BindingDetailDbRow>()
}

/// Load binding details keyed by binding id (one query, no N+1).
pub async fn load_binding_details(
    pool: &PgPool,
    binding_ids: &[Uuid],
) -> Result<HashMap<Uuid, SchedulerBindingStrings>, Error> {
    if binding_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let db = pidash_db::pool::sea_orm_connection(pool);
    let rows = binding_details_query(binding_ids)
        .all(&db)
        .await
        .map_err(|error| DbError::from_orm("binding-details", error))?;
    let mut grouped: HashMap<Uuid, SchedulerBindingStrings> = HashMap::new();
    for row in rows {
        grouped.insert(
            row.id,
            SchedulerBindingStrings {
                id: row.id.to_string(),
                scheduler_name: row.scheduler_name,
                scheduler_slug: row.scheduler_slug,
                project_id: row.project_id.map(|project| project.to_string()),
            },
        );
    }
    Ok(grouped)
}

/// `prefetch_related("tool_calls")`: one query, no ordering.
pub fn tool_calls_for_runs_query(run_ids: &[Uuid]) -> sea_orm::Select<agent_run_tool_call::Entity> {
    agent_run_tool_call::Entity::find()
        .filter(agent_run_tool_call::Column::AgentRunId.is_in(run_ids.iter().copied()))
}

/// Load tool calls for many runs, grouped by run.
pub async fn load_tool_calls_for_runs(
    pool: &PgPool,
    run_ids: &[Uuid],
) -> Result<HashMap<Uuid, Vec<AgentRunToolCall>>, Error> {
    if run_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let db = pidash_db::pool::sea_orm_connection(pool);
    let records = tool_calls_for_runs_query(run_ids)
        .all(&db)
        .await
        .map_err(|error| DbError::from_orm("tool-calls", error))?;
    let mut grouped: HashMap<Uuid, Vec<AgentRunToolCall>> = HashMap::new();
    for record in records {
        let run_id = record.agent_run_id;
        let call = tool_call_from_model(record).map_err(|_| Error::Failed("tool-call-decode"))?;
        grouped.entry(run_id).or_default().push(call);
    }
    Ok(grouped)
}

/// The pinned runner's name for the run extras (the FK resolves through
/// the base manager; no soft-delete scope).
pub async fn load_pinned_runner_name(
    pool: &PgPool,
    runner_id: Uuid,
) -> Result<Option<String>, Error> {
    let db = pidash_db::pool::sea_orm_connection(pool);
    let row = runner::Entity::find_by_id(runner_id)
        .one(&db)
        .await
        .map_err(|error| DbError::from_orm("pinned-runner", error))?;
    Ok(row.map(|runner| runner.name))
}

/// One agent-run row with its install's scheduler/project ids: the
/// columns `SchedulerRunAPISerializer` renders.
#[derive(Debug, Clone, FromQueryResult)]
pub struct RunRow {
    pub id: Uuid,
    pub scheduler_binding_id: Option<Uuid>,
    pub status: String,
    pub trigger: String,
    pub phase_kind: String,
    pub error_code: String,
    pub created_at: DateTime<Utc>,
    pub started_at: Option<DateTime<Utc>>,
    pub ended_at: Option<DateTime<Utc>>,
    pub scheduler_id: Option<Uuid>,
    pub project_id: Option<Uuid>,
}

/// The raw run row behind [`RunRow`]: `error_details` decodes as JSON and
/// `error_code` is extracted from it in Rust.
#[derive(Debug, Clone, FromQueryResult)]
struct RunQueryRow {
    id: Uuid,
    scheduler_binding_id: Option<Uuid>,
    status: String,
    trigger: String,
    phase_kind: String,
    error_details: Value,
    created_at: DateTime<Utc>,
    started_at: Option<DateTime<Utc>>,
    ended_at: Option<DateTime<Utc>>,
    scheduler_id: Option<Uuid>,
    project_id: Option<Uuid>,
}

impl From<RunQueryRow> for RunRow {
    fn from(row: RunQueryRow) -> Self {
        // `COALESCE(error_details ->> 'code', '')`: `->>` renders scalars
        // as text (numbers/bools included); anything else is `""`.
        let error_code = match row.error_details.get("code") {
            Some(Value::String(code)) => code.clone(),
            Some(other) if !other.is_null() => other.to_string(),
            _ => String::new(),
        };
        RunRow {
            id: row.id,
            scheduler_binding_id: row.scheduler_binding_id,
            status: row.status,
            trigger: row.trigger,
            phase_kind: row.phase_kind,
            error_code,
            created_at: row.created_at,
            started_at: row.started_at,
            ended_at: row.ended_at,
            scheduler_id: row.scheduler_id,
            project_id: row.project_id,
        }
    }
}

/// The v1 runs install guard: an active binding of the scheduler on the
/// project in the workspace.
pub fn project_runs_installed_query(
    scheduler_id: Uuid,
    project_id: Uuid,
    slug: &str,
) -> sea_orm::Select<scheduler_bindings::Entity> {
    scheduler_bindings::Entity::find()
        .join(
            JoinType::InnerJoin,
            scheduler_bindings::Relation::Workspaces.def(),
        )
        .filter(scheduler_bindings::Column::DeletedAt.is_null())
        .filter(scheduler_bindings::Column::SchedulerId.eq(scheduler_id))
        .filter(scheduler_bindings::Column::ProjectId.eq(project_id))
        .filter(workspaces::Column::Slug.eq(slug.to_owned()))
}

/// Whether the scheduler is installed on the project in the workspace.
pub async fn load_project_runs_installed(
    pool: &PgPool,
    scheduler_id: Uuid,
    project_id: Uuid,
    slug: &str,
) -> Result<bool, Error> {
    let db = pidash_db::pool::sea_orm_connection(pool);
    project_runs_installed_query(scheduler_id, project_id, slug)
        .exists(&db)
        .await
        .map_err(|error| DbError::from_orm("runs-guard", error).into())
}

/// The v1/MCP runs query: the install's runs in this workspace, newest
/// first, with the private-runner gate (DR-123 convergence to the web
/// reference).
pub fn project_scheduler_runs_query(
    slug: &str,
    scheduler_id: Uuid,
    project_id: Uuid,
    actor_id: Uuid,
) -> sea_orm::Select<agent_run::Entity> {
    let gate = Condition::any()
        .add(agent_run::Column::RunnerId.is_null())
        .add(runner::Column::OwnerId.eq(actor_id))
        .add(agent_run::Column::CreatedById.eq(actor_id));
    agent_run::Entity::find()
        .select_only()
        .columns([
            agent_run::Column::Id,
            agent_run::Column::SchedulerBindingId,
            agent_run::Column::Status,
            agent_run::Column::Trigger,
            agent_run::Column::PhaseKind,
            agent_run::Column::ErrorDetails,
            agent_run::Column::CreatedAt,
            agent_run::Column::StartedAt,
            agent_run::Column::EndedAt,
        ])
        .column_as(
            Expr::col((
                scheduler_bindings::Entity,
                scheduler_bindings::Column::SchedulerId,
            )),
            "scheduler_id",
        )
        .column_as(
            Expr::col((
                scheduler_bindings::Entity,
                scheduler_bindings::Column::ProjectId,
            )),
            "project_id",
        )
        .join(
            JoinType::InnerJoin,
            agent_run::Entity::belongs_to(scheduler_bindings::Entity)
                .from(agent_run::Column::SchedulerBindingId)
                .to(scheduler_bindings::Column::Id)
                .into(),
        )
        .join(
            JoinType::InnerJoin,
            agent_run::Entity::belongs_to(workspaces::Entity)
                .from(agent_run::Column::WorkspaceId)
                .to(workspaces::Column::Id)
                .into(),
        )
        .join(JoinType::LeftJoin, agent_run::Relation::Runner.def())
        .filter(workspaces::Column::Slug.eq(slug.to_owned()))
        .filter(scheduler_bindings::Column::SchedulerId.eq(scheduler_id))
        .filter(scheduler_bindings::Column::ProjectId.eq(project_id))
        .filter(gate)
        .order_by_desc(agent_run::Column::CreatedAt)
}

/// Load the v1/MCP project scheduler runs, newest first.
pub async fn load_project_scheduler_runs(
    pool: &PgPool,
    slug: &str,
    scheduler_id: Uuid,
    project_id: Uuid,
    actor_id: Uuid,
) -> Result<Vec<RunRow>, Error> {
    let db = pidash_db::pool::sea_orm_connection(pool);
    let rows = project_scheduler_runs_query(slug, scheduler_id, project_id, actor_id)
        .into_model::<RunQueryRow>()
        .all(&db)
        .await
        .map_err(|error| DbError::from_orm("runs-list", error))?;
    Ok(rows.into_iter().map(RunRow::from).collect())
}

/// One `_issues_by_run` attribution row.
#[derive(Debug, Clone, FromQueryResult)]
pub struct IssueTouchRow {
    pub speaker_agent_run_id: Option<Uuid>,
    pub issue_id: Uuid,
    pub name: String,
    pub sequence_id: i32,
    pub identifier: String,
}

/// The raw `_issues_by_run` row; `created_at` rides only for the
/// `DISTINCT` + `ORDER BY` leg and is dropped here.
#[derive(Debug, Clone, FromQueryResult)]
struct IssueTouchQueryRow {
    speaker_agent_run_id: Option<Uuid>,
    issue_id: Uuid,
    #[allow(dead_code)]
    created_at: DateTime<Utc>,
    name: String,
    sequence_id: i32,
    identifier: String,
}

impl From<IssueTouchQueryRow> for IssueTouchRow {
    fn from(row: IssueTouchQueryRow) -> Self {
        IssueTouchRow {
            speaker_agent_run_id: row.speaker_agent_run_id,
            issue_id: row.issue_id,
            name: row.name,
            sequence_id: row.sequence_id,
            identifier: row.identifier,
        }
    }
}

/// `_issues_by_run`: the comments the runs posted, scoped to projects
/// the caller is an active member of. `DISTINCT` carries the comment
/// `created_at` ordering leg, so each comment is its own row, newest
/// first.
pub fn issues_by_run_query(
    run_ids: &[Uuid],
    actor_id: Uuid,
) -> sea_orm::Select<issue_comments::Entity> {
    issue_comments::Entity::find()
        .select_only()
        .columns([
            issue_comments::Column::SpeakerAgentRunId,
            issue_comments::Column::IssueId,
            issue_comments::Column::CreatedAt,
        ])
        .column_as(Expr::col((issues::Entity, issues::Column::Name)), "name")
        .column_as(
            Expr::col((issues::Entity, issues::Column::SequenceId)),
            "sequence_id",
        )
        .column_as(
            Expr::col((projects::Entity, projects::Column::Identifier)),
            "identifier",
        )
        .join(JoinType::InnerJoin, issue_comments::Relation::Issues.def())
        .join(JoinType::InnerJoin, issues::Relation::Projects.def())
        .join(
            JoinType::InnerJoin,
            projects::Entity::belongs_to(project_members::Entity)
                .from(projects::Column::Id)
                .to(project_members::Column::ProjectId)
                .into(),
        )
        .filter(issue_comments::Column::SpeakerAgentRunId.is_in(run_ids.iter().copied()))
        .filter(issue_comments::Column::DeletedAt.is_null())
        .filter(project_members::Column::MemberId.eq(actor_id))
        .filter(project_members::Column::IsActive.eq(true))
        .distinct()
        .order_by_desc(issue_comments::Column::CreatedAt)
}

/// Load the issues touched by the page's runs, grouped by run id.
pub async fn load_issues_by_run(
    pool: &PgPool,
    run_ids: &[Uuid],
    actor_id: Uuid,
) -> Result<HashMap<Uuid, Vec<IssueTouchRow>>, Error> {
    if run_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let db = pidash_db::pool::sea_orm_connection(pool);
    let query_rows = issues_by_run_query(run_ids, actor_id)
        .into_model::<IssueTouchQueryRow>()
        .all(&db)
        .await
        .map_err(|error| DbError::from_orm("issues-by-run", error))?;
    let rows: Vec<IssueTouchRow> = query_rows.into_iter().map(IssueTouchRow::from).collect();
    let mut grouped: HashMap<Uuid, Vec<IssueTouchRow>> = HashMap::new();
    for row in rows {
        if let Some(run_id) = row.speaker_agent_run_id {
            grouped.entry(run_id).or_default().push(row);
        }
    }
    Ok(grouped)
}

#[cfg(test)]
mod tests {
    use sea_orm::{DbBackend, QueryTrait};

    use super::*;

    #[test]
    fn workspace_schedulers_statement_scopes_live_rows_and_orders_by_name() {
        let workspace_id = Uuid::nil();
        let sql = workspace_schedulers_query(workspace_id)
            .build(DbBackend::Postgres)
            .to_string();
        assert!(sql.contains("\"deleted_at\" IS NULL"), "{sql}");
        assert!(
            sql.contains("ORDER BY \"schedulers\".\"name\" ASC"),
            "{sql}"
        );
        assert!(sql.contains("\"workspace_id\""), "{sql}");
    }

    #[test]
    fn project_binding_list_statement_pins_joins_filters_and_aliases() {
        let project_id = Uuid::nil();
        let sql = project_binding_list_query(project_id, "acme")
            .build(DbBackend::Postgres)
            .to_string();
        assert!(sql.contains("INNER JOIN"), "list inner joins: {sql}");
        assert!(sql.contains("LEFT JOIN"), "list left joins: {sql}");
        assert!(
            sql.contains("\"scheduler_bindings\""),
            "list keeps the base table: {sql}"
        );
        assert!(sql.contains("\"workspaces\""), "list workspace join: {sql}");
        assert!(sql.contains("\"schedulers\""), "list scheduler join: {sql}");
        assert!(sql.contains("\"agent_run\""), "list last-run join: {sql}");
        assert!(sql.contains("\"pod\""), "list pod join: {sql}");
        assert!(
            sql.contains("\"deleted_at\" IS NULL"),
            "list live rows: {sql}"
        );
        assert!(sql.contains("ORDER BY"), "list newest-first order: {sql}");
        assert!(sql.contains("\"s_slug\""), "list aliases scheduler: {sql}");
        assert!(sql.contains("\"r_status\""), "list aliases run: {sql}");
        assert!(sql.contains("\"p_is_default\""), "list aliases pod: {sql}");
        // The positional-reads incident class: no output name may repeat.
        for name in [
            "\"id\" AS \"s_id\"",
            "\"id\" AS \"r_id\"",
            "\"id\" AS \"p_id\"",
        ] {
            assert!(sql.contains(name), "list unique alias {name}: {sql}");
        }
    }

    #[test]
    fn project_schedulers_statement_requires_live_project_binding_and_orders_by_name() {
        let sql = project_schedulers_query("acme", Uuid::nil())
            .build(DbBackend::Postgres)
            .to_string();
        assert!(sql.contains("INNER JOIN"), "{sql}");
        assert!(sql.contains("EXISTS"), "{sql}");
        assert!(
            sql.contains("ORDER BY \"schedulers\".\"name\" ASC"),
            "{sql}"
        );
        assert!(sql.contains("\"workspace_id\""), "{sql}");
    }

    #[test]
    fn project_bindings_statement_scopes_live_project_rows_and_orders_newest() {
        let ids = [Uuid::nil()];
        let sql = project_bindings_query(&ids, Uuid::nil())
            .build(DbBackend::Postgres)
            .to_string();
        assert!(sql.contains("\"project_id\" ="), "{sql}");
        assert!(sql.contains("\"deleted_at\" IS NULL"), "{sql}");
        assert!(
            sql.contains("ORDER BY \"scheduler_bindings\".\"created_at\" DESC"),
            "{sql}"
        );
    }

    #[test]
    fn workspace_bindings_statement_filters_visibility_and_orders_newest() {
        let ids = [Uuid::nil()];
        let actor_id = Uuid::nil();
        let sql = workspace_bindings_query(&ids, actor_id)
            .build(DbBackend::Postgres)
            .to_string();
        assert!(sql.contains("project_members"), "{sql}");
        assert!(sql.contains("\"is_active\" = TRUE"), "{sql}");
        assert!(sql.contains("\"archived_at\" IS NULL"), "{sql}");
        assert!(
            sql.contains("ORDER BY \"scheduler_bindings\".\"created_at\" DESC"),
            "{sql}"
        );
    }
    #[test]
    fn binding_runs_statements_pin_gate_joins_and_order() {
        let binding_id = Uuid::nil();
        let user_id = Uuid::nil();
        let base_sql = binding_runs_base_query(binding_id, user_id)
            .build(DbBackend::Postgres)
            .to_string();
        assert!(
            base_sql.contains("LEFT JOIN"),
            "base runner leg: {base_sql}"
        );
        assert!(
            base_sql.contains("\"runner\""),
            "base joins runner: {base_sql}"
        );
        assert!(
            base_sql.contains("\"runner_id\""),
            "base gates null runners: {base_sql}"
        );
        assert!(
            base_sql.contains("\"created_by_id\""),
            "base gates own runs: {base_sql}"
        );

        let page_sql = binding_runs_page_query(binding_id, user_id, 20, 0)
            .into_statement(DbBackend::Postgres)
            .to_string();
        assert!(
            page_sql.contains("INNER JOIN"),
            "page inner joins: {page_sql}"
        );
        assert!(page_sql.contains("\"pod\""), "page joins pod: {page_sql}");
        assert!(
            page_sql.contains("\"mini_id\""),
            "page aliases mini_id: {page_sql}"
        );
        assert!(
            page_sql.contains("\"mini_project_identifier\""),
            "page aliases identifier: {page_sql}"
        );
        assert!(
            page_sql.contains("ORDER BY \"agent_run\".\"created_at\" DESC"),
            "page newest-first order: {page_sql}"
        );
        assert!(page_sql.contains("LIMIT"), "page limit: {page_sql}");
        assert!(page_sql.contains("OFFSET"), "page offset: {page_sql}");
    }

    #[test]
    fn project_scheduler_runs_query_pins_joins_gate_and_order() {
        let sql = project_scheduler_runs_query("acme", Uuid::nil(), Uuid::nil(), Uuid::nil())
            .build(DbBackend::Postgres)
            .to_string();
        assert!(sql.contains("INNER JOIN \"scheduler_bindings\""), "{sql}");
        assert!(sql.contains("INNER JOIN \"workspaces\""), "{sql}");
        assert!(sql.contains("LEFT JOIN \"runner\""), "{sql}");
        assert!(sql.contains("\"runner_id\" IS NULL"), "{sql}");
        assert!(sql.contains("\"created_by_id\""), "{sql}");
        assert!(sql.contains("\"scheduler_id\" ="), "{sql}");
        assert!(sql.contains("\"project_id\" ="), "{sql}");
        assert!(
            sql.contains("ORDER BY \"agent_run\".\"created_at\" DESC"),
            "{sql}"
        );
    }

    #[test]
    fn issues_by_run_query_pins_joins_distinct_and_order() {
        let ids = [Uuid::nil()];
        let sql = issues_by_run_query(&ids, Uuid::nil())
            .build(DbBackend::Postgres)
            .to_string();
        assert!(sql.contains("DISTINCT"), "{sql}");
        assert!(sql.contains("INNER JOIN \"issues\""), "{sql}");
        assert!(sql.contains("INNER JOIN \"projects\""), "{sql}");
        assert!(sql.contains("project_members"), "{sql}");
        assert!(sql.contains("\"is_active\" = TRUE"), "{sql}");
        assert!(sql.contains("\"deleted_at\" IS NULL"), "{sql}");
        assert!(
            sql.contains("ORDER BY \"issue_comments\".\"created_at\" DESC"),
            "{sql}"
        );
    }

    #[test]
    fn binding_details_query_pins_scheduler_join_and_scope() {
        let ids = [Uuid::nil()];
        let sql = binding_details_query(&ids)
            .into_statement(DbBackend::Postgres)
            .to_string();
        assert!(sql.contains("INNER JOIN \"schedulers\""), "{sql}");
        assert!(sql.contains("\"scheduler_name\""), "{sql}");
        assert!(sql.contains("\"scheduler_slug\""), "{sql}");
        assert!(sql.contains("\"id\" IN"), "{sql}");
    }
}

//! Scheduler read loaders: the shared queries the web scheduler list, the
//! v1 workspace list and their operations read.
//!
//! Each function keeps the SQL semantics of the handler copies it replaces:
//! live schedulers ordered by name, the workspace list's visible bindings
//! (soft-delete scope, `select_related` legs, active project membership,
//! non-archived projects) and the workspace-lite row the v1 `expand=workspace`
//! renders.

use chrono::{DateTime, Utc};
use sea_orm::sea_query::{Expr, Query as SeaQuery};
use sea_orm::{
    ColumnTrait, EntityTrait, FromQueryResult, JoinType, QueryFilter, QueryOrder, QuerySelect,
    RelationTrait,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::PgPool;
use uuid::Uuid;

use pidash_db::entity::{
    agent_run, pod, project_members, projects, scheduler_bindings, schedulers, workspaces,
};
use pidash_db::tasks_ticker::models::{scheduler, scheduler_binding};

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
}

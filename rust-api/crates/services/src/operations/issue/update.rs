//! The shared "update an issue" operation (`open` / `apply`).
//!
//! `open` authorizes the actor and loads the issue snapshot a caller renders
//! before choosing what to change. `apply` takes its actor from the grant,
//! locks the issue row in its own transaction, runs the ordered rules and
//! writes every row on that transaction's connection, so a failed save rolls
//! every leg back with the issue (DIFF-85).
//!
//! The rule order is pinned: run rules (work-type lock, run-policy gate,
//! own-issue-run refusal), then field-level validation (`Patch::Invalid`,
//! reference existence), then object-level validation (`validate`), then the
//! duplicate guard, then the write and the dedicated-runner re-point.

use chrono::{DateTime, Timelike, Utc};
use sea_orm::sea_query::JoinType;
use sea_orm::{
    ColumnTrait, ConnectionTrait, EntityTrait, FromQueryResult, QueryFilter, QueryOrder,
    QuerySelect, RelationTrait,
};
use serde_json::Value;
use uuid::Uuid;

use pidash_db::entity::{
    agent_run, estimate_points, git_issue_syncs, issue_types, issues, labels, pod, project_members,
    projects, runner, states, users, workspaces,
};

use crate::domain::ctx::{WriteActor, WriteCtx, WriteScope};
use crate::domain::issue_assignment::{
    apply_execution_target_in, clear_dedicated_runner, validate_execution_target,
    ExecutionTargetWrite, ValidateError,
};
use crate::domain::issues::{
    partial_update_in_txn, ChainOutcome, FireSpec, IssueFieldSet, PartialIssue, UpdateActivity,
};
use crate::domain::project_settings::{can_run_issue, stage_switches_for_project};
use crate::domain::WriteTxn;
use crate::operations::actor::{Actor, RunContext};
use crate::operations::authz::{authorize_project, Action, ProjectGrant, ProjectRef};
use crate::operations::deps::Deps;
use crate::operations::error::{
    ConflictKind, Entity, Field, FieldViolation, ForbidReason, OpError, RuleViolation,
};
use crate::operations::issue::change::{
    violation, Description, IssueChange, Patch, RefCheck, RefTarget, SequenceId,
};
use crate::operations::issue::validate::{
    self, Context, Instance, LockedValues, PodInfo, Policy, ProbeFuture, Probes, Validated,
};
use crate::read::{load_issue, load_issue_on, lock_issue_on, IssueScope, LoadedIssue};

/// The issue an update targets: the project reference the route carried,
/// the issue id, and the scope the lookup uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IssueRef<'a> {
    project: ProjectRef<'a>,
    issue_id: Uuid,
    scope: IssueScope,
}

impl<'a> IssueRef<'a> {
    /// A target for `project` and `issue_id` under `scope`.
    pub const fn new(project: ProjectRef<'a>, issue_id: Uuid, scope: IssueScope) -> Self {
        Self {
            project,
            issue_id,
            scope,
        }
    }

    /// A target for a project UUID path segment.
    pub const fn by_id(
        workspace_slug: &'a str,
        project_id: Uuid,
        issue_id: Uuid,
        scope: IssueScope,
    ) -> Self {
        Self::new(
            ProjectRef::by_id(workspace_slug, project_id),
            issue_id,
            scope,
        )
    }

    /// A target for a raw project path segment (UUID or identifier).
    pub fn from_path(
        workspace_slug: &'a str,
        project_raw: &'a str,
        issue_id: Uuid,
        scope: IssueScope,
    ) -> Self {
        Self::new(
            ProjectRef::from_path(workspace_slug, project_raw),
            issue_id,
            scope,
        )
    }

    /// The project reference the route carried.
    pub const fn project(&self) -> ProjectRef<'a> {
        self.project
    }

    /// The issue id the route carried.
    pub const fn issue_id(&self) -> Uuid {
        self.issue_id
    }

    /// The visibility scope the lookup uses.
    pub const fn scope(&self) -> IssueScope {
        self.scope
    }
}

/// Proof that the actor may update this issue, with the state loaded to do
/// it. Carries the authorizing actor; `apply` takes no second actor.
pub struct UpdateGrant {
    authz: ProjectGrant,
    snapshot: LoadedIssue,
    scope: IssueScope,
}

impl UpdateGrant {
    /// The issue snapshot `open` loaded, for rendering only.
    pub fn issue(&self) -> &LoadedIssue {
        &self.snapshot
    }

    /// Return this grant with the actor's resolved run context replaced.
    pub fn with_actor_run(mut self, run: Option<RunContext>) -> Self {
        self.authz = self.authz.with_actor_run(run);
        self
    }
}

/// What activity jobs store for this request, in the frontend's encoding;
/// the operation passes it through.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq)]
pub struct ActivityPayload {
    pub requested: String,
    pub raw_body: Value,
    pub current_instance: String,
}

impl ActivityPayload {
    /// Build an activity payload for one request.
    pub fn new(
        requested: impl Into<String>,
        raw_body: Value,
        current_instance: impl Into<String>,
    ) -> Self {
        Self {
            requested: requested.into(),
            raw_body,
            current_instance: current_instance.into(),
        }
    }
}

/// Whether the update emits the activity jobs.
#[derive(Debug, Clone, PartialEq)]
pub enum ActivityMode {
    Standard(ActivityPayload),
    Suppressed,
}

/// Options for one update request beyond the typed change.
///
/// The four design fields (`activity`, `notify`, `pod_once`,
/// `dispatch_immediately`) are joined by the frontend policy/context the
/// object-level validator still carries and the activity metadata (origin,
/// require-origin, version task) the existing write paths pass through.
#[non_exhaustive]
#[derive(Debug, Clone)]
pub struct UpdateOptions {
    pub activity: ActivityMode,
    pub notify: bool,
    pub pod_once: bool,
    pub dispatch_immediately: bool,
    pub policy: Policy,
    /// The validator context; `None` derives one from `policy`.
    pub context: Option<Context>,
    pub origin: Option<String>,
    pub require_origin: bool,
    pub emit_version: bool,
    /// Emit the model activity with JSON null origin when `origin` is
    /// absent instead of stopping the chain (MCP has no request host).
    pub allow_null_origin: bool,
}

impl UpdateOptions {
    /// Default options: activity as given, no notification, no pod-once,
    /// immediate dispatch, the v1 policy, derived context, no origin.
    pub fn new(activity: ActivityMode) -> Self {
        Self {
            activity,
            notify: false,
            pod_once: false,
            dispatch_immediately: true,
            policy: Policy::V1,
            context: None,
            origin: None,
            require_origin: false,
            emit_version: false,
            allow_null_origin: false,
        }
    }

    pub fn with_notify(mut self, notify: bool) -> Self {
        self.notify = notify;
        self
    }

    pub fn with_pod_once(mut self, pod_once: bool) -> Self {
        self.pod_once = pod_once;
        self
    }

    pub fn with_dispatch_immediately(mut self, dispatch_immediately: bool) -> Self {
        self.dispatch_immediately = dispatch_immediately;
        self
    }

    pub fn with_policy(mut self, policy: Policy) -> Self {
        self.policy = policy;
        self
    }

    pub fn with_context(mut self, context: Context) -> Self {
        self.context = Some(context);
        self
    }

    pub fn with_origin(mut self, origin: impl Into<String>) -> Self {
        self.origin = Some(origin.into());
        self
    }

    pub fn with_require_origin(mut self, require_origin: bool) -> Self {
        self.require_origin = require_origin;
        self
    }

    pub fn with_emit_version(mut self, emit_version: bool) -> Self {
        self.emit_version = emit_version;
        self
    }

    pub fn with_allow_null_origin(mut self, allow_null_origin: bool) -> Self {
        self.allow_null_origin = allow_null_origin;
        self
    }
}

impl Default for UpdateOptions {
    fn default() -> Self {
        Self::new(ActivityMode::Suppressed)
    }
}

/// The issue before and after the write; both snapshots are loaded in the
/// live scope so the response agrees with a following GET.
#[derive(Debug, Clone)]
pub struct IssueUpdated {
    pub before: LoadedIssue,
    pub after: LoadedIssue,
}

/// Load the detail reads a caller renders from an authorized issue snapshot:
/// ticker, clock policy, agent runs, blocker summary, sync probe, epic flag
/// and dedicated-runner detail.
pub async fn issue_detail_reads(
    deps: &Deps,
    issue: &LoadedIssue,
) -> Result<crate::read::WebIssueReads, OpError> {
    crate::read::load_web_issue_reads(deps.pool(), issue)
        .await
        .map_err(|_| OpError::Internal)
}

/// Load the saved assignee and label ids of an issue (newest-first, through
/// rows included) for a full-update response.
pub async fn saved_m2m_ids(deps: &Deps, issue_id: Uuid) -> Result<crate::read::SavedM2m, OpError> {
    crate::read::load_saved_m2m(deps.pool(), issue_id)
        .await
        .map_err(|_| OpError::Internal)
}

/// Load the read values a frontend's issue renderer consumes for one
/// authorized snapshot under `query`.
pub async fn issue_render_data(
    deps: &Deps,
    issue: &LoadedIssue,
    tz: &chrono_tz::Tz,
    query: &crate::read::IssueRenderQuery,
) -> Result<crate::read::IssueRenderData, OpError> {
    let decoded = crate::read::DecodedIssue::from_loaded(issue, tz);
    let request = query.request();
    crate::read::load_issue_render_data(deps.pool(), &decoded, tz, &request, query.run)
        .await
        .map_err(|_| OpError::Internal)
}

/// Authorize an issue update and load the snapshot to render it.
///
/// Authorization runs against the project reference the route carried, as
/// the old handlers did: an identifier lookup miss is `NotFound(Project)`,
/// while a UUID pass-through goes through the membership decision first, so
/// an unknown slug or project id refuses with the denial rather than a 404
/// that would reveal whether the project exists.
pub async fn open(
    deps: &Deps,
    actor: &Actor,
    target: IssueRef<'_>,
) -> Result<UpdateGrant, OpError> {
    let authz = authorize_project(
        deps,
        actor,
        Action::IssueUpdate,
        target.project,
        Some(target.issue_id),
    )
    .await?;
    let snapshot = load_issue(
        deps.pool(),
        authz.workspace_slug(),
        authz.project_id(),
        target.issue_id,
        target.scope,
        true,
        Some(actor.user_id),
    )
    .await
    .map_err(|_| OpError::Internal)?
    .ok_or(OpError::NotFound(Entity::Issue))?;
    Ok(UpdateGrant {
        authz,
        snapshot,
        scope: target.scope,
    })
}

struct AppliedInTxn {
    before: LoadedIssue,
    after: Option<LoadedIssue>,
    drain_pod: Option<Uuid>,
    chain: ChainOutcome,
}

/// Apply one update: lock the issue, run the ordered rules, write every leg
/// on the transaction's connection, then drain post-commit effects.
pub async fn apply(
    deps: &Deps,
    grant: UpdateGrant,
    change: IssueChange,
    options: UpdateOptions,
) -> Result<IssueUpdated, OpError> {
    let actor = grant.authz.actor().clone();
    let actor_id = actor.user_id;
    let workspace_slug = grant.authz.workspace_slug().to_owned();
    let workspace_id = grant.authz.workspace_id();
    let project_id = grant.authz.project_id();
    let scope = grant.scope;
    let ctx = options.context.unwrap_or_else(|| match options.policy {
        Policy::WEB => Context::project(project_id),
        _ => Context::project_workspace(project_id, workspace_id),
    });
    let write_ctx = WriteCtx::new(WriteActor {
        user_id: actor_id,
        timezone: actor.timezone.clone(),
    })
    .with_scope(WriteScope {
        workspace_id: Some(workspace_id),
        project_id: Some(project_id),
    });
    let transition = deps.transition().clone();
    let enqueue = deps.enqueue().clone();
    let pool = deps.pool().clone();

    let mut txn = WriteTxn::begin(deps.orm())
        .await
        .map_err(|_| OpError::Internal)?;
    txn.hooks_mut().register(transition);
    txn.hooks_mut().register(enqueue);

    let result = apply_in_txn(
        &grant,
        &change,
        &options,
        &actor,
        &write_ctx,
        ctx,
        &workspace_slug,
        project_id,
        scope,
        &pool,
        &mut txn,
    )
    .await;
    match result {
        Ok(applied) => {
            txn.commit().await.map_err(|_| OpError::Internal)?;
            if applied.chain.stopped().is_some() {
                return Err(OpError::Internal);
            }
            let Some(after) = applied.after else {
                return Err(OpError::NotFound(Entity::Issue));
            };
            if let Some(pod_id) = applied.drain_pod {
                deps.move_hook()
                    .drain_pod(pod_id)
                    .await
                    .map_err(|_| OpError::Internal)?;
            }
            Ok(IssueUpdated {
                before: applied.before,
                after,
            })
        }
        Err(error) => {
            let _ = txn.rollback().await;
            Err(error)
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn apply_in_txn(
    grant: &UpdateGrant,
    change: &IssueChange,
    options: &UpdateOptions,
    actor: &Actor,
    write_ctx: &WriteCtx,
    ctx: Context,
    workspace_slug: &str,
    project_id: Uuid,
    scope: IssueScope,
    pool: &sqlx::PgPool,
    txn: &mut WriteTxn,
) -> Result<AppliedInTxn, OpError> {
    let actor_id = actor.user_id;
    let issue_id = grant.snapshot.model.id;

    // 1. Lock the issue row in the grant's scope. A deleted, moved or
    // out-of-scope row is a miss before any rule runs.
    let locked = lock_issue_on(
        &txn.connection(),
        workspace_slug,
        project_id,
        issue_id,
        scope,
        true,
        Some(actor_id),
    )
    .await
    .map_err(|_| OpError::Internal)?
    .ok_or(OpError::NotFound(Entity::Issue))?;

    // 2. Access checks on the locked row, before any other rule.
    grant
        .authz
        .check_creator_unchanged(locked.model.created_by_id)?;
    if !change.created_by.is_absent() {
        grant.authz.check_role_only_field(Field::CreatedBy)?;
    }

    // 3. Run rules: work-type lock (explicit run only), run-policy gate
    // (skipped for an explicit run), own-issue-run refusal (explicit or
    // inferred).
    if actor.run.as_ref().is_some_and(|run| run.explicit)
        && !change.work_type.is_absent()
        && !work_type_unchanged(&change.work_type, locked.model.work_type.as_deref())
        && is_ticking_state(locked.refs.state_group.as_deref())
    {
        return Err(OpError::Rule(RuleViolation::WorkTypeLocked));
    }
    if !actor.run.as_ref().is_some_and(|run| run.explicit) {
        let requested_state = match &change.state {
            Patch::Set(state) => Some(state.map(|state| state.id)),
            _ => None,
        };
        if let Some(requested) = requested_state {
            if requested != locked.model.state_id {
                let conn = txn.connection();
                let project = projects::Entity::find_by_id(project_id)
                    .one(&conn)
                    .await
                    .map_err(|_| OpError::Internal)?
                    .ok_or(OpError::Internal)?;
                let allowed = can_run_issue(&conn, actor_id, &locked.model, &project)
                    .await
                    .map_err(|_| OpError::Internal)?;
                if !allowed {
                    return Err(OpError::Forbidden(ForbidReason::NotIssueRunner));
                }
            }
        }
    }
    if actor.run.is_some() {
        if let Patch::Set(Some(target)) = &change.state {
            if Some(target.id) != locked.model.state_id {
                let conn = txn.connection();
                let target_row: Option<(String, String)> = states::Entity::find_by_id(target.id)
                    .select_only()
                    .columns([states::Column::Group, states::Column::Name])
                    .into_tuple()
                    .one(&conn)
                    .await
                    .map_err(|_| OpError::Internal)?;
                if let Some((group, name)) = target_row {
                    let switches = stage_switches_for_project(&conn, project_id)
                        .await
                        .map_err(|_| OpError::Internal)?;
                    let state_ref = pidash_types::orchestration::StateRef {
                        group: &group,
                        name: &name,
                    };
                    if let Some(refusal) =
                        pidash_types::orchestration::agent_move_refusal(&state_ref, switches)
                    {
                        return Err(OpError::Rule(RuleViolation::Custom(agent_move_message(
                            &name, refusal,
                        ))));
                    }
                }
            }
        }
    }

    // 4. Field-level rules: body errors, every `Patch::Invalid`, and the
    // lazy reference existence probes, in the operation's field order.
    {
        let conn = txn.connection();
        let violations = collect_field_violations(&conn, change).await?;
        if !violations.is_empty() {
            return Err(OpError::Invalid(violations));
        }
    }

    // 5. Object-level rules against the locked row.
    let validated: Validated = {
        let conn = txn.connection();
        let probes = DbProbes {
            db: &conn,
            project_id: ctx.project_id.or(Some(locked.model.project_id)),
            actor_id,
        };
        let instance = Instance {
            id: locked.model.id,
            project_id: locked.model.project_id,
            assigned_pod_id: locked.model.assigned_pod_id,
            agent_executor: locked.model.agent_executor.as_deref(),
            external_source: locked.model.external_source.as_deref(),
            annotated_is_synced: None,
            locked: LockedValues {
                name: &locked.model.name,
                description_html: &locked.model.description_html,
                description_json: &locked.model.description_json,
                description_stripped: locked.model.description_stripped.as_deref(),
            },
        };
        validate::validate(change, ctx, Some(&instance), options.policy, &probes).await?
    };

    // 6. Duplicate guard for a changed external id.
    if let Patch::Set(Some(incoming)) = &change.external_id {
        if !incoming.is_empty() && locked.model.external_id.as_deref() != Some(incoming.as_str()) {
            let source: Option<&str> = match &change.external_source {
                Patch::Set(source) => source.as_deref(),
                _ => locked.model.external_source.as_deref(),
            };
            let conn = txn.connection();
            let mut query = issues::Entity::find()
                .join(JoinType::InnerJoin, issues::Relation::Workspaces.def())
                .filter(issues::Column::ProjectId.eq(project_id))
                .filter(workspaces::Column::Slug.eq(workspace_slug.to_owned()))
                .filter(issues::Column::ExternalId.eq(incoming.clone()))
                .filter(issues::Column::DeletedAt.is_null());
            query = match source {
                Some(source) => query.filter(issues::Column::ExternalSource.eq(source.to_owned())),
                None => query.filter(issues::Column::ExternalSource.is_null()),
            };
            let hit: Option<Uuid> = query
                .select_only()
                .column(issues::Column::Id)
                .into_tuple()
                .one(&conn)
                .await
                .map_err(|_| OpError::Internal)?;
            if let Some(conflicting) = hit {
                return Err(OpError::Conflict(ConflictKind::ExternalDuplicate {
                    existing: locked.model.id.to_string(),
                    conflicting: conflicting.to_string(),
                }));
            }
        }
    }

    // 7. Build the field set from the locked row and the validated change,
    // then write every leg on this transaction's connection.
    let input = build_partial_issue(grant, &locked, change, &validated, options, actor);
    let outcome = partial_update_in_txn(write_ctx, txn, pool, input)
        .await
        .map_err(|_| OpError::Internal)?;

    // The dedicated-runner re-point (or pod-change clear) runs inside the
    // transaction on the same connection.
    let mut drain_pod = None;
    if matches!(change.assigned_runner, Patch::Set(_)) {
        let applied = apply_execution_target_in(
            &txn.connection(),
            locked.model.id,
            outcome.issue.assigned_runner_id,
            actor_id,
        )
        .await
        .map_err(|_| OpError::Internal)?;
        drain_pod = applied.drain_pod;
    } else if matches!(change.assigned_pod, Patch::Set(_))
        && outcome.issue.assigned_runner_id.is_some()
    {
        clear_dedicated_runner(
            &txn.connection(),
            locked.model.id,
            "pod changed",
            Some(actor_id),
        )
        .await
        .map_err(|_| OpError::Internal)?;
    }

    // The post-write snapshot is read on the transaction too, so it sees
    // exactly what this transaction wrote.
    let after = load_issue_on(
        &txn.connection(),
        workspace_slug,
        project_id,
        locked.model.id,
        IssueScope::Live,
        true,
        Some(actor_id),
    )
    .await
    .map_err(|_| OpError::Internal)?;

    Ok(AppliedInTxn {
        before: locked,
        after,
        drain_pod,
        chain: outcome.chain,
    })
}

fn now_micros() -> DateTime<Utc> {
    let now = Utc::now();
    now.with_nanosecond(now.nanosecond() / 1000 * 1000)
        .unwrap_or(now)
}

fn work_type_unchanged(patch: &Patch<Option<String>>, locked: Option<&str>) -> bool {
    match patch {
        Patch::Absent => true,
        // The adapter could not type the value: conservatively a change.
        Patch::Invalid(_) => false,
        Patch::Set(None) => locked.is_none_or(str::is_empty),
        Patch::Set(Some(value)) if value.is_empty() => locked.is_none_or(str::is_empty),
        Patch::Set(Some(value)) => locked == Some(value.as_str()),
    }
}

fn is_ticking_state(group: Option<&str>) -> bool {
    matches!(group, Some("started" | "review" | "test"))
}

fn agent_move_message(
    state_name: &str,
    refusal: pidash_types::orchestration::AgentMoveRefusal,
) -> String {
    use pidash_types::orchestration::AgentMoveRefusal;
    match refusal {
        AgentMoveRefusal::HumanOnly => format!(
            "\"{state_name}\" is for a person to set; stay where it is and finish with `waiting_on_human`"
        ),
        AgentMoveRefusal::StageOff => format!(
            "\"{state_name}\" does not run an agent in this project; move the issue to a state that does, or stay where it is"
        ),
    }
}

fn build_partial_issue(
    grant: &UpdateGrant,
    locked: &LoadedIssue,
    change: &IssueChange,
    validated: &Validated,
    options: &UpdateOptions,
    actor: &Actor,
) -> PartialIssue {
    let actor_id = actor.user_id;
    let mut fields = IssueFieldSet::from(&locked.model);
    fields.updated_at = now_micros();
    if let Patch::Set(description) = &change.description {
        match description {
            Description::Markdown(_) => {
                if let Some(html) = &validated.description_html {
                    fields.description_html = html.clone();
                }
            }
            Description::Html(html) => {
                fields.description_html = validated
                    .description_html
                    .clone()
                    .unwrap_or_else(|| html.clone());
            }
            Description::HtmlJson { html, json } => {
                fields.description_html = validated
                    .description_html
                    .clone()
                    .unwrap_or_else(|| html.clone());
                fields.description_json = json.clone();
            }
            Description::Json(json) => {
                fields.description_json = json.clone();
            }
        }
    }
    if let Patch::Set(value) = &change.description_stripped {
        fields.description_stripped = value.clone();
    }
    if let Patch::Set(value) = &change.name {
        fields.name = value.clone();
    }
    if let Patch::Set(value) = &change.priority {
        fields.priority = value.as_str().to_owned();
    }
    if let Patch::Set(value) = &change.state {
        fields.state_id = value.map(|state| state.id);
    }
    if let Patch::Set(value) = &change.parent {
        fields.parent_id = value.map(|parent| parent.id);
    }
    if let Patch::Set(value) = &change.start_date {
        fields.start_date = *value;
    }
    if let Patch::Set(value) = &change.target_date {
        fields.target_date = *value;
    }
    if let Patch::Set(value) = &change.assigned_pod {
        fields.assigned_pod_id = value.map(|pod| pod.id);
    }
    if let Patch::Set(value) = &change.assigned_runner {
        fields.assigned_runner_id = *value;
    }
    if let Patch::Set(value) = &change.work_type {
        fields.work_type = match &validated.work_type {
            Some(normalized) => normalized.clone(),
            None => value.clone(),
        };
    }
    if let Patch::Set(value) = &change.deleted_at {
        fields.deleted_at = *value;
    }
    if let Patch::Set(value) = &change.point {
        fields.point = *value;
    }
    if let Patch::Set(value) = &change.complexity_score {
        fields.complexity_score = *value;
    }
    if let Patch::Set(value) = &change.sort_order {
        fields.sort_order = *value;
    }
    if let Patch::Set(value) = &change.completed_at {
        fields.completed_at = (*value).or(fields.completed_at);
    }
    if let Patch::Set(value) = &change.archived_at {
        fields.archived_at = *value;
    }
    if let Patch::Set(value) = &change.is_draft {
        fields.is_draft = *value;
    }
    if let Patch::Set(value) = &change.external_source {
        fields.external_source = value.clone();
    }
    if let Patch::Set(value) = &change.external_id {
        fields.external_id = value.clone();
    }
    if let Patch::Set(value) = &change.git_work_branch {
        fields.git_work_branch = value.clone();
    }
    if let Patch::Set(value) = &change.created_via {
        fields.created_via = value.clone();
    }
    if let Patch::Set(value) = &change.agent_executor {
        fields.agent_executor = match &validated.agent_executor {
            Some(normalized) => normalized.clone(),
            None => value.clone(),
        };
    }
    if let Patch::Set(value) = &change.created_by {
        fields.created_by_id = *value;
    }
    if let Patch::Set(value) = &change.estimate_point {
        fields.estimate_point_id = *value;
    }
    if let Patch::Set(value) = &change.issue_type {
        fields.type_id = *value;
    }

    let sequence = match &change.sequence_id {
        Patch::Set(SequenceId { value, overflow }) => Some(if *overflow {
            Err(())
        } else {
            i32::try_from(*value).map_err(|_| ())
        }),
        _ => None,
    };
    let assignees = match &change.assignees {
        Patch::Set(ids) => Some(
            validated
                .assignee_ids
                .clone()
                .unwrap_or_else(|| ids.clone()),
        ),
        _ => None,
    };
    let labels = match &change.labels {
        Patch::Set(ids) => Some(validated.label_ids.clone().unwrap_or_else(|| ids.clone())),
        _ => None,
    };
    let activity = match &options.activity {
        ActivityMode::Standard(payload) => Some(UpdateActivity {
            origin: options.origin.clone(),
            requested: payload.requested.clone(),
            current_instance: payload.current_instance.clone(),
            raw_body: payload.raw_body.clone(),
            slug: grant.authz.workspace_slug().to_owned(),
            notification: options.notify.then_some(true),
            require_origin: options.require_origin,
            emit_version: options.emit_version,
            allow_null_origin: options.allow_null_origin,
        }),
        ActivityMode::Suppressed => None,
    };
    PartialIssue {
        fields,
        assignees,
        labels,
        m2m_audit: (locked.model.created_by_id, locked.model.updated_by_id),
        sequence,
        prev_state: locked.model.state_id,
        fire: FireSpec {
            dispatch_immediate: options.dispatch_immediately,
            created_by: Some(actor_id),
            moved_by_run: actor.run.map(|run| run.run_id),
            now: now_micros(),
            pod_once: options.pod_once,
        },
        activity,
    }
}

// ---------------------------------------------------------------------------
// Field-level validation
// ---------------------------------------------------------------------------

/// Field order for validation errors: the v1 serializer's field order, with
/// `created_by` and the second `type` key (`type`) where v1 places them.
const FIELD_SLOTS: &[(Field, Option<&str>)] = &[
    (Field::Assignees, None),
    (Field::Labels, None),
    (Field::Type, Some("type_id")),
    (Field::DeletedAt, None),
    (Field::Point, None),
    (Field::Name, None),
    (Field::Description, None),
    (Field::DescriptionStripped, None),
    (Field::Priority, None),
    (Field::ComplexityScore, None),
    (Field::StartDate, None),
    (Field::TargetDate, None),
    (Field::SequenceId, None),
    (Field::SortOrder, None),
    (Field::CompletedAt, None),
    (Field::ArchivedAt, None),
    (Field::IsDraft, None),
    (Field::ExternalSource, None),
    (Field::ExternalId, None),
    (Field::GitWorkBranch, None),
    (Field::CreatedVia, None),
    (Field::AgentExecutor, None),
    (Field::WorkType, None),
    (Field::CreatedBy, None),
    (Field::Parent, None),
    (Field::State, None),
    (Field::EstimatePoint, None),
    (Field::Type, None),
    (Field::AssignedPod, None),
    (Field::AssignedRunner, None),
];

const ALL_FIELDS: &[Field] = &[
    Field::Name,
    Field::Description,
    Field::State,
    Field::Parent,
    Field::Assignees,
    Field::Labels,
    Field::Priority,
    Field::StartDate,
    Field::TargetDate,
    Field::AssignedPod,
    Field::AssignedRunner,
    Field::WorkType,
    Field::CreatedBy,
    Field::EstimatePoint,
    Field::Type,
    Field::DeletedAt,
    Field::Point,
    Field::DescriptionStripped,
    Field::ComplexityScore,
    Field::SequenceId,
    Field::SortOrder,
    Field::CompletedAt,
    Field::ArchivedAt,
    Field::IsDraft,
    Field::ExternalSource,
    Field::ExternalId,
    Field::GitWorkBranch,
    Field::CreatedVia,
    Field::AgentExecutor,
];

fn patch_violations(change: &IssueChange, field: Field) -> Vec<FieldViolation> {
    let mut out = Vec::new();
    macro_rules! collect_patch {
        ($patch:expr) => {
            if let Patch::Invalid(violations) = $patch {
                out.extend(violations.iter().cloned());
            }
        };
    }
    collect_patch!(&change.name);
    collect_patch!(&change.description);
    collect_patch!(&change.state);
    collect_patch!(&change.parent);
    collect_patch!(&change.assignees);
    collect_patch!(&change.labels);
    collect_patch!(&change.priority);
    collect_patch!(&change.start_date);
    collect_patch!(&change.target_date);
    collect_patch!(&change.assigned_pod);
    collect_patch!(&change.assigned_runner);
    collect_patch!(&change.work_type);
    collect_patch!(&change.deleted_at);
    collect_patch!(&change.point);
    collect_patch!(&change.description_stripped);
    collect_patch!(&change.complexity_score);
    collect_patch!(&change.sequence_id);
    collect_patch!(&change.sort_order);
    collect_patch!(&change.completed_at);
    collect_patch!(&change.archived_at);
    collect_patch!(&change.is_draft);
    collect_patch!(&change.external_source);
    collect_patch!(&change.external_id);
    collect_patch!(&change.git_work_branch);
    collect_patch!(&change.created_via);
    collect_patch!(&change.agent_executor);
    collect_patch!(&change.created_by);
    collect_patch!(&change.estimate_point);
    collect_patch!(&change.issue_type);
    out.retain(|violation| violation.field == field);
    out
}

fn field_matches_wire(field: Field, slot_wire: Option<&str>, wire: Option<&str>) -> bool {
    match slot_wire {
        None => true,
        Some(expected) if field == Field::Type => wire == Some(expected),
        Some(_) => true,
    }
}

async fn collect_field_violations<C: ConnectionTrait>(
    db: &C,
    change: &IssueChange,
) -> Result<Vec<FieldViolation>, OpError> {
    let mut out: Vec<FieldViolation> = change.body_errors.clone();
    let mut patches: Vec<FieldViolation> = Vec::new();
    for field in ALL_FIELDS {
        patches.extend(patch_violations(change, *field));
    }
    let mut used_patch = vec![false; patches.len()];
    let mut used_refs = vec![false; change.refs.len()];
    for (field, slot_wire) in FIELD_SLOTS {
        for (index, item) in patches.iter().enumerate() {
            if !used_patch[index]
                && item.field == *field
                && field_matches_wire(*field, *slot_wire, item.wire.as_deref())
            {
                used_patch[index] = true;
                out.push(item.clone());
            }
        }
        for (ref_index, reference) in change.refs.iter().enumerate() {
            if used_refs[ref_index] || reference.field != *field {
                continue;
            }
            if !field_matches_wire(*field, *slot_wire, Some(reference.wire.as_str())) {
                continue;
            }
            used_refs[ref_index] = true;
            if ref_exists(db, reference).await? {
                continue;
            }
            let mut violation = violation(
                reference.field,
                &reference.wire,
                format!("Invalid pk \"{}\" - object does not exist.", reference.echo),
            );
            if let Some(index) = reference.index {
                violation = violation.with_index(index);
            }
            out.push(violation);
        }
    }
    for (index, item) in patches.into_iter().enumerate() {
        if !used_patch[index] {
            out.push(item);
        }
    }
    for (ref_index, reference) in change.refs.iter().enumerate() {
        if used_refs[ref_index] {
            continue;
        }
        if ref_exists(db, reference).await? {
            continue;
        }
        let mut violation = violation(
            reference.field,
            &reference.wire,
            format!("Invalid pk \"{}\" - object does not exist.", reference.echo),
        );
        if let Some(index) = reference.index {
            violation = violation.with_index(index);
        }
        out.push(violation);
    }
    Ok(out)
}

async fn ref_exists<C: ConnectionTrait>(db: &C, reference: &RefCheck) -> Result<bool, OpError> {
    let id = reference.id;
    let exists: Option<Uuid> = match reference.target {
        RefTarget::User => users::Entity::find()
            .select_only()
            .column(users::Column::Id)
            .filter(users::Column::Id.eq(id))
            .into_tuple()
            .one(db)
            .await
            .map_err(|_| OpError::Internal)?,
        RefTarget::Label => labels::Entity::find()
            .select_only()
            .column(labels::Column::Id)
            .filter(labels::Column::Id.eq(id))
            .filter(labels::Column::DeletedAt.is_null())
            .into_tuple()
            .one(db)
            .await
            .map_err(|_| OpError::Internal)?,
        RefTarget::IssueLive => issues::Entity::find()
            .select_only()
            .column(issues::Column::Id)
            .filter(issues::Column::Id.eq(id))
            .filter(issues::Column::DeletedAt.is_null())
            .into_tuple()
            .one(db)
            .await
            .map_err(|_| OpError::Internal)?,
        RefTarget::IssueAll => issues::Entity::find()
            .select_only()
            .column(issues::Column::Id)
            .filter(issues::Column::Id.eq(id))
            .into_tuple()
            .one(db)
            .await
            .map_err(|_| OpError::Internal)?,
        RefTarget::StateLive => states::Entity::find()
            .select_only()
            .column(states::Column::Id)
            .filter(states::Column::Id.eq(id))
            .filter(states::Column::DeletedAt.is_null())
            .filter(states::Column::Group.ne("triage"))
            .filter(states::Column::IsHidden.eq(false))
            .into_tuple()
            .one(db)
            .await
            .map_err(|_| OpError::Internal)?,
        RefTarget::StateAll => states::Entity::find()
            .select_only()
            .column(states::Column::Id)
            .filter(states::Column::Id.eq(id))
            .into_tuple()
            .one(db)
            .await
            .map_err(|_| OpError::Internal)?,
        RefTarget::PodLive => pod::Entity::find()
            .select_only()
            .column(pod::Column::Id)
            .filter(pod::Column::Id.eq(id))
            .filter(pod::Column::DeletedAt.is_null())
            .into_tuple()
            .one(db)
            .await
            .map_err(|_| OpError::Internal)?,
        RefTarget::PodAll => pod::Entity::find()
            .select_only()
            .column(pod::Column::Id)
            .filter(pod::Column::Id.eq(id))
            .into_tuple()
            .one(db)
            .await
            .map_err(|_| OpError::Internal)?,
        RefTarget::Runner => runner::Entity::find()
            .select_only()
            .column(runner::Column::Id)
            .filter(runner::Column::Id.eq(id))
            .into_tuple()
            .one(db)
            .await
            .map_err(|_| OpError::Internal)?,
        RefTarget::EstimatePoint => estimate_points::Entity::find()
            .select_only()
            .column(estimate_points::Column::Id)
            .filter(estimate_points::Column::Id.eq(id))
            .filter(estimate_points::Column::DeletedAt.is_null())
            .into_tuple()
            .one(db)
            .await
            .map_err(|_| OpError::Internal)?,
        RefTarget::IssueType => issue_types::Entity::find()
            .select_only()
            .column(issue_types::Column::Id)
            .filter(issue_types::Column::Id.eq(id))
            .filter(issue_types::Column::DeletedAt.is_null())
            .into_tuple()
            .one(db)
            .await
            .map_err(|_| OpError::Internal)?,
    };
    Ok(exists.is_some())
}

// ---------------------------------------------------------------------------
// Object-level probes
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, FromQueryResult)]
struct MemberIdRow {
    member_id: Option<Uuid>,
}

struct DbProbes<'a, C: ConnectionTrait> {
    db: &'a C,
    project_id: Option<Uuid>,
    actor_id: Uuid,
}

impl<C: ConnectionTrait + Sync> Probes for DbProbes<'_, C> {
    fn git_sync_exists(&self, issue_id: Uuid) -> ProbeFuture<'_, Result<bool, OpError>> {
        Box::pin(async move {
            let hit: Option<Uuid> = git_issue_syncs::Entity::find()
                .select_only()
                .column(git_issue_syncs::Column::Id)
                .filter(git_issue_syncs::Column::IssueId.eq(issue_id))
                .filter(git_issue_syncs::Column::DeletedAt.is_null())
                .into_tuple()
                .one(self.db)
                .await
                .map_err(|_| OpError::Internal)?;
            Ok(hit.is_some())
        })
    }

    fn pod(&self, pod_id: Uuid) -> ProbeFuture<'_, Result<Option<PodInfo>, OpError>> {
        Box::pin(async move {
            let row = pod::Entity::find_by_id(pod_id)
                .one(self.db)
                .await
                .map_err(|_| OpError::Internal)?;
            Ok(row.map(|row| PodInfo {
                project_id: row.project_id,
                deleted: row.deleted_at.is_some(),
            }))
        })
    }

    fn has_active_run(&self, issue_id: Uuid) -> ProbeFuture<'_, Result<bool, OpError>> {
        Box::pin(async move {
            let statuses: Vec<String> = crate::runner_sessions::guards::NON_TERMINAL_STATUSES
                .iter()
                .map(|status| status.value().to_owned())
                .collect();
            let hit: Option<Uuid> = agent_run::Entity::find()
                .select_only()
                .column(agent_run::Column::Id)
                .filter(agent_run::Column::WorkItemId.eq(issue_id))
                .filter(agent_run::Column::Status.is_in(statuses))
                .into_tuple()
                .one(self.db)
                .await
                .map_err(|_| OpError::Internal)?;
            Ok(hit.is_some())
        })
    }

    fn filter_assignees<'a>(
        &'a self,
        project_id: Uuid,
        ids: &'a [Uuid],
    ) -> ProbeFuture<'a, Result<Vec<Uuid>, OpError>> {
        Box::pin(async move {
            let rows = project_members::Entity::find()
                .filter(project_members::Column::ProjectId.eq(project_id))
                .filter(project_members::Column::IsActive.eq(true))
                .filter(project_members::Column::Role.gte(15_i16))
                .filter(project_members::Column::MemberId.is_in(ids.to_vec()))
                .filter(project_members::Column::DeletedAt.is_null())
                .order_by_desc(project_members::Column::CreatedAt)
                .select_only()
                .column(project_members::Column::MemberId)
                .into_model::<MemberIdRow>()
                .all(self.db)
                .await
                .map_err(|_| OpError::Internal)?;
            Ok(rows.into_iter().filter_map(|row| row.member_id).collect())
        })
    }

    fn filter_labels<'a>(
        &'a self,
        project_id: Option<Uuid>,
        ids: &'a [Uuid],
    ) -> ProbeFuture<'a, Result<Vec<Uuid>, OpError>> {
        Box::pin(async move {
            let mut query = labels::Entity::find()
                .filter(labels::Column::Id.is_in(ids.to_vec()))
                .filter(labels::Column::DeletedAt.is_null())
                .order_by_desc(labels::Column::CreatedAt);
            query = match project_id {
                Some(project_id) => query.filter(labels::Column::ProjectId.eq(project_id)),
                None => query.filter(labels::Column::ProjectId.is_null()),
            };
            let rows: Vec<Uuid> = query
                .select_only()
                .column(labels::Column::Id)
                .into_tuple()
                .all(self.db)
                .await
                .map_err(|_| OpError::Internal)?;
            Ok(rows)
        })
    }

    fn state_exists(&self, ctx: Context, state_id: Uuid) -> ProbeFuture<'_, Result<bool, OpError>> {
        Box::pin(async move {
            let mut query = states::Entity::find()
                .select_only()
                .column(states::Column::Id)
                .filter(states::Column::Id.eq(state_id))
                .filter(states::Column::DeletedAt.is_null());
            query = match ctx.project_id {
                Some(project_id) => query.filter(states::Column::ProjectId.eq(project_id)),
                None => query.filter(states::Column::ProjectId.is_null()),
            };
            query = if ctx.allow_triage_state {
                query.filter(states::Column::Group.eq("triage"))
            } else {
                query
                    .filter(states::Column::Group.ne("triage"))
                    .filter(states::Column::IsHidden.eq(false))
            };
            let hit: Option<Uuid> = query
                .into_tuple()
                .one(self.db)
                .await
                .map_err(|_| OpError::Internal)?;
            Ok(hit.is_some())
        })
    }

    fn parent_exists(
        &self,
        ctx: Context,
        parent_id: Uuid,
    ) -> ProbeFuture<'_, Result<bool, OpError>> {
        Box::pin(async move {
            let mut query = issues::Entity::find()
                .select_only()
                .column(issues::Column::Id)
                .filter(issues::Column::Id.eq(parent_id))
                .filter(issues::Column::DeletedAt.is_null());
            query = match ctx.project_id {
                Some(project_id) => query.filter(issues::Column::ProjectId.eq(project_id)),
                None => query.filter(issues::Column::ProjectId.is_null()),
            };
            if let Some(workspace_id) = ctx.workspace_id {
                query = query.filter(issues::Column::WorkspaceId.eq(workspace_id));
            }
            let hit: Option<Uuid> = query
                .into_tuple()
                .one(self.db)
                .await
                .map_err(|_| OpError::Internal)?;
            Ok(hit.is_some())
        })
    }

    fn estimate_exists(
        &self,
        ctx: Context,
        estimate_id: Uuid,
    ) -> ProbeFuture<'_, Result<bool, OpError>> {
        Box::pin(async move {
            let mut query = estimate_points::Entity::find()
                .select_only()
                .column(estimate_points::Column::Id)
                .filter(estimate_points::Column::Id.eq(estimate_id))
                .filter(estimate_points::Column::DeletedAt.is_null());
            query = match ctx.project_id {
                Some(project_id) => query.filter(estimate_points::Column::ProjectId.eq(project_id)),
                None => query.filter(estimate_points::Column::ProjectId.is_null()),
            };
            if let Some(workspace_id) = ctx.workspace_id {
                query = query.filter(estimate_points::Column::WorkspaceId.eq(workspace_id));
            }
            let hit: Option<Uuid> = query
                .into_tuple()
                .one(self.db)
                .await
                .map_err(|_| OpError::Internal)?;
            Ok(hit.is_some())
        })
    }

    fn validate_runner(
        &self,
        issue_id: Option<Uuid>,
        runner_id: Option<Uuid>,
        pod_id: Option<Uuid>,
    ) -> ProbeFuture<'_, Result<(), OpError>> {
        Box::pin(async move {
            let write = ExecutionTargetWrite {
                issue_id,
                runner_present: true,
                runner_id,
                pod_id,
                project_id: self.project_id,
                user_id: Some(self.actor_id),
            };
            match validate_execution_target(self.db, &write).await {
                Ok(()) => Ok(()),
                Err(ValidateError::Field(field)) => {
                    let rule = match field.code {
                        "runner_not_found" => RuleViolation::RunnerNotFound,
                        "runner_wrong_project" => RuleViolation::RunnerWrongProject,
                        "runner_pod_mismatch" => RuleViolation::RunnerPodMismatch,
                        "runner_revoked" => RuleViolation::RunnerRevoked,
                        "runner_owner_not_on_issue" => RuleViolation::RunnerOwnerNotOnIssue,
                        _ => RuleViolation::ActiveRunInProgress,
                    };
                    Err(OpError::Rule(rule))
                }
                Err(ValidateError::Db(_)) => Err(OpError::Internal),
            }
        })
    }

    fn convert_markdown(&self, markdown: &str) -> Result<String, String> {
        crate::operations::legacy::issues::markdown_to_html_port(markdown)
    }
}

#[cfg(test)]
mod tests {
    use std::future::Future;
    use std::pin::Pin;
    use std::str::FromStr;
    use std::sync::Arc;

    use pidash_db::config::Settings;
    use serde_json::{Map, Value};
    use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
    use sqlx::PgPool;

    use super::*;
    use crate::domain::activity::TaskEnqueueHook;
    use crate::domain::issues_move::{MoveCreationOutboxes, MoveDrainError, MovePostCommitHook};
    use crate::domain::transition::IssueTransitionHook;
    use crate::operations::actor::{Credential, RunContext, Surface};
    use crate::operations::deps::EffectPolicy;
    use crate::operations::error::Field;
    use crate::operations::issue::change::Priority;
    use crate::orchestration::entries::{FireOutcome, FireRequest};
    use crate::read::test_support::{seed_world, World};

    struct StubTransition;

    impl IssueTransitionHook for StubTransition {
        fn enqueue_completion_comment(
            &self,
            _issue_id: Uuid,
            _prev_state_id: Option<Uuid>,
            _current_state_id: Option<Uuid>,
        ) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
            Box::pin(async {})
        }

        fn fire(
            &self,
            _actor_id: Uuid,
            _request: FireRequest,
        ) -> Pin<Box<dyn Future<Output = Result<FireOutcome, ()>> + Send + '_>> {
            Box::pin(async { Ok(FireOutcome::NoTransition) })
        }
    }

    struct StubEnqueue;

    impl TaskEnqueueHook for StubEnqueue {
        fn enqueue_task(
            &self,
            _task: &str,
            _args: Vec<Value>,
            _kwargs: Map<String, Value>,
        ) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
            Box::pin(async {})
        }
    }

    struct StubMove;

    impl MovePostCommitHook for StubMove {
        fn drain_creation(
            &self,
            _outboxes: MoveCreationOutboxes,
            _terminal_created_by: Option<Uuid>,
        ) -> Pin<Box<dyn Future<Output = Result<(), MoveDrainError>> + Send + '_>> {
            Box::pin(async { Ok(()) })
        }

        fn drain_pod(
            &self,
            _pod_id: Uuid,
        ) -> Pin<Box<dyn Future<Output = Result<(), MoveDrainError>> + Send + '_>> {
            Box::pin(async { Ok(()) })
        }

        fn send_cancel(
            &self,
            _runner_id: Uuid,
            _run_id: Uuid,
        ) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
            Box::pin(async {})
        }
    }

    async fn scratch_pool(max_connections: u32) -> Option<PgPool> {
        scratch_pool_named(max_connections, None).await
    }

    /// A scratch pool whose sessions carry `application_name` when given, so a
    /// test can observe its own lock waiters in `pg_stat_activity`.
    async fn scratch_pool_named(
        max_connections: u32,
        application_name: Option<&str>,
    ) -> Option<PgPool> {
        let url = match std::env::var("DATABASE_URL") {
            Ok(url) => url,
            Err(_) => {
                eprintln!("skipping live-db test: DATABASE_URL is not set");
                return None;
            }
        };
        let options = match application_name {
            Some(name) => PgConnectOptions::from_str(&url)
                .expect("parse scratch DATABASE_URL")
                .application_name(name),
            None => PgConnectOptions::from_str(&url).expect("parse scratch DATABASE_URL"),
        };
        Some(
            PgPoolOptions::new()
                .max_connections(max_connections)
                .connect_with(options)
                .await
                .expect("connect to scratch DATABASE_URL"),
        )
    }

    async fn lock_waiters(pool: &PgPool, application_name: &str) -> i64 {
        sqlx::query_scalar(
            "SELECT COUNT(*) FROM pg_stat_activity WHERE application_name = $1 \
             AND wait_event_type = 'Lock'",
        )
        .bind(application_name)
        .fetch_one(pool)
        .await
        .expect("count lock waiters")
    }

    async fn wait_for_lock_waiters(pool: &PgPool, application_name: &str, expected: i64) {
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            loop {
                if lock_waiters(pool, application_name).await >= expected {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("expected {expected} lock waiter(s) for {application_name}"));
    }

    fn test_deps(pool: PgPool) -> Deps {
        let orm = pidash_db::pool::sea_orm_connection(&pool);
        let transition: Arc<dyn IssueTransitionHook> = Arc::new(StubTransition);
        let enqueue: Arc<dyn TaskEnqueueHook> = Arc::new(StubEnqueue);
        let move_hook: Arc<dyn MovePostCommitHook> = Arc::new(StubMove);
        Deps::new(
            pool,
            orm,
            transition,
            enqueue,
            move_hook,
            EffectPolicy::Inline,
            Arc::new(Settings::test_defaults()),
        )
    }

    fn test_actor(user_id: Uuid) -> Actor {
        Actor {
            user_id,
            timezone: Some("UTC".to_owned()),
            credential: Credential::Session,
            surface: Surface::V1,
            run: None,
        }
    }

    fn test_actor_with_run(user_id: Uuid, run: RunContext) -> Actor {
        Actor {
            run: Some(run),
            ..test_actor(user_id)
        }
    }

    fn issue_ref<'a>(world: &'a World) -> IssueRef<'a> {
        IssueRef::by_id(
            &world.workspace_slug,
            world.project_id,
            world.issue_id,
            IssueScope::Live,
        )
    }

    async fn seed_project_member(pool: &PgPool, world: &World, member_id: Uuid, role: i16) {
        sqlx::query(
            "INSERT INTO project_members (id, created_at, updated_at, role, project_id, \
             workspace_id, view_props, default_props, sort_order, preferences, is_active, \
             member_id) VALUES ($1, now(), now(), $2, $3, $4, '{}', '{}', 65535, '{}', true, $5)",
        )
        .bind(Uuid::new_v4())
        .bind(role)
        .bind(world.project_id)
        .bind(world.workspace_id)
        .bind(member_id)
        .execute(pool)
        .await
        .expect("seed project member");
    }

    async fn seed_workspace_member(pool: &PgPool, workspace_id: Uuid, member_id: Uuid, role: i16) {
        sqlx::query(
            "INSERT INTO workspace_members (id, workspace_id, member_id, role, is_active, \
             view_props, default_props, issue_props, explored_features, \
             getting_started_checklist, tips, created_at, updated_at) VALUES ($1, $2, $3, $4, \
             true, '{}', '{}', '{}', '{}', '{}', '{}', now(), now())",
        )
        .bind(Uuid::new_v4())
        .bind(workspace_id)
        .bind(member_id)
        .bind(role)
        .execute(pool)
        .await
        .expect("seed workspace member");
    }

    async fn seed_label(pool: &PgPool, world: &World, name: &str) -> Uuid {
        let id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO labels (id, created_at, updated_at, name, description, workspace_id, \
             color, sort_order, project_id, deleted_at) VALUES ($1, now(), now(), $2, '', $3, \
             '#000000', 65535, $4, NULL)",
        )
        .bind(id)
        .bind(name)
        .bind(world.workspace_id)
        .bind(world.project_id)
        .execute(pool)
        .await
        .expect("seed label");
        id
    }

    async fn seed_pod(pool: &PgPool, world: &World) -> Uuid {
        let id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO pod (id, name, description, is_default, created_at, updated_at, \
             workspace_id, project_id) VALUES ($1, 'pod', '', false, now(), now(), $2, $3)",
        )
        .bind(id)
        .bind(world.workspace_id)
        .bind(world.project_id)
        .execute(pool)
        .await
        .expect("seed pod");
        id
    }

    async fn seed_runner(pool: &PgPool, world: &World, pod_id: Uuid, owner_id: Uuid) -> Uuid {
        let id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO runner (id, name, capabilities, status, os, arch, runner_version, \
             protocol_version, created_at, updated_at, owner_id, workspace_id, pod_id, \
             host_label, refresh_token_hash, refresh_token_fingerprint, \
             refresh_token_generation, previous_refresh_token_hash, \
             access_token_signing_key_version, enrollment_token_hash, \
             enrollment_token_fingerprint, revoked_reason, visibility, dev_metadata, \
             provisioning) VALUES ($1, $2, '{}', 'online', 'linux', 'x64', '1', 1, now(), \
             now(), $3, $4, $5, 'h', '', '', 0, '', 1, '', '', '', 0, '{}', 'manual')",
        )
        .bind(id)
        .bind(format!("r-{}", id.simple()))
        .bind(owner_id)
        .bind(world.workspace_id)
        .bind(pod_id)
        .execute(pool)
        .await
        .expect("seed runner");
        id
    }

    async fn seed_second_project(pool: &PgPool, workspace_id: Uuid) -> Uuid {
        let id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO projects (id, name, description, network, identifier, workspace_id, \
             created_by_id, cycle_view, module_view, issue_views_view, page_view, intake_view, \
             archive_in, close_in, logo_props, is_time_tracking_enabled, is_issue_type_enabled, \
             guest_view_all_features, timezone, members_can_edit_states, repo_url, base_branch, \
             agent_default_interval_seconds, agent_default_max_ticks, agent_ticking_enabled, \
             is_default, agent_review_default_interval_seconds, default_agent_executor, \
             agent_test_default_interval_seconds, created_at, updated_at) VALUES ($1, \
             'Other Project', '', 0, 'OTHER', $2, NULL, true, true, true, true, false, 0, 0, \
             '{}', true, true, false, 'UTC', false, '', '', 0, 0, false, false, 0, '', 0, \
             now(), now())",
        )
        .bind(id)
        .bind(workspace_id)
        .execute(pool)
        .await
        .expect("seed second project");
        id
    }

    async fn fetch_issue(deps: &Deps, issue_id: Uuid) -> issues::Model {
        issues::Entity::find_by_id(issue_id)
            .one(deps.orm())
            .await
            .expect("query issue")
            .expect("issue row")
    }

    async fn live_assignees(pool: &PgPool, issue_id: Uuid) -> i64 {
        sqlx::query_scalar(
            "SELECT COUNT(*) FROM issue_assignees WHERE issue_id = $1 AND deleted_at IS NULL",
        )
        .bind(issue_id)
        .fetch_one(pool)
        .await
        .expect("count assignees")
    }

    async fn live_labels(pool: &PgPool, issue_id: Uuid) -> i64 {
        sqlx::query_scalar(
            "SELECT COUNT(*) FROM issue_labels WHERE issue_id = $1 AND deleted_at IS NULL",
        )
        .bind(issue_id)
        .fetch_one(pool)
        .await
        .expect("count labels")
    }

    async fn seed_member_world(pool: &PgPool) -> (World, Deps, Actor) {
        let world = seed_world(pool).await;
        seed_workspace_member(pool, world.workspace_id, world.user_id, 15).await;
        seed_project_member(pool, &world, world.user_id, 15).await;
        let deps = test_deps(pool.clone());
        let actor = test_actor(world.user_id);
        (world, deps, actor)
    }

    #[tokio::test]
    async fn concurrent_updates_to_different_fields_both_stored() {
        let Some(pool) = scratch_pool(2).await else {
            return;
        };
        let (world, deps, actor) = seed_member_world(&pool).await;
        let g1 = open(&deps, &actor, issue_ref(&world))
            .await
            .expect("grant 1");
        let g2 = open(&deps, &actor, issue_ref(&world))
            .await
            .expect("grant 2");
        let c1 = IssueChange {
            name: Patch::Set("Concurrent name".to_owned()),
            ..Default::default()
        };
        let c2 = IssueChange {
            priority: Patch::Set(Priority::Low),
            ..Default::default()
        };
        let (r1, r2) = tokio::join!(
            apply(&deps, g1, c1, UpdateOptions::default()),
            apply(&deps, g2, c2, UpdateOptions::default()),
        );
        assert!(r1.is_ok(), "first update failed: {:?}", r1.err());
        assert!(r2.is_ok(), "second update failed: {:?}", r2.err());
        let row = fetch_issue(&deps, world.issue_id).await;
        assert_eq!(row.name, "Concurrent name");
        assert_eq!(row.priority, "low");
    }

    #[tokio::test]
    async fn concurrent_label_and_assignee_updates_all_complete_with_two_connections() {
        let Some(pool) = scratch_pool(2).await else {
            return;
        };
        let (world, deps, actor) = seed_member_world(&pool).await;
        let label_a = seed_label(&pool, &world, "label-a").await;
        let label_b = seed_label(&pool, &world, "label-b").await;
        let g1 = open(&deps, &actor, issue_ref(&world))
            .await
            .expect("grant 1");
        let g2 = open(&deps, &actor, issue_ref(&world))
            .await
            .expect("grant 2");
        let g3 = open(&deps, &actor, issue_ref(&world))
            .await
            .expect("grant 3");
        let c1 = IssueChange {
            labels: Patch::Set(vec![label_a]),
            ..Default::default()
        };
        let c2 = IssueChange {
            assignees: Patch::Set(vec![world.user_id]),
            ..Default::default()
        };
        let c3 = IssueChange {
            labels: Patch::Set(vec![label_b]),
            assignees: Patch::Set(vec![]),
            ..Default::default()
        };
        let (r1, r2, r3) = tokio::join!(
            apply(&deps, g1, c1, UpdateOptions::default()),
            apply(&deps, g2, c2, UpdateOptions::default()),
            apply(&deps, g3, c3, UpdateOptions::default()),
        );
        assert!(r1.is_ok(), "labels update failed: {:?}", r1.err());
        assert!(r2.is_ok(), "assignees update failed: {:?}", r2.err());
        assert!(r3.is_ok(), "combined update failed: {:?}", r3.err());
        // All three serialized on the issue lock; the last write left either
        // its own labels/assignees or an earlier complete leg, never a mix.
        assert!(
            live_labels(&pool, world.issue_id).await <= 1,
            "label rows mixed"
        );
        assert!(
            live_assignees(&pool, world.issue_id).await <= 1,
            "assignee rows mixed"
        );
    }

    #[tokio::test]
    async fn issue_moved_to_another_project_after_open_is_not_written() {
        let Some(pool) = scratch_pool(5).await else {
            return;
        };
        let (world, deps, actor) = seed_member_world(&pool).await;
        let grant = open(&deps, &actor, issue_ref(&world)).await.expect("grant");
        let other_project = seed_second_project(&pool, world.workspace_id).await;
        sqlx::query("UPDATE issues SET project_id = $1 WHERE id = $2")
            .bind(other_project)
            .bind(world.issue_id)
            .execute(&pool)
            .await
            .expect("move issue");
        let change = IssueChange {
            name: Patch::Set("Should not be written".to_owned()),
            ..Default::default()
        };
        let error = apply(&deps, grant, change, UpdateOptions::default())
            .await
            .expect_err("moved issue must miss");
        assert_eq!(error, OpError::NotFound(Entity::Issue));
        let row = fetch_issue(&deps, world.issue_id).await;
        assert_eq!(row.name, "Seed issue");
        assert_eq!(row.project_id, other_project);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn two_interleaved_runner_assignments_keep_the_later_one() {
        let application_name = format!("interleaved_{}", Uuid::new_v4().simple());
        let Some(pool) = scratch_pool_named(5, Some(&application_name)).await else {
            return;
        };
        let (world, deps, actor) = seed_member_world(&pool).await;
        sqlx::query("UPDATE issues SET created_by_id = $1 WHERE id = $2")
            .bind(world.user_id)
            .bind(world.issue_id)
            .execute(&pool)
            .await
            .expect("set creator");
        let pod_id = seed_pod(&pool, &world).await;
        let runner_a = seed_runner(&pool, &world, pod_id, world.user_id).await;
        let runner_b = seed_runner(&pool, &world, pod_id, world.user_id).await;
        sqlx::query("UPDATE issues SET assigned_pod_id = $1 WHERE id = $2")
            .bind(pod_id)
            .bind(world.issue_id)
            .execute(&pool)
            .await
            .expect("seed issue pod");
        let g1 = open(&deps, &actor, issue_ref(&world))
            .await
            .expect("grant 1");
        let g2 = open(&deps, &actor, issue_ref(&world))
            .await
            .expect("grant 2");
        let c1 = IssueChange {
            assigned_runner: Patch::Set(Some(runner_a)),
            ..Default::default()
        };
        let c2 = IssueChange {
            assigned_runner: Patch::Set(Some(runner_b)),
            ..Default::default()
        };

        // Hold the issue row lock so both applies are in flight at the same
        // time: the first grants' apply queues on the lock, then the second's
        // apply queues behind it. Releasing the gate lets them run in that
        // interleaved order, and the later assignment must win.
        let mut gate = pool.begin().await.expect("begin gate");
        sqlx::query("SELECT id FROM issues WHERE id = $1 FOR NO KEY UPDATE")
            .bind(world.issue_id)
            .fetch_one(&mut *gate)
            .await
            .expect("hold issue row lock");

        let first = tokio::spawn({
            let deps = deps.clone();
            async move { apply(&deps, g1, c1, UpdateOptions::default()).await }
        });
        wait_for_lock_waiters(&pool, &application_name, 1).await;
        let second = tokio::spawn({
            let deps = deps.clone();
            async move { apply(&deps, g2, c2, UpdateOptions::default()).await }
        });
        wait_for_lock_waiters(&pool, &application_name, 2).await;

        gate.rollback().await.expect("release issue row lock");

        first.await.expect("first task").expect("first assignment");
        second
            .await
            .expect("second task")
            .expect("second assignment");

        let row = fetch_issue(&deps, world.issue_id).await;
        assert_eq!(row.assigned_runner_id, Some(runner_b));
        assert_eq!(row.assigned_pod_id, Some(pod_id));
    }

    #[tokio::test]
    async fn creator_grant_can_change_name_but_not_created_by() {
        let Some(pool) = scratch_pool(5).await else {
            return;
        };
        let world = seed_world(&pool).await;
        sqlx::query("UPDATE issues SET created_by_id = $1 WHERE id = $2")
            .bind(world.user_id)
            .bind(world.issue_id)
            .execute(&pool)
            .await
            .expect("set creator");
        seed_workspace_member(&pool, world.workspace_id, world.user_id, 15).await;
        let deps = test_deps(pool.clone());
        let actor = test_actor(world.user_id);
        let grant = open(&deps, &actor, issue_ref(&world))
            .await
            .expect("creator grant");
        let change = IssueChange {
            name: Patch::Set("Creator rename".to_owned()),
            ..Default::default()
        };
        apply(&deps, grant, change, UpdateOptions::default())
            .await
            .expect("creator can change name");
        assert_eq!(
            fetch_issue(&deps, world.issue_id).await.name,
            "Creator rename"
        );
        let grant = open(&deps, &actor, issue_ref(&world))
            .await
            .expect("creator grant again");
        let change = IssueChange {
            created_by: Patch::Set(Some(Uuid::new_v4())),
            ..Default::default()
        };
        let error = apply(&deps, grant, change, UpdateOptions::default())
            .await
            .expect_err("creator cannot change created_by");
        assert_eq!(
            error,
            OpError::Forbidden(ForbidReason::RoleOnlyField(Field::CreatedBy))
        );
    }

    #[tokio::test]
    async fn workspace_admin_grant_can_change_name_but_not_created_by() {
        let Some(pool) = scratch_pool(5).await else {
            return;
        };
        let world = seed_world(&pool).await;
        // Project guest + workspace admin: admitted only by the workspace
        // admin exception, not by a project role.
        seed_project_member(&pool, &world, world.user_id, 5).await;
        seed_workspace_member(&pool, world.workspace_id, world.user_id, 20).await;
        let deps = test_deps(pool.clone());
        let actor = test_actor(world.user_id);
        let grant = open(&deps, &actor, issue_ref(&world))
            .await
            .expect("workspace-admin grant");
        let change = IssueChange {
            name: Patch::Set("Admin rename".to_owned()),
            ..Default::default()
        };
        apply(&deps, grant, change, UpdateOptions::default())
            .await
            .expect("workspace admin can change name");
        assert_eq!(
            fetch_issue(&deps, world.issue_id).await.name,
            "Admin rename"
        );
        let grant = open(&deps, &actor, issue_ref(&world))
            .await
            .expect("workspace-admin grant again");
        let change = IssueChange {
            created_by: Patch::Set(Some(Uuid::new_v4())),
            ..Default::default()
        };
        let error = apply(&deps, grant, change, UpdateOptions::default())
            .await
            .expect_err("workspace admin cannot change created_by");
        assert_eq!(
            error,
            OpError::Forbidden(ForbidReason::RoleOnlyField(Field::CreatedBy))
        );
    }

    #[tokio::test]
    async fn creator_grant_is_refused_when_creator_changed_between_open_and_apply() {
        let Some(pool) = scratch_pool(5).await else {
            return;
        };
        let world = seed_world(&pool).await;
        sqlx::query("UPDATE issues SET created_by_id = $1 WHERE id = $2")
            .bind(world.user_id)
            .bind(world.issue_id)
            .execute(&pool)
            .await
            .expect("set creator");
        seed_workspace_member(&pool, world.workspace_id, world.user_id, 15).await;
        let other = seed_world(&pool).await.user_id;
        let deps = test_deps(pool.clone());
        let actor = test_actor(world.user_id);
        let grant = open(&deps, &actor, issue_ref(&world))
            .await
            .expect("creator grant");
        sqlx::query("UPDATE issues SET created_by_id = $1 WHERE id = $2")
            .bind(other)
            .bind(world.issue_id)
            .execute(&pool)
            .await
            .expect("change creator");
        let change = IssueChange {
            name: Patch::Set("Should not be written".to_owned()),
            ..Default::default()
        };
        let error = apply(&deps, grant, change, UpdateOptions::default())
            .await
            .expect_err("creator changed");
        assert_eq!(error, OpError::Forbidden(ForbidReason::CreatorChanged));
        assert_eq!(fetch_issue(&deps, world.issue_id).await.name, "Seed issue");
    }

    #[tokio::test]
    async fn failed_save_rolls_back_assignee_and_label_rows() {
        let Some(pool) = scratch_pool(5).await else {
            return;
        };
        let world = seed_world(&pool).await;
        seed_workspace_member(&pool, world.workspace_id, world.user_id, 15).await;
        seed_project_member(&pool, &world, world.user_id, 15).await;
        let other = seed_world(&pool).await;
        seed_project_member(&pool, &world, other.user_id, 15).await;
        let label = seed_label(&pool, &world, "rollback-label").await;
        let deps = test_deps(pool.clone());
        let actor = test_actor(world.user_id);
        let grant = open(&deps, &actor, issue_ref(&world)).await.expect("grant");
        let change = IssueChange {
            name: Patch::Set("Should roll back".to_owned()),
            assignees: Patch::Set(vec![other.user_id]),
            labels: Patch::Set(vec![label]),
            sequence_id: Patch::Set(SequenceId {
                value: i64::from(i32::MAX) + 1,
                overflow: false,
            }),
            ..Default::default()
        };
        let error = apply(&deps, grant, change, UpdateOptions::default())
            .await
            .expect_err("sequence overflow fails the save");
        assert_eq!(error, OpError::Internal);
        let row = fetch_issue(&deps, world.issue_id).await;
        assert_eq!(row.name, "Seed issue");
        assert_eq!(live_assignees(&pool, world.issue_id).await, 0);
        assert_eq!(live_labels(&pool, world.issue_id).await, 0);
    }

    #[tokio::test]
    async fn explicit_run_locks_work_type_in_a_ticking_state() {
        let Some(pool) = scratch_pool(5).await else {
            return;
        };
        let (world, deps, actor) = seed_member_world(&pool).await;
        sqlx::query("UPDATE states SET \"group\" = 'started' WHERE id = $1")
            .bind(world.state_id)
            .execute(&pool)
            .await
            .expect("ticking state");
        let actor = test_actor_with_run(
            actor.user_id,
            RunContext {
                run_id: Uuid::new_v4(),
                explicit: true,
            },
        );
        let grant = open(&deps, &actor, issue_ref(&world)).await.expect("grant");
        let change = IssueChange {
            work_type: Patch::Set(Some("bogus".to_owned())),
            ..Default::default()
        };
        let error = apply(&deps, grant, change, UpdateOptions::default())
            .await
            .expect_err("explicit run cannot change work type");
        assert_eq!(error, OpError::Rule(RuleViolation::WorkTypeLocked));
    }
}

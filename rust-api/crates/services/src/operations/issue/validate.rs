//! The one object-level validator for issue writes.
//!
//! Both former frontend copies (web `IssueCreateSerializer.validate` and
//! v1 `IssueSerializer.validate`) are expressed here as [`Policy`] values
//! until each remaining difference is removed. Pod reassignment already
//! follows the decided rule (DR-06): any change to an issue's pod — a
//! first assignment included — is refused while the issue has an active
//! run.
//!
//! The rule order is the operation's order (DR-26, design §5.2):
//!
//! 1. git-sync lock (DR-05 policy)
//! 2. start/target dates
//! 3. assigned pod (project, deletion, active-run change)
//! 4. dedicated runner (`validate_execution_target`)
//! 5. agent executor (unknown, normalize, mid-flight)
//! 6. work type (normalize, registry)
//! 7. description HTML (policy, markdown conversion)
//! 8. assignees (project member filter)
//! 9. labels (project label filter)
//! 10. state
//! 11. parent
//! 12. estimate point
//!
//! The validator reads only `Patch::Set` values; the caller rejects
//! field-level violations (`Patch::Invalid` and `body_errors`) before
//! calling it. Every read goes through the injected [`Probes`] and runs
//! only when the rule order reaches it.

use std::future::Future;
use std::pin::Pin;

use uuid::Uuid;

use crate::operations::error::{Field, FieldViolation, OpError, RuleViolation};
use crate::operations::issue::change::{violation, Description, IssueChange, Patch};

/// Sync-locked message (web `validate()`, `_LOCKED_ISSUE_FIELDS`).
pub const SYNC_LOCKED_MESSAGE: &str = "This field is synced from a Git provider and is read-only. \
     Unbind the project's repository to edit.";

/// Non-field date message.
pub const DATES_MESSAGE: &str = "Start date cannot exceed target date";

/// Pod messages.
pub const POD_DIFFERENT_PROJECT_MESSAGE: &str = "pod is in a different project";
pub const POD_DELETED_MESSAGE: &str = "pod has been deleted";
pub const POD_REASSIGN_MESSAGE: &str = "cannot reassign pod while the issue has an active run";

/// Executor messages.
pub const EXECUTOR_UNKNOWN_MESSAGE: &str = "unknown agent executor";
pub const EXECUTOR_MID_FLIGHT_MESSAGE: &str =
    "cannot change the execution target while the issue has an active run";

/// The web PUT missing-context (`project_id`) `KeyError` detail: the web
/// handler answers `400 {"error": "The required key does not exist."}`.
pub const CONTEXT_MISSING_MESSAGE: &str = "The required key does not exist.";

/// How the object-level validator resolves a remaining difference between
/// the former frontend rule sets. The pod reassignment rule is already
/// decided (the v1 rule on every frontend) and is not a policy choice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Policy {
    /// DR-05: refuse edits to the git-synced fields when the issue is
    /// actively synced. Every frontend enables it (the stricter rule).
    pub git_sync_lock: bool,
    /// DR-23: how HTML is checked.
    pub html_check: HtmlCheck,
    /// DR-21: refuse a tombstoned pod with the web message. v1's field
    /// pass rejects a tombstone before validation, so the check is off
    /// there.
    pub deleted_pod_message: bool,
}

/// The HTML-checking rule of a frontend copy (DR-23).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HtmlCheck {
    /// Sanitizer only, truthy HTML (web).
    SanitizerOnly,
    /// lxml round-trip, then the sanitizer; both skipped when the HTML
    /// came from markdown input (v1).
    RoundTripThenSanitizer,
}

impl Policy {
    /// The former web rule set.
    pub const WEB: Self = Self {
        git_sync_lock: true,
        html_check: HtmlCheck::SanitizerOnly,
        deleted_pod_message: true,
    };

    /// The former v1 rule set (shared by MCP). The git-sync lock now
    /// applies here too (DR-05).
    pub const V1: Self = Self {
        git_sync_lock: true,
        html_check: HtmlCheck::RoundTripThenSanitizer,
        deleted_pod_message: false,
    };
}

/// The request scope the object-level checks resolve against.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Context {
    /// `context["project_id"]`: web PUT lacks it (`None`), which makes a
    /// non-empty assignee list the missing-context error and scoped
    /// existence checks miss.
    pub project_id: Option<Uuid>,
    /// v1 scopes parent/estimate checks by workspace as well; web does
    /// not carry one.
    pub workspace_id: Option<Uuid>,
    /// `context.get("allow_triage_state", False)`.
    pub allow_triage_state: bool,
}

impl Context {
    /// A project-scoped context with no workspace and the default
    /// non-triage state scope.
    pub const fn project(project_id: Uuid) -> Self {
        Self {
            project_id: Some(project_id),
            workspace_id: None,
            allow_triage_state: false,
        }
    }

    /// A project- and workspace-scoped context (v1).
    pub const fn project_workspace(project_id: Uuid, workspace_id: Uuid) -> Self {
        Self {
            project_id: Some(project_id),
            workspace_id: Some(workspace_id),
            allow_triage_state: false,
        }
    }

    /// The context-less web PUT scope.
    pub const fn missing_project() -> Self {
        Self {
            project_id: None,
            workspace_id: None,
            allow_triage_state: false,
        }
    }
}

/// The locked-field values the git-sync lock compares against.
#[derive(Debug, Clone, PartialEq)]
pub struct LockedValues<'a> {
    pub name: &'a str,
    pub description_html: &'a str,
    pub description_json: &'a serde_json::Value,
    pub description_stripped: Option<&'a str>,
}

/// The existing issue an update validates against (`None` on create).
#[derive(Debug, Clone, PartialEq)]
pub struct Instance<'a> {
    /// The issue id the active-run and git-sync probes read.
    pub id: Uuid,
    /// The issue's project (the pod check falls back to it when the
    /// context has no project id).
    pub project_id: Uuid,
    /// `instance.assigned_pod_id`, for the pod-change rule.
    pub assigned_pod_id: Option<Uuid>,
    /// `instance.agent_executor`, for the executor mid-flight rule.
    pub agent_executor: Option<&'a str>,
    /// `instance.external_source`, for the git-sync lock.
    pub external_source: Option<&'a str>,
    /// The `is_synced` annotation when the queryset carries it.
    pub annotated_is_synced: Option<bool>,
    /// The locked columns' stored values.
    pub locked: LockedValues<'a>,
}

/// The pod columns the object-level pod rules read. The probe resolves
/// tombstones too (web's `Pod.all_objects`), so the deleted message can
/// fire.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PodInfo {
    /// `pod.project_id`.
    pub project_id: Uuid,
    /// Whether `pod.deleted_at is not None`.
    pub deleted: bool,
}

/// The normalized values the object-level pass produces. A field's
/// presence is carried by the change: `Some` replaces the input, `None`
/// leaves it (and filtered lists fall back to the change's raw list).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Validated {
    /// Cleaned (or markdown-converted) HTML when the input had a truthy
    /// HTML channel.
    pub description_html: Option<String>,
    /// Normalized `work_type`: outer `None` = key absent, inner `None` =
    /// inherit (`null` / `""`).
    pub work_type: Option<Option<String>>,
    /// Surviving member ids when the input list was present and non-empty.
    pub assignee_ids: Option<Vec<Uuid>>,
    /// Surviving label ids when the input list was present and non-empty.
    pub label_ids: Option<Vec<Uuid>>,
    /// Normalized `agent_executor`: outer `None` = key absent, inner
    /// `None` = explicit clear.
    pub agent_executor: Option<Option<String>>,
}

/// A boxed probe future (the hook traits' convention; no new
/// dependency).
pub type ProbeFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Injected, lazy reads for the object-level validator.
///
/// Each method is called only when the rule order reaches it. The
/// operation implements these on its connection — the update
/// transaction's connection inside `apply` — and maps a failed read to
/// [`OpError::Internal`]. Validation refusals use `OpError::Rule`.
pub trait Probes {
    /// Whether a live git issue sync row exists for the issue.
    fn git_sync_exists(&self, issue_id: Uuid) -> ProbeFuture<'_, Result<bool, OpError>>;

    /// The pod row's project and tombstone flag, tombstone-inclusive.
    fn pod(&self, pod_id: Uuid) -> ProbeFuture<'_, Result<Option<PodInfo>, OpError>>;

    /// Whether the issue has an active agent run.
    fn has_active_run(&self, issue_id: Uuid) -> ProbeFuture<'_, Result<bool, OpError>>;

    /// Active project members (`role >= 15`), in the model's order.
    fn filter_assignees<'a>(
        &'a self,
        project_id: Uuid,
        ids: &'a [Uuid],
    ) -> ProbeFuture<'a, Result<Vec<Uuid>, OpError>>;

    /// Labels visible to the project scope. `None` is the context-less
    /// project filter (web PUT, DR-33).
    fn filter_labels<'a>(
        &'a self,
        project_id: Option<Uuid>,
        ids: &'a [Uuid],
    ) -> ProbeFuture<'a, Result<Vec<Uuid>, OpError>>;

    /// Whether the state exists under the context project and manager
    /// scope (`allow_triage_state` selects the triage manager).
    fn state_exists(&self, ctx: Context, state_id: Uuid) -> ProbeFuture<'_, Result<bool, OpError>>;

    /// Whether the parent issue exists under the context scope.
    fn parent_exists(
        &self,
        ctx: Context,
        parent_id: Uuid,
    ) -> ProbeFuture<'_, Result<bool, OpError>>;

    /// Whether the estimate point exists under the context scope.
    fn estimate_exists(
        &self,
        ctx: Context,
        estimate_id: Uuid,
    ) -> ProbeFuture<'_, Result<bool, OpError>>;

    /// The dedicated-runner E-checks (`validate_execution_target`): the
    /// refusal as [`OpError::Rule`], a read failure as
    /// [`OpError::Internal`].
    fn validate_runner(
        &self,
        issue_id: Option<Uuid>,
        runner_id: Option<Uuid>,
        pod_id: Option<Uuid>,
    ) -> ProbeFuture<'_, Result<(), OpError>>;

    /// Convert markdown to HTML (the v1 converter). `Err(message)` is
    /// the converter's 400 message keyed `description_markdown`.
    fn convert_markdown(&self, markdown: &str) -> Result<String, String>;
}

/// Validate the object-level rules of an issue change.
///
/// `instance` is `None` on create. Probes run only when reached; the
/// first failure returns immediately.
pub async fn validate<P: Probes + ?Sized>(
    change: &IssueChange,
    ctx: Context,
    instance: Option<&Instance<'_>>,
    policy: Policy,
    probes: &P,
) -> Result<Validated, OpError> {
    // 1. Git-sync lock (DR-05, on every frontend): only when the issue is
    // actively synced.
    if policy.git_sync_lock {
        if let Some(current) = instance {
            let synced = match current.external_source {
                Some(source) if !source.is_empty() => match current.annotated_is_synced {
                    Some(value) => value,
                    None => probes.git_sync_exists(current.id).await?,
                },
                _ => false,
            };
            if synced {
                let blocked = sync_locked_fields(change, current);
                if !blocked.is_empty() {
                    let violations: Vec<FieldViolation> = blocked
                        .into_iter()
                        .map(|field| violation(field, field.key(), SYNC_LOCKED_MESSAGE))
                        .collect();
                    return Err(OpError::Invalid(violations));
                }
            }
        }
    }

    // 2. Start/target dates: only when both are provided.
    if let (Patch::Set(Some(start)), Patch::Set(Some(target))) =
        (&change.start_date, &change.target_date)
    {
        if start > target {
            return Err(OpError::Rule(RuleViolation::StartExceedsTarget));
        }
    }

    let mut validated = Validated::default();

    // 3. Assigned pod (DR-06 decision: any pod change while a run is
    // active is refused, a first assignment included).
    if let Patch::Set(pod) = &change.assigned_pod {
        if let Some(pod) = pod {
            let info = probes.pod(pod.id).await?;
            let expected = ctx
                .project_id
                .or_else(|| instance.map(|current| current.project_id));
            match info {
                Some(info) => {
                    if expected.is_some_and(|project_id| info.project_id != project_id) {
                        return Err(OpError::Rule(RuleViolation::PodWrongProject));
                    }
                    if info.deleted && policy.deleted_pod_message {
                        let wire = change
                            .wire
                            .get(Field::AssignedPod)
                            .unwrap_or_else(|| Field::AssignedPod.key());
                        return Err(OpError::Invalid(vec![violation(
                            Field::AssignedPod,
                            wire,
                            POD_DELETED_MESSAGE,
                        )]));
                    }
                }
                // The field pass resolves and rejects a missing pod before
                // object validation; refuse it here if it still happens.
                None => return Err(OpError::Rule(RuleViolation::PodWrongProject)),
            }
        }
        if let Some(current) = instance {
            let new_pod = pod.map(|pod| pod.id);
            if new_pod != current.assigned_pod_id && probes.has_active_run(current.id).await? {
                return Err(OpError::Rule(RuleViolation::PodReassignActiveRun));
            }
        }
    }

    // 4. Dedicated runner E-checks: only when the runner key is present
    // (an explicit clear included).
    if let Patch::Set(runner) = &change.assigned_runner {
        let pod_id = match &change.assigned_pod {
            Patch::Set(Some(pod)) => Some(pod.id),
            _ => None,
        };
        probes
            .validate_runner(instance.map(|current| current.id), *runner, pod_id)
            .await?;
    }

    // 5. Agent executor: key presence, not truthiness.
    if let Patch::Set(executor) = &change.agent_executor {
        match executor {
            None => {
                // Explicit clear: `str(None)` vs the stored value.
                if let Some(current) = instance {
                    if current.agent_executor.is_some() && probes.has_active_run(current.id).await?
                    {
                        return Err(OpError::Rule(RuleViolation::ExecutorMidFlight));
                    }
                }
                validated.agent_executor = Some(None);
            }
            Some(value) => {
                let Some(kind) = pidash_types::agent_runs::normalize_executor_write(value) else {
                    return Err(OpError::Rule(RuleViolation::ExecutorUnknown));
                };
                let normalized = kind.value().to_owned();
                // The mid-flight rule compares the NORMALIZED write against
                // the stored value.
                if let Some(current) = instance {
                    if current.agent_executor != Some(normalized.as_str())
                        && probes.has_active_run(current.id).await?
                    {
                        return Err(OpError::Rule(RuleViolation::ExecutorMidFlight));
                    }
                }
                validated.agent_executor = Some(Some(normalized));
            }
        }
    }

    // 6. Work type: falsy normalizes to the inherit state, a truthy key
    // must be registered.
    validated.work_type = match &change.work_type {
        Patch::Absent | Patch::Invalid(_) => None,
        Patch::Set(None) => Some(None),
        Patch::Set(Some(key)) if key.is_empty() => Some(None),
        Patch::Set(Some(key)) => {
            if !crate::prompting::work_types::is_known(key) {
                return Err(OpError::Rule(RuleViolation::UnknownWorkType));
            }
            Some(Some(key.clone()))
        }
    };

    // 7. Description HTML (DR-23 policy).
    match &change.description {
        Patch::Set(description) => {
            if let Some(markdown) = description.markdown() {
                match probes.convert_markdown(markdown) {
                    Ok(html) => {
                        // The converter already sanitizes its output; both
                        // HTML checks are skipped for markdown input.
                        validated.description_html = Some(html);
                    }
                    Err(message) => {
                        let wire = change
                            .wire
                            .get(Field::Description)
                            .unwrap_or_else(|| Field::Description.key());
                        return Err(OpError::Invalid(vec![violation(
                            Field::Description,
                            wire,
                            message,
                        )]));
                    }
                }
            } else if let Some(html) = description.html() {
                match policy.html_check {
                    HtmlCheck::SanitizerOnly => {
                        if !html.is_empty() {
                            match crate::space::sanitize::sanitize_html(html) {
                                crate::space::sanitize::Sanitize::Clean(clean) => {
                                    validated.description_html = Some(clean);
                                }
                                crate::space::sanitize::Sanitize::Invalid => {
                                    return Err(OpError::Rule(RuleViolation::HtmlContentInvalid));
                                }
                            }
                        }
                    }
                    HtmlCheck::RoundTripThenSanitizer => {
                        let Some(roundtripped) = crate::html_normalize::lxml_roundtrip(html) else {
                            return Err(OpError::Rule(RuleViolation::InvalidHtml));
                        };
                        if !roundtripped.is_empty() {
                            match crate::space::sanitize::sanitize_html(&roundtripped) {
                                crate::space::sanitize::Sanitize::Clean(clean) => {
                                    validated.description_html = Some(clean);
                                }
                                crate::space::sanitize::Sanitize::Invalid => {
                                    return Err(OpError::Rule(RuleViolation::HtmlContentInvalid));
                                }
                            }
                        } else {
                            validated.description_html = Some(roundtripped);
                        }
                    }
                }
            }
        }
        Patch::Absent | Patch::Invalid(_) => {}
    }

    // 8. Assignee project filter: silent drop. A missing context project
    // is the web PUT missing-context error.
    if let Patch::Set(ids) = &change.assignees {
        if !ids.is_empty() {
            let Some(project_id) = ctx.project_id else {
                return Err(OpError::Rule(RuleViolation::Custom(
                    CONTEXT_MISSING_MESSAGE.to_owned(),
                )));
            };
            validated.assignee_ids = Some(probes.filter_assignees(project_id, ids).await?);
        }
    }

    // 9. Label project filter: silent drop.
    if let Patch::Set(ids) = &change.labels {
        if !ids.is_empty() {
            validated.label_ids = Some(probes.filter_labels(ctx.project_id, ids).await?);
        }
    }

    // 10. State project check: a clear (explicit null) runs no probe.
    if let Patch::Set(Some(state)) = &change.state {
        if !probes.state_exists(ctx, state.id).await? {
            return Err(OpError::Rule(RuleViolation::StateWrongProject));
        }
    }

    // 11. Parent scope check.
    if let Patch::Set(Some(parent)) = &change.parent {
        if !probes.parent_exists(ctx, parent.id).await? {
            return Err(OpError::Rule(RuleViolation::ParentWrongProject));
        }
    }

    // 12. Estimate point scope check.
    if let Patch::Set(Some(estimate_point)) = &change.estimate_point {
        if !probes.estimate_exists(ctx, *estimate_point).await? {
            return Err(OpError::Rule(RuleViolation::EstimatePointWrongProject));
        }
    }

    Ok(validated)
}

/// Locked fields the change actually changes, in the web kernel's
/// `_LOCKED_ISSUE_FIELDS` order. `description_binary` is not writable
/// through the typed change (DR-36), so it never blocks.
fn sync_locked_fields(change: &IssueChange, current: &Instance<'_>) -> Vec<Field> {
    let mut blocked = Vec::new();
    if let Patch::Set(name) = &change.name {
        if name != current.locked.name {
            blocked.push(Field::Name);
        }
    }
    let (html, json) = match &change.description {
        Patch::Set(Description::Html(html)) => (Some(html.as_str()), None),
        Patch::Set(Description::HtmlJson { html, json }) => (Some(html.as_str()), Some(json)),
        Patch::Set(Description::Json(json)) => (None, Some(json)),
        Patch::Set(Description::Markdown(_)) | Patch::Absent | Patch::Invalid(_) => (None, None),
    };
    if html.is_some_and(|value| value != current.locked.description_html) {
        blocked.push(Field::Other("description_html"));
    }
    if json.is_some_and(|value| value != current.locked.description_json) {
        blocked.push(Field::Other("description_json"));
    }
    if let Patch::Set(stripped) = &change.description_stripped {
        if stripped.as_deref() != current.locked.description_stripped {
            blocked.push(Field::DescriptionStripped);
        }
    }
    blocked
}

#[cfg(test)]
#[allow(clippy::field_reassign_with_default)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;

    use chrono::NaiveDate;
    use serde_json::json;

    use super::*;
    use crate::operations::issue::change::{Description, StateRef};

    fn uid(n: u128) -> Uuid {
        Uuid::from_u128(n)
    }

    fn date(year: i32, month: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(year, month, day).expect("valid date")
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    enum Call {
        GitSync(Uuid),
        Pod(Uuid),
        ActiveRun(Uuid),
        Assignees(Uuid, Vec<Uuid>),
        Labels(Option<Uuid>, Vec<Uuid>),
        State(Option<Uuid>, Uuid),
        Parent(Option<Uuid>, Uuid),
        Estimate(Option<Uuid>, Uuid),
        Runner(Option<Uuid>, Option<Uuid>, Option<Uuid>),
        Markdown(String),
    }

    struct Stub {
        git_sync: bool,
        pod: Option<PodInfo>,
        active_run: bool,
        filter_assignees: Option<Vec<Uuid>>,
        filter_labels: Option<Vec<Uuid>>,
        state: bool,
        parent: bool,
        estimate: bool,
        runner: Option<RuleViolation>,
        markdown: Result<String, String>,
        calls: Mutex<Vec<Call>>,
        active_run_calls: AtomicUsize,
    }

    impl Default for Stub {
        fn default() -> Self {
            Self {
                git_sync: false,
                pod: Some(PodInfo {
                    project_id: uid(1),
                    deleted: false,
                }),
                active_run: false,
                filter_assignees: None,
                filter_labels: None,
                state: true,
                parent: true,
                estimate: true,
                runner: None,
                markdown: Ok("<p>converted</p>".to_owned()),
                calls: Mutex::new(Vec::new()),
                active_run_calls: AtomicUsize::new(0),
            }
        }
    }

    impl Stub {
        fn push(&self, call: Call) {
            self.calls.lock().expect("lock").push(call);
        }

        fn calls(&self) -> Vec<Call> {
            self.calls.lock().expect("lock").clone()
        }
    }

    impl Probes for Stub {
        fn git_sync_exists(&self, issue_id: Uuid) -> ProbeFuture<'_, Result<bool, OpError>> {
            self.push(Call::GitSync(issue_id));
            let value = self.git_sync;
            Box::pin(async move { Ok(value) })
        }

        fn pod(&self, pod_id: Uuid) -> ProbeFuture<'_, Result<Option<PodInfo>, OpError>> {
            self.push(Call::Pod(pod_id));
            let value = self.pod;
            Box::pin(async move { Ok(value) })
        }

        fn has_active_run(&self, issue_id: Uuid) -> ProbeFuture<'_, Result<bool, OpError>> {
            self.active_run_calls.fetch_add(1, Ordering::SeqCst);
            self.push(Call::ActiveRun(issue_id));
            let value = self.active_run;
            Box::pin(async move { Ok(value) })
        }

        fn filter_assignees<'a>(
            &'a self,
            project_id: Uuid,
            ids: &'a [Uuid],
        ) -> ProbeFuture<'a, Result<Vec<Uuid>, OpError>> {
            self.push(Call::Assignees(project_id, ids.to_vec()));
            let value = self.filter_assignees.clone();
            let ids = ids.to_vec();
            Box::pin(async move { Ok(value.unwrap_or(ids)) })
        }

        fn filter_labels<'a>(
            &'a self,
            project_id: Option<Uuid>,
            ids: &'a [Uuid],
        ) -> ProbeFuture<'a, Result<Vec<Uuid>, OpError>> {
            self.push(Call::Labels(project_id, ids.to_vec()));
            let value = self.filter_labels.clone();
            let ids = ids.to_vec();
            Box::pin(async move { Ok(value.unwrap_or(ids)) })
        }

        fn state_exists(
            &self,
            ctx: Context,
            state_id: Uuid,
        ) -> ProbeFuture<'_, Result<bool, OpError>> {
            self.push(Call::State(ctx.project_id, state_id));
            let value = self.state;
            Box::pin(async move { Ok(value) })
        }

        fn parent_exists(
            &self,
            ctx: Context,
            parent_id: Uuid,
        ) -> ProbeFuture<'_, Result<bool, OpError>> {
            self.push(Call::Parent(ctx.project_id, parent_id));
            let value = self.parent;
            Box::pin(async move { Ok(value) })
        }

        fn estimate_exists(
            &self,
            ctx: Context,
            estimate_id: Uuid,
        ) -> ProbeFuture<'_, Result<bool, OpError>> {
            self.push(Call::Estimate(ctx.project_id, estimate_id));
            let value = self.estimate;
            Box::pin(async move { Ok(value) })
        }

        fn validate_runner(
            &self,
            issue_id: Option<Uuid>,
            runner_id: Option<Uuid>,
            pod_id: Option<Uuid>,
        ) -> ProbeFuture<'_, Result<(), OpError>> {
            self.push(Call::Runner(issue_id, runner_id, pod_id));
            let value = self.runner.clone();
            Box::pin(async move {
                match value {
                    Some(rule) => Err(OpError::Rule(rule)),
                    None => Ok(()),
                }
            })
        }

        fn convert_markdown(&self, markdown: &str) -> Result<String, String> {
            self.push(Call::Markdown(markdown.to_owned()));
            self.markdown.clone()
        }
    }

    fn instance<'a>(locked_json: &'a serde_json::Value) -> Instance<'a> {
        Instance {
            id: uid(100),
            project_id: uid(1),
            assigned_pod_id: None,
            agent_executor: None,
            external_source: None,
            annotated_is_synced: None,
            locked: LockedValues {
                name: "Old",
                description_html: "<p>old</p>",
                description_json: locked_json,
                description_stripped: Some("old"),
            },
        }
    }

    async fn run(
        change: &IssueChange,
        ctx: Context,
        instance: Option<&Instance<'_>>,
        policy: Policy,
        probes: &Stub,
    ) -> Result<Validated, OpError> {
        validate(change, ctx, instance, policy, probes).await
    }

    fn project() -> Context {
        Context::project(uid(1))
    }

    #[tokio::test]
    async fn empty_change_passes_and_touches_no_probe() {
        let probes = Stub::default();
        let locked = json!({});
        let current = instance(&locked);
        let validated = run(
            &IssueChange::default(),
            project(),
            Some(&current),
            Policy::WEB,
            &probes,
        )
        .await
        .expect("empty change passes");
        assert_eq!(validated, Validated::default());
        assert!(probes.calls().is_empty());
        assert_eq!(probes.active_run_calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn both_sanitizer_copies_agree() {
        use pidash_types::v1_assets::sticky::SanitizeOutcome;
        for html in [
            "<p>hi</p><script>bad</script>",
            "<div><p>x</p></div>",
            "plain text",
            "<a href=\"https://example.com\">link</a>",
        ] {
            let space = crate::space::sanitize::sanitize_html(html);
            let sticky = pidash_types::v1_assets::sticky::sanitize_html(html);
            match (space, sticky) {
                (
                    crate::space::sanitize::Sanitize::Clean(space),
                    SanitizeOutcome::Clean(sticky),
                ) => assert_eq!(space, sticky, "sanitizers agree on {html:?}"),
                (crate::space::sanitize::Sanitize::Invalid, SanitizeOutcome::Invalid) => {}
                _ => panic!("sanitizer copies disagree on {html:?}"),
            }
        }
    }

    #[tokio::test]
    async fn dates_refuse_only_when_both_are_set_and_start_exceeds_target() {
        let probes = Stub::default();
        let mut change = IssueChange::default();
        change.start_date = Patch::Set(Some(date(2026, 2, 1)));
        change.target_date = Patch::Set(Some(date(2026, 1, 1)));
        assert_eq!(
            run(&change, project(), None, Policy::WEB, &probes).await,
            Err(OpError::Rule(RuleViolation::StartExceedsTarget))
        );
        // One side only: no comparison.
        change.target_date = Patch::Absent;
        assert!(run(&change, project(), None, Policy::WEB, &probes)
            .await
            .is_ok());
        // Equal dates pass.
        change.start_date = Patch::Set(Some(date(2026, 1, 1)));
        change.target_date = Patch::Set(Some(date(2026, 1, 1)));
        assert!(run(&change, project(), None, Policy::WEB, &probes)
            .await
            .is_ok());
        // Explicit clears are not dates.
        change.start_date = Patch::Set(None);
        change.target_date = Patch::Set(None);
        assert!(run(&change, project(), None, Policy::WEB, &probes)
            .await
            .is_ok());
        assert!(probes.calls().is_empty());
    }

    #[tokio::test]
    async fn sync_lock_blocks_changed_locked_fields_in_kernel_order() {
        let probes = Stub {
            git_sync: true,
            ..Stub::default()
        };
        let locked_json = json!({"type": "doc"});
        let mut current = instance(&locked_json);
        current.external_source = Some("github");
        let mut change = IssueChange::default();
        change.name = Patch::Set("New".to_owned());
        change.description = Patch::Set(Description::HtmlJson {
            html: "<p>new</p>".to_owned(),
            json: json!({"type": "doc", "content": []}),
        });
        change.description_stripped = Patch::Set(Some("new".to_owned()));
        let error = run(&change, project(), Some(&current), Policy::WEB, &probes)
            .await
            .expect_err("locked fields block");
        let OpError::Invalid(violations) = error else {
            panic!("expected field violations, got {error:?}");
        };
        let fields: Vec<&str> = violations.iter().map(|v| v.field.key()).collect();
        assert_eq!(
            fields,
            [
                "name",
                "description_html",
                "description_json",
                "description_stripped"
            ]
        );
        for violation in &violations {
            assert_eq!(violation.wire.as_deref(), Some(violation.field.key()));
            assert_eq!(violation.message.as_deref(), Some(SYNC_LOCKED_MESSAGE));
        }
        assert_eq!(probes.calls(), vec![Call::GitSync(uid(100))]);
    }

    #[tokio::test]
    async fn sync_lock_ignores_unchanged_values_and_other_sources() {
        let probes = Stub {
            git_sync: true,
            ..Stub::default()
        };
        let locked_json = json!({"type": "doc"});
        let mut current = instance(&locked_json);
        current.external_source = Some("github");
        let mut change = IssueChange::default();
        change.name = Patch::Set("Old".to_owned());
        change.description = Patch::Set(Description::HtmlJson {
            html: "<p>old</p>".to_owned(),
            json: locked_json.clone(),
        });
        change.description_stripped = Patch::Set(Some("old".to_owned()));
        assert!(
            run(&change, project(), Some(&current), Policy::WEB, &probes)
                .await
                .is_ok()
        );

        // Explicit null description_stripped differs from a stored value.
        change.description_stripped = Patch::Set(None);
        assert!(matches!(
            run(&change, project(), Some(&current), Policy::WEB, &probes).await,
            Err(OpError::Invalid(_))
        ));

        // No external source: no probe.
        let probes = Stub {
            git_sync: true,
            ..Stub::default()
        };
        current.external_source = None;
        change.description_stripped = Patch::Set(Some("new".to_owned()));
        assert!(
            run(&change, project(), Some(&current), Policy::WEB, &probes)
                .await
                .is_ok()
        );
        assert!(probes.calls().is_empty());

        // Empty external source: no probe.
        current.external_source = Some("");
        assert!(
            run(&change, project(), Some(&current), Policy::WEB, &probes)
                .await
                .is_ok()
        );
        assert!(probes.calls().is_empty());

        // An annotated sync result short-circuits the probe.
        current.external_source = Some("github");
        current.annotated_is_synced = Some(false);
        assert!(
            run(&change, project(), Some(&current), Policy::WEB, &probes)
                .await
                .is_ok()
        );
        assert!(probes.calls().is_empty());
    }

    #[tokio::test]
    async fn v1_policy_applies_the_sync_lock() {
        let probes = Stub {
            git_sync: true,
            ..Stub::default()
        };
        let locked_json = json!({});
        let mut current = instance(&locked_json);
        current.external_source = Some("github");
        let mut change = IssueChange::default();
        change.name = Patch::Set("New".to_owned());
        let error = run(&change, project(), Some(&current), Policy::V1, &probes)
            .await
            .expect_err("v1 refuses edits to a synced field");
        let OpError::Invalid(violations) = error else {
            panic!("expected invalid field");
        };
        assert_eq!(violations.len(), 1);
        assert_eq!(violations[0].field, Field::Name);
        assert_eq!(violations[0].message.as_deref(), Some(SYNC_LOCKED_MESSAGE));
        assert_eq!(probes.calls(), vec![Call::GitSync(uid(100))]);

        // The lock is now shared by both frontends, so only an explicit
        // policy opt-out turns it off.
        let unlocked = Policy {
            git_sync_lock: false,
            ..Policy::V1
        };
        let probes = Stub {
            git_sync: true,
            ..Stub::default()
        };
        assert!(run(&change, project(), Some(&current), unlocked, &probes)
            .await
            .is_ok());
        assert!(probes.calls().is_empty());
    }

    #[tokio::test]
    async fn pod_project_mismatch_is_refused_before_the_active_run_probe() {
        let probes = Stub {
            pod: Some(PodInfo {
                project_id: uid(2),
                deleted: false,
            }),
            active_run: true,
            ..Stub::default()
        };
        let locked = json!({});
        let current = instance(&locked);
        let mut change = IssueChange::default();
        change.assigned_pod = Patch::Set(Some(crate::operations::issue::change::PodRef {
            id: uid(9),
        }));
        assert_eq!(
            run(&change, project(), Some(&current), Policy::WEB, &probes).await,
            Err(OpError::Rule(RuleViolation::PodWrongProject))
        );
        assert_eq!(
            probes.calls(),
            vec![Call::Pod(uid(9))],
            "active-run probe must not run after a pure failure"
        );
    }

    #[tokio::test]
    async fn deleted_pod_message_is_web_policy_only() {
        let probes = Stub {
            pod: Some(PodInfo {
                project_id: uid(1),
                deleted: true,
            }),
            ..Stub::default()
        };
        let locked = json!({});
        let current = instance(&locked);
        let mut change = IssueChange::default();
        change.assigned_pod = Patch::Set(Some(crate::operations::issue::change::PodRef {
            id: uid(9),
        }));
        change.wire.set(Field::AssignedPod, "assigned_pod_id");
        let error = run(&change, project(), Some(&current), Policy::WEB, &probes)
            .await
            .expect_err("deleted pod refused on web");
        let OpError::Invalid(violations) = error else {
            panic!("expected field violation, got {error:?}");
        };
        assert_eq!(violations.len(), 1);
        assert_eq!(violations[0].field, Field::AssignedPod);
        assert_eq!(violations[0].wire.as_deref(), Some("assigned_pod_id"));
        assert_eq!(violations[0].message.as_deref(), Some(POD_DELETED_MESSAGE));

        // v1 policy has no deleted check; same pod as stored, no change.
        let locked = json!({});
        let mut current = instance(&locked);
        current.assigned_pod_id = Some(uid(9));
        assert!(run(&change, project(), Some(&current), Policy::V1, &probes)
            .await
            .is_ok());
    }

    #[tokio::test]
    async fn pod_change_refuses_while_a_run_is_active_even_on_first_assignment() {
        let locked = json!({});
        let mut change = IssueChange::default();
        change.assigned_pod = Patch::Set(Some(crate::operations::issue::change::PodRef {
            id: uid(9),
        }));

        // First assignment (instance had no pod) while active: refused
        // under the decided v1 rule on the web policy too.
        let current = instance(&locked);
        let probes = Stub {
            active_run: true,
            ..Stub::default()
        };
        assert_eq!(
            run(&change, project(), Some(&current), Policy::WEB, &probes).await,
            Err(OpError::Rule(RuleViolation::PodReassignActiveRun))
        );
        assert_eq!(
            probes.calls(),
            vec![Call::Pod(uid(9)), Call::ActiveRun(uid(100))]
        );

        // No active run: accepted.
        let probes = Stub::default();
        assert!(
            run(&change, project(), Some(&current), Policy::WEB, &probes)
                .await
                .is_ok()
        );

        // Same pod as stored: no active-run probe.
        let mut current = instance(&locked);
        current.assigned_pod_id = Some(uid(9));
        let probes = Stub {
            active_run: true,
            ..Stub::default()
        };
        assert!(
            run(&change, project(), Some(&current), Policy::WEB, &probes)
                .await
                .is_ok()
        );
        assert_eq!(probes.calls(), vec![Call::Pod(uid(9))]);

        // Clear under active run: refused.
        change.assigned_pod = Patch::Set(None);
        current.assigned_pod_id = Some(uid(9));
        let probes = Stub {
            active_run: true,
            ..Stub::default()
        };
        assert_eq!(
            run(&change, project(), Some(&current), Policy::WEB, &probes).await,
            Err(OpError::Rule(RuleViolation::PodReassignActiveRun))
        );
        assert_eq!(probes.calls(), vec![Call::ActiveRun(uid(100))]);

        // Clear when no pod is stored: no change, no probe.
        current.assigned_pod_id = None;
        let probes = Stub {
            active_run: true,
            ..Stub::default()
        };
        assert!(
            run(&change, project(), Some(&current), Policy::WEB, &probes)
                .await
                .is_ok()
        );
        assert!(probes.calls().is_empty());

        // Create has no stored row to reassign: no active-run probe.
        let probes = Stub {
            active_run: true,
            ..Stub::default()
        };
        change.assigned_pod = Patch::Set(Some(crate::operations::issue::change::PodRef {
            id: uid(9),
        }));
        assert!(run(&change, project(), None, Policy::WEB, &probes)
            .await
            .is_ok());
        assert_eq!(probes.calls(), vec![Call::Pod(uid(9))]);
    }

    #[tokio::test]
    async fn pod_project_check_falls_back_to_the_instance_project() {
        let probes = Stub {
            pod: Some(PodInfo {
                project_id: uid(1),
                deleted: false,
            }),
            ..Stub::default()
        };
        let locked = json!({});
        let mut current = instance(&locked);
        current.project_id = uid(1);
        let mut change = IssueChange::default();
        change.assigned_pod = Patch::Set(Some(crate::operations::issue::change::PodRef {
            id: uid(9),
        }));
        // PUT passes a context without project_id; the instance project
        // still scopes the pod check (web).
        assert!(run(
            &change,
            Context::missing_project(),
            Some(&current),
            Policy::WEB,
            &probes
        )
        .await
        .is_ok());
    }

    #[tokio::test]
    async fn runner_probe_runs_on_present_key_including_clear_and_uses_change_pod() {
        let locked = json!({});
        let current = instance(&locked);
        let probes = Stub {
            runner: Some(RuleViolation::RunnerNotFound),
            ..Stub::default()
        };
        let mut change = IssueChange::default();
        change.assigned_runner = Patch::Set(Some(uid(7)));
        change.assigned_pod = Patch::Set(Some(crate::operations::issue::change::PodRef {
            id: uid(9),
        }));
        assert_eq!(
            run(&change, project(), Some(&current), Policy::WEB, &probes).await,
            Err(OpError::Rule(RuleViolation::RunnerNotFound))
        );
        assert_eq!(
            probes.calls(),
            vec![
                Call::Pod(uid(9)),
                Call::ActiveRun(uid(100)),
                Call::Runner(Some(uid(100)), Some(uid(7)), Some(uid(9)))
            ]
        );

        // Explicit clear still runs the E-check, with pod_id from the
        // change only (None when the pod is absent even if the instance
        // has one).
        let probes = Stub::default();
        let mut current = instance(&locked);
        current.assigned_pod_id = Some(uid(9));
        change.assigned_pod = Patch::Absent;
        change.assigned_runner = Patch::Set(None);
        assert!(run(&change, project(), Some(&current), Policy::V1, &probes)
            .await
            .is_ok());
        assert_eq!(
            probes.calls(),
            vec![Call::Runner(Some(uid(100)), None, None)]
        );

        // Absent runner key: no probe.
        let probes = Stub::default();
        change.assigned_runner = Patch::Absent;
        assert!(
            run(&change, project(), Some(&current), Policy::WEB, &probes)
                .await
                .is_ok()
        );
        assert!(probes.calls().is_empty());
    }

    #[tokio::test]
    async fn pod_failure_returns_before_the_runner_probe() {
        let probes = Stub {
            pod: Some(PodInfo {
                project_id: uid(2),
                deleted: false,
            }),
            runner: Some(RuleViolation::RunnerNotFound),
            ..Stub::default()
        };
        let locked = json!({});
        let current = instance(&locked);
        let mut change = IssueChange::default();
        change.assigned_pod = Patch::Set(Some(crate::operations::issue::change::PodRef {
            id: uid(9),
        }));
        change.assigned_runner = Patch::Set(Some(uid(7)));
        assert_eq!(
            run(&change, project(), Some(&current), Policy::WEB, &probes).await,
            Err(OpError::Rule(RuleViolation::PodWrongProject))
        );
        assert_eq!(probes.calls(), vec![Call::Pod(uid(9))]);
    }

    #[tokio::test]
    async fn executor_unknown_normalizes_and_guards_mid_flight() {
        let locked = json!({});
        let mut change = IssueChange::default();
        change.agent_executor = Patch::Set(Some("bogus".to_owned()));
        let probes = Stub::default();
        assert_eq!(
            run(&change, project(), None, Policy::WEB, &probes).await,
            Err(OpError::Rule(RuleViolation::ExecutorUnknown))
        );
        assert!(probes.calls().is_empty());

        // Deprecated choice normalizes to local_runner; a different stored
        // value with an active run is the mid-flight refusal.
        change.agent_executor = Patch::Set(Some("managed_runner".to_owned()));
        let current = instance(&locked);
        let probes = Stub {
            active_run: true,
            ..Stub::default()
        };
        assert_eq!(
            run(&change, project(), Some(&current), Policy::WEB, &probes).await,
            Err(OpError::Rule(RuleViolation::ExecutorMidFlight))
        );
        assert_eq!(probes.calls(), vec![Call::ActiveRun(uid(100))]);

        // Stored value already equals the normalized write: no probe.
        let mut current = instance(&locked);
        current.agent_executor = Some("local_runner");
        let probes = Stub {
            active_run: true,
            ..Stub::default()
        };
        let validated = run(&change, project(), Some(&current), Policy::WEB, &probes)
            .await
            .expect("same stored value passes");
        assert_eq!(
            validated.agent_executor,
            Some(Some("local_runner".to_owned()))
        );
        assert!(probes.calls().is_empty());

        // Explicit clear against a stored value with an active run.
        change.agent_executor = Patch::Set(None);
        let mut current = instance(&locked);
        current.agent_executor = Some("local_runner");
        let probes = Stub {
            active_run: true,
            ..Stub::default()
        };
        assert_eq!(
            run(&change, project(), Some(&current), Policy::WEB, &probes).await,
            Err(OpError::Rule(RuleViolation::ExecutorMidFlight))
        );
        // Clear when nothing is stored: no probe, normalized clear.
        current.agent_executor = None;
        let probes = Stub::default();
        let validated = run(&change, project(), Some(&current), Policy::WEB, &probes)
            .await
            .expect("clear passes");
        assert_eq!(validated.agent_executor, Some(None));
        assert!(probes.calls().is_empty());
    }

    #[tokio::test]
    async fn pod_and_executor_mid_flight_each_issue_their_active_run_probe() {
        let locked = json!({});
        let current = instance(&locked);
        let mut change = IssueChange::default();
        change.assigned_pod = Patch::Set(Some(crate::operations::issue::change::PodRef {
            id: uid(9),
        }));
        change.agent_executor = Patch::Set(Some("local_runner".to_owned()));
        let probes = Stub {
            active_run: false,
            ..Stub::default()
        };
        assert!(
            run(&change, project(), Some(&current), Policy::WEB, &probes)
                .await
                .is_ok()
        );
        assert_eq!(probes.active_run_calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn work_type_normalizes_and_checks_registry() {
        let probes = Stub::default();
        let mut change = IssueChange::default();
        change.work_type = Patch::Set(None);
        assert_eq!(
            run(&change, project(), None, Policy::WEB, &probes)
                .await
                .expect("null inherits")
                .work_type,
            Some(None)
        );
        change.work_type = Patch::Set(Some(String::new()));
        assert_eq!(
            run(&change, project(), None, Policy::WEB, &probes)
                .await
                .expect("empty inherits")
                .work_type,
            Some(None)
        );
        change.work_type = Patch::Set(Some("software".to_owned()));
        assert_eq!(
            run(&change, project(), None, Policy::WEB, &probes)
                .await
                .expect("known work type")
                .work_type,
            Some(Some("software".to_owned()))
        );
        change.work_type = Patch::Set(Some("nope".to_owned()));
        assert_eq!(
            run(&change, project(), None, Policy::WEB, &probes).await,
            Err(OpError::Rule(RuleViolation::UnknownWorkType))
        );
    }

    #[tokio::test]
    async fn web_html_policy_sanitizes_truthy_html_and_skips_empty() {
        let probes = Stub::default();
        let mut change = IssueChange::default();
        change.description = Patch::Set(Description::Html(
            "<p>hi</p><script>alert(1)</script>".to_owned(),
        ));
        let validated = run(&change, project(), None, Policy::WEB, &probes)
            .await
            .expect("valid html");
        let cleaned = validated.description_html.expect("cleaned html");
        assert!(cleaned.contains("<p>hi</p>"));
        assert!(!cleaned.contains("script"));

        // Empty HTML leaves the stored value untouched (no replacement).
        change.description = Patch::Set(Description::Html(String::new()));
        let validated = run(&change, project(), None, Policy::WEB, &probes)
            .await
            .expect("empty html passes");
        assert_eq!(validated.description_html, None);

        // JSON-only description has no HTML check.
        change.description = Patch::Set(Description::Json(json!({"type": "doc"})));
        let validated = run(&change, project(), None, Policy::WEB, &probes)
            .await
            .expect("json passes");
        assert_eq!(validated.description_html, None);

        // HtmlJson validates the HTML channel.
        change.description = Patch::Set(Description::HtmlJson {
            html: "<p>x</p><script>bad</script>".to_owned(),
            json: json!({"type": "doc"}),
        });
        let validated = run(&change, project(), None, Policy::WEB, &probes)
            .await
            .expect("html+json passes");
        assert!(!validated
            .description_html
            .expect("cleaned html")
            .contains("script"));
    }

    #[tokio::test]
    async fn v1_html_policy_round_trips_then_sanitizes() {
        let probes = Stub::default();
        let mut change = IssueChange::default();
        // Empty HTML fails the lxml round-trip under the v1 policy.
        change.description = Patch::Set(Description::Html(String::new()));
        assert_eq!(
            run(&change, project(), None, Policy::V1, &probes).await,
            Err(OpError::Rule(RuleViolation::InvalidHtml))
        );
        // Valid HTML is round-tripped and sanitized.
        change.description = Patch::Set(Description::Html(
            "<div><p>hi</p><script>bad</script></div>".to_owned(),
        ));
        let validated = run(&change, project(), None, Policy::V1, &probes)
            .await
            .expect("valid html");
        let cleaned = validated.description_html.expect("cleaned html");
        assert!(!cleaned.contains("script"));
        assert!(cleaned.contains("<p>hi</p>"));
    }

    #[tokio::test]
    async fn markdown_converts_skips_html_checks_and_reports_converter_errors() {
        let mut change = IssueChange::default();
        change.description = Patch::Set(Description::Markdown("**hi**".to_owned()));
        change.wire.set(Field::Description, "description_markdown");
        let probes = Stub {
            markdown: Ok("<p><strong>hi</strong></p>".to_owned()),
            ..Stub::default()
        };
        let validated = run(&change, project(), None, Policy::V1, &probes)
            .await
            .expect("markdown converts");
        assert_eq!(
            validated.description_html.as_deref(),
            Some("<p><strong>hi</strong></p>")
        );
        assert_eq!(
            probes.calls(),
            vec![Call::Markdown("**hi**".to_owned())],
            "converted markdown skips the lxml and sanitizer checks"
        );

        let probes = Stub {
            markdown: Err("HTML content exceeds maximum size limit (10MB)".to_owned()),
            ..Stub::default()
        };
        let error = run(&change, project(), None, Policy::V1, &probes)
            .await
            .expect_err("converter failure");
        let OpError::Invalid(violations) = error else {
            panic!("expected field violation, got {error:?}");
        };
        assert_eq!(violations.len(), 1);
        assert_eq!(violations[0].wire.as_deref(), Some("description_markdown"));
        assert_eq!(
            violations[0].message.as_deref(),
            Some("HTML content exceeds maximum size limit (10MB)")
        );
    }

    #[tokio::test]
    async fn assignees_and_labels_filter_silently_and_skip_empty_lists() {
        let probes = Stub {
            filter_assignees: Some(vec![uid(5)]),
            filter_labels: Some(vec![]),
            ..Stub::default()
        };
        let mut change = IssueChange::default();
        change.assignees = Patch::Set(vec![uid(4), uid(5)]);
        change.labels = Patch::Set(vec![uid(6)]);
        let validated = run(&change, project(), None, Policy::WEB, &probes)
            .await
            .expect("filters apply");
        assert_eq!(validated.assignee_ids, Some(vec![uid(5)]));
        assert_eq!(validated.label_ids, Some(vec![]));
        assert_eq!(
            probes.calls(),
            vec![
                Call::Assignees(uid(1), vec![uid(4), uid(5)]),
                Call::Labels(Some(uid(1)), vec![uid(6)]),
            ]
        );

        // Empty lists skip both probes and leave the raw lists to the
        // caller.
        let probes = Stub::default();
        change.assignees = Patch::Set(vec![]);
        change.labels = Patch::Set(vec![]);
        let validated = run(&change, project(), None, Policy::WEB, &probes)
            .await
            .expect("empty lists pass");
        assert_eq!(validated.assignee_ids, None);
        assert_eq!(validated.label_ids, None);
        assert!(probes.calls().is_empty());
    }

    #[tokio::test]
    async fn missing_context_project_makes_non_empty_assignees_the_key_error() {
        let probes = Stub::default();
        let mut change = IssueChange::default();
        change.assignees = Patch::Set(vec![uid(4)]);
        assert_eq!(
            run(
                &change,
                Context::missing_project(),
                None,
                Policy::WEB,
                &probes
            )
            .await,
            Err(OpError::Rule(RuleViolation::Custom(
                CONTEXT_MISSING_MESSAGE.to_owned()
            )))
        );
        assert!(probes.calls().is_empty());

        // Labels still run with the context-less filter (web PUT DR-33).
        change.assignees = Patch::Absent;
        change.labels = Patch::Set(vec![uid(6)]);
        let validated = run(
            &change,
            Context::missing_project(),
            None,
            Policy::WEB,
            &probes,
        )
        .await
        .expect("labels filter with no project");
        assert_eq!(validated.label_ids, Some(vec![uid(6)]));
        assert_eq!(probes.calls(), vec![Call::Labels(None, vec![uid(6)])]);
    }

    #[tokio::test]
    async fn state_parent_and_estimate_checks_skip_clears_and_absent_keys() {
        let probes = Stub {
            state: false,
            ..Stub::default()
        };
        let mut change = IssueChange::default();
        change.state = Patch::Set(Some(StateRef { id: uid(8) }));
        assert_eq!(
            run(&change, project(), None, Policy::WEB, &probes).await,
            Err(OpError::Rule(RuleViolation::StateWrongProject))
        );
        assert_eq!(probes.calls(), vec![Call::State(Some(uid(1)), uid(8))]);

        change.state = Patch::Set(None);
        let probes = Stub::default();
        assert!(run(&change, project(), None, Policy::WEB, &probes)
            .await
            .is_ok());
        assert!(probes.calls().is_empty());

        let probes = Stub {
            parent: false,
            ..Stub::default()
        };
        change = IssueChange::default();
        change.parent = Patch::Set(Some(crate::operations::issue::change::IssueRef {
            id: uid(8),
        }));
        assert_eq!(
            run(&change, project(), None, Policy::WEB, &probes).await,
            Err(OpError::Rule(RuleViolation::ParentWrongProject))
        );
        assert_eq!(probes.calls(), vec![Call::Parent(Some(uid(1)), uid(8))]);

        let probes = Stub {
            estimate: false,
            ..Stub::default()
        };
        change = IssueChange::default();
        change.estimate_point = Patch::Set(Some(uid(8)));
        assert_eq!(
            run(&change, project(), None, Policy::WEB, &probes).await,
            Err(OpError::Rule(RuleViolation::EstimatePointWrongProject))
        );
        assert_eq!(probes.calls(), vec![Call::Estimate(Some(uid(1)), uid(8))]);

        // Explicit clears never probe.
        let probes = Stub::default();
        change.parent = Patch::Set(None);
        change.estimate_point = Patch::Set(None);
        assert!(run(&change, project(), None, Policy::WEB, &probes)
            .await
            .is_ok());
        assert!(probes.calls().is_empty());
    }

    #[tokio::test]
    async fn rule_order_is_the_operation_order() {
        // Every later rule is armed to fail; each earlier one wins.
        let locked_json = json!({});
        let mut current = instance(&locked_json);
        current.external_source = Some("github");
        current.agent_executor = Some("local_runner");
        current.locked.description_html = "";
        let mut change = IssueChange::default();
        change.name = Patch::Set("New".to_owned());
        change.start_date = Patch::Set(Some(date(2026, 2, 1)));
        change.target_date = Patch::Set(Some(date(2026, 1, 1)));
        change.assigned_pod = Patch::Set(Some(crate::operations::issue::change::PodRef {
            id: uid(9),
        }));
        change.assigned_runner = Patch::Set(Some(uid(7)));
        change.agent_executor = Patch::Set(Some("bogus".to_owned()));
        change.work_type = Patch::Set(Some("nope".to_owned()));
        change.description = Patch::Set(Description::Html(String::new()));
        change.assignees = Patch::Set(vec![uid(4)]);
        change.labels = Patch::Set(vec![uid(6)]);
        change.state = Patch::Set(Some(StateRef { id: uid(8) }));
        change.parent = Patch::Set(Some(crate::operations::issue::change::IssueRef {
            id: uid(8),
        }));
        change.estimate_point = Patch::Set(Some(uid(8)));

        let probes = Stub {
            git_sync: true,
            pod: Some(PodInfo {
                project_id: uid(2),
                deleted: false,
            }),
            runner: Some(RuleViolation::RunnerNotFound),
            filter_assignees: Some(vec![]),
            filter_labels: Some(vec![]),
            state: false,
            parent: false,
            estimate: false,
            ..Stub::default()
        };

        // 1. sync lock
        assert!(matches!(
            run(&change, project(), Some(&current), Policy::WEB, &probes).await,
            Err(OpError::Invalid(_))
        ));
        // 2. dates
        change.name = Patch::Set("Old".to_owned());
        assert_eq!(
            run(&change, project(), Some(&current), Policy::WEB, &probes).await,
            Err(OpError::Rule(RuleViolation::StartExceedsTarget))
        );
        // 3. pod before runner/executor (the former v1 ran executor first)
        change.start_date = Patch::Set(None);
        change.target_date = Patch::Set(None);
        assert_eq!(
            run(&change, project(), Some(&current), Policy::WEB, &probes).await,
            Err(OpError::Rule(RuleViolation::PodWrongProject))
        );
        // 4. runner
        change.assigned_pod = Patch::Absent;
        assert_eq!(
            run(&change, project(), Some(&current), Policy::WEB, &probes).await,
            Err(OpError::Rule(RuleViolation::RunnerNotFound))
        );
        // 5. executor
        change.assigned_runner = Patch::Absent;
        assert_eq!(
            run(&change, project(), Some(&current), Policy::WEB, &probes).await,
            Err(OpError::Rule(RuleViolation::ExecutorUnknown))
        );
        // 6. work type
        change.agent_executor = Patch::Absent;
        assert_eq!(
            run(&change, project(), Some(&current), Policy::WEB, &probes).await,
            Err(OpError::Rule(RuleViolation::UnknownWorkType))
        );
        // 7. HTML (v1 lxml round-trip rejects empty HTML) before
        // assignees. The name was restored and the description reset to
        // the locked value, so the shared sync lock passes without a
        // probe.
        change.work_type = Patch::Absent;
        let saved_source = current.external_source;
        let saved_html = current.locked.description_html;
        current.external_source = None;
        current.locked.description_html = "";
        let probes_v1 = Stub {
            filter_assignees: Some(vec![]),
            filter_labels: Some(vec![]),
            state: false,
            parent: false,
            estimate: false,
            ..Stub::default()
        };
        assert_eq!(
            run(&change, project(), Some(&current), Policy::V1, &probes_v1).await,
            Err(OpError::Rule(RuleViolation::InvalidHtml))
        );
        assert!(probes_v1.calls().is_empty());
        current.external_source = saved_source;
        current.locked.description_html = saved_html;
        // 8. assignees before labels/state: a missing context project is
        // the step-8 error and runs no filter probe.
        let probes_missing = Stub::default();
        assert_eq!(
            run(
                &change,
                Context::missing_project(),
                Some(&current),
                Policy::WEB,
                &probes_missing
            )
            .await,
            Err(OpError::Rule(RuleViolation::Custom(
                CONTEXT_MISSING_MESSAGE.to_owned()
            )))
        );
        assert_eq!(probes_missing.calls(), vec![Call::GitSync(uid(100))]);
        // 9. labels run before state; 10. state fails.
        change.assignees = Patch::Absent;
        assert_eq!(
            run(&change, project(), Some(&current), Policy::WEB, &probes).await,
            Err(OpError::Rule(RuleViolation::StateWrongProject))
        );
        assert_eq!(
            probes.calls().last(),
            Some(&Call::State(Some(uid(1)), uid(8)))
        );
        // 11. parent
        change.state = Patch::Set(None);
        assert_eq!(
            run(&change, project(), Some(&current), Policy::WEB, &probes).await,
            Err(OpError::Rule(RuleViolation::ParentWrongProject))
        );
        // 12. estimate
        change.parent = Patch::Set(None);
        assert_eq!(
            run(&change, project(), Some(&current), Policy::WEB, &probes).await,
            Err(OpError::Rule(RuleViolation::EstimatePointWrongProject))
        );
    }
}

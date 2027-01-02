#![forbid(unsafe_code)]

//! Run-creation builders + parenting + handoff (D-12 L6, stage 5).
//!
//! Port of the creation core of `orchestration/service.py`
//! (`01a93e17`, all line numbers below are against that revision):
//!
//! * [`create_and_dispatch_run`] — `_create_and_dispatch_run` (`:735-830`).
//! * [`create_continuation_run`] — `_create_continuation_run` (`:443-525`).
//! * [`parent_for_next_run`] + [`select_parent_for_next_run`] —
//!   `parent_for_next_run` (`:110-154`).
//! * [`phase_kind_for_issue`] — `_phase_kind_for_issue` (`:157-167`).
//! * [`pinned_runner_for`] — `_pinned_runner_for` (`:528-547`).
//! * [`run_config_for_issue`] — `_run_config_for_issue` (`:550-566`).
//! * [`resolve_fallback_creator`] — `_resolve_fallback_creator` (`:303-316`).
//! * [`resolve_pod_for_issue`] — `_resolve_pod_for_issue` (`:319-338`).
//! * [`complete_project_move_handoff`] — `complete_project_move_handoff`
//!   (`:644-732`).
//! * [`create_project_move_handoff_run`] —
//!   `_create_project_move_handoff_run` (`:569-641`).
//!
//! Out of scope here (owned by siblings): the entry dispatchers
//! (`handle_issue_state_transition`, `handle_issue_comment`,
//! `dispatch_scheduler_run` — L7/L8), the clock (`scheduling` — L5), and
//! the relations/blockers reads (L3/L4, already in this module).
//!
//! # Seams
//!
//! This module executes no SQL, so — per the
//! `GitStore` precedent (`integrations/accounts.rs`) — every effect in
//! the Python control flow arrives through a seam trait, and the Python
//! order stays here, verbatim:
//!
//! * [`CreationSeam`] — one method per query shape (SQL text in the
//!   adjacent `*_SQL` consts, which the pool implementation must execute
//!   verbatim) plus the three `cloud_agent.creation` calls
//!   (`execution_fields`, `lock_cloud_creation_capacity`,
//!   `dispatch_after_commit` — D-11 L6, merged jobs-side). Services code
//!   must not call `jobs::run_dispatch` (the `jobs → services` edge is
//!   load-bearing; calling back would cycle), so the jobs-side
//!   `LiveCreationStore` (`pidash-jobs`, `orchestration/creation_jobs.rs`)
//!   implements this trait by delegating those three methods to the
//!   merged `jobs::run_dispatch` functions.
//! * [`FinalizeAgentRunSeam`] — the one-method seam for the
//!   `finalize_agent_run(run.id, FAILED, …)` call sites in this module.
//!   Finalization is runner D-15 (downstream of D-12 — no edge, it would
//!   deadlock); D-15 implements this trait later. L7 reuses it via its
//!   L6 edge.
//!
//! Prompt rendering (`build_first_turn`) runs here through the merged
//! same-crate [`prompting`][crate::prompting] pieces (`build_context` +
//! `build_first_turn` + `kind_for`): the seam preloads one
//! [`RenderBundle`] (the api prompt-preview fetch side, mirrored query
//! for query) and [`render_first_turn`] assembles + composes, mapping
//! the message-preserving [`PromptComposeError`][crate::prompting::composer::PromptComposeError]
//! onto the `render-failed` path exactly like the
//! `(PromptRenderError, RecipeNotFound, PromptRegistryError)` catch.
//!
//! # Transactions
//!
//! Python holds one `transaction.atomic()` per builder call (create,
//! finalize-or-render, prompt save, `dispatch_after_commit` capture). The
//! jobs-side driver opens one [`Transaction`][opendash_db::tx::Transaction],
//! runs the whole driver on it, commits, then drains the collected
//! dispatches via `dispatch_agent_run` (post-commit, never inline) — so
//! the lock→insert→save atomicity and the on-commit dispatch survive the
//! port. `execution_fields` runs on its own short transaction inside the
//! seam method (the inner atomic at `creation.py:55-70`).
//!
//! Fixture: `rust-api/fixtures/orchestration/fx06_creation/` (FX-ORCH-06),
//! replayed by the suite below (fake seam) and the jobs-side live suite.
//!
//! Ported bugs and quirks (translate, don't redesign):
//!
//! * The handoff replacement stamps no `phase_kind` (`:604-616` passes
//!   none — the column default `""` lands, unlike the `kind_for` stamp
//!   of the other two builders).
//! * A manual over-capacity `lock_cloud_creation_capacity` raise
//!   propagates (the `try` wraps `execution_fields` only) —
//!   [`CreationError::CapacityRefused`].
//! * `resume_parent_run` is a bare FK follow: a dangling id raises
//!   (`RelatedObjectDoesNotExist`) — [`CreationError::MissingRow`].
//! * The nested `atomic` in the handoff path is a savepoint; the port
//!   runs it flat on the same transaction (no partial-rollback path
//!   exists inside, so the difference is unobservable).

use std::collections::HashMap;

use chrono::{DateTime, Duration, Utc};
use serde_json::{Map, Value};
use sqlx::postgres::PgRow;
use sqlx::Row;
use uuid::Uuid;

use crate::runner_sessions::guards::HEARTBEAT_GRACE_SECS;

use opendash_db::agent_runs::status::{AgentRunStatus, AgentRunTrigger};
use opendash_db::orchestration::is_terminal_status;
use opendash_db::orchestration::runs::ACTIVE_STATUSES;
use opendash_db::runner_runs::agent_run;
use opendash_types::agent_runs::AgentExecutorKind;
pub use opendash_types::orchestration::PROJECT_MOVE_HANDOFF_CONFIG_KEY;
use opendash_types::orchestration::{
    ContinuationOutcome, PhaseConfig, StateRef, TransitionOutcome,
};

use crate::domain::project_repos::RenderedRepo;
use crate::domain::project_settings::AgentStages;
use crate::prompting::{cli, composer, context, recipes, work_types};
use crate::run_creation::UserFlags;

// ---------------------------------------------------------------------------
// Reasons, triggers, literals
// ---------------------------------------------------------------------------

/// `AgentRunTrigger.TICK` is the only automatic issue trigger
/// (`runner/models.py:273`, `AUTOMATIC_ISSUE_TRIGGERS`). The trigger is
/// the raw stored string: Django never validates the column on read,
/// so an unrecognized value is simply not a member (migration 0029:
/// neither human nor automatic).
pub fn is_automatic_issue_trigger(trigger: &str) -> bool {
    trigger == AgentRunTrigger::Tick.value()
}

/// `run_is_human_triggered` (`runner/models.py:279-281`): the trigger is
/// one of `HUMAN_TRIGGERS` (`models.py:259-266`: state_transition,
/// run_ai, comment_and_run, direct). Unrecognized values answer false,
/// as the `in` check does in Python.
pub fn is_human_triggered(trigger: &str) -> bool {
    [
        AgentRunTrigger::StateTransition.value(),
        AgentRunTrigger::RunAi.value(),
        AgentRunTrigger::CommentAndRun.value(),
        AgentRunTrigger::Direct.value(),
    ]
    .contains(&trigger)
}

/// The user whose overrides apply to the run (`composer.py:372-380`):
/// human-triggered runs resolve with `created_by`, automatic runs use
/// workspace + defaults only.
pub fn user_id_for_run(trigger: &str, created_by_id: Uuid) -> Option<String> {
    is_human_triggered(trigger).then(|| created_by_id.to_string())
}

/// The render-failure reason (`service.py:521,637,822`).
pub const REASON_RENDER_FAILED: &str = "render-failed";

/// The created reason (`service.py:525,830`).
pub const REASON_CREATED: &str = "created";

/// The `prompt_build_failed` error code (`service.py:514,631,818`).
pub const ERROR_CODE_PROMPT_BUILD_FAILED: &str = "prompt_build_failed";

/// The moved-again suppression marker (`service.py:693`).
pub const SUPPRESSED_ISSUE_MOVED_AGAIN: &str = "issue_moved_again";

/// `RunnerStatus.REVOKED` (`runner/models.py:183`): fixture-pinned
/// literal — runner models are unmerged (no D-13/D-15 edge).
pub const RUNNER_STATUS_REVOKED: &str = "revoked";
/// `RunnerStatus.OFFLINE` (`70d684af`): an offline runner is no longer
/// an eligible pin target, like a revoked one.
pub const RUNNER_STATUS_OFFLINE: &str = "offline";

/// `AgentRunStatus.QUEUED` for the INSERT literal.
pub const STATUS_QUEUED: &str = "queued";

/// New runs start unowned: `owner` stays NULL until assignment captures
/// `runner.owner` (`service.py:798`).
pub const OWNER_UNASSIGNED: Option<Uuid> = None;

// ---------------------------------------------------------------------------
// SQL: creation flow (executed verbatim by the jobs-side store)
// ---------------------------------------------------------------------------

/// The issue projection every unit reads (`service.py` passes full issue
/// rows; this projects the consumed columns). `$1` is the issue id.
pub const ISSUE_SELECT_SQL: &str = "SELECT id, workspace_id, project_id, state_id, parent_id, \
    created_by_id, assigned_pod_id, assigned_runner_id, agent_executor, work_type, git_work_branch, workpad, name, \
    description_stripped, priority, sequence_id, target_date FROM issues WHERE id = $1";

/// The project projection (`service.py` reads `issue.project` for the
/// executor scope, repo snapshot, creator fallback and clock policy).
/// `$1` is the project id.
pub const PROJECT_SELECT_SQL: &str = "SELECT id, workspace_id, identifier, name, description, \
    repo_url, base_branch, settings, default_agent_executor, project_lead_id, default_assignee_id, \
    agent_default_max_ticks, agent_default_interval_seconds, \
    agent_review_default_interval_seconds, agent_test_default_interval_seconds, \
    default_work_type FROM projects WHERE id = $1";

/// The state projection (registry reads `name` + `group` only). `$1` is
/// the state id.
pub const STATE_SELECT_SQL: &str = "SELECT id, name, \"group\" FROM states WHERE id = $1";

/// SeaORM form of [`STATE_SELECT_SQL`]: a state's `(name, group)` through
/// the plain manager (no soft-delete guard).
pub async fn state_name_group(
    db: &impl sea_orm::ConnectionTrait,
    state_id: Uuid,
) -> Result<Option<(String, String)>, sea_orm::DbErr> {
    use opendash_db::entity::states;
    use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QuerySelect};
    states::Entity::find()
        .select_only()
        .columns([states::Column::Name, states::Column::Group])
        .filter(states::Column::Id.eq(state_id))
        .into_tuple()
        .one(db)
        .await
}

/// The consumed `agent_run` projection for creation reads. Django
/// selects the full 39-column row; the L2 `READ_COLUMNS` projection
/// lacks `parent_run_id` / `run_config` / `phase_kind` /
/// `prompt_manifest` / `ended_at`, so creation projects its own.
pub const RUN_VIEW_COLUMNS: &[&str] = &[
    "id",
    "workspace_id",
    "created_by_id",
    "pod_id",
    "runner_id",
    "pinned_runner_id",
    "pin_kind",
    "parent_run_id",
    "work_item_id",
    "status",
    "trigger",
    "executor_kind",
    "phase_kind",
    "run_config",
    "tool_plan",
    "error_details",
    "failure_reason",
    "prompt",
    "prompt_manifest",
    "ended_at",
];

/// `_latest_prior_run` (`service.py:106-107`) over [`RUN_VIEW_COLUMNS`].
/// `$1` is the work-item id.
pub fn latest_prior_run_sql() -> String {
    format!(
        "SELECT {} FROM agent_run WHERE work_item_id = $1 ORDER BY created_at DESC LIMIT 1",
        RUN_VIEW_COLUMNS.join(", ")
    )
}

/// `_active_run_for` (`service.py:84-103`) over [`RUN_VIEW_COLUMNS`]:
/// the L2 [`ACTIVE_STATUSES`] set as a literal `IN` list, newest first.
/// `$1` is the work-item id.
pub fn active_run_sql() -> String {
    let statuses: Vec<String> = ACTIVE_STATUSES
        .iter()
        .map(|status| format!("'{}'", status.value()))
        .collect();
    format!(
        "SELECT {} FROM agent_run WHERE work_item_id = $1 AND status IN ({}) \
         ORDER BY created_at DESC LIMIT 1",
        RUN_VIEW_COLUMNS.join(", "),
        statuses.join(", ")
    )
}

/// One unlocked run row (`service.py:689` replacement lookup, resume
/// parent follow). `$1` is the run id.
pub fn run_select_sql() -> String {
    format!(
        "SELECT {} FROM agent_run WHERE id = $1",
        RUN_VIEW_COLUMNS.join(", ")
    )
}

/// The parent's runner for pinning (`service.py:538-540`:
/// `parent.runner`). `$1` is the runner id. The last three fields are
/// the #2903 engine facts: provisioning, pod_dispatch, and engine_paused
/// (`dm.engine_paused_by_owner = TRUE OR dm.engine_auto_pause_reason <> ''`)
/// — the locality-pin gate (`locality_pin_allowed`).
pub const RUNNER_SELECT_SQL: &str = "SELECT runner.id, runner.pod_id, runner.status, runner.last_heartbeat_at, runner.paused_at, runner.provisioning, runner.pod_dispatch, (dm.engine_paused_by_owner = TRUE OR dm.engine_auto_pause_reason <> '') AS engine_paused, runner.name FROM runner LEFT JOIN dev_machine dm ON dm.id = runner.dev_machine_id WHERE runner.id = $1";

/// The decoded [`RUNNER_SELECT_SQL`] row (`id, pod_id, status,
/// last_heartbeat_at, paused_at, provisioning, pod_dispatch,
/// engine_paused`).
pub type RunnerSelectRow = (
    Uuid,
    Uuid,
    String,
    Option<DateTime<Utc>>,
    Option<DateTime<Utc>>,
    String,
    String,
    bool,
    String,
);

/// The assigned pod (`service.py:329`): the default `Pod.objects`
/// manager excludes soft-deleted rows (`runner/models.py:42-49`). `$1`
/// is the pod id.
pub const ASSIGNED_POD_SELECT_SQL: &str =
    "SELECT id, project_id FROM pod WHERE id = $1 AND deleted_at IS NULL";

/// `Pod.default_for_project_id` (`runner/models.py:174-176`) under the
/// default manager: first live default pod of the project. `$1` is the
/// project id.
pub const DEFAULT_POD_SELECT_SQL: &str = "SELECT id, project_id FROM pod \
    WHERE project_id = $1 AND is_default AND deleted_at IS NULL \
    ORDER BY id LIMIT 1";

/// The hand-back lineage pointer (`service.py:152`): the ticker's
/// `resume_parent_run_id`, or NULL when the issue never armed a ticker.
/// `$1` is the issue id.
pub const TICKER_RESUME_SELECT_SQL: &str =
    "SELECT resume_parent_run_id FROM issue_agent_ticker WHERE issue_id = $1";

/// The unlocked work-item id read that opens the handoff
/// (`service.py:656-660`). `$1` is the run id.
pub const WORK_ITEM_ID_SELECT_SQL: &str = "SELECT work_item_id FROM agent_run WHERE id = $1";

/// The handoff issue lock (`service.py:664-669`): `Issue.all_objects`
/// (soft-deleted rows included — no `deleted_at` guard)
/// `select_for_update(of=("self",))`. `$1` is the issue id. The store
/// re-reads the project/state bundle for the locked row.
pub const ISSUE_LOCK_SQL: &str = "SELECT id FROM issues WHERE id = $1 FOR UPDATE OF issues";

/// The handoff source-run lock (`service.py:673-678`):
/// `select_for_update(of=("self",))` over [`RUN_VIEW_COLUMNS`]. `$1` is
/// the run id. Lock order is issue → run (`service.py:653-655`).
pub fn run_lock_sql() -> String {
    format!(
        "SELECT {} FROM agent_run WHERE id = $1 FOR UPDATE OF agent_run",
        RUN_VIEW_COLUMNS.join(", ")
    )
}

/// The full-row INSERT (`AgentRun.objects.create`, `service.py:478-495`,
/// `:604-616`, `:785-799`): Django inserts every concrete column, so
/// this lists every non-generated column in model order (the three
/// `JSONKeyBigIntegerField` generated columns and the
/// `JSONKeyTextField` `refusal_category` excluded). Fixed values
/// are literals (`queued`, `0`, `""`, `{}`, `[]`, NULLs); `$1..$14` and
/// `$15` (`pin_kind`, appended at the end) carry the caller-supplied
/// fields in [`NewAgentRun`] order, and `$16` the `work_type` stamp
/// (added after `phase_kind` in model order).
pub const RUN_INSERT_SQL: &str =
    "INSERT INTO agent_run (id, workspace_id, owner_id, created_by_id, \
    pod_id, runner_id, pinned_runner_id, work_item_id, scheduler_binding_id, parent_run_id, \
    status, executor_kind, dispatch_attempts, cancel_requested_at, cancel_reason, \
    tool_plan, terminal_hooks_applied_at, terminal_capacity_released_at, prompt, trigger, \
    prompt_manifest, phase_kind, work_type, run_config, required_capabilities, thread_id, agent_metadata, \
    lease_expires_at, done_payload, error_details, failure_reason, llm_model, usage, created_at, \
    assigned_at, started_at, ended_at, pin_kind) \
    VALUES ($1, $2, NULL, $3, $4, NULL, $5, $6, NULL, $7, 'queued', $8, 0, NULL, '', $10, \
    NULL, NULL, '', $11, NULL, $12, $16, $13, '[]', '', '{}', NULL, NULL, $9, '', '', '{}', $14, \
    NULL, NULL, NULL, $15)";

/// `parent.thread_id = ""; parent.save(update_fields=["thread_id"])`
/// (`service.py:494-495,896-897`, `pod_once`, §23.3): a one-shot pod run
/// starts a fresh agent session. Unsaved when the parent row has no
/// thread. `$1` is the run id.
pub const THREAD_CLEAR_SQL: &str =
    "UPDATE agent_run SET thread_id = '' WHERE id = $1 AND thread_id <> ''";

/// `run.save(update_fields=["prompt", "prompt_manifest"])`
/// (`service.py:522,639,824`). `$1`/`$2` are prompt/manifest, `$3` the
/// run id.
pub const PROMPT_UPDATE_SQL: &str =
    "UPDATE agent_run SET prompt = $1, prompt_manifest = $2 WHERE id = $3";

/// `source.save(update_fields=["run_config"])` (`service.py:696,707,731`).
/// `$1` is the config, `$2` the run id.
pub const RUN_CONFIG_UPDATE_SQL: &str = "UPDATE agent_run SET run_config = $1 WHERE id = $2";

/// The finalize lock (`agent_run_finalization.py:61`): first-writer-wins
/// — the row must still be non-terminal. `$1` is the run id; the
/// terminal set is a literal `NOT IN` list.
pub fn finalize_lock_sql() -> String {
    let terminal: Vec<String> = [
        AgentRunStatus::Completed,
        AgentRunStatus::Failed,
        AgentRunStatus::Cancelled,
        AgentRunStatus::Blocked,
        AgentRunStatus::Refused,
    ]
    .iter()
    .map(|status| format!("'{}'", status.value()))
    .collect();
    format!(
        "SELECT {} FROM agent_run WHERE id = $1 AND status NOT IN ({}) FOR UPDATE OF agent_run",
        RUN_VIEW_COLUMNS.join(", "),
        terminal.join(", ")
    )
}

/// The finalize write (`agent_run_finalization.py:52-71`):
/// `finalize_agent_run`'s `failure_reason` safety net for these FAILED
/// writes (PDASHOSS01-183): `classify(error, error_code=error_code)` —
/// no runner reason on the orchestration paths.
pub fn finalize_failure_reason(error_code: &str, error: &str) -> String {
    opendash_types::runner_runs::classify_failure(error, "", error_code)
        .value()
        .to_owned()
}

/// status/ended_at/terminal NULLs + the updates
/// (`error_code`, `error`), folded into `error_details` under the
/// finalize lock (PDASHOSS01-187), plus the `failure_reason` safety
/// net (PDASHOSS01-183, see [`finalize_failure_reason`]). `$1`
/// ended_at, `$2` the [`finalize_error_details_patch`], `$3`
/// failure_reason, `$4` the run id.
pub fn finalize_update_sql() -> String {
    format!(
        "UPDATE agent_run SET status = 'failed', ended_at = $1, \
         terminal_hooks_applied_at = NULL, \
         terminal_capacity_released_at = NULL, error_details = {}, \
         failure_reason = $3 WHERE id = $4",
        crate::runner_runs::finalization::error_details_merge_sql("$2")
    )
}

/// The `error_details` patch [`finalize_update_sql`] merges: the two
/// flat updates under their bag keys, an empty value as `null` (which
/// removes the key, like `merge_error_details`).
pub fn finalize_error_details_patch(error_code: &str, error: &str) -> Value {
    let text = |value: &str| {
        if value.is_empty() {
            Value::Null
        } else {
            Value::String(value.to_owned())
        }
    };
    serde_json::json!({
        agent_run::ERROR_DETAILS_CODE: text(error_code),
        agent_run::ERROR_DETAILS_MESSAGE: text(error),
    })
}

/// The bag a new run starts with: `{}`, or `{"code": …}` on the
/// managed waiting path that stamps a code at creation
/// (`cloud_agent/creation.py`, `fields["error_details"]`).
pub fn initial_error_details(error_code: &str) -> Value {
    agent_run::merge_error_details(
        &serde_json::json!({}),
        &[("error_code", Value::String(error_code.to_owned()))],
    )
}

/// Creator flags for the executor seam (`user_has_llm_config` reads
/// `is_active` / `is_bot`, `agent_execution.py:76`). `$1` is the user id.
pub const USER_FLAGS_SELECT_SQL: &str = "SELECT is_active, is_bot FROM users WHERE id = $1";

// ---------------------------------------------------------------------------
// SQL: render bundle (mirrors the api prompt-preview loaders)
// ---------------------------------------------------------------------------

/// `issue.labels` (`context.py:536`): the M2M manager filters only
/// through the label's default manager (`l.deleted_at IS NULL`) and
/// never through the link table, so soft-deleted links still render
/// and re-added labels repeat once per historical row (PB-2031).
/// Newest label first (`Label.Meta.ordering`, `-created_at`). `$1`
/// is the issue id.
pub const BUNDLE_LABELS_SQL: &str = "SELECT l.name FROM issue_labels il \
    JOIN labels l ON l.id = il.label_id \
    WHERE il.issue_id = $1 AND l.deleted_at IS NULL \
    ORDER BY l.created_at DESC";

/// `issue.assignees` (`context.py:537`): display name / email pairs.
/// The M2M manager never filters the link table's `deleted_at`, so
/// soft-deleted assignments still render and re-added assignees
/// repeat once per historical row (PB-2031). Newest user first
/// (`User.Meta.ordering`, `-created_at`; `db/models/user.py:137`).
/// `$1` is the issue id.
pub const BUNDLE_ASSIGNEES_SQL: &str = "SELECT u.display_name, u.email FROM issue_assignees ia \
    JOIN users u ON u.id = ia.assignee_id WHERE ia.issue_id = $1 \
    ORDER BY u.created_at DESC";

/// `State.objects.filter(project=…)` (`context.py:538-544`): triage and
/// hidden states excluded, `sequence` order. `$1` is the project id.
pub const BUNDLE_PROJECT_STATES_SQL: &str = "SELECT name, \"group\", description FROM states \
    WHERE project_id = $1 AND deleted_at IS NULL AND \"group\" != 'triage' AND is_hidden = FALSE ORDER BY sequence";

/// Direct children (`context.py:94-107`): live, non-triage,
/// non-archived, non-draft, oldest first. `$1` is the issue id.
pub const BUNDLE_CHILDREN_SQL: &str = "SELECT i.id, i.name, i.sequence_id, p.identifier, s.name \
    FROM issues i JOIN projects p ON p.id = i.project_id LEFT JOIN states s ON s.id = i.state_id \
    WHERE i.parent_id = $1 AND i.deleted_at IS NULL AND s.\"group\" != 'triage' \
    AND i.archived_at IS NULL AND p.archived_at IS NULL AND NOT i.is_draft \
    ORDER BY i.created_at ASC";

/// Relation rows, both directions (`relation.py` shape): live rows,
/// newest first. `$1` is the issue id.
pub const BUNDLE_RELATIONS_SQL: &str = "SELECT issue_id, related_issue_id, relation_type \
    FROM issue_relations WHERE (issue_id = $1 OR related_issue_id = $1) AND deleted_at IS NULL \
    ORDER BY created_at DESC";

/// Relation targets: live issues with their own project's identifier.
/// `$1` is the id array.
pub const BUNDLE_RELATION_TARGETS_SQL: &str = "SELECT i.id, i.name, i.sequence_id, p.identifier, \
    s.name, s.\"group\" FROM issues i JOIN projects p ON p.id = i.project_id \
    LEFT JOIN states s ON s.id = i.state_id WHERE i.id = ANY($1) AND i.deleted_at IS NULL";

/// Unfolded comments, chronological (`context.py:297-329`):
/// `fold`-labeled rows excluded. `$1` is the issue id.
pub const BUNDLE_COMMENTS_SQL: &str =
    "SELECT c.comment_stripped, c.speaker_type, c.speaker_label, \
    c.speaker_agent_run_id, c.created_at, u.display_name, u.email, u.username, u.is_bot \
    FROM issue_comments c LEFT JOIN users u ON u.id = c.actor_id \
    WHERE c.issue_id = $1 AND c.deleted_at IS NULL \
    AND NOT (c.labels @> ARRAY['fold']::varchar[]) ORDER BY c.created_at ASC";

/// Attached review links, newest first (`context.py:472-494`). `$1` is
/// the issue id.
pub const BUNDLE_CODE_REVIEWS_SQL: &str = "SELECT url, title, state, merged, draft, provider, \
    external_iid FROM git_code_review_links WHERE issue_id = $1 AND deleted_at IS NULL \
    ORDER BY created_at DESC";

/// The first bound remote (`context.py:434-469`): oldest live binding.
/// `$1` is the project id.
pub const BUNDLE_REMOTE_SQL: &str = "SELECT r.provider, r.host_url, r.full_name \
    FROM git_repository_bindings b JOIN git_repositories r ON r.id = b.repository_id \
    WHERE b.project_id = $1 AND b.deleted_at IS NULL AND r.deleted_at IS NULL \
    ORDER BY b.created_at ASC LIMIT 1";

/// One ancestor-chain hop (`context.py:55-75`): plain FK follow, no
/// soft-delete filtering. `$1` is the issue id.
pub const BUNDLE_ANCESTOR_HOP_SQL: &str =
    "SELECT name, project_id, parent_id FROM issues WHERE id = $1";

/// Chain-node project identifier (`context.py:35-43`). `$1` is the
/// project id.
pub const BUNDLE_PROJECT_IDENTIFIER_SQL: &str = "SELECT identifier FROM projects WHERE id = $1";

/// Chain-node sequence (`context.py:35-43`). `$1` is the issue id.
pub const BUNDLE_SEQUENCE_SQL: &str = "SELECT sequence_id FROM issues WHERE id = $1";

/// The direct parent's inlined columns (`context.py:582-593`) with its
/// live comment count. `$1` is the parent issue id.
pub const BUNDLE_PARENT_COLS_SQL: &str = "SELECT i.name, i.state_id, i.git_work_branch, \
    (SELECT COUNT(*) FROM issue_comments c WHERE c.issue_id = i.id AND c.deleted_at IS NULL) \
    FROM issues i WHERE i.id = $1";

/// The direct parent's description (`context.py:588`). `$1` is the
/// parent issue id.
pub const BUNDLE_PARENT_DESCRIPTION_SQL: &str =
    "SELECT description_stripped FROM issues WHERE id = $1";

/// Prior-run count for the attempt number (`context.py:730`): every run
/// on the issue except the new one. `$1` is the issue id, `$2` the new
/// run id.
pub const BUNDLE_PRIOR_RUN_COUNT_SQL: &str =
    "SELECT COUNT(*) FROM agent_run WHERE work_item_id = $1 AND id != $2";

/// The ticker budget row (`context.py:341-398`). `$1` is the issue id.
pub const BUNDLE_TICKER_SQL: &str =
    "SELECT used, waited, granted, enabled FROM issue_agent_ticker WHERE issue_id = $1";

/// One run's done payload for the parent-payload pick
/// (`context.py:401-416`). `$1` is the run id.
pub const BUNDLE_DONE_PAYLOAD_SQL: &str = "SELECT done_payload FROM agent_run WHERE id = $1";

/// Active overrides for the compose index (`composer.py:96-109`): the
/// workspace rows plus, when a user applies, their rows. `$1` is the
/// workspace id, `$2` the optional user id (`= NULL` never matches, so
/// one shape serves both callers).
pub const BUNDLE_OVERRIDES_SQL: &str = "SELECT section_key, body, version, user_id \
    FROM prompt_section_override \
    WHERE is_active AND workspace_id = $1 AND (user_id IS NULL OR user_id = $2)";

/// The workspace slug + name (`context.py:567-570`). `$1` is the
/// workspace id.
pub const BUNDLE_WORKSPACE_SQL: &str = "SELECT slug, name FROM workspaces WHERE id = $1";

/// The issue's last runs for `stage_history` (lean workflow design §8.3),
/// newest first; the context renders them oldest first. `$1` is the issue
/// id, `$2` the new run id (excluded).
pub const BUNDLE_STAGE_HISTORY_SQL: &str = "SELECT phase_kind, \
    done_payload->>'status' AS result, done_payload->>'note' AS note, created_at \
    FROM agent_run WHERE work_item_id = $1 AND id != $2 ORDER BY created_at DESC LIMIT 10";

/// The lean-workflow prompt inputs the creation bundle carries on top of
/// the Django-era ones: the project's stage setting and the run history. Loaded by [`load_stage_inputs`].
#[derive(Debug, Clone, PartialEq, Default)]
pub struct StageInputs {
    pub agent_stages: AgentStages,
    pub stage_history: Vec<context::StageHistoryRow>,
}

/// Run the stage-inputs queries on any connection — every render-bundle
/// store (jobs creation + handoff, the services move twin, the api preview)
/// shares this one loader. The settings come from the one stage-switch
/// read ([`crate::domain::project_settings::stage_switches_for_project`]);
/// a bag that fails to parse reads as the default (Auto), like
/// `ProjectClockPolicy::with_stages`.
pub async fn load_stage_inputs(
    conn: &impl sea_orm::ConnectionTrait,
    project_id: Uuid,
    issue_id: Uuid,
    run_id: Uuid,
) -> Result<StageInputs, sea_orm::DbErr> {
    use sea_orm::DbBackend;
    let backend = DbBackend::Postgres;
    let agent_stages =
        crate::domain::project_settings::agent_stages_for_project(conn, project_id).await?;
    let rows = conn
        .query_all(backend.build(&orm::bundle_stage_history_select(issue_id, run_id)))
        .await?;
    let mut stage_history = Vec::with_capacity(rows.len());
    for row in rows {
        let created_at: DateTime<chrono::FixedOffset> = row.try_get("", "created_at")?;
        stage_history.push(context::StageHistoryRow {
            phase_kind: row.try_get("", "phase_kind")?,
            result: row.try_get("", "result")?,
            note: row.try_get("", "note")?,
            date: created_at.format("%Y-%m-%d").to_string(),
        });
    }
    Ok(StageInputs {
        agent_stages,
        stage_history,
    })
}

/// The INSERT as executed: [`RUN_INSERT_SQL`] plus `RETURNING` the
/// [`RUN_VIEW_COLUMNS`] projection, like `objects.create`.
pub fn run_insert_returning_sql() -> String {
    format!(
        "{} RETURNING {}",
        RUN_INSERT_SQL,
        RUN_VIEW_COLUMNS.join(", ")
    )
}

// ---------------------------------------------------------------------------
// SeaORM builders (the domain creation seam runs these; the SQL texts above
// stay for the jobs-side stores until they migrate)
// ---------------------------------------------------------------------------

/// SeaORM statements mirroring the creation-flow and render-bundle SQL
/// above, one per constant (named after it), decoded by name.
pub mod orm {
    use chrono::{DateTime, Utc};
    use opendash_db::entity::{
        agent_run as run, dev_machine, git_code_review_links as reviews, git_repositories as repos,
        git_repository_bindings as bindings, issue_agent_ticker as ticker, issue_assignees,
        issue_comments as comments, issue_labels, issue_relations as relations, issues, labels,
        pod, projects, prompt_section_override as overrides, runner, states, users, workspaces,
    };
    use sea_orm::sea_query::extension::postgres::{PgBinOper, PgFunc};
    use sea_orm::sea_query::{
        Alias, Condition, Expr, Func, InsertStatement, JoinType, LockType, Order, Query,
        SelectStatement, SimpleExpr, UpdateStatement,
    };
    use serde_json::Value;
    use uuid::Uuid;

    use super::{AgentRunStatus, NewAgentRun, ACTIVE_STATUSES, RUN_VIEW_COLUMNS};

    fn alias(name: &str) -> Alias {
        Alias::new(name)
    }

    /// `<table>.<column>` for an aliased table.
    fn at(table: &str, column: impl sea_orm::sea_query::IntoIden + 'static) -> Expr {
        Expr::col((alias(table), column))
    }

    /// The [`RUN_VIEW_COLUMNS`] projection as entity columns.
    pub const RUN_VIEW: [run::Column; 20] = [
        run::Column::Id,
        run::Column::WorkspaceId,
        run::Column::CreatedById,
        run::Column::PodId,
        run::Column::RunnerId,
        run::Column::PinnedRunnerId,
        run::Column::PinKind,
        run::Column::ParentRunId,
        run::Column::WorkItemId,
        run::Column::Status,
        run::Column::Trigger,
        run::Column::ExecutorKind,
        run::Column::PhaseKind,
        run::Column::RunConfig,
        run::Column::ToolPlan,
        run::Column::ErrorDetails,
        run::Column::FailureReason,
        run::Column::Prompt,
        run::Column::PromptManifest,
        run::Column::EndedAt,
    ];

    const _: () = assert!(RUN_VIEW.len() == RUN_VIEW_COLUMNS.len());

    fn run_view() -> SelectStatement {
        Query::select()
            .columns(RUN_VIEW.map(|column| (run::Entity, column)))
            .from(run::Entity)
            .to_owned()
    }

    fn run_col(column: run::Column) -> Expr {
        Expr::col((run::Entity, column))
    }

    /// [`super::ISSUE_SELECT_SQL`]: the consumed issue projection, no
    /// scope.
    pub fn issue_select(issue_id: Uuid) -> SelectStatement {
        use issues::Column as C;
        Query::select()
            .columns([
                C::Id,
                C::WorkspaceId,
                C::ProjectId,
                C::StateId,
                C::ParentId,
                C::CreatedById,
                C::AssignedPodId,
                C::AssignedRunnerId,
                C::AgentExecutor,
                C::WorkType,
                C::GitWorkBranch,
                C::Workpad,
                C::Name,
                C::DescriptionStripped,
                C::Priority,
                C::SequenceId,
                C::TargetDate,
            ])
            .from(issues::Entity)
            .and_where(Expr::col(C::Id).eq(issue_id))
            .to_owned()
    }

    /// [`super::PROJECT_SELECT_SQL`]: the consumed project projection.
    pub fn project_select(project_id: Uuid) -> SelectStatement {
        use projects::Column as C;
        Query::select()
            .columns([
                C::Id,
                C::WorkspaceId,
                C::Identifier,
                C::Name,
                C::Description,
                C::RepoUrl,
                C::BaseBranch,
                C::Settings,
                C::DefaultAgentExecutor,
                C::ProjectLeadId,
                C::DefaultAssigneeId,
                C::AgentDefaultMaxTicks,
                C::AgentDefaultIntervalSeconds,
                C::AgentReviewDefaultIntervalSeconds,
                C::AgentTestDefaultIntervalSeconds,
                C::DefaultWorkType,
            ])
            .from(projects::Entity)
            .and_where(Expr::col(C::Id).eq(project_id))
            .to_owned()
    }

    /// [`super::STATE_SELECT_SQL`]: `id`, `name`, `group`.
    pub fn state_select(state_id: Uuid) -> SelectStatement {
        Query::select()
            .columns([
                states::Column::Id,
                states::Column::Name,
                states::Column::Group,
            ])
            .from(states::Entity)
            .and_where(Expr::col(states::Column::Id).eq(state_id))
            .to_owned()
    }

    /// [`super::latest_prior_run_sql`]: the newest run on the item.
    pub fn latest_prior_run_select(issue_id: Uuid) -> SelectStatement {
        run_view()
            .and_where(run_col(run::Column::WorkItemId).eq(issue_id))
            .order_by(run::Column::CreatedAt, Order::Desc)
            .limit(1)
            .to_owned()
    }

    /// [`super::active_run_sql`]: the newest active run on the item.
    pub fn active_run_select(issue_id: Uuid) -> SelectStatement {
        run_view()
            .and_where(run_col(run::Column::WorkItemId).eq(issue_id))
            .and_where(
                run_col(run::Column::Status)
                    .is_in(ACTIVE_STATUSES.iter().map(|status| status.value())),
            )
            .order_by(run::Column::CreatedAt, Order::Desc)
            .limit(1)
            .to_owned()
    }

    /// [`super::run_select_sql`]: one run, unlocked.
    pub fn run_select(run_id: Uuid) -> SelectStatement {
        run_view()
            .and_where(run_col(run::Column::Id).eq(run_id))
            .to_owned()
    }

    /// [`super::run_lock_sql`]: one run, `FOR UPDATE OF agent_run`.
    pub fn run_lock_select(run_id: Uuid) -> SelectStatement {
        run_select(run_id)
            .lock_with_tables(LockType::Update, [run::Entity])
            .to_owned()
    }

    /// [`super::finalize_lock_sql`]: the still non-terminal run,
    /// `FOR UPDATE OF agent_run`.
    pub fn finalize_lock_select(run_id: Uuid) -> SelectStatement {
        run_view()
            .and_where(run_col(run::Column::Id).eq(run_id))
            .and_where(
                run_col(run::Column::Status).is_not_in(
                    [
                        AgentRunStatus::Completed,
                        AgentRunStatus::Failed,
                        AgentRunStatus::Cancelled,
                        AgentRunStatus::Blocked,
                        AgentRunStatus::Refused,
                    ]
                    .iter()
                    .map(|status| status.value()),
                ),
            )
            .lock_with_tables(LockType::Update, [run::Entity])
            .to_owned()
    }

    /// [`super::finalize_update_sql`]: `failed`, the end stamp, the
    /// terminal NULLs, and the `error_details` merge: drop the patch's
    /// keys from the stored object (a non-object counts as `{}`), then
    /// add its non-null values (`jsonb_strip_nulls`, applied here to the
    /// flat patch). The `failure_reason` safety net (PDASHOSS01-183)
    /// classifies from the patch's code/message.
    pub fn finalize_update(
        run_id: Uuid,
        ended_at: DateTime<Utc>,
        patch: &Value,
    ) -> UpdateStatement {
        let failure_reason = {
            let get = |key: &str| {
                patch
                    .get(key)
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("")
            };
            super::finalize_failure_reason(get("code"), get("message"))
        };
        let stored = Expr::case(
            Expr::expr(Func::cust(alias("jsonb_typeof")).arg(run_col(run::Column::ErrorDetails)))
                .eq("object"),
            run_col(run::Column::ErrorDetails),
        )
        .finally(Expr::val(serde_json::json!({})));
        let mut merged: SimpleExpr = stored.into();
        let mut kept = serde_json::Map::new();
        if let Some(object) = patch.as_object() {
            for (key, value) in object {
                merged = Expr::expr(merged).sub(Expr::val(key.as_str()));
                if !value.is_null() {
                    kept.insert(key.clone(), value.clone());
                }
            }
        }
        let merged =
            Expr::expr(merged).binary(PgBinOper::Concatenate, Expr::val(Value::Object(kept)));
        Query::update()
            .table(run::Entity)
            .value(run::Column::Status, "failed")
            .value(run::Column::EndedAt, ended_at)
            .value(run::Column::TerminalHooksAppliedAt, None::<DateTime<Utc>>)
            .value(
                run::Column::TerminalCapacityReleasedAt,
                None::<DateTime<Utc>>,
            )
            .value(run::Column::ErrorDetails, merged)
            .value(run::Column::FailureReason, failure_reason)
            .and_where(run_col(run::Column::Id).eq(run_id))
            .to_owned()
    }

    /// [`super::RUNNER_SELECT_SQL`]: the parent's runner, with the
    /// #2903 engine columns (`provisioning`, `pod_dispatch`,
    /// `dev_machine_id`) so seam twins can populate `RunnerView`.
    pub fn runner_select(runner_id: Uuid) -> SelectStatement {
        use runner::Column as C;
        Query::select()
            .columns([
                C::Id,
                C::PodId,
                C::Status,
                C::Name,
                C::LastHeartbeatAt,
                C::PausedAt,
                C::Provisioning,
                C::PodDispatch,
                C::DevMachineId,
            ])
            .from(runner::Entity)
            .and_where(Expr::col(C::Id).eq(runner_id))
            .to_owned()
    }

    /// The engine-pause columns of one dev machine (`#2903` pause state).
    pub fn dev_machine_select(machine_id: Uuid) -> SelectStatement {
        use opendash_db::entity::dev_machine::Column as C;
        Query::select()
            .columns([C::EnginePausedByOwner, C::EngineAutoPauseReason])
            .from(dev_machine::Entity)
            .and_where(Expr::col(C::Id).eq(machine_id))
            .to_owned()
    }

    /// [`super::ASSIGNED_POD_SELECT_SQL`]: a live pod by id.
    pub fn assigned_pod_select(pod_id: Uuid) -> SelectStatement {
        Query::select()
            .columns([pod::Column::Id, pod::Column::ProjectId])
            .from(pod::Entity)
            .and_where(Expr::col(pod::Column::Id).eq(pod_id))
            .and_where(Expr::col(pod::Column::DeletedAt).is_null())
            .to_owned()
    }

    /// [`super::DEFAULT_POD_SELECT_SQL`]: the first live default pod by id.
    pub fn default_pod_select(project_id: Uuid) -> SelectStatement {
        Query::select()
            .columns([pod::Column::Id, pod::Column::ProjectId])
            .from(pod::Entity)
            .and_where(Expr::col(pod::Column::ProjectId).eq(project_id))
            .and_where(Expr::col(pod::Column::IsDefault).into())
            .and_where(Expr::col(pod::Column::DeletedAt).is_null())
            .order_by(pod::Column::Id, Order::Asc)
            .limit(1)
            .to_owned()
    }

    /// [`super::TICKER_RESUME_SELECT_SQL`]: the ticker's resume pointer.
    pub fn ticker_resume_select(issue_id: Uuid) -> SelectStatement {
        Query::select()
            .column(ticker::Column::ResumeParentRunId)
            .from(ticker::Entity)
            .and_where(Expr::col(ticker::Column::IssueId).eq(issue_id))
            .to_owned()
    }

    /// [`super::WORK_ITEM_ID_SELECT_SQL`]: a run's work item.
    pub fn work_item_id_select(run_id: Uuid) -> SelectStatement {
        Query::select()
            .column(run::Column::WorkItemId)
            .from(run::Entity)
            .and_where(run_col(run::Column::Id).eq(run_id))
            .to_owned()
    }

    /// [`super::ISSUE_LOCK_SQL`]: `Issue.all_objects` row lock, no scope.
    pub fn issue_lock_select(issue_id: Uuid) -> SelectStatement {
        Query::select()
            .column((issues::Entity, issues::Column::Id))
            .from(issues::Entity)
            .and_where(Expr::col((issues::Entity, issues::Column::Id)).eq(issue_id))
            .lock_with_tables(LockType::Update, [issues::Entity])
            .to_owned()
    }

    /// [`super::USER_FLAGS_SELECT_SQL`]: `is_active`, `is_bot`.
    pub fn user_flags_select(user_id: Uuid) -> SelectStatement {
        Query::select()
            .columns([users::Column::IsActive, users::Column::IsBot])
            .from(users::Entity)
            .and_where(Expr::col(users::Column::Id).eq(user_id))
            .to_owned()
    }

    /// [`super::run_insert_returning_sql`]: every non-generated column
    /// (the fixed literals as values), `RETURNING` the run view.
    pub fn run_insert(row: &NewAgentRun) -> InsertStatement {
        use run::Column as C;
        let none_uuid = || Expr::value(None::<Uuid>);
        let none_at = || Expr::value(None::<DateTime<Utc>>);
        let none_json = || Expr::value(None::<Value>);
        Query::insert()
            .into_table(run::Entity)
            .columns([
                C::Id,
                C::WorkspaceId,
                C::OwnerId,
                C::CreatedById,
                C::PodId,
                C::RunnerId,
                C::PinnedRunnerId,
                C::WorkItemId,
                C::SchedulerBindingId,
                C::ParentRunId,
                C::Status,
                C::ExecutorKind,
                C::DispatchAttempts,
                C::CancelRequestedAt,
                C::CancelReason,
                C::ToolPlan,
                C::TerminalHooksAppliedAt,
                C::TerminalCapacityReleasedAt,
                C::Prompt,
                C::Trigger,
                C::PromptManifest,
                C::PhaseKind,
                C::WorkType,
                C::RunConfig,
                C::RequiredCapabilities,
                C::ThreadId,
                C::AgentMetadata,
                C::LeaseExpiresAt,
                C::DonePayload,
                C::ErrorDetails,
                C::FailureReason,
                C::LlmModel,
                C::Usage,
                C::CreatedAt,
                C::AssignedAt,
                C::StartedAt,
                C::EndedAt,
                C::PinKind,
            ])
            .values_panic([
                Expr::value(row.id),
                Expr::value(row.workspace_id),
                none_uuid(),
                Expr::value(row.created_by_id),
                Expr::value(row.pod_id),
                none_uuid(),
                Expr::value(row.pinned_runner_id),
                Expr::value(row.work_item_id),
                none_uuid(),
                Expr::value(row.parent_run_id),
                Expr::value(super::STATUS_QUEUED),
                Expr::value(row.executor_kind.value()),
                Expr::value(0_i32),
                none_at(),
                Expr::value(""),
                Expr::value(row.tool_plan.clone()),
                none_at(),
                none_at(),
                Expr::value(""),
                Expr::value(row.trigger.as_str()),
                none_json(),
                Expr::value(row.phase_kind.as_str()),
                Expr::value(row.work_type.as_str()),
                Expr::value(row.run_config.clone()),
                Expr::value(serde_json::json!([])),
                Expr::value(""),
                Expr::value(serde_json::json!({})),
                none_at(),
                none_json(),
                Expr::value(row.error_details.clone()),
                Expr::value(""),
                Expr::value(""),
                Expr::value(serde_json::json!({})),
                Expr::value(row.now),
                none_at(),
                none_at(),
                none_at(),
                Expr::value(row.pin_kind.as_str()),
            ])
            .returning(Query::returning().columns(RUN_VIEW))
            .to_owned()
    }

    /// [`super::THREAD_CLEAR_SQL`]: `parent.thread_id = ""` (`pod_once`,
    /// §23.3), a no-op when the parent row has no thread.
    pub fn thread_clear(run_id: Uuid) -> UpdateStatement {
        Query::update()
            .table(run::Entity)
            .value(run::Column::ThreadId, "")
            .and_where(run_col(run::Column::Id).eq(run_id))
            .and_where(run_col(run::Column::ThreadId).ne(""))
            .to_owned()
    }

    /// [`super::PROMPT_UPDATE_SQL`].
    pub fn prompt_update(run_id: Uuid, prompt: &str, manifest: &Value) -> UpdateStatement {
        Query::update()
            .table(run::Entity)
            .value(run::Column::Prompt, prompt)
            .value(run::Column::PromptManifest, manifest.clone())
            .and_where(run_col(run::Column::Id).eq(run_id))
            .to_owned()
    }

    /// [`super::RUN_CONFIG_UPDATE_SQL`].
    pub fn run_config_update(run_id: Uuid, config: &Value) -> UpdateStatement {
        Query::update()
            .table(run::Entity)
            .value(run::Column::RunConfig, config.clone())
            .and_where(run_col(run::Column::Id).eq(run_id))
            .to_owned()
    }

    /// [`super::BUNDLE_LABELS_SQL`]: label names through the link table
    /// (link rows unfiltered), live labels, newest label first.
    pub fn bundle_labels_select(issue_id: Uuid) -> SelectStatement {
        Query::select()
            .column((alias("l"), labels::Column::Name))
            .from_as(issue_labels::Entity, alias("il"))
            .join_as(
                JoinType::InnerJoin,
                labels::Entity,
                alias("l"),
                at("l", labels::Column::Id).equals((alias("il"), issue_labels::Column::LabelId)),
            )
            .and_where(at("il", issue_labels::Column::IssueId).eq(issue_id))
            .and_where(at("l", labels::Column::DeletedAt).is_null())
            .order_by((alias("l"), labels::Column::CreatedAt), Order::Desc)
            .to_owned()
    }

    /// [`super::BUNDLE_ASSIGNEES_SQL`]: `display_name`, `email`, link rows
    /// unfiltered, newest user first.
    pub fn bundle_assignees_select(issue_id: Uuid) -> SelectStatement {
        Query::select()
            .columns([
                (alias("u"), users::Column::DisplayName),
                (alias("u"), users::Column::Email),
            ])
            .from_as(issue_assignees::Entity, alias("ia"))
            .join_as(
                JoinType::InnerJoin,
                users::Entity,
                alias("u"),
                at("u", users::Column::Id)
                    .equals((alias("ia"), issue_assignees::Column::AssigneeId)),
            )
            .and_where(at("ia", issue_assignees::Column::IssueId).eq(issue_id))
            .order_by((alias("u"), users::Column::CreatedAt), Order::Desc)
            .to_owned()
    }

    /// [`super::BUNDLE_PROJECT_STATES_SQL`]: live non-triage, non-hidden
    /// states by `sequence`.
    pub fn bundle_project_states_select(project_id: Uuid) -> SelectStatement {
        Query::select()
            .columns([
                states::Column::Name,
                states::Column::Group,
                states::Column::Description,
            ])
            .from(states::Entity)
            .and_where(Expr::col(states::Column::ProjectId).eq(project_id))
            .and_where(Expr::col(states::Column::DeletedAt).is_null())
            .and_where(Expr::col(states::Column::Group).ne("triage"))
            .and_where(Expr::col(states::Column::IsHidden).eq(false))
            .order_by(states::Column::Sequence, Order::Asc)
            .to_owned()
    }

    /// `issues i JOIN projects p LEFT JOIN states s`, projecting
    /// `id`, `name`, `sequence_id`, `identifier`, `state_name`.
    fn issue_refs() -> SelectStatement {
        Query::select()
            .columns([
                (alias("i"), issues::Column::Id),
                (alias("i"), issues::Column::Name),
                (alias("i"), issues::Column::SequenceId),
            ])
            .column((alias("p"), projects::Column::Identifier))
            .expr_as(at("s", states::Column::Name), alias("state_name"))
            .from_as(issues::Entity, alias("i"))
            .join_as(
                JoinType::InnerJoin,
                projects::Entity,
                alias("p"),
                at("p", projects::Column::Id).equals((alias("i"), issues::Column::ProjectId)),
            )
            .join_as(
                JoinType::LeftJoin,
                states::Entity,
                alias("s"),
                at("s", states::Column::Id).equals((alias("i"), issues::Column::StateId)),
            )
            .to_owned()
    }

    /// [`super::BUNDLE_CHILDREN_SQL`]: live, non-triage (a NULL group
    /// drops, as `s.group != 'triage'` does), unarchived, non-draft
    /// children, oldest first.
    pub fn bundle_children_select(issue_id: Uuid) -> SelectStatement {
        issue_refs()
            .and_where(at("i", issues::Column::ParentId).eq(issue_id))
            .and_where(at("i", issues::Column::DeletedAt).is_null())
            .and_where(at("s", states::Column::Group).ne("triage"))
            .and_where(at("i", issues::Column::ArchivedAt).is_null())
            .and_where(at("p", projects::Column::ArchivedAt).is_null())
            .and_where(at("i", issues::Column::IsDraft).not())
            .order_by((alias("i"), issues::Column::CreatedAt), Order::Asc)
            .to_owned()
    }

    /// [`super::BUNDLE_RELATIONS_SQL`]: live relation rows either way,
    /// newest first.
    pub fn bundle_relations_select(issue_id: Uuid) -> SelectStatement {
        use relations::Column as C;
        Query::select()
            .columns([C::IssueId, C::RelatedIssueId, C::RelationType])
            .from(relations::Entity)
            .cond_where(
                Condition::any()
                    .add(Expr::col(C::IssueId).eq(issue_id))
                    .add(Expr::col(C::RelatedIssueId).eq(issue_id)),
            )
            .and_where(Expr::col(C::DeletedAt).is_null())
            .order_by(C::CreatedAt, Order::Desc)
            .to_owned()
    }

    /// [`super::BUNDLE_RELATION_TARGETS_SQL`]: the live targets, plus
    /// `state_group`.
    pub fn bundle_relation_targets_select(ids: &[Uuid]) -> SelectStatement {
        issue_refs()
            .expr_as(at("s", states::Column::Group), alias("state_group"))
            .and_where(at("i", issues::Column::Id).is_in(ids.iter().copied()))
            .and_where(at("i", issues::Column::DeletedAt).is_null())
            .to_owned()
    }

    /// [`super::BUNDLE_COMMENTS_SQL`]: live, unfolded comments with the
    /// actor (LEFT join), chronological.
    pub fn bundle_comments_select(issue_id: Uuid) -> SelectStatement {
        Query::select()
            .columns([
                (alias("c"), comments::Column::CommentStripped),
                (alias("c"), comments::Column::SpeakerType),
                (alias("c"), comments::Column::SpeakerLabel),
                (alias("c"), comments::Column::SpeakerAgentRunId),
                (alias("c"), comments::Column::CreatedAt),
            ])
            .columns([
                (alias("u"), users::Column::DisplayName),
                (alias("u"), users::Column::Email),
                (alias("u"), users::Column::Username),
                (alias("u"), users::Column::IsBot),
            ])
            .from_as(comments::Entity, alias("c"))
            .join_as(
                JoinType::LeftJoin,
                users::Entity,
                alias("u"),
                at("u", users::Column::Id).equals((alias("c"), comments::Column::ActorId)),
            )
            .and_where(at("c", comments::Column::IssueId).eq(issue_id))
            .and_where(at("c", comments::Column::DeletedAt).is_null())
            // `labels @> ARRAY['fold']` is `'fold' = ANY(labels)`.
            .and_where(
                Expr::val("fold")
                    .eq(PgFunc::any(at("c", comments::Column::Labels)))
                    .not(),
            )
            .order_by((alias("c"), comments::Column::CreatedAt), Order::Asc)
            .to_owned()
    }

    /// [`super::BUNDLE_CODE_REVIEWS_SQL`]: live review links, newest first.
    pub fn bundle_code_reviews_select(issue_id: Uuid) -> SelectStatement {
        use reviews::Column as C;
        Query::select()
            .columns([
                C::Url,
                C::Title,
                C::State,
                C::Merged,
                C::Draft,
                C::Provider,
                C::ExternalIid,
            ])
            .from(reviews::Entity)
            .and_where(Expr::col(C::IssueId).eq(issue_id))
            .and_where(Expr::col(C::DeletedAt).is_null())
            .order_by(C::CreatedAt, Order::Desc)
            .to_owned()
    }

    /// [`super::BUNDLE_REMOTE_SQL`]: the oldest live binding's live repo.
    pub fn bundle_remote_select(project_id: Uuid) -> SelectStatement {
        Query::select()
            .columns([
                (alias("r"), repos::Column::Provider),
                (alias("r"), repos::Column::HostUrl),
                (alias("r"), repos::Column::FullName),
            ])
            .from_as(bindings::Entity, alias("b"))
            .join_as(
                JoinType::InnerJoin,
                repos::Entity,
                alias("r"),
                at("r", repos::Column::Id).equals((alias("b"), bindings::Column::RepositoryId)),
            )
            .and_where(at("b", bindings::Column::ProjectId).eq(project_id))
            .and_where(at("b", bindings::Column::DeletedAt).is_null())
            .and_where(at("r", repos::Column::DeletedAt).is_null())
            .order_by((alias("b"), bindings::Column::CreatedAt), Order::Asc)
            .limit(1)
            .to_owned()
    }

    /// [`super::BUNDLE_ANCESTOR_HOP_SQL`]: one plain FK hop.
    pub fn bundle_ancestor_hop_select(issue_id: Uuid) -> SelectStatement {
        Query::select()
            .columns([
                issues::Column::Name,
                issues::Column::ProjectId,
                issues::Column::ParentId,
            ])
            .from(issues::Entity)
            .and_where(Expr::col(issues::Column::Id).eq(issue_id))
            .to_owned()
    }

    /// [`super::BUNDLE_PROJECT_IDENTIFIER_SQL`].
    pub fn bundle_project_identifier_select(project_id: Uuid) -> SelectStatement {
        Query::select()
            .column(projects::Column::Identifier)
            .from(projects::Entity)
            .and_where(Expr::col(projects::Column::Id).eq(project_id))
            .to_owned()
    }

    /// [`super::BUNDLE_SEQUENCE_SQL`].
    pub fn bundle_sequence_select(issue_id: Uuid) -> SelectStatement {
        Query::select()
            .column(issues::Column::SequenceId)
            .from(issues::Entity)
            .and_where(Expr::col(issues::Column::Id).eq(issue_id))
            .to_owned()
    }

    /// [`super::BUNDLE_PARENT_COLS_SQL`]: the parent's columns plus its
    /// live comment count (output name `comments_count`).
    pub fn bundle_parent_cols_select(parent_id: Uuid) -> SelectStatement {
        let count = Query::select()
            .expr(Expr::col((alias("c"), comments::Column::Id)).count())
            .from_as(comments::Entity, alias("c"))
            .and_where(at("c", comments::Column::IssueId).equals((alias("i"), issues::Column::Id)))
            .and_where(at("c", comments::Column::DeletedAt).is_null())
            .to_owned();
        Query::select()
            .columns([
                (alias("i"), issues::Column::Name),
                (alias("i"), issues::Column::StateId),
                (alias("i"), issues::Column::GitWorkBranch),
            ])
            .expr_as(
                SimpleExpr::SubQuery(None, Box::new(count.into_sub_query_statement())),
                alias("comments_count"),
            )
            .from_as(issues::Entity, alias("i"))
            .and_where(at("i", issues::Column::Id).eq(parent_id))
            .to_owned()
    }

    /// [`super::BUNDLE_PARENT_DESCRIPTION_SQL`].
    pub fn bundle_parent_description_select(parent_id: Uuid) -> SelectStatement {
        Query::select()
            .column(issues::Column::DescriptionStripped)
            .from(issues::Entity)
            .and_where(Expr::col(issues::Column::Id).eq(parent_id))
            .to_owned()
    }

    /// [`super::BUNDLE_PRIOR_RUN_COUNT_SQL`]: output name `n`.
    pub fn bundle_prior_run_count_select(issue_id: Uuid, run_id: Uuid) -> SelectStatement {
        Query::select()
            .expr_as(Expr::col(run::Column::Id).count(), alias("n"))
            .from(run::Entity)
            .and_where(run_col(run::Column::WorkItemId).eq(issue_id))
            .and_where(run_col(run::Column::Id).ne(run_id))
            .to_owned()
    }

    /// [`super::BUNDLE_TICKER_SQL`].
    pub fn bundle_ticker_select(issue_id: Uuid) -> SelectStatement {
        use ticker::Column as C;
        Query::select()
            .columns([C::Used, C::Waited, C::Granted, C::Enabled])
            .from(ticker::Entity)
            .and_where(Expr::col(C::IssueId).eq(issue_id))
            .to_owned()
    }

    /// [`super::BUNDLE_DONE_PAYLOAD_SQL`].
    pub fn bundle_done_payload_select(run_id: Uuid) -> SelectStatement {
        Query::select()
            .column(run::Column::DonePayload)
            .from(run::Entity)
            .and_where(run_col(run::Column::Id).eq(run_id))
            .to_owned()
    }

    /// [`super::BUNDLE_OVERRIDES_SQL`]: active workspace rows plus the
    /// user's (`user_id = NULL` never matches).
    pub fn bundle_overrides_select(workspace_id: Uuid, user_id: Option<Uuid>) -> SelectStatement {
        use overrides::Column as C;
        Query::select()
            .columns([C::SectionKey, C::Body, C::Version, C::UserId])
            .from(overrides::Entity)
            .and_where(Expr::col(C::IsActive).into())
            .and_where(Expr::col(C::WorkspaceId).eq(workspace_id))
            .cond_where(
                Condition::any()
                    .add(Expr::col(C::UserId).is_null())
                    .add(Expr::col(C::UserId).eq(user_id)),
            )
            .to_owned()
    }

    /// `"agent_run"."done_payload" ->> '<key>'`: one `done_payload` key as
    /// text (NULL when absent or JSON null).
    pub fn done_payload_text(key: &str) -> sea_orm::sea_query::SimpleExpr {
        use sea_orm::sea_query::extension::postgres::PgExpr;
        Expr::col((run::Entity, run::Column::DonePayload)).cast_json_field(key)
    }

    /// [`super::BUNDLE_STAGE_HISTORY_SQL`]: output names `phase_kind`,
    /// `result`, `note`, `created_at`.
    pub fn bundle_stage_history_select(issue_id: Uuid, run_id: Uuid) -> SelectStatement {
        Query::select()
            .column((run::Entity, run::Column::PhaseKind))
            .expr_as(done_payload_text("status"), alias("result"))
            .expr_as(done_payload_text("note"), alias("note"))
            .column((run::Entity, run::Column::CreatedAt))
            .from(run::Entity)
            .and_where(run_col(run::Column::WorkItemId).eq(issue_id))
            .and_where(run_col(run::Column::Id).ne(run_id))
            .order_by((run::Entity, run::Column::CreatedAt), Order::Desc)
            .limit(10)
            .to_owned()
    }

    /// [`super::BUNDLE_WORKSPACE_SQL`].
    pub fn bundle_workspace_select(workspace_id: Uuid) -> SelectStatement {
        Query::select()
            .columns([workspaces::Column::Slug, workspaces::Column::Name])
            .from(workspaces::Entity)
            .and_where(Expr::col(workspaces::Column::Id).eq(workspace_id))
            .to_owned()
    }
}

// ---------------------------------------------------------------------------
// Row views (plain data over the SQL above)
// ---------------------------------------------------------------------------

/// The consumed `issues` projection ([`ISSUE_SELECT_SQL`]).
#[derive(Debug, Clone, PartialEq)]
pub struct IssueView {
    pub id: Uuid,
    pub workspace_id: Uuid,
    /// `None` only for the pathological project-less issue (R8 — the
    /// DB FK forbids it; the fixture uses an in-memory instance).
    pub project_id: Option<Uuid>,
    pub state_id: Option<Uuid>,
    pub parent_id: Option<Uuid>,
    pub created_by_id: Option<Uuid>,
    pub assigned_pod_id: Option<Uuid>,
    /// `Issue.assigned_runner_id`: the dedicated runner (design §9.1),
    /// `None` for a pod-shared issue.
    pub assigned_runner_id: Option<Uuid>,
    /// `Issue.agent_executor`: NULL/blank inherits the project default.
    pub agent_executor: Option<String>,
    pub git_work_branch: Option<String>,
    pub workpad: Option<String>,
    pub name: Option<String>,
    pub description_stripped: Option<String>,
    pub priority: Option<String>,
    pub sequence_id: i32,
    pub target_date: Option<chrono::NaiveDate>,
    /// `Issue.work_type`: the per-issue work-type override (NULL inherits
    /// the project default, PDASHOSS01-234).
    pub work_type: Option<String>,
}

/// The consumed `projects` projection ([`PROJECT_SELECT_SQL`]).
#[derive(Debug, Clone, PartialEq)]
pub struct ProjectView {
    pub id: Uuid,
    pub workspace_id: Uuid,
    pub identifier: String,
    pub name: String,
    pub description: Option<String>,
    pub repo_url: Option<String>,
    pub base_branch: Option<String>,
    /// The merged repository list (NEWPIDASH-409 `settings.repos`
    /// merged with the legacy columns, providers filled), resolved by
    /// the loader through the merged read — never from the columns
    /// directly. Feeds the prompt repo list and the run envelope.
    pub repos: Vec<RenderedRepo>,
    pub default_agent_executor: String,
    pub project_lead_id: Option<Uuid>,
    pub default_assignee_id: Option<Uuid>,
    /// `agent_default_max_ticks` (`-1` is the infinite pool).
    pub pool: i64,
    pub interval_impl: i64,
    pub interval_review: i64,
    pub interval_test: i64,
    /// `Project.default_work_type` (PDASHOSS01-234).
    pub default_work_type: String,
}

/// The consumed `states` projection ([`STATE_SELECT_SQL`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StateView {
    pub id: Uuid,
    pub name: String,
    pub group: String,
}

/// The consumed `agent_run` projection ([`RUN_VIEW_COLUMNS`]). The
/// trigger is the raw stored string, never parsed: Django's
/// `TextChoices` are choices-only (no DB check), so legacy or
/// hand-written rows can carry values outside
/// [`AgentRunTrigger`] (migration 0029) and every read path carries
/// them through.
#[derive(Debug, Clone, PartialEq)]
pub struct RunView {
    pub id: Uuid,
    pub workspace_id: Uuid,
    pub created_by_id: Uuid,
    pub pod_id: Uuid,
    pub runner_id: Option<Uuid>,
    pub pinned_runner_id: Option<Uuid>,
    /// `AgentRun.pin_kind` ("dedicated", "locality", or "" pre-dedicated
    /// rows): the pin source (§9.1), stamped at insert and echoed on
    /// the read projection.
    pub pin_kind: String,
    pub parent_run_id: Option<Uuid>,
    pub work_item_id: Option<Uuid>,
    pub status: AgentRunStatus,
    pub trigger: String,
    pub executor_kind: AgentExecutorKind,
    pub phase_kind: String,
    pub run_config: Value,
    pub tool_plan: Value,
    pub error_details: Value,
    pub prompt: String,
    pub prompt_manifest: Option<Value>,
    pub ended_at: Option<DateTime<Utc>>,
}

impl RunView {
    /// `AgentRun.error_code`: the `code` key of `error_details`.
    pub fn error_code(&self) -> &str {
        agent_run::error_details_text(&self.error_details, agent_run::ERROR_DETAILS_CODE)
    }

    /// `AgentRun.error`: the `message` key of `error_details`.
    pub fn error(&self) -> &str {
        agent_run::error_details_text(&self.error_details, agent_run::ERROR_DETAILS_MESSAGE)
    }

    /// `AgentRun.is_terminal` (`runner/models.py:1137-1144`).
    pub fn is_terminal(&self) -> bool {
        is_terminal_status(self.status)
    }
}

// ---------------------------------------------------------------------------
// Row mappers
// ---------------------------------------------------------------------------

fn decode_error(column: &str, value: &str) -> sqlx::Error {
    sqlx::Error::Decode(format!("unknown agent_run.{column} {value:?}").into())
}

fn map_status(value: String) -> Result<AgentRunStatus, sqlx::Error> {
    AgentRunStatus::from_value(&value).ok_or_else(|| decode_error("status", &value))
}

fn map_executor(value: String) -> Result<AgentExecutorKind, sqlx::Error> {
    // Strictness is safe here (unlike the trigger): the
    // `agent_run_cloud_has_no_local_assignment` check constraint
    // (`runner/models.py:1065-1075`, migration 0024) admits only the
    // three members, so an unknown stored value is unreachable.
    AgentExecutorKind::from_value(&value).ok_or_else(|| decode_error("executor_kind", &value))
}

/// Map one [`RUN_VIEW_COLUMNS`] row onto the services view. The trigger is carried through
/// unparsed: Django's `TextChoices` are choices-only (no DB check),
/// so the stored value may sit outside `AgentRunTrigger`
/// (migration 0029) and every read path must tolerate it.
///
/// Canonical home of the jobs-side mapper (PIDASHCONV-1645): the
/// jobs drivers and the overlay (`opendash_sdk::ops::map_run_view`)
/// share this implementation.
pub fn map_run_view(row: &PgRow) -> Result<RunView, sqlx::Error> {
    let status: String = row.try_get("status")?;
    let trigger: String = row.try_get("trigger")?;
    let executor_kind: String = row.try_get("executor_kind")?;
    Ok(RunView {
        id: row.try_get("id")?,
        workspace_id: row.try_get("workspace_id")?,
        created_by_id: row.try_get("created_by_id")?,
        pod_id: row.try_get("pod_id")?,
        runner_id: row.try_get("runner_id")?,
        pinned_runner_id: row.try_get("pinned_runner_id")?,
        pin_kind: row.try_get("pin_kind")?,
        parent_run_id: row.try_get("parent_run_id")?,
        work_item_id: row.try_get("work_item_id")?,
        status: map_status(status)?,
        trigger,
        executor_kind: map_executor(executor_kind)?,
        phase_kind: row.try_get("phase_kind")?,
        run_config: row.try_get("run_config")?,
        tool_plan: row.try_get("tool_plan")?,
        error_details: row.try_get("error_details")?,
        prompt: row.try_get("prompt")?,
        prompt_manifest: row.try_get("prompt_manifest")?,
        ended_at: row.try_get("ended_at")?,
    })
}

/// The consumed `runner` projection ([`RUNNER_SELECT_SQL`]). The status
/// stays a string: runner models are unmerged, so `revoked`/`offline`
/// are the fixture-pinned [`RUNNER_STATUS_REVOKED`] /
/// [`RUNNER_STATUS_OFFLINE`] literals (no D-13/D-15 edge).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunnerView {
    pub id: Uuid,
    pub pod_id: Uuid,
    pub status: String,
    /// `runner.name` (the H-13/release and dedicated-bounce comments
    /// name the runner).
    pub name: String,
    /// `70d684af`: the pin check needs the heartbeat freshness.
    pub last_heartbeat_at: Option<DateTime<Utc>>,
    /// `09738d222`: the pin check skips operator-paused runners.
    pub paused_at: Option<DateTime<Utc>>,
    /// `runner.provisioning` — engine iff `desktop_bundled`.
    pub provisioning: String,
    /// `runner.pod_dispatch` (`pod_member` / `pinned_only`).
    pub pod_dispatch: String,
    /// The runner's dev machine's pause state (`false` when the runner
    /// has no machine): owner pause or a non-empty auto-pause reason.
    pub engine_paused: bool,
}

/// The consumed `pod` projection (live rows only, per `PodManager`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PodView {
    pub id: Uuid,
    pub project_id: Uuid,
}

/// The locked handoff bundle (`service.py:664-669` + the
/// `select_related` follows): the locked issue plus its project and
/// state.
#[derive(Debug, Clone, PartialEq)]
pub struct LockedIssue {
    pub issue: IssueView,
    pub project: ProjectView,
    pub state: Option<StateView>,
}

/// One `agent_run` INSERT ([`RUN_INSERT_SQL`]): the caller-supplied half
/// of the full-row write, in `$1..$14` order.
#[derive(Debug, Clone, PartialEq)]
pub struct NewAgentRun {
    pub id: Uuid,
    pub workspace_id: Uuid,
    pub created_by_id: Uuid,
    pub pod_id: Uuid,
    pub pinned_runner_id: Option<Uuid>,
    pub work_item_id: Uuid,
    pub parent_run_id: Option<Uuid>,
    pub executor_kind: AgentExecutorKind,
    /// The `error_details` splat (`{}` except the managed waiting
    /// path's `{"code": …}`; see [`initial_error_details`]).
    pub error_details: Value,
    pub tool_plan: Value,
    /// The raw stamped value: the handoff builder inherits the
    /// parent's verbatim (`service.py:612`), which may itself be
    /// outside [`AgentRunTrigger`].
    pub trigger: String,
    /// The handoff builder passes `""` (it stamps no kind).
    pub phase_kind: String,
    /// The effective work type the run composes with (`_work_type_for_issue`,
    /// PDASHOSS01-234): audit metadata stamped on every builder, including
    /// the handoff.
    pub work_type: String,
    pub run_config: Value,
    /// `created_at` (`auto_now_add`, supplied explicitly).
    pub now: DateTime<Utc>,
    /// `pin_kind` ($15, design §9.1): "dedicated" when the issue pins
    /// its dedicated runner, else "locality".
    pub pin_kind: String,
}

/// One §11.2/§23.3 system comment (Django `IssueComment.objects.create`,
/// `SpeakerType.SYSTEM`): the refusal comment on a refused human run
/// and the waiting comment for an automatic run queued behind an
/// unavailable dedicated runner (Django `_post_dedicated_*`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewSystemComment {
    pub id: Uuid,
    pub description_id: Uuid,
    pub now: DateTime<Utc>,
    pub project_id: Uuid,
    pub workspace_id: Uuid,
    pub issue_id: Uuid,
    pub actor_id: Uuid,
    pub comment_html: String,
    pub comment_stripped: String,
}

/// One [`CreationSeam::dedicated_pin`] call (design §9.1/§9.2): the
/// pin decision for a creation, with the H-11/H-10 refusal answered in
/// the same probe (Django `dedicated_run_refusal` + `resolve_run_pin`
/// read the same assignment).
#[derive(Debug, Clone, PartialEq)]
pub struct DedicatedPinArgs<'a> {
    pub issue_id: Uuid,
    /// The lineage parent (`None` for a first run / fresh session).
    pub parent: Option<&'a RunView>,
    /// The run's pod. `None` when the caller only needs the refusal
    /// (entry surfaces resolve the pod after the refusal, like Django).
    pub pod_id: Option<Uuid>,
    pub fresh_session: bool,
    pub creator_id: Option<Uuid>,
    /// The raw trigger string (`run_ai`, `state_transition`, …) — the
    /// human distinguisher (§8) reads it, like the usage rule does.
    pub trigger: &'a str,
    pub pod_once: bool,
    pub actor_id: Uuid,
    /// The creation clock (`created_at` of the run this pin feeds):
    /// the §9.4 waiting comment anchors its 12-hour expiry to it.
    pub now: DateTime<Utc>,
}

/// What [`CreationSeam::dedicated_pin`] decided.
#[derive(Debug, Clone, PartialEq)]
pub struct PinOutcome {
    /// The H-11/H-10 refusal code (`assigned_runner_*`), `None` when
    /// admitted. A refused human run creates nothing.
    pub refusal: Option<&'static str>,
    /// The §11.2 refusal comment to file (`None` on admission), and
    /// the §9.4 waiting comment when the run is created behind an
    /// unavailable dedicated runner.
    pub refusal_comment: Option<NewSystemComment>,
    pub waiting_comment: Option<NewSystemComment>,
    /// The resolved pin for the INSERT (`runner_id` + `pin_kind`).
    pub runner_id: Option<Uuid>,
    pub pin_kind: String,
}

/// The `pin: "pod_once"` request bit, the serializers' shared parse
/// (`(request.data.get("pin") or "").strip() == "pod_once"`).
pub fn pod_once_requested(body: &Value) -> bool {
    body.get("pin")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        == "pod_once"
}

// ---------------------------------------------------------------------------
// Executor DTOs (services-side mirror of the D-11 shapes)
// ---------------------------------------------------------------------------

/// The deferred quota refusal (`{"code", "detail"}` — no retry-after,
/// `creation.py:51,70,175`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdmissionError {
    pub code: String,
    pub detail: String,
}

/// The executor-specific fields for one creation (`execution_fields`,
/// `creation.py:11-89`): mirrors `jobs::run_dispatch::ExecutionFields`
/// without importing jobs.
#[derive(Debug, Clone, PartialEq)]
pub struct ExecutionFields {
    pub executor_kind: AgentExecutorKind,
    pub tool_plan: Value,
    /// The `pinned_runner` dict entry: `None` when `execution_fields`
    /// returned no such key (local path — the computed pin survives
    /// the `pop` default), `Some(pin)` otherwise (cloud: always
    /// `None`, clobbering the computed pin per the cloud CHECK
    /// constraint; managed: the pick). The outer `Option` is the
    /// key presence the `pop` observes.
    pub pinned_runner_entry: Option<Option<Uuid>>,
    /// `desktop_not_connected` on the managed automatic-waiting path
    /// only — a real column the sweep reads back.
    pub error_code: Option<String>,
    /// The deferred quota refusal (not a column).
    pub cloud_admission_error: Option<AdmissionError>,
}

impl ExecutionFields {
    /// The local-runner fields (`creation.py:89`): no pin key, no
    /// error, no admission refusal.
    pub fn local(tool_plan: Value) -> Self {
        Self {
            executor_kind: AgentExecutorKind::LocalRunner,
            tool_plan,
            pinned_runner_entry: None,
            error_code: None,
            cloud_admission_error: None,
        }
    }

    /// Merge the pin exactly like
    /// `execution.pop("pinned_runner", pinned_runner)`: a present key
    /// wins (even `None`), an absent key keeps the computed pin.
    pub fn merge_pin(&self, computed: Option<Uuid>) -> Option<Uuid> {
        self.pinned_runner_entry.unwrap_or(computed)
    }
}

/// The creator half of an `execution_fields` call: `None` is the
/// anonymous caller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ActorRequest {
    pub id: Uuid,
    pub flags: UserFlags,
}

/// One `execution_fields` call (`creation.py:11-20`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecutionRequest {
    pub project_id: Uuid,
    pub workspace_id: Uuid,
    pub default_agent_executor: String,
    pub run_kind: String,
    pub has_issue: bool,
    pub actor: Option<ActorRequest>,
    pub automatic: bool,
    /// `Issue.agent_executor` (`None`/blank inherits the default).
    pub requested: Option<String>,
}

// ---------------------------------------------------------------------------
// Render bundle (preloaded prompt inputs)
// ---------------------------------------------------------------------------

/// The ticker budget row (`context.py:341-398`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TickerBudget {
    pub used: i64,
    pub waited: i64,
    pub granted: i64,
    pub enabled: bool,
}

/// Every preloaded input [`render_first_turn`] needs: the api
/// prompt-preview fetch side (`api/src/prompting`, `load_issue_context`)
/// as data. The store fills it with the `BUNDLE_*_SQL` queries;
/// assembly stays here.
#[derive(Debug, Clone, PartialEq)]
pub struct RenderBundle {
    pub issue: IssueView,
    pub project: ProjectView,
    pub workspace_slug: String,
    pub workspace_name: String,
    pub state: Option<StateView>,
    pub labels: Vec<String>,
    pub assignees: Vec<String>,
    pub project_states: Vec<context::ProjectStateView>,
    pub children: Vec<context::IssueRef>,
    pub relation_rows: Vec<context::RelationRow>,
    pub refs: HashMap<String, context::IssueRef>,
    pub directional_refs: HashMap<String, context::DirectionalRef>,
    pub comments: Vec<context::CommentView>,
    pub reviews: Vec<context::CodeReviewView>,
    pub remote: Option<context::RemoteView>,
    pub adapter: Option<context::AdapterNames>,
    /// The direct parent inlined (`context.py:582-593`); the loader
    /// walks `[issue, parent, … root]` with the cycle guard + depth-50
    /// cap (`context.py:55-75`) and inlines node 2.
    pub parent: Option<context::ParentView>,
    /// The full trail, only past a grandparent (`context.py:600-604`).
    pub lineage: Vec<context::LineageNode>,
    pub prior_run_count: i64,
    /// `None` when the issue never armed a ticker.
    pub ticker: Option<TickerBudget>,
    /// The new run's direct parent `done_payload` (by id, may be absent).
    pub direct_parent_payload: Option<Value>,
    /// Whether the new run has a parent run at all. Travels separately
    /// from `direct_parent_payload`: a parent with a NULL payload must
    /// render the fallback, never the ticker payload (PIDASHCONV-1232).
    pub has_parent_run: bool,
    /// The ticker-stashed resume parent `done_payload` (may be absent).
    pub ticker_parent_payload: Option<Value>,
    pub override_rows: Vec<composer::OverrideRow>,
    /// The project's stage setting, the latest hand-off and the run
    /// history ([`load_stage_inputs`]).
    pub stages: StageInputs,
}

/// The run half of a render call.
#[derive(Debug, Clone, PartialEq)]
pub struct RunRenderRef {
    pub run_id: Uuid,
    pub parent_run_id: Option<Uuid>,
    /// The raw stored trigger (`context.py:627` passes it to the
    /// template verbatim).
    pub trigger: String,
    pub executor_kind: AgentExecutorKind,
    pub tool_plan: Value,
    pub created_by_id: Uuid,
}

/// The rendered turn: prompt text plus the JSON manifest stamp.
/// `opendash_text` (`0.1.38..0.1.40`), `opendash_env_text` (`0.1.40..0.1.44`),
/// and `opendash_work_dir_text` (`>= 0.1.44`) are the runner-version variants
/// (see [`crate::prompting::cli`]), stamped into `run_config` by
/// [`save_rendered_prompt`].
#[derive(Debug, Clone, PartialEq)]
pub struct RenderedTurn {
    pub text: String,
    pub manifest: Value,
    pub opendash_text: Option<String>,
    pub opendash_env_text: Option<String>,
    pub opendash_work_dir_text: Option<String>,
}

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

/// Every failure the creation drivers report.
#[derive(Debug, Clone, thiserror::Error)]
pub enum CreationError {
    /// Any database failure (the store stringifies its `sqlx::Error` —
    /// this crate carries no `sqlx`).
    #[error("database error: {0}")]
    Db(String),
    /// A manual over-capacity `lock_cloud_creation_capacity` raise
    /// (`creation.py:173-174`): uncaught in Python, so it propagates.
    /// Carries `str(exc)` verbatim.
    #[error("cloud capacity refused: {0}")]
    CapacityRefused(String),
    /// A bare FK follow hit a dangling id (`RelatedObjectDoesNotExist`).
    #[error("missing row: {0}")]
    MissingRow(String),
}

/// An `execution_fields` failure: a refusal for the
/// `(ValueError, RuntimeError)` catch, or a store failure that
/// propagates (a DB error is not in the caught tuple).
#[derive(Debug, Clone, thiserror::Error)]
pub enum ExecutionError {
    /// `str(exc)` verbatim.
    #[error("{0}")]
    Refused(String),
    /// Any database failure.
    #[error(transparent)]
    Store(#[from] CreationError),
}

// ---------------------------------------------------------------------------
// Pure units
// ---------------------------------------------------------------------------

/// The effective work type a run created for `issue` *now* composes with
/// (`_work_type_for_issue`): stamped on `AgentRun.work_type` alongside
/// `phase_kind` as audit metadata (PDASHOSS01-234); nothing routes on it.
pub fn work_type_for_issue(issue: &IssueView, project: &ProjectView) -> &'static str {
    work_types::effective_work_type(
        issue.work_type.as_deref(),
        Some(project.default_work_type.as_str()),
    )
}

/// The prompt kind a run created for the issue *now* will render
/// (`_phase_kind_for_issue`, `service.py:157-167`): stamped on
/// `AgentRun.phase_kind`.
pub fn phase_kind_for_issue(state: Option<StateView>) -> String {
    let as_ref = state.as_ref().map(|state| StateRef {
        group: &state.group,
        name: &state.name,
    });
    let template = opendash_types::orchestration::template_name_for(as_ref.as_ref());
    recipes::kind_for(template, recipes::WORK_KIND_CODING).to_owned()
}

/// A run snapshot refreshed for the issue's current project
/// (`_run_config_for_issue`, `service.py:550-566`): model/approval
/// overrides survive, project-derived repo fields are replaced, and
/// the private handoff marker is stripped. `base` is never mutated.
///
/// `repos` is the project's merged repository list (NEWPIDASH-414):
/// it rides the `repos` key so runners that know about it clone every
/// repo. Runners that do not keep reading `repo_url` / `repo_ref`,
/// filled from the legacy repo, or the first entry when there is none.
pub fn run_config_for_issue(
    repo_url: Option<&str>,
    repo_ref: Option<&str>,
    git_work_branch: Option<&str>,
    base: Option<&Value>,
    repos: &[RenderedRepo],
) -> Value {
    let mut config: Map<String, Value> =
        base.and_then(Value::as_object).cloned().unwrap_or_default();
    config.remove(PROJECT_MOVE_HANDOFF_CONFIG_KEY);
    // The parent's `opendash` renders pair with the parent's prompt only.
    config.remove(cli::PROMPT_OPENDASH_KEY);
    config.remove(cli::PROMPT_OPENDASH_ENV_KEY);
    config.remove(cli::PROMPT_OPENDASH_WORK_DIR_KEY);
    let or_null = |value: Option<&str>| match value {
        Some(text) if !text.is_empty() => Value::String(text.to_owned()),
        _ => Value::Null,
    };
    let first = repos.first();
    let url = match repo_url {
        Some(text) if !text.is_empty() => Some(text.to_owned()),
        _ => first.map(|entry| entry.url.clone()),
    };
    let branch = match repo_ref {
        Some(text) if !text.is_empty() => Some(text.to_owned()),
        _ => first.and_then(|entry| entry.base_branch.clone()),
    };
    config.insert(
        "repo_url".to_owned(),
        url.map(Value::String).unwrap_or(Value::Null),
    );
    config.insert(
        "repo_ref".to_owned(),
        branch.map(Value::String).unwrap_or(Value::Null),
    );
    config.insert(
        "repos".to_owned(),
        serde_json::to_value(repos).unwrap_or(Value::Null),
    );
    config.insert("git_work_branch".to_owned(), or_null(git_work_branch));
    Value::Object(config)
}

/// Hex SHA-256 of a workpad body (NEWPIDASH-320 §6.1). The endpoint's
/// `updated_at` is the issue row's stamp — the agent's own state moves
/// change it — so the stale-write guard hashes the body instead, which
/// needs no migration.
pub fn workpad_sha256(body: &str) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(body.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The `run_config` key holding the workpad hash when the In Progress pass
/// started, which the `finish` workpad gate compares against
/// (`.ai_design/unified_workpad/design.md` §8.2). Only a continuation stamps
/// it, copied from its In Progress parent, so a note written by an earlier
/// run of the same pass counts. Server-only: the runner envelope never
/// copies it, and `workpad_sha256` stays the snapshot's own hash (the
/// update guard).
pub const STAGE_START_WORKPAD_SHA256: &str = "stage_start_workpad_sha256";

/// The [`STAGE_START_WORKPAD_SHA256`] a continuation of `parent` carries:
/// the parent's own start hash, else its snapshot hash, when both runs are
/// In Progress runs. `None` starts a new pass.
pub fn continued_stage_start_sha(parent: &RunView, kind: &str) -> Option<String> {
    if kind != recipes::KIND_CODING_TASK || parent.phase_kind != recipes::KIND_CODING_TASK {
        return None;
    }
    parent
        .run_config
        .get(STAGE_START_WORKPAD_SHA256)
        .or_else(|| parent.run_config.get("workpad_sha256"))
        .and_then(Value::as_str)
        .map(str::to_owned)
}

/// Whether a run of this phase kind carries the workpad snapshot: every
/// issue run (In Progress, review and test) reads and writes the workpad
/// (`.ai_design/unified_workpad/design.md` U1). Scheduler runs have no
/// issue and no workpad.
pub fn carries_workpad(kind: &str) -> bool {
    matches!(
        kind,
        recipes::KIND_CODING_TASK | recipes::KIND_REVIEW | recipes::KIND_TEST
    )
}

/// Stamp the runner-context fields onto a run config (NEWPIDASH-320 §6.3,
/// §6.1): `issue_identifier` for issue runs, `project_identifier` for
/// issue and scheduler runs, and the workpad snapshot (`workpad_body` +
/// `workpad_sha256`) for issue runs ([`carries_workpad`]). `None` leaves the
/// config untouched, so old runners and old servers keep working: the envelope
/// copies only keys that are present.
pub fn stamp_run_context(
    config: Value,
    issue_identifier: Option<&str>,
    project_identifier: Option<&str>,
    workpad_body: Option<&str>,
) -> Value {
    let mut map = config.as_object().cloned().unwrap_or_default();
    if let Some(identifier) = issue_identifier {
        map.insert(
            "issue_identifier".to_owned(),
            Value::String(identifier.to_owned()),
        );
    }
    if let Some(identifier) = project_identifier {
        map.insert(
            "project_identifier".to_owned(),
            Value::String(identifier.to_owned()),
        );
    }
    if let Some(body) = workpad_body {
        map.insert("workpad_body".to_owned(), Value::String(body.to_owned()));
        map.insert(
            "workpad_sha256".to_owned(),
            Value::String(workpad_sha256(body)),
        );
    }
    Value::Object(map)
}

/// The runner to pin a follow-up to (`_pinned_runner_for`,
/// `service.py:528-547`, `70d684af`): the parent's runner when still
/// eligible. `runner` is `None` when the parent has no runner;
/// `target_pod_id` is the run's pod (`None` skips the pod check).
///
/// A runner that is offline, or has no fresh heartbeat, is not
/// eligible: only the pinned runner may take a pinned run, so pinning
/// to a runner that is gone would park the run in QUEUED and block
/// every later run on the issue. A BUSY runner is alive and stays
/// eligible; the pinned run waits for it. `09738d222`: an
/// operator-paused runner is not eligible either — its pins would only
/// wait out the pause. #2903: a pin is also refused unless
/// `locality_pin_allowed` — engines pin only while they take pod work
/// (pod_member and unpaused); own-agent runners always pin.
pub fn pinned_runner_for(
    runner: Option<&RunnerView>,
    target_pod_id: Option<Uuid>,
    now: DateTime<Utc>,
) -> Option<Uuid> {
    let runner = runner?;
    let is_opendash_agent = runner.provisioning
        == opendash_db::runner_enroll::columns::enums::RUNNER_PROVISIONING_DESKTOP_BUNDLED;
    let pod_member = runner.pod_dispatch
        == opendash_db::runner_enroll::columns::enums::RUNNER_POD_DISPATCH_POD_MEMBER;
    if !opendash_auth::permissions::runner::locality_pin_allowed(
        true,
        is_opendash_agent,
        pod_member,
        runner.engine_paused,
    ) {
        return None;
    }
    if runner.status == RUNNER_STATUS_REVOKED || runner.status == RUNNER_STATUS_OFFLINE {
        return None;
    }
    if runner
        .last_heartbeat_at
        .is_none_or(|hb| hb < now - Duration::seconds(HEARTBEAT_GRACE_SECS))
    {
        return None;
    }
    if runner.paused_at.is_some() {
        return None;
    }
    if target_pod_id.is_some_and(|pod| runner.pod_id != pod) {
        return None;
    }
    Some(runner.id)
}

/// The latest-run input to [`select_parent_for_next_run`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParentCandidate<'a> {
    pub id: Uuid,
    pub phase_kind: &'a str,
}

/// `(parent, fresh_session)` for a run created on the issue *now*
/// (`parent_for_next_run`, `service.py:110-154`): same stage → the
/// latest run; `fresh_session_on_entry` stage → no parent; hand-back
/// into In Progress → the ticker-captured implementation run, else a
/// fresh session.
pub fn select_parent_for_next_run(
    latest: Option<ParentCandidate<'_>>,
    state: Option<StateView>,
    cross_stage: Option<bool>,
    resume_parent_run_id: Option<Uuid>,
) -> (Option<Uuid>, bool) {
    let Some(latest) = latest else {
        return (None, true);
    };
    let as_ref = state.as_ref().map(|state| StateRef {
        group: &state.group,
        name: &state.name,
    });
    let cfg: Option<&PhaseConfig> =
        opendash_types::orchestration::phase_config_for(as_ref.as_ref());
    let Some(cfg) = cfg else {
        return (Some(latest.id), false);
    };
    let cross_stage = cross_stage.unwrap_or_else(|| {
        let latest_kind = if latest.phase_kind.is_empty() {
            recipes::KIND_CODING_TASK
        } else {
            latest.phase_kind
        };
        let template = opendash_types::orchestration::template_name_for(as_ref.as_ref());
        latest_kind != recipes::kind_for(template, recipes::WORK_KIND_CODING)
    });
    if !cross_stage {
        return (Some(latest.id), false);
    }
    if cfg.fresh_session_on_entry {
        return (None, true);
    }
    if let Some(resume) = resume_parent_run_id {
        return (Some(resume), false);
    }
    (None, true)
}

/// The fallback `created_by` chain (`_resolve_fallback_creator`,
/// `service.py:303-316`): issue creator → project lead → default
/// assignee → `None`.
pub fn fallback_creator_select(
    created_by_id: Option<Uuid>,
    project_lead_id: Option<Uuid>,
    default_assignee_id: Option<Uuid>,
) -> Option<Uuid> {
    created_by_id.or(project_lead_id).or(default_assignee_id)
}

/// The pod pick (`_resolve_pod_for_issue`, `service.py:319-338`):
/// the live assigned pod when the fetch hit, else the project
/// default. The caller returns `None` without fetching when the
/// issue has no project.
pub fn resolve_pod_select(assigned: Option<&PodView>, default: Option<&PodView>) -> Option<Uuid> {
    assigned.or(default).map(|pod| pod.id)
}

/// The handoff marker on a source run's config (`service.py:682-685`):
/// `{}` / missing / null → `None`.
pub fn handoff_marker(run_config: &Value) -> Option<Map<String, Value>> {
    let marker = run_config
        .get(PROJECT_MOVE_HANDOFF_CONFIG_KEY)
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    (!marker.is_empty()).then_some(marker)
}

/// Stamp one marker key back onto a source config (the
/// `replacement_run_id` / `suppressed` writes, `service.py:693-696,
/// :704-707, :728-731`).
pub fn stamp_handoff_marker(run_config: &Value, key: &str, value: Value) -> Value {
    let mut config = run_config.as_object().cloned().unwrap_or_default();
    let mut marker = config
        .get(PROJECT_MOVE_HANDOFF_CONFIG_KEY)
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    marker.insert(key.to_owned(), value);
    config.insert(
        PROJECT_MOVE_HANDOFF_CONFIG_KEY.to_owned(),
        Value::Object(marker),
    );
    Value::Object(config)
}

// ---------------------------------------------------------------------------
// Render assembly (services-side; the seam preloads the bundle)
// ---------------------------------------------------------------------------

/// The issue's budget pool + clock (`_tick_context`,
/// `context.py:341-398`): cap = pool + granted + waited (`-1` is
/// infinite), interval through the current phase's column. `None`
/// (JSON null) when no ticker row exists.
pub fn tick_value(
    ticker: Option<&TickerBudget>,
    pool: i64,
    interval_impl: i64,
    interval_review: i64,
    interval_test: i64,
    state: Option<&StateView>,
) -> Option<Value> {
    let ticker = ticker?;
    let cap = if pool == -1 {
        context::TickCap::Infinite
    } else {
        context::TickCap::Finite(pool + ticker.granted + ticker.waited)
    };
    let wait_allowance = if pool == -1 {
        0
    } else {
        (pool - ticker.waited).max(0)
    };
    // `cadence_fields_for`: the registered ticking state's column, else
    // the implementation default (`agent_phases.py:191-200`).
    let interval_seconds = match state {
        Some(state) if state.group == "started" && state.name == "In Progress" => interval_impl,
        Some(state) if state.group == "review" && state.name == "In Review" => interval_review,
        Some(state) if state.group == "test" && state.name == "In Test" => interval_test,
        _ => interval_impl,
    };
    context::tick_context(&context::TickerView {
        used: ticker.used,
        waited: ticker.waited,
        enabled: ticker.enabled,
        cap,
        wait_allowance,
        interval_seconds,
    })
}

/// The review prompt's implementation payload (`context.py:401-416`):
/// the run's own parent when one exists, else the ticker-stashed resume
/// parent.
pub fn parent_done_payload(
    direct_parent_payload: Option<&Value>,
    has_parent_run: bool,
    ticker_parent_payload: Option<&Value>,
) -> String {
    let picked = context::resolve_parent_payload(
        direct_parent_payload,
        has_parent_run,
        ticker_parent_payload,
    );
    context::parent_done_payload_json(picked)
}

/// Render the prompt for the run executing the issue
/// (`build_first_turn`, `composer.py:383-415`): assemble the context
/// from the preloaded bundle, compose (cloud runs take the
/// defaults-only path with a versioned manifest), and return the text
/// plus the manifest stamp. `Err` carries the composer message —
/// the `str(exc)` of the `_PROMPT_BUILD_ERRORS` catch.
/// `extra_toolsets_schema_tool` is the EE seam value, consulted by the
/// caller only when the plan enables extra toolsets.
pub fn render_first_turn(
    bundle: &RenderBundle,
    kind: &str,
    run: &RunRenderRef,
) -> Result<RenderedTurn, String> {
    let issue = &bundle.issue;
    let project = &bundle.project;
    let related =
        context::related_context(&issue.id.to_string(), &bundle.relation_rows, &bundle.refs);
    let by_type = context::directional_relations_context(
        &issue.id.to_string(),
        &bundle.relation_rows,
        &bundle.directional_refs,
    );
    let relations = context::relations_context(&by_type);
    let repo = context::repo_context(
        &context::ProjectRepoView {
            url: project.repo_url.clone(),
            base_branch: project.base_branch.clone(),
            repos: project.repos.clone(),
        },
        issue.git_work_branch.as_deref(),
        bundle.remote.as_ref(),
        bundle.adapter.as_ref(),
    );
    let input = context::IssueContextInput {
        issue_id: issue.id.to_string(),
        project_identifier: project.identifier.clone(),
        sequence_id: i64::from(issue.sequence_id),
        title: issue.name.clone(),
        description_stripped: issue.description_stripped.clone(),
        state_name: bundle.state.as_ref().map(|state| state.name.clone()),
        state_group: bundle.state.as_ref().map(|state| state.group.clone()),
        priority: issue.priority.clone(),
        labels: bundle.labels.clone(),
        assignees: bundle.assignees.clone(),
        target_date_iso: issue
            .target_date
            .map(|date| date.format("%Y-%m-%d").to_string()),
        project_states: bundle.project_states.clone(),
        workspace_slug: bundle.workspace_slug.clone(),
        workspace_name: bundle.workspace_name.clone(),
        project_id: project.id.to_string(),
        project_name: project.name.clone(),
        project_description: project.description.clone(),
        issue_work_type: issue.work_type.clone(),
        project_default_work_type: Some(project.default_work_type.clone()),
        repo,
        code_reviews: context::code_reviews_context(&bundle.reviews),
        parent: bundle.parent.clone(),
        ancestors: bundle.lineage.clone(),
        children: Value::Array(context::children_context(&bundle.children)),
        related: Value::Array(related),
        relations,
        run_id: run.run_id.to_string(),
        rendered_at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        run_template_name: kind.to_owned(),
        attempt: context::compute_attempt(bundle.prior_run_count),
        trigger: Some(run.trigger.clone()),
        executor_kind: run.executor_kind.value().to_owned(),
        available_tools: run.tool_plan.get("tools").cloned().unwrap_or(Value::Null),
        unavailable_capabilities: run
            .tool_plan
            .get("unavailable_capabilities")
            .cloned()
            .unwrap_or(Value::Null),
        // P4: extra toolsets died with the retired plane; the
        // keys still render (always false/empty).
        extra_toolsets_enabled: false,
        extra_toolsets_schema_tool: String::new(),
        limits: run.tool_plan.get("limits").cloned().unwrap_or(Value::Null),
        tick: tick_value(
            bundle.ticker.as_ref(),
            project.pool,
            project.interval_impl,
            project.interval_review,
            project.interval_test,
            bundle.state.as_ref(),
        ),
        comments_section: context::comments_section(&bundle.comments),
        parent_done_payload: parent_done_payload(
            bundle.direct_parent_payload.as_ref(),
            bundle.has_parent_run,
            bundle.ticker_parent_payload.as_ref(),
        ),
        workpad_body: issue.workpad.clone().unwrap_or_default(),
        agent_stages: bundle.stages.agent_stages,
        stage_history: context::stage_history(&bundle.stages.stage_history),
    };
    let context_value = context::build_context(&input);
    // Override keys are workspace/user UUID strings (`load_index`),
    // not the slug.
    let workspace_id = issue.workspace_id.to_string();
    let user_id = user_id_for_run(&run.trigger, run.created_by_id);
    let tool_catalog_version = run
        .tool_plan
        .get("catalog_version")
        .and_then(Value::as_i64)
        .unwrap_or(1);
    // `getattr(run, "executor_kind", None)` (`composer.py:412`): creation
    // runs always carry the column, so this is always `Some`.
    let executor_kind = Some(run.executor_kind.value());
    let turn = context::build_first_turn(
        kind,
        &context_value,
        &composer::build_override_index(
            Some(workspace_id.as_str()),
            user_id.as_deref(),
            &bundle.override_rows,
        ),
        Some(workspace_id.as_str()),
        user_id.as_deref(),
        executor_kind,
        tool_catalog_version,
        Some(work_type_for_issue(issue, project)),
    )
    .map_err(|error| error.message().to_owned())?;
    let manifest = turn
        .manifest
        .as_ref()
        .map(|manifest| manifest.to_json())
        .unwrap_or(Value::Null);
    Ok(RenderedTurn {
        text: turn.text,
        manifest,
        opendash_text: turn.opendash_text,
        opendash_env_text: turn.opendash_env_text,
        opendash_work_dir_text: turn.opendash_work_dir_text,
    })
}

// ---------------------------------------------------------------------------
// Seams
// ---------------------------------------------------------------------------

/// Storage + executor seam for the creation drivers.
///
/// Methods mirror the Django ORM calls in `service.py`, one per query
/// shape; the SQL text for each lives in the adjacent `*_SQL` consts,
/// which the pool implementation must execute verbatim. The three
/// `cloud_agent.creation` calls are methods here (the jobs-side store
/// delegates them to the merged `jobs::run_dispatch` functions) so the
/// Python control flow stays services-side in verbatim order.
///
/// Native `async fn` in trait (stable since 1.75): no `async-trait`
/// dependency enters the lockfile for this seam.
#[allow(async_fn_in_trait)]
pub trait CreationSeam {
    /// The issue row ([`ISSUE_SELECT_SQL`]).
    async fn issue(&mut self, issue_id: Uuid) -> Result<IssueView, CreationError>;
    /// The project row ([`PROJECT_SELECT_SQL`]).
    async fn project(&mut self, project_id: Uuid) -> Result<ProjectView, CreationError>;
    /// The state row ([`STATE_SELECT_SQL`]), or `None` when the id is
    /// `None` (a set id with no row is [`CreationError::MissingRow`],
    /// the dangling-FK raise).
    async fn state(&mut self, state_id: Option<Uuid>) -> Result<Option<StateView>, CreationError>;
    /// `_latest_prior_run` ([`latest_prior_run_sql`]).
    async fn latest_prior_run(&mut self, issue_id: Uuid) -> Result<Option<RunView>, CreationError>;
    /// `_active_run_for` ([`active_run_sql`]).
    async fn active_run_for(&mut self, issue_id: Uuid) -> Result<Option<RunView>, CreationError>;
    /// One unlocked run row ([`run_select_sql`]).
    async fn run(&mut self, run_id: Uuid) -> Result<Option<RunView>, CreationError>;
    /// The parent's runner ([`RUNNER_SELECT_SQL`]).
    async fn runner(&mut self, runner_id: Uuid) -> Result<Option<RunnerView>, CreationError>;
    /// The live assigned pod ([`ASSIGNED_POD_SELECT_SQL`]).
    async fn assigned_pod(&mut self, pod_id: Uuid) -> Result<Option<PodView>, CreationError>;
    /// The live project-default pod ([`DEFAULT_POD_SELECT_SQL`]).
    async fn default_pod_for_project(
        &mut self,
        project_id: Uuid,
    ) -> Result<Option<PodView>, CreationError>;
    /// The ticker's `resume_parent_run_id` ([`TICKER_RESUME_SELECT_SQL`]):
    /// `None` covers both a NULL pointer and no ticker row.
    async fn resume_parent_run_id(&mut self, issue_id: Uuid)
        -> Result<Option<Uuid>, CreationError>;
    /// The unlocked work-item id ([`WORK_ITEM_ID_SELECT_SQL`]).
    async fn work_item_id_for_run(&mut self, run_id: Uuid) -> Result<Option<Uuid>, CreationError>;
    /// The handoff issue lock + bundle ([`ISSUE_LOCK_SQL`], issue → run
    /// order; `all_objects`, no deleted guard).
    async fn lock_issue_for_handoff(
        &mut self,
        issue_id: Uuid,
    ) -> Result<Option<LockedIssue>, CreationError>;
    /// The handoff source-run lock ([`run_lock_sql`]).
    async fn lock_run_for_handoff(
        &mut self,
        run_id: Uuid,
    ) -> Result<Option<RunView>, CreationError>;
    /// Creator flags for the executor seam ([`USER_FLAGS_SELECT_SQL`]).
    async fn user_flags(&mut self, user_id: Uuid) -> Result<UserFlags, CreationError>;
    /// The full-row INSERT ([`RUN_INSERT_SQL`] + `RETURNING` the
    /// [`RUN_VIEW_COLUMNS`] projection, like `objects.create`).
    async fn insert_run(&mut self, row: &NewAgentRun) -> Result<RunView, CreationError>;
    /// `run.save(update_fields=["prompt", "prompt_manifest"])`
    /// ([`PROMPT_UPDATE_SQL`]).
    async fn save_prompt(
        &mut self,
        run_id: Uuid,
        prompt: &str,
        manifest: &Value,
    ) -> Result<(), CreationError>;
    /// `source.save(update_fields=["run_config"])`
    /// ([`RUN_CONFIG_UPDATE_SQL`]).
    async fn save_run_config(&mut self, run_id: Uuid, config: &Value) -> Result<(), CreationError>;
    /// `execution_fields` (`creation.py:11-89`). [`ExecutionError::Refused`]
    /// carries `str(exc)` verbatim for the `(ValueError, RuntimeError)`
    /// catch; [`ExecutionError::Store`] propagates.
    async fn execution_fields(
        &mut self,
        req: &ExecutionRequest,
    ) -> Result<ExecutionFields, ExecutionError>;
    /// `dispatch_after_commit` (`creation.py:148-152`): collect the run
    /// id for post-commit dispatch. Nothing executes inline.
    fn dispatch_after_commit(&mut self, run_id: Uuid);
    /// Every preloaded prompt input for the new run (the `BUNDLE_*_SQL`
    /// queries). `parent_run_id` feeds the direct-parent payload pick;
    /// `trigger` + `created_by_id` feed the override user pick
    /// (`user_id_for_run`) without an extra run read.
    async fn render_bundle(
        &mut self,
        issue_id: Uuid,
        run_id: Uuid,
        parent_run_id: Option<Uuid>,
        trigger: &str,
        created_by_id: Uuid,
    ) -> Result<RenderBundle, CreationError>;
    /// (P4: the extra-toolsets schema tool died with the toolsets seam.)
    /// The dedicated-runner pin decision for one creation (design
    /// §9.1/§9.2 + §11.2/§23.3): the H-11/H-10 refusal answered in
    /// the same probe as the pin (Django `dedicated_run_refusal`
    /// then `resolve_run_pin` read the same assignment). A refused
    /// caller creates nothing; the comments are filed by the seam.
    async fn dedicated_pin(
        &mut self,
        args: &DedicatedPinArgs<'_>,
    ) -> Result<PinOutcome, CreationError>;
    /// One §11.2/§23.3 system comment (Django
    /// `_post_dedicated_refusal_comment` /
    /// `_post_dedicated_waiting_comment` /
    /// `_post_pod_once_started_comment`).
    async fn insert_system_comment(
        &mut self,
        comment: &NewSystemComment,
    ) -> Result<(), CreationError>;
    /// `parent.thread_id = ""; parent.save(update_fields=["thread_id"])`
    /// (`service.py:494-495,896-897`, `pod_once`, §23.3).
    async fn clear_parent_thread(&mut self, run_id: Uuid) -> Result<(), CreationError>;
    /// The §23.3 `pod_once` started-comment row (Django
    /// `_post_pod_once_started_comment`, `scheduling.py:1044-1067`),
    /// filed by [`Self::insert_system_comment`] after a successful
    /// create.
    async fn pod_once_started_comment(
        &mut self,
        issue_id: Uuid,
        pod_id: Uuid,
        actor_id: Uuid,
        now: DateTime<Utc>,
    ) -> Result<NewSystemComment, CreationError>;
}

/// The one-method seam for the `finalize_agent_run(run.id, FAILED, …)`
/// call sites in this module (`agent_run_finalization.py:48-86`).
/// Finalization is runner D-15 (downstream of D-12 — no edge, it would
/// deadlock): D-15 implements this trait later, and L7 reuses it via
/// its L6 edge. The jobs-side store implements the row effects now
/// (status/ended_at/NULLs + updates, the cloud terminal event, the
/// terminal-effects capture) without executing terminal effects.
#[allow(async_fn_in_trait)]
pub trait FinalizeAgentRunSeam {
    /// Mark the run FAILED with the updates and return the refreshed
    /// row (`finalize_agent_run` + `refresh_from_db`). The Python
    /// ignores the first-writer-wins verdict and refreshes anyway —
    /// so does this: an already-terminal row is returned as-is.
    async fn finalize_failed_run(
        &mut self,
        run_id: Uuid,
        error_code: &str,
        error: &str,
        now: DateTime<Utc>,
    ) -> Result<RunView, CreationError>;
}

// ---------------------------------------------------------------------------
// Drivers (Python control flow, verbatim order)
// ---------------------------------------------------------------------------

/// One `_create_and_dispatch_run` call (`service.py:735-743`).
#[derive(Debug, Clone, PartialEq)]
pub struct CreateDispatchRequest {
    pub issue_id: Uuid,
    /// The pre-resolved parent (`parent_for_next_run`), `None` for a
    /// first run.
    pub parent: Option<RunView>,
    pub creator_id: Uuid,
    pub pod_id: Uuid,
    /// One-shot pod run (§23.3): the dedicated pin is bypassed for
    /// this run only, and the parent's thread (the resume hint) is
    /// cleared.
    pub pod_once: bool,
    pub fresh_session: bool,
    /// The trigger to stamp, carried verbatim like Django's
    /// `trigger: str` (`service.py:742`): usually a member value,
    /// but the dispatch path forwards the stored `triggered_by`
    /// string, which may sit outside [`AgentRunTrigger`].
    pub trigger: String,
    /// The clock for `created_at` / `ended_at` (frozen in tests).
    pub now: DateTime<Utc>,
}

/// One `_create_continuation_run` call (`service.py:443`).
#[derive(Debug, Clone, PartialEq)]
pub struct ContinuationRequest {
    pub issue_id: Uuid,
    pub parent: RunView,
    pub creator_id: Uuid,
    pub pod_id: Uuid,
    /// One-shot pod run (§23.3): the dedicated pin is bypassed for
    /// this run only, and the parent's thread (the resume hint) is
    /// cleared.
    pub pod_once: bool,
    /// The trigger to stamp, carried verbatim like Django's
    /// `trigger: str` (`service.py:443`): usually a member value,
    /// but the dispatch path forwards the stored `triggered_by`
    /// string, which may sit outside [`AgentRunTrigger`].
    pub trigger: String,
    /// The clock for `created_at` / `ended_at` (frozen in tests).
    pub now: DateTime<Utc>,
}

/// One `_create_project_move_handoff_run` call (`service.py:569`).
#[derive(Debug, Clone, PartialEq)]
pub struct HandoffCreateRequest {
    pub issue_id: Uuid,
    /// The stopped source run (lineage parent + creator donor).
    pub parent: RunView,
    pub pod_id: Uuid,
    /// The clock for `created_at` / `ended_at` (frozen in tests).
    pub now: DateTime<Utc>,
}

/// Fail the run with `prompt_build_failed` and map to the
/// `render-failed` reason (`service.py:506-521, :625-638, :810-822`).
async fn fail_render<S: FinalizeAgentRunSeam>(
    fin: &mut S,
    run_id: Uuid,
    message: &str,
    now: DateTime<Utc>,
) -> Result<RunView, CreationError> {
    fin.finalize_failed_run(
        run_id,
        ERROR_CODE_PROMPT_BUILD_FAILED,
        &format!("prompt build failed: {message}"),
        now,
    )
    .await
}

/// Render the new run's first turn through the preloaded bundle
/// (`run.prompt = build_first_turn(issue, run)`). The outer error is a
/// store failure (propagates, like an ORM error outside the
/// `_PROMPT_BUILD_ERRORS` catch); the inner `Err` is the composer
/// message for the `render-failed` path.
async fn render_new_run<C: CreationSeam>(
    seam: &mut C,
    issue_id: Uuid,
    run_id: Uuid,
    parent_run_id: Option<Uuid>,
    kind: &str,
    run_ref: &RunRenderRef,
) -> Result<Result<RenderedTurn, String>, CreationError> {
    let bundle = seam
        .render_bundle(
            issue_id,
            run_id,
            parent_run_id,
            &run_ref.trigger,
            run_ref.created_by_id,
        )
        .await?;
    Ok(render_first_turn(&bundle, kind, run_ref))
}

/// Create a fresh `AgentRun` and dispatch it
/// (`_create_and_dispatch_run`, `service.py:735-830`).
///
/// `fresh_session=True` clears `parent_run` and `pinned_runner` so the
/// new phase's template body lands as the system prompt of a brand-new
/// agent session.
pub async fn create_and_dispatch_run<S: CreationSeam + FinalizeAgentRunSeam>(
    seam: &mut S,
    req: &CreateDispatchRequest,
) -> Result<TransitionOutcome, CreationError> {
    let issue = seam.issue(req.issue_id).await?;
    let project_id = issue
        .project_id
        .ok_or_else(|| CreationError::MissingRow("issue has no project".to_owned()))?;
    let project = seam.project(project_id).await?;
    let automatic = is_automatic_issue_trigger(&req.trigger);
    let flags = seam.user_flags(req.creator_id).await?;
    let execution = match seam
        .execution_fields(&ExecutionRequest {
            project_id: project.id,
            workspace_id: project.workspace_id,
            default_agent_executor: project.default_agent_executor.clone(),
            run_kind: "issue".to_owned(),
            has_issue: true,
            actor: Some(ActorRequest {
                id: req.creator_id,
                flags,
            }),
            automatic,
            requested: issue.agent_executor.clone(),
        })
        .await
    {
        Ok(execution) => execution,
        Err(ExecutionError::Refused(message)) => {
            return Ok(TransitionOutcome {
                created_run: None,
                reason: message,
            })
        }
        Err(ExecutionError::Store(error)) => return Err(error),
    };
    let admission_error = execution.cloud_admission_error.clone();
    let effective_parent = if req.fresh_session {
        None
    } else {
        req.parent.clone()
    };
    let mut computed_pin = None;
    if !req.fresh_session {
        if let Some(parent) = effective_parent.as_ref() {
            if let Some(runner_id) = parent.runner_id {
                let runner = seam.runner(runner_id).await?;
                computed_pin = pinned_runner_for(runner.as_ref(), Some(req.pod_id), req.now);
            }
        }
    }
    // The dedicated pin (§9.1): a dedicated issue pins its runner,
    // whatever the parent/locality path computed.
    let pin_kind = if issue.assigned_runner_id.is_some() {
        let outcome = seam
            .dedicated_pin(&DedicatedPinArgs {
                issue_id: issue.id,
                parent: effective_parent.as_ref(),
                pod_id: Some(req.pod_id),
                fresh_session: req.fresh_session,
                creator_id: Some(req.creator_id),
                trigger: req.trigger.as_str(),
                pod_once: req.pod_once,
                actor_id: req.creator_id,
                now: req.now,
            })
            .await?;
        computed_pin = outcome.runner_id;
        outcome.pin_kind
    } else {
        String::new()
    };
    let pinned_runner = execution.merge_pin(computed_pin);
    let state = seam.state(issue.state_id).await?;
    let kind = phase_kind_for_issue(state);
    let run_id = Uuid::new_v4();
    // Runner context (NEWPIDASH-320 §6.1, §6.3): the workpad snapshot
    // rides along for every issue run (`.ai_design/unified_workpad/`).
    let workpad_snapshot =
        carries_workpad(&kind).then(|| issue.workpad.clone().unwrap_or_default());
    let run_config = stamp_run_context(
        run_config_for_issue(
            project.repo_url.as_deref(),
            project.base_branch.as_deref(),
            issue.git_work_branch.as_deref(),
            None,
            &project.repos,
        ),
        Some(&context::issue_identifier(
            &project.identifier,
            i64::from(issue.sequence_id),
        )),
        Some(&project.identifier),
        workpad_snapshot.as_deref(),
    );
    let run = seam
        .insert_run(&NewAgentRun {
            id: run_id,
            workspace_id: issue.workspace_id,
            created_by_id: req.creator_id,
            pod_id: req.pod_id,
            pinned_runner_id: pinned_runner,
            work_item_id: issue.id,
            parent_run_id: effective_parent.as_ref().map(|parent| parent.id),
            executor_kind: execution.executor_kind,
            error_details: initial_error_details(
                execution.error_code.as_deref().unwrap_or_default(),
            ),
            tool_plan: execution.tool_plan.clone(),
            trigger: req.trigger.clone(),
            phase_kind: kind.clone(),
            work_type: work_type_for_issue(&issue, &project).to_owned(),
            run_config,
            now: req.now,
            pin_kind: pin_kind.clone(),
        })
        .await?;
    if let Some(admission) = admission_error {
        let failed = seam
            .finalize_failed_run(run.id, &admission.code, &admission.detail, req.now)
            .await?;
        return Ok(TransitionOutcome {
            created_run: Some(failed.id),
            reason: admission.code,
        });
    }
    let turn = match render_new_run(
        seam,
        issue.id,
        run.id,
        run.parent_run_id,
        &kind,
        &RunRenderRef {
            run_id: run.id,
            parent_run_id: run.parent_run_id,
            trigger: run.trigger.clone(),
            executor_kind: run.executor_kind,
            // The in-memory plan: Postgres normalizes jsonb key order on
            // write, while Django composes from the in-memory attribute
            // (`run.prompt = build_first_turn(issue, run)` before any
            // `refresh_from_db`; `service.py:811`). The `Limits:` line
            // must print `policy.py` dict order (PIDASHCONV-1072).
            tool_plan: execution.tool_plan.clone(),
            created_by_id: run.created_by_id,
        },
    )
    .await?
    {
        Ok(turn) => turn,
        Err(message) => {
            let failed = fail_render(seam, run.id, &message, req.now).await?;
            return Ok(TransitionOutcome {
                created_run: Some(failed.id),
                reason: REASON_RENDER_FAILED.to_owned(),
            });
        }
    };
    save_rendered_prompt(seam, &run, &turn).await?;
    seam.dispatch_after_commit(run.id);
    Ok(TransitionOutcome {
        created_run: Some(run.id),
        reason: REASON_CREATED.to_owned(),
    })
}

/// Create R_next as a follow-up to `parent` with optional pin
/// (`_create_continuation_run`, `service.py:443-525`).
///
/// "Continuation" is a historical name: the new run renders a
/// self-sufficient full prompt on a fresh agent session — `parent` is
/// lineage / pin selection only.
pub async fn create_continuation_run<S: CreationSeam + FinalizeAgentRunSeam>(
    seam: &mut S,
    req: &ContinuationRequest,
) -> Result<ContinuationOutcome, CreationError> {
    let issue = seam.issue(req.issue_id).await?;
    let project_id = issue
        .project_id
        .ok_or_else(|| CreationError::MissingRow("issue has no project".to_owned()))?;
    let project = seam.project(project_id).await?;
    let mut computed_pin = None;
    if let Some(runner_id) = req.parent.runner_id {
        let runner = seam.runner(runner_id).await?;
        computed_pin = pinned_runner_for(runner.as_ref(), Some(req.pod_id), req.now);
    }
    let automatic = is_automatic_issue_trigger(&req.trigger);
    let flags = seam.user_flags(req.creator_id).await?;
    let execution = match seam
        .execution_fields(&ExecutionRequest {
            project_id: project.id,
            workspace_id: project.workspace_id,
            default_agent_executor: project.default_agent_executor.clone(),
            run_kind: "issue".to_owned(),
            has_issue: true,
            actor: Some(ActorRequest {
                id: req.creator_id,
                flags,
            }),
            automatic,
            requested: issue.agent_executor.clone(),
        })
        .await
    {
        Ok(execution) => execution,
        Err(ExecutionError::Refused(message)) => {
            return Ok(ContinuationOutcome {
                created_run: None,
                coalesced_into: None,
                reason: message,
            })
        }
        Err(ExecutionError::Store(error)) => return Err(error),
    };
    let admission_error = execution.cloud_admission_error.clone();
    // The dedicated pin (§9.2): a dedicated issue pins its runner,
    // whatever the parent/locality path computed.
    let pin_kind = if issue.assigned_runner_id.is_some() {
        let outcome = seam
            .dedicated_pin(&DedicatedPinArgs {
                issue_id: issue.id,
                parent: Some(&req.parent),
                pod_id: Some(req.pod_id),
                fresh_session: false,
                creator_id: Some(req.creator_id),
                trigger: req.trigger.as_str(),
                pod_once: req.pod_once,
                actor_id: req.creator_id,
                now: req.now,
            })
            .await?;
        computed_pin = outcome.runner_id;
        outcome.pin_kind
    } else {
        String::new()
    };
    let state = seam.state(issue.state_id).await?;
    let kind = phase_kind_for_issue(state);
    // Continuation inserts the literal repo snapshot, not the
    // `_run_config_for_issue` refresh (`service.py:489-493`): same
    // three keys, no base to strip — plus the runner context
    // (NEWPIDASH-320 §6.1, §6.3).
    let workpad_snapshot =
        carries_workpad(&kind).then(|| issue.workpad.clone().unwrap_or_default());
    let mut run_config = stamp_run_context(
        run_config_for_issue(
            project.repo_url.as_deref(),
            project.base_branch.as_deref(),
            issue.git_work_branch.as_deref(),
            None,
            &project.repos,
        ),
        Some(&context::issue_identifier(
            &project.identifier,
            i64::from(issue.sequence_id),
        )),
        Some(&project.identifier),
        workpad_snapshot.as_deref(),
    );
    // The workpad gate measures from the start of the In Progress pass,
    // not from this continuation (design §8.2).
    if let (Some(start), Some(map)) = (
        continued_stage_start_sha(&req.parent, &kind),
        run_config.as_object_mut(),
    ) {
        map.insert(STAGE_START_WORKPAD_SHA256.to_owned(), Value::String(start));
    }
    let run_id = Uuid::new_v4();
    let run = seam
        .insert_run(&NewAgentRun {
            id: run_id,
            workspace_id: issue.workspace_id,
            created_by_id: req.creator_id,
            pod_id: req.pod_id,
            pinned_runner_id: execution.merge_pin(computed_pin),
            work_item_id: issue.id,
            parent_run_id: Some(req.parent.id),
            executor_kind: execution.executor_kind,
            error_details: initial_error_details(
                execution.error_code.as_deref().unwrap_or_default(),
            ),
            tool_plan: execution.tool_plan.clone(),
            trigger: req.trigger.clone(),
            phase_kind: kind.clone(),
            work_type: work_type_for_issue(&issue, &project).to_owned(),
            run_config,
            now: req.now,
            pin_kind: pin_kind.clone(),
        })
        .await?;
    if let Some(admission) = admission_error {
        let failed = seam
            .finalize_failed_run(run.id, &admission.code, &admission.detail, req.now)
            .await?;
        return Ok(ContinuationOutcome {
            created_run: Some(failed.id),
            coalesced_into: None,
            reason: admission.code,
        });
    }
    let turn = match render_new_run(
        seam,
        issue.id,
        run.id,
        run.parent_run_id,
        &kind,
        &RunRenderRef {
            run_id: run.id,
            parent_run_id: run.parent_run_id,
            trigger: run.trigger.clone(),
            executor_kind: run.executor_kind,
            // The in-memory plan, not the round-tripped row (see the
            // dispatch site; `service.py:507` composes pre-refresh).
            tool_plan: execution.tool_plan.clone(),
            created_by_id: run.created_by_id,
        },
    )
    .await?
    {
        Ok(turn) => turn,
        Err(message) => {
            let failed = fail_render(seam, run.id, &message, req.now).await?;
            return Ok(ContinuationOutcome {
                created_run: Some(failed.id),
                coalesced_into: None,
                reason: REASON_RENDER_FAILED.to_owned(),
            });
        }
    };
    save_rendered_prompt(seam, &run, &turn).await?;
    seam.dispatch_after_commit(run.id);
    Ok(ContinuationOutcome {
        created_run: Some(run.id),
        coalesced_into: None,
        reason: REASON_CREATED.to_owned(),
    })
}

/// Create a fresh target-project run after the source run has stopped
/// (`_create_project_move_handoff_run`, `service.py:569-641`).
///
/// The source run stays the lineage parent for audit/history only;
/// runner affinity is cleared (a source-pod runner can never consume
/// a target-pod run) while a managed pin for the destination is
/// preserved. Unlike the other builders this stamps no `phase_kind`.
pub async fn create_project_move_handoff_run<S: CreationSeam + FinalizeAgentRunSeam>(
    seam: &mut S,
    req: &HandoffCreateRequest,
) -> Result<RunView, CreationError> {
    let issue = seam.issue(req.issue_id).await?;
    let project_id = issue
        .project_id
        .ok_or_else(|| CreationError::MissingRow("issue has no project".to_owned()))?;
    let project = seam.project(project_id).await?;
    let flags = seam.user_flags(req.parent.created_by_id).await?;
    // The executor seam falls back to a local row here (unlike the
    // other builders, which surface the reason): the handoff must
    // land somewhere visible (`service.py:591-596`).
    let execution = seam
        .execution_fields(&ExecutionRequest {
            project_id: project.id,
            workspace_id: project.workspace_id,
            default_agent_executor: project.default_agent_executor.clone(),
            run_kind: "issue".to_owned(),
            has_issue: true,
            actor: Some(ActorRequest {
                id: req.parent.created_by_id,
                flags,
            }),
            automatic: true,
            requested: issue.agent_executor.clone(),
        })
        .await;
    let execution = match execution {
        Ok(execution) => execution,
        Err(ExecutionError::Refused(_)) => ExecutionFields::local(Value::Object(Map::new())),
        Err(ExecutionError::Store(error)) => return Err(error),
    };
    let admission_error = execution.cloud_admission_error.clone();
    let pinned_runner = execution.merge_pin(None);
    if let Some(existing) = seam.active_run_for(issue.id).await? {
        return Ok(existing);
    }
    // The render kind still comes from the issue's current state even
    // though the row stamps no `phase_kind` (see below; `finish` reads the
    // kind from the state for such a run): it snapshots the current
    // workpad exactly like the other builders (NEWPIDASH-320
    // §6.1, §6.3). The parent's snapshot never rides along — it is
    // stale by construction.
    let render_kind = phase_kind_for_issue(seam.state(issue.state_id).await?);
    let workpad_snapshot =
        carries_workpad(&render_kind).then(|| issue.workpad.clone().unwrap_or_default());
    let mut run_config = run_config_for_issue(
        project.repo_url.as_deref(),
        project.base_branch.as_deref(),
        issue.git_work_branch.as_deref(),
        Some(&req.parent.run_config),
        &project.repos,
    );
    if let Some(map) = run_config.as_object_mut() {
        map.remove("workpad_body");
        map.remove("workpad_sha256");
        map.remove(STAGE_START_WORKPAD_SHA256);
    }
    let run_config = stamp_run_context(
        run_config,
        Some(&context::issue_identifier(
            &project.identifier,
            i64::from(issue.sequence_id),
        )),
        Some(&project.identifier),
        workpad_snapshot.as_deref(),
    );
    let run_id = Uuid::new_v4();
    // The dedicated pin (§9.2) survives a project move — the issue
    // carries its runner into the new project; affinity clears only
    // the locality pin.
    let pin_kind = if issue.assigned_runner_id.is_some() {
        seam.dedicated_pin(&DedicatedPinArgs {
            issue_id: issue.id,
            parent: Some(&req.parent),
            pod_id: Some(req.pod_id),
            fresh_session: false,
            creator_id: Some(req.parent.created_by_id),
            trigger: req.parent.trigger.as_str(),
            pod_once: false,
            actor_id: req.parent.created_by_id,
            now: req.now,
        })
        .await?
        .pin_kind
    } else {
        String::new()
    };
    let run = seam
        .insert_run(&NewAgentRun {
            id: run_id,
            workspace_id: issue.workspace_id,
            created_by_id: req.parent.created_by_id,
            pod_id: req.pod_id,
            pinned_runner_id: pinned_runner,
            work_item_id: issue.id,
            parent_run_id: Some(req.parent.id),
            executor_kind: execution.executor_kind,
            error_details: initial_error_details(
                execution.error_code.as_deref().unwrap_or_default(),
            ),
            tool_plan: execution.tool_plan.clone(),
            trigger: req.parent.trigger.clone(),
            phase_kind: String::new(),
            work_type: work_type_for_issue(&issue, &project).to_owned(),
            run_config,
            now: req.now,
            pin_kind,
        })
        .await?;
    if let Some(admission) = admission_error {
        return seam
            .finalize_failed_run(run.id, &admission.code, &admission.detail, req.now)
            .await;
    }
    // The render kind still comes from the issue's current state even
    // though the row stamps no `phase_kind` (read once above for the
    // workpad snapshot).
    let kind = render_kind;
    let turn = match render_new_run(
        seam,
        issue.id,
        run.id,
        run.parent_run_id,
        &kind,
        &RunRenderRef {
            run_id: run.id,
            parent_run_id: run.parent_run_id,
            trigger: run.trigger.clone(),
            executor_kind: run.executor_kind,
            // The in-memory plan, not the round-tripped row (see the
            // dispatch site; `service.py:626` composes pre-refresh).
            tool_plan: execution.tool_plan.clone(),
            created_by_id: run.created_by_id,
        },
    )
    .await?
    {
        Ok(turn) => turn,
        Err(message) => return fail_render(seam, run.id, &message, req.now).await,
    };
    let saved_config = save_rendered_prompt(seam, &run, &turn).await?;
    seam.dispatch_after_commit(run.id);
    let mut run = run;
    if let Some(config) = saved_config {
        run.run_config = config;
    }
    run.prompt = turn.text;
    run.prompt_manifest = Some(turn.manifest);
    Ok(run)
}

/// `run.save(update_fields=["prompt", "prompt_manifest"])` for a rendered
/// turn, then the `opendash` render paired into `run_config`
/// ([`crate::prompting::cli`]) when the turn has one or the inserted config
/// carried a stale one. The assign frame picks between the two once the
/// executing runner, and so its version, is known. Answers the written
/// `run_config`, if any.
pub async fn save_rendered_prompt<S: CreationSeam>(
    seam: &mut S,
    run: &RunView,
    turn: &RenderedTurn,
) -> Result<Option<Value>, CreationError> {
    seam.save_prompt(run.id, &turn.text, &turn.manifest).await?;
    let stale = run.run_config.get(cli::PROMPT_OPENDASH_KEY).is_some()
        || run.run_config.get(cli::PROMPT_OPENDASH_ENV_KEY).is_some()
        || run
            .run_config
            .get(cli::PROMPT_OPENDASH_WORK_DIR_KEY)
            .is_some();
    if turn.opendash_text.is_none()
        && turn.opendash_env_text.is_none()
        && turn.opendash_work_dir_text.is_none()
        && !stale
    {
        return Ok(None);
    }
    let config = cli::stamp_runner_prompts(
        &run.run_config,
        &turn.text,
        turn.opendash_text.as_deref(),
        turn.opendash_env_text.as_deref(),
        turn.opendash_work_dir_text.as_deref(),
    );
    seam.save_run_config(run.id, &config).await?;
    Ok(Some(config))
}

/// Python truthiness for a marker value (`if replacement_id`).
fn marker_text(value: &Value) -> Option<String> {
    match value {
        Value::Null => None,
        Value::String(text) if text.is_empty() => None,
        Value::String(text) => Some(text.clone()),
        Value::Bool(false) => None,
        Value::Bool(true) => Some("True".to_owned()),
        Value::Number(number) if number.as_i64() == Some(0) => None,
        Value::Number(number) if number.as_u64() == Some(0) => None,
        Value::Number(number) if number.as_f64() == Some(0.0) => None,
        Value::Array(items) if items.is_empty() => None,
        Value::Object(map) if map.is_empty() => None,
        other => Some(other.to_string()),
    }
}

/// Create the target-project replacement for a stopped source run
/// (`complete_project_move_handoff`, `service.py:644-732`).
///
/// Locks issue → run so a racing project move cannot deadlock the
/// callback. Guards: unknown run / non-terminal source / no marker →
/// `None`; `replacement_run_id` → the recorded row (idempotent);
/// issue moved again → suppress; active run → it wins.
pub async fn complete_project_move_handoff<S: CreationSeam + FinalizeAgentRunSeam>(
    seam: &mut S,
    run_id: Uuid,
    now: DateTime<Utc>,
) -> Result<Option<RunView>, CreationError> {
    let work_item_id = seam.work_item_id_for_run(run_id).await?;
    let Some(work_item_id) = work_item_id else {
        return Ok(None);
    };
    let locked = seam.lock_issue_for_handoff(work_item_id).await?;
    let Some(locked) = locked else {
        return Ok(None);
    };
    let source = seam.lock_run_for_handoff(run_id).await?;
    let Some(source) = source else {
        return Ok(None);
    };
    if !source.is_terminal() {
        return Ok(None);
    }
    let marker = handoff_marker(&source.run_config);
    let Some(marker) = marker else {
        return Ok(None);
    };
    if let Some(replacement_id) = marker.get("replacement_run_id").and_then(marker_text) {
        let replacement_id = replacement_id.parse::<Uuid>().map_err(|_| {
            CreationError::MissingRow(format!("bad replacement_run_id {replacement_id:?}"))
        })?;
        // Unlocked re-read, as in Python (may itself be `None`).
        return seam.run(replacement_id).await;
    }
    if let Some(target_project_id) = marker.get("target_project_id").and_then(marker_text) {
        if locked.issue.project_id.map(|id| id.to_string()) != Some(target_project_id.clone()) {
            let stamped = stamp_handoff_marker(
                &source.run_config,
                "suppressed",
                Value::String(SUPPRESSED_ISSUE_MOVED_AGAIN.to_owned()),
            );
            seam.save_run_config(source.id, &stamped).await?;
            return Ok(None);
        }
    }
    if let Some(active) = seam.active_run_for(locked.issue.id).await? {
        // A concurrent explicit Run AI won the window between the
        // terminal commit and this callback: treat that row as the
        // replacement rather than violating the one-active-run
        // invariant.
        let stamped = stamp_handoff_marker(
            &source.run_config,
            "replacement_run_id",
            Value::String(active.id.to_string()),
        );
        seam.save_run_config(source.id, &stamped).await?;
        return Ok(Some(active));
    }
    let mut pod = None;
    if let Some(target_pod_id) = marker.get("target_pod_id").and_then(marker_text) {
        let target_pod_id = target_pod_id.parse::<Uuid>().map_err(|_| {
            CreationError::MissingRow(format!("bad target_pod_id {target_pod_id:?}"))
        })?;
        // `filter(pk=…, project_id=…)` via the live-pod read plus the
        // project guard: same row returned iff both match.
        if let Some(candidate) = seam.assigned_pod(target_pod_id).await? {
            if Some(candidate.project_id) == locked.issue.project_id {
                pod = Some(candidate);
            }
        }
    }
    let pod = match pod {
        Some(pod) => pod,
        None => {
            let project_id = locked
                .issue
                .project_id
                .ok_or_else(|| CreationError::MissingRow("issue has no project".to_owned()))?;
            let Some(pod) = seam.default_pod_for_project(project_id).await? else {
                return Ok(None);
            };
            pod
        }
    };
    // The nested `atomic` is a savepoint; the port runs flat on the
    // same transaction (no partial-rollback path inside).
    let replacement = create_project_move_handoff_run(
        seam,
        &HandoffCreateRequest {
            issue_id: locked.issue.id,
            parent: source.clone(),
            pod_id: pod.id,
            now,
        },
    )
    .await?;
    let stamped = stamp_handoff_marker(
        &source.run_config,
        "replacement_run_id",
        Value::String(replacement.id.to_string()),
    );
    seam.save_run_config(source.id, &stamped).await?;
    Ok(Some(replacement))
}

/// `(parent, fresh_session)` for a run created on the issue *now*
/// (`parent_for_next_run`, `service.py:110-154`). `state_id` is the
/// stage the run is for (defaults to the issue's state); `cross_stage`
/// overrides the kind derivation. Shared by the transition dispatch,
/// the ticker's queued entries and Run AI so every path parents the
/// same way.
pub async fn parent_for_next_run<C: CreationSeam>(
    seam: &mut C,
    issue_id: Uuid,
    state_id: Option<Uuid>,
    cross_stage: Option<bool>,
) -> Result<(Option<RunView>, bool), CreationError> {
    let latest = seam.latest_prior_run(issue_id).await?;
    let Some(latest) = latest else {
        return Ok((None, true));
    };
    let state_id = match state_id {
        Some(id) => Some(id),
        None => seam.issue(issue_id).await?.state_id,
    };
    let state = seam.state(state_id).await?;
    // Python reads the ticker lazily on the hand-back path only
    // (`getattr(issue, "agent_ticker", None)`); the eager fetch
    // returns identical values (one extra SELECT on the other
    // paths, unobservable in row semantics).
    let resume = seam.resume_parent_run_id(issue_id).await?;
    let (parent_id, fresh) = select_parent_for_next_run(
        Some(ParentCandidate {
            id: latest.id,
            phase_kind: &latest.phase_kind,
        }),
        state,
        cross_stage,
        resume,
    );
    let parent = match parent_id {
        None => None,
        Some(id) if id == latest.id => Some(latest),
        Some(id) => {
            // The bare `ticker.resume_parent_run` FK follow: a
            // dangling id raises.
            let Some(run) = seam.run(id).await? else {
                return Err(CreationError::MissingRow(format!(
                    "dangling resume_parent_run_id {id}"
                )));
            };
            Some(run)
        }
    };
    Ok((parent, fresh))
}

/// Pick a fallback `created_by` for callers that don't pass `actor`
/// (`_resolve_fallback_creator`, `service.py:303-316`): the issue's
/// creator, else the project lead, else the default assignee.
pub async fn resolve_fallback_creator<C: CreationSeam>(
    seam: &mut C,
    issue_id: Uuid,
) -> Result<Option<Uuid>, CreationError> {
    let issue = seam.issue(issue_id).await?;
    if issue.created_by_id.is_some() {
        return Ok(issue.created_by_id);
    }
    let project_id = issue
        .project_id
        .ok_or_else(|| CreationError::MissingRow("issue has no project".to_owned()))?;
    let project = seam.project(project_id).await?;
    Ok(fallback_creator_select(
        None,
        project.project_lead_id,
        project.default_assignee_id,
    ))
}

/// Resolve the pod a run for this issue belongs to
/// (`_resolve_pod_for_issue`, `service.py:319-338`): the live assigned
/// pod when set, else the project's live default. `None` only when
/// both are gone (or the issue has no project).
pub async fn resolve_pod_for_issue<C: CreationSeam>(
    seam: &mut C,
    issue_id: Uuid,
) -> Result<Option<Uuid>, CreationError> {
    let issue = seam.issue(issue_id).await?;
    let assigned = match issue.assigned_pod_id {
        Some(pod_id) => seam.assigned_pod(pod_id).await?,
        None => None,
    };
    if assigned.is_some() {
        return Ok(assigned.map(|pod| pod.id));
    }
    let Some(project_id) = issue.project_id else {
        return Ok(None);
    };
    let default = seam.default_pod_for_project(project_id).await?;
    Ok(resolve_pod_select(None, default.as_ref()))
}

/// Section count of the `coding-task` recipe for `software`: 12 core
/// sections (the `this-run` block first, NEWPIDASH-325) plus the
/// `software.context` and `software.execute` slots. Diverges from the
/// Django-captured FX6 manifests on purpose (D13).
#[cfg(test)]
const LEAN_CODING_SECTIONS: usize = 14;
/// The `review` recipe for `software`: 8 core sections (likewise
/// `this-run` first; `workpad` since the unified workpad) plus the
/// `software.context` and `software.review` slots.
#[cfg(test)]
const LEAN_REVIEW_SECTIONS: usize = 10;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stage_queries_read_done_payload_keys_with_the_builder() {
        use sea_orm::sea_query::PostgresQueryBuilder;
        let issue = Uuid::nil();
        let history =
            orm::bundle_stage_history_select(issue, issue).to_string(PostgresQueryBuilder);
        assert!(history.contains("\"agent_run\".\"done_payload\" ->> 'status' AS \"result\""));
        assert!(history.contains("\"agent_run\".\"done_payload\" ->> 'note' AS \"note\""));
    }
    use serde_json::json;

    static CREATE_DISPATCH: &str = include_str!(
        "../../../../fixtures/orchestration/fx06_creation/create_dispatch.before_after.json"
    );
    static CONTINUATION: &str = include_str!(
        "../../../../fixtures/orchestration/fx06_creation/continuation.before_after.json"
    );
    static PARENT_PIN: &str =
        include_str!("../../../../fixtures/orchestration/fx06_creation/parent_pin.matrix.json");
    static RESOLVERS: &str =
        include_str!("../../../../fixtures/orchestration/fx06_creation/resolvers.golden.json");
    static HANDOFF: &str =
        include_str!("../../../../fixtures/orchestration/fx06_creation/handoff.before_after.json");

    fn fixture(raw: &str) -> Value {
        serde_json::from_str(raw).expect("fixture parses")
    }

    /// Deterministic UUIDs (`fx6-…` style labels map to ids in tests).
    fn uid(tag: u8) -> Uuid {
        Uuid::parse_str(&format!("66666666-aaaa-bbbb-cccc-0000000000{tag:02x}")).expect("uuid")
    }

    fn now() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-06-01T12:00:00Z")
            .expect("frozen clock")
            .with_timezone(&Utc)
    }

    /// Postgres jsonb output ordering, recursed: object keys sort by
    /// length then lexicographically while arrays keep order — what an
    /// `INSERT ... RETURNING` round-trip does to a tool plan.
    fn jsonb_normalize(value: &Value) -> Value {
        match value {
            Value::Object(map) => {
                let mut pairs: Vec<(String, Value)> = map
                    .iter()
                    .map(|(key, item)| (key.clone(), jsonb_normalize(item)))
                    .collect();
                pairs.sort_by(|a, b| a.0.len().cmp(&b.0.len()).then(a.0.cmp(&b.0)));
                Value::Object(pairs.into_iter().collect())
            }
            Value::Array(items) => Value::Array(items.iter().map(jsonb_normalize).collect()),
            scalar => scalar.clone(),
        }
    }

    /// The [`orm`] builders, rendered without a database: aliased
    /// joins (`AS`), INNER vs LEFT, the scopes, orderings, lock forms
    /// and the output names the seam decodes by.
    #[test]
    fn orm_statement_shapes() {
        use sea_orm::sea_query::PostgresQueryBuilder;
        let render =
            |select: sea_orm::sea_query::SelectStatement| select.to_string(PostgresQueryBuilder);
        let id = uid(0x01);

        let labels = render(orm::bundle_labels_select(id));
        assert!(labels.contains("FROM \"issue_labels\" AS \"il\" INNER JOIN \"labels\" AS \"l\" ON \"l\".\"id\" = \"il\".\"label_id\""), "{labels}");
        assert!(labels.contains("\"l\".\"deleted_at\" IS NULL"), "{labels}");
        assert!(
            labels.ends_with("ORDER BY \"l\".\"created_at\" DESC"),
            "{labels}"
        );
        assert!(
            !labels.contains("\"il\".\"deleted_at\""),
            "link rows unfiltered: {labels}"
        );

        let assignees = render(orm::bundle_assignees_select(id));
        assert!(
            assignees
                .contains("INNER JOIN \"users\" AS \"u\" ON \"u\".\"id\" = \"ia\".\"assignee_id\""),
            "{assignees}"
        );
        assert!(
            assignees.ends_with("ORDER BY \"u\".\"created_at\" DESC"),
            "{assignees}"
        );

        let children = render(orm::bundle_children_select(id));
        assert!(children.contains("FROM \"issues\" AS \"i\" INNER JOIN \"projects\" AS \"p\" ON \"p\".\"id\" = \"i\".\"project_id\" LEFT JOIN \"states\" AS \"s\" ON \"s\".\"id\" = \"i\".\"state_id\""), "{children}");
        assert!(
            children.contains("\"s\".\"name\" AS \"state_name\""),
            "{children}"
        );
        for guard in [
            "\"i\".\"deleted_at\" IS NULL",
            "\"s\".\"group\" <> 'triage'",
            "\"i\".\"archived_at\" IS NULL",
            "\"p\".\"archived_at\" IS NULL",
            "NOT \"i\".\"is_draft\"",
        ] {
            assert!(children.contains(guard), "{guard}: {children}");
        }
        assert!(
            children.ends_with("ORDER BY \"i\".\"created_at\" ASC"),
            "{children}"
        );

        let targets = render(orm::bundle_relation_targets_select(&[id, uid(0x02)]));
        assert!(
            targets.contains("\"s\".\"group\" AS \"state_group\""),
            "{targets}"
        );
        assert!(targets.contains("\"i\".\"id\" IN ("), "{targets}");
        assert!(
            !targets.contains("archived_at"),
            "targets keep archived rows: {targets}"
        );

        let comments = render(orm::bundle_comments_select(id));
        assert!(comments.contains("FROM \"issue_comments\" AS \"c\" LEFT JOIN \"users\" AS \"u\" ON \"u\".\"id\" = \"c\".\"actor_id\""), "{comments}");
        assert!(
            comments.contains("NOT 'fold' = ANY(\"c\".\"labels\")"),
            "{comments}"
        );
        assert!(
            comments.ends_with("ORDER BY \"c\".\"created_at\" ASC"),
            "{comments}"
        );

        let remote = render(orm::bundle_remote_select(id));
        assert!(remote.contains("FROM \"git_repository_bindings\" AS \"b\" INNER JOIN \"git_repositories\" AS \"r\" ON \"r\".\"id\" = \"b\".\"repository_id\""), "{remote}");
        assert!(
            remote.ends_with("ORDER BY \"b\".\"created_at\" ASC LIMIT 1"),
            "{remote}"
        );

        let parent = render(orm::bundle_parent_cols_select(id));
        assert!(parent.contains("(SELECT COUNT(\"c\".\"id\") FROM \"issue_comments\" AS \"c\" WHERE \"c\".\"issue_id\" = \"i\".\"id\" AND \"c\".\"deleted_at\" IS NULL) AS \"comments_count\""), "{parent}");

        let overrides = render(orm::bundle_overrides_select(id, None));
        assert!(
            overrides.contains("\"is_active\" AND \"workspace_id\" = "),
            "{overrides}"
        );
        assert!(
            overrides.contains("(\"user_id\" IS NULL OR \"user_id\" = NULL)"),
            "{overrides}"
        );

        // Run reads: the view projection, newest first, the active set,
        // and `FOR UPDATE OF "agent_run"` on the lock forms only.
        let latest = render(orm::latest_prior_run_select(id));
        assert!(
            latest.ends_with("ORDER BY \"created_at\" DESC LIMIT 1"),
            "{latest}"
        );
        assert!(!latest.contains("FOR UPDATE"), "{latest}");
        let active = render(orm::active_run_select(id));
        for status in ACTIVE_STATUSES {
            assert!(
                active.contains(&format!("'{}'", status.value())),
                "{status:?}: {active}"
            );
        }
        let lock = render(orm::run_lock_select(id));
        assert!(lock.ends_with("FOR UPDATE OF \"agent_run\""), "{lock}");
        let finalize = render(orm::finalize_lock_select(id));
        assert!(finalize.contains("\"agent_run\".\"status\" NOT IN ('completed', 'failed', 'cancelled', 'blocked', 'refused')"), "{finalize}");
        assert!(
            finalize.ends_with("FOR UPDATE OF \"agent_run\""),
            "{finalize}"
        );
        let issue_lock = render(orm::issue_lock_select(id));
        assert!(
            issue_lock.ends_with("FOR UPDATE OF \"issues\""),
            "{issue_lock}"
        );
        assert!(
            !issue_lock.contains("deleted_at"),
            "all_objects: {issue_lock}"
        );
        let default_pod = render(orm::default_pod_select(id));
        assert!(
            default_pod
                .contains("\"is_default\" AND \"deleted_at\" IS NULL ORDER BY \"id\" ASC LIMIT 1"),
            "{default_pod}"
        );
        for (column, name) in RUN_VIEW_COLUMNS.iter().zip(orm::RUN_VIEW.iter()) {
            assert_eq!(
                *column,
                sea_orm::Iden::to_string(name),
                "RUN_VIEW column order matches RUN_VIEW_COLUMNS"
            );
        }

        // Writes: the finalize merge keeps the stored object (reset when
        // not one), drops the patch's keys, adds its non-null values.
        let merge = orm::finalize_update(id, now(), &finalize_error_details_patch("c", ""))
            .to_string(PostgresQueryBuilder);
        assert!(merge.contains("\"status\" = 'failed'"), "{merge}");
        assert!(
            merge.contains(
                "\"terminal_hooks_applied_at\" = NULL, \"terminal_capacity_released_at\" = NULL"
            ),
            "{merge}"
        );
        assert!(merge.contains("(CASE WHEN (jsonb_typeof(\"agent_run\".\"error_details\") = 'object') THEN \"agent_run\".\"error_details\" ELSE '{}' END) - 'code' - 'message') || E'{"), "{merge}");
        let insert = orm::run_insert(&NewAgentRun {
            id,
            workspace_id: uid(0x10),
            created_by_id: uid(0x40),
            pod_id: uid(0x50),
            pinned_runner_id: None,
            pin_kind: "locality".to_owned(),
            work_item_id: uid(0x02),
            parent_run_id: None,
            executor_kind: AgentExecutorKind::RetiredCloudRun,
            error_details: json!({}),
            tool_plan: json!({}),
            trigger: "direct".to_owned(),
            phase_kind: String::new(),
            work_type: "software".to_owned(),
            run_config: json!({}),
            now: now(),
        })
        .to_string(PostgresQueryBuilder);
        assert!(insert.starts_with("INSERT INTO \"agent_run\" (\"id\", \"workspace_id\", \"owner_id\", \"created_by_id\""), "{insert}");
        assert!(
            insert.contains("'queued', 'cloud_agent', 0, NULL, ''"),
            "{insert}"
        );
        assert!(
            insert.ends_with(&format!(
                "RETURNING {}",
                RUN_VIEW_COLUMNS
                    .iter()
                    .map(|column| format!("\"{column}\""))
                    .collect::<Vec<_>>()
                    .join(", ")
            )),
            "{insert}"
        );
    }

    fn issue_view() -> IssueView {
        IssueView {
            id: uid(0x01),
            workspace_id: uid(0x10),
            project_id: Some(uid(0x20)),
            state_id: Some(uid(0x30)),
            parent_id: None,
            created_by_id: Some(uid(0x40)),
            assigned_pod_id: None,
            assigned_runner_id: None,
            agent_executor: None,
            git_work_branch: None,
            workpad: None,
            name: Some("FX6 C1".to_owned()),
            description_stripped: None,
            priority: None,
            sequence_id: 1,
            target_date: None,
            work_type: None,
        }
    }

    fn project_view() -> ProjectView {
        ProjectView {
            id: uid(0x20),
            workspace_id: uid(0x10),
            identifier: "FX6".to_owned(),
            name: "FX6".to_owned(),
            description: None,
            repo_url: Some("https://example.com/fx6.git".to_owned()),
            base_branch: Some("main".to_owned()),
            repos: vec![],
            default_agent_executor: "local_runner".to_owned(),
            project_lead_id: None,
            default_assignee_id: None,
            pool: 10,
            interval_impl: 10800,
            interval_review: 10800,
            interval_test: 10800,
            default_work_type: "software".to_owned(),
        }
    }

    fn state_view(name: &str, group: &str) -> StateView {
        StateView {
            id: uid(0x30),
            name: name.to_owned(),
            group: group.to_owned(),
        }
    }

    fn run_view(id: Uuid) -> RunView {
        RunView {
            id,
            workspace_id: uid(0x10),
            created_by_id: uid(0x40),
            pod_id: uid(0x50),
            runner_id: None,
            pinned_runner_id: None,
            pin_kind: String::new(),
            parent_run_id: None,
            work_item_id: Some(uid(0x01)),
            status: AgentRunStatus::Queued,
            trigger: AgentRunTrigger::StateTransition.value().to_owned(),
            executor_kind: AgentExecutorKind::LocalRunner,
            phase_kind: "coding-task".to_owned(),
            run_config: json!({}),
            tool_plan: json!({}),
            error_details: json!({}),
            prompt: String::new(),
            prompt_manifest: None,
            ended_at: None,
        }
    }

    fn test_bundle(
        issue: IssueView,
        project: ProjectView,
        state: Option<StateView>,
    ) -> RenderBundle {
        RenderBundle {
            issue,
            project,
            workspace_slug: "fx6-ws".to_owned(),
            workspace_name: "FX6 ws".to_owned(),
            state,
            labels: Vec::new(),
            assignees: Vec::new(),
            project_states: vec![
                context::ProjectStateView {
                    name: "Todo".to_owned(),
                    group: "unstarted".to_owned(),
                    description: None,
                },
                context::ProjectStateView {
                    name: "In Progress".to_owned(),
                    group: "started".to_owned(),
                    description: None,
                },
                context::ProjectStateView {
                    name: "In Review".to_owned(),
                    group: "review".to_owned(),
                    description: None,
                },
                context::ProjectStateView {
                    name: "In Test".to_owned(),
                    group: "test".to_owned(),
                    description: None,
                },
                context::ProjectStateView {
                    name: "Done".to_owned(),
                    group: "completed".to_owned(),
                    description: None,
                },
            ],
            children: Vec::new(),
            relation_rows: Vec::new(),
            refs: HashMap::new(),
            directional_refs: HashMap::new(),
            comments: Vec::new(),
            reviews: Vec::new(),
            remote: None,
            adapter: None,
            parent: None,
            lineage: Vec::new(),
            prior_run_count: 0,
            ticker: None,
            direct_parent_payload: None,
            has_parent_run: false,
            ticker_parent_payload: None,
            override_rows: Vec::new(),
            stages: Default::default(),
        }
    }

    /// Scripted store: every read is a map lookup, every write is
    /// recorded. `execution` / `lock` / `bundle` are the per-test
    /// seam scripts.
    struct FakeSeam {
        issues: HashMap<Uuid, IssueView>,
        projects: HashMap<Uuid, ProjectView>,
        states: HashMap<Uuid, StateView>,
        runs: std::cell::RefCell<HashMap<Uuid, RunView>>,
        runners: HashMap<Uuid, RunnerView>,
        pods: HashMap<Uuid, PodView>,
        latest: HashMap<Uuid, Uuid>,
        active: HashMap<Uuid, Uuid>,
        resume: HashMap<Uuid, Uuid>,
        execution: Option<Result<ExecutionFields, ExecutionError>>,
        lock: Option<Result<Option<AdmissionError>, CreationError>>,
        bundle: Option<RenderBundle>,
        bundle_err: Option<String>,
        dispatched: Vec<Uuid>,
        inserted: std::cell::RefCell<Vec<NewAgentRun>>,
        saved_prompts: std::cell::RefCell<HashMap<Uuid, (String, Value)>>,
        saved_configs: std::cell::RefCell<HashMap<Uuid, Value>>,
        finalized: Vec<(Uuid, String, String)>,
        lock_order: std::cell::RefCell<Vec<&'static str>>,
        /// Simulate the `INSERT ... RETURNING` jsonb round-trip: stored
        /// plans come back key-normalized while the caller's value keeps
        /// insertion order (PIDASHCONV-1072).
        normalize_tool_plan: bool,
        /// Dedicated-runner assignments (design §9.1) keyed by issue.
        assigned_runners: HashMap<Uuid, Option<Uuid>>,
        system_comments: Vec<NewSystemComment>,
        cleared_threads: Vec<Uuid>,
    }

    impl Default for FakeSeam {
        fn default() -> Self {
            Self {
                issues: HashMap::new(),
                projects: HashMap::new(),
                states: HashMap::new(),
                runs: std::cell::RefCell::new(HashMap::new()),
                runners: HashMap::new(),
                pods: HashMap::new(),
                latest: HashMap::new(),
                active: HashMap::new(),
                resume: HashMap::new(),
                execution: None,
                lock: None,
                bundle: None,
                bundle_err: None,
                dispatched: Vec::new(),
                inserted: std::cell::RefCell::new(Vec::new()),
                saved_prompts: std::cell::RefCell::new(HashMap::new()),
                saved_configs: std::cell::RefCell::new(HashMap::new()),
                finalized: Vec::new(),
                lock_order: std::cell::RefCell::new(Vec::new()),
                normalize_tool_plan: false,
                assigned_runners: HashMap::new(),
                system_comments: Vec::new(),
                cleared_threads: Vec::new(),
            }
        }
    }

    impl FakeSeam {
        fn minimal() -> Self {
            let mut seam = Self::default();
            seam.issues.insert(uid(0x01), issue_view());
            seam.projects.insert(uid(0x20), project_view());
            seam.states
                .insert(uid(0x30), state_view("In Progress", "started"));
            seam.pods.insert(
                uid(0x50),
                PodView {
                    id: uid(0x50),
                    project_id: uid(0x20),
                },
            );
            seam.execution = Some(Ok(ExecutionFields::local(json!({}))));
            seam.lock = Some(Ok(None));
            seam
        }

        fn with_bundle(mut self) -> Self {
            let bundle = test_bundle(
                self.issues[&uid(0x01)].clone(),
                self.projects[&uid(0x20)].clone(),
                Some(self.states[&uid(0x30)].clone()),
            );
            self.bundle = Some(bundle);
            self
        }

        fn fail_render(mut self, body: &str) -> Self {
            let mut bundle = self.bundle.clone().expect("bundle first");
            // `autonomy` is overridable and in the coding-task recipe
            // (`intro` is locked and would skip the chain).
            bundle.override_rows.push(composer::OverrideRow {
                workspace_id: uid(0x10).to_string(),
                section_key: "autonomy".to_owned(),
                body: body.to_owned(),
                version: 1,
                is_active: true,
                user_id: None,
            });
            self.bundle = Some(bundle);
            self
        }
    }

    impl CreationSeam for FakeSeam {
        async fn issue(&mut self, issue_id: Uuid) -> Result<IssueView, CreationError> {
            self.issues
                .get(&issue_id)
                .cloned()
                .ok_or_else(|| CreationError::Db(format!("no issue {issue_id}")))
        }

        async fn project(&mut self, project_id: Uuid) -> Result<ProjectView, CreationError> {
            self.projects
                .get(&project_id)
                .cloned()
                .ok_or_else(|| CreationError::Db(format!("no project {project_id}")))
        }

        async fn state(
            &mut self,
            state_id: Option<Uuid>,
        ) -> Result<Option<StateView>, CreationError> {
            match state_id {
                None => Ok(None),
                Some(id) => match self.states.get(&id) {
                    Some(state) => Ok(Some(state.clone())),
                    None => Err(CreationError::MissingRow(format!("no state {id}"))),
                },
            }
        }

        async fn latest_prior_run(
            &mut self,
            issue_id: Uuid,
        ) -> Result<Option<RunView>, CreationError> {
            Ok(self
                .latest
                .get(&issue_id)
                .and_then(|id| self.runs.borrow().get(id).cloned()))
        }

        async fn active_run_for(
            &mut self,
            issue_id: Uuid,
        ) -> Result<Option<RunView>, CreationError> {
            Ok(self
                .active
                .get(&issue_id)
                .and_then(|id| self.runs.borrow().get(id).cloned()))
        }

        async fn run(&mut self, run_id: Uuid) -> Result<Option<RunView>, CreationError> {
            Ok(self.runs.borrow().get(&run_id).cloned())
        }

        async fn runner(&mut self, runner_id: Uuid) -> Result<Option<RunnerView>, CreationError> {
            Ok(self.runners.get(&runner_id).cloned())
        }

        async fn assigned_pod(&mut self, pod_id: Uuid) -> Result<Option<PodView>, CreationError> {
            Ok(self.pods.get(&pod_id).cloned())
        }

        async fn default_pod_for_project(
            &mut self,
            project_id: Uuid,
        ) -> Result<Option<PodView>, CreationError> {
            Ok(self
                .pods
                .values()
                .find(|pod| pod.project_id == project_id)
                .cloned())
        }

        async fn resume_parent_run_id(
            &mut self,
            issue_id: Uuid,
        ) -> Result<Option<Uuid>, CreationError> {
            Ok(self.resume.get(&issue_id).copied())
        }

        async fn work_item_id_for_run(
            &mut self,
            run_id: Uuid,
        ) -> Result<Option<Uuid>, CreationError> {
            Ok(self
                .runs
                .borrow()
                .get(&run_id)
                .and_then(|run| run.work_item_id))
        }

        async fn lock_issue_for_handoff(
            &mut self,
            issue_id: Uuid,
        ) -> Result<Option<LockedIssue>, CreationError> {
            self.lock_order.borrow_mut().push("issue");
            let Some(issue) = self.issues.get(&issue_id).cloned() else {
                return Ok(None);
            };
            let project_id = issue.project_id.expect("handoff issue has a project");
            let project = self.projects[&project_id].clone();
            let state = match issue.state_id {
                Some(id) => Some(self.states[&id].clone()),
                None => None,
            };
            Ok(Some(LockedIssue {
                issue,
                project,
                state,
            }))
        }

        async fn lock_run_for_handoff(
            &mut self,
            run_id: Uuid,
        ) -> Result<Option<RunView>, CreationError> {
            self.lock_order.borrow_mut().push("run");
            Ok(self.runs.borrow().get(&run_id).cloned())
        }

        async fn user_flags(&mut self, _user_id: Uuid) -> Result<UserFlags, CreationError> {
            Ok(UserFlags {
                is_active: true,
                is_bot: false,
            })
        }

        async fn insert_run(&mut self, row: &NewAgentRun) -> Result<RunView, CreationError> {
            self.inserted.borrow_mut().push(row.clone());
            let tool_plan = if self.normalize_tool_plan {
                jsonb_normalize(&row.tool_plan)
            } else {
                row.tool_plan.clone()
            };
            let run = RunView {
                id: row.id,
                workspace_id: row.workspace_id,
                created_by_id: row.created_by_id,
                pod_id: row.pod_id,
                runner_id: None,
                pinned_runner_id: row.pinned_runner_id,
                pin_kind: row.pin_kind.clone(),
                parent_run_id: row.parent_run_id,
                work_item_id: Some(row.work_item_id),
                status: AgentRunStatus::Queued,
                trigger: row.trigger.clone(),
                executor_kind: row.executor_kind,
                phase_kind: row.phase_kind.clone(),
                run_config: row.run_config.clone(),
                tool_plan,
                error_details: row.error_details.clone(),
                prompt: String::new(),
                prompt_manifest: None,
                ended_at: None,
            };
            self.runs.borrow_mut().insert(row.id, run.clone());
            Ok(run)
        }

        async fn save_prompt(
            &mut self,
            run_id: Uuid,
            prompt: &str,
            manifest: &Value,
        ) -> Result<(), CreationError> {
            self.saved_prompts
                .borrow_mut()
                .insert(run_id, (prompt.to_owned(), manifest.clone()));
            if let Some(run) = self.runs.borrow_mut().get_mut(&run_id) {
                run.prompt = prompt.to_owned();
                run.prompt_manifest = Some(manifest.clone());
            }
            Ok(())
        }

        async fn save_run_config(
            &mut self,
            run_id: Uuid,
            config: &Value,
        ) -> Result<(), CreationError> {
            self.saved_configs
                .borrow_mut()
                .insert(run_id, config.clone());
            if let Some(run) = self.runs.borrow_mut().get_mut(&run_id) {
                run.run_config = config.clone();
            }
            Ok(())
        }

        async fn execution_fields(
            &mut self,
            _req: &ExecutionRequest,
        ) -> Result<ExecutionFields, ExecutionError> {
            self.execution.clone().expect("script execution")
        }

        fn dispatch_after_commit(&mut self, run_id: Uuid) {
            self.dispatched.push(run_id);
        }

        async fn render_bundle(
            &mut self,
            _issue_id: Uuid,
            _run_id: Uuid,
            _parent_run_id: Option<Uuid>,
            _trigger: &str,
            _created_by_id: Uuid,
        ) -> Result<RenderBundle, CreationError> {
            if let Some(err) = self.bundle_err.clone() {
                return Err(CreationError::Db(err));
            }
            self.bundle
                .clone()
                .ok_or_else(|| CreationError::Db("no bundle".to_owned()))
        }

        async fn dedicated_pin(
            &mut self,
            args: &DedicatedPinArgs<'_>,
        ) -> Result<PinOutcome, CreationError> {
            // The fake mirrors "no dedicated assignment": the issue's
            // assigned runner decides; no refusal and unpinned.
            let assigned = self
                .assigned_runners
                .get(&args.issue_id)
                .copied()
                .unwrap_or(None);
            let (runner_id, pin_kind) = match assigned {
                Some(runner_id) if !args.pod_once => (Some(runner_id), "dedicated".to_owned()),
                _ => (
                    None,
                    crate::domain::issue_assignment::PIN_LOCALITY.to_owned(),
                ),
            };
            Ok(PinOutcome {
                refusal: None,
                refusal_comment: None,
                waiting_comment: None,
                runner_id,
                pin_kind,
            })
        }

        async fn insert_system_comment(
            &mut self,
            comment: &NewSystemComment,
        ) -> Result<(), CreationError> {
            self.system_comments.push(comment.clone());
            Ok(())
        }

        async fn clear_parent_thread(&mut self, run_id: Uuid) -> Result<(), CreationError> {
            self.cleared_threads.push(run_id);
            Ok(())
        }

        async fn pod_once_started_comment(
            &mut self,
            issue_id: Uuid,
            _pod_id: Uuid,
            actor_id: Uuid,
            now: DateTime<Utc>,
        ) -> Result<NewSystemComment, CreationError> {
            let issue = self.issue(issue_id).await?;
            Ok(NewSystemComment {
                id: Uuid::new_v4(),
                description_id: Uuid::new_v4(),
                now,
                project_id: issue.project_id.unwrap_or_else(Uuid::nil),
                workspace_id: issue.workspace_id,
                issue_id,
                actor_id,
                comment_html: "pod_once".to_owned(),
                comment_stripped: "pod_once".to_owned(),
            })
        }
    }

    impl FinalizeAgentRunSeam for FakeSeam {
        async fn finalize_failed_run(
            &mut self,
            run_id: Uuid,
            error_code: &str,
            error: &str,
            now: DateTime<Utc>,
        ) -> Result<RunView, CreationError> {
            self.finalized
                .push((run_id, error_code.to_owned(), error.to_owned()));
            let mut runs = self.runs.borrow_mut();
            let run = runs.get_mut(&run_id).expect("run exists");
            run.status = AgentRunStatus::Failed;
            run.error_details = agent_run::merge_error_details(
                &run.error_details,
                &[
                    ("error_code", Value::String(error_code.to_owned())),
                    ("error", Value::String(error.to_owned())),
                ],
            );
            run.ended_at = Some(now);
            Ok(run.clone())
        }
    }

    // -- pure units ------------------------------------------------------

    #[test]
    fn phase_kind_matches_fixture_states() {
        let cases = fixture(PARENT_PIN);
        assert_eq!(
            phase_kind_for_issue(Some(state_view("In Progress", "started"))),
            cases["kinds"]["in_progress"].as_str().unwrap()
        );
        assert_eq!(
            phase_kind_for_issue(Some(state_view("In Review", "review"))),
            cases["kinds"]["in_review"].as_str().unwrap()
        );
        assert_eq!(
            phase_kind_for_issue(Some(state_view("In Test", "test"))),
            cases["kinds"]["in_test"].as_str().unwrap()
        );
        // Non-ticking state falls back to the coding default.
        assert_eq!(
            phase_kind_for_issue(Some(state_view("Todo", "unstarted"))),
            cases["kinds"]["KIND_CODING_TASK"].as_str().unwrap()
        );
        assert_eq!(
            phase_kind_for_issue(None),
            cases["kinds"]["KIND_CODING_TASK"].as_str().unwrap()
        );
        // The C1/C3 stamps.
        let dispatch = fixture(CREATE_DISPATCH);
        assert_eq!(
            phase_kind_for_issue(Some(state_view("In Progress", "started"))),
            dispatch["cases"]["C1_created_no_parent"]["after"]["phase_kind"]
                .as_str()
                .unwrap()
        );
        assert_eq!(
            phase_kind_for_issue(Some(state_view("In Review", "review"))),
            dispatch["cases"]["C3_fresh_session_drops_parent_and_pin"]["after"]["phase_kind"]
                .as_str()
                .unwrap()
        );
    }

    #[test]
    fn run_config_refresh_matches_r9_r10() {
        let cases = fixture(RESOLVERS);
        let r9 = &cases["cases"]["R9_run_config_refresh"];
        let refreshed = run_config_for_issue(
            Some("https://example.com/fx6b.git"),
            Some("develop"),
            Some("fx6/feature"),
            Some(&r9["base"]),
            &[],
        );
        assert_eq!(refreshed, r9["result"]);
        // The base dict is never mutated.
        assert_eq!(r9["base"], r9["base_unmutated"]);
        let r10 = &cases["cases"]["R10_run_config_no_base"];
        assert_eq!(
            run_config_for_issue(
                Some("https://example.com/fx6b.git"),
                Some("develop"),
                Some("fx6/feature"),
                None,
                &[]
            ),
            r10["result"]
        );
        // Empty strings collapse to null (`or None`).
        assert_eq!(
            run_config_for_issue(Some(""), Some(""), Some(""), None, &[]),
            json!({"repo_url": null, "repo_ref": null, "git_work_branch": null, "repos": []})
        );
    }

    /// NEWPIDASH-414: the envelope carries every repo, while
    /// `repo_url` / `repo_ref` keep the legacy values for runners that
    /// do not know about `repos` yet — filled from the legacy repo, or
    /// the first entry when there is none.
    #[test]
    fn run_config_carries_every_repo_with_legacy_fallback() {
        use crate::domain::project_repos::RenderedRepo;
        let repos = vec![
            RenderedRepo {
                id: uid(0x01),
                url: "https://github.com/acme/web".to_owned(),
                provider: "github".to_owned(),
                base_branch: Some("main".to_owned()),
            },
            RenderedRepo {
                id: uid(0x02),
                url: "https://gitlab.com/acme/api".to_owned(),
                provider: "gitlab".to_owned(),
                base_branch: None,
            },
            RenderedRepo {
                id: uid(0x03),
                url: "https://example.com/acme/docs.git".to_owned(),
                provider: "other".to_owned(),
                base_branch: Some("docs".to_owned()),
            },
        ];
        // Legacy repo present: legacy values win, all three ride along.
        let legacy = run_config_for_issue(
            Some("https://github.com/acme/web"),
            Some("main"),
            None,
            None,
            &repos,
        );
        assert_eq!(legacy["repo_url"], json!("https://github.com/acme/web"));
        assert_eq!(legacy["repo_ref"], json!("main"));
        assert_eq!(
            legacy["repos"].as_array().expect("array").len(),
            3,
            "envelope repos has all three entries"
        );
        // No legacy repo: the first entry fills the legacy keys.
        let first_fallback = run_config_for_issue(None, None, None, None, &repos);
        assert_eq!(
            first_fallback["repo_url"],
            json!("https://github.com/acme/web")
        );
        assert_eq!(first_fallback["repo_ref"], json!("main"));
        // No repos at all: legacy keys stay null, list stays empty.
        let bare = run_config_for_issue(None, None, None, None, &[]);
        assert_eq!(bare["repo_url"], Value::Null);
        assert_eq!(bare["repo_ref"], Value::Null);
        assert_eq!(bare["repos"], json!([]));
    }

    /// NEWPIDASH-320 §6.1, §6.3: the runner-context stamp — identifiers
    /// for issue and scheduler runs, the workpad snapshot for
    /// Unified workpad §8.2: a continuation inside the In Progress pass
    /// carries the pass's start hash, so a note an earlier run of the pass
    /// wrote still counts; any other pairing starts a new pass.
    #[test]
    fn continuation_carries_the_pass_start_workpad_hash() {
        let mut parent = run_view(uid(0x60));
        parent.run_config = json!({"workpad_sha256": "first"});
        assert_eq!(
            continued_stage_start_sha(&parent, recipes::KIND_CODING_TASK).as_deref(),
            Some("first")
        );
        // A continuation of a continuation keeps the original start.
        parent.run_config = json!({"workpad_sha256": "later", STAGE_START_WORKPAD_SHA256: "first"});
        assert_eq!(
            continued_stage_start_sha(&parent, recipes::KIND_CODING_TASK).as_deref(),
            Some("first")
        );
        // Not an In Progress continuation: a new pass.
        assert_eq!(
            continued_stage_start_sha(&parent, recipes::KIND_REVIEW),
            None
        );
        parent.phase_kind = recipes::KIND_REVIEW.to_owned();
        assert_eq!(
            continued_stage_start_sha(&parent, recipes::KIND_CODING_TASK),
            None
        );
        // A parent from before NEWPIDASH-320 has no hash: not gated.
        parent.phase_kind = recipes::KIND_CODING_TASK.to_owned();
        parent.run_config = json!({});
        assert_eq!(
            continued_stage_start_sha(&parent, recipes::KIND_CODING_TASK),
            None
        );
    }

    /// every issue run. `None` leaves the config untouched.
    #[test]
    fn stamp_run_context_covers_kinds() {
        let base = json!({
            "repo_url": null,
            "repo_ref": null,
            "git_work_branch": null,
        });
        // Issue coding-task run: identifiers plus the workpad snapshot.
        let coding = stamp_run_context(base.clone(), Some("FX6-1"), Some("FX6"), Some("# plan"));
        assert_eq!(
            coding,
            json!({
                "repo_url": null,
                "repo_ref": null,
                "git_work_branch": null,
                "issue_identifier": "FX6-1",
                "project_identifier": "FX6",
                "workpad_body": "# plan",
                "workpad_sha256": workpad_sha256("# plan"),
            })
        );
        // Every issue run carries the workpad; scheduler runs never do.
        assert!(carries_workpad(recipes::KIND_CODING_TASK));
        assert!(carries_workpad(recipes::KIND_REVIEW));
        assert!(carries_workpad(recipes::KIND_TEST));
        assert!(!carries_workpad(recipes::KIND_SCHEDULER));
        // No snapshot passed: identifiers only, no workpad keys.
        let review = stamp_run_context(base.clone(), Some("FX6-1"), Some("FX6"), None);
        assert_eq!(
            review,
            json!({
                "repo_url": null,
                "repo_ref": null,
                "git_work_branch": null,
                "issue_identifier": "FX6-1",
                "project_identifier": "FX6",
            })
        );
        // Scheduler run: project only.
        let sched = stamp_run_context(base.clone(), None, Some("FX6"), None);
        assert_eq!(
            sched,
            json!({
                "repo_url": null,
                "repo_ref": null,
                "git_work_branch": null,
                "project_identifier": "FX6",
            })
        );
        // Empty workpad still snapshots (the runner writes an empty file).
        let empty = stamp_run_context(base.clone(), Some("FX6-1"), Some("FX6"), Some(""));
        assert_eq!(empty["workpad_body"], json!(""));
        assert_eq!(
            empty["workpad_sha256"],
            json!("e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855")
        );
        // The base value is never mutated.
        assert_eq!(
            base,
            json!({"repo_url": null, "repo_ref": null, "git_work_branch": null})
        );
    }

    #[test]
    fn workpad_sha256_is_hex_of_body() {
        assert_eq!(
            workpad_sha256(""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(workpad_sha256("# plan").len(), 64);
        assert_ne!(workpad_sha256("# plan"), workpad_sha256("# plan\n"));
    }

    #[test]
    fn pin_matrix_matches_m1_m10() {
        let clock = now();
        let runner = RunnerView {
            id: uid(0x60),
            pod_id: uid(0x50),
            status: "online".to_owned(),
            name: "runner-fixture".to_owned(),
            last_heartbeat_at: Some(clock),
            paused_at: None,
            provisioning: "personal".to_owned(),
            pod_dispatch: "pod_member".to_owned(),
            engine_paused: false,
        };
        // M1: no runner.
        assert_eq!(pinned_runner_for(None, Some(uid(0x50)), clock), None);
        // M2: revoked.
        let revoked = RunnerView {
            status: RUNNER_STATUS_REVOKED.to_owned(),
            name: "runner-fixture".to_owned(),
            ..runner.clone()
        };
        assert_eq!(
            pinned_runner_for(Some(&revoked), Some(uid(0x50)), clock),
            None
        );
        // M3: pod mismatch.
        assert_eq!(
            pinned_runner_for(Some(&runner), Some(uid(0x51)), clock),
            None
        );
        // M4: eligible.
        assert_eq!(
            pinned_runner_for(Some(&runner), Some(uid(0x50)), clock),
            Some(uid(0x60))
        );
        // M5: no target pod skips the check.
        assert_eq!(
            pinned_runner_for(Some(&runner), None, clock),
            Some(uid(0x60))
        );
        // M6 (`70d684af`): offline.
        let offline = RunnerView {
            status: RUNNER_STATUS_OFFLINE.to_owned(),
            name: "runner-fixture".to_owned(),
            ..runner.clone()
        };
        assert_eq!(
            pinned_runner_for(Some(&offline), Some(uid(0x50)), clock),
            None
        );
        // M7: stale heartbeat (silent past the grace).
        let stale = RunnerView {
            last_heartbeat_at: Some(clock - chrono::Duration::seconds(3600)),
            ..runner.clone()
        };
        assert_eq!(
            pinned_runner_for(Some(&stale), Some(uid(0x50)), clock),
            None
        );
        // M8: never heartbeated.
        let never = RunnerView {
            last_heartbeat_at: None,
            ..runner.clone()
        };
        assert_eq!(
            pinned_runner_for(Some(&never), Some(uid(0x50)), clock),
            None
        );
        // M9: busy but fresh stays eligible (the pinned run waits for it).
        let busy = RunnerView {
            status: "busy".to_owned(),
            name: "runner-fixture".to_owned(),
            ..runner.clone()
        };
        assert_eq!(
            pinned_runner_for(Some(&busy), Some(uid(0x50)), clock),
            Some(uid(0x60))
        );
        // M10 (`70d684af`, Django's `(BUSY, 3600)` param): a dead runner
        // keeps BUSY forever (`mark_offline_runners` never flips it), so
        // the heartbeat — not the status — rules it out.
        let busy_stale = RunnerView {
            status: "busy".to_owned(),
            name: "runner-fixture".to_owned(),
            last_heartbeat_at: Some(clock - chrono::Duration::seconds(3600)),
            ..runner.clone()
        };
        assert_eq!(
            pinned_runner_for(Some(&busy_stale), Some(uid(0x50)), clock),
            None
        );
        // Boundary: exactly at the grace is fresh (strict `<`).
        let edge = RunnerView {
            last_heartbeat_at: Some(clock - chrono::Duration::seconds(HEARTBEAT_GRACE_SECS)),
            ..runner.clone()
        };
        assert_eq!(
            pinned_runner_for(Some(&edge), Some(uid(0x50)), clock),
            Some(uid(0x60))
        );
        // M11 (`09738d222`): paused otherwise-fresh runners hold no pin.
        let paused = RunnerView {
            paused_at: Some(clock),
            ..runner.clone()
        };
        assert_eq!(
            pinned_runner_for(Some(&paused), Some(uid(0x50)), clock),
            None
        );
        // #2903 locality gate: engines pin only while they take pod
        // work. An unpaused pod-member engine pins; a paused one or a
        // pinned-only one does not; own-agent runners pin regardless.
        let engine = RunnerView {
            provisioning: "desktop_bundled".to_owned(),
            ..runner.clone()
        };
        assert_eq!(
            pinned_runner_for(Some(&engine), Some(uid(0x50)), clock),
            Some(uid(0x60))
        );
        let engine_paused = RunnerView {
            engine_paused: true,
            ..engine.clone()
        };
        assert_eq!(
            pinned_runner_for(Some(&engine_paused), Some(uid(0x50)), clock),
            None
        );
        let engine_pinned_only = RunnerView {
            pod_dispatch: "pinned_only".to_owned(),
            ..engine.clone()
        };
        assert_eq!(
            pinned_runner_for(Some(&engine_pinned_only), Some(uid(0x50)), clock),
            None
        );
    }

    #[test]
    fn parent_matrix_matches_p1_p8() {
        let latest = |phase_kind: &'static str| ParentCandidate {
            id: uid(0x70),
            phase_kind,
        };
        let in_progress = || Some(state_view("In Progress", "started"));
        let in_review = || Some(state_view("In Review", "review"));
        let todo = || Some(state_view("Todo", "unstarted"));
        // P1: no latest.
        assert_eq!(
            select_parent_for_next_run(None, in_progress(), None, None),
            (None, true)
        );
        // P2: non-ticking state.
        assert_eq!(
            select_parent_for_next_run(Some(latest("coding-task")), todo(), None, None),
            (Some(uid(0x70)), false)
        );
        // P3: same stage.
        assert_eq!(
            select_parent_for_next_run(Some(latest("coding-task")), in_progress(), None, None),
            (Some(uid(0x70)), false)
        );
        // P4: cross-stage into fresh-entry review.
        assert_eq!(
            select_parent_for_next_run(Some(latest("coding-task")), in_review(), None, None),
            (None, true)
        );
        // P5: hand-back with resume parent.
        assert_eq!(
            select_parent_for_next_run(
                Some(latest("review")),
                in_progress(),
                None,
                Some(uid(0x71))
            ),
            (Some(uid(0x71)), false)
        );
        // P6: hand-back without.
        assert_eq!(
            select_parent_for_next_run(Some(latest("review")), in_progress(), None, None),
            (None, true)
        );
        // P7: explicit cross_stage=false wins over kinds.
        assert_eq!(
            select_parent_for_next_run(Some(latest("review")), in_progress(), Some(false), None),
            (Some(uid(0x70)), false)
        );
        // P8: explicit cross_stage=true wins over same kind.
        assert_eq!(
            select_parent_for_next_run(Some(latest("review")), in_review(), Some(true), None),
            (None, true)
        );
        // Empty phase_kind derives the coding default (`or KIND_CODING_TASK`).
        assert_eq!(
            select_parent_for_next_run(Some(latest("")), in_progress(), None, None),
            (Some(uid(0x70)), false)
        );
    }

    #[test]
    fn creator_chain_matches_r1_r4() {
        assert_eq!(
            fallback_creator_select(Some(uid(1)), Some(uid(2)), Some(uid(3))),
            Some(uid(1))
        );
        assert_eq!(
            fallback_creator_select(None, Some(uid(2)), Some(uid(3))),
            Some(uid(2))
        );
        assert_eq!(
            fallback_creator_select(None, None, Some(uid(3))),
            Some(uid(3))
        );
        assert_eq!(fallback_creator_select(None, None, None), None);
    }

    #[test]
    fn pod_select_prefers_assigned() {
        let assigned = PodView {
            id: uid(0x51),
            project_id: uid(0x20),
        };
        let default = PodView {
            id: uid(0x50),
            project_id: uid(0x20),
        };
        assert_eq!(
            resolve_pod_select(Some(&assigned), Some(&default)),
            Some(uid(0x51))
        );
        assert_eq!(resolve_pod_select(None, Some(&default)), Some(uid(0x50)));
        assert_eq!(resolve_pod_select(None, None), None);
    }

    #[test]
    fn work_type_for_issue_follows_the_resolution_chain() {
        let mut issue = issue_view();
        let mut project = project_view();
        assert_eq!(work_type_for_issue(&issue, &project), "software");
        project.default_work_type = "general".to_owned();
        assert_eq!(work_type_for_issue(&issue, &project), "general");
        issue.work_type = Some("software".to_owned());
        assert_eq!(work_type_for_issue(&issue, &project), "software");
        // An unknown stored key falls back to DEFAULT_WORK_TYPE, not to the
        // project default (Django's `effective_work_type`).
        issue.work_type = Some("retired".to_owned());
        assert_eq!(work_type_for_issue(&issue, &project), "software");
        // Blank project default with no override: the `general` net.
        issue.work_type = None;
        project.default_work_type = String::new();
        assert_eq!(work_type_for_issue(&issue, &project), "general");
    }

    #[test]
    fn handoff_marker_helpers() {
        let config = json!({"_project_move_handoff": {"target_project_id": "p"}});
        assert!(handoff_marker(&config).is_some());
        assert_eq!(handoff_marker(&json!({})), None);
        assert_eq!(handoff_marker(&json!({"_project_move_handoff": {}})), None);
        assert_eq!(
            handoff_marker(&json!({"_project_move_handoff": null})),
            None
        );
        let stamped = stamp_handoff_marker(&config, "replacement_run_id", json!("r"));
        assert_eq!(
            stamped["_project_move_handoff"],
            json!({"target_project_id": "p", "replacement_run_id": "r"})
        );
        // Other config keys survive the stamp.
        let config = json!({"model": "m", "_project_move_handoff": {}});
        assert_eq!(
            stamp_handoff_marker(&config, "suppressed", json!("issue_moved_again")),
            json!({"model": "m", "_project_move_handoff": {"suppressed": "issue_moved_again"}})
        );
    }

    #[test]
    fn trigger_predicates() {
        assert!(is_automatic_issue_trigger(AgentRunTrigger::Tick.value()));
        assert!(!is_automatic_issue_trigger(
            AgentRunTrigger::StateTransition.value()
        ));
        for trigger in [
            AgentRunTrigger::StateTransition.value(),
            AgentRunTrigger::RunAi.value(),
            AgentRunTrigger::CommentAndRun.value(),
            AgentRunTrigger::Direct.value(),
        ] {
            assert!(is_human_triggered(trigger), "{trigger:?}");
            assert!(user_id_for_run(trigger, uid(1)).is_some());
        }
        assert!(!is_automatic_issue_trigger(
            AgentRunTrigger::Scheduler.value()
        ));
        for trigger in [
            AgentRunTrigger::Tick.value(),
            AgentRunTrigger::Scheduler.value(),
        ] {
            assert!(!is_human_triggered(trigger), "{trigger:?}");
            assert_eq!(user_id_for_run(trigger, uid(1)), None);
        }
        // Unrecognized stored values (migration 0029's
        // blocker_completed rows, hand-written rows) are neither
        // human nor automatic, as the Python `in` checks answer.
        for trigger in ["human", "blocker_completed", "", "bogus"] {
            assert!(!is_automatic_issue_trigger(trigger), "{trigger:?}");
            assert!(!is_human_triggered(trigger), "{trigger:?}");
            assert_eq!(user_id_for_run(trigger, uid(1)), None);
        }
    }

    // -- render assembly (real compose, offline) --------------------------

    #[test]
    fn render_coding_turn_matches_c1_shape() {
        let dispatch = fixture(CREATE_DISPATCH);
        let after = &dispatch["cases"]["C1_created_no_parent"]["after"];
        let bundle = test_bundle(
            issue_view(),
            project_view(),
            Some(state_view("In Progress", "started")),
        );
        let turn = render_first_turn(
            &bundle,
            "coding-task",
            &RunRenderRef {
                run_id: uid(0x80),
                parent_run_id: None,
                trigger: AgentRunTrigger::StateTransition.value().to_owned(),
                executor_kind: AgentExecutorKind::LocalRunner,
                tool_plan: json!({}),
                created_by_id: uid(0x40),
            },
        )
        .expect("renders");
        for marker in [
            "FX6-1",
            "FX6 C1",
            "In Progress (group: started)",
            "https://example.com/fx6.git",
            "Software delivery workflow (work type: software)",
        ] {
            assert!(turn.text.contains(marker), "missing {marker}");
        }
        let manifest = turn.manifest.as_array().expect("bare list");
        assert_eq!(manifest.len(), LEAN_CODING_SECTIONS);
        assert_eq!(
            manifest[0]["section_key"],
            after["prompt_manifest"][0]["section_key"]
        );
    }

    #[test]
    fn render_review_turn_matches_c3_shape() {
        let dispatch = fixture(CREATE_DISPATCH);
        let after = &dispatch["cases"]["C3_fresh_session_drops_parent_and_pin"]["after"];
        let bundle = test_bundle(
            issue_view(),
            project_view(),
            Some(state_view("In Review", "review")),
        );
        let turn = render_first_turn(
            &bundle,
            "review",
            &RunRenderRef {
                run_id: uid(0x80),
                parent_run_id: Some(uid(0x70)),
                trigger: AgentRunTrigger::StateTransition.value().to_owned(),
                executor_kind: AgentExecutorKind::LocalRunner,
                tool_plan: json!({}),
                created_by_id: uid(0x40),
            },
        )
        .expect("renders");
        assert!(turn.text.contains("You are reviewing"));
        assert!(turn.text.contains("FX6-1"));
        let _ = after;
        assert_eq!(
            turn.manifest.as_array().expect("bare list").len(),
            LEAN_REVIEW_SECTIONS
        );
    }

    // -- drivers ----------------------------------------------------------

    fn dispatch_req(parent: Option<RunView>) -> CreateDispatchRequest {
        CreateDispatchRequest {
            issue_id: uid(0x01),
            parent,
            creator_id: uid(0x40),
            pod_id: uid(0x50),
            pod_once: false,
            fresh_session: false,
            trigger: AgentRunTrigger::StateTransition.value().to_owned(),
            now: now(),
        }
    }

    #[tokio::test]
    async fn c1_created_no_parent() {
        let dispatch = fixture(CREATE_DISPATCH);
        let case = &dispatch["cases"]["C1_created_no_parent"];
        let mut seam = FakeSeam::minimal().with_bundle();
        let outcome = create_and_dispatch_run(&mut seam, &dispatch_req(None))
            .await
            .expect("creates");
        assert_eq!(outcome.reason, case["reason"].as_str().unwrap());
        let created = outcome.created_run.expect("created");
        assert_eq!(seam.dispatched, vec![created]);
        assert!(seam.finalized.is_empty());
        let inserted = seam.inserted.borrow();
        assert_eq!(inserted.len(), 1);
        let row = &inserted[0];
        assert_eq!(row.id, created);
        assert_eq!(row.parent_run_id, None);
        assert_eq!(row.pinned_runner_id, None);
        assert_eq!(
            row.phase_kind,
            case["after"]["phase_kind"].as_str().unwrap()
        );
        // The effective work type is stamped alongside the kind
        // (PDASHOSS01-234): no issue override → the project default.
        assert_eq!(row.work_type, "software");
        assert_eq!(row.trigger, AgentRunTrigger::StateTransition.value());
        assert_eq!(row.executor_kind, AgentExecutorKind::LocalRunner);
        assert_eq!(row.tool_plan, json!({}));
        assert_eq!(
            row.run_config,
            json!({
                "repo_url": "https://example.com/fx6.git",
                "repo_ref": "main",
                "repos": [],
                "git_work_branch": null,
                "issue_identifier": "FX6-1",
                "project_identifier": "FX6",
                "workpad_body": "",
                "workpad_sha256": "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
            })
        );
        let (prompt, manifest) = seam.saved_prompts.borrow()[&created].clone();
        assert!(prompt.contains("FX6-1"));
        assert_eq!(manifest.as_array().unwrap().len(), LEAN_CODING_SECTIONS);
        // Owner stays NULL: the INSERT hardcodes it.
        assert!(RUN_INSERT_SQL.contains("owner_id"));
    }

    #[tokio::test]
    async fn c2_parent_linkage_and_pin() {
        let mut seam = FakeSeam::minimal().with_bundle();
        let mut parent = run_view(uid(0x70));
        parent.status = AgentRunStatus::Completed;
        parent.runner_id = Some(uid(0x60));
        seam.runners.insert(
            uid(0x60),
            RunnerView {
                id: uid(0x60),
                pod_id: uid(0x50),
                status: "online".to_owned(),
                name: "runner-fixture".to_owned(),
                last_heartbeat_at: Some(now()),
                paused_at: None,
                provisioning: "personal".to_owned(),
                pod_dispatch: "pod_member".to_owned(),
                engine_paused: false,
            },
        );
        let outcome = create_and_dispatch_run(&mut seam, &dispatch_req(Some(parent)))
            .await
            .expect("creates");
        assert_eq!(outcome.reason, "created");
        let inserted = seam.inserted.borrow();
        assert_eq!(inserted[0].parent_run_id, Some(uid(0x70)));
        assert_eq!(inserted[0].pinned_runner_id, Some(uid(0x60)));
    }

    #[tokio::test]
    async fn c3_fresh_session_drops_parent_and_pin() {
        let mut seam = FakeSeam::minimal();
        seam.states
            .insert(uid(0x30), state_view("In Review", "review"));
        let seam = seam.with_bundle();
        let mut seam = seam;
        let mut parent = run_view(uid(0x70));
        parent.runner_id = Some(uid(0x60));
        seam.runners.insert(
            uid(0x60),
            RunnerView {
                id: uid(0x60),
                pod_id: uid(0x50),
                status: "online".to_owned(),
                name: "runner-fixture".to_owned(),
                last_heartbeat_at: Some(now()),
                paused_at: None,
                provisioning: "personal".to_owned(),
                pod_dispatch: "pod_member".to_owned(),
                engine_paused: false,
            },
        );
        let mut req = dispatch_req(Some(parent));
        req.fresh_session = true;
        let outcome = create_and_dispatch_run(&mut seam, &req)
            .await
            .expect("creates");
        assert_eq!(outcome.reason, "created");
        let inserted = seam.inserted.borrow();
        assert_eq!(inserted[0].parent_run_id, None);
        assert_eq!(inserted[0].pinned_runner_id, None);
        assert_eq!(inserted[0].phase_kind, "review");
        let created = outcome.created_run.unwrap();
        let manifest = &seam.saved_prompts.borrow()[&created].1;
        assert_eq!(manifest.as_array().unwrap().len(), LEAN_REVIEW_SECTIONS);
    }

    #[tokio::test]
    async fn c5_render_failed() {
        let mut seam = FakeSeam::minimal().with_bundle().fail_render("{{ broken");
        let outcome = create_and_dispatch_run(&mut seam, &dispatch_req(None))
            .await
            .expect("failed, not error");
        assert_eq!(outcome.reason, "render-failed");
        let created = outcome.created_run.expect("row exists");
        assert!(seam.dispatched.is_empty());
        let (id, code, error) = seam.finalized[0].clone();
        assert_eq!(id, created);
        assert_eq!(code, "prompt_build_failed");
        assert!(error.starts_with("prompt build failed: "), "{error}");
    }

    #[tokio::test]
    async fn c6_executor_unavailable_no_run() {
        let dispatch = fixture(CREATE_DISPATCH);
        let case = &dispatch["cases"]["C6_executor_unavailable_no_run"];
        let mut seam = FakeSeam::minimal().with_bundle();
        seam.execution = Some(Err(ExecutionError::Refused("fx6-no-executor".to_owned())));
        let outcome = create_and_dispatch_run(&mut seam, &dispatch_req(None))
            .await
            .expect("reason, not error");
        assert_eq!(outcome.reason, case["reason"].as_str().unwrap());
        assert_eq!(outcome.created_run, None);
        assert!(seam.inserted.borrow().is_empty());
        assert!(seam.dispatched.is_empty());
    }

    fn continuation_req(parent: RunView) -> ContinuationRequest {
        ContinuationRequest {
            issue_id: uid(0x01),
            parent,
            creator_id: uid(0x40),
            pod_id: uid(0x50),
            pod_once: false,
            trigger: AgentRunTrigger::CommentAndRun.value().to_owned(),
            now: now(),
        }
    }

    #[tokio::test]
    async fn k1_created_with_parent_and_pin() {
        let cases = fixture(CONTINUATION);
        let case = &cases["cases"]["K1_created_with_parent_and_pin"];
        let mut seam = FakeSeam::minimal().with_bundle();
        let mut parent = run_view(uid(0x70));
        parent.status = AgentRunStatus::Completed;
        parent.runner_id = Some(uid(0x60));
        seam.runners.insert(
            uid(0x60),
            RunnerView {
                id: uid(0x60),
                pod_id: uid(0x50),
                status: "online".to_owned(),
                name: "runner-fixture".to_owned(),
                last_heartbeat_at: Some(now()),
                paused_at: None,
                provisioning: "personal".to_owned(),
                pod_dispatch: "pod_member".to_owned(),
                engine_paused: false,
            },
        );
        let outcome = create_continuation_run(&mut seam, &continuation_req(parent))
            .await
            .expect("creates");
        assert_eq!(outcome.reason, case["reason"].as_str().unwrap());
        assert_eq!(outcome.coalesced_into, None);
        let created = outcome.created_run.expect("created");
        assert_eq!(seam.dispatched, vec![created]);
        let inserted = seam.inserted.borrow();
        assert_eq!(inserted[0].parent_run_id, Some(uid(0x70)));
        assert_eq!(inserted[0].pinned_runner_id, Some(uid(0x60)));
        assert_eq!(inserted[0].trigger, AgentRunTrigger::CommentAndRun.value());
    }

    #[tokio::test]
    async fn k3_render_failed() {
        let mut seam = FakeSeam::minimal().with_bundle().fail_render("{{ broken");
        let outcome = create_continuation_run(&mut seam, &continuation_req(run_view(uid(0x70))))
            .await
            .expect("failed, not error");
        assert_eq!(outcome.reason, "render-failed");
        assert_eq!(seam.finalized[0].1, "prompt_build_failed");
    }

    #[tokio::test]
    async fn k4_executor_unavailable_no_run() {
        let cases = fixture(CONTINUATION);
        let case = &cases["cases"]["K4_executor_unavailable_no_run"];
        let mut seam = FakeSeam::minimal().with_bundle();
        seam.execution = Some(Err(ExecutionError::Refused("fx6-cloud-down".to_owned())));
        let outcome = create_continuation_run(&mut seam, &continuation_req(run_view(uid(0x70))))
            .await
            .expect("reason, not error");
        assert_eq!(outcome.reason, case["reason"].as_str().unwrap());
        assert_eq!(outcome.created_run, None);
        assert!(seam.inserted.borrow().is_empty());
    }

    #[tokio::test]
    async fn managed_pin_key_wins_over_computed() {
        let mut seam = FakeSeam::minimal().with_bundle();
        let mut parent = run_view(uid(0x70));
        parent.runner_id = Some(uid(0x60));
        seam.runners.insert(
            uid(0x60),
            RunnerView {
                id: uid(0x60),
                pod_id: uid(0x50),
                status: "online".to_owned(),
                name: "runner-fixture".to_owned(),
                last_heartbeat_at: Some(now()),
                paused_at: None,
                provisioning: "personal".to_owned(),
                pod_dispatch: "pod_member".to_owned(),
                engine_paused: false,
            },
        );
        seam.execution = Some(Ok(ExecutionFields {
            executor_kind: AgentExecutorKind::OpenDashAgent,
            tool_plan: json!({}),
            pinned_runner_entry: Some(Some(uid(0x61))),
            error_code: None,
            cloud_admission_error: None,
        }));
        create_and_dispatch_run(&mut seam, &dispatch_req(Some(parent)))
            .await
            .expect("creates");
        assert_eq!(seam.inserted.borrow()[0].pinned_runner_id, Some(uid(0x61)));
    }

    #[tokio::test]
    async fn cloud_pin_key_clobbers_computed() {
        let mut seam = FakeSeam::minimal().with_bundle();
        let mut parent = run_view(uid(0x70));
        parent.runner_id = Some(uid(0x60));
        seam.runners.insert(
            uid(0x60),
            RunnerView {
                id: uid(0x60),
                pod_id: uid(0x50),
                status: "online".to_owned(),
                name: "runner-fixture".to_owned(),
                last_heartbeat_at: Some(now()),
                paused_at: None,
                provisioning: "personal".to_owned(),
                pod_dispatch: "pod_member".to_owned(),
                engine_paused: false,
            },
        );
        seam.execution = Some(Ok(ExecutionFields {
            executor_kind: AgentExecutorKind::RetiredCloudRun,
            tool_plan: json!({"tools": []}),
            pinned_runner_entry: Some(None),
            error_code: None,
            cloud_admission_error: None,
        }));
        create_and_dispatch_run(&mut seam, &dispatch_req(Some(parent)))
            .await
            .expect("creates");
        assert_eq!(seam.inserted.borrow()[0].pinned_runner_id, None);
    }

    // -- resolvers --------------------------------------------------------

    #[tokio::test]
    async fn r1_r4_fallback_creator_chain() {
        let mut seam = FakeSeam::minimal();
        // R1: issue creator.
        assert_eq!(
            resolve_fallback_creator(&mut seam, uid(0x01))
                .await
                .expect("r1"),
            Some(uid(0x40))
        );
        // R2: project lead.
        seam.issues.get_mut(&uid(0x01)).unwrap().created_by_id = None;
        seam.projects.get_mut(&uid(0x20)).unwrap().project_lead_id = Some(uid(0x41));
        assert_eq!(
            resolve_fallback_creator(&mut seam, uid(0x01))
                .await
                .expect("r2"),
            Some(uid(0x41))
        );
        // R3: default assignee.
        seam.projects.get_mut(&uid(0x20)).unwrap().project_lead_id = None;
        seam.projects
            .get_mut(&uid(0x20))
            .unwrap()
            .default_assignee_id = Some(uid(0x42));
        assert_eq!(
            resolve_fallback_creator(&mut seam, uid(0x01))
                .await
                .expect("r3"),
            Some(uid(0x42))
        );
        // R4: none.
        seam.projects
            .get_mut(&uid(0x20))
            .unwrap()
            .default_assignee_id = None;
        assert_eq!(
            resolve_fallback_creator(&mut seam, uid(0x01))
                .await
                .expect("r4"),
            None
        );
    }

    #[tokio::test]
    async fn r5_r8_pod_resolution() {
        let mut seam = FakeSeam::minimal();
        seam.pods.insert(
            uid(0x51),
            PodView {
                id: uid(0x51),
                project_id: uid(0x20),
            },
        );
        // R5: assigned pod wins.
        seam.issues.get_mut(&uid(0x01)).unwrap().assigned_pod_id = Some(uid(0x51));
        assert_eq!(
            resolve_pod_for_issue(&mut seam, uid(0x01))
                .await
                .expect("r5"),
            Some(uid(0x51))
        );
        // R6: project default.
        seam.issues.get_mut(&uid(0x01)).unwrap().assigned_pod_id = None;
        seam.pods.remove(&uid(0x51));
        assert_eq!(
            resolve_pod_for_issue(&mut seam, uid(0x01))
                .await
                .expect("r6"),
            Some(uid(0x50))
        );
        // R7: dangling assigned id falls through to the default.
        seam.issues.get_mut(&uid(0x01)).unwrap().assigned_pod_id = Some(uid(0x52));
        assert_eq!(
            resolve_pod_for_issue(&mut seam, uid(0x01))
                .await
                .expect("r7"),
            Some(uid(0x50))
        );
        // R8: no project, no pod.
        let mut orphan = issue_view();
        orphan.id = uid(0x02);
        orphan.project_id = None;
        orphan.assigned_pod_id = None;
        seam.issues.insert(uid(0x02), orphan);
        assert_eq!(
            resolve_pod_for_issue(&mut seam, uid(0x02))
                .await
                .expect("r8"),
            None
        );
    }

    #[tokio::test]
    async fn p5_handback_async_fetches_resume_run() {
        let mut seam = FakeSeam::minimal();
        let mut latest = run_view(uid(0x70));
        latest.phase_kind = "review".to_owned();
        seam.runs.borrow_mut().insert(uid(0x70), latest);
        let mut resume = run_view(uid(0x71));
        resume.phase_kind = "coding-task".to_owned();
        seam.runs.borrow_mut().insert(uid(0x71), resume);
        seam.latest.insert(uid(0x01), uid(0x70));
        seam.resume.insert(uid(0x01), uid(0x71));
        let (parent, fresh) = parent_for_next_run(&mut seam, uid(0x01), None, None)
            .await
            .expect("parents");
        assert!(!fresh);
        assert_eq!(parent.map(|run| run.id), Some(uid(0x71)));
    }

    #[tokio::test]
    async fn dangling_resume_parent_is_missing_row() {
        let mut seam = FakeSeam::minimal();
        let mut latest = run_view(uid(0x70));
        latest.phase_kind = "review".to_owned();
        seam.runs.borrow_mut().insert(uid(0x70), latest);
        seam.latest.insert(uid(0x01), uid(0x70));
        seam.resume.insert(uid(0x01), uid(0x72));
        let err = parent_for_next_run(&mut seam, uid(0x01), None, None)
            .await
            .expect_err("dangling raises");
        assert!(matches!(err, CreationError::MissingRow(_)));
    }

    // -- handoff ----------------------------------------------------------

    /// H2-style source: cancelled run carrying the move marker.
    fn handoff_seam() -> FakeSeam {
        let seam = FakeSeam::minimal().with_bundle();
        let mut source = run_view(uid(0x90));
        source.status = AgentRunStatus::Cancelled;
        source.run_config = json!({"_project_move_handoff": {
            "target_pod_id": uid(0x50).to_string(),
            "target_project_id": uid(0x20).to_string(),
        }});
        seam.runs.borrow_mut().insert(uid(0x90), source);
        seam
    }

    #[tokio::test]
    async fn h2_happy_path() {
        let cases = fixture(HANDOFF);
        let case = &cases["cases"]["H2_happy_path"];
        let mut seam = handoff_seam();
        let replacement = complete_project_move_handoff(&mut seam, uid(0x90), now())
            .await
            .expect("handoff")
            .expect("replacement");
        assert_eq!(replacement.parent_run_id, Some(uid(0x90)));
        assert_eq!(
            replacement.trigger,
            AgentRunTrigger::StateTransition.value()
        );
        // The handoff stamps no phase kind.
        assert_eq!(
            replacement.phase_kind,
            case["replacement"]["phase_kind"].as_str().unwrap()
        );
        assert_eq!(replacement.pinned_runner_id, None);
        assert_eq!(replacement.created_by_id, uid(0x40));
        assert_eq!(replacement.pod_id, uid(0x50));
        assert_eq!(replacement.status, AgentRunStatus::Queued);
        assert!(!replacement.prompt.is_empty());
        assert!(replacement.prompt_manifest.is_some());
        // Lock order: issue → run.
        assert_eq!(*seam.lock_order.borrow(), vec!["issue", "run"]);
        // The marker carries the replacement id.
        let stamped = &seam.saved_configs.borrow()[&uid(0x90)];
        assert_eq!(
            stamped["_project_move_handoff"]["replacement_run_id"],
            json!(replacement.id.to_string())
        );
        assert_eq!(seam.dispatched, vec![replacement.id]);
        // The replacement's config refreshed the repo snapshot (the
        // marker never reaches the new row), stamped with the runner
        // context (NEWPIDASH-320 §6.1, §6.3): H2 renders the coding-task
        // prompt, so the current (empty) workpad rides along.
        assert_eq!(
            crate::prompting::cli::strip_paired_opendash(
                &replacement.run_config,
                &replacement.prompt
            ),
            json!({
                "repo_url": "https://example.com/fx6.git",
                "repo_ref": "main",
                "repos": [],
                "git_work_branch": null,
                "issue_identifier": "FX6-1",
                "project_identifier": "FX6",
                "workpad_body": "",
                "workpad_sha256": "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
            })
        );
    }

    #[tokio::test]
    async fn handoff_inherits_unknown_parent_trigger_verbatim() {
        // `trigger=parent.trigger` (`service.py:612`) copies the raw
        // stored value, even when it is outside the enum members.
        let mut seam = handoff_seam();
        seam.runs
            .borrow_mut()
            .get_mut(&uid(0x90))
            .expect("source")
            .trigger = "human".to_owned();
        let replacement = complete_project_move_handoff(&mut seam, uid(0x90), now())
            .await
            .expect("handoff")
            .expect("replacement");
        assert_eq!(replacement.trigger, "human");
        assert_eq!(seam.inserted.borrow()[0].trigger, "human");
    }

    #[tokio::test]
    async fn h3_replacement_id_idempotent() {
        let mut seam = handoff_seam();
        let first = complete_project_move_handoff(&mut seam, uid(0x90), now())
            .await
            .expect("handoff")
            .expect("replacement");
        assert_eq!(seam.inserted.borrow().len(), 1);
        let second = complete_project_move_handoff(&mut seam, uid(0x90), now())
            .await
            .expect("handoff")
            .expect("replacement");
        assert_eq!(second.id, first.id);
        assert_eq!(seam.inserted.borrow().len(), 1);
        assert_eq!(seam.dispatched, vec![first.id]);
    }

    #[tokio::test]
    async fn h4_moved_again_suppressed() {
        let cases = fixture(HANDOFF);
        let case = &cases["cases"]["H4_moved_again_suppressed"];
        let mut seam = handoff_seam();
        {
            let mut runs = seam.runs.borrow_mut();
            let source = runs.get_mut(&uid(0x90)).unwrap();
            source.run_config = json!({"_project_move_handoff": {
                "target_pod_id": uid(0x50).to_string(),
                "target_project_id": uid(0x21).to_string(),
            }});
        }
        let result = complete_project_move_handoff(&mut seam, uid(0x90), now())
            .await
            .expect("handoff");
        assert_eq!(result, None);
        assert!(seam.inserted.borrow().is_empty());
        let stamped = &seam.saved_configs.borrow()[&uid(0x90)];
        assert_eq!(
            stamped["_project_move_handoff"]["suppressed"],
            case["marker_after"]["suppressed"]
        );
    }

    #[tokio::test]
    async fn h5_active_run_wins() {
        let mut seam = handoff_seam();
        let mut winner = run_view(uid(0x91));
        winner.status = AgentRunStatus::Running;
        seam.runs.borrow_mut().insert(uid(0x91), winner);
        seam.active.insert(uid(0x01), uid(0x91));
        let result = complete_project_move_handoff(&mut seam, uid(0x90), now())
            .await
            .expect("handoff")
            .expect("winner");
        assert_eq!(result.id, uid(0x91));
        assert!(seam.inserted.borrow().is_empty());
        assert!(seam.dispatched.is_empty());
        let stamped = &seam.saved_configs.borrow()[&uid(0x90)];
        assert_eq!(
            stamped["_project_move_handoff"]["replacement_run_id"],
            json!(uid(0x91).to_string())
        );
    }

    #[tokio::test]
    async fn h7_guards_return_none() {
        // H7a: unknown run.
        let mut seam = handoff_seam();
        assert_eq!(
            complete_project_move_handoff(&mut seam, uid(0x99), now())
                .await
                .expect("handoff"),
            None
        );
        // H7b: source not terminal.
        let mut seam = handoff_seam();
        seam.runs.borrow_mut().get_mut(&uid(0x90)).unwrap().status = AgentRunStatus::Running;
        assert_eq!(
            complete_project_move_handoff(&mut seam, uid(0x90), now())
                .await
                .expect("handoff"),
            None
        );
        // H7c: no marker.
        let mut seam = handoff_seam();
        seam.runs
            .borrow_mut()
            .get_mut(&uid(0x90))
            .unwrap()
            .run_config = json!({});
        assert_eq!(
            complete_project_move_handoff(&mut seam, uid(0x90), now())
                .await
                .expect("handoff"),
            None
        );
        assert!(seam.inserted.borrow().is_empty());
    }

    #[tokio::test]
    async fn h8_executor_fallback_local() {
        let mut seam = handoff_seam();
        seam.execution = Some(Err(ExecutionError::Refused(
            "fx6-target-cloud-no-llm".to_owned(),
        )));
        let replacement = complete_project_move_handoff(&mut seam, uid(0x90), now())
            .await
            .expect("handoff")
            .expect("replacement");
        assert_eq!(replacement.executor_kind, AgentExecutorKind::LocalRunner);
        assert_eq!(replacement.tool_plan, json!({}));
        assert_eq!(replacement.status, AgentRunStatus::Queued);
        assert!(!replacement.prompt.is_empty());
        assert_eq!(seam.dispatched, vec![replacement.id]);
    }

    #[tokio::test]
    async fn h9_active_race_returns_existing() {
        let mut seam = handoff_seam();
        let mut racer = run_view(uid(0x92));
        racer.status = AgentRunStatus::Running;
        seam.runs.borrow_mut().insert(uid(0x92), racer);
        seam.active.insert(uid(0x01), uid(0x92));
        let source = seam.runs.borrow()[&uid(0x90)].clone();
        // Call the inner create directly: the race check precedes the
        // INSERT (`service.py:601-603`).
        let result = create_project_move_handoff_run(
            &mut seam,
            &HandoffCreateRequest {
                issue_id: uid(0x01),
                parent: source,
                pod_id: uid(0x50),
                now: now(),
            },
        )
        .await
        .expect("race");
        assert_eq!(result.id, uid(0x92));
        assert!(seam.inserted.borrow().is_empty());
        assert!(seam.dispatched.is_empty());
    }

    #[tokio::test]
    async fn h6_no_target_pod() {
        let mut seam = handoff_seam();
        seam.pods.clear();
        {
            let mut runs = seam.runs.borrow_mut();
            let source = runs.get_mut(&uid(0x90)).unwrap();
            source.run_config = json!({"_project_move_handoff": {
                "target_pod_id": null,
                "target_project_id": uid(0x20).to_string(),
            }});
        }
        let result = complete_project_move_handoff(&mut seam, uid(0x90), now())
            .await
            .expect("handoff");
        assert_eq!(result, None);
        assert!(seam.inserted.borrow().is_empty());
    }

    #[tokio::test]
    async fn handoff_target_pod_project_guard() {
        // A live target pod from another project falls through to the
        // issue project's default.
        let mut seam = handoff_seam();
        seam.pods.insert(
            uid(0x53),
            PodView {
                id: uid(0x53),
                project_id: uid(0x21),
            },
        );
        {
            let mut runs = seam.runs.borrow_mut();
            let source = runs.get_mut(&uid(0x90)).unwrap();
            source.run_config = json!({"_project_move_handoff": {
                "target_pod_id": uid(0x53).to_string(),
                "target_project_id": uid(0x20).to_string(),
            }});
        }
        let replacement = complete_project_move_handoff(&mut seam, uid(0x90), now())
            .await
            .expect("handoff")
            .expect("replacement");
        assert_eq!(replacement.pod_id, uid(0x50));
    }

    // -- SQL shapes --------------------------------------------------------

    #[test]
    fn lookup_sql_shapes() {
        let active = active_run_sql();
        for status in [
            "queued",
            "assigned",
            "waiting_for_worktree",
            "running",
            "cancel_requested",
            "awaiting_approval",
            "awaiting_reauth",
        ] {
            assert!(active.contains(&format!("'{status}'")), "{active}");
        }
        assert!(
            active.contains("ORDER BY created_at DESC LIMIT 1"),
            "{active}"
        );
        assert!(active.contains("parent_run_id"), "{active}");
        assert!(active.contains("run_config"), "{active}");
        let latest = latest_prior_run_sql();
        assert!(
            latest.contains("ORDER BY created_at DESC LIMIT 1"),
            "{latest}"
        );
        assert!(!latest.contains("status IN"), "{latest}");
        let locked = run_lock_sql();
        assert!(locked.contains("FOR UPDATE OF agent_run"), "{locked}");
        assert!(ISSUE_LOCK_SQL.contains("FOR UPDATE OF issues"));
        assert!(!ISSUE_LOCK_SQL.contains("deleted_at"));
        let flash = finalize_lock_sql();
        for status in ["completed", "failed", "cancelled", "blocked", "refused"] {
            assert!(flash.contains(&format!("'{status}'")), "{flash}");
        }
        assert!(flash.contains("NOT IN"), "{flash}");
    }

    #[test]
    fn insert_covers_full_row() {
        // Every non-generated column lands explicitly, with the
        // Django-side defaults as literals.
        for column in [
            "owner_id",
            "runner_id",
            "scheduler_binding_id",
            "dispatch_attempts",
            "cancel_reason",
            "terminal_hooks_applied_at",
            "required_capabilities",
            "thread_id",
            "agent_metadata",
            "done_payload",
            "error_details",
            "llm_model",
            "usage",
            "created_at",
            "assigned_at",
            "started_at",
            "ended_at",
            "pin_kind",
        ] {
            assert!(RUN_INSERT_SQL.contains(column), "missing {column}");
        }
        // Generated columns are excluded (Postgres computes them), and
        // the folded trio is one `error_details` column now.
        for column in [
            "input_tokens",
            "output_tokens",
            "total_tokens",
            "refusal_category",
            "error_code",
            "error,",
        ] {
            assert!(!RUN_INSERT_SQL.contains(column), "generated {column}");
        }
        // `$1..$14` in NewAgentRun order; `$15` carries pin_kind
        // (appended at the end), `$16` the work_type stamp after
        // phase_kind.
        assert!(RUN_INSERT_SQL.contains("$14"));
        assert!(RUN_INSERT_SQL.contains("$15"));
        assert!(RUN_INSERT_SQL.contains("$16"));
        assert!(RUN_INSERT_SQL.contains("work_type"));
        assert!(PROMPT_UPDATE_SQL.contains("prompt_manifest"));
        assert!(!finalize_update_sql().contains("queue_position"));
        assert!(!RUN_INSERT_SQL.contains("queue_position"));
        assert_eq!(initial_error_details(""), json!({}));
        assert_eq!(
            initial_error_details("not_connected"),
            json!({"code": "not_connected"})
        );
        assert_eq!(
            finalize_error_details_patch("run_quota_exceeded", ""),
            json!({"code": "run_quota_exceeded", "message": null})
        );
    }
}

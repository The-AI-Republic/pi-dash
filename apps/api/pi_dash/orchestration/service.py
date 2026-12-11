# Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.
# DEPRECATED (2026-12-07): the Python/Django backend is deprecated and frozen.
# The active backend is rust-api/. Do not change or build on this file —
# make the change in rust-api/ instead.

"""Orchestration service.

This module owns the decision of *whether* a state transition creates an
``AgentRun``, enforces the single-active-run guardrail, renders the prompt, and
hands the run off to the runner dispatcher. Views and signals call in here —
they must not duplicate this logic.

See `.ai_design/prompt_system/prompt-system-design.md` §6 and §8.
"""

from __future__ import annotations

import logging
from dataclasses import dataclass
from typing import Optional

from django.db import transaction

from pi_dash.core.agent_execution import AgentExecutorKind
from pi_dash.db.models.issue import Issue, IssueComment
from pi_dash.db.models.state import State, StateGroup
from pi_dash.orchestration.agent_phases import (
    PHASES,
    is_ticking_state,
    phase_config_for,
)
from pi_dash.prompting.composer import build_first_turn
from pi_dash.prompting.recipes import RecipeNotFound
from pi_dash.prompting.registry import PromptRegistryError
from pi_dash.prompting.renderer import PromptRenderError
from pi_dash.runner.models import (
    AgentRun,
    AgentRunStatus,
    AUTOMATIC_ISSUE_TRIGGERS,
    AgentRunTrigger,
    Pod,
    Runner,
)

logger = logging.getLogger(__name__)

#: Exceptions from the compose pipeline that should fail the run cleanly rather
#: than crash dispatch: a render failure, or a recipe/registry inconsistency
#: (defense-in-depth — the startup check in ``prompting.apps`` makes the latter
#: unlikely, but a mid-deploy skew must not strand dispatch).
_PROMPT_BUILD_ERRORS = (PromptRenderError, RecipeNotFound, PromptRegistryError)

# Stored on the source run while a cross-project move waits for the source
# runner to acknowledge cancellation. Keeping the handoff intent on the
# locked run makes the terminal callback idempotent without introducing a
# second coordination table.
PROJECT_MOVE_HANDOFF_CONFIG_KEY = "_project_move_handoff"

#: DEPRECATED: retained only for backward compatibility with external
#: importers (tests, integrations). Internal callers must use
#: ``orchestration.agent_phases.is_ticking_state`` /
#: ``phase_config_for``. Remove this constant once no remaining
#: imports of ``DELEGATION_STATE_NAME`` exist.
DELEGATION_STATE_NAME = "In Progress"


@dataclass
class TransitionOutcome:
    """What `handle_issue_state_transition` decided to do."""

    created_run: Optional[AgentRun] = None
    reason: str = ""


@dataclass
class ContinuationOutcome:
    """What ``handle_issue_comment`` decided to do."""

    created_run: Optional[AgentRun] = None
    coalesced_into: Optional[AgentRun] = None
    reason: str = ""


def _active_run_for(issue: Issue, using: Optional[str] = None) -> Optional[AgentRun]:
    manager = AgentRun.objects.using(using) if using else AgentRun.objects
    return (
        manager.filter(work_item=issue)
        .filter(
            status__in=[
                AgentRunStatus.QUEUED,
                AgentRunStatus.ASSIGNED,
                # Waiting in the runner's local worktree queue still counts as
                # active — without it the ticker / state-transition dispatch
                # would create a second concurrent run for the same issue.
                AgentRunStatus.WAITING_FOR_WORKTREE,
                AgentRunStatus.RUNNING,
                AgentRunStatus.CANCEL_REQUESTED,
                AgentRunStatus.AWAITING_APPROVAL,
                AgentRunStatus.AWAITING_REAUTH,
            ]
        )
        .order_by("-created_at")
        .first()
    )


def _latest_prior_run(issue: Issue) -> Optional[AgentRun]:
    return AgentRun.objects.filter(work_item=issue).order_by("-created_at").first()


def parent_for_next_run(issue: Issue, state: Optional[State] = None, *, cross_stage: Optional[bool] = None):
    """``(parent, fresh_session)`` for a run created on ``issue`` *now*.

    ``state`` is the stage the run is for; defaults to ``issue.state`` (the
    transition handler passes ``to_state``, since the instance it is handed
    may still carry the previous state). ``cross_stage`` says whether the
    latest run served a different stage; the handler knows it from the
    transition, other callers derive it from the latest run's stamped
    ``phase_kind``.

    Shared by the transition dispatch, the ticker's queued entries and Run AI
    so every path parents the same way (design §4.4):

    - same stage as the latest run → continue from it;
    - entering a stage whose ``fresh_session_on_entry`` is set (review,
      test) → no parent, fresh session, so the stage prompt is the system
      prompt;
    - a hand-back into In Progress → the implementation run captured on the
      way out (``ticker.resume_parent_run``), never the review / test run
      that sent it back; none captured → fresh session.
    """
    from pi_dash.prompting.recipes import KIND_CODING_TASK

    from pi_dash.orchestration.agent_phases import template_name_for
    from pi_dash.prompting.recipes import kind_for

    latest = _latest_prior_run(issue)
    if latest is None:
        return None, True
    if state is None:
        state = getattr(issue, "state", None)
    cfg = phase_config_for(state)
    if cfg is None:
        return latest, False
    if cross_stage is None:
        latest_kind = getattr(latest, "phase_kind", "") or KIND_CODING_TASK
        cross_stage = latest_kind != kind_for(template_name_for(state))
    if not cross_stage:
        return latest, False
    if cfg.fresh_session_on_entry:
        return None, True
    ticker = getattr(issue, "agent_ticker", None)
    if ticker is not None and ticker.resume_parent_run_id is not None:
        return ticker.resume_parent_run, False
    return None, True


def _phase_kind_for_issue(issue: Issue) -> str:
    """The prompt kind a run created for ``issue`` *now* will render.

    Stamped on ``AgentRun.phase_kind`` so the clock's outcome guard can tell
    whether a finished run still speaks for the issue's current stage
    (``.ai_design/ticking_relevance/design.md`` §7).
    """
    from pi_dash.orchestration.agent_phases import template_name_for
    from pi_dash.prompting.recipes import kind_for

    return kind_for(template_name_for(getattr(issue, "state", None)))


def _work_type_for_issue(issue: Issue) -> str:
    """The effective work type a run created for ``issue`` *now* composes with.

    Stamped on ``AgentRun.work_type`` alongside ``phase_kind`` as audit
    metadata (PDASHOSS01-234); nothing routes on it.
    """
    from pi_dash.prompting.work_types import effective_work_type

    return effective_work_type(issue)


def _is_delegation_trigger(to_state: Optional[State]) -> bool:
    """A state transition triggers a run when ``to_state`` is one of the
    registered ticking states (see ``orchestration.agent_phases.PHASES``).

    Custom workspace state names within a ticking group still do not
    trigger — the registry pins the literal state name per group.
    """
    return is_ticking_state(to_state)


def handle_issue_state_transition(
    issue: Issue,
    from_state: Optional[State],
    to_state: Optional[State],
    actor=None,
    *,
    dispatch_immediate: bool = True,
    moved_by_run: Optional[AgentRun] = None,
    pod_once: bool = False,
) -> TransitionOutcome:
    """React to an issue state change.

    Classifies the move against the ticking bucket (In Progress / In Review
    / In Test — ``.ai_design/ticking_relevance/design.md`` §4.0), sends the
    matching event to the one clock (``scheduling.reconcile``), and creates
    the entry run when the clock says the issue is free:

    - **Enters the bucket** or **moves between rooms**: a *human* move fires
      one free entry run now (or queues it on the clock if a run is
      active); an *agent* move (``moved_by_run`` set — the run patched the
      state from inside itself, design §5.6) queues the entry on the
      clock, where it counts against the pool, or fires nothing when the
      pool is spent.
    - **Leaves the bucket**: the clock goes dormant; the pool is kept.

    ``dispatch_immediate=False`` lets a caller (e.g., the Comment & Run
    flow re-opening a Paused issue) update the clock without firing the
    transition's own entry run — the caller will dispatch its own run.
    """
    from pi_dash.orchestration import scheduling

    from_ticking = is_ticking_state(from_state)
    to_ticking = is_ticking_state(to_state)
    cross_stage = from_ticking and to_ticking and from_state.group != to_state.group

    # Leaving In Progress (to any room): remember the latest implementation
    # run so a later hand-back can parent off the implementation lineage
    # rather than off a review/test run. Read *before* the clock update.
    resume_parent = None
    if cross_stage and from_state.group == StateGroup.STARTED.value:
        resume_parent = _latest_prior_run(issue)

    if from_ticking and not to_ticking:
        scheduling.reconcile(issue, scheduling.TickerEvent.left_bucket())
        return TransitionOutcome(reason="not-a-trigger-state")

    if not _is_delegation_trigger(to_state):
        return TransitionOutcome(reason="not-a-trigger-state")

    if from_ticking:
        event = scheduling.TickerEvent.moved_stage(
            moved_by_run=moved_by_run,
            resume_parent=resume_parent,
            want_run=dispatch_immediate,
            actor=actor,
        )
    else:
        event = scheduling.TickerEvent.entered_bucket(
            moved_by_run=moved_by_run,
            resume_parent=resume_parent,
            want_run=dispatch_immediate,
            actor=actor,
        )
    # Refusal before reconcile (§11.2, §23.3): a person's state move into a
    # ticking state on an unavailable or usage-excluded dedicated runner is
    # refused with nothing queued and the clock untouched. The state change
    # itself stands (the caller already saved it); no run is created and no
    # bounce happens. An agent move (moved_by_run set) is automatic.
    if moved_by_run is None:
        from pi_dash.runner.services.issue_assignment import dedicated_run_refusal

        _refusal_creator = actor or _resolve_fallback_creator(issue)
        refusal, _detail = dedicated_run_refusal(
            issue, human=True, user=_refusal_creator, pod_once=pod_once
        )
        if refusal is not None:
            logger.info(
                "orchestration: skip run creation for issue %s — %s",
                issue.id,
                refusal,
            )
            scheduling._post_dedicated_refusal_comment(issue, code=refusal, actor=_refusal_creator)
            return TransitionOutcome(reason=refusal)
    decision = scheduling.reconcile(issue, event)

    if not dispatch_immediate:
        return TransitionOutcome(reason="dispatch-deferred-to-caller")
    if decision.parked:
        return TransitionOutcome(reason="pool-spent")
    if decision.queued:
        return TransitionOutcome(reason="entry-queued")
    if not decision.dispatch_now:
        return TransitionOutcome(reason=decision.reason or "no-dispatch")

    existing_active = _active_run_for(issue)
    if existing_active is not None:
        # Raced with a run created between reconcile's check and here; the
        # clock is armed, so the next tick covers it.
        logger.info(
            "orchestration: skip run creation for issue %s — active run %s",
            issue.id,
            existing_active.id,
        )
        return TransitionOutcome(reason="active-run-exists")

    # Parent + session shape follow the shared stage rule (``parent_for_next_run``)
    # so a dispatch-now entry and a queued entry are built the same way.
    parent, fresh_session = parent_for_next_run(issue, to_state, cross_stage=cross_stage)

    creator = actor or _resolve_fallback_creator(issue)
    if creator is None:
        logger.warning(
            "orchestration: no creator for issue %s; skipping run creation",
            issue.id,
        )
        return TransitionOutcome(reason="no-creator")

    pod = _resolve_pod_for_issue(issue)
    if pod is None:
        logger.warning(
            "orchestration: no pod available for workspace %s; leaving issue %s unhandled",
            issue.workspace_id,
            issue.id,
        )
        return TransitionOutcome(reason="no-pod-available")

    if pod_once:
        # §23.3: a pod_once state move runs unpinned, for this run only.
        # Authorization (§12.2: creator + current assignees) and the
        # pod-branch preflight mirror the Run AI path; failures create
        # nothing and bounce nothing (the move itself already stands).
        from pi_dash.runner.services.issue_assignment import pod_once_auth_code
        from pi_dash.runner.services.matcher import pod_has_runner_for_issue_principal

        auth = pod_once_auth_code(issue, user=creator)
        if auth is not None:
            return TransitionOutcome(reason=auth)
        if not pod_has_runner_for_issue_principal(
            pod,
            issue,
            getattr(creator, "id", None),
            human=True,
            pod_once=True,
        ):
            return TransitionOutcome(reason=scheduling.RUN_AI_NO_ELIGIBLE_RUNNER_IN_POD)
    elif not scheduling.preflight_eligibility_or_bounce(
        issue,
        run_creator=creator,
        pod=pod,
        triggered_by=AgentRunTrigger.STATE_TRANSITION.value,
    ):
        return TransitionOutcome(reason="no-eligible-runner")

    # A state move takes the dedicated pin (§9.2); pod_once is an explicit
    # option (Run AI retry after a refusal, §23.3) and is never the
    # state-move default.
    outcome = _create_and_dispatch_run(
        issue=issue,
        parent=parent,
        creator=creator,
        pod=pod,
        fresh_session=fresh_session,
        trigger=AgentRunTrigger.STATE_TRANSITION,
        pod_once=pod_once,
    )
    if pod_once and outcome.created_run is not None:
        scheduling._post_pod_once_started_comment(issue, pod=pod, actor=actor or creator)
    return outcome


def _resolve_fallback_creator(issue: Issue):
    """Pick a fallback ``created_by`` for legacy callers that don't pass ``actor``.

    Renamed from ``_resolve_owner``: under the new model the returned user
    becomes ``AgentRun.created_by`` (the access principal), not ``owner``
    (the billable party).

    Prefer the issue's creator; fall back to the project lead. New call sites
    must always pass ``actor`` explicitly; this helper is a back-compat shim.
    """
    if issue.created_by_id:
        return issue.created_by
    project = issue.project
    return project.project_lead or project.default_assignee


def _resolve_pod_for_issue(issue: Issue):
    """Resolve the pod a run for this issue should belong to.

    Priority: ``issue.assigned_pod`` if set and active, else
    ``workspace.default_pod``. Returns ``None`` only when both are gone (a
    pathological state since invariant #13 keeps a default pod alive).
    """
    from pi_dash.runner.models import Pod

    if issue.assigned_pod_id is not None:
        pinned = Pod.objects.filter(pk=issue.assigned_pod_id).first()
        if pinned is not None:
            return pinned
    # Pods are project-scoped — fall back to the issue's project default.
    # An issue without a project (shouldn't exist post-refactor) returns
    # None; callers surface the error rather than dispatch into a
    # workspace-wide pod.
    if issue.project_id is None:
        return None
    return Pod.default_for_project_id(issue.project_id)


#: Issue state groups in which a comment is allowed to wake the agent.
#: Derived from the phase registry — every group that has a registered
#: ticking phase. Backlog/Unstarted are owned by the state-transition
#: trigger; Completed/Cancelled require the user to re-open the issue.
#: See ``.ai_design/create_review_state/design.md`` §7.4.
CONTINUATION_ELIGIBLE_GROUPS = tuple(PHASES.keys())


def handle_issue_comment(comment: IssueComment) -> ContinuationOutcome:
    """React to a comment on an issue. Maybe wake the agent.

    The flow:
    1. Skip if the comment was authored by a bot (the agent's own workpad
       updates would otherwise trigger continuation in a loop).
    2. Skip when the issue's state group disallows continuation (see
       :data:`CONTINUATION_ELIGIBLE_GROUPS`).
    3. Coalesce: if a QUEUED follow-up already exists for the issue,
       leave it alone — the next agent run will read the comment thread
       fresh (via ``pidash comment list``) when it executes, so a duplicate
       run isn't needed to surface the new comment.
    4. Skip if the latest run is itself ``is_active`` (RUNNING / ASSIGNED
       / AWAITING_*). The terminate-side sweep will pick the comment up
       when that run finishes.
    5. Otherwise create R_next, pin it to the prior runner when eligible,
       and trigger drain.
    """
    if comment.actor_id is None:
        logger.info("orchestration.continuation: skip comment=%s reason=no-actor", comment.pk)
        return ContinuationOutcome(reason="no-actor")
    if comment.actor.is_bot:
        logger.info("orchestration.continuation: skip comment=%s reason=bot-comment", comment.pk)
        return ContinuationOutcome(reason="bot-comment")

    issue = comment.issue
    state_group = issue.state.group if issue.state else None
    if state_group not in CONTINUATION_ELIGIBLE_GROUPS:
        logger.info(
            "orchestration.continuation: skip issue=%s reason=state-not-eligible group=%s",
            issue.pk,
            state_group,
        )
        return ContinuationOutcome(reason="state-not-eligible")

    prior = _latest_prior_run(issue)
    if prior is None:
        logger.info("orchestration.continuation: skip issue=%s reason=no-prior-run", issue.pk)
        return ContinuationOutcome(reason="no-prior-run")

    # Coalesce against an already-queued follow-up. The agent reads the
    # comment thread fresh on dispatch, so the queued run will pick up
    # the new comment without needing a separate queued run per comment.
    queued_follow_up = (
        AgentRun.objects.filter(work_item=issue, status=AgentRunStatus.QUEUED).order_by("-created_at").first()
    )
    if queued_follow_up is not None:
        return ContinuationOutcome(coalesced_into=queued_follow_up, reason="coalesced")

    pod = _resolve_pod_for_issue(issue)
    if pod is None:
        logger.warning(
            "orchestration.continuation: no pod for workspace %s; leaving issue %s unhandled",
            issue.workspace_id,
            issue.id,
        )
        return ContinuationOutcome(reason="no-pod-available")

    # A human comment is engagement: one free run (design §5.2). If a run
    # is in flight, the clock queues the follow-up and fires it as soon as
    # the issue is free (design §4.5); otherwise re-time the clock and
    # dispatch now — in one transaction, so a dispatch that produces no run
    # leaves the clock exactly as it was.
    from pi_dash.orchestration import scheduling

    # Refusal before reconcile (§11.2): the comment is saved; the clock is
    # never armed and one system comment explains why no run started.
    from pi_dash.runner.services.issue_assignment import dedicated_run_refusal

    refusal, _detail = dedicated_run_refusal(issue, human=True, user=comment.actor)
    if refusal is not None:
        scheduling._post_dedicated_refusal_comment(issue, code=refusal, actor=comment.actor)
        return ContinuationOutcome(reason=refusal)

    with transaction.atomic():
        if is_ticking_state(issue.state):
            decision = scheduling.reconcile(
                issue,
                scheduling.TickerEvent.human_run_requested(
                    actor=comment.actor, trigger=AgentRunTrigger.COMMENT_AND_RUN.value
                ),
            )
            if decision.queued:
                return ContinuationOutcome(reason="entry-queued")

        # Don't wake while a run is already in flight; the queued entry (or
        # the terminate sweep) handles it.
        if prior.is_active:
            transaction.set_rollback(True)
            return ContinuationOutcome(reason="prior-run-active")

        outcome = _create_continuation_run(
            issue=issue,
            parent=prior,
            creator=comment.actor,
            pod=pod,
            trigger=AgentRunTrigger.COMMENT_AND_RUN,
            # Comment & Run takes the dedicated pin (§9.2); pod_once is an
            # explicit request option (§23.3), never the default.
            pod_once=False,
        )
        if outcome.created_run is None:
            transaction.set_rollback(True)
        return outcome


def _create_continuation_run(
    *, issue: Issue, parent: AgentRun, creator, pod, trigger: str, pod_once: bool = False
) -> ContinuationOutcome:
    """Create R_next as a follow-up to ``parent`` with optional pin.

    "Continuation" is a historical name. The new run renders a self-sufficient
    full prompt and starts a fresh agent session — it does not resume the
    parent's session. ``parent`` is retained for lineage / pin selection only.
    See ``.ai_design/ticking_optimization/design.md``.

    ``pod_once`` (§23.3) deliberately bypasses the issue's dedicated
    runner for this one run. Set only on an explicit ``pin: "pod_once"``
    request; the tick never passes it.
    """
    from pi_dash.cloud_agent.creation import dispatch_after_commit, execution_fields, lock_cloud_creation_capacity
    from pi_dash.runner.services.issue_assignment import resolve_run_pin

    # §23.3: a pod_once run starts a fresh session — the parent's thread
    # is cleared so whichever runner takes it has no resume hint.
    if pod_once and parent is not None and parent.thread_id:
        parent.thread_id = ""
        parent.save(update_fields=["thread_id"])
    pinned_runner, pin_kind = resolve_run_pin(
        issue, parent=parent, pod=pod, fresh_session=False,
        creator=creator, trigger=trigger, pod_once=pod_once,
    )
    try:
        execution = execution_fields(
            project=issue.project,
            run_kind="issue",
            has_issue=True,
            requested=issue.agent_executor,
            actor=creator,
            automatic=trigger in AUTOMATIC_ISSUE_TRIGGERS,
        )
    except (ValueError, RuntimeError) as exc:
        logger.warning("orchestration.continuation: executor unavailable: %s", exc)
        return ContinuationOutcome(reason=str(exc))
    admission_error = execution.pop("_cloud_admission_error", None)
    pinned_runner = execution.pop("pinned_runner", pinned_runner)

    with transaction.atomic():
        admission_error = (
            lock_cloud_creation_capacity(
                project=issue.project,
                executor_kind=execution["executor_kind"],
                automatic=trigger in AUTOMATIC_ISSUE_TRIGGERS,
            )
            or admission_error
        )
        run = AgentRun.objects.create(
            workspace=issue.workspace,
            created_by=creator,
            pod=pod,
            work_item=issue,
            parent_run=parent,
            pinned_runner=pinned_runner,
            pin_kind=pin_kind,
            status=AgentRunStatus.QUEUED,
            trigger=trigger,
            phase_kind=_phase_kind_for_issue(issue),
            work_type=_work_type_for_issue(issue),
            prompt="",
            run_config={
                "repo_url": (issue.project.repo_url or None),
                "repo_ref": (issue.project.base_branch or None),
                "git_work_branch": (issue.git_work_branch or None),
            },
            **execution,
        )
        if admission_error:
            from pi_dash.runner.services.agent_run_finalization import finalize_agent_run

            finalize_agent_run(
                run.id,
                AgentRunStatus.FAILED,
                updates={"error_code": admission_error["code"], "error": admission_error["detail"]},
            )
            run.refresh_from_db()
            return ContinuationOutcome(created_run=run, reason=admission_error["code"])
        try:
            run.prompt = build_first_turn(issue, run)
        except _PROMPT_BUILD_ERRORS as exc:
            from pi_dash.runner.services.agent_run_finalization import finalize_agent_run

            finalize_agent_run(
                run.id,
                AgentRunStatus.FAILED,
                updates={"error_code": "prompt_build_failed", "error": f"prompt build failed: {exc}"},
            )
            run.refresh_from_db()
            logger.exception(
                "orchestration.continuation: prompt render failed for issue %s",
                issue.id,
            )
            return ContinuationOutcome(created_run=run, reason="render-failed")
        run.save(update_fields=["prompt", "prompt_manifest"])
        # §9.4: a run created for an offline/paused dedicated runner posts
        # one waiting comment. Human immediate runs never reach here while
        # unavailable (refused at creation); this covers ticks and held
        # entries (§11.2), which create and wait as automatic runs do.
        from pi_dash.runner.services.issue_assignment import (
            runner_is_offline,
            runner_paused_reason,
        )

        if (
            pin_kind == "dedicated"
            and pinned_runner is not None
            and (runner_paused_reason(pinned_runner) is not None or runner_is_offline(pinned_runner))
        ):
            from pi_dash.orchestration import scheduling as _scheduling

            _scheduling._post_dedicated_waiting_comment(issue, run=run, runner=pinned_runner)
        dispatch_after_commit(run.id)

    return ContinuationOutcome(created_run=run, reason="created")


def _pinned_runner_for(
    parent: AgentRun, target_pod: Optional[Pod] = None, *, creator, trigger, issue
) -> Optional[Runner]:
    """Return the runner to pin a follow-up to, or None.

    Locality pin only — the parent's runner while it takes pod work now
    (repo locality: that runner already has the issue's branch checked
    out). A runner that is offline, heartbeat-stale or paused is not
    eligible: only the pinned runner may take a pinned run, so pinning to
    a runner that is gone would park the run in QUEUED. A BUSY runner is
    alive and stays eligible; the pinned run waits for it. A built-in
    engine gets a locality pin only while it is a ``pod_member`` and its
    machine's engine is not paused.

    Dedicated resolution lives in
    :func:`pi_dash.runner.services.issue_assignment.resolve_run_pin`;
    this helper is its locality arm, kept under its old name for
    back-compat (``test_engine_dispatch`` imports it).
    """
    from pi_dash.runner.services.issue_assignment import locality_runner_for

    return locality_runner_for(parent, target_pod, creator=creator, trigger=trigger, issue=issue)


def _run_config_for_issue(issue: Issue, *, base: Optional[dict] = None) -> dict:
    """Return a run snapshot refreshed for ``issue``'s current project.

    Model/approval overrides survive a project handoff, while every
    project-derived repository field is replaced and the private handoff
    marker is stripped before the payload reaches a runner.
    """
    config = dict(base or {})
    config.pop(PROJECT_MOVE_HANDOFF_CONFIG_KEY, None)
    config.update(
        {
            "repo_url": (issue.project.repo_url or None),
            "repo_ref": (issue.project.base_branch or None),
            "git_work_branch": (issue.git_work_branch or None),
        }
    )
    return config


def _create_project_move_handoff_run(*, issue: Issue, parent: AgentRun, pod: Pod) -> AgentRun:
    """Create a fresh target-project run after the source run has stopped.

    The source run remains the lineage parent for audit/history only. Runner
    affinity is deliberately cleared because a source-pod runner can never
    consume a target-pod run. A managed pin selected for the destination is
    preserved. The replacement goes through the executor seam
    so a cloud-executor target project gets a dispatchable cloud run rather
    than a local row no runner will ever consume.
    """
    from pi_dash.cloud_agent.creation import dispatch_after_commit, execution_fields
    from pi_dash.runner.services.agent_run_finalization import finalize_agent_run

    try:
        execution = execution_fields(
            project=issue.project,
            run_kind="issue",
            has_issue=True,
            requested=issue.agent_executor,
            actor=parent.created_by,
            automatic=True,
        )
    except (ValueError, RuntimeError) as exc:
        # The target project's executor cannot accept this creator (e.g. a
        # cloud project whose principal has no LLM config). Fall back to a
        # local-runner row so the handoff still lands somewhere visible.
        logger.warning("orchestration.project_move_handoff: executor unavailable: %s", exc)
        execution = {"executor_kind": AgentExecutorKind.LOCAL_RUNNER, "tool_plan": {}}
    admission_error = execution.pop("_cloud_admission_error", None)
    pinned_runner = execution.pop("pinned_runner", None)

    with transaction.atomic():
        existing = _active_run_for(issue)
        if existing is not None:
            return existing
        run = AgentRun.objects.create(
            workspace=issue.workspace,
            created_by=parent.created_by,
            pod=pod,
            work_item=issue,
            parent_run=parent,
            pinned_runner=pinned_runner,
            status=AgentRunStatus.QUEUED,
            trigger=parent.trigger,
            prompt="",
            work_type=_work_type_for_issue(issue),
            run_config=_run_config_for_issue(issue, base=parent.run_config),
            **execution,
        )
        if admission_error:
            finalize_agent_run(
                run.id,
                AgentRunStatus.FAILED,
                updates={"error_code": admission_error["code"], "error": admission_error["detail"]},
            )
            run.refresh_from_db()
            return run
        try:
            run.prompt = build_first_turn(issue, run)
        except _PROMPT_BUILD_ERRORS as exc:
            finalize_agent_run(
                run.id,
                AgentRunStatus.FAILED,
                updates={"error_code": "prompt_build_failed", "error": f"prompt build failed: {exc}"},
            )
            run.refresh_from_db()
            logger.exception(
                "orchestration.project_move_handoff: prompt render failed for issue %s",
                issue.id,
            )
            return run
        run.save(update_fields=["prompt", "prompt_manifest"])
        dispatch_after_commit(run.id)
    return run


def complete_project_move_handoff(run_id) -> Optional[AgentRun]:
    """Create the target-project replacement for a stopped source run.

    Called after a runner terminal acknowledgement (or after the heartbeat
    reconciler proves the runner no longer owns the run). The source row and
    issue row are locked so duplicate lifecycle deliveries cannot create two
    replacements.
    """
    with transaction.atomic():
        # Issue moves lock issue → run. Use the same order here so a second
        # project move racing the cancellation acknowledgement cannot
        # deadlock this callback.
        work_item_id = AgentRun.objects.filter(pk=run_id).values_list("work_item_id", flat=True).first()
        if work_item_id is None:
            return None

        issue = (
            Issue.all_objects.select_for_update(of=("self",))
            .select_related("project", "workspace", "state", "assigned_pod")
            .filter(pk=work_item_id)
            .first()
        )
        if issue is None:
            return None

        source = AgentRun.objects.select_for_update(of=("self",)).select_related("created_by").filter(pk=run_id).first()
        if source is None or not source.is_terminal:
            return None

        config = dict(source.run_config or {})
        marker = dict(config.get(PROJECT_MOVE_HANDOFF_CONFIG_KEY) or {})
        if not marker:
            return None

        replacement_id = marker.get("replacement_run_id")
        if replacement_id:
            return AgentRun.objects.filter(pk=replacement_id).first()

        target_project_id = marker.get("target_project_id")
        if target_project_id and str(issue.project_id) != str(target_project_id):
            marker["suppressed"] = "issue_moved_again"
            config[PROJECT_MOVE_HANDOFF_CONFIG_KEY] = marker
            source.run_config = config
            source.save(update_fields=["run_config"])
            return None

        active = _active_run_for(issue)
        if active is not None:
            # A concurrent explicit Run AI may have won the narrow window
            # between terminal commit and this callback. Treat that row as the
            # replacement rather than violating the one-active-run invariant.
            marker["replacement_run_id"] = str(active.id)
            config[PROJECT_MOVE_HANDOFF_CONFIG_KEY] = marker
            source.run_config = config
            source.save(update_fields=["run_config"])
            return active

        target_pod_id = marker.get("target_pod_id")
        pod = None
        if target_pod_id:
            pod = Pod.objects.filter(pk=target_pod_id, project_id=issue.project_id).first()
        if pod is None:
            pod = Pod.default_for_project_id(issue.project_id)
        if pod is None:
            logger.error(
                "orchestration.project_move_handoff: no target pod for issue %s",
                issue.id,
            )
            return None

        replacement = _create_project_move_handoff_run(
            issue=issue,
            parent=source,
            pod=pod,
        )
        marker["replacement_run_id"] = str(replacement.id)
        config[PROJECT_MOVE_HANDOFF_CONFIG_KEY] = marker
        source.run_config = config
        source.save(update_fields=["run_config"])
        return replacement


def _create_and_dispatch_run(
    *,
    issue: Issue,
    parent: Optional[AgentRun],
    creator,
    pod,
    fresh_session: bool = False,
    trigger: str = AgentRunTrigger.STATE_TRANSITION,
    pod_once: bool = False,
) -> TransitionOutcome:
    """Create a fresh ``AgentRun`` and dispatch it.

    ``fresh_session=True`` clears ``parent_run`` so the new phase's
    template body lands as the system prompt of a brand-new agent
    session (rather than as a user-turn message on a resumed prior
    session). Used by cross-phase entry into a phase whose
    ``fresh_session_on_entry`` is True. The dedicated pin survives a
    fresh session (§9.2); only the locality pin is dropped with it.

    ``pod_once`` (§23.3) deliberately bypasses the issue's dedicated
    runner for this one run. Set only on an explicit ``pin: "pod_once"``
    request; the tick never passes it.
    """
    from pi_dash.cloud_agent.creation import dispatch_after_commit, execution_fields, lock_cloud_creation_capacity
    from pi_dash.runner.services.issue_assignment import resolve_run_pin

    try:
        execution = execution_fields(
            project=issue.project,
            run_kind="issue",
            has_issue=True,
            requested=issue.agent_executor,
            actor=creator,
            automatic=trigger in AUTOMATIC_ISSUE_TRIGGERS,
        )
    except (ValueError, RuntimeError) as exc:
        logger.warning("orchestration: executor unavailable: %s", exc)
        return TransitionOutcome(reason=str(exc))
    admission_error = execution.pop("_cloud_admission_error", None)

    with transaction.atomic():
        admission_error = (
            lock_cloud_creation_capacity(
                project=issue.project,
                executor_kind=execution["executor_kind"],
                automatic=trigger in AUTOMATIC_ISSUE_TRIGGERS,
            )
            or admission_error
        )
        effective_parent = None if fresh_session else parent
        # Dedicated pin survives a fresh session (§9.2); locality does not.
        # ``resolve_run_pin`` handles both, including the pod_once bypass.
        pinned_runner, pin_kind = resolve_run_pin(
            issue,
            parent=effective_parent,
            pod=pod,
            fresh_session=fresh_session,
            creator=creator,
            trigger=trigger,
            pod_once=pod_once,
        )
        pinned_runner = execution.pop("pinned_runner", pinned_runner)
        run = AgentRun.objects.create(
            workspace=issue.workspace,
            created_by=creator,
            pod=pod,
            work_item=issue,
            parent_run=effective_parent,
            pinned_runner=pinned_runner,
            pin_kind=pin_kind,
            status=AgentRunStatus.QUEUED,
            trigger=trigger,
            phase_kind=_phase_kind_for_issue(issue),
            work_type=_work_type_for_issue(issue),
            prompt="",  # populated below before dispatch
            run_config=_run_config_for_issue(issue),
            **execution,
            # owner stays NULL until assignment captures runner.owner.
        )
        if admission_error:
            from pi_dash.runner.services.agent_run_finalization import finalize_agent_run

            finalize_agent_run(
                run.id,
                AgentRunStatus.FAILED,
                updates={"error_code": admission_error["code"], "error": admission_error["detail"]},
            )
            run.refresh_from_db()
            return TransitionOutcome(created_run=run, reason=admission_error["code"])
        try:
            run.prompt = build_first_turn(issue, run)
        except _PROMPT_BUILD_ERRORS as exc:
            from pi_dash.runner.services.agent_run_finalization import finalize_agent_run

            finalize_agent_run(
                run.id,
                AgentRunStatus.FAILED,
                updates={"error_code": "prompt_build_failed", "error": f"prompt build failed: {exc}"},
            )
            run.refresh_from_db()
            logger.exception("orchestration: prompt render failed for issue %s", issue.id)
            return TransitionOutcome(created_run=run, reason="render-failed")

        # §23.3: pod_once starts a fresh session — clear the parent thread.
        if pod_once and effective_parent is not None and effective_parent.thread_id:
            effective_parent.thread_id = ""
            effective_parent.save(update_fields=["thread_id"])
        run.save(update_fields=["prompt", "prompt_manifest"])
        # §9.4: a run created for an offline/paused dedicated runner posts
        # one waiting comment (see _create_continuation_run note).
        from pi_dash.runner.services.issue_assignment import (
            runner_is_offline,
            runner_paused_reason,
        )

        if (
            pin_kind == "dedicated"
            and pinned_runner is not None
            and (runner_paused_reason(pinned_runner) is not None or runner_is_offline(pinned_runner))
        ):
            from pi_dash.orchestration import scheduling as _scheduling

            _scheduling._post_dedicated_waiting_comment(issue, run=run, runner=pinned_runner)
        # Drain the pod's queue after the run row has landed. drain_pod is
        # idempotent and uses select_for_update(skip_locked=True), so it's
        # safe to run unconditionally.
        dispatch_after_commit(run.id)

    return TransitionOutcome(created_run=run, reason="created")


# ----------------------------------------------------------------------
# Project-scoped scheduler dispatch
#
# Schedulers are project-bound, not issue-bound. The existing
# ``_create_continuation_run`` and ``_create_and_dispatch_run`` paths both
# require an Issue (as ``work_item``), a project repo, and an issue-derived
# pod — none of which apply to a scheduler tick. This is the parallel path
# for ``SchedulerBinding``-driven runs.
#
# See ``.ai_design/project_scheduler/design.md`` §6.3.
# ----------------------------------------------------------------------


def dispatch_scheduler_run(
    binding,
) -> tuple[Optional[AgentRun], Optional[str]]:
    """Create a fresh ``AgentRun`` for one scheduler-binding tick.

    The run is project-scoped: ``work_item=None``, ``parent_run=None``,
    ``scheduler_binding=binding``. Repo / workspace selection is the
    runner's problem (the dispatcher does not populate ``run_config``
    with repo URL / ref).

    The prompt is **composed here** (create-run-then-compose, mirroring the
    issue path) because the scheduler context needs ``run.id`` — the run must
    exist before composition. A render failure marks the created run FAILED and
    still returns ``(run, None)``: the binding's ``last_run`` points at the
    failed run (visible via ``last_run.status``), and ``binding.last_error``
    keeps its "never produced a run" semantic for the short-circuit cases only
    (no pod / no creator), which still return ``(None, reason)``.

    See design §5.3.
    """
    from pi_dash.prompting.composer import build_scheduler_turn
    from pi_dash.cloud_agent.creation import dispatch_after_commit, execution_fields, lock_cloud_creation_capacity

    # Pod resolution (late bound): prefer the binding's explicit pod override,
    # but only when it is still active and belongs to this project — a pod can
    # be soft-deleted (deleted_at set, FK intact) or, defensively, drift out of
    # the project. In any of those cases fall back to the project default so a
    # stale override never silently dispatches into the wrong/dead pod.
    pod = None
    if binding.pod_id is not None:
        pod = Pod.objects.filter(
            pk=binding.pod_id,
            deleted_at__isnull=True,
            project_id=binding.project_id,
        ).first()
    if pod is None:
        pod = Pod.default_for_project_id(binding.project_id)
    if pod is None:
        logger.warning(
            "scheduler.dispatch: skip binding=%s reason=no-default-pod project=%s",
            binding.pk,
            binding.project_id,
        )
        return None, f"no default pod for project {binding.project_id}"

    creator = binding.actor
    if binding.project.default_agent_executor == AgentExecutorKind.CLOUD_AGENT:
        from pi_dash.core.agent_execution import user_has_llm_config
        from pi_dash.core.permissions import ROLE_ADMIN, ROLE_GUEST, ROLE_MEMBER, check_project_role

        # Cloud runs execute against the creator's BYOK LLM config, so the
        # execution principal must also have a usable provider key.
        creator = next(
            (
                candidate
                for candidate in (binding.actor, binding.project.project_lead)
                if candidate
                and candidate.is_active
                and not candidate.is_bot
                and check_project_role(
                    candidate,
                    binding.workspace.slug,
                    binding.project_id,
                    [ROLE_ADMIN, ROLE_MEMBER, ROLE_GUEST],
                )
                and user_has_llm_config(candidate)
            ),
            None,
        )
        creator_valid = creator is not None
    else:
        if creator is None:
            from pi_dash.orchestration.workpad import get_agent_system_user

            creator = get_agent_system_user()
        creator_valid = creator is not None
    if not creator_valid:
        logger.warning("scheduler.dispatch: skip binding=%s reason=no-creator", binding.pk)
        return None, "no current human execution principal"

    try:
        execution = execution_fields(
            project=binding.project,
            run_kind="scheduler",
            has_issue=False,
            actor=creator,
            automatic=True,
        )
    except (ValueError, RuntimeError) as exc:
        return None, str(exc)
    admission_error = execution.pop("_cloud_admission_error", None)

    if execution["executor_kind"] == AgentExecutorKind.CLOUD_AGENT and binding.outcome_mode != "create_issue":
        # Permanent misconfiguration — refuse BEFORE creating a run so a
        # broken binding writes last_error once instead of minting a FAILED
        # AgentRun on every scheduler firing.
        return None, "Cloud Agent scheduler runs support only the create_issue outcome mode"

    with transaction.atomic():
        admission_error = (
            lock_cloud_creation_capacity(
                project=binding.project,
                executor_kind=execution["executor_kind"],
                automatic=True,
            )
            or admission_error
        )
        run = AgentRun.objects.create(
            workspace_id=binding.workspace_id,
            created_by=creator,
            pod=pod,
            work_item=None,
            scheduler_binding=binding,
            parent_run=None,
            status=AgentRunStatus.QUEUED,
            trigger=AgentRunTrigger.SCHEDULER,
            prompt="",
            run_config={},
            **execution,
        )
        if admission_error:
            from pi_dash.runner.services.agent_run_finalization import finalize_agent_run

            finalize_agent_run(
                run.id,
                AgentRunStatus.FAILED,
                updates={"error_code": admission_error["code"], "error": admission_error["detail"]},
            )
            run.refresh_from_db()
            return run, None
        try:
            run.prompt = build_scheduler_turn(binding, run)
        except _PROMPT_BUILD_ERRORS as exc:
            from pi_dash.runner.services.agent_run_finalization import finalize_agent_run

            finalize_agent_run(
                run.id,
                AgentRunStatus.FAILED,
                updates={"error_code": "prompt_build_failed", "error": f"prompt build failed: {exc}"},
            )
            run.refresh_from_db()
            logger.exception("scheduler.dispatch: prompt render failed for binding %s", binding.pk)
            # A render failure DID produce a run — return it (not a
            # short-circuit None) so the Beat loop records it as last_run
            # and does not write binding.last_error. See design §5.3.
            return run, None
        run.save(update_fields=["prompt", "prompt_manifest"])
        dispatch_after_commit(run.id)

    logger.info(
        "scheduler.dispatch: created run=%s binding=%s pod=%s",
        run.pk,
        binding.pk,
        pod.pk,
    )
    return run, None

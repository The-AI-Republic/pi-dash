# Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.
# DEPRECATED (2026-12-07): the Python/Django backend is deprecated and frozen.
# The active backend is rust-api/. Do not change or build on this file —
# make the change in rust-api/ instead.

"""Shared cloud-side handlers for runner→cloud run-lifecycle frames.

Extracted from the legacy ``RunnerConsumer`` so the new HTTP endpoints
(``run_endpoints.py``) can reuse the same orchestration: pause →
IssueComment + deferred-pause + drain re-fire; ``resume_unavailable``
fail → re-queue + pin-drop + parent thread_id clear + drain.

These two paths carry side-effects beyond a status update; without
them the agent's question-for-human never reaches the user thread and
runs that miss their session on disk fail-stop instead of recovering.
"""

from __future__ import annotations

import logging
from typing import Any, Dict, Optional
from uuid import UUID

from django.db import transaction
from django.utils import timezone

from pi_dash.runner.diagnostics import enrich_run_error
from pi_dash.runner.models import (
    AgentRun,
    AgentRunStatus,
    RefusalCategory,
    Runner,
    RunnerLiveState,
    RunnerStatus,
)
from pi_dash.runner.services.usage import merge_usage

logger = logging.getLogger(__name__)

TERMINAL_RUN_STATUSES = (
    AgentRunStatus.COMPLETED,
    AgentRunStatus.FAILED,
    AgentRunStatus.CANCELLED,
    AgentRunStatus.BLOCKED,
    AgentRunStatus.REFUSED,
)

_VALID_REFUSAL_CATEGORIES = frozenset(c.value for c in RefusalCategory)


def _has_project_move_handoff(run: AgentRun) -> bool:
    from pi_dash.orchestration.service import PROJECT_MOVE_HANDOFF_CONFIG_KEY

    return bool((run.run_config or {}).get(PROJECT_MOVE_HANDOFF_CONFIG_KEY))


def _normalize_model(raw: Any) -> str:
    return str(raw or "").strip()[:128]


def _normalize_refusal_category(raw: Any) -> str:
    """Map a runner-reported category to a known value, defaulting to
    ``UNKNOWN`` for anything unrecognized or empty."""
    value = str(raw or "").strip().lower()
    return value if value in _VALID_REFUSAL_CATEGORIES else RefusalCategory.UNKNOWN.value


def _payload_usage(payload: Any) -> Any:
    if isinstance(payload, dict):
        return payload.get("usage")
    return None


def _matching_live_state(runner: Runner, run_id: UUID | str) -> Optional[RunnerLiveState]:
    return RunnerLiveState.objects.filter(
        runner=runner,
        observed_run_id=run_id,
    ).first()


def _usage_updates(
    state: Optional[RunnerLiveState],
    *,
    payload_usage: Any = None,
    tokens: Any = None,
) -> Dict[str, Any]:
    """``AgentRun`` updates for the run's token usage and model.

    Three sources, fresher winning per counter: the live-state snapshot
    (the only record for a run that crashed without reporting), the done
    payload's ``usage`` (Claude reports its final usage there), and the
    terminal frame's ``tokens``. ``usage`` is only written when at least
    one source reported something, so an unreported run keeps ``{}``.
    """
    updates: Dict[str, Any] = {}
    usage = merge_usage(state.usage if state is not None else None, payload_usage, tokens)
    if usage:
        updates["usage"] = usage
    if state is not None and state.llm_model:
        updates["llm_model"] = state.llm_model[:128]
    return updates


def _apply_post_run_orchestration(run: AgentRun) -> None:
    """Run the ticker side-effects that follow a paused or terminal run.

    Called from both ``apply_run_paused`` (PAUSED_AWAITING_INPUT) and
    ``finalize_run_terminal`` (COMPLETED / FAILED / CANCELLED), hence
    "post-run" rather than "terminal" — paused runs are not terminal
    but still need the same hooks.

    Order matters: the run's outcome (``RUN_ENDED`` → ``reconcile``) must
    be applied before the deferred pause so that hook sees the latest
    disarm reason. Both are idempotent: ``reconcile`` ignores a run whose
    stage the issue has already left (design §7 guard), and the CAP_HIT
    gate inside ``maybe_apply_deferred_pause`` skips stop-signal stops.

    Each side-effect is wrapped in its own try/except so a failure in one
    does not block the other or the surrounding drain.
    """
    from pi_dash.orchestration.scheduling import (
        maybe_apply_deferred_pause,
        maybe_disarm_on_terminal_signal,
    )

    try:
        maybe_disarm_on_terminal_signal(run)
    except Exception:
        logger.exception("orchestration.error: run-ended reconcile failed for run %s", run.pk)
    try:
        maybe_apply_deferred_pause(run)
    except Exception:
        logger.exception("orchestration.error: deferred-pause failed for run %s", run.pk)
    # A queued entry run (design §4.5) is due *now*; don't make it wait for
    # the scanner's next pass.
    try:
        _fire_pending_entry(run)
    except Exception:
        logger.exception("orchestration.error: pending-entry fire failed for run %s", run.pk)


def _fire_pending_entry(run: AgentRun) -> None:
    """Sub-minute pickup for an entry run the clock is holding (design §4.5)."""
    if run.work_item_id is None:
        return
    from pi_dash.bgtasks.agent_ticker import fire_tick
    from pi_dash.db.models.issue_agent_ticker import IssueAgentTicker

    ticker_id = (
        IssueAgentTicker.objects.filter(issue_id=run.work_item_id, enabled=True, pending_entry=True)
        .values_list("id", flat=True)
        .first()
    )
    if ticker_id is None:
        return
    transaction.on_commit(lambda: fire_tick.delay(str(ticker_id)))


def apply_run_paused(
    runner: Runner,
    run_id: UUID | str,
    payload: Dict[str, Any],
    *,
    tokens: Any = None,
    model: Any = None,
) -> None:
    """Mark run paused, post the agent's question to the issue thread,
    apply deferred-pause workspace transitions, and re-fire drain.

    See legacy ``RunnerConsumer._handle_run_paused``.
    """
    live_state = _matching_live_state(runner, run_id)
    usage_updates = _usage_updates(live_state, payload_usage=_payload_usage(payload), tokens=tokens)
    model_value = _normalize_model(model)
    if model_value:
        usage_updates["llm_model"] = model_value

    from pi_dash.runner.services.agent_run_finalization import merge_done_payload

    with transaction.atomic():
        pausing = (
            AgentRun.objects.select_for_update()
            .filter(id=run_id, runner=runner)
            .exclude(status__in=TERMINAL_RUN_STATUSES)
            .exclude(status=AgentRunStatus.CANCEL_REQUESTED)
            .first()
        )
        if pausing is None:
            return
        # Keep a ``pidash run yield`` the agent already made; the pause
        # payload carries the question, not the stage outcome.
        AgentRun.objects.filter(pk=pausing.pk).update(
            status=AgentRunStatus.PAUSED_AWAITING_INPUT,
            done_payload=merge_done_payload(pausing.done_payload, payload),
            **usage_updates,
        )
    try:
        run = AgentRun.objects.select_related("work_item").get(id=run_id)
    except AgentRun.DoesNotExist:
        return

    if run.work_item_id is not None:
        from django.utils.html import format_html

        from pi_dash.db.models.issue import IssueComment
        from pi_dash.orchestration.workpad import get_agent_system_user

        question = (payload.get("autonomy") or {}).get("question_for_human")
        summary = payload.get("summary")
        body_parts: list[str] = []
        if question:
            body_parts.append(
                format_html(
                    "<p><strong>Agent paused — question:</strong></p><p>{}</p>",
                    question,
                )
            )
        if summary:
            body_parts.append(format_html("<p><em>Summary so far:</em> {}</p>", summary))
        if body_parts:
            IssueComment.objects.create(
                issue=run.work_item,
                project=run.work_item.project,
                workspace=run.work_item.workspace,
                actor=get_agent_system_user(),
                comment_html="".join(body_parts),
            )

    from pi_dash.runner.services.matcher import drain_for_runner_by_id

    def _pause_and_drain(rid=run_id, runner_id=runner.id):
        paused = (
            AgentRun.objects.select_related(
                "work_item",
                "work_item__state",
                "work_item__project",
            )
            .filter(pk=rid)
            .first()
        )
        if paused is not None:
            _apply_post_run_orchestration(paused)
        drain_for_runner_by_id(runner_id)

    transaction.on_commit(_pause_and_drain)


def apply_run_resume_unavailable(
    runner: Runner,
    run_id: UUID | str,
    *,
    locked_run: Optional[AgentRun] = None,
) -> None:
    """Re-queue a run whose pinned session disappeared.

    Drops the runner / assigned_at and clears the parent's
    ``thread_id`` so the next dispatch builds a fresh-session Assign.
    See legacy ``RunnerConsumer._handle_resume_unavailable``.

    For a ``dedicated`` pin the pin and the kind are kept: the run is
    the issue's, and the issue still names the runner (§9.3). For a
    ``locality`` pin the pin is dropped, as before.

    Must be called inside ``transaction.atomic()`` because the fallback
    lookup takes a row lock.
    """
    run = locked_run
    if run is None:
        run = (
            AgentRun.objects.select_for_update()
            .filter(id=run_id, runner=runner)
            .exclude(status__in=TERMINAL_RUN_STATUSES)
            .first()
        )
    if run is None:
        return
    from pi_dash.runner.models import PinKind

    run.status = AgentRunStatus.QUEUED
    run.runner = None
    if run.pin_kind != PinKind.DEDICATED:
        run.pinned_runner = None
    run.assigned_at = None
    if run.parent_run is not None and run.parent_run.thread_id:
        run.parent_run.thread_id = ""
        run.parent_run.save(update_fields=["thread_id"])
    if run.pin_kind == PinKind.DEDICATED:
        run.save(update_fields=["status", "runner", "assigned_at"])
    else:
        run.save(
            update_fields=[
                "status",
                "runner",
                "pinned_runner",
                "assigned_at",
            ]
        )

    from pi_dash.runner.services.matcher import drain_pod_by_id

    if run.pod_id is not None:
        transaction.on_commit(lambda pid=run.pod_id: drain_pod_by_id(pid))


def apply_assign_rejected_busy(
    runner: Runner,
    run_id: UUID | str,
    *,
    locked_run: Optional[AgentRun] = None,
) -> None:
    """Re-queue an Assign the runner NACKed because it is still busy.

    The matcher frees a runner the moment its previous run goes terminal in
    the database — but the local agent may still be winding down (most
    commonly after a user cancel). The next Assign then lands on a runner
    that cannot take it; the runner reports ``reason=assign_rejected_busy``
    instead of silently dropping it, because a dropped Assign leaves the run
    ASSIGNED forever ("busy" in the UI with nothing running).

    Same row reset as :func:`apply_run_resume_unavailable` (it owns the
    re-queue semantics), plus the runner is flipped to BUSY first so the
    post-commit pod drain can't instantly re-assign the run to the very
    runner that just rejected it. The runner's next poll self-corrects its
    status from the reported state.

    Must be called inside ``transaction.atomic()``.
    """
    Runner.objects.filter(pk=runner.pk).update(status=RunnerStatus.BUSY)
    apply_run_resume_unavailable(runner, run_id, locked_run=locked_run)


def apply_agent_auth_missing(
    runner: Runner,
    run_id: UUID | str,
    *,
    locked_run: Optional[AgentRun] = None,
    detail: str = "",
) -> None:
    """Re-queue an Assign the runner NACKed because agent credentials are missing.

    The runner reports ``reason=agent_auth_missing`` before ``Accept`` when
    the agent's credentials are missing (for Muse: neither ``META_API_KEY``
    nor a non-empty ``~/.config/muse/auth.json``; for Claude: no
    ``ANTHROPIC_API_KEY`` nor saved login, etc.), so the agent never starts
    and the run does not burn the issue's tick budget. Same DB effect as
    :func:`apply_assign_rejected_busy` (BUSY flip + requeue) so the pod drain
    cannot instantly re-assign it to the same credential-less runner, but
    with a distinct wire name for telemetry. Also posts the failure comment
    with agent/runner/machine/fix so a credential-less pod is not silent.

    Must be called inside ``transaction.atomic()``.
    """
    Runner.objects.filter(pk=runner.pk).update(status=RunnerStatus.BUSY)
    apply_run_resume_unavailable(runner, run_id, locked_run=locked_run)
    if detail:
        _post_failure_comment(run_id, detail)


# Detail-string prefixes for failures that aren't actionable by the user
# (the runner restarted, the cloud watchdog reaped a stalled cluster of
# runs, etc.). These get a DB row update and nothing else — surfacing a
# `Run failed: daemon shutdown requested` on the issue thread is noise,
# not signal. The next continuation will pick the work back up.
#
# Strings are intentionally compared as prefixes so the runner / cloud
# can append context (timestamps, run ids) without breaking the guard.
# The stored ``failure_reason`` is the primary route now (a free-retry
# failure is suppressed the same way); the prefixes stay as a fallback for
# rows the taxonomy cannot see (and to keep the stall reaper quiet).
_INFRA_FAILURE_DETAIL_PREFIXES = (
    "daemon shutdown requested",
    "agent stalled: no events for >",
)


def _post_failure_comment(run_id: UUID | str, error_detail: str) -> None:
    """Post a single IssueComment from the agent system user describing
    why a run failed. Mirrors the shape of ``apply_run_paused``'s comment
    creation so the issue activity feed is the one place a user has to
    look to understand what happened.

    Conservative wording — we surface the runner's classification + any
    detail it sent (last command, stderr tail) rather than asserting a
    root cause we can't prove from telemetry alone. Hidden behind the
    public ``finalize_run_terminal`` entry-point so callers don't have
    to opt in.

    Suppressed for known infrastructure-flavored failures (daemon
    restart, cloud-side stall reconciler) — see
    ``_INFRA_FAILURE_DETAIL_PREFIXES``. The DB row still gets the
    ``error`` field; we just don't pollute the issue thread. Also
    suppressed when the failure policy is about to free-retry the run.
    Neither suppression applies when the failure stops the clock.
    """
    from django.utils.html import format_html

    from pi_dash.db.models.issue import IssueComment
    from pi_dash.orchestration.workpad import get_agent_system_user
    from pi_dash.runner.diagnostics import classify_run_error
    from pi_dash.orchestration.scheduling import failure_clock_effect
    from pi_dash.runner.failure import RunFailureReason

    detail = (error_detail or "").strip()

    run = AgentRun.objects.select_related("work_item", "work_item__project").filter(pk=run_id).first()
    if run is None or run.work_item_id is None:
        return

    # Route on the stored canonical reason (PDASHOSS01-183), predicting the
    # decision ``scheduling._apply_failure_policy`` makes when the run's
    # RUN_ENDED event reconciles (after this hook, same transaction). A
    # failure the free-retry path is about to re-run silently would be
    # noise each attempt; but when the clock stops (needs-human, or the
    # repeated-failure backstop) the user must be told — even for the
    # infrastructure details that are otherwise kept off the thread.
    reason = (run.failure_reason or "").strip()
    effect = failure_clock_effect(run.work_item, run, reason)
    clock_stopped = effect.clock_stopped
    if effect.free_retry:
        return
    if detail.startswith(_INFRA_FAILURE_DETAIL_PREFIXES) and not clock_stopped:
        return

    if IssueComment.objects.filter(
        issue_id=run.work_item_id,
        speaker_agent_run_id=run.id,
        speaker_type=IssueComment.SpeakerType.SYSTEM,
    ).exists():
        return

    label = RunFailureReason(reason).label if reason in RunFailureReason.values else ""
    diagnostic = classify_run_error(detail, failure_reason=reason) or {}
    action = diagnostic.get("action") or ""

    parts: list[str] = []
    if label:
        parts.append(format_html("<p><strong>Run failed — {}.</strong>{}</p>", label, f" {action}" if action else ""))
    else:
        parts.append(format_html("<p><strong>Run failed.</strong></p>"))
    if clock_stopped:
        parts.append(
            format_html(
                "<p>{}</p>",
                "Automatic runs on this issue are paused — no further tick budget "
                "will be spent on this failure. Once it is fixed, press Re-tick "
                "(or Run AI) to resume.",
            )
        )
    if detail:
        parts.append(format_html("<pre>{}</pre>", detail))
    elif not label:
        # Defensive: we'd rather post "(no diagnostic detail)" than
        # silently drop the activity entry.
        parts.append(format_html("<p>{}</p>", "(no diagnostic detail)"))
    body = "".join(parts)

    IssueComment.objects.create(
        issue=run.work_item,
        project=run.work_item.project,
        workspace=run.work_item.workspace,
        actor=get_agent_system_user(),
        comment_html=body,
        speaker_type=IssueComment.SpeakerType.SYSTEM,
        speaker_label="Pi Dash",
        speaker_agent_run_id=run.id,
    )

    if clock_stopped:
        # A stopped clock with nobody told is exactly the failure mode the
        # taxonomy exists to prevent — raise an in-app notification to the
        # people who can act: the issue's creator and the runner's owner.
        # Behind the one-comment-per-run dedupe above, so repeated terminal
        # hooks cannot fan out duplicates.
        try:
            _notify_clock_stopped(run, label=label, action=action)
        except Exception:
            logger.exception("run_lifecycle: clock-stop notification failed for run %s", run.id)


def _notify_clock_stopped(run: AgentRun, *, label: str, action: str) -> None:
    from pi_dash.db.models.notification import Notification

    issue = run.work_item
    receivers = []
    seen: set = set()
    runner_owner = run.runner.owner if run.runner_id and run.runner else None
    for candidate in (issue.created_by, runner_owner):
        candidate_id = getattr(candidate, "id", None)
        if candidate_id is None or candidate_id in seen:
            continue
        if not getattr(candidate, "is_active", False) or getattr(candidate, "is_bot", False):
            continue
        seen.add(candidate_id)
        receivers.append(candidate)
    if not receivers:
        return

    from django.utils.html import format_html

    message_html = format_html(
        "<p>Automatic agent runs on <strong>{}</strong> are paused: {}. {}</p>",
        issue.name,
        label or "the last run failed",
        action or "Fix the cause, then press Re-tick to resume.",
    )
    Notification.objects.bulk_create(
        [
            Notification(
                workspace=issue.workspace,
                project=issue.project,
                receiver=receiver,
                triggered_by=None,
                sender="in_app:agent_runs:clock_stopped",
                entity_identifier=issue.id,
                entity_name="issue",
                title=issue.name,
                message_html=message_html,
                data={
                    "issue": {
                        "id": str(issue.id),
                        "name": issue.name,
                        "identifier": str(issue.project.identifier) if issue.project_id else "",
                        "sequence_id": issue.sequence_id,
                    },
                    "agent_run": {
                        "id": str(run.id),
                        "failure_reason": run.failure_reason,
                        "action": action,
                    },
                },
            )
            for receiver in receivers
        ]
    )


def finalize_run_terminal(
    runner: Runner,
    run_id: UUID | str,
    new_status: AgentRunStatus,
    *,
    done_payload: Any = None,
    error_detail: str = "",
    runner_failure_reason: str = "",
    refusal_category: Any = None,
    tokens: Any = None,
    model: Any = None,
) -> None:
    """Stamp a terminal status and re-fire drain after commit.

    Used by the COMPLETED / FAILED / CANCELLED endpoints. The
    ``resume_unavailable`` special case is handled in
    :func:`apply_run_resume_unavailable`; callers should branch on
    that BEFORE calling this helper.

    Terminal transitions are first-writer-wins. Runner messages can be
    delayed across session eviction, watchdog reaping, user cancellation,
    and daemon restart. Once the cloud has closed the run, a later terminal
    or non-terminal message must be acknowledged by the endpoint but must
    not rewrite the final row.
    """
    updates: Dict[str, Any] = {
        "status": new_status,
        "ended_at": timezone.now(),
    }
    if new_status == AgentRunStatus.COMPLETED:
        updates["done_payload"] = done_payload
        updates["error"] = ""
    if new_status == AgentRunStatus.FAILED:
        # Classify on the *raw* detail plus the runner's structured reason —
        # before enrichment prepends operator guidance (PDASHOSS01-183).
        from pi_dash.runner.failure import classify

        updates["failure_reason"] = classify(
            error_detail, runner_reason=str(runner_failure_reason or "")
        ).value
    if new_status == AgentRunStatus.FAILED and error_detail:
        error_detail = enrich_run_error(
            error_detail,
            runner=runner,
            model=model,
            failure_reason=updates.get("failure_reason", ""),
        )
        updates["error"] = error_detail[:16000]
    if new_status == AgentRunStatus.REFUSED:
        # A safety-classifier decline. Record the category (always set, so the
        # generated ``refusal_category`` column stays queryable) and surface
        # the explanation, if any, in `error`. Both land in ``error_details``;
        # ``finalize_agent_run`` does the folding.
        updates["refusal_category"] = _normalize_refusal_category(refusal_category)
        if error_detail:
            updates["error"] = error_detail[:16000]
    live_state = _matching_live_state(runner, run_id)
    updates.update(_usage_updates(live_state, payload_usage=_payload_usage(done_payload), tokens=tokens))
    model_value = _normalize_model(model)
    if model_value:
        updates["llm_model"] = model_value
    from pi_dash.runner.services.agent_run_finalization import finalize_agent_run

    updated = finalize_agent_run(
        run_id,
        new_status,
        updates=updates,
        expected_runner_id=runner.id,
    )
    if not updated:
        logger.info(
            "run_lifecycle: ignoring late terminal transition for closed run %s",
            run_id,
        )
    return

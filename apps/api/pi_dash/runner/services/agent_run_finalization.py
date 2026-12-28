# DEPRECATED (2026-12-07): the Python/Django backend is deprecated and frozen.
# The active backend is rust-api/. Do not change or build on this file —
# make the change in rust-api/ instead.
"""Executor-neutral, race-safe AgentRun terminalization and durable effects."""

from __future__ import annotations

import logging

from django.db import transaction
from django.utils import timezone

from pi_dash.core.agent_execution import AgentExecutorKind
from pi_dash.runner.models import AgentRun, AgentRunEvent, AgentRunStatus
from pi_dash.runner.services.error_details import merge_error_details, split_folded_updates

logger = logging.getLogger(__name__)
TERMINAL_STATUSES = {
    AgentRunStatus.COMPLETED,
    AgentRunStatus.FAILED,
    AgentRunStatus.CANCELLED,
    AgentRunStatus.BLOCKED,
    AgentRunStatus.REFUSED,
}


#: Keys ``pidash run yield`` writes on ``done_payload`` (see
#: ``AgentRunYieldAPIEndpoint``). A bridge's own terminal payload
#: (``{"conclusion": …}``) arrives *after* the yield and must not erase it —
#: the ticker reads ``stop_ticking`` (and, informationally, ``status``)
#: from here to decide whether to tick again.
YIELD_KEYS = ("status", "note", "yielded_at", "stop_ticking")


def merge_done_payload(existing, incoming):
    """Combine a run's already-stored ``done_payload`` with a new one.

    The incoming payload wins on every key except the yield keys, which
    survive from ``existing`` when the run yielded (``yielded_at`` set) and
    the incoming payload does not carry a ``status`` of its own. A Cloud
    Agent result sets ``status`` itself and is left alone.
    """
    if not isinstance(existing, dict) or not existing.get("yielded_at"):
        return incoming
    merged = dict(incoming) if isinstance(incoming, dict) else {}
    if "status" not in merged:
        for key in YIELD_KEYS:
            if key in existing:
                merged[key] = existing[key]
    return merged


def finalize_agent_run(run_id, new_status, *, updates=None, expected_runner_id=None, expected_status=None) -> bool:
    """First-writer-wins terminal transition for either executor."""
    if new_status not in TERMINAL_STATUSES:
        raise ValueError("new_status must be terminal")
    values = {
        "status": new_status,
        "ended_at": timezone.now(),
        "terminal_hooks_applied_at": None,
        "terminal_capacity_released_at": None,
        **(updates or {}),
    }
    # Safety net for the canonical failure taxonomy (PDASHOSS01-183): every
    # FAILED row must carry a non-empty ``failure_reason``. Callers with a
    # structured runner reason classify earlier (``finalize_run_terminal``);
    # the cloud-side writers (Cloud Agent tasks, reapers, managed-runner
    # expiry) land here with only ``error`` / ``error_code``.
    if new_status == AgentRunStatus.FAILED and not values.get("failure_reason"):
        from pi_dash.runner.failure import classify

        values["failure_reason"] = classify(
            str(values.get("error") or ""),
            error_code=str(values.get("error_code") or ""),
        ).value
    with transaction.atomic():
        qs = AgentRun.objects.select_for_update().filter(pk=run_id).exclude(status__in=TERMINAL_STATUSES)
        if expected_runner_id is not None:
            qs = qs.filter(runner_id=expected_runner_id)
        if expected_status is not None:
            qs = qs.filter(status=expected_status)
        run = qs.first()
        if run is None:
            return False
        if "done_payload" in values:
            values["done_payload"] = merge_done_payload(run.done_payload, values["done_payload"])
        # ``error_code`` / ``error`` / ``refusal_category`` are one JSON column
        # now (PDASHOSS01-187). Callers keep naming them flat; fold them here,
        # under the row lock we already hold, so the read-modify-write of
        # ``error_details`` cannot interleave with another writer.
        folded = split_folded_updates(values)
        error_code = ""
        if folded is not None:
            error_code = folded.get("error_code") or ""
            values["error_details"] = merge_error_details(run.error_details, **folded)
        AgentRun.objects.filter(pk=run.pk).update(**values)
        if (
            run.executor_kind == AgentExecutorKind.CLOUD_AGENT
            and not AgentRunEvent.objects.filter(agent_run=run, kind="terminal").exists()
        ):
            seq = (
                AgentRunEvent.objects.filter(agent_run=run).order_by("-seq").values_list("seq", flat=True).first() or 0
            ) + 1
            AgentRunEvent.objects.create(
                agent_run=run,
                seq=seq,
                kind="terminal",
                payload={"status": new_status, "error_code": error_code},
            )
        transaction.on_commit(lambda: _publish_effects(run.pk))
    return True


def _publish_effects(run_id):
    from pi_dash.runner.tasks import apply_agent_run_terminal_effects

    try:
        apply_agent_run_terminal_effects.delay(str(run_id))
    except Exception:
        logger.exception("failed to publish terminal effects for run %s", run_id)
    # Preserve the established on-commit lifecycle contract while the queued
    # task and periodic reconciler close process-loss windows. A racing task is
    # harmless because the cursor rows are locked and idempotent.
    try:
        apply_terminal_effects(run_id)
    except Exception:
        logger.exception("failed to apply terminal effects for run %s", run_id)


def apply_terminal_effects(run_id) -> bool:
    """Apply orchestration hooks once, then deliver capacity release at least once."""
    from pi_dash.runner.services.run_lifecycle import (
        _apply_post_run_orchestration,
        _has_project_move_handoff,
        _post_failure_comment,
    )
    from pi_dash.runner.services.scheduler_hook import update_scheduler_binding_on_terminate

    pending_handoff = False
    with transaction.atomic():
        # Lock order: issue → run, matching issue moves and
        # complete_project_move_handoff. The post-run hooks below lock the
        # ticker/issue while we hold the run row; taking the issue lock first
        # prevents a Postgres deadlock against a concurrent issue move that
        # locks issue-then-run.
        work_item_id = AgentRun.objects.filter(pk=run_id).values_list("work_item_id", flat=True).first()
        if work_item_id is not None:
            from pi_dash.db.models.issue import Issue

            Issue.all_objects.select_for_update(of=("self",)).filter(pk=work_item_id).first()
        run = (
            AgentRun.objects.select_for_update(of=("self",))
            .select_related("work_item", "work_item__state", "work_item__project", "scheduler_binding")
            .filter(pk=run_id, status__in=TERMINAL_STATUSES)
            .first()
        )
        if run is None:
            return False
        if run.terminal_hooks_applied_at is None:
            has_handoff = _has_project_move_handoff(run)
            if run.status == AgentRunStatus.FAILED and not has_handoff:
                try:
                    # Keep this best-effort side effect behind a savepoint: a
                    # comment database failure must not poison the enclosing
                    # transaction or strand terminal capacity.
                    with transaction.atomic():
                        _post_failure_comment(run.id, run.error)
                except Exception:
                    logger.exception(
                        "run_lifecycle: failed to post failure comment for run %s",
                        run.id,
                    )
            if has_handoff:
                # A source-project run stopped for a move must not
                # disarm/pause the issue after it already belongs to the
                # target project; the handoff completion (below, after
                # this transaction to respect the issue → run lock order)
                # creates the target-project replacement instead.
                pending_handoff = True
            else:
                _apply_post_run_orchestration(run)
            if (run.run_config or {}).get("sample"):
                try:
                    with transaction.atomic():
                        from pi_dash.runner.services.sample import apply_sample_result

                        apply_sample_result(run)
                except Exception:
                    logger.exception("sample: failed to apply the result of run %s", run.id)
            if run.scheduler_binding_id:
                try:
                    with transaction.atomic():
                        update_scheduler_binding_on_terminate(run)
                except Exception:
                    logger.exception(
                        "scheduler.terminate_hook: failed for run %s",
                        run.id,
                    )
            run.terminal_hooks_applied_at = timezone.now()
            run.save(update_fields=["terminal_hooks_applied_at"])

    if pending_handoff:
        from pi_dash.orchestration.service import complete_project_move_handoff

        try:
            complete_project_move_handoff(run_id)
        except Exception:
            # The terminal transition is already committed; a handoff
            # recovery failure must not strand capacity release. The durable
            # marker stays on the run for reconciliation.
            logger.exception(
                "failed to complete project-move handoff for run %s",
                run_id,
            )

    run = AgentRun.objects.select_related("runner", "pod").get(pk=run_id)
    if run.terminal_capacity_released_at is None:
        if run.executor_kind == AgentExecutorKind.CLOUD_AGENT:
            from pi_dash.cloud_agent.dispatch import dispatch_waiting

            dispatch_waiting(run.workspace_id)
        else:
            from pi_dash.runner.services.matcher import (
                drain_for_runner_by_id,
                drain_pod_by_id,
                release_runner_if_idle,
            )

            if run.runner_id:
                # Every finalization path releases the runner, not just the
                # normal lifecycle: a run failed by the daemon's shutdown
                # drain (or its replayed RunFailed) otherwise leaves the row
                # BUSY forever and the drains below can never assign it
                # (PDASHOSS01-231).
                release_runner_if_idle(run.runner_id)
                drain_for_runner_by_id(run.runner_id)
            if run.pod_id:
                drain_pod_by_id(run.pod_id)
        AgentRun.objects.filter(pk=run_id, terminal_capacity_released_at__isnull=True).update(
            terminal_capacity_released_at=timezone.now()
        )
    return True

# Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.
# DEPRECATED (2026-12-07): the Python/Django backend is deprecated and frozen.
# The active backend is rust-api/. Do not change or build on this file —
# make the change in rust-api/ instead.

"""Runner selection and pod dispatch.

Pod-scoped helpers (``select_runner_in_pod``, ``next_queued_run_for_pod``,
``drain_pod``) are the forward-looking API and are used by Phase 3 and beyond.
``select_runner_for_run`` is kept for back-compat with existing views /
orchestration code that Phase 1 has not yet migrated; Phase 3 will remove it.

See ``.ai_design/issue_runner/design.md`` §6.
"""

from __future__ import annotations

import logging
from datetime import timedelta
from typing import Optional

from django.db import models, transaction
from django.db.models import Q
from django.utils import timezone

from pi_dash.core.agent_execution import (
    MACHINE_EXECUTORS,
    AgentExecutorKind,
)

from pi_dash.runner.models import (
    AgentRun,
    AgentRunStatus,
    Pod,
    Runner,
    RunnerStatus,
)
from pi_dash.runner.services.permissions import filter_runs_usable_by_runner

logger = logging.getLogger(__name__)

# A runner is considered stale (no longer eligible) if it has not heartbeated
# within this window. Defensive in case a runner crashed without calling Bye.
HEARTBEAT_GRACE = timedelta(seconds=90)

# Runs in these statuses occupy a runner slot or a queue position. Used to
# exclude busy runners from matching and to block pod deletion while work is
# outstanding.
#
# PAUSED_AWAITING_INPUT is non-terminal (the run will resume on a comment) so
# it gates pod deletion — but it is NOT in BUSY_STATUSES because the runner
# is free to take other pod work while waiting for human reply. See §4.3 of
# .ai_design/issue_run_improve/design.md.
NON_TERMINAL_STATUSES = (
    AgentRunStatus.QUEUED,
    AgentRunStatus.ASSIGNED,
    # WAITING_FOR_WORKTREE is retired (PDASHOSS01-137): no new run enters it,
    # but historical rows may still hold it, and while non-terminal such a run
    # must block pod deletion exactly like ASSIGNED. Kept in the set so those
    # rows keep gating correctly. See .ai_design/worktree_pooling/design.md §6.2.
    AgentRunStatus.WAITING_FOR_WORKTREE,
    AgentRunStatus.RUNNING,
    AgentRunStatus.CANCEL_REQUESTED,
    AgentRunStatus.AWAITING_APPROVAL,
    AgentRunStatus.AWAITING_REAUTH,
    AgentRunStatus.PAUSED_AWAITING_INPUT,
)

# Statuses that indicate a runner is currently serving a run.
BUSY_STATUSES = (
    AgentRunStatus.ASSIGNED,
    # Retired (PDASHOSS01-137): no new run enters WAITING_FOR_WORKTREE, but a
    # historical row still occupies its runner and reports as ``in_flight_run``
    # while active, so the heartbeat reaper keeps treating it as busy. Kept in
    # the set for those rows.
    AgentRunStatus.WAITING_FOR_WORKTREE,
    AgentRunStatus.RUNNING,
    AgentRunStatus.CANCEL_REQUESTED,
    AgentRunStatus.AWAITING_APPROVAL,
    AgentRunStatus.AWAITING_REAUTH,
)


# ---------------------------------------------------------------------------
# Pod-scoped helpers (new, used by Phase 3 and beyond)
# ---------------------------------------------------------------------------


def select_runner_in_pod(pod: Pod) -> Optional[Runner]:
    """Pick an online, heartbeat-fresh, idle runner inside ``pod``.

    Must be called inside a ``transaction.atomic()`` block — the query takes a
    row-level lock (``SELECT … FOR UPDATE SKIP LOCKED``) so concurrent drains
    can't both pick the same runner.
    """
    from pi_dash.runner.models import RunnerPodDispatch

    return (
        Runner.objects.select_for_update(skip_locked=True)
        .assignable()
        .filter(pod=pod)
        # Only pod members take unpinned pod work. Engines start
        # ``pinned_only`` (their work spends the owner's wallet) until the
        # owner adds them to the pod; then they rank equally (PO-4).
        .exclude(pod_dispatch=RunnerPodDispatch.PINNED_ONLY)
        .exclude(agent_runs__status__in=BUSY_STATUSES)
        # An active chat no longer excludes a runner from issue assignment:
        # chat and issue runs are concurrent (design §3.4). BUSY_STATUSES still
        # keeps the assign lane single-tenant (one issue at a time).
        # The worktree pool is retired (PDASHOSS01-137): there is no per-runner
        # desk capacity to prefer, so among equally-eligible idle runners the
        # only ranking left is freshest heartbeat (``-last_heartbeat_at``,
        # newest first). The retired per-runner capacity hint is gone.
        .order_by("-last_heartbeat_at")
        .first()
    )


def next_queued_run_for_pod(pod: Pod) -> Optional[AgentRun]:
    """Return the oldest unpinned QUEUED run in the pod, locked for update.

    Must be called inside a ``transaction.atomic()`` block.

    Pinned runs (``pinned_runner_id IS NOT NULL``) are excluded — they belong
    to a specific runner and are served via :func:`next_for_runner`. This
    keeps the legacy run-first matcher honest under the new pinning model.
    """
    return (
        AgentRun.objects.select_for_update(skip_locked=True)
        .filter(
            pod=pod,
            status=AgentRunStatus.QUEUED,
            # Both machine executors run through this daemon path; a
            # managed run is a local run whose install Pi Dash owns.
            executor_kind__in=MACHINE_EXECUTORS,
            pinned_runner__isnull=True,
        )
        .order_by("created_at")
        .first()
    )


def _last_served_dedicated(runner: Runner) -> bool:
    """True when ``runner``'s most recent assigned run was dedicated (design §10.2).

    Derived, not stored: the latest run by ``assigned_at`` (NULLs excluded)
    with a ``pinned_runner`` and ``pin_kind = dedicated``. A runner with no
    assigned runs counts as ``false``. When ``next_for_runner`` runs the
    runner is idle, so that run is terminal or paused.
    """
    from pi_dash.runner.models import PinKind

    last = (
        AgentRun.objects.filter(runner=runner, assigned_at__isnull=False)
        .order_by("-assigned_at")
        .first()
    )
    return bool(
        last is not None
        and last.pinned_runner_id is not None
        and last.pin_kind == PinKind.DEDICATED
    )


def borrowable_pin_q(runner: Runner) -> Q:
    """Runs pinned for locality to another runner that is working now.

    "Working now" means the pinned runner is online (``online``/``busy``
    with a fresh heartbeat, as in ``runner_is_offline``) and holds a
    BUSY_STATUSES run. A silent runner's pins are left to the offline
    pin-release sweep and its grace period.

    ``runner`` may take such a run (PDASHOSS01-419) when it takes pod work;
    the caller adds that gate. Also used by the read-side ``runs_ahead``.
    The runner check is a subquery, not a join, so the matcher's
    ``select_for_update`` does not lock the pinned runner's row.
    """
    from pi_dash.runner.models import PinKind, RunnerStatus

    return (
        Q(executor_kind=AgentExecutorKind.LOCAL_RUNNER)
        & Q(pin_kind=PinKind.LOCALITY, pinned_runner__isnull=False)
        & ~Q(pinned_runner=runner)
        & models.Exists(
            Runner.objects.filter(
                pk=models.OuterRef("pinned_runner_id"),
                status__in=(RunnerStatus.ONLINE, RunnerStatus.BUSY),
                last_heartbeat_at__gte=timezone.now() - HEARTBEAT_GRACE,
            )
        )
        & models.Exists(
            AgentRun.objects.filter(runner_id=models.OuterRef("pinned_runner_id"), status__in=BUSY_STATUSES)
        )
    )


def _pod_work_q(runner: Runner) -> Optional[Q]:
    """The pod work ``runner`` takes, or ``None`` when it takes none.

    Pod work is the unpinned pod queue plus another working runner's
    locality pins (:func:`borrowable_pin_q`). A locality pin is a
    best-effort hint (``PinKind.LOCALITY``): while the runner it names is
    working, an idle pod member takes it rather than leaving the run queued
    behind the busy runner (PDASHOSS01-419). Dedicated pins are never
    borrowed. An own-agent runner takes pod work as a ``pod_member``; an
    engine also needs its machine's engine unpaused
    (:func:`~pi_dash.runner.services.dispatch_rules.engine_takes_pod_work`).
    """
    from pi_dash.runner.models import RunnerPodDispatch
    from pi_dash.runner.services.dispatch_rules import engine_takes_pod_work

    takes = engine_takes_pod_work(runner) if runner.is_engine else runner.pod_dispatch == RunnerPodDispatch.POD_MEMBER
    if not takes:
        return None
    return (Q(executor_kind=AgentExecutorKind.LOCAL_RUNNER) & Q(pinned_runner__isnull=True)) | borrowable_pin_q(runner)


def _usable_queued_runs(runner: Runner):
    """QUEUED machine runs in ``runner``'s pod that pass its usage rule."""
    qs = AgentRun.objects.filter(
        pod=runner.pod,
        status=AgentRunStatus.QUEUED,
        # Both machine executors run through this daemon path; a
        # legacy managed run is a local run whose install Pi Dash owns.
        executor_kind__in=MACHINE_EXECUTORS,
    )
    return filter_runs_usable_by_runner(qs, runner)


def owes_shared_run(runner: Runner) -> bool:
    """Whether the matcher has shared work ``runner`` would take.

    Shared work here is the pod work of :func:`_pod_work_q`, gated as
    :func:`next_for_runner` gates it: ``pod_dispatch`` (and the engine
    pause) and the usage rule. The read-side ``runs_ahead`` uses it for the
    one shared run served before the next dedicated one (§10.2), so it
    counts only a run the matcher would actually hand this runner
    (PDASHOSS01-425).
    """
    pod_work = _pod_work_q(runner)
    if pod_work is None:
        return False
    return _usable_queued_runs(runner).filter(pod_work).exists()


def next_for_runner(runner: Runner) -> Optional[AgentRun]:
    """Return the next QUEUED run this runner should take.

    Personal queue first (runs pinned to this runner), then the pod
    general queue (unpinned runs in the same pod). FIFO by ``created_at``
    inside each queue. Returns the run row locked
    ``FOR UPDATE SKIP LOCKED`` so concurrent drains don't double-assign.

    Must be called inside a ``transaction.atomic()`` block.

    What a runner may take (``built_engine_as_runner`` design §7, §13, §23.1):

    - an own-agent runner takes ``local_runner`` runs pinned to it for repo
      locality and, as a ``pod_member``, the unpinned pod queue (today's
      behaviour);
    - an engine takes locality pins to itself and the unpinned pod queue
      only while it is a ``pod_member`` and its machine's engine is not
      paused (it then ranks equally with ordinary runners, PO-4);
    - an engine, ``pinned_only`` or not, takes ``local_runner`` runs pinned
      to it with ``pin_kind = dedicated`` whatever its ``pod_dispatch``
      (§23.1); ``pinned_only`` drops the unpinned tier for every other
      run, including the shared run it owes and the ``pinned_only`` own-
      agent runner as well;
    - an engine, ``pinned_only`` or not, still takes the legacy queued
      ``managed_runner`` runs pinned to it. No new run has that kind.

    A pod member also takes a locality pin held by another runner that is
    working right now (PDASHOSS01-419); it ranks after the runner's own
    pins and the shared queue, and its pin is dropped when it is taken
    (:func:`_assign`).

    Tier order follows §10.2: locality pins always first (0); unpinned
    shared work second (1); dedicated pins first (0) when the runner's
    last run was not dedicated, demoted to last (3) when it was. Locality
    pins, borrowed locality pins and ``pod_once`` runs count as shared
    work: a borrowed pin is 3 normally and 2 after a dedicated run.

    All of it must also pass the usage rule
    (:func:`~pi_dash.runner.services.permissions.filter_runs_usable_by_runner`).
    """
    from pi_dash.runner.models import PinKind

    local = Q(executor_kind=AgentExecutorKind.LOCAL_RUNNER)
    dedicated_mine = local & Q(pinned_runner=runner, pin_kind=PinKind.DEDICATED)
    pod_work = _pod_work_q(runner)
    if runner.is_engine:
        eligible = Q(executor_kind=AgentExecutorKind.MANAGED_RUNNER, pinned_runner=runner)
        # §23.1: a dedicated pin is served whatever pod_dispatch.
        eligible |= dedicated_mine
        if pod_work is not None:
            eligible |= (local & Q(pinned_runner=runner)) | pod_work
    else:
        eligible = dedicated_mine | (local & Q(pinned_runner=runner, pin_kind=PinKind.LOCALITY))
        if pod_work is not None:
            eligible |= pod_work
    qs = _usable_queued_runs(runner).select_for_update(skip_locked=True).filter(eligible)
    last_dedicated = _last_served_dedicated(runner)
    if last_dedicated:
        rank = models.Case(
            models.When(pinned_runner=runner, pin_kind=PinKind.LOCALITY, then=models.Value(0)),
            models.When(pinned_runner=runner, pin_kind=PinKind.DEDICATED, then=models.Value(3)),
            # A borrowed locality pin is shared work the runner owes after a
            # dedicated run: behind the unpinned queue, ahead of its
            # dedicated pins, so a steady dedicated queue cannot starve it.
            models.When(pinned_runner__isnull=False, then=models.Value(2)),
            default=models.Value(1),
            output_field=models.IntegerField(),
        )
    else:
        # Identical to today's ``_is_mine`` annotation for a pod with no
        # dedicated issues.
        rank = models.Case(
            models.When(pinned_runner=runner, then=models.Value(0)),
            # Another runner's locality pin (``borrowed``) comes last.
            models.When(pinned_runner__isnull=False, then=models.Value(3)),
            default=models.Value(1),
            output_field=models.IntegerField(),
        )
    return qs.annotate(_is_mine=rank).order_by("_is_mine", "created_at").first()


def _assign(run: AgentRun, runner: Runner) -> None:
    """Assign the locked ``run`` to ``runner`` (called by both drains).

    A run taken from another runner's locality pin (see
    :func:`next_for_runner`) loses the pin and its parent's resume hint,
    as the release-pin paths do: the new runner has no session of the
    parent's to resume against.
    """
    from pi_dash.runner.models import PinKind

    fields = ["runner", "owner", "status", "assigned_at"]
    if run.pin_kind == PinKind.LOCALITY and run.pinned_runner_id is not None and run.pinned_runner_id != runner.pk:
        run.pinned_runner = None
        fields.append("pinned_runner")
        parent = run.parent_run if run.parent_run_id else None
        if parent is not None and parent.thread_id:
            parent.thread_id = ""
            parent.save(update_fields=["thread_id"])
    run.runner = runner
    run.owner_id = runner.owner_id
    run.status = AgentRunStatus.ASSIGNED
    run.assigned_at = timezone.now()
    run.save(update_fields=fields)


def drain_pod(pod: Pod) -> int:
    """Assign as many QUEUED runs in ``pod`` to idle runners as possible.

    Returns the number of runs assigned in this pass. The loop is
    runner-first: for each idle runner, pick the best run for it
    (personal queue > pod queue). This eliminates head-of-line blocking
    when the head QUEUED run is pinned to a busy runner — other idle
    runners can still serve unpinned work.

    Dispatch messages are sent over the WebSocket ``on_commit`` so
    receivers never observe a run that hasn't landed in the DB.
    """
    from pi_dash.runner.services.pubsub import send_to_runner

    assignments: list[tuple[Runner, AgentRun]] = []
    with transaction.atomic():
        idle_runners = list(
            Runner.objects.select_for_update(skip_locked=True)
            .assignable()
            .filter(pod=pod)
            .exclude(agent_runs__status__in=BUSY_STATUSES)
            # An active chat no longer excludes a runner from issue assignment:
            # chat and issue runs are concurrent (design §3.4). BUSY_STATUSES
            # still keeps the assign lane single-tenant (one issue at a time).
            .order_by("-last_heartbeat_at")
        )
        # A claim can make work available to a runner already visited: once
        # a pinned runner takes one of its locality pins, its other pins
        # become borrowable (PDASHOSS01-425). Revisit the runners left
        # without a run until a pass assigns nothing; each pass assigns at
        # least one run or stops, so this ends.
        waiting = idle_runners
        while waiting:
            unassigned = []
            for runner in waiting:
                run = next_for_runner(runner)
                if run is None:
                    unassigned.append(runner)
                    continue
                _assign(run, runner)
                assignments.append((runner, run))
            if len(unassigned) == len(waiting):
                break
            waiting = unassigned

    for runner, run in assignments:
        transaction.on_commit(lambda r=run, rn=runner: send_to_runner(rn.id, _build_assign_msg(r)))
    if assignments:
        logger.info("drain_pod: pod=%s assigned %d run(s)", pod.id, len(assignments))
    return len(assignments)


def drain_pod_by_id(pod_id) -> int:
    """Convenience wrapper for callers that only have a pod id.

    Skips if the pod has been soft-deleted.
    """
    pod = Pod.objects.filter(pk=pod_id).first()
    if pod is None:
        return 0
    return drain_pod(pod)


def drain_for_runner(runner: Runner) -> bool:
    """Try to assign one QUEUED run to ``runner``.

    Used as the immediate-dispatch trigger when a runner becomes idle
    (a run terminates or pauses) or reconnects with pinned work waiting.
    Returns True if a run was assigned.
    """
    from pi_dash.runner.services.pubsub import send_to_runner

    assignment: Optional[tuple[Runner, AgentRun]] = None
    with transaction.atomic():
        # Re-select the runner under lock so two concurrent drain calls
        # for the same runner can't both assign it.
        locked = (
            Runner.objects.select_for_update(skip_locked=True)
            .assignable()
            .filter(pk=runner.pk)
            .exclude(agent_runs__status__in=BUSY_STATUSES)
            # An active chat no longer excludes a runner from issue assignment:
            # chat and issue runs are concurrent (design §3.4). BUSY_STATUSES
            # still keeps the assign lane single-tenant (one issue at a time).
            .first()
        )
        if locked is None:
            return False
        run = next_for_runner(locked)
        if run is None:
            return False
        _assign(run, locked)
        assignment = (locked, run)

    runner_obj, run = assignment
    transaction.on_commit(lambda r=run, rn=runner_obj: send_to_runner(rn.id, _build_assign_msg(r)))
    logger.info("drain_for_runner: runner=%s assigned run=%s", runner_obj.id, run.id)
    return True


def drain_for_runner_by_id(runner_id) -> bool:
    """Convenience wrapper for callers that only have a runner id."""
    runner = Runner.objects.filter(pk=runner_id).first()
    if runner is None:
        return False
    return drain_for_runner(runner)


def release_runner_if_idle(runner_id) -> bool:
    """Flip a BUSY runner back to ONLINE once no run occupies it.

    The matcher only ever assigns ONLINE runners, and the poll self-report
    is the only regular ONLINE writer — so a runner whose run was finalized
    outside the normal lifecycle (daemon-shutdown failure, replayed
    RunFailed, heartbeat reap) stays BUSY forever while heartbeating, and
    runs pinned to it queue indefinitely (PDASHOSS01-231). Every
    run-finalization path calls this before draining so the release happens
    with the same signal that frees the capacity.

    Strictly BUSY → ONLINE: OFFLINE and REVOKED are stronger states owned
    by their own transitions, and a runner still holding a BUSY_STATUSES
    run keeps its status. A daemon that is genuinely mid-wind-down and
    re-reports ``busy`` on its next poll simply flips back; the
    ``assign_rejected_busy`` NACK path already covers an assign that lands
    in that window. Returns True when a row was updated.
    """
    return bool(
        Runner.objects.filter(pk=runner_id, status=RunnerStatus.BUSY)
        .exclude(agent_runs__status__in=BUSY_STATUSES)
        .update(status=RunnerStatus.ONLINE)
    )


def reconcile_unsatisfiable_pins(pod: Optional[Pod] = None) -> set:
    """Recover QUEUED runs whose ``pinned_runner`` cannot take work.

    A pin (session-resume affinity) is normally served as soon as its
    runner finishes the previous run — but a runner that wedged BUSY, went
    offline, or died silently never takes it, and the run queues forever
    while the rest of the pod idles (PDASHOSS01-231's 47-minute incident).
    Two remedies, mildest first (PDASHOSS01-233):

    1. Pinned runner BUSY with a fresh heartbeat but no busy-status run —
       the wedge that :func:`release_runner_if_idle` normally clears at
       finalization; re-applied here so the matcher self-heals if a
       release was ever missed. The pin is kept: once ONLINE, the runner
       serves its own pinned run on the next drain. A *dead* wedged runner
       (stale heartbeat) is deliberately left alone — the BUSY-but-dead
       sweeper flips it OFFLINE rather than resurrecting it to ONLINE.

    2. Pin held past ``RUNNER_PIN_AUTO_RELEASE_SECS`` (measured from the
       run's ``created_at`` — every requeue path that resets a run also
       clears its pin, so a QUEUED pinned run has been waiting since
       creation) while the runner is neither assignable (ONLINE + fresh
       heartbeat) nor legitimately working (BUSY + fresh heartbeat + a
       busy-status run): clear the pin so any eligible runner serves the
       run. This is the release-pin escape hatch made automatic and
       bounded. Restricted to LOCAL_RUNNER runs — a managed
       (desktop-bundled) run without its pin is unservable by
       construction (see :func:`next_for_runner`).

    Returns the ids of pods whose queue or capacity changed; callers
    should drain those pods.
    """
    from django.conf import settings

    now = timezone.now()
    alive_threshold = now - HEARTBEAT_GRACE
    affected_pod_ids: set = set()

    # (1) Wedged-busy pinned runners that are still alive: release them.
    wedged = (
        AgentRun.objects.filter(
            status=AgentRunStatus.QUEUED,
            executor_kind__in=MACHINE_EXECUTORS,
            pinned_runner__status=RunnerStatus.BUSY,
            pinned_runner__last_heartbeat_at__gte=alive_threshold,
        )
        .values_list("pinned_runner_id", "pod_id")
        .distinct()
    )
    if pod is not None:
        wedged = wedged.filter(pod=pod)
    for runner_id, pod_id in wedged:
        if release_runner_if_idle(runner_id):
            logger.info(
                "reconcile_unsatisfiable_pins: released wedged busy runner %s",
                runner_id,
            )
            if pod_id is not None:
                affected_pod_ids.add(pod_id)

    # (2) Bounded pin auto-release.
    bound_secs = int(getattr(settings, "RUNNER_PIN_AUTO_RELEASE_SECS", 600))
    if bound_secs > 0:
        with transaction.atomic():
            stale_qs = (
                AgentRun.objects.select_for_update(skip_locked=True)
                .filter(
                    status=AgentRunStatus.QUEUED,
                    executor_kind=AgentExecutorKind.LOCAL_RUNNER,
                    pinned_runner__isnull=False,
                    created_at__lt=now - timedelta(seconds=bound_secs),
                )
                # A dedicated pin is owned by the issue, not the queue: it is
                # never released to the pod (dedicated-runner design §12.1,
                # H-13). The dedicated-runner sweeps own those runs.
                .exclude(pin_kind="dedicated")
                # Assignable (``RunnerQuerySet.assignable``): the pin will be
                # served as soon as the runner picks work up — leave it. A
                # paused runner is not assignable; its pins are released here
                # as well as by ``release_pins_on_offline_runners``.
                .exclude(
                    pinned_runner__status=RunnerStatus.ONLINE,
                    pinned_runner__last_heartbeat_at__gte=alive_threshold,
                    pinned_runner__paused_at__isnull=True,
                )
                # Legitimately working: an alive BUSY runner still serving a
                # busy-status run frees itself on finalization — leave it.
                .exclude(
                    pinned_runner__status=RunnerStatus.BUSY,
                    pinned_runner__last_heartbeat_at__gte=alive_threshold,
                    pinned_runner__agent_runs__status__in=BUSY_STATUSES,
                )
            )
            if pod is not None:
                stale_qs = stale_qs.filter(pod=pod)
            stale = list(stale_qs.values_list("id", "pinned_runner_id", "pod_id"))
            if stale:
                stale_ids = [run_id for run_id, _, _ in stale]
                AgentRun.objects.filter(id__in=stale_ids).update(pinned_runner=None)
                # Same as the manual release-pin endpoint: whichever runner
                # takes the run next has no session of the parent's to
                # resume against, so drop the resume hint.
                AgentRun.objects.filter(
                    id__in=AgentRun.objects.filter(id__in=stale_ids).values("parent_run_id")
                ).exclude(thread_id="").update(thread_id="")
        for run_id, runner_id, pod_id in stale:
            logger.info(
                "reconcile_unsatisfiable_pins: auto-released pin run=%s runner=%s after %ss bound",
                run_id,
                runner_id,
                bound_secs,
            )
            if pod_id is not None:
                affected_pod_ids.add(pod_id)

    return affected_pod_ids


def _build_assign_msg(run: AgentRun) -> dict:
    """Compose the WS ``assign`` envelope sent to a runner daemon.

    Mirrors the shape currently inlined in ``runs.py`` POST and
    ``orchestration/service._dispatch_to_runner``; Phase 3 will point both at
    this helper.

    Every assignment now carries a self-sufficient prompt; the runner starts
    a fresh agent session per run and reconstructs context from the issue's
    workpad / comments / repo state. See
    ``.ai_design/ticking_optimization/design.md``.
    """
    msg = {
        "v": 1,
        "type": "assign",
        "run_id": str(run.id),
        "work_item_id": str(run.work_item_id) if run.work_item_id else None,
        "prompt": run.prompt,
        "repo_url": run.run_config.get("repo_url"),
        "repo_ref": run.run_config.get("repo_ref"),
        "git_work_branch": run.run_config.get("git_work_branch"),
        "expected_codex_model": run.run_config.get("model"),
        "approval_policy_overrides": run.run_config.get("approval_policy_overrides"),
        "deadline": None,
    }
    # The first-run sample (PDASHOSS01-395): the runner launches the agent
    # under its sample policy and checks the output itself. Sent only on a
    # sample run, so every other assign frame is unchanged.
    sample = run.run_config.get("sample")
    if sample:
        msg["sample"] = sample
    return msg


# ---------------------------------------------------------------------------
# Legacy helpers (kept until Phase 3 removes callers)
# ---------------------------------------------------------------------------


def select_runner_for_run(run: AgentRun) -> Optional[Runner]:
    """Legacy owner-scoped matcher. Kept for back-compat.

    Under the pod model, use :func:`drain_pod` or :func:`select_runner_in_pod`
    instead. This function filters by ``owner=run.owner``, which was the old
    access-gating rule. Phase 3 migrates callers.
    """
    return (
        Runner.objects.select_for_update(skip_locked=True)
        .assignable()
        .filter(owner=run.owner, workspace=run.workspace)
        .exclude(agent_runs__status__in=BUSY_STATUSES)
        # An active chat no longer excludes a runner from issue assignment:
        # chat and issue runs are concurrent (design §3.4). BUSY_STATUSES still
        # keeps the assign lane single-tenant (one issue at a time).
        .order_by("-last_heartbeat_at")
        .first()
    )


def can_register_another(user_id, workspace_id) -> bool:
    """Enforce the per-user runner cap.

    Built-in engine runners are not counted: there is at most one per
    machine and project (built_engine_as_runner §5), and counting them would
    let turning the engine on consume a user's allowance for runners they
    set up themselves.
    """
    return count_active(user_id, workspace_id) < Runner.MAX_PER_USER


def pod_has_runner_for_issue_principal(
    pod, issue, run_creator_id, *, human: bool = True, pod_once: bool = False
) -> bool:
    """Does ``pod`` contain any registered runner whose owner could serve a
    run on ``issue`` triggered by ``run_creator_id``?

    Mirrors the eligibility set used by
    :func:`pi_dash.runner.services.permissions.filter_runs_usable_by_runner`
    for ``Visibility.PRIVATE`` runners — the only visibility today. A
    runner is "potentially serviceable" if its owner is one of:

    - ``run_creator_id`` (the user the dispatch is being attributed to),
    - ``issue.created_by_id`` (the issue creator),
    - any current (non-soft-deleted) issue assignee.

    Assignees are read through ``IssueAssignee.objects`` — the soft-delete
    manager — rather than the ``Issue.assignees`` M2M. The un-assign path
    only stamps ``deleted_at`` on the through row, and a plain M2M join does
    not honour that, so the M2M would report every user ever assigned. The
    dispatch gate it shadows (``filter_runs_usable_by_runner``) applies the
    same ``deleted_at`` condition, so preflight and dispatch stay consistent.

    Transient status is **deliberately ignored** — OFFLINE / BUSY / paused
    runners still count as "registered" because the owner can flip them back
    on and ``drain_pod`` re-fires on heartbeat or resume. REVOKED runners,
    however, are **permanent** — a revoked runner can never be un-revoked and
    ``drain_pod`` only ever assigns ONLINE runners, so a REVOKED-only match
    would let the run be created and then jam in QUEUED forever (the exact
    silent-jam this preflight exists to prevent). They are therefore
    excluded, consistent with ``count_active`` / ``can_register_another``.
    The intent is to detect the structural "nobody on this pod could ever
    serve this" case, not transient unavailability. See
    ``.ai_design/issue_runner/design.md`` §6.6.

    Built-in engines (``built_engine_as_runner`` design §8, §9): an engine
    counts only as a ``pod_member``, and only for its owner's own work: runs
    its owner starts, automatic runs (``human`` is False) on the owner's
    issues, or any such run when the owner opted in to teammates' runs
    (``DevMachine.engine_team_runs``). An offline or paused pod-member engine
    still counts (transient), so its owner's run waits in the pod rather than
    bouncing. ``pinned_only`` runners of either kind never take unpinned work
    and are not counted, so a pod whose only engine is ``pinned_only``
    bounces.

    ``human`` defaults to True (the stricter engine rule) for callers that do
    not know the trigger.

    A dedicated issue (§9.4) is served only by its assigned runner, so the
    check reduces to that runner: not revoked, in the run's pod, and
    ``runner_may_take`` for the run's creator/trigger — the Python form of
    the usage rule, which covers own-agent runners and engines alike and
    cannot disagree with the dispatch gate it shadows. ``pod_dispatch`` is
    ignored in this branch: a ``pinned_only`` runner takes the runs
    dedicated to it (§23.1). Offline and paused are transient and still
    count (the run waits or is refused at creation, §11); only the usage
    rule is structural here.
    """
    from pi_dash.db.models.issue import IssueAssignee
    from pi_dash.runner.models import RunnerPodDispatch, RunnerProvisioning
    from pi_dash.runner.services.dispatch_rules import runner_may_take

    issue_people: set = set()
    if issue.created_by_id is not None:
        issue_people.add(issue.created_by_id)
    issue_people.update(IssueAssignee.objects.filter(issue=issue).values_list("assignee_id", flat=True))
    issue_people.discard(None)
    eligible_owner_ids = set(issue_people)
    if run_creator_id is not None:
        eligible_owner_ids.add(run_creator_id)
    if not eligible_owner_ids:
        return False
    assigned_id = getattr(issue, "assigned_runner_id", None)
    # pod_once (§23.3) runs in the pod's shared queue, so the pod branch
    # applies even on a dedicated issue.
    if assigned_id is not None and not pod_once:
        assigned = (
            Runner.objects.select_related("dev_machine")
            .filter(pk=assigned_id, pod=pod, owner_id__in=eligible_owner_ids)
            .exclude(status=RunnerStatus.REVOKED)
            .first()
        )
        if assigned is None:
            return False
        # Dedicated branch (§9.4): the usage rule, not pod work. A paused
        # pinned_only engine still counts here (its runs wait / are refused
        # at creation); only a usage-rule exclusion bounces.
        return runner_may_take(assigned, created_by_id=run_creator_id, human=human, issue=issue)
    candidates = (
        Runner.objects.filter(pod=pod, owner_id__in=eligible_owner_ids)
        .exclude(status=RunnerStatus.REVOKED)
        .exclude(pod_dispatch=RunnerPodDispatch.PINNED_ONLY)
    )
    if candidates.exclude(provisioning=RunnerProvisioning.DESKTOP_BUNDLED).exists():
        return True
    # Engines: owner-only work unless the owner opted in (PO-3).
    engine_owner_q = Q(owner_id=run_creator_id) if run_creator_id is not None else Q(pk__isnull=True)
    if not human:
        engine_owner_q |= Q(owner_id__in=issue_people)
    engine_owner_q |= Q(dev_machine__engine_team_runs=True)
    return candidates.filter(provisioning=RunnerProvisioning.DESKTOP_BUNDLED).filter(engine_owner_q).exists()


def count_active(user_id, workspace_id) -> int:
    """Manually-enrolled, non-revoked runners this user holds in a workspace."""
    from pi_dash.runner.models import RunnerProvisioning

    return (
        Runner.objects.filter(owner_id=user_id, workspace_id=workspace_id)
        .exclude(status=RunnerStatus.REVOKED)
        .exclude(provisioning=RunnerProvisioning.DESKTOP_BUNDLED)
        .count()
    )


def eligible_for_assignment(runner: Runner) -> Q:
    """Convenience predicate for assertions/tests."""
    return Q(pk=runner.pk, status=RunnerStatus.ONLINE, paused_at__isnull=True)

# Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.
# DEPRECATED (2026-12-07): the Python/Django backend is deprecated and frozen.
# The active backend is rust-api/. Do not change or build on this file —
# make the change in rust-api/ instead.

"""Queued runs behind a busy runner (PDASHOSS01-419).

A project scaled from one runner to several: runs queued while the only
runner was busy must reach a runner that joins the pod, and
``dispatch_wait.reason`` must say ``runner_busy`` (not ``runner_offline``)
for a pinned runner that is online and working.
"""

from __future__ import annotations

from datetime import timedelta
from unittest.mock import patch

import pytest
from django.utils import timezone

from pi_dash.db.models.issue import Issue
from pi_dash.db.models.state import State
from pi_dash.runner.models import (
    AgentRun,
    AgentRunStatus,
    PinKind,
    Pod,
    Runner,
    RunnerPodDispatch,
    RunnerStatus,
)
from pi_dash.runner.services.issue_assignment import (
    build_dispatch_wait,
    dedicated_run_refusal,
    runner_is_offline,
)
from pi_dash.runner.services.matcher import drain_for_runner_by_id


@pytest.fixture
def pod(project):
    return Pod.default_for_project(project)


@pytest.fixture
def state(workspace, project):
    return State.objects.create(
        name="Backlog",
        group="backlog",
        workspace=workspace,
        project=project,
        sequence=1.0,
        default=True,
    )


@pytest.fixture(autouse=True)
def _stub_send_to_runner():
    with patch("pi_dash.runner.services.pubsub.send_to_runner") as mock:
        yield mock


@pytest.fixture(autouse=True)
def _run_on_commit_immediately():
    with patch("django.db.transaction.on_commit", side_effect=lambda fn, *a, **k: fn()):
        yield


def _make_runner(user, workspace, pod, name):
    return Runner.objects.create(
        owner=user,
        workspace=workspace,
        pod=pod,
        name=name,
        status=RunnerStatus.ONLINE,
        last_heartbeat_at=timezone.now(),
    )


def _make_issue(workspace, project, state, user, *, runner=None, name="An issue"):
    from crum import impersonate

    with impersonate(user):
        return Issue.objects.create(
            name=name,
            project=project,
            workspace=workspace,
            state=state,
            created_by=user,
            assigned_runner=runner,
        )


def _occupy(runner, issue, user, pod):
    """Give ``runner`` a RUNNING run on ``issue``, as the poll reports it."""
    run = AgentRun.objects.create(
        workspace=issue.workspace,
        created_by=user,
        pod=pod,
        work_item=issue,
        runner=runner,
        owner=user,
        status=AgentRunStatus.RUNNING,
        assigned_at=timezone.now(),
        prompt="busy",
    )
    Runner.objects.filter(pk=runner.pk).update(status=RunnerStatus.BUSY)
    runner.refresh_from_db()
    return run


@pytest.mark.unit
def test_never_run_issues_queued_behind_busy_runner_go_to_new_runner(db, workspace, project, create_user, pod, state):
    from pi_dash.orchestration.scheduling import dispatch_run_ai_run_with_reason

    first = _make_runner(create_user, workspace, pod, "first")
    _occupy(first, _make_issue(workspace, project, state, create_user, name="busy"), create_user, pod)

    queued = []
    for name in ("new-1", "new-2"):
        issue = _make_issue(workspace, project, state, create_user, name=name)
        run, reason = dispatch_run_ai_run_with_reason(issue, actor=create_user)
        assert run is not None, reason
        run.refresh_from_db()
        assert run.status == AgentRunStatus.QUEUED
        # No previous run: nothing to be local to, so no pin.
        assert run.pinned_runner_id is None
        assert build_dispatch_wait(run) is None
        queued.append(run)

    second = _make_runner(create_user, workspace, pod, "second")
    # The new runner's first poll drains it.
    assert drain_for_runner_by_id(second.pk) is True

    assigned = AgentRun.objects.filter(pk__in=[r.pk for r in queued], runner=second)
    assert assigned.count() == 1
    assert assigned.get().status == AgentRunStatus.ASSIGNED


@pytest.mark.unit
def test_locality_pin_on_busy_runner_goes_to_new_runner(db, workspace, project, create_user, pod, state):
    """A locality pin is a hint: an idle pod runner takes it while its runner works."""
    first = _make_runner(create_user, workspace, pod, "first")
    issue = _make_issue(workspace, project, state, create_user)
    parent = AgentRun.objects.create(
        workspace=workspace,
        created_by=create_user,
        pod=pod,
        work_item=issue,
        runner=first,
        owner=create_user,
        status=AgentRunStatus.COMPLETED,
        assigned_at=timezone.now(),
        thread_id="thread-on-first",
        prompt="earlier",
    )
    _occupy(first, _make_issue(workspace, project, state, create_user, name="busy"), create_user, pod)
    queued = AgentRun.objects.create(
        workspace=workspace,
        created_by=create_user,
        pod=pod,
        work_item=issue,
        parent_run=parent,
        pinned_runner=first,
        pin_kind=PinKind.LOCALITY,
        status=AgentRunStatus.QUEUED,
        prompt="continue",
    )
    assert build_dispatch_wait(queued)["reason"] == "runner_busy"

    second = _make_runner(create_user, workspace, pod, "second")
    assert drain_for_runner_by_id(second.pk) is True

    queued.refresh_from_db()
    parent.refresh_from_db()
    assert queued.runner_id == second.pk
    assert queued.status == AgentRunStatus.ASSIGNED
    assert queued.pinned_runner_id is None
    # The new runner has no session of the parent's to resume.
    assert parent.thread_id == ""


@pytest.mark.unit
def test_dedicated_pin_on_busy_runner_stays(db, workspace, project, create_user, pod, state):
    """A dedicated pin is the issue's choice: another runner never takes it."""
    first = _make_runner(create_user, workspace, pod, "first")
    issue = _make_issue(workspace, project, state, create_user, runner=first)
    _occupy(first, _make_issue(workspace, project, state, create_user, name="busy"), create_user, pod)
    queued = AgentRun.objects.create(
        workspace=workspace,
        created_by=create_user,
        pod=pod,
        work_item=issue,
        pinned_runner=first,
        pin_kind=PinKind.DEDICATED,
        status=AgentRunStatus.QUEUED,
        prompt="dedicated",
    )
    second = _make_runner(create_user, workspace, pod, "second")
    assert drain_for_runner_by_id(second.pk) is False
    queued.refresh_from_db()
    assert queued.status == AgentRunStatus.QUEUED
    assert queued.pinned_runner_id == first.pk


@pytest.mark.unit
def test_busy_online_runner_reports_runner_busy(db, workspace, project, create_user, pod, state):
    runner = _make_runner(create_user, workspace, pod, "worker")
    issue = _make_issue(workspace, project, state, create_user, runner=runner)
    _occupy(runner, _make_issue(workspace, project, state, create_user, name="busy"), create_user, pod)
    assert runner.status == RunnerStatus.BUSY
    assert runner_is_offline(runner) is False

    queued = AgentRun.objects.create(
        workspace=workspace,
        created_by=create_user,
        pod=pod,
        work_item=issue,
        pinned_runner=runner,
        pin_kind=PinKind.DEDICATED,
        status=AgentRunStatus.QUEUED,
        prompt="waits",
    )
    wait = build_dispatch_wait(queued, viewer=create_user)
    assert wait["reason"] == "runner_busy"
    # Busy is never a refusal (§11.1).
    assert dedicated_run_refusal(issue, human=True, user=create_user)[0] is None


@pytest.mark.unit
def test_busy_status_with_stale_heartbeat_is_offline(db, workspace, project, create_user, pod):
    runner = _make_runner(create_user, workspace, pod, "gone")
    Runner.objects.filter(pk=runner.pk).update(
        status=RunnerStatus.BUSY,
        last_heartbeat_at=timezone.now() - timezone.timedelta(minutes=10),
    )
    runner.refresh_from_db()
    assert runner_is_offline(runner) is True


def _queue_locality(issue, user, pod, pinned):
    return AgentRun.objects.create(
        workspace=issue.workspace,
        created_by=user,
        pod=pod,
        work_item=issue,
        pinned_runner=pinned,
        pin_kind=PinKind.LOCALITY,
        status=AgentRunStatus.QUEUED,
        prompt="continue",
    )


@pytest.mark.unit
def test_borrowed_pin_ranks_ahead_of_dedicated_after_a_dedicated_run(db, workspace, project, create_user, pod, state):
    """§10.2 alternation: after a dedicated run the runner owes shared work,
    and a borrowed locality pin is shared work, so it beats the next
    dedicated pin even when that one was queued first."""
    first = _make_runner(create_user, workspace, pod, "first")
    second = _make_runner(create_user, workspace, pod, "second")
    dedicated_issue = _make_issue(workspace, project, state, create_user, runner=second, name="dedicated")
    AgentRun.objects.create(
        workspace=workspace,
        created_by=create_user,
        pod=pod,
        work_item=dedicated_issue,
        runner=second,
        owner=create_user,
        pinned_runner=second,
        pin_kind=PinKind.DEDICATED,
        status=AgentRunStatus.COMPLETED,
        assigned_at=timezone.now(),
        prompt="served dedicated",
    )
    next_dedicated = AgentRun.objects.create(
        workspace=workspace,
        created_by=create_user,
        pod=pod,
        work_item=dedicated_issue,
        pinned_runner=second,
        pin_kind=PinKind.DEDICATED,
        status=AgentRunStatus.QUEUED,
        prompt="next dedicated",
    )
    _occupy(first, _make_issue(workspace, project, state, create_user, name="busy"), create_user, pod)
    borrowable = _queue_locality(_make_issue(workspace, project, state, create_user), create_user, pod, first)

    assert drain_for_runner_by_id(second.pk) is True
    borrowable.refresh_from_db()
    next_dedicated.refresh_from_db()
    assert borrowable.runner_id == second.pk
    assert next_dedicated.status == AgentRunStatus.QUEUED


@pytest.mark.unit
def test_locality_pin_on_idle_runner_is_not_borrowed(db, workspace, project, create_user, pod, state):
    first = _make_runner(create_user, workspace, pod, "first")
    queued = _queue_locality(_make_issue(workspace, project, state, create_user), create_user, pod, first)
    second = _make_runner(create_user, workspace, pod, "second")
    # ``first`` is idle (no busy-status run): its own drain will serve it.
    assert drain_for_runner_by_id(second.pk) is False
    queued.refresh_from_db()
    assert queued.status == AgentRunStatus.QUEUED
    assert queued.pinned_runner_id == first.pk


@pytest.mark.unit
@pytest.mark.parametrize(
    ("status", "silent_for"),
    [(RunnerStatus.BUSY, timedelta(minutes=10)), (RunnerStatus.OFFLINE, timedelta(0))],
)
def test_locality_pin_on_silent_runner_is_not_borrowed(
    db, workspace, project, create_user, pod, state, status, silent_for
):
    """A silent runner's stale RUNNING row is no proof it is working.

    Its locality pins wait for the offline pin-release sweep and its grace
    period rather than being borrowed at once.
    """
    first = _make_runner(create_user, workspace, pod, "first")
    _occupy(first, _make_issue(workspace, project, state, create_user, name="busy"), create_user, pod)
    Runner.objects.filter(pk=first.pk).update(status=status, last_heartbeat_at=timezone.now() - silent_for)
    queued = _queue_locality(_make_issue(workspace, project, state, create_user), create_user, pod, first)
    second = _make_runner(create_user, workspace, pod, "second")
    assert drain_for_runner_by_id(second.pk) is False
    queued.refresh_from_db()
    assert queued.status == AgentRunStatus.QUEUED
    assert queued.pinned_runner_id == first.pk


@pytest.mark.unit
def test_pinned_only_runner_does_not_borrow(db, workspace, project, create_user, pod, state):
    first = _make_runner(create_user, workspace, pod, "first")
    _occupy(first, _make_issue(workspace, project, state, create_user, name="busy"), create_user, pod)
    queued = _queue_locality(_make_issue(workspace, project, state, create_user), create_user, pod, first)
    second = _make_runner(create_user, workspace, pod, "second")
    Runner.objects.filter(pk=second.pk).update(pod_dispatch=RunnerPodDispatch.PINNED_ONLY)
    assert drain_for_runner_by_id(second.pk) is False
    queued.refresh_from_db()
    assert queued.status == AgentRunStatus.QUEUED
    assert queued.pinned_runner_id == first.pk


@pytest.mark.unit
def test_dedicated_wait_counts_borrowable_pin_ahead(db, workspace, project, create_user, pod, state):
    """``runs_ahead`` matches the matcher: after a dedicated run, a busy
    runner's borrowable locality pin is the shared run served first."""
    first = _make_runner(create_user, workspace, pod, "first")
    second = _make_runner(create_user, workspace, pod, "second")
    dedicated_issue = _make_issue(workspace, project, state, create_user, runner=second, name="dedicated")
    AgentRun.objects.create(
        workspace=workspace,
        created_by=create_user,
        pod=pod,
        work_item=dedicated_issue,
        runner=second,
        owner=create_user,
        pinned_runner=second,
        pin_kind=PinKind.DEDICATED,
        status=AgentRunStatus.COMPLETED,
        assigned_at=timezone.now(),
        prompt="served dedicated",
    )
    next_dedicated = AgentRun.objects.create(
        workspace=workspace,
        created_by=create_user,
        pod=pod,
        work_item=dedicated_issue,
        pinned_runner=second,
        pin_kind=PinKind.DEDICATED,
        status=AgentRunStatus.QUEUED,
        prompt="next dedicated",
    )
    _occupy(first, _make_issue(workspace, project, state, create_user, name="busy"), create_user, pod)
    queued = _queue_locality(_make_issue(workspace, project, state, create_user), create_user, pod, first)
    wait = build_dispatch_wait(next_dedicated, viewer=create_user)
    assert wait["runs_ahead"] == 1
    assert wait["reason"] == "runner_busy"

    # Once the pin is served, nothing is ahead.
    assert drain_for_runner_by_id(second.pk) is True
    queued.refresh_from_db()
    assert queued.runner_id == second.pk
    AgentRun.objects.filter(pk=queued.pk).update(status=AgentRunStatus.COMPLETED)
    second.refresh_from_db()
    Runner.objects.filter(pk=second.pk).update(status=RunnerStatus.ONLINE)
    next_dedicated.refresh_from_db()
    assert build_dispatch_wait(next_dedicated, viewer=create_user)["runs_ahead"] == 0


@pytest.mark.unit
def test_drain_pod_takes_borrowed_pin_and_drops_it(db, workspace, project, create_user, pod, state):
    from pi_dash.runner.services.matcher import drain_pod

    first = _make_runner(create_user, workspace, pod, "first")
    _occupy(first, _make_issue(workspace, project, state, create_user, name="busy"), create_user, pod)
    queued = _queue_locality(_make_issue(workspace, project, state, create_user), create_user, pod, first)
    second = _make_runner(create_user, workspace, pod, "second")

    assert drain_pod(pod) == 1
    queued.refresh_from_db()
    assert queued.runner_id == second.pk
    assert queued.status == AgentRunStatus.ASSIGNED
    assert queued.pinned_runner_id is None


def _dedicated_runner_after_dedicated_run(create_user, workspace, project, state, pod, name="dedicated-runner"):
    """A runner whose last run was dedicated, with its next dedicated run queued."""
    runner = _make_runner(create_user, workspace, pod, name)
    dedicated_issue = _make_issue(workspace, project, state, create_user, runner=runner, name="dedicated")
    AgentRun.objects.create(
        workspace=workspace,
        created_by=create_user,
        pod=pod,
        work_item=dedicated_issue,
        runner=runner,
        owner=create_user,
        pinned_runner=runner,
        pin_kind=PinKind.DEDICATED,
        status=AgentRunStatus.COMPLETED,
        assigned_at=timezone.now(),
        prompt="served dedicated",
    )
    next_dedicated = AgentRun.objects.create(
        workspace=workspace,
        created_by=create_user,
        pod=pod,
        work_item=dedicated_issue,
        pinned_runner=runner,
        pin_kind=PinKind.DEDICATED,
        status=AgentRunStatus.QUEUED,
        prompt="next dedicated",
    )
    return runner, next_dedicated


@pytest.mark.unit
def test_pinned_only_dedicated_wait_does_not_count_borrowable_pin(db, workspace, project, create_user, pod, state):
    """PDASHOSS01-425: a ``pinned_only`` runner never borrows, so another
    runner's locality pin is not ahead of its next dedicated run."""
    first = _make_runner(create_user, workspace, pod, "first")
    second, next_dedicated = _dedicated_runner_after_dedicated_run(create_user, workspace, project, state, pod)
    Runner.objects.filter(pk=second.pk).update(pod_dispatch=RunnerPodDispatch.PINNED_ONLY)
    _occupy(first, _make_issue(workspace, project, state, create_user, name="busy"), create_user, pod)
    _queue_locality(_make_issue(workspace, project, state, create_user), create_user, pod, first)

    next_dedicated.refresh_from_db()
    wait = build_dispatch_wait(next_dedicated, viewer=create_user)
    assert wait["runs_ahead"] == 0
    assert wait["reason"] == "dispatching"

    # The matcher agrees: the dedicated run is what the runner takes next.
    assert drain_for_runner_by_id(second.pk) is True
    next_dedicated.refresh_from_db()
    assert next_dedicated.runner_id == second.pk


@pytest.mark.unit
def test_dedicated_wait_does_not_count_pin_the_runner_may_not_use(db, workspace, project, create_user, pod, state):
    """PDASHOSS01-425: a borrowable pin that fails the dedicated runner's
    usage rule is not ahead of its next dedicated run."""
    from pi_dash.db.models.user import User

    stranger = User.objects.create(email="stranger@example.com", username="stranger", first_name="S", last_name="T")
    first = _make_runner(stranger, workspace, pod, "first")
    second, next_dedicated = _dedicated_runner_after_dedicated_run(create_user, workspace, project, state, pod)
    _occupy(first, _make_issue(workspace, project, state, stranger, name="busy"), stranger, pod)
    # The stranger's own issue and run: ``second`` (private, another owner)
    # may not take it.
    _queue_locality(_make_issue(workspace, project, state, stranger), stranger, pod, first)

    next_dedicated.refresh_from_db()
    wait = build_dispatch_wait(next_dedicated, viewer=create_user)
    assert wait["runs_ahead"] == 0
    assert wait["reason"] == "dispatching"

    assert drain_for_runner_by_id(second.pk) is True
    next_dedicated.refresh_from_db()
    assert next_dedicated.runner_id == second.pk


@pytest.mark.unit
@pytest.mark.parametrize("pinned_first", [True, False])
def test_drain_pod_rechecks_idle_runner_after_a_claim_makes_a_pin_borrowable(
    db, workspace, project, create_user, pod, state, pinned_first
):
    """PDASHOSS01-425: two idle runners, two runs locality-pinned to one of
    them. Whatever the heartbeat order, one drain assigns both: once the
    pinned runner claims one run, the other becomes borrowable."""
    from pi_dash.runner.services.matcher import drain_pod

    now = timezone.now()
    pinned = _make_runner(create_user, workspace, pod, "pinned")
    other = _make_runner(create_user, workspace, pod, "other")
    # drain_pod visits idle runners by most recent heartbeat first.
    Runner.objects.filter(pk=pinned.pk).update(last_heartbeat_at=now if pinned_first else now - timedelta(seconds=5))
    Runner.objects.filter(pk=other.pk).update(last_heartbeat_at=now - timedelta(seconds=5) if pinned_first else now)
    runs = [
        _queue_locality(
            _make_issue(workspace, project, state, create_user, name=f"pinned-{i}"), create_user, pod, pinned
        )
        for i in range(2)
    ]

    assert drain_pod(pod) == 2
    for run in runs:
        run.refresh_from_db()
        assert run.status == AgentRunStatus.ASSIGNED
    assert {run.runner_id for run in runs} == {pinned.pk, other.pk}
    # The pinned runner served the older pin, as on a single-runner pod.
    assert runs[0].runner_id == pinned.pk


@pytest.mark.unit
@pytest.mark.parametrize(
    ("pod_dispatch", "expected_ahead"),
    [(RunnerPodDispatch.POD_MEMBER, 1), (RunnerPodDispatch.PINNED_ONLY, 0)],
)
def test_dedicated_wait_counts_unpinned_pod_work_only_for_a_pod_member(
    db, workspace, project, create_user, pod, state, pod_dispatch, expected_ahead
):
    """PDASHOSS01-425 (design §14.3, "a shared run it takes first"): the
    unpinned half of the shared run is gated like the borrowed pin. A
    ``pod_member`` takes the unpinned run before its next dedicated one; a
    ``pinned_only`` runner never takes it, so it is not ahead."""
    runner, next_dedicated = _dedicated_runner_after_dedicated_run(create_user, workspace, project, state, pod)
    Runner.objects.filter(pk=runner.pk).update(pod_dispatch=pod_dispatch)
    unpinned = AgentRun.objects.create(
        workspace=workspace,
        created_by=create_user,
        pod=pod,
        work_item=_make_issue(workspace, project, state, create_user, name="pod work"),
        status=AgentRunStatus.QUEUED,
        prompt="unpinned",
    )

    next_dedicated.refresh_from_db()
    assert build_dispatch_wait(next_dedicated, viewer=create_user)["runs_ahead"] == expected_ahead

    # The matcher agrees on what the runner takes next.
    assert drain_for_runner_by_id(runner.pk) is True
    taken = unpinned if expected_ahead else next_dedicated
    taken.refresh_from_db()
    assert taken.runner_id == runner.pk

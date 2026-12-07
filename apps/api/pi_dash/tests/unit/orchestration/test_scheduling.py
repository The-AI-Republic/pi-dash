# Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.
# DEPRECATED (2026-12-07): the Python/Django backend is deprecated and frozen.
# The active backend is rust-api/. Do not change or build on this file —
# make the change in rust-api/ instead.

"""Tests for ``pi_dash.orchestration.scheduling`` (PR B/C)."""

from __future__ import annotations

from unittest import mock

import pytest
from crum import impersonate
from django.utils import timezone

from pi_dash.db.models import Issue, Project, State
from pi_dash.db.models.issue_agent_ticker import (
    INFINITE_MAX_TICKS,
    IssueAgentTicker,
    TickerDisarmReason,
)
from pi_dash.orchestration import scheduling
from pi_dash.prompting.seed import seed_default_template
from pi_dash.runner.models import AgentRun, AgentRunStatus


@pytest.fixture
def seeded(db):
    seed_default_template()


@pytest.fixture
def project(db, workspace, create_user):
    with impersonate(create_user):
        return Project.objects.create(
            name="Web",
            identifier="WEB",
            workspace=workspace,
            created_by=create_user,
        )


@pytest.fixture
def states(project, create_user):
    with impersonate(create_user):
        return {
            "todo": State.objects.create(
                name="Todo", project=project, group="unstarted"
            ),
            "in_progress": State.objects.create(
                name="In Progress", project=project, group="started"
            ),
            "paused": State.objects.create(
                name="Paused", project=project, group="backlog"
            ),
            "done": State.objects.create(
                name="Done", project=project, group="completed"
            ),
        }


@pytest.fixture
def issue(workspace, project, states, create_user):
    """Create the issue in Todo so the state-transition signal does not
    auto-create an ``AgentRun`` or auto-arm a schedule. Tests that need
    the issue in In Progress should transition it explicitly via
    ``Issue.all_objects.filter(...).update(...)`` (which bypasses the
    signal) and then call the scheduling primitives directly."""
    with impersonate(create_user):
        return Issue.objects.create(
            name="Task",
            workspace=workspace,
            project=project,
            state=states["todo"],
            created_by=create_user,
        )


def _to_in_progress(issue, states):
    """Bypass the post_save signal so tests stay deterministic."""
    Issue.all_objects.filter(pk=issue.pk).update(state=states["in_progress"])
    issue.refresh_from_db()


@pytest.fixture
def runner_for_workspace(db, workspace, project, create_user):
    from pi_dash.runner.models import Pod, Runner, RunnerStatus

    pod = Pod.default_for_project(project)
    return Runner.objects.create(
        owner=create_user,
        workspace=workspace,
        pod=pod,
        name="agentA",
        status=RunnerStatus.ONLINE,
        last_heartbeat_at=timezone.now(),
    )


@pytest.fixture(autouse=True)
def stub_drain(monkeypatch):
    from pi_dash.runner.services import matcher

    drain_mock = mock.Mock()
    monkeypatch.setattr(matcher, "drain_pod_by_id", drain_mock)
    monkeypatch.setattr(
        "django.db.transaction.on_commit",
        lambda fn, **kw: fn(),
    )
    return drain_mock


# ---------------------------------------------------------------------------
# arm_ticker
# ---------------------------------------------------------------------------


@pytest.mark.unit
def test_arm_ticker_creates_row_and_sets_next_run_at(seeded, issue, states):
    _to_in_progress(issue, states)
    sched = scheduling.arm_ticker(issue)
    assert sched.used == 0
    assert sched.next_run_at is not None
    assert sched.next_run_at > timezone.now()
    assert sched.enabled is True


@pytest.mark.unit
def test_arm_ticker_is_idempotent_and_never_resets_used(seeded, issue, states):
    """One clock per issue: re-arming re-times the clock but the pool
    counter is for the life of the issue (design §5.2)."""
    _to_in_progress(issue, states)
    sched = scheduling.arm_ticker(issue)
    sched.used = 5
    sched.save(update_fields=["used"])
    again = scheduling.arm_ticker(issue)
    assert again.used == 5
    assert again.enabled is True
    assert again.pk == sched.pk  # one row per issue


@pytest.mark.unit
def test_arm_ticker_respects_user_disabled(seeded, issue, states):
    _to_in_progress(issue, states)
    IssueAgentTicker.objects.create(issue=issue, user_disabled=True)
    sched = scheduling.arm_ticker(issue)
    assert sched.user_disabled is True
    assert sched.enabled is False


@pytest.mark.unit
def test_arm_ticker_respects_project_disabled(seeded, issue, project, states):
    _to_in_progress(issue, states)
    project.agent_ticking_enabled = False
    project.save(update_fields=["agent_ticking_enabled"])
    sched = scheduling.arm_ticker(issue)
    assert sched.enabled is False


@pytest.mark.unit
def test_arm_ticker_dispatch_immediate_false_does_not_dispatch(
    seeded, issue, states, runner_for_workspace
):
    """``dispatch_immediate=False`` is a documentation flag — arming itself
    never creates a run regardless of value."""
    _to_in_progress(issue, states)
    scheduling.arm_ticker(issue, dispatch_immediate=False)
    assert AgentRun.objects.filter(work_item=issue).count() == 0


# ---------------------------------------------------------------------------
# disarm_ticker
# ---------------------------------------------------------------------------


@pytest.mark.unit
def test_disarm_ticker_idempotent(seeded, issue, states):
    _to_in_progress(issue, states)
    scheduling.arm_ticker(issue)
    scheduling.disarm_ticker(issue)
    sched = IssueAgentTicker.objects.get(issue=issue)
    assert sched.enabled is False
    # Calling again is a no-op.
    scheduling.disarm_ticker(issue)
    sched.refresh_from_db()
    assert sched.enabled is False


@pytest.mark.unit
def test_disarm_ticker_with_no_row_returns_none(seeded, issue):
    """No state transition has happened, so no schedule row exists yet."""
    assert IssueAgentTicker.objects.filter(issue=issue).exists() is False
    assert scheduling.disarm_ticker(issue) is None


# ---------------------------------------------------------------------------
# reset_ticker_after_comment_and_run
# ---------------------------------------------------------------------------


@pytest.mark.unit
def test_comment_and_run_is_free_and_retimes_the_clock(seeded, issue, states):
    """Human-started runs never touch the pool; the clock is re-timed only
    while budget remains."""
    _to_in_progress(issue, states)
    sched = scheduling.arm_ticker(issue)
    sched.used = 7
    sched.save(update_fields=["used"])
    out = scheduling.reset_ticker_after_comment_and_run(issue)
    assert out.used == 7
    assert out.enabled is True
    assert out.next_run_at > timezone.now()


@pytest.mark.unit
def test_comment_and_run_on_spent_pool_leaves_clock_stopped(seeded, issue, states):
    _to_in_progress(issue, states)
    sched = scheduling.arm_ticker(issue)
    sched.used = sched.effective_max_ticks()
    sched.save(update_fields=["used"])
    out = scheduling.reset_ticker_after_comment_and_run(issue)
    assert out.used == sched.used
    assert out.enabled is False
    assert out.disarm_reason == TickerDisarmReason.POOL_SPENT


# ---------------------------------------------------------------------------
# dispatch_continuation_run
# ---------------------------------------------------------------------------


def _make_paused_run(issue, runner, *, thread_id="sess_xyz"):
    return AgentRun.objects.create(
        workspace=issue.workspace,
        owner=runner.owner,
        pod=runner.pod,
        work_item=issue,
        runner=runner,
        thread_id=thread_id,
        status=AgentRunStatus.PAUSED_AWAITING_INPUT,
        prompt="prior work",
        started_at=timezone.now() - timezone.timedelta(minutes=5),
    )


@pytest.mark.unit
def test_dispatch_continuation_run_blocked_by_active_run(
    seeded, issue, states, runner_for_workspace, create_user
):
    _to_in_progress(issue, states)
    AgentRun.objects.create(
        workspace=issue.workspace,
        created_by=create_user,
        pod=runner_for_workspace.pod,
        work_item=issue,
        runner=runner_for_workspace,
        status=AgentRunStatus.RUNNING,
        prompt="working",
        started_at=timezone.now(),
    )
    run = scheduling.dispatch_continuation_run(
        issue, triggered_by=scheduling.TRIGGER_TICK
    )
    assert run is None


@pytest.mark.unit
def test_dispatch_continuation_run_skips_when_no_prior(seeded, issue, states):
    _to_in_progress(issue, states)
    run = scheduling.dispatch_continuation_run(
        issue, triggered_by=scheduling.TRIGGER_TICK
    )
    assert run is None


@pytest.mark.unit
def test_dispatch_continuation_run_creates_pinned_continuation(
    seeded, issue, states, runner_for_workspace
):
    _to_in_progress(issue, states)
    prior = _make_paused_run(issue, runner_for_workspace)
    run = scheduling.dispatch_continuation_run(
        issue, triggered_by=scheduling.TRIGGER_TICK
    )
    assert run is not None
    assert run.parent_run_id == prior.pk
    assert run.status == AgentRunStatus.QUEUED


# ---------------------------------------------------------------------------
# maybe_apply_deferred_pause
# ---------------------------------------------------------------------------


@pytest.mark.unit
def test_deferred_pause_skips_when_schedule_still_enabled(
    seeded, issue, states, runner_for_workspace, create_user
):
    _to_in_progress(issue, states)
    scheduling.arm_ticker(issue)
    run = AgentRun.objects.create(
        workspace=issue.workspace,
        created_by=create_user,
        pod=runner_for_workspace.pod,
        work_item=issue,
        status=AgentRunStatus.COMPLETED,
        prompt="x",
    )
    applied = scheduling.maybe_apply_deferred_pause(run)
    assert applied is False
    issue.refresh_from_db()
    assert issue.state == states["in_progress"]


@pytest.mark.unit
def test_deferred_pause_applies_when_cap_hit_and_no_active_runs(
    seeded, issue, states, runner_for_workspace, create_user
):
    _to_in_progress(issue, states)
    sched = scheduling.arm_ticker(issue)
    sched.enabled = False
    sched.disarm_reason = TickerDisarmReason.CAP_HIT
    sched.save(update_fields=["enabled", "disarm_reason"])
    run = AgentRun.objects.create(
        workspace=issue.workspace,
        created_by=create_user,
        pod=runner_for_workspace.pod,
        work_item=issue,
        status=AgentRunStatus.COMPLETED,
        prompt="x",
    )
    applied = scheduling.maybe_apply_deferred_pause(run)
    assert applied is True
    issue.refresh_from_db()
    assert issue.state == states["paused"]


@pytest.mark.unit
def test_deferred_pause_skips_when_issue_is_in_review(
    seeded, issue, states, runner_for_workspace, create_user
):
    """When the *review* budget is exhausted the issue must stay In Review
    for a human to close — the review phase is excluded from the cap-hit
    auto-pause (PDASHOSS01-68). Even with a Paused state available and the
    CAP_HIT reason set, an In Review issue is left in place."""
    with impersonate(create_user):
        in_review = State.objects.create(
            name="In Review", project=issue.project, group="review"
        )
    Issue.all_objects.filter(pk=issue.pk).update(state=in_review)
    issue.refresh_from_db()
    sched = scheduling.arm_ticker(issue)
    sched.enabled = False
    sched.disarm_reason = TickerDisarmReason.CAP_HIT
    sched.save(update_fields=["enabled", "disarm_reason"])
    run = AgentRun.objects.create(
        workspace=issue.workspace,
        created_by=create_user,
        pod=runner_for_workspace.pod,
        work_item=issue,
        status=AgentRunStatus.COMPLETED,
        prompt="x",
    )
    applied = scheduling.maybe_apply_deferred_pause(run)
    assert applied is False
    issue.refresh_from_db()
    assert issue.state == in_review


@pytest.mark.unit
def test_deferred_pause_skips_when_issue_is_in_test(
    seeded, issue, states, runner_for_workspace, create_user
):
    """The §4.5 carve-out (PDASHOSS01-80): a cap-exhausted In Test issue
    must **stay In Test** for a human, NOT auto-move to Paused. Without the
    TEST arm in ``maybe_apply_deferred_pause`` this issue would silently
    fall through to the non-review path and be auto-paused."""
    with impersonate(create_user):
        in_test = State.objects.create(
            name="In Test", project=issue.project, group="test"
        )
    Issue.all_objects.filter(pk=issue.pk).update(state=in_test)
    issue.refresh_from_db()
    sched = scheduling.arm_ticker(issue)
    sched.enabled = False
    sched.disarm_reason = TickerDisarmReason.CAP_HIT
    sched.save(update_fields=["enabled", "disarm_reason"])
    run = AgentRun.objects.create(
        workspace=issue.workspace,
        created_by=create_user,
        pod=runner_for_workspace.pod,
        work_item=issue,
        status=AgentRunStatus.COMPLETED,
        prompt="x",
    )
    applied = scheduling.maybe_apply_deferred_pause(run)
    assert applied is False
    issue.refresh_from_db()
    assert issue.state == in_test


@pytest.mark.unit
def test_deferred_pause_still_applies_for_in_progress(
    seeded, issue, states, runner_for_workspace, create_user
):
    """Regression guard for the carve-out: In Progress cap-hit STILL
    auto-pauses (the TEST/REVIEW carve-out must not over-reach)."""
    _to_in_progress(issue, states)
    sched = scheduling.arm_ticker(issue)
    sched.enabled = False
    sched.disarm_reason = TickerDisarmReason.CAP_HIT
    sched.save(update_fields=["enabled", "disarm_reason"])
    run = AgentRun.objects.create(
        workspace=issue.workspace,
        created_by=create_user,
        pod=runner_for_workspace.pod,
        work_item=issue,
        status=AgentRunStatus.COMPLETED,
        prompt="x",
    )
    applied = scheduling.maybe_apply_deferred_pause(run)
    assert applied is True
    issue.refresh_from_db()
    assert issue.state == states["paused"]


@pytest.mark.unit
def test_interval_follows_the_stage_but_the_pool_does_not(
    seeded, issue, project, create_user
):
    """Each stage keeps its own interval; the cap is one pool per issue."""
    with impersonate(create_user):
        in_test = State.objects.create(
            name="In Test", project=project, group="test"
        )
    project.agent_default_interval_seconds = 43200
    project.agent_default_max_ticks = 10
    project.agent_review_default_interval_seconds = 10800
    project.agent_test_default_interval_seconds = 7200
    project.save()
    Issue.all_objects.filter(pk=issue.pk).update(state=in_test)
    issue.refresh_from_db()
    sched = scheduling.arm_ticker(issue)
    assert sched.disarm_reason == TickerDisarmReason.NONE
    assert sched.effective_interval_seconds() == 7200
    assert sched.effective_max_ticks() == 10


@pytest.mark.unit
def test_re_tick_in_test_grants_to_the_shared_pool(
    seeded, issue, project, create_user
):
    """A Re-tick while In Test adds to the one pool the issue has — there is
    no per-stage column for a grant to land on (or leak from)."""
    with impersonate(create_user):
        in_test = State.objects.create(
            name="In Test", project=project, group="test"
        )
    Issue.all_objects.filter(pk=issue.pk).update(state=in_test)
    issue.refresh_from_db()
    project.agent_default_max_ticks = 3
    project.save(update_fields=["agent_default_max_ticks"])

    sched = scheduling.arm_ticker(issue)
    sched.used = 3  # exhausted
    sched.save(update_fields=["used"])

    with mock.patch.object(scheduling, "dispatch_run_ai_run", return_value=mock.Mock(name="run")):
        result = scheduling.re_tick_ticker(issue)
    assert result["granted"] is True

    sched.refresh_from_db()
    # Re-tick grants one whole pool (= agent_default_max_ticks), not a fixed 3.
    assert sched.granted == 3
    assert sched.effective_max_ticks() == 6


@pytest.mark.unit
@pytest.mark.parametrize(
    "reason", [TickerDisarmReason.STOP_SIGNAL, TickerDisarmReason.TERMINAL_SIGNAL]
)
def test_deferred_pause_skips_when_disarmed_by_a_signal(
    seeded, issue, states, runner_for_workspace, create_user, reason
):
    """A stop-signal disarm (or a legacy terminal-signal row) must NOT
    cascade into auto-Pause."""
    _to_in_progress(issue, states)
    sched = scheduling.arm_ticker(issue)
    sched.enabled = False
    sched.disarm_reason = reason
    sched.save(update_fields=["enabled", "disarm_reason"])
    run = AgentRun.objects.create(
        workspace=issue.workspace,
        created_by=create_user,
        pod=runner_for_workspace.pod,
        work_item=issue,
        status=AgentRunStatus.COMPLETED,
        prompt="x",
    )
    applied = scheduling.maybe_apply_deferred_pause(run)
    assert applied is False
    issue.refresh_from_db()
    assert issue.state == states["in_progress"]


@pytest.mark.unit
def test_deferred_pause_skips_when_other_active_run_exists(
    seeded, issue, states, runner_for_workspace, create_user
):
    _to_in_progress(issue, states)
    sched = scheduling.arm_ticker(issue)
    sched.enabled = False
    sched.disarm_reason = TickerDisarmReason.CAP_HIT
    sched.save(update_fields=["enabled", "disarm_reason"])
    AgentRun.objects.create(
        workspace=issue.workspace,
        created_by=create_user,
        pod=runner_for_workspace.pod,
        work_item=issue,
        status=AgentRunStatus.RUNNING,
        prompt="still working",
        started_at=timezone.now(),
    )
    terminated = AgentRun.objects.create(
        workspace=issue.workspace,
        created_by=create_user,
        pod=runner_for_workspace.pod,
        work_item=issue,
        status=AgentRunStatus.COMPLETED,
        prompt="finished",
    )
    applied = scheduling.maybe_apply_deferred_pause(terminated)
    assert applied is False
    issue.refresh_from_db()
    assert issue.state == states["in_progress"]


# ---------------------------------------------------------------------------
# maybe_disarm_on_terminal_signal — stops only on an explicit stop signal
# ---------------------------------------------------------------------------


@pytest.mark.unit
def test_disarm_only_on_stop_signal_not_on_completed(
    seeded, issue, states, runner_for_workspace, create_user
):
    """A ``completed`` (legacy alias for ``done``) without ``stop_ticking``
    is informational: the clock keeps ticking (PDASHOSS01-247)."""
    _to_in_progress(issue, states)
    sched = scheduling.arm_ticker(issue)
    assert sched.enabled is True
    run = AgentRun.objects.create(
        workspace=issue.workspace,
        created_by=create_user,
        pod=runner_for_workspace.pod,
        work_item=issue,
        status=AgentRunStatus.COMPLETED,
        done_payload={"status": "completed", "summary": "looks good"},
        prompt="x",
    )
    applied = scheduling.maybe_disarm_on_terminal_signal(run)
    assert applied is False
    sched.refresh_from_db()
    assert sched.enabled is True
    assert sched.disarm_reason == TickerDisarmReason.NONE


@pytest.mark.unit
def test_disarm_on_stop_signal(
    seeded, issue, states, runner_for_workspace, create_user
):
    _to_in_progress(issue, states)
    sched = scheduling.arm_ticker(issue)
    run = AgentRun.objects.create(
        workspace=issue.workspace,
        created_by=create_user,
        pod=runner_for_workspace.pod,
        work_item=issue,
        status=AgentRunStatus.COMPLETED,
        done_payload={"status": "waiting_on_human", "stop_ticking": True},
        prompt="x",
    )
    applied = scheduling.maybe_disarm_on_terminal_signal(run)
    assert applied is True
    sched.refresh_from_db()
    assert sched.enabled is False
    assert sched.disarm_reason == TickerDisarmReason.STOP_SIGNAL


@pytest.mark.unit
def test_blocked_without_stop_signal_keeps_ticking(
    seeded, issue, states, runner_for_workspace, create_user
):
    _to_in_progress(issue, states)
    sched = scheduling.arm_ticker(issue)
    run = AgentRun.objects.create(
        workspace=issue.workspace,
        created_by=create_user,
        pod=runner_for_workspace.pod,
        work_item=issue,
        status=AgentRunStatus.BLOCKED,
        done_payload={"status": "blocked", "reason": "needs human"},
        prompt="x",
    )
    applied = scheduling.maybe_disarm_on_terminal_signal(run)
    assert applied is False
    sched.refresh_from_db()
    assert sched.enabled is True


@pytest.mark.unit
def test_legacy_noop_keeps_ticking_in_every_kind(
    seeded, issue, states, runner_for_workspace, create_user
):
    """The legacy ``noop`` status means "nothing changed" — informational
    in every stage now; a review that found nothing new keeps ticking and
    the budget bounds the cost."""
    _to_in_progress(issue, states)
    sched = scheduling.arm_ticker(issue)
    impl = AgentRun.objects.create(
        workspace=issue.workspace,
        created_by=create_user,
        pod=runner_for_workspace.pod,
        work_item=issue,
        status=AgentRunStatus.COMPLETED,
        phase_kind="coding-task",
        done_payload={"status": "noop"},
        prompt="x",
    )
    assert scheduling.maybe_disarm_on_terminal_signal(impl) is False
    sched.refresh_from_db()
    assert sched.enabled is True

    with impersonate(issue.created_by):
        in_review = State.objects.create(name="In Review", project=issue.project, group="review")
    Issue.all_objects.filter(pk=issue.pk).update(state=in_review)
    issue.refresh_from_db()
    review = AgentRun.objects.create(
        workspace=issue.workspace,
        created_by=create_user,
        pod=runner_for_workspace.pod,
        work_item=issue,
        status=AgentRunStatus.COMPLETED,
        phase_kind="review",
        done_payload={"status": "noop"},
        prompt="x",
    )
    assert scheduling.maybe_disarm_on_terminal_signal(review) is False
    sched.refresh_from_db()
    assert sched.enabled is True


@pytest.mark.unit
def test_paused_run_keeps_ticking_without_stop_signal(
    seeded, issue, states, runner_for_workspace, create_user
):
    """A paused run asked the human something: ``waiting_on_human`` is
    informational and the clock keeps ticking; a Comment & Run re-engages
    sooner."""
    _to_in_progress(issue, states)
    sched = scheduling.arm_ticker(issue)
    run = AgentRun.objects.create(
        workspace=issue.workspace,
        created_by=create_user,
        pod=runner_for_workspace.pod,
        work_item=issue,
        status=AgentRunStatus.PAUSED_AWAITING_INPUT,
        done_payload={"status": "paused", "question": "?"},
        prompt="x",
    )
    applied = scheduling.maybe_disarm_on_terminal_signal(run)
    assert applied is False
    sched.refresh_from_db()
    assert sched.enabled is True


@pytest.mark.unit
def test_disarm_on_stop_signal_idempotent(
    seeded, issue, states, runner_for_workspace, create_user
):
    """Running the hook twice in a row is safe; the second call is a
    no-op because the ticker is already disabled."""
    _to_in_progress(issue, states)
    scheduling.arm_ticker(issue)
    run = AgentRun.objects.create(
        workspace=issue.workspace,
        created_by=create_user,
        pod=runner_for_workspace.pod,
        work_item=issue,
        status=AgentRunStatus.COMPLETED,
        done_payload={"status": "done", "stop_ticking": True},
        prompt="x",
    )
    assert scheduling.maybe_disarm_on_terminal_signal(run) is True
    sched = IssueAgentTicker.objects.get(issue=issue)
    assert sched.enabled is False
    assert sched.disarm_reason == TickerDisarmReason.STOP_SIGNAL
    # Second call is a no-op because the ticker is already disabled —
    # this is what protects the cap-hit auto-pause path.
    assert scheduling.maybe_disarm_on_terminal_signal(run) is False
    sched.refresh_from_db()
    assert sched.enabled is False
    assert sched.disarm_reason == TickerDisarmReason.STOP_SIGNAL


@pytest.mark.unit
def test_stop_signal_preserves_cap_hit_reason(
    seeded, issue, states, runner_for_workspace, create_user
):
    """Critical race: cap-hit fires during a tick, the dispatched run
    later yields with ``stop_ticking``. The disarm hook must NOT
    overwrite the CAP_HIT reason or the auto-pause path is skipped."""
    _to_in_progress(issue, states)
    sched = scheduling.arm_ticker(issue)
    sched.enabled = False
    sched.disarm_reason = TickerDisarmReason.CAP_HIT
    sched.save(update_fields=["enabled", "disarm_reason"])
    run = AgentRun.objects.create(
        workspace=issue.workspace,
        created_by=create_user,
        pod=runner_for_workspace.pod,
        work_item=issue,
        status=AgentRunStatus.COMPLETED,
        done_payload={"status": "done", "stop_ticking": True},
        prompt="x",
    )
    applied = scheduling.maybe_disarm_on_terminal_signal(run)
    assert applied is False
    sched.refresh_from_db()
    assert sched.enabled is False
    assert sched.disarm_reason == TickerDisarmReason.CAP_HIT
    # Now the deferred-pause hook runs (consumer-ordering) and the
    # CAP_HIT path correctly fires the auto-pause.
    assert scheduling.maybe_apply_deferred_pause(run) is True
    issue.refresh_from_db()
    assert issue.state == states["paused"]


@pytest.mark.unit
def test_stop_signal_then_deferred_pause_does_not_auto_pause(
    seeded, issue, states, runner_for_workspace, create_user
):
    """The combined ordering used by the runner consumer (signal disarm
    before deferred pause) must NOT cascade into auto-Pause."""
    _to_in_progress(issue, states)
    scheduling.arm_ticker(issue)
    run = AgentRun.objects.create(
        workspace=issue.workspace,
        created_by=create_user,
        pod=runner_for_workspace.pod,
        work_item=issue,
        status=AgentRunStatus.COMPLETED,
        done_payload={"status": "done", "stop_ticking": True},
        prompt="x",
    )
    scheduling.maybe_disarm_on_terminal_signal(run)
    sched = IssueAgentTicker.objects.get(issue=issue)
    assert sched.disarm_reason == TickerDisarmReason.STOP_SIGNAL
    applied = scheduling.maybe_apply_deferred_pause(run)
    assert applied is False
    issue.refresh_from_db()
    assert issue.state == states["in_progress"]


@pytest.mark.unit
@pytest.mark.parametrize(
    "reason", [TickerDisarmReason.STOP_SIGNAL, TickerDisarmReason.TERMINAL_SIGNAL]
)
def test_arm_ticker_clears_disarm_reason(seeded, issue, states, reason):
    _to_in_progress(issue, states)
    sched = scheduling.arm_ticker(issue)
    sched.disarm_reason = reason
    sched.enabled = False
    sched.save(update_fields=["disarm_reason", "enabled"])
    sched = scheduling.arm_ticker(issue)
    assert sched.enabled is True
    assert sched.disarm_reason == TickerDisarmReason.NONE


@pytest.mark.unit
def test_disarm_ticker_persists_reason(seeded, issue, states):
    _to_in_progress(issue, states)
    scheduling.arm_ticker(issue)
    out = scheduling.disarm_ticker(issue, reason=TickerDisarmReason.CAP_HIT)
    assert out.enabled is False
    assert out.disarm_reason == TickerDisarmReason.CAP_HIT


# ---------------------------------------------------------------------------
# re_tick_ticker
# ---------------------------------------------------------------------------


def _exhaust(sched, cap):
    """Drive a ticker to its cap so ``cap_reached()`` is true, mirroring the
    disarmed state ``fire_tick`` leaves behind on the final tick."""
    sched.used = cap
    sched.enabled = False
    sched.disarm_reason = TickerDisarmReason.CAP_HIT
    sched.save(update_fields=["used", "enabled", "disarm_reason"])


@pytest.fixture
def no_retick_dispatch(monkeypatch):
    """Re-tick fires a run now; these tests only care about the budget, so
    the dispatch is stubbed to succeed (a ``None`` would roll the grant back)."""
    fake = mock.Mock(return_value=mock.Mock(name="run"))
    monkeypatch.setattr(scheduling, "dispatch_run_ai_run", fake)
    return fake


@pytest.mark.unit
def test_re_tick_rolls_back_when_no_run_could_be_dispatched(seeded, issue, states, monkeypatch):
    """A Re-tick that produced no run (no pod / preflight bounce) is not a
    grant: the pool and the clock look exactly as before, and the API says
    so instead of promising a run that is not coming."""
    monkeypatch.setattr(scheduling, "dispatch_run_ai_run", mock.Mock(return_value=None))
    _to_in_progress(issue, states)
    sched = scheduling.arm_ticker(issue)
    _exhaust(sched, sched.effective_max_ticks())
    result = scheduling.re_tick_ticker(issue)
    assert result["granted"] is False
    assert result["reason"] == "dispatch-failed"
    sched.refresh_from_db()
    assert sched.granted == 0
    assert sched.enabled is False


@pytest.mark.unit
def test_re_tick_from_paused_moves_the_issue_back_and_fires(seeded, issue, states, create_user, monkeypatch):
    """The cap-hit auto-pause parks the issue on Paused, outside the bucket;
    Re-tick must still be honoured from there — grant, move back to In
    Progress as a human move, fire."""
    fake = mock.Mock(return_value=mock.Mock(name="run"))
    monkeypatch.setattr(scheduling, "dispatch_run_ai_run", fake)
    _to_in_progress(issue, states)
    sched = scheduling.arm_ticker(issue)
    _exhaust(sched, sched.effective_max_ticks())
    Issue.all_objects.filter(pk=issue.pk).update(state=states["paused"])
    issue.refresh_from_db()

    result = scheduling.re_tick_ticker(issue, actor=create_user)
    assert result["granted"] is True
    issue.refresh_from_db()
    assert issue.state == states["in_progress"]
    sched.refresh_from_db()
    assert sched.granted == issue.project.agent_default_max_ticks
    assert sched.enabled is True
    assert sched.cap_reached() is False
    fake.assert_called_once()


@pytest.mark.unit
def test_re_tick_grants_extra_budget_when_exhausted(seeded, issue, states, no_retick_dispatch):
    _to_in_progress(issue, states)
    sched = scheduling.arm_ticker(issue)
    cap = sched.effective_max_ticks()  # project pool (10)
    _exhaust(sched, cap)

    result = scheduling.re_tick_ticker(issue)

    assert result["granted"] is True
    assert result["reason"] == "granted"
    ticker = result["ticker"]
    # Cap grows by one whole pool (= agent_default_max_ticks); ``used`` is NOT
    # reset. Pool 10, used 10 → cap 20.
    grant = issue.project.agent_default_max_ticks
    assert ticker.effective_max_ticks() == cap + grant
    assert ticker.effective_max_ticks() == 20
    assert ticker.used == cap
    assert ticker.cap_reached() is False
    # Re-armed: enabled, clock restarted, disarm cause cleared — and a run
    # was requested right away.
    assert ticker.enabled is True
    assert ticker.disarm_reason == TickerDisarmReason.NONE
    assert ticker.next_run_at > timezone.now()
    no_retick_dispatch.assert_called_once()


@pytest.mark.unit
def test_second_re_tick_adds_another_full_pool(seeded, issue, states, no_retick_dispatch):
    """Each press grants a fresh pool: 10 → 20 → 30 for a 10-pool project."""
    _to_in_progress(issue, states)
    sched = scheduling.arm_ticker(issue)
    pool = sched.pool_size()  # 10
    _exhaust(sched, pool)

    first = scheduling.re_tick_ticker(issue)["ticker"]
    assert first.granted == pool
    assert first.effective_max_ticks() == 2 * pool  # 20

    # Spend the second pool and press again.
    _exhaust(sched, 2 * pool)
    second = scheduling.re_tick_ticker(issue)["ticker"]
    assert second.granted == 2 * pool
    assert second.effective_max_ticks() == 3 * pool  # 30
    assert second.used == 2 * pool
    assert second.cap_reached() is False


@pytest.mark.unit
def test_re_tick_grant_scales_with_a_larger_pool(seeded, issue, states, project, no_retick_dispatch):
    """A 20-pool project grants 20 per Re-tick, not a fixed 3."""
    project.agent_default_max_ticks = 20
    project.save(update_fields=["agent_default_max_ticks"])
    _to_in_progress(issue, states)
    sched = scheduling.arm_ticker(issue)
    _exhaust(sched, 20)

    ticker = scheduling.re_tick_ticker(issue)["ticker"]
    assert ticker.granted == 20
    assert ticker.effective_max_ticks() == 40


@pytest.mark.unit
def test_re_tick_leaves_granted_untouched_on_infinite_pool(seeded, issue, states, project, no_retick_dispatch):
    """An infinite pool (-1) never reaches its cap, so Re-tick is a no-op with
    reason ``budget_not_exhausted`` and the sentinel never leaks into
    ``granted``."""
    project.agent_default_max_ticks = INFINITE_MAX_TICKS
    project.save(update_fields=["agent_default_max_ticks"])
    _to_in_progress(issue, states)
    sched = scheduling.arm_ticker(issue)
    sched.used = 999  # would be "spent" on any finite pool
    sched.save(update_fields=["used"])

    result = scheduling.re_tick_ticker(issue)

    assert result["granted"] is False
    assert result["reason"] == "budget_not_exhausted"
    sched.refresh_from_db()
    assert sched.granted == 0
    no_retick_dispatch.assert_not_called()


@pytest.mark.unit
def test_re_tick_noop_when_budget_not_exhausted(seeded, issue, states, no_retick_dispatch):
    _to_in_progress(issue, states)
    sched = scheduling.arm_ticker(issue)
    sched.used = 1  # well under the cap
    sched.save(update_fields=["used"])
    before = sched.effective_max_ticks()

    result = scheduling.re_tick_ticker(issue)

    assert result["granted"] is False
    assert result["reason"] == "budget_not_exhausted"
    sched.refresh_from_db()
    assert sched.effective_max_ticks() == before  # unchanged
    assert sched.used == 1
    no_retick_dispatch.assert_not_called()


@pytest.mark.unit
def test_re_tick_noop_when_not_ticking_state(seeded, issue, states, no_retick_dispatch):
    # Issue stays in Todo (not a ticking state) but has an exhausted ticker.
    sched = scheduling.arm_ticker(issue)
    _exhaust(sched, sched.effective_max_ticks())
    before = sched.effective_max_ticks()

    result = scheduling.re_tick_ticker(issue)

    assert result["granted"] is False
    assert result["reason"] == "not_ticking_state"
    sched.refresh_from_db()
    assert sched.effective_max_ticks() == before
    assert sched.enabled is False  # not re-armed


@pytest.mark.unit
def test_re_tick_noop_when_no_ticker(seeded, issue, states, no_retick_dispatch):
    _to_in_progress(issue, states)
    result = scheduling.re_tick_ticker(issue)
    assert result["granted"] is False
    assert result["reason"] == "no_ticker"
    assert result["ticker"] is None


@pytest.mark.unit
def test_re_tick_respects_user_disabled(seeded, issue, states, no_retick_dispatch):
    _to_in_progress(issue, states)
    sched = scheduling.arm_ticker(issue)
    cap = sched.effective_max_ticks()
    _exhaust(sched, cap)
    sched.user_disabled = True
    sched.save(update_fields=["user_disabled"])

    result = scheduling.re_tick_ticker(issue)

    # Budget is still granted, but ticking stays disabled per user's choice.
    assert result["granted"] is True
    ticker = result["ticker"]
    assert ticker.effective_max_ticks() == cap + issue.project.agent_default_max_ticks
    assert ticker.enabled is False

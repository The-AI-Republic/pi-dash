# Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.
# DEPRECATED (2026-12-07): the Python/Django backend is deprecated and frozen.
# The active backend is rust-api/. Do not change or build on this file —
# make the change in rust-api/ instead.

"""``scheduling.reconcile`` — one row per event in the §4.0 event table.

See ``.ai_design/ticking_relevance/design.md`` §4.0 (event table), §4.5
(entry-run queue), §5 (one pool), §7 (outcome guard), §13 (this list).
"""

from __future__ import annotations

from unittest import mock

import pytest
from crum import impersonate
from django.utils import timezone

from pi_dash.db.models import Issue, Project, State
from pi_dash.db.models.issue_agent_ticker import (
    IssueAgentTicker,
    TickerDisarmReason,
)
from pi_dash.orchestration import scheduling, service
from pi_dash.orchestration.scheduling import TickerEvent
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
            agent_default_max_ticks=10,
        )


@pytest.fixture
def states(project, create_user):
    with impersonate(create_user):
        return {
            "todo": State.objects.create(name="Todo", project=project, group="unstarted"),
            "in_progress": State.objects.create(name="In Progress", project=project, group="started"),
            "in_review": State.objects.create(name="In Review", project=project, group="review"),
            "in_test": State.objects.create(name="In Test", project=project, group="test"),
            "paused": State.objects.create(name="Paused", project=project, group="backlog"),
            "done": State.objects.create(name="Done", project=project, group="completed"),
        }


@pytest.fixture
def issue(workspace, project, states, create_user):
    with impersonate(create_user):
        return Issue.objects.create(
            name="Task",
            workspace=workspace,
            project=project,
            state=states["todo"],
            created_by=create_user,
        )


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


def _move(issue, states, key):
    """Change state without firing the post_save signal."""
    Issue.all_objects.filter(pk=issue.pk).update(state=states[key])
    issue.refresh_from_db()
    return issue


def _run(issue, runner, *, status=AgentRunStatus.RUNNING, phase_kind="coding-task", done_payload=None):
    return AgentRun.objects.create(
        workspace=issue.workspace,
        owner=runner.owner,
        pod=runner.pod,
        work_item=issue,
        runner=runner,
        status=status,
        phase_kind=phase_kind,
        done_payload=done_payload,
        prompt="x",
        started_at=timezone.now(),
    )


def _ticker(issue, **kw):
    return IssueAgentTicker.objects.create(issue=issue, **kw)


# ---------------------------------------------------------------------------
# Entering the bucket / moving between rooms
# ---------------------------------------------------------------------------


@pytest.mark.unit
def test_human_entry_dispatches_now_and_arms_the_clock(seeded, issue, states):
    _move(issue, states, "in_progress")
    decision = scheduling.reconcile(issue, TickerEvent.entered_bucket())
    assert decision.dispatch_now is True
    assert decision.queued is False
    t = decision.ticker
    assert t.enabled is True
    assert t.used == 0
    assert t.next_run_at > timezone.now()
    assert t.pending_entry is False


@pytest.mark.unit
def test_human_entry_with_active_run_queues_a_free_entry(seeded, issue, states, runner_for_workspace):
    _move(issue, states, "in_progress")
    _run(issue, runner_for_workspace)
    decision = scheduling.reconcile(issue, TickerEvent.entered_bucket())
    assert decision.dispatch_now is False
    assert decision.queued is True
    t = decision.ticker
    assert t.enabled is True
    assert t.pending_entry is True
    assert t.pending_entry_free is True
    assert t.next_run_at <= timezone.now()


@pytest.mark.unit
def test_human_move_into_a_spent_pool_still_fires_but_keeps_the_clock_stopped(
    seeded, issue, states
):
    _move(issue, states, "in_progress")
    _ticker(issue, used=10)
    decision = scheduling.reconcile(issue, TickerEvent.moved_stage())
    assert decision.dispatch_now is True
    t = decision.ticker
    assert t.used == 10
    assert t.enabled is False
    # POOL_SPENT, not CAP_HIT: the human's free run must not end in an
    # auto-Pause that hides the Re-tick button.
    assert t.disarm_reason == TickerDisarmReason.POOL_SPENT


@pytest.mark.unit
def test_agent_move_queues_a_counting_entry(seeded, issue, states, runner_for_workspace):
    _move(issue, states, "in_review")
    run = _run(issue, runner_for_workspace)
    _ticker(issue, used=3)
    decision = scheduling.reconcile(issue, TickerEvent.moved_stage(moved_by_run=run))
    assert decision.queued is True
    assert decision.dispatch_now is False
    t = decision.ticker
    assert t.pending_entry is True
    assert t.pending_entry_free is False
    assert t.enabled is True
    assert t.next_run_at <= timezone.now()
    assert t.used == 3  # fire_tick, not reconcile, spends


@pytest.mark.unit
def test_agent_move_with_pool_spent_parks_the_issue(seeded, issue, states, runner_for_workspace):
    _move(issue, states, "in_progress")
    run = _run(issue, runner_for_workspace)
    _ticker(issue, used=10)
    decision = scheduling.reconcile(issue, TickerEvent.moved_stage(moved_by_run=run))
    assert decision.parked is True
    assert decision.queued is False
    assert decision.dispatch_now is False
    t = decision.ticker
    assert t.enabled is False
    assert t.disarm_reason == TickerDisarmReason.POOL_SPENT
    assert t.pending_entry is False


@pytest.mark.unit
def test_move_never_resets_used_and_re_reads_the_interval(seeded, issue, states, project):
    project.agent_default_interval_seconds = 36000
    project.agent_review_default_interval_seconds = 3600
    project.save(update_fields=["agent_default_interval_seconds", "agent_review_default_interval_seconds"])
    _move(issue, states, "in_progress")
    t = _ticker(issue, used=6)
    _move(issue, states, "in_review")
    decision = scheduling.reconcile(issue, TickerEvent.moved_stage())
    t.refresh_from_db()
    assert t.used == 6
    assert decision.ticker.pk == t.pk
    # Re-timed on the review interval (1 h, plus ≤10% jitter), not 10 h.
    delta = (t.next_run_at - timezone.now()).total_seconds()
    assert 3500 < delta < 4000


@pytest.mark.unit
def test_move_remembers_the_implementation_parent(seeded, issue, states, runner_for_workspace):
    _move(issue, states, "in_progress")
    impl = _run(issue, runner_for_workspace, status=AgentRunStatus.COMPLETED)
    _move(issue, states, "in_review")
    decision = scheduling.reconcile(issue, TickerEvent.moved_stage(resume_parent=impl))
    assert decision.ticker.resume_parent_run_id == impl.id


@pytest.mark.unit
def test_user_disabled_blocks_arming_but_not_a_free_run(seeded, issue, states):
    _move(issue, states, "in_progress")
    _ticker(issue, user_disabled=True)
    decision = scheduling.reconcile(issue, TickerEvent.entered_bucket())
    assert decision.dispatch_now is True
    assert decision.ticker.enabled is False
    assert decision.ticker.disarm_reason == TickerDisarmReason.USER_DISABLED


# ---------------------------------------------------------------------------
# Leaving the bucket
# ---------------------------------------------------------------------------


@pytest.mark.unit
def test_left_bucket_goes_dormant_and_keeps_the_pool(seeded, issue, states):
    _move(issue, states, "in_progress")
    _ticker(issue, used=4, granted=3, enabled=True, next_run_at=timezone.now(), pending_entry=True)
    _move(issue, states, "done")
    decision = scheduling.reconcile(issue, TickerEvent.left_bucket())
    t = decision.ticker
    assert t.enabled is False
    assert t.disarm_reason == TickerDisarmReason.LEFT_TICKING_STATE
    assert t.next_run_at is None
    assert t.pending_entry is False
    assert (t.used, t.granted) == (4, 3)


@pytest.mark.unit
def test_left_bucket_without_ticker_is_a_noop(seeded, issue, states):
    _move(issue, states, "done")
    decision = scheduling.reconcile(issue, TickerEvent.left_bucket())
    assert decision.ticker is None
    assert decision.reason == "no-ticker"


# ---------------------------------------------------------------------------
# A run ended (outcome + the §7 guard)
# ---------------------------------------------------------------------------


@pytest.mark.unit
@pytest.mark.parametrize("stage", ["in_progress", "in_review", "in_test"])
@pytest.mark.parametrize("outcome", ["progressed", "waiting_on_external", "done", "blocked", "waiting_on_human"])
def test_every_outcome_without_the_flag_keeps_ticking(seeded, issue, states, runner_for_workspace, stage, outcome):
    """Outcomes are informational (PDASHOSS01-247): none of them stops the
    clock in any stage — only an explicit ``stop_ticking`` does."""
    kind = {"in_progress": "coding-task", "in_review": "review", "in_test": "test"}[stage]
    _move(issue, states, stage)
    _ticker(issue, enabled=True, next_run_at=None)
    run = _run(issue, runner_for_workspace, status=AgentRunStatus.COMPLETED, phase_kind=kind,
               done_payload={"status": outcome})
    decision = scheduling.reconcile(issue, TickerEvent.run_ended(run))
    assert decision.reason == f"{outcome}:keep-ticking"
    assert decision.ticker.enabled is True
    assert decision.ticker.next_run_at > timezone.now()


@pytest.mark.unit
@pytest.mark.parametrize("outcome", ["progressed", "waiting_on_external", "done", "blocked", "waiting_on_human"])
def test_stop_ticking_stops_the_clock_with_any_outcome(seeded, issue, states, runner_for_workspace, outcome):
    _move(issue, states, "in_review")
    _ticker(issue, enabled=True, next_run_at=timezone.now())
    run = _run(
        issue, runner_for_workspace, status=AgentRunStatus.COMPLETED, phase_kind="review",
        done_payload={"status": outcome, "stop_ticking": True},
    )
    decision = scheduling.reconcile(issue, TickerEvent.run_ended(run))
    assert decision.reason == f"{outcome}:stopped"
    assert decision.ticker.enabled is False
    assert decision.ticker.disarm_reason == TickerDisarmReason.STOP_SIGNAL


@pytest.mark.unit
def test_stop_ticking_false_is_not_a_stop(seeded, issue, states, runner_for_workspace):
    _move(issue, states, "in_progress")
    _ticker(issue, enabled=True, next_run_at=None)
    run = _run(issue, runner_for_workspace, status=AgentRunStatus.COMPLETED,
               done_payload={"status": "done", "stop_ticking": False})
    decision = scheduling.reconcile(issue, TickerEvent.run_ended(run))
    assert decision.reason == "done:keep-ticking"
    assert decision.ticker.enabled is True


@pytest.mark.unit
def test_done_after_a_forward_move_leaves_the_next_stage_clock_alone(
    seeded, issue, states, runner_for_workspace
):
    """The §7 guard: the run was rendered for In Progress, moved the issue to
    In Review (the clock now holds the queued review entry), then yielded
    ``done`` — even with ``stop_ticking``. The review clock must survive."""
    _move(issue, states, "in_progress")
    run = _run(issue, runner_for_workspace, status=AgentRunStatus.COMPLETED, phase_kind="coding-task",
               done_payload={"status": "done", "stop_ticking": True})
    _move(issue, states, "in_review")
    scheduling.reconcile(issue, TickerEvent.moved_stage(moved_by_run=run))
    t = IssueAgentTicker.objects.get(issue=issue)
    assert t.pending_entry is True

    decision = scheduling.reconcile(issue, TickerEvent.run_ended(run))
    assert decision.reason == "stage-moved-on"
    t.refresh_from_db()
    assert t.enabled is True
    assert t.pending_entry is True


@pytest.mark.unit
@pytest.mark.parametrize("stage,kind", [("in_progress", "coding-task"), ("in_review", "review"), ("in_test", "test")])
def test_run_without_a_yield_keeps_ticking_in_every_stage(seeded, issue, states, runner_for_workspace, stage, kind):
    # No report means keep ticking (PDASHOSS01-247); the budget bounds it.
    _move(issue, states, stage)
    t = _ticker(issue, enabled=True, next_run_at=timezone.now())
    run = _run(issue, runner_for_workspace, status=AgentRunStatus.COMPLETED, phase_kind=kind,
               done_payload={"conclusion": "success"})
    assert scheduling.reconcile(issue, TickerEvent.run_ended(run)).reason == "progressed:keep-ticking"
    t.refresh_from_db()
    assert t.enabled is True


@pytest.mark.unit
def test_run_ended_does_not_override_a_pending_entry(seeded, issue, states, runner_for_workspace):
    """A human's queued follow-up outranks the finished run's stop signal."""
    _move(issue, states, "in_review")
    _ticker(issue, enabled=True, next_run_at=timezone.now(), pending_entry=True, pending_entry_free=True)
    run = _run(issue, runner_for_workspace, status=AgentRunStatus.COMPLETED, phase_kind="review",
               done_payload={"status": "done", "stop_ticking": True})
    decision = scheduling.reconcile(issue, TickerEvent.run_ended(run))
    assert decision.reason == "done:pending-entry-kept"
    assert decision.ticker.enabled is True
    assert decision.ticker.pending_entry is True


@pytest.mark.unit
def test_run_ended_preserves_a_prior_cap_hit(seeded, issue, states, runner_for_workspace):
    """A stop signal must not overwrite ``cap_hit`` — that reason gates the
    deferred auto-pause."""
    _move(issue, states, "in_progress")
    _ticker(issue, used=10, enabled=False, disarm_reason=TickerDisarmReason.CAP_HIT)
    run = _run(issue, runner_for_workspace, status=AgentRunStatus.COMPLETED,
               done_payload={"status": "done", "stop_ticking": True})
    decision = scheduling.reconcile(issue, TickerEvent.run_ended(run))
    assert decision.reason == "done:already-stopped"
    assert decision.ticker.disarm_reason == TickerDisarmReason.CAP_HIT


@pytest.mark.unit
def test_run_ended_outside_the_bucket_is_ignored(seeded, issue, states, runner_for_workspace):
    _move(issue, states, "done")
    _ticker(issue, enabled=False)
    run = _run(issue, runner_for_workspace, status=AgentRunStatus.COMPLETED,
               done_payload={"status": "done", "stop_ticking": True})
    assert scheduling.reconcile(issue, TickerEvent.run_ended(run)).reason == "not-in-bucket"


@pytest.mark.unit
def test_state_move_after_a_stop_signal_re_arms(seeded, issue, states, runner_for_workspace):
    """A human state move clears ``stop_signal`` exactly as it cleared
    ``terminal_signal``."""
    _move(issue, states, "in_review")
    _ticker(issue, enabled=False, disarm_reason=TickerDisarmReason.STOP_SIGNAL)
    decision = scheduling.reconcile(issue, TickerEvent.moved_stage(want_run=False))
    assert decision.ticker.enabled is True
    assert decision.ticker.disarm_reason == TickerDisarmReason.NONE


@pytest.mark.unit
def test_run_ai_after_a_stop_signal_re_arms(seeded, issue, states):
    _move(issue, states, "in_progress")
    _ticker(issue, enabled=False, disarm_reason=TickerDisarmReason.STOP_SIGNAL)
    decision = scheduling.reconcile(issue, TickerEvent.human_run_requested())
    assert decision.dispatch_now is True
    assert decision.ticker.enabled is True
    assert decision.ticker.disarm_reason == TickerDisarmReason.NONE


@pytest.mark.unit
def test_budget_still_caps_a_review_issue_whose_runs_never_stop(seeded, issue, states, runner_for_workspace):
    """A review issue whose runs keep yielding ``done`` without the flag
    ticks until the pool is spent — then the clock stops on budget, not on
    outcome inference."""
    _move(issue, states, "in_review")
    t = _ticker(issue, enabled=True, next_run_at=None, used=10)  # pool of 10 spent
    run = _run(issue, runner_for_workspace, status=AgentRunStatus.COMPLETED, phase_kind="review",
               done_payload={"status": "done"})
    decision = scheduling.reconcile(issue, TickerEvent.run_ended(run))
    # Informational outcome: no stop — but the spent pool means no re-time.
    assert decision.reason == "done:keep-ticking"
    t.refresh_from_db()
    assert t.next_run_at is None  # nothing left to fire on
    # And the next human lever routes through the pool guard: retiming a
    # spent pool stops the clock with POOL_SPENT (design §5).
    decision = scheduling.reconcile(issue, TickerEvent.human_run_requested(want_run=False))
    assert decision.ticker.enabled is False
    assert decision.ticker.disarm_reason == TickerDisarmReason.POOL_SPENT


# ---------------------------------------------------------------------------
# Human levers
# ---------------------------------------------------------------------------


@pytest.mark.unit
def test_human_run_requested_retimes_when_budget_remains(seeded, issue, states):
    _move(issue, states, "in_progress")
    _ticker(issue, used=4, enabled=False, disarm_reason=TickerDisarmReason.TERMINAL_SIGNAL)
    decision = scheduling.reconcile(issue, TickerEvent.human_run_requested())
    assert decision.dispatch_now is True
    t = decision.ticker
    assert t.used == 4
    assert t.enabled is True
    assert t.disarm_reason == TickerDisarmReason.NONE


@pytest.mark.unit
def test_human_run_requested_with_active_run_queues_free(seeded, issue, states, runner_for_workspace):
    _move(issue, states, "in_progress")
    _run(issue, runner_for_workspace)
    _ticker(issue, used=4)
    decision = scheduling.reconcile(issue, TickerEvent.human_run_requested())
    assert decision.queued is True
    assert decision.ticker.pending_entry_free is True


@pytest.mark.unit
def test_retick_grants_and_dispatches(seeded, issue, states):
    _move(issue, states, "in_progress")
    _ticker(issue, used=10, enabled=False, disarm_reason=TickerDisarmReason.CAP_HIT)
    decision = scheduling.reconcile(issue, TickerEvent.retick())
    assert decision.granted is True
    assert decision.dispatch_now is True
    t = decision.ticker
    # Re-tick grants a fresh pool (= agent_default_max_ticks = 10), not 3.
    assert t.granted == 10
    assert t.effective_max_ticks() == 20
    assert t.enabled is True


@pytest.mark.unit
def test_retick_guards(seeded, issue, states):
    # Not in the bucket.
    _ticker(issue, used=10)
    assert scheduling.reconcile(issue, TickerEvent.retick()).reason == "not_ticking_state"
    # Budget not exhausted.
    _move(issue, states, "in_progress")
    IssueAgentTicker.objects.filter(issue=issue).update(used=2)
    assert scheduling.reconcile(issue, TickerEvent.retick()).reason == "budget_not_exhausted"


@pytest.mark.unit
def test_retick_with_active_run_queues_a_free_entry(seeded, issue, states, runner_for_workspace):
    _move(issue, states, "in_progress")
    _run(issue, runner_for_workspace)
    _ticker(issue, used=10, enabled=False, disarm_reason=TickerDisarmReason.CAP_HIT)
    decision = scheduling.reconcile(issue, TickerEvent.retick())
    assert decision.granted is True
    assert decision.queued is True
    assert decision.ticker.pending_entry_free is True


# ---------------------------------------------------------------------------
# The transition handler end to end (§4.0 entry cases, §5.6 agent vs human)
# ---------------------------------------------------------------------------


@pytest.mark.unit
def test_agent_forward_move_queues_the_next_stage_entry(seeded, issue, states, runner_for_workspace):
    """Today's 8 h review delay: an implementation run moves the issue to In
    Review from inside itself. The review entry must be queued *now*, not
    one interval later."""
    _move(issue, states, "in_progress")
    run = _run(issue, runner_for_workspace)
    _ticker(issue, used=2, enabled=True, next_run_at=timezone.now())
    _move(issue, states, "in_review")
    outcome = service.handle_issue_state_transition(
        issue=issue, from_state=states["in_progress"], to_state=states["in_review"], moved_by_run=run
    )
    assert outcome.reason == "entry-queued"
    t = IssueAgentTicker.objects.get(issue=issue)
    assert t.pending_entry is True
    assert t.pending_entry_free is False
    assert t.next_run_at <= timezone.now()
    assert t.used == 2
    assert t.resume_parent_run_id == run.id


@pytest.mark.unit
def test_agent_backward_move_with_pool_spent_parks(seeded, issue, states, runner_for_workspace):
    _move(issue, states, "in_review")
    run = _run(issue, runner_for_workspace, phase_kind="review")
    _ticker(issue, used=10)
    _move(issue, states, "in_progress")
    outcome = service.handle_issue_state_transition(
        issue=issue, from_state=states["in_review"], to_state=states["in_progress"], moved_by_run=run
    )
    assert outcome.reason == "pool-spent"
    assert outcome.created_run is None
    t = IssueAgentTicker.objects.get(issue=issue)
    assert t.enabled is False
    assert t.disarm_reason == TickerDisarmReason.POOL_SPENT
    assert AgentRun.objects.filter(work_item=issue).count() == 1
    # And when the moving run ends, the parked issue is NOT auto-paused —
    # the §5.4 comment told the human to Re-tick it from here.
    AgentRun.objects.filter(pk=run.pk).update(status=AgentRunStatus.COMPLETED)
    run.refresh_from_db()
    assert scheduling.maybe_apply_deferred_pause(run) is False
    issue.refresh_from_db()
    assert issue.state == states["in_progress"]


@pytest.mark.unit
def test_human_move_into_a_spent_pool_fires_one_free_run(seeded, issue, states, runner_for_workspace):
    _move(issue, states, "in_progress")
    _ticker(issue, used=10)
    with mock.patch.object(service, "_create_and_dispatch_run", wraps=service._create_and_dispatch_run) as spy:
        outcome = service.handle_issue_state_transition(
            issue=issue, from_state=states["todo"], to_state=states["in_progress"]
        )
    assert spy.call_count == 1
    assert outcome.reason == "created"
    assert outcome.created_run.trigger == "state_transition"
    t = IssueAgentTicker.objects.get(issue=issue)
    assert t.used == 10
    assert t.enabled is False


@pytest.mark.unit
def test_direct_entry_into_review_from_backlog_is_a_free_review_run(seeded, issue, states, runner_for_workspace):
    _move(issue, states, "in_review")
    outcome = service.handle_issue_state_transition(
        issue=issue, from_state=states["todo"], to_state=states["in_review"]
    )
    assert outcome.reason == "created"
    run = outcome.created_run
    assert run.phase_kind == "review"
    assert run.parent_run_id is None
    assert "no prior run output above and no workpad" in run.prompt
    t = IssueAgentTicker.objects.get(issue=issue)
    assert t.used == 0
    assert t.enabled is True


@pytest.mark.unit
def test_leaving_the_bucket_makes_the_clock_dormant(seeded, issue, states):
    _move(issue, states, "in_progress")
    _ticker(issue, used=3, enabled=True, next_run_at=timezone.now())
    _move(issue, states, "done")
    outcome = service.handle_issue_state_transition(
        issue=issue, from_state=states["in_progress"], to_state=states["done"]
    )
    assert outcome.reason == "not-a-trigger-state"
    t = IssueAgentTicker.objects.get(issue=issue)
    assert t.enabled is False
    assert t.next_run_at is None
    assert t.used == 3


@pytest.mark.unit
def test_dispatch_deferred_to_caller_only_retimes(seeded, issue, states):
    _move(issue, states, "in_progress")
    outcome = service.handle_issue_state_transition(
        issue=issue, from_state=states["paused"], to_state=states["in_progress"], dispatch_immediate=False
    )
    assert outcome.reason == "dispatch-deferred-to-caller"
    t = IssueAgentTicker.objects.get(issue=issue)
    assert t.enabled is True
    assert t.pending_entry is False
    assert AgentRun.objects.filter(work_item=issue).count() == 0


# ---------------------------------------------------------------------------
# Deferred pause interplay
# ---------------------------------------------------------------------------


@pytest.mark.unit
def test_deferred_pause_skips_when_an_entry_is_pending(seeded, issue, states, runner_for_workspace):
    _move(issue, states, "in_progress")
    _ticker(issue, used=10, enabled=False, disarm_reason=TickerDisarmReason.CAP_HIT,
            pending_entry=True, pending_entry_free=True, next_run_at=timezone.now())
    run = _run(issue, runner_for_workspace, status=AgentRunStatus.COMPLETED)
    assert scheduling.maybe_apply_deferred_pause(run) is False
    issue.refresh_from_db()
    assert issue.state == states["in_progress"]


@pytest.mark.unit
def test_outcome_normalization():
    n = scheduling.normalize_outcome
    assert n("done") == "done"
    assert n(" DONE ") == "done"
    assert n("completed") == "done"
    # "nothing changed" is ``progressed`` in every stage — outcomes are
    # informational and never stop the clock (PDASHOSS01-247).
    assert n("noop") == "progressed"
    assert n("noop", "coding-task") == "progressed"
    assert n("noop", "review") == "progressed"
    assert n("noop", "test") == "progressed"
    assert n("paused") == "waiting_on_human"
    assert n("blocked") == "blocked"
    assert n("progressed") == "progressed"
    assert n("success") is None
    assert n(None) is None
    assert n(3) is None


# ---------------------------------------------------------------------------
# Review fixes: failed runs, paused runs, queued actors, switched-off clocks
# ---------------------------------------------------------------------------


@pytest.mark.unit
@pytest.mark.parametrize("status", [AgentRunStatus.FAILED, AgentRunStatus.CANCELLED, AgentRunStatus.REFUSED])
def test_a_crashed_review_run_keeps_the_clock_ticking(seeded, issue, states, runner_for_workspace, status):
    """A run that failed said nothing about the stage: the next tick
    retries, instead of a per-kind 'done' stranding the issue with no
    Re-tick button."""
    _move(issue, states, "in_review")
    _ticker(issue, used=3, enabled=True, next_run_at=timezone.now())
    run = _run(issue, runner_for_workspace, status=status, phase_kind="review", done_payload=None)
    decision = scheduling.reconcile(issue, TickerEvent.run_ended(run))
    assert decision.reason == "progressed:keep-ticking"
    assert decision.ticker.enabled is True


@pytest.mark.unit
def test_a_paused_run_without_a_yield_keeps_ticking(seeded, issue, states, runner_for_workspace):
    """A paused run reads as ``waiting_on_human`` — informational only; the
    clock keeps ticking (a human reply re-engages sooner via Comment & Run)."""
    _move(issue, states, "in_progress")
    _ticker(issue, enabled=True, next_run_at=timezone.now())
    run = _run(
        issue, runner_for_workspace, status=AgentRunStatus.PAUSED_AWAITING_INPUT,
        done_payload={"autonomy": {"question_for_human": "which DB?"}},
    )
    decision = scheduling.reconcile(issue, TickerEvent.run_ended(run))
    assert decision.reason == "waiting_on_human:keep-ticking"
    assert decision.ticker.enabled is True


@pytest.mark.unit
def test_a_yield_survives_a_crash(seeded, issue, states, runner_for_workspace):
    """The agent yielded with a stop signal, then the process died: honour
    the yield."""
    _move(issue, states, "in_review")
    _ticker(issue, enabled=True, next_run_at=timezone.now())
    run = _run(
        issue, runner_for_workspace, status=AgentRunStatus.FAILED, phase_kind="review",
        done_payload={"status": "done", "stop_ticking": True, "yielded_at": "2026-09-13T00:00:00Z"},
    )
    assert scheduling.reconcile(issue, TickerEvent.run_ended(run)).reason == "done:stopped"


@pytest.mark.unit
def test_queued_human_entry_remembers_who_asked(seeded, issue, states, runner_for_workspace, create_user):
    _move(issue, states, "in_progress")
    _run(issue, runner_for_workspace)
    _ticker(issue, used=4)
    decision = scheduling.reconcile(
        issue, TickerEvent.human_run_requested(actor=create_user, trigger="comment_and_run")
    )
    assert decision.queued is True
    t = decision.ticker
    assert t.pending_entry_actor_id == create_user.id
    assert t.pending_entry_trigger == "comment_and_run"


@pytest.mark.unit
def test_agent_queued_entry_carries_no_actor(seeded, issue, states, runner_for_workspace):
    _move(issue, states, "in_review")
    run = _run(issue, runner_for_workspace)
    _ticker(issue, used=3)
    decision = scheduling.reconcile(issue, TickerEvent.moved_stage(moved_by_run=run))
    t = decision.ticker
    assert t.pending_entry_actor_id is None
    assert t.pending_entry_trigger == ""


@pytest.mark.unit
def test_human_lever_on_a_switched_off_clock_queues_but_leaves_it_off_afterwards(
    seeded, issue, states, runner_for_workspace, create_user
):
    """A human asked for *this* run, so it fires even though automatic
    ticking is off; ``fire_tick`` then re-applies the switch so no timer
    tick follows."""
    from pi_dash.bgtasks.agent_ticker import fire_tick

    _move(issue, states, "in_progress")
    active = _run(issue, runner_for_workspace)
    _ticker(issue, used=2, user_disabled=True, enabled=False, disarm_reason=TickerDisarmReason.USER_DISABLED)
    decision = scheduling.reconcile(issue, TickerEvent.human_run_requested(actor=create_user))
    assert decision.queued is True
    assert decision.ticker.enabled is True  # the scanner must see it

    AgentRun.objects.filter(pk=active.pk).update(status=AgentRunStatus.COMPLETED)
    with mock.patch("pi_dash.orchestration.scheduling.dispatch_continuation_run") as dispatch:
        dispatch.return_value = mock.Mock(pk=uuid_for_test())
        assert fire_tick(str(decision.ticker.id)) is True
    t = IssueAgentTicker.objects.get(issue=issue)
    assert t.used == 2
    assert t.enabled is False
    assert t.disarm_reason == TickerDisarmReason.USER_DISABLED
    assert t.pending_entry is False


def uuid_for_test():
    import uuid

    return uuid.uuid4()


@pytest.mark.unit
def test_cloud_noop_on_an_in_progress_run_keeps_ticking(seeded, issue, states, runner_for_workspace):
    _move(issue, states, "in_progress")
    _ticker(issue, enabled=True, next_run_at=timezone.now())
    run = _run(issue, runner_for_workspace, status=AgentRunStatus.COMPLETED, phase_kind="coding-task",
               done_payload={"status": "noop"})
    assert scheduling.reconcile(issue, TickerEvent.run_ended(run)).reason == "progressed:keep-ticking"


@pytest.mark.unit
def test_retick_is_honoured_from_paused(seeded, issue, states):
    _move(issue, states, "paused")
    _ticker(issue, used=10, enabled=False, disarm_reason=TickerDisarmReason.CAP_HIT)
    decision = scheduling.reconcile(issue, TickerEvent.retick())
    assert decision.granted is True
    assert decision.reason == "granted-from-paused"
    assert decision.ticker.granted == 10


@pytest.mark.unit
def test_queued_entry_into_test_starts_a_fresh_session(seeded, issue, states, runner_for_workspace, create_user):
    """A queued entry is parented like a transition dispatch: review → test
    is a fresh session, so the test prompt does not present the review
    run's yield as the 'authoritative implementation output'."""
    from pi_dash.bgtasks.agent_ticker import fire_tick

    _move(issue, states, "in_progress")
    impl = _run(issue, runner_for_workspace, status=AgentRunStatus.COMPLETED, phase_kind="coding-task",
                done_payload={"conclusion": "success", "result": "PR opened"})
    _move(issue, states, "in_review")
    review = _run(issue, runner_for_workspace, status=AgentRunStatus.COMPLETED, phase_kind="review",
                  done_payload={"status": "done", "note": "approved", "yielded_at": "x"})
    _move(issue, states, "in_test")
    t = _ticker(issue, used=2, enabled=True, next_run_at=timezone.now(), pending_entry=True,
                resume_parent_run=impl)
    assert fire_tick(str(t.id)) is True
    test_run = AgentRun.objects.filter(work_item=issue).order_by("-created_at").first()
    assert test_run.phase_kind == "test"
    assert test_run.parent_run_id is None
    assert "PR opened" in test_run.prompt
    assert "approved" not in test_run.prompt.split("Latest implementation run output")[1][:400]
    assert review.id != test_run.id


@pytest.mark.unit
def test_queued_hand_back_parents_off_the_implementation_run(seeded, issue, states, runner_for_workspace):
    from pi_dash.bgtasks.agent_ticker import fire_tick

    _move(issue, states, "in_progress")
    impl = _run(issue, runner_for_workspace, status=AgentRunStatus.COMPLETED, phase_kind="coding-task")
    _move(issue, states, "in_review")
    _run(issue, runner_for_workspace, status=AgentRunStatus.COMPLETED, phase_kind="review",
         done_payload={"status": "done", "yielded_at": "x"})
    _move(issue, states, "in_progress")
    t = _ticker(issue, used=2, enabled=True, next_run_at=timezone.now(), pending_entry=True,
                resume_parent_run=impl)
    assert fire_tick(str(t.id)) is True
    back = AgentRun.objects.filter(work_item=issue).order_by("-created_at").first()
    assert back.phase_kind == "coding-task"
    assert back.parent_run_id == impl.id


# ---------------------------------------------------------------------------
# Per-reason failure policy (PDASHOSS01-183)
# ---------------------------------------------------------------------------


def _failed_run(issue, runner, *, reason, error="boom", phase_kind="coding-task", thread_id=""):
    run = _run(issue, runner, status=AgentRunStatus.FAILED, phase_kind=phase_kind)
    AgentRun.objects.filter(pk=run.pk).update(
        failure_reason=reason, error_details={"message": error}, thread_id=thread_id
    )
    run.refresh_from_db()
    return run


@pytest.mark.unit
def test_needs_human_failure_stops_the_clock_without_spending_ticks(
    seeded, issue, states, runner_for_workspace
):
    """An expired agent login stops the clock after the first failure —
    instead of ticking to the cap at one identical failure per interval."""
    _move(issue, states, "in_progress")
    _ticker(issue, used=2, enabled=True, next_run_at=timezone.now())
    run = _failed_run(
        issue, runner_for_workspace,
        reason="agent_error.provider_auth_or_access",
        error="401 authentication_failed",
    )
    decision = scheduling.reconcile(issue, TickerEvent.run_ended(run))
    assert decision.reason == "failed:agent_error.provider_auth_or_access:needs-human-stopped"
    t = decision.ticker
    assert t.enabled is False
    assert t.disarm_reason == TickerDisarmReason.FAILURE_NEEDS_HUMAN
    assert t.used == 2  # nothing spent by the stop
    # The failure stop never auto-pauses — the issue must stay in the
    # bucket where Re-tick / Run AI can re-arm it.
    assert scheduling.maybe_apply_deferred_pause(run) is False
    issue.refresh_from_db()
    assert issue.state == states["in_progress"]


@pytest.mark.unit
def test_needs_human_failure_does_not_overwrite_a_prior_cap_hit(
    seeded, issue, states, runner_for_workspace
):
    _move(issue, states, "in_progress")
    _ticker(issue, used=10, enabled=False, disarm_reason=TickerDisarmReason.CAP_HIT)
    run = _failed_run(issue, runner_for_workspace, reason="agent_error.provider_auth_or_access")
    decision = scheduling.reconcile(issue, TickerEvent.run_ended(run))
    assert decision.reason.endswith(":needs-human-already-stopped")
    assert decision.ticker.disarm_reason == TickerDisarmReason.CAP_HIT


@pytest.mark.unit
def test_retick_rearms_a_needs_human_stop_without_granting(seeded, issue, states):
    """After the human fixes the login, Re-tick runs again — no fresh pool
    is granted because the original one still has budget."""
    _move(issue, states, "in_progress")
    _ticker(issue, used=2, enabled=False, disarm_reason=TickerDisarmReason.FAILURE_NEEDS_HUMAN)
    decision = scheduling.reconcile(issue, TickerEvent.retick())
    assert decision.reason == "rearmed-after-failure"
    assert decision.granted is True
    assert decision.dispatch_now is True
    t = decision.ticker
    assert t.granted == 0
    assert t.enabled is True
    assert t.disarm_reason == TickerDisarmReason.NONE


@pytest.mark.unit
def test_retick_rearms_a_repeated_failure_stop(seeded, issue, states):
    _move(issue, states, "in_progress")
    _ticker(issue, used=5, enabled=False, disarm_reason=TickerDisarmReason.REPEATED_FAILURE)
    decision = scheduling.reconcile(issue, TickerEvent.retick())
    assert decision.reason == "rearmed-after-failure"
    assert decision.granted is True


@pytest.mark.unit
def test_transient_network_failure_free_retries_on_a_short_backoff(
    seeded, issue, states, runner_for_workspace
):
    from pi_dash.runner.failure import FREE_RETRY_BACKOFF_SECONDS

    _move(issue, states, "in_progress")
    _ticker(issue, used=3, enabled=True, next_run_at=timezone.now())
    run = _failed_run(
        issue, runner_for_workspace,
        reason="agent_error.provider_network",
        error="connection reset by peer",
    )
    before = timezone.now()
    decision = scheduling.reconcile(issue, TickerEvent.run_ended(run))
    assert decision.reason == "failed:agent_error.provider_network:free-retry-1"
    assert decision.queued is True
    t = decision.ticker
    assert t.pending_entry is True
    assert t.pending_entry_free is True  # fire_tick will not spend the pool
    assert t.pending_entry_trigger == "tick"
    assert t.used == 3
    # Short backoff, not an immediate fire and not the stage interval.
    assert t.next_run_at >= before
    assert (t.next_run_at - before).total_seconds() <= FREE_RETRY_BACKOFF_SECONDS + 5


@pytest.mark.unit
def test_free_retries_are_capped_then_the_backstop_stops_the_clock(
    seeded, issue, states, runner_for_workspace
):
    """The 4th consecutive same-reason network failure hits the backstop:
    the clock stops with REPEATED_FAILURE instead of retrying forever."""
    _move(issue, states, "in_progress")
    _ticker(issue, used=3, enabled=True, next_run_at=timezone.now())
    for _ in range(3):
        _failed_run(issue, runner_for_workspace, reason="agent_error.provider_network")
    run = _failed_run(issue, runner_for_workspace, reason="agent_error.provider_network")
    decision = scheduling.reconcile(issue, TickerEvent.run_ended(run))
    assert decision.reason == "failed:agent_error.provider_network:repeated-failure-stopped"
    t = decision.ticker
    assert t.enabled is False
    assert t.disarm_reason == TickerDisarmReason.REPEATED_FAILURE


@pytest.mark.unit
def test_repeated_same_reason_failures_stop_the_clock_regardless_of_policy(
    seeded, issue, states, runner_for_workspace
):
    """Normal-clock reasons also trip the backstop at 3 in a row."""
    _move(issue, states, "in_progress")
    _ticker(issue, used=3, enabled=True, next_run_at=timezone.now())
    for _ in range(2):
        _failed_run(issue, runner_for_workspace, reason="agent_error.process_failure")
    run = _failed_run(issue, runner_for_workspace, reason="agent_error.process_failure")
    decision = scheduling.reconcile(issue, TickerEvent.run_ended(run))
    assert decision.reason == "failed:agent_error.process_failure:repeated-failure-stopped"
    assert decision.ticker.disarm_reason == TickerDisarmReason.REPEATED_FAILURE


@pytest.mark.unit
def test_a_success_resets_the_failure_streak(seeded, issue, states, runner_for_workspace):
    _move(issue, states, "in_progress")
    _ticker(issue, used=3, enabled=True, next_run_at=timezone.now())
    for _ in range(2):
        _failed_run(issue, runner_for_workspace, reason="agent_error.process_failure")
    _run(issue, runner_for_workspace, status=AgentRunStatus.COMPLETED)
    run = _failed_run(issue, runner_for_workspace, reason="agent_error.process_failure")
    decision = scheduling.reconcile(issue, TickerEvent.run_ended(run))
    # Streak is 1, not 3 — normal clock keeps ticking.
    assert decision.reason == "progressed:keep-ticking"
    assert decision.ticker.enabled is True


@pytest.mark.unit
def test_context_overflow_clears_the_thread_for_a_fresh_session(
    seeded, issue, states, runner_for_workspace
):
    _move(issue, states, "in_progress")
    _ticker(issue, used=3, enabled=True, next_run_at=timezone.now())
    run = _failed_run(
        issue, runner_for_workspace,
        reason="agent_error.context_overflow",
        error="prompt is too long: 213462 tokens > 200000 maximum",
        thread_id="thread-abc",
    )
    decision = scheduling.reconcile(issue, TickerEvent.run_ended(run))
    assert decision.reason == "progressed:keep-ticking"
    run.refresh_from_db()
    assert run.thread_id == ""


@pytest.mark.unit
def test_unclassified_failure_keeps_todays_behaviour(seeded, issue, states, runner_for_workspace):
    """Fail safe: an unknown reason ticks on the normal clock — never the
    free-retry bucket, never a silent stop."""
    _move(issue, states, "in_progress")
    _ticker(issue, used=3, enabled=True, next_run_at=timezone.now())
    run = _failed_run(issue, runner_for_workspace, reason="agent_error.unknown")
    decision = scheduling.reconcile(issue, TickerEvent.run_ended(run))
    assert decision.reason == "progressed:keep-ticking"
    assert decision.ticker.enabled is True


@pytest.mark.unit
def test_failed_run_that_already_yielded_keeps_its_outcome(seeded, issue, states, runner_for_workspace):
    """A run that yielded before crashing spoke for the stage; the failure
    policy must not override its outcome."""
    _move(issue, states, "in_progress")
    _ticker(issue, used=3, enabled=True, next_run_at=timezone.now())
    run = _run(
        issue, runner_for_workspace, status=AgentRunStatus.FAILED,
        done_payload={"status": "waiting_on_human", "yielded_at": "x"},
    )
    AgentRun.objects.filter(pk=run.pk).update(failure_reason="agent_error.provider_network")
    run.refresh_from_db()
    decision = scheduling.reconcile(issue, TickerEvent.run_ended(run))
    # Outcomes are informational (PDASHOSS01-248): the yielded run keeps the
    # clock ticking, and the failure policy does not stop it either.
    assert decision.reason == "waiting_on_human:keep-ticking"
    assert decision.ticker.enabled is True
    assert decision.ticker.disarm_reason == TickerDisarmReason.NONE


@pytest.mark.unit
def test_needs_human_failure_stops_the_clock_over_a_pending_entry(
    seeded, issue, states, runner_for_workspace
):
    """An owed entry would only repeat a failure a retry cannot fix: the
    needs-human stop wins and drops it, rather than firing one more doomed
    run before the clock stops."""
    _move(issue, states, "in_progress")
    _ticker(issue, used=2, enabled=True, next_run_at=timezone.now(), pending_entry=True, pending_entry_free=True)
    run = _failed_run(issue, runner_for_workspace, reason="agent_error.provider_auth_or_access")
    decision = scheduling.reconcile(issue, TickerEvent.run_ended(run))
    assert decision.reason == "failed:agent_error.provider_auth_or_access:needs-human-stopped"
    t = decision.ticker
    assert t.enabled is False
    assert t.disarm_reason == TickerDisarmReason.FAILURE_NEEDS_HUMAN
    assert t.pending_entry is False


@pytest.mark.unit
def test_free_retry_defers_to_a_pending_entry(seeded, issue, states, runner_for_workspace):
    """A transient failure with an entry already owed keeps that entry
    instead of stacking a free retry on top of it."""
    _move(issue, states, "in_progress")
    before = timezone.now()
    _ticker(issue, used=2, enabled=True, next_run_at=before, pending_entry=True, pending_entry_free=True)
    run = _failed_run(issue, runner_for_workspace, reason="agent_error.provider_network")
    decision = scheduling.reconcile(issue, TickerEvent.run_ended(run))
    assert decision.reason.endswith(":pending-entry-kept")
    assert decision.ticker.pending_entry is True
    assert decision.ticker.next_run_at == before  # not pushed back by a backoff

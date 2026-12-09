# Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.
# DEPRECATED (2026-12-07): the Python/Django backend is deprecated and frozen.
# The active backend is rust-api/. Do not change or build on this file —
# make the change in rust-api/ instead.

"""First-run sample ticket (PDASHOSS01-395): start, dedupe, assign frame,
verified completion and failure reasons."""

from __future__ import annotations

import hashlib
from datetime import timedelta
from unittest.mock import patch
from uuid import uuid4

import pytest
from django.utils import timezone

from pi_dash.db.models import ProjectMember, State, User
from pi_dash.db.models.issue import Issue, IssueComment
from pi_dash.runner.failure import RunFailureReason, classify
from pi_dash.runner.models import (
    AgentRun,
    AgentRunStatus,
    PinKind,
    Pod,
    Runner,
    RunnerStatus,
)
from pi_dash.runner.services import sample as sample_service
from pi_dash.runner.services.matcher import _build_assign_msg
from pi_dash.runner.services.run_lifecycle import finalize_run_terminal

URL = "/api/runners/{}/sample/"


@pytest.fixture(autouse=True)
def _stub_send_to_runner():
    with patch("pi_dash.runner.services.pubsub.send_to_runner"):
        yield


@pytest.fixture(autouse=True)
def _on_commit_immediate():
    with patch("django.db.transaction.on_commit", side_effect=lambda fn, **kw: fn()):
        yield


@pytest.fixture(autouse=True)
def _no_celery():
    with patch("pi_dash.runner.tasks.apply_agent_run_terminal_effects.delay"):
        yield


@pytest.fixture
def states(project):
    """The states a project carries, including a ticking one."""
    State.objects.filter(project=project).delete()
    made = {}
    for name, group, default in (
        ("Backlog", "backlog", True),
        ("Todo", "unstarted", False),
        ("In Progress", "started", False),
        ("AI Completed", "completed", False),
        ("Done", "completed", False),
    ):
        made[name] = State.objects.create(
            project=project, workspace=project.workspace, name=name, group=group, default=default
        )
    return made


@pytest.fixture
def member(create_user, project):
    ProjectMember.objects.get_or_create(
        project=project, member=create_user, defaults={"role": 20, "workspace": project.workspace}
    )
    return create_user


@pytest.fixture
def runner(db, member, workspace, project):
    return Runner.objects.create(
        owner=member,
        workspace=workspace,
        pod=Pod.default_for_project(project),
        name="sampleR",
        status=RunnerStatus.ONLINE,
        last_heartbeat_at=timezone.now(),
        refresh_token_generation=1,
        enrolled_at=timezone.now(),
        dev_metadata={"sample_policy": 1},
    )


@pytest.fixture
def client(api_client, member):
    api_client.force_authenticate(user=member)
    return api_client


def _start(client, runner):
    return client.post(URL.format(runner.id), {}, format="json")


def _take(run, runner):
    """What the matcher does when it hands the run to the runner."""
    AgentRun.objects.filter(pk=run.pk).update(
        status=AgentRunStatus.RUNNING, runner=runner, owner=runner.owner, assigned_at=timezone.now()
    )


def _verified_payload(content=sample_service.SAMPLE_EXPECTED_CONTENT + "\n", **overrides):
    result = {
        "file_name": sample_service.SAMPLE_FILE_NAME,
        "content": content,
        "sha256": hashlib.sha256(content.encode()).hexdigest(),
        "verified": True,
    }
    result.update(overrides)
    return {"sample_result": result}


# -- start ------------------------------------------------------------------


@pytest.mark.unit
def test_start_creates_one_sample_issue_and_one_pinned_run(db, client, runner, states):
    resp = _start(client, runner)

    assert resp.status_code == 201, resp.data
    assert resp.data["created"] is True
    issue = Issue.objects.get(pk=resp.data["issue"]["id"])
    assert issue.external_source == sample_service.SAMPLE_EXTERNAL_SOURCE
    assert issue.assigned_runner_id == runner.id
    # A non-ticking state: the sample must not also get the normal agent run.
    assert issue.state_id == states["Backlog"].id
    run = AgentRun.objects.get(work_item=issue)
    assert str(run.id) == resp.data["run"]["id"]
    assert run.pinned_runner_id == runner.id
    assert run.pin_kind == PinKind.DEDICATED
    assert run.executor_kind == "local_runner"
    assert run.run_config == {"sample": sample_service.sample_spec()}
    # Plain prompt: no Pi Dash CLI or git steps.
    assert "pidash " not in run.prompt
    assert "git" not in run.prompt.lower()


@pytest.mark.unit
def test_repeated_start_is_deduped_to_one_run(db, client, runner, states):
    first = _start(client, runner)
    second = _start(client, runner)

    assert first.status_code == 201
    assert second.status_code == 200, second.data
    assert second.data["created"] is False
    assert second.data["run"]["id"] == first.data["run"]["id"]
    assert Issue.objects.filter(external_source=sample_service.SAMPLE_EXTERNAL_SOURCE).count() == 1
    assert AgentRun.objects.filter(work_item_id=first.data["issue"]["id"]).count() == 1


@pytest.mark.unit
def test_start_after_a_passed_sample_returns_that_run(db, client, runner, states):
    first = _start(client, runner)
    run = AgentRun.objects.get(pk=first.data["run"]["id"])
    _take(run, runner)
    finalize_run_terminal(runner, run.id, AgentRunStatus.COMPLETED, done_payload=_verified_payload())

    again = _start(client, runner)

    assert again.status_code == 200
    assert again.data["run"]["id"] == str(run.id)
    assert AgentRun.objects.filter(work_item_id=first.data["issue"]["id"]).count() == 1


@pytest.mark.unit
def test_start_after_a_failed_sample_starts_a_new_run_on_the_same_issue(db, client, runner, states):
    first = _start(client, runner)
    run = AgentRun.objects.get(pk=first.data["run"]["id"])
    _take(run, runner)
    finalize_run_terminal(
        runner,
        run.id,
        AgentRunStatus.FAILED,
        error_detail="sample output check failed: hello-pidash.txt was not created",
        runner_failure_reason="sample_verification_failed",
    )

    again = _start(client, runner)

    assert again.status_code == 201, again.data
    assert again.data["issue"]["id"] == first.data["issue"]["id"]
    assert again.data["run"]["id"] != str(run.id)


@pytest.mark.unit
def test_start_is_refused_on_an_offline_runner(db, client, runner, states):
    runner.last_heartbeat_at = timezone.now() - timedelta(hours=1)
    runner.save(update_fields=["last_heartbeat_at"])

    resp = _start(client, runner)

    assert resp.status_code == 409
    assert resp.data["code"] == "runner_offline"
    assert not AgentRun.objects.exists()


@pytest.mark.unit
def test_start_is_refused_on_a_paused_runner(db, client, runner, states):
    runner.paused_at = timezone.now()
    runner.save(update_fields=["paused_at"])

    resp = _start(client, runner)

    assert resp.status_code == 409
    assert resp.data["code"] == "runner_paused"


@pytest.mark.unit
@pytest.mark.parametrize("metadata", [{}, {"sample_policy": 0}, {"sample_policy": "1"}])
def test_start_is_refused_on_a_runner_without_the_sample_policy(db, client, runner, states, metadata):
    # A runner that predates the sample policy ignores the `sample` field and
    # would run the prompt under the operator's own agent config.
    runner.dev_metadata = metadata
    runner.save(update_fields=["dev_metadata"])

    resp = _start(client, runner)

    assert resp.status_code == 409
    assert resp.data["code"] == "runner_outdated"
    assert not AgentRun.objects.exists()


@pytest.mark.unit
def test_a_repeated_start_still_returns_the_run_after_the_runner_loses_the_policy(db, client, runner, states):
    first = _start(client, runner)
    runner.dev_metadata = {}
    runner.save(update_fields=["dev_metadata"])

    again = _start(client, runner)

    assert again.status_code == 200
    assert again.data["run"]["id"] == first.data["run"]["id"]


@pytest.mark.unit
def test_start_on_someone_elses_runner_is_not_found(db, api_client, runner, states):
    other = User.objects.create(email=f"o-{uuid4().hex[:8]}@example.com", username=uuid4().hex[:12])
    api_client.force_authenticate(user=other)

    resp = _start(api_client, runner)

    assert resp.status_code == 404
    assert not Issue.objects.filter(external_source=sample_service.SAMPLE_EXTERNAL_SOURCE).exists()


# -- assign frame -----------------------------------------------------------


@pytest.mark.unit
def test_assign_frame_carries_the_sample_only_on_a_sample_run(db, client, runner, states, workspace):
    run = AgentRun.objects.get(pk=_start(client, runner).data["run"]["id"])
    msg = _build_assign_msg(run)
    assert msg["sample"] == {
        "file_name": sample_service.SAMPLE_FILE_NAME,
        "expected_content": sample_service.SAMPLE_EXPECTED_CONTENT,
    }
    assert msg["repo_url"] is None

    plain = AgentRun.objects.create(
        workspace=workspace, created_by=runner.owner, pod=runner.pod, prompt="x", run_config={}
    )
    assert "sample" not in _build_assign_msg(plain)


# -- completion -------------------------------------------------------------


def _complete(client, runner, states, payload):
    resp = _start(client, runner)
    run = AgentRun.objects.get(pk=resp.data["run"]["id"])
    _take(run, runner)
    finalize_run_terminal(runner, run.id, AgentRunStatus.COMPLETED, done_payload=payload)
    return Issue.objects.get(pk=resp.data["issue"]["id"])


def _comments(issue):
    return list(IssueComment.objects.filter(issue=issue).values_list("comment_html", flat=True))


@pytest.mark.unit
def test_verified_result_is_posted_and_the_issue_moves_to_done(db, client, runner, states):
    issue = _complete(client, runner, states, _verified_payload())

    assert issue.state_id == states["Done"].id
    assert issue.completed_at is not None
    [body] = _comments(issue)
    assert sample_service.SAMPLE_EXPECTED_CONTENT in body
    assert hashlib.sha256((sample_service.SAMPLE_EXPECTED_CONTENT + "\n").encode()).hexdigest() in body


@pytest.mark.unit
@pytest.mark.parametrize(
    "payload",
    [
        {},  # an old runner that ignored the sample field
        _verified_payload(verified=False),
        _verified_payload(content="something else"),
        _verified_payload(file_name="other.txt"),
        _verified_payload(sha256="0" * 64),
    ],
    ids=["no_result", "not_verified", "wrong_content", "wrong_file", "bad_checksum"],
)
def test_unconfirmed_result_leaves_the_issue_open(db, client, runner, states, payload):
    issue = _complete(client, runner, states, payload)

    assert issue.state_id == states["Backlog"].id
    [body] = _comments(issue)
    assert "could not be confirmed" in body

    # The server did not accept that result, so it has not passed: the next
    # start runs the sample again on the same issue.
    again = _start(client, runner)
    assert again.status_code == 201, again.data
    assert again.data["issue"]["id"] == str(issue.id)
    assert AgentRun.objects.filter(work_item=issue).count() == 2


@pytest.mark.unit
def test_completion_of_an_ordinary_run_is_untouched(db, runner, states, project):
    issue = Issue.objects.create(project=project, workspace=project.workspace, name="x", state=states["Todo"])
    run = AgentRun.objects.create(
        workspace=project.workspace,
        created_by=runner.owner,
        pod=runner.pod,
        prompt="x",
        work_item=issue,
        status=AgentRunStatus.RUNNING,
        runner=runner,
        owner=runner.owner,
        assigned_at=timezone.now(),
    )
    finalize_run_terminal(runner, run.id, AgentRunStatus.COMPLETED, done_payload=_verified_payload())

    issue.refresh_from_db()
    assert issue.state_id == states["Todo"].id
    assert _comments(issue) == []


# -- failure reasons --------------------------------------------------------


@pytest.mark.unit
@pytest.mark.parametrize(
    ("runner_reason", "expected"),
    [
        ("sample_rejected", RunFailureReason.SAMPLE_REJECTED),
        ("sample_verification_failed", RunFailureReason.SAMPLE_VERIFICATION_FAILED),
    ],
)
def test_sample_failure_reasons_are_classified(runner_reason, expected):
    assert classify("provider says 401 unauthorized", runner_reason=runner_reason) == expected


@pytest.mark.unit
def test_rejected_sample_fails_with_its_reason_and_stays_open(db, client, runner, states):
    resp = _start(client, runner)
    run = AgentRun.objects.get(pk=resp.data["run"]["id"])
    _take(run, runner)
    finalize_run_terminal(
        runner,
        run.id,
        AgentRunStatus.FAILED,
        error_detail="sample rejected: Claude Code 2.0.1 is older than 2.1.0",
        runner_failure_reason="sample_rejected",
    )

    run.refresh_from_db()
    assert run.failure_reason == "sample_rejected"
    issue = Issue.objects.get(pk=resp.data["issue"]["id"])
    assert issue.state_id == states["Backlog"].id


# -- start state, other runners and restarts ---------------------------------


def _second_runner(project, owner, name="sampleR2"):
    return Runner.objects.create(
        owner=owner,
        workspace=project.workspace,
        pod=Pod.default_for_project(project),
        name=name,
        status=RunnerStatus.ONLINE,
        last_heartbeat_at=timezone.now(),
        refresh_token_generation=1,
        enrolled_at=timezone.now(),
        dev_metadata={"sample_policy": 1},
    )


@pytest.mark.unit
def test_start_state_skips_hidden_states_and_prefers_backlog(db, client, runner, project):
    """A default project since NEWPIDASH-417: "Todo" is hidden and "Paused" is
    the visible unstarted state. The sample starts in "Backlog"."""
    State.objects.filter(project=project).delete()
    for name, group, default, hidden in (
        ("Todo", "unstarted", False, True),
        ("Paused", "unstarted", False, False),
        ("Backlog", "backlog", True, False),
        ("Done", "completed", False, False),
    ):
        State.all_state_objects.create(
            project=project, workspace=project.workspace, name=name, group=group, default=default, is_hidden=hidden
        )

    resp = _start(client, runner)

    assert resp.status_code == 201, resp.data
    assert Issue.objects.get(pk=resp.data["issue"]["id"]).state.name == "Backlog"


@pytest.mark.unit
def test_start_on_another_runner_while_one_is_in_flight_is_refused(db, client, runner, states, project, member):
    first = _start(client, runner)
    other = _second_runner(project, member)

    resp = _start(client, other)

    assert resp.status_code == 409, resp.data
    assert resp.data["code"] == "sample_running_elsewhere"
    assert "run" not in resp.data
    assert AgentRun.objects.filter(work_item_id=first.data["issue"]["id"]).count() == 1


@pytest.mark.unit
def test_another_runner_can_run_the_sample_after_one_passed(db, client, runner, states, project, member):
    issue = _complete(client, runner, states, _verified_payload())
    assert issue.state_id == states["Done"].id
    passed = AgentRun.objects.get(work_item=issue)
    other = _second_runner(project, member)

    resp = _start(client, other)

    assert resp.status_code == 201, resp.data
    assert resp.data["issue"]["id"] == str(issue.id)
    assert resp.data["run"]["id"] != str(passed.id)
    issue.refresh_from_db()
    assert issue.assigned_runner_id == other.id
    # Back in the start state until this runner's run passes.
    assert issue.state_id == states["Backlog"].id
    assert issue.completed_at is None
    # The first runner still gets its own passed run back.
    again = _start(client, runner)
    assert again.status_code == 409  # the second runner's run is in flight


@pytest.mark.unit
def test_restart_puts_the_issue_back_in_a_non_ticking_state(db, client, runner, states):
    first = _start(client, runner)
    run = AgentRun.objects.get(pk=first.data["run"]["id"])
    _take(run, runner)
    finalize_run_terminal(runner, run.id, AgentRunStatus.FAILED, error_detail="boom")
    Issue.objects.filter(pk=first.data["issue"]["id"]).update(state=states["In Progress"])

    again = _start(client, runner)

    assert again.status_code == 201, again.data
    issue = Issue.objects.get(pk=first.data["issue"]["id"])
    assert issue.state_id == states["Backlog"].id


@pytest.mark.unit
@pytest.mark.parametrize("status", [AgentRunStatus.BLOCKED, AgentRunStatus.CANCELLED, AgentRunStatus.REFUSED])
def test_sample_run_ending_without_a_result_says_why(db, client, runner, states, status):
    resp = _start(client, runner)
    run = AgentRun.objects.get(pk=resp.data["run"]["id"])
    _take(run, runner)
    finalize_run_terminal(runner, run.id, status)

    issue = Issue.objects.get(pk=resp.data["issue"]["id"])
    assert issue.state_id == states["Backlog"].id
    bodies = _comments(issue)
    assert any(f"ended without a result ({status.value})" in b for b in bodies), bodies


@pytest.mark.unit
def test_start_by_a_non_member_is_forbidden(db, client, runner, states, project, member):
    ProjectMember.objects.filter(project=project, member=member).update(is_active=False)

    resp = _start(client, runner)

    assert resp.status_code == 403
    assert resp.data["code"] == "not_project_member"


@pytest.mark.unit
def test_start_on_a_revoked_runner_is_refused(db, client, runner, states):
    runner.revoked_at = timezone.now()
    runner.save(update_fields=["revoked_at"])

    resp = _start(client, runner)

    assert resp.status_code == 409
    assert resp.data["code"] == "runner_revoked"

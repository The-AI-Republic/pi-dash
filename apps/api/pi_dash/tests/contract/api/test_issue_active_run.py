# Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.
# DEPRECATED (2026-12-07): the Python/Django backend is deprecated and frozen.
# The active backend is rust-api/. Do not change or build on this file —
# make the change in rust-api/ instead.

"""The ``active_run`` block on v1 single-issue reads (PDASHOSS01-407).

``pidash issue busy`` reads it to tell an outside agent that a run owns
the issue's branch, so it comments instead of pushing. The block matches
the Rust API (NEWPIDASH-251 + PDASHOSS01-407) key for key; it is absent
``null`` when no run occupies the issue's one-active-run slot. Runner
metadata (``runner_id``, ``runner_last_heartbeat_at``) is shown only to
readers who may view the runner.
"""

from __future__ import annotations

from datetime import datetime, timezone as dt_timezone
from unittest import mock

import pytest
from django.db import connections, router
from django.test import override_settings
from django.test.utils import CaptureQueriesContext
from rest_framework import status

from pi_dash.db.models import ProjectMember, User, WorkspaceMember
from pi_dash.db.models.issue import Issue
from pi_dash.db.models.state import State
from pi_dash.runner.models import AgentRun, AgentRunStatus, Pod, Runner, RunnerStatus
from pi_dash.utils.core.dbrouters import ReadReplicaRouter

ACTIVE_RUN_KEYS = [
    "id",
    "status",
    "runner_id",
    "created_at",
    "assigned_at",
    "started_at",
    "age_seconds",
    "runner_last_heartbeat_at",
    "branch",
]


@pytest.fixture(autouse=True)
def _no_activity():
    with mock.patch("pi_dash.bgtasks.issue_activities_task.issue_activity.delay"):
        yield


@pytest.fixture
def pod(project):
    return Pod.default_for_project(project)


@pytest.fixture
def issue(workspace, project, create_user):
    ProjectMember.objects.get_or_create(project=project, member=create_user, defaults={"role": 20, "is_active": True})
    state = State.objects.create(name="Todo", group="unstarted", workspace=workspace, project=project)
    return Issue.objects.create(
        name="Busy branch",
        workspace=workspace,
        project=project,
        state=state,
        created_by=create_user,
    )


@pytest.fixture
def runner(create_user, workspace, pod):
    return Runner.objects.create(
        owner=create_user,
        workspace=workspace,
        pod=pod,
        name="laptop",
        status=RunnerStatus.ONLINE,
        last_heartbeat_at=datetime(2026, 11, 27, 16, 59, 30, tzinfo=dt_timezone.utc),
    )


def _run(issue, pod, user, run_status, runner=None, run_config=None):
    run = AgentRun.objects.create(
        workspace=issue.workspace,
        created_by=user,
        pod=pod,
        work_item=issue,
        status=run_status,
        runner=runner,
        run_config=run_config or {},
    )
    if runner is not None:
        AgentRun.objects.filter(pk=run.pk).update(
            assigned_at=datetime(2026, 11, 27, 16, 50, 0, 250000, tzinfo=dt_timezone.utc),
            started_at=datetime(2026, 11, 27, 16, 50, 5, tzinfo=dt_timezone.utc),
        )
        run.refresh_from_db()
    return run


def _detail(workspace, issue):
    return f"/api/v1/workspaces/{workspace.slug}/projects/{issue.project_id}/work-items/{issue.id}/"


def _external(workspace, issue):
    return (
        f"/api/v1/workspaces/{workspace.slug}/projects/{issue.project_id}/work-items/"
        f"?external_id={issue.external_id}&external_source={issue.external_source}"
    )


def _by_identifier(workspace, issue):
    return f"/api/v1/workspaces/{workspace.slug}/work-items/{issue.project.identifier}-{issue.sequence_id}/"


@pytest.mark.contract
@pytest.mark.django_db
class TestIssueActiveRun:
    def test_running_run_reports_run_and_branch(self, api_key_client, workspace, issue, pod, runner, create_user):
        issue.git_work_branch = "pi-dash/def-1"
        issue.save(update_fields=["git_work_branch"])
        run = _run(issue, pod, create_user, AgentRunStatus.RUNNING, runner=runner)

        for url in (_detail(workspace, issue), _by_identifier(workspace, issue)):
            resp = api_key_client.get(url)
            assert resp.status_code == status.HTTP_200_OK, resp.content
            block = resp.json()["active_run"]
            assert list(block) == ACTIVE_RUN_KEYS
            assert block["id"] == str(run.id)
            assert block["status"] == "running"
            assert block["runner_id"] == str(runner.id)
            assert block["created_at"] == run.created_at.astimezone(dt_timezone.utc).isoformat()
            assert block["assigned_at"] == "2026-11-27T16:50:00.250000+00:00"
            assert block["started_at"] == "2026-11-27T16:50:05+00:00"
            assert isinstance(block["age_seconds"], int) and block["age_seconds"] >= 0
            assert block["runner_last_heartbeat_at"] == "2026-11-27T16:59:30+00:00"
            assert block["branch"] == "pi-dash/def-1"

    def test_branch_falls_back_to_the_run_pin(self, api_key_client, workspace, issue, pod, create_user):
        _run(issue, pod, create_user, AgentRunStatus.QUEUED, run_config={"git_work_branch": " feat/pinned "})

        block = api_key_client.get(_detail(workspace, issue)).json()["active_run"]
        assert block["status"] == "queued"
        assert block["runner_id"] is None
        assert block["assigned_at"] is None and block["started_at"] is None
        assert block["runner_last_heartbeat_at"] is None
        assert block["branch"] == "feat/pinned"

    def test_no_branch_known_is_null(self, api_key_client, workspace, issue, pod, create_user):
        _run(issue, pod, create_user, AgentRunStatus.QUEUED, run_config={"git_work_branch": None})

        assert api_key_client.get(_detail(workspace, issue)).json()["active_run"]["branch"] is None

    def test_idle_issue_reports_null(self, api_key_client, workspace, issue, pod, create_user):
        """Idle reads as ``"active_run": null`` (key present), so a client can
        tell an idle issue from a server that has no ``active_run`` at all."""
        issue.git_work_branch = "pi-dash/def-1"
        issue.external_id = "ext-1"
        issue.external_source = "github"
        issue.save(update_fields=["git_work_branch", "external_id", "external_source"])
        _run(issue, pod, create_user, AgentRunStatus.COMPLETED)

        for url in (_detail(workspace, issue), _by_identifier(workspace, issue), _external(workspace, issue)):
            body = api_key_client.get(url).json()
            assert "active_run" in body, url
            assert body["active_run"] is None

    def test_unstarted_run_reports_its_dispatch_pin(self, api_key_client, workspace, issue, pod, create_user):
        """Before the run starts, the branch pinned at dispatch is the one the
        runner will check out, even if the issue's branch changed since."""
        issue.git_work_branch = "pi-dash/edited-later"
        issue.save(update_fields=["git_work_branch"])
        for run_status in (AgentRunStatus.QUEUED, AgentRunStatus.ASSIGNED, AgentRunStatus.WAITING_FOR_WORKTREE):
            run = _run(issue, pod, create_user, run_status, run_config={"git_work_branch": "feat/a"})
            block = api_key_client.get(_detail(workspace, issue)).json()["active_run"]
            assert block["id"] == str(run.id)
            assert block["branch"] == "feat/a", run_status
            run.delete()
        # Once running, the issue field (where the run records the branch it
        # cuts) wins again.
        _run(issue, pod, create_user, AgentRunStatus.RUNNING, run_config={"git_work_branch": "feat/a"})
        assert api_key_client.get(_detail(workspace, issue)).json()["active_run"]["branch"] == "pi-dash/edited-later"

    def test_runner_metadata_hidden_from_non_owners(self, api_key_client, workspace, issue, pod, create_user):
        """Only the runner's owner (``can_view_runner``) sees which runner holds
        the run and its heartbeat; everyone else still sees the run itself."""
        other = User.objects.create(email="other-owner@example.com", username="other-owner")
        WorkspaceMember.objects.create(workspace=workspace, member=other, role=20)
        foreign = Runner.objects.create(
            owner=other,
            workspace=workspace,
            pod=pod,
            name="their-laptop",
            status=RunnerStatus.ONLINE,
            last_heartbeat_at=datetime(2026, 11, 27, 16, 59, 30, tzinfo=dt_timezone.utc),
        )
        run = _run(issue, pod, create_user, AgentRunStatus.RUNNING, runner=foreign)

        block = api_key_client.get(_detail(workspace, issue)).json()["active_run"]
        assert list(block) == ACTIVE_RUN_KEYS
        assert block["id"] == str(run.id)
        assert block["status"] == "running"
        assert block["runner_id"] is None
        assert block["runner_last_heartbeat_at"] is None

    def test_fields_gate_and_list_rows(self, api_key_client, workspace, issue, pod, runner, create_user):
        _run(issue, pod, create_user, AgentRunStatus.RUNNING, runner=runner)

        assert "active_run" not in api_key_client.get(_detail(workspace, issue) + "?fields=id,name").json()
        only = api_key_client.get(_detail(workspace, issue) + "?fields=active_run").json()
        assert only["active_run"]["status"] == "running"
        rows = api_key_client.get(
            f"/api/v1/workspaces/{workspace.slug}/projects/{issue.project_id}/work-items/"
        ).json()["results"]
        assert rows and all("active_run" not in row for row in rows)


class _MirroredReplicaRouter(ReadReplicaRouter):
    """``ReadReplicaRouter`` with the replica mirroring the primary.

    It records every model whose read it routes, then answers ``default``
    so the query still succeeds. A query pinned with ``.using("default")``
    never asks the router; one that drops the pin would have gone to the
    replica in production and shows up in ``routed_reads``.

    The record lives on the instance and each test builds its own spy, so
    nothing one test routed can survive into another."""

    def __init__(self):
        self.routed_reads = []

    def db_for_read(self, model, **hints):
        decided = super().db_for_read(model, **hints)
        self.routed_reads.append((model, decided))
        return "default"


@pytest.mark.django_db
def test_active_run_reads_the_primary_under_replica_routing(issue, pod, runner, create_user):
    """The ownership check must not lag behind the primary: with replica
    routing on, the run, its runner and the branch inputs still come from
    ``default``. The router mirrors the replica onto the primary, so the
    returned values alone cannot tell the two apart; the test checks which
    alias each read used (PDASHOSS01-466)."""
    from pi_dash.api.serializers.issue import active_run_summary

    issue.git_work_branch = "pi-dash/def-1"
    issue.save(update_fields=["git_work_branch"])
    run = _run(issue, pod, create_user, AgentRunStatus.RUNNING, runner=runner)
    replica_spy = _MirroredReplicaRouter()
    with mock.patch("pi_dash.utils.core.dbrouters.should_use_read_replica", return_value=True):
        with override_settings(DATABASE_ROUTERS=[replica_spy]):
            # The spy itself: an unpinned read is routed to the replica.
            assert router.db_for_read(AgentRun) == "default"
            assert replica_spy.routed_reads == [(AgentRun, "replica")]
            replica_spy.routed_reads.clear()
            with CaptureQueriesContext(connections["default"]) as on_primary:
                summary = active_run_summary(issue, viewer=create_user)

    assert summary["id"] == str(run.id)
    assert summary["branch"] == "pi-dash/def-1"
    assert summary["runner_last_heartbeat_at"] == "2026-11-27T16:59:30+00:00"
    replica_reads = [model for model, decided in replica_spy.routed_reads if decided == "replica"]
    assert replica_reads == []
    primary_sql = " ".join(q["sql"] for q in on_primary.captured_queries)
    for model in (AgentRun, Runner, Issue):
        assert f'FROM "{model._meta.db_table}"' in primary_sql, model


def test_replica_spy_records_reads_per_instance():
    """Each spy keeps its own record, so a test that fails between routing a
    read and checking it cannot leak that read into a later test
    (PDASHOSS01-469)."""
    first, second = _MirroredReplicaRouter(), _MirroredReplicaRouter()
    first.db_for_read(AgentRun)
    assert len(first.routed_reads) == 1
    assert second.routed_reads == []

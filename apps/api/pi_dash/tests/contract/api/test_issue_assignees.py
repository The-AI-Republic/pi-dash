# Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.
# DEPRECATED (2026-12-07): the Python/Django backend is deprecated and frozen.
# The active backend is rust-api/. Do not change or build on this file —
# make the change in rust-api/ instead.

"""Assigning people through the v1 work-item endpoints (PDASHOSS01-443).

``pidash issue create|patch --assignee`` and ``--clear-assignees`` send the
``assignees`` list of user UUIDs, and ``pidash member list`` reads the
project members endpoint to resolve names. These tests pin the server side
of that contract, and that assigning a person only changes who owns the
work: it does not fire the state-transition hook that dispatches agent runs,
and it leaves existing runs untouched.
"""

from unittest import mock

import pytest
from rest_framework import status as http_status

from pi_dash.db.models import Issue, IssueAssignee, Project, ProjectMember, State, User
from pi_dash.runner.models import AgentRun, AgentRunStatus, Pod


@pytest.fixture(autouse=True)
def _no_celery():
    with (
        mock.patch("pi_dash.api.views.issue.issue_activity.delay"),
        mock.patch("pi_dash.api.views.issue.model_activity.delay"),
    ):
        yield


@pytest.fixture
def assign_project(db, workspace, create_user):
    project = Project.objects.create(name="Assign", identifier="ASGN", workspace=workspace, created_by=create_user)
    ProjectMember.objects.get_or_create(project=project, member=create_user, defaults={"role": 20, "is_active": True})
    return project


@pytest.fixture
def owner(db, workspace, assign_project):
    user = User.objects.create(email="owner-443@example.com", username="owner443", display_name="owner443")
    ProjectMember.objects.create(project=assign_project, member=user, role=20, is_active=True)
    return user


@pytest.fixture
def in_progress_issue(assign_project, create_user):
    state = State.objects.create(name="In Progress", project=assign_project, group="started")
    return Issue.objects.create(
        name="Hand-off",
        project=assign_project,
        workspace=assign_project.workspace,
        state=state,
        created_by=create_user,
    )


def _detail_url(workspace, project, issue_id):
    return f"/api/v1/workspaces/{workspace.slug}/projects/{project.id}/work-items/{issue_id}/"


def _assignee_ids(issue):
    return {str(a) for a in IssueAssignee.objects.filter(issue=issue).values_list("assignee_id", flat=True)}


@pytest.mark.contract
def test_members_list_carries_what_the_cli_resolves_on(api_key_client, workspace, assign_project, owner):
    resp = api_key_client.get(f"/api/v1/workspaces/{workspace.slug}/projects/{assign_project.id}/members/")
    assert resp.status_code == http_status.HTTP_200_OK
    row = next(r for r in resp.json() if r["id"] == str(owner.id))
    assert row["display_name"] == "owner443"
    assert row["email"] == "owner-443@example.com"
    assert {"first_name", "last_name"} <= row.keys()


@pytest.mark.contract
def test_create_with_assignees_assigns_them(api_key_client, workspace, assign_project, owner):
    resp = api_key_client.post(
        f"/api/v1/workspaces/{workspace.slug}/projects/{assign_project.id}/work-items/",
        {"name": "Hand-off", "assignees": [str(owner.id)]},
        format="json",
    )
    assert resp.status_code == http_status.HTTP_201_CREATED, resp.content
    assert resp.data["assignees"] == [str(owner.id)]
    assert _assignee_ids(Issue.objects.get(pk=resp.data["id"])) == {str(owner.id)}


@pytest.mark.contract
def test_patch_assignees_then_clear(api_key_client, workspace, assign_project, owner, in_progress_issue):
    url = _detail_url(workspace, assign_project, in_progress_issue.id)

    resp = api_key_client.patch(url, {"assignees": [str(owner.id)]}, format="json")
    assert resp.status_code == http_status.HTTP_200_OK, resp.content
    assert resp.data["assignees"] == [str(owner.id)]
    assert _assignee_ids(in_progress_issue) == {str(owner.id)}

    resp = api_key_client.patch(url, {"assignees": []}, format="json")
    assert resp.status_code == http_status.HTTP_200_OK, resp.content
    assert resp.data["assignees"] == []
    assert _assignee_ids(in_progress_issue) == set()


@pytest.mark.contract
def test_patch_drops_a_non_member_which_the_cli_reports(
    api_key_client, workspace, assign_project, owner, in_progress_issue
):
    """The server silently filters out non-members; the CLI checks every
    ``--assignee`` against the member list first and flags any user the
    response leaves out, so this filter must stay observable in the reply."""
    outsider = User.objects.create(email="outsider-443@example.com", username="outsider443")
    resp = api_key_client.patch(
        _detail_url(workspace, assign_project, in_progress_issue.id),
        {"assignees": [str(owner.id), str(outsider.id)]},
        format="json",
    )
    assert resp.status_code == http_status.HTTP_200_OK, resp.content
    assert resp.data["assignees"] == [str(owner.id)]


@pytest.mark.contract
def test_assigning_a_person_leaves_the_run_state_unchanged(
    api_key_client, workspace, assign_project, owner, in_progress_issue, create_user
):
    run = AgentRun.objects.create(
        workspace=workspace,
        created_by=create_user,
        pod=Pod.default_for_project(assign_project),
        work_item=in_progress_issue,
        status=AgentRunStatus.RUNNING,
    )
    runs_before = AgentRun.objects.filter(work_item=in_progress_issue).count()
    state_before = in_progress_issue.state_id

    with mock.patch("pi_dash.orchestration.signals.handle_issue_state_transition") as transition:
        resp = api_key_client.patch(
            _detail_url(workspace, assign_project, in_progress_issue.id),
            {"assignees": [str(owner.id)]},
            format="json",
        )

    assert resp.status_code == http_status.HTTP_200_OK, resp.content
    transition.assert_not_called()
    in_progress_issue.refresh_from_db()
    assert in_progress_issue.state_id == state_before
    assert AgentRun.objects.filter(work_item=in_progress_issue).count() == runs_before
    run.refresh_from_db()
    assert run.status == AgentRunStatus.RUNNING

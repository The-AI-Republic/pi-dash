# Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.
# DEPRECATED (2026-12-07): the Python/Django backend is deprecated and frozen.
# The active backend is rust-api/. Do not change or build on this file —
# make the change in rust-api/ instead.

import types

import pytest
from pydantic_ai import ModelRetry

from pi_dash.assistant.models import (
    AssistantMessage,
    AssistantThread,
    AssistantTurn,
    MessageKind,
)
from pi_dash.assistant.tools import _scoping, comments, issues, runs
from pi_dash.db.models import Issue, IssueComment
from pi_dash.tests.contract.assistant.conftest import (
    ROLE_ADMIN,
    ROLE_GUEST,
    ROLE_MEMBER,
    fake_ctx,
    make_deps,
)

pytestmark = pytest.mark.django_db


@pytest.fixture
def member_ctx(world):
    thread = AssistantThread.objects.create(workspace=world.ws, user=world.member)
    turn = AssistantTurn.objects.create(thread=thread)
    deps = make_deps(world.member, world.ws, ROLE_MEMBER, thread_id=thread.id, turn_id=turn.id)
    return fake_ctx(deps), thread, turn


@pytest.fixture
def admin_ctx(world):
    thread = AssistantThread.objects.create(workspace=world.ws, user=world.admin)
    turn = AssistantTurn.objects.create(thread=thread)
    deps = make_deps(world.admin, world.ws, ROLE_ADMIN, thread_id=thread.id, turn_id=turn.id)
    return fake_ctx(deps), thread, turn


@pytest.fixture
def guest_ctx(world):
    thread = AssistantThread.objects.create(workspace=world.ws, user=world.guest)
    turn = AssistantTurn.objects.create(thread=thread)
    deps = make_deps(world.guest, world.ws, ROLE_GUEST, thread_id=thread.id, turn_id=turn.id)
    return fake_ctx(deps), thread, turn


def test_list_projects_scoped(world, member_ctx):
    from pi_dash.assistant.tools import projects

    ctx, *_ = member_ctx
    result = projects.list_projects(ctx)
    names = {p["name"] for p in result}
    assert names == {"Alpha"}  # member is only in project A


def test_create_issue_sets_attribution_and_sequence(world, member_ctx):
    ctx, thread, turn = member_ctx
    res = issues.create_issue(ctx, project_id=str(world.proj_a.id), name="New bug", description_md="Steps")
    assert res["created"] is True

    issue = Issue.objects.get(id=res["id"])
    assert issue.created_via == "assistant"
    assert issue.created_by_id == world.member.id
    assert issue.sequence_id == 3  # issue_a=1, guest_issue=2 -> next is 3
    assert issue.state_id == world.todo.id  # default state
    assert "Steps" in (issue.description_html or "")

    # a tool-activity row was written so the user sees the action
    assert AssistantMessage.objects.filter(thread=thread, kind=MessageKind.TOOL_RESULT).exists()


def test_create_issue_guest_denied(world, guest_ctx):
    ctx, *_ = guest_ctx
    with pytest.raises(_scoping.ToolPermissionError):
        issues.create_issue(ctx, project_id=str(world.proj_a.id), name="nope")


def test_create_comment_attribution(world, member_ctx):
    ctx, *_ = member_ctx
    res = comments.create_comment(ctx, issue_id=str(world.issue_a.id), body_md="Looking into it")
    assert res["created"] is True
    comment = IssueComment.objects.get(id=res["comment_id"])
    assert comment.speaker_type == "agent"
    assert comment.speaker_label == "Pi Dash AI"
    assert comment.actor_id == world.member.id
    assert comment.labels == []


def test_create_comment_can_be_folded(world, member_ctx):
    ctx, *_ = member_ctx
    res = comments.create_comment(
        ctx,
        issue_id=str(world.issue_a.id),
        body_md="No change from the last tick.",
        fold=True,
    )

    assert res["folded"] is True
    comment = IssueComment.objects.get(id=res["comment_id"])
    assert comment.labels == ["fold"]


def test_guest_comment_only_on_own_issue(world, guest_ctx):
    ctx, *_ = guest_ctx
    # guest may comment on their own issue
    res = comments.create_comment(ctx, issue_id=str(world.guest_issue.id), body_md="more info")
    assert res["created"] is True
    # but not on an issue they didn't create
    with pytest.raises(_scoping.ToolPermissionError):
        comments.create_comment(ctx, issue_id=str(world.issue_a.id), body_md="hi")


def test_update_issue_fields(world, member_ctx):
    ctx, *_ = member_ctx
    res = issues.update_issue(ctx, issue_id=str(world.issue_a.id), name="Renamed", priority="high")
    assert res["updated"] is True
    assert set(res["changed"]) == {"name", "priority"}
    world.issue_a.refresh_from_db()
    assert world.issue_a.name == "Renamed"
    assert world.issue_a.priority == "high"


def test_create_issue_with_parent(world, member_ctx):
    ctx, *_ = member_ctx
    res = issues.create_issue(
        ctx,
        project_id=str(world.proj_a.id),
        name="Sub-task",
        parent_issue_id=str(world.issue_a.id),
    )
    assert res["created"] is True
    assert res["parent_id"] == str(world.issue_a.id)
    issue = Issue.objects.get(id=res["id"])
    assert issue.parent_id == world.issue_a.id


def test_create_issue_parent_must_be_same_project(world, admin_ctx):
    ctx, *_ = admin_ctx
    # admin can access both projects, but issue_b (proj_b) still can't parent a
    # proj_a child — the same-project guard, not the access guard, rejects it.
    with pytest.raises(ModelRetry) as exc:
        issues.create_issue(
            ctx,
            project_id=str(world.proj_a.id),
            name="Sub-task",
            parent_issue_id=str(world.issue_b.id),
        )
    assert "same project" in str(exc.value)


def test_create_issue_parent_not_accessible(world, member_ctx):
    ctx, *_ = member_ctx
    # member is not in proj_b, so issue_b is not accessible as a parent.
    with pytest.raises(_scoping.ToolNotFound):
        issues.create_issue(
            ctx,
            project_id=str(world.proj_a.id),
            name="Sub-task",
            parent_issue_id=str(world.issue_b.id),
        )


def test_create_issue_parent_malformed_uuid(world, member_ctx):
    ctx, *_ = member_ctx
    # A non-UUID parent_issue_id (e.g. the assistant passing a human-readable
    # identifier instead of the UUID) must surface as a graceful ToolNotFound
    # (ModelRetry), not an unhandled ValidationError that crashes the turn.
    with pytest.raises(_scoping.ToolNotFound):
        issues.create_issue(
            ctx,
            project_id=str(world.proj_a.id),
            name="Sub-task",
            parent_issue_id="not-a-uuid",
        )


def test_update_issue_set_and_unlink_parent(world, member_ctx):
    ctx, *_ = member_ctx
    # set parent
    res = issues.update_issue(
        ctx, issue_id=str(world.guest_issue.id), parent_issue_id=str(world.issue_a.id)
    )
    assert res["updated"] is True
    assert "parent" in res["changed"]
    world.guest_issue.refresh_from_db()
    assert world.guest_issue.parent_id == world.issue_a.id

    # unlink via null
    res = issues.update_issue(ctx, issue_id=str(world.guest_issue.id), parent_issue_id=None)
    assert "parent" in res["changed"]
    world.guest_issue.refresh_from_db()
    assert world.guest_issue.parent_id is None


def test_update_issue_omitted_parent_left_unchanged(world, member_ctx):
    ctx, *_ = member_ctx
    world.guest_issue.parent = world.issue_a
    world.guest_issue.save(update_fields=["parent"])
    # update another field without passing parent_issue_id
    res = issues.update_issue(ctx, issue_id=str(world.guest_issue.id), name="Renamed")
    assert "parent" not in res["changed"]
    world.guest_issue.refresh_from_db()
    assert world.guest_issue.parent_id == world.issue_a.id  # untouched


def test_update_issue_reject_self_parent(world, member_ctx):
    ctx, *_ = member_ctx
    with pytest.raises(ModelRetry):
        issues.update_issue(
            ctx, issue_id=str(world.issue_a.id), parent_issue_id=str(world.issue_a.id)
        )


def test_update_issue_reject_cycle(world, member_ctx):
    ctx, *_ = member_ctx
    # guest_issue -> issue_a (child of issue_a)
    world.guest_issue.parent = world.issue_a
    world.guest_issue.save(update_fields=["parent"])
    # now try to make issue_a a child of guest_issue -> cycle
    with pytest.raises(ModelRetry):
        issues.update_issue(
            ctx, issue_id=str(world.issue_a.id), parent_issue_id=str(world.guest_issue.id)
        )


def test_dispatch_coding_run(world, member_ctx, mocker):
    ctx, *_ = member_ctx
    fake_run = types.SimpleNamespace(id="11111111-1111-1111-1111-111111111111")
    outcome = types.SimpleNamespace(created_run=fake_run, reason="ok")
    mocker.patch(
        "pi_dash.orchestration.service.handle_issue_state_transition", return_value=outcome
    )
    res = runs.dispatch_coding_run(ctx, issue_id=str(world.issue_a.id))
    assert res["dispatched"] is True
    assert res["run_id"] == str(fake_run.id)
    assert res["new_state"] == "In Progress"


@pytest.fixture
def child_issue(world):
    from pi_dash.tests.contract.assistant.conftest import _issue

    child = _issue(world.proj_a, world.admin, "Child task", seq=3, state=world.in_progress)
    child.parent = world.issue_a
    child.priority = "high"
    child.save(created_by_id=world.admin.id)
    return child


def test_list_issues_unfiltered_is_project_scoped(world, member_ctx, child_issue):
    ctx, *_ = member_ctx
    result = issues.list_issues(ctx, project_id=str(world.proj_a.id))
    ids = {r["id"] for r in result["results"]}
    assert ids == {str(world.issue_a.id), str(world.guest_issue.id), str(child_issue.id)}
    assert str(world.issue_b.id) not in ids


def test_list_issues_filters(world, member_ctx, child_issue):
    ctx, *_ = member_ctx
    pid = str(world.proj_a.id)

    def ids(**kw):
        return {r["id"] for r in issues.list_issues(ctx, project_id=pid, **kw)["results"]}

    assert ids(state="in progress") == {str(child_issue.id)}
    assert ids(state=str(world.todo.id)) == {str(world.issue_a.id), str(world.guest_issue.id)}
    assert ids(state_group="unstarted") == {str(world.issue_a.id), str(world.guest_issue.id)}
    assert ids(parent_issue_id=str(world.issue_a.id)) == {str(child_issue.id)}
    assert ids(parent_issue_id=f"ALP-{world.issue_a.sequence_id}") == {str(child_issue.id)}
    assert ids(parent_issue_id="null") == {str(world.issue_a.id), str(world.guest_issue.id)}
    assert ids(priority="high") == {str(child_issue.id)}
    assert ids(state="Todo", priority="high") == set()


def test_list_issues_unknown_state_name_retries(world, member_ctx):
    ctx, *_ = member_ctx
    with pytest.raises(ModelRetry, match="Valid states: In Progress, Todo"):
        issues.list_issues(ctx, project_id=str(world.proj_a.id), state="Nope")


def test_list_issues_denied_for_unseen_project_with_or_without_filters(world, member_ctx):
    ctx, *_ = member_ctx  # member is not in project B
    with pytest.raises(_scoping.ToolNotFound):
        issues.list_issues(ctx, project_id=str(world.proj_b.id))
    with pytest.raises(_scoping.ToolNotFound):
        issues.list_issues(ctx, project_id=str(world.proj_b.id), state_group="backlog", priority="none")

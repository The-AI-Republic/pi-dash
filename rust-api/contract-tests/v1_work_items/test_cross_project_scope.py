"""Cross-project write scope on the v1 work-item routes (NEWPIDASH-459, DIFF-80).

The v1 comment and link creates gate the caller against the membership in
the URL's project, then write onto the work-item id from the URL without
checking it belongs to that project. A member of project A (with an API
key) can therefore comment on, and link onto, a work item of a project
they are not a member of — including one in another workspace.

Old bug fix: the new system refuses the cross-project write with
404 ``{"error": "The requested resource does not exist."}`` (the existing
missing-row 404 on these routes) while Django pins its old 201. A bogus
issue id answers the same 404 on Rust (Django's old FK-violation 400);
the duplicate-URL guard still answers first, so a duplicate URL keeps
its 400 on both.

Seed: project XB in the caller's workspace plus work item XB1 in it, built
by SQL with fresh ids; the caller is a member of project A only. A second
tenant's issue covers the another-workspace target.
"""

from __future__ import annotations

import uuid

import httpx
import pytest

from _harness.diffs import expect, is_rust

pytestmark = pytest.mark.contract

NOT_FOUND = {"error": "The requested resource does not exist."}


def _comments(ws, pid, iid):
    return f"/api/v1/workspaces/{ws}/projects/{pid}/work-items/{iid}/comments/"


def _comments_deprecated(ws, pid, iid):
    return f"/api/v1/workspaces/{ws}/projects/{pid}/issues/{iid}/comments/"


def _links(ws, pid, iid):
    return f"/api/v1/workspaces/{ws}/projects/{pid}/work-items/{iid}/links/"


def _comment_count(db, issue_id):
    row = db.fetchone(
        "SELECT count(*) AS n FROM issue_comments WHERE issue_id = %s AND deleted_at IS NULL",
        (issue_id,),
    )
    return row["n"]


def _link_count(db, issue_id, url):
    row = db.fetchone(
        "SELECT count(*) AS n FROM issue_links"
        " WHERE issue_id = %s AND url = %s AND deleted_at IS NULL",
        (issue_id, url),
    )
    return row["n"]


def _setup_xb(seeder, workspace_id):
    """Second project in the same workspace, with one work item in it."""
    project = seeder.create_project(workspace_id)
    state = seeder.create_state(workspace_id, project["id"])
    issue = seeder.create_issue(workspace_id, project["id"], state["id"])
    return {"project": project, "issue": issue}


def test_comment_and_link_via_foreign_project_path(
    settings, seeder, db, world, other_world
):
    ws = world["workspace"]["slug"]
    pid_a = world["project"]["id"]
    own_issue = world["issue"]["id"]
    xb = _setup_xb(seeder, world["workspace"]["id"])
    pid_xb, xb1 = xb["project"]["id"], xb["issue"]["id"]
    foreign_issue = other_world["issue"]["id"]
    created_comment_ids: list[str] = []
    created_link_ids: list[str] = []
    try:
        with httpx.Client(
            base_url=settings.base_url, timeout=30, headers=world["headers"]
        ) as caller:
            # Control: a comment on the caller's own issue still 201s.
            control = caller.post(
                _comments(ws, pid_a, own_issue),
                json={"comment_html": "<p>own project</p>"},
            )
            assert control.status_code == 201, control.text
            created_comment_ids.append(control.json()["id"])

            # Direct path as a non-member: 403 on both backends.
            resp = caller.post(
                _comments(ws, pid_xb, xb1),
                json={"comment_html": "<p>direct</p>"},
            )
            assert resp.status_code == 403, resp.text

            # Comment on XB1 under A's path.
            resp = caller.post(
                _comments(ws, pid_a, xb1),
                json={"comment_html": "<p>intruder</p>"},
            )
            assert resp.status_code == expect("DIFF-80", django=201, rust=404)
            if is_rust():
                assert resp.json() == NOT_FOUND
            else:
                created_comment_ids.append(resp.json()["id"])

            # Same through the deprecated /issues/ twin.
            resp = caller.post(
                _comments_deprecated(ws, pid_a, xb1),
                json={"comment_html": "<p>intruder twin</p>"},
            )
            assert resp.status_code == expect("DIFF-80", django=201, rust=404)
            if is_rust():
                assert resp.json() == NOT_FOUND
            else:
                created_comment_ids.append(resp.json()["id"])

            # Link onto XB1 under A's path.
            link_url = f"https://example.com/xb1-{uuid.uuid4().hex[:8]}"
            resp = caller.post(
                _links(ws, pid_a, xb1),
                json={"title": "xb1", "url": link_url},
            )
            assert resp.status_code == expect("DIFF-80", django=201, rust=404)
            if is_rust():
                assert resp.json() == NOT_FOUND
                assert _link_count(db, xb1, link_url) == 0
            else:
                created_link_ids.append(resp.json()["id"])

            # Another workspace's issue under A's path.
            resp = caller.post(
                _comments(ws, pid_a, foreign_issue),
                json={"comment_html": "<p>cross workspace</p>"},
            )
            assert resp.status_code == expect("DIFF-80", django=201, rust=404)
            if is_rust():
                assert resp.json() == NOT_FOUND
                assert _comment_count(db, foreign_issue) == 0
            else:
                created_comment_ids.append(resp.json()["id"])

            # Bogus issue id: Django's old FK-violation 400, Rust's 404.
            bogus = str(uuid.uuid4())
            resp = caller.post(
                _comments(ws, pid_a, bogus),
                json={"comment_html": "<p>bogus</p>"},
            )
            assert resp.status_code == expect("DIFF-80", django=400, rust=404)
            if is_rust():
                assert resp.json() == NOT_FOUND

            if is_rust():
                # Done when: the refused writes left no rows.
                assert _comment_count(db, xb1) == 0
    finally:
        for comment_id in created_comment_ids:
            db.execute("DELETE FROM issue_comments WHERE id = %s", (comment_id,))
        for link_id in created_link_ids:
            db.execute("DELETE FROM issue_links WHERE id = %s", (link_id,))
        db.execute(
            "DELETE FROM descriptions WHERE project_id = %s", (pid_xb,)
        )

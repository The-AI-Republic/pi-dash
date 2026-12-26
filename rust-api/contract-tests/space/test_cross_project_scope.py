"""Cross-project write scope on the public-board routes (NEWPIDASH-459, DIFF-80).

The board comes from the URL anchor, but the issue/comment id from the
URL was never checked against the board's project: any logged-in user —
not even a workspace member — could comment on, react to and vote on a
work item from another project (or another workspace) through a published
board's anchor. The comment list had the same root cause: it filtered by
workspace + issue + EXTERNAL but not by project, so any published board's
anchor exposed EXTERNAL comments on any issue in the workspace.

Old bug fix: the new system refuses the cross-project write with
404 ``{"error": "The required object does not exist."}`` (the existing
missing-row 404 on these routes) while Django pins its old 201, and the
comment list no longer returns rows from other projects (Django pins the
leak).

Seed: project XB in the board's workspace with work item XB1 and EXTERNAL
comment C on it (the outsider's target); the caller is a logged-in user
with no membership anywhere. A second workspace covers the
another-workspace target.
"""

from __future__ import annotations

import pytest

from _harness.diffs import expect, is_rust

pytestmark = pytest.mark.contract

BASE = "/api/public"

NOT_FOUND = {"error": "The required object does not exist."}


def _comments_url(anchor, issue_id, comment_id=None):
    url = f"{BASE}/anchor/{anchor}/issues/{issue_id}/comments/"
    return url if comment_id is None else f"{url}{comment_id}/"


def _issue_reactions_url(anchor, issue_id):
    return f"{BASE}/anchor/{anchor}/issues/{issue_id}/reactions/"


def _comment_reactions_url(anchor, comment_id):
    return f"{BASE}/anchor/{anchor}/comments/{comment_id}/reactions/"


def _votes_url(anchor, issue_id):
    return f"{BASE}/anchor/{anchor}/issues/{issue_id}/votes/"


def _setup_xb(seeder, owner_id, workspace_id):
    """Second project in the board's workspace, with one work item and one
    EXTERNAL comment on it (the outsider's target)."""
    project = seeder.create_project(workspace_id)
    state = seeder.create_state(workspace_id, project["id"])
    issue = seeder.create_issue(workspace_id, project["id"], state["id"])
    comment = seeder.create_comment(
        workspace_id, project["id"], issue["id"], owner_id
    )
    return {"project": project, "issue": issue, "comment": comment}


def _setup_foreign_workspace(seeder, owner_id):
    """A work item in another workspace entirely."""
    workspace = seeder.create_workspace(owner_id)
    project = seeder.create_project(workspace["id"])
    state = seeder.create_state(workspace["id"], project["id"])
    issue = seeder.create_issue(workspace["id"], project["id"], state["id"])
    return {"workspace": workspace, "project": project, "issue": issue}


def _delete_comment(db, comment_id):
    row = db.fetchone(
        "SELECT description_id FROM issue_comments WHERE id = %s", (comment_id,)
    )
    db.execute("DELETE FROM issue_comments WHERE id = %s", (comment_id,))
    if row and row["description_id"]:
        db.execute(
            "DELETE FROM descriptions WHERE id = %s", (row["description_id"],)
        )


def test_writes_via_foreign_board_anchor(
    other_client, other_user, world, seeder, db
):
    anchor = world["anchor"]
    caller_id = other_user["id"]
    xb = _setup_xb(seeder, world["owner"]["id"], world["workspace"]["id"])
    xb1, comment_c = xb["issue"]["id"], xb["comment"]["id"]
    foreign = _setup_foreign_workspace(seeder, world["owner"]["id"])
    foreign_issue = foreign["issue"]["id"]
    created_comment_ids: list[str] = []
    created_row_ids: list[tuple[str, str]] = []
    try:
        # Comment on XB1 via A's anchor.
        resp = other_client.post(
            _comments_url(anchor, xb1), json={"comment_html": "<p>intruder</p>"}
        )
        assert resp.status_code == expect("DIFF-80", django=201, rust=404)
        if is_rust():
            assert resp.json() == NOT_FOUND
        else:
            created_comment_ids.append(resp.json()["id"])

        # Issue reaction on XB1 via A's anchor.
        resp = other_client.post(
            _issue_reactions_url(anchor, xb1), json={"reaction": "heart"}
        )
        assert resp.status_code == expect("DIFF-80", django=201, rust=404)
        if is_rust():
            assert resp.json() == NOT_FOUND
        else:
            row = db.fetchone(
                "SELECT id FROM issue_reactions WHERE issue_id = %s"
                " AND actor_id = %s AND deleted_at IS NULL",
                (xb1, caller_id),
            )
            created_row_ids.append(("issue_reactions", str(row["id"])))

        # Comment reaction on C (XB1's comment) via A's anchor.
        resp = other_client.post(
            _comment_reactions_url(anchor, comment_c), json={"reaction": "heart"}
        )
        assert resp.status_code == expect("DIFF-80", django=201, rust=404)
        if is_rust():
            assert resp.json() == NOT_FOUND
        else:
            row = db.fetchone(
                "SELECT id FROM comment_reactions WHERE comment_id = %s"
                " AND actor_id = %s AND deleted_at IS NULL",
                (comment_c, caller_id),
            )
            created_row_ids.append(("comment_reactions", str(row["id"])))

        # Vote on XB1 via A's anchor.
        resp = other_client.post(_votes_url(anchor, xb1), json={"vote": 1})
        assert resp.status_code == expect("DIFF-80", django=201, rust=404)
        if is_rust():
            assert resp.json() == NOT_FOUND
        else:
            row = db.fetchone(
                "SELECT id FROM issue_votes WHERE issue_id = %s"
                " AND actor_id = %s AND deleted_at IS NULL",
                (xb1, caller_id),
            )
            created_row_ids.append(("issue_votes", str(row["id"])))

        # Another workspace's issue via A's anchor.
        resp = other_client.post(
            _comments_url(anchor, foreign_issue),
            json={"comment_html": "<p>cross workspace</p>"},
        )
        assert resp.status_code == expect("DIFF-80", django=201, rust=404)
        if is_rust():
            assert resp.json() == NOT_FOUND
        else:
            created_comment_ids.append(resp.json()["id"])

        if is_rust():
            # Done when: the refused writes left no rows — XB1 keeps only
            # its seeded comment, and nothing landed anywhere else.
            assert (
                db.fetchone(
                    "SELECT count(*) AS n FROM issue_comments WHERE issue_id = %s"
                    " AND deleted_at IS NULL",
                    (xb1,),
                )["n"]
                == 1
            )
            for table, key, target in (
                ("issue_reactions", "issue_id", xb1),
                ("issue_votes", "issue_id", xb1),
                ("comment_reactions", "comment_id", comment_c),
            ):
                assert (
                    db.fetchone(
                        f"SELECT count(*) AS n FROM {table} WHERE {key} = %s"
                        " AND deleted_at IS NULL",
                        (target,),
                    )["n"]
                    == 0
                )
            assert (
                db.fetchone(
                    "SELECT count(*) AS n FROM issue_comments WHERE issue_id = %s"
                    " AND deleted_at IS NULL",
                    (foreign_issue,),
                )["n"]
                == 0
            )
    finally:
        for comment_id in created_comment_ids:
            _delete_comment(db, comment_id)
        for table, row_id in created_row_ids:
            db.execute(f"DELETE FROM {table} WHERE id = %s", (row_id,))


def test_comment_list_hides_other_project_comments(
    other_client, world, seeder
):
    anchor = world["anchor"]
    xb = _setup_xb(seeder, world["owner"]["id"], world["workspace"]["id"])
    xb1 = xb["issue"]["id"]
    comment_c = xb["comment"]["id"]

    rows = other_client.get(_comments_url(anchor, xb1))
    assert rows.status_code == 200
    if is_rust():
        assert rows.json() == []
    else:
        # Django pins the leak: XB1's EXTERNAL comment is visible
        # through A's anchor.
        assert [row["id"] for row in rows.json()] == [comment_c]

    # Sanity: the board's own issue still lists through its anchor.
    own = other_client.get(_comments_url(anchor, world["issue"]["id"]))
    assert own.status_code == 200
    assert [row["id"] for row in own.json()] == [world["comment"]["id"]]

"""Contract: work-item list / create / detail / update / delete / search.

Covers ``api/urls/work_item.py`` issue endpoints (new ``work-items/*`` paths
plus the deprecated ``issues/*`` twins, the by-identifier route, and both
search routes). Shapes below are the live Django wire format; the Rust port
must reproduce them byte for byte.
"""

import pytest

from _harness.diffs import expect, is_rust

from .conftest import ENVELOPE_KEYS, django_lacks_active_run, issue_url

pytestmark = pytest.mark.contract

ISSUE_ROW_KEYS = {
    "id",
    "type_id",
    "url",
    "created_at",
    "updated_at",
    "deleted_at",
    "point",
    "name",
    "description_html",
    "description_binary",
    "priority",
    "complexity_score",
    "start_date",
    "target_date",
    "sequence_id",
    "sort_order",
    "completed_at",
    "archived_at",
    "is_draft",
    "external_source",
    "external_id",
    "git_work_branch",
    "created_via",
    "agent_executor",
    "work_type",
    "created_by",
    "updated_by",
    "project",
    "workspace",
    "parent",
    "state",
    "estimate_point",
    "type",
    "assigned_pod",
    "assigned_runner",
    "assigned_runner_detail",
    "dispatch_wait",
    "state_detail",
    "assignees",
    "labels",
}

ISSUE_WRITE_KEYS = ISSUE_ROW_KEYS | {"relations_summary", "has_open_blockers"}

ISSUE_DETAIL_KEYS = (
    ISSUE_WRITE_KEYS
    # `active_run` is `null` on idle single-issue reads (PDASHOSS01-407).
    | {"relations", "active_run"}
    | expect("DIFF-68", django=set(), rust={"code_reviews"})
)


def detail_keys():
    """ISSUE_DETAIL_KEYS, minus ``active_run`` while the Django half of
    PDASHOSS01-407 is not in the checkout (see ``django_lacks_active_run``)."""
    if django_lacks_active_run():
        return ISSUE_DETAIL_KEYS - {"active_run"}
    return ISSUE_DETAIL_KEYS


def test_issue_list_shape(api, world):
    response = api.get(issue_url(world))
    assert response.status_code == 200
    body = response.json()
    assert set(body) == ENVELOPE_KEYS, f"envelope changed: {sorted(set(body) ^ ENVELOPE_KEYS)}"
    assert body["total_results"] == 1
    row = body["results"][0]
    assert set(row) == ISSUE_ROW_KEYS, f"row keys changed: {sorted(set(row) ^ ISSUE_ROW_KEYS)}"
    assert row["name"] == "Contract issue"
    assert row["sequence_id"] == 1


def test_issue_list_state_detail(api, world, seeder):
    """PDASHOSS01-404: rows carry ``state_detail: {name, group}`` next to the
    bare ``state`` UUID (``null`` without a state), and ``fields=state_detail``
    returns only that object."""
    url = issue_url(world)
    bare = api.get(url, params={"fields": "state,state_detail"}).json()["results"]
    assert bare == [{"state": None, "state_detail": None}]

    state = seeder.create_state(
        world["workspace"]["id"], world["project"]["id"], name="Done", group="completed"
    )
    patched = api.patch(issue_url(world, world["issue"]["id"]), json={"state": state["id"]})
    assert patched.status_code == 200, patched.text
    assert patched.json()["state_detail"] == {"name": "Done", "group": "completed"}

    only = api.get(url, params={"fields": "state_detail"})
    assert only.status_code == 200
    assert only.json()["results"] == [{"state_detail": {"name": "Done", "group": "completed"}}]

    picked = api.get(url, params={"fields": "id,sequence_id,name,state,state_detail,parent"}).json()
    (row,) = picked["results"]
    assert list(row) == ["id", "state_detail", "name", "sequence_id", "parent", "state"]
    assert row["state"] == state["id"]

    detail = api.get(issue_url(world, world["issue"]["id"])).json()
    assert detail["state_detail"] == {"name": "Done", "group": "completed"}


def test_issue_create_shape(api, world):
    response = api.post(
        issue_url(world),
        json={"name": "Second issue", "description_html": "<p>body</p>", "priority": "high"},
    )
    assert response.status_code == 201
    body = response.json()
    assert set(body) == ISSUE_WRITE_KEYS, f"keys changed: {sorted(set(body) ^ ISSUE_WRITE_KEYS)}"
    assert body["name"] == "Second issue"
    assert body["priority"] == "high"
    assert body["sequence_id"] == 2
    assert "/browse/" in body["url"]
    assert body["url"].endswith(f"-{body['sequence_id']}")


def test_issue_detail_shape(api, world):
    response = api.get(issue_url(world, world["issue"]["id"]))
    assert response.status_code == 200
    body = response.json()
    expected = detail_keys()
    assert set(body) == expected, f"keys changed: {sorted(set(body) ^ expected)}"
    assert body["id"] == world["issue"]["id"]
    assert body["has_open_blockers"] is False


def test_issue_patch_shape(api, world):
    response = api.patch(
        issue_url(world, world["issue"]["id"]),
        json={"name": "Renamed", "priority": "low"},
    )
    assert response.status_code == 200
    body = response.json()
    assert set(body) == ISSUE_WRITE_KEYS
    assert body["name"] == "Renamed"
    assert body["priority"] == "low"


def test_issue_delete(api, world):
    created = api.post(issue_url(world), json={"name": "Doomed"}).json()
    response = api.delete(issue_url(world, created["id"]))
    assert response.status_code == 204
    assert api.get(issue_url(world, created["id"])).status_code == 404


def test_issue_detail_unknown_is_404(api, world):
    response = api.get(issue_url(world, "00000000-0000-0000-0000-000000000000"))
    assert response.status_code == 404


def test_issue_create_invalid(api, world):
    """F18-11 ``create_invalid``: missing name + bad choice, exact body."""
    response = api.post(issue_url(world), json={"priority": "bogus"})
    assert response.status_code == 400
    assert response.json() == {
        "name": ["This field is required."],
        "priority": ['"bogus" is not a valid choice.'],
    }


def test_issue_patch_executor_translates(api, world, db_conn):
    # #2903: a cloud_agent write through the v1 serializer is stored as
    # local_runner (normalize_issue_executor parity).
    response = api.patch(
        issue_url(world, world["issue"]["id"]),
        json={"agent_executor": "cloud_agent"},
    )
    assert response.status_code == 200, response.text
    from _harness.db import fetchone, get_database_url

    db_conn.commit()
    row = fetchone(
        get_database_url(),
        "SELECT agent_executor FROM issues WHERE id=%s",
        (world["issue"]["id"],),
    )
    assert row["agent_executor"] == "local_runner"


def test_issue_patch_bad_state(api, world):
    """F18-11 ``patch_bad_state``: unknown state id, exact body."""
    response = api.patch(
        issue_url(world, world["issue"]["id"]),
        json={"state": "00000000-0000-0000-0000-000000000000"},
    )
    assert response.status_code == 400
    assert response.json() == {
        "state": ['Invalid pk "00000000-0000-0000-0000-000000000000" - object does not exist.'],
    }


def test_issue_delete_again_is_404(api, world):
    """F18-11 ``issue_delete_again``: second delete 404s, exact body."""
    created = api.post(issue_url(world), json={"name": "Ephemeral"}).json()
    assert api.delete(issue_url(world, created["id"])).status_code == 204
    again = api.delete(issue_url(world, created["id"]))
    assert again.status_code == 404
    assert again.json() == {"error": "The requested resource does not exist."}


def test_issue_detail_put_is_405(api, world):
    """F18-11 ``put_405``: PUT stays Django-owned (proxied 405)."""
    response = api.put(issue_url(world, world["issue"]["id"]), json={"name": "x"})
    assert response.status_code == 405
    assert response.json() == {"detail": 'Method "PUT" not allowed.'}


def test_deprecated_issues_prefix_parity(api, world):
    """The old ``issues/*`` routes serve the same views: spot-check parity."""
    slug = world["workspace"]["slug"]
    project_id = world["project"]["id"]
    issue_id = world["issue"]["id"]
    listed = api.get(f"/api/v1/workspaces/{slug}/projects/{project_id}/issues/").json()
    assert set(listed) == ENVELOPE_KEYS
    assert listed["total_results"] == 1
    assert set(listed["results"][0]) == ISSUE_ROW_KEYS
    detail = api.get(f"/api/v1/workspaces/{slug}/projects/{project_id}/issues/{issue_id}/")
    assert detail.status_code == 200
    assert set(detail.json()) == detail_keys()


def test_issue_by_identifier(api, world):
    project = world["project"]
    identifier = f"{project_identifier(world)}-{world['issue']['sequence_id']}"
    response = api.get(f"/api/v1/workspaces/{world['workspace']['slug']}/work-items/{identifier}/")
    assert response.status_code == 200
    assert set(response.json()) == detail_keys()
    assert response.json()["id"] == world["issue"]["id"]


def project_identifier(world):
    return world["issue"]["url"].rsplit("/", 1)[-1].rsplit("-", 1)[0]


SEARCH_ROW_KEYS = {
    "name",
    "id",
    "sequence_id",
    "project__identifier",
    "project_id",
    "workspace__slug",
}


def test_search_shape(api, world):
    response = api.get(
        f"/api/v1/workspaces/{world['workspace']['slug']}/work-items/search/",
        params={"search": "Contract"},
    )
    assert response.status_code == 200
    body = response.json()
    assert set(body) == {"issues"}
    assert len(body["issues"]) == 1
    assert set(body["issues"][0]) == SEARCH_ROW_KEYS
    assert body["issues"][0]["id"] == world["issue"]["id"]


def test_search_empty_without_query(api, world):
    response = api.get(
        f"/api/v1/workspaces/{world['workspace']['slug']}/work-items/search/"
    )
    assert response.status_code == 200
    assert response.json() == {"issues": []}


def test_deprecated_search_parity(api, world):
    response = api.get(
        f"/api/v1/workspaces/{world['workspace']['slug']}/issues/search/",
        params={"search": "Contract"},
    )
    assert response.status_code == 200
    assert set(response.json()) == {"issues"}
    assert len(response.json()["issues"]) == 1


def test_advanced_search_shape(api, world):
    response = api.get(
        f"/api/v1/workspaces/{world['workspace']['slug']}/work-items/search/advanced/",
        params={"q": "Contract"},
    )
    assert response.status_code == 200, response.text
    body = response.json()
    assert set(body) == {"query", "count", "results"}
    assert body["count"] >= 1


# PIDASHCONV-1331: ammonia's default per-tag attributes (align, scope,
# hreflang, cite, datetime, ...) must be stripped like nh3 does — Django
# passes ATTRIBUTES as the complete per-tag table, so anything outside it
# goes. Expected output captured from nh3 0.2.18 via validate_html_content.
SANITIZER_PROBE_HTML = (
    '<table><tr><th align="left" scope="col">a</th>'
    '<td align="right">b</td></tr></table>'
    '<a href="https://x" hreflang="en">l</a>'
    '<blockquote cite="https://c">q</blockquote>'
    '<img src="https://i" align="left">'
    '<ins datetime="2020">i</ins>'
)
# Note: the api-v1 serializer lxml round-trips before sanitizing
# (api/serializers/issue.py), so the fragment gains a `<div>` wrapper.
SANITIZER_PROBE_CLEAN = (
    '<div><table><tbody><tr><th>a</th><td>b</td></tr></tbody></table>'
    '<a href="https://x" rel="noopener noreferrer">l</a>'
    '<blockquote>q</blockquote><img src="https://i"><ins>i</ins></div>'
)


def test_issue_create_strips_ammonia_default_tag_attributes(api, world):
    response = api.post(
        issue_url(world),
        json={"name": "Sanitized", "description_html": SANITIZER_PROBE_HTML},
    )
    assert response.status_code == 201, response.text
    assert response.json()["description_html"] == SANITIZER_PROBE_CLEAN


def test_issue_patch_strips_ammonia_default_tag_attributes(api, world):
    response = api.patch(
        issue_url(world, world["issue"]["id"]),
        json={"description_html": SANITIZER_PROBE_HTML},
    )
    assert response.status_code == 200, response.text
    assert response.json()["description_html"] == SANITIZER_PROBE_CLEAN


def test_advanced_search_datetimes_utc_for_non_utc_user(api, db, world):
    """PIDASHCONV-1382: ``IssueAdvancedSearchEndpoint`` copies raw
    ``.values()`` datetimes into a plain dict (issue.py:2912-2914) with no
    DRF ``DateTimeField``, so ``TimezoneMixin`` has no effect and DRF's
    ``JSONEncoder`` renders them UTC with a ``Z`` suffix no matter what
    zone the API-key user is in.
    """
    db.execute(
        "UPDATE users SET user_timezone = %s WHERE id = %s",
        ("Asia/Kolkata", world["owner"]["id"]),
    )
    db.execute(
        "UPDATE issues SET completed_at = %s WHERE id = %s",
        ("2026-10-02T23:17:12.025108+00:00", world["issue"]["id"]),
    )
    response = api.get(
        f"/api/v1/workspaces/{world['workspace']['slug']}/work-items/search/advanced/",
        params={"q": "Contract"},
    )
    assert response.status_code == 200, response.text
    body = response.json()
    assert body["count"] >= 1
    assert len(body["results"]) >= 1
    for row in body["results"]:
        assert row["created_at"].endswith("Z"), row["created_at"]
        assert row["updated_at"].endswith("Z"), row["updated_at"]
        if row["completed_at"] is not None:
            assert row["completed_at"].endswith("Z"), row["completed_at"]
    completed = [row for row in body["results"] if row["completed_at"] is not None]
    assert completed, "expected at least one completed row"
    assert "2026-10-02T23:17:12.025108Z" in [
        row["completed_at"] for row in completed
    ]


def test_hidden_state_name_filter_diverges(api, world, seeder, db):
    """NEWPIDASH-417 (DIFF-69): filtering work items by a hidden state's
    NAME resolves on the new system but Django 400s.

    The name resolver (`states_lookup_sql`) intentionally skips the new
    `StateManager` hidden exclusion so issues already in Todo stay
    filterable by name; triage names still 400 on both backends.
    """
    ws, project, issue = world["workspace"], world["project"], world["issue"]
    seeder.create_state(ws["id"], project["id"], name="Loud Backlog")
    hidden = seeder.create_state(
        ws["id"], project["id"], name="Sneaky Todo", group="unstarted")
    db.execute("UPDATE states SET is_hidden = true WHERE id = %s",
               (hidden["id"],))
    db.execute("UPDATE issues SET state_id = %s WHERE id = %s",
               (hidden["id"], issue["id"]))
    resp = api.get(issue_url(world), params={"state": "Sneaky Todo"})
    assert resp.status_code == expect("DIFF-69", django=400, rust=200)
    if is_rust():
        assert {row["id"] for row in resp.json()["results"]} == {issue["id"]}
    else:
        assert resp.json() == {
            "error": "Unknown state name(s): Sneaky Todo. Valid states: Loud Backlog."
        }

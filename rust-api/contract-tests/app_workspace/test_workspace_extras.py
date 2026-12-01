# Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.

"""Workspace extras: themes, profile stats/activity/issues/export, labels,
states, estimates, modules, cycles, favorites, drafts, quick links, home
prefs, recent visits, stickies, sidebar prefs, user properties.

Covers the remaining routes of app/urls/workspace.py not in
test_workspace_core.py. Frozen quirks: favorites POST returns 200 on create
(and 200 with the existing row on duplicate); draft PATCH returns 204 with an
empty body; home/sidebar PATCH is a no-op until the first GET auto-creates
the rows (unknown home keys 400, unknown sidebar keys are silently skipped);
GET user-stats has no membership check (non-members get 200); GET
user-profile for a non-member is 404; quick-link retrieve 404s with {"error"}
while partial_update 404s with {"detail"}.
"""

import json
import uuid

import pytest

from _harness import env
from _harness.diffs import expect, is_rust
from _harness.seed import Seed

THEME_KEYS = {
    "actor",
    "colors",
    "created_at",
    "created_by",
    "deleted_at",
    "id",
    "name",
    "updated_at",
    "updated_by",
    "workspace",
}

STATS_KEYS = {
    "assigned_issues",
    "completed_issues",
    "created_issues",
    "pending_issues",
    "present_cycles",
    "priority_distribution",
    "state_distribution",
    "subscribed_issues",
    "upcoming_cycles",
}

PAGINATED_KEYS = {
    "count",
    "extra_stats",
    "grouped_by",
    "next_cursor",
    "next_page_results",
    "prev_cursor",
    "prev_page_results",
    "results",
    "sub_grouped_by",
    "total_count",
    "total_pages",
    "total_results",
}

USER_DATA_KEYS = {
    "email",
    "first_name",
    "last_name",
    "avatar_url",
    "cover_image_url",
    "date_joined",
    "user_timezone",
    "display_name",
}

USER_PROPS_KEYS = {
    "created_at",
    "created_by",
    "deleted_at",
    "display_filters",
    "display_properties",
    "filters",
    "id",
    "navigation_control_preference",
    "navigation_project_limit",
    "rich_filters",
    "updated_at",
    "updated_by",
    "user",
    "workspace",
}

FAV_KEYS = {
    "entity_data",
    "entity_identifier",
    "entity_type",
    "id",
    "is_folder",
    "name",
    "parent",
    "project_id",
    "sequence",
    "workspace_id",
}

DRAFT_KEYS = {
    "assignee_ids",
    "completed_at",
    "created_at",
    "created_by",
    "cycle_id",
    "description_html",
    "estimate_point",
    "id",
    "label_ids",
    "module_ids",
    "name",
    "parent_id",
    "priority",
    "project_id",
    "sort_order",
    "start_date",
    "state_id",
    "target_date",
    "type_id",
    "updated_at",
    "updated_by",
}

QUICKLINK_KEYS = {
    "created_at",
    "created_by",
    "deleted_at",
    "id",
    "metadata",
    "owner",
    "project",
    "title",
    "updated_at",
    "updated_by",
    "url",
    "workspace",
}

ISSUE_CREATE_KEYS = {
    "agent_executor",
    "archived_at",
    "assignee_ids",
    "assignees",
    "assigned_pod_id",
    "assigned_runner_id",
    "completed_at",
    "complexity_score",
    "created_at",
    "created_by",
    "created_via",
    "deleted_at",
    "description_binary",
    "description_html",
    "description_json",
    "description_stripped",
    "estimate_point",
    "external_id",
    "external_source",
    "git_work_branch",
    "id",
    "is_draft",
    "label_ids",
    "labels",
    "name",
    "parent",
    "parent_id",
    "point",
    "priority",
    "project",
    "project_id",
    "sequence_id",
    "sort_order",
    "start_date",
    "state",
    "state_id",
    "target_date",
    "type",
    "updated_at",
    "updated_by",
    "work_type",
    "workspace",
    "workspace_id",
}

STICKY_KEYS = {
    "background_color",
    "color",
    "created_at",
    "created_by",
    "deleted_at",
    "description",
    "description_binary",
    "description_html",
    "description_stripped",
    "id",
    "logo_props",
    "name",
    "owner",
    "sort_order",
    "updated_at",
    "updated_by",
    "workspace",
}

SIDEBAR_KEYS = {
    "active_cycles",
    "analytics",
    "archives",
    "drafts",
    "stickies",
    "views",
    "your_work",
}


@pytest.fixture
def space(world):
    db = world["db"]
    ws = db.make_workspace("Acme", "acme", world["user"]["id"])
    db.make_workspace_member(ws["id"], world["user"]["id"], role=20)
    return ws


@pytest.fixture
def member_api(world, space):
    """other@example.com as a role-15 member of the space workspace."""
    from _harness import user_client

    world["db"].make_workspace_member(space["id"], world["other"]["id"], role=15)
    with user_client(world["other_key"]) as client:
        yield client


# --- workspace themes ---


def test_themes_list_empty(user_api, space):
    res = user_api.get(f"/api/workspaces/{space['slug']}/workspace-themes/")
    assert res.status_code == 200
    assert res.json() == []


def test_theme_create(user_api, space, world):
    res = user_api.post(
        f"/api/workspaces/{space['slug']}/workspace-themes/",
        json={"name": "T1", "deleted_at": None},
    )
    assert res.status_code == 201
    body = res.json()
    assert set(body.keys()) == THEME_KEYS
    assert body["name"] == "T1"
    assert body["workspace"] == space["id"]
    assert body["actor"] == world["user"]["id"]


def test_theme_create_missing_fields(user_api, space):
    res = user_api.post(f"/api/workspaces/{space['slug']}/workspace-themes/", json={})
    assert res.status_code == 400
    assert res.json() == {
        "deleted_at": ["This field is required."],
        "name": ["This field is required."],
    }


def test_theme_crud(user_api, space):
    tid = user_api.post(
        f"/api/workspaces/{space['slug']}/workspace-themes/",
        json={"name": "T1", "deleted_at": None},
    ).json()["id"]
    res = user_api.get(f"/api/workspaces/{space['slug']}/workspace-themes/{tid}/")
    assert res.status_code == 200
    assert res.json()["name"] == "T1"
    res = user_api.patch(
        f"/api/workspaces/{space['slug']}/workspace-themes/{tid}/", json={"name": "T2"}
    )
    assert res.status_code == 200
    assert res.json()["name"] == "T2"
    res = user_api.delete(f"/api/workspaces/{space['slug']}/workspace-themes/{tid}/")
    assert res.status_code == 204
    assert (
        user_api.get(f"/api/workspaces/{space['slug']}/workspace-themes/{tid}/").status_code
        == 404
    )


def test_themes_member_allowed(member_api, space):
    # WorkSpaceAdminPermission admits Admin+Member despite the name.
    res = member_api.post(
        f"/api/workspaces/{space['slug']}/workspace-themes/",
        json={"name": "M", "deleted_at": None},
    )
    assert res.status_code == 201
    assert member_api.get(f"/api/workspaces/{space['slug']}/workspace-themes/").status_code == 200


def test_themes_non_member_denied(other_api, space):
    res = other_api.get(f"/api/workspaces/{space['slug']}/workspace-themes/")
    assert res.status_code == 403
    assert res.json() == {"detail": "You do not have permission to perform this action."}


def test_themes_anon(anon_api, space):
    res = anon_api.get(f"/api/workspaces/{space['slug']}/workspace-themes/")
    assert res.status_code == 401


def test_themes_tenant_isolation(user_api, world, space):
    ws2 = world["db"].make_workspace("Other", "other-ws", world["user"]["id"])
    world["db"].make_workspace_member(ws2["id"], world["user"]["id"], role=20)
    tid = user_api.post(
        f"/api/workspaces/{ws2['slug']}/workspace-themes/",
        json={"name": "Elsewhere", "deleted_at": None},
    ).json()["id"]
    mine = user_api.get(f"/api/workspaces/{space['slug']}/workspace-themes/").json()
    assert mine == []
    assert user_api.get(f"/api/workspaces/{space['slug']}/workspace-themes/{tid}/").status_code == 404


# --- user stats / activity / profile / issues / export ---


def test_user_stats_shape(user_api, space, world):
    res = user_api.get(f"/api/workspaces/{space['slug']}/user-stats/{world['user']['id']}/")
    assert res.status_code == 200
    body = res.json()
    assert set(body.keys()) == STATS_KEYS
    assert body["created_issues"] == 0
    assert body["state_distribution"] == []


def test_user_stats_non_member_open(other_api, space, world):
    # Frozen quirk: no membership check on this endpoint.
    res = other_api.get(f"/api/workspaces/{space['slug']}/user-stats/{world['user']['id']}/")
    assert res.status_code == 200
    assert set(res.json().keys()) == STATS_KEYS


def test_user_stats_anon(anon_api, space, world):
    res = anon_api.get(f"/api/workspaces/{space['slug']}/user-stats/{world['user']['id']}/")
    assert res.status_code == 401


def test_user_activity_shape(user_api, space, world):
    res = user_api.get(f"/api/workspaces/{space['slug']}/user-activity/{world['user']['id']}/")
    assert res.status_code == 200
    body = res.json()
    assert set(body.keys()) == PAGINATED_KEYS
    assert body["results"] == []
    assert body["total_count"] == 0


def test_user_activity_non_member_denied(other_api, space, world):
    res = other_api.get(f"/api/workspaces/{space['slug']}/user-activity/{world['user']['id']}/")
    assert res.status_code == 403


def test_user_activity_anon(anon_api, space, world):
    res = anon_api.get(f"/api/workspaces/{space['slug']}/user-activity/{world['user']['id']}/")
    assert res.status_code == 401


def test_export_activity_get_not_allowed(user_api, space, world):
    res = user_api.get(f"/api/workspaces/{space['slug']}/user-activity/{world['user']['id']}/export/")
    assert res.status_code == 405
    assert res.json() == {"detail": 'Method "GET" not allowed.'}


def test_export_activity_missing_date(user_api, space, world):
    res = user_api.post(
        f"/api/workspaces/{space['slug']}/user-activity/{world['user']['id']}/export/", json={}
    )
    assert res.status_code == 400
    assert res.json() == {"error": "Date is required"}


def test_export_activity_csv(user_api, space, world):
    res = user_api.post(
        f"/api/workspaces/{space['slug']}/user-activity/{world['user']['id']}/export/",
        json={"date": "2026-09-24"},
    )
    assert res.status_code == 200
    assert res.headers["content-type"].startswith("text/csv")
    assert "Actor name" in res.text


def test_user_profile_shape(user_api, space, world):
    res = user_api.get(f"/api/workspaces/{space['slug']}/user-profile/{world['user']['id']}/")
    assert res.status_code == 200
    body = res.json()
    assert set(body.keys()) == {"project_data", "user_data"}
    assert set(body["user_data"].keys()) == USER_DATA_KEYS
    assert body["user_data"]["email"] == "user@example.com"
    assert body["project_data"] == []


def test_user_profile_other_member(member_api, space, world):
    res = member_api.get(f"/api/workspaces/{space['slug']}/user-profile/{world['user']['id']}/")
    assert res.status_code == 200
    assert res.json()["user_data"]["email"] == "user@example.com"


def test_user_profile_non_member_404(other_api, space, world):
    res = other_api.get(f"/api/workspaces/{space['slug']}/user-profile/{world['user']['id']}/")
    assert res.status_code == 404
    assert res.json() == {"error": "The required object does not exist."}


def test_user_profile_anon(anon_api, space, world):
    res = anon_api.get(f"/api/workspaces/{space['slug']}/user-profile/{world['user']['id']}/")
    assert res.status_code == 401


def test_user_issues_shape(user_api, space, world):
    res = user_api.get(f"/api/workspaces/{space['slug']}/user-issues/{world['user']['id']}/")
    assert res.status_code == 200
    body = res.json()
    assert set(body.keys()) == PAGINATED_KEYS
    assert body["results"] == []


def test_user_issues_state_id_in_filter(user_api, space, world):
    # PIDASHCONV-1317: the profile-issues list runs the same rich-filter
    # compiler; UUID lists must bind typed (pre-fix Rust 500d). Issues
    # land in scope via created_by; the suite wipes them before each test.
    conn = env.connect()
    try:
        seed = Seed(conn)
        uid, ws_id = world["user"]["id"], space["id"]
        project_id = seed.project(ws_id)
        seed.project_member(project_id, ws_id, uid, role=20)
        state_a = seed.state(project_id, ws_id, name="Profile A",
                             group="unstarted")
        state_b = seed.state(project_id, ws_id, name="Profile B",
                             group="started")
        issue_a = seed.issue(ws_id, project_id, name="Profile filter A",
                             state_id=state_a)
        issue_b = seed.issue(ws_id, project_id, name="Profile filter B",
                             state_id=state_b)
        with conn.cursor() as cur:
            cur.execute(
                "UPDATE issues SET created_by_id = %s WHERE id IN (%s, %s)",
                (uid, issue_a, issue_b),
            )
    finally:
        conn.close()
    url = f"/api/workspaces/{space['slug']}/user-issues/{world['user']['id']}/"
    res = user_api.get(
        url, params={"filters": json.dumps({"and": [{"state_id__in": state_a}]})})
    assert res.status_code == 200, res.text
    assert {row["id"] for row in res.json()["results"]} == {issue_a}
    res = user_api.get(
        url,
        params={"filters": json.dumps(
            {"and": [{"state_id__in": f"{state_a},{state_b}"}]})})
    assert res.status_code == 200, res.text
    assert {row["id"] for row in res.json()["results"]} == {issue_a, issue_b}


def test_user_issues_assignees_filter_keeps_duplicate_rows(user_api, space, world):
    # PIDASHCONV-1372: legacy ?assignees=A,B fans out over the m2m join and
    # Django counts/returns every copy (no .distinct() on this endpoint), so
    # an issue assigned to both A and B appears twice with total_count == 2.
    conn = env.connect()
    try:
        seed = Seed(conn)
        uid, ws_id = world["user"]["id"], space["id"]
        project_id = seed.project(ws_id)
        seed.project_member(project_id, ws_id, uid, role=20)
        issue_id = seed.issue(ws_id, project_id, name="Dual assigned")
        with conn.cursor() as cur:
            cur.execute(
                "UPDATE issues SET created_by_id = %s WHERE id = %s",
                (uid, issue_id),
            )
        other_id, bot_id = world["other"]["id"], world["bot"]["id"]
        seed.issue_assignee(ws_id, project_id, issue_id, other_id)
        seed.issue_assignee(ws_id, project_id, issue_id, bot_id)
    finally:
        conn.close()
    url = f"/api/workspaces/{space['slug']}/user-issues/{world['user']['id']}/"
    res = user_api.get(url, params={"assignees": f"{other_id},{bot_id}"})
    assert res.status_code == 200, res.text
    body = res.json()
    assert body["total_count"] == 2
    assert body["count"] == 2
    assert body["total_results"] == 2
    assert [row["id"] for row in body["results"]] == [issue_id, issue_id]


def test_user_issues_labels_filter_keeps_duplicate_rows(user_api, space, world):
    # PIDASHCONV-1372: same fan-out for ?labels=L1,L2 on an issue carrying
    # both labels.
    conn = env.connect()
    try:
        seed = Seed(conn)
        uid, ws_id = world["user"]["id"], space["id"]
        project_id = seed.project(ws_id)
        seed.project_member(project_id, ws_id, uid, role=20)
        issue_id = seed.issue(ws_id, project_id, name="Dual labeled")
        with conn.cursor() as cur:
            cur.execute(
                "UPDATE issues SET created_by_id = %s WHERE id = %s",
                (uid, issue_id),
            )
        label_a = seed.label(ws_id, project_id, name="Dual A")
        label_b = seed.label(ws_id, project_id, name="Dual B")
        seed.issue_label(ws_id, project_id, issue_id, label_a)
        seed.issue_label(ws_id, project_id, issue_id, label_b)
    finally:
        conn.close()
    url = f"/api/workspaces/{space['slug']}/user-issues/{world['user']['id']}/"
    res = user_api.get(url, params={"labels": f"{label_a},{label_b}"})
    assert res.status_code == 200, res.text
    body = res.json()
    assert body["total_count"] == 2
    assert [row["id"] for row in body["results"]] == [issue_id, issue_id]


def test_user_issues_empty_relation_filter_returns_all(user_api, space, world):
    # PIDASHCONV-1716: the profile-issues list runs the same rich-filter
    # compiler; an empty relation leaf ({"assignee_id":""}) compiles to
    # match-all and must not INNER JOIN the relation (both issues stay,
    # total_count == 2). Before the fix the leaf promoted the join and
    # the bare issue vanished.
    conn = env.connect()
    try:
        seed = Seed(conn)
        uid, ws_id = world["user"]["id"], space["id"]
        project_id = seed.project(ws_id)
        seed.project_member(project_id, ws_id, uid, role=20)
        related = seed.issue(ws_id, project_id, name="EL related")
        bare = seed.issue(ws_id, project_id, name="EL bare")
        with conn.cursor() as cur:
            cur.execute(
                "UPDATE issues SET created_by_id = %s WHERE id IN (%s, %s)",
                (uid, related, bare),
            )
        other_id = world["other"]["id"]
        seed.issue_assignee(ws_id, project_id, related, other_id)
    finally:
        conn.close()
    url = f"/api/workspaces/{space['slug']}/user-issues/{world['user']['id']}/"
    res = user_api.get(url, params={"filters": json.dumps({"assignee_id": ""})})
    assert res.status_code == 200, res.text
    body = res.json()
    assert {row["id"] for row in body["results"]} == {related, bare}
    assert body["total_count"] == 2


def test_user_issues_grouped_m2m_none_bucket_keeps_relation_less_issues(
    user_api, space, world,
):
    # NEWPIDASH-152 (NEWPIDASH-131 twin): grouping the profile list by an
    # m2m key keeps relation-less issues under the "None" bucket (Django's
    # LEFT JOIN + deleted guard); the Rust INNER JOIN dropped them from
    # results and total_count. Four issues, at most one link per relation
    # per issue so Django's fanned count and Rust's distinct count agree.
    conn = env.connect()
    try:
        seed = Seed(conn)
        uid, ws_id = world["user"]["id"], space["id"]
        other_id = world["other"]["id"]
        project_id = seed.project(ws_id)
        seed.project_member(project_id, ws_id, uid, role=20)
        seed.project_member(project_id, ws_id, other_id, role=15)
        state_id = seed.state(project_id, ws_id, name="152 state",
                              group="unstarted")
        label_a = seed.label(ws_id, project_id, name="152 alpha")
        label_b = seed.label(ws_id, project_id, name="152 beta")
        mod = seed.module(ws_id, project_id, name="152 mod")
        i1 = seed.issue(ws_id, project_id, name="152 A", state_id=state_id)
        i2 = seed.issue(ws_id, project_id, name="152 B", state_id=state_id)
        i3 = seed.issue(ws_id, project_id, name="152 C", state_id=state_id)
        i4 = seed.issue(ws_id, project_id, name="152 D", state_id=state_id)
        with conn.cursor() as cur:
            cur.execute(
                "UPDATE issues SET created_by_id = %s WHERE id IN (%s, %s, %s, %s)",
                (uid, i1, i2, i3, i4),
            )
        # A: alpha + assigned + module. B: beta + assigned. C: bare.
        # D: bare + assigned (the None bucket under the assignees filter).
        seed.issue_label(ws_id, project_id, i1, label_a)
        seed.issue_label(ws_id, project_id, i2, label_b)
        seed.issue_assignee(ws_id, project_id, i1, other_id)
        seed.issue_assignee(ws_id, project_id, i2, other_id)
        seed.issue_assignee(ws_id, project_id, i4, other_id)
        seed.module_issue(ws_id, project_id, mod, i1)
    finally:
        conn.close()
    url = f"/api/workspaces/{space['slug']}/user-issues/{world['user']['id']}/"
    # Labels by creator: the Done-when case.
    res = user_api.get(url, params={"group_by": "labels__id", "created_by": uid,
                                     "order_by": "-created_at", "per_page": 100})
    assert res.status_code == 200, res.text
    body = res.json()
    assert body["grouped_by"] == "labels__id"
    assert body["total_count"] == 4, body
    groups = body["results"]
    assert "None" in groups, groups
    assert {row["id"] for row in groups["None"]["results"]} == {i3, i4}
    assert groups["None"]["total_results"] == 2
    assert {row["id"] for row in groups[label_a]["results"]} == {i1}
    assert groups[label_a]["total_results"] == 1
    assert {row["id"] for row in groups[label_b]["results"]} == {i2}
    assert groups[label_b]["total_results"] == 1
    for row in groups["None"]["results"]:
        assert row["label_ids"] == []
        assert row["labels__id"] is None
    # Assignees by creator: the second Done-when case.
    res = user_api.get(url, params={"group_by": "assignees__id", "created_by": uid,
                                     "order_by": "-created_at", "per_page": 100})
    assert res.status_code == 200, res.text
    body = res.json()
    assert body["grouped_by"] == "assignees__id"
    assert body["total_count"] == 4, body
    groups = body["results"]
    assert "None" in groups, groups
    assert {row["id"] for row in groups["None"]["results"]} == {i3}
    assert groups["None"]["total_results"] == 1
    assert {row["id"] for row in groups[other_id]["results"]} == {i1, i2, i4}
    assert groups[other_id]["total_results"] == 3
    # Modules by creator: the third m2m alias.
    res = user_api.get(url, params={"group_by": "issue_module__module_id",
                                     "created_by": uid, "order_by": "-created_at",
                                     "per_page": 100})
    assert res.status_code == 200, res.text
    body = res.json()
    assert body["grouped_by"] == "issue_module__module_id"
    assert body["total_count"] == 4, body
    groups = body["results"]
    assert "None" in groups, groups
    assert {row["id"] for row in groups["None"]["results"]} == {i2, i3, i4}
    assert groups["None"]["total_results"] == 3
    assert {row["id"] for row in groups[mod]["results"]} == {i1}
    assert groups[mod]["total_results"] == 1
    # Labels with the assignees filter: the assigned-but-unlabeled issue
    # stays under None.
    res = user_api.get(url, params={"group_by": "labels__id", "assignees": other_id,
                                     "order_by": "-created_at", "per_page": 100})
    assert res.status_code == 200, res.text
    body = res.json()
    assert body["total_count"] == 3, body
    groups = body["results"]
    assert "None" in groups, groups
    assert {row["id"] for row in groups["None"]["results"]} == {i4}
    assert groups["None"]["total_results"] == 1
    # State with sub-group labels: the None sub-bucket survives.
    res = user_api.get(url, params={"group_by": "state_id", "sub_group_by": "labels__id",
                                     "assignees": other_id,
                                     "order_by": "-created_at", "per_page": 100})
    assert res.status_code == 200, res.text
    body = res.json()
    assert body["total_count"] == 3, body
    groups = body["results"]
    cell = groups[state_id]["results"]
    assert {row["id"] for row in cell["None"]["results"]} == {i4}
    assert cell["None"]["total_results"] == 1
    assert {row["id"] for row in cell[label_a]["results"]} == {i1}
    assert {row["id"] for row in cell[label_b]["results"]} == {i2}


def test_user_issues_non_member_denied(other_api, space, world):
    res = other_api.get(f"/api/workspaces/{space['slug']}/user-issues/{world['user']['id']}/")
    assert res.status_code == 403


def test_user_issues_anon(anon_api, space, world):
    res = anon_api.get(f"/api/workspaces/{space['slug']}/user-issues/{world['user']['id']}/")
    assert res.status_code == 401


# --- labels / states / estimates / modules / cycles ---


def test_labels_empty(user_api, space):
    res = user_api.get(f"/api/workspaces/{space['slug']}/labels/")
    assert res.status_code == 200
    assert res.json() == []


def test_labels_non_member_denied(other_api, space):
    res = other_api.get(f"/api/workspaces/{space['slug']}/labels/")
    assert res.status_code == 403
    assert res.json() == {"detail": "You do not have permission to perform this action."}


def test_labels_anon(anon_api, space):
    res = anon_api.get(f"/api/workspaces/{space['slug']}/labels/")
    assert res.status_code == 401


def test_states_empty(user_api, space):
    res = user_api.get(f"/api/workspaces/{space['slug']}/states/")
    assert res.status_code == 200
    assert res.json() == []


def test_states_non_member_denied(other_api, space):
    res = other_api.get(f"/api/workspaces/{space['slug']}/states/")
    assert res.status_code == 403


def test_states_anon(anon_api, space):
    res = anon_api.get(f"/api/workspaces/{space['slug']}/states/")
    assert res.status_code == 401


def test_estimates_empty(user_api, space):
    res = user_api.get(f"/api/workspaces/{space['slug']}/estimates/")
    assert res.status_code == 200
    assert res.json() == []


def test_estimates_anon(anon_api, space):
    res = anon_api.get(f"/api/workspaces/{space['slug']}/estimates/")
    assert res.status_code == 401


# --- workspace estimates private-project scoping (NEWPIDASH-371, DIFF-71) ---
# `GET /workspaces/<slug>/estimates/` collected the estimate of every
# project in the workspace (`estimate.py:23-25` has no membership filter
# behind `WorkspaceEntityPermission`), so a workspace guest or a member
# outside a private (network 0) project read that project's estimate names
# and point values, while `projects/<id>/estimates/` answered 403 to the
# same caller. Rust ported the unscoped Q1 (ported bug 14). The fix scopes
# Q1 to the caller's active, non-deleted project memberships; Django keeps
# the leak, pinned by the `django=` arms below.


def _seed_estimates_scoping(world, ws_id, admin_id, other_id, other_project_role):
    """P1 (admin+other, `est-E`) + private P2 (admin only, `est-EP`)."""
    import uuid
    from datetime import datetime, timezone

    db = world["db"]
    now = datetime.now(timezone.utc)
    p1 = db.make_project(ws_id, "EST", name="EST")
    p2 = db.make_project(ws_id, "ESTPRIV", name="Estimate Private")
    with db.connect() as conn:
        with conn.cursor() as cur:
            for project_id, member_id, role in (
                (p1["id"], admin_id, 20),
                (p2["id"], admin_id, 20),
                (p1["id"], other_id, other_project_role),
            ):
                cur.execute(
                    "INSERT INTO project_members (id, workspace_id, project_id, member_id, role, is_active, deleted_at, created_at, updated_at, view_props, default_props, sort_order, preferences) VALUES (%s,%s,%s,%s,%s,true,NULL,%s,%s,'{}','{}',65535,'{}')",
                    (str(uuid.uuid4()), ws_id, project_id, member_id, role, now, now),
                )
            e1 = str(uuid.uuid4())
            e2 = str(uuid.uuid4())
            cur.execute(
                "INSERT INTO estimates (id, created_at, updated_at, name, description, type, last_used, project_id, workspace_id, created_by_id) VALUES (%s,%s,%s,'est-E','','points',false,%s,%s,%s)",
                (e1, now, now, p1["id"], ws_id, admin_id),
            )
            cur.execute(
                "INSERT INTO estimates (id, created_at, updated_at, name, description, type, last_used, project_id, workspace_id, created_by_id) VALUES (%s,%s,%s,'est-EP','','points',false,%s,%s,%s)",
                (e2, now, now, p2["id"], ws_id, admin_id),
            )
            for index, (size, value) in enumerate((("S", "1"), ("M", "2"), ("L", "3"))):
                cur.execute(
                    "INSERT INTO estimate_points (id, created_at, updated_at, key, description, value, estimate_id, project_id, workspace_id) VALUES (%s,%s,%s,%s,%s,%s,%s,%s,%s)",
                    (str(uuid.uuid4()), now, now, index + 1, size, value, e1, p1["id"], ws_id),
                )
            cur.execute(
                "INSERT INTO estimate_points (id, created_at, updated_at, key, description, value, estimate_id, project_id, workspace_id) VALUES (%s,%s,%s,%s,'',%s,%s,%s,%s)",
                (str(uuid.uuid4()), now, now, 1, "SECRET-1", e2, p2["id"], ws_id),
            )
            cur.execute("UPDATE projects SET estimate_id = %s WHERE id = %s", (e1, p1["id"]))
            cur.execute("UPDATE projects SET estimate_id = %s WHERE id = %s", (e2, p2["id"]))
        conn.commit()
    return p1, p2


def test_estimates_private_hidden_from_non_member(member_api, user_api, world, space):
    ws_id = space["id"]
    admin_id = world["user"]["id"]
    other_id = world["other"]["id"]
    _p1, p2 = _seed_estimates_scoping(world, ws_id, admin_id, other_id, 15)

    # Control: the project-level route refuses the same caller on both backends.
    res = member_api.get(f"/api/workspaces/{space['slug']}/projects/{p2['id']}/estimates/")
    assert res.status_code == 403, res.text

    res = member_api.get(f"/api/workspaces/{space['slug']}/estimates/")
    assert res.status_code == 200, res.text
    assert [row["name"] for row in res.json()] == expect(
        "DIFF-71", django=["est-E", "est-EP"], rust=["est-E"]
    )
    if is_rust():
        assert "SECRET-1" not in res.text
    else:
        assert "SECRET-1" in res.text

    # Control: the admin (member of both projects) still sees both estimates.
    res = user_api.get(f"/api/workspaces/{space['slug']}/estimates/")
    assert res.status_code == 200, res.text
    assert [row["name"] for row in res.json()] == ["est-E", "est-EP"]


def test_estimates_private_hidden_from_guest(guest_api, user_api, world, space):
    ws_id = space["id"]
    admin_id = world["user"]["id"]
    other_id = world["other"]["id"]
    _p1, p2 = _seed_estimates_scoping(world, ws_id, admin_id, other_id, 5)

    # Control: the project-level route refuses the same caller on both backends.
    res = guest_api.get(f"/api/workspaces/{space['slug']}/projects/{p2['id']}/estimates/")
    assert res.status_code == 403, res.text

    res = guest_api.get(f"/api/workspaces/{space['slug']}/estimates/")
    assert res.status_code == 200, res.text
    assert [row["name"] for row in res.json()] == expect(
        "DIFF-71", django=["est-E", "est-EP"], rust=["est-E"]
    )
    if is_rust():
        assert "SECRET-1" not in res.text
    else:
        assert "SECRET-1" in res.text

    # Control: the admin (member of both projects) still sees both estimates.
    res = user_api.get(f"/api/workspaces/{space['slug']}/estimates/")
    assert res.status_code == 200, res.text
    assert [row["name"] for row in res.json()] == ["est-E", "est-EP"]


def test_modules_empty(user_api, space):
    res = user_api.get(f"/api/workspaces/{space['slug']}/modules/")
    assert res.status_code == 200
    assert res.json() == []


def test_modules_non_member_denied(other_api, space):
    res = other_api.get(f"/api/workspaces/{space['slug']}/modules/")
    assert res.status_code == 403


def test_modules_anon(anon_api, space):
    res = anon_api.get(f"/api/workspaces/{space['slug']}/modules/")
    assert res.status_code == 401


def test_cycles_empty(user_api, space):
    res = user_api.get(f"/api/workspaces/{space['slug']}/cycles/")
    assert res.status_code == 200
    assert res.json() == []


def test_cycles_non_member_denied(other_api, space):
    res = other_api.get(f"/api/workspaces/{space['slug']}/cycles/")
    assert res.status_code == 403


def test_cycles_anon(anon_api, space):
    res = anon_api.get(f"/api/workspaces/{space['slug']}/cycles/")
    assert res.status_code == 401


def test_user_properties_shape(user_api, space, world):
    res = user_api.get(f"/api/workspaces/{space['slug']}/user-properties/")
    assert res.status_code == 200
    body = res.json()
    assert set(body.keys()) == USER_PROPS_KEYS
    assert body["user"] == world["user"]["id"]
    assert body["workspace"] == space["id"]


def test_user_properties_patch(user_api, space):
    res = user_api.patch(
        f"/api/workspaces/{space['slug']}/user-properties/",
        json={"navigation_project_limit": 7},
    )
    assert res.status_code == 200
    body = res.json()
    assert set(body.keys()) == USER_PROPS_KEYS
    assert body["navigation_project_limit"] == 7
    assert user_api.get(f"/api/workspaces/{space['slug']}/user-properties/").json()[
        "navigation_project_limit"
    ] == 7


def test_user_properties_non_member_denied(other_api, space):
    res = other_api.get(f"/api/workspaces/{space['slug']}/user-properties/")
    assert res.status_code == 403


def test_user_properties_anon(anon_api, space):
    res = anon_api.get(f"/api/workspaces/{space['slug']}/user-properties/")
    assert res.status_code == 401


# --- favorites ---


def test_favorites_list_empty(user_api, space):
    res = user_api.get(f"/api/workspaces/{space['slug']}/user-favorites/")
    assert res.status_code == 200
    assert res.json() == []


def test_favorite_create_folder(user_api, space):
    res = user_api.post(
        f"/api/workspaces/{space['slug']}/user-favorites/",
        json={"entity_type": "folder", "name": "F1", "is_folder": True},
    )
    # Frozen quirk: creation answers 200, not 201.
    assert res.status_code == 200
    body = res.json()
    assert set(body.keys()) == FAV_KEYS
    assert body["name"] == "F1"
    assert body["workspace_id"] == space["id"]
    assert body["sequence"] == 65535.0


def test_favorite_create_missing_type(user_api, space):
    res = user_api.post(f"/api/workspaces/{space['slug']}/user-favorites/", json={})
    assert res.status_code == 400
    assert res.json() == {"entity_type": ["This field is required."]}


def test_favorite_create_bad_identifier(user_api, space):
    res = user_api.post(
        f"/api/workspaces/{space['slug']}/user-favorites/",
        json={"entity_type": "project", "entity_identifier": "x-1", "name": "F1"},
    )
    assert res.status_code == 400
    assert res.json() == {"error": "Please provide valid detail"}


def test_favorite_duplicate_returns_existing(user_api, space):
    ident = str(uuid.uuid4())
    first = user_api.post(
        f"/api/workspaces/{space['slug']}/user-favorites/",
        json={"entity_type": "project", "entity_identifier": ident, "name": "F2"},
    )
    assert first.status_code == 200
    second = user_api.post(
        f"/api/workspaces/{space['slug']}/user-favorites/",
        json={"entity_type": "project", "entity_identifier": ident, "name": "F2"},
    )
    assert second.status_code == 200
    assert second.json()["id"] == first.json()["id"]
    assert len(user_api.get(f"/api/workspaces/{space['slug']}/user-favorites/").json()) == 1


def test_favorite_patch_group_delete(user_api, space):
    fid = user_api.post(
        f"/api/workspaces/{space['slug']}/user-favorites/",
        json={"entity_type": "folder", "name": "F1", "is_folder": True},
    ).json()["id"]
    res = user_api.patch(
        f"/api/workspaces/{space['slug']}/user-favorites/{fid}/", json={"name": "F2"}
    )
    assert res.status_code == 200
    assert res.json()["name"] == "F2"
    res = user_api.get(f"/api/workspaces/{space['slug']}/user-favorites/{fid}/group/")
    assert res.status_code == 200
    assert res.json() == []
    assert user_api.delete(f"/api/workspaces/{space['slug']}/user-favorites/{fid}/").status_code == 204
    assert user_api.get(f"/api/workspaces/{space['slug']}/user-favorites/").json() == []


def test_favorites_non_member_denied(other_api, space):
    res = other_api.get(f"/api/workspaces/{space['slug']}/user-favorites/")
    assert res.status_code == 403
    assert res.json() == {"error": "You don't have the required permissions."}


def test_favorites_anon(anon_api, space):
    res = anon_api.get(f"/api/workspaces/{space['slug']}/user-favorites/")
    assert res.status_code == 401


# --- drafts ---


def test_drafts_list_empty(user_api, space):
    res = user_api.get(f"/api/workspaces/{space['slug']}/draft-issues/")
    assert res.status_code == 200
    body = res.json()
    assert set(body.keys()) == PAGINATED_KEYS
    assert body["results"] == []


def test_draft_create(user_api, space, world):
    res = user_api.post(f"/api/workspaces/{space['slug']}/draft-issues/", json={"name": "D1"})
    assert res.status_code == 201
    body = res.json()
    assert set(body.keys()) == DRAFT_KEYS
    assert body["name"] == "D1"
    assert body["created_by"] == world["user"]["id"]
    assert body["priority"] == "none"
    assert body["label_ids"] == []


def test_draft_retrieve_patch_delete(user_api, space):
    did = user_api.post(
        f"/api/workspaces/{space['slug']}/draft-issues/", json={"name": "D1"}
    ).json()["id"]
    res = user_api.get(f"/api/workspaces/{space['slug']}/draft-issues/{did}/")
    assert res.status_code == 200
    assert set(res.json().keys()) == DRAFT_KEYS
    assert res.json()["name"] == "D1"
    # Frozen quirk: update answers 204 with an empty body.
    res = user_api.patch(f"/api/workspaces/{space['slug']}/draft-issues/{did}/", json={"name": "D2"})
    assert res.status_code == 204
    assert user_api.get(f"/api/workspaces/{space['slug']}/draft-issues/{did}/").json()["name"] == "D2"
    assert user_api.delete(f"/api/workspaces/{space['slug']}/draft-issues/{did}/").status_code == 204
    res = user_api.get(f"/api/workspaces/{space['slug']}/draft-issues/{did}/")
    assert res.status_code == 404
    assert res.json() == {"error": "The required object does not exist."}


def test_draft_to_issue_requires_project(user_api, space):
    did = user_api.post(
        f"/api/workspaces/{space['slug']}/draft-issues/", json={"name": "D1"}
    ).json()["id"]
    res = user_api.post(
        f"/api/workspaces/{space['slug']}/draft-to-issue/{did}/", json={"name": "I1"}
    )
    assert res.status_code == 400
    assert res.json() == {"error": "Project is required to create an issue."}


def test_draft_to_issue_missing_draft_404(user_api, space):
    # NEWPIDASH-265 (DIFF-35, PB-0901): draft-to-issue on a missing draft id
    # must answer 404 {"error": "The required object does not exist."},
    # matching the drafts viewset's other missing-draft 404s (retrieve).
    # Django dereferences None.project_id and answers 500; Rust answers 404.
    # Covers both the never-existed id and the already-deleted draft id.
    missing = str(uuid.uuid4())
    res = user_api.post(
        f"/api/workspaces/{space['slug']}/draft-to-issue/{missing}/",
        json={"name": "I1"},
    )
    assert res.status_code == expect("DIFF-35", django=500, rust=404), res.text
    assert res.json() == expect(
        "DIFF-35",
        django={"error": "Something went wrong please try again later"},
        rust={"error": "The required object does not exist."},
    )
    did = user_api.post(
        f"/api/workspaces/{space['slug']}/draft-issues/", json={"name": "D1"}
    ).json()["id"]
    assert (
        user_api.delete(f"/api/workspaces/{space['slug']}/draft-issues/{did}/").status_code
        == 204
    )
    res = user_api.post(
        f"/api/workspaces/{space['slug']}/draft-to-issue/{did}/", json={"name": "I1"}
    )
    assert res.status_code == expect("DIFF-35", django=500, rust=404), res.text
    assert res.json() == expect(
        "DIFF-35",
        django={"error": "Something went wrong please try again later"},
        rust={"error": "The required object does not exist."},
    )


def test_draft_to_issue_converts_with_project(user_api, space, world):
    # PIDASHCONV-904: converting a project-bearing draft 500'd on Rust
    # (the issue_sequences INSERT missed its deleted_at bind) while
    # Django 201s, deletes the draft and enqueues issue_activity.
    # NEWPIDASH-185 (DIFF-14): the workspace admin is the creator; the
    # Rust handler now requires an active project-membership row, so the
    # fixture seeds it (Django ignores it and still 201s).
    proj = world["db"].make_project(space["id"], "RPJ")
    db = world["db"]
    with db.connect() as conn:
        with conn.cursor() as cur:
            cur.execute(
                "INSERT INTO project_members (id, workspace_id, project_id, member_id, role, is_active, deleted_at, created_at, updated_at, view_props, default_props, sort_order, preferences) VALUES (%s,%s,%s,%s,20,true,NULL,now(),now(),'{}','{}',65535,'{}')",
                (str(uuid.uuid4()), space["id"], proj["id"], world["user"]["id"]),
            )
        conn.commit()
    did = user_api.post(
        f"/api/workspaces/{space['slug']}/draft-issues/",
        json={"name": "D2", "project_id": proj["id"]},
    ).json()["id"]
    res = user_api.post(
        f"/api/workspaces/{space['slug']}/draft-to-issue/{did}/", json={"name": "DI1"}
    )
    assert res.status_code == 201
    body = res.json()
    assert set(body.keys()) == ISSUE_CREATE_KEYS
    assert body["name"] == "DI1"
    assert body["project"] == proj["id"]
    assert body["project_id"] == proj["id"]
    assert body["workspace"] == space["id"]
    assert body["sequence_id"] == 1
    assert body["sort_order"] == 65535.0
    assert body["assignee_ids"] == []
    assert body["label_ids"] == []
    # The convert deletes the draft row.
    res = user_api.get(f"/api/workspaces/{space['slug']}/draft-issues/{did}/")
    assert res.status_code == 404
    assert res.json() == {"error": "The required object does not exist."}


def test_draft_create_with_module_ids(user_api, space, world):
    # NEWPIDASH-182: every draft write carrying module_ids 500'd on Rust
    # (deleted_at bound as uuid NULL on draft_issue_modules and
    # module_issues) while Django 201/204/201s and writes the rows.
    # The draft_issue_modules INSERT must bind deleted_at as timestamptz NULL.
    conn = env.connect()
    try:
        seed = Seed(conn)
        project_id = seed.project(space["id"])
        seed.project_member(project_id, space["id"], world["user"]["id"], role=20)
        module_id = seed.module(space["id"], project_id, name="NE182 mod")
    finally:
        conn.close()
    res = user_api.post(
        f"/api/workspaces/{space['slug']}/draft-issues/",
        json={
            "name": "NE182 create",
            "project_id": project_id,
            "module_ids": [module_id],
        },
    )
    assert res.status_code == 201, res.text
    body = res.json()
    assert set(body.keys()) == DRAFT_KEYS
    assert body["name"] == "NE182 create"
    assert body["module_ids"] == [module_id], body
    did = body["id"]
    # Re-read shows the link.
    res = user_api.get(f"/api/workspaces/{space['slug']}/draft-issues/{did}/")
    assert res.status_code == 200, res.text
    assert res.json()["module_ids"] == [module_id], res.json()
    # The DB row exists (alive).
    conn = env.connect()
    try:
        with conn.cursor() as cur:
            cur.execute(
                "SELECT module_id FROM draft_issue_modules"
                " WHERE draft_issue_id = %s AND deleted_at IS NULL",
                [did],
            )
            rows = [str(r[0]) for r in cur.fetchall()]
            assert rows == [module_id], rows
    finally:
        conn.close()


def test_draft_patch_module_ids(user_api, space, world):
    # NEWPIDASH-182: PATCH replacing module_ids 500'd on Rust before the fix
    # (same deleted_at uuid bind) after soft-deleting the old links.
    conn = env.connect()
    try:
        seed = Seed(conn)
        project_id = seed.project(space["id"])
        seed.project_member(project_id, space["id"], world["user"]["id"], role=20)
        module_a = seed.module(space["id"], project_id, name="NE182 A")
        module_b = seed.module(space["id"], project_id, name="NE182 B")
    finally:
        conn.close()
    did = user_api.post(
        f"/api/workspaces/{space['slug']}/draft-issues/",
        json={"name": "NE182 patch", "project_id": project_id},
    ).json()["id"]
    assert (
        user_api.get(f"/api/workspaces/{space['slug']}/draft-issues/{did}/").json()[
            "module_ids"
        ]
        == []
    )
    res = user_api.patch(
        f"/api/workspaces/{space['slug']}/draft-issues/{did}/",
        json={"module_ids": [module_a]},
    )
    assert res.status_code == 204, res.text
    assert (
        user_api.get(f"/api/workspaces/{space['slug']}/draft-issues/{did}/").json()[
            "module_ids"
        ]
        == [module_a]
    )
    # Replace with a different module.
    res = user_api.patch(
        f"/api/workspaces/{space['slug']}/draft-issues/{did}/",
        json={"module_ids": [module_b]},
    )
    assert res.status_code == 204, res.text
    assert (
        user_api.get(f"/api/workspaces/{space['slug']}/draft-issues/{did}/").json()[
            "module_ids"
        ]
        == [module_b]
    )
    # The DB row for the current module exists alive; the old one is soft-deleted.
    conn = env.connect()
    try:
        with conn.cursor() as cur:
            cur.execute(
                "SELECT module_id FROM draft_issue_modules"
                " WHERE draft_issue_id = %s AND deleted_at IS NULL",
                [did],
            )
            rows = [str(r[0]) for r in cur.fetchall()]
            assert rows == [module_b], rows
    finally:
        conn.close()


def test_draft_to_issue_with_module_ids(user_api, space, world):
    # NEWPIDASH-182: draft-to-issue with module_ids 500'd on Rust before the fix
    # (deleted_at uuid bind on module_issues), leaving the work item created,
    # the modules unwritten and the draft live. Django 201s, writes
    # module_issues and deletes the draft.
    conn = env.connect()
    try:
        seed = Seed(conn)
        project_id = seed.project(space["id"])
        seed.project_member(project_id, space["id"], world["user"]["id"], role=20)
        module_id = seed.module(space["id"], project_id, name="NE182 conv mod")
    finally:
        conn.close()
    did = user_api.post(
        f"/api/workspaces/{space['slug']}/draft-issues/",
        json={"name": "NE182 convert", "project_id": project_id},
    ).json()["id"]
    res = user_api.post(
        f"/api/workspaces/{space['slug']}/draft-to-issue/{did}/",
        json={"name": "NE182 issue", "module_ids": [module_id]},
    )
    assert res.status_code == 201, res.text
    body = res.json()
    assert set(body.keys()) == ISSUE_CREATE_KEYS
    assert body["name"] == "NE182 issue"
    issue_id = body["id"]
    # The convert deletes the draft.
    res = user_api.get(f"/api/workspaces/{space['slug']}/draft-issues/{did}/")
    assert res.status_code == 404
    assert res.json() == {"error": "The required object does not exist."}
    # The module_issues row exists alive.
    conn = env.connect()
    try:
        with conn.cursor() as cur:
            cur.execute(
                "SELECT module_id FROM module_issues"
                " WHERE issue_id = %s AND module_id = %s AND deleted_at IS NULL",
                [issue_id, module_id],
            )
            assert cur.fetchone() is not None
    finally:
        conn.close()


def test_draft_to_issue_body_reports_stored_state(user_api, space, world):
    """NEWPIDASH-184: draft-to-issue 201 must report the stored state.

    A ticking-state issue with no eligible runner in its pod is bounced
    back to the project's Backlog state via a post-save DB update.
    Django renders `serializer.data` after the signal so it reports the
    bounced (stored) state; the Rust body rendered from the pre-hook
    row reported the requested Started state while the row was Backlog.
    The pod is required: without one the orchestration short-circuits
    (`no-pod-available`) and no bounce happens.
    """
    db = world["db"]
    proj = db.make_project(space["id"], "DST1")
    # NEWPIDASH-185 (DIFF-14): the Rust handler requires an active
    # project-membership row for draft create/publish, so the fixture
    # seeds it (Django ignores it and still 201s).
    with db.connect() as conn:
        with conn.cursor() as cur:
            cur.execute(
                "INSERT INTO project_members (id, workspace_id, project_id, member_id, role, is_active, deleted_at, created_at, updated_at, view_props, default_props, sort_order, preferences) VALUES (%s,%s,%s,%s,20,true,NULL,now(),now(),'{}','{}',65535,'{}')",
                (str(uuid.uuid4()), space["id"], proj["id"], world["user"]["id"]),
            )
        conn.commit()
    backlog_id = str(uuid.uuid4())
    started_id = str(uuid.uuid4())
    pod_id = str(uuid.uuid4())
    with db.connect() as conn:
        with conn.cursor() as cur:
            cur.execute(
                """INSERT INTO states (id, name, description, color, slug,
                   project_id, workspace_id, sequence, "group", "default",
                   is_triage, created_at, updated_at)
                   VALUES (%s, %s, '', '#808080', %s, %s, %s, %s, %s, %s,
                   false, now(), now())""",
                (backlog_id, "Backlog", "backlog", proj["id"], space["id"], 1.0, "backlog", True),
            )
            cur.execute(
                """INSERT INTO states (id, name, description, color, slug,
                   project_id, workspace_id, sequence, "group", "default",
                   is_triage, created_at, updated_at)
                   VALUES (%s, %s, '', '#808080', %s, %s, %s, %s, %s, %s,
                   false, now(), now())""",
                (started_id, "In Progress", "in-progress", proj["id"], space["id"], 2.0, "started", False),
            )
            cur.execute(
                "UPDATE projects SET default_state_id=%s WHERE id=%s",
                (backlog_id, proj["id"]),
            )
            cur.execute(
                """INSERT INTO pod (id, name, description, is_default,
                   workspace_id, project_id, created_at, updated_at)
                   VALUES (%s, %s, '', true, %s, %s, now(), now())""",
                (pod_id, "dst-pod", space["id"], proj["id"]),
            )
        conn.commit()
    did = user_api.post(
        f"/api/workspaces/{space['slug']}/draft-issues/",
        json={"name": "D-state", "project_id": proj["id"]},
    ).json()["id"]
    res = user_api.post(
        f"/api/workspaces/{space['slug']}/draft-to-issue/{did}/",
        json={"name": "DI-state", "state_id": started_id},
    )
    assert res.status_code == 201
    body = res.json()
    assert set(body.keys()) == ISSUE_CREATE_KEYS
    fetched = user_api.get(
        f"/api/workspaces/{space['slug']}/projects/{proj['id']}/issues/{body['id']}/"
    )
    assert fetched.status_code == 200
    stored = fetched.json()
    # Body and row agree on the stored (bounced) state, not the requested one.
    assert body["state_id"] == stored["state_id"]
    assert body["state"] == body["state_id"]
    assert stored["state_id"] == backlog_id
    # Clean up the pod and the ticker this test minted: the domain
    # `clean_db` fixture sweeps neither, and a leftover pod would block
    # the next test's `DELETE FROM projects` on its FK while a leftover
    # ticker would block `DELETE FROM issues` (the bounced issue left an
    # armed ticker plus the skip comment).
    with db.connect() as conn:
        with conn.cursor() as cur:
            cur.execute("DELETE FROM pod WHERE id=%s", (pod_id,))
            cur.execute("DELETE FROM issue_agent_ticker WHERE issue_id=%s", (body["id"],))
            cur.execute("DELETE FROM issue_comments WHERE issue_id=%s", (body["id"],))
            cur.execute("DELETE FROM issue_sequences WHERE issue_id=%s", (body["id"],))
            # The skip comment mints a descriptions row keyed by project
            # (db/models/issue.py): the domain clean_db sweep deletes
            # projects but not descriptions, so the next test's reset
            # would hit the FK. Remove it here.
            cur.execute("DELETE FROM descriptions WHERE project_id=%s", (proj["id"],))
            cur.execute("DELETE FROM issues WHERE id=%s", (body["id"],))
        conn.commit()


def test_drafts_only_own_visible(user_api, member_api, space):
    member_api.post(f"/api/workspaces/{space['slug']}/draft-issues/", json={"name": "Other"})
    assert user_api.get(f"/api/workspaces/{space['slug']}/draft-issues/").json()["results"] == []


def test_drafts_non_member_denied(other_api, space):
    res = other_api.get(f"/api/workspaces/{space['slug']}/draft-issues/")
    assert res.status_code == 403
    assert res.json() == {"error": "You don't have the required permissions."}


def test_drafts_anon(anon_api, space):
    res = anon_api.get(f"/api/workspaces/{space['slug']}/draft-issues/")
    assert res.status_code == 401


def test_draft_create_with_null_dates(user_api, space):
    # NEWPIDASH-183: both date keys present with a null accepts (Django
    # draft.py:71-77 compares only when both values are non-null).
    base = f"/api/workspaces/{space['slug']}/draft-issues/"
    # Both null on create.
    res = user_api.post(
        base, json={"name": "N1", "start_date": None, "target_date": None}
    )
    assert res.status_code == 201
    body = res.json()
    assert set(body.keys()) == DRAFT_KEYS
    assert body["start_date"] is None
    assert body["target_date"] is None
    did = body["id"]
    # Start set, target null on PATCH (the web_new date-pick shape).
    res = user_api.patch(
        f"{base}{did}/", json={"start_date": "2026-11-10", "target_date": None}
    )
    assert res.status_code == 204
    body = user_api.get(f"{base}{did}/").json()
    assert body["start_date"] == "2026-11-10"
    assert body["target_date"] is None
    # Both null on PATCH clears the dates.
    res = user_api.patch(
        f"{base}{did}/", json={"start_date": None, "target_date": None}
    )
    assert res.status_code == 204
    body = user_api.get(f"{base}{did}/").json()
    assert body["start_date"] is None
    assert body["target_date"] is None
    # Null start with target set.
    res = user_api.patch(
        f"{base}{did}/", json={"start_date": None, "target_date": "2026-11-20"}
    )
    assert res.status_code == 204
    body = user_api.get(f"{base}{did}/").json()
    assert body["start_date"] is None
    assert body["target_date"] == "2026-11-20"


def test_draft_date_order_still_rejected(user_api, space):
    # NEWPIDASH-183 regression pin: (Some, Some) with start > target
    # still 400s (draft.py:71-77) — the fix only lets nulls through.
    res = user_api.post(
        f"/api/workspaces/{space['slug']}/draft-issues/",
        json={
            "name": "INV",
            "start_date": "2026-11-20",
            "target_date": "2026-11-10",
        },
    )
    assert res.status_code == 400
    assert res.json() == {
        "non_field_errors": ["Start date cannot exceed target date"]
    }


# --- draft creator bypass reads draft rows (PDASHOSS01-320, DRAFT-025) ---
# Retrieve / partial_update / destroy allow an admin or the draft's creator
# at any workspace role. Retrieve and partial_update used to look the draft
# pk up in the Issue table, so owners below admin were refused 403.


@pytest.fixture
def guest_api(world, space):
    """other@example.com as a role-5 guest of the space workspace."""
    from _harness import user_client

    world["db"].make_workspace_member(space["id"], world["other"]["id"], role=5)
    with user_client(world["other_key"]) as client:
        yield client


def test_draft_creator_guest_patches_and_fetches_own(guest_api, space):
    base = f"/api/workspaces/{space['slug']}/draft-issues/"
    created = guest_api.post(base, json={"name": "G1"})
    assert created.status_code == 201
    did = created.json()["id"]
    res = guest_api.patch(f"{base}{did}/", json={"name": "G2"})
    assert res.status_code == 204
    res = guest_api.get(f"{base}{did}/")
    assert res.status_code == 200
    assert res.json()["name"] == "G2"
    assert guest_api.delete(f"{base}{did}/").status_code == 204


def test_draft_creator_member_fetches_own(member_api, space):
    base = f"/api/workspaces/{space['slug']}/draft-issues/"
    did = member_api.post(base, json={"name": "M1"}).json()["id"]
    res = member_api.get(f"{base}{did}/")
    assert res.status_code == 200
    assert res.json()["name"] == "M1"


def test_draft_creator_guest_refused_on_others_draft(user_api, guest_api, space):
    base = f"/api/workspaces/{space['slug']}/draft-issues/"
    did = user_api.post(base, json={"name": "A1"}).json()["id"]
    denied = {"error": "You don't have the required permissions."}
    for res in (
        guest_api.get(f"{base}{did}/"),
        guest_api.patch(f"{base}{did}/", json={"name": "X"}),
        guest_api.delete(f"{base}{did}/"),
    ):
        assert res.status_code == 403
        assert res.json() == denied
    assert user_api.get(f"{base}{did}/").json()["name"] == "A1"


def test_draft_creator_member_refused_on_others_draft(user_api, member_api, space):
    base = f"/api/workspaces/{space['slug']}/draft-issues/"
    did = user_api.post(base, json={"name": "A1"}).json()["id"]
    assert member_api.get(f"{base}{did}/").status_code == 403
    # Members pass the PATCH role check; the own-drafts lookup then misses.
    res = member_api.patch(f"{base}{did}/", json={"name": "X"})
    assert res.status_code == 404
    assert res.json() == {"error": "Issue not found"}
    assert member_api.delete(f"{base}{did}/").status_code == 403
    assert user_api.get(f"{base}{did}/").json()["name"] == "A1"


# --- draft date filters follow the actor timezone (PIDASHCONV-1373) ---

# 2026-01-01T20:00:00Z is 2026-01-02 05:00 in Asia/Tokyo: Django's
# `created_at__date` / `completed_at__date` lookups (TruncDate in the
# TimezoneMixin-activated actor zone) read 2026-01-02, while a UTC
# `CAST(col AS DATE)` reads 2026-01-01.
_TZ_DRAFT_AT = "2026-01-01T20:00:00+00:00"


def _seed_tokyo_draft(world, space):
    db = world["db"]
    with db.connect() as conn:
        with conn.cursor() as cur:
            cur.execute(
                "UPDATE users SET user_timezone = %s WHERE id = %s;",
                ("Asia/Tokyo", world["user"]["id"]),
            )
            cur.execute(
                """INSERT INTO draft_issues
                   (id, name, description_json, description_html, priority,
                    sort_order, workspace_id, created_by_id,
                    created_at, updated_at, completed_at)
                   VALUES (%s, 'TZ Draft', '{}', '<p></p>', 'none',
                           0, %s, %s, %s, %s, %s)""",
                (
                    str(uuid.uuid4()),
                    space["id"],
                    world["user"]["id"],
                    _TZ_DRAFT_AT,
                    _TZ_DRAFT_AT,
                    _TZ_DRAFT_AT,
                ),
            )
        conn.commit()


def test_drafts_created_at_filter_uses_actor_timezone(user_api, space, world):
    _seed_tokyo_draft(world, space)
    res = user_api.get(f"/api/workspaces/{space['slug']}/draft-issues/?created_at=2026-01-02;after")
    assert res.status_code == 200
    assert res.json()["total_count"] == 1
    res = user_api.get(f"/api/workspaces/{space['slug']}/draft-issues/?created_at=2026-01-01;before")
    assert res.status_code == 200
    assert res.json()["total_count"] == 0


def test_drafts_completed_at_filter_uses_actor_timezone(user_api, space, world):
    _seed_tokyo_draft(world, space)
    res = user_api.get(f"/api/workspaces/{space['slug']}/draft-issues/?completed_at=2026-01-02;after")
    assert res.status_code == 200
    assert res.json()["total_count"] == 1
    res = user_api.get(f"/api/workspaces/{space['slug']}/draft-issues/?completed_at=2026-01-01;before")
    assert res.status_code == 200
    assert res.json()["total_count"] == 0


# --- quick links ---


def test_quicklinks_list_empty(user_api, space):
    res = user_api.get(f"/api/workspaces/{space['slug']}/quick-links/")
    assert res.status_code == 200
    assert res.json() == []


def test_quicklink_crud(user_api, space, world):
    res = user_api.post(
        f"/api/workspaces/{space['slug']}/quick-links/",
        json={"title": "Q1", "url": "https://example.com/x"},
    )
    assert res.status_code == 201
    body = res.json()
    assert set(body.keys()) == QUICKLINK_KEYS
    assert body["owner"] == world["user"]["id"]
    qid = body["id"]
    assert user_api.get(f"/api/workspaces/{space['slug']}/quick-links/{qid}/").json()["title"] == "Q1"
    res = user_api.patch(
        f"/api/workspaces/{space['slug']}/quick-links/{qid}/", json={"title": "Q2"}
    )
    assert res.status_code == 200
    assert res.json()["title"] == "Q2"
    assert user_api.delete(f"/api/workspaces/{space['slug']}/quick-links/{qid}/").status_code == 204
    res = user_api.get(f"/api/workspaces/{space['slug']}/quick-links/{qid}/")
    assert res.status_code == 404
    assert res.json() == {"error": "Quick link not found."}


def test_quicklink_create_missing_url(user_api, space):
    res = user_api.post(f"/api/workspaces/{space['slug']}/quick-links/", json={})
    assert res.status_code == 400
    assert res.json() == {"url": ["This field is required."]}


def test_quicklinks_owner_scoped(user_api, member_api, space):
    qid = member_api.post(
        f"/api/workspaces/{space['slug']}/quick-links/",
        json={"title": "Other", "url": "https://example.com/o"},
    ).json()["id"]
    assert user_api.get(f"/api/workspaces/{space['slug']}/quick-links/").json() == []
    res = user_api.get(f"/api/workspaces/{space['slug']}/quick-links/{qid}/")
    assert res.status_code == 404
    assert res.json() == {"error": "Quick link not found."}


def test_quicklinks_non_member_denied(other_api, space):
    res = other_api.get(f"/api/workspaces/{space['slug']}/quick-links/")
    assert res.status_code == 403


def test_quicklinks_anon(anon_api, space):
    res = anon_api.get(f"/api/workspaces/{space['slug']}/quick-links/")
    assert res.status_code == 401


# --- home prefs / recent visits / stickies / sidebar ---


def test_home_prefs_autocreate(user_api, space):
    res = user_api.get(f"/api/workspaces/{space['slug']}/home-preferences/")
    assert res.status_code == 200
    body = res.json()
    assert {p["key"] for p in body} == {"my_stickies", "recents", "quick_links"}
    assert set(body[0].keys()) == {"config", "is_enabled", "key", "sort_order"}
    # NEWPIDASH-301 (DIFF-39): the new home autocreates quick_links/recents
    # disabled so a first-time home is the chat composer with no widget
    # clutter; Django autocreates all three enabled (model default).
    by_key = {p["key"]: p for p in body}
    assert by_key["quick_links"]["is_enabled"] == expect(
        "DIFF-39", django=True, rust=False
    )
    assert by_key["recents"]["is_enabled"] == expect(
        "DIFF-39", django=True, rust=False
    )
    assert by_key["my_stickies"]["is_enabled"] == expect(
        "DIFF-39", django=True, rust=True
    )


def test_home_pref_patch(user_api, space):
    user_api.get(f"/api/workspaces/{space['slug']}/home-preferences/")
    res = user_api.patch(
        f"/api/workspaces/{space['slug']}/home-preferences/recents/", json={"is_enabled": False}
    )
    assert res.status_code == 200
    assert set(res.json().keys()) == {"is_enabled", "key", "sort_order"}
    assert res.json()["is_enabled"] is False
    after = user_api.get(f"/api/workspaces/{space['slug']}/home-preferences/").json()
    assert [p for p in after if p["key"] == "recents"][0]["is_enabled"] is False


def test_home_pref_patch_unknown_key(user_api, space):
    user_api.get(f"/api/workspaces/{space['slug']}/home-preferences/")
    res = user_api.patch(
        f"/api/workspaces/{space['slug']}/home-preferences/nope/", json={"is_enabled": False}
    )
    assert res.status_code == 400
    assert res.json() == {"detail": "Preference not found"}


def test_home_prefs_anon(anon_api, space):
    res = anon_api.get(f"/api/workspaces/{space['slug']}/home-preferences/")
    assert res.status_code == 401


def test_recent_visits_empty(user_api, space):
    res = user_api.get(f"/api/workspaces/{space['slug']}/recent-visits/")
    assert res.status_code == 200
    assert res.json() == []


def test_recent_visits_filter(user_api, space):
    res = user_api.get(f"/api/workspaces/{space['slug']}/recent-visits/", params={"entity_name": "issue"})
    assert res.status_code == 200
    assert res.json() == []


def test_recent_visits_anon(anon_api, space):
    res = anon_api.get(f"/api/workspaces/{space['slug']}/recent-visits/")
    assert res.status_code == 401


def test_stickies_list_empty(user_api, space):
    res = user_api.get(f"/api/workspaces/{space['slug']}/stickies/")
    assert res.status_code == 200
    body = res.json()
    assert set(body.keys()) == PAGINATED_KEYS
    assert body["results"] == []


def test_sticky_crud(user_api, space, world):
    res = user_api.post(f"/api/workspaces/{space['slug']}/stickies/", json={"name": "S1"})
    assert res.status_code == 201
    body = res.json()
    assert set(body.keys()) == STICKY_KEYS
    assert body["owner"] == world["user"]["id"]
    assert body["workspace"] == space["id"]
    sid = body["id"]
    assert user_api.get(f"/api/workspaces/{space['slug']}/stickies/{sid}/").json()["name"] == "S1"
    res = user_api.patch(f"/api/workspaces/{space['slug']}/stickies/{sid}/", json={"name": "S2"})
    assert res.status_code == 200
    assert res.json()["name"] == "S2"
    assert user_api.delete(f"/api/workspaces/{space['slug']}/stickies/{sid}/").status_code == 204
    res = user_api.get(f"/api/workspaces/{space['slug']}/stickies/{sid}/")
    assert res.status_code == 404
    assert res.json() == {"detail": "No Sticky matches the given query."}


def test_stickies_owner_scoped(user_api, member_api, space):
    member_api.post(f"/api/workspaces/{space['slug']}/stickies/", json={"name": "Other"})
    assert user_api.get(f"/api/workspaces/{space['slug']}/stickies/").json()["results"] == []


def test_sticky_retrieve_other_owner_404(user_api, member_api, space):
    res = member_api.post(f"/api/workspaces/{space['slug']}/stickies/", json={"name": "Other"})
    assert res.status_code == 201
    sid = res.json()["id"]
    res = user_api.get(f"/api/workspaces/{space['slug']}/stickies/{sid}/")
    assert res.status_code == 404
    assert res.json() == {"detail": "No Sticky matches the given query."}


def test_stickies_non_member_denied(other_api, space):
    res = other_api.get(f"/api/workspaces/{space['slug']}/stickies/")
    assert res.status_code == 403


def test_stickies_anon(anon_api, space):
    res = anon_api.get(f"/api/workspaces/{space['slug']}/stickies/")
    assert res.status_code == 401


def test_sidebar_prefs_shape(user_api, space):
    res = user_api.get(f"/api/workspaces/{space['slug']}/sidebar-preferences/")
    assert res.status_code == 200
    body = res.json()
    assert set(body.keys()) == SIDEBAR_KEYS
    assert set(body["views"].keys()) == {"is_pinned", "sort_order"}


def test_sidebar_pref_patch(user_api, space):
    user_api.get(f"/api/workspaces/{space['slug']}/sidebar-preferences/")
    res = user_api.patch(
        f"/api/workspaces/{space['slug']}/sidebar-preferences/",
        json=[{"key": "views", "is_pinned": True}],
    )
    assert res.status_code == 200
    assert res.json() == {"message": "Successfully updated"}
    after = user_api.get(f"/api/workspaces/{space['slug']}/sidebar-preferences/").json()
    assert after["views"]["is_pinned"] is True


def test_sidebar_non_member_denied(other_api, space):
    res = other_api.get(f"/api/workspaces/{space['slug']}/sidebar-preferences/")
    assert res.status_code == 403
    assert res.json() == {"error": "You don't have the required permissions."}


def test_sidebar_anon(anon_api, space):
    res = anon_api.get(f"/api/workspaces/{space['slug']}/sidebar-preferences/")
    assert res.status_code == 401

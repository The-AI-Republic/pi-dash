"""Coverage floor: denied-permission + tenant-isolation for D-26.

Permission tripwires (the suite must go red if a gate is removed):

- removing ``GUEST`` from ``IssueListEndpoint.get`` flips
  ``test_guest_allowed_reads`` from 200 to 403 (demonstrated in the PR
  with a one-line patch, reverted);
- removing ``@allow_permission([ROLE.ADMIN, ROLE.MEMBER])`` from
  ``IssueViewSet.create`` flips ``test_guest_denied_writes`` from 403
  to 201;
- removing ``ProjectEntityPermission`` from ``IssueRelationViewSet``
  flips ``test_guest_denied_entity_writes`` from 403 to 201;
- removing the ``IsAuthenticated`` default flips every
  ``test_unauthenticated_is_401`` case from 401 to 200/403.

Role nuance pinned here: GUEST reads everything in this domain but
writes only comments, reactions and subscriptions; label writes are
ADMIN-only with the class (``detail`` body) and decorator (``error``
body) denying at different layers; the creator bypasses the role gate
for comment/issue deletes.
"""

import uuid

import httpx

from _harness.auth import authed_client, forge_session_key, get_secret_key
from _harness.diffs import expect, is_rust
from app_issues.conftest import (
    ISSUE_COLUMNS,
    NOW,
    PASSWORD_FIELD,
    USER_COLUMNS,
    _issue_row,
    _user_row,
)

FORBIDDEN = {"error": "You don't have the required permissions."}
VIEWSET_FORBIDDEN = {"detail": "You do not have permission to perform this action."}
ANON = {"detail": "Authentication credentials were not provided."}


def _base(ws, pid):
    return f"/api/workspaces/{ws}/projects/{pid}"


def _anon(base_url: str) -> httpx.Client:
    return httpx.Client(base_url=base_url, timeout=10, follow_redirects=False)


def test_unauthenticated_is_401(base_url, seed):
    ws, pid, i1 = seed["ws_slug"], seed["project"], seed["issue1"]
    c1 = seed["comment1"]
    with _anon(base_url) as anon:
        for method, path in (
            ("get", f"{_base(ws, pid)}/issues/?group_by=state"),
            ("get", f"{_base(ws, pid)}/issues/list/?issues={i1}"),
            ("post", f"{_base(ws, pid)}/issues/"),
            ("get", f"{_base(ws, pid)}/issues/{i1}/"),
            ("put", f"{_base(ws, pid)}/issues/{i1}/"),
            ("patch", f"{_base(ws, pid)}/issues/{i1}/"),
            ("get", f"{_base(ws, pid)}/issues-detail/"),
            ("get", f"{_base(ws, pid)}/v2/issues/"),
            ("get", f"{_base(ws, pid)}/issue-labels/"),
            ("get", f"{_base(ws, pid)}/archived-issues/"),
            ("get", f"{_base(ws, pid)}/issues/{i1}/archive/"),
            ("get", f"{_base(ws, pid)}/issues/{i1}/sub-issues/"),
            ("get", f"{_base(ws, pid)}/issues/{i1}/issue-relation/"),
            ("get", f"{_base(ws, pid)}/issues/{i1}/issue-links/"),
            ("get", f"{_base(ws, pid)}/issues/{i1}/history/"),
            ("get", f"{_base(ws, pid)}/issues/{i1}/comments/"),
            ("get", f"{_base(ws, pid)}/issues/{i1}/comments/{c1}/"),
            ("get", f"{_base(ws, pid)}/issues/{i1}/reactions/"),
            ("get", f"{_base(ws, pid)}/issues/{i1}/subscribe/"),
            ("get", f"{_base(ws, pid)}/issues/{i1}/issue-attachments/"),
            ("get", f"{_base(ws, pid)}/issues/{i1}/versions/"),
            ("get", f"{_base(ws, pid)}/issues/{i1}/meta/"),
            ("get", f"/api/workspaces/{ws}/work-items/IS-1/"),
            ("get", f"{_base(ws, pid)}/deleted-issues/"),
            ("get", f"{_base(ws, pid)}/user-properties/"),
            ("post", f"{_base(ws, pid)}/work-items/{i1}/move/"),
        ):
            resp = anon.request(method, path)
            assert resp.status_code == 401, (method, path)
            assert resp.json() == ANON, (method, path)


def test_member_allowed_reads(clients, seed):
    member = clients["member"]
    ws, pid, i1 = seed["ws_slug"], seed["project"], seed["issue1"]
    for url in (
        f"{_base(ws, pid)}/issues/list/?issues={i1}",
        f"{_base(ws, pid)}/issues/",
        f"{_base(ws, pid)}/issues/{i1}/",
        f"{_base(ws, pid)}/issues-detail/",
        f"{_base(ws, pid)}/v2/issues/",
        f"{_base(ws, pid)}/archived-issues/",
        f"{_base(ws, pid)}/issues/{i1}/sub-issues/",
        f"{_base(ws, pid)}/issues/{i1}/issue-relation/",
        f"{_base(ws, pid)}/issues/{i1}/history/?activity_type=issue-comment",
        f"{_base(ws, pid)}/issues/{i1}/versions/",
        f"{_base(ws, pid)}/issues/{i1}/meta/",
    ):
        assert member.get(url).status_code == 200, url


def test_guest_allowed_reads(clients, seed):
    guest = clients["guest"]
    ws, pid, i1 = seed["ws_slug"], seed["project"], seed["issue1"]
    # IS has guest_view_all_features on: guests read everything.
    for url in (
        f"{_base(ws, pid)}/issues/list/?issues={i1}",
        f"{_base(ws, pid)}/issues/",
        f"{_base(ws, pid)}/issues/{i1}/",
        f"{_base(ws, pid)}/issues-detail/",
        f"{_base(ws, pid)}/v2/issues/",
        f"{_base(ws, pid)}/issues/{i1}/meta/",
        f"/api/workspaces/{ws}/work-items/IS-1/",
        f"{_base(ws, pid)}/archived-issues/",
        f"{_base(ws, pid)}/issues/{seed['issue5']}/archive/",
    ):
        assert guest.get(url).status_code == 200, url


def test_guest_denied_writes(clients, seed):
    guest = clients["guest"]
    ws, pid, i1 = seed["ws_slug"], seed["project"], seed["issue1"]
    for method, url, payload, body in (
        ("post", f"{_base(ws, pid)}/issues/", {"name": "G"}, FORBIDDEN),
        ("post", f"{_base(ws, pid)}/issue-dates/", {"updates": []},
         FORBIDDEN),
        ("post", f"{_base(ws, pid)}/work-items/{i1}/move/",
         {"project": "IS"}, FORBIDDEN),
        # Bulk-archive also carries ProjectEntityPermission, which denies
        # first with the viewset body.
        ("post", f"{_base(ws, pid)}/bulk-archive-issues/",
         {"issue_ids": [i1]}, VIEWSET_FORBIDDEN),
        ("delete", f"{_base(ws, pid)}/issues/{i1}/", None, FORBIDDEN),
        ("patch", f"{_base(ws, pid)}/issues/{i1}/",
         {"priority": "low"}, FORBIDDEN),
    ):
        if method == "delete":
            resp = guest.request("DELETE", url)
        elif method == "patch":
            resp = guest.patch(url, json=payload)
        elif method == "get":
            resp = guest.get(url)
        else:
            resp = guest.post(url, json=payload)
        assert resp.status_code == 403, (method, url)
        assert resp.json() == body, (method, url)


def test_guest_denied_entity_writes(clients, seed):
    # ``ProjectEntityPermission`` gates unsafe methods to ADMIN/MEMBER;
    # guests get the viewset ``detail`` body.
    guest = clients["guest"]
    ws, pid, i1 = seed["ws_slug"], seed["project"], seed["issue1"]
    for method, url, payload in (
        ("post", f"{_base(ws, pid)}/issues/{i1}/sub-issues/",
         {"sub_issue_ids": [i1]}),
        ("post", f"{_base(ws, pid)}/issues/{i1}/issue-relation/",
         {"relation_type": "relates_to", "issues": [i1]}),
        ("post", f"{_base(ws, pid)}/issues/{i1}/issue-links/",
         {"title": "g", "url": "https://example.com/g"}),
    ):
        resp = guest.post(url, json=payload)
        assert resp.status_code == 403, (method, url)
        assert resp.json() == VIEWSET_FORBIDDEN, (method, url)


def test_guest_label_create_denied_at_class(clients, seed):
    # Guests fail the workspace ADMIN/MEMBER class check first.
    guest = clients["guest"]
    ws, pid = seed["ws_slug"], seed["project"]
    resp = guest.post(
        f"{_base(ws, pid)}/issue-labels/",
        json={"name": "L-guest", "color": "#123456"})
    assert resp.status_code == 403
    assert resp.json() == VIEWSET_FORBIDDEN


def test_guest_can_comment_react_subscribe(clients, seed):
    guest = clients["guest"]
    ws, pid, i1 = seed["ws_slug"], seed["project"], seed["issue1"]
    created = guest.post(
        f"{_base(ws, pid)}/issues/{i1}/comments/",
        json={"comment_html": "<p>g</p>", "comment_stripped": "g"},
    )
    assert created.status_code == 201
    comment_id = created.json()["id"]
    try:
        assert guest.post(
            f"{_base(ws, pid)}/issues/{i1}/reactions/",
            json={"reaction": "eyes"},
        ).status_code == 201
        assert guest.delete(
            f"{_base(ws, pid)}/issues/{i1}/reactions/eyes/",
        ).status_code == 204
        assert guest.post(
            f"{_base(ws, pid)}/issues/{i1}/subscribe/").status_code == 201
        assert guest.get(
            f"{_base(ws, pid)}/issues/{i1}/subscribe/").json() == {
                "subscribed": True}
        assert guest.delete(
            f"{_base(ws, pid)}/issues/{i1}/subscribe/").status_code == 204
    finally:
        guest.delete(f"{_base(ws, pid)}/issues/{i1}/comments/{comment_id}/")


def test_guest_scoping_without_view_all(clients, seed):
    # IS2 has guest_view_all_features off: guests see only their own.
    admin, guest = clients["admin"], clients["guest"]
    ws, p2, j1, j2 = (
        seed["ws_slug"], seed["project2"], seed["j1"], seed["j2"])
    resp = guest.get(f"{_base(ws, p2)}/issues/{j1}/")
    assert resp.status_code == 403
    assert resp.json() == {"error": "You are not allowed to view this issue"}
    assert guest.get(f"{_base(ws, p2)}/issues/{j2}/").status_code == 200
    body = guest.get(f"{_base(ws, p2)}/issues/").json()
    assert {row["id"] for row in body["results"]} == {j2}
    assert admin.get(f"{_base(ws, p2)}/issues/{j1}/").status_code == 200


def test_tenant_isolation(clients, seed):
    outsider, admin = clients["outsider"], clients["admin"]
    ws, pid, i1 = seed["ws_slug"], seed["project"], seed["issue1"]
    other, opid, x1 = (
        seed["other_slug"], seed["other_project"], seed["other_issue"])
    # Decorator-gated endpoints reject with the error body.
    for url in (
        f"{_base(ws, pid)}/issues/list/?issues={i1}",
        f"{_base(ws, pid)}/issues/",
        f"{_base(ws, pid)}/issues/{i1}/",
        f"{_base(ws, pid)}/archived-issues/",
        f"{_base(ws, pid)}/issues/{i1}/meta/",
    ):
        resp = outsider.get(url)
        assert resp.status_code == 403, url
        assert resp.json() == FORBIDDEN, url
    # Class-gated endpoints reject with the detail body.
    for url in (
        f"{_base(ws, pid)}/issues/{i1}/issue-relation/",
        f"{_base(ws, pid)}/issues/{i1}/sub-issues/",
        f"{_base(ws, pid)}/issue-labels/",
    ):
        resp = outsider.get(url)
        assert resp.status_code == 403, url
        assert resp.json() == VIEWSET_FORBIDDEN, url
    # Queryset-scoped endpoints return empty instead of leaking.
    assert outsider.get(
        f"{_base(ws, pid)}/issues/{i1}/comments/").json() == []
    # And the mirror: primary members see nothing of the other tenant.
    for url in (
        f"{_base(other, opid)}/issues/",
        f"{_base(other, opid)}/issues/{x1}/",
    ):
        resp = admin.get(url)
        assert resp.status_code == 403, url


def test_tenant_positive_control(clients, seed):
    # The other tenant's own data is visible to its own admin.
    resp = clients["outsider"].get(
        f"{_base(seed['other_slug'], seed['other_project'])}/issues/")
    assert resp.status_code == 200
    body = resp.json()
    assert body["total_count"] == 1
    assert body["results"][0]["name"] == "Foreign issue"
    assert clients["outsider"].get(
        f"{_base(seed['other_slug'], seed['other_project'])}/issues/"
        f"{seed['other_issue']}/").status_code == 200


def test_unknown_project_identifier_404(clients, seed):
    # A non-UUID project identifier that resolves to nothing answers 404
    # {"detail": "Project not found"} on every list-family route:
    # Project.resolve raises Http404("Project not found") and DRF's
    # exception_handler preserves the message. UUID-form misses pass the
    # rewrite through untouched, so they are not covered here.
    # (PIDASHCONV-465.)
    member = clients["member"]
    bad = f"/api/workspaces/{seed['ws_slug']}/projects/NO-SUCH-PROJECT"
    for path in (
        f"{bad}/issues/",
        f"{bad}/issues/list/",
        f"{bad}/issues-detail/",
        f"{bad}/v2/issues/",
        f"{bad}/deleted-issues/",
    ):
        resp = member.get(path)
        assert resp.status_code == 404, (path, resp.status_code)
        assert resp.json() == {"detail": "Project not found"}, (
            path, resp.text[:300])


def test_issue_put_gate_matches_patch_across_roles(base_url, clients, seed, db_conn):
    """OPENDASH-511 (DIFF-82): PUT on an issue enforces the exact same gate as PATCH.

    Covers project admin, member, guest, issue creator (guest), workspace
    admin who is a project guest, and non-members (outsider and workspace
    admin not in the project). Every allowed caller gets 200 on PUT and 204
    on PATCH; every refused caller gets 403 before validation on Rust with
    the identical body as PATCH (Django's undecorated PUT returned 200/400).
    """
    ws, pid = seed["ws_slug"], seed["project"]
    admin = clients["admin"]
    member = clients["member"]
    guest = clients["guest"]
    outsider = clients["outsider"]

    # Seed two temporary users:
    # 1. workspace ADMIN (20) who is a project GUEST (5) -> allowed by PATCH/PUT.
    # 2. workspace ADMIN (20) who is NOT a member of the project -> refused.
    ws_admin_guest_id = str(uuid.uuid4())
    ws_admin_non_member_id = str(uuid.uuid4())
    guest_issue_id = str(uuid.uuid4())
    created = admin.post(
        f"{_base(ws, pid)}/issues/", json={"name": "PUT gate probe"}
    )
    assert created.status_code == 201, created.text
    admin_issue_id = created.json()["id"]

    secret = get_secret_key()
    ws_admin_guest_client = None
    ws_admin_non_member_client = None
    try:
        with db_conn.cursor() as cur:
            for uid, uname, email in (
                (ws_admin_guest_id, "is_ws_admin_guest", "is-wag@example.com"),
                (ws_admin_non_member_id, "is_ws_admin_nonmem", "is-wanm@example.com"),
            ):
                cur.execute(
                    "INSERT INTO users (%s) VALUES (%s)"
                    % (USER_COLUMNS, ",".join(["%s"] * 29)),
                    _user_row(uid, uname, email, uname),
                )
                cur.execute(
                    "INSERT INTO workspace_members (created_at, updated_at, id, role,"
                    " member_id, workspace_id, view_props, default_props, issue_props,"
                    " is_active, explored_features, getting_started_checklist, tips)"
                    " VALUES (%s,%s,%s,20,%s,%s,'{}','{}','{}',true,'{}','{}','{}')",
                    (NOW, NOW, str(uuid.uuid4()), uid, seed["ws"]),
                )
            cur.execute(
                "INSERT INTO project_members (created_at, updated_at, id, role,"
                " member_id, project_id, workspace_id, view_props, default_props,"
                " sort_order, preferences, is_active)"
                " VALUES (%s,%s,%s,5,%s,%s,%s,'{}','{}',0.0,'{}',true)",
                (NOW, NOW, str(uuid.uuid4()), ws_admin_guest_id, pid, seed["ws"]),
            )
            cur.execute(
                "INSERT INTO issues (%s) VALUES (%s)"
                % (ISSUE_COLUMNS, ",".join(["%s"] * 19)),
                _issue_row(
                    guest_issue_id,
                    "Guest owned PUT probe",
                    "low",
                    901,
                    seed["guest"],
                    pid,
                    seed["state_backlog"],
                    seed["ws"],
                ),
            )
            wag_session = forge_session_key(
                db_conn,
                user_id=ws_admin_guest_id,
                password_field=PASSWORD_FIELD,
                secret=secret,
            )
            wanm_session = forge_session_key(
                db_conn,
                user_id=ws_admin_non_member_id,
                password_field=PASSWORD_FIELD,
                secret=secret,
            )

        ws_admin_guest_client = authed_client(base_url, wag_session)
        ws_admin_non_member_client = authed_client(base_url, wanm_session)

        admin_url = f"{_base(ws, pid)}/issues/{admin_issue_id}/"
        guest_url = f"{_base(ws, pid)}/issues/{guest_issue_id}/"

        # Allowed callers: project admin, project member, workspace admin who
        # is a project guest, and issue creator (guest on own issue).
        for label, client, url, new_name in (
            ("admin", admin, admin_url, "PUT by admin"),
            ("member", member, admin_url, "PUT by member"),
            ("ws_admin_project_guest", ws_admin_guest_client, admin_url, "PUT by ws admin guest"),
            ("issue_creator_guest", guest, guest_url, "PUT by guest creator"),
        ):
            patch_resp = client.patch(url, json={"priority": "medium"})
            assert patch_resp.status_code == 204, (label, patch_resp.text)
            put_resp = client.put(url, json={"name": new_name, "priority": "low"})
            assert put_resp.status_code == 200, (label, put_resp.text)
            assert put_resp.json()["name"] == new_name, label

        # Refused callers: project guest (non-creator), outsider (non-workspace
        # member), and workspace admin who is not a member of the project.
        expected_name = "PUT by ws admin guest"
        for label, client in (
            ("guest", guest),
            ("outsider", outsider),
            ("ws_admin_non_member", ws_admin_non_member_client),
        ):
            patch_resp = client.patch(admin_url, json={"name": f"patch-{label}"})
            assert patch_resp.status_code == 403, (label, patch_resp.text)
            assert patch_resp.json() == FORBIDDEN, label

            put_resp = client.put(admin_url, json={"name": f"put-{label}"})
            assert put_resp.status_code == expect("DIFF-82", django=200, rust=403), (
                label,
                put_resp.status_code,
                put_resp.text,
            )
            if is_rust():
                assert put_resp.json() == patch_resp.json() == FORBIDDEN, label
                assert admin.get(admin_url).json()["name"] == expected_name, label

            # Gate runs before validation: an empty body (missing required
            # `name`) still returns 403 on Rust rather than 400.
            put_invalid = client.put(admin_url, json={})
            assert put_invalid.status_code == expect("DIFF-82", django=400, rust=403), (
                label,
                put_invalid.status_code,
                put_invalid.text,
            )
            if is_rust():
                assert put_invalid.json() == patch_resp.json() == FORBIDDEN, label
    finally:
        if ws_admin_guest_client is not None:
            ws_admin_guest_client.close()
        if ws_admin_non_member_client is not None:
            ws_admin_non_member_client.close()
        admin.delete(f"{_base(ws, pid)}/issues/{admin_issue_id}/")
        with db_conn.cursor() as cur:
            cur.execute("DELETE FROM issues WHERE id = %s", (guest_issue_id,))
            for uid in (ws_admin_guest_id, ws_admin_non_member_id):
                cur.execute("DELETE FROM sessions WHERE user_id = %s", (uid,))
                cur.execute("DELETE FROM project_members WHERE member_id = %s", (uid,))
                cur.execute("DELETE FROM workspace_members WHERE member_id = %s", (uid,))
                cur.execute("DELETE FROM users WHERE id = %s", (uid,))

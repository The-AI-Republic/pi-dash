"""I-11 coverage: pin today's web label behaviour before the family moves
onto shared operations.

Covers ``label.list``, ``label.get``, ``label.create``, ``label.update``
(PUT and PATCH) and ``label.delete`` on the web API: response shapes,
ordering, permission outcomes per role, the archived-project behaviour,
field validation, the ported-bug arms (PB-0314..PB-0317), error
precedence and query count/timing for the reads.

The query-count and timing probes print ``LABEL_MEASURE`` lines and assert
only generous ceilings, so the same tests stay green once the operation
changes the query plan; the report records the before/after numbers.
"""

import threading
import time
import uuid
from concurrent.futures import ThreadPoolExecutor

import httpx
import pytest
from psycopg.rows import dict_row

from _harness import dbstats
from _harness.auth import authed_client, forge_session_key, get_secret_key

from .conftest import NOW, PASSWORD_FIELD, USER_COLUMNS, _user_row

pytestmark = pytest.mark.contract

LABEL_KEYS = {
    "parent", "name", "color", "id", "project_id", "workspace_id",
    "sort_order",
}
ANON = {"detail": "Authentication credentials were not provided."}
VIEWSET_FORBIDDEN = {"detail": "You do not have permission to perform this action."}
FORBIDDEN = {"error": "You don't have the required permissions."}
NOT_FOUND = {"detail": "No Label matches the given query."}
PROJECT_NOT_FOUND = {"detail": "Project not found"}
NAME_CONFLICT = {"name": ["LABEL_NAME_ALREADY_EXISTS"]}
PATCH_DUP = {"error": "Label with the same name already exists in the project"}
PAYLOAD_INVALID = {"error": "The payload is not valid"}


def _base(ws, pid):
    return f"/api/workspaces/{ws}/projects/{pid}"


def _labels_url(seed, pid=None):
    return f"{_base(seed['ws_slug'], pid or seed['project'])}/issue-labels/"


def _label_url(seed, label_id, pid=None):
    return f"{_labels_url(seed, pid)}{label_id}/"


def _insert_label(db_conn, seed, name, *, project_id="__project__",
                  sort_order=65535.0, parent_id=None, description="",
                  color="", external_source=None, external_id=None):
    """Seed one label row directly; returns its id (caller cleans it up)."""
    if project_id == "__project__":
        project_id = seed["project"]
    label_id = str(uuid.uuid4())
    db_conn.execute(
        "INSERT INTO labels (created_at, updated_at, id, name, description,"
        " color, sort_order, created_by_id, updated_by_id, deleted_at,"
        " workspace_id, project_id, parent_id, external_source, external_id)"
        " VALUES (%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s)",
        (
            NOW, NOW, label_id, name, description, color, sort_order,
            seed["admin"], None, None, seed["ws"], project_id, parent_id,
            external_source, external_id,
        ),
    )
    return label_id


@pytest.fixture()
def label_cleanup(db_conn):
    """Hard-delete labels created by a test (incl. soft-deleted ones) so
    label counts and sort_order maxima stay isolated between tests."""
    ids = []

    def track(label_id):
        ids.append(str(label_id))
        return label_id

    yield track
    if ids:
        with db_conn.cursor() as cur:
            cur.execute("DELETE FROM labels WHERE id = ANY(%s)", (ids,))


@pytest.fixture()
def label_extra(db_conn, seed, base_url):
    """Extra principals for the label permission matrix:

    * ``wsadmin``: workspace ADMIN, no project membership in IS.
    * ``wsadmin_member``: workspace ADMIN + project MEMBER (15) in IS.
    * ``projadmin_guestws``: project ADMIN (20) in IS, workspace GUEST (5).
    * ``inactive``: active workspace/project member whose user row is
      deactivated (session auth refuses).
    """
    ids = {
        "wsadmin": str(uuid.uuid4()),
        "wsadmin_member": str(uuid.uuid4()),
        "projadmin_guestws": str(uuid.uuid4()),
        "inactive": str(uuid.uuid4()),
    }
    secret = get_secret_key()
    with db_conn.cursor() as cur:
        for key, name, active in (
            ("wsadmin", "is_label_wsadmin", True),
            ("wsadmin_member", "is_label_wsadmin_member", True),
            ("projadmin_guestws", "is_label_projadmin", True),
            ("inactive", "is_label_inactive", False),
        ):
            row = list(_user_row(ids[key], name, f"{name}@example.com", name))
            # is_active is column index 15 in USER_COLUMNS.
            row[15] = active
            cur.execute(
                "INSERT INTO users (%s) VALUES (%s)"
                % (USER_COLUMNS, ",".join(["%s"] * len(row))),
                row,
            )
        for key, ws_role, proj_role in (
            ("wsadmin", 20, None),
            ("wsadmin_member", 20, 15),
            ("projadmin_guestws", 5, 20),
            ("inactive", 15, 15),
        ):
            cur.execute(
                "INSERT INTO workspace_members (created_at, updated_at, id, role,"
                " member_id, workspace_id, view_props, default_props, issue_props,"
                " is_active, explored_features, getting_started_checklist, tips)"
                " VALUES (%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s)",
                (NOW, NOW, str(uuid.uuid4()), ws_role, ids[key], seed["ws"],
                 "{}", "{}", "{}", True, "{}", "{}", "{}"),
            )
            if proj_role is not None:
                cur.execute(
                    "INSERT INTO project_members (created_at, updated_at, id, role,"
                    " member_id, project_id, workspace_id, view_props,"
                    " default_props, sort_order, preferences, is_active)"
                    " VALUES (%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s)",
                    (NOW, NOW, str(uuid.uuid4()), proj_role, ids[key],
                     seed["project"], seed["ws"], "{}", "{}", 0.0, "{}", True),
                )
    handles = {}
    for key, user_id in ids.items():
        session = forge_session_key(
            db_conn, user_id=user_id, password_field=PASSWORD_FIELD,
            secret=secret,
        )
        handles[key] = authed_client(base_url, session)
    yield handles
    for handle in handles.values():
        handle.close()
    with db_conn.cursor() as cur:
        cur.execute(
            "DELETE FROM labels WHERE created_by_id = ANY(%s)"
            " OR updated_by_id = ANY(%s)",
            ([ids["inactive"], ids["wsadmin"], ids["wsadmin_member"],
              ids["projadmin_guestws"]],
             [ids["inactive"], ids["wsadmin"], ids["wsadmin_member"],
              ids["projadmin_guestws"]]),
        )
        cur.execute(
            "DELETE FROM sessions WHERE user_id = ANY(%s)",
            (list(ids.values()),),
        )
        cur.execute(
            "DELETE FROM project_members WHERE member_id = ANY(%s)",
            (list(ids.values()),),
        )
        cur.execute(
            "DELETE FROM workspace_members WHERE member_id = ANY(%s)",
            (list(ids.values()),),
        )
        cur.execute(
            "DELETE FROM users WHERE id = ANY(%s)", (list(ids.values()),)
        )


# ---------------------------------------------------------------------------
# label.list / label.get
# ---------------------------------------------------------------------------

def test_web_label_list_shape_and_order(clients, seed, db_conn, label_cleanup):
    admin = clients["admin"]
    ws, pid = seed["ws_slug"], seed["project"]

    before = _insert_label(db_conn, seed, "ord-a", sort_order=5.0)
    middle = _insert_label(db_conn, seed, "ord-b", sort_order=1.0)
    after = _insert_label(db_conn, seed, "ord-c", sort_order=3.0)
    gone = _insert_label(db_conn, seed, "ord-gone", sort_order=2.0)
    for label_id in (before, middle, after, gone):
        label_cleanup(label_id)
    with db_conn.cursor() as cur:
        cur.execute(
            "UPDATE labels SET deleted_at = %s WHERE id = %s", (NOW, gone)
        )

    resp = admin.get(_labels_url(seed))
    assert resp.status_code == 200, resp.text
    rows = resp.json()
    assert isinstance(rows, list)
    for row in rows:
        assert set(row) == LABEL_KEYS
    ids = [row["id"] for row in rows]
    assert gone not in ids
    ordered = [i for i in ids if i in {before, middle, after}]
    assert ordered == [middle, after, before]  # sort_order ascending
    assert seed["label1"] in ids and seed["label2"] in ids
    # Other projects' labels never leak into the project list.
    other = _insert_label(
        db_conn, seed, "ord-other", project_id=seed["project2"],
        sort_order=0.0,
    )
    label_cleanup(other)
    assert other not in [
        row["id"] for row in admin.get(_labels_url(seed)).json()
    ]


def test_web_label_list_permissions(clients, seed, label_extra, db_conn):
    admin, member, guest, outsider = (
        clients["admin"], clients["member"], clients["guest"],
        clients["outsider"],
    )
    ws, pid, pid2 = seed["ws_slug"], seed["project"], seed["project2"]

    with httpx.Client(base_url=admin.base_url, timeout=10) as anon:
        resp = anon.get(_labels_url(seed))
        assert resp.status_code == 401 and resp.json() == ANON

    for client in (admin, member, guest, label_extra["projadmin_guestws"]):
        resp = client.get(_labels_url(seed))
        assert resp.status_code == 200, resp.text
        assert {row["id"] for row in resp.json()} >= {
            seed["label1"], seed["label2"]}

    # Workspace admin with no project membership passes the class gate but
    # the viewset queryset needs a project membership row: empty 200.
    resp = label_extra["wsadmin"].get(_labels_url(seed))
    assert resp.status_code == 200
    assert resp.json() == []

    # Inactive user: session auth refuses.
    resp = label_extra["inactive"].get(_labels_url(seed))
    assert resp.status_code == 401 and resp.json() == ANON

    # Outsider: class-gated detail 403; own tenant sees its own rows.
    resp = outsider.get(_labels_url(seed))
    assert resp.status_code == 403 and resp.json() == VIEWSET_FORBIDDEN
    own = outsider.get(
        f"/api/workspaces/{seed['other_slug']}"
        f"/projects/{seed['other_project']}/issue-labels/"
    )
    assert own.status_code == 200

    # Archived project: web has no archived check, the list still loads.
    label = _insert_label(
        db_conn, seed, "arch-list", project_id=pid2, sort_order=0.0
    )
    try:
        with db_conn.cursor() as cur:
            cur.execute(
                "UPDATE projects SET archived_at = %s WHERE id = %s",
                (NOW, pid2),
            )
        resp = admin.get(_labels_url(seed, pid2))
        assert resp.status_code == 200, resp.text
        assert [row["id"] for row in resp.json()] == [label]
    finally:
        with db_conn.cursor() as cur:
            cur.execute(
                "UPDATE projects SET archived_at = NULL WHERE id = %s",
                (pid2,),
            )
            cur.execute("DELETE FROM labels WHERE id = %s", (label,))


def test_web_label_get_shape_and_permissions(
    clients, seed, label_extra, db_conn, label_cleanup,
):
    admin, member, guest, outsider = (
        clients["admin"], clients["member"], clients["guest"],
        clients["outsider"],
    )
    ws, pid = seed["ws_slug"], seed["project"]
    l1 = seed["label1"]

    resp = admin.get(_label_url(seed, l1))
    assert resp.status_code == 200, resp.text
    body = resp.json()
    assert set(body) == LABEL_KEYS
    assert body["id"] == l1
    assert body["name"] == "L1"
    assert body["color"] == "#ff0000"
    assert body["parent"] is None
    assert body["project_id"] == pid
    assert body["workspace_id"] == seed["ws"]

    for client in (member, guest, label_extra["projadmin_guestws"]):
        assert client.get(_label_url(seed, l1)).status_code == 200

    # Workspace admin with no project membership: gate passes, queryset
    # misses -> the get_object 404 body.
    resp = label_extra["wsadmin"].get(_label_url(seed, l1))
    assert resp.status_code == 404 and resp.json() == NOT_FOUND

    resp = outsider.get(_label_url(seed, l1))
    assert resp.status_code == 403 and resp.json() == VIEWSET_FORBIDDEN

    resp = label_extra["inactive"].get(_label_url(seed, l1))
    assert resp.status_code == 401 and resp.json() == ANON

    unknown = admin.get(_label_url(seed, str(uuid.uuid4())))
    assert unknown.status_code == 404 and unknown.json() == NOT_FOUND

    # A label of another project is not reachable through this project's
    # route (project-scoped queryset).
    other = label_cleanup(_insert_label(
        db_conn, seed, "other-project-label", project_id=seed["project2"],
        sort_order=0.0,
    ))
    resp = admin.get(_label_url(seed, other))
    assert resp.status_code == 404 and resp.json() == NOT_FOUND

    # Archived project: web ignores archived_at on the retrieve queryset.
    try:
        with db_conn.cursor() as cur:
            cur.execute(
                "UPDATE projects SET archived_at = %s WHERE id = %s",
                (NOW, seed["project2"]),
            )
        resp = admin.get(_label_url(seed, other, pid=seed["project2"]))
        assert resp.status_code == 200 and resp.json()["id"] == other
    finally:
        with db_conn.cursor() as cur:
            cur.execute(
                "UPDATE projects SET archived_at = NULL WHERE id = %s",
                (seed["project2"],),
            )

    # Project resolution: identifier resolves, unknown identifier 404s,
    # an unknown UUID passes the gate then misses the queryset.
    by_ident = admin.get(
        f"/api/workspaces/{ws}/projects/IS/issue-labels/{l1}/"
    )
    assert by_ident.status_code == 200 and by_ident.json()["id"] == l1
    bad_ident = admin.get(
        f"/api/workspaces/{ws}/projects/NOPE-{uuid.uuid4().hex[:6]}"
        f"/issue-labels/{l1}/"
    )
    assert bad_ident.status_code == 404
    assert bad_ident.json() == PROJECT_NOT_FOUND
    missing_project = admin.get(
        f"{_base(ws, str(uuid.uuid4()))}/issue-labels/{l1}/"
    )
    assert missing_project.status_code == 404
    assert missing_project.json() == NOT_FOUND


# ---------------------------------------------------------------------------
# label.create
# ---------------------------------------------------------------------------

def test_web_label_create_success_and_validation(
    clients, seed, db_conn, label_cleanup,
):
    admin = clients["admin"]
    ws, pid = seed["ws_slug"], seed["project"]
    p2 = seed["project2"]

    # First label in IS2 has no siblings: an explicit sort_order is kept
    # (PB-0314 only overrides once the project already has labels).
    first = admin.post(
        f"{_base(ws, p2)}/issue-labels/",
        json={"name": "  First  ", "color": "  #abc  ", "sort_order": 42.5,
              "description": "ignored", "external_id": "ext-1",
              "external_source": "src", "id": str(uuid.uuid4()),
              "project_id": str(uuid.uuid4()), "workspace_id": str(uuid.uuid4()),
              "unknown": "x"},
    )
    assert first.status_code == 201, first.text
    body = first.json()
    assert set(body) == LABEL_KEYS
    assert body["name"] == "First"
    assert body["color"] == "#abc"
    assert body["sort_order"] == 42.5
    assert body["project_id"] == p2
    assert body["workspace_id"] == seed["ws"]
    assert body["parent"] is None
    label_cleanup(body["id"])
    # description/external fields are not part of the web serializer's
    # writable set (silently dropped).
    with db_conn.cursor() as cur:
        cur.execute(
            "SELECT description, external_id, external_source FROM labels"
            " WHERE id = %s", (body["id"],),
        )
        assert cur.fetchone() == ("", None, None)

    # Second label in IS2: explicit sort_order is overwritten to max+10000
    # (PB-0314 / PB-1961).
    second = admin.post(
        f"{_base(ws, p2)}/issue-labels/",
        json={"name": "Second", "sort_order": 7.0},
    )
    assert second.status_code == 201, second.text
    assert second.json()["sort_order"] == 10042.5
    assert second.json()["color"] == ""
    label_cleanup(second.json()["id"])

    # Parent accepts a live label id; string blank/null validates to null.
    child = admin.post(
        _labels_url(seed),
        json={"name": "Child", "parent": body["id"], "color": "#123456"},
    )
    assert child.status_code == 201, child.text
    assert child.json()["parent"] == body["id"]
    label_cleanup(child.json()["id"])
    blank_parent = admin.post(
        _labels_url(seed), json={"name": "NoParent", "parent": ""},
    )
    assert blank_parent.status_code == 201, blank_parent.text
    assert blank_parent.json()["parent"] is None
    label_cleanup(blank_parent.json()["id"])

    # Field validation errors.
    resp = admin.post(_labels_url(seed), json={"color": "#123"})
    assert resp.status_code == 400
    assert resp.json() == {"name": ["This field is required."]}
    resp = admin.post(_labels_url(seed), json={"name": "   "})
    assert resp.status_code == 400
    assert resp.json() == {"name": ["This field may not be blank."]}
    resp = admin.post(_labels_url(seed), json={"name": None})
    assert resp.status_code == 400
    assert resp.json() == {"name": ["This field may not be null."]}
    resp = admin.post(_labels_url(seed), json={"name": ["x"]})
    assert resp.status_code == 400
    assert resp.json() == {"name": ["Not a valid string."]}
    resp = admin.post(_labels_url(seed), json={"name": "n" * 256})
    assert resp.status_code == 400
    assert resp.json() == {
        "name": ["Ensure this field has no more than 255 characters."]}
    resp = admin.post(_labels_url(seed), json={"name": "c1", "color": None})
    assert resp.status_code == 400
    assert resp.json() == {"color": ["This field may not be null."]}
    resp = admin.post(_labels_url(seed), json={"name": "c1", "color": "c" * 256})
    assert resp.status_code == 400
    assert resp.json() == {
        "color": ["Ensure this field has no more than 255 characters."]}
    resp = admin.post(_labels_url(seed), json={"name": "s1", "sort_order": "abc"})
    assert resp.status_code == 400
    assert resp.json() == {"sort_order": ["A valid number is required."]}
    resp = admin.post(_labels_url(seed), json={"name": "p1", "parent": "nope"})
    assert resp.status_code == 400
    assert resp.json() == {"parent": ["\u201cnope\u201d is not a valid UUID."]}
    missing_parent = str(uuid.uuid4())
    resp = admin.post(
        _labels_url(seed), json={"name": "p2", "parent": missing_parent},
    )
    assert resp.status_code == 400
    assert resp.json() == {
        "parent": [f'Invalid pk "{missing_parent}" - object does not exist.']}

    # Non-object bodies.
    resp = admin.post(_labels_url(seed), content="null",
                      headers={"content-type": "application/json"})
    assert resp.status_code == 400
    assert resp.json() == {"non_field_errors": ["No data provided"]}
    resp = admin.post(_labels_url(seed), content="[1]",
                      headers={"content-type": "application/json"})
    assert resp.status_code == 400
    assert resp.json() == {
        "non_field_errors": [
            "Invalid data. Expected a dictionary, but got list."]}

    # Duplicate name in the same project: case-insensitive iexact check
    # (stripped value).
    resp = admin.post(_labels_url(seed), json={"name": " l1 "})
    assert resp.status_code == 400 and resp.json() == NAME_CONFLICT
    # A null-project label does not block create in a project (the web
    # create check scopes project_id to the URL project).
    null_label = _insert_label(
        db_conn, seed, "NullOnly-%s" % uuid.uuid4().hex[:8],
        project_id=None, sort_order=0.0,
    )
    label_cleanup(null_label)
    with db_conn.cursor() as cur:
        cur.execute("SELECT name FROM labels WHERE id = %s", (null_label,))
        null_name = cur.fetchone()[0]
    resp = admin.post(_labels_url(seed), json={"name": null_name})
    assert resp.status_code == 201, resp.text
    label_cleanup(resp.json()["id"])

    # Validation order: a field-level parent miss precedes the name
    # duplicate check.
    resp = admin.post(
        _labels_url(seed),
        json={"name": "L1", "parent": missing_parent},
    )
    assert resp.status_code == 400
    assert resp.json() == {
        "parent": [f'Invalid pk "{missing_parent}" - object does not exist.']}


def test_web_label_create_permissions(
    clients, seed, label_extra, db_conn, label_cleanup,
):
    admin, member, guest, outsider = (
        clients["admin"], clients["member"], clients["guest"],
        clients["outsider"],
    )
    ws, pid, pid2 = seed["ws_slug"], seed["project"], seed["project2"]
    created = []

    def post(client, url, body):
        resp = client.post(url, json=body)
        if resp.status_code == 201:
            created.append(resp.json()["id"])
            label_cleanup(resp.json()["id"])
        return resp

    try:
        ok = post(admin, _labels_url(seed),
                  {"name": "perm-admin-%s" % uuid.uuid4().hex[:6]})
        assert ok.status_code == 201, ok.text

        # Project MEMBER passes the POST class gate (workspace member) but
        # the ADMIN decorator denies with the allow-style body.
        denied = post(member, _labels_url(seed),
                      {"name": "perm-member-%s" % uuid.uuid4().hex[:6]})
        assert denied.status_code == 403 and denied.json() == FORBIDDEN

        # Guest fails the POST class gate (DRF-default body).
        denied = post(guest, _labels_url(seed),
                      {"name": "perm-guest-%s" % uuid.uuid4().hex[:6]})
        assert denied.status_code == 403
        assert denied.json() == VIEWSET_FORBIDDEN

        denied = post(outsider, _labels_url(seed),
                      {"name": "perm-outsider-%s" % uuid.uuid4().hex[:6]})
        assert denied.status_code == 403
        assert denied.json() == VIEWSET_FORBIDDEN

        # Workspace admin with no project membership: class gate passes,
        # decorator denies with the allow-style body.
        denied = post(label_extra["wsadmin"], _labels_url(seed),
                      {"name": "perm-wsa-%s" % uuid.uuid4().hex[:6]})
        assert denied.status_code == 403 and denied.json() == FORBIDDEN

        # Workspace admin who is a project member reaches the decorator
        # bypass; project admin with workspace GUEST role is refused by
        # the POST class gate.
        ok = post(label_extra["wsadmin_member"], _labels_url(seed),
                  {"name": "perm-wsam-%s" % uuid.uuid4().hex[:6]})
        assert ok.status_code == 201, ok.text
        denied = post(label_extra["projadmin_guestws"], _labels_url(seed),
                      {"name": "perm-pag-%s" % uuid.uuid4().hex[:6]})
        assert denied.status_code == 403
        assert denied.json() == VIEWSET_FORBIDDEN

        resp = label_extra["inactive"].post(
            _labels_url(seed), json={"name": "perm-inactive"})
        assert resp.status_code == 401 and resp.json() == ANON

        # Gate precedes body negotiation/validation.
        for client in (member, guest, outsider, label_extra["wsadmin"]):
            resp = client.post(
                _labels_url(seed), content="{bad",
                headers={"content-type": "application/json"},
            )
            assert resp.status_code == 403, (client, resp.text)

        # Archived project: web has no archived check, writes succeed.
        try:
            with db_conn.cursor() as cur:
                cur.execute(
                    "UPDATE projects SET archived_at = %s WHERE id = %s",
                    (NOW, pid2),
                )
            ok = post(admin, f"{_base(ws, pid2)}/issue-labels/",
                      {"name": "perm-archived-%s" % uuid.uuid4().hex[:6]})
            assert ok.status_code == 201, ok.text
        finally:
            with db_conn.cursor() as cur:
                cur.execute(
                    "UPDATE projects SET archived_at = NULL WHERE id = %s",
                    (pid2,),
                )
    finally:
        if created:
            with db_conn.cursor() as cur:
                cur.execute(
                    "DELETE FROM labels WHERE id = ANY(%s)",
                    ([str(i) for i in created],),
                )


# ---------------------------------------------------------------------------
# label.update (PUT and PATCH)
# ---------------------------------------------------------------------------

def test_web_label_put_semantics(clients, seed, db_conn, label_cleanup):
    admin = clients["admin"]
    ws, pid = seed["ws_slug"], seed["project"]

    label = label_cleanup(_insert_label(
        db_conn, seed, "PutBase", color="#111111", sort_order=12.0,
        description="keep",
    ))
    parent = label_cleanup(_insert_label(
        db_conn, seed, "PutParent", sort_order=0.0,
    ))

    resp = admin.put(_label_url(seed, label),
                     json={"name": "PutNew", "color": "#222222"})
    assert resp.status_code == 200, resp.text
    body = resp.json()
    assert set(body) == LABEL_KEYS
    assert body["name"] == "PutNew"
    assert body["color"] == "#222222"
    assert body["sort_order"] == 12.0  # absent optional keeps its column
    assert body["parent"] is None
    with db_conn.cursor() as cur:
        cur.execute(
            "SELECT description FROM labels WHERE id = %s", (label,))
        assert cur.fetchone()[0] == "keep"  # description untouched on web

    # Explicit parent sets it; explicit null/"" clears it.
    resp = admin.put(_label_url(seed, label),
                     json={"name": "PutNew", "parent": parent})
    assert resp.status_code == 200 and resp.json()["parent"] == parent
    resp = admin.put(_label_url(seed, label),
                     json={"name": "PutNew", "parent": None})
    assert resp.status_code == 200 and resp.json()["parent"] is None

    # Same name on the row being edited is allowed (self excluded).
    resp = admin.put(_label_url(seed, label),
                     json={"name": "putnew", "color": "#333333"})
    assert resp.status_code == 200 and resp.json()["name"] == "putnew"

    # PUT requires name.
    resp = admin.put(_label_url(seed, label), json={"color": "#fff"})
    assert resp.status_code == 400
    assert resp.json() == {"name": ["This field is required."]}

    # PUT's validate_name scans null-project labels (PB-0315), so renaming
    # to a null-project label name is the field-level conflict.
    null_name = "NullScope-%s" % uuid.uuid4().hex[:8]
    null_label = label_cleanup(_insert_label(
        db_conn, seed, null_name, project_id=None, sort_order=0.0,
    ))
    resp = admin.put(_label_url(seed, label),
                     json={"name": null_name.upper()})
    assert resp.status_code == 400 and resp.json() == NAME_CONFLICT

    # Renaming to another label's exact name in the same project misses
    # the null-project check and trips the DB constraint -> generic 400.
    other = label_cleanup(_insert_label(
        db_conn, seed, "PutOther", sort_order=0.0,
    ))
    resp = admin.put(_label_url(seed, label), json={"name": "PutOther"})
    assert resp.status_code == 400 and resp.json() == PAYLOAD_INVALID

    # Invalid parent field error.
    resp = admin.put(_label_url(seed, label),
                     json={"name": "PutNew", "parent": "bad"})
    assert resp.status_code == 400
    assert resp.json() == {"parent": ["\u201cbad\u201d is not a valid UUID."]}

    # Unknown id -> get_object 404 body.
    resp = admin.put(_label_url(seed, str(uuid.uuid4())), json={"name": "X"})
    assert resp.status_code == 404 and resp.json() == NOT_FOUND


def test_web_label_put_permissions(clients, seed, label_extra, db_conn):
    admin, member, guest, outsider = (
        clients["admin"], clients["member"], clients["guest"],
        clients["outsider"],
    )
    ws, pid, pid2 = seed["ws_slug"], seed["project"], seed["project2"]
    label = _insert_label(db_conn, seed, "PutPerm", sort_order=0.0)
    try:
        denied = member.put(_label_url(seed, label), json={"name": "PutPerm"})
        assert denied.status_code == 403 and denied.json() == VIEWSET_FORBIDDEN
        denied = guest.put(_label_url(seed, label), json={"name": "PutPerm"})
        assert denied.status_code == 403 and denied.json() == VIEWSET_FORBIDDEN
        denied = outsider.put(_label_url(seed, label), json={"name": "PutPerm"})
        assert denied.status_code == 403 and denied.json() == VIEWSET_FORBIDDEN
        denied = label_extra["wsadmin"].put(
            _label_url(seed, label), json={"name": "PutPerm"})
        assert denied.status_code == 403 and denied.json() == VIEWSET_FORBIDDEN
        resp = label_extra["inactive"].put(
            _label_url(seed, label), json={"name": "PutPerm"})
        assert resp.status_code == 401 and resp.json() == ANON

        # Workspace admin + project member bypasses the ADMIN decorator
        # (and PUT has no decorator at all, PB-0317).
        ok = label_extra["wsadmin_member"].put(
            _label_url(seed, label), json={"name": "PutWsAdmin"})
        assert ok.status_code == 200, ok.text
        ok = label_extra["projadmin_guestws"].put(
            _label_url(seed, label), json={"name": "PutProjAdmin"})
        assert ok.status_code == 200, ok.text
    finally:
        with db_conn.cursor() as cur:
            cur.execute("DELETE FROM labels WHERE id = %s", (label,))

    # Archived project: web PUT still works.
    arch = _insert_label(
        db_conn, seed, "PutArch", project_id=pid2, sort_order=0.0)
    try:
        with db_conn.cursor() as cur:
            cur.execute(
                "UPDATE projects SET archived_at = %s WHERE id = %s",
                (NOW, pid2),
            )
        ok = admin.put(
            _label_url(seed, arch, pid=pid2), json={"name": "PutArch2"})
        assert ok.status_code == 200 and ok.json()["name"] == "PutArch2"
    finally:
        with db_conn.cursor() as cur:
            cur.execute(
                "UPDATE projects SET archived_at = NULL WHERE id = %s", (pid2,))
            cur.execute("DELETE FROM labels WHERE id = %s", (arch,))


def test_web_label_patch_semantics(clients, seed, db_conn, label_cleanup):
    admin = clients["admin"]
    ws, pid = seed["ws_slug"], seed["project"]

    label = label_cleanup(_insert_label(
        db_conn, seed, "PatchBase", color="#111111", sort_order=9.0,
        description="orig",
    ))
    parent = label_cleanup(_insert_label(
        db_conn, seed, "PatchParent", sort_order=0.0,
    ))

    resp = admin.patch(_label_url(seed, label), json={"name": "PatchNew"})
    assert resp.status_code == 200, resp.text
    body = resp.json()
    assert set(body) == LABEL_KEYS
    assert body["name"] == "PatchNew"
    assert body["color"] == "#111111"
    assert body["sort_order"] == 9.0
    assert body["parent"] is None

    resp = admin.patch(_label_url(seed, label), json={"parent": parent})
    assert resp.status_code == 200 and resp.json()["parent"] == parent
    resp = admin.patch(_label_url(seed, label), json={"parent": ""})
    assert resp.status_code == 200 and resp.json()["parent"] is None

    # Empty PATCH is a no-op 200; description is silently ignored on web.
    resp = admin.patch(_label_url(seed, label), json={})
    assert resp.status_code == 200 and resp.json()["name"] == "PatchNew"
    resp = admin.patch(
        _label_url(seed, label), json={"description": "ignored"})
    assert resp.status_code == 200
    with db_conn.cursor() as cur:
        cur.execute(
            "SELECT description FROM labels WHERE id = %s", (label,))
        assert cur.fetchone()[0] == "orig"

    # Exact-match duplicate pre-check (before get_object): the project-scoped
    # exact check answers the view-inline error body.
    other = label_cleanup(_insert_label(
        db_conn, seed, "PatchOther", sort_order=0.0,
    ))
    resp = admin.patch(_label_url(seed, other), json={"name": "PatchNew"})
    assert resp.status_code == 400 and resp.json() == PATCH_DUP
    # PB-0316: the pre-check runs before get_object, so a missing pk with a
    # duplicate name answers 400, not 404.
    resp = admin.patch(_label_url(seed, other), json={"name": "PatchOther"})
    assert resp.status_code == 200
    resp = admin.patch(_label_url(seed, other), json={"name": "PatchNew"})
    assert resp.status_code == 400
    # Case-different duplicate passes the exact pre-check, then the
    # serializer's iexact validate_name rejects with the field body.
    resp = admin.patch(_label_url(seed, other), json={"name": "patchnew"})
    assert resp.status_code == 400 and resp.json() == NAME_CONFLICT
    # Missing row with an exact duplicate name: pre-check 400 before 404.
    resp = admin.patch(
        _label_url(seed, str(uuid.uuid4())), json={"name": "PatchNew"})
    assert resp.status_code == 400 and resp.json() == PATCH_DUP

    resp = admin.patch(_label_url(seed, other),
                       json={"name": "PatchOther", "parent": "bad"})
    assert resp.status_code == 400
    assert resp.json() == {"parent": ["\u201cbad\u201d is not a valid UUID."]}

    # Missing row with a non-duplicate name -> 404 get_object body;
    # an exact duplicate name still trips the precheck first (400).
    resp = admin.patch(
        _label_url(seed, str(uuid.uuid4())), json={"name": "PatchOther"})
    assert resp.status_code == 400 and resp.json() == PATCH_DUP
    resp = admin.patch(
        _label_url(seed, str(uuid.uuid4())), json={"name": "NeverUsed"})
    assert resp.status_code == 404 and resp.json() == NOT_FOUND

    # Validation failure on an existing row.
    resp = admin.patch(_label_url(seed, other), json={"name": "   "})
    assert resp.status_code == 400
    assert resp.json() == {"name": ["This field may not be blank."]}


def test_web_label_patch_permissions(clients, seed, label_extra, db_conn):
    admin, member, guest, outsider = (
        clients["admin"], clients["member"], clients["guest"],
        clients["outsider"],
    )
    ws, pid, pid2 = seed["ws_slug"], seed["project"], seed["project2"]
    label = _insert_label(db_conn, seed, "PatchPerm", sort_order=0.0)
    try:
        denied = member.patch(
            _label_url(seed, label), json={"color": "#f00"})
        assert denied.status_code == 403 and denied.json() == VIEWSET_FORBIDDEN
        denied = guest.patch(_label_url(seed, label), json={"color": "#f00"})
        assert denied.status_code == 403 and denied.json() == VIEWSET_FORBIDDEN
        denied = outsider.patch(
            _label_url(seed, label), json={"color": "#f00"})
        assert denied.status_code == 403 and denied.json() == VIEWSET_FORBIDDEN
        denied = label_extra["wsadmin"].patch(
            _label_url(seed, label), json={"color": "#f00"})
        assert denied.status_code == 403 and denied.json() == VIEWSET_FORBIDDEN
        resp = label_extra["inactive"].patch(
            _label_url(seed, label), json={"color": "#f00"})
        assert resp.status_code == 401 and resp.json() == ANON

        ok = label_extra["wsadmin_member"].patch(
            _label_url(seed, label), json={"color": "#0f0"})
        assert ok.status_code == 200, ok.text
        ok = label_extra["projadmin_guestws"].patch(
            _label_url(seed, label), json={"color": "#00f"})
        assert ok.status_code == 200, ok.text
    finally:
        with db_conn.cursor() as cur:
            cur.execute("DELETE FROM labels WHERE id = %s", (label,))

    arch = _insert_label(
        db_conn, seed, "PatchArch", project_id=pid2, sort_order=0.0)
    try:
        with db_conn.cursor() as cur:
            cur.execute(
                "UPDATE projects SET archived_at = %s WHERE id = %s",
                (NOW, pid2),
            )
        ok = admin.patch(
            _label_url(seed, arch, pid=pid2), json={"color": "#123456"})
        assert ok.status_code == 200 and ok.json()["color"] == "#123456"
    finally:
        with db_conn.cursor() as cur:
            cur.execute(
                "UPDATE projects SET archived_at = NULL WHERE id = %s", (pid2,))
            cur.execute("DELETE FROM labels WHERE id = %s", (arch,))


# ---------------------------------------------------------------------------
# label.delete
# ---------------------------------------------------------------------------

def test_web_label_delete_semantics(
    clients, seed, db_conn, label_extra, label_cleanup,
):
    admin, member, guest, outsider = (
        clients["admin"], clients["member"], clients["guest"],
        clients["outsider"],
    )
    ws, pid = seed["ws_slug"], seed["project"]

    label = label_cleanup(_insert_label(
        db_conn, seed, "DeleteMe", sort_order=0.0))
    resp = admin.delete(_label_url(seed, label))
    assert resp.status_code == 204, resp.text
    assert resp.content == b""
    with db_conn.cursor() as cur:
        cur.execute(
            "SELECT deleted_at, updated_by_id FROM labels WHERE id = %s",
            (label,),
        )
        deleted_at, updated_by = cur.fetchone()
    assert deleted_at is not None
    assert str(updated_by) == seed["admin"]
    assert label not in {
        row["id"] for row in admin.get(_labels_url(seed)).json()}
    resp = admin.delete(_label_url(seed, label))
    assert resp.status_code == 404 and resp.json() == NOT_FOUND
    resp = admin.delete(_label_url(seed, str(uuid.uuid4())))
    assert resp.status_code == 404 and resp.json() == NOT_FOUND

    other = _insert_label(db_conn, seed, "DeleteOther", sort_order=0.0)
    try:
        denied = member.delete(_label_url(seed, other))
        assert denied.status_code == 403 and denied.json() == VIEWSET_FORBIDDEN
        denied = guest.delete(_label_url(seed, other))
        assert denied.status_code == 403 and denied.json() == VIEWSET_FORBIDDEN
        denied = outsider.delete(_label_url(seed, other))
        assert denied.status_code == 403 and denied.json() == VIEWSET_FORBIDDEN
        denied = label_extra["wsadmin"].delete(_label_url(seed, other))
        assert denied.status_code == 403 and denied.json() == VIEWSET_FORBIDDEN
        resp = label_extra["inactive"].delete(_label_url(seed, other))
        assert resp.status_code == 401 and resp.json() == ANON
    finally:
        with db_conn.cursor() as cur:
            cur.execute("DELETE FROM labels WHERE id = %s", (other,))

    # A workspace admin who is a project member deletes via the bypass.
    extra_label = _insert_label(db_conn, seed, "DeleteExtra", sort_order=0.0)
    try:
        resp = label_extra["wsadmin_member"].delete(_label_url(seed, extra_label))
        assert resp.status_code == 204, resp.text
    finally:
        with db_conn.cursor() as cur:
            cur.execute("DELETE FROM labels WHERE id = %s", (extra_label,))

    # Archived project: web delete still works.
    arch = _insert_label(
        db_conn, seed, "DeleteArch", project_id=seed["project2"],
        sort_order=0.0,
    )
    try:
        with db_conn.cursor() as cur:
            cur.execute(
                "UPDATE projects SET archived_at = %s WHERE id = %s",
                (NOW, seed["project2"]),
            )
        resp = admin.delete(
            _label_url(seed, arch, pid=seed["project2"]))
        assert resp.status_code == 204, resp.text
    finally:
        with db_conn.cursor() as cur:
            cur.execute(
                "UPDATE projects SET archived_at = NULL WHERE id = %s",
                (seed["project2"],),
            )
            cur.execute("DELETE FROM labels WHERE id = %s", (arch,))


# ---------------------------------------------------------------------------
# Query count and timing
# ---------------------------------------------------------------------------

class _StatsDb:
    """dbstats adapter over a raw psycopg connection."""

    def __init__(self, conn):
        self.conn = conn

    def execute(self, sql, params=None):
        with self.conn.cursor() as cur:
            cur.execute(sql, params or ())

    def fetchone(self, sql, params=None):
        with self.conn.cursor(row_factory=dict_row) as cur:
            cur.execute(sql, params or ())
            return cur.fetchone()

    def fetchall(self, sql, params=None):
        with self.conn.cursor(row_factory=dict_row) as cur:
            cur.execute(sql, params or ())
            return cur.fetchall()


def _measure(client, url, stats, runs=5):
    for _ in range(2):
        assert client.get(url).status_code == 200, url
    counts, times = [], []
    last = None
    for _ in range(runs):
        before = dbstats.snapshot(stats)
        started = time.perf_counter()
        last = client.get(url)
        times.append((time.perf_counter() - started) * 1000.0)
        counts.append(sum(dbstats.delta(stats, before).values()))
        assert last.status_code == 200, url
    counts.sort()
    times.sort()
    return last, counts[len(counts) // 2], times[len(times) // 2], counts


def test_web_label_concurrent_create_same_name(clients, seed, db_conn,
                                               label_cleanup):
    admin = clients["admin"]
    name = f"Race-{uuid.uuid4().hex[:8]}"
    barrier = threading.Barrier(2)

    def attempt():
        with httpx.Client(
            base_url=admin.base_url,
            headers={"Cookie": admin.headers["cookie"]},
            timeout=30,
        ) as client:
            barrier.wait(timeout=10)
            return client.post(_labels_url(seed), json={"name": name})

    with ThreadPoolExecutor(max_workers=2) as pool:
        responses = list(pool.map(lambda _: attempt(), range(2)))

    statuses = sorted(r.status_code for r in responses)
    assert statuses == [201, 400], [r.text for r in responses]
    created = next(r for r in responses if r.status_code == 201)
    duplicate = next(r for r in responses if r.status_code == 400)
    assert set(created.json()) == LABEL_KEYS
    label_cleanup(created.json()["id"])
    assert duplicate.json() == PATCH_DUP
    with db_conn.cursor() as cur:
        cur.execute(
            "SELECT count(*) FROM labels WHERE project_id = %s AND name = %s"
            " AND deleted_at IS NULL",
            (seed["project"], name),
        )
        assert cur.fetchone()[0] == 1


def test_web_label_query_count_and_timing(clients, seed, db_conn):
    stats = _StatsDb(db_conn)
    if not dbstats.available(stats):
        pytest.skip("pg_stat_statements not preloaded: statement counting impossible")
    admin = clients["admin"]
    probes = (
        ("web_label_list", _labels_url(seed)),
        ("web_label_get", _label_url(seed, seed["label1"])),
    )
    for name, url in probes:
        _, queries, median_ms, samples = _measure(admin, url, stats)
        print(
            f"LABEL_MEASURE {name} queries={queries} median_ms={median_ms:.1f} "
            f"samples={samples}"
        )
        assert queries > 0
        assert queries <= 200, (name, queries)
        assert median_ms <= 5000.0, (name, median_ms)

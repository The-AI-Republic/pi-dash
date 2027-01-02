"""I-13 coverage: pin web ``project.*``, ``state.*`` and ``project_member.*``
before they move onto shared typed operations.

Every case pins today's response, permission outcomes, guest read scope,
tenant isolation, validation precedence, ported bugs and concurrent guards.
The read probes print ``PILOT_MEASURE`` lines and assert only generous
ceilings so the same tests stay green once the operation removes
statements.
"""

import threading
import time
import uuid

import httpx
import pytest
from psycopg.rows import dict_row

from _harness import dbstats
from _harness import seed as _seed

from .conftest import assert_keys
from .test_project import (
    DETAIL_KEYS,
    LIST_KEYS,
    MEMBER_ADMIN_KEYS,
    MEMBER_ROLE_KEYS,
)

pytestmark = pytest.mark.contract

FORBIDDEN = {"error": "You don't have the required permissions."}
ANON = {"detail": "Authentication credentials were not provided."}
CLASS_DENIED = {"detail": "You do not have permission to perform this action."}
PROJECT_NOT_FOUND = {"detail": "Project not found"}
OBJECT_LIST_NOT_FOUND = {"detail": "No Project matches the given query."}
RETRIEVE_NOT_FOUND = {"error": "Project does not exist"}
RETRIEVE_NONMEMBER = {"error": "You are not a member of this project"}
RETRIEVE_SECRET = {"error": "You do not have permission"}
ARCHIVED_UPDATE = {"error": "Archived projects cannot be updated"}
DEFAULT_DELETE = {"error": "Default project cannot be deleted"}
OBJECT_NOT_FOUND = {"error": "The required object does not exist."}
INTEGRITY_ERROR = {"error": "The payload is not valid"}
VALIDATION_ERROR = {"error": "Please provide valid detail"}
SERVER_ERROR = {"error": "Something went wrong please try again later"}
UNSET_DEFAULT = {
    "non_field_errors": [
        "Default project cannot be unset without assigning another default project."
    ]
}
STATE_DUP_NAME = {"name": "The state name is already taken"}
STATE_DEFAULT_DELETE = {"error": "Default state cannot be deleted"}
STATE_NONEMPTY_DELETE = {
    "error": "The state is not empty, only empty states can be deleted"
}
STATE_TRIAGE_REJECTED = {"non_field_errors": ["Cannot create triage state"]}
STATE_NO_MATCH = {"detail": "No State matches the given query."}
MEMBERS_BLOCKED = {
    "error": "Members are not permitted to edit workflow states for this project."
}
MEMBER_NOT_FOUND = {"error": "Project member not found"}
SELF_ROLE = {"error": "You cannot update your own role"}
SELF_REMOVE = {
    "error": "You cannot remove yourself from the workspace. Please use leave workspace"
}
HIGHER_REMOVE = {"error": "You cannot remove a user having role higher than you"}
NOT_MEMBER_EDITOR = {"error": "You do not have permission to update this member"}
NOT_ADMIN_ROLE = {"error": "You do not have permission to update roles"}
TARGET_TOO_HIGH = {
    "error": "You cannot update the role of a member with a role equal to or higher than your own"
}
ASSIGN_TOO_HIGH = {"error": "You cannot assign a role equal to or higher than your own"}
GUEST_CAP = {"error": "You cannot add a user with role higher than the workspace role"}
WS_ADMIN_TARGET = {"error": "You cannot update the role of a workspace admin"}
OWN_STATUS = {"error": "You cannot update your own membership status"}
STATE_KEYS = [
    "color", "default", "description", "group", "id", "name",
    "project_id", "sequence", "workspace_id",
]
STATE_LIST_KEYS = STATE_KEYS + ["order"]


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


def _anon(world):
    return httpx.Client(base_url=world.base_url, timeout=30)


@pytest.fixture()
def i13(world):
    """A workspace with every role persona and readable/unreadable projects.

    - ``owner``: workspace ADMIN + creator (project ADMIN on all projects).
    - ``member``: workspace MEMBER + project MEMBER on ``project``.
    - ``guest``: workspace GUEST + project GUEST on ``project``.
    - ``plain``: workspace MEMBER, no project membership anywhere.
    - ``wguest``: workspace GUEST, no project membership anywhere.
    - ``wsadmin``: second workspace ADMIN, no project membership.
    - ``stranger`` / ``stranger_ws``: a separate tenant.
    - ``project``: public (network 2) with member/guest rows.
    - ``readable``: public (network 2), no member/guest rows.
    - ``secret``: secret (network 0), no member/guest rows.
    """
    owner = world.user("i13owner")
    ws = world.workspace(owner, "i13ws")
    world.ws_member(ws, owner, 20)
    admin = world.client(owner)

    project = world.project(admin, ws["slug"], name="I13 Main")
    readable = world.project(admin, ws["slug"], name="I13 Public")
    secret = world.project(admin, ws["slug"], name="I13 Secret")
    resp = admin.patch(
        f"/api/workspaces/{ws['slug']}/projects/{secret['id']}/",
        json={"network": 0},
    )
    assert resp.status_code == 200, resp.text[:400]

    member = world.user("i13member")
    world.ws_member(ws, member, 15)
    _seed.project_member(
        world.conn, project["id"], ws["id"], member["id"], role=15)
    member_client = world.client(member)

    guest = world.user("i13guest")
    world.ws_member(ws, guest, 5)
    _seed.project_member(
        world.conn, project["id"], ws["id"], guest["id"], role=5)
    guest_client = world.client(guest)

    plain = world.user("i13plain")
    world.ws_member(ws, plain, 15)
    plain_client = world.client(plain)

    wguest = world.user("i13wguest")
    world.ws_member(ws, wguest, 5)
    wguest_client = world.client(wguest)

    wsadmin = world.user("i13wsadmin")
    world.ws_member(ws, wsadmin, 20)
    wsadmin_client = world.client(wsadmin)

    stranger = world.user("i13stranger")
    stranger_ws = world.workspace(stranger, "i13other")
    world.ws_member(stranger_ws, stranger, 20)
    stranger_client = world.client(stranger)

    return {
        "ws": ws,
        "project": project,
        "readable": readable,
        "secret": secret,
        "owner": owner,
        "member": member,
        "guest": guest,
        "plain": plain,
        "wguest": wguest,
        "wsadmin": wsadmin,
        "stranger": stranger,
        "stranger_ws": stranger_ws,
        "admin": admin,
        "member_client": member_client,
        "guest_client": guest_client,
        "plain_client": plain_client,
        "wguest_client": wguest_client,
        "wsadmin_client": wsadmin_client,
        "stranger_client": stranger_client,
    }


def _projects_base(ws):
    return f"/api/workspaces/{ws['slug']}/projects"


def _states_url(ws, project):
    return f"{_projects_base(ws)}/{project['id']}/states/"


def _member_pk(db, project_id, user_id):
    with db.cursor(row_factory=dict_row) as cur:
        cur.execute(
            "SELECT id FROM project_members WHERE project_id=%s AND member_id=%s"
            " AND is_active=true AND deleted_at IS NULL",
            (str(project_id), str(user_id)),
        )
        row = cur.fetchone()
    return str(row["id"])


def _states_list(client, ws, project):
    resp = client.get(_states_url(ws, project))
    assert resp.status_code == 200, resp.text[:400]
    return resp.json()


# ---------------------------------------------------------------------------
# project.list
# ---------------------------------------------------------------------------


def test_project_list_scope_and_shape(i13, world):
    ws = i13["ws"]
    pid = i13["project"]["id"]
    readable_id = i13["readable"]["id"]
    secret_id = i13["secret"]["id"]

    admin_rows = i13["admin"].get(_projects_base(ws) + "/").json()
    assert {row["id"] for row in admin_rows} >= {pid, readable_id, secret_id}
    for row in admin_rows:
        assert_keys(row, LIST_KEYS, "project-list")

    # Workspace member: sees member projects + public projects, excludes the
    # secret project it holds no membership on.
    member_rows = i13["member_client"].get(_projects_base(ws) + "/").json()
    by_id = {row["id"]: row for row in member_rows}
    assert pid in by_id
    assert readable_id in by_id
    assert secret_id not in by_id
    assert by_id[pid]["member_role"] == 15
    assert by_id[readable_id]["member_role"] is None

    # Guest scope is membership-only: a public project without a membership
    # row is invisible.
    guest_rows = i13["guest_client"].get(_projects_base(ws) + "/").json()
    assert {row["id"] for row in guest_rows} == {pid}
    assert guest_rows[0]["member_role"] == 5

    # A plain workspace member (no project rows) sees the public projects
    # only (both `project` and `readable` are network=2), never the secret.
    plain_rows = i13["plain_client"].get(_projects_base(ws) + "/").json()
    assert {row["id"] for row in plain_rows} == {pid, readable_id}

    # Workspace guests without a project membership are admitted by the
    # workspace gate and see nothing.
    wguest_resp = i13["wguest_client"].get(_projects_base(ws) + "/")
    assert wguest_resp.status_code == 200, wguest_resp.text[:300]
    assert wguest_resp.json() == []

    # Outsider / anonymous / cross-tenant.
    resp = i13["plain_client"].get(_projects_base(i13["stranger_ws"]) + "/")
    assert resp.status_code == 403
    assert resp.json() == FORBIDDEN
    resp = i13["stranger_client"].get(_projects_base(ws) + "/")
    assert resp.status_code == 403
    assert resp.json() == FORBIDDEN
    with _anon(world) as anon:
        resp = anon.get(_projects_base(ws) + "/")
    assert resp.status_code == 401
    assert resp.json() == ANON
    # Own tenant list stays isolated.
    other_rows = i13["stranger_client"].get(
        _projects_base(i13["stranger_ws"]) + "/").json()
    assert other_rows == []


def test_project_list_read_probe(i13, world, db):
    stats = _StatsDb(db)
    if not dbstats.available(stats):
        pytest.skip("pg_stat_statements not preloaded: statement counting impossible")
    url = _projects_base(i13["ws"]) + "/"
    _, queries, median_ms, samples = _measure(i13["admin"], url, stats)
    print(
        f"PILOT_MEASURE web_project_list queries={queries} "
        f"median_ms={median_ms:.1f} samples={samples}"
    )
    assert queries > 0
    assert queries <= 200, queries
    assert median_ms <= 5000.0, median_ms


# ---------------------------------------------------------------------------
# project.get
# ---------------------------------------------------------------------------


def test_project_get_scope_shapes_and_guards(i13, world, db):
    ws = i13["ws"]
    project = i13["project"]
    base = f"{_projects_base(ws)}/{project['id']}/"

    resp = i13["admin"].get(base)
    assert resp.status_code == 200
    assert_keys(resp.json(), DETAIL_KEYS, "project-detail")
    # Identifier route resolves to the same row.
    by_ident = i13["admin"].get(
        f"{_projects_base(ws)}/{project['identifier']}/")
    assert by_ident.status_code == 200
    assert by_ident.json()["id"] == project["id"]

    # Missing UUID vs unknown identifier carry different bodies.
    resp = i13["admin"].get(f"{_projects_base(ws)}/{uuid.uuid4()}/")
    assert resp.status_code == 404
    assert resp.json() == RETRIEVE_NOT_FOUND
    resp = i13["admin"].get(f"{_projects_base(ws)}/NOPE999/")
    assert resp.status_code == 404
    assert resp.json() == PROJECT_NOT_FOUND

    # Guest read scope: a project member reads; a public project the guest
    # is not a member of answers 409; a secret non-member project answers
    # 403 with the secret body.
    resp = i13["guest_client"].get(base)
    assert resp.status_code == 200, resp.text[:300]
    resp = i13["guest_client"].get(
        f"{_projects_base(ws)}/{i13['readable']['id']}/")
    assert resp.status_code == 409
    assert resp.json() == RETRIEVE_NONMEMBER
    resp = i13["guest_client"].get(
        f"{_projects_base(ws)}/{i13['secret']['id']}/")
    assert resp.status_code == 403
    assert resp.json() == RETRIEVE_SECRET

    # Plain workspace member: non-member on the secret project 403, non-member
    # on public 409 too (retrieve always requires a project membership row).
    resp = i13["plain_client"].get(
        f"{_projects_base(ws)}/{i13['readable']['id']}/")
    assert resp.status_code == 409
    assert resp.json() == RETRIEVE_NONMEMBER

    # Archived project is 404 on detail.
    archive_url = f"{base}archive/"
    assert i13["admin"].post(archive_url).status_code == 200
    resp = i13["admin"].get(base)
    assert resp.status_code == 404
    assert resp.json() == RETRIEVE_NOT_FOUND
    assert i13["admin"].delete(archive_url).status_code == 204

    # Outsider / anon / cross-tenant slug.
    resp = i13["stranger_client"].get(base)
    assert resp.status_code == 403
    assert resp.json() == FORBIDDEN
    with _anon(world) as anon:
        resp = anon.get(base)
    assert resp.status_code == 401
    assert resp.json() == ANON
    resp = i13["admin"].get(
        f"{_projects_base(i13['stranger_ws'])}/{project['id']}/")
    assert resp.status_code == 403
    assert resp.json() == FORBIDDEN


def test_project_get_read_probe(i13, world, db):
    stats = _StatsDb(db)
    if not dbstats.available(stats):
        pytest.skip("pg_stat_statements not preloaded: statement counting impossible")
    url = f"{_projects_base(i13['ws'])}/{i13['project']['id']}/"
    _, queries, median_ms, samples = _measure(i13["admin"], url, stats)
    print(
        f"PILOT_MEASURE web_project_get queries={queries} "
        f"median_ms={median_ms:.1f} samples={samples}"
    )
    assert queries > 0
    assert queries <= 200, queries
    assert median_ms <= 5000.0, median_ms


# ---------------------------------------------------------------------------
# project.create
# ---------------------------------------------------------------------------


def test_project_create_matrix_validation_and_effects(i13, world, db):
    ws = i13["ws"]
    base = _projects_base(ws) + "/"
    tag = uuid.uuid4().hex[:8].upper()

    # Anonymous / outsider / guest / member matrices.
    with _anon(world) as anon:
        resp = anon.post(base, json={"name": "N", "identifier": "N1"})
    assert resp.status_code == 401
    assert resp.json() == ANON
    for client in (i13["stranger_client"], i13["guest_client"],
                   i13["wguest_client"]):
        resp = client.post(
            base, json={"name": "No %s" % tag, "identifier": "N%s" % tag[:5]})
        assert resp.status_code == 403, resp.text[:300]
        assert resp.json() == FORBIDDEN

    # Validation: empty body collects both required fields in field order.
    resp = i13["admin"].post(base, json={})
    assert resp.status_code == 400
    assert resp.json() == {
        "name": ["This field is required."],
        "identifier": ["This field is required."],
    }
    # Duplicate name / identifier details.
    resp = i13["admin"].post(base, json={
        "name": i13["readable"]["name"],
        "identifier": "Z%s" % tag[:8],
    })
    assert resp.status_code == 400
    assert resp.json() == {"name": ["PROJECT_NAME_ALREADY_EXIST"]}
    resp = i13["admin"].post(base, json={
        "name": "Dup Ident %s" % tag,
        "identifier": i13["readable"]["identifier"],
    })
    assert resp.status_code == 400
    assert resp.json() == {"identifier": ["PROJECT_IDENTIFIER_ALREADY_EXIST"]}
    # Forbidden characters and network choice.
    resp = i13["admin"].post(base, json={
        "name": "Bad<Name %s" % tag, "identifier": "Q%s" % tag[:8]})
    assert resp.status_code == 400
    assert resp.json() == {
        "name": ["PROJECT_NAME_CANNOT_CONTAIN_SPECIAL_CHARACTERS"]}
    resp = i13["admin"].post(base, json={
        "name": "Bad Net %s" % tag, "identifier": "N%s" % tag[:8],
        "network": 1})
    assert resp.status_code == 400
    assert "network" in resp.json()
    resp = i13["admin"].post(base, json={
        "name": "Bad Archive %s" % tag, "identifier": "A%s" % tag[:8],
        "archive_in": 13})
    assert resp.status_code == 400
    assert "archive_in" in resp.json()

    # Workspace member (no project admin) creates 201 with full detail and
    # the creator membership + default states side effects.
    ident = "I%s" % tag[:9]
    resp = i13["plain_client"].post(base, json={
        "name": "Made By Member %s" % tag, "identifier": ident})
    assert resp.status_code == 201, resp.text[:600]
    body = resp.json()
    assert_keys(body, DETAIL_KEYS, "project-create")
    assert body["name"] == "Made By Member %s" % tag
    assert body["identifier"] == ident
    assert body["network"] == 2
    with db.cursor(row_factory=dict_row) as cur:
        cur.execute(
            "SELECT role FROM project_members WHERE project_id=%s AND member_id=%s"
            " AND is_active=true AND deleted_at IS NULL",
            (body["id"], str(i13["plain"]["id"])),
        )
        assert cur.fetchone()["role"] == 20
        cur.execute(
            "SELECT COUNT(*) AS n FROM states WHERE project_id=%s"
            " AND deleted_at IS NULL", (body["id"],))
        assert cur.fetchone()["n"] == 10


# ---------------------------------------------------------------------------
# project.update (PUT + PATCH)
# ---------------------------------------------------------------------------


def test_project_put_quirk_and_validation(i13, world, db):
    ws = i13["ws"]
    project = i13["project"]
    url = f"{_projects_base(ws)}/{project['id']}/"
    workspace_id = str(ws["id"])

    # PUT demands the four full-update keys; missing ones answer 400.
    resp = i13["admin"].put(url, json={"name": "Full Put", "identifier": project["identifier"]})
    assert resp.status_code == 400
    assert_keys(resp.json(), ["deleted_at", "workspace"], "put-missing")

    # PUT has no admin/membership check: any authenticated caller who knows
    # the slug reaches the update (ported Django quirk).
    resp = i13["stranger_client"].put(url, json={
        "deleted_at": None,
        "name": "Renamed By Stranger",
        "identifier": project["identifier"],
        "workspace": workspace_id,
    })
    assert resp.status_code == 200, resp.text[:500]
    assert_keys(resp.json(), DETAIL_KEYS, "put-stranger")
    assert resp.json()["name"] == "Renamed By Stranger"
    with db.cursor(row_factory=dict_row) as cur:
        cur.execute("SELECT name FROM projects WHERE id=%s", (project["id"],))
        assert cur.fetchone()["name"] == "Renamed By Stranger"

    # Anonymous PUT still 401s.
    with _anon(world) as anon:
        resp = anon.put(url, json={})
    assert resp.status_code == 401
    assert resp.json() == ANON

    # PUT has no archived guard.
    assert i13["admin"].post(f"{url}archive/").status_code == 200
    resp = i13["admin"].put(url, json={
        "deleted_at": None,
        "name": "Archived Put %s" % uuid.uuid4().hex[:6],
        "identifier": project["identifier"],
        "workspace": workspace_id,
    })
    assert resp.status_code == 200, resp.text[:400]
    assert i13["admin"].delete(f"{url}archive/").status_code == 204

    # PB-0549: PUT to a missing project answers the scoped-list miss body.
    resp = i13["admin"].put(f"{_projects_base(ws)}/{uuid.uuid4()}/", json={
        "deleted_at": None,
        "name": "Ghost",
        "identifier": "GHOST999",
        "workspace": workspace_id,
    })
    assert resp.status_code == 404
    assert resp.json() == OBJECT_LIST_NOT_FOUND


def test_project_put_pb0546_0547_pins(i13, world, db):
    ws = i13["ws"]
    workspace_id = str(ws["id"])
    slug = ws["slug"]
    admin = i13["admin"]
    readable = i13["readable"]

    # PB-0546: PUT collects all four unique-together validator errors in
    # validator order; `deleted_at: null` is a checked value (IS NULL), so
    # the three-field sets fire alongside the two-field sets.
    target = world.project(admin, slug, name="I13 Put Target")
    resp = admin.put(f"{_projects_base(ws)}/{target['id']}/", json={
        "deleted_at": None,
        "name": readable["name"],
        "identifier": readable["identifier"],
        "workspace": workspace_id,
    })
    assert resp.status_code == 400, resp.text[:400]
    assert resp.json() == {
        "non_field_errors": [
            "The fields identifier, workspace, deleted_at must make a unique set.",
            "The fields name, workspace, deleted_at must make a unique set.",
            "The fields identifier, workspace must make a unique set.",
            "The fields name, workspace must make a unique set.",
        ]
    }

    # PB-0547: PUT re-renders the in-memory instance, so setting `deleted_at`
    # answers 200 with the deleted row echoed in the body.
    soft = world.project(admin, slug, name="I13 Put Soft Delete")
    resp = admin.put(f"{_projects_base(ws)}/{soft['id']}/", json={
        "deleted_at": "2026-01-01T00:00:00Z",
        "name": soft["name"],
        "identifier": soft["identifier"],
        "workspace": workspace_id,
    })
    assert resp.status_code == 200, resp.text[:400]
    body = resp.json()
    assert_keys(body, DETAIL_KEYS, "put-deleted")
    assert body["id"] == soft["id"]
    assert body["deleted_at"] is not None
    with db.cursor(row_factory=dict_row) as cur:
        cur.execute("SELECT deleted_at FROM projects WHERE id=%s", (soft["id"],))
        assert cur.fetchone()["deleted_at"] is not None


def test_project_patch_matrix_validation_and_guards(i13, world, db):
    ws = i13["ws"]
    project = i13["project"]
    url = f"{_projects_base(ws)}/{project['id']}/"

    # Admin-only matrix: project admin + workspace admin (even without a
    # project row) pass; member/guest/outsider refuse; anon 401.
    resp = i13["admin"].patch(url, json={"description": "admin patch"})
    assert resp.status_code == 200
    assert_keys(resp.json(), DETAIL_KEYS, "patch-admin")
    assert resp.json()["description"] == "admin patch"

    resp = i13["wsadmin_client"].patch(url, json={"description": "wsadmin patch"})
    assert resp.status_code == 200, resp.text[:400]
    assert resp.json()["description"] == "wsadmin patch"

    for client in (i13["member_client"], i13["guest_client"],
                   i13["plain_client"], i13["wguest_client"],
                   i13["stranger_client"]):
        resp = client.patch(url, json={"description": "nope"})
        assert resp.status_code == 403, resp.text[:300]
        assert resp.json() == FORBIDDEN
    with _anon(world) as anon:
        resp = anon.patch(url, json={"description": "nope"})
    assert resp.status_code == 401
    assert resp.json() == ANON

    # Empty partial update is 200; bad field choice is 400.
    assert i13["admin"].patch(url, json={}).status_code == 200
    resp = i13["admin"].patch(url, json={"network": 1})
    assert resp.status_code == 400
    assert resp.json() == {"network": ['"1" is not a valid choice.']}
    resp = i13["admin"].patch(url, json={"name": i13["readable"]["name"]})
    assert resp.status_code == 400
    assert resp.json() == {"name": ["PROJECT_NAME_ALREADY_EXIST"]}

    # Default project cannot unset the default flag.
    assert project["is_default"] is True
    resp = i13["admin"].patch(url, json={"is_default": False})
    assert resp.status_code == 400
    assert resp.json() == UNSET_DEFAULT

    # Archived guard runs after body parse but before validation: even an
    # invalid payload answers the archived 400.
    assert i13["admin"].post(f"{url}archive/").status_code == 200
    for payload in ({"description": "must not apply"}, {}, {"network": 1}):
        resp = i13["admin"].patch(url, json=payload)
        assert resp.status_code == 400, (payload, resp.status_code, resp.text[:300])
        assert resp.json() == ARCHIVED_UPDATE
    assert i13["admin"].delete(f"{url}archive/").status_code == 204
    assert i13["admin"].patch(url, json={"description": "after unarchive"}).status_code == 200


# ---------------------------------------------------------------------------
# project.delete
# ---------------------------------------------------------------------------


def test_project_delete_matrix_and_guards(i13, world, db):
    ws = i13["ws"]
    admin = i13["admin"]
    slug = ws["slug"]
    base = _projects_base(ws) + "/"

    def fresh(name):
        return world.project(admin, slug, name=name)

    # Default project: 400 for an admin, and non-admins refuse 403 first.
    default_url = f"{base}{i13['project']['id']}/"
    assert i13["project"]["is_default"] is True
    resp = admin.delete(default_url)
    assert resp.status_code == 400
    assert resp.json() == DEFAULT_DELETE
    for client in (i13["member_client"], i13["guest_client"],
                   i13["stranger_client"]):
        resp = client.delete(f"{base}{fresh('Denied').get('id') if False else i13['project']['id']}/")
        assert resp.status_code == 403, resp.text[:300]
        assert resp.json() == FORBIDDEN
    with _anon(world) as anon:
        resp = anon.delete(default_url)
    assert resp.status_code == 401
    assert resp.json() == ANON

    # A project admin (workspace member + project ADMIN) may delete a
    # non-default project.
    target = fresh("Deletable")
    _seed.project_member(
        world.conn, target["id"], ws["id"], i13["member"]["id"], role=20)
    resp = i13["member_client"].delete(f"{base}{target['id']}/")
    assert resp.status_code == 204, resp.text[:300]
    with db.cursor(row_factory=dict_row) as cur:
        cur.execute(
            "SELECT deleted_at FROM projects WHERE id=%s", (target["id"],))
        assert cur.fetchone()["deleted_at"] is not None

    # A workspace admin with no project membership row may delete too.
    target2 = fresh("WsAdminDeletes")
    resp = i13["wsadmin_client"].delete(f"{base}{target2['id']}/")
    assert resp.status_code == 204, resp.text[:300]

    # Missing / already-deleted project for an admin is a 404 object miss.
    resp = admin.delete(f"{base}{uuid.uuid4()}/")
    assert resp.status_code == 404
    assert resp.json() == OBJECT_NOT_FOUND
    resp = admin.delete(f"{base}{target['id']}/")
    assert resp.status_code == 404
    assert resp.json() == OBJECT_NOT_FOUND


# ---------------------------------------------------------------------------
# project.archive / project.unarchive
# ---------------------------------------------------------------------------


def test_project_archive_unarchive_matrix(i13, world, db):
    ws = i13["ws"]
    base = _projects_base(ws) + "/"
    project = i13["project"]
    url = f"{base}{project['id']}/archive/"

    # Project member (role 15) passes the ADMIN_MEMBER gate and archives.
    resp = i13["member_client"].post(url)
    assert resp.status_code == 200, resp.text[:300]
    assert_keys(resp.json(), ["archived_at"], "archive")
    assert isinstance(resp.json()["archived_at"], str)
    with db.cursor(row_factory=dict_row) as cur:
        cur.execute(
            "SELECT archived_at FROM projects WHERE id=%s", (project["id"],))
        assert cur.fetchone()["archived_at"] is not None

    # Archived project drops out of the state listing and the detail view,
    # while the compact project list still renders its archived_at.
    assert _states_list(i13["admin"], ws, project) == []
    rows = i13["admin"].get(_projects_base(ws) + "/").json()
    listed = next(r for r in rows if r["id"] == project["id"])
    assert listed["archived_at"] is not None

    # Guests refuse 403 (not an ADMIN/MEMBER project role, no ws override).
    resp = i13["guest_client"].post(url)
    assert resp.status_code == 403
    assert resp.json() == FORBIDDEN
    # Outsider 403, anon 401.
    resp = i13["stranger_client"].delete(url)
    assert resp.status_code == 403
    assert resp.json() == FORBIDDEN
    with _anon(world) as anon:
        resp = anon.post(url)
    assert resp.status_code == 401
    assert resp.json() == ANON

    # Workspace admin with no project row refuses at the DELETE gate (the
    # workspace-admin override needs a project membership row); the project
    # admin unarchives.
    resp = i13["wsadmin_client"].delete(url)
    assert resp.status_code == 403
    assert resp.json() == FORBIDDEN
    resp = i13["admin"].delete(url)
    assert resp.status_code == 204, resp.text[:300]
    with db.cursor(row_factory=dict_row) as cur:
        cur.execute(
            "SELECT archived_at FROM projects WHERE id=%s", (project["id"],))
        assert cur.fetchone()["archived_at"] is None

    # A random project id misses the gate first: the project admin has no
    # membership row on that id and the workspace-admin override needs one,
    # so archive refuses 403 before any lookup.
    resp = i13["admin"].post(f"{base}{uuid.uuid4()}/archive/")
    assert resp.status_code == 403
    assert resp.json() == FORBIDDEN


# ---------------------------------------------------------------------------
# state.list
# ---------------------------------------------------------------------------


def test_state_list_scope_and_shapes(i13, world):
    ws = i13["ws"]
    project = i13["project"]
    url = _states_url(ws, project)

    # Project admin sees the 8 visible default states, sequence-ordered,
    # each with the injected `order` key.
    states = _states_list(i13["admin"], ws, project)
    assert len(states) == 8
    for item in states:
        assert_keys(item, STATE_LIST_KEYS, "state-list")
    assert [s["sequence"] for s in states] == sorted(s["sequence"] for s in states)
    assert "Todo" not in [s["name"] for s in states]
    grouped = i13["admin"].get(url, params={"grouped": "true"})
    assert grouped.status_code == 200
    assert isinstance(grouped.json(), dict)
    assert grouped.json()["backlog"][0]["name"] == "Backlog"
    # grouped only for exact "true".
    not_grouped = i13["admin"].get(url, params={"grouped": "1"})
    assert isinstance(not_grouped.json(), list)

    # Project member and project guest both read all visible states.
    assert len(_states_list(i13["member_client"], ws, project)) == 8
    assert len(_states_list(i13["guest_client"], ws, project)) == 8

    # Workspace member/guest without a project membership row are refused by
    # the project-level gate.
    for client in (i13["plain_client"], i13["wguest_client"]):
        resp = client.get(url)
        assert resp.status_code == 403, resp.text[:300]
        assert resp.json() == FORBIDDEN
    # A workspace admin without a project row is denied at the project gate
    # (the workspace-admin override needs a project membership row).
    resp = i13["wsadmin_client"].get(url)
    assert resp.status_code == 403
    assert resp.json() == FORBIDDEN

    # Archived project hides its states.
    assert i13["admin"].post(
        f"{_projects_base(ws)}/{project['id']}/archive/").status_code == 200
    assert _states_list(i13["admin"], ws, project) == []
    assert i13["admin"].delete(
        f"{_projects_base(ws)}/{project['id']}/archive/").status_code == 204

    # Missing identifier 404, outsider 403, anon 401, cross-tenant 403.
    resp = i13["admin"].get(f"{_projects_base(ws)}/NOPE999/states/")
    assert resp.status_code == 404
    assert resp.json() == PROJECT_NOT_FOUND
    resp = i13["stranger_client"].get(url)
    assert resp.status_code == 403
    assert resp.json() == FORBIDDEN
    with _anon(world) as anon:
        resp = anon.get(url)
    assert resp.status_code == 401
    assert resp.json() == ANON
    resp = i13["admin"].get(
        f"{_projects_base(i13['stranger_ws'])}/{project['id']}/states/")
    assert resp.status_code == 403
    assert resp.json() == FORBIDDEN


def test_state_list_read_probe(i13, world, db):
    stats = _StatsDb(db)
    if not dbstats.available(stats):
        pytest.skip("pg_stat_statements not preloaded: statement counting impossible")
    url = _states_url(i13["ws"], i13["project"])
    _, queries, median_ms, samples = _measure(i13["admin"], url, stats)
    print(
        f"PILOT_MEASURE web_state_list queries={queries} "
        f"median_ms={median_ms:.1f} samples={samples}"
    )
    assert queries > 0
    assert queries <= 200, queries
    assert median_ms <= 5000.0, median_ms


# ---------------------------------------------------------------------------
# state.get
# ---------------------------------------------------------------------------


def test_state_get_scope_and_guards(i13, world, db):
    ws = i13["ws"]
    project = i13["project"]
    states = _states_list(i13["admin"], ws, project)
    state_id = states[0]["id"]
    url = f"{_states_url(ws, project)}{state_id}/"

    # The detail gate is Authenticated-only; the membership join decides.
    for client in (i13["admin"], i13["member_client"], i13["guest_client"]):
        resp = client.get(url)
        assert resp.status_code == 200, resp.text[:300]
        assert_keys(resp.json(), STATE_KEYS, "state-detail")
        assert resp.json()["id"] == state_id

    # Non-members (workspace member with no project row, ws guest, outsider)
    # all get the same 404 body, not a 403.
    for client in (i13["plain_client"], i13["wguest_client"],
                   i13["wsadmin_client"], i13["stranger_client"]):
        resp = client.get(url)
        assert resp.status_code == 404, resp.text[:300]
        assert resp.json() == STATE_NO_MATCH
    with _anon(world) as anon:
        resp = anon.get(url)
    assert resp.status_code == 401
    assert resp.json() == ANON

    # Missing state UUID, triage state and hidden state all 404.
    resp = i13["admin"].get(f"{_states_url(ws, project)}{uuid.uuid4()}/")
    assert resp.status_code == 404
    assert resp.json() == STATE_NO_MATCH
    with db.cursor(row_factory=dict_row) as cur:
        cur.execute(
            "SELECT id FROM states WHERE project_id=%s AND \"group\"='triage'"
            " AND deleted_at IS NULL LIMIT 1", (project["id"],))
        triage_id = str(cur.fetchone()["id"])
        cur.execute(
            "SELECT id FROM states WHERE project_id=%s AND is_hidden=true"
            " AND deleted_at IS NULL LIMIT 1", (project["id"],))
        hidden_id = str(cur.fetchone()["id"])
    for special in (triage_id, hidden_id):
        resp = i13["admin"].get(f"{_states_url(ws, project)}{special}/")
        assert resp.status_code == 404
        assert resp.json() == STATE_NO_MATCH

    # Archived project hides its states from detail too.
    assert i13["admin"].post(
        f"{_projects_base(ws)}/{project['id']}/archive/").status_code == 200
    resp = i13["admin"].get(url)
    assert resp.status_code == 404
    assert resp.json() == STATE_NO_MATCH
    assert i13["admin"].delete(
        f"{_projects_base(ws)}/{project['id']}/archive/").status_code == 204

    # Unknown project identifier 404.
    resp = i13["admin"].get(
        f"{_projects_base(ws)}/NOPE999/states/{state_id}/")
    assert resp.status_code == 404
    assert resp.json() == PROJECT_NOT_FOUND


def test_state_get_read_probe(i13, world, db):
    stats = _StatsDb(db)
    if not dbstats.available(stats):
        pytest.skip("pg_stat_statements not preloaded: statement counting impossible")
    state_id = _states_list(i13["admin"], i13["ws"], i13["project"])[0]["id"]
    url = f"{_states_url(i13['ws'], i13['project'])}{state_id}/"
    _, queries, median_ms, samples = _measure(i13["admin"], url, stats)
    print(
        f"PILOT_MEASURE web_state_get queries={queries} "
        f"median_ms={median_ms:.1f} samples={samples}"
    )
    assert queries > 0
    assert queries <= 200, queries
    assert median_ms <= 5000.0, median_ms


# ---------------------------------------------------------------------------
# state.create
# ---------------------------------------------------------------------------


def _set_member_state_edit(db, project_id, flag):
    with db.cursor() as cur:
        cur.execute(
            "UPDATE projects SET members_can_edit_states=%s WHERE id=%s",
            (flag, str(project_id)),
        )
    db.commit()


def _enable_member_state_edit(db, project_id):
    _set_member_state_edit(db, project_id, True)


def test_state_create_matrix_validation_and_effects(i13, world, db):
    ws = i13["ws"]
    project = i13["project"]
    base = _states_url(ws, project)

    # Validation before the 500 order quirk: missing fields 400 in order.
    resp = i13["admin"].post(base, json={})
    assert resp.status_code == 400
    assert resp.json() == {
        "name": ["This field is required."],
        "color": ["This field is required."],
    }
    # Triage group veto.
    resp = i13["admin"].post(base, json={
        "name": "Tri %s" % uuid.uuid4().hex[:6], "color": "#000",
        "group": "triage"})
    assert resp.status_code == 400
    assert resp.json() == STATE_TRIAGE_REJECTED
    # PB-0593: a valid `order` key reaches create and 500s after validation.
    resp = i13["admin"].post(base, json={
        "name": "Ordered %s" % uuid.uuid4().hex[:6], "color": "#000",
        "group": "backlog", "order": 5})
    assert resp.status_code == 500
    assert resp.json() == SERVER_ERROR
    # Invalid sibling field + order stays a 400 field error (validation first).
    resp = i13["admin"].post(base, json={
        "name": "", "color": "#000", "order": 5})
    assert resp.status_code == 400
    assert "name" in resp.json()

    # Permission matrix: a project member may create while
    # members_can_edit_states is on (web-created projects default it true);
    # the project guest, no-row workspace member/guest, workspace admin
    # without a project row and outsider all refuse at the ADMIN_MEMBER
    # project gate with FORBIDDEN; anon 401. Turning the flag off opens the
    # inline MEMBERS_BLOCKED denial for the member.
    resp = i13["member_client"].post(base, json={
        "name": "ByMember %s" % uuid.uuid4().hex[:6], "color": "#000",
        "group": "backlog"})
    assert resp.status_code == 200, resp.text[:300]
    resp = i13["guest_client"].post(base, json={
        "name": "NoGuest %s" % uuid.uuid4().hex[:6], "color": "#000",
        "group": "backlog"})
    assert resp.status_code == 403
    assert resp.json() == FORBIDDEN
    for client in (i13["plain_client"], i13["stranger_client"],
                   i13["wsadmin_client"]):
        resp = client.post(base, json={
            "name": "No %s" % uuid.uuid4().hex[:6], "color": "#000",
            "group": "backlog"})
        assert resp.status_code == 403
        assert resp.json() == FORBIDDEN
    with _anon(world) as anon:
        resp = anon.post(base, json={"name": "N", "color": "#000"})
    assert resp.status_code == 401
    assert resp.json() == ANON

    _set_member_state_edit(db, project["id"], False)
    resp = i13["member_client"].post(base, json={
        "name": "Blocked %s" % uuid.uuid4().hex[:6], "color": "#000",
        "group": "backlog"})
    assert resp.status_code == 403
    assert resp.json() == MEMBERS_BLOCKED
    _set_member_state_edit(db, project["id"], True)

    # Project admin create: 200 (not 201), sequence overridden to
    # max sibling + 15000, stored in the DB.
    with db.cursor(row_factory=dict_row) as cur:
        cur.execute(
            "SELECT MAX(sequence) AS m FROM states WHERE project_id=%s"
            " AND deleted_at IS NULL AND \"group\"<>'triage' AND is_hidden=false",
            (project["id"],))
        max_before = cur.fetchone()["m"]
    name = "Created %s" % uuid.uuid4().hex[:6]
    resp = i13["admin"].post(base, json={
        "name": name, "color": "#123456", "group": "started",
        "description": "made by i13"})
    assert resp.status_code == 200, resp.text[:400]
    body = resp.json()
    assert_keys(body, STATE_KEYS, "state-create")
    assert body["name"] == name
    assert body["sequence"] == max_before + 15000
    with db.cursor(row_factory=dict_row) as cur:
        cur.execute(
            "SELECT name, sequence, \"group\" FROM states WHERE id=%s",
            (body["id"],))
        row = cur.fetchone()
    assert row["name"] == name
    assert row["sequence"] == max_before + 15000
    assert row["group"] == "started"

    # Duplicate name -> 400 name body.
    resp = i13["admin"].post(base, json={
        "name": name, "color": "#123456", "group": "started"})
    assert resp.status_code == 400
    assert resp.json() == STATE_DUP_NAME

    # members_can_edit_states opens the write for project members, never
    # for guests; workspace admin with a project row can still write.
    _enable_member_state_edit(db, project["id"])
    resp = i13["member_client"].post(base, json={
        "name": "By Member %s" % uuid.uuid4().hex[:6], "color": "#000",
        "group": "unstarted"})
    assert resp.status_code == 200, resp.text[:300]
    resp = i13["guest_client"].post(base, json={
        "name": "By Guest %s" % uuid.uuid4().hex[:6], "color": "#000",
        "group": "unstarted"})
    assert resp.status_code == 403
    assert resp.json() == FORBIDDEN


# ---------------------------------------------------------------------------
# state.update / state.delete
# ---------------------------------------------------------------------------


def test_state_update_matrix_quirks_and_delete(i13, world, db):
    ws = i13["ws"]
    project = i13["project"]
    base = _states_url(ws, project)
    states = _states_list(i13["admin"], ws, project)
    target = next(s for s in states if s["name"] == "Backlog")

    # PATCH success: 200 read shape; valid `order` echoed last, not stored.
    resp = i13["admin"].patch(f"{base}{target['id']}/", json={
        "color": "#101010", "description": "patched"})
    assert resp.status_code == 200, resp.text[:300]
    assert_keys(resp.json(), STATE_KEYS, "state-patch")
    assert resp.json()["color"] == "#101010"

    resp = i13["admin"].patch(f"{base}{target['id']}/", json={"order": 7})
    assert resp.status_code == 200, resp.text[:300]
    body = resp.json()
    assert list(body.keys())[-1] == "order"
    assert body["order"] == 7
    with db.cursor(row_factory=dict_row) as cur:
        cur.execute("SELECT color FROM states WHERE id=%s", (target["id"],))
        assert cur.fetchone()["color"] == "#101010"

    # Duplicate name / triage group errors.
    resp = i13["admin"].patch(f"{base}{target['id']}/", json={"name": "Done"})
    assert resp.status_code == 400
    assert resp.json() == STATE_DUP_NAME
    resp = i13["admin"].patch(f"{base}{target['id']}/", json={"group": "triage"})
    assert resp.status_code == 400
    assert resp.json() == STATE_TRIAGE_REJECTED

    # Missing state 404 object miss.
    resp = i13["admin"].patch(f"{base}{uuid.uuid4()}/", json={"color": "#000"})
    assert resp.status_code == 404
    assert resp.json() == OBJECT_NOT_FOUND

    # Permission matrix: member allowed while members_can_edit_states is
    # on, blocked inline once it is off; project guest and outsider 403 at
    # the gate; anon 401.
    _set_member_state_edit(db, project["id"], False)
    resp = i13["member_client"].patch(f"{base}{target['id']}/", json={"color": "#000"})
    assert resp.status_code == 403
    assert resp.json() == MEMBERS_BLOCKED
    _set_member_state_edit(db, project["id"], True)
    resp = i13["member_client"].patch(f"{base}{target['id']}/", json={"color": "#000"})
    assert resp.status_code == 200, resp.text[:300]
    resp = i13["guest_client"].patch(f"{base}{target['id']}/", json={"color": "#000"})
    assert resp.status_code == 403
    assert resp.json() == FORBIDDEN
    resp = i13["stranger_client"].patch(f"{base}{target['id']}/", json={"color": "#000"})
    assert resp.status_code == 403
    assert resp.json() == FORBIDDEN
    with _anon(world) as anon:
        resp = anon.patch(f"{base}{target['id']}/", json={"color": "#000"})
    assert resp.status_code == 401
    assert resp.json() == ANON

    # DELETE permission matrix: guest and outsider refuse at the gate;
    # a member is blocked inline only while the flag is off.
    resp = i13["guest_client"].delete(f"{base}{target['id']}/")
    assert resp.status_code == 403
    assert resp.json() == FORBIDDEN
    resp = i13["stranger_client"].delete(f"{base}{target['id']}/")
    assert resp.status_code == 403
    assert resp.json() == FORBIDDEN
    _set_member_state_edit(db, project["id"], False)
    blocked = _seed.state(world.conn, project["id"], ws["id"], name="I13 BlockedDel")
    resp = i13["member_client"].delete(f"{base}{blocked['id']}/")
    assert resp.status_code == 403
    assert resp.json() == MEMBERS_BLOCKED
    _set_member_state_edit(db, project["id"], True)

    # Default state cannot be deleted.
    default = next(s for s in states if s["default"])
    resp = i13["admin"].delete(f"{base}{default['id']}/")
    assert resp.status_code == 400
    assert resp.json() == STATE_DEFAULT_DELETE

    # Non-empty state cannot be deleted: attach a live issue.
    extra = _seed.state(world.conn, project["id"], ws["id"], name="I13 Occupied")
    with db.cursor() as cur:
        cur.execute(
            'INSERT INTO issues (id, name, description_json, priority, sequence_id,'
            ' project_id, workspace_id, description_html, sort_order, is_draft,'
            ' git_work_branch, workpad, complexity_score, state_id,'
            ' created_at, updated_at)'
            ' VALUES (%s, %s, %s, %s, %s, %s, %s, %s, %s, %s, %s, %s, %s, %s,'
            ' now(), now())',
            (str(uuid.uuid4()), "Blocking", "{}", "none", 1,
             str(project["id"]), str(ws["id"]), "", 0.0, False, "", "", 0,
             str(extra["id"])))
    db.commit()
    resp = i13["admin"].delete(f"{base}{extra['id']}/")
    assert resp.status_code == 400
    assert resp.json() == STATE_NONEMPTY_DELETE

    # Triage state and hidden state are outside the destroy lookup -> 404.
    with db.cursor(row_factory=dict_row) as cur:
        cur.execute(
            "SELECT id FROM states WHERE project_id=%s AND \"group\"='triage'"
            " AND deleted_at IS NULL LIMIT 1", (project["id"],))
        triage_id = str(cur.fetchone()["id"])
    resp = i13["admin"].delete(f"{base}{triage_id}/")
    assert resp.status_code == 404
    assert resp.json() == OBJECT_NOT_FOUND

    # Empty non-default state deletes 204 with a soft-delete tombstone.
    empty = _seed.state(world.conn, project["id"], ws["id"], name="I13 Empty")
    resp = i13["admin"].delete(f"{base}{empty['id']}/")
    assert resp.status_code == 204, resp.text[:300]
    with db.cursor(row_factory=dict_row) as cur:
        cur.execute("SELECT deleted_at FROM states WHERE id=%s", (str(empty["id"]),))
        assert cur.fetchone()["deleted_at"] is not None

    # members_can_edit_states opens PATCH/DELETE for project members only.
    _enable_member_state_edit(db, project["id"])
    yet = _seed.state(world.conn, project["id"], ws["id"], name="I13 MemberDel")
    resp = i13["member_client"].delete(f"{base}{yet['id']}/")
    assert resp.status_code == 204, resp.text[:300]
    resp = i13["guest_client"].delete(f"{base}{yet['id']}/")
    assert resp.status_code == 403
    assert resp.json() == FORBIDDEN


# ---------------------------------------------------------------------------
# project_member.list / get / add
# ---------------------------------------------------------------------------


def test_member_list_scope_and_shape(i13, world):
    ws = i13["ws"]
    project = i13["project"]
    url = f"{_projects_base(ws)}/{project['id']}/members/"

    body = i13["admin"].get(url).json()
    assert isinstance(body, list)
    assert {row["member"] for row in body} == {
        str(i13["owner"]["id"]), str(i13["member"]["id"]), str(i13["guest"]["id"])}
    for row in body:
        assert_keys(row, MEMBER_ROLE_KEYS, "member-list")
    by_member = {row["member"]: row for row in body}
    assert by_member[str(i13["owner"]["id"])]["role"] == 20
    assert by_member[str(i13["member"]["id"])]["role"] == 15
    assert by_member[str(i13["guest"]["id"])]["role"] == 5

    # Project member and project guest both pass the ADMIN_MEMBER_GUEST gate.
    assert i13["member_client"].get(url).status_code == 200
    assert i13["guest_client"].get(url).status_code == 200

    # Workspace member/guest without a project row refuse at the gate.
    for client in (i13["plain_client"], i13["wguest_client"]):
        resp = client.get(url)
        assert resp.status_code == 403
        assert resp.json() == FORBIDDEN
    # Workspace admin with no project row is denied at the project gate.
    resp = i13["wsadmin_client"].get(url)
    assert resp.status_code == 403
    assert resp.json() == FORBIDDEN

    # Archived project: list has no archived filter and still returns rows.
    assert i13["admin"].post(
        f"{_projects_base(ws)}/{project['id']}/archive/").status_code == 200
    resp = i13["admin"].get(url)
    assert resp.status_code == 200
    assert len(resp.json()) == 3
    assert i13["admin"].delete(
        f"{_projects_base(ws)}/{project['id']}/archive/").status_code == 204

    # Outsider / anon / cross-tenant.
    resp = i13["stranger_client"].get(url)
    assert resp.status_code == 403
    assert resp.json() == FORBIDDEN
    with _anon(world) as anon:
        resp = anon.get(url)
    assert resp.status_code == 401
    assert resp.json() == ANON
    resp = i13["admin"].get(
        f"{_projects_base(i13['stranger_ws'])}/{project['id']}/members/")
    assert resp.status_code == 403
    assert resp.json() == FORBIDDEN


def test_member_list_read_probe(i13, world, db):
    stats = _StatsDb(db)
    if not dbstats.available(stats):
        pytest.skip("pg_stat_statements not preloaded: statement counting impossible")
    url = f"{_projects_base(i13['ws'])}/{i13['project']['id']}/members/"
    _, queries, median_ms, samples = _measure(i13["admin"], url, stats)
    print(
        f"PILOT_MEASURE web_project_member_list queries={queries} "
        f"median_ms={median_ms:.1f} samples={samples}"
    )
    assert queries > 0
    assert queries <= 200, queries
    assert median_ms <= 5000.0, median_ms


def test_member_get_scope_and_shapes(i13, world, db):
    ws = i13["ws"]
    project = i13["project"]
    url = f"{_projects_base(ws)}/{project['id']}/members/"
    owner_pk = _member_pk(db, project["id"], i13["owner"]["id"])
    member_pk = _member_pk(db, project["id"], i13["member"]["id"])
    guest_pk = _member_pk(db, project["id"], i13["guest"]["id"])

    # Admin and member requesters receive the full admin serializer shape.
    for client in (i13["admin"], i13["member_client"]):
        resp = client.get(f"{url}{owner_pk}/")
        assert resp.status_code == 200, resp.text[:300]
        assert_keys(resp.json(), MEMBER_ADMIN_KEYS, "member-get-admin")
    # A guest requester receives the role-fields shape.
    resp = i13["guest_client"].get(f"{url}{owner_pk}/")
    assert resp.status_code == 200, resp.text[:300]
    assert_keys(resp.json(), MEMBER_ROLE_KEYS, "member-get-guest")

    # Non-member workspace admin is denied at the project gate.
    resp = i13["wsadmin_client"].get(f"{url}{owner_pk}/")
    assert resp.status_code == 403
    assert resp.json() == FORBIDDEN
    # Plain member / ws guest / outsider refuse at the gate.
    for client in (i13["plain_client"], i13["wguest_client"],
                   i13["stranger_client"]):
        resp = client.get(f"{url}{owner_pk}/")
        assert resp.status_code == 403
        assert resp.json() == FORBIDDEN
    with _anon(world) as anon:
        resp = anon.get(f"{url}{owner_pk}/")
    assert resp.status_code == 401
    assert resp.json() == ANON

    # Missing / inactive / other-project member rows 404 with the explicit
    # member-not-found body.
    resp = i13["admin"].get(f"{url}{uuid.uuid4()}/")
    assert resp.status_code == 404
    assert resp.json() == MEMBER_NOT_FOUND
    other_pk = _member_pk(db, i13["readable"]["id"], i13["owner"]["id"])
    resp = i13["admin"].get(f"{url}{other_pk}/")
    assert resp.status_code == 404
    assert resp.json() == MEMBER_NOT_FOUND
    assert i13["admin"].delete(f"{url}{guest_pk}/").status_code == 204
    resp = i13["admin"].get(f"{url}{guest_pk}/")
    assert resp.status_code == 404
    assert resp.json() == MEMBER_NOT_FOUND
    # Sanity: the surviving member row still reads.
    assert i13["admin"].get(f"{url}{member_pk}/").status_code == 200

    stats = _StatsDb(db)
    if not dbstats.available(stats):
        pytest.skip("pg_stat_statements not preloaded: statement counting impossible")
    _, queries, median_ms, samples = _measure(
        i13["admin"], f"{url}{member_pk}/", stats)
    print(
        f"PILOT_MEASURE web_project_member_get queries={queries} "
        f"median_ms={median_ms:.1f} samples={samples}"
    )
    assert queries > 0
    assert queries <= 200, queries
    assert median_ms <= 5000.0, median_ms


def test_member_add_matrix_validation_and_effects(i13, world, db):
    ws = i13["ws"]
    project = i13["project"]
    url = f"{_projects_base(ws)}/{project['id']}/members/"

    # Empty / missing members list.
    for payload in ({}, {"members": []}):
        resp = i13["admin"].post(url, json=payload)
        assert resp.status_code == 400, resp.text[:300]
        assert resp.json() == {"error": "At least one member is required"}

    # Permission matrix: member/guest refuse at the project-ADMIN gate;
    # outsider 403; anon 401.
    for client in (i13["member_client"], i13["guest_client"],
                   i13["plain_client"], i13["stranger_client"]):
        resp = client.post(url, json={"members": [
            {"member_id": str(i13["plain"]["id"]), "role": 15}]})
        assert resp.status_code == 403, resp.text[:300]
        assert resp.json() == FORBIDDEN
    with _anon(world) as anon:
        resp = anon.post(url, json={"members": []})
    assert resp.status_code == 401
    assert resp.json() == ANON

    # Workspace-role guards: a workspace guest cannot take a project role
    # above GUEST; a workspace admin cannot be lowered below ADMIN.
    resp = i13["admin"].post(url, json={"members": [
        {"member_id": str(i13["wguest"]["id"]), "role": 15}]})
    assert resp.status_code == 400, resp.text[:300]
    assert resp.json() == {
        "error": "You cannot add a user with role higher than the workspace role"}
    resp = i13["admin"].post(url, json={"members": [
        {"member_id": str(i13["wsadmin"]["id"]), "role": 15}]})
    assert resp.status_code == 400, resp.text[:300]
    assert resp.json() == {
        "error": "You cannot add a user with role lower than the workspace role"}
    # Target without an active workspace row -> 404 object miss.
    outsider = world.user("i13outsider")
    resp = i13["admin"].post(url, json={"members": [
        {"member_id": str(outsider["id"]), "role": 5}]})
    assert resp.status_code == 404, resp.text[:300]
    assert resp.json() == OBJECT_NOT_FOUND

    # PB-0576: the backfilled property row takes the member's workspace
    # live-minimum sort_order minus 10000, defaulting to 65535.
    with db.cursor(row_factory=dict_row) as cur:
        cur.execute(
            "SELECT MIN(pup.sort_order) AS min_sort FROM project_user_properties pup"
            " JOIN workspaces w ON w.id = pup.workspace_id"
            " WHERE w.slug = %s AND pup.user_id = %s"
            " AND pup.deleted_at IS NULL",
            (ws["slug"], str(i13["plain"]["id"])))
        prior_min = cur.fetchone()["min_sort"]
    expected_sort = 65535 if prior_min is None else int(prior_min) - 10000

    # Success: 201 bare array of role rows, membership + property rows.
    resp = i13["admin"].post(url, json={"members": [
        {"member_id": str(i13["plain"]["id"]), "role": 15}]})
    assert resp.status_code == 201, resp.text[:400]
    body = resp.json()
    assert isinstance(body, list) and len(body) == 1
    assert_keys(body[0], MEMBER_ROLE_KEYS, "member-add")
    assert body[0]["member"] == str(i13["plain"]["id"])
    assert body[0]["role"] == 15
    with db.cursor(row_factory=dict_row) as cur:
        cur.execute(
            "SELECT sort_order FROM project_user_properties"
            " WHERE project_id=%s AND user_id=%s",
            (project["id"], str(i13["plain"]["id"])))
        prop_rows = cur.fetchall()
    assert len(prop_rows) == 1
    assert int(prop_rows[0]["sort_order"]) == expected_sort

    # Removing then re-adding reactivates the same row.
    assert i13["admin"].delete(f"{url}{body[0]['id']}/").status_code == 204
    resp = i13["admin"].post(url, json={"members": [
        {"member_id": str(i13["plain"]["id"]), "role": 5}]})
    assert resp.status_code == 201, resp.text[:400]
    assert resp.json()[0]["role"] == 5
    with db.cursor(row_factory=dict_row) as cur:
        cur.execute(
            "SELECT is_active FROM project_members WHERE id=%s", (body[0]["id"],))
        assert cur.fetchone()["is_active"] is True


# ---------------------------------------------------------------------------
# project_member.update / project_member.remove
# ---------------------------------------------------------------------------


def test_member_update_matrix_and_guards(i13, world, db):
    ws = i13["ws"]
    project = i13["project"]
    url = f"{_projects_base(ws)}/{project['id']}/members/"
    owner_pk = _member_pk(db, project["id"], i13["owner"]["id"])
    member_pk = _member_pk(db, project["id"], i13["member"]["id"])

    # Project admin changes a lower member's role and comment.
    resp = i13["admin"].patch(f"{url}{member_pk}/", json={"role": 5})
    assert resp.status_code == 200, resp.text[:300]
    assert_keys(resp.json(), MEMBER_ADMIN_KEYS, "member-patch")
    assert resp.json()["role"] == 5
    resp = i13["admin"].patch(f"{url}{member_pk}/", json={"comment": "i13 note"})
    assert resp.status_code == 200, resp.text[:300]
    assert resp.json()["comment"] == "i13 note"
    with db.cursor(row_factory=dict_row) as cur:
        cur.execute(
            "SELECT role, comment FROM project_members WHERE id=%s", (member_pk,))
        row = cur.fetchone()
    assert row["role"] == 5
    assert row["comment"] == "i13 note"
    # Restore member to role 15 for the remaining guards.
    assert i13["admin"].patch(f"{url}{member_pk}/", json={"role": 15}).status_code == 200

    # Non-admin editors / guests / outsiders refuse; anon 401.
    for client in (i13["member_client"], i13["guest_client"]):
        resp = client.patch(f"{url}{owner_pk}/", json={"comment": "nope"})
        assert resp.status_code == 403, resp.text[:300]
        assert resp.json() == NOT_MEMBER_EDITOR
    for client in (i13["plain_client"], i13["stranger_client"]):
        resp = client.patch(f"{url}{owner_pk}/", json={"comment": "nope"})
        assert resp.status_code == 403
        assert resp.json() == FORBIDDEN
    with _anon(world) as anon:
        resp = anon.patch(f"{url}{owner_pk}/", json={"comment": "nope"})
    assert resp.status_code == 401
    assert resp.json() == ANON

    # Workspace admin with no project row is denied at the project gate.
    resp = i13["wsadmin_client"].patch(f"{url}{member_pk}/", json={"role": 5})
    assert resp.status_code == 403
    assert resp.json() == FORBIDDEN

    # Self role / workspace-admin target / equal-target / assign-too-high /
    # guest-cap / own-status guards (all pinned in test_member_role.py; kept
    # here as the I-13 operation contract surface).
    # A project member who is not a workspace admin cannot change the
    # workspace admin's role (the target guard comes before the requester
    # role check).
    resp = i13["member_client"].patch(f"{url}{owner_pk}/", json={"role": 20})
    assert resp.status_code == 403
    assert resp.json() == WS_ADMIN_TARGET

    # A workspace admin may demote another project admin (no equal/higher
    # guard applies to workspace admins).
    second = world.user("i13admin2")
    world.ws_member(ws, second, 15)
    second_pk = str(_seed.project_member(
        world.conn, project["id"], ws["id"], second["id"], role=20)["id"])
    resp = i13["admin"].patch(f"{url}{second_pk}/", json={"role": 5})
    assert resp.status_code == 200, resp.text[:300]
    assert resp.json()["role"] == 5
    assert i13["admin"].patch(
        f"{url}{second_pk}/", json={"role": 20}).status_code == 200

    # A project admin who is not a workspace admin is bound by the
    # equal/higher target guard and the assign guard, and by the self-role
    # 400.
    padmin = world.user("i13padmin")
    world.ws_member(ws, padmin, 15)
    padmin_pk = str(_seed.project_member(
        world.conn, project["id"], ws["id"], padmin["id"], role=20)["id"])
    padmin_client = world.client(padmin)
    resp = padmin_client.patch(f"{url}{second_pk}/", json={"role": 5})
    assert resp.status_code == 403
    assert resp.json() == TARGET_TOO_HIGH
    resp = padmin_client.patch(f"{url}{member_pk}/", json={"role": 20})
    assert resp.status_code == 403
    assert resp.json() == ASSIGN_TOO_HIGH
    resp = padmin_client.patch(f"{url}{padmin_pk}/", json={"role": 5})
    assert resp.status_code == 400
    assert resp.json() == SELF_ROLE
    # A member-only requester cannot change anyone's role either.
    resp = i13["member_client"].patch(
        f"{url}{_member_pk(db, project['id'], i13['guest']['id'])}/",
        json={"role": 15})
    assert resp.status_code == 403
    assert resp.json() == NOT_ADMIN_ROLE

    # Own-status guard applies even to workspace admins, while the
    # workspace-admin self-role change is allowed.
    own_pk = _member_pk(db, project["id"], i13["owner"]["id"])
    resp = i13["admin"].patch(f"{url}{own_pk}/", json={"is_active": False})
    assert resp.status_code == 400
    assert resp.json() == OWN_STATUS

    # Guest target cannot be raised above GUEST.
    guest_pk = _member_pk(db, project["id"], i13["guest"]["id"])
    resp = i13["admin"].patch(f"{url}{guest_pk}/", json={"role": 15})
    assert resp.status_code == 400
    assert resp.json() == GUEST_CAP

    # Workspace admin target protected from project admins.
    resp = i13["admin"].patch(f"{url}{second_pk}/", json={"comment": "ok"})
    assert resp.status_code == 200
    ws_admin_second = world.user("i13wsadmin2")
    world.ws_member(ws, ws_admin_second, 20)
    ws_admin_second_pk = str(_seed.project_member(
        world.conn, project["id"], ws["id"], ws_admin_second["id"], role=15)["id"])
    resp = i13["admin"].patch(f"{url}{ws_admin_second_pk}/", json={"role": 5})
    assert resp.status_code == 403
    assert resp.json() == WS_ADMIN_TARGET

    # Non-dict body from an admin reaches the serializer 400.
    resp = i13["admin"].patch(f"{url}{member_pk}/", json=["comment"])
    assert resp.status_code == 400
    assert resp.json() == {
        "non_field_errors": [
            "Invalid data. Expected a dictionary, but got list."
        ]
    }

    # Missing target row -> 404 object miss.
    resp = i13["admin"].patch(f"{url}{uuid.uuid4()}/", json={"role": 5})
    assert resp.status_code == 404
    assert resp.json() == OBJECT_NOT_FOUND


def test_member_remove_matrix_and_guards(i13, world, db):
    ws = i13["ws"]
    project = i13["project"]
    url = f"{_projects_base(ws)}/{project['id']}/members/"

    # Permission gating: member/guest/plain refuse at the project-ADMIN
    # gate; outsider 403; anon 401.
    for client in (i13["member_client"], i13["guest_client"],
                   i13["plain_client"], i13["stranger_client"]):
        resp = client.delete(f"{url}{_member_pk(db, project['id'], i13['guest']['id'])}/")
        assert resp.status_code == 403, resp.text[:300]
        assert resp.json() == FORBIDDEN
    with _anon(world) as anon:
        resp = anon.delete(f"{url}{_member_pk(db, project['id'], i13['guest']['id'])}/")
    assert resp.status_code == 401
    assert resp.json() == ANON

    # Workspace admin with no project row is denied at the project gate.
    guest_pk = _member_pk(db, project["id"], i13["guest"]["id"])
    resp = i13["wsadmin_client"].delete(f"{url}{guest_pk}/")
    assert resp.status_code == 403
    assert resp.json() == FORBIDDEN

    # Self removal refuses 400 with the leave-workspace message.
    own_pk = _member_pk(db, project["id"], i13["owner"]["id"])
    resp = i13["admin"].delete(f"{url}{own_pk}/")
    assert resp.status_code == 400
    assert resp.json() == SELF_REMOVE

    # A requester with a lower project role cannot remove a higher one:
    # workspace admin (ws role 20) with project role 15 vs a project ADMIN.
    low_ws_admin = world.user("i13lowwa")
    world.ws_member(ws, low_ws_admin, 20)
    _seed.project_member(
        world.conn, project["id"], ws["id"], low_ws_admin["id"], role=15)
    low_client = world.client(low_ws_admin)
    high_target = world.user("i13hightarget")
    world.ws_member(ws, high_target, 15)
    high_pk = str(_seed.project_member(
        world.conn, project["id"], ws["id"], high_target["id"], role=20)["id"])
    resp = low_client.delete(f"{url}{high_pk}/")
    assert resp.status_code == 400
    assert resp.json() == HIGHER_REMOVE

    # Missing target / already inactive target -> 404 object miss.
    resp = i13["admin"].delete(f"{url}{uuid.uuid4()}/")
    assert resp.status_code == 404
    assert resp.json() == OBJECT_NOT_FOUND

    # Success: 204, row kept with is_active=false.
    resp = i13["admin"].delete(f"{url}{guest_pk}/")
    assert resp.status_code == 204, resp.text[:300]
    with db.cursor(row_factory=dict_row) as cur:
        cur.execute(
            "SELECT is_active, deleted_at FROM project_members WHERE id=%s",
            (guest_pk,))
        row = cur.fetchone()
    assert row["is_active"] is False
    assert row["deleted_at"] is None
    resp = i13["admin"].delete(f"{url}{guest_pk}/")
    assert resp.status_code == 404
    assert resp.json() == OBJECT_NOT_FOUND


# ---------------------------------------------------------------------------
# Concurrent guards
# ---------------------------------------------------------------------------


def _concurrently(calls):
    """Run (label, fn) callables on threads released together."""
    barrier = threading.Barrier(len(calls))
    results = {}

    def runner(label, fn):
        barrier.wait(timeout=10)
        results[label] = fn()

    threads = [threading.Thread(target=runner, args=item) for item in calls]
    for thread in threads:
        thread.start()
    for thread in threads:
        thread.join(timeout=20)
    assert not any(t.is_alive() for t in threads), "concurrent call hung"
    return results


def test_concurrent_state_create_same_name_one_wins(i13, world):
    ws = i13["ws"]
    project = i13["project"]
    url = _states_url(ws, project)
    name = "Race State %s" % uuid.uuid4().hex[:8]

    def post(client):
        return client.post(url, json={
            "name": name, "color": "#111111", "group": "unstarted"})

    results = _concurrently([
        ("a", lambda: post(i13["admin"])),
        ("b", lambda: post(i13["admin"])),
    ])
    statuses = sorted(r.status_code for r in results.values())
    assert statuses == [200, 400], {
        k: (v.status_code, v.text[:200]) for k, v in results.items()}
    loser = next(r for r in results.values() if r.status_code == 400)
    assert loser.json() == STATE_DUP_NAME
    with world.conn.cursor() as cur:
        cur.execute(
            'SELECT COUNT(*) FROM states WHERE project_id=%s AND name=%s'
            ' AND deleted_at IS NULL', (project["id"], name))
        assert cur.fetchone()[0] == 1


def test_concurrent_member_add_same_member_one_wins(i13, world):
    ws = i13["ws"]
    project = i13["project"]
    url = f"{_projects_base(ws)}/{project['id']}/members/"
    newcomer = world.user("i13race")
    world.ws_member(ws, newcomer, 15)

    def post(client):
        return client.post(url, json={"members": [
            {"member_id": str(newcomer["id"]), "role": 15}]})

    results = _concurrently([
        ("a", lambda: post(i13["admin"])),
        ("b", lambda: post(i13["admin"])),
    ])
    # bulk_add skips conflicting rows: both requests answer 201 with the
    # same single surviving membership row.
    statuses = sorted(r.status_code for r in results.values())
    assert statuses == [201, 201], {
        k: (v.status_code, v.text[:200]) for k, v in results.items()}
    ids = {r.json()[0]["id"] for r in results.values()}
    assert len(ids) == 1
    with world.conn.cursor() as cur:
        cur.execute(
            "SELECT COUNT(*) FROM project_members WHERE project_id=%s"
            " AND member_id=%s AND deleted_at IS NULL",
            (project["id"], str(newcomer["id"])))
        assert cur.fetchone()[0] == 1

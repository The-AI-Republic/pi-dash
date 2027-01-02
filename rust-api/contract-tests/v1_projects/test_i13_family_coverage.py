"""Contract tests: I-13 family coverage for the api-v1 project, state,
project member, workspace member and workspace invitation actions.

Pins today's behaviour (permission outcomes, response shapes, error bodies
and precedence, tenant/guest read scope, partial-commit quirks, concurrent
guards) on the Rust backend ahead of moving these actions onto shared typed
operations. Every assertion here is the current behaviour of the moved
boundaries on both frontends; no production code rides in this PR.
"""

import statistics
import sys
import threading
import time
import uuid as _uuid
from pathlib import Path

import psycopg
from psycopg.rows import dict_row

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

from _harness import db, dbstats, http  # noqa: E402
from _harness.settings import database_url  # noqa: E402

KEY = "projects"
STATES_KEY = "states"
MEMBERS_KEY = "members"
INVITES_KEY = "invites"

PAGE_KEYS = {
    "count", "extra_stats", "grouped_by", "next_cursor", "next_page_results",
    "prev_cursor", "prev_page_results", "results", "sub_grouped_by",
    "total_count", "total_pages", "total_results",
}
USER_KEYS = {"avatar", "avatar_url", "display_name", "email", "first_name", "id", "last_name"}
INVITE_KEYS = {"id", "email", "role", "created_at", "updated_at", "responded_at", "accepted"}
STATE_ITEM_KEYS = {
    "id", "name", "color", "group", "sequence", "default", "project",
    "workspace", "created_at", "updated_at", "is_triage",
}

UNAUTH = {"detail": "Authentication credentials were not provided."}
CLASS_DENIAL = {"detail": "You do not have permission to perform this action."}
NOT_FOUND = {"error": "The requested resource does not exist."}
PROJECT_NOT_FOUND = {"detail": "Project not found"}
PROJECT_DOES_NOT_EXIST = {"error": "Project does not exist"}
INVITE_NOT_FOUND = {"error": "The required object does not exist."}
INVALID_DETAIL = {"error": "Please provide valid detail"}
INVALID_PAYLOAD = {"error": "The payload is not valid"}
SERVER_ERROR = {"error": "Something went wrong please try again later"}
EMAIL_REQUIRED = {"email": ["This field is required."]}
WS_ADMIN_TARGET = {"error": "You cannot update the role of a workspace admin"}
SELF_ROLE = {"error": "You cannot update your own role"}
ASSIGN_GUARD = {"error": "You cannot assign a role equal to or higher than your own"}
EQUAL_TARGET = {"error": "You cannot update the role of a member with a role equal to or higher than your own"}
GUEST_CAP = {"error": "You cannot add a user with role higher than the workspace role"}
STATE_DUP_CREATE = "State with the same name already exists in the project"
STATE_DUP_EXT = "State with the same external id and external source already exists"


class _StatsDb:
    """Minimal dict-row dbstats adapter (autocommit connection per call)."""

    def __init__(self, conninfo=None):
        self._conninfo = conninfo or database_url()

    def _conn(self):
        return psycopg.connect(self._conninfo, autocommit=True, row_factory=dict_row)

    def execute(self, sql):
        with self._conn() as conn:
            conn.execute(sql)

    def fetchone(self, sql):
        with self._conn() as conn:
            return conn.execute(sql).fetchone()

    def fetchall(self, sql):
        with self._conn() as conn:
            return conn.execute(sql).fetchall()


def _measure(api_key, url, stats, *, params=None, runs=5):
    """PILOT_MEASURE probe: 2 warmups then `runs` timed requests."""
    with http.client(api_key) as client:
        for _ in range(2):
            r = client.get(url, params=params)
            assert r.status_code == 200, r.text[:400]
        counts, times = [], []
        last = None
        for _ in range(runs):
            before = dbstats.snapshot(stats)
            started = time.perf_counter()
            last = client.get(url, params=params)
            times.append((time.perf_counter() - started) * 1000.0)
            counts.append(sum(dbstats.delta(stats, before).values()))
            assert last.status_code == 200, last.text[:400]
    counts.sort()
    times.sort()
    return (
        last,
        counts[len(counts) // 2],
        statistics.median(times),
        counts,
    )


def _ws_base(ws):
    return f"/api/v1/workspaces/{ws['slug']}"


def _projects_base(ws):
    return f"{_ws_base(ws)}/projects"


def _project_url(ws, pid):
    return f"{_projects_base(ws)}/{pid}/"


def _states_url(ws, pid, suffix=""):
    return f"{_project_url(ws, pid)}states/{suffix}"


def _members_url(ws, pid, suffix=""):
    return f"{_project_url(ws, pid)}members/{suffix}"


def _pm_alias_url(ws, pid, suffix=""):
    return f"{_project_url(ws, pid)}project-members/{suffix}"


def _invites_url(ws, suffix=""):
    return f"{_ws_base(ws)}/invitations/{suffix}"


def _fresh_ws(seed, conn, extra=()):
    """Isolated workspace owned by `seed["owner"]`; `extra` = [(user, role)]."""
    tag = db.new_tag()
    ws = db.create_workspace(conn, tag + "w", seed["owner"]["id"])
    db.add_workspace_member(conn, ws["id"], seed["owner"]["id"], db.ADMIN)
    for user, role in extra:
        db.add_workspace_member(conn, ws["id"], user["id"], role)
    return ws


def _new_project(seed, ws, label="P", *, api_key=None):
    tag = db.new_tag()
    ident = f"I{tag.upper()}"[:12]
    body = http.post(
        api_key or seed["keys"][KEY],
        _projects_base(ws) + "/",
        json={"name": f"I13 {label} {tag}", "identifier": ident},
        expect=201,
    ).json()
    return body


def _fresh_user(seed, conn, ws, role=db.MEMBER, suffix="u"):
    tag = db.new_tag()
    user = db.create_user(conn, tag + suffix, first_name="I13User")
    db.add_workspace_member(conn, ws["id"], user["id"], role)
    key = db.create_api_token(conn, user["id"], tag + suffix)["token"]
    return user, key


def _new_state(seed, ws, pid, name=None, **extra):
    tag = db.new_tag()
    payload = {
        "name": name or f"I13 State {tag}",
        "color": "#00ff00",
        "group": "backlog",
    }
    payload.update(extra)
    return http.post(seed["keys"][STATES_KEY], _states_url(ws, pid), json=payload, expect=200).json()


def _set_flag(seed, ws, pid, flag, value):
    return http.patch(
        seed["keys"][KEY], _project_url(ws, pid), json={flag: value}, expect=200
    ).json()


def _project_states(conn, pid):
    with conn.cursor() as cur:
        cur.execute(
            "SELECT id, name, \"group\", \"default\", is_triage, is_hidden,"
            " sequence, deleted_at FROM states WHERE project_id = %s"
            " ORDER BY sequence",
            (pid,),
        )
        return [
            {
                "id": str(r[0]), "name": r[1], "group": r[2], "default": r[3],
                "is_triage": r[4], "is_hidden": r[5], "sequence": r[6],
                "deleted_at": r[7],
            }
            for r in cur.fetchall()
        ]


def _pm_pk(conn, pid, uid):
    return str(db.fetch_one(
        conn,
        "SELECT id FROM project_members WHERE project_id = %s AND member_id = %s"
        " AND is_active = true AND deleted_at IS NULL ORDER BY created_at DESC LIMIT 1",
        (pid, uid),
    )["id"])


# ---------------------------------------------------------------------------
# project.list
# ---------------------------------------------------------------------------


def test_project_list_scope_guest_isolation_and_probe(seed, conn):
    ws = _fresh_ws(seed, conn, extra=[(seed["member"], db.MEMBER)])
    # Two readable projects for the workspace member (own membership + public)
    # and one unreadable secret project with no membership rows.
    public = _new_project(seed, ws, "Public")
    mine = _new_project(seed, ws, "Mine")
    db.add_project_member(conn, ws["id"], mine["id"], seed["member"]["id"], db.MEMBER)
    secret = db.create_project(conn, ws["id"], db.new_tag() + "s",
                               created_by_id=seed["owner"]["id"])
    _, guest_key = _fresh_user(seed, conn, ws, db.MEMBER, "wg")

    # Owner (ws admin): the membership-or-public head filter also hides the
    # secret project from workspace admins without a project row.
    body = http.get(seed["keys"][KEY], _projects_base(ws) + "/").json()
    assert set(body.keys()) == PAGE_KEYS
    by_id = {p["id"]: p for p in body["results"]}
    assert public["id"] in by_id and mine["id"] in by_id
    assert secret["id"] not in by_id
    assert by_id[public["id"]]["is_member"] is True
    assert by_id[public["id"]]["member_role"] == db.ADMIN
    assert by_id[public["id"]]["total_members"] >= 1

    # Member (ws MEMBER 15): sees the public project (not a member) and the
    # project with own active membership, never the secret one.
    body = http.get(seed["keys"]["member_self"], _projects_base(ws) + "/").json()
    by_id = {p["id"]: p for p in body["results"]}
    assert set(by_id) == {public["id"], mine["id"]}
    assert by_id[public["id"]]["is_member"] is False
    assert by_id[public["id"]]["member_role"] is None
    assert by_id[mine["id"]]["is_member"] is True
    assert by_id[mine["id"]]["member_role"] == db.MEMBER

    # Guest (ws MEMBER 15, no project rows): only public projects.
    body = http.get(guest_key, _projects_base(ws) + "/").json()
    assert {p["id"] for p in body["results"]} == {public["id"], mine["id"]}
    assert all(p["is_member"] is False for p in body["results"])

    # Pagination envelope.
    paged = http.get(seed["keys"][KEY], _projects_base(ws) + "/",
                     params={"per_page": "1"}).json()
    assert set(paged.keys()) == PAGE_KEYS
    assert len(paged["results"]) == 1
    assert paged["total_count"] == 2

    # Cross-tenant / outsider / anon.
    assert http.get(seed["keys"]["guest"], _projects_base(ws) + "/",
                    expect=403).json() == CLASS_DENIAL
    assert http.get(seed["keys"]["outsider"], _projects_base(ws) + "/",
                    expect=403).json() == CLASS_DENIAL
    assert http.get(seed["keys"]["owner_b"], _projects_base(ws) + "/",
                    expect=403).json() == CLASS_DENIAL
    assert http.get(None, _projects_base(ws) + "/", expect=401).json() == UNAUTH
    other = http.get(seed["keys"]["owner_b"],
                     _projects_base(seed["ws_b"]) + "/").json()
    assert [p["id"] for p in other["results"]] == [seed["project_b"]["id"]]

    # Read probe.
    stats = _StatsDb()
    if not dbstats.available(stats):
        print("PILOT_MEASURE v1_project_list queries=skipped median_ms=skipped")
        return
    _, queries, median_ms, _ = _measure(
        seed["keys"][KEY], _projects_base(ws) + "/", stats)
    print(f"PILOT_MEASURE v1_project_list queries={queries} median_ms={median_ms:.2f}")
    assert 0 < queries <= 200, f"project list query budget exceeded: {queries}"
    assert median_ms <= 5000.0, f"project list latency budget exceeded: {median_ms}"


# ---------------------------------------------------------------------------
# project.create
# ---------------------------------------------------------------------------


def test_project_create_validation_conflicts_permissions_and_pb2023(seed, conn):
    ws = _fresh_ws(seed, conn, extra=[(seed["guest"], db.MEMBER),
                                      (seed["member"], db.MEMBER)])
    # Field validation: both required.
    r = http.post(seed["keys"][KEY], _projects_base(ws) + "/",
                  json={"name": "I13 No Ident"}, expect=400)
    assert r.json() == {"identifier": ["This field is required."]}
    r = http.post(seed["keys"][KEY], _projects_base(ws) + "/",
                  json={"identifier": f"X{db.new_tag().upper()}"[:12]}, expect=400)
    assert r.json() == {"name": ["This field is required."]}

    # Permissions: ws member (15) may create (ProjectBase POST branch);
    # outsider / cross-tenant / anon denied.
    tag = db.new_tag()
    created = http.post(
        seed["keys"]["guest"], _projects_base(ws) + "/",
        json={"name": f"I13 GuestCreate {tag}", "identifier": f"G{tag.upper()}"[:12]},
        expect=201,
    ).json()
    assert created["network"] == db.NETWORK_PUBLIC
    assert created["name"] == f"I13 GuestCreate {tag}"
    assert created["is_member"] is True
    assert created["member_role"] == db.ADMIN
    assert http.post(seed["keys"]["outsider"], _projects_base(ws) + "/",
                     json={"name": "I13 Outsider", "identifier": "OUTS12345"},
                     expect=403).json() == CLASS_DENIAL
    assert http.post(seed["keys"]["owner_b"], _projects_base(ws) + "/",
                     json={"name": "I13 Foreign", "identifier": "FOR1234567"},
                     expect=403).json() == CLASS_DENIAL
    assert http.post(None, _projects_base(ws) + "/",
                     json={"name": "I13 Anon", "identifier": "ANON123456"},
                     expect=401).json() == UNAUTH

    # A normal create seeds 10 default states and one default pod.
    states = _project_states(conn, created["id"])
    assert [s["name"] for s in states] == [
        "Backlog", "Todo", "Paused", "In Progress", "In Review",
        "In Test", "AI Completed", "Done", "Cancelled", "Triage",
    ]
    assert all(s["deleted_at"] is None for s in states)
    assert http.get(seed["keys"]["guest"],
                    _states_url(ws, created["id"])).json()["total_count"] == 8
    pod = db.fetch_one(
        conn, "SELECT name, is_default FROM pod WHERE project_id = %s"
        " AND deleted_at IS NULL", (created["id"],))
    assert pod == {"name": f"{created['identifier']}_pod_1", "is_default": True}

    # Conflict shapes: API-created identifier hits the projects unique index
    # (name body); a seeded ProjectIdentifier row hits the pre-check.
    r = http.post(seed["keys"][KEY], _projects_base(ws) + "/",
                  json={"name": f"I13 DupName {tag}",
                        "identifier": f"H{tag.upper()}"[:12]}, expect=201)
    dup_name = r.json()
    r = http.post(seed["keys"][KEY], _projects_base(ws) + "/",
                  json={"name": dup_name["name"], "identifier": f"J{tag.upper()}"[:12]},
                  expect=409)
    assert r.json() == {"name": "The project name is already taken"}
    r = http.post(seed["keys"][KEY], _projects_base(ws) + "/",
                  json={"name": f"I13 DupIdent {tag}",
                        "identifier": created["identifier"]}, expect=409)
    assert r.json() == {"name": "The project name is already taken"}
    # Identifier uniqueness is workspace-scoped: another workspace's
    # identifier creates fine, a same-workspace ProjectIdentifier row hits
    # the pre-check body.
    http.post(seed["keys"][KEY], _projects_base(ws) + "/",
              json={"name": f"I13 CrossIdent {tag}",
                    "identifier": seed["project"]["identifier"]}, expect=201)
    seeded = db.create_project(conn, ws["id"], db.new_tag() + "si",
                               created_by_id=seed["owner"]["id"])
    r = http.post(seed["keys"][KEY], _projects_base(ws) + "/",
                  json={"name": f"I13 SeedIdent {tag}",
                        "identifier": seeded["identifier"]}, expect=409)
    assert r.json() == {"identifier": "The project identifier is already taken"}

    # PB-2023: a create naming any workspace member as project_lead answers
    # 400 after committing the project row, default pod and creator
    # membership, before the default states and the lead membership.
    lead_tag = db.new_tag()
    lead_ident = f"L{lead_tag.upper()}"[:12]
    r = http.post(
        seed["keys"][KEY], _projects_base(ws) + "/",
        json={"name": f"I13 Lead {lead_tag}", "identifier": lead_ident,
              "project_lead": seed["member"]["id"]},
        expect=400,
    )
    assert r.json() == INVALID_DETAIL
    proj = db.fetch_one(
        conn, "SELECT id, project_lead_id FROM projects WHERE identifier = %s"
        " AND workspace_id = %s AND deleted_at IS NULL",
        (lead_ident, ws["id"]))
    assert proj is not None
    assert str(proj["project_lead_id"]) == seed["member"]["id"]
    with conn.cursor() as cur:
        cur.execute("SELECT member_id, role FROM project_members WHERE project_id = %s",
                    (proj["id"],))
        assert [(str(m), r) for m, r in cur.fetchall()] == [(seed["owner"]["id"], db.ADMIN)]
    assert len(_project_states(conn, proj["id"])) == 0
    pod = db.fetch_one(conn, "SELECT name FROM pod WHERE project_id = %s"
                       " AND deleted_at IS NULL", (proj["id"],))
    assert pod["name"] == f"{lead_ident}_pod_1"


# ---------------------------------------------------------------------------
# project.get
# ---------------------------------------------------------------------------


def test_project_get_scope_guest_and_missing(seed, conn):
    ws = _fresh_ws(seed, conn, extra=[(seed["member"], db.MEMBER),
                                      (seed["guest"], db.MEMBER)])
    public = _new_project(seed, ws, "Public")
    member_project = _new_project(seed, ws, "Mine")
    db.add_project_member(conn, ws["id"], member_project["id"],
                          seed["member"]["id"], db.ADMIN)
    secret = db.create_project(conn, ws["id"], db.new_tag() + "s",
                               created_by_id=seed["owner"]["id"])
    guest_key = seed["keys"]["guest"]

    body = http.get(guest_key, _project_url(ws, public["id"])).json()
    assert body["id"] == public["id"]
    assert body["name"] == public["name"]
    assert body["identifier"] == public["identifier"]
    assert body["network"] == db.NETWORK_PUBLIC
    assert {"id", "name", "identifier", "network", "is_member",
            "member_role", "total_members"} <= set(body.keys())
    assert http.get(guest_key,
                    _project_url(ws, public["identifier"])).json()["id"] == public["id"]

    # The public project is readable without a project membership; the secret
    # one 404s on the scoped fetch.
    assert http.get(guest_key,
                    _project_url(ws, secret["id"]), expect=404).json() == NOT_FOUND
    assert http.get(seed["keys"][KEY],
                    _project_url(ws, secret["id"]), expect=404).json() == NOT_FOUND
    # Member sees the project with their membership; grant only matches that.
    m = http.get(seed["keys"]["member_self"], _project_url(ws, member_project["id"])).json()
    assert m["is_member"] is True
    assert m["member_role"] == db.ADMIN
    assert http.get(seed["keys"]["member_self"],
                    _project_url(ws, public["id"])).json()["is_member"] is False

    # Scope: ws guest (role 5) / outsider / cross-tenant / anon.
    ws_guest, ws_guest_key = _fresh_user(seed, conn, ws, db.GUEST, "g5")
    assert http.get(ws_guest_key, _project_url(ws, public["id"])).json()["id"] \
        == public["id"]
    assert http.get(ws_guest_key, _project_url(ws, secret["id"]),
                    expect=404).json() == NOT_FOUND
    assert http.get(seed["keys"]["outsider"], _project_url(ws, public["id"]),
                    expect=403).json() == CLASS_DENIAL
    assert http.get(seed["keys"]["owner_b"], _project_url(ws, public["id"]),
                    expect=403).json() == CLASS_DENIAL
    assert http.get(None, _project_url(ws, public["id"]),
                    expect=401).json() == UNAUTH
    # Cross-tenant detail: the URL workspace gate admits owner_b on ws_b,
    # then the workspace-scoped detail fetch misses -> 404.
    assert http.get(seed["keys"]["owner_b"],
                    _project_url(seed["ws_b"], seed["project"]["id"]),
                    expect=404).json() == NOT_FOUND

    # Missing canonical UUID vs unknown identifier slug.
    assert http.get(guest_key, _project_url(ws, str(_uuid.uuid4())),
                    expect=404).json() == NOT_FOUND
    assert http.get(guest_key, _project_url(ws, "no-such-identifier"),
                    expect=404).json() == PROJECT_NOT_FOUND

    # Read probe.
    stats = _StatsDb()
    if not dbstats.available(stats):
        print("PILOT_MEASURE v1_project_get queries=skipped median_ms=skipped")
        return
    _, queries, median_ms, _ = _measure(
        guest_key, _project_url(ws, public["id"]), stats)
    print(f"PILOT_MEASURE v1_project_get queries={queries} median_ms={median_ms:.2f}")
    assert 0 < queries <= 200
    assert median_ms <= 5000.0


# ---------------------------------------------------------------------------
# project.update (PATCH)
# ---------------------------------------------------------------------------


def test_project_patch_matrix_validation_and_quirks(seed, conn):
    ws = _fresh_ws(seed, conn, extra=[(seed["member"], db.MEMBER),
                                      (seed["guest"], db.MEMBER)])
    project = _new_project(seed, ws, "Patch")
    owner_key = seed["keys"][KEY]

    # Owner (project ADMIN) patches; response is the detail shape.
    body = http.patch(owner_key, _project_url(ws, project["id"]),
                      json={"description": "I13 patched"}).json()
    assert body["description"] == "I13 patched"
    assert body["id"] == project["id"]
    # Empty object is a valid no-op.
    assert http.patch(owner_key, _project_url(ws, project["id"]), json={}).json()["id"] \
        == project["id"]

    # Workspace admin non-member passes the DELETE-branch gate (project
    # membership + ws admin) — add ws admin row with project membership.
    ws_admin, ws_admin_key = _fresh_user(seed, conn, ws, db.ADMIN, "wa")
    # Gate: project ADMIN or (project member AND ws admin). A ws admin with
    # no project row is denied; add the project row and it passes.
    assert http.patch(ws_admin_key, _project_url(ws, project["id"]),
                      json={"description": "no"}, expect=403).json() == CLASS_DENIAL
    db.add_project_member(conn, ws["id"], project["id"], ws_admin["id"], db.MEMBER)
    assert http.patch(ws_admin_key, _project_url(ws, project["id"]),
                      json={"description": "by ws admin"}).json()["description"] \
        == "by ws admin"
    # Project admin (ws MEMBER 15) passes.
    db.add_project_member(conn, ws["id"], project["id"],
                          seed["member"]["id"], db.ADMIN)
    assert http.patch(seed["keys"]["member_self"], _project_url(ws, project["id"]),
                      json={"description": "by proj admin"}).json()["description"] \
        == "by proj admin"

    # Denials: ws member without project row, project GUEST, outsider,
    # cross-tenant, anon.
    assert http.patch(seed["keys"]["guest"], _project_url(ws, project["id"]),
                      json={"description": "no"}, expect=403).json() == CLASS_DENIAL
    db.add_project_member(conn, ws["id"], project["id"], seed["guest"]["id"], db.GUEST)
    assert http.patch(seed["keys"]["guest"], _project_url(ws, project["id"]),
                      json={"description": "no"}, expect=403).json() == CLASS_DENIAL
    assert http.patch(seed["keys"]["outsider"], _project_url(ws, project["id"]),
                      json={"description": "no"}, expect=403).json() == CLASS_DENIAL
    assert http.patch(seed["keys"]["owner_b"], _project_url(ws, project["id"]),
                      json={"description": "no"}, expect=403).json() == CLASS_DENIAL
    assert http.patch(None, _project_url(ws, project["id"]),
                      json={"description": "no"}, expect=401).json() == UNAUTH

    # `default_state` supplied always 400s ("Please provide valid detail").
    states = http.get(seed["keys"][STATES_KEY],
                      _states_url(ws, project["id"])).json()["results"]
    r = http.patch(owner_key, _project_url(ws, project["id"]),
                   json={"default_state": states[0]["id"]}, expect=400)
    assert r.json() == INVALID_DETAIL

    # Unsetting the default project without a replacement -> 409 identifier
    # body (ported quirk).
    w2 = _fresh_ws(seed, conn)
    default_project = _new_project(seed, w2, "Default")
    r = http.patch(owner_key, _project_url(w2, default_project["id"]),
                   json={"is_default": False}, expect=409)
    assert r.json() == {"identifier": "The project identifier is already taken"}

    # Duplicate name -> 409 name body.
    other = _new_project(seed, ws, "Other")
    r = http.patch(owner_key, _project_url(ws, project["id"]),
                   json={"name": other["name"]}, expect=409)
    assert r.json() == {"name": "The project name is already taken"}

    # Archived projects refuse updates before validation.
    http.post(owner_key, _project_url(ws, project["id"]) + "archive/", expect=204)
    r = http.patch(owner_key, _project_url(ws, project["id"]),
                   json={"description": "nope"}, expect=400)
    assert r.json() == {"error": "Archived project cannot be updated"}
    r = http.patch(owner_key, _project_url(ws, project["id"]), json={}, expect=400)
    assert r.json() == {"error": "Archived project cannot be updated"}
    # Unarchive restores patchability.
    http.delete(owner_key, _project_url(ws, project["id"]) + "archive/", expect=204)
    assert http.patch(owner_key, _project_url(ws, project["id"]),
                      json={"description": "after unarchive"}).json()["description"] \
        == "after unarchive"

    # Agent-run lock on default_work_type (header present + stored differs).
    with http.client(owner_key) as client:
        r = client.patch(_project_url(ws, project["id"]),
                         json={"default_work_type": "task"},
                         headers={"X-Pi-Dash-Run-Id": "00000000-0000-0000-0000-000000000000"})
    assert r.status_code == 403, r.text
    assert r.json() == {
        "error": "default_work_type is locked for agent runs; only a human can change it"
    }

    # Missing canonical UUID: the ProjectBase PATCH gate denies before any
    # row lookup (no membership facts exist for the id) -> 403.
    r = http.patch(owner_key, _project_url(ws, str(_uuid.uuid4())),
                   json={"description": "x"}, expect=403)
    assert r.json() == CLASS_DENIAL


# ---------------------------------------------------------------------------
# project.delete
# ---------------------------------------------------------------------------


def test_project_delete_matrix_default_and_isolation(seed, conn):
    ws = _fresh_ws(seed, conn, extra=[(seed["member"], db.MEMBER),
                                      (seed["guest"], db.MEMBER)])
    owner_key = seed["keys"][KEY]
    project = _new_project(seed, ws, "Delete")
    db.ensure_not_default(conn, project["id"])
    db.add_project_member(conn, ws["id"], project["id"],
                          seed["member"]["id"], db.ADMIN)

    # Gates: project ADMIN passes; project MEMBER + ws admin passes; plain
    # ws member (no project row) or project GUEST denied.
    assert http.delete(seed["keys"]["guest"], _project_url(ws, project["id"]),
                       expect=403).json() == CLASS_DENIAL
    assert http.delete(seed["keys"]["outsider"], _project_url(ws, project["id"]),
                       expect=403).json() == CLASS_DENIAL
    assert http.delete(None, _project_url(ws, project["id"]),
                       expect=401).json() == UNAUTH

    http.delete(seed["keys"]["member_self"], _project_url(ws, project["id"]), expect=204)
    row = db.fetch_one(conn, "SELECT deleted_at FROM projects WHERE id = %s",
                       (project["id"],))
    assert row["deleted_at"] is not None
    # Second delete / missing project -> 404.
    assert http.delete(owner_key, _project_url(ws, project["id"]),
                       expect=404).json() == NOT_FOUND
    assert http.delete(owner_key, _project_url(ws, str(_uuid.uuid4())),
                       expect=403).json() == CLASS_DENIAL

    # Workspace admin non-member cannot delete; with a project row they can.
    ws_admin, ws_admin_key = _fresh_user(seed, conn, ws, db.ADMIN, "wdel")
    second = _new_project(seed, ws, "WsAdminDelete")
    db.ensure_not_default(conn, second["id"])
    assert http.delete(ws_admin_key, _project_url(ws, second["id"]),
                       expect=403).json() == CLASS_DENIAL
    db.add_project_member(conn, ws["id"], second["id"], ws_admin["id"], db.MEMBER)
    http.delete(ws_admin_key, _project_url(ws, second["id"]), expect=204)

    # Default project cannot be deleted.
    w2 = _fresh_ws(seed, conn)
    default_project = _new_project(seed, w2, "Default")
    r = http.delete(owner_key, _project_url(w2, default_project["id"]), expect=400)
    assert r.json() == {"error": "Default project cannot be deleted"}
    assert db.fetch_one(conn, "SELECT deleted_at FROM projects WHERE id = %s",
                        (default_project["id"],))["deleted_at"] is None


# ---------------------------------------------------------------------------
# project.archive / project.unarchive
# ---------------------------------------------------------------------------


def test_project_archive_unarchive_permissions_and_effects(seed, conn):
    ws = _fresh_ws(seed, conn, extra=[(seed["guest"], db.MEMBER)])
    owner_key = seed["keys"][KEY]
    project = _new_project(seed, ws, "Archive")
    state = _new_state(seed, ws, project["id"])
    assert http.get(seed["keys"][STATES_KEY],
                    _states_url(ws, project["id"])).json()["total_count"] >= 8

    # Archive is POST: any ws Admin/Member passes (guest user is ws MEMBER 15
    # with no project row). Unarchive is DELETE: needs project ADMIN or
    # project member + ws admin.
    http.post(seed["keys"]["guest"],
              _project_url(ws, project["id"]) + "archive/", expect=204)
    row = db.fetch_one(conn, "SELECT archived_at FROM projects WHERE id = %s",
                       (project["id"],))
    assert row["archived_at"] is not None
    # Archived project hides its states from list and detail.
    states = http.get(seed["keys"][STATES_KEY], _states_url(ws, project["id"])).json()
    assert states["total_count"] == 0
    assert http.get(seed["keys"][STATES_KEY],
                    _states_url(ws, project["id"], f"{state['id']}/"),
                    expect=404).json() == NOT_FOUND
    # Unarchive denied for the guest (no project row).
    assert http.delete(seed["keys"]["guest"],
                       _project_url(ws, project["id"]) + "archive/",
                       expect=403).json() == CLASS_DENIAL
    # Owner (project ADMIN) unarchives; states return.
    http.delete(owner_key, _project_url(ws, project["id"]) + "archive/", expect=204)
    row = db.fetch_one(conn, "SELECT archived_at FROM projects WHERE id = %s",
                       (project["id"],))
    assert row["archived_at"] is None
    assert http.get(seed["keys"][STATES_KEY],
                    _states_url(ws, project["id"])).json()["total_count"] >= 8

    # Outsider / cross-tenant / anon.
    for key, expect_anon in ((seed["keys"]["outsider"], False),
                             (seed["keys"]["owner_b"], False)):
        assert http.post(key, _project_url(ws, project["id"]) + "archive/",
                         expect=403).json() == CLASS_DENIAL
        assert http.delete(key, _project_url(ws, project["id"]) + "archive/",
                           expect=403).json() == CLASS_DENIAL
    assert http.post(None, _project_url(ws, project["id"]) + "archive/",
                     expect=401).json() == UNAUTH

    # Missing project -> 404 (archive updated == 0 branch).
    r = http.post(owner_key, _project_url(ws, str(_uuid.uuid4())) + "archive/",
                  expect=404)
    assert r.json() == NOT_FOUND
    # Unarchive on a live project still matches the row -> 204 no-op.
    http.delete(owner_key, _project_url(ws, project["id"]) + "archive/", expect=204)

    # Project member 15 (members_can_edit_states true) may archive; unarchive
    # requires the DELETE branch.
    member_user, member_key = _fresh_user(seed, conn, ws, db.MEMBER, "arch")
    db.add_project_member(conn, ws["id"], project["id"], member_user["id"], db.MEMBER)
    http.post(member_key, _project_url(ws, project["id"]) + "archive/", expect=204)
    assert http.delete(member_key, _project_url(ws, project["id"]) + "archive/",
                       expect=403).json() == CLASS_DENIAL
    http.delete(owner_key, _project_url(ws, project["id"]) + "archive/", expect=204)


# ---------------------------------------------------------------------------
# state.list / state.get
# ---------------------------------------------------------------------------


def test_state_list_and_get_scope_archived_and_isolation(seed, conn):
    ws = _fresh_ws(seed, conn, extra=[(seed["guest"], db.MEMBER)])
    owner_key = seed["keys"][KEY]
    states_key = seed["keys"][STATES_KEY]
    project = _new_project(seed, ws, "States")
    tag = db.new_tag()
    st = db.create_state(conn, ws["id"], project["id"], tag, name=f"I13 S {tag}")
    guest_key = seed["keys"]["guest"]

    # Plain ws member without project row is denied (ProjectStateEntity safe
    # branch needs any active project membership); guest with project GUEST
    # row reads.
    assert http.get(guest_key, _states_url(ws, project["id"]),
                    expect=403).json() == CLASS_DENIAL
    assert http.get(guest_key, _states_url(ws, project["id"], f"{st['id']}/"),
                    expect=403).json() == CLASS_DENIAL
    db.add_project_member(conn, ws["id"], project["id"], seed["guest"]["id"], db.GUEST)
    body = http.get(guest_key, _states_url(ws, project["id"])).json()
    assert set(body.keys()) == PAGE_KEYS
    assert body["total_count"] == 9  # 8 visible defaults (Todo hidden, Triage excluded) + st
    by_id = {s["id"]: s for s in body["results"]}
    assert st["id"] in by_id
    row = by_id[st["id"]]
    for k in STATE_ITEM_KEYS:
        assert k in row, f"state item missing {k}"
    assert row["is_triage"] is False
    assert row["project"] == project["id"]
    assert row["workspace"] == ws["id"]
    names = [s["name"] for s in body["results"]]
    assert "Todo" not in names and "Triage" not in names
    # Ordering by sequence ascending.
    seqs = [s["sequence"] for s in body["results"]]
    assert seqs == sorted(seqs)

    # Detail: guest with project row reads; identifier routing works.
    detail = http.get(guest_key, _states_url(ws, project["id"], f"{st['id']}/")).json()
    assert detail["id"] == st["id"]
    for k in STATE_ITEM_KEYS:
        assert k in detail
    assert http.get(guest_key,
                    _states_url(ws, project["identifier"], f"{st['id']}/")
                    ).json()["id"] == st["id"]
    assert http.get(guest_key,
                    _states_url(ws, project["identifier"])).json()["total_count"] == 9

    # Triage / hidden state detail 404s; missing UUID 404s; unknown project
    # identifier -> project-not-found body.
    all_states = _project_states(conn, project["id"])
    hidden = next(s for s in all_states if s["is_hidden"])
    triage = next(s for s in all_states if s["group"] == "triage" or s["name"] == "Triage")
    for s in (hidden, triage):
        assert http.get(guest_key, _states_url(ws, project["id"], f"{s['id']}/"),
                        expect=404).json() == NOT_FOUND
    assert http.get(guest_key, _states_url(ws, project["id"], f"{_uuid.uuid4()}/"),
                    expect=404).json() == NOT_FOUND
    assert http.get(guest_key, _states_url(ws, "no-such-ident"),
                    expect=404).json() == PROJECT_NOT_FOUND

    # Tenant isolation: ws_b's project_b states never include st; owner_b
    # denied on ws.
    other = http.get(seed["keys"]["owner_b"],
                     _states_url(seed["ws_b"], seed["project_b"]["id"])).json()
    assert st["id"] not in {s["id"] for s in other["results"]}
    assert http.get(seed["keys"]["owner_b"],
                    _states_url(ws, project["id"]), expect=403).json() == CLASS_DENIAL
    assert http.get(seed["keys"]["outsider"],
                    _states_url(ws, project["id"]), expect=403).json() == CLASS_DENIAL
    assert http.get(None, _states_url(ws, project["id"]),
                    expect=401).json() == UNAUTH

    # Archived project hides list and detail.
    http.post(owner_key, _project_url(ws, project["id"]) + "archive/", expect=204)
    assert http.get(guest_key, _states_url(ws, project["id"])).json()["total_count"] == 0
    assert http.get(guest_key, _states_url(ws, project["id"], f"{st['id']}/"),
                    expect=404).json() == NOT_FOUND

    # Read probes (before archive: unarchive and use owner key).
    http.delete(owner_key, _project_url(ws, project["id"]) + "archive/", expect=204)
    stats = _StatsDb()
    if not dbstats.available(stats):
        print("PILOT_MEASURE v1_state_list queries=skipped median_ms=skipped")
        print("PILOT_MEASURE v1_state_get queries=skipped median_ms=skipped")
        return
    _, q_list, ms_list, _ = _measure(
        states_key, _states_url(ws, project["id"]), stats)
    _, q_get, ms_get, _ = _measure(
        states_key, _states_url(ws, project["id"], f"{st['id']}/"), stats)
    print(f"PILOT_MEASURE v1_state_list queries={q_list} median_ms={ms_list:.2f}")
    print(f"PILOT_MEASURE v1_state_get queries={q_get} median_ms={ms_get:.2f}")
    assert 0 < q_list <= 200 and 0 < q_get <= 200
    assert ms_list <= 5000.0 and ms_get <= 5000.0


# ---------------------------------------------------------------------------
# state.create
# ---------------------------------------------------------------------------


def test_state_create_matrix_validation_conflicts_and_permissions(seed, conn):
    ws = _fresh_ws(seed, conn, extra=[(seed["guest"], db.MEMBER)])
    owner_key = seed["keys"][KEY]
    states_key = seed["keys"][STATES_KEY]
    project = _new_project(seed, ws, "StateCreate")
    url = _states_url(ws, project["id"])

    # Required fields + choice validation.
    r = http.post(states_key, url, json={}, expect=400)
    assert r.json() == {
        "name": ["This field is required."],
        "color": ["This field is required."],
    }
    r = http.post(states_key, url,
                  json={"name": "I13 BadGroup", "color": "#fff", "group": "nope"},
                  expect=400)
    assert "group" in r.json()
    r = http.post(states_key, url,
                  json={"name": "I13 Tri", "color": "#fff", "group": "triage"},
                  expect=400)
    assert r.json() == {"non_field_errors": ["Cannot create triage state"]}

    # Successful create answers 200 and stores the row; with siblings present
    # the sequence is the sibling max + 15000.
    before = _project_states(conn, project["id"])
    max_before = max(
        s["sequence"] for s in before
        if s["group"] != "triage" and not s["is_hidden"] and s["deleted_at"] is None
    )
    tag = db.new_tag()
    body = http.post(states_key, url,
                     json={"name": f"I13 New {tag}", "color": "#123456",
                           "group": "unstarted", "sequence": 1.0},
                     expect=200).json()
    assert body["name"] == f"I13 New {tag}"
    assert body["color"] == "#123456"
    assert body["group"] == "unstarted"
    assert body["default"] is False
    assert body["sequence"] == max_before + 15000
    row = db.fetch_one(
        conn, "SELECT name, slug, sequence FROM states WHERE id = %s",
        (body["id"],))
    assert row["name"] == f"I13 New {tag}"
    assert row["sequence"] == max_before + 15000
    assert row["slug"] != ""

    # Duplicate name -> 409 with the surviving row id; duplicate external
    # key -> 409 with the holder id.
    r = http.post(states_key, url,
                  json={"name": f"I13 New {tag}", "color": "#fff"},
                  expect=409)
    assert r.json() == {"error": STATE_DUP_CREATE, "id": body["id"]}
    other = db.create_state(conn, ws["id"], project["id"], db.new_tag())
    with conn.cursor() as cur:
        cur.execute(
            "UPDATE states SET external_id = 'I13-EXT', external_source = 'GH'"
            " WHERE id = %s", (other["id"],))
    r = http.post(states_key, url,
                  json={"name": f"I13 Ext {tag}", "color": "#fff",
                        "external_id": "I13-EXT", "external_source": "GH"},
                  expect=409)
    assert r.json() == {"error": STATE_DUP_EXT, "id": other["id"]}

    # Default flip: creating a default state clears the previous default.
    fresh_ws = _fresh_ws(seed, conn)
    p2 = _new_project(seed, fresh_ws, "DefaultFlip")
    body = http.post(states_key, _states_url(fresh_ws, p2["id"]),
                     json={"name": f"I13 Default {db.new_tag()}", "color": "#fff",
                           "default": True}, expect=200).json()
    assert body["default"] is True
    defaults = [s for s in _project_states(conn, p2["id"]) if s["default"]]
    assert [s["id"] for s in defaults] == [body["id"]]

    # Permissions: ws member without project row denied; project member 15
    # allowed while members_can_edit_states=true and denied once false;
    # project GUEST always denied; outsider/cross-tenant 403, anon 401.
    assert http.post(seed["keys"]["guest"], url,
                     json={"name": "I13 NoRow", "color": "#fff"},
                     expect=403).json() == CLASS_DENIAL
    db.add_project_member(conn, ws["id"], project["id"], seed["guest"]["id"], db.MEMBER)
    ok = http.post(seed["keys"]["guest"], url,
                   json={"name": f"I13 Member {tag}", "color": "#fff"},
                   expect=200).json()
    assert ok["name"] == f"I13 Member {tag}"
    _set_flag(seed, ws, project["id"], "members_can_edit_states", False)
    assert http.post(seed["keys"]["guest"], url,
                     json={"name": f"I13 Blocked {tag}", "color": "#fff"},
                     expect=403).json() == CLASS_DENIAL
    # Project GUEST (role 5) denied even with the flag on.
    _set_flag(seed, ws, project["id"], "members_can_edit_states", True)
    guest2, guest2_key = _fresh_user(seed, conn, ws, db.MEMBER, "pg")
    db.add_project_member(conn, ws["id"], project["id"], guest2["id"], db.GUEST)
    assert http.post(guest2_key, url,
                     json={"name": f"I13 PGuest {tag}", "color": "#fff"},
                     expect=403).json() == CLASS_DENIAL
    assert http.post(seed["keys"]["outsider"], url,
                     json={"name": f"I13 Out {tag}", "color": "#fff"},
                     expect=403).json() == CLASS_DENIAL
    assert http.post(seed["keys"]["owner_b"], url,
                     json={"name": f"I13 Foreign {tag}", "color": "#fff"},
                     expect=403).json() == CLASS_DENIAL
    assert http.post(None, url,
                     json={"name": f"I13 Anon {tag}", "color": "#fff"},
                     expect=401).json() == UNAUTH
    # Sanity: owner still writes.
    assert http.post(owner_key, url,
                     json={"name": f"I13 Owner {tag}", "color": "#fff"},
                     expect=200).status_code == 200


# ---------------------------------------------------------------------------
# state.update (PATCH) / state.delete
# ---------------------------------------------------------------------------


def test_state_patch_matrix_errors_and_unique_violation(seed, conn):
    ws = _fresh_ws(seed, conn, extra=[(seed["guest"], db.MEMBER)])
    states_key = seed["keys"][STATES_KEY]
    project = _new_project(seed, ws, "StatePatch")
    url = _states_url(ws, project["id"])
    state = _new_state(seed, ws, project["id"])
    other = _new_state(seed, ws, project["id"])

    # Owner patches color; 200 with the updated state.
    body = http.patch(states_key, f"{url}{state['id']}/",
                      json={"color": "#0000ff"}).json()
    assert body["color"] == "#0000ff"
    assert body["id"] == state["id"]

    # PB-1805: the PATCH fetch does not filter is_triage, so a row flipped
    # to is_triage=true still reaches the handler and can be patched.
    flipped = _new_state(seed, ws, project["id"])
    with conn.cursor() as cur:
        cur.execute("UPDATE states SET is_triage = true WHERE id = %s",
                    (flipped["id"],))
    conn.commit()
    body = http.patch(states_key, f"{url}{flipped['id']}/",
                      json={"color": "#00ff00"}, expect=200).json()
    assert body["id"] == flipped["id"]
    assert body["color"] == "#00ff00"

    # Triage group is rejected; missing state -> 404 NOT_FOUND.
    r = http.patch(states_key, f"{url}{state['id']}/",
                   json={"group": "triage"}, expect=400)
    assert r.json() == {"non_field_errors": ["Cannot create triage state"]}
    assert http.patch(states_key, f"{url}{_uuid.uuid4()}/",
                      json={"color": "#fff"}, expect=404).json() == NOT_FOUND

    # External-id clash -> 409 carrying the TARGET row id (PB-1807).
    with conn.cursor() as cur:
        cur.execute(
            "UPDATE states SET external_id = 'I13-EXT2', external_source = 'GH'"
            " WHERE id = %s", (other["id"],))
    r = http.patch(states_key, f"{url}{state['id']}/",
                   json={"external_id": "I13-EXT2", "external_source": "GH"},
                   expect=409)
    assert r.json() == {"error": STATE_DUP_EXT, "id": state["id"]}

    # Duplicate name on save -> 400 invalid payload (PB-1810).
    r = http.patch(states_key, f"{url}{state['id']}/",
                   json={"name": other["name"]}, expect=400)
    assert r.json() == INVALID_PAYLOAD

    # Permissions: project member 15 allowed while flag true, denied when
    # false; project GUEST denied; no-row ws member denied; outsider 403;
    # anon 401.
    assert http.patch(seed["keys"]["guest"], f"{url}{state['id']}/",
                      json={"color": "#111"}, expect=403).json() == CLASS_DENIAL
    db.add_project_member(conn, ws["id"], project["id"], seed["guest"]["id"], db.MEMBER)
    assert http.patch(seed["keys"]["guest"], f"{url}{state['id']}/",
                      json={"color": "#222"}).json()["color"] == "#222"
    _set_flag(seed, ws, project["id"], "members_can_edit_states", False)
    assert http.patch(seed["keys"]["guest"], f"{url}{state['id']}/",
                      json={"color": "#333"}, expect=403).json() == CLASS_DENIAL
    _set_flag(seed, ws, project["id"], "members_can_edit_states", True)
    guest2, guest2_key = _fresh_user(seed, conn, ws, db.MEMBER, "pgp")
    db.add_project_member(conn, ws["id"], project["id"], guest2["id"], db.GUEST)
    assert http.patch(guest2_key, f"{url}{state['id']}/",
                      json={"color": "#444"}, expect=403).json() == CLASS_DENIAL
    assert http.patch(seed["keys"]["outsider"], f"{url}{state['id']}/",
                      json={"color": "#444"}, expect=403).json() == CLASS_DENIAL
    assert http.patch(None, f"{url}{state['id']}/",
                      json={"color": "#444"}, expect=401).json() == UNAUTH


def test_state_delete_matrix_default_nonempty_and_effects(seed, conn):
    ws = _fresh_ws(seed, conn, extra=[(seed["guest"], db.MEMBER)])
    owner_key = seed["keys"][KEY]
    states_key = seed["keys"][STATES_KEY]
    project = _new_project(seed, ws, "StateDelete")
    url = _states_url(ws, project["id"])
    states = _project_states(conn, project["id"])
    default_state = next(s for s in states if s["default"])
    hidden_state = next(s for s in states if s["is_hidden"])

    # Default state cannot be deleted; hidden-state delete 404s, and the
    # DELETE fetch filters is_triage=false so a row flipped to
    # is_triage=true 404s too (PB-1805).
    r = http.delete(states_key, f"{url}{default_state['id']}/", expect=400)
    assert r.json() == {"error": "Default state cannot be deleted"}
    assert http.delete(states_key, f"{url}{hidden_state['id']}/",
                       expect=404).json() == NOT_FOUND
    flipped = _new_state(seed, ws, project["id"])
    with conn.cursor() as cur:
        cur.execute("UPDATE states SET is_triage = true WHERE id = %s",
                    (flipped["id"],))
    conn.commit()
    assert http.delete(states_key, f"{url}{flipped['id']}/",
                       expect=404).json() == NOT_FOUND

    # Non-empty state (a live issue references it) -> 400.
    nonempty = _new_state(seed, ws, project["id"])
    issue_id = str(_uuid.uuid4())
    with conn.cursor() as cur:
        cur.execute(
            "INSERT INTO issues (id, name, description_json, priority, sequence_id,"
            " project_id, workspace_id, description_html, sort_order, is_draft,"
            " git_work_branch, workpad, complexity_score, state_id,"
            " created_at, updated_at)"
            " VALUES (%s, %s, %s, %s, %s, %s, %s, %s, %s, %s, %s, %s, %s, %s,"
            " now(), now())",
            (issue_id, "I13 Issue", "{}", "none", 1, project["id"], ws["id"],
             "", 0.0, False, "", "", 0, nonempty["id"]),
        )
    conn.commit()
    r = http.delete(states_key, f"{url}{nonempty['id']}/", expect=400)
    assert r.json() == {
        "error": "The state is not empty, only empty states can be deleted"
    }

    # Empty state soft-deletes (204) and 404s afterwards.
    empty = _new_state(seed, ws, project["id"])
    http.delete(states_key, f"{url}{empty['id']}/", expect=204)
    row = db.fetch_one(conn, "SELECT deleted_at FROM states WHERE id = %s",
                       (empty["id"],))
    assert row["deleted_at"] is not None
    assert http.get(states_key, f"{url}{empty['id']}/", expect=404).json() == NOT_FOUND
    assert http.delete(states_key, f"{url}{_uuid.uuid4()}/",
                       expect=404).json() == NOT_FOUND

    # Permissions: no-row ws member denied; project member 15 allowed with
    # flag true and denied with flag false; project GUEST denied; outsider
    # 403; anon 401.
    victim = _new_state(seed, ws, project["id"])
    assert http.delete(seed["keys"]["guest"], f"{url}{victim['id']}/",
                       expect=403).json() == CLASS_DENIAL
    db.add_project_member(conn, ws["id"], project["id"], seed["guest"]["id"], db.MEMBER)
    _set_flag(seed, ws, project["id"], "members_can_edit_states", False)
    assert http.delete(seed["keys"]["guest"], f"{url}{victim['id']}/",
                       expect=403).json() == CLASS_DENIAL
    _set_flag(seed, ws, project["id"], "members_can_edit_states", True)
    http.delete(seed["keys"]["guest"], f"{url}{victim['id']}/", expect=204)
    victim2 = _new_state(seed, ws, project["id"])
    guest2, guest2_key = _fresh_user(seed, conn, ws, db.MEMBER, "pgd")
    db.add_project_member(conn, ws["id"], project["id"], guest2["id"], db.GUEST)
    assert http.delete(guest2_key, f"{url}{victim2['id']}/",
                       expect=403).json() == CLASS_DENIAL
    assert http.delete(seed["keys"]["outsider"], f"{url}{victim2['id']}/",
                       expect=403).json() == CLASS_DENIAL
    assert http.delete(None, f"{url}{victim2['id']}/",
                       expect=401).json() == UNAUTH
    http.delete(states_key, f"{url}{victim2['id']}/", expect=204)


# ---------------------------------------------------------------------------
# workspace member list
# ---------------------------------------------------------------------------


def test_workspace_members_list_roles_gates_and_probe(seed, conn):
    ws = _fresh_ws(seed, conn, extra=[
        (seed["member"], db.MEMBER),
        (seed["guest"], db.MEMBER),
    ])
    ws_guest, ws_guest_key = _fresh_user(seed, conn, ws, db.GUEST, "wg")
    url = f"{_ws_base(ws)}/members/"

    body = http.get(seed["keys"][MEMBERS_KEY], url).json()
    assert isinstance(body, list)
    by_id = {u["id"]: u for u in body}
    assert set(by_id) == {seed["owner"]["id"], seed["member"]["id"],
                          seed["guest"]["id"], ws_guest["id"]}
    for entry in body:
        assert set(entry.keys()) == USER_KEYS | {"role"}
    assert by_id[seed["owner"]["id"]]["role"] == db.ADMIN
    assert by_id[seed["member"]["id"]]["role"] == db.MEMBER
    assert by_id[ws_guest["id"]]["role"] == db.GUEST

    # Workspace MEMBER 15 also passes WorkspaceAdmin (gate admits 15 and 20).
    assert http.get(seed["keys"]["member_self"], url).status_code == 200
    # Workspace GUEST denied; outsider 403; cross-tenant 403; anon 401.
    assert http.get(ws_guest_key, url, expect=403).json() == CLASS_DENIAL
    assert http.get(seed["keys"]["outsider"], url, expect=403).json() == CLASS_DENIAL
    assert http.get(seed["keys"]["owner_b"], url, expect=403).json() == CLASS_DENIAL
    assert http.get(None, url, expect=401).json() == UNAUTH

    # Tenant isolation.
    other = http.get(seed["keys"]["owner_b"],
                     f"{_ws_base(seed['ws_b'])}/members/").json()
    assert {u["id"] for u in other} == {seed["owner_b"]["id"]}

    # Read probe.
    stats = _StatsDb()
    if not dbstats.available(stats):
        print("PILOT_MEASURE v1_workspace_members queries=skipped median_ms=skipped")
        return
    _, queries, median_ms, _ = _measure(seed["keys"][MEMBERS_KEY], url, stats)
    print(f"PILOT_MEASURE v1_workspace_members queries={queries} median_ms={median_ms:.2f}")
    assert 0 < queries <= 200
    assert median_ms <= 5000.0


# ---------------------------------------------------------------------------
# project member list / get
# ---------------------------------------------------------------------------


def test_project_member_list_and_get_scope_bug7(seed, conn):
    ws = _fresh_ws(seed, conn, extra=[
        (seed["member"], db.MEMBER),
        (seed["guest"], db.MEMBER),
    ])
    project = _new_project(seed, ws, "Members")
    temp, temp_key = _fresh_user(seed, conn, ws, db.MEMBER, "pm")
    db.add_project_member(conn, ws["id"], project["id"], temp["id"], db.MEMBER)
    temp_pk = _pm_pk(conn, project["id"], temp["id"])
    owner_pk = _pm_pk(conn, project["id"], seed["owner"]["id"])

    for suffix in ("members/", "project-members/"):
        body = http.get(seed["keys"][MEMBERS_KEY],
                        _project_url(ws, project["id"]) + suffix).json()
        assert isinstance(body, list)
        assert {u["id"] for u in body} == {seed["owner"]["id"], temp["id"]}
        assert all(set(u.keys()) == USER_KEYS for u in body)
    # Identifier routing works for member list.
    by_ident = http.get(seed["keys"][MEMBERS_KEY],
                        _members_url(ws, project["identifier"])).json()
    assert {u["id"] for u in by_ident} == {seed["owner"]["id"], temp["id"]}

    # BUG-7: ProjectMemberPermission SAFE branch is workspace-scoped, so a
    # workspace member with any project membership in the workspace reads
    # another project's member list — seed["member"] holds a project row on
    # a sibling project but none on this fresh project.
    sibling = _new_project(seed, ws, "Sibling")
    db.add_project_member(conn, ws["id"], sibling["id"],
                          seed["member"]["id"], db.MEMBER)
    body = http.get(seed["keys"]["member_self"],
                    _members_url(ws, project["id"])).json()
    assert {u["id"] for u in body} == {seed["owner"]["id"], temp["id"]}
    # Workspace member with no project row anywhere in the workspace -> 403.
    assert http.get(seed["keys"]["guest"],
                    _members_url(ws, project["id"]), expect=403).json() == CLASS_DENIAL
    assert http.get(seed["keys"]["outsider"],
                    _members_url(ws, project["id"]), expect=403).json() == CLASS_DENIAL
    assert http.get(seed["keys"]["owner_b"],
                    _members_url(ws, project["id"]), expect=403).json() == CLASS_DENIAL
    assert http.get(None, _members_url(ws, project["id"]),
                    expect=401).json() == UNAUTH

    # Detail GET returns the user profile on both aliases.
    for suffix in ("members/", "project-members/"):
        got = http.get(seed["keys"][MEMBERS_KEY],
                       f"{_project_url(ws, project['id'])}{suffix}{temp_pk}/").json()
        assert set(got.keys()) == USER_KEYS
        assert got["id"] == temp["id"]
    # Missing membership pk -> 404 member body.
    assert http.get(seed["keys"][MEMBERS_KEY],
                    _members_url(ws, project["id"], f"{_uuid.uuid4()}/"),
                    expect=404).json() == NOT_FOUND
    # The member's own token (project MEMBER, workspace-scoped SAFE) reads
    # the detail too.
    got = http.get(temp_key, _members_url(ws, project["id"], f"{owner_pk}/")).json()
    assert got["id"] == seed["owner"]["id"]

    # Read probes (list + detail).
    stats = _StatsDb()
    if not dbstats.available(stats):
        print("PILOT_MEASURE v1_project_member_list queries=skipped median_ms=skipped")
        print("PILOT_MEASURE v1_project_member_get queries=skipped median_ms=skipped")
        return
    list_url = _members_url(ws, project["id"])
    get_url = _members_url(ws, project["id"], f"{temp_pk}/")
    _, q_list, ms_list, _ = _measure(seed["keys"][MEMBERS_KEY], list_url, stats)
    _, q_get, ms_get, _ = _measure(seed["keys"][MEMBERS_KEY], get_url, stats)
    print(f"PILOT_MEASURE v1_project_member_list queries={q_list} median_ms={ms_list:.2f}")
    print(f"PILOT_MEASURE v1_project_member_get queries={q_get} median_ms={ms_get:.2f}")
    assert 0 < q_list <= 200 and 0 < q_get <= 200
    assert ms_list <= 5000.0 and ms_get <= 5000.0


# ---------------------------------------------------------------------------
# project member add / update / delete
# ---------------------------------------------------------------------------


def test_project_member_add_matrix_validation_and_effects(seed, conn):
    ws = _fresh_ws(seed, conn, extra=[(seed["guest"], db.MEMBER)])
    project = _new_project(seed, ws, "AddMember")
    url = _members_url(ws, project["id"])
    target, target_key = _fresh_user(seed, conn, ws, db.MEMBER, "add")

    # Validation: missing member, bad role, non-workspace user.
    r = http.post(seed["keys"][MEMBERS_KEY], url, json={"role": db.MEMBER}, expect=400)
    assert r.json() == {"member": ["This field is required."]}
    r = http.post(seed["keys"][MEMBERS_KEY], url,
                  json={"member": target["id"], "role": 99}, expect=400)
    assert r.json() == {"role": ['"99" is not a valid choice.']}
    r = http.post(seed["keys"][MEMBERS_KEY], url,
                  json={"member": seed["outsider"]["id"], "role": db.MEMBER},
                  expect=400)
    assert "member" in r.json()
    # Non-dict body rejected before field validation.
    r = http.post(seed["keys"][MEMBERS_KEY], url, json=[], expect=400)
    assert r.json() == {
        "non_field_errors": ["Invalid data. Expected a dictionary, but got list."]
    }

    # Permissions: project ADMIN passes (owner); ws member 15 without project
    # admin denied; project MEMBER 15 denied (ProjectAdmin strict); project
    # GUEST denied; outsider 403; anon 401.
    assert http.post(seed["keys"]["guest"], url,
                     json={"member": target["id"], "role": db.GUEST},
                     expect=403).json() == CLASS_DENIAL
    assert http.post(seed["keys"]["outsider"], url,
                     json={"member": target["id"], "role": db.GUEST},
                     expect=403).json() == CLASS_DENIAL
    assert http.post(seed["keys"]["owner_b"], url,
                     json={"member": target["id"], "role": db.GUEST},
                     expect=403).json() == CLASS_DENIAL
    assert http.post(None, url,
                     json={"member": target["id"], "role": db.GUEST},
                     expect=401).json() == UNAUTH

    # Success 201 on both aliases; inserts row + project_user_properties.
    body = http.post(seed["keys"][MEMBERS_KEY], url,
                     json={"member": target["id"], "role": db.MEMBER},
                     expect=201).json()
    assert set(body.keys()) == {"id", "member", "role"}
    assert body["member"] == target["id"]
    assert body["role"] == db.MEMBER
    assert _pm_pk(conn, project["id"], target["id"]) == body["id"]
    props = db.fetch_one(
        conn,
        "SELECT id FROM project_user_properties WHERE project_id = %s"
        " AND user_id = %s AND deleted_at IS NULL",
        (project["id"], target["id"]))
    assert props is not None

    # Duplicate add -> 400 invalid payload (unique violation).
    r = http.post(seed["keys"][MEMBERS_KEY], url,
                  json={"member": target["id"], "role": db.MEMBER}, expect=400)
    assert r.json() == INVALID_PAYLOAD

    # Project member 15 (non-GUEST) lost admin rights on this project: gate
    # requires project ADMIN; adding another ws member is denied.
    other, _ = _fresh_user(seed, conn, ws, db.MEMBER, "mb")
    assert http.post(target_key, url,
                     json={"member": other["id"], "role": db.GUEST},
                     expect=403).json() == CLASS_DENIAL
    # Promote target to project ADMIN (DB), then they may add via the alias.
    with conn.cursor() as cur:
        cur.execute("UPDATE project_members SET role = %s WHERE id = %s",
                    (db.ADMIN, body["id"]))
    conn.commit()
    created = http.post(target_key, _pm_alias_url(ws, project["id"]),
                        json={"member": other["id"], "role": db.GUEST},
                        expect=201).json()
    assert created["member"] == other["id"]
    assert created["role"] == db.GUEST


def test_project_member_detail_patch_delete_role_matrix(seed, conn):
    ws = _fresh_ws(seed, conn)
    owner_key = seed["keys"][MEMBERS_KEY]
    project = _new_project(seed, ws, "RoleMatrix")
    base = _members_url(ws, project["id"])

    proj_admin, pa_key = _fresh_user(seed, conn, ws, db.MEMBER, "pa")
    proj_admin2, _ = _fresh_user(seed, conn, ws, db.MEMBER, "pb")
    ws_admin, wa_key = _fresh_user(seed, conn, ws, db.ADMIN, "wa")
    member_u, mb_key = _fresh_user(seed, conn, ws, db.MEMBER, "mb")
    ws_guest, wg_key = _fresh_user(seed, conn, ws, db.GUEST, "wg")
    m_pa = db.add_project_member(conn, ws["id"], project["id"], proj_admin["id"], db.ADMIN)["id"]
    m_pb = db.add_project_member(conn, ws["id"], project["id"], proj_admin2["id"], db.ADMIN)["id"]
    m_wa = db.add_project_member(conn, ws["id"], project["id"], ws_admin["id"], db.MEMBER)["id"]
    m_mb = db.add_project_member(conn, ws["id"], project["id"], member_u["id"], db.MEMBER)["id"]
    m_wg = db.add_project_member(conn, ws["id"], project["id"], ws_guest["id"], db.GUEST)["id"]
    owner_mid = _pm_pk(conn, project["id"], seed["owner"]["id"])

    def role(mid):
        return db.fetch_one(conn, "SELECT role FROM project_members WHERE id = %s",
                            (mid,))["role"]

    # Project ADMIN (ws MEMBER 15) cannot change a workspace admin's role.
    r = http.patch(pa_key, base + f"{m_wa}/", json={"role": db.GUEST}, expect=403)
    assert r.json() == WS_ADMIN_TARGET
    assert role(m_wa) == db.MEMBER
    # Workspace admin cannot change another workspace admin either; body is
    # the same WS_ADMIN_TARGET shape.
    r = http.patch(wa_key, base + f"{owner_mid}/", json={"role": db.GUEST}, expect=403)
    assert r.json() == WS_ADMIN_TARGET
    assert role(owner_mid) == db.ADMIN
    # Gate override: ws admin Member (project role 15) can demote/promote a
    # plain project member, and is not blocked by self-role on themselves.
    assert http.patch(wa_key, base + f"{m_mb}/",
                      json={"role": db.GUEST}).json()["role"] == db.GUEST
    assert role(m_mb) == db.GUEST
    assert http.patch(wa_key, base + f"{m_mb}/",
                      json={"role": db.ADMIN}).json()["role"] == db.ADMIN
    assert role(m_mb) == db.ADMIN
    r = http.patch(wa_key, base + f"{m_wa}/", json={"role": db.ADMIN}, expect=200)
    assert r.json()["role"] == db.ADMIN
    with conn.cursor() as cur:
        cur.execute("UPDATE project_members SET role = %s WHERE id = %s",
                    (db.MEMBER, m_wa))
        cur.execute("UPDATE project_members SET role = %s WHERE id = %s",
                    (db.MEMBER, m_mb))
    conn.commit()

    # Project ADMIN (ws MEMBER 15) guards.
    assert http.patch(pa_key, base + f"{m_mb}/", json={"role": db.ADMIN},
                      expect=403).json() == ASSIGN_GUARD
    assert http.patch(pa_key, base + f"{m_pb}/", json={"role": db.GUEST},
                      expect=403).json() == EQUAL_TARGET
    assert http.patch(pa_key, base + f"{m_pa}/", json={"role": db.GUEST},
                      expect=400).json() == SELF_ROLE
    # Guest cap (project admin requester).
    assert http.patch(pa_key, base + f"{m_wg}/", json={"role": db.MEMBER},
                      expect=400).json() == GUEST_CAP
    assert role(m_pb) == db.ADMIN and role(m_pa) == db.ADMIN and role(m_wg) == db.GUEST

    # Workspace GUEST (ws role 5) denied by the gate before lookup.
    assert http.patch(wg_key, base + f"{m_mb}/", json={"role": db.GUEST},
                      expect=403).json() == CLASS_DENIAL
    # Workspace member 15 without project membership: gate needs project
    # admin; ws admin override needs project membership -> denied.
    plain_u, plain_key = _fresh_user(seed, conn, ws, db.MEMBER, "plain")
    assert http.patch(plain_key, base + f"{m_mb}/", json={"role": db.GUEST},
                      expect=403).json() == CLASS_DENIAL
    # Workspace admin without project row also denied by the gate override
    # check (project_member_scoped false).
    ws_admin2, ws_admin2_key = _fresh_user(seed, conn, ws, db.ADMIN, "wa2")
    assert http.patch(ws_admin2_key, base + f"{m_mb}/", json={"role": db.GUEST},
                      expect=403).json() == CLASS_DENIAL
    assert http.patch(seed["keys"]["outsider"], base + f"{m_mb}/",
                      json={"role": db.GUEST}, expect=403).json() == CLASS_DENIAL
    assert http.patch(None, base + f"{m_mb}/",
                      json={"role": db.GUEST}, expect=401).json() == UNAUTH

    # Missing membership / non-dict body.
    assert http.patch(owner_key, base + f"{_uuid.uuid4()}/",
                      json={"role": db.GUEST}, expect=404).json() == NOT_FOUND
    r = http.patch(owner_key, base + f"{m_mb}/", json=[], expect=400)
    assert r.json() == {
        "non_field_errors": ["Invalid data. Expected a dictionary, but got list."]
    }

    # DELETE: ProjectAdmin gate is strict (no ws-admin override). Owner
    # (project ADMIN) deletes a member: soft-deactivate is_active=false.
    http.delete(owner_key, base + f"{m_mb}/", expect=204)
    row = db.fetch_one(conn, "SELECT is_active FROM project_members WHERE id = %s",
                       (m_mb,))
    assert row["is_active"] is False
    # fetch_project_member does not filter is_active: repeating the delete
    # is an idempotent 204.
    http.delete(owner_key, base + f"{m_mb}/", expect=204)
    assert http.delete(owner_key, base + f"{_uuid.uuid4()}/",
                       expect=404).json() == NOT_FOUND
    # Project member 15 denied; workspace admin non-member denied (strict
    # gate, unlike PATCH); outsider 403; anon 401.
    low, low_key = _fresh_user(seed, conn, ws, db.MEMBER, "low")
    db.add_project_member(conn, ws["id"], project["id"], low["id"], db.MEMBER)
    assert http.delete(low_key, base + f"{m_wg}/",
                       expect=403).json() == CLASS_DENIAL
    # Workspace admin without a project row: strict gate denial.
    assert http.delete(ws_admin2_key, base + f"{m_wg}/",
                       expect=403).json() == CLASS_DENIAL
    assert http.delete(seed["keys"]["outsider"], base + f"{m_wg}/",
                       expect=403).json() == CLASS_DENIAL
    assert http.delete(None, base + f"{m_wg}/", expect=401).json() == UNAUTH
    # Project ADMIN (ws member 15) may delete a guest.
    http.delete(pa_key, base + f"{m_wg}/", expect=204)
    assert role(m_wg) == db.GUEST
    assert db.fetch_one(conn, "SELECT is_active FROM project_members WHERE id = %s",
                        (m_wg,))["is_active"] is False


# ---------------------------------------------------------------------------
# workspace invitations
# ---------------------------------------------------------------------------


def test_invitation_list_create_validation_and_gates(seed, conn):
    ws = _fresh_ws(seed, conn, extra=[(seed["member"], db.MEMBER),
                                      (seed["guest"], db.MEMBER)])
    ws_guest, ws_guest_key = _fresh_user(seed, conn, ws, db.GUEST, "ig")
    url = _invites_url(ws)
    owner_key = seed["keys"][INVITES_KEY]

    tag = db.new_tag()
    inv = db.create_invite(conn, ws["id"], tag, created_by_id=seed["owner"]["id"])
    inv_b = db.create_invite(conn, seed["ws_b"]["id"], tag + "b",
                             created_by_id=seed["owner_b"]["id"])
    other_ws_inv = db.create_invite(conn, ws["id"], tag + "x",
                                    created_by_id=seed["owner"]["id"])

    # List: bare array, exact keys, workspace-scoped.
    body = http.get(owner_key, url).json()
    assert isinstance(body, list)
    by_id = {i["id"]: i for i in body}
    assert set(by_id) == {inv["id"], other_ws_inv["id"]}
    for entry in body:
        assert set(entry.keys()) == INVITE_KEYS
    assert inv_b["id"] not in by_id
    assert by_id[inv["id"]]["email"] == inv["email"]
    assert by_id[inv["id"]]["accepted"] is False

    # Gates: workspace ADMIN 20 only (member 15, guest 5, outsider, cross
    # tenant denied; anon 401).
    assert http.get(seed["keys"]["member_self"], url, expect=403).json() == CLASS_DENIAL
    assert http.get(ws_guest_key, url, expect=403).json() == CLASS_DENIAL
    assert http.get(seed["keys"]["outsider"], url, expect=403).json() == CLASS_DENIAL
    assert http.get(seed["keys"]["owner_b"], url, expect=403).json() == CLASS_DENIAL
    assert http.get(None, url, expect=401).json() == UNAUTH
    assert http.post(seed["keys"]["member_self"], url,
                     json={"email": "i13-nope@example.com"},
                     expect=403).json() == CLASS_DENIAL
    assert http.post(seed["keys"]["outsider"], url,
                     json={"email": "i13-nope@example.com"},
                     expect=403).json() == CLASS_DENIAL

    # Create: defaults role to 5, token is empty string (PB-1777), 201 with
    # the exact invite shape.
    email = f"i13-new-{tag}@example.com"
    created = http.post(owner_key, url, json={"email": email}, expect=201).json()
    assert set(created.keys()) == INVITE_KEYS
    assert created["email"] == email
    assert created["role"] == db.GUEST
    assert created["accepted"] is False
    assert created["responded_at"] is None
    row = db.fetch_one(
        conn, "SELECT token, created_by_id FROM workspace_member_invites WHERE id = %s",
        (created["id"],))
    assert row["token"] == ""
    assert str(row["created_by_id"]) == seed["owner"]["id"]
    # Explicit role accepted.
    created2 = http.post(owner_key, url,
                         json={"email": f"i13-admin-{tag}@example.com",
                               "role": db.ADMIN}, expect=201).json()
    assert created2["role"] == db.ADMIN

    # Validation: email required; malformed email; bad role; duplicate with
    # bad role reports only the field error (PIDASHCONV-1392).
    r = http.post(owner_key, url, json={}, expect=400)
    assert r.json() == EMAIL_REQUIRED
    r = http.post(owner_key, url, json={"email": "not-an-email"}, expect=400)
    assert "email" in r.json()
    r = http.post(owner_key, url, json={"email": f"i13-r-{tag}@example.com",
                                        "role": 99}, expect=400)
    assert r.json() == {"role": ['"99" is not a valid choice.']}
    r = http.post(owner_key, url, json={"email": inv["email"], "role": 99}, expect=400)
    assert r.json() == {"role": ['"99" is not a valid choice.']}
    r = http.post(owner_key, url, json={"email": inv["email"], "role": db.MEMBER},
                  expect=400)
    assert r.json() == {"non_field_errors": ["Email already invited"]}
    # Non-dict body.
    r = http.post(owner_key, url, json=[], expect=400)
    assert r.json() == {
        "non_field_errors": ["Invalid data. Expected a dictionary, but got list."]
    }

    # Read probe.
    stats = _StatsDb()
    if not dbstats.available(stats):
        print("PILOT_MEASURE v1_invitation_list queries=skipped median_ms=skipped")
        return
    _, queries, median_ms, _ = _measure(owner_key, url, stats)
    print(f"PILOT_MEASURE v1_invitation_list queries={queries} median_ms={median_ms:.2f}")
    assert 0 < queries <= 200
    assert median_ms <= 5000.0


def test_invitation_detail_get_patch_delete_and_errors(seed, conn):
    ws = _fresh_ws(seed, conn, extra=[(seed["member"], db.MEMBER)])
    url = _invites_url(ws)
    owner_key = seed["keys"][INVITES_KEY]
    tag = db.new_tag()
    inv = db.create_invite(conn, ws["id"], tag, created_by_id=seed["owner"]["id"])
    detail = f"{url}{inv['id']}/"

    # Get: 200 with exact shape; workspace member denied; anon 401.
    body = http.get(owner_key, detail).json()
    assert set(body.keys()) == INVITE_KEYS
    assert body["email"] == inv["email"]
    assert http.get(seed["keys"]["member_self"], detail,
                    expect=403).json() == CLASS_DENIAL
    assert http.get(None, detail, expect=401).json() == UNAUTH

    # PATCH role; truthy email is immutable; falsy email validated; non-dict
    # body 500s (AttributeError on request.data.get); bad role validated.
    patched = http.patch(owner_key, detail, json={"role": db.GUEST}).json()
    assert patched["role"] == db.GUEST
    assert set(patched.keys()) == INVITE_KEYS
    r = http.patch(owner_key, detail,
                   json={"email": f"i13-changed-{tag}@example.com"}, expect=400)
    assert r.json() == {
        "error": "Email cannot be updated after invite is created.",
        "code": "EMAIL_CANNOT_BE_UPDATED",
    }
    # Even the unchanged email is rejected while truthy.
    r = http.patch(owner_key, detail, json={"email": inv["email"]}, expect=400)
    assert r.json()["code"] == "EMAIL_CANNOT_BE_UPDATED"
    # Empty-string email skips the guard and fails field validation.
    r = http.patch(owner_key, detail, json={"email": ""}, expect=400)
    assert "email" in r.json()
    r = http.patch(owner_key, detail, json={"role": 99}, expect=400)
    assert r.json() == {"role": ['"99" is not a valid choice.']}
    r = http.patch(owner_key, detail, json=[], expect=500)
    assert r.json() == SERVER_ERROR
    # Empty object is a no-op 200.
    assert http.patch(owner_key, detail, json={}).json()["id"] == inv["id"]
    assert http.patch(seed["keys"]["member_self"], detail, json={"role": db.MEMBER},
                      expect=403).json() == CLASS_DENIAL

    # Missing pk / non-UUID pk / foreign invite.
    assert http.get(owner_key, f"{url}{_uuid.uuid4()}/", expect=404).json() \
        == INVITE_NOT_FOUND
    assert http.get(owner_key, f"{url}not-a-uuid/", expect=400).json() == INVALID_DETAIL
    assert http.patch(owner_key, f"{url}{_uuid.uuid4()}/", json={"role": db.GUEST},
                      expect=404).json() == INVITE_NOT_FOUND
    inv_b = db.create_invite(conn, seed["ws_b"]["id"], tag + "b",
                             created_by_id=seed["owner_b"]["id"])
    assert http.get(owner_key, f"{url}{inv_b['id']}/", expect=404).json() \
        == INVITE_NOT_FOUND

    # DELETE soft-deletes; missing -> 404; accepted / responded guards.
    http.delete(owner_key, detail, expect=204)
    row = db.fetch_one(
        conn, "SELECT deleted_at, updated_by_id FROM workspace_member_invites"
        " WHERE id = %s", (inv["id"],))
    assert row["deleted_at"] is not None
    assert str(row["updated_by_id"]) == seed["owner"]["id"]
    assert http.get(owner_key, detail, expect=404).json() == INVITE_NOT_FOUND
    assert http.delete(owner_key, detail, expect=404).json() == INVITE_NOT_FOUND
    assert http.delete(seed["keys"]["member_self"], detail,
                       expect=403).json() == CLASS_DENIAL
    assert http.delete(None, detail, expect=401).json() == UNAUTH

    acc = db.create_invite(conn, ws["id"], tag + "acc",
                           created_by_id=seed["owner"]["id"])
    responded = db.create_invite(conn, ws["id"], tag + "resp",
                                 created_by_id=seed["owner"]["id"])
    with conn.cursor() as cur:
        cur.execute(
            "UPDATE workspace_member_invites SET accepted = true,"
            " responded_at = now() WHERE id = %s", (acc["id"],))
        cur.execute(
            "UPDATE workspace_member_invites SET responded_at = now()"
            " WHERE id = %s", (responded["id"],))
    conn.commit()
    r = http.delete(owner_key, f"{url}{acc['id']}/", expect=400)
    assert r.json() == {"error": "Invite already accepted",
                        "code": "INVITE_ALREADY_ACCEPTED"}
    r = http.delete(owner_key, f"{url}{responded['id']}/", expect=400)
    assert r.json() == {"error": "Invite already responded",
                        "code": "INVITE_ALREADY_RESPONDED"}

    # Read probe (detail): a fresh live invite, since anything else has been
    # soft-deleted or responded to above.
    probe = db.create_invite(conn, ws["id"], tag + "probe",
                             created_by_id=seed["owner"]["id"])
    stats = _StatsDb()
    if not dbstats.available(stats):
        print("PILOT_MEASURE v1_invitation_get queries=skipped median_ms=skipped")
        return
    _, queries, median_ms, _ = _measure(
        owner_key, f"{url}{probe['id']}/", stats)
    print(f"PILOT_MEASURE v1_invitation_get queries={queries} median_ms={median_ms:.2f}")
    assert 0 < queries <= 200
    assert median_ms <= 5000.0


# ---------------------------------------------------------------------------
# Concurrent guards
# ---------------------------------------------------------------------------


def _run_concurrently(fn_a, fn_b):
    barrier = threading.Barrier(2)
    results = {}

    def run(key, fn):
        barrier.wait(timeout=10)
        try:
            results[key] = fn()
        except Exception as exc:  # pragma: no cover - surfaced by assert
            results[key] = exc

    threads = [
        threading.Thread(target=run, args=("a", fn_a)),
        threading.Thread(target=run, args=("b", fn_b)),
    ]
    for t in threads:
        t.start()
    for t in threads:
        t.join(timeout=30)
    assert set(results) == {"a", "b"}, f"concurrent workers did not finish: {results}"
    return results["a"], results["b"]


def _raw(api_key, method, url, payload=None):
    with http.client(api_key) as client:
        r = client.request(method, url, json=payload)
    return r.status_code, r.json() if r.content else None


def test_concurrent_state_create_same_name_one_wins(seed, conn):
    ws = _fresh_ws(seed, conn)
    states_key = seed["keys"][STATES_KEY]
    project = _new_project(seed, ws, "RaceState")
    url = _states_url(ws, project["id"])
    name = f"I13 Race {db.new_tag()}"
    payload = {"name": name, "color": "#00ff00", "group": "backlog"}

    a, b = _run_concurrently(
        lambda: _raw(states_key, "POST", url, payload),
        lambda: _raw(states_key, "POST", url, payload),
    )
    statuses = sorted([a[0], b[0]])
    assert statuses == [200, 409], (a, b)
    winner = a if a[0] == 200 else b
    loser = b if a[0] == 200 else a
    assert loser[1] == {"error": STATE_DUP_CREATE, "id": winner[1]["id"]}
    rows = db.fetch_one(
        conn, "SELECT count(*) AS n FROM states WHERE project_id = %s"
        " AND name = %s AND deleted_at IS NULL", (project["id"], name))
    assert rows["n"] == 1


def test_concurrent_project_member_add_same_member_one_wins(seed, conn):
    ws = _fresh_ws(seed, conn)
    members_key = seed["keys"][MEMBERS_KEY]
    project = _new_project(seed, ws, "RaceMember")
    url = _members_url(ws, project["id"])
    target, _ = _fresh_user(seed, conn, ws, db.MEMBER, "race")
    payload = {"member": target["id"], "role": db.MEMBER}

    a, b = _run_concurrently(
        lambda: _raw(members_key, "POST", url, payload),
        lambda: _raw(members_key, "POST", url, payload),
    )
    statuses = sorted([a[0], b[0]])
    assert statuses == [201, 400], (a, b)
    loser = b if a[0] == 201 else a
    assert loser[1] == INVALID_PAYLOAD
    rows = db.fetch_one(
        conn, "SELECT count(*) AS n FROM project_members WHERE project_id = %s"
        " AND member_id = %s AND is_active = true", (project["id"], target["id"]))
    assert rows["n"] == 1


def test_concurrent_invitation_create_same_email_one_row(seed, conn):
    ws = _fresh_ws(seed, conn)
    owner_key = seed["keys"][INVITES_KEY]
    url = _invites_url(ws)
    email = f"i13-race-{db.new_tag()}@example.com"
    payload = {"email": email, "role": db.MEMBER}

    a, b = _run_concurrently(
        lambda: _raw(owner_key, "POST", url, payload),
        lambda: _raw(owner_key, "POST", url, payload),
    )
    # Both requests pass the pre-check under concurrency; the unique index
    # lets exactly one insert win and the loser answers 400 BadPayload.
    assert sorted([a[0], b[0]]) == [201, 400], (a, b)
    loser = b if a[0] == 201 else a
    # The loser either hits the pre-check after the winner commits (field
    # error) or the unique index (BadPayload).
    assert loser[1] in (INVALID_PAYLOAD,
                        {"non_field_errors": ["Email already invited"]})
    rows = db.fetch_one(
        conn, "SELECT count(*) AS n FROM workspace_member_invites"
        " WHERE workspace_id = %s AND email = %s AND deleted_at IS NULL",
        (ws["id"], email))
    assert rows["n"] == 1

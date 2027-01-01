"""Read pilot (I-06 / UOP-89): pin web ``issue.get`` and ``issue.list``.

Pins today's responses, permission outcomes, query count and timing for the
web issue-detail and issue-list endpoints before they move onto the shared
read operations. Seeded world: see ``app_issues.conftest`` (IS with
guest_view_all on, I1..I5 incl. draft I4/archived I5; IS2 with guest_view_all
off, J1 admin-owned and J2 guest-owned).

The query-count and timing probes print ``PILOT_MEASURE`` lines and assert
only generous ceilings, so the same tests stay green when the operation
removes statements; the report reads the before/after numbers from the
printed lines.
"""

import time
import uuid

import httpx
import psycopg
import pytest
from psycopg.rows import dict_row

from _harness import dbstats
from _harness.diffs import expect, is_rust
from _harness.auth import authed_client, forge_session_key, get_secret_key

from .conftest import (
    ISSUE_COLUMNS,
    NOW,
    PASSWORD_FIELD,
    USER_COLUMNS,
    _issue_row,
    _user_row,
)
from .test_issue_core import LIST_KEYS, RETRIEVE_KEYS

pytestmark = pytest.mark.contract

FORBIDDEN = {"error": "You don't have the required permissions."}
GUEST_VIEW = {"error": "You are not allowed to view this issue"}
NOT_FOUND = {"error": "The required object does not exist."}
ANON = {"detail": "Authentication credentials were not provided."}

LITE_KEYS = {
    "id", "sequence_id", "name", "description_html", "sort_order",
    "project_id", "created_at", "updated_at", "created_by", "updated_by",
    "is_draft", "is_epic", "is_intake", "is_synced", "archived_at",
}


def _base(ws, pid):
    return f"/api/workspaces/{ws}/projects/{pid}"


def _issue(ws, pid, iid):
    return f"{_base(ws, pid)}/issues/{iid}/"


def _ident(ws, tail):
    return f"/api/workspaces/{ws}/work-items/{tail}/"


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


@pytest.fixture()
def pilot_extra(seed, db_conn, base_url):
    """Extra users/issues for the access-rule matrix.

    * ``pcreator``: active workspace member, NOT a project member; created
      issue PC (IS-10) — web retrieve admits the creator.
    * ``pwsadmin``: workspace ADMIN, NOT a project member of IS.
    * ``pinactive``: active project member whose user row is deactivated.
    """
    ids = {
        "pcreator": str(uuid.uuid4()),
        "pwsadmin": str(uuid.uuid4()),
        "pinactive": str(uuid.uuid4()),
        "issue_pc": str(uuid.uuid4()),
    }
    secret = get_secret_key()
    with db_conn.cursor() as cur:
        for key, name, active in (
            ("pcreator", "is_pilot_creator", True),
            ("pwsadmin", "is_pilot_wsadmin", True),
            ("pinactive", "is_pilot_inactive", False),
        ):
            row = list(_user_row(ids[key], name, f"{name}@example.com", name))
            # is_active is column index 15 in USER_COLUMNS.
            row[15] = active
            cur.execute(
                "INSERT INTO users (%s) VALUES (%s)"
                % (USER_COLUMNS, ",".join(["%s"] * len(row))),
                row,
            )
        for key, role in (("pcreator", 15), ("pwsadmin", 20), ("pinactive", 15)):
            cur.execute(
                "INSERT INTO workspace_members (created_at, updated_at, id, role,"
                " member_id, workspace_id, view_props, default_props, issue_props,"
                " is_active, explored_features, getting_started_checklist, tips)"
                " VALUES (%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s)",
                (NOW, NOW, str(uuid.uuid4()), role, ids[key], seed["ws"],
                 "{}", "{}", "{}", True, "{}", "{}", "{}"),
            )
        cur.execute(
            "INSERT INTO project_members (created_at, updated_at, id, role,"
            " member_id, project_id, workspace_id, view_props, default_props,"
            " sort_order, preferences, is_active)"
            " VALUES (%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s)",
            (NOW, NOW, str(uuid.uuid4()), 15, ids["pinactive"], seed["project"],
             seed["ws"], "{}", "{}", 0.0, "{}", True),
        )
        cur.execute(
            "INSERT INTO issues (%s) VALUES (%s)"
            % (ISSUE_COLUMNS, ",".join(["%s"] * 19)),
            _issue_row(ids["issue_pc"], "PC creator issue", "medium", 10,
                       ids["pcreator"], seed["project"], seed["state_backlog"],
                       seed["ws"]),
        )
        sessions = {}
        for key in ("pcreator", "pwsadmin", "pinactive"):
            sessions[key] = forge_session_key(
                db_conn, user_id=ids[key], password_field=PASSWORD_FIELD,
                secret=secret,
            )
    handles = {
        key: authed_client(base_url, sessions[key])
        for key in ("pcreator", "pwsadmin", "pinactive")
    }
    yield {"ids": ids, "clients": handles}
    for handle in handles.values():
        handle.close()
    with db_conn.cursor() as cur:
        cur.execute(
            "DELETE FROM sessions WHERE user_id = ANY(%s)", (list(ids.values()),)
        )
        cur.execute("DELETE FROM issues WHERE id = %s", (ids["issue_pc"],))
        cur.execute(
            "DELETE FROM project_members WHERE member_id = ANY(%s)",
            ([ids["pcreator"], ids["pwsadmin"], ids["pinactive"]],),
        )
        cur.execute(
            "DELETE FROM workspace_members WHERE member_id = ANY(%s)",
            ([ids["pcreator"], ids["pwsadmin"], ids["pinactive"]],),
        )
        cur.execute(
            "DELETE FROM users WHERE id = ANY(%s)",
            ([ids["pcreator"], ids["pwsadmin"], ids["pinactive"]],),
        )


# ---------------------------------------------------------------------------
# Responses
# ---------------------------------------------------------------------------

def test_web_get_response_contract(clients, seed):
    admin = clients["admin"]
    ws, pid = seed["ws_slug"], seed["project"]
    i1, i4, i5 = seed["issue1"], seed["issue4"], seed["issue5"]

    detail = admin.get(_issue(ws, pid, i1))
    assert detail.status_code == 200, detail.text
    body = detail.json()
    assert set(body) == RETRIEVE_KEYS
    assert body["id"] == i1
    assert body["name"] == "I1 parent"
    assert body["priority"] == "high"
    assert body["sequence_id"] == 1
    assert body["project_id"] == pid
    assert body["relations_summary"]["blocked_by"] == [
        {"identifier": "IS-3", "state": "IS Done", "state_group": "completed"}
    ]
    assert body["has_open_blockers"] is False

    full = admin.get(_ident(ws, "IS-1"))
    assert full.status_code == 200, full.text
    full_body = full.json()
    assert full_body["id"] == i1
    assert full_body["name"] == "I1 parent"
    assert full_body["sequence_id"] == 1
    assert full_body["project_id"] == pid
    assert full_body["is_intake"] is False
    assert full_body["relations_summary"]["blocked_by"] == [
        {"identifier": "IS-3", "state": "IS Done", "state_group": "completed"}
    ]

    lite = admin.get(_ident(ws, "IS-1") + "?lite=true")
    assert lite.status_code == 200, lite.text
    lite_body = lite.json()
    assert set(lite_body) == LITE_KEYS
    assert lite_body["id"] == i1
    assert lite_body["sequence_id"] == 1

    # Draft and archived issues are retrievable on both web get routes.
    draft = admin.get(_issue(ws, pid, i4)).json()
    assert draft["id"] == i4 and draft["is_draft"] is True
    assert admin.get(_ident(ws, "IS-4")).json()["id"] == i4
    archived = admin.get(_issue(ws, pid, i5)).json()
    assert archived["id"] == i5 and archived["archived_at"] is not None
    assert admin.get(_ident(ws, "IS-5")).json()["id"] == i5

    missing = admin.get(
        _issue(ws, pid, "00000000-0000-0000-0000-000000000000"))
    assert missing.status_code == 404 and missing.json() == NOT_FOUND
    missing_ident = admin.get(_ident(ws, "IS-999"))
    assert missing_ident.status_code == 404
    assert missing_ident.json() == NOT_FOUND
    bad_ident = admin.get(_ident(ws, "IS-abc"))
    assert bad_ident.status_code == 400
    assert bad_ident.json() == {"error": "Invalid issue identifier"}


def test_web_list_response_contract(clients, seed):
    admin = clients["admin"]
    guest = clients["guest"]
    ws, pid = seed["ws_slug"], seed["project"]
    pid2 = seed["project2"]
    i1, i2, i3 = seed["issue1"], seed["issue2"], seed["issue3"]
    j1, j2 = seed["j1"], seed["j2"]

    listing = admin.get(f"{_base(ws, pid)}/issues/")
    assert listing.status_code == 200, listing.text
    body = listing.json()
    assert set(body) == {
        "grouped_by", "sub_grouped_by", "total_count", "next_cursor",
        "prev_cursor", "next_page_results", "prev_page_results", "count",
        "total_pages", "total_results", "extra_stats", "results",
    }
    assert body["total_count"] == 3
    assert {r["id"] for r in body["results"]} == {i1, i2, i3}

    detail = admin.get(f"{_base(ws, pid)}/issues-detail/")
    assert detail.status_code == 200
    detail_body = detail.json()
    assert detail_body["total_count"] == 3
    assert {r["id"] for r in detail_body["results"]} == {i1, i2, i3}

    v2 = admin.get(f"{_base(ws, pid)}/v2/issues/")
    assert v2.status_code == 200
    v2_body = v2.json()
    assert v2_body["total_results"] == 3
    assert {r["id"] for r in v2_body["results"]} == {i1, i2, i3}

    flat = admin.get(f"{_base(ws, pid)}/issues/list/?issues={i1},{i2}")
    assert flat.status_code == 200, flat.text
    rows = flat.json()
    assert {r["id"] for r in rows} == {i1, i2}
    for row in rows:
        assert set(row) == LIST_KEYS

    # Guest scoping on IS2 (guest_view_all_features off): J1 is admin-owned,
    # J2 is guest-owned.
    scoped = guest.get(f"{_base(ws, pid2)}/issues/").json()
    assert scoped["total_count"] == 1
    assert [r["id"] for r in scoped["results"]] == [j2]
    scoped_detail = guest.get(f"{_base(ws, pid2)}/issues-detail/").json()
    assert [r["id"] for r in scoped_detail["results"]] == [j2]
    scoped_v2 = guest.get(f"{_base(ws, pid2)}/v2/issues/").json()
    assert [r["id"] for r in scoped_v2["results"]] == [j2]
    # Guest read scope on the flat by-id path (DR-73 / DIFF-105): the
    # shared operation restricts a guest whose project has
    # guest_view_all_features off to their own issues.
    scoped_flat = guest.get(
        f"{_base(ws, pid2)}/issues/list/?issues={j1},{j2}")
    assert scoped_flat.status_code == 200, scoped_flat.text
    assert {r["id"] for r in scoped_flat.json()} == expect(
        "DIFF-105", django={j1, j2}, rust={j2})
    # guest_view_all_features on (IS): the guest sees the whole project.
    unscoped = guest.get(f"{_base(ws, pid)}/issues/").json()
    assert unscoped["total_count"] == 3


# ---------------------------------------------------------------------------
# Permission outcomes
# ---------------------------------------------------------------------------

def test_web_get_permission_outcomes(clients, seed, pilot_extra):
    admin, member, guest = clients["admin"], clients["member"], clients["guest"]
    outsider = clients["outsider"]
    ws, pid = seed["ws_slug"], seed["project"]
    pid2, other_ws = seed["project2"], seed["other_slug"]
    i1, j1, j2 = seed["issue1"], seed["j1"], seed["j2"]
    extra = pilot_extra["clients"]
    ids = pilot_extra["ids"]

    with httpx.Client(base_url=admin.base_url, timeout=10) as anon:
        for url in (
            _issue(ws, pid, i1),
            _ident(ws, "IS-1"),
        ):
            resp = anon.get(url)
            assert resp.status_code == 401, url
            assert resp.json() == ANON

    for client in (admin, member, guest):
        assert client.get(_issue(ws, pid, i1)).status_code == 200
        assert client.get(_ident(ws, "IS-1")).status_code == 200

    # Guest without guest_view_all: own issue only.
    g1 = guest.get(_issue(ws, pid2, j1))
    assert g1.status_code == 403 and g1.json() == GUEST_VIEW
    assert guest.get(_issue(ws, pid2, j2)).status_code == 200
    g2 = guest.get(_ident(ws, "IS2-1"))
    assert g2.status_code == 403 and g2.json() == GUEST_VIEW
    assert guest.get(_ident(ws, "IS2-2")).status_code == 200

    # Creator bypass applies on both routes: web retrieve and the identifier
    # (DR-74 / DIFF-104; workspace member, no project row).
    pcreator = extra["pcreator"]
    assert pcreator.get(
        _issue(ws, pid, ids["issue_pc"])).status_code == 200
    denied = pcreator.get(_issue(ws, pid, i1))
    assert denied.status_code == 403 and denied.json() == FORBIDDEN
    ident = pcreator.get(_ident(ws, "IS-10"))
    assert ident.status_code == expect("DIFF-104", django=403, rust=200), ident.text
    if is_rust():
        assert ident.json()["id"] == ids["issue_pc"]

    # Workspace admin with no project membership is denied on both routes.
    pwsadmin = extra["pwsadmin"]
    denied = pwsadmin.get(_issue(ws, pid, i1))
    assert denied.status_code == 403 and denied.json() == FORBIDDEN
    ident = pwsadmin.get(_ident(ws, "IS-1"))
    assert ident.status_code == 403 and ident.json() == GUEST_VIEW

    # Deactivated user: session auth refuses (anonymous 401).
    pinactive = extra["pinactive"]
    for url in (_issue(ws, pid, i1), _ident(ws, "IS-1")):
        resp = pinactive.get(url)
        assert resp.status_code == 401, url
        assert resp.json() == ANON

    # Other tenant: forbidden on the other workspace's routes; own workspace
    # path cannot see the foreign issue or identifier.
    denied = outsider.get(_issue(ws, pid, i1))
    assert denied.status_code == 403 and denied.json() == FORBIDDEN
    ident = outsider.get(_ident(ws, "IS-1"))
    assert ident.status_code == 403 and ident.json() == GUEST_VIEW
    foreign = outsider.get(_issue(other_ws, seed["other_project"], i1))
    assert foreign.status_code == 404 and foreign.json() == NOT_FOUND
    foreign_ident = outsider.get(_ident(other_ws, "IS-1"))
    assert foreign_ident.status_code == 404
    assert foreign_ident.json() == NOT_FOUND


def test_web_list_permission_outcomes(clients, seed, pilot_extra):
    admin, member, guest = clients["admin"], clients["member"], clients["guest"]
    outsider = clients["outsider"]
    ws, pid, pid2 = seed["ws_slug"], seed["project"], seed["project2"]
    i1 = seed["issue1"]
    extra = pilot_extra["clients"]

    list_urls = [
        f"{_base(ws, pid)}/issues/",
        f"{_base(ws, pid)}/issues-detail/",
        f"{_base(ws, pid)}/v2/issues/",
        f"{_base(ws, pid)}/issues/list/?issues={i1}",
    ]
    with httpx.Client(base_url=admin.base_url, timeout=10) as anon:
        for url in list_urls:
            resp = anon.get(url)
            assert resp.status_code == 401, url
            assert resp.json() == ANON

    for client in (admin, member, guest):
        for url in list_urls:
            assert client.get(url).status_code == 200, url

    for client in (outsider, extra["pcreator"], extra["pwsadmin"]):
        for url in list_urls:
            resp = client.get(url)
            assert resp.status_code == 403, url
            assert resp.json() == FORBIDDEN

    for url in list_urls:
        resp = extra["pinactive"].get(url)
        assert resp.status_code == 401, url
        assert resp.json() == ANON

    # Member of no project in the other workspace.
    other = outsider.get(f"{_base(ws, pid2)}/issues/")
    assert other.status_code == 403 and other.json() == FORBIDDEN


# ---------------------------------------------------------------------------
# Query count and timing
# ---------------------------------------------------------------------------

def _measure(client, url, stats, runs=5):
    for _ in range(2):
        assert client.get(url).status_code == 200, url
    counts = []
    times = []
    last = None
    for _ in range(runs):
        before = dbstats.snapshot(stats)
        started = time.perf_counter()
        last = client.get(url)
        times.append((time.perf_counter() - started) * 1000.0)
        delta = dbstats.delta(stats, before)
        counts.append(sum(delta.values()))
        assert last.status_code == 200, url
    counts.sort()
    times.sort()
    return (
        last,
        counts[len(counts) // 2],
        times[len(times) // 2],
        counts,
    )


def test_web_get_query_count_and_timing(clients, seed, db_conn):
    stats = _StatsDb(db_conn)
    if not dbstats.available(stats):
        pytest.skip("pg_stat_statements not preloaded: statement counting impossible")
    admin = clients["admin"]
    ws, pid = seed["ws_slug"], seed["project"]
    i1 = seed["issue1"]
    probes = (
        ("web_get_retrieve", _issue(ws, pid, i1)),
        ("web_get_identifier", _ident(ws, "IS-1")),
        ("web_get_identifier_lite", _ident(ws, "IS-1") + "?lite=true"),
    )
    for name, url in probes:
        _, queries, median_ms, samples = _measure(admin, url, stats)
        print(
            f"PILOT_MEASURE {name} queries={queries} median_ms={median_ms:.1f} "
            f"samples={samples}"
        )
        assert queries > 0
        assert queries <= 200, (name, queries)
        assert median_ms <= 5000.0, (name, median_ms)


def test_web_list_query_count_and_timing(clients, seed, db_conn):
    stats = _StatsDb(db_conn)
    if not dbstats.available(stats):
        pytest.skip("pg_stat_statements not preloaded: statement counting impossible")
    admin = clients["admin"]
    ws, pid = seed["ws_slug"], seed["project"]
    i1, i2, i3 = seed["issue1"], seed["issue2"], seed["issue3"]
    probes = (
        ("web_list_project", f"{_base(ws, pid)}/issues/"),
        ("web_list_detail", f"{_base(ws, pid)}/issues-detail/"),
        ("web_list_v2", f"{_base(ws, pid)}/v2/issues/"),
        ("web_list_flat", f"{_base(ws, pid)}/issues/list/?issues={i1},{i2},{i3}"),
    )
    for name, url in probes:
        _, queries, median_ms, samples = _measure(admin, url, stats)
        print(
            f"PILOT_MEASURE {name} queries={queries} median_ms={median_ms:.1f} "
            f"samples={samples}"
        )
        assert queries > 0
        assert queries <= 300, (name, queries)
        assert median_ms <= 5000.0, (name, median_ms)

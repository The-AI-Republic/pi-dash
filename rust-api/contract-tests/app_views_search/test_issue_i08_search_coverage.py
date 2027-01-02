"""I-08 coverage: pin web ``issue.search`` (``search-issues``) before it
moves onto a shared read operation.

Pins the response shape, permission outcomes (guest scope, non-member,
archived rows/project, tenant isolation), the open PB rows and the query
count/timing probe.
"""

import time

import pytest
from psycopg.rows import dict_row

from _harness import dbstats

from .conftest import session_headers
from .test_search import PROJECT_SEARCH_KEYS

pytestmark = pytest.mark.contract

ANON = {"detail": "Authentication credentials were not provided."}
PROJECT_NOT_FOUND = {"detail": "Project not found"}
SERVER_ERROR = {"error": "Something went wrong please try again later"}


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


def _measure(api, url, headers, stats, runs=5):
    for _ in range(2):
        assert api.get(url, headers=headers).status_code == 200, url
    counts, times = [], []
    last = None
    for _ in range(runs):
        before = dbstats.snapshot(stats)
        started = time.perf_counter()
        last = api.get(url, headers=headers)
        times.append((time.perf_counter() - started) * 1000.0)
        counts.append(sum(dbstats.delta(stats, before).values()))
        assert last.status_code == 200, url
    counts.sort()
    times.sort()
    return last, counts[len(counts) // 2], times[len(times) // 2], counts


def _search_url(tenant, project_id):
    return (
        f"/api/workspaces/{tenant['workspace']['slug']}"
        f"/projects/{project_id}/search-issues/"
    )


@pytest.fixture()
def search_world(seed, secret, tenant_a, project_a, auth_a):
    """Owner + guest + non-member, with owner/guest/archived/draft rows."""
    ws = tenant_a["workspace"]["id"]
    slug = tenant_a["workspace"]["slug"]
    guest = seed.user()
    seed.member(ws, guest["id"], role=5)
    seed.project_member(project_a, ws, guest["id"], role=5)
    guest_headers = session_headers(seed, guest, guest["password"], secret)
    nonmember = seed.user()
    seed.member(ws, nonmember["id"], role=15)
    nonmember_headers = session_headers(
        seed, nonmember, nonmember["password"], secret)

    owner_issue = seed.issue(ws, project_a, name="zephyr owner issue")
    guest_issue = seed.issue(ws, project_a, name="zephyr guest issue")
    archived_issue = seed.issue(ws, project_a, name="zephyr archived issue")
    draft_issue = seed.issue(ws, project_a, name="zephyr draft issue")
    with seed.conn.cursor() as cur:
        cur.execute(
            "UPDATE issues SET created_by_id = %s WHERE id = %s",
            (guest["id"], guest_issue),
        )
        cur.execute(
            "UPDATE issues SET archived_at = now() WHERE id = %s",
            (archived_issue,),
        )
        cur.execute(
            "UPDATE issues SET is_draft = true WHERE id = %s", (draft_issue,)
        )

    archived_project = seed.project(ws)
    seed.project_member(archived_project, ws, tenant_a["user"]["id"], role=20)
    archived_project_issue = seed.issue(
        ws, archived_project, name="zephyr archived project issue")
    with seed.conn.cursor() as cur:
        cur.execute(
            "UPDATE projects SET archived_at = now() WHERE id = %s",
            (archived_project,),
        )
    return {
        "ws": ws,
        "slug": slug,
        "guest": guest,
        "guest_headers": guest_headers,
        "nonmember": nonmember,
        "nonmember_headers": nonmember_headers,
        "owner_issue": owner_issue,
        "guest_issue": guest_issue,
        "archived_issue": archived_issue,
        "draft_issue": draft_issue,
        "archived_project": archived_project,
        "archived_project_issue": archived_project_issue,
        "auth_a": auth_a,
    }


def test_web_issue_search_response_and_scoping(
    api, seed, tenant_a, project_a, search_world
):
    headers = search_world["auth_a"]
    response = api.get(
        _search_url(tenant_a, project_a), headers=headers,
        params={"search": "zephyr"},
    )
    assert response.status_code == 200, response.text
    body = response.json()
    assert isinstance(body, list)
    ids = {row["id"] for row in body}
    assert ids == {
        search_world["owner_issue"], search_world["guest_issue"],
    }, ids
    for row in body:
        assert set(row) == PROJECT_SEARCH_KEYS
    assert search_world["archived_issue"] not in ids
    assert search_world["draft_issue"] not in ids

    # Guest scoping: an active role-5 membership on the URL project narrows
    # to rows the guest created — regardless of guest_view_all_features.
    guest_response = api.get(
        _search_url(tenant_a, project_a), headers=search_world["guest_headers"],
        params={"search": "zephyr"},
    )
    assert guest_response.status_code == 200, guest_response.text
    assert [row["id"] for row in guest_response.json()] == [
        search_world["guest_issue"]]
    with seed.conn.cursor() as cur:
        cur.execute(
            "UPDATE projects SET guest_view_all_features = true WHERE id = %s",
            (project_a,),
        )
    try:
        still_scoped = api.get(
            _search_url(tenant_a, project_a),
            headers=search_world["guest_headers"], params={"search": "zephyr"},
        )
        assert still_scoped.status_code == 200, still_scoped.text
        assert [row["id"] for row in still_scoped.json()] == [
            search_world["guest_issue"]]
    finally:
        with seed.conn.cursor() as cur:
            cur.execute(
                "UPDATE projects SET guest_view_all_features = false"
                " WHERE id = %s",
                (project_a,),
            )

    # A workspace member with no project membership sees no rows.
    nonmember_response = api.get(
        _search_url(tenant_a, project_a),
        headers=search_world["nonmember_headers"], params={"search": "zephyr"},
    )
    assert nonmember_response.status_code == 200, nonmember_response.text
    assert nonmember_response.json() == []

    # Archived project rows never surface.
    archived_response = api.get(
        _search_url(tenant_a, search_world["archived_project"]),
        headers=headers, params={"search": "zephyr"},
    )
    assert archived_response.status_code == 200, archived_response.text
    assert archived_response.json() == []


def test_web_issue_search_permission_failures_and_isolation(
    api, seed, tenant_a, tenant_b, project_a, auth_b, search_world
):
    url = _search_url(tenant_a, project_a)
    anon = api.get(url, params={"search": "zephyr"})
    assert anon.status_code == 401
    assert anon.json() == ANON

    # Tenant isolation: the other tenant's session gets no rows.
    foreign = api.get(url, headers=auth_b, params={"search": "zephyr"})
    assert foreign.status_code == 200, foreign.text
    assert foreign.json() == []

    # Unknown project identifier: 404 resolution detail body (PB-0651).
    unknown = api.get(
        f"/api/workspaces/{tenant_a['workspace']['slug']}"
        f"/projects/NO-SUCH/search-issues/",
        headers=search_world["auth_a"], params={"search": "zephyr"},
    )
    assert unknown.status_code == 404, unknown.text
    assert unknown.json() == PROJECT_NOT_FOUND


def test_web_issue_search_pb_pins(
    api, tenant_a, project_a, search_world
):
    headers = search_world["auth_a"]
    url = _search_url(tenant_a, project_a)
    # PB-0646: sub_issue=true with that issue_id pointing at a well-formed
    # but missing issue raises the reference error -> 500.
    response = api.get(
        url, headers=headers,
        params={
            "search": "zephyr",
            "sub_issue": "true",
            "issue_id": "00000000-0000-0000-0000-000000000000",
        },
    )
    assert response.status_code == 500, response.text
    assert response.json() == SERVER_ERROR


def test_web_issue_search_query_count_and_timing(api, db, search_world, tenant_a, project_a):
    stats = _StatsDb(db)
    if not dbstats.available(stats):
        pytest.skip("pg_stat_statements not preloaded: statement counting impossible")
    url = _search_url(tenant_a, project_a)
    _, queries, median_ms, samples = _measure(
        api, url + "?search=zephyr", search_world["auth_a"], stats)
    print(
        f"PILOT_MEASURE web_issue_search queries={queries} "
        f"median_ms={median_ms:.1f} samples={samples}"
    )
    assert queries > 0
    assert queries <= 200, queries
    assert median_ms <= 5000.0, median_ms

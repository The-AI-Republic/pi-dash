"""Read pilot (I-06 / UOP-89): pin web workspace-wide ``issue.list``.

``GET /api/workspaces/{slug}/issues/`` is the workspace-scoped issue list:
one ordered, limited list across the projects the caller may read inside a
workspace, leaving out projects the caller may not read. Pins today's
response, permission outcomes, query count and timing before the list
moves onto the shared read operation.
"""

import json
import time
from datetime import datetime, timedelta, timezone

import psycopg
import pytest
from psycopg.rows import dict_row

from _harness import dbstats

from .conftest import session_headers
from .test_global_views import PAGINATED_KEYS, VIEW_ISSUE_KEYS

pytestmark = pytest.mark.contract

FORBIDDEN = {"error": "You don't have the required permissions."}
ANON = {"detail": "Authentication credentials were not provided."}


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
def multi_world(seed, secret):
    """One workspace, four projects, six issues.

    * owner: workspace ADMIN, project member of P1, P2 and archived P4.
    * guest: workspace GUEST, project member (role 5) of P1 only; P1 has
      ``guest_view_all_features = false``.
    * P3: a project owner is NOT a member of (only ``other`` is).
    * P4: archived project with an issue that must never appear.
    """
    owner = seed.tenant()
    ws = owner["workspace"]["id"]
    slug = owner["workspace"]["slug"]
    p1 = seed.project(ws)
    p2 = seed.project(ws)
    p3 = seed.project(ws)
    p4 = seed.project(ws)
    seed.project_member(p1, ws, owner["user"]["id"], role=20)
    seed.project_member(p2, ws, owner["user"]["id"], role=20)
    seed.project_member(p4, ws, owner["user"]["id"], role=20)
    other = seed.user()
    seed.member(ws, other["id"], role=20)
    seed.project_member(p3, ws, other["id"], role=20)
    guest = seed.user()
    seed.member(ws, guest["id"], role=5)
    seed.project_member(p1, ws, guest["id"], role=5)

    base = datetime.now(timezone.utc) - timedelta(minutes=10)
    created = {
        "p1_oldest": (p1, base, owner["user"]["id"]),
        "p2_middle": (p2, base + timedelta(minutes=1), owner["user"]["id"]),
        "p1_newer": (p1, base + timedelta(minutes=2), owner["user"]["id"]),
        "guest_own": (p1, base + timedelta(minutes=3), guest["id"]),
        "p3_unreadable": (p3, base + timedelta(minutes=4), other["id"]),
        "p4_archived": (p4, base + timedelta(minutes=5), owner["user"]["id"]),
    }
    ids = {}
    for name, (project_id, when, creator) in created.items():
        issue_id = seed.issue(ws, project_id, name=name, sequence_id=len(ids) + 1)
        ids[name] = issue_id
        with seed.conn.cursor() as cur:
            cur.execute(
                "UPDATE issues SET created_at = %s, updated_at = %s,"
                " created_by_id = %s WHERE id = %s",
                (when, when, creator, issue_id),
            )
    with seed.conn.cursor() as cur:
        cur.execute(
            "UPDATE projects SET archived_at = %s WHERE id = %s",
            (base, p4),
        )
    member_headers = session_headers(
        seed, guest, guest["password"], secret)
    plain_member = seed.user()
    seed.member(ws, plain_member["id"], role=15)
    no_projects_headers = session_headers(
        seed, plain_member, plain_member["password"], secret)
    stranger = seed.user()
    stranger_headers = session_headers(
        seed, stranger, stranger["password"], secret)
    return {
        "workspace": owner["workspace"],
        "owner_id": owner["user"]["id"],
        "slug": slug,
        "projects": {"p1": p1, "p2": p2, "p3": p3, "p4": p4},
        "issues": ids,
        "auth": session_headers(
            seed, owner["user"], owner["user"]["password"], secret),
        "guest_auth": member_headers,
        "no_projects_auth": no_projects_headers,
        "stranger_auth": stranger_headers,
    }


def _url(world, query=""):
    return f"/api/workspaces/{world['slug']}/issues/{query}"


def test_workspace_list_spans_two_projects_excludes_third(api, multi_world):
    world = multi_world
    issues = world["issues"]

    full = api.get(
        _url(world, "?order_by=created_at&per_page=10"),
        headers=world["auth"],
    )
    assert full.status_code == 200, full.text
    body = full.json()
    assert set(body) == PAGINATED_KEYS, sorted(set(body) ^ PAGINATED_KEYS)
    assert body["total_count"] == 4
    ids = [row["id"] for row in body["results"]]
    # One ordered list spanning P1 and P2; P3 (not readable) and archived P4
    # are left out.
    assert ids == [
        issues["p1_oldest"],
        issues["p2_middle"],
        issues["p1_newer"],
        issues["guest_own"],
    ]
    assert issues["p3_unreadable"] not in ids
    assert issues["p4_archived"] not in ids
    for row in body["results"]:
        assert set(row) == VIEW_ISSUE_KEYS, sorted(set(row) ^ VIEW_ISSUE_KEYS)
    assert [row["project_id"] for row in body["results"]] == [
        world["projects"]["p1"],
        world["projects"]["p2"],
        world["projects"]["p1"],
        world["projects"]["p1"],
    ]

    limited = api.get(
        _url(world, "?order_by=created_at&per_page=2"),
        headers=world["auth"],
    )
    assert limited.status_code == 200, limited.text
    limited_body = limited.json()
    assert limited_body["total_count"] == 4
    assert [row["id"] for row in limited_body["results"]] == [
        issues["p1_oldest"],
        issues["p2_middle"],
    ]


def test_workspace_list_permission_outcomes(api, multi_world):
    world = multi_world
    issues = world["issues"]

    anon = api.get(_url(world))
    assert anon.status_code == 401 and anon.json() == ANON

    stranger = api.get(_url(world), headers=world["stranger_auth"])
    assert stranger.status_code == 403 and stranger.json() == FORBIDDEN

    no_projects = api.get(_url(world), headers=world["no_projects_auth"])
    assert no_projects.status_code == 200, no_projects.text
    assert no_projects.json()["total_count"] == 0
    assert no_projects.json()["results"] == []

    guest = api.get(
        _url(world, "?order_by=created_at&per_page=10"),
        headers=world["guest_auth"],
    )
    assert guest.status_code == 200, guest.text
    guest_body = guest.json()
    assert guest_body["total_count"] == 1
    assert [row["id"] for row in guest_body["results"]] == [
        issues["guest_own"]
    ]


def test_workspace_list_query_count_and_timing(api, multi_world, db):
    stats = _StatsDb(db)
    if not dbstats.available(stats):
        pytest.skip("pg_stat_statements not preloaded: statement counting impossible")
    url = _url(multi_world, "?order_by=created_at&per_page=10")
    headers = multi_world["auth"]
    for _ in range(2):
        assert api.get(url, headers=headers).status_code == 200
    counts, times = [], []
    for _ in range(5):
        before = dbstats.snapshot(stats)
        started = time.perf_counter()
        response = api.get(url, headers=headers)
        times.append((time.perf_counter() - started) * 1000.0)
        counts.append(sum(dbstats.delta(stats, before).values()))
        assert response.status_code == 200
    counts.sort()
    times.sort()
    queries = counts[len(counts) // 2]
    median_ms = times[len(times) // 2]
    print(
        f"PILOT_MEASURE web_list_workspace queries={queries} "
        f"median_ms={median_ms:.1f} samples={counts}"
    )
    assert queries > 0
    assert queries <= 300, queries
    assert median_ms <= 5000.0, median_ms


def test_workspace_list_rich_filter_uses_actor_timezone(api, multi_world, db):
    """I-06 fix: the rich ``filters=`` tree resolves naive datetimes in the
    actor's stored timezone, while the legacy date predicates stay on UTC."""
    world = multi_world
    owner_id = world["owner_id"]
    target = world["issues"]["p1_oldest"]
    with db.cursor() as cur:
        # 2026-05-02 02:00 UTC = 2026-05-01 22:00 in America/New_York.
        cur.execute(
            "UPDATE issues SET created_at = %s, updated_at = %s WHERE id = %s",
            (
                "2026-05-02T02:00:00+00:00",
                "2026-05-02T02:00:00+00:00",
                target,
            ),
        )
        cur.execute(
            "UPDATE users SET user_timezone = %s WHERE id = %s",
            ("America/New_York", owner_id),
        )
    try:
        rich = api.get(
            _url(world),
            params={
                "filters": json.dumps(
                    {"and": [{"created_at": "2026-05-01 22:00:00"}]}
                ),
                "order_by": "created_at",
                "per_page": 10,
            },
            headers=world["auth"],
        )
        assert rich.status_code == 200, rich.text
        assert [row["id"] for row in rich.json()["results"]] == [target]

        legacy = api.get(
            _url(world, "?created_at=2026-05-01;before&order_by=created_at&per_page=10"),
            headers=world["auth"],
        )
        assert legacy.status_code == 200, legacy.text
        assert target not in [row["id"] for row in legacy.json()["results"]]
    finally:
        with db.cursor() as cur:
            cur.execute(
                "UPDATE users SET user_timezone = %s WHERE id = %s",
                ("UTC", owner_id),
            )

"""I-14 coverage: pin the web ``cycle.*`` family before it moves onto
shared operations.

Every case pins today's response shape, permission outcomes (role by role,
creator, workspace admin, non-member, outsider and archived project),
validation precedence, ported-bug pins and tenant isolation. Read probes
print ``PILOT_MEASURE`` lines and assert generous ceilings so the same
tests stay green once the operation removes statements.
"""

import time
import uuid
from datetime import datetime, timedelta, timezone

import httpx
import pytest
from psycopg.rows import dict_row

from _harness import dbstats, env
from _harness.checks import require_keys
from _harness.seed import ADMIN, GUEST, MEMBER

from .conftest import (
    _client_for,
    _create_issue,
    create_cycle_between,
    create_cycle_for,
    create_issue_for,
    cycle_urls,
)
from .test_cycles import (
    ARCHIVED_DETAIL_KEYS,
    CYCLE_CREATE_KEYS,
    CYCLE_DETAIL_KEYS,
    CYCLE_ISSUE_ROW_KEYS,
    CYCLE_LIST_KEYS,
    GENERIC_500,
)

pytestmark = pytest.mark.contract

FORBIDDEN = {"error": "You don't have the required permissions."}
ANON = {"detail": "Authentication credentials were not provided."}
NOT_FOUND = {"error": "The required object does not exist."}
PROJECT_NOT_FOUND = {"detail": "Project not found"}
CYCLE_NOT_FOUND = {"error": "Cycle not found"}
DATE_XOR = {
    "error": "Both start date and end date are either required or are to be null"
}
START_AFTER_END = {"non_field_errors": ["Start date cannot exceed end date"]}
ARCHIVED_UPDATE = {"error": "Archived cycle cannot be updated"}
COMPLETED_UPDATE = {
    "error": "The Cycle has already been completed so it cannot be edited"
}
ARCHIVE_REFUSED = {"error": "Only completed cycles can be archived"}
ISSUES_REQUIRED = {"error": "Issues are required"}
CYCLE_COMPLETED = {
    "error": "The Cycle has already been completed so no new issues can be added"
}
INVALID_PAYLOAD = {"error": "The payload is not valid"}
INVALID_DETAIL = {"error": "Please provide valid detail"}
NEW_CYCLE_REQUIRED = {"error": "New Cycle Id is required"}
DESTINATION_COMPLETED = {
    "error": "The cycle where the issues are transferred is already completed"
}
SOURCE_MISSING = {"error": "Source cycle not found"}
TRANSFER_SUCCESS = {"message": "Success"}

ARCHIVED_LIST_KEYS = {
    "id", "workspace_id", "project_id", "name", "description", "start_date",
    "end_date", "owned_by_id", "view_props", "sort_order", "external_source",
    "external_id", "progress_snapshot", "archived_at", "is_favorite",
    "total_issues", "completed_issues", "cancelled_issues", "started_issues",
    "unstarted_issues", "backlog_issues", "status", "assignee_ids",
}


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


def _past_range(days_ago_start=30, days_ago_end=1):
    today = datetime.now(timezone.utc).date()
    return (
        (today - timedelta(days=days_ago_start)).isoformat(),
        (today - timedelta(days=days_ago_end)).isoformat(),
    )


def fetch_cycle_id(tenant):
    return tenant["cycle"]["id"]


def _set_cycle_creator(tenant, cycle_id, user_id):
    with tenant["seed"].conn.cursor() as cur:
        cur.execute(
            "update cycles set created_by_id=%s, owned_by_id=%s where id=%s",
            (user_id, user_id, cycle_id),
        )


def _set_project_archived(tenant, value=True):
    with tenant["seed"].conn.cursor() as cur:
        if value:
            cur.execute(
                "update projects set archived_at=now() where id=%s",
                (tenant["project"]["id"],),
            )
        else:
            cur.execute(
                "update projects set archived_at=null where id=%s",
                (tenant["project"]["id"],),
            )


def _set_guest_view_all(tenant, value):
    with tenant["seed"].conn.cursor() as cur:
        cur.execute(
            "update projects set guest_view_all_features=%s where id=%s",
            (value, tenant["project"]["id"]),
        )


@pytest.fixture()
def world(make_tenant):
    """Owner tenant plus every actor shape the gates distinguish."""
    owner = make_tenant(role=ADMIN)
    seed = owner["seed"]
    ws_id = owner["workspace"]["id"]
    project_id = owner["project"]["id"]

    def actor(ws_role=None, proj_role=None):
        user = seed.user()
        if ws_role is not None:
            seed.member(ws_id, user["id"], role=ws_role)
        if proj_role is not None:
            seed.project_member(project_id, ws_id, user["id"], role=proj_role)
        return {"user": user, "client": _client_for(seed, user)}

    member = actor(MEMBER, MEMBER)
    guest = actor(GUEST, GUEST)
    wsadmin_guest = actor(ADMIN, GUEST)
    nonmember = actor(MEMBER, None)
    creator_ws_member = actor(MEMBER, None)
    outsider = make_tenant(role=ADMIN)
    handles = [
        member["client"], guest["client"], wsadmin_guest["client"],
        nonmember["client"], creator_ws_member["client"], outsider["client"],
    ]
    urls = cycle_urls(owner)
    cycle_id = owner["cycle"]["id"]
    owner_issue = create_issue_for(owner, name="I14 owner issue")
    owner["seq"][0] += 1
    guest_issue = _create_issue(
        seed, workspace_id=ws_id, project_id=project_id,
        state_id=owner["state"]["id"],
        created_by_id=guest["user"]["id"], name="I14 guest issue",
        sequence_id=owner["seq"][0],
    )
    added = owner["client"].post(
        urls["cycle_issues"](cycle_id),
        json={"issues": [owner_issue["id"], guest_issue["id"]]},
    )
    assert added.status_code == 201, added.text[:500]
    start = datetime.now(timezone.utc) - timedelta(days=30)
    end = datetime.now(timezone.utc) - timedelta(days=2)
    archived = create_cycle_for(
        owner, name="I14 archived", start_date=start, end_date=end,
        archived_at=datetime.now(timezone.utc),
    )
    yield {
        "owner": owner,
        "seed": seed,
        "urls": urls,
        "cycle": cycle_id,
        "owner_issue": owner_issue,
        "guest_issue": guest_issue,
        "archived": archived,
        "member": member,
        "guest": guest,
        "wsadmin_guest": wsadmin_guest,
        "nonmember": nonmember,
        "creator_ws_member": creator_ws_member,
        "outsider": outsider,
    }
    for handle in handles:
        handle.close()


def _read_targets(world):
    urls = world["urls"]
    return {
        "list": urls["cycles"],
        "get": urls["detail"](world["cycle"]),
        "archived_list": urls["archived"],
        "list_issues": urls["cycle_issues"](world["cycle"]),
        "get_issue": urls["cycle_issue_detail"](
            world["cycle"], world["guest_issue"]["id"]
        ),
    }


def _allowed_read_clients(world):
    return {
        "admin": world["owner"]["client"],
        "member": world["member"]["client"],
        "guest": world["guest"]["client"],
        "wsadmin_guest": world["wsadmin_guest"]["client"],
    }


def _denied_read_clients(world):
    return {
        "nonmember": world["nonmember"]["client"],
        "outsider": world["outsider"]["client"],
    }


# ---------------------------------------------------------------------------
# Reads: cycle.list, cycle.get, cycle.archived_list, cycle.list_issues,
# cycle.get_issue
# ---------------------------------------------------------------------------

def test_reads_permission_matrix_and_isolation(world):
    # Guest-scoped reads need guest_view_all_features for a workspace admin
    # with a project GUEST role to see the shared issue target (the guest
    # row scope applies to any project role 5).
    _set_guest_view_all(world["owner"], True)
    targets = _read_targets(world)
    for action, url in targets.items():
        for role, client in _allowed_read_clients(world).items():
            r = client.get(url)
            assert r.status_code == 200, (action, role, r.text[:400])
        for role, client in _denied_read_clients(world).items():
            r = client.get(url)
            assert r.status_code == 403, (action, role, r.text[:400])
            assert r.json() == FORBIDDEN, (action, role)
        with httpx.Client(base_url=env.base_url(), timeout=30) as anon:
            r = anon.get(url)
            assert r.status_code == 401, (action, r.text[:400])
            assert r.json() == ANON
        # Tenant isolation: the owner tenant on the outsider's workspace path
        # is refused.
        outsider_cycle = fetch_cycle_id(world["outsider"])
        cross = world["owner"]["client"].get(
            f"/api/workspaces/{world['outsider']['workspace']['slug']}"
            f"/projects/{world['outsider']['project']['id']}/cycles/{outsider_cycle}/"
        )
        assert cross.status_code == 403, (action, cross.text[:300])
        assert cross.json() == FORBIDDEN


def test_read_shapes_guest_scope_and_archived_project(world):
    urls = world["urls"]
    cycle_id = world["cycle"]

    list_r = world["owner"]["client"].get(urls["cycles"])
    assert list_r.status_code == 200, list_r.text[:500]
    rows = list_r.json()
    assert isinstance(rows, list) and rows
    assert set(rows[0]) == CYCLE_LIST_KEYS
    assert {row["id"] for row in rows} >= {cycle_id}

    get_r = world["owner"]["client"].get(urls["detail"](cycle_id))
    assert get_r.status_code == 200, get_r.text[:500]
    assert set(get_r.json()) == CYCLE_DETAIL_KEYS

    archived_r = world["owner"]["client"].get(urls["archived"])
    assert archived_r.status_code == 200, archived_r.text[:500]
    archived_rows = archived_r.json()
    assert any(row["id"] == world["archived"]["id"] for row in archived_rows)
    assert set(archived_rows[0]) == ARCHIVED_LIST_KEYS

    issues_r = world["owner"]["client"].get(urls["cycle_issues"](cycle_id))
    assert issues_r.status_code == 200, issues_r.text[:500]
    issue_rows = issues_r.json()
    assert set(issue_rows) >= {"results", "total_count"}
    assert issue_rows["total_count"] == 2
    assert CYCLE_ISSUE_ROW_KEYS <= set(issue_rows["results"][0])

    detail_r = world["owner"]["client"].get(
        urls["cycle_issue_detail"](cycle_id, world["owner_issue"]["id"])
    )
    assert detail_r.status_code == 200, detail_r.text[:500]
    assert detail_r.json() == next(
        row for row in issue_rows["results"]
        if row["id"] == world["owner_issue"]["id"]
    )

    # Guest read scope (DR-80 pattern): without guest_view_all_features a
    # guest sees only work items they created, in list and detail; the
    # flag widens both lists to the member view.
    guest = world["guest"]["client"]
    _set_guest_view_all(world["owner"], False)
    scoped = guest.get(urls["cycle_issues"](cycle_id))
    assert scoped.status_code == 200, scoped.text[:500]
    assert [row["id"] for row in scoped.json()["results"]] == [
        world["guest_issue"]["id"]
    ]
    assert scoped.json()["total_count"] == 1
    assert guest.get(
        urls["cycle_issue_detail"](cycle_id, world["guest_issue"]["id"])
    ).status_code == 200
    hidden = guest.get(
        urls["cycle_issue_detail"](cycle_id, world["owner_issue"]["id"])
    )
    assert hidden.status_code == 404, hidden.text[:500]
    assert hidden.json() == NOT_FOUND

    _set_guest_view_all(world["owner"], True)
    widened = guest.get(urls["cycle_issues"](cycle_id))
    assert widened.status_code == 200, widened.text[:500]
    assert {row["id"] for row in widened.json()["results"]} == {
        world["owner_issue"]["id"], world["guest_issue"]["id"]
    }
    assert guest.get(
        urls["cycle_issue_detail"](cycle_id, world["owner_issue"]["id"])
    ).status_code == 200

    # Archived project: the two cycle reads hide the project's cycles (the
    # archived list query also filters `p.archived_at IS NULL`); the
    # issue-list scope filters the archived project to no rows.
    _set_project_archived(world["owner"], True)
    assert world["owner"]["client"].get(urls["cycles"]).json() == []
    assert world["owner"]["client"].get(urls["archived"]).json() == []
    missing = world["owner"]["client"].get(urls["detail"](cycle_id))
    assert missing.status_code == 404, missing.text[:500]
    assert missing.json() == CYCLE_NOT_FOUND
    assert world["owner"]["client"].get(
        urls["cycle_issues"](cycle_id)
    ).json()["results"] == []
    assert world["owner"]["client"].get(
        urls["cycle_issue_detail"](cycle_id, world["owner_issue"]["id"])
    ).status_code == 404
    _set_project_archived(world["owner"], False)


def test_read_query_counts_and_timing(world):
    stats = _StatsDb(world["owner"]["conn"])
    if not dbstats.available(stats):
        pytest.skip("pg_stat_statements not preloaded: statement counting impossible")
    for action, url in _read_targets(world).items():
        _, queries, median_ms, samples = _measure(
            world["owner"]["client"], url, stats
        )
        print(
            f"PILOT_MEASURE web_cycle_{action} queries={queries} "
            f"median_ms={median_ms:.1f} samples={samples}"
        )
        assert queries > 0, action
        assert queries <= 200, (action, queries)
        assert median_ms <= 5000.0, (action, median_ms)


# ---------------------------------------------------------------------------
# cycle.create, cycle.update (PATCH), cycle.delete
# ---------------------------------------------------------------------------

def test_create_and_update_success_validation_and_pb(world):
    owner = world["owner"]
    urls = world["urls"]
    admin = owner["client"]

    # Create success shape, trimmed name and server-invented sort order
    # (PB-0126: min(existing) - 10000 overrides the input).
    created = admin.post(
        urls["cycles"], json={"name": "  I14 create  ", "sort_order": 1.0}
    )
    assert created.status_code == 201, created.text[:500]
    body = created.json()
    assert set(body) == CYCLE_CREATE_KEYS
    assert body["name"] == "I14 create"
    assert body["status"] == "DRAFT"
    assert body["created_by"] == owner["user"]["id"]
    assert body["owned_by_id"] == owner["user"]["id"]
    assert body["sort_order"] == 55535.0

    # Validation: blank name rejects, date XOR and start<=end.
    blank = admin.post(urls["cycles"], json={"name": "   "})
    assert blank.status_code == 400, blank.text[:500]
    assert blank.json() == {"name": ["This field may not be blank."]}
    half = admin.post(
        urls["cycles"], json={"name": "I14 half", "start_date": "2026-01-01"}
    )
    assert half.status_code == 400
    assert half.json() == DATE_XOR
    bad_range = admin.post(
        urls["cycles"],
        json={
            "name": "I14 bad",
            "start_date": "2026-06-01",
            "end_date": "2026-01-01",
        },
    )
    assert bad_range.status_code == 400
    assert bad_range.json() == START_AFTER_END

    # Update success shape.
    patched = admin.patch(
        urls["detail"](body["id"]), json={"name": "I14 renamed"}
    )
    assert patched.status_code == 200, patched.text[:500]
    assert set(patched.json()) == CYCLE_CREATE_KEYS
    assert patched.json()["name"] == "I14 renamed"

    # PATCH on a missing pk: generic 500 (PB-0122).
    missing = admin.patch(
        urls["detail"](str(uuid.uuid4())), json={"name": "I14 missing"}
    )
    assert missing.status_code == 500, missing.text[:500]
    assert missing.json() == GENERIC_500

    # Archived cycle refuses PATCH.
    archived = admin.patch(
        urls["detail"](world["archived"]["id"]), json={"name": "I14 archived"}
    )
    assert archived.status_code == 400, archived.text[:500]
    assert archived.json() == ARCHIVED_UPDATE

    # Completed cycle refuses PATCH without sort_order, but proceeds with
    # sort_order present (PB-0123: the narrowing is dead and a full update
    # runs).
    past_start = datetime.now(timezone.utc) - timedelta(days=20)
    past_end = datetime.now(timezone.utc) - timedelta(days=10)
    completed = create_cycle_between(
        owner, past_start, past_end, name="I14 completed"
    )
    refused = admin.patch(
        urls["detail"](completed["id"]), json={"name": "I14 blocked"}
    )
    assert refused.status_code == 400, refused.text[:500]
    assert refused.json() == COMPLETED_UPDATE
    allowed = admin.patch(
        urls["detail"](completed["id"]),
        json={"name": "I14 allowed", "sort_order": 10.0},
    )
    assert allowed.status_code == 200, allowed.text[:500]
    assert allowed.json()["name"] == "I14 allowed"
    assert allowed.json()["sort_order"] == 10.0

    # Archived project: PATCH answers the generic 500 after the gate.
    _set_project_archived(world["owner"], True)
    archived_project = admin.patch(
        urls["detail"](body["id"]), json={"name": "I14 archived project"}
    )
    assert archived_project.status_code == 500, archived_project.text[:500]
    assert archived_project.json() == GENERIC_500
    _set_project_archived(world["owner"], False)


def test_create_update_delete_permission_matrix_and_creator(world):
    urls = world["urls"]
    owner = world["owner"]
    admin = owner["client"]
    member = world["member"]["client"]
    guest = world["guest"]["client"]
    wsadmin_guest = world["wsadmin_guest"]["client"]
    nonmember = world["nonmember"]["client"]
    outsider = world["outsider"]["client"]

    # Create: admin/member allowed; guest/nonmember/outsider refused;
    # workspace ADMIN with a GUEST project role passes (workspace-admin
    # bypass, DR-77 pattern).
    for role, client, expected in (
        ("admin", admin, 201),
        ("member", member, 201),
        ("guest", guest, 403),
        ("nonmember", nonmember, 403),
        ("wsadmin_guest", wsadmin_guest, 201),
        ("outsider", outsider, 403),
    ):
        r = client.post(urls["cycles"], json={"name": f"I14 create {role}"})
        assert r.status_code == expected, (role, r.text[:400])
        if expected == 403:
            assert r.json() == FORBIDDEN, role

    # PATCH: admin/member allowed; guest/nonmember/outsider refused;
    # wsadmin_guest passes.
    target = create_cycle_for(owner, name="I14 patch target")
    for role, client, expected in (
        ("admin", admin, 200),
        ("member", member, 200),
        ("guest", guest, 403),
        ("nonmember", nonmember, 403),
        ("wsadmin_guest", wsadmin_guest, 200),
        ("outsider", outsider, 403),
    ):
        r = client.patch(
            urls["detail"](target["id"]), json={"name": f"I14 patch {role}"}
        )
        assert r.status_code == expected, (role, r.text[:400])
        if expected == 403:
            assert r.json() == FORBIDDEN, role

    # Delete: admin deletes any; member creator deletes own; member
    # non-creator refused; guest creator (workspace member) deletes own;
    # guest non-creator refused; workspace-admin with guest project role
    # passes (role ADMIN + bypass); nonmember creator passes the App
    # creator bypass; nonmember non-creator refused; outsider refused.
    to_delete = create_cycle_for(owner, name="I14 admin deletes")
    assert admin.delete(urls["detail"](to_delete["id"])).status_code == 204

    member_own = create_cycle_for(owner, name="I14 member own")
    _set_cycle_creator(owner, member_own["id"], world["member"]["user"]["id"])
    assert member.delete(urls["detail"](member_own["id"])).status_code == 204

    member_other = create_cycle_for(owner, name="I14 member other")
    r = member.delete(urls["detail"](member_other["id"]))
    assert r.status_code == 403, r.text[:500]
    assert r.json() == FORBIDDEN

    guest_own = create_cycle_for(owner, name="I14 guest own")
    _set_cycle_creator(owner, guest_own["id"], world["guest"]["user"]["id"])
    assert guest.delete(urls["detail"](guest_own["id"])).status_code == 204

    guest_other = create_cycle_for(owner, name="I14 guest other")
    r = guest.delete(urls["detail"](guest_other["id"]))
    assert r.status_code == 403, r.text[:500]
    assert r.json() == FORBIDDEN

    wsadmin_del = create_cycle_for(owner, name="I14 wsadmin del")
    assert wsadmin_guest.delete(
        urls["detail"](wsadmin_del["id"])
    ).status_code == 204

    creator_own = create_cycle_for(owner, name="I14 ws member creator")
    _set_cycle_creator(
        owner, creator_own["id"], world["creator_ws_member"]["user"]["id"]
    )
    assert world["creator_ws_member"]["client"].delete(
        urls["detail"](creator_own["id"])
    ).status_code == 204

    nonmember_other = create_cycle_for(owner, name="I14 nonmember other")
    r = nonmember.delete(urls["detail"](nonmember_other["id"]))
    assert r.status_code == 403, r.text[:500]
    assert r.json() == FORBIDDEN

    r = outsider.delete(urls["detail"](nonmember_other["id"]))
    assert r.status_code == 403, r.text[:500]
    assert r.json() == FORBIDDEN

    # Missing cycle delete: 404 NOT_FOUND body.
    missing = admin.delete(urls["detail"](str(uuid.uuid4())))
    assert missing.status_code == 404, missing.text[:500]
    assert missing.json() == NOT_FOUND

    # Archived project does not add a gate refusal to destroy.
    archived_project_cycle = create_cycle_for(owner, name="I14 archived proj del")
    _set_project_archived(owner, True)
    try:
        r = admin.delete(urls["detail"](archived_project_cycle["id"]))
        assert r.status_code == 204, r.text[:500]
    finally:
        _set_project_archived(owner, False)

    # Anonymous is 401 before any gate.
    with httpx.Client(base_url=env.base_url(), timeout=30) as anon:
        r = anon.delete(urls["detail"](member_other["id"]))
        assert r.status_code == 401, r.text[:500]
        assert r.json() == ANON


# ---------------------------------------------------------------------------
# cycle.archive, cycle.unarchive
# ---------------------------------------------------------------------------

def test_archive_unarchive_permissions_and_validation(world):
    owner = world["owner"]
    urls = world["urls"]
    admin = owner["client"]

    def finishable(name):
        start = datetime.now(timezone.utc) - timedelta(days=20)
        end = datetime.now(timezone.utc) - timedelta(days=1)
        return create_cycle_between(owner, start, end, name=name)

    for role, client, expected in (
        ("admin", admin, 200),
        ("member", world["member"]["client"], 200),
        ("guest", world["guest"]["client"], 403),
        ("nonmember", world["nonmember"]["client"], 403),
        ("wsadmin_guest", world["wsadmin_guest"]["client"], 200),
        ("outsider", world["outsider"]["client"], 403),
    ):
        target = finishable(f"I14 archive {role}")
        r = client.post(urls["archive"](target["id"]))
        assert r.status_code == expected, (role, r.text[:400])
        if expected == 403:
            assert r.json() == FORBIDDEN, role
        else:
            body = r.json()
            assert set(body) == {"archived_at"}, role
            assert body["archived_at"]

    # Active / draft cycle refused; draft without end date answers 500.
    start = datetime.now(timezone.utc).date().isoformat()
    end = (datetime.now(timezone.utc) + timedelta(days=10)).date().isoformat()
    active = admin.post(
        urls["cycles"], json={"name": "I14 active", "start_date": start, "end_date": end}
    )
    assert active.status_code == 201
    r = admin.post(urls["archive"](active.json()["id"]))
    assert r.status_code == 400, r.text[:500]
    assert r.json() == ARCHIVE_REFUSED
    draft = create_cycle_for(owner, name="I14 dateless")
    r = admin.post(urls["archive"](draft["id"]))
    assert r.status_code == 500, r.text[:500]
    assert r.json() == GENERIC_500
    missing = admin.post(urls["archive"](str(uuid.uuid4())))
    assert missing.status_code == 404, missing.text[:500]
    assert missing.json() == NOT_FOUND

    # Unarchive permission matrix on an archived cycle.
    for role, client, expected in (
        ("admin", admin, 204),
        ("member", world["member"]["client"], 204),
        ("guest", world["guest"]["client"], 403),
        ("nonmember", world["nonmember"]["client"], 403),
        ("wsadmin_guest", world["wsadmin_guest"]["client"], 204),
        ("outsider", world["outsider"]["client"], 403),
    ):
        target = finishable(f"I14 unarchive {role}")
        assert admin.post(urls["archive"](target["id"])).status_code == 200
        r = client.delete(urls["archive"](target["id"]))
        assert r.status_code == expected, (role, r.text[:400])
        if expected == 403:
            assert r.json() == FORBIDDEN, role
        else:
            assert r.content == b""

    missing_unarchive = admin.delete(urls["archive"](str(uuid.uuid4())))
    assert missing_unarchive.status_code == 404, missing_unarchive.text[:500]
    assert missing_unarchive.json() == NOT_FOUND

    # Archive on an archived project: gate passes membership, row lookup
    # finds the cycle and the archive proceeds (no project-archived guard).
    archived_project_cycle = finishable("I14 archived project archive")
    _set_project_archived(owner, True)
    try:
        r = admin.post(urls["archive"](archived_project_cycle["id"]))
        assert r.status_code == 200, r.text[:500]
    finally:
        _set_project_archived(owner, False)


# ---------------------------------------------------------------------------
# cycle.add_issues, cycle.remove_issue
# ---------------------------------------------------------------------------

def test_add_issues_permissions_validation_and_pb(world):
    owner = world["owner"]
    urls = world["urls"]
    admin = owner["client"]
    cycle_id = world["cycle"]

    # Add to the cycle moves existing bridges from their current cycle;
    # use fresh cycles so the shared world's bridges stay put.
    src = create_cycle_for(owner, name="I14 add src")
    dst = create_cycle_for(owner, name="I14 add dst")
    issue = create_issue_for(owner, name="I14 move issue")

    for role, client, expected in (
        ("admin", admin, 201),
        ("member", world["member"]["client"], 201),
        ("guest", world["guest"]["client"], 403),
        ("nonmember", world["nonmember"]["client"], 403),
        ("wsadmin_guest", world["wsadmin_guest"]["client"], 201),
        ("outsider", world["outsider"]["client"], 403),
    ):
        target = create_cycle_for(owner, name=f"I14 add target {role}")
        r = client.post(
            urls["cycle_issues"](target["id"]),
            json={"issues": [issue["id"]]},
        )
        assert r.status_code == expected, (role, r.text[:400])
        if expected == 403:
            assert r.json() == FORBIDDEN, role
        else:
            assert r.json() == {"message": "success"}, role
            # Move to the next fresh cycle on subsequent iterations.
            issue = create_issue_for(owner, name=f"I14 move issue {role}")

    # Move existing bridge keeps updated_at (existing pin), and the move
    # path filters out bridges already in the target.
    r = admin.post(
        urls["cycle_issues"](src["id"]), json={"issues": [issue["id"]]}
    )
    assert r.status_code == 201, r.text[:500]
    with owner["seed"].conn.cursor() as cur:
        cur.execute(
            "select updated_at from cycle_issues where issue_id=%s and deleted_at is null",
            (issue["id"],),
        )
        before_updated = cur.fetchone()[0]
    time.sleep(1.1)
    r = admin.post(
        urls["cycle_issues"](dst["id"]), json={"issues": [issue["id"]]}
    )
    assert r.status_code == 201, r.text[:500]
    with owner["seed"].conn.cursor() as cur:
        cur.execute(
            "select cycle_id, updated_at from cycle_issues"
            " where issue_id=%s and deleted_at is null",
            (issue["id"],),
        )
        moved_cycle, after_updated = cur.fetchone()
    assert str(moved_cycle) == dst["id"]
    assert after_updated == before_updated

    # Validation: missing/empty/falsy issues -> 400 required.
    for payload in ({}, {"issues": None}, {"issues": False}, {"issues": 0},
                    {"issues": ""}, {"issues": []}):
        r = admin.post(urls["cycle_issues"](cycle_id), json=payload)
        assert r.status_code == 400, (payload, r.text[:300])
        assert r.json() == ISSUES_REQUIRED, (payload, r.text[:300])

    # Null item -> payload invalid; coerced int/bool FK -> payload invalid;
    # floats/negatives/garbage -> invalid detail.
    r = admin.post(urls["cycle_issues"](cycle_id), json={"issues": [None]})
    assert r.status_code == 400
    assert r.json() == INVALID_PAYLOAD
    for raw in (5, True, False):
        r = admin.post(urls["cycle_issues"](cycle_id), json={"issues": [raw]})
        assert r.status_code == 400, (raw, r.text[:300])
        assert r.json() == INVALID_PAYLOAD, raw
    for raw in (5.5, -1, "garbage"):
        r = admin.post(urls["cycle_issues"](cycle_id), json={"issues": [raw]})
        assert r.status_code == 400, (raw, r.text[:300])
        assert r.json() == INVALID_DETAIL, raw

    # Missing cycle -> 404 NOT_FOUND body.
    r = admin.post(
        urls["cycle_issues"](str(uuid.uuid4())),
        json={"issues": [issue["id"]]},
    )
    assert r.status_code == 404, r.text[:500]
    assert r.json() == NOT_FOUND

    # Completed cycle refuses add.
    past_start = datetime.now(timezone.utc) - timedelta(days=20)
    past_end = datetime.now(timezone.utc) - timedelta(days=10)
    completed = create_cycle_between(
        owner, past_start, past_end, name="I14 completed add"
    )
    r = admin.post(
        urls["cycle_issues"](completed["id"]), json={"issues": [issue["id"]]}
    )
    assert r.status_code == 400, r.text[:500]
    assert r.json() == CYCLE_COMPLETED

    # Archived project: the issue filter excludes archived projects/tables;
    # the bridge is still created through the insert path.
    _set_project_archived(owner, True)
    try:
        r = admin.post(
            urls["cycle_issues"](cycle_id), json={"issues": [issue["id"]]}
        )
        assert r.status_code == 201, r.text[:500]
    finally:
        _set_project_archived(owner, False)


def test_remove_issue_permissions_and_missing_pb(world):
    owner = world["owner"]
    urls = world["urls"]
    admin = owner["client"]
    cycle_id = world["cycle"]

    for role, client, expected in (
        ("admin", admin, 204),
        ("member", world["member"]["client"], 204),
        ("guest", world["guest"]["client"], 403),
        ("nonmember", world["nonmember"]["client"], 403),
        ("wsadmin_guest", world["wsadmin_guest"]["client"], 204),
        ("outsider", world["outsider"]["client"], 403),
    ):
        issue = create_issue_for(owner, name=f"I14 remove {role}")
        assert admin.post(
            urls["cycle_issues"](cycle_id), json={"issues": [issue["id"]]}
        ).status_code == 201
        r = client.delete(urls["cycle_issue_detail"](cycle_id, issue["id"]))
        assert r.status_code == expected, (role, r.text[:400])
        if expected == 403:
            assert r.json() == FORBIDDEN, role
        else:
            assert r.content == b""
        if expected == 403:
            admin.delete(urls["cycle_issue_detail"](cycle_id, issue["id"]))

    # PB-0106: destroy on a missing bridge still answers 204.
    missing = admin.delete(
        urls["cycle_issue_detail"](cycle_id, str(uuid.uuid4()))
    )
    assert missing.status_code == 204, missing.text[:500]
    assert missing.content == b""

    # Missing cycle itself still 204s for a bridge that does not exist.
    assert admin.delete(
        urls["cycle_issue_detail"](str(uuid.uuid4()), str(uuid.uuid4()))
    ).status_code == 204


# ---------------------------------------------------------------------------
# cycle.transfer
# ---------------------------------------------------------------------------

def test_transfer_permissions_validation_and_pb(world):
    owner = world["owner"]
    urls = world["urls"]
    admin = owner["client"]
    member = world["member"]["client"]

    issue = create_issue_for(owner, name="I14 transfer issue")
    source = create_cycle_for(owner, name="I14 transfer source")
    dest = create_cycle_for(owner, name="I14 transfer dest")
    assert admin.post(
        urls["cycle_issues"](source["id"]), json={"issues": [issue["id"]]}
    ).status_code == 201

    # Permission matrix: admin/member/wsadmin allowed; guest/nonmember/
    # outsider refused.
    for role, client, expected in (
        ("member", member, 200),
        ("guest", world["guest"]["client"], 403),
        ("nonmember", world["nonmember"]["client"], 403),
        ("wsadmin_guest", world["wsadmin_guest"]["client"], 200),
        ("outsider", world["outsider"]["client"], 403),
    ):
        r = client.post(
            urls["transfer"](source["id"]), json={"new_cycle_id": dest["id"]}
        )
        assert r.status_code == expected, (role, r.text[:400])
        if expected == 403:
            assert r.json() == FORBIDDEN, role
        else:
            assert r.json() == TRANSFER_SUCCESS, role

    r = admin.post(
        urls["transfer"](source["id"]), json={"new_cycle_id": dest["id"]}
    )
    assert r.status_code == 200, r.text[:500]
    assert r.json() == TRANSFER_SUCCESS
    rows = admin.get(urls["cycle_issues"](dest["id"])).json()["results"]
    assert issue["id"] in {row["id"] for row in rows}

    # Validation: missing/falsy new_cycle_id -> 400 required; invalid
    # spelling -> 400 valid detail.
    for payload in ({}, {"new_cycle_id": None}, {"new_cycle_id": ""}):
        r = admin.post(urls["transfer"](source["id"]), json=payload)
        assert r.status_code == 400, (payload, r.text[:300])
        assert r.json() == NEW_CYCLE_REQUIRED
    r = admin.post(
        urls["transfer"](source["id"]), json={"new_cycle_id": "not-a-uuid"}
    )
    assert r.status_code == 400, r.text[:300]
    assert r.json() == INVALID_DETAIL

    # PB-0119: unknown target cycle answers 500.
    r = admin.post(
        urls["transfer"](source["id"]),
        json={"new_cycle_id": str(uuid.uuid4())},
    )
    assert r.status_code == 500, r.text[:500]
    assert r.json() == GENERIC_500

    # PB-0116: missing source cycle answers 400 with the transfer error.
    r = admin.post(
        urls["transfer"](str(uuid.uuid4())),
        json={"new_cycle_id": dest["id"]},
    )
    assert r.status_code == 400, r.text[:500]
    assert r.json() == SOURCE_MISSING

    # Completed destination refuses transfer.
    past_start = datetime.now(timezone.utc) - timedelta(days=20)
    past_end = datetime.now(timezone.utc) - timedelta(days=10)
    completed = create_cycle_between(
        owner, past_start, past_end, name="I14 completed dest"
    )
    r = admin.post(
        urls["transfer"](source["id"]),
        json={"new_cycle_id": completed["id"]},
    )
    assert r.status_code == 400, r.text[:500]
    assert r.json() == DESTINATION_COMPLETED

    # Archived project: transfer still proceeds through the same path.
    _set_project_archived(owner, True)
    try:
        r = admin.post(
            urls["transfer"](source["id"]),
            json={"new_cycle_id": dest["id"]},
        )
        assert r.status_code == 200, r.text[:500]
        assert r.json() == TRANSFER_SUCCESS
    finally:
        _set_project_archived(owner, False)


# ---------------------------------------------------------------------------
# Error precedence
# ---------------------------------------------------------------------------

def test_error_precedence_auth_before_archived_and_validation(world):
    owner = world["owner"]
    urls = world["urls"]
    admin = owner["client"]
    guest = world["guest"]["client"]
    cycle_id = world["cycle"]

    _set_project_archived(owner, True)
    try:
        with httpx.Client(base_url=env.base_url(), timeout=30) as anon:
            r = anon.post(urls["cycles"], json={"name": "I14 anon"})
            assert r.status_code == 401, r.text[:500]
            assert r.json() == ANON
            r = anon.patch(
                urls["detail"](cycle_id), content=b"{not json",
                headers={"Content-Type": "application/json"},
            )
            assert r.status_code == 401, r.text[:500]
            assert r.json() == ANON
        # Gate refusal precedes the archived/validation path.
        r = guest.post(urls["cycles"], json={"name": "I14 guest"})
        assert r.status_code == 403, r.text[:500]
        assert r.json() == FORBIDDEN
        r = guest.patch(
            urls["detail"](cycle_id), content=b"{not json",
            headers={"Content-Type": "application/json"},
        )
        assert r.status_code == 403, r.text[:500]
        assert r.json() == FORBIDDEN
        # Gate passes for the admin; a validation error answers 400 (the
        # archived project does not guard create at the gate).
        r = admin.post(
            urls["cycles"],
            json={"name": "I14 precedence", "start_date": "2026-01-01"},
        )
        assert r.status_code == 400, r.text[:500]
        assert r.json() == DATE_XOR
        # PATCH on archived project with the same body answers the archived
        # project 500 before body validation.
        r = admin.patch(
            urls["detail"](cycle_id),
            json={"name": "I14 precedence", "start_date": "2026-01-01"},
        )
        assert r.status_code == 500, r.text[:500]
        assert r.json() == GENERIC_500
    finally:
        _set_project_archived(owner, False)


def test_cycle_view_current_bare_array_and_empty_pb(world):
    """PB-0120: ``cycle_view=current`` returns a bare array and zero
    current cycles answer ``[]`` (not the full list / not an envelope)."""
    urls = world["urls"]
    client = world["owner"]["client"]
    r = client.get(urls["cycles"], params={"cycle_view": "current"})
    assert r.status_code == 200, r.text[:500]
    assert isinstance(r.json(), list)
    # The seeded cycle is a draft (null dates) so it is not current.
    assert r.json() == []
    now = datetime.now(timezone.utc)
    create_cycle_between(
        world["owner"], now - timedelta(days=1), now + timedelta(days=1),
        name="I14 current cycle",
    )
    r = client.get(urls["cycles"], params={"cycle_view": "current"})
    assert r.status_code == 200, r.text[:500]
    body = r.json()
    assert len(body) == 1, body
    assert set(body[0]) == CYCLE_LIST_KEYS
    assert body[0]["name"] == "I14 current cycle"

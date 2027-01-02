"""I-14 coverage: pin the web ``module.*`` family before it moves onto
shared operations.

Every case pins today's response shape, permission outcomes (role by role,
creator, workspace admin, non-member, outsider and archived project),
validation precedence, ported-bug pins and tenant isolation. Read probes
print ``PILOT_MEASURE`` lines and assert generous ceilings so the same
tests stay green once the operation removes statements.
"""

import time
from datetime import datetime, timezone

import httpx
import pytest
from psycopg.rows import dict_row

from _harness import dbstats, env
from _harness.seed import ADMIN, GUEST, MEMBER

from .conftest import (
    MODULE_DETAIL_KEYS,
    MODULE_ROW_KEYS,
    module_url,
    modules_url,
    session_headers,
)
from .test_archive import ARCHIVED_ROW_KEYS
from .test_module_issues import ISSUE_KEYS, LIST_KEYS
from .test_modules import MODULE_SERIALIZER_ORDER, WRITE_MODULE_KEYS

pytestmark = pytest.mark.contract

FORBIDDEN = {"error": "You don't have the required permissions."}
VIEWSET_FORBIDDEN = {
    "detail": "You do not have permission to perform this action."
}
ANON = {"detail": "Authentication credentials were not provided."}
NOT_FOUND = {"error": "The required object does not exist."}
GENERIC_500 = {"error": "Something went wrong please try again later"}
MODULE_NOT_FOUND = {"error": "Module not found"}
NO_MODULE_DETAIL = {"detail": "No Module matches the given query."}
ARCHIVED_UPDATE = {"error": "Archived module cannot be updated"}
DUPLICATE_NAME = {"error": "Module with this name already exists"}
START_AFTER_TARGET = {
    "non_field_errors": ["Start date cannot exceed target date"]
}
ARCHIVE_REFUSED = {
    "error": "Only completed or cancelled modules can be archived"
}
ISSUES_REQUIRED = {"error": "Issues are required"}
INVALID_PAYLOAD = {"error": "The payload is not valid"}
INVALID_DETAIL = {"error": "Please provide valid detail"}
SUCCESS_CREATE_ISSUES = {"message": "success"}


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


def _urls(tenant, project_id):
    base = (
        f"/api/workspaces/{tenant['workspace']['slug']}"
        f"/projects/{project_id}"
    )
    modules = f"{base}/modules/"
    return {
        "modules": modules,
        "module": lambda pk: f"{modules}{pk}/",
        "module_issues": lambda module_id: f"{modules}{module_id}/issues/",
        "module_issue": lambda module_id, issue_id: (
            f"{modules}{module_id}/issues/{issue_id}/"
        ),
        "archive": lambda module_id: f"{modules}{module_id}/archive/",
        "archived": f"{base}/archived-modules/",
        "archived_detail": lambda pk: f"{base}/archived-modules/{pk}/",
        "issue_modules": lambda issue_id: (
            f"{base}/issues/{issue_id}/modules/"
        ),
    }


def _set_project_archived(seed, project_id, value=True):
    with seed.conn.cursor() as cur:
        if value:
            cur.execute(
                "update projects set archived_at=now() where id=%s",
                (project_id,),
            )
        else:
            cur.execute(
                "update projects set archived_at=null where id=%s",
                (project_id,),
            )


def _set_guest_view_all(seed, project_id, value):
    with seed.conn.cursor() as cur:
        cur.execute(
            "update projects set guest_view_all_features=%s where id=%s",
            (value, project_id),
        )


def _set_creator(seed, module_id, user_id):
    with seed.conn.cursor() as cur:
        cur.execute(
            "update modules set created_by_id=%s where id=%s",
            (user_id, module_id),
        )


@pytest.fixture()
def world(seed, tenant_a, project_a, auth_a, secret):
    """Owner tenant plus every actor shape the module gates distinguish."""
    ws_id = tenant_a["workspace"]["id"]
    slug = tenant_a["workspace"]["slug"]
    project_id = project_a

    def client_for(headers):
        return httpx.Client(
            base_url=env.base_url(), timeout=30, headers=headers
        )

    def actor(ws_role=None, proj_role=None):
        user = seed.user()
        if ws_role is not None:
            seed.member(ws_id, user["id"], role=ws_role)
        if proj_role is not None:
            seed.project_member(project_id, ws_id, user["id"], role=proj_role)
        headers = session_headers(seed, user, user["password"], secret)
        return {"user": user, "headers": headers, "client": client_for(headers)}

    owner = {
        "user": tenant_a["user"],
        "headers": auth_a,
        "client": client_for(auth_a),
    }
    member = actor(MEMBER, MEMBER)
    guest = actor(GUEST, GUEST)
    wsadmin_guest = actor(ADMIN, GUEST)
    nonmember = actor(MEMBER, None)

    outsider_tenant = seed.tenant()
    outsider_project = seed.project(outsider_tenant["workspace"]["id"])
    seed.project_member(
        outsider_project,
        outsider_tenant["workspace"]["id"],
        outsider_tenant["user"]["id"],
        role=ADMIN,
    )
    outsider_module = seed.module(
        outsider_tenant["workspace"]["id"],
        outsider_project,
        name="I14 outsider module",
    )
    outsider_headers = session_headers(
        seed,
        outsider_tenant["user"],
        outsider_tenant["user"]["password"],
        secret,
    )
    outsider = {
        "tenant": outsider_tenant,
        "project": outsider_project,
        "module": outsider_module,
        "headers": outsider_headers,
        "client": client_for(outsider_headers),
    }

    module_a = seed.module(ws_id, project_id, name="I14 owner module")
    _set_creator(seed, module_a, owner["user"]["id"])
    state_id = seed.state(project_id, ws_id)
    owner_issue = seed.issue(
        ws_id, project_id, name="I14 module owner issue",
        state_id=state_id, sequence_id=101,
    )
    guest_issue = seed.issue(
        ws_id, project_id, name="I14 module guest issue",
        state_id=state_id, sequence_id=102,
    )
    with seed.conn.cursor() as cur:
        cur.execute(
            "update issues set created_by_id=%s where id=%s",
            (owner["user"]["id"], owner_issue),
        )
        cur.execute(
            "update issues set created_by_id=%s where id=%s",
            (guest["user"]["id"], guest_issue),
        )
    seed.module_issue(ws_id, project_id, module_a, owner_issue)
    seed.module_issue(ws_id, project_id, module_a, guest_issue)

    archived_module = seed.module(
        ws_id, project_id, name="I14 archived module", status="completed"
    )
    urls = _urls(tenant_a, project_id)
    r = owner["client"].post(urls["archive"](archived_module))
    assert r.status_code == 200, r.text[:400]

    handles = [
        owner["client"], member["client"], guest["client"],
        wsadmin_guest["client"], nonmember["client"],
        outsider["client"],
    ]
    yield {
        "tenant": tenant_a,
        "seed": seed,
        "project_id": project_id,
        "urls": urls,
        "module": module_a,
        "archived_module": archived_module,
        "owner_issue": owner_issue,
        "guest_issue": guest_issue,
        "owner": owner,
        "member": member,
        "guest": guest,
        "wsadmin_guest": wsadmin_guest,
        "nonmember": nonmember,
        "outsider": outsider,
    }
    for handle in handles:
        handle.close()


def _read_targets(world):
    urls = world["urls"]
    return {
        "list": urls["modules"],
        "get": urls["module"](world["module"]),
        "archived_list": urls["archived"],
        "list_issues": urls["module_issues"](world["module"]),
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
# Reads: module.list, module.get, module.archived_list, module.list_issues
# ---------------------------------------------------------------------------

def test_reads_permission_matrix_and_isolation(world):
    targets = _read_targets(world)
    for action, url in targets.items():
        deny_body = (
            VIEWSET_FORBIDDEN if action == "archived_list" else FORBIDDEN
        )
        for role, client in _allowed_read_clients(world).items():
            r = client.get(url)
            assert r.status_code == 200, (action, role, r.text[:400])
        for role, client in _denied_read_clients(world).items():
            r = client.get(url)
            assert r.status_code == 403, (action, role, r.text[:400])
            assert r.json() == deny_body, (action, role)
        with httpx.Client(base_url=env.base_url(), timeout=30) as anon:
            r = anon.get(url)
            assert r.status_code == 401, (action, r.text[:400])
            assert r.json() == ANON
        # Tenant isolation: the owner tenant on the outsider's workspace path
        # is refused (Entity safe gate excludes non-members there too).
        outsider = world["outsider"]
        cross_urls = _urls(outsider["tenant"], outsider["project"])
        cross_targets = {
            "list": cross_urls["modules"],
            "get": cross_urls["module"](outsider["module"]),
            "archived_list": cross_urls["archived"],
            "list_issues": cross_urls["module_issues"](outsider["module"]),
        }
        cross = world["owner"]["client"].get(cross_targets[action])
        assert cross.status_code == 403, (action, cross.text[:300])
        assert cross.json() == deny_body, action


def test_read_shapes_guest_scope_and_archived_project(world):
    seed = world["seed"]
    urls = world["urls"]
    owner = world["owner"]["client"]
    guest = world["guest"]["client"]

    # List: annotated 28-key row; fields branch switches to the 29-key
    # serializer order with archived_at null (PB-0433).
    r = owner.get(urls["modules"])
    assert r.status_code == 200, r.text[:400]
    body = r.json()
    assert isinstance(body, list)
    entry = next(m for m in body if m["id"] == world["module"])
    assert set(entry) == MODULE_ROW_KEYS, sorted(set(entry) ^ MODULE_ROW_KEYS)

    r = owner.get(urls["modules"] + "?fields=name")
    assert r.status_code == 200, r.text[:400]
    field_entry = next(
        m for m in r.json() if m["id"] == world["module"]
    )
    assert list(field_entry) == MODULE_SERIALIZER_ORDER, list(field_entry)
    assert field_entry["archived_at"] is None
    assert {k: field_entry[k] for k in entry} == entry

    # Detail: MODULE_DETAIL_KEYS (row plus archived_at/distribution keys).
    r = owner.get(urls["module"](world["module"]))
    assert r.status_code == 200, r.text[:400]
    detail = r.json()
    assert set(detail) == MODULE_DETAIL_KEYS, (
        sorted(set(detail) ^ MODULE_DETAIL_KEYS)
    )
    assert detail["id"] == world["module"]
    assert set(detail["distribution"]) == {
        "assignees", "labels", "completion_chart"
    }

    # Module issues list: paginated issue envelope, two bridged rows.
    r = owner.get(urls["module_issues"](world["module"]))
    assert r.status_code == 200, r.text[:400]
    listed = r.json()
    assert set(listed) == LIST_KEYS, sorted(set(listed) ^ LIST_KEYS)
    assert listed["total_count"] == 2
    assert listed["count"] == 2
    for row in listed["results"]:
        assert set(row) == ISSUE_KEYS, sorted(set(row) ^ ISSUE_KEYS)
        assert world["module"] in row["module_ids"]

    # Archived list: bare array of the narrower ARCHIVED_ROW_KEYS rows.
    r = owner.get(urls["archived"])
    assert r.status_code == 200, r.text[:400]
    archived_rows = r.json()
    assert isinstance(archived_rows, list)
    archived_entry = next(
        m for m in archived_rows if m["id"] == world["archived_module"]
    )
    assert set(archived_entry) == ARCHIVED_ROW_KEYS, (
        sorted(set(archived_entry) ^ ARCHIVED_ROW_KEYS)
    )
    assert archived_entry["archived_at"] is not None
    assert all(m["id"] != world["module"] for m in archived_rows)

    # Guest read scope on the module-issues list: default hides issues the
    # guest did not create; guest_view_all_features exposes everything.
    r = guest.get(urls["module_issues"](world["module"]))
    assert r.status_code == 200, r.text[:400]
    scoped = r.json()
    assert scoped["total_count"] == 1
    assert [row["id"] for row in scoped["results"]] == [
        world["guest_issue"]
    ]
    _set_guest_view_all(seed, world["project_id"], True)
    try:
        r = guest.get(urls["module_issues"](world["module"]))
        assert r.status_code == 200, r.text[:400]
        assert r.json()["total_count"] == 2
        assert r.json() == listed
    finally:
        _set_guest_view_all(seed, world["project_id"], False)

    # Archived project: module list/get/archived list still work (no
    # project.archived_at filter in the module row statement), while the
    # module-issues list filters project.archived_at IS NULL to empty.
    _set_project_archived(seed, world["project_id"], True)
    try:
        r = owner.get(urls["modules"])
        assert r.status_code == 200, r.text[:400]
        assert any(m["id"] == world["module"] for m in r.json())

        r = owner.get(urls["module"](world["module"]))
        assert r.status_code == 200, r.text[:400]
        assert r.json()["id"] == world["module"]

        r = owner.get(urls["archived"])
        assert r.status_code == 200, r.text[:400]
        assert any(
            m["id"] == world["archived_module"] for m in r.json()
        )

        r = owner.get(urls["module_issues"](world["module"]))
        assert r.status_code == 200, r.text[:400]
        assert r.json()["results"] == []
        assert r.json()["total_count"] == 0
    finally:
        _set_project_archived(seed, world["project_id"], False)


def test_read_query_counts_and_timing(world, db):
    stats = _StatsDb(db)
    if not dbstats.available(stats):
        pytest.skip("pg_stat_statements unavailable")
    client = world["owner"]["client"]
    targets = _read_targets(world)
    for action, url in targets.items():
        _, queries, median_ms, samples = _measure(client, url, stats)
        print(
            f"PILOT_MEASURE web_module_{action} queries={queries} "
            f"median_ms={median_ms:.2f} samples={samples}"
        )
        assert queries > 0, action
        assert queries <= 300, (action, samples)
        assert median_ms <= 5000.0, (action, median_ms)


# ---------------------------------------------------------------------------
# Writes: module.create, module.update (PATCH + PUT), module.delete,
# module.archive, module.unarchive, module.add_issues, module.remove_issue
# ---------------------------------------------------------------------------

def test_create_success_validation_and_permissions(world):
    urls = world["urls"]

    for index, role in enumerate(("owner", "member", "wsadmin_guest")):
        client = world[role]["client"]
        raw_name = f"  I14 created {role}  "
        r = client.post(urls["modules"], json={"name": raw_name})
        assert r.status_code == 201, (role, r.text[:400])
        body = r.json()
        assert set(body) == MODULE_ROW_KEYS, (
            role, sorted(set(body) ^ MODULE_ROW_KEYS)
        )
        assert body["name"] == f"I14 created {role}"
        assert body["status"] == "planned"
        assert body["project_id"] == world["project_id"]
        assert body["workspace_id"] == world["tenant"]["workspace"]["id"]
        assert body["total_issues"] == 0
        assert body["member_ids"] == []
        # Sibling modules exist (module_a / archived, plus earlier creates),
        # so Module.save takes MIN(sort_order) - 10000 regardless of the
        # request (PB-0126).
        assert body["sort_order"] == 65535.0 - 10000 * (index + 1)

    for role in ("guest", "nonmember", "outsider"):
        r = world[role]["client"].post(
            urls["modules"], json={"name": "  I14 denied  "}
        )
        assert r.status_code == 403, (role, r.text[:400])
        assert r.json() == FORBIDDEN
    with httpx.Client(base_url=env.base_url(), timeout=30) as anon:
        r = anon.post(urls["modules"], json={"name": "  I14 denied  "})
        assert r.status_code == 401, r.text[:400]
        assert r.json() == ANON

    owner = world["owner"]["client"]
    r = owner.post(urls["modules"], json={})
    assert r.status_code == 400, r.text
    assert r.json() == {"name": ["This field is required."]}

    r = owner.post(urls["modules"], json={"name": "   "})
    assert r.status_code == 400, r.text
    assert r.json() == {"name": ["This field may not be blank."]}

    r = owner.post(
        urls["modules"],
        json={
            "name": "Bad dates",
            "start_date": "2026-10-01",
            "target_date": "2026-09-01",
        },
    )
    assert r.status_code == 400, r.text
    assert r.json() == START_AFTER_TARGET

    r = owner.post(urls["modules"], json={"name": "Bad status", "status": "bogus"})
    assert r.status_code == 400, r.text
    assert r.json() == {"status": ['"bogus" is not a valid choice.']}

    r = owner.post(urls["modules"], json={"name": "I14 owner module"})
    assert r.status_code == 400, r.text
    assert r.json() == DUPLICATE_NAME

    r = owner.post(urls["modules"], json=[1])
    assert r.status_code == 400, r.text
    assert r.json() == {
        "non_field_errors": [
            "Invalid data. Expected a dictionary, but got list."
        ]
    }


def test_partial_update_success_validation_and_permissions(world):
    seed = world["seed"]
    urls = world["urls"]
    ws_id = world["tenant"]["workspace"]["id"]

    for role in ("owner", "member", "wsadmin_guest"):
        mid = seed.module(ws_id, world["project_id"], name=f"I14 patch {role}")
        r = world[role]["client"].patch(
            urls["module"](mid), json={"name": f"Patched {role}"}
        )
        assert r.status_code == 200, (role, r.text[:400])
        body = r.json()
        assert set(body) == MODULE_ROW_KEYS, (
            role, sorted(set(body) ^ MODULE_ROW_KEYS)
        )
        assert body["name"] == f"Patched {role}"
        assert body["id"] == mid

    target = seed.module(ws_id, world["project_id"], name="I14 patch target")
    for role in ("guest", "nonmember", "outsider"):
        r = world[role]["client"].patch(
            urls["module"](target), json={"name": "denied"}
        )
        assert r.status_code == 403, (role, r.text[:400])
        assert r.json() == FORBIDDEN
    with httpx.Client(base_url=env.base_url(), timeout=30) as anon:
        r = anon.patch(urls["module"](target), json={"name": "denied"})
        assert r.status_code == 401, r.text[:400]
        assert r.json() == ANON

    owner = world["owner"]["client"]

    # member_ids replaces the membership set (soft-delete old + bulk insert,
    # PB-0436): response reflects the requested members.
    r = owner.patch(
        urls["module"](target),
        json={"member_ids": [world["member"]["user"]["id"]]},
    )
    assert r.status_code == 200, r.text[:400]
    assert r.json()["member_ids"] == [world["member"]["user"]["id"]]

    r = owner.patch(
        urls["module"](target), json={"name": "I14 patch target"}
    )
    assert r.status_code == 200, r.text[:400]

    mid = seed.module(
        ws_id, world["project_id"], name="I14 archived patch",
        status="completed",
    )
    r = owner.post(urls["archive"](mid))
    assert r.status_code == 200, r.text[:400]
    r = owner.patch(urls["module"](mid), json={"name": "Nope"})
    assert r.status_code == 400, r.text[:400]
    assert r.json() == ARCHIVED_UPDATE
    # Archived guard runs before body parsing.
    r = owner.patch(urls["module"](mid), json=[1])
    assert r.status_code == 400, r.text[:400]
    assert r.json() == ARCHIVED_UPDATE

    missing = "00000000-0000-0000-0000-000000000000"
    r = owner.patch(urls["module"](missing), json={"name": "Nope"})
    assert r.status_code == 404, r.text[:400]
    assert r.json() == MODULE_NOT_FOUND

    r = owner.patch(urls["module"](target), json=[1])
    assert r.status_code == 400, r.text[:400]
    assert r.json() == {
        "non_field_errors": [
            "Invalid data. Expected a dictionary, but got list."
        ]
    }

    r = owner.patch(
        urls["module"](target),
        json={
            "start_date": "2026-10-01",
            "target_date": "2026-09-01",
        },
    )
    assert r.status_code == 400, r.text[:400]
    assert r.json() == START_AFTER_TARGET

    r = owner.patch(urls["module"](target), json={"name": "I14 owner module"})
    assert r.status_code == 400, r.text[:400]
    assert r.json() == DUPLICATE_NAME

    # Archived project: module PATCH has no project archived filter.
    _set_project_archived(seed, world["project_id"], True)
    try:
        r = owner.patch(
            urls["module"](target), json={"name": "I14 patched archived proj"}
        )
        assert r.status_code == 200, r.text[:400]
        assert r.json()["name"] == "I14 patched archived proj"
    finally:
        _set_project_archived(seed, world["project_id"], False)


def test_put_quirk_open_gate_and_shape(world):
    """PUT is an undecorated ModelViewSet default under IsAuthenticated
    only (PB-0384): any authenticated caller may full-update, archived
    modules included, and the body omits the annotated columns."""
    seed = world["seed"]
    urls = world["urls"]
    ws_id = world["tenant"]["workspace"]["id"]

    for role in ("owner", "member", "guest", "wsadmin_guest", "nonmember"):
        mid = seed.module(ws_id, world["project_id"], name=f"I14 put {role}")
        r = world[role]["client"].put(
            urls["module"](mid), json={"name": f"Put {role}"}
        )
        assert r.status_code == 200, (role, r.text[:400])
        body = r.json()
        assert set(body) == WRITE_MODULE_KEYS, (
            role, sorted(set(body) ^ WRITE_MODULE_KEYS)
        )
        assert body["name"] == f"Put {role}"
        assert body["project"] == world["project_id"]
        assert body["workspace"] == ws_id

    # Outsider (different tenant, no membership here) also passes the Open
    # gate when it knows the workspace slug / project / module ids.
    mid = seed.module(ws_id, world["project_id"], name="I14 put outsider")
    r = world["outsider"]["client"].put(
        urls["module"](mid), json={"name": "Put outsider"}
    )
    assert r.status_code == 200, r.text[:400]
    assert r.json()["name"] == "Put outsider"

    with httpx.Client(base_url=env.base_url(), timeout=30) as anon:
        r = anon.put(
            urls["module"](mid), json={"name": "Put anon"}
        )
        assert r.status_code == 401, r.text[:400]
        assert r.json() == ANON

    owner = world["owner"]["client"]

    # Archived module: PUT skips the archived guard and stays archived.
    archived = seed.module(
        ws_id, world["project_id"], name="I14 put archived",
        status="completed",
    )
    assert owner.post(urls["archive"](archived)).status_code == 200
    r = owner.put(urls["module"](archived), json={"name": "Put archived"})
    assert r.status_code == 200, r.text[:400]
    assert r.json()["name"] == "Put archived"
    assert r.json()["archived_at"] is not None
    r = owner.get(urls["module"](archived))
    assert r.status_code == 404, r.text[:400]

    # Missing module uses the DRF detail body (unlike PATCH's Module not
    # found body).
    missing = "00000000-0000-0000-0000-000000000000"
    r = owner.put(urls["module"](missing), json={"name": "Nope"})
    assert r.status_code == 404, r.text[:400]
    assert r.json() == NO_MODULE_DETAIL

    r = owner.put(urls["module"](mid), json=[1])
    assert r.status_code == 400, r.text[:400]
    assert r.json() == {
        "non_field_errors": [
            "Invalid data. Expected a dictionary, but got list."
        ]
    }

    r = owner.put(
        urls["module"](mid),
        json={
            "name": "Bad dates",
            "start_date": "2026-10-01",
            "target_date": "2026-09-01",
        },
    )
    assert r.status_code == 400, r.text[:400]
    assert r.json() == START_AFTER_TARGET

    r = owner.put(urls["module"](mid), json={"name": "I14 owner module"})
    assert r.status_code == 400, r.text[:400]
    assert r.json() == DUPLICATE_NAME

    # PUT replaces memberships through the same soft-delete + bulk-insert
    # path as PATCH (PB-0436).
    r = owner.put(
        urls["module"](mid),
        json={
            "name": "Put members",
            "member_ids": [world["member"]["user"]["id"]],
        },
    )
    assert r.status_code == 200, r.text[:400]
    assert r.json()["member_ids"] == [world["member"]["user"]["id"]]

    # PUT on an archived project still works.
    _set_project_archived(seed, world["project_id"], True)
    try:
        r = owner.put(
            urls["module"](mid), json={"name": "Put archived project"}
        )
        assert r.status_code == 200, r.text[:400]
        assert r.json()["name"] == "Put archived project"
    finally:
        _set_project_archived(seed, world["project_id"], False)


def test_delete_permissions_creator_and_pb(world):
    seed = world["seed"]
    urls = world["urls"]
    ws_id = world["tenant"]["workspace"]["id"]

    def make(name, creator_id=None):
        mid = seed.module(ws_id, world["project_id"], name=name)
        if creator_id is not None:
            _set_creator(seed, mid, creator_id)
        return mid

    owner_id = world["owner"]["user"]["id"]
    member_id = world["member"]["user"]["id"]
    guest_id = world["guest"]["user"]["id"]
    wsadmin_id = world["wsadmin_guest"]["user"]["id"]
    nonmember_id = world["nonmember"]["user"]["id"]
    outsider_id = world["outsider"]["tenant"]["user"]["id"]

    # Admin non-creator and admin creator both pass.
    mid = make("I14 del admin noncreator", member_id)
    r = world["owner"]["client"].delete(urls["module"](mid))
    assert r.status_code == 204, r.text[:300]
    mid = make("I14 del admin creator", owner_id)
    r = world["owner"]["client"].delete(urls["module"](mid))
    assert r.status_code == 204, r.text[:300]

    # Member non-creator is denied; member creator passes through the
    # creator fast-path (PB-0432).
    mid = make("I14 del member noncreator", owner_id)
    r = world["member"]["client"].delete(urls["module"](mid))
    assert r.status_code == 403, r.text[:400]
    assert r.json() == FORBIDDEN
    mid = make("I14 del member creator", member_id)
    r = world["member"]["client"].delete(urls["module"](mid))
    assert r.status_code == 204, r.text[:300]

    # Guest non-creator denied; guest creator passes the workspace-member
    # creator fast-path.
    mid = make("I14 del guest noncreator", owner_id)
    r = world["guest"]["client"].delete(urls["module"](mid))
    assert r.status_code == 403, r.text[:400]
    assert r.json() == FORBIDDEN
    mid = make("I14 del guest creator", guest_id)
    r = world["guest"]["client"].delete(urls["module"](mid))
    assert r.status_code == 204, r.text[:300]

    # Workspace admin + project guest: both creator fast-path and the
    # project-level workspace-admin override let them delete (and a
    # project-guest workspace admin passes the ADMIN role fallthrough).
    mid = make("I14 del wsadmin noncreator", owner_id)
    r = world["wsadmin_guest"]["client"].delete(urls["module"](mid))
    assert r.status_code == 204, r.text[:300]
    mid = make("I14 del wsadmin creator", wsadmin_id)
    r = world["wsadmin_guest"]["client"].delete(urls["module"](mid))
    assert r.status_code == 204, r.text[:300]

    # Workspace member with no project membership: creator fast-path passes.
    mid = make("I14 del nonmember creator", nonmember_id)
    r = world["nonmember"]["client"].delete(urls["module"](mid))
    assert r.status_code == 204, r.text[:300]

    # Outsider is not a workspace member: even as created_by, the App
    # creator gate refuses before the role check.
    mid = make("I14 del outsider creator", outsider_id)
    r = world["outsider"]["client"].delete(urls["module"](mid))
    assert r.status_code == 403, r.text[:400]
    assert r.json() == FORBIDDEN

    # Missing module answers the ObjectDoesNotExist 404 after the gate.
    missing = "00000000-0000-0000-0000-000000000000"
    r = world["owner"]["client"].delete(urls["module"](missing))
    assert r.status_code == 404, r.text[:400]
    assert r.json() == NOT_FOUND

    with httpx.Client(base_url=env.base_url(), timeout=30) as anon:
        r = anon.delete(urls["module"](make("I14 del anon")))
        assert r.status_code == 401, r.text[:400]
        assert r.json() == ANON

    # Archived module and archived project do not block destroy.
    archived = seed.module(
        ws_id, world["project_id"], name="I14 del archived",
        status="completed",
    )
    _set_creator(seed, archived, owner_id)
    assert world["owner"]["client"].post(urls["archive"](archived)).status_code == 200
    r = world["owner"]["client"].delete(urls["module"](archived))
    assert r.status_code == 204, r.text[:300]

    _set_project_archived(seed, world["project_id"], True)
    try:
        mid = make("I14 del archived project", owner_id)
        r = world["owner"]["client"].delete(urls["module"](mid))
        assert r.status_code == 204, r.text[:300]
    finally:
        _set_project_archived(seed, world["project_id"], False)


def test_archive_unarchive_permissions_and_validation(world):
    seed = world["seed"]
    urls = world["urls"]
    ws_id = world["tenant"]["workspace"]["id"]

    # Archive POST: ProjectEntityPermission write gate (ADMIN/MEMBER only,
    # no workspace-admin bypass), deny body is the DRF detail body.
    for role in ("owner", "member"):
        mid = seed.module(
            ws_id, world["project_id"], name=f"I14 arch {role}",
            status="completed",
        )
        r = world[role]["client"].post(urls["archive"](mid))
        assert r.status_code == 200, (role, r.text[:400])
        body = r.json()
        assert set(body) == {"archived_at"}, body
        assert isinstance(body["archived_at"], str)

    mid = seed.module(
        ws_id, world["project_id"], name="I14 arch denied", status="completed"
    )
    for role in ("guest", "wsadmin_guest", "nonmember", "outsider"):
        r = world[role]["client"].post(urls["archive"](mid))
        assert r.status_code == 403, (role, r.text[:400])
        assert r.json() == VIEWSET_FORBIDDEN, role
    with httpx.Client(base_url=env.base_url(), timeout=30) as anon:
        r = anon.post(urls["archive"](mid))
        assert r.status_code == 401, r.text[:400]
        assert r.json() == ANON

    owner = world["owner"]["client"]

    # Cancelled is also archivable; planned is refused.
    cancelled = seed.module(
        ws_id, world["project_id"], name="I14 arch cancelled",
        status="cancelled",
    )
    r = owner.post(urls["archive"](cancelled))
    assert r.status_code == 200, r.text[:400]
    r = owner.post(urls["archive"](mid))
    assert r.status_code == 200, r.text[:400]

    planned = seed.module(
        ws_id, world["project_id"], name="I14 arch planned", status="planned"
    )
    r = owner.post(urls["archive"](planned))
    assert r.status_code == 400, r.text[:400]
    assert r.json() == ARCHIVE_REFUSED

    missing = "00000000-0000-0000-0000-000000000000"
    r = owner.post(urls["archive"](missing))
    assert r.status_code == 404, r.text[:400]
    assert r.json() == NOT_FOUND
    # Gate runs before the lookup: guest gets 403 on a missing module.
    r = world["guest"]["client"].post(urls["archive"](missing))
    assert r.status_code == 403, r.text[:400]
    assert r.json() == VIEWSET_FORBIDDEN

    # GET on the archive path is the ported 500 after the gate (PB-0383);
    # the gate still runs first.
    r = owner.get(urls["archive"](planned))
    assert r.status_code == 500, r.text[:400]
    assert r.json() == GENERIC_500
    # Guest project members pass the safe Entity gate and still hit the 500;
    # non-members are denied before the handler.
    r = world["guest"]["client"].get(urls["archive"](planned))
    assert r.status_code == 500, r.text[:400]
    assert r.json() == GENERIC_500
    r = world["nonmember"]["client"].get(urls["archive"](planned))
    assert r.status_code == 403, r.text[:400]
    assert r.json() == VIEWSET_FORBIDDEN

    # Unarchive DELETE: same Entity write gate.
    for role in ("owner", "member"):
        mid = seed.module(
            ws_id, world["project_id"], name=f"I14 unarch {role}",
            status="completed",
        )
        assert owner.post(urls["archive"](mid)).status_code == 200
        r = world[role]["client"].delete(urls["archive"](mid))
        assert r.status_code == 204, (role, r.text[:300])
        r = owner.get(urls["module"](mid))
        assert r.status_code == 200, r.text[:400]
        assert r.json()["archived_at"] is None

    mid = seed.module(
        ws_id, world["project_id"], name="I14 unarch denied",
        status="completed",
    )
    assert owner.post(urls["archive"](mid)).status_code == 200
    for role in ("guest", "wsadmin_guest", "nonmember", "outsider"):
        r = world[role]["client"].delete(urls["archive"](mid))
        assert r.status_code == 403, (role, r.text[:400])
        assert r.json() == VIEWSET_FORBIDDEN, role
    with httpx.Client(base_url=env.base_url(), timeout=30) as anon:
        r = anon.delete(urls["archive"](mid))
        assert r.status_code == 401, r.text[:400]
        assert r.json() == ANON

    r = owner.delete(urls["archive"](missing))
    assert r.status_code == 404, r.text[:400]
    assert r.json() == NOT_FOUND
    r = world["guest"]["client"].delete(urls["archive"](missing))
    assert r.status_code == 403, r.text[:400]
    assert r.json() == VIEWSET_FORBIDDEN

    # Archived project does not block archive writes.
    _set_project_archived(seed, world["project_id"], True)
    try:
        mid = seed.module(
            ws_id, world["project_id"], name="I14 arch project arch",
            status="completed",
        )
        r = owner.post(urls["archive"](mid))
        assert r.status_code == 200, r.text[:400]
        r = owner.delete(urls["archive"](mid))
        assert r.status_code == 204, r.text[:300]
    finally:
        _set_project_archived(seed, world["project_id"], False)


def test_add_issues_permissions_validation_and_pb(world):
    seed = world["seed"]
    urls = world["urls"]
    ws_id = world["tenant"]["workspace"]["id"]

    # Success and role matrix (wsadmin bypass applies to the Project gate).
    for role in ("owner", "member", "wsadmin_guest"):
        mid = seed.module(ws_id, world["project_id"], name=f"I14 add {role}")
        r = world[role]["client"].post(
            urls["module_issues"](mid),
            json={"issues": [world["owner_issue"]]},
        )
        assert r.status_code == 201, (role, r.text[:400])
        assert r.json() == SUCCESS_CREATE_ISSUES

    mid = seed.module(ws_id, world["project_id"], name="I14 add denied")
    for role in ("guest", "nonmember", "outsider"):
        r = world[role]["client"].post(
            urls["module_issues"](mid),
            json={"issues": [world["owner_issue"]]},
        )
        assert r.status_code == 403, (role, r.text[:400])
        assert r.json() == FORBIDDEN
    with httpx.Client(base_url=env.base_url(), timeout=30) as anon:
        r = anon.post(
            urls["module_issues"](mid),
            json={"issues": [world["owner_issue"]]},
        )
        assert r.status_code == 401, r.text[:400]
        assert r.json() == ANON

    owner = world["owner"]["client"]
    url = urls["module_issues"](mid)

    # Idempotent re-add: 201 and still one live bridge.
    r = owner.post(url, json={"issues": [world["owner_issue"]]})
    assert r.status_code == 201, r.text[:400]
    r = owner.post(url, json={"issues": [world["owner_issue"]]})
    assert r.status_code == 201, r.text[:400]
    with seed.conn.cursor() as cur:
        cur.execute(
            "select count(*) from module_issues where module_id=%s"
            " and issue_id=%s and deleted_at is null",
            (mid, world["owner_issue"]),
        )
        assert cur.fetchone()[0] == 1

    # Validation: falsy/missing issues -> Issues are required; item string
    # coercion quirks ("" -> payload, unparseable -> detail, dangling FK ->
    # payload, truthy non-iterable -> 500, non-object body -> 500).
    for body in ({}, {"issues": []}, {"issues": None}, {"issues": False},
                 {"issues": ""}, {"issues": 0}):
        r = owner.post(url, json=body)
        assert r.status_code == 400, (body, r.text[:400])
        assert r.json() == ISSUES_REQUIRED, body

    for item in ("",):
        r = owner.post(url, json={"issues": [item]})
        assert r.status_code == 400, r.text[:400]
        assert r.json() == INVALID_PAYLOAD

    for item in (None, 123, "not-a-uuid", "abc"):
        r = owner.post(url, json={"issues": [item]})
        assert r.status_code == 400, (item, r.text[:400])
        assert r.json() == INVALID_DETAIL, item

    r = owner.post(
        url, json={"issues": ["00000000-0000-0000-0000-000000000000"]}
    )
    assert r.status_code == 400, r.text[:400]
    assert r.json() == INVALID_PAYLOAD

    for issues in (5, True):
        r = owner.post(url, json={"issues": issues})
        assert r.status_code == 500, (issues, r.text[:400])
        assert r.json() == GENERIC_500

    r = owner.post(url, json=[1])
    assert r.status_code == 500, r.text[:400]
    assert r.json() == GENERIC_500

    # Archived project: the add context has no project.archived_at guard.
    _set_project_archived(seed, world["project_id"], True)
    try:
        fresh = seed.module(
            ws_id, world["project_id"], name="I14 add archived proj"
        )
        r = owner.post(
            urls["module_issues"](fresh),
            json={"issues": [world["owner_issue"]]},
        )
        assert r.status_code == 201, r.text[:400]
    finally:
        _set_project_archived(seed, world["project_id"], False)


def test_remove_issue_permissions_and_pb(world):
    seed = world["seed"]
    urls = world["urls"]
    ws_id = world["tenant"]["workspace"]["id"]

    def bridged(name):
        mid = seed.module(ws_id, world["project_id"], name=name)
        seed.module_issue(ws_id, world["project_id"], mid, world["owner_issue"])
        return urls["module_issue"](mid, world["owner_issue"])

    for role in ("owner", "member", "wsadmin_guest"):
        url = bridged(f"I14 remove {role}")
        r = world[role]["client"].delete(url)
        assert r.status_code == 204, (role, r.text[:300])
        r = world["owner"]["client"].delete(url)
        # Second delete on the now soft-deleted bridge hits the missing
        # bridge 500 (PB-0402).
        assert r.status_code == 500, r.text[:300]
        assert r.json() == GENERIC_500

    url = bridged("I14 remove denied")
    for role in ("guest", "nonmember", "outsider"):
        r = world[role]["client"].delete(url)
        assert r.status_code == 403, (role, r.text[:400])
        assert r.json() == FORBIDDEN
    with httpx.Client(base_url=env.base_url(), timeout=30) as anon:
        r = anon.delete(url)
        assert r.status_code == 401, r.text[:400]
        assert r.json() == ANON

    owner = world["owner"]["client"]

    # Missing bridge (never linked) -> 500 -> PB-0402.
    mid = seed.module(ws_id, world["project_id"], name="I14 remove missing")
    r = owner.delete(urls["module_issue"](mid, world["owner_issue"]))
    assert r.status_code == 500, r.text[:300]
    assert r.json() == GENERIC_500

    r = owner.delete(urls["module_issue"]("not-a-uuid", world["owner_issue"]))
    assert r.status_code == 400, r.text[:300]
    assert r.json() == INVALID_DETAIL

    # Archived project: no project.archived_at guard on the detach path.
    _set_project_archived(seed, world["project_id"], True)
    try:
        url = bridged("I14 remove archived proj")
        r = owner.delete(url)
        assert r.status_code == 204, r.text[:300]
    finally:
        _set_project_archived(seed, world["project_id"], False)


def test_error_precedence_auth_before_archived_and_validation(world):
    seed = world["seed"]
    urls = world["urls"]
    ws_id = world["tenant"]["workspace"]["id"]

    archived = seed.module(
        ws_id, world["project_id"], name="I14 precedence archived",
        status="completed",
    )
    assert world["owner"]["client"].post(urls["archive"](archived)).status_code == 200
    missing = "00000000-0000-0000-0000-000000000000"

    with httpx.Client(base_url=env.base_url(), timeout=30) as anon:
        for method, url, kwargs in [
            ("patch", urls["module"](archived), {"json": [1]}),
            ("put", urls["module"](archived), {"json": [1]}),
            ("delete", urls["module"](archived), {}),
            ("post", urls["archive"](archived), {}),
            ("delete", urls["archive"](archived), {}),
            ("get", urls["module"](missing), {}),
        ]:
            r = getattr(anon, method)(url, **kwargs)
            assert r.status_code == 401, (method, url, r.text[:300])
            assert r.json() == ANON

    # Denial beats archived guard / missing lookup / body validation.
    r = world["guest"]["client"].patch(
        urls["module"](archived), json=[1]
    )
    assert r.status_code == 403, r.text[:300]
    assert r.json() == FORBIDDEN
    r = world["guest"]["client"].post(urls["archive"](archived))
    assert r.status_code == 403, r.text[:300]
    assert r.json() == VIEWSET_FORBIDDEN
    r = world["guest"]["client"].delete(urls["module"](missing))
    assert r.status_code == 403, r.text[:300]
    assert r.json() == FORBIDDEN

    # Admin on an archived module: archived guard before body validation;
    # PUT skips it (Open gate quirk).
    owner = world["owner"]["client"]
    r = owner.patch(urls["module"](archived), json=[1])
    assert r.status_code == 400, r.text[:300]
    assert r.json() == ARCHIVED_UPDATE
    r = owner.put(urls["module"](archived), json=[1])
    assert r.status_code == 400, r.text[:300]
    assert r.json() == {
        "non_field_errors": [
            "Invalid data. Expected a dictionary, but got list."
        ]
    }

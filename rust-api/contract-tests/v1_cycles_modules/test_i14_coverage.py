"""I-14 coverage: pin the v1 ``cycle.*`` and ``module.*`` families before
they move onto shared operations.

V1 uses ``ProjectEntityPermission`` on every route: safe methods need any
active project role (including GUEST), writes need project ADMIN/MEMBER,
with no workspace-admin bypass and no guest row scoping. Every case pins
today's response shape, permission outcomes, validation precedence,
ported-bug pins and tenant isolation. Read probes print
``PILOT_MEASURE`` lines and assert generous ceilings.
"""

import time

import pytest

from _harness import api, db, dbstats

pytestmark = pytest.mark.contract

SLUG = db.WS_A_SLUG
PROJ = db.PROJ_A_ID

CLASS_DENIAL = {
    "detail": "You do not have permission to perform this action."
}
ANON = {"detail": "Authentication credentials were not provided."}
NOT_FOUND = {"error": "The requested resource does not exist."}
GENERIC_500 = {"error": "Something went wrong please try again later"}
DATE_XOR = {
    "error": "Both start date and end date are either required or are to be null"
}
START_AFTER_END = {
    "non_field_errors": ["Start date cannot exceed end date"]
}
CYCLE_ARCHIVED_EDIT = {"error": "Archived cycle cannot be edited"}
CYCLE_COMPLETED_EDIT = {
    "error": "The Cycle has already been completed so it cannot be edited"
}
CYCLE_TRANSFER_NOT_DONE = {
    "error": "The old cycle is not completed yet"
}
CYCLE_NEW_ID_REQUIRED = {"error": "New Cycle Id is required"}
CYCLE_ARCHIVE_ONLY_DONE = {
    "error": "Only completed cycles can be archived"
}
CYCLE_TRANSFER_SUCCESS = {"message": "Success"}
MODULE_DISABLED = {
    "non_field_errors": ["Modules are not enabled for this project"]
}
MODULE_ARCHIVED_EDIT = {"error": "Archived module cannot be edited"}
MODULE_ARCHIVE_ONLY_DONE = {
    "error": "Only completed or cancelled modules can be archived"
}
MODULE_DUP_NAME = {"error": "Module with this name already exists"}
ISSUES_REQUIRED = {"error": "Issues are required"}
INVALID_DETAIL = {"error": "Please provide valid detail"}

CYCLE_KEYS = {
    "id", "total_issues", "cancelled_issues", "completed_issues",
    "started_issues", "unstarted_issues", "backlog_issues", "created_at",
    "updated_at", "deleted_at", "name", "description", "start_date",
    "end_date", "view_props", "sort_order", "external_source",
    "external_id", "progress_snapshot", "archived_at", "logo_props",
    "timezone", "version", "created_by", "updated_by", "project",
    "workspace", "owned_by",
}
CYCLE_CREATE_KEYS = CYCLE_KEYS - {
    "total_issues", "cancelled_issues", "completed_issues",
    "started_issues", "unstarted_issues", "backlog_issues",
}
PAGINATED_KEYS = {
    "grouped_by", "sub_grouped_by", "total_count", "next_cursor",
    "prev_cursor", "next_page_results", "prev_page_results", "count",
    "total_pages", "total_results", "extra_stats", "results",
}
ISSUE_KEYS = {
    "id", "name", "project", "workspace", "state", "priority",
    "sequence_id", "assignees", "labels", "is_draft", "archived_at",
    "created_at", "updated_at",
}
CYCLE_ISSUE_KEYS = {
    "id", "created_at", "updated_at", "deleted_at", "cycle", "issue",
    "project", "workspace",
}
MODULE_KEYS = {
    "id", "total_issues", "cancelled_issues", "completed_issues",
    "started_issues", "unstarted_issues", "backlog_issues", "created_at",
    "updated_at", "deleted_at", "name", "description", "description_text",
    "description_html", "start_date", "target_date", "status", "view_props",
    "sort_order", "external_source", "external_id", "archived_at",
    "logo_props", "created_by", "updated_by", "project", "workspace",
    "lead", "members",
}
MODULE_CREATE_KEYS = MODULE_KEYS - {
    "total_issues", "cancelled_issues", "completed_issues",
    "started_issues", "unstarted_issues", "backlog_issues",
}
MODULE_PATCH_KEYS = {
    "name", "description", "start_date", "target_date", "status", "lead",
    "external_source", "external_id",
}
MODULE_ISSUE_KEYS = {
    "id", "created_at", "updated_at", "deleted_at", "module", "issue",
    "project", "workspace",
}

UNKNOWN_ID = "99999999-9999-4999-8999-999999999999"


class _StatsDb:
    """dbstats adapter over a raw psycopg connection."""

    def __init__(self, conn):
        self.conn = conn

    def execute(self, sql, params=None):
        with self.conn.cursor() as cur:
            cur.execute(sql, params or ())

    def fetchone(self, sql, params=None):
        from psycopg.rows import dict_row
        with self.conn.cursor(row_factory=dict_row) as cur:
            cur.execute(sql, params or ())
            return cur.fetchone()

    def fetchall(self, sql, params=None):
        from psycopg.rows import dict_row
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


def _set_project_archived(db_conn, value=True):
    with db_conn.cursor() as cur:
        if value:
            cur.execute(
                "update projects set archived_at=now() where id=%s", [PROJ]
            )
        else:
            cur.execute(
                "update projects set archived_at=null where id=%s", [PROJ]
            )
    db_conn.commit()


def _set_project_module_view(db_conn, value):
    with db_conn.cursor() as cur:
        cur.execute(
            "update projects set module_view=%s where id=%s", [value, PROJ]
        )
    db_conn.commit()


def _new_past_cycle(client, name="CT i14 past cycle"):
    r = client.post(
        api.cycles_url(SLUG, PROJ),
        json={
            "name": name,
            "start_date": "2020-01-01",
            "end_date": "2020-01-02",
        },
    )
    assert r.status_code == 201, r.text
    return r.json()["id"]


def _new_draft_cycle(client, name="CT i14 draft cycle"):
    r = client.post(api.cycles_url(SLUG, PROJ), json={"name": name})
    assert r.status_code == 201, r.text
    return r.json()["id"]


def _new_module(client, name="CT i14 module"):
    r = client.post(api.modules_url(SLUG, PROJ), json={"name": name})
    assert r.status_code == 201, r.text
    return r.json()["id"]


def _read_targets(project_id, cycle_id, issue_id, module_id, issue_id2):
    return {
        "cycle.list": api.cycles_url(SLUG, project_id),
        "cycle.get": api.cycle_detail_url(SLUG, project_id, cycle_id),
        "cycle.archived_list": api.archived_cycles_url(SLUG, project_id),
        "cycle.list_issues": api.cycle_issues_url(SLUG, project_id, cycle_id),
        "cycle.get_issue": api.cycle_issue_detail_url(
            SLUG, project_id, cycle_id, issue_id
        ),
        "module.list": api.modules_url(SLUG, project_id),
        "module.get": api.module_detail_url(SLUG, project_id, module_id),
        "module.archived_list": api.archived_modules_url(SLUG, project_id),
        "module.list_issues": api.module_issues_url(
            SLUG, project_id, module_id
        ),
    }


def _default_targets():
    return _read_targets(
        PROJ,
        db.CYCLE_ACTIVE_ID,
        db.ISSUE_STARTED_ID,
        db.MODULE_ACTIVE_ID,
        db.ISSUE_UNSTARTED_ID,
    )


# ---------------------------------------------------------------------------
# Reads across both families
# ---------------------------------------------------------------------------

def test_reads_permission_matrix_and_isolation(
    admin_client, member_client, guest_client, outsider_client, anon_client
):
    targets = _default_targets()
    for action, url in targets.items():
        for role, client in (
            ("admin", admin_client),
            ("member", member_client),
            ("guest", guest_client),
        ):
            r = client.get(url)
            assert r.status_code == 200, (action, role, r.text[:400])
        for role, client in (
            ("outsider", outsider_client),
            ("ws_admin_guest", None),
        ):
            if client is None:
                continue
            r = client.get(url)
            assert r.status_code == 403, (action, role, r.text[:400])
            assert r.json() == CLASS_DENIAL, (action, role)
        r = anon_client.get(url)
        assert r.status_code == 401, (action, r.text[:400])
        assert r.json() == ANON

        # Tenant isolation: admin of A on workspace B's path is refused.
        cross_targets = _read_targets(
            db.PROJ_B_ID,
            db.CYCLE_ACTIVE_ID,
            db.ISSUE_STARTED_ID,
            db.MODULE_ACTIVE_ID,
            db.ISSUE_UNSTARTED_ID,
        )
        cross = admin_client.get(
            cross_targets[action].replace(f"/{SLUG}/", f"/{db.WS_B_SLUG}/")
            if f"/{SLUG}/" in cross_targets[action]
            else cross_targets[action]
        )
        assert cross.status_code == 403, (action, cross.text[:300])
        assert cross.json() == CLASS_DENIAL, action


def test_read_shapes_and_guest_has_no_row_scope(
    admin_client, member_client, guest_client
):
    # Cycle list: paginated envelope, bare annotated cycle rows.
    r = admin_client.get(api.cycles_url(SLUG, PROJ))
    assert r.status_code == 200, r.text[:400]
    body = r.json()
    assert PAGINATED_KEYS <= set(body), sorted(PAGINATED_KEYS - set(body))
    assert body["total_count"] == 3
    by_name = {c["name"]: c for c in body["results"]}
    assert CYCLE_KEYS <= set(by_name["CT active cycle"])
    assert "CT archived cycle" not in by_name

    # Cycle detail.
    r = admin_client.get(api.cycle_detail_url(SLUG, PROJ, db.CYCLE_ACTIVE_ID))
    assert r.status_code == 200, r.text[:400]
    detail = r.json()
    assert CYCLE_KEYS <= set(detail)
    assert detail["total_issues"] == 2
    assert detail["started_issues"] == 1
    assert detail["completed_issues"] == 1

    # Archived cycles list (paginated).
    r = admin_client.get(api.archived_cycles_url(SLUG, PROJ))
    assert r.status_code == 200, r.text[:400]
    archived = r.json()
    assert PAGINATED_KEYS <= set(archived)
    entry = next(
        c for c in archived["results"] if c["id"] == db.CYCLE_ARCHIVED_ID
    )
    assert CYCLE_KEYS <= set(entry)
    assert entry["archived_at"] is not None

    # Cycle issues list and detail.
    r = admin_client.get(
        api.cycle_issues_url(SLUG, PROJ, db.CYCLE_ACTIVE_ID)
    )
    assert r.status_code == 200, r.text[:400]
    issues = r.json()
    assert PAGINATED_KEYS <= set(issues)
    assert issues["total_count"] == 2
    for row in issues["results"]:
        assert ISSUE_KEYS <= set(row)
    assert {row["id"] for row in issues["results"]} == {
        db.ISSUE_STARTED_ID, db.ISSUE_COMPLETED_ID
    }

    r = admin_client.get(
        api.cycle_issue_detail_url(
            SLUG, PROJ, db.CYCLE_ACTIVE_ID, db.ISSUE_STARTED_ID
        )
    )
    assert r.status_code == 200, r.text[:400]
    bridge = r.json()
    assert CYCLE_ISSUE_KEYS <= set(bridge)
    assert bridge["issue"] == db.ISSUE_STARTED_ID

    # Module list/detail/archived list/module issues list.
    r = admin_client.get(api.modules_url(SLUG, PROJ))
    assert r.status_code == 200, r.text[:400]
    modules = r.json()
    assert PAGINATED_KEYS <= set(modules)
    assert modules["total_count"] == 2
    by_name = {m["name"]: m for m in modules["results"]}
    assert MODULE_KEYS <= set(by_name["CT active module"])
    assert by_name["CT active module"]["total_issues"] == 1

    r = admin_client.get(api.module_detail_url(SLUG, PROJ, db.MODULE_ACTIVE_ID))
    assert r.status_code == 200, r.text[:400]
    mod = r.json()
    assert MODULE_KEYS <= set(mod)
    assert mod["total_issues"] == 1

    r = admin_client.get(api.archived_modules_url(SLUG, PROJ))
    assert r.status_code == 200, r.text[:400]
    archived_mods = r.json()
    assert PAGINATED_KEYS <= set(archived_mods)
    entry = next(
        m
        for m in archived_mods["results"]
        if m["id"] == db.MODULE_ARCHIVED_ID
    )
    assert MODULE_KEYS <= set(entry)
    assert entry["archived_at"] is not None

    r = admin_client.get(
        api.module_issues_url(SLUG, PROJ, db.MODULE_ACTIVE_ID)
    )
    assert r.status_code == 200, r.text[:400]
    mod_issues = r.json()
    assert PAGINATED_KEYS <= set(mod_issues)
    assert mod_issues["total_count"] == 1
    assert ISSUE_KEYS <= set(mod_issues["results"][0])
    assert mod_issues["results"][0]["id"] == db.ISSUE_UNSTARTED_ID

    # V1 has no guest row scoping: a GUEST project member sees every row in
    # the cycle/module issue lists.
    r = guest_client.get(
        api.cycle_issues_url(SLUG, PROJ, db.CYCLE_ACTIVE_ID)
    )
    assert r.status_code == 200, r.text[:400]
    assert r.json()["total_count"] == 2
    r = guest_client.get(
        api.module_issues_url(SLUG, PROJ, db.MODULE_ACTIVE_ID)
    )
    assert r.status_code == 200, r.text[:400]
    assert r.json()["total_count"] == 1
    r = guest_client.get(api.cycles_url(SLUG, PROJ))
    assert r.status_code == 200, r.text[:400]
    assert r.json()["total_count"] == 3
    r = guest_client.get(api.archived_cycles_url(SLUG, PROJ))
    assert r.status_code == 200, r.text[:400]


def test_read_query_counts_and_timing(admin_client, db_conn):
    stats = _StatsDb(db_conn)
    if not dbstats.available(stats):
        pytest.skip("pg_stat_statements unavailable")
    for action, url in _default_targets().items():
        _, queries, median_ms, samples = _measure(admin_client, url, stats)
        print(
            f"PILOT_MEASURE v1_{action} queries={queries} "
            f"median_ms={median_ms:.2f} samples={samples}"
        )
        assert queries > 0, action
        assert queries <= 300, (action, samples)
        assert median_ms <= 5000.0, (action, median_ms)


def test_archived_project_is_not_filtered_on_v1_reads_or_writes(
    admin_client, db_conn
):
    _set_project_archived(db_conn, True)
    try:
        for action, url in _default_targets().items():
            r = admin_client.get(url)
            assert r.status_code == 200, (action, r.text[:400])
            if action == "cycle.list":
                assert r.json()["total_count"] == 3, action
            elif action == "module.list":
                assert r.json()["total_count"] == 2, action
            elif action == "cycle.list_issues":
                assert r.json()["total_count"] == 0, action
            elif action == "module.list_issues":
                assert r.json()["total_count"] == 0, action

        r = admin_client.post(
            api.cycles_url(SLUG, PROJ),
            json={"name": "CT i14 archived proj cycle"},
        )
        assert r.status_code == 201, r.text[:400]
        r = admin_client.patch(
            api.cycle_detail_url(SLUG, PROJ, db.CYCLE_DRAFT_ID),
            json={"name": "CT i14 archived proj renamed"},
        )
        assert r.status_code == 200, r.text[:400]

        r = admin_client.post(
            api.modules_url(SLUG, PROJ),
            json={"name": "CT i14 archived proj module"},
        )
        assert r.status_code == 201, r.text[:400]
        r = admin_client.patch(
            api.module_detail_url(SLUG, PROJ, db.MODULE_ACTIVE_ID),
            json={"name": "CT i14 archived proj module rename"},
        )
        assert r.status_code == 200, r.text[:400]
    finally:
        _set_project_archived(db_conn, False)


def test_workspace_admin_has_no_project_guest_bypass_in_v1(
    admin_client, db_conn
):
    user = db.create_user(db_conn, "i14wsadmin")
    uid = user["id"]
    ws_member = db.add_workspace_member(
        db_conn, db.WS_A_ID, uid, role=20
    )
    proj_member = db.add_project_member(
        db_conn, db.WS_A_ID, PROJ, uid, role=5
    )
    token = db.create_api_token(db_conn, uid, "i14wsadmin")
    try:
        with api.client_for(token["token"]) as client:
            # Safe methods only need any active project role (guest suffices).
            assert client.get(api.cycles_url(SLUG, PROJ)).status_code == 200
            assert (
                client.get(
                    api.module_issues_url(SLUG, PROJ, db.MODULE_ACTIVE_ID)
                ).status_code
                == 200
            )
            # Writes need project ADMIN/MEMBER: workspace ADMIN does not
            # bypass the project role in v1.
            for method, url, kwargs in [
                ("post", api.cycles_url(SLUG, PROJ), {"json": {"name": "x"}}),
                (
                    "patch",
                    api.cycle_detail_url(SLUG, PROJ, db.CYCLE_DRAFT_ID),
                    {"json": {"name": "x"}},
                ),
                ("post", api.modules_url(SLUG, PROJ), {"json": {"name": "x"}}),
                (
                    "post",
                    api.module_archive_url(SLUG, PROJ, db.MODULE_COMPLETED_ID),
                    {},
                ),
            ]:
                r = getattr(client, method)(url, **kwargs)
                assert r.status_code == 403, (method, url, r.text[:300])
                assert r.json() == CLASS_DENIAL
    finally:
        with db_conn.cursor() as cur:
            cur.execute("delete from api_tokens where id = %s", [token["id"]])
            cur.execute(
                "delete from project_members where id = %s",
                [proj_member["id"]],
            )
            cur.execute(
                "delete from workspace_members where id = %s",
                [ws_member["id"]],
            )
            cur.execute("delete from users where id = %s", [uid])
        db_conn.commit()


def test_cycle_archive_workspace_admin_guest_bypass(admin_client, db_conn):
    """DIFF-106: cycle archive/unarchive applies the web workspace-admin
    exception on v1 (DR-86), unlike the other v1 cycle/module writes."""
    user = db.create_user(db_conn, "i14wsadmincycarch")
    uid = user["id"]
    ws_member = db.add_workspace_member(db_conn, db.WS_A_ID, uid, role=20)
    proj_member = db.add_project_member(
        db_conn, db.WS_A_ID, PROJ, uid, role=5
    )
    token = db.create_api_token(db_conn, uid, "i14wsadmincycarch")
    cid = _new_past_cycle(admin_client, "CT i14 wsadmin archive")
    try:
        with api.client_for(token["token"]) as client:
            r = client.post(api.cycle_archive_url(SLUG, PROJ, cid))
            assert r.status_code == 204, r.text[:300]
            r = client.delete(api.cycle_unarchive_url(SLUG, PROJ, cid))
            assert r.status_code == 204, r.text[:300]
    finally:
        with db_conn.cursor() as cur:
            # The archive stamped updated_by_id to the token user.
            cur.execute("delete from cycles where id = %s", [cid])
            cur.execute("delete from api_tokens where id = %s", [token["id"]])
            cur.execute(
                "delete from project_members where id = %s",
                [proj_member["id"]],
            )
            cur.execute(
                "delete from workspace_members where id = %s",
                [ws_member["id"]],
            )
            cur.execute("delete from users where id = %s", [uid])
        db_conn.commit()



def test_cycle_remove_issue_workspace_admin_guest_bypass(
    admin_client, db_conn
):
    """DIFF-109: cycle.remove_issue applies the web workspace-admin
    exception on v1 (DR-86)."""
    user = db.create_user(db_conn, "i14wsadmincycremove")
    uid = user["id"]
    ws_member = db.add_workspace_member(db_conn, db.WS_A_ID, uid, role=20)
    proj_member = db.add_project_member(
        db_conn, db.WS_A_ID, PROJ, uid, role=5
    )
    token = db.create_api_token(db_conn, uid, "i14wsadmincycremove")
    cid = _new_draft_cycle(admin_client, "CT i14 wsadmin remove")
    r = admin_client.post(
        api.cycle_issues_url(SLUG, PROJ, cid),
        json={"issues": [db.ISSUE_BACKLOG_ID]},
    )
    assert r.status_code == 200, r.text[:300]
    try:
        with api.client_for(token["token"]) as client:
            r = client.delete(
                api.cycle_issue_detail_url(
                    SLUG, PROJ, cid, db.ISSUE_BACKLOG_ID
                )
            )
            assert r.status_code == 204, r.text[:300]
            r = client.delete(
                api.cycle_issue_detail_url(
                    SLUG, PROJ, cid, db.ISSUE_BACKLOG_ID
                )
            )
            assert r.status_code == 404, r.text[:300]
            assert r.json() == NOT_FOUND
    finally:
        with db_conn.cursor() as cur:
            # The remove stamped updated_by_id to the token user.
            cur.execute(
                "delete from cycle_issues where cycle_id = %s", [cid]
            )
            cur.execute("delete from cycles where id = %s", [cid])
            cur.execute(
                "delete from api_tokens where id = %s", [token["id"]]
            )
            cur.execute(
                "delete from project_members where id = %s",
                [proj_member["id"]],
            )
            cur.execute(
                "delete from workspace_members where id = %s",
                [ws_member["id"]],
            )
            cur.execute("delete from users where id = %s", [uid])
        db_conn.commit()

# ---------------------------------------------------------------------------
# Cycle writes
# ---------------------------------------------------------------------------

def test_cycle_create_update_validation_and_permissions(
    admin_client, member_client, guest_client, outsider_client, anon_client,
    db_conn,
):
    # Create role matrix.
    for role, client in (("admin", admin_client), ("member", member_client)):
        r = client.post(
            api.cycles_url(SLUG, PROJ), json={"name": f"CT i14 create {role}"}
        )
        assert r.status_code == 201, (role, r.text[:400])
        body = r.json()
        assert CYCLE_CREATE_KEYS <= set(body), (
            role, sorted(CYCLE_CREATE_KEYS - set(body))
        )
        assert "total_issues" not in body
    for role, client in (
        ("guest", guest_client), ("outsider", outsider_client)
    ):
        r = client.post(api.cycles_url(SLUG, PROJ), json={"name": "nope"})
        assert r.status_code == 403, (role, r.text[:300])
        assert r.json() == CLASS_DENIAL, role
    r = anon_client.post(api.cycles_url(SLUG, PROJ), json={"name": "nope"})
    assert r.status_code == 401, r.text[:300]
    assert r.json() == ANON

    # Create validation: missing name, date XOR, start after end, external
    # duplicate (409 with clash id).
    r = admin_client.post(api.cycles_url(SLUG, PROJ), json={})
    assert r.status_code == 400, r.text[:300]
    r = admin_client.post(
        api.cycles_url(SLUG, PROJ),
        json={"name": "CT i14 lone", "end_date": "2020-01-02"},
    )
    assert r.status_code == 400, r.text[:300]
    assert r.json() == DATE_XOR
    r = admin_client.post(
        api.cycles_url(SLUG, PROJ),
        json={
            "name": "CT i14 backwards",
            "start_date": "2020-01-05",
            "end_date": "2020-01-02",
        },
    )
    assert r.status_code == 400, r.text[:300]
    assert r.json() == START_AFTER_END

    r = admin_client.post(
        api.cycles_url(SLUG, PROJ),
        json={
            "name": "CT i14 ext a",
            "external_id": "i14-ext-1",
            "external_source": "github",
        },
    )
    assert r.status_code == 201, r.text[:400]
    first_id = r.json()["id"]
    r = admin_client.post(
        api.cycles_url(SLUG, PROJ),
        json={
            "name": "CT i14 ext b",
            "external_id": "i14-ext-1",
            "external_source": "github",
        },
    )
    assert r.status_code == 409, r.text[:300]
    assert r.json() == {
        "error": (
            "Cycle with the same external id and external source already "
            "exists"
        ),
        "id": first_id,
    }

    # PATCH matrix on fresh draft cycles.
    for role, client in (("admin", admin_client), ("member", member_client)):
        cid = _new_draft_cycle(admin_client, f"CT i14 patch {role}")
        r = client.patch(
            api.cycle_detail_url(SLUG, PROJ, cid),
            json={"name": f"CT i14 patched {role}"},
        )
        assert r.status_code == 200, (role, r.text[:400])
        body = r.json()
        assert CYCLE_CREATE_KEYS <= set(body)
        assert body["name"] == f"CT i14 patched {role}"
        # Every PATCH re-stamps owned_by to the actor (PB-1724).
        expected_owner = (
            db.ADMIN_ID if role == "admin" else db.MEMBER_ID
        )
        assert body["owned_by"] == expected_owner
    cid = _new_draft_cycle(admin_client, "CT i14 patch denied")
    for role, client in (
        ("guest", guest_client), ("outsider", outsider_client)
    ):
        r = client.patch(
            api.cycle_detail_url(SLUG, PROJ, cid), json={"name": "nope"}
        )
        assert r.status_code == 403, (role, r.text[:300])
        assert r.json() == CLASS_DENIAL, role
    r = anon_client.patch(
        api.cycle_detail_url(SLUG, PROJ, cid), json={"name": "nope"}
    )
    assert r.status_code == 401, r.text[:300]
    assert r.json() == ANON

    # PATCH re-stamps owned_by to the acting user (PB-1724).
    r = member_client.patch(
        api.cycle_detail_url(SLUG, PROJ, cid), json={"name": "CT i14 owner"}
    )
    assert r.status_code == 200, r.text[:400]
    assert r.json()["owned_by"] == db.MEMBER_ID

    # PATCH missing / archived / completed.
    r = admin_client.patch(
        api.cycle_detail_url(SLUG, PROJ, UNKNOWN_ID), json={"name": "x"}
    )
    assert r.status_code == 404, r.text[:300]
    assert r.json() == NOT_FOUND
    r = admin_client.patch(
        api.cycle_detail_url(SLUG, PROJ, db.CYCLE_ARCHIVED_ID),
        json={"name": "x"},
    )
    assert r.status_code == 400, r.text[:300]
    assert r.json() == CYCLE_ARCHIVED_EDIT
    r = admin_client.patch(
        api.cycle_detail_url(SLUG, PROJ, db.CYCLE_COMPLETED_ID),
        json={"name": "x"},
    )
    assert r.status_code == 400, r.text[:300]
    assert r.json() == CYCLE_COMPLETED_EDIT

    # PB-1718: sort_order in the body satisfies the completed gate, then is
    # silently dropped while a supplied name still edits the row.
    r = admin_client.patch(
        api.cycle_detail_url(SLUG, PROJ, db.CYCLE_COMPLETED_ID),
        json={"sort_order": 12.5, "name": "CT i14 completed rename"},
    )
    assert r.status_code == 200, r.text[:400]
    body = r.json()
    assert body["name"] == "CT i14 completed rename"
    assert body["sort_order"] == 65535.0

    # External duplicate on PATCH answers 409 with the edited row's id.
    r = admin_client.patch(
        api.cycle_detail_url(SLUG, PROJ, db.CYCLE_DRAFT_ID),
        json={"external_id": "i14-ext-1", "external_source": "github"},
    )
    assert r.status_code == 409, r.text[:300]
    assert r.json() == {
        "error": (
            "Cycle with the same external id and external source already "
            "exists"
        ),
        "id": db.CYCLE_DRAFT_ID,
    }


def test_cycle_delete_permissions_and_creator_rule(
    admin_client, member_client, guest_client, outsider_client, anon_client,
    db_conn,
):
    # Admin non-owner passes.
    cid = _new_past_cycle(admin_client, "CT i14 delete admin")
    r = admin_client.delete(api.cycle_detail_url(SLUG, PROJ, cid))
    assert r.status_code == 204, r.text[:300]

    # Member non-creator gets the shared class denial body (DIFF-117).
    cid = _new_draft_cycle(admin_client, "CT i14 delete member denied")
    r = member_client.delete(api.cycle_detail_url(SLUG, PROJ, cid))
    assert r.status_code == 403, r.text[:300]
    assert r.json() == CLASS_DENIAL

    # Creator rule reads created_by_id (DIFF-116): a member who created the
    # cycle can delete it without the ADMIN role, and patching the cycle no
    # longer transfers that creator exception (the old owned_by_id rule).
    cid_creator = _new_draft_cycle(member_client, "CT i14 delete member creator")
    r = member_client.delete(api.cycle_detail_url(SLUG, PROJ, cid_creator))
    assert r.status_code == 204, r.text[:300]
    assert member_client.patch(
        api.cycle_detail_url(SLUG, PROJ, cid), json={"name": "CT i14 not owner"}
    ).status_code == 200
    r = member_client.delete(api.cycle_detail_url(SLUG, PROJ, cid))
    assert r.status_code == 403, r.text[:300]
    assert r.json() == CLASS_DENIAL

    # Gate runs before the creator rule.
    cid = _new_past_cycle(admin_client, "CT i14 delete gate")
    r = guest_client.delete(api.cycle_detail_url(SLUG, PROJ, cid))
    assert r.status_code == 403, r.text[:300]
    assert r.json() == CLASS_DENIAL
    r = outsider_client.delete(api.cycle_detail_url(SLUG, PROJ, cid))
    assert r.status_code == 403, r.text[:300]
    assert r.json() == CLASS_DENIAL
    r = anon_client.delete(api.cycle_detail_url(SLUG, PROJ, cid))
    assert r.status_code == 401, r.text[:300]
    assert r.json() == ANON

    r = admin_client.delete(api.cycle_detail_url(SLUG, PROJ, UNKNOWN_ID))
    assert r.status_code == 404, r.text[:300]
    assert r.json() == NOT_FOUND

    # Soft delete leaves the row with deleted_at set.
    r = admin_client.delete(api.cycle_detail_url(SLUG, PROJ, cid))
    assert r.status_code == 204, r.text[:300]
    row = db.fetch_cycle(db_conn, cid)
    assert row is not None and row[2] is not None


def test_cycle_delete_workspace_admin_guest_bypass(admin_client, db_conn):
    """DIFF-115: cycle.delete applies the web workspace-admin exception on
    v1 (DR-86)."""
    user = db.create_user(db_conn, "i14wsadmincycledelete")
    uid = user["id"]
    ws_member = db.add_workspace_member(db_conn, db.WS_A_ID, uid, role=20)
    proj_member = db.add_project_member(
        db_conn, db.WS_A_ID, PROJ, uid, role=5
    )
    token = db.create_api_token(db_conn, uid, "i14wsadmincycledelete")
    cid = _new_draft_cycle(admin_client, "CT i14 wsadmin delete")
    try:
        with api.client_for(token["token"]) as client:
            r = client.delete(api.cycle_detail_url(SLUG, PROJ, cid))
            assert r.status_code == 204, r.text[:300]
            r = client.delete(api.cycle_detail_url(SLUG, PROJ, cid))
            assert r.status_code == 404, r.text[:300]
            assert r.json() == NOT_FOUND
    finally:
        with db_conn.cursor() as cur:
            # The delete stamped updated_by_id to the token user.
            cur.execute("delete from cycles where id = %s", [cid])
            cur.execute("delete from api_tokens where id = %s", [token["id"]])
            cur.execute(
                "delete from project_members where id = %s",
                [proj_member["id"]],
            )
            cur.execute(
                "delete from workspace_members where id = %s",
                [ws_member["id"]],
            )
            cur.execute("delete from users where id = %s", [uid])
        db_conn.commit()


def test_cycle_issue_add_list_get_remove(
    admin_client, member_client, guest_client, outsider_client, anon_client,
    db_conn,
):
    # Add issues: admin/member 200 with the bridge rows.
    r = admin_client.post(
        api.cycle_issues_url(SLUG, PROJ, db.CYCLE_ACTIVE_ID),
        json={"issues": [db.ISSUE_BACKLOG_ID]},
    )
    assert r.status_code == 200, r.text[:400]
    rows = r.json()
    assert isinstance(rows, list)
    assert CYCLE_ISSUE_KEYS <= set(rows[0])
    assert rows[0]["issue"] == db.ISSUE_BACKLOG_ID

    cid = _new_draft_cycle(admin_client, "CT i14 bridge member")
    r = member_client.post(
        api.cycle_issues_url(SLUG, PROJ, cid),
        json={"issues": [db.ISSUE_UNSTARTED_ID]},
    )
    assert r.status_code == 200, r.text[:400]
    assert CYCLE_ISSUE_KEYS <= set(r.json()[0])

    # Permission denials on add/get/remove.
    for role, client in (
        ("guest", guest_client), ("outsider", outsider_client)
    ):
        r = client.post(
            api.cycle_issues_url(SLUG, PROJ, db.CYCLE_ACTIVE_ID),
            json={"issues": [db.ISSUE_CANCELLED_ID]},
        )
        assert r.status_code == 403, (role, r.text[:300])
        assert r.json() == CLASS_DENIAL, role
    r = anon_client.post(
        api.cycle_issues_url(SLUG, PROJ, db.CYCLE_ACTIVE_ID),
        json={"issues": [db.ISSUE_CANCELLED_ID]},
    )
    assert r.status_code == 401, r.text[:300]
    assert r.json() == ANON

    # Add validation: falsy issues -> two-key MISSING_WORK_ITEMS; completed
    # cycle -> CYCLE_COMPLETED; missing cycle 404 beats invalid UUID 400.
    for body in ({}, {"issues": []}, {"issues": None}, {"issues": False}):
        r = admin_client.post(
            api.cycle_issues_url(SLUG, PROJ, db.CYCLE_ACTIVE_ID), json=body
        )
        assert r.status_code == 400, (body, r.text[:300])
        assert r.json() == {
            "error": "Work items are required",
            "code": "MISSING_WORK_ITEMS",
        }, body
    r = admin_client.post(
        api.cycle_issues_url(SLUG, PROJ, db.CYCLE_COMPLETED_ID),
        json={"issues": [db.ISSUE_STARTED_ID]},
    )
    assert r.status_code == 400, r.text[:300]
    assert r.json() == {
        "code": "CYCLE_COMPLETED",
        "message": (
            "The Cycle has already been completed so no new issues can be "
            "added"
        ),
    }
    r = admin_client.post(
        api.cycle_issues_url(SLUG, PROJ, UNKNOWN_ID),
        json={"issues": ["not-a-uuid"]},
    )
    assert r.status_code == 404, r.text[:300]
    assert r.json() == NOT_FOUND
    r = admin_client.post(
        api.cycle_issues_url(SLUG, PROJ, db.CYCLE_ACTIVE_ID),
        json={"issues": ["not-a-uuid"]},
    )
    assert r.status_code == 400, r.text[:300]
    assert r.json() == INVALID_DETAIL

    # Detail GET: guest can read; outsider denied; missing bridge 404.
    r = guest_client.get(
        api.cycle_issue_detail_url(
            SLUG, PROJ, db.CYCLE_ACTIVE_ID, db.ISSUE_BACKLOG_ID
        )
    )
    assert r.status_code == 200, r.text[:400]
    assert CYCLE_ISSUE_KEYS <= set(r.json())
    r = outsider_client.get(
        api.cycle_issue_detail_url(
            SLUG, PROJ, db.CYCLE_ACTIVE_ID, db.ISSUE_BACKLOG_ID
        )
    )
    assert r.status_code == 403, r.text[:300]
    assert r.json() == CLASS_DENIAL
    r = admin_client.get(
        api.cycle_issue_detail_url(
            SLUG, PROJ, db.CYCLE_ACTIVE_ID, db.ISSUE_CANCELLED_ID
        )
    )
    assert r.status_code == 404, r.text[:300]
    assert r.json() == NOT_FOUND

    # Remove issue: admin/member 204; guest/outsider 403; missing 404.
    r = admin_client.delete(
        api.cycle_issue_detail_url(
            SLUG, PROJ, db.CYCLE_ACTIVE_ID, db.ISSUE_BACKLOG_ID
        )
    )
    assert r.status_code == 204, r.text[:300]
    r = member_client.delete(
        api.cycle_issue_detail_url(SLUG, PROJ, cid, db.ISSUE_UNSTARTED_ID)
    )
    assert r.status_code == 204, r.text[:300]
    for role, client in (
        ("guest", guest_client), ("outsider", outsider_client)
    ):
        r = client.delete(
            api.cycle_issue_detail_url(
                SLUG, PROJ, db.CYCLE_ACTIVE_ID, db.ISSUE_COMPLETED_ID
            )
        )
        assert r.status_code == 403, (role, r.text[:300])
        assert r.json() == CLASS_DENIAL, role
    r = anon_client.delete(
        api.cycle_issue_detail_url(
            SLUG, PROJ, db.CYCLE_ACTIVE_ID, db.ISSUE_COMPLETED_ID
        )
    )
    assert r.status_code == 401, r.text[:300]
    assert r.json() == ANON
    r = admin_client.delete(
        api.cycle_issue_detail_url(
            SLUG, PROJ, db.CYCLE_ACTIVE_ID, db.ISSUE_BACKLOG_ID
        )
    )
    assert r.status_code == 404, r.text[:300]
    assert r.json() == NOT_FOUND

    # Multi-add answers the full bridge list (query order, not input order);
    # both newly linked issues are present (PB-1721: set-order hash random
    # in Django, so the response order itself is not pinned).
    multi = _new_draft_cycle(admin_client, "CT i14 multi add")
    r = admin_client.post(
        api.cycle_issues_url(SLUG, PROJ, multi),
        json={"issues": [db.ISSUE_BACKLOG_ID, db.ISSUE_UNSTARTED_ID]},
    )
    assert r.status_code == 200, r.text[:400]
    rows = r.json()
    assert {row["issue"] for row in rows} == {
        db.ISSUE_BACKLOG_ID, db.ISSUE_UNSTARTED_ID
    }
    assert all(CYCLE_ISSUE_KEYS <= set(row) for row in rows)


def test_cycle_transfer_permissions_validation_and_pb(
    admin_client, member_client, guest_client, outsider_client, anon_client,
    db_conn,
):
    # Permission denials.
    for role, client in (
        ("guest", guest_client), ("outsider", outsider_client)
    ):
        r = client.post(
            api.cycle_transfer_url(SLUG, PROJ, db.CYCLE_COMPLETED_ID),
            json={"new_cycle_id": db.CYCLE_ACTIVE_ID},
        )
        assert r.status_code == 403, (role, r.text[:300])
        assert r.json() == CLASS_DENIAL, role
    r = anon_client.post(
        api.cycle_transfer_url(SLUG, PROJ, db.CYCLE_COMPLETED_ID),
        json={"new_cycle_id": db.CYCLE_ACTIVE_ID},
    )
    assert r.status_code == 401, r.text[:300]
    assert r.json() == ANON

    # Validation: missing/falsy target, old cycle not completed, missing
    # old cycle, unknown target (PB-1723/PB-0119), target ended.
    r = admin_client.post(
        api.cycle_transfer_url(SLUG, PROJ, db.CYCLE_COMPLETED_ID), json={}
    )
    assert r.status_code == 400, r.text[:300]
    assert r.json() == CYCLE_NEW_ID_REQUIRED
    r = admin_client.post(
        api.cycle_transfer_url(SLUG, PROJ, db.CYCLE_ACTIVE_ID),
        json={"new_cycle_id": db.CYCLE_COMPLETED_ID},
    )
    assert r.status_code == 400, r.text[:300]
    assert r.json() == CYCLE_TRANSFER_NOT_DONE
    r = admin_client.post(
        api.cycle_transfer_url(SLUG, PROJ, UNKNOWN_ID),
        json={"new_cycle_id": db.CYCLE_ACTIVE_ID},
    )
    assert r.status_code == 404, r.text[:300]
    assert r.json() == NOT_FOUND
    r = admin_client.post(
        api.cycle_transfer_url(SLUG, PROJ, db.CYCLE_COMPLETED_ID),
        json={"new_cycle_id": UNKNOWN_ID},
    )
    assert r.status_code == 500, r.text[:300]
    assert r.json() == GENERIC_500

    # Target ended: both cycles past -> destination completed guard.
    past_target = _new_past_cycle(admin_client, "CT i14 past target")
    r = admin_client.post(
        api.cycle_transfer_url(SLUG, PROJ, db.CYCLE_COMPLETED_ID),
        json={"new_cycle_id": past_target},
    )
    assert r.status_code == 400, r.text[:300]
    assert r.json()["error"] == (
        "The cycle where the issues are transferred is already completed"
    )

    # Success as member (link an open issue to the completed cycle first).
    with db_conn.cursor() as cur:
        cur.execute(
            "INSERT INTO cycle_issues (id, created_at, updated_at, cycle_id,"
            " issue_id, project_id, workspace_id) VALUES (gen_random_uuid(),"
            " now(), now(), %s, %s, %s, %s)",
            [db.CYCLE_COMPLETED_ID, db.ISSUE_BACKLOG_ID, PROJ, db.WS_A_ID],
        )
    db_conn.commit()
    r = member_client.post(
        api.cycle_transfer_url(SLUG, PROJ, db.CYCLE_COMPLETED_ID),
        json={"new_cycle_id": db.CYCLE_ACTIVE_ID},
    )
    assert r.status_code == 200, r.text[:400]
    assert r.json() == CYCLE_TRANSFER_SUCCESS

    # PB-1725: a dateless (draft) source cycle transfers freely.
    draft_issue = db.ISSUE_CANCELLED_ID
    with db_conn.cursor() as cur:
        cur.execute(
            "INSERT INTO cycle_issues (id, created_at, updated_at, cycle_id,"
            " issue_id, project_id, workspace_id) VALUES (gen_random_uuid(),"
            " now(), now(), %s, %s, %s, %s)",
            [db.CYCLE_DRAFT_ID, draft_issue, PROJ, db.WS_A_ID],
        )
    db_conn.commit()
    r = admin_client.post(
        api.cycle_transfer_url(SLUG, PROJ, db.CYCLE_DRAFT_ID),
        json={"new_cycle_id": db.CYCLE_ACTIVE_ID},
    )
    assert r.status_code == 200, r.text[:400]
    assert r.json() == CYCLE_TRANSFER_SUCCESS


def test_cycle_archive_unarchive_permissions_and_validation(
    admin_client, member_client, guest_client, outsider_client, anon_client,
):
    # Archive: admin/member 204 on separate completed cycles.
    for role, client in (("admin", admin_client), ("member", member_client)):
        cid = _new_past_cycle(admin_client, f"CT i14 archive {role}")
        r = client.post(api.cycle_archive_url(SLUG, PROJ, cid))
        assert r.status_code == 204, (role, r.text[:300])
        r = client.delete(api.cycle_unarchive_url(SLUG, PROJ, cid))
        assert r.status_code == 204, (role, r.text[:300])

    cid = _new_past_cycle(admin_client, "CT i14 archive denied")
    for role, client in (
        ("guest", guest_client), ("outsider", outsider_client)
    ):
        r = client.post(api.cycle_archive_url(SLUG, PROJ, cid))
        assert r.status_code == 403, (role, r.text[:300])
        assert r.json() == CLASS_DENIAL, role
    r = anon_client.post(api.cycle_archive_url(SLUG, PROJ, cid))
    assert r.status_code == 401, r.text[:300]
    assert r.json() == ANON

    # Archive validations: active cycle refused; draft 500 (PB-1719);
    # missing 404.
    r = admin_client.post(
        api.cycle_archive_url(SLUG, PROJ, db.CYCLE_ACTIVE_ID)
    )
    assert r.status_code == 400, r.text[:300]
    assert r.json() == CYCLE_ARCHIVE_ONLY_DONE
    r = admin_client.post(
        api.cycle_archive_url(SLUG, PROJ, db.CYCLE_DRAFT_ID)
    )
    assert r.status_code == 500, r.text[:300]
    assert r.json() == GENERIC_500
    r = admin_client.post(api.cycle_archive_url(SLUG, PROJ, UNKNOWN_ID))
    assert r.status_code == 404, r.text[:300]
    assert r.json() == NOT_FOUND
    # Gate precedes the lookup.
    r = guest_client.post(api.cycle_archive_url(SLUG, PROJ, UNKNOWN_ID))
    assert r.status_code == 403, r.text[:300]
    assert r.json() == CLASS_DENIAL

    # Unarchive: gate matrix, missing 404, clears archived_at.
    archived = _new_past_cycle(admin_client, "CT i14 unarchive")
    assert (
        admin_client.post(
            api.cycle_archive_url(SLUG, PROJ, archived)
        ).status_code
        == 204
    )
    for role, client in (
        ("guest", guest_client), ("outsider", outsider_client)
    ):
        r = client.delete(api.cycle_unarchive_url(SLUG, PROJ, archived))
        assert r.status_code == 403, (role, r.text[:300])
        assert r.json() == CLASS_DENIAL, role
    r = anon_client.delete(api.cycle_unarchive_url(SLUG, PROJ, archived))
    assert r.status_code == 401, r.text[:300]
    assert r.json() == ANON
    r = admin_client.delete(api.cycle_unarchive_url(SLUG, PROJ, UNKNOWN_ID))
    assert r.status_code == 404, r.text[:300]
    assert r.json() == NOT_FOUND
    r = admin_client.delete(api.cycle_unarchive_url(SLUG, PROJ, archived))
    assert r.status_code == 204, r.text[:300]
    r = admin_client.get(api.cycle_detail_url(SLUG, PROJ, archived))
    assert r.status_code == 200, r.text[:400]
    assert r.json()["archived_at"] is None


# ---------------------------------------------------------------------------
# Module writes
# ---------------------------------------------------------------------------

def test_module_create_update_validation_and_permissions(
    admin_client, member_client, guest_client, outsider_client, anon_client,
    db_conn,
):
    # Create matrix.
    for role, client in (("admin", admin_client), ("member", member_client)):
        r = client.post(
            api.modules_url(SLUG, PROJ),
            json={"name": f"CT i14 mod create {role}"},
        )
        assert r.status_code == 201, (role, r.text[:400])
        body = r.json()
        assert MODULE_CREATE_KEYS <= set(body), (
            role, sorted(MODULE_CREATE_KEYS - set(body))
        )
        assert "total_issues" not in body
    for role, client in (
        ("guest", guest_client), ("outsider", outsider_client)
    ):
        r = client.post(api.modules_url(SLUG, PROJ), json={"name": "nope"})
        assert r.status_code == 403, (role, r.text[:300])
        assert r.json() == CLASS_DENIAL, role
    r = anon_client.post(api.modules_url(SLUG, PROJ), json={"name": "nope"})
    assert r.status_code == 401, r.text[:300]
    assert r.json() == ANON

    # Create validation: missing name, dates, module_view disabled,
    # duplicate name (4-key body PB-1734), external duplicate 409.
    r = admin_client.post(api.modules_url(SLUG, PROJ), json={})
    assert r.status_code == 400, r.text[:300]
    r = admin_client.post(
        api.modules_url(SLUG, PROJ),
        json={
            "name": "CT i14 bad dates",
            "start_date": "2020-01-05",
            "target_date": "2020-01-02",
        },
    )
    assert r.status_code == 400, r.text[:300]
    assert r.json() == {
        "non_field_errors": ["Start date cannot exceed target date"]
    }

    _set_project_module_view(db_conn, False)
    try:
        r = admin_client.post(
            api.modules_url(SLUG, PROJ),
            json={"name": "CT i14 modules disabled"},
        )
        assert r.status_code == 400, r.text[:300]
        assert r.json() == MODULE_DISABLED
    finally:
        _set_project_module_view(db_conn, True)

    r = admin_client.post(
        api.modules_url(SLUG, PROJ), json={"name": "CT active module"}
    )
    assert r.status_code == 400, r.text[:300]
    assert r.json() == {
        "id": db.MODULE_ACTIVE_ID,
        "code": "MODULE_NAME_ALREADY_EXISTS",
        "error": "Module with this name already exists",
        "message": "Module with this name already exists",
    }

    r = admin_client.post(
        api.modules_url(SLUG, PROJ),
        json={
            "name": "CT i14 mod ext a",
            "external_id": "i14-mod-ext-1",
            "external_source": "github",
        },
    )
    assert r.status_code == 201, r.text[:400]
    first_id = r.json()["id"]
    r = admin_client.post(
        api.modules_url(SLUG, PROJ),
        json={
            "name": "CT i14 mod ext b",
            "external_id": "i14-mod-ext-1",
            "external_source": "github",
        },
    )
    assert r.status_code == 409, r.text[:300]
    assert r.json() == {
        "error": (
            "Module with the same external id and external source already "
            "exists"
        ),
        "id": first_id,
    }

    # PATCH: 8-key update serializer shape (PB-1735), no id.
    for role, client in (("admin", admin_client), ("member", member_client)):
        mid = _new_module(admin_client, f"CT i14 mod patch {role}")
        r = client.patch(
            api.module_detail_url(SLUG, PROJ, mid),
            json={"name": f"CT i14 mod patched {role}"},
        )
        assert r.status_code == 200, (role, r.text[:400])
        body = r.json()
        assert set(body) == MODULE_PATCH_KEYS, (
            role, sorted(set(body) ^ MODULE_PATCH_KEYS)
        )
        assert body["name"] == f"CT i14 mod patched {role}"

    mid = _new_module(admin_client, "CT i14 mod patch denied")
    for role, client in (
        ("guest", guest_client), ("outsider", outsider_client)
    ):
        r = client.patch(
            api.module_detail_url(SLUG, PROJ, mid), json={"name": "nope"}
        )
        assert r.status_code == 403, (role, r.text[:300])
        assert r.json() == CLASS_DENIAL, role
    r = anon_client.patch(
        api.module_detail_url(SLUG, PROJ, mid), json={"name": "nope"}
    )
    assert r.status_code == 401, r.text[:300]
    assert r.json() == ANON

    r = admin_client.patch(
        api.module_detail_url(SLUG, PROJ, UNKNOWN_ID), json={"name": "x"}
    )
    assert r.status_code == 404, r.text[:300]
    assert r.json() == NOT_FOUND
    r = admin_client.patch(
        api.module_detail_url(SLUG, PROJ, db.MODULE_ARCHIVED_ID),
        json={"name": "x"},
    )
    assert r.status_code == 400, r.text[:300]
    assert r.json() == MODULE_ARCHIVED_EDIT
    r = admin_client.patch(
        api.module_detail_url(SLUG, PROJ, mid),
        json={"name": "CT active module"},
    )
    assert r.status_code == 400, r.text[:300]
    assert r.json() == MODULE_DUP_NAME

    # PATCH external duplicate answers 409 with the edited module's id.
    r = admin_client.patch(
        api.module_detail_url(SLUG, PROJ, mid),
        json={"external_id": "i14-mod-ext-1", "external_source": "github"},
    )
    assert r.status_code == 409, r.text[:300]
    assert r.json() == {
        "error": (
            "Module with the same external id and external source already "
            "exists"
        ),
        "id": mid,
    }


def test_module_delete_creator_rule_and_permissions(
    admin_client, member_client, guest_client, outsider_client, anon_client,
    db_conn,
):
    # Admin non-creator passes.
    mid = _new_module(admin_client, "CT i14 mod delete admin")
    r = admin_client.delete(api.module_detail_url(SLUG, PROJ, mid))
    assert r.status_code == 204, r.text[:300]

    # Member non-creator: shared project gate class denial (DIFF-125).
    mid = _new_module(admin_client, "CT i14 mod delete member denied")
    r = member_client.delete(api.module_detail_url(SLUG, PROJ, mid))
    assert r.status_code == 403, r.text[:300]
    assert r.json() == CLASS_DENIAL

    # Permission check precedes the missing-module lookup on v1
    # (DIFF-126): a member non-creator gets 403 before the 404.
    r = member_client.delete(api.module_detail_url(SLUG, PROJ, UNKNOWN_ID))
    assert r.status_code == 403, r.text[:300]
    assert r.json() == CLASS_DENIAL

    # Member creator passes (created_by_id == actor).
    mid = _new_module(admin_client, "CT i14 mod delete member creator")
    with db_conn.cursor() as cur:
        cur.execute(
            "update modules set created_by_id=%s where id=%s",
            [db.MEMBER_ID, mid],
        )
    db_conn.commit()
    r = member_client.delete(api.module_detail_url(SLUG, PROJ, mid))
    assert r.status_code == 204, r.text[:300]

    # DIFF-124: the shared creator fast-path matches web and admits a
    # workspace-member project GUEST who created the module.
    mid = _new_module(admin_client, "CT i14 mod delete guest creator")
    with db_conn.cursor() as cur:
        cur.execute(
            "update modules set created_by_id=%s where id=%s",
            [db.GUEST_ID, mid],
        )
    db_conn.commit()
    r = guest_client.delete(api.module_detail_url(SLUG, PROJ, mid))
    assert r.status_code == 204, r.text[:300]

    # Non-creator guest and outsider still hit the class denial.
    mid = _new_module(admin_client, "CT i14 mod delete denied roles")
    for role, client in (
        ("guest", guest_client), ("outsider", outsider_client)
    ):
        r = client.delete(api.module_detail_url(SLUG, PROJ, mid))
        assert r.status_code == 403, (role, r.text[:300])
        assert r.json() == CLASS_DENIAL, role
    r = anon_client.delete(api.module_detail_url(SLUG, PROJ, mid))
    assert r.status_code == 401, r.text[:300]
    assert r.json() == ANON

    r = admin_client.delete(api.module_detail_url(SLUG, PROJ, UNKNOWN_ID))
    assert r.status_code == 404, r.text[:300]
    assert r.json() == NOT_FOUND

    # Soft delete.
    mid = _new_module(admin_client, "CT i14 mod delete soft")
    r = admin_client.delete(api.module_detail_url(SLUG, PROJ, mid))
    assert r.status_code == 204, r.text[:300]
    row = db.fetch_module(db_conn, mid)
    assert row is not None and row[2] is not None


def test_module_remove_issue_workspace_admin_guest_bypass(
    admin_client, db_conn
):
    """DIFF-112: module.remove_issue applies the web workspace-admin
    exception on v1 (DR-86)."""
    user = db.create_user(db_conn, "i14wsadminmodremove")
    uid = user["id"]
    ws_member = db.add_workspace_member(db_conn, db.WS_A_ID, uid, role=20)
    proj_member = db.add_project_member(
        db_conn, db.WS_A_ID, PROJ, uid, role=5
    )
    token = db.create_api_token(db_conn, uid, "i14wsadminmodremove")
    mid = _new_module(admin_client, "CT i14 wsadmin remove mod")
    r = admin_client.post(
        api.module_issues_url(SLUG, PROJ, mid),
        json={"issues": [db.ISSUE_BACKLOG_ID]},
    )
    assert r.status_code == 200, r.text[:300]
    try:
        with api.client_for(token["token"]) as client:
            r = client.delete(
                api.module_issue_detail_url(
                    SLUG, PROJ, mid, db.ISSUE_BACKLOG_ID
                )
            )
            assert r.status_code == 204, r.text[:300]
            r = client.delete(
                api.module_issue_detail_url(
                    SLUG, PROJ, mid, db.ISSUE_BACKLOG_ID
                )
            )
            assert r.status_code == 404, r.text[:300]
            assert r.json() == NOT_FOUND
    finally:
        with db_conn.cursor() as cur:
            # The remove stamped updated_by_id to the token user.
            cur.execute(
                "delete from module_issues where module_id = %s", [mid]
            )
            cur.execute("delete from modules where id = %s", [mid])
            cur.execute(
                "delete from api_tokens where id = %s", [token["id"]]
            )
            cur.execute(
                "delete from project_members where id = %s",
                [proj_member["id"]],
            )
            cur.execute(
                "delete from workspace_members where id = %s",
                [ws_member["id"]],
            )
            cur.execute("delete from users where id = %s", [uid])
        db_conn.commit()


def test_module_delete_workspace_admin_guest_bypass(admin_client, db_conn):
    """DIFF-123: module.delete applies the web workspace-admin exception
    on v1 (DR-86)."""
    user = db.create_user(db_conn, "i14wsadminmoddel")
    uid = user["id"]
    ws_member = db.add_workspace_member(db_conn, db.WS_A_ID, uid, role=20)
    proj_member = db.add_project_member(
        db_conn, db.WS_A_ID, PROJ, uid, role=5
    )
    token = db.create_api_token(db_conn, uid, "i14wsadminmoddel")
    mid = _new_module(admin_client, "CT i14 wsadmin delete mod")
    try:
        with api.client_for(token["token"]) as client:
            r = client.delete(api.module_detail_url(SLUG, PROJ, mid))
            assert r.status_code == 204, r.text[:300]
            r = client.delete(api.module_detail_url(SLUG, PROJ, mid))
            assert r.status_code == 404, r.text[:300]
            assert r.json() == NOT_FOUND
    finally:
        with db_conn.cursor() as cur:
            cur.execute("delete from module_issues where module_id = %s", [mid])
            cur.execute("delete from modules where id = %s", [mid])
            cur.execute(
                "delete from api_tokens where id = %s", [token["id"]]
            )
            cur.execute(
                "delete from project_members where id = %s",
                [proj_member["id"]],
            )
            cur.execute(
                "delete from workspace_members where id = %s",
                [ws_member["id"]],
            )
            cur.execute("delete from users where id = %s", [uid])
        db_conn.commit()


def test_module_issues_add_list_remove(
    admin_client, member_client, guest_client, outsider_client, anon_client,
    db_conn,
):
    # Add issues: admin/member 200 with full bridge list.
    r = admin_client.post(
        api.module_issues_url(SLUG, PROJ, db.MODULE_ACTIVE_ID),
        json={"issues": [db.ISSUE_STARTED_ID]},
    )
    assert r.status_code == 200, r.text[:400]
    rows = r.json()
    assert isinstance(rows, list)
    assert MODULE_ISSUE_KEYS <= set(rows[0])
    assert rows[0]["issue"] == db.ISSUE_STARTED_ID

    mid = _new_module(admin_client, "CT i14 mod issues member")
    r = member_client.post(
        api.module_issues_url(SLUG, PROJ, mid),
        json={"issues": [db.ISSUE_BACKLOG_ID]},
    )
    assert r.status_code == 200, r.text[:400]
    assert MODULE_ISSUE_KEYS <= set(r.json()[0])

    for role, client in (
        ("guest", guest_client), ("outsider", outsider_client)
    ):
        r = client.post(
            api.module_issues_url(SLUG, PROJ, db.MODULE_ACTIVE_ID),
            json={"issues": [db.ISSUE_CANCELLED_ID]},
        )
        assert r.status_code == 403, (role, r.text[:300])
        assert r.json() == CLASS_DENIAL, role
    r = anon_client.post(
        api.module_issues_url(SLUG, PROJ, db.MODULE_ACTIVE_ID),
        json={"issues": [db.ISSUE_CANCELLED_ID]},
    )
    assert r.status_code == 401, r.text[:300]
    assert r.json() == ANON

    # Add validation: missing/empty issues 400; null/scalar 500; missing
    # module 404 (before the invalid UUID 400); invalid UUID 400.
    for body in ({}, {"issues": []}, {"issues": ""}, {"issues": {}}):
        r = admin_client.post(
            api.module_issues_url(SLUG, PROJ, db.MODULE_ACTIVE_ID),
            json=body,
        )
        assert r.status_code == 400, (body, r.text[:300])
        assert r.json() == ISSUES_REQUIRED, body
    for body in ({"issues": None}, {"issues": 5}, {"issues": True}):
        r = admin_client.post(
            api.module_issues_url(SLUG, PROJ, db.MODULE_ACTIVE_ID),
            json=body,
        )
        assert r.status_code == 500, (body, r.text[:300])
        assert r.json() == GENERIC_500, body
    for body in (
        {"issues": ["not-a-uuid"]}, {"issues": "abc"}, {"issues": {"x": 1}}
    ):
        r = admin_client.post(
            api.module_issues_url(SLUG, PROJ, UNKNOWN_ID), json=body
        )
        assert r.status_code == 404, (body, r.text[:300])
        assert r.json() == NOT_FOUND, body
    r = admin_client.post(
        api.module_issues_url(SLUG, PROJ, db.MODULE_ACTIVE_ID),
        json={"issues": ["not-a-uuid"]},
    )
    assert r.status_code == 400, r.text[:300]
    assert r.json() == INVALID_DETAIL

    # Remove issue: admin/member 204; guest/outsider 403; missing 404.
    r = admin_client.delete(
        api.module_issue_detail_url(
            SLUG, PROJ, db.MODULE_ACTIVE_ID, db.ISSUE_STARTED_ID
        )
    )
    assert r.status_code == 204, r.text[:300]
    r = member_client.delete(
        api.module_issue_detail_url(
            SLUG, PROJ, mid, db.ISSUE_BACKLOG_ID
        )
    )
    assert r.status_code == 204, r.text[:300]
    for role, client in (
        ("guest", guest_client), ("outsider", outsider_client)
    ):
        r = client.delete(
            api.module_issue_detail_url(
                SLUG, PROJ, db.MODULE_ACTIVE_ID, db.ISSUE_UNSTARTED_ID
            )
        )
        assert r.status_code == 403, (role, r.text[:300])
        assert r.json() == CLASS_DENIAL, role
    r = anon_client.delete(
        api.module_issue_detail_url(
            SLUG, PROJ, db.MODULE_ACTIVE_ID, db.ISSUE_UNSTARTED_ID
        )
    )
    assert r.status_code == 401, r.text[:300]
    assert r.json() == ANON
    r = admin_client.delete(
        api.module_issue_detail_url(
            SLUG, PROJ, db.MODULE_ACTIVE_ID, db.ISSUE_STARTED_ID
        )
    )
    assert r.status_code == 404, r.text[:300]
    assert r.json() == NOT_FOUND
    r = admin_client.delete(
        api.module_issue_detail_url(
            SLUG, PROJ, db.MODULE_ACTIVE_ID, db.ISSUE_CANCELLED_ID
        )
    )
    assert r.status_code == 404, r.text[:300]
    assert r.json() == NOT_FOUND


def test_module_archive_unarchive_permissions_and_validation(
    admin_client, member_client, guest_client, outsider_client, anon_client,
):
    # Archive: admin/member 204 on separate completed modules.
    for role, client in (("admin", admin_client), ("member", member_client)):
        mid = _new_module(admin_client, f"CT i14 mod arch {role}")
        assert (
            admin_client.patch(
                api.module_detail_url(SLUG, PROJ, mid),
                json={"status": "completed"},
            ).status_code
            == 200
        )
        r = client.post(api.module_archive_url(SLUG, PROJ, mid))
        assert r.status_code == 204, (role, r.text[:300])
        r = client.delete(api.module_unarchive_url(SLUG, PROJ, mid))
        assert r.status_code == 204, (role, r.text[:300])

    mid = _new_module(admin_client, "CT i14 mod arch denied")
    for role, client in (
        ("guest", guest_client), ("outsider", outsider_client)
    ):
        r = client.post(api.module_archive_url(SLUG, PROJ, mid))
        assert r.status_code == 403, (role, r.text[:300])
        assert r.json() == CLASS_DENIAL, role
    r = anon_client.post(api.module_archive_url(SLUG, PROJ, mid))
    assert r.status_code == 401, r.text[:300]
    assert r.json() == ANON

    # Archive status validation: planned refused; missing 404; gate first.
    r = admin_client.post(
        api.module_archive_url(SLUG, PROJ, db.MODULE_ACTIVE_ID)
    )
    assert r.status_code == 400, r.text[:300]
    assert r.json() == MODULE_ARCHIVE_ONLY_DONE
    r = admin_client.post(api.module_archive_url(SLUG, PROJ, UNKNOWN_ID))
    assert r.status_code == 404, r.text[:300]
    assert r.json() == NOT_FOUND
    r = guest_client.post(api.module_archive_url(SLUG, PROJ, UNKNOWN_ID))
    assert r.status_code == 403, r.text[:300]
    assert r.json() == CLASS_DENIAL

    # Unarchive matrix and cleanup.
    mid = _new_module(admin_client, "CT i14 mod unarchive")
    assert (
        admin_client.patch(
            api.module_detail_url(SLUG, PROJ, mid),
            json={"status": "cancelled"},
        ).status_code
        == 200
    )
    assert admin_client.post(api.module_archive_url(SLUG, PROJ, mid)).status_code == 204
    for role, client in (
        ("guest", guest_client), ("outsider", outsider_client)
    ):
        r = client.delete(api.module_unarchive_url(SLUG, PROJ, mid))
        assert r.status_code == 403, (role, r.text[:300])
        assert r.json() == CLASS_DENIAL, role
    r = anon_client.delete(api.module_unarchive_url(SLUG, PROJ, mid))
    assert r.status_code == 401, r.text[:300]
    assert r.json() == ANON
    r = admin_client.delete(api.module_unarchive_url(SLUG, PROJ, UNKNOWN_ID))
    assert r.status_code == 404, r.text[:300]
    assert r.json() == NOT_FOUND
    r = admin_client.delete(api.module_unarchive_url(SLUG, PROJ, mid))
    assert r.status_code == 204, r.text[:300]
    r = admin_client.get(api.module_detail_url(SLUG, PROJ, mid))
    assert r.status_code == 200, r.text[:400]
    assert r.json()["archived_at"] is None


def test_error_precedence_auth_before_validation_and_lookup(
    admin_client, guest_client, outsider_client, anon_client
):
    for method, url, kwargs in [
        ("patch", api.cycle_detail_url(SLUG, PROJ, UNKNOWN_ID),
         {"json": {"name": "x"}}),
        ("delete", api.cycle_detail_url(SLUG, PROJ, UNKNOWN_ID), {}),
        ("post", api.cycle_archive_url(SLUG, PROJ, UNKNOWN_ID), {}),
        ("delete", api.cycle_unarchive_url(SLUG, PROJ, UNKNOWN_ID), {}),
        ("patch", api.module_detail_url(SLUG, PROJ, UNKNOWN_ID),
         {"json": {"name": "x"}}),
        ("delete", api.module_detail_url(SLUG, PROJ, UNKNOWN_ID), {}),
        ("post", api.module_archive_url(SLUG, PROJ, UNKNOWN_ID), {}),
        ("delete", api.module_unarchive_url(SLUG, PROJ, UNKNOWN_ID), {}),
    ]:
        r = getattr(anon_client, method)(url, **kwargs)
        assert r.status_code == 401, (method, url, r.text[:300])
        assert r.json() == ANON

    # Gate denial precedes validation and missing lookups on every write.
    for role, client in (
        ("guest", guest_client), ("outsider", outsider_client)
    ):
        for method, url, kwargs in [
            ("post", api.cycles_url(SLUG, PROJ), {"json": {}}),
            ("patch", api.cycle_detail_url(SLUG, PROJ, UNKNOWN_ID),
             {"json": {"name": "x"}}),
            ("delete", api.cycle_detail_url(SLUG, PROJ, UNKNOWN_ID), {}),
            ("post", api.cycle_issues_url(SLUG, PROJ, UNKNOWN_ID),
             {"json": {"issues": []}}),
            ("post", api.cycle_transfer_url(SLUG, PROJ, UNKNOWN_ID),
             {"json": {}}),
            ("post", api.cycle_archive_url(SLUG, PROJ, UNKNOWN_ID), {}),
            ("delete", api.cycle_unarchive_url(SLUG, PROJ, UNKNOWN_ID), {}),
            ("post", api.modules_url(SLUG, PROJ), {"json": {}}),
            ("patch", api.module_detail_url(SLUG, PROJ, UNKNOWN_ID),
             {"json": {"name": "x"}}),
            ("delete", api.module_detail_url(SLUG, PROJ, UNKNOWN_ID), {}),
            ("post", api.module_issues_url(SLUG, PROJ, UNKNOWN_ID),
             {"json": {"issues": []}}),
            ("post", api.module_archive_url(SLUG, PROJ, UNKNOWN_ID), {}),
            ("delete", api.module_unarchive_url(SLUG, PROJ, UNKNOWN_ID), {}),
        ]:
            r = getattr(client, method)(url, **kwargs)
            assert r.status_code == 403, (role, method, url, r.text[:300])
            assert r.json() == CLASS_DENIAL, (role, method, url)

    # Admin validation on missing rows: where the lookup runs before body
    # validation the 404 wins; where the body is parsed first the 400 wins.
    r = admin_client.post(
        api.cycles_url(SLUG, PROJ),
        json={"name": "x", "end_date": "2020-01-01"},
    )
    assert r.status_code == 400, r.text[:300]
    assert r.json() == DATE_XOR
    r = admin_client.patch(
        api.cycle_detail_url(SLUG, PROJ, UNKNOWN_ID), json={}
    )
    assert r.status_code == 404, r.text[:300]
    assert r.json() == NOT_FOUND

"""I-16 coverage: pin the web intake-issue family actions before they move
onto shared operations.

In scope on this frontend: ``intake_issue.create``, ``intake_issue.update``,
``intake_issue.delete``, ``intake_issue.get`` and ``intake_issue.list`` under
``/api/workspaces/<slug>/projects/<project_id>/intake-issues/`` (and the
``inbox-issues/`` aliases).

Every case pins today's response shape, permission outcomes (role by role,
creator, workspace admin, non-member), field validation precedence,
ported-bug pins, archived-project behaviour and tenant isolation. Read probes
print ``PILOT_MEASURE`` lines and assert only generous ceilings so they stay
green once the operation removes statements.
"""

import time
import uuid
from datetime import datetime, timezone

import pytest
from psycopg.rows import dict_row

from _harness import dbstats
from _harness.db import Database
from _harness.http import anon_client, user_client
from _harness.settings import database_url, secret_key

pytestmark = pytest.mark.contract

FORBIDDEN = {"error": "You don't have the required permissions."}
ANON = {"detail": "Authentication credentials were not provided."}
NOT_FOUND = {"error": "The required object does not exist."}
SERVER_ERROR = {"error": "Something went wrong please try again later"}
GUEST_VIEW = {"error": "You are not allowed to view this issue"}
UPDATE_MEMBERSHIP = {"error": "Only admin or creator can update the intake work items"}
EDIT_DENIED = {"error": "You cannot edit intake issues"}
INTAKE_NOT_FOUND = {"error": "Intake not found"}
NAME_REQUIRED = {"error": "Name is required"}
INVALID_PRIORITY = {"error": "Invalid priority"}
DATE_MSG = "Date has wrong format. Use one of these formats instead: YYYY-MM-DD."
DATETIME_MSG = (
    "Datetime has wrong format. Use one of these formats instead: "
    "YYYY-MM-DDThh:mm[:ss[.uuuuuu]][+HH:MM|-HH:MM|Z]."
)
UUID_MSG = "\u201cnot-a-uuid\u201d is not a valid UUID."
EXECUTOR_GUARD = "cannot change the execution target while the issue has an active run"
POD_GUARD = "cannot reassign pod while the issue has an active run"
UNKNOWN_WORK_TYPE = "unknown work type; expected one of ['general', 'software']"
MISSING = "11111111-1111-4111-8111-111111111111"
MISSING_UUID = "22222222-2222-4222-8222-222222222222"

DETAIL_KEYS = {
    "id",
    "status",
    "duplicate_to",
    "snoozed_till",
    "duplicate_issue_detail",
    "source",
    "issue",
}

ISSUE_DETAIL_KEYS = {
    "id",
    "name",
    "state_id",
    "sort_order",
    "completed_at",
    "estimate_point",
    "priority",
    "complexity_score",
    "start_date",
    "target_date",
    "sequence_id",
    "project_id",
    "parent_id",
    "type_id",
    "is_epic",
    "assigned_pod_id",
    "assigned_runner_id",
    "agent_executor",
    "work_type",
    "label_ids",
    "assignee_ids",
    "created_at",
    "updated_at",
    "created_by",
    "updated_by",
    "is_draft",
    "archived_at",
    "is_synced",
    "description_html",
    "agent_ticker",
    "agent_status",
    "relations_summary",
    "has_open_blockers",
    "assigned_runner_detail",
}

LIST_ROW_KEYS = {
    "id",
    "status",
    "duplicate_to",
    "snoozed_till",
    "source",
    "issue",
    "created_by",
}

LIST_ROW_ISSUE_KEYS = {
    "id",
    "name",
    "priority",
    "sequence_id",
    "project_id",
    "created_at",
    "label_ids",
    "created_by",
}

ENVELOPE_KEYS = {
    "count",
    "extra_stats",
    "grouped_by",
    "next_cursor",
    "next_page_results",
    "prev_cursor",
    "prev_page_results",
    "results",
    "sub_grouped_by",
    "total_count",
    "total_pages",
    "total_results",
}

ROLES = ("admin", "member", "guest")
RANDOM_MISSING = str(uuid.uuid4())


def _rows(conn, sql, params=()):
    with conn.cursor(row_factory=dict_row) as cur:
        cur.execute(sql, params)
        return cur.fetchall()


def _one(conn, sql, params=()):
    rows = _rows(conn, sql, params)
    return rows[0] if rows else None


def _execute(conn, sql, params=()):
    with conn.cursor() as cur:
        cur.execute(sql, params)


def _insert_ws_member(conn, ws_id, user_id, role):
    _execute(
        conn,
        """INSERT INTO workspace_members
           (id, workspace_id, member_id, role, company_role, view_props,
            default_props, issue_props, is_active, deleted_at, explored_features,
            getting_started_checklist, tips, created_at, updated_at)
           VALUES (%s,%s,%s,%s,NULL,'{}','{}','{}',true,NULL,'{}','{}','{}',
                   now(),now())""",
        (str(uuid.uuid4()), ws_id, user_id, role),
    )


def _insert_project_member(conn, ws_id, project_id, user_id, role):
    _execute(
        conn,
        """INSERT INTO project_members
           (id, workspace_id, project_id, member_id, role, view_props,
            default_props, preferences, sort_order, is_active, deleted_at,
            created_at, updated_at)
           VALUES (%s,%s,%s,%s,%s,'{}','{}','{}',65535,true,NULL,now(),now())""",
        (str(uuid.uuid4()), ws_id, project_id, user_id, role),
    )


def _insert_intake(conn, ws_id, project_id, created_by_id, name, *, is_default=True):
    intake_id = str(uuid.uuid4())
    _execute(
        conn,
        """INSERT INTO intakes
           (id, name, description, is_default, view_props, logo_props,
            created_by_id, project_id, workspace_id, created_at, updated_at)
           VALUES (%s,%s,'Seeded for contract tests',%s,'{}','{}',%s,%s,%s,
                   now(),now())""",
        (intake_id, name, is_default, created_by_id, project_id, ws_id),
    )
    return intake_id


def _insert_state(conn, ws_id, project_id, name, group, *, default=False, sequence=10000):
    state_id = str(uuid.uuid4())
    _execute(
        conn,
        """INSERT INTO states
           (id, workspace_id, project_id, name, description, color, slug,
            sequence, "group", is_triage, "default", deleted_at, is_hidden,
            created_at, updated_at)
           VALUES (%s,%s,%s,%s,'','#4E5355',%s,%s,%s,false,%s,NULL,false,
                   now(),now())""",
        (state_id, ws_id, project_id, name, f"ct-{state_id[:8]}", sequence, group, default),
    )
    return state_id


def _insert_pod(conn, ws_id, project_id, name, *, is_default=False):
    pod_id = str(uuid.uuid4())
    _execute(
        conn,
        """INSERT INTO pod
           (id, name, description, is_default, workspace_id, project_id,
            created_at, updated_at)
           VALUES (%s,%s,'',%s,%s,%s,now(),now())""",
        (pod_id, name, is_default, ws_id, project_id),
    )
    return pod_id


def _insert_run(conn, ws_id, created_by_id, pod_id, issue_id, status="running"):
    run_id = str(uuid.uuid4())
    _execute(
        conn,
        """INSERT INTO agent_run
           (id, status, prompt, run_config, required_capabilities, thread_id,
            error_details, failure_reason, workspace_id, work_item_id, pod_id,
            created_by_id, llm_model, trigger, executor_kind, dispatch_attempts,
            cancel_reason, tool_plan, phase_kind, agent_metadata, usage,
            pin_kind, scheduler_binding_id, created_at)
           VALUES (%s,%s,'contract prompt','{}','{}','contract-thread','{}','',
                   %s,%s,%s,%s,'contract-model','human','local_runner',0,
                   '','{}','work','{}',
                   '{"input": 0, "output": 0, "total": 0}','locality',NULL,now())""",
        (run_id, status, ws_id, issue_id, pod_id, created_by_id),
    )
    return run_id


class Org:
    def __init__(self, db, conn, workspaces, projects, intakes, users, keys, brand):
        self.db = db
        self.conn = conn
        self.workspaces = workspaces
        self.projects = projects
        self.intakes = intakes
        self.users = users
        self.keys = keys
        self.brand = brand
        self._seq = 900

    def client(self, role=None):
        if role is None:
            return anon_client()
        return user_client(self.keys[role])

    def request(self, method, path, role=None, **kw):
        with self.client(role) as client:
            return client.request(method, path, **kw)

    def uid(self, role):
        return self.users[role]["id"]

    def ws_id(self, project):
        return self.workspaces[self.project_ws[project]]["id"]

    def project_id(self, project):
        return self.projects[project]["id"]

    def intake_id(self, project):
        return self.intakes.get(project)

    def next_seq(self):
        self._seq += 1
        return self._seq


@pytest.fixture
def org():
    db = Database(database_url())
    secret = secret_key()
    tag = uuid.uuid4().hex[:10]
    roles = (
        "admin",
        "member",
        "guest",
        "ws_admin_guest",
        "ws_admin_member",
        "ws_admin_only",
        "ws_only_member",
        "outsider",
        "other_admin",
    )
    users = {
        role: db.make_user(
            f"{role}-i16-intake-{tag}@example.com",
            first_name=role,
            last_name="Intake",
        )
        for role in roles
    }
    for user in users.values():
        db.make_profile(user["id"])
    ws = db.make_workspace(f"Acme I16 {tag}", f"acme-i16-{tag}", users["admin"]["id"])
    ws2 = db.make_workspace(f"Beta I16 {tag}", f"beta-i16-{tag}", users["other_admin"]["id"])
    proj1 = db.make_project(ws["id"], f"P1{tag[:8].upper()}")
    proj2 = db.make_project(ws["id"], f"P2{tag[:8].upper()}")
    proj3 = db.make_project(ws2["id"], f"P3{tag[:8].upper()}")
    conn = db.connect()
    conn.autocommit = True
    _insert_ws_member(conn, ws["id"], users["admin"]["id"], 20)
    _insert_ws_member(conn, ws["id"], users["member"]["id"], 15)
    _insert_ws_member(conn, ws["id"], users["guest"]["id"], 5)
    _insert_ws_member(conn, ws["id"], users["ws_admin_guest"]["id"], 20)
    _insert_ws_member(conn, ws["id"], users["ws_admin_member"]["id"], 20)
    _insert_ws_member(conn, ws["id"], users["ws_admin_only"]["id"], 20)
    _insert_ws_member(conn, ws["id"], users["ws_only_member"]["id"], 15)
    _insert_ws_member(conn, ws2["id"], users["other_admin"]["id"], 20)
    _insert_project_member(conn, ws["id"], proj1["id"], users["admin"]["id"], 20)
    _insert_project_member(conn, ws["id"], proj1["id"], users["member"]["id"], 15)
    _insert_project_member(conn, ws["id"], proj1["id"], users["guest"]["id"], 5)
    _insert_project_member(conn, ws["id"], proj1["id"], users["ws_admin_guest"]["id"], 5)
    _insert_project_member(conn, ws["id"], proj1["id"], users["ws_admin_member"]["id"], 15)
    _insert_project_member(conn, ws["id"], proj2["id"], users["admin"]["id"], 20)
    _insert_project_member(conn, ws2["id"], proj3["id"], users["other_admin"]["id"], 20)
    intake1 = _insert_intake(
        conn, ws["id"], proj1["id"], users["admin"]["id"], "Default intake"
    )
    # p2 deliberately has no intake row (missing-intake cases).
    intake3 = _insert_intake(
        conn, ws2["id"], proj3["id"], users["other_admin"]["id"], "Other intake"
    )
    keys = {
        role: db.mint_user_session(user, secret) for role, user in users.items()
    }
    org = Org(
        db,
        conn,
        {"ws1": ws, "ws2": ws2},
        {"p1": proj1, "p2": proj2, "p3": proj3},
        {"p1": intake1, "p3": intake3},
        users,
        keys,
        tag,
    )
    org.project_ws = {"p1": "ws1", "p2": "ws1", "p3": "ws2"}
    try:
        yield org
    finally:
        conn.close()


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


def _measure(client, url, stats, expect=200, runs=5):
    for _ in range(2):
        assert client.get(url).status_code == expect, url
    counts, times = [], []
    last = None
    for _ in range(runs):
        before = dbstats.snapshot(stats)
        started = time.perf_counter()
        last = client.get(url)
        times.append((time.perf_counter() - started) * 1000.0)
        counts.append(sum(dbstats.delta(stats, before).values()))
        assert last.status_code == expect, url
    counts.sort()
    times.sort()
    return last, counts[len(counts) // 2], times[len(times) // 2], counts


def base(org, project="p1"):
    ws_key = org.project_ws[project]
    ws = org.workspaces[ws_key]
    return (
        f"/api/workspaces/{ws['slug']}"
        f"/projects/{org.projects[project]['id']}/intake-issues/"
    )


def detail(org, issue_id, project="p1"):
    return f"{base(org, project)}{issue_id}/"


def _create(org, role="admin", project="p1", expected=200, **payload):
    r = org.request("POST", base(org, project), role, json=payload)
    assert r.status_code == expected, r.text[:1000]
    return r


def _patch(org, issue_id, payload, role="admin", project="p1", expected=200):
    r = org.request(
        "PATCH", detail(org, issue_id, project), role, json=payload
    )
    assert r.status_code == expected, r.text[:1000]
    return r


def _insert_issue(
    org,
    *,
    project="p1",
    created_by="admin",
    name="seeded issue",
    state_id=None,
    assigned_pod_id=None,
    agent_executor=None,
    deleted_at=None,
):
    issue_id = str(uuid.uuid4())
    ws_id = org.ws_id(project)
    created_by_id = org.uid(created_by)
    _execute(
        org.conn,
        """INSERT INTO issues
           (id, created_at, updated_at, name, description_json, priority,
            sequence_id, project_id, state_id, workspace_id, description_html,
            sort_order, is_draft, git_work_branch, workpad, complexity_score,
            created_by_id, assigned_pod_id, agent_executor, deleted_at)
           VALUES (%s, now(), now(), %s, '{}', 'none', %s, %s, %s, %s,
                   '<p></p>', 65535, false, '', '', 0, %s, %s, %s, %s)""",
        (
            issue_id,
            name,
            org.next_seq(),
            org.project_id(project),
            state_id,
            ws_id,
            created_by_id,
            assigned_pod_id,
            agent_executor,
            deleted_at,
        ),
    )
    return issue_id


def _insert_bridge(
    org,
    issue_id,
    *,
    project="p1",
    intake_id=None,
    created_by="admin",
    status=-2,
    snoozed_till=None,
    source="IN_APP",
    duplicate_to_id=None,
):
    bridge_id = str(uuid.uuid4())
    ws_id = org.ws_id(project)
    intake = intake_id if intake_id is not None else org.intake_id(project)
    _execute(
        org.conn,
        """INSERT INTO intake_issues
           (id, workspace_id, project_id, intake_id, issue_id, status, source,
            extra, created_by_id, created_at, updated_at, snoozed_till,
            duplicate_to_id)
           VALUES (%s,%s,%s,%s,%s,%s,%s,'{}',%s,now(),now(),%s,%s)""",
        (
            bridge_id,
            ws_id,
            org.project_id(project),
            intake,
            issue_id,
            status,
            source,
            org.uid(created_by),
            snoozed_till,
            duplicate_to_id,
        ),
    )
    return bridge_id


def _seed_pair(org, *, project="p1", created_by="admin", status=-2, name="seeded issue", **kw):
    issue_id = _insert_issue(org, project=project, created_by=created_by, name=name, **kw)
    bridge_id = _insert_bridge(
        org, issue_id, project=project, created_by=created_by, status=status
    )
    return issue_id, bridge_id


def _issue_row(org, issue_id):
    return _one(org.conn, "SELECT * FROM issues WHERE id = %s", (issue_id,))


def _bridge_row(org, bridge_id):
    return _one(org.conn, "SELECT * FROM intake_issues WHERE id = %s", (bridge_id,))


def _bridge_by_issue(org, issue_id):
    return _one(org.conn, "SELECT * FROM intake_issues WHERE issue_id = %s", (issue_id,))


def _intake_count(org, project="p1"):
    return _one(
        org.conn,
        "SELECT count(*) AS n FROM issues WHERE project_id = %s",
        (org.project_id(project),),
    )["n"]


def _soft_delete_intake(org, project="p1"):
    _execute(
        org.conn,
        "UPDATE intakes SET deleted_at = now() WHERE project_id = %s",
        (org.project_id(project),),
    )


def _add_state(org, project="p1", name="Backlog", group="backlog", default=True, sequence=100):
    return _insert_state(
        org.conn,
        org.ws_id(project),
        org.project_id(project),
        name,
        group,
        default=default,
        sequence=sequence,
    )


def _add_pod(org, project="p1", name="Pod", is_default=False):
    return _insert_pod(
        org.conn,
        org.ws_id(project),
        org.project_id(project),
        name,
        is_default=is_default,
    )


def _set_guest_view_all(org, value=True, project="p1"):
    _execute(
        org.conn,
        "UPDATE projects SET guest_view_all_features = %s WHERE id = %s",
        (value, org.project_id(project)),
    )


def _set_intake_view(org, value=False, project="p1"):
    _execute(
        org.conn,
        "UPDATE projects SET intake_view = %s WHERE id = %s",
        (value, org.project_id(project)),
    )


def _archive(org, project="p1"):
    _execute(
        org.conn,
        "UPDATE projects SET archived_at = %s WHERE id = %s",
        (datetime(2026, 11, 13, 18, 57, 37, tzinfo=timezone.utc), org.project_id(project)),
    )


def _archived_body(org, project="p1"):
    identifier = org.projects[project]["identifier"]
    return {
        "error": (
            f"Project {identifier} is archived (since 2026-11-13T18:57:37Z). "
            "Unarchive it to read or change its work items."
        ),
        "code": "project_archived",
        "project": identifier,
        "project_identifier": identifier,
        "archived_at": "2026-11-13T18:57:37Z",
    }


def _add_estimate_point(org, project="p1"):
    estimate_id = str(uuid.uuid4())
    point_id = str(uuid.uuid4())
    _execute(
        org.conn,
        """INSERT INTO estimates
           (id, workspace_id, project_id, name, description, "type", last_used,
            created_at, updated_at)
           VALUES (%s,%s,%s,'est','','points',false,now(),now())""",
        (estimate_id, org.ws_id(project), org.project_id(project)),
    )
    _execute(
        org.conn,
        """INSERT INTO estimate_points
           (id, workspace_id, project_id, estimate_id, "key", description,
            value, created_at, updated_at)
           VALUES (%s,%s,%s,%s,1,'','1',now(),now())""",
        (point_id, org.ws_id(project), org.project_id(project), estimate_id),
    )
    return point_id


# ---------------------------------------------------------------------------
# intake_issue.create (web)
# ---------------------------------------------------------------------------


def test_web_intake_create_shape_and_defaults(org):
    r = _create(
        org,
        "admin",
        issue={
            "name": "  hello  ",
            "priority": "high",
            "description_html": "<p>hello world</p>",
            "description_json": {"a": 1},
            "description_binary": "ignored-pb-0145",
        },
    )
    body = r.json()
    assert set(body) == DETAIL_KEYS
    assert body["status"] == -2
    assert body["source"] == "IN_APP"
    assert body["duplicate_to"] is None
    assert body["snoozed_till"] is None
    assert body["duplicate_issue_detail"] is None
    issue = body["issue"]
    assert set(issue) == ISSUE_DETAIL_KEYS
    assert issue["name"] == "hello"
    assert issue["priority"] == "high"
    assert issue["sequence_id"] == 1
    assert issue["project_id"] == org.project_id("p1")
    assert issue["created_by"] == org.uid("admin")
    assert issue["description_html"] == "<p>hello world</p>"
    assert issue["label_ids"] == []
    assert issue["assignee_ids"] == []
    assert issue["is_epic"] is False
    assert issue["is_synced"] is False
    assert issue["agent_ticker"] is None
    assert issue["assigned_runner_detail"] is None
    assert issue["relations_summary"] == {"blocked_by": [], "blocking": []}
    assert issue["has_open_blockers"] is False
    issue_id = issue["id"]
    issue_row = _issue_row(org, issue_id)
    assert str(issue_row["created_by_id"]) == org.uid("admin")
    assert issue_row["project_id"] is not None
    assert issue_row["description_binary"] is None
    assert issue_row["sequence_id"] == 1
    bridge = _bridge_by_issue(org, issue_id)
    assert bridge["status"] == -2
    assert bridge["source"] == "IN_APP"
    assert bridge["intake_id"] is not None
    assert str(bridge["intake_id"]) == org.intake_id("p1")
    assert str(bridge["created_by_id"]) == org.uid("admin")
    state = _one(org.conn, "SELECT * FROM states WHERE id = %s", (issue_row["state_id"],))
    assert state["group"] == "triage"
    # Minimal create defaults.
    minimal = _create(org, "guest", issue={"name": "minimal"}).json()
    assert minimal["issue"]["priority"] == "none"
    assert minimal["issue"]["description_html"] == "<p></p>"
    assert minimal["issue"]["created_by"] == org.uid("guest")
    assert minimal["status"] == -2
    # The view overwrites `issue.state_id` with the triage state before
    # validation, so client-supplied state ids (even malformed) are ignored.
    for bogus_state in ("not-a-uuid", RANDOM_MISSING):
        ignored = _create(
            org, "admin", issue={"name": f"state {bogus_state}", "state_id": bogus_state}
        ).json()
        assert ignored["issue"]["state_id"] == str(issue_row["state_id"])
        state_row = _one(
            org.conn, "SELECT * FROM states WHERE id = %s", (ignored["issue"]["state_id"],)
        )
        assert state_row["group"] == "triage"


def test_web_intake_create_read_only_and_ignored_fields(org):
    # created_by is read-only on the web create serializer: ignored.
    body = _create(
        org,
        "admin",
        issue={
            "name": "ignored",
            "created_by": org.uid("other_admin"),
            "description_binary": "opaque",
        },
    ).json()
    assert body["issue"]["created_by"] == org.uid("admin")
    row = _issue_row(org, body["issue"]["id"])
    assert str(row["created_by_id"]) == org.uid("admin")
    assert row["description_binary"] is None


@pytest.mark.parametrize("role", ("admin", "member", "guest", "ws_admin_guest"))
def test_web_intake_create_allowed_roles(org, role):
    r = _create(org, role, issue={"name": f"by {role}"})
    assert r.json()["issue"]["created_by"] == org.uid(role)
    assert r.json()["status"] == -2


def test_web_intake_create_denied_callers(org):
    r = _create(org, None, expected=401, issue={"name": "anon"})
    assert r.json() == ANON
    for role in ("outsider", "ws_admin_only"):
        r = _create(org, role, expected=403, issue={"name": role})
        assert r.json() == FORBIDDEN
    # Cross-workspace: ws2 admin on ws1 project, ws1 admin on ws2 project.
    r = org.request("POST", base(org, "p1"), "other_admin", json={"issue": {"name": "x"}})
    assert r.status_code == 403
    assert r.json() == FORBIDDEN
    r = org.request("POST", base(org, "p3"), "admin", json={"issue": {"name": "x"}})
    assert r.status_code == 403
    assert r.json() == FORBIDDEN


def test_web_intake_create_validation_precedence(org):
    for payload in ({}, {"issue": {}}, {"issue": {"name": ""}}, {"issue": {"name": None}},
                    {"issue": {"name": False}}, {"issue": {"name": 0}}):
        r = org.request("POST", base(org), "admin", json=payload)
        assert r.status_code == 400, (payload, r.text)
        assert r.json() == NAME_REQUIRED, payload
    for priority in ("bogus", "HIGH", None, 1):
        r = org.request(
            "POST", base(org), "admin",
            json={"issue": {"name": "x", "priority": priority}},
        )
        assert r.status_code == 400, (priority, r.text)
        assert r.json() == INVALID_PRIORITY, priority
    # PB-0165: a non-object `issue` value 500s before the name gate.
    for value in ("x", [], None):
        r = org.request("POST", base(org), "admin", json={"issue": value})
        assert r.status_code == 500, (value, r.text)
        assert r.json() == SERVER_ERROR, value
    # PB-0166: missing intake row 500s AFTER the issue row is inserted.
    before = _intake_count(org, "p2")
    r = org.request("POST", base(org, "p2"), "admin", json={"issue": {"name": "orphan"}})
    assert r.status_code == 500
    assert r.json() == SERVER_ERROR
    assert _intake_count(org, "p2") == before + 1
    orphan = _one(
        org.conn,
        "SELECT * FROM issues WHERE project_id = %s AND name = 'orphan'",
        (org.project_id("p2"),),
    )
    assert orphan is not None
    assert _bridge_by_issue(org, str(orphan["id"])) is None


def test_web_intake_create_field_validation(org):
    # PB-0144: complexity_score carries the model bound wording.
    cases = [
        ({"name": "ok", "complexity_score": 11}, {"complexity_score": ["Ensure this value is less than or equal to 10."]}),
        ({"name": "ok", "complexity_score": -1}, {"complexity_score": ["Ensure this value is greater than or equal to 0."]}),
        ({"name": "ok", "complexity_score": "x"}, {"complexity_score": ["A valid integer is required."]}),
        ({"name": "ok", "complexity_score": None}, {"complexity_score": ["This field may not be null."]}),
        ({"name": "ok", "point": 13}, {"point": ["Ensure this value is less than or equal to 12."]}),
        ({"name": "ok", "point": -1}, {"point": ["Ensure this value is greater than or equal to 0."]}),
        ({"name": "ok", "name ": "ignored"}, None),
        ({"name": "x" * 256}, {"name": ["Ensure this field has no more than 255 characters."]}),
        ({"name": ["x"]}, {"name": ["Not a valid string."]}),
        ({"name": "ok", "description_json": None}, {"description_json": ["This field may not be null."]}),
        ({"name": "ok", "description_html": None}, {"description_html": ["This field may not be null."]}),
        ({"name": "ok", "start_date": "bad"}, {"start_date": [DATE_MSG]}),
        ({"name": "ok", "target_date": "bad"}, {"target_date": [DATE_MSG]}),
        ({"name": "ok", "date": "ignored"}, None),
        ({"name": "ok", "sort_order": "x"}, {"sort_order": ["A valid number is required."]}),
        ({"name": "ok", "completed_at": "bad"}, {"completed_at": [DATETIME_MSG]}),
        ({"name": "ok", "archived_at": "bad"}, {"archived_at": [DATE_MSG]}),
        ({"name": "ok", "is_draft": "maybe"}, {"is_draft": ["Must be a valid boolean."]}),
        ({"name": "ok", "is_draft": None}, {"is_draft": ["This field may not be null."]}),
        ({"name": "ok", "git_work_branch": "bad branch!"}, {"git_work_branch": ["Branch name may contain only letters, numbers, and . _ / -"]}),
        ({"name": "ok", "git_work_branch": "x" * 129}, {"git_work_branch": ["Ensure this field has no more than 128 characters."]}),
        ({"name": "ok", "agent_executor": "bogus"}, {"agent_executor": ['"bogus" is not a valid choice.']}),
        ({"name": "ok", "agent_executor": 1}, {"agent_executor": ["Not a valid string."]}),
        ({"name": "ok", "work_type": "x" * 33}, {"work_type": ["Ensure this field has no more than 32 characters."]}),
        ({"name": "ok", "created_via": "x" * 33}, {"created_via": ["Ensure this field has no more than 32 characters."]}),
        ({"name": "ok", "external_source": "x" * 256}, {"external_source": ["Ensure this field has no more than 255 characters."]}),
        ({"name": "ok", "external_id": "x" * 256}, {"external_id": ["Ensure this field has no more than 255 characters."]}),
        ({"name": "ok", "parent_id": RANDOM_MISSING}, {"parent_id": [f'Invalid pk "{RANDOM_MISSING}" - object does not exist.']}),
        ({"name": "ok", "estimate_point": RANDOM_MISSING}, {"estimate_point": [f'Invalid pk "{RANDOM_MISSING}" - object does not exist.']}),
        ({"name": "ok", "type": RANDOM_MISSING}, {"type": [f'Invalid pk "{RANDOM_MISSING}" - object does not exist.']}),
        ({"name": "ok", "assigned_pod_id": "not-a-uuid"}, {"assigned_pod_id": [UUID_MSG]}),
        ({"name": "ok", "assigned_pod_id": RANDOM_MISSING}, {"assigned_pod_id": [f'Invalid pk "{RANDOM_MISSING}" - object does not exist.']}),
        ({"name": "ok", "assignee_ids": "x"}, {"assignee_ids": ['Expected a list of items but got type "str".']}),
        ({"name": "ok", "assignee_ids": ["not-a-uuid"]}, {"assignee_ids": {"0": [UUID_MSG]}}),
        ({"name": "ok", "label_ids": [RANDOM_MISSING]}, {"label_ids": {"0": [f'Invalid pk "{RANDOM_MISSING}" - object does not exist.']}}),
    ]
    for issue_data, expected in cases:
        r = org.request("POST", base(org), "admin", json={"issue": issue_data})
        if expected is None:
            assert r.status_code == 200, (issue_data, r.text[:400])
        else:
            assert r.status_code == 400, (issue_data, r.status_code, r.text[:400])
            assert r.json() == expected, (issue_data, r.json())


def test_web_intake_create_object_validation(org):
    r = org.request(
        "POST", base(org), "admin",
        json={"issue": {"name": "dates", "start_date": "2026-05-02", "target_date": "2026-05-01"}},
    )
    assert r.status_code == 400
    assert r.json() == {"non_field_errors": ["Start date cannot exceed target date"]}
    # Cross-project pod -> object check message.
    other_pod = _add_pod(org, "p2", "Other pod")
    r = org.request(
        "POST", base(org), "admin",
        json={"issue": {"name": "pod", "assigned_pod_id": other_pod}},
    )
    assert r.status_code == 400
    assert r.json() == {"assigned_pod_id": ["pod is in a different project"]}
    # Deleted pod -> deleted message.
    pod = _add_pod(org, "p1", "Tombstoned")
    _execute(org.conn, "UPDATE pod SET deleted_at = now() WHERE id = %s", (pod,))
    r = org.request(
        "POST", base(org), "admin",
        json={"issue": {"name": "pod", "assigned_pod_id": pod}},
    )
    assert r.status_code == 400
    assert r.json() == {"assigned_pod_id": ["pod has been deleted"]}
    # Valid estimate point in the project is accepted; cross-project 400s.
    point = _add_estimate_point(org, "p1")
    ok = _create(org, "admin", issue={"name": "est", "estimate_point": point}).json()
    assert ok["issue"]["estimate_point"] == point
    other_point = _add_estimate_point(org, "p2")
    r = org.request(
        "POST", base(org), "admin",
        json={"issue": {"name": "est2", "estimate_point": other_point}},
    )
    assert r.status_code == 400
    assert r.json() == {
        "non_field_errors": ["Estimate point is not valid please pass a valid estimate_point_id"]
    }
    # Valid state twin: only a triage state passes.
    triage = _one(
        org.conn,
        """SELECT s.id FROM states s JOIN issues i ON i.state_id = s.id
           WHERE i.project_id = %s LIMIT 1""",
        (org.project_id("p1"),),
    )
    if triage is None:
        created = _create(org, "admin", issue={"name": "triage seed"}).json()
        triage = _one(
            org.conn,
            "SELECT state_id AS id FROM issues WHERE id = %s",
            (created["issue"]["id"],),
        )
    r = org.request(
        "POST", base(org), "admin",
        json={"issue": {"name": "state", "state": str(triage["id"])}},
    )
    assert r.status_code == 400
    assert r.json() == {"state": [f'Invalid pk "{triage["id"]}" - object does not exist.']}


# ---------------------------------------------------------------------------
# intake_issue.list (web)
# ---------------------------------------------------------------------------


def test_web_intake_list_shape_order_and_alias(org):
    first = _create(org, "admin", issue={"name": "first"}).json()
    second = _create(org, "admin", issue={"name": "second"}).json()
    r = org.request("GET", base(org), "admin")
    assert r.status_code == 200, r.text[:500]
    body = r.json()
    assert set(body) == ENVELOPE_KEYS
    assert body["total_count"] == 2
    assert body["total_results"] == 2
    assert body["count"] == 2
    assert body["next_page_results"] is False
    rows = body["results"]
    assert [row["id"] for row in rows] == [second["id"], first["id"]]
    for row in rows:
        assert set(row) == LIST_ROW_KEYS
        assert set(row["issue"]) == LIST_ROW_ISSUE_KEYS
        assert row["issue"]["label_ids"] == []
        assert row["status"] == -2
        assert row["created_by"] == org.uid("admin")
    alias = org.request("GET", base(org).replace("intake-issues/", "inbox-issues/"), "admin")
    assert alias.status_code == 200
    assert alias.json() == body


def test_web_intake_list_orders_by_issue_created_at(org):
    # Web orders by `-issue__created_at`; v1 orders by the bridge's own
    # `-created_at`. Cross the timestamps to pin the split.
    old_issue = _create(org, "admin", issue={"name": "old issue"}).json()
    new_issue = _create(org, "admin", issue={"name": "new issue"}).json()
    _execute(
        org.conn,
        "UPDATE issues SET created_at = '2026-01-01T00:00:00+00:00' WHERE id = %s",
        (old_issue["issue"]["id"],),
    )
    _execute(
        org.conn,
        "UPDATE intake_issues SET created_at = '2026-02-01T00:00:00+00:00' WHERE issue_id = %s",
        (old_issue["issue"]["id"],),
    )
    _execute(
        org.conn,
        "UPDATE issues SET created_at = '2026-02-01T00:00:00+00:00' WHERE id = %s",
        (new_issue["issue"]["id"],),
    )
    _execute(
        org.conn,
        "UPDATE intake_issues SET created_at = '2026-01-01T00:00:00+00:00' WHERE issue_id = %s",
        (new_issue["issue"]["id"],),
    )
    rows = org.request("GET", base(org), "admin").json()["results"]
    assert [row["id"] for row in rows] == [new_issue["id"], old_issue["id"]]


def test_web_intake_list_guest_scoping_and_workspace_admin(org):
    owner = _create(org, "admin", issue={"name": "owner item"}).json()
    own = _create(org, "guest", issue={"name": "guest item"}).json()
    admin_rows = org.request("GET", base(org), "admin").json()["results"]
    assert {row["id"] for row in admin_rows} == {owner["id"], own["id"]}
    guest_rows = org.request("GET", base(org), "guest").json()["results"]
    assert {row["id"] for row in guest_rows} == {own["id"]}
    # A workspace admin whose project role is GUEST is still guest-scoped.
    ws_admin_rows = org.request("GET", base(org), "ws_admin_guest").json()["results"]
    assert ws_admin_rows == []
    _set_guest_view_all(org, True)
    guest_all = org.request("GET", base(org), "guest").json()["results"]
    assert {row["id"] for row in guest_all} == {owner["id"], own["id"]}
    ws_admin_all = org.request("GET", base(org), "ws_admin_guest").json()["results"]
    assert {row["id"] for row in ws_admin_all} == {owner["id"], own["id"]}
    member_rows = org.request("GET", base(org), "member").json()["results"]
    assert {row["id"] for row in member_rows} == {owner["id"], own["id"]}


def test_web_intake_list_filters_and_pagination(org):
    first = _create(org, "admin", issue={"name": "first"}).json()
    second = _create(org, "admin", issue={"name": "second"}).json()
    _patch(org, second["issue"]["id"], {"status": 0})
    only_zero = org.request("GET", base(org), "admin", params={"status": "0"}).json()
    assert only_zero["total_count"] == 1
    assert only_zero["results"][0]["id"] == second["id"]
    # The web list's default status filter is pending only (`-2`); an
    # explicit `null` token empties the list to falsy so no filter applies
    # and both rows list (PB-0138).
    default_rows = org.request("GET", base(org), "admin").json()
    assert default_rows["total_count"] == 1
    assert default_rows["results"][0]["id"] == first["id"]
    all_rows = org.request(
        "GET", base(org), "admin", params={"status": "null"}
    ).json()
    assert all_rows["total_count"] == 2
    assert [row["id"] for row in all_rows["results"]] == [second["id"], first["id"]]
    page = org.request(
        "GET", base(org), "admin", params={"per_page": "1", "status": "null"}
    ).json()
    assert page["count"] == 1
    assert page["next_page_results"] is True
    assert page["next_cursor"] == "1:1:0"
    assert page["results"][0]["id"] == second["id"]
    next_page = org.request(
        "GET",
        base(org),
        "admin",
        params={"per_page": "1", "cursor": page["next_cursor"], "status": "null"},
    ).json()
    assert [row["id"] for row in next_page["results"]] == [first["id"]]
    assert next_page["prev_page_results"] is True
    # Invalid pagination inputs.
    for params, expected in (
        ({"per_page": "abc"}, {"detail": "Invalid per_page parameter."}),
        ({"per_page": "1001"}, {"detail": "Invalid per_page value. Cannot exceed 1000."}),
        ({"cursor": "bad"}, {"detail": "Invalid cursor parameter."}),
    ):
        r = org.request("GET", base(org), "admin", params=params)
        assert r.status_code == 400, (params, r.text)
        assert r.json() == expected
    # PB-0167: per_page=0 / negative 500 (ZeroDivisionError / negative slice).
    for per_page in ("0", "-1"):
        r = org.request("GET", base(org), "admin", params={"per_page": per_page})
        assert r.status_code == 500, (per_page, r.text)
        assert r.json() == SERVER_ERROR
    # PB-0168: a non-numeric status token fails integer coercion (500).
    for status in ("bogus", ""):
        r = org.request("GET", base(org), "admin", params={"status": status})
        assert r.status_code == 500, (status, r.text)
        assert r.json() == SERVER_ERROR


def test_web_intake_list_permissions_and_missing_intake(org):
    for role in ROLES:
        assert org.request("GET", base(org), role).status_code == 200
    r = org.request("GET", base(org), None)
    assert r.status_code == 401
    assert r.json() == ANON
    for role in ("outsider", "ws_admin_only"):
        r = org.request("GET", base(org), role)
        assert r.status_code == 403
        assert r.json() == FORBIDDEN
    r = org.request("GET", base(org), "other_admin")
    assert r.status_code == 403
    assert r.json() == FORBIDDEN
    # Missing intake row -> 404 even with a bad per_page (lookup precedes it).
    for params in ({}, {"per_page": "0"}):
        r = org.request("GET", base(org, "p2"), "admin", params=params)
        assert r.status_code == 404
        assert r.json() == INTAKE_NOT_FOUND
    # Soft-deleted intake row on p1 behaves the same.
    _soft_delete_intake(org)
    r = org.request("GET", base(org), "admin")
    assert r.status_code == 404
    assert r.json() == INTAKE_NOT_FOUND


# ---------------------------------------------------------------------------
# intake_issue.get (web)
# ---------------------------------------------------------------------------


def test_web_intake_retrieve_shape_and_fields(org):
    created = _create(org, "admin", issue={"name": "fetch me", "priority": "low"}).json()
    issue_id = created["issue"]["id"]
    r = org.request("GET", detail(org, issue_id), "admin")
    assert r.status_code == 200, r.text[:500]
    body = r.json()
    assert set(body) == DETAIL_KEYS
    assert set(body["issue"]) == ISSUE_DETAIL_KEYS
    assert body["id"] == created["id"]
    assert body["issue"]["id"] == issue_id
    assert body["issue"]["name"] == "fetch me"
    assert body["issue"]["priority"] == "low"
    assert body["issue"]["description_html"] == "<p></p>"


def test_web_intake_retrieve_permission_matrix(org):
    others = _create(org, "admin", issue={"name": "admin item"}).json()
    own_guest = _create(org, "guest", issue={"name": "guest item"}).json()
    for role in ("admin", "member"):
        r = org.request("GET", detail(org, others["issue"]["id"]), role)
        assert r.status_code == 200, (role, r.text[:300])
    r = org.request("GET", detail(org, own_guest["issue"]["id"]), "guest")
    assert r.status_code == 200
    # Guest reading someone else's issue -> 403; guest_view_all_features relaxes it.
    r = org.request("GET", detail(org, others["issue"]["id"]), "guest")
    assert r.status_code == 403
    assert r.json() == GUEST_VIEW
    # Workspace admin with project GUEST role is still held by the guest gate.
    r = org.request("GET", detail(org, others["issue"]["id"]), "ws_admin_guest")
    assert r.status_code == 403
    assert r.json() == GUEST_VIEW
    _set_guest_view_all(org, True)
    assert org.request("GET", detail(org, others["issue"]["id"]), "guest").status_code == 200
    assert (
        org.request("GET", detail(org, others["issue"]["id"]), "ws_admin_guest").status_code
        == 200
    )
    # Creator bypass with no project membership row (workspace member only).
    seeded_issue, _ = _seed_pair(org, created_by="ws_only_member", name="orphan creator")
    r = org.request("GET", detail(org, seeded_issue), "ws_only_member")
    assert r.status_code == 200, r.text[:400]
    assert r.json()["issue"]["name"] == "orphan creator"
    # Non-creator without a project membership row -> 403.
    for role in ("ws_admin_only", "outsider"):
        r = org.request("GET", detail(org, others["issue"]["id"]), role)
        assert r.status_code == 403
        assert r.json() == FORBIDDEN
    r = org.request("GET", detail(org, others["issue"]["id"]), None)
    assert r.status_code == 401
    assert r.json() == ANON
    r = org.request("GET", detail(org, others["issue"]["id"]), "other_admin")
    assert r.status_code == 403
    assert r.json() == FORBIDDEN
    # Missing issue -> 404.
    r = org.request("GET", detail(org, MISSING), "admin")
    assert r.status_code == 404
    assert r.json() == NOT_FOUND


def test_web_intake_retrieve_missing_intake_pb0142(org):
    created = _create(org, "admin", issue={"name": "lost intake"}).json()
    _soft_delete_intake(org)
    # PB-0142: retrieve dereferences the missing intake and 500s, while
    # PATCH answers 404 for the same state.
    r = org.request("GET", detail(org, created["issue"]["id"]), "admin")
    assert r.status_code == 500
    assert r.json() == SERVER_ERROR
    r = org.request(
        "PATCH", detail(org, created["issue"]["id"]), "admin",
        json={"issue": {"name": "new name"}},
    )
    assert r.status_code == 404
    assert r.json() == NOT_FOUND
    r = org.request("DELETE", detail(org, created["issue"]["id"]), "admin")
    assert r.status_code == 404
    assert r.json() == NOT_FOUND


def test_web_intake_retrieve_and_update_include_inactive_assignee_pb0140(org):
    # PB-0140: the retrieve and partial-update assignee fragments drop the
    # `is_active` membership check, so an assignee whose project membership
    # was inactivated still renders in `assignee_ids`.
    created = _create(
        org,
        "admin",
        issue={"name": "inactive assignee", "assignee_ids": [org.uid("member")]},
    ).json()
    issue_id = created["issue"]["id"]
    assert created["issue"]["assignee_ids"] == [org.uid("member")]
    _execute(
        org.conn,
        "UPDATE project_members SET is_active = false"
        " WHERE project_id = %s AND member_id = %s",
        (org.project_id("p1"), org.uid("member")),
    )
    r = org.request("GET", detail(org, issue_id), "admin")
    assert r.status_code == 200, r.text[:400]
    assert r.json()["issue"]["assignee_ids"] == [org.uid("member")]
    r = org.request(
        "PATCH", detail(org, issue_id), "admin",
        json={"issue": {"name": "still inactive assignee"}},
    )
    assert r.status_code == 200, r.text[:400]
    assert r.json()["issue"]["assignee_ids"] == [org.uid("member")]
    # Restore so the shared fixture stays clean for later tests in the org.
    _execute(
        org.conn,
        "UPDATE project_members SET is_active = true"
        " WHERE project_id = %s AND member_id = %s",
        (org.project_id("p1"), org.uid("member")),
    )


# ---------------------------------------------------------------------------
# intake_issue.update (web)
# ---------------------------------------------------------------------------


def test_web_intake_update_issue_and_intake_shape(org):
    created = _create(org, "admin", issue={"name": "before"}).json()
    issue_id = created["issue"]["id"]
    r = _patch(
        org,
        issue_id,
        {
            "issue": {
                "name": "after",
                "priority": "urgent",
                "description_html": "<p>updated</p>",
                "description_json": {"k": "v"},
                "description_stripped": "ignored stored value",
                "complexity_score": 7,
                "point": 3,
                "start_date": "2026-01-01",
                "target_date": "2026-01-05",
                "sort_order": 42.5,
                "is_draft": True,
                "external_source": "ext",
                "external_id": "id-1",
                "work_type": "general",
                "git_work_branch": "feature/x-1",
                "created_via": "api",
                "created_by": org.uid("other_admin"),
                "description_binary": "ignored",
            },
            "status": 0,
            "source": "WEB",
            "snoozed_till": "2030-01-01T00:00:00Z",
        },
    )
    body = r.json()
    assert set(body) == DETAIL_KEYS
    assert body["status"] == 0
    assert body["source"] == "WEB"
    assert body["snoozed_till"] == "2030-01-01T00:00:00Z"
    issue = body["issue"]
    assert issue["name"] == "after"
    assert issue["priority"] == "urgent"
    assert issue["description_html"] == "<p>updated</p>"
    assert issue["complexity_score"] == 7
    assert issue["start_date"] == "2026-01-01"
    assert issue["target_date"] == "2026-01-05"
    assert issue["sort_order"] == 42.5
    assert issue["is_draft"] is True
    assert issue["work_type"] == "general"
    assert issue["updated_by"] == org.uid("admin")
    # The web detail projection omits git_work_branch/external_* too.
    assert "git_work_branch" not in issue
    assert "external_source" not in issue
    assert "external_id" not in issue
    # created_by and description_binary inputs are ignored on web update.
    assert issue["created_by"] == org.uid("admin")
    row = _issue_row(org, issue_id)
    assert str(row["created_by_id"]) == org.uid("admin")
    assert row["description_binary"] is None
    assert row["git_work_branch"] == "feature/x-1"
    assert row["external_source"] == "ext"
    assert row["external_id"] == "id-1"
    assert row["created_via"] == "api"
    # The web issue-detail projection omits `point` even though PATCH saves it.
    assert row["point"] == 3
    assert "point" not in issue
    bridge = _bridge_by_issue(org, issue_id)
    assert bridge["status"] == 0
    assert str(bridge["source"]) == "WEB"
    assert str(bridge["updated_by_id"]) == org.uid("admin")


def test_web_intake_update_clears_and_duplicate_to(org):
    default = _add_state(org, name="Backlog")
    created = _create(org, "admin", issue={"name": "primary"}).json()
    issue_id = created["issue"]["id"]
    other = _create(org, "admin", issue={"name": "dupe"}).json()
    # Accept the other item so it is a live, non-triage duplicate target.
    _patch(org, other["issue"]["id"], {"status": 1})
    r = _patch(org, issue_id, {"duplicate_to": other["issue"]["id"]})
    body = r.json()
    assert body["duplicate_to"] == other["issue"]["id"]
    assert set(body["duplicate_issue_detail"]) == {
        "id",
        "name",
        "priority",
        "sequence_id",
        "project_id",
        "created_at",
        "created_by",
    }
    assert body["duplicate_issue_detail"]["id"] == other["issue"]["id"]
    # Clearing clears the nested detail too.
    cleared = _patch(org, issue_id, {"duplicate_to": None}).json()
    assert cleared["duplicate_to"] is None
    assert cleared["duplicate_issue_detail"] is None
    # Clearing nullable fields.
    cleared = _patch(
        org,
        issue_id,
        {"source": None, "snoozed_till": None, "issue": {"start_date": None, "point": None}},
    ).json()
    assert cleared["source"] is None
    assert cleared["snoozed_till"] is None
    assert cleared["issue"]["start_date"] is None
    assert "point" not in cleared["issue"]
    assert _issue_row(org, issue_id)["point"] is None
    assert default  # state exists (unused directly here)


def test_web_intake_update_permission_matrix(org):
    target = _create(org, "admin", issue={"name": "admin target"}).json()
    issue_id = target["issue"]["id"]
    # ADMIN (any role-20 project member) and creator pass the decorator.
    r = _patch(org, issue_id, {"issue": {"name": "admin edit"}}, "admin")
    assert r.json()["issue"]["name"] == "admin edit"
    # member non-creator -> decorator deny 403.
    r = org.request(
        "PATCH", detail(org, issue_id), "member", json={"issue": {"name": "no"}}
    )
    assert r.status_code == 403
    assert r.json() == FORBIDDEN
    # guest non-creator -> decorator deny 403.
    r = org.request(
        "PATCH", detail(org, issue_id), "guest", json={"issue": {"name": "no"}}
    )
    assert r.status_code == 403
    assert r.json() == FORBIDDEN
    # outsider / workspace admin with no project row / anonymous.
    for role in ("outsider", "ws_admin_only"):
        r = org.request(
            "PATCH", detail(org, issue_id), role, json={"issue": {"name": "no"}}
        )
        assert r.status_code == 403
        assert r.json() == FORBIDDEN
    r = org.request("PATCH", detail(org, issue_id), None, json={"issue": {"name": "no"}})
    assert r.status_code == 401
    assert r.json() == ANON
    r = org.request(
        "PATCH", detail(org, issue_id), "other_admin", json={"issue": {"name": "no"}}
    )
    assert r.status_code == 403
    assert r.json() == FORBIDDEN
    # member creator: issue fields writable, intake fields silently dropped.
    member_item = _create(org, "member", issue={"name": "member item"}).json()
    r = _patch(
        org,
        member_item["issue"]["id"],
        {"issue": {"name": "member edit"}, "status": 0, "source": "IGNORED"},
        "member",
    )
    body = r.json()
    assert body["issue"]["name"] == "member edit"
    assert body["status"] == -2
    assert body["source"] == "IN_APP"
    # guest creator: narrowed to name/description_html/description_json.
    guest_item = _create(org, "guest", issue={"name": "guest item"}).json()
    r = _patch(
        org,
        guest_item["issue"]["id"],
        {
            "issue": {
                "name": "guest edit",
                "priority": "urgent",
                "description_html": "<p>guest</p>",
            },
            "status": 0,
        },
        "guest",
    )
    body = r.json()
    assert body["issue"]["name"] == "guest edit"
    assert body["issue"]["description_html"] == "<p>guest</p>"
    assert body["issue"]["priority"] == "none"
    assert body["status"] == -2
    # workspace admin + project member (role 15) non-creator passes the
    # backdoor, the low-role gate and writes intake fields.
    r = _patch(
        org,
        issue_id,
        {"issue": {"name": "ws admin edit"}, "status": 0},
        "ws_admin_member",
    )
    body = r.json()
    assert body["issue"]["name"] == "ws admin edit"
    assert body["status"] == 0
    # workspace admin + project guest non-creator: passes gates, issue data
    # narrowed, intake fields writable via workspace_admin.
    r = _patch(
        org,
        issue_id,
        {"issue": {"name": "ws guest edit", "priority": "high"}, "status": 2},
        "ws_admin_guest",
    )
    body = r.json()
    assert body["issue"]["name"] == "ws guest edit"
    assert body["issue"]["priority"] == "none"
    assert body["status"] == 2
    # workspace-member-only creator: decorator passes, membership gate 403.
    seeded_issue, _ = _seed_pair(org, created_by="ws_only_member", name="orphan creator")
    r = org.request(
        "PATCH", detail(org, seeded_issue), "ws_only_member",
        json={"issue": {"name": "orphan edit"}},
    )
    assert r.status_code == 403
    assert r.json() == UPDATE_MEMBERSHIP
    # Missing issue -> 404 for an admin.
    r = org.request(
        "PATCH", detail(org, MISSING), "admin", json={"issue": {"name": "x"}}
    )
    assert r.status_code == 404
    assert r.json() == NOT_FOUND


def test_web_intake_update_creator_access_field(org):
    # created_by is read-only everywhere on web, even for the creator and a
    # workspace admin: the original creator keeps update/delete rights.
    created = _create(org, "member", issue={"name": "mine"}).json()
    issue_id = created["issue"]["id"]
    r = _patch(org, issue_id, {"issue": {"created_by": org.uid("guest")}}, "member")
    assert r.json()["issue"]["created_by"] == org.uid("member")
    assert str(_issue_row(org, issue_id)["created_by_id"]) == org.uid("member")
    r = _patch(org, issue_id, {"issue": {"created_by": org.uid("guest")}}, "ws_admin_member")
    assert r.json()["issue"]["created_by"] == org.uid("member")
    # Original creator still passes delete; the ignored target does not.
    r = org.request("DELETE", detail(org, issue_id), "guest")
    assert r.status_code == 403
    assert r.json() == FORBIDDEN
    r = org.request("DELETE", detail(org, issue_id), "member")
    assert r.status_code == 204


def test_web_intake_update_run_eligibility_guards(org):
    default_pod = _add_pod(org, "p1", "Default pod", is_default=True)
    other_pod = _add_pod(org, "p1", "Other pod")
    member_item = _create(org, "member", issue={"name": "member run"}).json()
    issue_id = member_item["issue"]["id"]
    assert member_item["issue"]["assigned_pod_id"] == default_pod
    _insert_run(org.conn, org.ws_id("p1"), org.uid("member"), default_pod, issue_id)
    # Member creator (exception-only actor) cannot change run target fields
    # while a run is live.
    r = org.request(
        "PATCH", detail(org, issue_id), "member",
        json={"issue": {"agent_executor": "local_runner"}},
    )
    assert r.status_code == 400
    assert r.json() == {"agent_executor": [EXECUTOR_GUARD]}
    r = org.request(
        "PATCH", detail(org, issue_id), "member",
        json={"issue": {"assigned_pod_id": other_pod}},
    )
    assert r.status_code == 400
    assert r.json() == {"assigned_pod_id": [POD_GUARD]}
    # Workspace-admin backdoor exception also hits the same guard.
    r = org.request(
        "PATCH", detail(org, issue_id), "ws_admin_member",
        json={"issue": {"agent_executor": "local_runner"}},
    )
    assert r.status_code == 400
    assert r.json() == {"agent_executor": [EXECUTOR_GUARD]}
    # With no active run the change saves; deprecated executor normalizes.
    other = _create(org, "member", issue={"name": "no run"}).json()
    r = _patch(
        org,
        other["issue"]["id"],
        {"issue": {"agent_executor": "cloud_agent", "assigned_pod_id": other_pod}},
        "member",
    )
    assert r.json()["issue"]["agent_executor"] == "local_runner"
    assert r.json()["issue"]["assigned_pod_id"] == other_pod


def test_web_intake_update_accept_transition_pb2036(org):
    # Without a default state, accepting 400s.
    created = _create(org, "admin", issue={"name": "stuck"}).json()
    r = org.request(
        "PATCH", detail(org, created["issue"]["id"]), "admin", json={"status": 1}
    )
    assert r.status_code == 400
    assert r.json() == {
        "status": ["Cannot accept intake issue: No default state found for the project"]
    }
    default = _add_state(org, name="Backlog", group="backlog", default=True)
    # PB-2036: status=1 clobbers issue-half writes in the same request.
    r = _patch(
        org,
        created["issue"]["id"],
        {"issue": {"name": "changed in same request"}, "status": 1},
    )
    body = r.json()
    assert body["status"] == 1
    assert body["issue"]["name"] == "stuck"
    assert body["issue"]["state_id"] == default
    row = _issue_row(org, created["issue"]["id"])
    assert row["name"] == "stuck"
    assert str(row["state_id"]) == default


def test_web_intake_update_validation_matrix(org):
    created = _create(org, "admin", issue={"name": "valid"}).json()
    issue_id = created["issue"]["id"]
    triage_state = _issue_row(org, issue_id)["state_id"]
    other_triage_issue = _create(
        org, "admin", issue={"name": "triage parent"}
    ).json()["issue"]["id"]
    backlog = _add_state(org, name="Backlog", group="backlog", default=False)
    issue_cases = [
        ({"issue": {"name": None}}, {"name": ["This field may not be null."]}),
        ({"issue": {"name": ""}}, {"name": ["This field may not be blank."]}),
        ({"issue": {"name": "x" * 256}}, {"name": ["Ensure this field has no more than 255 characters."]}),
        ({"issue": {"name": []}}, {"name": ["Not a valid string."]}),
        ({"issue": {"description_html": []}}, {"description_html": ["Not a valid string."]}),
        ({"issue": {"description_html": None}}, {"description_html": ["This field may not be null."]}),
        ({"issue": {"description_json": None}}, {"description_json": ["This field may not be null."]}),
        ({"issue": {"description_stripped": []}}, {"description_stripped": ["Not a valid string."]}),
        ({"issue": {"priority": "bogus"}}, {"priority": ['"bogus" is not a valid choice.']}),
        ({"issue": {"priority": None}}, {"priority": ["This field may not be null."]}),
        ({"issue": {"complexity_score": 11}}, {"complexity_score": ["Ensure this value is less than or equal to 10."]}),
        ({"issue": {"complexity_score": -1}}, {"complexity_score": ["Ensure this value is greater than or equal to 0."]}),
        ({"issue": {"complexity_score": "x"}}, {"complexity_score": ["A valid integer is required."]}),
        ({"issue": {"complexity_score": None}}, {"complexity_score": ["This field may not be null."]}),
        ({"issue": {"start_date": "bad"}}, {"start_date": [DATE_MSG]}),
        ({"issue": {"target_date": "bad"}}, {"target_date": [DATE_MSG]}),
        ({"issue": {"start_date": "2026-05-02", "target_date": "2026-05-01"}},
         {"non_field_errors": ["Start date cannot exceed target date"]}),
        ({"issue": {"point": 13}}, {"point": ["Ensure this value is less than or equal to 12."]}),
        ({"issue": {"point": -1}}, {"point": ["Ensure this value is greater than or equal to 0."]}),
        ({"issue": {"point": "x"}}, {"point": ["A valid integer is required."]}),
        ({"issue": {"sort_order": "x"}}, {"sort_order": ["A valid number is required."]}),
        ({"issue": {"sort_order": None}}, {"sort_order": ["This field may not be null."]}),
        ({"issue": {"completed_at": "bad"}}, {"completed_at": [DATETIME_MSG]}),
        ({"issue": {"archived_at": "bad"}}, {"archived_at": [DATE_MSG]}),
        ({"issue": {"is_draft": "maybe"}}, {"is_draft": ["Must be a valid boolean."]}),
        ({"issue": {"is_draft": None}}, {"is_draft": ["This field may not be null."]}),
        ({"issue": {"external_source": "x" * 256}}, {"external_source": ["Ensure this field has no more than 255 characters."]}),
        ({"issue": {"external_id": "x" * 256}}, {"external_id": ["Ensure this field has no more than 255 characters."]}),
        ({"issue": {"sequence_id": 2147483648}}, {"sequence_id": ["Ensure this value is less than or equal to 2147483647."]}),
        ({"issue": {"sequence_id": -2147483649}}, {"sequence_id": ["Ensure this value is greater than or equal to -2147483648."]}),
        ({"issue": {"sequence_id": "x"}}, {"sequence_id": ["A valid integer is required."]}),
        ({"issue": {"sequence_id": None}}, {"sequence_id": ["This field may not be null."]}),
        ({"issue": {"state_id": "not-a-uuid"}}, {"state_id": [UUID_MSG]}),
        ({"issue": {"state_id": RANDOM_MISSING}}, {"state_id": [f'Invalid pk "{RANDOM_MISSING}" - object does not exist.']}),
        ({"issue": {"state": RANDOM_MISSING}}, {"state": [f'Invalid pk "{RANDOM_MISSING}" - object does not exist.']}),
        ({"issue": {"state": str(triage_state)}}, {"state": [f'Invalid pk "{triage_state}" - object does not exist.']}),
        ({"issue": {"state": backlog}}, {"non_field_errors": ["State is not valid please pass a valid state_id"]}),
        ({"issue": {"parent_id": RANDOM_MISSING}}, {"parent_id": [f'Invalid pk "{RANDOM_MISSING}" - object does not exist.']}),
        ({"issue": {"parent": other_triage_issue}}, {"parent": [f'Invalid pk "{other_triage_issue}" - object does not exist.']}),
        ({"issue": {"estimate_point": RANDOM_MISSING}}, {"estimate_point": [f'Invalid pk "{RANDOM_MISSING}" - object does not exist.']}),
        ({"issue": {"type": RANDOM_MISSING}}, {"type": [f'Invalid pk "{RANDOM_MISSING}" - object does not exist.']}),
        ({"issue": {"assigned_pod_id": RANDOM_MISSING}}, {"assigned_pod_id": [f'Invalid pk "{RANDOM_MISSING}" - object does not exist.']}),
        ({"issue": {"agent_executor": "bogus"}}, {"agent_executor": ['"bogus" is not a valid choice.']}),
        ({"issue": {"work_type": "x" * 33}}, {"work_type": ["Ensure this field has no more than 32 characters."]}),
        ({"issue": {"work_type": "bogus"}}, {"work_type": [UNKNOWN_WORK_TYPE]}),
        ({"issue": {"git_work_branch": "bad branch!"}}, {"git_work_branch": ["Branch name may contain only letters, numbers, and . _ / -"]}),
        ({"issue": {"git_work_branch": "x" * 129}}, {"git_work_branch": ["Ensure this field has no more than 128 characters."]}),
        ({"issue": {"created_via": "x" * 33}}, {"created_via": ["Ensure this field has no more than 32 characters."]}),
        ({"issue": {"assignee_ids": "x"}}, {"assignee_ids": ['Expected a list of items but got type "str".']}),
        ({"issue": {"assignee_ids": ["not-a-uuid"]}}, {"assignee_ids": {"0": [UUID_MSG]}}),
        ({"issue": {"label_ids": [RANDOM_MISSING]}}, {"label_ids": {"0": [f'Invalid pk "{RANDOM_MISSING}" - object does not exist.']}}),
        ({"issue": "x"}, SERVER_ERROR),
        ({"status": None}, {"status": ["This field may not be null."]}),
        ({"status": 7}, {"status": ['"7" is not a valid choice.']}),
        ({"status": "abc"}, {"status": ['"abc" is not a valid choice.']}),
        ({"duplicate_to": "not-a-uuid"}, {"duplicate_to": [UUID_MSG]}),
        ({"duplicate_to": other_triage_issue}, {"duplicate_to": [f'Invalid pk "{other_triage_issue}" - object does not exist.']}),
        ({"snoozed_till": "bad"}, {"snoozed_till": [DATETIME_MSG]}),
        ({"source": "x" * 256}, {"source": ["Ensure this field has no more than 255 characters."]}),
    ]
    for payload, expected in issue_cases:
        r = org.request("PATCH", detail(org, issue_id), "admin", json=payload)
        if expected == SERVER_ERROR:
            assert r.status_code == 500, (payload, r.text[:400])
            assert r.json() == SERVER_ERROR
            continue
        assert r.status_code == 400, (payload, r.status_code, r.text[:400])
        assert r.json() == expected, (payload, r.json())


def test_web_intake_update_empty_strings_clear_and_extra_ignored(org):
    created = _create(
        org,
        "admin",
        issue={"name": "clears", "priority": "high", "start_date": "2026-01-01", "point": 2},
    ).json()
    issue_id = created["issue"]["id"]
    r = _patch(
        org,
        issue_id,
        {
            "issue": {
                "state_id": "",
                "parent_id": "",
                "estimate_point": "",
                "type": "",
                "assigned_pod_id": "",
                "description_stripped": None,
                "completed_at": None,
                "archived_at": None,
                "external_source": None,
                "external_id": None,
                "agent_executor": None,
                "work_type": None,
                "created_via": None,
            },
            "duplicate_to": "",
            "snoozed_till": None,
            "source": None,
            "id": "ignored",
            "created_by": org.uid("other_admin"),
            "unknown": "ignored",
        },
    )
    body = r.json()
    assert body["duplicate_to"] is None
    assert body["source"] is None
    assert body["issue"]["estimate_point"] is None
    assert body["issue"]["type_id"] is None
    assert body["issue"]["assigned_pod_id"] is None
    assert body["issue"]["agent_executor"] is None
    # The read-only/unknown keys never change the row.
    assert body["issue"]["created_by"] == org.uid("admin")
    # Empty-string clears do clear scalar fields on their own path (state_id
    # clears then save() fills default; here no default state exists).
    assert body["issue"]["state_id"] is None
    # Parent/description/property clears.
    cleared = _patch(
        org,
        issue_id,
        {"issue": {"point": None, "start_date": None, "priority": "none"}},
    ).json()
    assert "point" not in cleared["issue"]
    assert _issue_row(org, issue_id)["point"] is None
    assert cleared["issue"]["start_date"] is None
    assert cleared["issue"]["priority"] == "none"


# ---------------------------------------------------------------------------
# intake_issue.delete (web)
# ---------------------------------------------------------------------------


def test_web_intake_destroy_permission_matrix(org):
    admin_item = _create(org, "admin", issue={"name": "admin doomed"}).json()
    r = org.request("DELETE", detail(org, admin_item["issue"]["id"]), "member")
    assert r.status_code == 403
    assert r.json() == FORBIDDEN
    r = org.request("DELETE", detail(org, admin_item["issue"]["id"]), "guest")
    assert r.status_code == 403
    assert r.json() == FORBIDDEN
    for role in ("outsider", "ws_admin_only"):
        r = org.request("DELETE", detail(org, admin_item["issue"]["id"]), role)
        assert r.status_code == 403
        assert r.json() == FORBIDDEN
    r = org.request("DELETE", detail(org, admin_item["issue"]["id"]), None)
    assert r.status_code == 401
    assert r.json() == ANON
    r = org.request("DELETE", detail(org, admin_item["issue"]["id"]), "other_admin")
    assert r.status_code == 403
    assert r.json() == FORBIDDEN
    # Admin deletes another user's pending item: cascade soft-deletes both rows.
    r = org.request("DELETE", detail(org, admin_item["issue"]["id"]), "admin")
    assert r.status_code == 204
    assert r.text == ""
    row = _issue_row(org, admin_item["issue"]["id"])
    assert row["deleted_at"] is not None
    bridge = _bridge_by_issue(org, admin_item["issue"]["id"])
    assert bridge["deleted_at"] is not None
    # Member creator deletes own pending item -> 204.
    member_item = _create(org, "member", issue={"name": "member doomed"}).json()
    r = org.request("DELETE", detail(org, member_item["issue"]["id"]), "member")
    assert r.status_code == 204
    assert _bridge_by_issue(org, member_item["issue"]["id"])["deleted_at"] is not None
    # Guest creator deletes own pending item -> 204.
    guest_item = _create(org, "guest", issue={"name": "guest doomed"}).json()
    r = org.request("DELETE", detail(org, guest_item["issue"]["id"]), "guest")
    assert r.status_code == 204
    # Workspace admin backdoor (project role 15 or 5) deletes others' items.
    ws_item = _create(org, "admin", issue={"name": "ws doomed"}).json()
    r = org.request("DELETE", detail(org, ws_item["issue"]["id"]), "ws_admin_guest")
    assert r.status_code == 204
    # Workspace-member-only creator (no project row) passes the decorator and
    # destroy has no later membership gate: it deletes.
    orphan_issue, _ = _seed_pair(org, created_by="ws_only_member", name="orphan doomed")
    r = org.request("DELETE", detail(org, orphan_issue), "ws_only_member")
    assert r.status_code == 204
    # Missing issue -> 404.
    r = org.request("DELETE", detail(org, MISSING), "admin")
    assert r.status_code == 404
    assert r.json() == NOT_FOUND


@pytest.mark.parametrize("status", [-2, -1, 0, 2])
def test_web_intake_destroy_cascade_statuses(org, status):
    issue_id, bridge_id = _seed_pair(org, status=status, name=f"status {status}")
    r = org.request("DELETE", detail(org, issue_id), "admin")
    assert r.status_code == 204
    assert _issue_row(org, issue_id)["deleted_at"] is not None
    assert _bridge_row(org, bridge_id)["deleted_at"] is not None


def test_web_intake_destroy_accepted_keeps_issue(org):
    _add_state(org, name="Backlog")
    created = _create(org, "admin", issue={"name": "accepted"}).json()
    issue_id = created["issue"]["id"]
    _patch(org, issue_id, {"status": 1})
    r = org.request("DELETE", detail(org, issue_id), "admin")
    assert r.status_code == 204
    assert _issue_row(org, issue_id)["deleted_at"] is None
    assert _bridge_by_issue(org, issue_id)["deleted_at"] is not None


def test_web_intake_destroy_dangling_issue_pb0143(org):
    # PB-0143: the cascade's issue fetch filters live rows; a soft-deleted
    # issue reads as missing and `.delete()` unconditionally 500s.
    issue_id, bridge_id = _seed_pair(org, name="dangling")
    _execute(org.conn, "UPDATE issues SET deleted_at = now() WHERE id = %s", (issue_id,))
    r = org.request("DELETE", detail(org, issue_id), "admin")
    assert r.status_code == 500
    assert r.json() == SERVER_ERROR
    assert _bridge_row(org, bridge_id)["deleted_at"] is None


# ---------------------------------------------------------------------------
# Tenant isolation and archived project (web)
# ---------------------------------------------------------------------------


def test_web_intake_tenant_isolation(org):
    other = _create(org, "other_admin", project="p3", issue={"name": "other ws"}).json()
    # ws1 admin cannot touch ws2 routes or ws2 rows.
    r = org.request("GET", base(org, "p3"), "admin")
    assert r.status_code == 403
    assert r.json() == FORBIDDEN
    r = org.request("GET", detail(org, other["issue"]["id"], "p3"), "admin")
    assert r.status_code == 403
    assert r.json() == FORBIDDEN
    r = org.request(
        "POST", base(org, "p3"), "admin", json={"issue": {"name": "intrude"}}
    )
    assert r.status_code == 403
    assert r.json() == FORBIDDEN
    # ws2 admin cannot list ws1 or use a ws1 issue id through a ws1 project.
    r = org.request("GET", base(org), "other_admin")
    assert r.status_code == 403
    assert r.json() == FORBIDDEN
    r = org.request("GET", detail(org, other["issue"]["id"], "p1"), "other_admin")
    assert r.status_code == 403
    assert r.json() == FORBIDDEN
    # A ws1 admin using a ws2 issue id under their own project gets 404 (gate
    # passes for p1; bridge lookup is project-scoped).
    r = org.request("GET", detail(org, other["issue"]["id"], "p1"), "admin")
    assert r.status_code == 404
    assert r.json() == NOT_FOUND
    # Project scoping inside the workspace: member is not on p2.
    r = org.request("GET", base(org, "p2"), "member")
    assert r.status_code == 403
    assert r.json() == FORBIDDEN
    r = org.request("GET", base(org), "guest")
    assert r.status_code == 200
    assert r.json()["total_count"] == 0


def test_web_intake_archived_project_list_and_create(org):
    _archive(org)
    expected = _archived_body(org)
    for role in ("admin", "member", "guest"):
        r = org.request("GET", base(org), role)
        assert r.status_code == 409, (role, r.text[:400])
        assert r.json() == expected
    r = org.request("POST", base(org), "admin", json={"issue": {"name": "archived"}})
    assert r.status_code == 409
    assert r.json() == expected
    assert _intake_count(org) == 0
    # Permission denial beats the archived check.
    r = org.request("GET", base(org), "outsider")
    assert r.status_code == 403
    assert r.json() == FORBIDDEN
    r = org.request("GET", base(org), None)
    assert r.status_code == 401
    assert r.json() == ANON


def test_web_intake_archived_project_detail_actions_proceed(org):
    created = _create(org, "admin", issue={"name": "before archive"}).json()
    issue_id = created["issue"]["id"]
    _archive(org)
    r = org.request("GET", detail(org, issue_id), "admin")
    assert r.status_code == 200, r.text[:400]
    assert r.json()["issue"]["name"] == "before archive"
    r = _patch(
        org, issue_id, {"issue": {"name": "after archive"}, "status": 0}
    )
    assert r.json()["issue"]["name"] == "after archive"
    assert r.json()["status"] == 0
    r = org.request("DELETE", detail(org, issue_id), "admin")
    assert r.status_code == 204
    assert _issue_row(org, issue_id)["deleted_at"] is not None


# ---------------------------------------------------------------------------
# Read probes (web)
# ---------------------------------------------------------------------------


def test_web_intake_read_probes(org):
    first = _create(org, "admin", issue={"name": "probe one"}).json()
    _create(org, "admin", issue={"name": "probe two"})
    stats = _StatsDb(org.conn)
    if not dbstats.available(stats):
        pytest.skip("pg_stat_statements not available on this database")
    with user_client(org.keys["admin"]) as client:
        _, count, median, samples = _measure(client, base(org), stats)
        print(
            f"PILOT_MEASURE web_intake_list queries={count} "
            f"median_ms={median:.1f} samples={samples}"
        )
        assert count > 0 and count <= 100
        assert median <= 5000
        _, count, median, samples = _measure(
            client, detail(org, first["issue"]["id"]), stats
        )
        print(
            f"PILOT_MEASURE web_intake_get queries={count} "
            f"median_ms={median:.1f} samples={samples}"
        )
        assert count > 0 and count <= 100
        assert median <= 5000

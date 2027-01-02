"""I-16 coverage: pin the v1 intake-issue family actions before they move
onto shared operations.

In scope on this frontend: ``intake_issue.create``, ``intake_issue.update``,
``intake_issue.delete``, ``intake_issue.get`` and ``intake_issue.list`` under
``/api/v1/workspaces/<slug>/projects/<project_id>/intake-issues/``.

Every case pins today's response shape, permission outcomes (role by role,
author, admin, non-member), field validation precedence, ported-bug pins,
archived-project behaviour and tenant isolation. Read probes print
``PILOT_MEASURE`` lines and assert only generous ceilings so they stay green
once the operation removes statements.
"""

import time
import uuid
from datetime import datetime, timezone

import pytest
from psycopg.rows import dict_row

from _harness import dbstats, seed

from . import seed_d21

pytestmark = pytest.mark.contract

ANON = {"detail": "Authentication credentials were not provided."}
INVALID_TOKEN = {"detail": "Given API token is not valid"}
FORBIDDEN = {"detail": "You do not have permission to perform this action."}
PROJECT_NOT_FOUND = {"detail": "Project not found"}
RESOURCE_MISSING = {"error": "The requested resource does not exist."}
PAGE_NOT_FOUND = {"error": "Page not found."}
SERVER_ERROR = {"error": "Something went wrong please try again later"}
PAYLOAD_INVALID = {"error": "The payload is not valid"}
NAME_REQUIRED = {"error": "Name is required"}
INVALID_PRIORITY = {"error": "Invalid priority"}
INTAKE_DISABLED = {
    "error": "Intake is not enabled for this project enable it through the project's api"
}
EDIT_DENIED = {"error": "You cannot edit intake work items"}
DELETE_DENIED = {"error": "Only admin or creator can delete the work item"}
NULL_MSG = "This field may not be null."
NOT_STR = "Not a valid string."
BLANK_MSG = "This field may not be blank."
UUID_MSG = "\u201cnot-a-uuid\u201d is not a valid UUID."
DATE_MSG = "Date has wrong format. Use one of these formats instead: YYYY-MM-DD."
DATETIME_MSG = (
    "Datetime has wrong format. Use one of these formats instead: "
    "YYYY-MM-DDThh:mm[:ss[.uuuuuu]][+HH:MM|-HH:MM|Z]."
)
UNKNOWN_WORK_TYPE = "unknown work type; expected one of ['general', 'software']"
POD_GUARD = "cannot reassign pod while the issue has an active run"
RANDOM_MISSING = str(uuid.uuid4())
MISSING_UUID = "11111111-1111-4111-8111-111111111111"
DUMMY_PASSWORD = (
    "pbkdf2_sha256$600000$ct79contracttestseed$"
    "x8yU2Vv9Q0mN6KjH4gF3dS1aZqWeRtYuI="
)

INTAKE_KEYS = {
    "created_at",
    "created_by",
    "deleted_at",
    "duplicate_to",
    "external_id",
    "external_source",
    "extra",
    "id",
    "inbox",
    "intake",
    "issue",
    "issue_detail",
    "project",
    "snoozed_till",
    "source",
    "source_email",
    "status",
    "updated_at",
    "updated_by",
    "workspace",
}

ISSUE_KEYS = {
    "id",
    "labels",
    "assignees",
    "state",
    "description",
    "created_at",
    "updated_at",
    "deleted_at",
    "point",
    "name",
    "description_json",
    "description_html",
    "description_stripped",
    "description_binary",
    "priority",
    "complexity_score",
    "start_date",
    "target_date",
    "sequence_id",
    "sort_order",
    "completed_at",
    "archived_at",
    "is_draft",
    "external_source",
    "external_id",
    "git_work_branch",
    "created_via",
    "agent_executor",
    "work_type",
    "created_by",
    "updated_by",
    "project",
    "workspace",
    "parent",
    "estimate_point",
    "type",
    "assigned_pod",
    "assigned_runner",
}

LIST_KEYS = {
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


def _measure(client, url, stats, headers, expect=200, runs=5):
    for _ in range(2):
        assert client.get(url, headers=headers).status_code == expect, url
    counts, times = [], []
    last = None
    for _ in range(runs):
        before = dbstats.snapshot(stats)
        started = time.perf_counter()
        last = client.get(url, headers=headers)
        times.append((time.perf_counter() - started) * 1000.0)
        counts.append(sum(dbstats.delta(stats, before).values()))
        assert last.status_code == expect, url
    counts.sort()
    times.sort()
    return last, counts[len(counts) // 2], times[len(times) // 2], counts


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


def base(org, project_id=None, *, slug=None):
    return (
        f"/api/v1/workspaces/{slug or org.workspace['slug']}"
        f"/projects/{project_id or org.project['id']}/intake-issues/"
    )


def detail(org, issue_id, project_id=None, *, slug=None):
    return f"{base(org, project_id, slug=slug)}{issue_id}/"


def _create_status(org, role, payload, *, project_id=None, expect=201):
    r = org.request("POST", base(org, project_id), role, json=payload)
    assert r.status_code == expect, r.text[:1000]
    return r


def _create(org, role="admin", name="item", **issue_fields):
    return _create_status(
        org, role, {"issue": {"name": name, **issue_fields}}
    ).json()


def _patch(org, issue_id, payload, role="admin", expect=200):
    r = org.request("PATCH", detail(org, issue_id), role, json=payload)
    assert r.status_code == expect, r.text[:1000]
    return r


def _add_ws_admin_only(org):
    user = seed.create_user(
        org.conn,
        email=f"wsadmin-{org.tag}@ct.example.com",
        username=f"wsadmin-{org.tag}",
        password_field=DUMMY_PASSWORD,
    )
    seed.add_workspace_member(
        org.conn,
        workspace_id=org.workspace["id"],
        user_id=user["id"],
        role=seed.ADMIN,
    )
    org.tokens["ws_admin_only"] = seed.create_api_token(
        org.conn, user_id=user["id"], workspace_id=org.workspace["id"]
    )
    return user


def _add_state(org, *, project_id=None, name="Backlog", group="backlog", default=False):
    return seed_d21.create_state(
        org.conn,
        workspace_id=org.workspace["id"],
        project_id=project_id or org.project["id"],
        name=name,
        group=group,
        default=default,
    )


def _add_pod(org, *, project_id=None, name="Pod", is_default=False):
    pod_id = str(uuid.uuid4())
    _execute(
        org.conn,
        """INSERT INTO pod
           (id, name, description, is_default, workspace_id, project_id,
            created_at, updated_at)
           VALUES (%s,%s,'',%s,%s,%s,now(),now())""",
        (
            pod_id,
            name,
            is_default,
            org.workspace["id"],
            project_id or org.project["id"],
        ),
    )
    return pod_id


def _add_run(org, issue_id, pod_id, *, created_by="admin", status="running"):
    run_id = str(uuid.uuid4())
    user_id = getattr(org, created_by)["id"]
    _execute(
        org.conn,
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
        (
            run_id,
            status,
            org.workspace["id"],
            issue_id,
            pod_id,
            user_id,
        ),
    )
    return run_id


def _add_estimate(org, *, project_id=None):
    project_id = project_id or org.project["id"]
    estimate_id = str(uuid.uuid4())
    point_id = str(uuid.uuid4())
    _execute(
        org.conn,
        """INSERT INTO estimates
           (id, workspace_id, project_id, name, description, "type", last_used,
            created_at, updated_at)
           VALUES (%s,%s,%s,'est','','points',false,now(),now())""",
        (estimate_id, org.workspace["id"], project_id),
    )
    _execute(
        org.conn,
        """INSERT INTO estimate_points
           (id, workspace_id, project_id, estimate_id, "key", description,
            value, created_at, updated_at)
           VALUES (%s,%s,%s,%s,1,'','1',now(),now())""",
        (point_id, org.workspace["id"], project_id, estimate_id),
    )
    return point_id


def _add_label(org, *, project_id=None, name=None):
    label_id = str(uuid.uuid4())
    _execute(
        org.conn,
        """INSERT INTO labels
           (id, workspace_id, project_id, name, description, color, sort_order,
            created_at, updated_at)
           VALUES (%s,%s,%s,%s,'','',65535,now(),now())""",
        (
            label_id,
            org.workspace["id"],
            project_id or org.project["id"],
            name or f"lbl-{uuid.uuid4().hex[:8]}",
        ),
    )
    return label_id


def _insert_issue(
    org,
    *,
    project_id=None,
    state_id=None,
    created_by="admin",
    name="seeded issue",
    assigned_pod_id=None,
    deleted_at=None,
    created_at=None,
    seq=None,
):
    project_id = project_id or org.project["id"]
    issue_id = str(uuid.uuid4())
    user_id = getattr(org, created_by)["id"] if created_by else None
    _execute(
        org.conn,
        """INSERT INTO issues
           (id, created_at, updated_at, name, description_json, priority,
            sequence_id, project_id, state_id, workspace_id, description_html,
            sort_order, is_draft, git_work_branch, workpad, complexity_score,
            created_by_id, assigned_pod_id, deleted_at)
           VALUES (%s, COALESCE(%s, now()), now(), %s, '{}', 'none', %s, %s,
                   %s, %s, '<p></p>', 65535, false, '', '', 0, %s, %s, %s)""",
        (
            issue_id,
            created_at,
            name,
            seq if seq is not None else 900 + (uuid.uuid4().int % 100000),
            project_id,
            state_id,
            org.workspace["id"],
            user_id,
            assigned_pod_id,
            deleted_at,
        ),
    )
    return issue_id


def _insert_bridge(
    org,
    issue_id,
    *,
    project_id=None,
    intake_id=None,
    created_by="admin",
    status=-2,
    source="IN_APP",
    created_at=None,
):
    project_id = project_id or org.project["id"]
    bridge_id = str(uuid.uuid4())
    intake = intake_id or (
        org.intake["id"] if project_id == org.project["id"] else org.intake2["id"]
    )
    _execute(
        org.conn,
        """INSERT INTO intake_issues
           (id, workspace_id, project_id, intake_id, issue_id, status, source,
            extra, created_by_id, created_at, updated_at)
           VALUES (%s,%s,%s,%s,%s,%s,%s,'{}',%s,COALESCE(%s, now()),now())""",
        (
            bridge_id,
            org.workspace["id"],
            project_id,
            intake,
            issue_id,
            status,
            source,
            getattr(org, created_by)["id"],
            created_at,
        ),
    )
    return bridge_id


def _issue_row(org, issue_id):
    return _one(org.conn, "SELECT * FROM issues WHERE id = %s", (issue_id,))


def _bridge_by_issue(org, issue_id):
    return _one(org.conn, "SELECT * FROM intake_issues WHERE issue_id = %s", (issue_id,))


def _intake_count(org, project_id=None):
    project_id = project_id or org.project["id"]
    return _one(
        org.conn,
        "SELECT count(*) AS n FROM issues WHERE project_id = %s",
        (project_id,),
    )["n"]


def _set_intake_view(org, value, project_id=None):
    _execute(
        org.conn,
        "UPDATE projects SET intake_view = %s WHERE id = %s",
        (value, project_id or org.project["id"]),
    )


def _delete_intake(org, project_id=None):
    _execute(
        org.conn,
        "UPDATE intakes SET deleted_at = now() WHERE project_id = %s",
        (project_id or org.project["id"],),
    )


def _archive(org, project_id=None):
    _execute(
        org.conn,
        "UPDATE projects SET archived_at = %s WHERE id = %s",
        (
            datetime(2026, 11, 13, 18, 57, 37, tzinfo=timezone.utc),
            project_id or org.project["id"],
        ),
    )


# ---------------------------------------------------------------------------
# intake_issue.create (v1)
# ---------------------------------------------------------------------------


def test_v1_intake_create_shape_defaults_and_audit(org):
    body = _create(
        org,
        "admin",
        "  created  ",
        priority="high",
        description={"from": "legacy-json"},
        description_html="<p>hello</p>",
    )
    assert set(body) == INTAKE_KEYS
    assert body["status"] == -2
    assert body["source"] == "IN_APP"
    assert body["inbox"] == body["intake"] == org.intake["id"]
    assert body["issue"] == body["issue_detail"]["id"]
    assert body["project"] == org.project["id"]
    assert body["workspace"] == org.workspace["id"]
    assert body["created_by"] == org.admin["id"]
    assert body["deleted_at"] is None
    assert body["duplicate_to"] is None
    assert body["snoozed_till"] is None
    assert body["extra"] == {}
    detail_body = body["issue_detail"]
    assert set(detail_body) == ISSUE_KEYS
    assert detail_body["name"] == "  created  "  # v1 create stores verbatim
    assert detail_body["priority"] == "high"
    assert detail_body["description_html"] == "<p>hello</p>"
    assert detail_body["description_json"] == {"from": "legacy-json"}
    assert detail_body["created_by"] == org.admin["id"]
    assert detail_body["state"]["name"] == "Triage"
    assert detail_body["state"]["group"] == "triage"
    assert detail_body["labels"] == []
    assert detail_body["assignees"] == []
    row = _issue_row(org, body["issue"])
    assert row["description_json"] == {"from": "legacy-json"}
    assert str(row["created_by_id"]) == org.admin["id"]
    bridge = _bridge_by_issue(org, body["issue"])
    assert bridge["status"] == -2
    assert str(bridge["intake_id"]) == org.intake["id"]
    assert str(bridge["created_by_id"]) == org.admin["id"]
    # Minimal create defaults.
    minimal = _create(org, "guest", "minimal")
    assert minimal["issue_detail"]["priority"] == "none"
    assert minimal["issue_detail"]["description_html"] == "<p></p>"
    assert minimal["issue_detail"]["description_json"] == {}
    assert minimal["created_by"] == org.guest["id"]
    assert minimal["issue_detail"]["created_by"] == org.guest["id"]


def test_v1_intake_create_coerces_name_and_ignores_extra_keys(org):
    # Python str() coercion for non-string truthy names.
    assert _create(org, "admin", 123)["issue_detail"]["name"] == "123"
    assert _create(org, "admin", 5.0)["issue_detail"]["name"] == "5.0"
    assert _create(org, "admin", True)["issue_detail"]["name"] == "True"
    # PB-1627: the v1 create path reads only name/priority/description and
    # drops every other issue key.
    body = _create(
        org,
        "admin",
        "ignored extras",
        state=RANDOM_MISSING,
        parent=RANDOM_MISSING,
        assigned_pod=RANDOM_MISSING,
        created_by=org.guest["id"],
        point=7,
        complexity_score=5,
        start_date="2026-01-01",
        assignees=[org.admin["id"]],
        labels=[RANDOM_MISSING],
        work_type="bogus",
    )
    detail_body = body["issue_detail"]
    assert detail_body["created_by"] == org.admin["id"]
    assert detail_body["point"] is None
    assert detail_body["complexity_score"] == 0
    assert detail_body["start_date"] is None
    assert detail_body["assignees"] == []
    assert detail_body["labels"] == []
    assert detail_body["assigned_pod"] is None
    assert detail_body["parent"] is None
    assert detail_body["work_type"] != "bogus"


def test_v1_intake_create_description_key_precedence_pb1626(org):
    # PB-1626: `description` (legacy markdown key) wins over description_json
    # when both are non-falsy.
    body = _create(
        org,
        "admin",
        "dual",
        description={"winner": "description"},
        description_json={"loser": "description_json"},
    )
    assert body["issue_detail"]["description_json"] == {"winner": "description"}
    # Falsy description falls through to description_json.
    body = _create(
        org,
        "admin",
        "fallback",
        description={},
        description_json={"from": "description_json"},
    )
    assert body["issue_detail"]["description_json"] == {"from": "description_json"}


def test_v1_intake_create_validation_precedence(org):
    # Non-object body and non-object issue -> 500 AttributeError. (JSON
    # null must be sent as a raw body: httpx treats `json=None` as no body.)
    for payload in ([], "x", 5):
        r = org.request("POST", base(org), "admin", json=payload)
        assert r.status_code == 500, (payload, r.text)
        assert r.json() == SERVER_ERROR
    r = org.request(
        "POST", base(org), "admin",
        content=b"null", headers={"Content-Type": "application/json"},
    )
    assert r.status_code == 500, r.text
    assert r.json() == SERVER_ERROR
    for value in ("x", [], None, 5):
        r = org.request("POST", base(org), "admin", json={"issue": value})
        assert r.status_code == 500, (value, r.text)
        assert r.json() == SERVER_ERROR
    # Falsy name -> 400 Name is required (before the intake lookup).
    for payload in (
        {},
        {"issue": {}},
        {"issue": {"name": ""}},
        {"issue": {"name": None}},
        {"issue": {"name": False}},
        {"issue": {"name": 0}},
        {"issue": {"name": []}},
        {"issue": {"name": {}}},
    ):
        r = org.request("POST", base(org), "admin", json=payload)
        assert r.status_code == 400, (payload, r.text)
        assert r.json() == NAME_REQUIRED, payload
    # PB-1668: priority allowlist is lowercase exact; explicit null 400s.
    for priority in ("HIGH", "bogus", None, 1, True):
        r = org.request(
            "POST", base(org), "admin",
            json={"issue": {"name": "x", "priority": priority}},
        )
        assert r.status_code == 400, (priority, r.text)
        assert r.json() == INVALID_PRIORITY, priority
    # Storable-field failures 500: over-long / NUL name, description_html.
    for name in ("x" * 256, "bad\x00name"):
        r = org.request("POST", base(org), "admin", json={"issue": {"name": name}})
        assert r.status_code == 500, (name, r.text)
        assert r.json() == SERVER_ERROR
    r = org.request(
        "POST", base(org), "admin",
        json={"issue": {"name": "x", "description_html": None}},
    )
    assert r.status_code == 400
    assert r.json() == PAYLOAD_INVALID
    for html in (5, True, [], {}, "bad\x00html"):
        r = org.request(
            "POST", base(org), "admin",
            json={"issue": {"name": "x", "description_html": html}},
        )
        assert r.status_code == 500, (html, r.text)
        assert r.json() == SERVER_ERROR


def test_v1_intake_create_intake_guard_paths(org):
    # Missing intake + intake_view false -> 400 IntakeDisabled, no issue.
    _delete_intake(org)
    _set_intake_view(org, False)
    before = _intake_count(org)
    r = org.request("POST", base(org), "admin", json={"issue": {"name": "off"}})
    assert r.status_code == 400
    assert r.json() == INTAKE_DISABLED
    assert _intake_count(org) == before
    # PB-1622: missing intake + intake_view true falls through the AND guard
    # and 500s AFTER the issue row persists (no bridge row).
    _set_intake_view(org, True)
    r = org.request("POST", base(org), "admin", json={"issue": {"name": "orphan"}})
    assert r.status_code == 500
    assert r.json() == SERVER_ERROR
    assert _intake_count(org) == before + 1
    orphan = _one(
        org.conn,
        "SELECT * FROM issues WHERE project_id = %s AND name = 'orphan'",
        (org.project["id"],),
    )
    assert orphan is not None
    assert _bridge_by_issue(org, str(orphan["id"])) is None


def test_v1_intake_create_permissions(org):
    for role in ("admin", "member", "guest"):
        assert _create(org, role, f"by {role}")["created_by"] == getattr(org, role)["id"]
    r = org.request("POST", base(org), None, json={"issue": {"name": "anon"}})
    assert r.status_code == 401
    assert r.json() == ANON
    r = org.request(
        "POST", base(org), None,
        headers={"X-Api-Key": "bad"}, json={"issue": {"name": "bad"}},
    )
    assert r.status_code == 403
    assert r.json() == INVALID_TOKEN
    r = org.request("POST", base(org), "outsider", json={"issue": {"name": "x"}})
    assert r.status_code == 403
    assert r.json() == FORBIDDEN
    ws_admin_user = _add_ws_admin_only(org)
    assert ws_admin_user["id"] != org.admin["id"]
    r = org.request("POST", base(org), "ws_admin_only", json={"issue": {"name": "x"}})
    assert r.status_code == 403
    assert r.json() == FORBIDDEN
    # Project 2 is admin-only: the member is not a project member there.
    r = org.request(
        "POST", base(org, org.project2["id"]), "member",
        json={"issue": {"name": "x"}},
    )
    assert r.status_code == 403
    assert r.json() == FORBIDDEN
    # Project identifier slug resolves as an alias for the UUID.
    r = org.request(
        "POST", base(org, org.project["identifier"]), "admin",
        json={"issue": {"name": "via slug"}},
    )
    assert r.status_code == 201, r.text[:400]
    r = org.request(
        "POST", base(org, "no-such-project"), "admin", json={"issue": {"name": "x"}}
    )
    assert r.status_code == 404
    assert r.json() == PROJECT_NOT_FOUND
    # Cross-workspace: other_admin's token on ws1, admin's token on ws2 slug.
    r = org.request("POST", base(org), "other_admin", json={"issue": {"name": "x"}})
    assert r.status_code == 403
    assert r.json() == FORBIDDEN
    r = org.request(
        "POST", base(org, org.project["id"], slug=org.workspace2["slug"]), "admin",
        json={"issue": {"name": "x"}},
    )
    assert r.status_code == 403
    assert r.json() == FORBIDDEN


# ---------------------------------------------------------------------------
# intake_issue.list (v1)
# ---------------------------------------------------------------------------


def test_v1_intake_list_shape_order_and_pagination(org):
    first = _create(org, "admin", "first")
    second = _create(org, "admin", "second")
    r = org.request("GET", base(org), "admin")
    assert r.status_code == 200
    body = r.json()
    assert set(body) == LIST_KEYS
    assert body["total_count"] == 2
    assert body["count"] == 2
    assert [row["id"] for row in body["results"]] == [second["id"], first["id"]]
    for row in body["results"]:
        assert set(row) == INTAKE_KEYS
        assert set(row["issue_detail"]) == ISSUE_KEYS
    page = org.request("GET", base(org), "admin", params={"per_page": "1"}).json()
    assert page["count"] == 1
    assert page["next_cursor"] == "1:1:0"
    assert page["next_page_results"] is True
    nxt = org.request(
        "GET", base(org), "admin",
        params={"per_page": "1", "cursor": page["next_cursor"]},
    ).json()
    assert [row["id"] for row in nxt["results"]] == [first["id"]]
    assert nxt["prev_page_results"] is True
    # Invalid pagination.
    for params, expected in (
        ({"per_page": "abc"}, {"detail": "Invalid per_page parameter."}),
        ({"per_page": "1001"}, {"detail": "Invalid per_page value. Cannot exceed 1000."}),
        ({"cursor": "bad"}, {"detail": "Invalid cursor parameter."}),
    ):
        r = org.request("GET", base(org), "admin", params=params)
        assert r.status_code == 400, (params, r.text)
        assert r.json() == expected
    # per_page=0 / negative -> 500 on v1 too.
    for per_page in ("0", "-1"):
        r = org.request("GET", base(org), "admin", params={"per_page": per_page})
        assert r.status_code == 500, (per_page, r.text)
        assert r.json() == SERVER_ERROR


def test_v1_intake_list_orders_by_bridge_created_at(org):
    # v1 orders by ``intake_issues.created_at`` DESC (web orders by
    # ``issues.created_at`` DESC). Cross the timestamps to pin the split.
    old_issue = _insert_issue(
        org, name="old issue", created_at="2026-01-01T00:00:00+00:00", seq=901
    )
    old_bridge = _insert_bridge(
        org, old_issue, created_at="2026-02-01T00:00:00+00:00"
    )
    new_issue = _insert_issue(
        org, name="new issue", created_at="2026-02-01T00:00:00+00:00", seq=902
    )
    new_bridge = _insert_bridge(
        org, new_issue, created_at="2026-01-01T00:00:00+00:00"
    )
    rows = org.request("GET", base(org), "admin").json()["results"]
    assert [row["id"] for row in rows] == [old_bridge, new_bridge]


def test_v1_intake_list_guest_sees_all_and_role_matrix(org):
    admin_item = _create(org, "admin", "admin item")
    guest_item = _create(org, "guest", "guest item")
    for role in ("admin", "member", "guest"):
        rows = org.request("GET", base(org), role).json()["results"]
        assert {row["id"] for row in rows} == {admin_item["id"], guest_item["id"]}, role
    r = org.request("GET", base(org), None)
    assert r.status_code == 401
    assert r.json() == ANON
    r = org.request(
        "GET", base(org), None, headers={"X-Api-Key": "bad"}
    )
    assert r.status_code == 403
    assert r.json() == INVALID_TOKEN
    for role in ("outsider", "other_admin"):
        r = org.request("GET", base(org), role)
        assert r.status_code == 403
        assert r.json() == FORBIDDEN
    _add_ws_admin_only(org)
    r = org.request("GET", base(org), "ws_admin_only")
    assert r.status_code == 403
    assert r.json() == FORBIDDEN
    r = org.request("GET", base(org, org.project2["id"]), "member")
    assert r.status_code == 403
    assert r.json() == FORBIDDEN
    r = org.request("GET", base(org, "no-such-project"), "admin")
    assert r.status_code == 404
    assert r.json() == PROJECT_NOT_FOUND


def test_v1_intake_list_missing_intake_or_disabled_is_empty(org):
    _create(org, "admin", "hidden")
    # Missing intake row with intake_view true -> empty 200.
    original_intake = org.intake
    _delete_intake(org)
    r = org.request("GET", base(org), "admin")
    assert r.status_code == 200
    assert r.json()["total_count"] == 0
    assert r.json()["results"] == []
    # Restore intake, flip the view flag false -> empty 200.
    seed_d21.create_intake(
        org.conn,
        workspace_id=org.workspace["id"],
        project_id=org.project["id"],
        created_by_id=org.admin["id"],
        name=original_intake["name"],
    )
    _set_intake_view(org, False)
    r = org.request("GET", base(org), "admin")
    assert r.status_code == 200
    assert r.json()["total_count"] == 0
    assert r.json()["results"] == []


def test_v1_intake_list_fields_expand_and_unknown_expand(org):
    created = _create(org, "admin", "shown")
    r = org.request("GET", base(org), "admin", params={"fields": "id,status"})
    assert r.json()["results"] == [{"id": created["id"], "status": -2}]
    r = org.request(
        "GET", base(org), "admin",
        params={"fields": "id,cycle,intake", "expand": "cycle,module,intake"},
    )
    row = r.json()["results"][0]
    # PB-1670: unknown/cycle/module keys are absent from the row and skipped
    # by expand; `intake` re-renders its id unchanged.
    assert set(row) == {"id", "intake"}
    assert row["intake"] == org.intake["id"]


# ---------------------------------------------------------------------------
# intake_issue.get (v1)
# ---------------------------------------------------------------------------


def test_v1_intake_retrieve_shape_fields_expand(org):
    created = _create(org, "admin", "fetch me", priority="low")
    r = org.request("GET", detail(org, created["issue"]), "admin")
    assert r.status_code == 200
    assert r.json() == created
    r = org.request(
        "GET", detail(org, created["issue"]), "admin",
        params={"fields": "id,status"},
    )
    assert r.json() == {"id": created["id"], "status": -2}
    r = org.request(
        "GET", detail(org, created["issue"]), "admin",
        params={"expand": "worked_by,cycle,intake"},
    )
    body = r.json()
    assert set(body) == INTAKE_KEYS - {"worked_by", "cycle"}
    assert body["intake"] == org.intake["id"]
    r = org.request(
        "GET", detail(org, created["issue"]), "admin",
        params={"expand": "issue"},
    )
    # `expand=issue` renders the cycle/IssueSerializer full shape, which
    # differs from the nested `issue_detail` expand shape.
    full = r.json()["issue"]
    assert {
        "id",
        "name",
        "state",
        "state_detail",
        "type_id",
        "assignees",
        "labels",
        "relations_summary",
        "has_open_blockers",
        "assigned_runner",
        "assigned_runner_detail",
        "dispatch_wait",
    } <= set(full)
    assert "description_json" not in full
    assert "description_stripped" not in full


def test_v1_intake_retrieve_permissions_and_missing(org):
    created = _create(org, "admin", "visible")
    for role in ("admin", "member", "guest"):
        assert (
            org.request("GET", detail(org, created["issue"]), role).status_code == 200
        ), role
    r = org.request("GET", detail(org, created["issue"]), None)
    assert r.status_code == 401
    assert r.json() == ANON
    r = org.request(
        "GET", detail(org, created["issue"]), None,
        headers={"X-Api-Key": "bad"},
    )
    assert r.status_code == 403
    assert r.json() == INVALID_TOKEN
    for role in ("outsider", "other_admin"):
        r = org.request("GET", detail(org, created["issue"]), role)
        assert r.status_code == 403
        assert r.json() == FORBIDDEN
    _add_ws_admin_only(org)
    r = org.request("GET", detail(org, created["issue"]), "ws_admin_only")
    assert r.status_code == 403
    assert r.json() == FORBIDDEN
    r = org.request(
        "GET", detail(org, created["issue"], org.project2["id"]), "member"
    )
    assert r.status_code == 403
    assert r.json() == FORBIDDEN
    # Missing issue id -> 404 model miss; garbage id -> resolver 404.
    r = org.request("GET", detail(org, MISSING_UUID), "admin")
    assert r.status_code == 404
    assert r.json() == RESOURCE_MISSING
    r = org.request("GET", detail(org, "not-a-uuid"), "admin")
    assert r.status_code == 404
    assert r.json() == PAGE_NOT_FOUND
    # Soft-deleted bridge -> 404.
    _execute(
        org.conn,
        "UPDATE intake_issues SET deleted_at = now() WHERE issue_id = %s",
        (created["issue"],),
    )
    r = org.request("GET", detail(org, created["issue"]), "admin")
    assert r.status_code == 404
    assert r.json() == RESOURCE_MISSING


def test_v1_intake_retrieve_intake_disabled_or_missing_404(org):
    created = _create(org, "admin", "hidden")
    _set_intake_view(org, False)
    r = org.request("GET", detail(org, created["issue"]), "admin")
    assert r.status_code == 404
    assert r.json() == RESOURCE_MISSING
    _set_intake_view(org, True)
    _delete_intake(org)
    r = org.request("GET", detail(org, created["issue"]), "admin")
    assert r.status_code == 404
    assert r.json() == RESOURCE_MISSING


def test_v1_intake_retrieve_snoozed_past_404(org):
    created = _create(org, "admin", "snoozed")
    _patch(org, created["issue"], {"snoozed_till": "2020-01-01T00:00:00Z"})
    r = org.request("GET", detail(org, created["issue"]), "admin")
    assert r.status_code == 404
    assert r.json() == RESOURCE_MISSING
    _patch(org, created["issue"], {"snoozed_till": "2030-01-01T00:00:00Z"})
    r = org.request("GET", detail(org, created["issue"]), "admin")
    assert r.status_code == 200


# ---------------------------------------------------------------------------
# intake_issue.update (v1)
# ---------------------------------------------------------------------------


def test_v1_intake_update_issue_fields_admin(org):
    created = _create(org, "admin", "before")
    issue_id = created["issue"]
    r = _patch(
        org,
        issue_id,
        {
            "issue": {
                "name": " after ",
                "priority": "urgent",
                "description_html": "<p>updated</p>",
                "point": 3,
                "complexity_score": 7,
                "start_date": "2026-01-01",
                "target_date": "2026-01-05",
                "sort_order": 42.5,
                "is_draft": True,
                "external_source": "ext",
                "external_id": "id-1",
                "work_type": "general",
                "git_work_branch": "feature/x-1",
                "created_via": "api",
                "agent_executor": "managed_runner",
            },
            "status": 0,
            "source": "WEB",
            "source_email": "user@example.com",
            "snoozed_till": "2030-01-01T00:00:00Z",
        },
    )
    body = r.json()
    assert set(body) == INTAKE_KEYS
    assert body["status"] == 0
    assert body["source"] == "WEB"
    assert body["source_email"] == "user@example.com"
    assert body["snoozed_till"] == "2030-01-01T00:00:00Z"
    assert body["updated_by"] == org.admin["id"]
    detail_body = body["issue_detail"]
    assert detail_body["name"] == "after"
    assert detail_body["priority"] == "urgent"
    assert detail_body["description_html"] == "<p>updated</p>"
    assert detail_body["point"] == 3
    assert detail_body["complexity_score"] == 7
    assert detail_body["start_date"] == "2026-01-01"
    assert detail_body["target_date"] == "2026-01-05"
    assert detail_body["sort_order"] == 42.5
    assert detail_body["is_draft"] is True
    assert detail_body["work_type"] == "general"
    assert detail_body["git_work_branch"] == "feature/x-1"
    # v1 validates and stores managed_runner verbatim; web normalizes it.
    assert detail_body["agent_executor"] == "managed_runner"
    bridge = _bridge_by_issue(org, issue_id)
    assert bridge["status"] == 0
    assert bridge["source"] == "WEB"
    assert bridge["source_email"] == "user@example.com"
    assert str(bridge["updated_by_id"]) == org.admin["id"]


def test_v1_intake_update_member_author_fields_and_intake_drop(org):
    created = _create(org, "member", "member item")
    issue_id = created["issue"]
    # Member author: issue-half writes, intake-half silently dropped 200.
    body = _patch(
        org,
        issue_id,
        {"issue": {"name": "member edit"}, "status": 0, "source": "IGNORED"},
        "member",
    ).json()
    assert body["issue_detail"]["name"] == "member edit"
    assert body["status"] == -2
    assert body["source"] == "IN_APP"
    # Member non-author: still allowed on v1 (web decorator 403s).
    other = _create(org, "admin", "admin item")
    body = _patch(
        org, other["issue"], {"issue": {"name": "member non-author"}}, "member"
    ).json()
    assert body["issue_detail"]["name"] == "member non-author"
    # Body-less patch is a no-op 200.
    body = _patch(org, issue_id, {}, "member").json()
    assert body["issue_detail"]["name"] == "member edit"


def test_v1_intake_update_guest_gate_and_narrowing(org):
    target = _create(org, "admin", "guest target")
    r = org.request(
        "PATCH", detail(org, target["issue"]), "guest",
        json={"issue": {"name": "hijack"}},
    )
    assert r.status_code == 400
    assert r.json() == EDIT_DENIED
    # Guest author is narrowed to name/description_html/description_json.
    own = _create(org, "guest", "guest draft")
    body = _patch(
        org,
        own["issue"],
        {
            "issue": {
                "name": "guest final",
                "priority": "urgent",
                "description_html": "<p>guest</p>",
                "created_by": org.admin["id"],
                "point": 9,
            },
            "status": 0,
            "source": "IGNORED",
        },
        "guest",
    ).json()
    assert body["issue_detail"]["name"] == "guest final"
    assert body["issue_detail"]["description_html"] == "<p>guest</p>"
    assert body["issue_detail"]["priority"] == "none"
    assert body["issue_detail"]["point"] is None
    assert body["issue_detail"]["created_by"] == org.guest["id"]
    assert body["status"] == -2
    assert body["source"] == "IN_APP"
    # Guest non-dict issue body crashes on `.get` -> 500.
    r = org.request(
        "PATCH", detail(org, own["issue"]), "guest", json={"issue": "x"}
    )
    assert r.status_code == 500
    assert r.json() == SERVER_ERROR


def test_v1_intake_update_created_by_is_writable(org):
    created = _create(org, "member", "owned")
    issue_id = created["issue"]
    # Member author can hand ownership to the guest.
    body = _patch(
        org, issue_id, {"issue": {"created_by": org.guest["id"]}}, "member"
    ).json()
    assert body["issue_detail"]["created_by"] == org.guest["id"]
    assert str(_issue_row(org, issue_id)["created_by_id"]) == org.guest["id"]
    # Member no longer passes the delete guard; the new creator guest does.
    r = org.request("DELETE", detail(org, issue_id), "member")
    assert r.status_code == 403
    assert r.json() == DELETE_DENIED
    r = org.request("DELETE", detail(org, issue_id), "guest")
    assert r.status_code == 204
    assert _issue_row(org, issue_id)["deleted_at"] is not None
    # Clearing created_by null 200s.
    other = _create(org, "member", "clear owner")
    body = _patch(
        org, other["issue"], {"issue": {"created_by": None}}, "member"
    ).json()
    assert body["issue_detail"]["created_by"] is None
    assert _issue_row(org, other["issue"])["created_by_id"] is None


def test_v1_intake_update_active_run_pod_guard_and_assigned_pod_id_ignored(org):
    pod1 = _add_pod(org, name="Pod 1")
    pod2 = _add_pod(org, name="Pod 2")
    created = _create(org, "member", "run item")
    issue_id = created["issue"]
    # assigned_pod_id is not a v1 serializer field: ignored 200.
    body = _patch(
        org,
        issue_id,
        {"issue": {"assigned_pod_id": RANDOM_MISSING, "assigned_pod": pod1}},
        "member",
    ).json()
    assert body["issue_detail"]["assigned_pod"] == pod1
    _add_run(org, issue_id, pod1, created_by="member")
    # Changing pod while a run is active -> 400; clearing null also counts.
    for value in (pod2, None):
        r = org.request(
            "PATCH", detail(org, issue_id), "member",
            json={"issue": {"assigned_pod": value}},
        )
        assert r.status_code == 400, (value, r.text)
        assert r.json() == {"assigned_pod": [POD_GUARD]}
    # Sending the same pod is not a change and passes.
    body = _patch(
        org, issue_id, {"issue": {"assigned_pod": pod1}}, "member"
    ).json()
    assert body["issue_detail"]["assigned_pod"] == pod1


def test_v1_intake_update_pod_validation(org):
    created = _create(org, "admin", "pod checks")
    issue_id = created["issue"]
    other_pod = _add_pod(org, project_id=org.project2["id"], name="Other project pod")
    r = org.request(
        "PATCH", detail(org, issue_id), "admin",
        json={"issue": {"assigned_pod": other_pod}},
    )
    assert r.status_code == 400
    assert r.json() == {"assigned_pod": ["pod is in a different project"]}
    deleted_pod = _add_pod(org, name="Deleted pod")
    _execute(org.conn, "UPDATE pod SET deleted_at = now() WHERE id = %s", (deleted_pod,))
    r = org.request(
        "PATCH", detail(org, issue_id), "admin",
        json={"issue": {"assigned_pod": deleted_pod}},
    )
    assert r.status_code == 400
    assert r.json() == {
        "assigned_pod": [f'Invalid pk "{deleted_pod}" - object does not exist.']
    }


def test_v1_intake_update_empty_context_fields(org):
    created = _create(org, "admin", "empty ctx")
    issue_id = created["issue"]
    # assignees/labels validate against the empty context and narrow to [].
    body = _patch(
        org,
        issue_id,
        {"issue": {"assignees": [org.admin["id"]], "labels": [_add_label(org)]}},
        "admin",
    ).json()
    assert body["issue_detail"]["assignees"] == []
    assert body["issue_detail"]["labels"] == []
    # Non-null state / parent / estimate_point pass field-level checks only
    # when the row exists, then fail the empty-context object check.
    backlog = _add_state(org, name="Backlog", group="backlog", default=True)
    r = org.request(
        "PATCH", detail(org, issue_id), "admin",
        json={"issue": {"state": backlog["id"]}},
    )
    assert r.status_code == 400
    assert r.json() == {
        "non_field_errors": ["State is not valid please pass a valid state_id"]
    }
    parent_issue = _create(org, "admin", "parent issue")
    _patch(org, parent_issue["issue"], {"status": 1})
    r = org.request(
        "PATCH", detail(org, issue_id), "admin",
        json={"issue": {"parent": parent_issue["issue"]}},
    )
    assert r.status_code == 400
    assert r.json() == {
        "non_field_errors": ["Parent is not valid issue_id please pass a valid issue_id"]
    }
    point = _add_estimate(org)
    r = org.request(
        "PATCH", detail(org, issue_id), "admin",
        json={"issue": {"estimate_point": point}},
    )
    assert r.status_code == 400
    assert r.json() == {
        "non_field_errors": [
            "Estimate point is not valid please pass a valid estimate_point_id"
        ]
    }
    # Nulls clear instead of entering the empty-context check.
    body = _patch(
        org,
        issue_id,
        {"issue": {"state": None, "parent": None, "estimate_point": None}},
        "admin",
    ).json()
    # Clearing `state` falls through to Issue.save's default-state fill.
    assert body["issue_detail"]["state"]["id"] == backlog["id"]
    assert body["issue_detail"]["parent"] is None
    assert body["issue_detail"]["estimate_point"] is None


def test_v1_intake_update_accept_transition_and_pb1667(org):
    # No default state -> 400 and the issue-half write is not saved.
    created = _create(org, "admin", "stuck")
    r = org.request(
        "PATCH", detail(org, created["issue"]), "admin",
        json={"issue": {"name": "should not save"}, "status": 1},
    )
    assert r.status_code == 400
    assert r.json() == {
        "status": ["Cannot accept intake issue: No default state found for the project"]
    }
    assert _issue_row(org, created["issue"])["name"] == "stuck"
    default = _add_state(org, name="Backlog", group="backlog", default=True)
    # PB-1667: accepting rewrites the pre-save companion row (transition),
    # clobbering the issue-half write from the same request.
    body = _patch(
        org,
        created["issue"],
        {"issue": {"name": "clobbered"}, "status": 1},
        "admin",
    ).json()
    assert body["status"] == 1
    assert body["issue_detail"]["name"] == "stuck"
    assert body["issue_detail"]["state"]["id"] == default["id"]
    row = _issue_row(org, created["issue"])
    assert row["name"] == "stuck"
    assert str(row["state_id"]) == default["id"]


def test_v1_intake_update_non_dict_issue_body(org):
    created = _create(org, "admin", "dict check")
    for value, kind in ((5, "int"), ("x", "str"), ([1], "list"), (True, "bool")):
        r = org.request(
            "PATCH", detail(org, created["issue"]), "admin",
            json={"issue": value},
        )
        assert r.status_code == 400, (value, r.text)
        assert r.json() == {
            "non_field_errors": [
                f"Invalid data. Expected a dictionary, but got {kind}."
            ]
        }
    # Non-falsy (non-empty) object is required to enter the issue branch;
    # a falsy value skips it.
    for value in ({}, [], "", None, False, 0):
        r = org.request(
            "PATCH", detail(org, created["issue"]), "admin",
            json={"issue": value},
        )
        assert r.status_code == 200, (value, r.text)
    # Top-level non-object body -> 500 after the preamble.
    for payload in ([], "x"):
        r = org.request("PATCH", detail(org, created["issue"]), "admin", json=payload)
        assert r.status_code == 500, (payload, r.text)
        assert r.json() == SERVER_ERROR
    r = org.request(
        "PATCH", detail(org, created["issue"]), "admin",
        content=b"null", headers={"Content-Type": "application/json"},
    )
    assert r.status_code == 500, r.text
    assert r.json() == SERVER_ERROR


def test_v1_intake_update_field_validation_matrix(org):
    created = _create(org, "admin", "valid")
    issue_id = created["issue"]
    triage_state = str(_issue_row(org, issue_id)["state_id"])
    triage_issue = _create(org, "admin", "triage parent")["issue"]
    backlog = _add_state(org, name="Backlog", group="backlog", default=True)
    live_parent = _create(org, "admin", "live parent")["issue"]
    _patch(org, live_parent, {"status": 1})
    cases = [
        ({"issue": {"name": None}}, {"name": [NULL_MSG]}),
        ({"issue": {"name": ""}}, {"name": [BLANK_MSG]}),
        ({"issue": {"name": "x" * 256}}, {"name": ["Ensure this field has no more than 255 characters."]}),
        ({"issue": {"name": []}}, {"name": [NOT_STR]}),
        ({"issue": {"name": "bad\x00name"}}, {"name": ["Null characters are not allowed."]}),
        ({"issue": {"description_html": None}}, {"description_html": [NULL_MSG]}),
        ({"issue": {"description_html": []}}, {"description_html": [NOT_STR]}),
        ({"issue": {"priority": "bogus"}}, {"priority": ['"bogus" is not a valid choice.']}),
        ({"issue": {"priority": None}}, {"priority": [NULL_MSG]}),
        ({"issue": {"complexity_score": 11}}, {"complexity_score": ["Ensure this value is less than or equal to 10."]}),
        ({"issue": {"complexity_score": -1}}, {"complexity_score": ["Ensure this value is greater than or equal to 0."]}),
        ({"issue": {"complexity_score": "x"}}, {"complexity_score": ["A valid integer is required."]}),
        ({"issue": {"complexity_score": None}}, {"complexity_score": [NULL_MSG]}),
        ({"issue": {"start_date": "bad"}}, {"start_date": [DATE_MSG]}),
        ({"issue": {"target_date": "bad"}}, {"target_date": [DATE_MSG]}),
        ({"issue": {"start_date": "2026-05-02", "target_date": "2026-05-01"}},
         {"non_field_errors": ["Start date cannot exceed target date"]}),
        ({"issue": {"point": 13}}, {"point": ["Ensure this value is less than or equal to 12."]}),
        ({"issue": {"point": -1}}, {"point": ["Ensure this value is greater than or equal to 0."]}),
        ({"issue": {"point": "x"}}, {"point": ["A valid integer is required."]}),
        ({"issue": {"sequence_id": 2147483648}}, SERVER_ERROR),
        ({"issue": {"sequence_id": -2147483649}}, SERVER_ERROR),
        ({"issue": {"sequence_id": "x"}}, {"sequence_id": ["A valid integer is required."]}),
        ({"issue": {"sequence_id": None}}, {"sequence_id": [NULL_MSG]}),
        ({"issue": {"sort_order": "x"}}, {"sort_order": ["A valid number is required."]}),
        ({"issue": {"sort_order": None}}, {"sort_order": [NULL_MSG]}),
        ({"issue": {"completed_at": "bad"}}, {"completed_at": [DATETIME_MSG]}),
        ({"issue": {"archived_at": "bad"}}, {"archived_at": [DATE_MSG]}),
        ({"issue": {"is_draft": "maybe"}}, {"is_draft": ["Must be a valid boolean."]}),
        ({"issue": {"is_draft": None}}, {"is_draft": [NULL_MSG]}),
        ({"issue": {"external_source": "x" * 256}}, {"external_source": ["Ensure this field has no more than 255 characters."]}),
        ({"issue": {"external_id": "x" * 256}}, {"external_id": ["Ensure this field has no more than 255 characters."]}),
        ({"issue": {"git_work_branch": "bad branch!"}}, {"git_work_branch": ["Branch name may contain only letters, numbers, and . _ / -"]}),
        ({"issue": {"git_work_branch": "x" * 129}}, {"git_work_branch": ["Ensure this field has no more than 128 characters."]}),
        ({"issue": {"created_via": "x" * 33}}, {"created_via": ["Ensure this field has no more than 32 characters."]}),
        ({"issue": {"agent_executor": "bogus"}}, {"agent_executor": ['"bogus" is not a valid choice.']}),
        ({"issue": {"work_type": "x" * 33}}, {"work_type": ["Ensure this field has no more than 32 characters."]}),
        ({"issue": {"work_type": "bogus"}}, {"work_type": [UNKNOWN_WORK_TYPE]}),
        ({"issue": {"created_by": "not-a-uuid"}}, {"created_by": [UUID_MSG]}),
        ({"issue": {"created_by": RANDOM_MISSING}}, {"created_by": [f'Invalid pk "{RANDOM_MISSING}" - object does not exist.']}),
        ({"issue": {"parent": "not-a-uuid"}}, {"parent": [UUID_MSG]}),
        ({"issue": {"parent": triage_issue}}, {"parent": [f'Invalid pk "{triage_issue}" - object does not exist.']}),
        ({"issue": {"state": "not-a-uuid"}}, {"state": [UUID_MSG]}),
        ({"issue": {"state": triage_state}}, {"state": [f'Invalid pk "{triage_state}" - object does not exist.']}),
        ({"issue": {"estimate_point": "not-a-uuid"}}, {"estimate_point": [UUID_MSG]}),
        ({"issue": {"estimate_point": RANDOM_MISSING}}, {"estimate_point": [f'Invalid pk "{RANDOM_MISSING}" - object does not exist.']}),
        ({"issue": {"type_id": "not-a-uuid"}}, {"type_id": [UUID_MSG]}),
        ({"issue": {"type_id": RANDOM_MISSING}}, {"type_id": [f'Invalid pk "{RANDOM_MISSING}" - object does not exist.']}),
        ({"issue": {"type": "not-a-uuid"}}, {"type": [UUID_MSG]}),
        ({"issue": {"assigned_pod": "not-a-uuid"}}, {"assigned_pod": [UUID_MSG]}),
        ({"issue": {"assigned_pod": RANDOM_MISSING}}, {"assigned_pod": [f'Invalid pk "{RANDOM_MISSING}" - object does not exist.']}),
        ({"issue": {"assignees": None}}, {"assignees": [NULL_MSG]}),
        ({"issue": {"assignees": "x"}}, {"assignees": ['Expected a list of items but got type "str".']}),
        ({"issue": {"assignees": ["not-a-uuid"]}}, {"assignees": {"0": [UUID_MSG]}}),
        ({"issue": {"labels": [RANDOM_MISSING]}}, {"labels": {"0": [f'Invalid pk "{RANDOM_MISSING}" - object does not exist.']}}),
        ({"issue": {"deleted_at": "bad"}}, {"deleted_at": [DATETIME_MSG]}),
        ({"status": None}, {"status": [NULL_MSG]}),
        ({"status": 7}, {"status": ['"7" is not a valid choice.']}),
        ({"status": "abc"}, {"status": ['"abc" is not a valid choice.']}),
        ({"status": True}, {"status": ['"True" is not a valid choice.']}),
        ({"snoozed_till": "bad"}, {"snoozed_till": [DATETIME_MSG]}),
        ({"duplicate_to": "not-a-uuid"}, {"duplicate_to": [UUID_MSG]}),
        ({"duplicate_to": triage_issue}, {"duplicate_to": [f'Invalid pk "{triage_issue}" - object does not exist.']}),
        ({"source": "x" * 256}, {"source": ["Ensure this field has no more than 255 characters."]}),
        ({"source_email": []}, {"source_email": [NOT_STR]}),
    ]
    for payload, expected in cases:
        r = org.request("PATCH", detail(org, issue_id), "admin", json=payload)
        if expected == SERVER_ERROR:
            assert r.status_code == 500, (payload, r.text[:400])
            assert r.json() == SERVER_ERROR
            continue
        assert r.status_code == 400, (payload, r.status_code, r.text[:400])
        assert r.json() == expected, (payload, r.json())
    # A non-triage state and a live non-triage issue pass field-level checks
    # only to fail the empty-context object validation (covered above with
    # backlog/live_parent); assert those rows are still usable for clears.
    assert backlog["id"] and live_parent


def test_v1_intake_update_clears_and_duplicate_to(org):
    created = _create(
        org,
        "admin",
        "clears",
        priority="high",
        start_date="2026-01-01",
        point=2,
        external_source="ext",
    )
    issue_id = created["issue"]
    default = _add_state(org, name="Backlog", group="backlog", default=True)
    other = _create(org, "admin", "dupe target")
    _patch(org, other["issue"], {"status": 1})
    body = _patch(
        org,
        issue_id,
        {
            "issue": {
                "start_date": None,
                "point": None,
                "external_source": None,
                "external_id": None,
                "completed_at": None,
                "archived_at": None,
            },
            "duplicate_to": other["issue"],
            "snoozed_till": None,
            "source": None,
            "source_email": None,
        },
    ).json()
    assert body["duplicate_to"] == other["issue"]
    assert body["issue_detail"]["start_date"] is None
    assert body["issue_detail"]["point"] is None
    assert body["issue_detail"]["external_source"] is None
    assert body["source"] is None
    assert body["source_email"] is None
    assert body["snoozed_till"] is None
    cleared = _patch(org, issue_id, {"duplicate_to": None}).json()
    assert cleared["duplicate_to"] is None
    # duplicate_to target must be a live non-triage issue in a non-archived
    # project.
    r = org.request(
        "PATCH", detail(org, issue_id), "admin",
        json={"duplicate_to": default["id"]},
    )
    assert r.status_code == 400
    assert r.json() == {
        "duplicate_to": [f'Invalid pk "{default["id"]}" - object does not exist.']
    }


def test_v1_intake_update_missing_intake_paths(org):
    created = _create(org, "admin", "to lose")
    issue_id = created["issue"]
    _delete_intake(org)
    # Missing intake + intake_view true -> 500 before the row lookup.
    r = org.request(
        "PATCH", detail(org, issue_id), "admin", json={"status": 0}
    )
    assert r.status_code == 500
    assert r.json() == SERVER_ERROR
    # Missing intake + intake_view false -> 400 IntakeDisabled.
    _set_intake_view(org, False)
    r = org.request(
        "PATCH", detail(org, issue_id), "admin", json={"status": 0}
    )
    assert r.status_code == 400
    assert r.json() == INTAKE_DISABLED


def test_v1_intake_update_missing_issue_404(org):
    r = org.request(
        "PATCH", detail(org, MISSING_UUID), "admin", json={"status": 0}
    )
    assert r.status_code == 404
    assert r.json() == RESOURCE_MISSING
    r = org.request("PATCH", detail(org, "not-a-uuid"), "admin", json={"status": 0})
    assert r.status_code == 404
    assert r.json() == PAGE_NOT_FOUND


# ---------------------------------------------------------------------------
# intake_issue.delete (v1)
# ---------------------------------------------------------------------------


@pytest.mark.parametrize(
    "status,expect_cascade",
    [(-2, True), (-1, True), (0, True), (2, True), (1, False)],
)
def test_v1_intake_destroy_cascade_statuses(org, status, expect_cascade):
    created = _create(org, "admin", f"status {status}")
    issue_id = created["issue"]
    if expect_cascade and status != -2:
        # Seed the status directly; status 1 is also reached via the API in
        # the dedicated accept test, but here all rows start at -2.
        _execute(
            org.conn,
            "UPDATE intake_issues SET status = %s WHERE issue_id = %s",
            (status, issue_id),
        )
    if status == 1:
        default = _add_state(org, name="Backlog", group="backlog", default=True)
        _patch(org, issue_id, {"status": 1})
        # Accepting moves the issue out of triage into default state.
        assert _issue_row(org, issue_id)["state_id"] is not None
        assert str(_issue_row(org, issue_id)["state_id"]) == default["id"]
    r = org.request("DELETE", detail(org, issue_id), "admin")
    assert r.status_code == 204
    assert r.text == ""
    issue_row = _issue_row(org, issue_id)
    bridge = _bridge_by_issue(org, issue_id)
    if expect_cascade:
        assert issue_row["deleted_at"] is not None
    else:
        assert issue_row["deleted_at"] is None
    assert bridge["deleted_at"] is not None


def test_v1_intake_destroy_permission_matrix_and_bug3(org):
    # Pending item: creator or project admin only.
    created = _create(org, "admin", "admin owned")
    for role, expected, body in (
        ("member", 403, DELETE_DENIED),
        ("guest", 403, DELETE_DENIED),
        ("outsider", 403, FORBIDDEN),
        ("other_admin", 403, FORBIDDEN),
    ):
        r = org.request("DELETE", detail(org, created["issue"]), role)
        assert r.status_code == expected, (role, r.text)
        assert r.json() == body
    _add_ws_admin_only(org)
    r = org.request("DELETE", detail(org, created["issue"]), "ws_admin_only")
    assert r.status_code == 403
    assert r.json() == FORBIDDEN
    r = org.request("DELETE", detail(org, created["issue"]), None)
    assert r.status_code == 401
    assert r.json() == ANON
    r = org.request(
        "DELETE", detail(org, created["issue"]), None,
        headers={"X-Api-Key": "bad"},
    )
    assert r.status_code == 403
    assert r.json() == INVALID_TOKEN
    r = org.request("DELETE", detail(org, created["issue"]), "admin")
    assert r.status_code == 204
    # Member creator and guest creator may delete their own pending items.
    for role in ("member", "guest"):
        own = _create(org, role, f"{role} owned")
        r = org.request("DELETE", detail(org, own["issue"]), role)
        assert r.status_code == 204, (role, r.text)
    # BUG-3: an accepted (status 1) item skips the guard and the issue fetch
    # entirely, so a non-admin, non-creator member or guest can delete it and
    # the underlying issue stays live.
    _add_state(org, name="Backlog", group="backlog", default=True)
    accepted = _create(org, "admin", "accepted")
    _patch(org, accepted["issue"], {"status": 1})
    for role in ("member", "guest"):
        # Fresh accepted item per role because the first delete succeeds.
        item = accepted if role == "member" else _create(org, "admin", "accepted2")
        if role == "guest":
            _patch(org, item["issue"], {"status": 1})
        r = org.request("DELETE", detail(org, item["issue"]), role)
        assert r.status_code == 204, (role, r.text)
        assert _issue_row(org, item["issue"])["deleted_at"] is None
        assert _bridge_by_issue(org, item["issue"])["deleted_at"] is not None
    # Missing bridge row -> 404; missing intake + view true -> 500; missing
    # intake + view false -> 400 IntakeDisabled.
    r = org.request("DELETE", detail(org, MISSING_UUID), "admin")
    assert r.status_code == 404
    assert r.json() == RESOURCE_MISSING
    dangling = _create(org, "admin", "lost intake")
    _delete_intake(org)
    r = org.request("DELETE", detail(org, dangling["issue"]), "admin")
    assert r.status_code == 500
    assert r.json() == SERVER_ERROR
    _set_intake_view(org, False)
    r = org.request("DELETE", detail(org, dangling["issue"]), "admin")
    assert r.status_code == 400
    assert r.json() == INTAKE_DISABLED


def test_v1_intake_destroy_soft_deleted_issue_pb0143(org):
    # PB-0143: the cascade fetches the scoped live issue; a soft-deleted
    # issue reads as missing and the request 500s with the bridge untouched.
    created = _create(org, "admin", "dangling issue")
    issue_id = created["issue"]
    _execute(org.conn, "UPDATE issues SET deleted_at = now() WHERE id = %s", (issue_id,))
    r = org.request("DELETE", detail(org, issue_id), "admin")
    assert r.status_code == 500
    assert r.json() == SERVER_ERROR
    assert _bridge_by_issue(org, issue_id)["deleted_at"] is None


def test_v1_intake_destroy_garbage_and_non_canonical_ids(org):
    r = org.request("DELETE", detail(org, "not-a-uuid"), "admin")
    assert r.status_code == 404
    assert r.json() == PAGE_NOT_FOUND
    seen = _create(org, "admin", "seen")
    r = org.request("DELETE", detail(org, seen["issue"]), "outsider")
    assert r.status_code == 403
    assert r.json() == FORBIDDEN
    r = org.request("DELETE", detail(org, MISSING_UUID), None)
    assert r.status_code == 401
    assert r.json() == ANON


# ---------------------------------------------------------------------------
# Tenant isolation and archived project (v1)
# ---------------------------------------------------------------------------


def test_v1_intake_tenant_isolation(org):
    own = _create(org, "admin", "ws1 item")
    # ws2 admin's token on ws1 routes is a gate 403 on every action.
    for method, path, kw in (
        ("GET", base(org), {}),
        ("POST", base(org), {"json": {"issue": {"name": "x"}}}),
        ("GET", detail(org, own["issue"]), {}),
        ("PATCH", detail(org, own["issue"]), {"json": {"status": 0}}),
        ("DELETE", detail(org, own["issue"]), {}),
    ):
        r = org.request(method, path, "other_admin", **kw)
        assert r.status_code == 403, (method, path, r.text)
        assert r.json() == FORBIDDEN
    # ws1 admin cannot reach ws2 routes or use ws2 project id under ws1 slug.
    for method, path, kw in (
        ("GET", base(org, org.project["id"], slug=org.workspace2["slug"]), {}),
        ("GET", detail(org, own["issue"], slug=org.workspace2["slug"]), {}),
    ):
        r = org.request(method, path, "admin", **kw)
        assert r.status_code == 403, (method, path, r.text)
        assert r.json() == FORBIDDEN
    # ws1 admin using a ws2 project UUID under the ws1 slug: gate 403.
    r = org.request("GET", base(org, MISSING_UUID), "admin")
    assert r.status_code == 403
    assert r.json() == FORBIDDEN
    # Member is not a member of project2.
    r = org.request("GET", base(org, org.project2["id"]), "member")
    assert r.status_code == 403
    assert r.json() == FORBIDDEN
    # Guest sees every row in the project (no guest scoping on v1).
    guest_item = _create(org, "guest", "guest ws1")
    rows = org.request("GET", base(org), "guest").json()["results"]
    assert {row["id"] for row in rows} == {own["id"], guest_item["id"]}


def test_v1_intake_archived_project_actions_proceed(org):
    created = _create(org, "admin", "before archive")
    _archive(org)
    # v1 has no archived-project gate on intake actions.
    r = org.request("GET", base(org), "admin")
    assert r.status_code == 200
    r = org.request("GET", detail(org, created["issue"]), "admin")
    assert r.status_code == 200
    r = org.request(
        "POST", base(org), "admin", json={"issue": {"name": "after archive"}}
    )
    assert r.status_code == 201, r.text[:400]
    r = _patch(org, created["issue"], {"issue": {"name": "patched"}, "status": 0})
    assert r.json()["issue_detail"]["name"] == "patched"
    r = org.request("DELETE", detail(org, created["issue"]), "admin")
    assert r.status_code == 204
    assert _issue_row(org, created["issue"])["deleted_at"] is not None


# ---------------------------------------------------------------------------
# Read probes (v1)
# ---------------------------------------------------------------------------


def test_v1_intake_read_probes(org):
    first = _create(org, "admin", "probe one")
    _create(org, "admin", "probe two")
    stats = _StatsDb(org.conn)
    if not dbstats.available(stats):
        pytest.skip("pg_stat_statements not available on this database")
    headers = {"X-Api-Key": org.tokens["admin"]}
    with org.client() as client:
        _, count, median, samples = _measure(client, base(org), stats, headers)
        print(
            f"PILOT_MEASURE v1_intake_list queries={count} "
            f"median_ms={median:.1f} samples={samples}"
        )
        assert count > 0 and count <= 100
        assert median <= 5000
        _, count, median, samples = _measure(
            client, detail(org, first["issue"]), stats, headers
        )
        print(
            f"PILOT_MEASURE v1_intake_get queries={count} "
            f"median_ms={median:.1f} samples={samples}"
        )
        assert count > 0 and count <= 100
        assert median <= 5000

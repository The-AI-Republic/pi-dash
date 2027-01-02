"""I-09 coverage: pin web ``relation.add`` / ``relation.remove`` /
``relation.list``, ``pr_link.attach`` / ``pr_link.detach`` /
``pr_link.list`` and ``code_review_link.create`` / ``code_review_link.delete``
/ ``code_review_link.list`` before they move onto shared operations.

Every case pins today's response, permission outcome, validation rule,
guard and open PB row. The read probes print ``PILOT_MEASURE`` lines and
assert only generous ceilings so the case stays green once the operation
removes statements.
"""

import time
import uuid

import httpx
import pytest
from psycopg.rows import dict_row

from _harness import dbstats
from _harness.auth import authed_client, forge_session_key, get_secret_key

from .conftest import NOW, USER_COLUMNS, _user_row
from .test_relations_links import BUCKETS, REL_ROW_KEYS

pytestmark = pytest.mark.contract

VIEWSET_FORBIDDEN = {"detail": "You do not have permission to perform this action."}
NOT_FOUND = {"error": "The required object does not exist."}
WORK_ITEM_NOT_FOUND = {"error": "Work item not found."}
ANON = {"detail": "Authentication credentials were not provided."}
SERVER_ERROR = {"error": "Something went wrong please try again later"}
ARCHIVED_AT = "2026-11-13T18:57:37+00:00"

CREATE_RELATION_KEYS = {
    "id", "project_id", "sequence_id", "relation_type", "name", "state_id",
    "priority", "created_by", "created_at", "updated_at", "updated_by",
}
CREATE_RELATION_REQUIRED = CREATE_RELATION_KEYS - {"state_id"}

PR_ROW_KEYS = {
    "id", "issue", "repo_owner", "repo_name", "pr_number", "url", "title",
    "state", "merged", "draft", "pr_updated_at", "created_at", "updated_at",
    "created_by", "created_by_detail",
}
REVIEW_ROW_KEYS = {
    "id", "issue", "provider", "host_url", "namespace", "repo_name",
    "repo_external_id", "external_id", "external_iid", "url", "title",
    "state", "merged", "draft", "remote_updated_at", "metadata",
    "created_at", "updated_at", "created_by", "created_by_detail",
}
USER_LITE_KEYS = {
    "id", "first_name", "last_name", "avatar", "avatar_url", "is_bot",
    "display_name",
}


def _base(ws, pid):
    return f"/api/workspaces/{ws}/projects/{pid}"


def _issue_url(ws, pid, iid):
    return f"{_base(ws, pid)}/issues/{iid}/"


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


@pytest.fixture()
def i09_world(seed, db_conn, base_url):
    """Extra actors: workspace admin with a guest project role (read yes,
    write no) and a workspace member with no project membership."""
    ids = {"wsadmin": str(uuid.uuid4()), "nonmember": str(uuid.uuid4())}
    secret = get_secret_key()
    with db_conn.cursor() as cur:
        for key, name in (
            ("wsadmin", "is_i09_wsadmin"),
            ("nonmember", "is_i09_nonmember"),
        ):
            uname = f"{name}_{ids[key][:8]}"
            cur.execute(
                "INSERT INTO users (%s) VALUES (%s)"
                % (USER_COLUMNS, ",".join(["%s"] * 29)),
                _user_row(ids[key], uname, f"{uname}@example.com", uname),
            )
        for key, role in (("wsadmin", 20), ("nonmember", 15)):
            cur.execute(
                "INSERT INTO workspace_members (created_at, updated_at, id, role,"
                " member_id, workspace_id, view_props, default_props, issue_props,"
                " is_active, explored_features, getting_started_checklist, tips)"
                " VALUES (%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s)",
                (NOW, NOW, str(uuid.uuid4()), role, ids[key], seed["ws"],
                 "{}", "{}", "{}", True, "{}", "{}", "{}"),
            )
        # wsadmin is a GUEST project member on IS; nonmember has no project
        # membership at all.
        cur.execute(
            "INSERT INTO project_members (created_at, updated_at, id, role,"
            " member_id, project_id, workspace_id, view_props, default_props,"
            " sort_order, preferences, is_active)"
            " VALUES (%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s)",
            (NOW, NOW, str(uuid.uuid4()), 5, ids["wsadmin"], seed["project"],
             seed["ws"], "{}", "{}", 0.0, "{}", True),
        )
        cur.execute(
            "SELECT password FROM users WHERE id = %s", (seed["admin"],))
        stored_hash = cur.fetchone()[0]
        sessions = {
            key: forge_session_key(
                db_conn, user_id=ids[key], password_field=stored_hash,
                secret=secret,
            )
            for key in ("wsadmin", "nonmember")
        }
    handles = {
        key: authed_client(base_url, sessions[key])
        for key in ("wsadmin", "nonmember")
    }
    yield {"ids": ids, "clients": handles}
    for handle in handles.values():
        handle.close()
    with db_conn.cursor() as cur:
        cur.execute(
            "DELETE FROM sessions WHERE user_id = ANY(%s)",
            (list(ids.values()),),
        )
        cur.execute(
            "DELETE FROM project_members WHERE member_id = ANY(%s)",
            (list(ids.values()),),
        )
        cur.execute(
            "DELETE FROM workspace_members WHERE member_id = ANY(%s)",
            (list(ids.values()),),
        )
        cur.execute("DELETE FROM users WHERE id = ANY(%s)", (list(ids.values()),))


@pytest.fixture()
def archived_is(seed, db_conn):
    with db_conn.cursor() as cur:
        cur.execute(
            "UPDATE projects SET archived_at = %s WHERE id = %s",
            (ARCHIVED_AT, seed["project"]),
        )
    yield
    with db_conn.cursor() as cur:
        cur.execute(
            "UPDATE projects SET archived_at = NULL WHERE id = %s",
            (seed["project"],),
        )


def _assert_archived(resp, seed):
    assert resp.status_code == 409, resp.text
    body = resp.json()
    assert set(body) == {
        "error", "code", "project", "project_identifier", "archived_at",
    }
    assert body["code"] == "project_archived"
    assert body["project"] == "IS"
    assert body["project_identifier"] == "IS"
    assert body["archived_at"] == "2026-11-13T18:57:37Z"


def _new_issue(client, seed, name, project_key="project"):
    pid = seed[project_key]
    resp = client.post(f"{_base(seed['ws_slug'], pid)}/issues/", json={"name": name})
    assert resp.status_code == 201, resp.text
    body = resp.json()
    return pid, body


def _cleanup_issues(db_conn, seed, pairs):
    """Hard-delete throwaway issues and their dependent rows.

    Soft-deleting through the API would leave deleted issues visible to
    ``test_issue_core.py::test_deleted_issues_list_order`` later in this
    suite.
    """
    ids = [body["id"] for _pid, body in pairs]
    if not ids:
        return
    with db_conn.cursor() as cur:
        cur.execute(
            "DELETE FROM issue_relations WHERE issue_id = ANY(%s)"
            " OR related_issue_id = ANY(%s)", (ids, ids))
        for table in (
            "issue_activities", "issue_assignees", "issue_labels",
            "issue_subscribers", "issue_reactions", "issue_links",
            "issue_versions", "issue_description_versions",
            "github_pull_request_links", "git_code_review_links",
            "issue_sequences", "file_assets", "issue_mentions",
            "issue_votes", "issue_worklogs", "issue_attachments",
            "module_issues", "cycle_issues", "issue_comments",
        ):
            cur.execute(
                f"DELETE FROM {table} WHERE issue_id = ANY(%s)", (ids,))
        cur.execute("DELETE FROM issues WHERE id = ANY(%s)", (ids,))


# ---------------------------------------------------------------------------
# relation.list (web)
# ---------------------------------------------------------------------------

def test_relation_list_shape_permissions_and_scope(
    clients, seed, i09_world, db_conn
):
    admin = clients["admin"]
    ws, pid, i1 = seed["ws_slug"], seed["project"], seed["issue1"]
    url = f"{_base(ws, pid)}/issues/{i1}/issue-relation/"

    resp = admin.get(url)
    assert resp.status_code == 200, resp.text
    body = resp.json()
    assert set(body) == BUCKETS
    assert body["blocking"] == []
    assert body["duplicate"] == []
    assert body["start_after"] == []
    assert len(body["blocked_by"]) == 1
    row = body["blocked_by"][0]
    assert set(row) == REL_ROW_KEYS
    assert row["id"] == seed["issue3"]
    assert row["relation_type"] == "blocked_by"
    assert len(body["relates_to"]) == 1
    related = body["relates_to"][0]
    assert related["id"] == seed["issue2"]
    assert related["relation_type"] == "relates_to"

    # Active project membership reads: member, guest, and a workspace admin
    # with a guest project role all pass the entity gate (no guest narrowing
    # on this family).
    for key in ("member", "guest"):
        resp = clients[key].get(url)
        assert resp.status_code == 200, (key, resp.text)
        assert set(resp.json()) == BUCKETS
    resp = i09_world["clients"]["wsadmin"].get(url)
    assert resp.status_code == 200, resp.text

    # A workspace member without project membership and a cross-tenant user
    # are refused at the project entity gate.
    resp = i09_world["clients"]["nonmember"].get(url)
    assert resp.status_code == 403, resp.text
    assert resp.json() == VIEWSET_FORBIDDEN
    resp = clients["outsider"].get(url)
    assert resp.status_code == 403, resp.text
    assert resp.json() == VIEWSET_FORBIDDEN

    # A foreign issue id under this project path returns empty buckets (no
    # source check; cross-workspace rows never leak).
    foreign_url = (
        f"{_base(ws, pid)}/issues/{seed['other_issue']}/issue-relation/")
    resp = admin.get(foreign_url)
    assert resp.status_code == 200, resp.text
    assert resp.json() == {bucket: [] for bucket in BUCKETS}

    # Cross-project rows in the same workspace aggregate into the response
    # (PB-1932): B lives in IS2, the relation is created on project IS and
    # listed with B's project_id.
    pairs = []
    try:
        pid_a, a = _new_issue(admin, seed, "I09 Cross A")
        pairs.append((pid_a, a))
        pid_b, b = _new_issue(admin, seed, "I09 Cross B", "project2")
        pairs.append((pid_b, b))
        resp = admin.post(
            f"{_base(ws, pid)}/issues/{a['id']}/issue-relation/",
            json={"relation_type": "relates_to", "issues": [b["id"]]},
        )
        assert resp.status_code == 201, resp.text
        listed = admin.get(
            f"{_base(ws, pid)}/issues/{a['id']}/issue-relation/").json()
        assert [r["id"] for r in listed["relates_to"]] == [b["id"]]
        assert listed["relates_to"][0]["project_id"] == seed["project2"]
    finally:
        _cleanup_issues(db_conn, seed, pairs)


def test_relation_list_archived_and_anon(
    clients, seed, base_url, archived_is
):
    ws, pid, i1 = seed["ws_slug"], seed["project"], seed["issue1"]
    url = f"{_base(ws, pid)}/issues/{i1}/issue-relation/"
    _assert_archived(clients["admin"].get(url), seed)
    # A non-member is still refused at the gate ahead of the archived check.
    resp = clients["outsider"].get(url)
    assert resp.status_code == 403
    with httpx.Client(base_url=base_url, timeout=10) as anon:
        resp = anon.get(url)
        assert resp.status_code == 401, resp.text
        assert resp.json() == ANON


# ---------------------------------------------------------------------------
# relation.add (web)
# ---------------------------------------------------------------------------

def test_relation_create_success_shape_and_rows(clients, seed, db_conn):
    admin = clients["admin"]
    ws, pid = seed["ws_slug"], seed["project"]
    pairs = []
    try:
        _, a = _new_issue(admin, seed, "I09 Rel Add A")
        pairs.append((pid, a))
        _, b = _new_issue(admin, seed, "I09 Rel Add B")
        pairs.append((pid, b))
        _, c = _new_issue(admin, seed, "I09 Rel Add C")
        pairs.append((pid, c))

        resp = admin.post(
            f"{_base(ws, pid)}/issues/{a['id']}/issue-relation/",
            json={"relation_type": "relates_to", "issues": [b["id"]]},
        )
        assert resp.status_code == 201, resp.text
        created = resp.json()
        assert isinstance(created, list) and len(created) == 1
        row = created[0]
        assert CREATE_RELATION_REQUIRED <= set(row) <= CREATE_RELATION_KEYS
        assert row["id"] == b["id"]
        assert row["project_id"] == seed["project"]
        assert row["sequence_id"] == b["sequence_id"]
        assert row["relation_type"] == "relates_to"
        assert row["name"] == b["name"]
        assert row["created_by"] == seed["admin"]
        assert row["updated_by"] == seed["admin"]
        assert row["priority"] == "none"

        with db_conn.cursor(row_factory=dict_row) as cur:
            cur.execute(
                "SELECT issue_id, related_issue_id, relation_type,"
                " created_by_id, updated_by_id, project_id, workspace_id,"
                " deleted_at FROM issue_relations"
                " WHERE issue_id = %s AND related_issue_id = %s",
                (a["id"], b["id"]),
            )
            stored = cur.fetchone()
        assert stored is not None
        assert str(stored["issue_id"]) == a["id"]
        assert str(stored["related_issue_id"]) == b["id"]
        assert stored["relation_type"] == "relates_to"
        assert str(stored["created_by_id"]) == seed["admin"]
        assert str(stored["updated_by_id"]) == seed["admin"]
        assert str(stored["project_id"]) == seed["project"]
        assert str(stored["workspace_id"]) == seed["ws"]
        assert stored["deleted_at"] is None

        # Re-posting the same pair is idempotent on the partial unique index
        # and still answers 201 with the refetched in-memory row.
        resp = admin.post(
            f"{_base(ws, pid)}/issues/{a['id']}/issue-relation/",
            json={"relation_type": "relates_to", "issues": [b["id"]]},
        )
        assert resp.status_code == 201, resp.text
        assert len(resp.json()) == 1
        with db_conn.cursor() as cur:
            cur.execute(
                "SELECT count(*) FROM issue_relations WHERE issue_id = %s"
                " AND related_issue_id = %s AND deleted_at IS NULL",
                (a["id"], b["id"]),
            )
            assert cur.fetchone()[0] == 1

        # The blocking flip stores the mapped type with swapped sides and
        # serializes the related issue (key order swaps updated_by/updated_at).
        resp = admin.post(
            f"{_base(ws, pid)}/issues/{a['id']}/issue-relation/",
            json={"relation_type": "blocking", "issues": [b["id"]]},
        )
        assert resp.status_code == 201, resp.text
        flipped = resp.json()
        assert len(flipped) == 1
        assert flipped[0]["id"] == b["id"]
        assert flipped[0]["relation_type"] == "blocked_by"
        assert CREATE_RELATION_REQUIRED <= set(flipped[0]) <= CREATE_RELATION_KEYS
        with db_conn.cursor() as cur:
            cur.execute(
                "SELECT issue_id, related_issue_id, relation_type"
                " FROM issue_relations WHERE deleted_at IS NULL"
                " AND relation_type = 'blocked_by' AND ("
                "  (issue_id = %s AND related_issue_id = %s) OR"
                "  (issue_id = %s AND related_issue_id = %s))",
                (a["id"], b["id"], b["id"], a["id"]),
            )
            rows = cur.fetchall()
        assert len(rows) == 1
        assert str(rows[0][0]) == b["id"]
        assert str(rows[0][1]) == a["id"]
        assert rows[0][2] == "blocked_by"

        # Self relations are allowed.
        resp = admin.post(
            f"{_base(ws, pid)}/issues/{a['id']}/issue-relation/",
            json={"relation_type": "relates_to", "issues": [a["id"]]},
        )
        assert resp.status_code == 201, resp.text
        assert resp.json()[0]["id"] == a["id"]

        # Unknown types are stored verbatim (and ignored by the 8-bucket
        # list rendering).
        resp = admin.post(
            f"{_base(ws, pid)}/issues/{c['id']}/issue-relation/",
            json={"relation_type": "custom_link", "issues": [b["id"]]},
        )
        assert resp.status_code == 201, resp.text
        assert resp.json()[0]["relation_type"] == "custom_link"
        listed = admin.get(
            f"{_base(ws, pid)}/issues/{c['id']}/issue-relation/").json()
        assert set(listed) == BUCKETS
        assert all(rows == [] for rows in listed.values())

        # Missing issues and an empty issues list create nothing (201 []).
        resp = admin.post(
            f"{_base(ws, pid)}/issues/{c['id']}/issue-relation/",
            json={"relation_type": "relates_to"},
        )
        assert resp.status_code == 201, resp.text
        assert resp.json() == []
        resp = admin.post(
            f"{_base(ws, pid)}/issues/{c['id']}/issue-relation/",
            json={"relation_type": "relates_to", "issues": []},
        )
        assert resp.status_code == 201, resp.text
        assert resp.json() == []
    finally:
        _cleanup_issues(db_conn, seed, pairs)


def test_relation_create_validation_and_ported_quirks(
    clients, seed, db_conn
):
    admin = clients["admin"]
    ws, pid = seed["ws_slug"], seed["project"]
    pairs = []
    try:
        _, a = _new_issue(admin, seed, "I09 Rel Val A")
        pairs.append((pid, a))
        _, b = _new_issue(admin, seed, "I09 Rel Val B")
        pairs.append((pid, b))
        url = f"{_base(ws, pid)}/issues/{a['id']}/issue-relation/"

        # Missing/null relation_type: exact 400 message (before issues).
        for payload in (
            {"issues": [b["id"]]},
            {"relation_type": None, "issues": [b["id"]]},
        ):
            resp = admin.post(url, json=payload)
            assert resp.status_code == 400, resp.text
            assert resp.json() == {"message": "Issue relation type is required"}

        # Invalid UUID item string.
        resp = admin.post(
            url, json={"relation_type": "relates_to", "issues": ["not-a-uuid"]})
        assert resp.status_code == 400, resp.text
        assert resp.json() == {"error": "Please provide valid detail"}

        # PB-0337: non-string `issues` items coerce per Python type.
        for item in (None, 5, True, 1.5, [], {}):
            resp = admin.post(
                url, json={"relation_type": "relates_to", "issues": [item]})
            assert resp.status_code == 400, (item, resp.text)
        # Null item collapses to the payload-invalid body.
        resp = admin.post(
            url, json={"relation_type": "relates_to", "issues": [None]})
        assert resp.json() == {"error": "The payload is not valid"}
        # Number/bool build a synthetic UUID(int=...) that misses the FK.
        for item in (5, True):
            resp = admin.post(
                url, json={"relation_type": "relates_to", "issues": [item]})
            assert resp.json() == {"error": "The payload is not valid"}, item
        # Floats and composites are rejected before the insert.
        for item in (1.5, [], {}):
            resp = admin.post(
                url, json={"relation_type": "relates_to", "issues": [item]})
            assert resp.json() == {
                "error": "Please provide valid detail"}, item

        # PB-0338: unhashable relation_type (list/object) 500s the map lookup
        # whenever issues is non-empty; an empty list never evaluates the
        # mapper and answers 201 [].
        for bad_type in (["x"], {"k": "v"}):
            resp = admin.post(
                url, json={"relation_type": bad_type, "issues": [b["id"]]})
            assert resp.status_code == 500, resp.text
            assert resp.json() == SERVER_ERROR
            resp = admin.post(
                url, json={"relation_type": bad_type, "issues": []})
            assert resp.status_code == 201, resp.text
            assert resp.json() == []

        # PB-0336: non-object JSON bodies 500 on the `.get` paths.
        resp = admin.post(url, json=[1, 2])
        assert resp.status_code == 500, resp.text
        assert resp.json() == SERVER_ERROR

        # Non-list/non-string `issues` number 500s.
        resp = admin.post(
            url, json={"relation_type": "relates_to", "issues": 5})
        assert resp.status_code == 500, resp.text
        assert resp.json() == SERVER_ERROR

        # Malformed JSON is a DRF-style parse detail.
        resp = admin.post(
            url, content=b"{not json",
            headers={"Content-Type": "application/json"},
        )
        assert resp.status_code == 400, resp.text
        body = resp.json()
        assert set(body) == {"detail"}
        assert body["detail"].startswith("JSON parse error - ")

        # Missing content type/media type echoes the 415 detail body.
        resp = admin.post(
            url, content=b"{}", headers={"Content-Type": "text/plain"})
        assert resp.status_code == 415, resp.text
        assert resp.json() == {
            "detail": 'Unsupported media type "text/plain" in request.'}
    finally:
        _cleanup_issues(db_conn, seed, pairs)


# ---------------------------------------------------------------------------
# relation.remove (web)
# ---------------------------------------------------------------------------

def test_relation_remove_roundtrip_and_quirks(clients, seed, db_conn):
    admin = clients["admin"]
    ws, pid = seed["ws_slug"], seed["project"]
    pairs = []
    try:
        _, a = _new_issue(admin, seed, "I09 Rel Rem A")
        pairs.append((pid, a))
        _, b = _new_issue(admin, seed, "I09 Rel Rem B")
        pairs.append((pid, b))
        _, c = _new_issue(admin, seed, "I09 Rel Rem C")
        pairs.append((pid, c))
        rel_url = f"{_base(ws, pid)}/issues/{a['id']}/issue-relation/"
        rem_url = f"{_base(ws, pid)}/issues/{a['id']}/remove-relation/"

        resp = admin.post(
            rel_url, json={"relation_type": "relates_to", "issues": [b["id"]]})
        assert resp.status_code == 201
        resp = admin.post(rem_url, json={"related_issue": b["id"]})
        assert resp.status_code == 204, resp.text
        assert resp.content == b""
        listed = admin.get(rel_url).json()
        assert listed["relates_to"] == []
        with db_conn.cursor(row_factory=dict_row) as cur:
            cur.execute(
                "SELECT deleted_at FROM issue_relations"
                " WHERE issue_id = %s AND related_issue_id = %s",
                (a["id"], b["id"]),
            )
            row = cur.fetchone()
        assert row is not None and row["deleted_at"] is not None

        # Removing again misses the live-edge lookup: PB-0339 500.
        resp = admin.post(rem_url, json={"related_issue": b["id"]})
        assert resp.status_code == 500, resp.text
        assert resp.json() == SERVER_ERROR

        # Flipped blocking edges are found from either side.
        resp = admin.post(
            rel_url, json={"relation_type": "blocking", "issues": [c["id"]]})
        assert resp.status_code == 201
        resp = admin.post(rem_url, json={"related_issue": c["id"]})
        assert resp.status_code == 204, resp.text
        assert admin.get(rel_url).json()["blocking"] == []

        # PB-0339: missing and unknown related_issue both 500.
        resp = admin.post(rem_url, json={})
        assert resp.status_code == 500, resp.text
        assert resp.json() == SERVER_ERROR
        resp = admin.post(rem_url, json={"related_issue": str(uuid.uuid4())})
        assert resp.status_code == 500, resp.text
        assert resp.json() == SERVER_ERROR

        # Invalid UUID text is the 400 detail body.
        resp = admin.post(rem_url, json={"related_issue": "not-a-uuid"})
        assert resp.status_code == 400, resp.text
        assert resp.json() == {"error": "Please provide valid detail"}
    finally:
        _cleanup_issues(db_conn, seed, pairs)


# ---------------------------------------------------------------------------
# relation permissions + archived (web)
# ---------------------------------------------------------------------------

def test_relations_write_permissions(clients, seed, i09_world, db_conn):
    admin = clients["admin"]
    ws, pid = seed["ws_slug"], seed["project"]
    pairs = []
    try:
        _, a = _new_issue(admin, seed, "I09 Rel Perm A")
        pairs.append((pid, a))
        _, b = _new_issue(admin, seed, "I09 Rel Perm B")
        pairs.append((pid, b))
        rel_url = f"{_base(ws, pid)}/issues/{a['id']}/issue-relation/"
        rem_url = f"{_base(ws, pid)}/issues/{a['id']}/remove-relation/"

        # Member (project role 15) may add and remove.
        resp = clients["member"].post(
            rel_url, json={"relation_type": "relates_to", "issues": [b["id"]]})
        assert resp.status_code == 201, resp.text
        resp = clients["member"].post(
            rem_url, json={"related_issue": b["id"]})
        assert resp.status_code == 204, resp.text

        # Guest, guest-role workspace admin, non-member and cross-tenant are
        # refused at the gate on both writes.
        for client in (
            clients["guest"],
            i09_world["clients"]["wsadmin"],
            i09_world["clients"]["nonmember"],
            clients["outsider"],
        ):
            resp = client.post(
                rel_url,
                json={"relation_type": "relates_to", "issues": [b["id"]]},
            )
            assert resp.status_code == 403, resp.text
            assert resp.json() == VIEWSET_FORBIDDEN
            resp = client.post(rem_url, json={"related_issue": b["id"]})
            assert resp.status_code == 403, resp.text
            assert resp.json() == VIEWSET_FORBIDDEN
    finally:
        _cleanup_issues(db_conn, seed, pairs)


def test_relations_archived_all_routes(clients, seed, archived_is):
    admin = clients["admin"]
    ws, pid, i1 = seed["ws_slug"], seed["project"], seed["issue1"]
    base = f"{_base(ws, pid)}/issues/{i1}"
    _assert_archived(admin.get(f"{base}/issue-relation/"), seed)
    _assert_archived(
        admin.post(f"{base}/issue-relation/", json={}), seed)
    _assert_archived(
        admin.post(f"{base}/remove-relation/", json={}), seed)


# ---------------------------------------------------------------------------
# pr_link.list (web)
# ---------------------------------------------------------------------------

def test_pr_link_list_shape_permissions_and_isolation(
    clients, seed, i09_world
):
    admin = clients["admin"]
    ws, pid, i1 = seed["ws_slug"], seed["project"], seed["issue1"]
    url = f"{_base(ws, pid)}/issues/{i1}/github-pull-requests/"
    resp = admin.get(url)
    assert resp.status_code == 200, resp.text
    rows = resp.json()
    assert isinstance(rows, list) and len(rows) == 1
    row = rows[0]
    assert set(row) == PR_ROW_KEYS
    assert row["id"] == seed["pr_link"]
    assert row["issue"] == i1
    assert row["repo_owner"] == "octo"
    assert row["repo_name"] == "demo"
    assert row["pr_number"] == 7
    assert row["url"] == "https://github.com/octo/demo/pull/7"
    assert row["title"] == "Seed PR"
    assert row["state"] == "open"
    assert row["merged"] is False
    assert row["draft"] is False
    assert row["created_by"] == seed["admin"]
    assert set(row["created_by_detail"]) == USER_LITE_KEYS
    assert row["created_by_detail"]["id"] == seed["admin"]
    assert row["created_by_detail"]["display_name"] == "is_admin"

    for key in ("member", "guest"):
        resp = clients[key].get(url)
        assert resp.status_code == 200, (key, resp.text)
        assert len(resp.json()) == 1
    assert i09_world["clients"]["wsadmin"].get(url).status_code == 200
    for client in (
        i09_world["clients"]["nonmember"], clients["outsider"],
    ):
        resp = client.get(url)
        assert resp.status_code == 403, resp.text
        assert resp.json() == VIEWSET_FORBIDDEN

    # Foreign issue id under this project path is empty; cross-workspace
    # rows never leak.
    resp = admin.get(
        f"{_base(ws, pid)}/issues/{seed['other_issue']}/github-pull-requests/")
    assert resp.status_code == 200, resp.text
    assert resp.json() == []


def test_pr_link_list_archived(clients, seed, archived_is):
    admin = clients["admin"]
    ws, pid, i1 = seed["ws_slug"], seed["project"], seed["issue1"]
    _assert_archived(
        admin.get(
            f"{_base(ws, pid)}/issues/{i1}/github-pull-requests/"), seed)
    _assert_archived(
        admin.post(
            f"{_base(ws, pid)}/issues/{i1}/github-pull-requests/",
            json={}), seed)
    _assert_archived(
        admin.delete(
            f"{_base(ws, pid)}/issues/{i1}/github-pull-requests/"
            f"{seed['pr_link']}/"), seed)


# ---------------------------------------------------------------------------
# pr_link.attach / pr_link.detach (web)
# ---------------------------------------------------------------------------

def test_pr_link_attach_relink_conflict_and_cascade(
    clients, seed, db_conn
):
    admin = clients["admin"]
    ws, pid = seed["ws_slug"], seed["project"]
    pairs = []
    try:
        _, a = _new_issue(admin, seed, "I09 PR Attach A")
        pairs.append((pid, a))
        _, b = _new_issue(admin, seed, "I09 PR Attach B")
        pairs.append((pid, b))
        number = 9107
        url_a = f"{_base(ws, pid)}/issues/{a['id']}/github-pull-requests/"
        pr_url = f"https://github.com/acme/web/pull/{number}"

        resp = admin.post(url_a, json={"url": pr_url})
        assert resp.status_code == 201, resp.text
        created = resp.json()
        assert set(created) == PR_ROW_KEYS
        assert created["repo_owner"] == "acme"
        assert created["repo_name"] == "web"
        assert created["pr_number"] == number
        assert created["url"] == pr_url
        assert created["title"] == ""
        assert created["state"] == "open"
        assert created["merged"] is False
        assert created["draft"] is False
        assert created["pr_updated_at"] is None
        assert created["issue"] == a["id"]
        assert created["created_by"] == seed["admin"]
        assert set(created["created_by_detail"]) == USER_LITE_KEYS
        link_id = created["id"]

        # Generic row and legacy mirror share the id; the mirror records
        # created_by and leaves updated_by NULL.
        with db_conn.cursor(row_factory=dict_row) as cur:
            cur.execute(
                "SELECT id, provider, host_url, namespace, repo_name,"
                " external_iid, issue_id, created_by_id, updated_by_id,"
                " deleted_at FROM git_code_review_links"
                " WHERE id = %s", (link_id,))
            generic = cur.fetchone()
            cur.execute(
                "SELECT id, repo_owner, repo_name, pr_number, issue_id,"
                " created_by_id, updated_by_id, deleted_at"
                " FROM github_pull_request_links WHERE id = %s",
                (link_id,))
            legacy = cur.fetchone()
        assert generic is not None
        assert generic["provider"] == "github"
        assert generic["host_url"] == "https://github.com"
        assert generic["namespace"] == "acme"
        assert generic["repo_name"] == "web"
        assert generic["external_iid"] == str(number)
        assert str(generic["issue_id"]) == a["id"]
        assert str(generic["created_by_id"]) == seed["admin"]
        assert generic["deleted_at"] is None
        assert legacy is not None
        assert legacy["repo_owner"] == "acme"
        assert legacy["repo_name"] == "web"
        assert legacy["pr_number"] == number
        assert str(legacy["issue_id"]) == a["id"]
        assert str(legacy["created_by_id"]) == seed["admin"]
        assert legacy["updated_by_id"] is None

        # The web list reads the legacy mirror and shows the attached row.
        listed = admin.get(url_a).json()
        assert [r["id"] for r in listed] == [link_id]
        # The provider-neutral review list sees the same generic row.
        reviews = admin.get(
            f"{_base(ws, pid)}/issues/{a['id']}/code-reviews/").json()
        assert [r["id"] for r in reviews] == [link_id]
        assert set(reviews[0]) == REVIEW_ROW_KEYS

        # Relink on the same issue is a 200 with the same id.
        resp = admin.post(url_a, json={"url": pr_url})
        assert resp.status_code == 200, resp.text
        assert resp.json()["id"] == link_id

        # A different issue attaching the same PR is a 409 naming the owner.
        resp = admin.post(
            f"{_base(ws, pid)}/issues/{b['id']}/github-pull-requests/",
            json={"url": pr_url},
        )
        assert resp.status_code == 409, resp.text
        assert resp.json() == {
            "error": f"This pull request is already linked to issue {a['id']}."
        }

        # Detach soft-deletes the legacy row and cascades to the generic
        # review link for the same repo/number on the same issue.
        resp = admin.delete(f"{url_a}{link_id}/")
        assert resp.status_code == 204, resp.text
        assert resp.content == b""
        assert admin.get(url_a).json() == []
        assert admin.get(
            f"{_base(ws, pid)}/issues/{a['id']}/code-reviews/").json() == []
        with db_conn.cursor(row_factory=dict_row) as cur:
            cur.execute(
                "SELECT deleted_at, updated_by_id FROM"
                " github_pull_request_links WHERE id = %s", (link_id,))
            legacy_after = cur.fetchone()
            cur.execute(
                "SELECT deleted_at, updated_by_id FROM git_code_review_links"
                " WHERE id = %s", (link_id,))
            generic_after = cur.fetchone()
        assert legacy_after["deleted_at"] is not None
        assert str(legacy_after["updated_by_id"]) == seed["admin"]
        assert generic_after["deleted_at"] is not None
        assert str(generic_after["updated_by_id"]) == seed["admin"]

        # Missing detail row 404s with the legacy body.
        resp = admin.delete(f"{url_a}{uuid.uuid4()}/")
        assert resp.status_code == 404, resp.text
        assert resp.json() == NOT_FOUND
    finally:
        _cleanup_issues(db_conn, seed, pairs)


def test_pr_link_attach_validation_and_permissions(
    clients, seed, i09_world, db_conn
):
    admin = clients["admin"]
    ws, pid = seed["ws_slug"], seed["project"]
    pairs = []
    try:
        _, a = _new_issue(admin, seed, "I09 PR Val A")
        pairs.append((pid, a))
        url_a = f"{_base(ws, pid)}/issues/{a['id']}/github-pull-requests/"

        for payload in ({}, {"url": "not-a-url"}, {"url": None}):
            resp = admin.post(url_a, json=payload)
            assert resp.status_code == 400, (payload, resp.text)
            assert resp.json() == {
                "error": "A valid github.com pull request URL is required."}

        # PB-1973: truthy non-string url 500s on `.strip`.
        for bad in (5, {"a": 1}):
            resp = admin.post(url_a, json={"url": bad})
            assert resp.status_code == 500, (bad, resp.text)
            assert resp.json() == SERVER_ERROR

        # PB-1972: non-object JSON body 500s on `request.data.get`.
        resp = admin.post(url_a, json=[1])
        assert resp.status_code == 500, resp.text
        assert resp.json() == SERVER_ERROR

        # Missing issue on the path 404s with the work-item body.
        resp = admin.post(
            f"{_base(ws, pid)}/issues/{uuid.uuid4()}/github-pull-requests/",
            json={"url": "https://github.com/acme/web/pull/9199"},
        )
        assert resp.status_code == 404, resp.text
        assert resp.json() == WORK_ITEM_NOT_FOUND

        # Writes need project ADMIN/MEMBER: guest, ws-admin-guest,
        # non-member and cross-tenant are refused at the gate.
        body = {"url": "https://github.com/acme/web/pull/9200"}
        for client in (
            clients["guest"],
            i09_world["clients"]["wsadmin"],
            i09_world["clients"]["nonmember"],
            clients["outsider"],
        ):
            resp = client.post(url_a, json=body)
            assert resp.status_code == 403, resp.text
            assert resp.json() == VIEWSET_FORBIDDEN

        # Project member (role 15) may attach and detach.
        resp = clients["member"].post(url_a, json=body)
        assert resp.status_code == 201, resp.text
        link_id = resp.json()["id"]
        resp = clients["member"].delete(f"{url_a}{link_id}/")
        assert resp.status_code == 204, resp.text
    finally:
        _cleanup_issues(db_conn, seed, pairs)


# ---------------------------------------------------------------------------
# code_review_link.list / create / delete (web)
# ---------------------------------------------------------------------------

def test_code_review_list_shape_permissions_and_isolation(
    clients, seed, i09_world
):
    admin = clients["admin"]
    ws, pid, i1 = seed["ws_slug"], seed["project"], seed["issue1"]
    url = f"{_base(ws, pid)}/issues/{i1}/code-reviews/"
    resp = admin.get(url)
    assert resp.status_code == 200, resp.text
    rows = resp.json()
    assert isinstance(rows, list) and len(rows) == 2
    assert {r["id"] for r in rows} == {
        seed["review_link"], seed["review_link2"]}
    for row in rows:
        assert set(row) == REVIEW_ROW_KEYS
        assert row["issue"] == i1
        assert row["provider"] == "github"
        assert row["host_url"] == "https://github.com"
        assert row["namespace"] == "octo"
        assert row["repo_name"] == "demo"
        assert row["created_by"] == seed["admin"]
        assert set(row["created_by_detail"]) == USER_LITE_KEYS

    for key in ("member", "guest"):
        resp = clients[key].get(url)
        assert resp.status_code == 200, (key, resp.text)
        assert len(resp.json()) == 2
    assert i09_world["clients"]["wsadmin"].get(url).status_code == 200
    for client in (
        i09_world["clients"]["nonmember"], clients["outsider"],
    ):
        resp = client.get(url)
        assert resp.status_code == 403, resp.text
        assert resp.json() == VIEWSET_FORBIDDEN

    resp = admin.get(
        f"{_base(ws, pid)}/issues/{seed['other_issue']}/code-reviews/")
    assert resp.status_code == 200, resp.text
    assert resp.json() == []


def test_code_review_create_relink_conflict_and_delete(
    clients, seed, db_conn
):
    admin = clients["admin"]
    ws, pid = seed["ws_slug"], seed["project"]
    pairs = []
    try:
        _, a = _new_issue(admin, seed, "I09 Review A")
        pairs.append((pid, a))
        _, b = _new_issue(admin, seed, "I09 Review B")
        pairs.append((pid, b))
        iid = 9211
        url_a = f"{_base(ws, pid)}/issues/{a['id']}/code-reviews/"
        review_url = f"https://github.com/acme/web/pull/{iid}"

        resp = admin.post(url_a, json={"url": review_url})
        assert resp.status_code == 201, resp.text
        created = resp.json()
        assert set(created) == REVIEW_ROW_KEYS
        assert created["issue"] == a["id"]
        assert created["provider"] == "github"
        assert created["host_url"] == "https://github.com"
        assert created["namespace"] == "acme"
        assert created["repo_name"] == "web"
        assert created["external_iid"] == str(iid)
        assert created["url"] == review_url
        assert created["title"] == ""
        assert created["state"] == "open"
        assert created["merged"] is False
        assert created["draft"] is False
        assert created["metadata"] == {}
        assert created["created_by"] == seed["admin"]
        assert set(created["created_by_detail"]) == USER_LITE_KEYS
        link_id = created["id"]

        with db_conn.cursor(row_factory=dict_row) as cur:
            cur.execute(
                "SELECT provider, host_url, namespace, repo_name,"
                " external_iid, created_by_id, updated_by_id, deleted_at"
                " FROM git_code_review_links WHERE id = %s", (link_id,))
            stored = cur.fetchone()
        assert stored["provider"] == "github"
        assert stored["external_iid"] == str(iid)
        assert str(stored["created_by_id"]) == seed["admin"]
        assert stored["updated_by_id"] is None
        assert stored["deleted_at"] is None

        # Relink on the same issue is a 200 with the same id.
        resp = admin.post(url_a, json={"url": review_url})
        assert resp.status_code == 200, resp.text
        assert resp.json()["id"] == link_id

        # Same review on another issue is a 409 naming the owner.
        resp = admin.post(
            f"{_base(ws, pid)}/issues/{b['id']}/code-reviews/",
            json={"url": review_url},
        )
        assert resp.status_code == 409, resp.text
        assert resp.json() == {
            "error": f"This code review is already linked to issue {a['id']}."
        }

        # Delete soft-deletes the row and stamps the actor.
        resp = admin.delete(f"{url_a}{link_id}/")
        assert resp.status_code == 204, resp.text
        assert resp.content == b""
        assert admin.get(url_a).json() == []
        with db_conn.cursor(row_factory=dict_row) as cur:
            cur.execute(
                "SELECT deleted_at, updated_by_id FROM git_code_review_links"
                " WHERE id = %s", (link_id,))
            after = cur.fetchone()
        assert after["deleted_at"] is not None
        assert str(after["updated_by_id"]) == seed["admin"]

        # Missing detail row 404s with the legacy body.
        resp = admin.delete(f"{url_a}{uuid.uuid4()}/")
        assert resp.status_code == 404, resp.text
        assert resp.json() == NOT_FOUND
    finally:
        _cleanup_issues(db_conn, seed, pairs)


def test_code_review_validation_permissions_and_archived(
    clients, seed, i09_world, db_conn
):
    admin = clients["admin"]
    ws, pid = seed["ws_slug"], seed["project"]
    pairs = []
    try:
        _, a = _new_issue(admin, seed, "I09 Review Val A")
        pairs.append((pid, a))
        url_a = f"{_base(ws, pid)}/issues/{a['id']}/code-reviews/"

        for payload in ({}, {"url": "not-a-url"}, {"url": None}):
            resp = admin.post(url_a, json=payload)
            assert resp.status_code == 400, (payload, resp.text)
            assert resp.json() == {
                "error": "A supported GitHub pull request or GitLab merge "
                "request URL is required."}

        for bad in (5, {"a": 1}):
            resp = admin.post(url_a, json={"url": bad})
            assert resp.status_code == 500, (bad, resp.text)
            assert resp.json() == SERVER_ERROR

        resp = admin.post(url_a, json=[1])
        assert resp.status_code == 500, resp.text
        assert resp.json() == SERVER_ERROR

        resp = admin.post(
            f"{_base(ws, pid)}/issues/{uuid.uuid4()}/code-reviews/",
            json={"url": "https://github.com/acme/web/pull/9298"},
        )
        assert resp.status_code == 404, resp.text
        assert resp.json() == WORK_ITEM_NOT_FOUND

        body = {"url": "https://github.com/acme/web/pull/9299"}
        for client in (
            clients["guest"],
            i09_world["clients"]["wsadmin"],
            i09_world["clients"]["nonmember"],
            clients["outsider"],
        ):
            resp = client.post(url_a, json=body)
            assert resp.status_code == 403, resp.text
            assert resp.json() == VIEWSET_FORBIDDEN

        resp = clients["member"].post(url_a, json=body)
        assert resp.status_code == 201, resp.text
        link_id = resp.json()["id"]
        resp = clients["guest"].delete(f"{url_a}{link_id}/")
        assert resp.status_code == 403, resp.text
        resp = clients["member"].delete(f"{url_a}{link_id}/")
        assert resp.status_code == 204, resp.text
    finally:
        _cleanup_issues(db_conn, seed, pairs)

    # Archived project: list/create/delete all 409 after the gate.
    i1 = seed["issue1"]
    base = f"{_base(ws, pid)}/issues/{i1}"
    with db_conn.cursor() as cur:
        cur.execute(
            "UPDATE projects SET archived_at = %s WHERE id = %s",
            (ARCHIVED_AT, seed["project"]),
        )
    try:
        _assert_archived(admin.get(f"{base}/code-reviews/"), seed)
        _assert_archived(admin.post(f"{base}/code-reviews/", json={}), seed)
        _assert_archived(
            admin.delete(f"{base}/code-reviews/{seed['review_link']}/"), seed)
    finally:
        with db_conn.cursor() as cur:
            cur.execute(
                "UPDATE projects SET archived_at = NULL WHERE id = %s",
                (seed["project"],),
            )


# ---------------------------------------------------------------------------
# read probes
# ---------------------------------------------------------------------------

def test_web_i09_read_probes(clients, seed, db_conn):
    stats = _StatsDb(db_conn)
    if not dbstats.available(stats):
        pytest.skip("pg_stat_statements not available")
    admin = clients["admin"]
    ws, pid, i1 = seed["ws_slug"], seed["project"], seed["issue1"]
    targets = [
        (
            "web_relation_list",
            f"{_base(ws, pid)}/issues/{i1}/issue-relation/",
        ),
        (
            "web_pr_link_list",
            f"{_base(ws, pid)}/issues/{i1}/github-pull-requests/",
        ),
        (
            "web_code_review_link_list",
            f"{_base(ws, pid)}/issues/{i1}/code-reviews/",
        ),
    ]
    for name, url in targets:
        _last, median_count, median_ms, counts = _measure(admin, url, stats)
        print(
            f"PILOT_MEASURE {name} queries={median_count}"
            f" median_ms={median_ms:.2f} samples={counts}"
        )
        assert 0 < median_count <= 200, (name, counts)
        assert median_ms <= 5000, (name, median_ms)

"""I-08 coverage: pin web ``issue.create``, ``issue.delete``, ``issue.move``
and ``issue.activity_list`` (history) before they move onto shared operations.

Every case pins today's response, permission outcomes, validation precedence
and guards. The read probe prints ``PILOT_MEASURE`` lines and asserts only
generous ceilings so the same test stays green once the operation removes
statements.
"""

import time
import uuid

import httpx
import pytest
from psycopg.rows import dict_row

from _harness import dbstats
from _harness.auth import authed_client, forge_session_key, get_secret_key

from .conftest import (
    ISSUE_COLUMNS,
    NOW,
    USER_COLUMNS,
    _issue_row,
    _project_row,
    _user_row,
)
from .test_issue_core import LIST_KEYS

pytestmark = pytest.mark.contract

FORBIDDEN = {"error": "You don't have the required permissions."}
VIEWSET_FORBIDDEN = {"detail": "You do not have permission to perform this action."}
NOT_FOUND = {"error": "The required object does not exist."}
ANON = {"detail": "Authentication credentials were not provided."}
PROJECT_NOT_FOUND = {"detail": "Project not found"}
SERVER_ERROR = {"error": "Something went wrong please try again later"}
DESTROY_SYNCED = {
    "error": "This issue is synced from a Git provider. "
    "Unbind the project's repository to delete."
}
MOVE_TARGET_DENIED = {
    "error": "You do not have permission to move work items into the target project"
}
ARCHIVED_AT = "2026-11-13T18:57:37+00:00"


def _base(ws, pid):
    return f"/api/workspaces/{ws}/projects/{pid}"


def _issue(ws, pid, iid):
    return f"{_base(ws, pid)}/issues/{iid}/"


def _move(ws, pid, iid):
    return f"{_base(ws, pid)}/work-items/{iid}/move/"


def _history(ws, pid, iid):
    return f"{_base(ws, pid)}/issues/{iid}/history/"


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
def i08_world(seed, db_conn, base_url):
    """Extra actors: workspace admin with a guest project role, workspace
    member with no project membership, non-member issue creator, and a
    second workspace project only the admin belongs to."""
    ids = {
        "wsadmin": str(uuid.uuid4()),
        "nonmember": str(uuid.uuid4()),
        "pcreator": str(uuid.uuid4()),
        "project3": str(uuid.uuid4()),
        "project3_state": str(uuid.uuid4()),
    }
    secret = get_secret_key()
    with db_conn.cursor() as cur:
        for key, name in (
            ("wsadmin", "is_i08_wsadmin"),
            ("nonmember", "is_i08_nonmember"),
            ("pcreator", "is_i08_pcreator"),
        ):
            uname = f"{name}_{ids[key][:8]}"
            cur.execute(
                "INSERT INTO users (%s) VALUES (%s)"
                % (USER_COLUMNS, ",".join(["%s"] * 29)),
                _user_row(
                    ids[key], uname, f"{uname}@example.com", uname
                ),
            )
        for key, role in (("wsadmin", 20), ("nonmember", 15), ("pcreator", 15)):
            cur.execute(
                "INSERT INTO workspace_members (created_at, updated_at, id, role,"
                " member_id, workspace_id, view_props, default_props, issue_props,"
                " is_active, explored_features, getting_started_checklist, tips)"
                " VALUES (%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s)",
                (NOW, NOW, str(uuid.uuid4()), role, ids[key], seed["ws"],
                 "{}", "{}", "{}", True, "{}", "{}", "{}"),
            )
        # wsadmin: GUEST on IS (the source of a move), MEMBER on IS2 (target).
        for proj_key, role in (("project", 5), ("project2", 15)):
            cur.execute(
                "INSERT INTO project_members (created_at, updated_at, id, role,"
                " member_id, project_id, workspace_id, view_props, default_props,"
                " sort_order, preferences, is_active)"
                " VALUES (%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s)",
                (NOW, NOW, str(uuid.uuid4()), role, ids["wsadmin"],
                 seed[proj_key], seed["ws"], "{}", "{}", 0.0, "{}", True),
            )
        # A same-workspace project only the admin (and wsadmin? no) belongs to.
        cur.execute(
            "INSERT INTO projects (%s) VALUES (%s)"
            % (
                "created_at, updated_at, id, name, description,"
                " network, identifier, workspace_id, cycle_view, module_view,"
                " issue_views_view, page_view, intake_view, archive_in, close_in,"
                " logo_props, is_time_tracking_enabled, is_issue_type_enabled,"
                " guest_view_all_features, timezone, members_can_edit_states,"
                " repo_url, base_branch, agent_default_interval_seconds,"
                " agent_default_max_ticks, agent_ticking_enabled, is_default,"
                " agent_review_default_interval_seconds, default_agent_executor,"
                " dedicated_runner_lost_action, agent_test_default_interval_seconds",
                ",".join(["%s"] * 31),
            ),
            _project_row(ids["project3"], "Issues Project 3", "IS3",
                         seed["ws"], True),
        )
        cur.execute(
            "INSERT INTO project_members (created_at, updated_at, id, role,"
            " member_id, project_id, workspace_id, view_props, default_props,"
            " sort_order, preferences, is_active)"
            " VALUES (%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s)",
            (NOW, NOW, str(uuid.uuid4()), 20, seed["admin"], ids["project3"],
             seed["ws"], "{}", "{}", 0.0, "{}", True),
        )
        cur.execute(
            "INSERT INTO states (created_at, updated_at, id, name, description,"
            " color, slug, project_id, workspace_id, sequence, \"group\","
            " \"default\", is_triage)"
            " VALUES (%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s)",
            (NOW, NOW, ids["project3_state"], "IS3 Backlog", "", "#000000",
             "is3-backlog", ids["project3"], seed["ws"], 0.0, "backlog",
             True, False),
        )
        # Reuse the seeded user's stored password hash (the fixture's hash
        # constant is kept private to conftest).
        cur.execute(
            "SELECT password FROM users WHERE id = %s", (seed["admin"],))
        stored_hash = cur.fetchone()[0]
        sessions = {
            key: forge_session_key(
                db_conn, user_id=ids[key], password_field=stored_hash,
                secret=secret,
            )
            for key in ("wsadmin", "nonmember", "pcreator")
        }
    handles = {
        key: authed_client(base_url, sessions[key])
        for key in ("wsadmin", "nonmember", "pcreator")
    }
    yield {"ids": ids, "clients": handles}
    for handle in handles.values():
        handle.close()
    extra_users = [ids["wsadmin"], ids["nonmember"], ids["pcreator"]]
    with db_conn.cursor() as cur:
        cur.execute(
            "DELETE FROM sessions WHERE user_id = ANY(%s)",
            (list(ids.values()),),
        )
        # Hard-delete rows created by the extra users and any issue still
        # living in project3 (moves detach/create issue_sequences rows).
        cur.execute(
            "DELETE FROM issue_sequences WHERE project_id = %s",
            (ids["project3"],),
        )
        leftover = (
            "SELECT id FROM issues WHERE project_id = %s"
            " OR created_by_id = ANY(%s) OR updated_by_id = ANY(%s)"
        )
        args = (ids["project3"], extra_users, extra_users)
        for table in (
            "issue_assignees", "issue_labels", "issue_activities",
            "issue_sequences",
        ):
            cur.execute(
                f"DELETE FROM {table}"  # noqa: S608 (static table names)
                f" WHERE issue_id IN ({leftover})",
                args,
            )
        cur.execute(
            "DELETE FROM issues WHERE project_id = %s"
            " OR created_by_id = ANY(%s) OR updated_by_id = ANY(%s)",
            args,
        )
        cur.execute(
            "DELETE FROM issue_sequences WHERE project_id = %s",
            (ids["project3"],),
        )
        cur.execute(
            "DELETE FROM issue_sequences WHERE created_by_id = ANY(%s)"
            " OR updated_by_id = ANY(%s)",
            (extra_users, extra_users),
        )
        cur.execute(
            "DELETE FROM issue_activities WHERE created_by_id = ANY(%s)"
            " OR updated_by_id = ANY(%s)",
            (extra_users, extra_users),
        )
        cur.execute(
            "DELETE FROM project_members WHERE project_id = %s OR member_id = ANY(%s)",
            (ids["project3"], [ids["wsadmin"], ids["nonmember"], ids["pcreator"]]),
        )
        cur.execute(
            "DELETE FROM states WHERE project_id = %s", (ids["project3"],)
        )
        cur.execute("DELETE FROM projects WHERE id = %s", (ids["project3"],))
        cur.execute(
            "DELETE FROM workspace_members WHERE member_id = ANY(%s)",
            ([ids["wsadmin"], ids["nonmember"], ids["pcreator"]],),
        )
        cur.execute(
            "DELETE FROM users WHERE id = ANY(%s)",
            ([ids["wsadmin"], ids["nonmember"], ids["pcreator"]],),
        )


def _insert_issue(db_conn, seed, *, creator, name, project="project",
                  state="state_backlog", sort_order=0.0):
    issue_id = str(uuid.uuid4())
    with db_conn.cursor() as cur:
        cur.execute(
            "INSERT INTO issues (%s) VALUES (%s)"
            % (ISSUE_COLUMNS, ",".join(["%s"] * 19)),
            _issue_row(issue_id, name, "none", 90, creator, seed[project],
                       seed[state], seed["ws"]),
        )
        if sort_order != 0.0:
            cur.execute(
                "UPDATE issues SET sort_order = %s WHERE id = %s",
                (sort_order, issue_id),
            )
    return issue_id


def _hard_delete_issue(db_conn, issue_id):
    with db_conn.cursor() as cur:
        cur.execute("DELETE FROM issue_assignees WHERE issue_id = %s", (issue_id,))
        cur.execute("DELETE FROM issue_labels WHERE issue_id = %s", (issue_id,))
        cur.execute("DELETE FROM issue_activities WHERE issue_id = %s", (issue_id,))
        cur.execute("DELETE FROM issue_sequences WHERE issue_id = %s", (issue_id,))
        cur.execute("DELETE FROM issues WHERE id = %s", (issue_id,))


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


def _assert_archived(response):
    assert response.status_code == 409, response.text
    body = response.json()
    assert body["code"] == "project_archived"
    assert body["project_identifier"] == "IS"
    assert body["archived_at"] == "2026-11-13T18:57:37Z"


# ---------------------------------------------------------------------------
# issue.create (web)
# ---------------------------------------------------------------------------

def test_web_create_success_permission_matrix_and_isolation(
    clients, seed, i08_world
):
    admin, member, guest, outsider = (
        clients["admin"], clients["member"], clients["guest"], clients["outsider"])
    ws, pid = seed["ws_slug"], seed["project"]
    url = f"{_base(ws, pid)}/issues/"
    created = []
    try:
        response = admin.post(url, json={"name": "I08 admin create"})
        assert response.status_code == 201, response.text
        body = response.json()
        assert set(body) == LIST_KEYS, sorted(set(body) ^ LIST_KEYS)
        assert body["name"] == "I08 admin create"
        assert body["priority"] == "none"
        assert body["state_id"] == seed["state_backlog"]
        assert body["created_by"] == seed["admin"]
        assert body["assignee_ids"] == [] and body["label_ids"] == []
        assert isinstance(body["sequence_id"], int)
        created.append(body["id"])

        response = member.post(url, json={"name": "I08 member create"})
        assert response.status_code == 201, response.text
        assert response.json()["created_by"] == seed["member"]
        created.append(response.json()["id"])

        # Denied roles: guest, workspace member with no project role,
        # non-member creator role, and the foreign tenant's admin.
        for client in (
            guest,
            i08_world["clients"]["nonmember"],
            i08_world["clients"]["pcreator"],
            outsider,
        ):
            response = client.post(url, json={"name": "Denied"})
            assert response.status_code == 403, response.text
            assert response.json() == FORBIDDEN

        # DR-77: a workspace ADMIN with a GUEST project role passes web
        # (workspace-admin bypass), while v1's project gate denies.
        response = i08_world["clients"]["wsadmin"].post(
            url, json={"name": "I08 wsadmin create"})
        assert response.status_code == 201, response.text
        assert response.json()["created_by"] == i08_world["ids"]["wsadmin"]
        created.append(response.json()["id"])

        # Cross-tenant write path: primary admin on the other workspace.
        response = admin.post(
            f"{_base(seed['other_slug'], seed['other_project'])}/issues/",
            json={"name": "Cross tenant"},
        )
        assert response.status_code == 403, response.text
        assert response.json() == FORBIDDEN
    finally:
        for issue_id in created:
            admin.delete(_issue(ws, pid, issue_id))


def test_web_create_archived_and_auth_precedence(
    base_url, clients, seed, archived_is, db_conn
):
    admin, guest = clients["admin"], clients["guest"]
    ws, pid = seed["ws_slug"], seed["project"]
    url = f"{_base(ws, pid)}/issues/"
    with db_conn.cursor() as cur:
        cur.execute("SELECT count(*) FROM issues WHERE name LIKE %s", ("I08 prec%",))
        before = cur.fetchone()[0]
    with httpx.Client(base_url=base_url, timeout=10) as anon:
        response = anon.post(url, json={"name": "I08 prec anon"})
        assert response.status_code == 401
        assert response.json() == ANON
    # Role gate precedes the archived check; archived precedes body parsing.
    response = guest.post(url, json={"name": "I08 prec guest"})
    assert response.status_code == 403
    assert response.json() == FORBIDDEN
    response = admin.post(url, json={"name": "I08 prec admin"})
    _assert_archived(response)
    response = admin.post(
        url, content=b"{not json",
        headers={"Content-Type": "application/json"},
    )
    _assert_archived(response)
    with db_conn.cursor() as cur:
        cur.execute("SELECT count(*) FROM issues WHERE name LIKE %s", ("I08 prec%",))
        assert cur.fetchone()[0] == before


# ---------------------------------------------------------------------------
# issue.delete (web)
# ---------------------------------------------------------------------------

def test_web_delete_success_shape_and_missing(clients, seed, db_conn):
    admin, member = clients["admin"], clients["member"]
    ws, pid = seed["ws_slug"], seed["project"]
    created = member.post(
        f"{_base(ws, pid)}/issues/", json={"name": "I08 delete me"}
    ).json()
    iid = created["id"]
    response = admin.delete(_issue(ws, pid, iid))
    assert response.status_code == 204, response.text
    assert response.content == b""
    assert "content-type" not in {key.lower() for key in response.headers}
    missing = admin.get(_issue(ws, pid, iid))
    assert missing.status_code == 404
    assert missing.json() == NOT_FOUND
    again = admin.delete(_issue(ws, pid, iid))
    assert again.status_code == 404
    assert again.json() == NOT_FOUND
    with db_conn.cursor() as cur:
        cur.execute("SELECT deleted_at FROM issues WHERE id = %s", (iid,))
        assert cur.fetchone()[0] is not None
    unknown = admin.delete(
        _issue(ws, pid, "00000000-0000-0000-0000-000000000000"))
    assert unknown.status_code == 404
    assert unknown.json() == NOT_FOUND


def test_web_delete_permission_matrix(clients, seed, i08_world, db_conn):
    admin, member, guest, outsider = (
        clients["admin"], clients["member"], clients["guest"], clients["outsider"])
    ws, pid = seed["ws_slug"], seed["project"]
    url = f"{_base(ws, pid)}/issues/"
    cleanup = []

    def create(client, name):
        response = client.post(url, json={"name": name})
        assert response.status_code == 201, response.text
        return response.json()["id"]

    try:
        # Admin deletes a member-created issue.
        iid = create(member, "I08 del member by admin")
        response = admin.delete(_issue(ws, pid, iid))
        assert response.status_code == 204, response.text

        # Member creator deletes their own issue (creator bypass).
        iid = create(member, "I08 del member own")
        response = member.delete(_issue(ws, pid, iid))
        assert response.status_code == 204, response.text

        # Member non-creator is refused.
        iid = create(admin, "I08 del member non-creator")
        cleanup.append(iid)
        response = member.delete(_issue(ws, pid, iid))
        assert response.status_code == 403, response.text
        assert response.json() == FORBIDDEN
        assert admin.get(_issue(ws, pid, iid)).status_code == 200

        # Guest creator deletes their own issue (DR-78: web creator bypass
        # beats the role gate; v1 denies at its project gate).
        guest_issue = _insert_issue(
            db_conn, seed, creator=seed["guest"], name="I08 guest creator")
        with db_conn.cursor() as cur:
            cur.execute(
                "UPDATE issues SET created_by_id = %s WHERE id = %s",
                (seed["guest"], guest_issue),
            )
        response = guest.delete(_issue(ws, pid, guest_issue))
        assert response.status_code == 204, response.text
        with db_conn.cursor() as cur:
            cur.execute(
                "SELECT deleted_at FROM issues WHERE id = %s", (guest_issue,))
            assert cur.fetchone()[0] is not None

        # Guest non-creator is refused.
        iid = create(admin, "I08 del guest non-creator")
        cleanup.append(iid)
        response = guest.delete(_issue(ws, pid, iid))
        assert response.status_code == 403, response.text
        assert response.json() == FORBIDDEN

        # Workspace ADMIN with a GUEST project role passes (DR-77).
        iid = create(admin, "I08 del wsadmin")
        response = i08_world["clients"]["wsadmin"].delete(_issue(ws, pid, iid))
        assert response.status_code == 204, response.text

        # Workspace member with no project membership is refused.
        iid = create(admin, "I08 del nonmember")
        cleanup.append(iid)
        response = i08_world["clients"]["nonmember"].delete(_issue(ws, pid, iid))
        assert response.status_code == 403, response.text
        assert response.json() == FORBIDDEN

        # Creator exception: workspace member with no project membership who
        # created the issue deletes it.
        pcreator_issue = _insert_issue(
            db_conn, seed, creator=i08_world["ids"]["pcreator"],
            name="I08 pcreator own")
        response = i08_world["clients"]["pcreator"].delete(
            _issue(ws, pid, pcreator_issue))
        assert response.status_code == 204, response.text

        # Tenant isolation: the foreign admin is refused; the foreign issue
        # stays live for its own admin.
        iid = create(admin, "I08 del tenant")
        cleanup.append(iid)
        response = outsider.delete(_issue(ws, pid, iid))
        assert response.status_code == 403, response.text
        assert response.json() == FORBIDDEN
        assert outsider.get(
            _issue(seed["other_slug"], seed["other_project"],
                   seed["other_issue"])).status_code == 200
    finally:
        for issue_id in cleanup:
            admin.delete(_issue(ws, pid, issue_id))
        for issue_id in (guest_issue if "guest_issue" in locals() else None,
                         pcreator_issue if "pcreator_issue" in locals() else None):
            if issue_id:
                _hard_delete_issue(db_conn, issue_id)


def test_web_delete_archived_and_synced_guards(
    clients, seed, archived_is, db_conn
):
    admin, guest = clients["admin"], clients["guest"]
    ws, pid, i1 = seed["ws_slug"], seed["project"], seed["issue1"]
    response = admin.delete(_issue(ws, pid, i1))
    _assert_archived(response)
    response = guest.delete(_issue(ws, pid, i1))
    assert response.status_code == 403
    assert response.json() == FORBIDDEN


def test_web_delete_git_synced_issue_409(clients, seed, db_conn):
    admin = clients["admin"]
    ws, pid = seed["ws_slug"], seed["project"]
    iid = admin.post(
        f"{_base(ws, pid)}/issues/", json={"name": "I08 synced delete"}
    ).json()["id"]
    account_id, repo_id = str(uuid.uuid4()), str(uuid.uuid4())
    binding_id, sync_id = str(uuid.uuid4()), str(uuid.uuid4())
    try:
        with db_conn.cursor() as cur:
            cur.execute(
                """INSERT INTO git_provider_accounts
                   (id, provider, host_url, auth_type, external_account_id,
                    external_account_login, display_name, capabilities,
                    credential_config, status, verified_at, last_check_error,
                    metadata, workspace_id, created_at, updated_at)
                   VALUES (%s,'github','https://github.com','pat',%s,%s,%s,
                           '{}','{}','connected',now(),'', '{}',%s,now(),now())""",
                (account_id, f"contract:{account_id[:8]}", "contract-octocat",
                 "contract-octocat", seed["ws"]),
            )
            cur.execute(
                """INSERT INTO git_repositories
                   (id, provider, host_url, external_id, namespace, name, full_name,
                    web_url, clone_url_http, clone_url_ssh, default_branch,
                    is_private, metadata, created_at, updated_at)
                   VALUES (%s,'github','https://github.com',%s,'contract-owner',
                           'repo','contract-owner/repo',
                           'https://github.com/contract-owner/repo',
                           'https://github.com/contract-owner/repo.git',
                           'git@github.com:contract-owner/repo.git',
                           'main',false,'{}',now(),now())""",
                (repo_id, f"contract:{repo_id[:8]}"),
            )
            cur.execute(
                """INSERT INTO git_repository_bindings
                   (id, project_id, workspace_id, repository_id, provider_account_id,
                    actor_id, created_by_id, updated_by_id, is_sync_enabled,
                    clone_auth_mode, last_sync_error, metadata, created_at, updated_at)
                   VALUES (%s,%s,%s,%s,%s,%s,%s,%s,false,'public','','{}',
                           now(),now())""",
                (binding_id, seed["project"], seed["ws"], repo_id, account_id,
                 seed["admin"], seed["admin"], seed["admin"]),
            )
            cur.execute(
                """INSERT INTO git_issue_syncs
                   (id, binding_id, issue_id, project_id, workspace_id, provider,
                    external_id, external_iid, web_url, remote_state, metadata,
                    deleted_at, created_at, updated_at)
                   VALUES (%s,%s,%s,%s,%s,'github','e1','1',
                           'https://github.com/contract-owner/repo/issues/1',
                           'open','{}',NULL,now(),now())""",
                (sync_id, binding_id, iid, seed["project"], seed["ws"]),
            )
        response = admin.delete(_issue(ws, pid, iid))
        assert response.status_code == 409, response.text
        assert response.json() == DESTROY_SYNCED
        with db_conn.cursor() as cur:
            cur.execute("SELECT deleted_at FROM issues WHERE id = %s", (iid,))
            assert cur.fetchone()[0] is None
    finally:
        with db_conn.cursor() as cur:
            cur.execute("DELETE FROM git_issue_syncs WHERE id = %s", (sync_id,))
            cur.execute(
                "DELETE FROM git_repository_bindings WHERE id = %s", (binding_id,))
            cur.execute("DELETE FROM git_repositories WHERE id = %s", (repo_id,))
            cur.execute(
                "DELETE FROM git_provider_accounts WHERE id = %s", (account_id,))
        _hard_delete_issue(db_conn, iid)


# ---------------------------------------------------------------------------
# issue.move (web)
# ---------------------------------------------------------------------------

def test_web_move_success_and_permission_matrix(clients, seed, i08_world, db_conn):
    admin, member, guest, outsider = (
        clients["admin"], clients["member"], clients["guest"], clients["outsider"])
    ws, p2, pid = seed["ws_slug"], seed["project2"], seed["project"]
    p3 = i08_world["ids"]["project3"]
    # A dedicated source row: moving renumbers the issue in the target
    # project, so seed rows shared with later tests must not be moved.
    src = _insert_issue(
        db_conn, seed, creator=seed["admin"], name="I08 move source",
        project="project2", state="state2_backlog",
    )
    try:
        # Guest and non-member source are refused at the allow gate.
        for client in (guest, i08_world["clients"]["nonmember"], outsider):
            response = client.post(_move(ws, p2, src), json={"project": "IS"})
            assert response.status_code == 403, response.text
            assert response.json() == FORBIDDEN

        # Member moves IS2 -> IS (both projects member) and back.
        response = member.post(_move(ws, p2, src), json={"project": "IS"})
        assert response.status_code == 200, response.text
        body = response.json()
        assert body["id"] == src
        assert body["project_id"] == pid
        assert body["state_id"] == seed["state_backlog"]
        assert body["name"] == "I08 move source"
        assert admin.get(_issue(ws, p2, src)).status_code == 404
        assert admin.get(_issue(ws, pid, src)).status_code == 200
        response = member.post(_move(ws, pid, src), json={"project": "IS2"})
        assert response.status_code == 200, response.text
        assert response.json()["project_id"] == p2
        assert admin.get(_issue(ws, p2, src)).status_code == 200

        # Same-project move is a 200 no-op.
        response = admin.post(_move(ws, p2, src), json={"project": "IS2"})
        assert response.status_code == 200, response.text
        assert response.json()["project_id"] == p2

        # Member moving to a project they do not belong to is refused by the
        # kernel target guard with the move-specific body.
        response = member.post(_move(ws, p2, src), json={"project": "IS3"})
        assert response.status_code == 403, response.text
        assert response.json() == MOVE_TARGET_DENIED
        assert admin.get(_issue(ws, p2, src)).status_code == 200

        # Admin moves to IS3 and back.
        response = admin.post(_move(ws, p2, src), json={"project": "IS3"})
        assert response.status_code == 200, response.text
        assert response.json()["project_id"] == p3
        response = admin.post(_move(ws, p3, src), json={"project": "IS2"})
        assert response.status_code == 200, response.text
        assert response.json()["project_id"] == p2

        # DR-77: wsadmin is GUEST on IS (source) and MEMBER on IS2 (target):
        # web's allow gate admits the workspace-admin bypass, the kernel's
        # target membership passes -> move succeeds.
        x_id = admin.post(
            f"{_base(ws, pid)}/issues/", json={"name": "I08 wsadmin move"}
        ).json()["id"]
        try:
            response = i08_world["clients"]["wsadmin"].post(
                _move(ws, pid, x_id), json={"project": "IS2"})
            assert response.status_code == 200, response.text
            assert response.json()["project_id"] == p2
            response = admin.post(_move(ws, p2, x_id), json={"project": "IS"})
            assert response.status_code == 200, response.text
        finally:
            admin.delete(_issue(ws, pid, x_id))
            _hard_delete_issue(db_conn, x_id)

        # Tenant isolation: admin on the other workspace path is refused.
        response = admin.post(
            _move(seed["other_slug"], seed["other_project"], seed["other_issue"]),
            json={"project": "IS"},
        )
        assert response.status_code == 403, response.text
        assert response.json() == FORBIDDEN
    finally:
        _hard_delete_issue(db_conn, src)


def test_web_move_archived_precedence(clients, seed, archived_is):
    admin, guest = clients["admin"], clients["guest"]
    ws, pid, i1 = seed["ws_slug"], seed["project"], seed["issue1"]
    response = admin.post(_move(ws, pid, i1), json={"project": "IS2"})
    _assert_archived(response)
    response = guest.post(_move(ws, pid, i1), json={"project": "IS2"})
    assert response.status_code == 403
    assert response.json() == FORBIDDEN


def test_web_move_ported_bug_pins(clients, seed, db_conn):
    admin = clients["admin"]
    ws, p2, pid, j1 = (
        seed["ws_slug"], seed["project2"], seed["project"], seed["j1"])
    missing = "00000000-0000-0000-0000-000000000000"
    # PB-0295: missing source issue 404s through the DoesNotExist branch.
    response = admin.post(_move(ws, p2, missing), json={"project": "IS"})
    assert response.status_code == 404, response.text
    assert response.json() == NOT_FOUND
    # PB-0296: unresolvable source project identifier 404s with the
    # resolution detail body.
    response = admin.post(
        f"/api/workspaces/{ws}/projects/NO-SUCH/work-items/{j1}/move/",
        json={"project": "IS"},
    )
    assert response.status_code == 404, response.text
    assert response.json() == PROJECT_NOT_FOUND
    # Unresolvable target identifier uses the same detail body.
    response = admin.post(_move(ws, p2, j1), json={"project": "NO-SUCH"})
    assert response.status_code == 404, response.text
    assert response.json() == PROJECT_NOT_FOUND
    assert admin.get(_issue(ws, p2, j1)).status_code == 200

    # PB-0294: a non-finite sort_order on the moved issue 500s because the
    # response renderer refuses it (DRF allow_nan=False).
    nonfinite_id = _insert_issue(
        db_conn, seed, creator=seed["admin"], name="I08 nonfinite",
        project="project2", state="state2_backlog", sort_order=1.0,
    )
    try:
        with db_conn.cursor() as cur:
            cur.execute(
                "UPDATE issues SET sort_order = 'Infinity' WHERE id = %s",
                (nonfinite_id,),
            )
        response = admin.post(_move(ws, p2, nonfinite_id), json={"project": "IS"})
        assert response.status_code == 500, response.text
        assert response.json() == SERVER_ERROR
    finally:
        with db_conn.cursor() as cur:
            cur.execute("DELETE FROM issue_activities WHERE issue_id = %s",
                        (nonfinite_id,))
            cur.execute("DELETE FROM issues WHERE id = %s", (nonfinite_id,))


def test_web_move_stamps_one_frozen_now(clients, seed, db_conn):
    """PB-0293 observable part: the move's response ``updated_at`` is the
    same frozen stamp stored on the row (one clock read per request)."""
    admin = clients["admin"]
    ws, p2 = seed["ws_slug"], seed["project2"]
    src = _insert_issue(
        db_conn, seed, creator=seed["admin"], name="I08 frozen now",
        project="project2", state="state2_backlog",
    )
    try:
        response = admin.post(_move(ws, p2, src), json={"project": "IS"})
        assert response.status_code == 200, response.text
        rendered = response.json()["updated_at"]
        with db_conn.cursor() as cur:
            cur.execute("SELECT updated_at FROM issues WHERE id = %s", (src,))
            stored = cur.fetchone()[0]
        assert stored.strftime("%Y-%m-%dT%H:%M:%S") == rendered[:19], (
            stored, rendered)
    finally:
        _hard_delete_issue(db_conn, src)


# ---------------------------------------------------------------------------
# issue.activity_list (web history) — lane-blocked from migration; pin only.
# ---------------------------------------------------------------------------

def test_web_history_permission_outcomes_and_isolation(
    clients, seed, i08_world
):
    admin, member, guest, outsider = (
        clients["admin"], clients["member"], clients["guest"], clients["outsider"])
    ws, pid, p2, i1, j1 = (
        seed["ws_slug"], seed["project"], seed["project2"],
        seed["issue1"], seed["j1"])
    assert admin.get(_history(ws, pid, i1)).status_code == 200
    assert member.get(_history(ws, pid, i1)).status_code == 200
    assert guest.get(_history(ws, pid, i1)).status_code == 200
    assert i08_world["clients"]["wsadmin"].get(
        _history(ws, pid, i1)).status_code == 200
    # History has no guest-scoping branch: a guest on IS2 (guest view off)
    # reads another member's issue history.
    response = guest.get(_history(ws, p2, j1))
    assert response.status_code == 200, response.text
    assert isinstance(response.json(), list)
    # Non-members are refused by the class permission (detail body); the
    # decorator body is not reached.
    for client in (
        i08_world["clients"]["nonmember"],
        i08_world["clients"]["pcreator"],
        outsider,
    ):
        response = client.get(_history(ws, pid, i1))
        assert response.status_code == 403, response.text
        assert response.json() == VIEWSET_FORBIDDEN
    # Tenant isolation: a foreign issue id under this workspace path yields
    # no rows; the other tenant's path is refused.
    response = admin.get(_history(ws, pid, seed["other_issue"]))
    assert response.status_code == 200, response.text
    assert response.json() == []
    response = admin.get(
        _history(seed["other_slug"], seed["other_project"], seed["other_issue"]))
    assert response.status_code == 403, response.text
    assert response.json() == VIEWSET_FORBIDDEN


def test_web_history_archived_409(clients, seed, archived_is):
    admin, guest = clients["admin"], clients["guest"]
    ws, pid, i1 = seed["ws_slug"], seed["project"], seed["issue1"]
    _assert_archived(admin.get(_history(ws, pid, i1)))
    _assert_archived(guest.get(_history(ws, pid, i1)))


def test_web_history_query_count_and_timing(clients, seed, db_conn):
    stats = _StatsDb(db_conn)
    if not dbstats.available(stats):
        pytest.skip("pg_stat_statements not preloaded: statement counting impossible")
    admin = clients["admin"]
    url = _history(seed["ws_slug"], seed["project"], seed["issue1"])
    _, queries, median_ms, samples = _measure(admin, url, stats)
    print(
        f"PILOT_MEASURE web_activity_list queries={queries} "
        f"median_ms={median_ms:.1f} samples={samples}"
    )
    assert queries > 0
    assert queries <= 200, queries
    assert median_ms <= 5000.0, median_ms

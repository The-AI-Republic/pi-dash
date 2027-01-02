"""I-08 coverage: pin v1 ``issue.create``, ``issue.delete``, ``issue.move``,
``issue.search`` and ``issue.activity_list`` before they move onto shared
operations.

Pins responses, permission outcomes, guards (archived, missing rows),
isolation, open PB rows and the read query-count/timing probes.
"""

import time
import uuid

import httpx
import pytest

from _harness import dbstats

from .conftest import ENVELOPE_KEYS, issue_url
from .test_work_items import ISSUE_WRITE_KEYS

pytestmark = pytest.mark.contract

GATE_DENIED = {"detail": "You do not have permission to perform this action."}
NOT_FOUND = {"error": "The requested resource does not exist."}
PROJECT_NOT_FOUND = {"detail": "Project not found"}
SERVER_ERROR = {"error": "Something went wrong please try again later"}
DELETE_DENIAL = {"error": "Only admin or creator can delete the work item"}
MOVE_TARGET_DENIED = {
    "error": "You do not have permission to move work items into the target project"
}
ARCHIVED_AT = "2026-11-13T18:57:37+00:00"


def _client(seeder, settings, world, user, *, token_workspace=None):
    token = seeder.create_api_token(
        user["id"], token_workspace or world["workspace"]["id"]
    )
    return httpx.Client(
        base_url=settings.base_url, timeout=30,
        headers={"X-Api-Key": token["token"]},
    )


def _member_client(seeder, settings, world, *, workspace_role, project_role,
                   project_id=None):
    user = seeder.create_user()
    seeder.create_workspace_member(
        world["workspace"]["id"], user["id"], role=workspace_role)
    if project_role is not None:
        seeder.create_project_member(
            world["workspace"]["id"], project_id or world["project"]["id"],
            user["id"], role=project_role)
    return user, _client(seeder, settings, world, user)


def _sub_url(world, issue_id, *parts):
    return issue_url(world, issue_id) + "/".join(parts) + "/"


def _archive_project(seeder, project_id):
    seeder.db.execute(
        "UPDATE projects SET archived_at = %s WHERE id = %s",
        (ARCHIVED_AT, project_id),
    )


def _unarchive_project(seeder, project_id):
    seeder.db.execute(
        "UPDATE projects SET archived_at = NULL WHERE id = %s", (project_id,)
    )


def _assert_archived(response, identifier):
    assert response.status_code == 409, response.text
    body = response.json()
    assert body["code"] == "project_archived"
    assert body["project_identifier"] == identifier


def _measure(client, url, db, runs=5):
    for _ in range(2):
        assert client.get(url).status_code == 200, url
    counts, times = [], []
    last = None
    for _ in range(runs):
        before = dbstats.snapshot(db)
        started = time.perf_counter()
        last = client.get(url)
        times.append((time.perf_counter() - started) * 1000.0)
        counts.append(sum(dbstats.delta(db, before).values()))
        assert last.status_code == 200, url
    counts.sort()
    times.sort()
    return last, counts[len(counts) // 2], times[len(times) // 2], counts


def _create(api, world, name):
    response = api.post(issue_url(world), json={"name": name})
    assert response.status_code == 201, response.text
    return response.json()


# ---------------------------------------------------------------------------
# issue.create (v1)
# ---------------------------------------------------------------------------

def test_v1_create_permission_matrix_and_validation(
    api, world, seeder, settings, guest_client, other_api, other_world
):
    created = []
    extra_clients = []
    try:
        response = api.post(issue_url(world), json={"name": "I08 owner create"})
        assert response.status_code == 201, response.text
        body = response.json()
        assert set(body) == ISSUE_WRITE_KEYS, sorted(set(body) ^ ISSUE_WRITE_KEYS)
        assert body["name"] == "I08 owner create"
        assert body["project"] == world["project"]["id"]
        assert body["created_by"] == world["owner"]["id"]
        created.append(body["id"])

        _user, member = _member_client(
            seeder, settings, world, workspace_role=15, project_role=15)
        extra_clients.append(member)
        response = member.post(issue_url(world), json={"name": "I08 member create"})
        assert response.status_code == 201, response.text
        created.append(response.json()["id"])

        # Guest, non-member and ws-admin-with-guest-role are refused at the
        # project entity gate.
        wsadmin, wsadmin_client = _member_client(
            seeder, settings, world, workspace_role=20, project_role=5)
        nonmember, nonmember_client = _member_client(
            seeder, settings, world, workspace_role=15, project_role=None)
        extra_clients.extend([wsadmin_client, nonmember_client])
        for client in (guest_client, wsadmin_client, nonmember_client):
            response = client.post(issue_url(world), json={"name": "Denied"})
            assert response.status_code == 403, response.text
            assert response.json() == GATE_DENIED

        # Cross-tenant token on this workspace path is refused.
        response = other_api.post(issue_url(world), json={"name": "Foreign"})
        assert response.status_code == 403, response.text

        # Validation rules: missing name + bad choice, exact body.
        response = api.post(issue_url(world), json={"priority": "bogus"})
        assert response.status_code == 400, response.text
        assert response.json() == {
            "name": ["This field is required."],
            "priority": ['"bogus" is not a valid choice.'],
        }
    finally:
        for issue_id in created:
            api.delete(issue_url(world, issue_id))
        for client in extra_clients:
            client.close()


def test_v1_create_archived_and_auth_precedence(
    api, anon, world, seeder
):
    _archive_project(seeder, world["project"]["id"])
    try:
        response = anon.post(issue_url(world), json={"name": "I08 archived anon"})
        assert response.status_code == 401
        response = api.post(issue_url(world), json={})
        _assert_archived(response, world["project"]["identifier"])
        response = api.post(issue_url(world), content=b"{not json",
                            headers={"Content-Type": "application/json"})
        _assert_archived(response, world["project"]["identifier"])
    finally:
        _unarchive_project(seeder, world["project"]["id"])


# ---------------------------------------------------------------------------
# issue.delete (v1)
# ---------------------------------------------------------------------------

def test_v1_delete_success_shape_and_missing(api, world):
    created = _create(api, world, "I08 delete me")
    iid = created["id"]
    response = api.delete(issue_url(world, iid))
    assert response.status_code == 204, response.text
    assert response.content == b""
    assert "content-type" not in {key.lower() for key in response.headers}
    missing = api.get(issue_url(world, iid))
    assert missing.status_code == 404
    assert missing.json() == NOT_FOUND
    again = api.delete(issue_url(world, iid))
    assert again.status_code == 404
    assert again.json() == NOT_FOUND
    unknown = api.delete(
        issue_url(world, "00000000-0000-0000-0000-000000000000"))
    assert unknown.status_code == 404
    assert unknown.json() == NOT_FOUND


def test_v1_delete_permission_matrix(
    api, world, seeder, settings, guest_client, other_api
):
    extra_clients = []
    cleanup = []
    try:
        # Admin deletes a member-created issue.
        _user, member = _member_client(
            seeder, settings, world, workspace_role=15, project_role=15)
        extra_clients.append(member)
        member_issue = _create(member, world, "I08 member issue")
        cleanup.append(member_issue["id"])
        response = api.delete(issue_url(world, member_issue["id"]))
        assert response.status_code == 204, response.text

        # Member creator deletes their own issue (gate passes role 15,
        # creator branch admits).
        own = _create(member, world, "I08 member own")
        response = member.delete(issue_url(world, own["id"]))
        assert response.status_code == 204, response.text

        # Member non-creator is refused with the delete-guard body.
        owner_issue = _create(api, world, "I08 owner issue")
        cleanup.append(owner_issue["id"])
        response = member.delete(issue_url(world, owner_issue["id"]))
        assert response.status_code == 403, response.text
        assert response.json() == DELETE_DENIAL
        assert api.get(issue_url(world, owner_issue["id"])).status_code == 200

        # DR-78: a guest creator fails the project entity gate before the
        # creator branch (web admits the creator via its bypass).
        guest_user, guest_own = _member_client(
            seeder, settings, world, workspace_role=5, project_role=5)
        extra_clients.append(guest_own)
        guest_issue = seeder.create_issue(
            world["workspace"]["id"], world["project"]["id"],
            world["issue"]["state"], name="I08 guest creator issue")
        seeder.db.execute(
            "UPDATE issues SET created_by_id = %s WHERE id = %s",
            (guest_user["id"], guest_issue["id"]),
        )
        response = guest_own.delete(issue_url(world, guest_issue["id"]))
        assert response.status_code == 403, response.text
        assert response.json() == GATE_DENIED
        cleanup.append(guest_issue["id"])

        # DR-77: ws-admin with a GUEST project role fails the entity gate.
        _wsadmin, wsadmin_client = _member_client(
            seeder, settings, world, workspace_role=20, project_role=5)
        extra_clients.append(wsadmin_client)
        response = wsadmin_client.delete(issue_url(world, owner_issue["id"]))
        assert response.status_code == 403, response.text
        assert response.json() == GATE_DENIED

        # Workspace member with no project membership is refused.
        _nonmember, nonmember_client = _member_client(
            seeder, settings, world, workspace_role=15, project_role=None)
        extra_clients.append(nonmember_client)
        response = nonmember_client.delete(issue_url(world, owner_issue["id"]))
        assert response.status_code == 403, response.text
        assert response.json() == GATE_DENIED

        # Tenant isolation: the foreign token is refused on this path.
        response = other_api.delete(issue_url(world, owner_issue["id"]))
        assert response.status_code == 403, response.text
        assert api.get(issue_url(world, owner_issue["id"])).status_code == 200
    finally:
        for issue_id in cleanup:
            api.delete(issue_url(world, issue_id))
        for client in extra_clients:
            client.close()


def test_v1_delete_archived_409(api, world, seeder):
    created = _create(api, world, "I08 archived delete")
    _archive_project(seeder, world["project"]["id"])
    try:
        response = api.delete(issue_url(world, created["id"]))
        _assert_archived(response, world["project"]["identifier"])
    finally:
        _unarchive_project(seeder, world["project"]["id"])
        api.delete(issue_url(world, created["id"]))


def test_v1_delete_git_synced_issue_has_no_guard(api, world, seeder):
    """DR-79: v1 delete lacks the web git-sync guard and deletes the synced
    issue (204), where web answers 409."""
    created = _create(api, world, "I08 synced delete")
    iid = created["id"]
    ws_id = world["workspace"]["id"]
    project_id = world["project"]["id"]
    owner_id = world["owner"]["id"]
    account_id, repo_id = str(uuid.uuid4()), str(uuid.uuid4())
    binding_id, sync_id = str(uuid.uuid4()), str(uuid.uuid4())
    try:
        seeder.db.execute(
            """INSERT INTO git_provider_accounts
               (id, provider, host_url, auth_type, external_account_id,
                external_account_login, display_name, capabilities,
                credential_config, status, verified_at, last_check_error,
                metadata, workspace_id, created_at, updated_at)
               VALUES (%s,'github','https://github.com','pat',%s,%s,%s,
                       '{}','{}','connected',now(),'', '{}',%s,now(),now())""",
            (account_id, f"contract:{account_id[:8]}", "contract-octocat",
             "contract-octocat", ws_id),
        )
        seeder.db.execute(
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
        seeder.db.execute(
            """INSERT INTO git_repository_bindings
               (id, project_id, workspace_id, repository_id, provider_account_id,
                actor_id, created_by_id, updated_by_id, is_sync_enabled,
                clone_auth_mode, last_sync_error, metadata, created_at, updated_at)
               VALUES (%s,%s,%s,%s,%s,%s,%s,%s,false,'public','','{}',
                       now(),now())""",
            (binding_id, project_id, ws_id, repo_id, account_id,
             owner_id, owner_id, owner_id),
        )
        seeder.db.execute(
            """INSERT INTO git_issue_syncs
               (id, binding_id, issue_id, project_id, workspace_id, provider,
                external_id, external_iid, web_url, remote_state, metadata,
                deleted_at, created_at, updated_at)
               VALUES (%s,%s,%s,%s,%s,'github','e1','1',
                       'https://github.com/contract-owner/repo/issues/1',
                       'open','{}',NULL,now(),now())""",
            (sync_id, binding_id, iid, project_id, ws_id),
        )
        response = api.delete(issue_url(world, iid))
        assert response.status_code == 204, response.text
    finally:
        seeder.db.execute("DELETE FROM git_issue_syncs WHERE id = %s", (sync_id,))
        seeder.db.execute(
            "DELETE FROM git_repository_bindings WHERE id = %s", (binding_id,))
        seeder.db.execute("DELETE FROM git_repositories WHERE id = %s", (repo_id,))
        seeder.db.execute(
            "DELETE FROM git_provider_accounts WHERE id = %s", (account_id,))


# ---------------------------------------------------------------------------
# issue.move (v1)
# ---------------------------------------------------------------------------

def _add_target(seeder, world, *, members=(), identifier=None):
    ws_id = world["workspace"]["id"]
    target = seeder.create_project(ws_id, name=f"Target {uuid.uuid4().hex[:6]}")
    state = seeder.create_state(ws_id, target["id"], name="Target Backlog")
    seeder.db.execute(
        "UPDATE states SET \"default\" = true WHERE id = %s", (state["id"],)
    )
    for user_id, role in members:
        seeder.create_project_member(ws_id, target["id"], user_id, role=role)
    return target


def test_v1_move_success_and_permission_matrix(
    api, world, seeder, settings, guest_client
):
    ws_id = world["workspace"]["id"]
    slug = world["workspace"]["slug"]
    owner_id = world["owner"]["id"]
    extra_clients = []
    try:
        world_state = seeder.create_state(ws_id, world["project"]["id"],
                                          name="World Backlog")
        seeder.db.execute(
            "UPDATE states SET \"default\" = true WHERE id = %s",
            (world_state["id"],),
        )
        target = _add_target(
            seeder, world, members=[(owner_id, 20)])
        target_url = (
            f"/api/v1/workspaces/{slug}/projects/{target['id']}"
            f"/work-items/{world['issue']['id']}/"
        )
        issue_id = world["issue"]["id"]

        response = api.post(issue_url(world, issue_id) + "move/",
                            json={"project": target["id"]})
        assert response.status_code == 200, response.text
        body = response.json()
        assert body["project"] == target["id"]
        assert api.get(target_url).status_code == 200
        response = api.post(
            f"/api/v1/workspaces/{slug}/projects/{target['id']}"
            f"/work-items/{issue_id}/move/",
            json={"project": world["project"]["id"]},
        )
        assert response.status_code == 200, response.text
        assert response.json()["project"] == world["project"]["id"]

        # Guest is refused at the source gate; member of both succeeds.
        response = guest_client.post(
            issue_url(world, issue_id) + "move/", json={"project": target["id"]})
        assert response.status_code == 403, response.text
        assert response.json() == GATE_DENIED
        _member, member = _member_client(
            seeder, settings, world, workspace_role=15, project_role=15)
        extra_clients.append(member)
        seeder.create_project_member(ws_id, target["id"], _member["id"], role=15)
        response = member.post(
            issue_url(world, issue_id) + "move/", json={"project": target["id"]})
        assert response.status_code == 200, response.text
        assert response.json()["project"] == target["id"]
        response = api.post(
            f"/api/v1/workspaces/{slug}/projects/{target['id']}"
            f"/work-items/{issue_id}/move/",
            json={"project": world["project"]["id"]},
        )
        assert response.status_code == 200, response.text

        # Non-member and ws-admin with guest project role are refused at
        # the source gate (DR-77).
        _non, nonmember = _member_client(
            seeder, settings, world, workspace_role=15, project_role=None)
        _wsa, wsadmin = _member_client(
            seeder, settings, world, workspace_role=20, project_role=5)
        extra_clients.extend([nonmember, wsadmin])
        for client in (nonmember, wsadmin):
            response = client.post(
                issue_url(world, issue_id) + "move/",
                json={"project": target["id"]},
            )
            assert response.status_code == 403, response.text
            assert response.json() == GATE_DENIED

        # Member moving into a project they are not a member of: kernel
        # target guard -> move-specific 403 body.
        private = _add_target(seeder, world, members=[(owner_id, 20)])
        response = member.post(
            issue_url(world, issue_id) + "move/",
            json={"project": private["id"]},
        )
        assert response.status_code == 403, response.text
        assert response.json() == MOVE_TARGET_DENIED
    finally:
        for client in extra_clients:
            client.close()


def test_v1_move_missing_rows_and_archived(api, world, seeder):
    ws_id = world["workspace"]["id"]
    slug = world["workspace"]["slug"]
    project_id = world["project"]["id"]
    issue_id = world["issue"]["id"]
    missing = "00000000-0000-0000-0000-000000000000"
    base = f"/api/v1/workspaces/{slug}/projects/{project_id}"

    # Missing source issue: 404 resource body.
    response = api.post(
        f"{base}/work-items/{missing}/move/", json={"project": project_id})
    assert response.status_code == 404, response.text
    assert response.json() == NOT_FOUND

    # Unresolvable target identifier: 404 project detail body.
    response = api.post(
        issue_url(world, issue_id) + "move/", json={"project": "NO-SUCH"})
    assert response.status_code == 404, response.text
    assert response.json() == PROJECT_NOT_FOUND

    # Missing target body: 400 project is required (existing pin repeated
    # here for the precedence matrix).
    response = api.post(issue_url(world, issue_id) + "move/", json={})
    assert response.status_code == 400, response.text
    assert response.json() == {"error": "project is required"}

    # Archived source project: 409 after the gate.
    target = _add_target(seeder, world, members=[(world["owner"]["id"], 20)])
    _archive_project(seeder, project_id)
    try:
        response = api.post(
            issue_url(world, issue_id) + "move/", json={"project": target["id"]})
        _assert_archived(response, world["project"]["identifier"])
    finally:
        _unarchive_project(seeder, project_id)


# ---------------------------------------------------------------------------
# issue.search (v1)
# ---------------------------------------------------------------------------

def test_v1_search_permissions_scoping_and_archived(
    api, world, seeder, settings, other_api
):
    ws_id = world["workspace"]["id"]
    slug = world["workspace"]["slug"]
    project_id = world["project"]["id"]
    owner_issue = world["issue"]["id"]
    search_url = f"/api/v1/workspaces/{slug}/work-items/search/"
    extra_clients = []
    try:
        peer = _create(api, world, "Searcher peer issue")
        archived = _create(api, world, "Searcher archived issue")
        seeder.db.execute(
            "UPDATE issues SET archived_at = now() WHERE id = %s",
            (archived["id"],),
        )
        draft = _create(api, world, "Searcher draft issue")
        seeder.db.execute(
            "UPDATE issues SET is_draft = true WHERE id = %s", (draft["id"],)
        )

        # Success shape: one envelope, ordered rows (existing shape test
        # covers the row keys; here pin the scoped set).
        response = api.get(search_url, params={"search": "Searcher"})
        assert response.status_code == 200, response.text
        body = response.json()
        assert set(body) == {"issues"}
        assert [row["id"] for row in body["issues"]] == [peer["id"]]

        # DR-80: guest search has no guest-scoping branch: a role-5 project
        # member sees every row in the project, peers included.
        guest_response = _guest = None
        guest = seeder.create_user()
        seeder.create_workspace_member(ws_id, guest["id"], role=5)
        seeder.create_project_member(ws_id, project_id, guest["id"], role=5)
        guest_client = _client(seeder, settings, world, guest)
        extra_clients.append(guest_client)
        guest_response = guest_client.get(
            search_url, params={"search": "Searcher"})
        assert guest_response.status_code == 200, guest_response.text
        assert [row["id"] for row in guest_response.json()["issues"]] == [
            peer["id"]]

        # Non-member sees no rows.
        _non, nonmember = _member_client(
            seeder, settings, world, workspace_role=15, project_role=None)
        extra_clients.append(nonmember)
        response = nonmember.get(search_url, params={"search": "Searcher"})
        assert response.status_code == 200, response.text
        assert response.json() == {"issues": []}

        # Tenant isolation: foreign token gets no rows.
        response = other_api.get(search_url, params={"search": "Searcher"})
        assert response.status_code == 200, response.text
        assert response.json() == {"issues": []}

        # AuthOnly gate: an unknown workspace slug still 200s with no rows.
        response = api.get(
            f"/api/v1/workspaces/no-such-{uuid.uuid4().hex[:8]}"
            "/work-items/search/",
            params={"search": "Searcher"},
        )
        assert response.status_code == 200, response.text
        assert response.json() == {"issues": []}

        # Archived project rows are excluded.
        target = seeder.create_project(ws_id)
        seeder.create_project_member(ws_id, target["id"], world["owner"]["id"], role=20)
        target_issue = seeder.create_issue(
            ws_id, target["id"], None, name="Searcher archived project issue")
        _archive_project(seeder, target["id"])
        response = api.get(search_url, params={"search": "Searcher"})
        assert response.status_code == 200, response.text
        ids = {row["id"] for row in response.json()["issues"]}
        assert target_issue["id"] not in ids
        assert owner_issue not in ids
    finally:
        for client in extra_clients:
            client.close()


def test_v1_search_pb_pins(api, world):
    slug = world["workspace"]["slug"]
    search_url = f"/api/v1/workspaces/{slug}/work-items/search/"
    # PB-1963: legacy non-UUID project_id 400s with the valid-detail body.
    response = api.get(
        search_url, params={"search": "Contract", "project_id": "not-a-uuid"})
    assert response.status_code == 400, response.text
    assert response.json() == {"error": "Please provide valid detail"}
    # PB-1964: unguarded int limit with garbage 500s.
    response = api.get(
        search_url, params={"search": "Contract", "limit": "abc"})
    assert response.status_code == 500, response.text
    assert response.json() == SERVER_ERROR
    # PB-1968: whitespace-only legacy query is not stripped and returns [].
    response = api.get(search_url, params={"search": "   "})
    assert response.status_code == 200, response.text
    assert response.json() == {"issues": []}


def test_v1_search_query_count_and_timing(api, world, db):
    if not dbstats.available(db):
        pytest.skip("pg_stat_statements not preloaded: statement counting impossible")
    url = (
        f"/api/v1/workspaces/{world['workspace']['slug']}"
        "/work-items/search/?search=Contract"
    )
    _, queries, median_ms, samples = _measure(api, url, db)
    print(
        f"PILOT_MEASURE v1_issue_search queries={queries} "
        f"median_ms={median_ms:.1f} samples={samples}"
    )
    assert queries > 0
    assert queries <= 300, queries
    assert median_ms <= 5000.0, median_ms


# ---------------------------------------------------------------------------
# issue.activity_list (v1) — lane-blocked from migration; pin only.
# ---------------------------------------------------------------------------

def test_v1_activity_list_permissions_and_isolation(
    api, world, seeder, settings, guest_client, other_api
):
    ws_id = world["workspace"]["id"]
    project_id = world["project"]["id"]
    issue_id = world["issue"]["id"]
    seeder.create_issue_activity(
        ws_id, project_id, issue_id, verb="created",
        actor_id=world["owner"]["id"],
    )
    url = _sub_url(world, issue_id, "activities")
    extra_clients = []
    try:
        response = api.get(url)
        assert response.status_code == 200, response.text
        body = response.json()
        assert set(body) == ENVELOPE_KEYS
        assert body["total_results"] == 1

        # Guest project member reads the activity list (no guest scope).
        assert guest_client.get(url).status_code == 200

        # Non-member is refused at the project entity gate.
        _non, nonmember = _member_client(
            seeder, settings, world, workspace_role=15, project_role=None)
        extra_clients.append(nonmember)
        response = nonmember.get(url)
        assert response.status_code == 403, response.text
        assert response.json() == GATE_DENIED

        # Tenant isolation: foreign token refused; a foreign issue id under
        # this project path yields an empty page.
        response = other_api.get(url)
        assert response.status_code == 403, response.text
        response = api.get(
            _sub_url(world, "00000000-0000-0000-0000-000000000000",
                     "activities"))
        assert response.status_code == 200, response.text
        assert response.json()["total_results"] == 0
    finally:
        for client in extra_clients:
            client.close()


def test_v1_activity_list_archived_409(api, world, seeder):
    url = _sub_url(world, world["issue"]["id"], "activities")
    _archive_project(seeder, world["project"]["id"])
    try:
        response = api.get(url)
        _assert_archived(response, world["project"]["identifier"])
    finally:
        _unarchive_project(seeder, world["project"]["id"])


def test_v1_activity_list_query_count_and_timing(api, world, seeder, db):
    if not dbstats.available(db):
        pytest.skip("pg_stat_statements not preloaded: statement counting impossible")
    seeder.create_issue_activity(
        world["workspace"]["id"], world["project"]["id"],
        world["issue"]["id"], verb="created",
        actor_id=world["owner"]["id"],
    )
    url = _sub_url(world, world["issue"]["id"], "activities")
    _, queries, median_ms, samples = _measure(api, url, db)
    print(
        f"PILOT_MEASURE v1_activity_list queries={queries} "
        f"median_ms={median_ms:.1f} samples={samples}"
    )
    assert queries > 0
    assert queries <= 200, queries
    assert median_ms <= 5000.0, median_ms

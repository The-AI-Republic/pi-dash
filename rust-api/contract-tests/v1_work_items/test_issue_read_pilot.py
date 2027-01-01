"""Read pilot (I-06 / UOP-89): pin v1 ``issue.get`` and ``issue.list``.

Pins today's responses, permission outcomes, query count and timing for the
v1 work-item detail / by-identifier reads and the project issue list before
they move onto the shared read operations.
"""

import time
import uuid

import httpx
import pytest

from _harness import dbstats
from _harness.db import fetchone, get_database_url
from _harness.diffs import expect

from .conftest import ENVELOPE_KEYS, issue_url
from .test_work_items import (
    ISSUE_ROW_KEYS,
    detail_keys,
    project_identifier,
)

pytestmark = pytest.mark.contract

ANON = {"detail": "Authentication credentials were not provided."}
GATE_DENIED = {"detail": "You do not have permission to perform this action."}
NOT_FOUND = {"error": "The requested resource does not exist."}
INVALID_TOKEN = {"Detail": "Given API token is not valid"}


def _by_ident(world, ident, prefix="work-items"):
    return (
        f"/api/v1/workspaces/{world['workspace']['slug']}"
        f"/{prefix}/{ident}/"
    )


def _client(seeder, settings, world, user, *, token_workspace=None):
    token = seeder.create_api_token(
        user["id"], token_workspace or world["workspace"]["id"]
    )
    return httpx.Client(
        base_url=settings.base_url, timeout=30,
        headers={"X-Api-Key": token["token"]},
    )


def _member_client(seeder, settings, world, *, workspace_role, project_role):
    user = seeder.create_user()
    seeder.create_workspace_member(
        world["workspace"]["id"], user["id"], role=workspace_role)
    if project_role is not None:
        seeder.create_project_member(
            world["workspace"]["id"], world["project"]["id"], user["id"],
            role=project_role)
    return user, _client(seeder, settings, world, user)


def test_v1_get_response_contract(api, world, seeder):
    issue_id = world["issue"]["id"]
    detail = api.get(issue_url(world, issue_id))
    assert detail.status_code == 200, detail.text
    body = detail.json()
    assert set(body) == detail_keys(), sorted(set(body) ^ detail_keys())
    assert body["id"] == issue_id
    assert body["name"] == "Contract issue"
    assert body["sequence_id"] == 1
    assert body["priority"] == "none"
    assert body["project"] == world["project"]["id"]
    assert body["workspace"] == world["workspace"]["id"]
    assert body["has_open_blockers"] is False
    assert body["relations_summary"] == {"blocked_by": [], "blocking": []}

    ident = f"{project_identifier(world)}-{world['issue']['sequence_id']}"
    for prefix in ("work-items", "issues"):
        by_ident = api.get(_by_ident(world, ident, prefix))
        assert by_ident.status_code == 200, by_ident.text
        assert set(by_ident.json()) == detail_keys()
        assert by_ident.json()["id"] == issue_id

    missing = api.get(
        issue_url(world, "00000000-0000-0000-0000-000000000000"))
    assert missing.status_code == 404 and missing.json() == NOT_FOUND
    missing_ident = api.get(_by_ident(world, f"{project_identifier(world)}-999"))
    assert missing_ident.status_code == 404
    assert missing_ident.json() == NOT_FOUND


def test_v1_list_response_contract(api, world, seeder):
    slug = world["workspace"]["slug"]
    project_id = world["project"]["id"]
    ws = world["workspace"]["id"]
    base = f"/api/v1/workspaces/{slug}/projects/{project_id}"

    second = api.post(
        issue_url(world),
        json={"name": "Second issue", "priority": "high"},
    )
    assert second.status_code == 201, second.text
    second_id = second.json()["id"]

    for prefix in ("work-items", "issues"):
        listed = api.get(f"/api/v1/workspaces/{slug}/projects/{project_id}/{prefix}/")
        assert listed.status_code == 200, listed.text
        body = listed.json()
        assert set(body) == ENVELOPE_KEYS
        assert body["total_results"] == 2
        assert {row["id"] for row in body["results"]} == {
            world["issue"]["id"], second_id,
        }
        for row in body["results"]:
            assert set(row) == ISSUE_ROW_KEYS, sorted(set(row) ^ ISSUE_ROW_KEYS)
        stamps = [row["created_at"] for row in body["results"]]
        assert stamps == sorted(stamps, reverse=True)

    paged = api.get(
        f"{base}/work-items/", params={"per_page": 1}).json()
    assert len(paged["results"]) == 1
    assert paged["total_results"] == 2
    assert paged["next_cursor"] is not None

    # Manager scope excludes draft, archived and triage-state issues on both
    # get routes and the list.
    draft = seeder.create_issue(
        ws, project_id, name="Draft pilot", sequence_id=50)["id"]
    seeder.db.execute(
        "UPDATE issues SET is_draft = true WHERE id = %s", (draft,))
    archived = seeder.create_issue(
        ws, project_id, name="Archived pilot", sequence_id=51)["id"]
    seeder.db.execute(
        "UPDATE issues SET archived_at = now() WHERE id = %s", (archived,))
    triage_state = seeder.create_state(
        ws, project_id, name="Triage pilot", group="triage")["id"]
    triage = seeder.create_issue(
        ws, project_id, triage_state, name="Triage pilot", sequence_id=52)["id"]
    listed_ids = {
        row["id"]
        for row in api.get(f"{base}/work-items/").json()["results"]
    }
    for hidden in (draft, archived, triage):
        assert hidden not in listed_ids
        detail = api.get(issue_url(world, hidden))
        assert detail.status_code == 404
        assert detail.json() == NOT_FOUND


def test_v1_get_permission_outcomes(anon, world, seeder, settings):
    issue_id = world["issue"]["id"]
    ident = f"{project_identifier(world)}-{world['issue']['sequence_id']}"
    slug = world["workspace"]["slug"]
    base = f"/api/v1/workspaces/{slug}/projects/{world['project']['id']}"
    paths = (
        f"{base}/work-items/",
        issue_url(world, issue_id),
        _by_ident(world, ident),
    )
    for path in paths:
        resp = anon.get(path)
        assert resp.status_code == 401, path
        assert resp.json() == ANON

    # Guest role-5 member: the guest read scope applies to detail and
    # by-identifier (DR-73 / DIFF-103) because guest_view_all_features is off.
    _, guest = _member_client(
        seeder, settings, world, workspace_role=5, project_role=5)
    with guest:
        # The shared list operation enforces the guest read scope on v1
        # list too (DR-73 / DIFF-105): the guest created neither issue.
        assert guest.get(f"{base}/work-items/").json()["total_results"] == expect(
            "DIFF-105", django=1, rust=0)
        detail = guest.get(issue_url(world, issue_id))
        assert detail.status_code == expect("DIFF-103", django=200, rust=403)
        if detail.status_code == 403:
            assert detail.json() == GATE_DENIED
        by_ident = guest.get(_by_ident(world, ident))
        assert by_ident.status_code == expect("DIFF-103", django=200, rust=403)
        if by_ident.status_code == 403:
            assert by_ident.json() == GATE_DENIED

    # Member role-15 reads.
    _, member = _member_client(
        seeder, settings, world, workspace_role=15, project_role=15)
    with member:
        assert member.get(f"{base}/work-items/").status_code == 200
        assert member.get(issue_url(world, issue_id)).status_code == 200
        assert member.get(_by_ident(world, ident)).status_code == 200

    # Workspace member with no project membership: gate denies 403.
    _, no_project = _member_client(
        seeder, settings, world, workspace_role=15, project_role=None)
    with no_project:
        for path in paths:
            resp = no_project.get(path)
            assert resp.status_code == 403, path
            assert resp.json() == GATE_DENIED

    # Workspace admin with no project membership: no bypass on reads.
    _, ws_admin = _member_client(
        seeder, settings, world, workspace_role=20, project_role=None)
    with ws_admin:
        for path in paths:
            resp = ws_admin.get(path)
            assert resp.status_code == 403, path
            assert resp.json() == GATE_DENIED

    # Deactivated user's token is refused 403.
    inactive, inactive_client = _member_client(
        seeder, settings, world, workspace_role=20, project_role=20)
    seeder.db.execute(
        "UPDATE users SET is_active = false WHERE id = %s", (inactive["id"],))
    with inactive_client:
        for path in paths:
            resp = inactive_client.get(path)
            assert resp.status_code == 403, path
            assert resp.json() == INVALID_TOKEN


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


def test_v1_get_and_list_query_count_and_timing(api, world, db):
    if not dbstats.available(db):
        pytest.skip("pg_stat_statements not preloaded: statement counting impossible")
    issue_id = world["issue"]["id"]
    ident = f"{project_identifier(world)}-{world['issue']['sequence_id']}"
    base = f"/api/v1/workspaces/{world['workspace']['slug']}/projects/{world['project']['id']}"
    probes = (
        ("v1_get_detail", issue_url(world, issue_id)),
        ("v1_get_by_identifier", _by_ident(world, ident)),
        ("v1_list_issues", f"{base}/work-items/"),
    )
    for name, url in probes:
        _, queries, median_ms, samples = _measure(api, url, db)
        print(
            f"PILOT_MEASURE {name} queries={queries} median_ms={median_ms:.1f} "
            f"samples={samples}"
        )
        assert queries > 0
        assert queries <= 300, (name, queries)
        assert median_ms <= 5000.0, (name, median_ms)


TZ_ERROR = {"error": "The required key does not exist."}


def test_v1_by_identifier_unknown_project_gate_denies(api, world):
    """I-06 fix: the by-identifier route gate denies 403 when the project
    identifier or workspace slug does not resolve, while the detail route
    keeps its project-resolve 404."""
    slug = world["workspace"]["slug"]
    ident = f"NO-SUCH-{uuid.uuid4().hex[:8]}-1"
    for prefix in ("work-items", "issues"):
        resp = api.get(_by_ident(world, ident, prefix))
        assert resp.status_code == 403, (prefix, resp.text)
        assert resp.json() == GATE_DENIED, (prefix, resp.text)

    existing = f"{project_identifier(world)}-{world['issue']['sequence_id']}"
    unknown = (
        f"/api/v1/workspaces/no-such-{uuid.uuid4().hex[:8]}"
        f"/work-items/{existing}/"
    )
    resp = api.get(unknown)
    assert resp.status_code == 403, resp.text
    assert resp.json() == GATE_DENIED

    detail = (
        f"/api/v1/workspaces/{slug}/projects/NO-SUCH-PROJECT"
        f"/work-items/{world['issue']['id']}/"
    )
    resp = api.get(detail)
    assert resp.status_code == 404, resp.text
    assert resp.json() == {"Detail": "Project not found"}


def test_v1_get_timezone_precedes_lookup_after_gate(
    api, world, seeder, settings, db
):
    """I-06 fix: auth and archived still come before the stored-timezone
    check, and the timezone check comes before the issue lookup 404."""
    owner_id = world["owner"]["id"]
    ws_id = world["workspace"]["id"]
    project_id = world["project"]["id"]
    issue_id = world["issue"]["id"]
    ident = f"{project_identifier(world)}-{world['issue']['sequence_id']}"
    missing_id = "00000000-0000-0000-0000-000000000000"
    missing_ident = f"{project_identifier(world)}-99999"

    previous = fetchone(
        get_database_url(),
        "SELECT user_timezone FROM users WHERE id = %s",
        (owner_id,),
    )["user_timezone"]
    db.execute(
        "UPDATE users SET user_timezone = %s WHERE id = %s", ("No/Such", owner_id)
    )
    try:
        for path in (
            issue_url(world, missing_id),
            _by_ident(world, missing_ident),
            issue_url(world, issue_id),
            _by_ident(world, ident),
        ):
            resp = api.get(path)
            assert resp.status_code == 400, (path, resp.text)
            assert resp.json() == TZ_ERROR, (path, resp.text)

        resp = api.get(_by_ident(world, f"NO-SUCH-{uuid.uuid4().hex[:8]}-1"))
        assert resp.status_code == 403, resp.text
        assert resp.json() == GATE_DENIED

        db.execute(
            "UPDATE projects SET archived_at = %s WHERE id = %s",
            ("2026-11-13T18:57:37Z", project_id),
        )
        try:
            for path in (
                issue_url(world, issue_id),
                issue_url(world, missing_id),
                _by_ident(world, ident),
                _by_ident(world, missing_ident),
            ):
                resp = api.get(path)
                assert resp.status_code == 409, (path, resp.text)
        finally:
            db.execute(
                "UPDATE projects SET archived_at = NULL WHERE id = %s", (project_id,)
            )
    finally:
        db.execute(
            "UPDATE users SET user_timezone = %s WHERE id = %s",
            (previous, owner_id),
        )

    outsider = seeder.create_user()
    seeder.create_workspace_member(ws_id, outsider["id"], role=15)
    token = seeder.create_api_token(outsider["id"], ws_id)
    db.execute(
        "UPDATE users SET user_timezone = %s WHERE id = %s",
        ("No/Such", outsider["id"]),
    )
    try:
        with httpx.Client(
            base_url=settings.base_url,
            timeout=30,
            headers={"X-Api-Key": token["token"]},
        ) as client:
            for path in (
                issue_url(world, missing_id),
                _by_ident(world, missing_ident),
                issue_url(world, issue_id),
                _by_ident(world, ident),
            ):
                resp = client.get(path)
                assert resp.status_code == 403, (path, resp.text)
                assert resp.json() == GATE_DENIED, (path, resp.text)
    finally:
        db.execute(
            "UPDATE users SET user_timezone = %s WHERE id = %s",
            ("UTC", outsider["id"]),
        )

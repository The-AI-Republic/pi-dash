"""I-09 coverage: pin v1 ``relation.*``, ``workpad.*``, ``pr_link.*`` and
``code_review_link.*`` before they move onto shared operations.

Pins responses, permission outcomes, validation rules, error precedence,
guards (archived, missing rows), isolation, open PB rows and the read
query-count/timing probes.
"""

import hashlib
import time
import uuid

import httpx
import pytest

from _harness import dbstats

from .conftest import ENVELOPE_KEYS, issue_url

pytestmark = pytest.mark.contract

GATE_DENIED = {"detail": "You do not have permission to perform this action."}
NOT_FOUND = {"error": "The requested resource does not exist."}
WORK_ITEM_NOT_FOUND = {"error": "Work item not found."}
PROJECT_NOT_FOUND = {"detail": "Project not found"}
SERVER_ERROR = {"error": "Something went wrong please try again later"}
PAYLOAD_NOT_VALID = {"error": "The payload is not valid"}
ARCHIVED_AT = "2026-11-13T18:57:37+00:00"

RELATION_KEYS = {
    "blocking", "blocked_by", "duplicate", "relates_to", "start_after",
    "start_before", "finish_after", "finish_before",
}
# The agent relate/unrelate outcome and grouped endpoint render the legacy
# 10-name map (the 8 list buckets plus the two implements spellings).
GROUPED_RELATION_KEYS = RELATION_KEYS | {"implemented_by", "implements"}
RELATION_SHOW_KEYS = {
    "id", "project_id", "sequence_id", "relation_type", "name",
    "state_id", "priority", "created_by", "created_at", "updated_at",
    "updated_by",
}
RELATED_SHOW_KEYS = RELATION_SHOW_KEYS | {"type_id", "is_epic"}
RELATION_CREATE_REQUIRED = RELATION_SHOW_KEYS - {"state_id"}
RELATED_CREATE_REQUIRED = RELATION_CREATE_REQUIRED

PR_LINK_KEYS = {
    "id", "issue", "repo_owner", "repo_name", "pr_number", "url", "title",
    "state", "merged", "draft", "pr_updated_at", "created_at", "updated_at",
    "created_by",
}
REVIEW_LINK_KEYS = {
    "id", "issue", "provider", "host_url", "namespace", "repo_name",
    "repo_external_id", "external_id", "external_iid", "url", "title",
    "state", "merged", "draft", "remote_updated_at", "metadata",
    "created_at", "updated_at", "created_by",
}
WORKPAD_GET_KEYS = {"body", "body_sha256", "updated_at"}
WORKPAD_PATCH_KEYS = {"updated_at", "body_sha256"}
WORKPAD_MISSING_BODY = {
    "error": "PATCH requires a `body` field in the request payload."
}
WORKPAD_TOO_LONG = {
    "error": "workpad is longer than 16000 characters: shorten it "
    "(drop Keep in mind bullets that are no longer true and keep the "
    "last ten Log lines) and retry"
}
ISSUES_NONEMPTY = {
    "error": "issues must be a non-empty list of work item identifiers or "
    "UUIDs"
}
RELATION_TYPE_CHOICES = (
    "blocked_by, blocking, relates_to, duplicate, start_before, start_after, "
    "finish_before, finish_after, implemented_by, implements"
)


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
    assert body["archived_at"] == "2026-11-13T18:57:37Z"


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


def _ident(issue):
    return issue["url"].rsplit("/", 1)[-1]


def _delete_relations(db, world):
    db.execute(
        "DELETE FROM issue_relations WHERE workspace_id = %s",
        (world["workspace"]["id"],),
    )


# ---------------------------------------------------------------------------
# relation.list (v1)
# ---------------------------------------------------------------------------

def test_v1_relation_list_shape_permissions_and_isolation(
    api, world, seeder, settings, guest_client, other_api, other_world, db
):
    ws_id = world["workspace"]["id"]
    pid = world["project"]["id"]
    issue_id = world["issue"]["id"]
    sibling = _create(api, world, "I09 Rel Sibling")
    seeder.create_issue_relation(
        ws_id, pid, issue_id, sibling["id"], relation_type="relates_to")
    url = _sub_url(world, issue_id, "relations")
    extra_clients = []
    try:
        response = api.get(url)
        assert response.status_code == 200, response.text
        body = response.json()
        assert set(body) == RELATION_KEYS
        assert body["relates_to"] == [sibling["id"]]
        assert body["blocking"] == []
        assert body["blocked_by"] == []
        assert body["duplicate"] == []
        assert body["start_after"] == []

        for client in (guest_client,):
            response = client.get(url)
            assert response.status_code == 200, response.text
            assert response.json()["relates_to"] == [sibling["id"]]
        wsadmin, wsadmin_client = _member_client(
            seeder, settings, world, workspace_role=20, project_role=5)
        member, member_client = _member_client(
            seeder, settings, world, workspace_role=15, project_role=15)
        nonmember, nonmember_client = _member_client(
            seeder, settings, world, workspace_role=15, project_role=None)
        extra_clients.extend([wsadmin_client, member_client, nonmember_client])
        assert wsadmin_client.get(url).status_code == 200
        assert member_client.get(url).status_code == 200
        response = nonmember_client.get(url)
        assert response.status_code == 403, response.text
        assert response.json() == GATE_DENIED

        # Cross-tenant token / foreign issue id: refused or empty, no leak.
        response = other_api.get(url)
        assert response.status_code == 403, response.text
        foreign = _sub_url(world, other_world["issue"]["id"], "relations")
        response = api.get(foreign)
        assert response.status_code == 200, response.text
        assert response.json() == {key: [] for key in RELATION_KEYS}

        # PB-1932: rows into another project of the same workspace aggregate
        # into the response (workspace-slug scope only).
        project2 = seeder.create_project(ws_id, name="I09 Other Project")
        seeder.create_project_member(
            ws_id, project2["id"], world["owner"]["id"], role=20)
        other_issue = seeder.create_issue(ws_id, project2["id"])
        seeder.create_issue_relation(
            ws_id, pid, issue_id, other_issue["id"],
            relation_type="relates_to")
        body = api.get(url).json()
        assert set(body["relates_to"]) == {sibling["id"], other_issue["id"]}
    finally:
        for client in extra_clients:
            client.close()


def test_v1_relation_list_archived(api, world, seeder):
    url = _sub_url(world, world["issue"]["id"], "relations")
    _archive_project(seeder, world["project"]["id"])
    try:
        _assert_archived(api.get(url), world["project"]["identifier"])
        _assert_archived(
            api.post(url, json={"relation_type": "relates_to",
                                "issues": [str(uuid.uuid4())]}),
            world["project"]["identifier"],
        )
    finally:
        _unarchive_project(seeder, world["project"]["id"])


def test_v1_relation_grouped_shape_and_cross_project(
    api, world, seeder, other_api
):
    ws_id = world["workspace"]["id"]
    pid = world["project"]["id"]
    issue_id = world["issue"]["id"]
    sibling = _create(api, world, "I09 Grouped Sibling")
    seeder.create_issue_relation(ws_id, pid, issue_id, sibling["id"])

    project2 = seeder.create_project(ws_id, name="I09 Grouped Project")
    seeder.create_project_member(
        ws_id, project2["id"], world["owner"]["id"], role=20)
    other_issue = seeder.create_issue(ws_id, project2["id"])
    seeder.create_issue_relation(
        ws_id, pid, issue_id, other_issue["id"], relation_type="relates_to")

    url = _sub_url(world, issue_id, "relations", "grouped")
    response = api.get(url)
    assert response.status_code == 200, response.text
    body = response.json()
    assert set(body) == {"issue", "relations"}
    assert body["issue"] == _ident(world["issue"])
    relations = body["relations"]
    assert set(relations) == GROUPED_RELATION_KEYS
    entries = relations["relates_to"]
    assert {entry["id"] for entry in entries} == {
        sibling["id"], other_issue["id"]}
    for entry in entries:
        assert set(entry) == {
            "id", "identifier", "name", "state", "state_group"}

    # Missing source 404s with the resource-not-found body.
    missing = _sub_url(world, str(uuid.uuid4()), "relations", "grouped")
    response = api.get(missing)
    assert response.status_code == 404, response.text
    assert response.json() == NOT_FOUND

    # Cross-tenant token is refused at the gate.
    response = other_api.get(url)
    assert response.status_code == 403, response.text


# ---------------------------------------------------------------------------
# relation.add (v1 /relations/ POST)
# ---------------------------------------------------------------------------

def test_v1_relation_post_success_forward_reverse_and_audit(
    api, world, db
):
    issue_id = world["issue"]["id"]
    owner_id = world["owner"]["id"]
    sibling = _create(api, world, "I09 Post Sibling")
    url = _sub_url(world, issue_id, "relations")
    try:
        response = api.post(
            url, json={"relation_type": "relates_to",
                       "issues": [sibling["id"]]})
        assert response.status_code == 201, response.text
        created = response.json()
        assert isinstance(created, list) and len(created) == 1
        row = created[0]
        assert RELATION_CREATE_REQUIRED <= set(row) <= RELATION_SHOW_KEYS
        assert row["id"] == sibling["id"]
        assert row["project_id"] == world["project"]["id"]
        assert row["sequence_id"] == sibling["sequence_id"]
        assert row["relation_type"] == "relates_to"
        assert row["name"] == sibling["name"]
        assert row["priority"] == "none"
        assert row["created_by"] == owner_id
        assert row["updated_by"] == owner_id

        stored = db.fetchone(
            "SELECT issue_id, related_issue_id, relation_type, created_by_id,"
            " updated_by_id, project_id, workspace_id FROM issue_relations"
            " WHERE issue_id = %s AND related_issue_id = %s",
            (issue_id, sibling["id"]),
        )
        assert stored is not None
        assert str(stored["issue_id"]) == issue_id
        assert str(stored["related_issue_id"]) == sibling["id"]
        assert stored["relation_type"] == "relates_to"
        assert str(stored["created_by_id"]) == owner_id
        assert str(stored["updated_by_id"]) == owner_id
        assert str(stored["project_id"]) == world["project"]["id"]
        assert str(stored["workspace_id"]) == world["workspace"]["id"]

        # Duplicate POST is idempotent on the live partial unique index and
        # the refetch returns the one actual row.
        response = api.post(
            url, json={"relation_type": "relates_to",
                       "issues": [sibling["id"]]})
        assert response.status_code == 201, response.text
        assert len(response.json()) == 1
        count = db.fetchone(
            "SELECT count(*) AS n FROM issue_relations"
            " WHERE issue_id = %s AND related_issue_id = %s"
            " AND deleted_at IS NULL", (issue_id, sibling["id"]))
        assert count["n"] == 1

        # Reverse relation: blocking swaps the stored sides and renders the
        # RelatedIssueSerializer shape (12-13 keys with optional type/state).
        response = api.post(
            url, json={"relation_type": "blocking",
                       "issues": [sibling["id"]]})
        assert response.status_code == 201, response.text
        flipped = response.json()
        assert len(flipped) == 1
        assert RELATED_CREATE_REQUIRED <= set(flipped[0]) <= RELATED_SHOW_KEYS
        assert flipped[0]["id"] == sibling["id"]
        assert flipped[0]["relation_type"] == "blocked_by"
        assert flipped[0]["created_by"] == owner_id
        assert flipped[0]["updated_by"] == owner_id
        reverse_row = db.fetchone(
            "SELECT issue_id, related_issue_id FROM issue_relations"
            " WHERE relation_type = 'blocked_by' AND deleted_at IS NULL"
            " AND ((issue_id = %s AND related_issue_id = %s)"
            " OR (issue_id = %s AND related_issue_id = %s))",
            (issue_id, sibling["id"], sibling["id"], issue_id))
        assert reverse_row is not None
        assert str(reverse_row["issue_id"]) == sibling["id"]
        assert str(reverse_row["related_issue_id"]) == issue_id

        # Self relation is accepted through the direct relations endpoint.
        response = api.post(
            url, json={"relation_type": "relates_to", "issues": [issue_id]})
        assert response.status_code == 201, response.text
        self_row = response.json()[0]
        assert self_row["id"] == issue_id
    finally:
        _delete_relations(db, world)


def test_v1_relation_post_validation(api, world, db):
    issue_id = world["issue"]["id"]
    owner_id = world["owner"]["id"]
    sibling = _create(api, world, "I09 Post Val Sibling")
    url = _sub_url(world, issue_id, "relations")
    try:
        # Non-object JSON bodies report the DRF non_field_errors body.
        for payload, kind in (
            ("hello", "str"), ([1], "list"), (5, "int"),
            (True, "bool"), (1.5, "float"),
        ):
            response = api.post(url, json=payload)
            assert response.status_code == 400, (payload, response.text)
            assert response.json() == {
                "non_field_errors": [
                    f"Invalid data. Expected a dictionary, but got {kind}."
                ]
            }
        response = api.post(url, content=b"null",
                            headers={"Content-Type": "application/json"})
        assert response.status_code == 400, response.text
        assert response.json() == {
            "non_field_errors": ["No data provided"]}

        response = api.post(url, json={})
        assert response.status_code == 400, response.text
        assert response.json() == {
            "relation_type": ["This field is required."],
            "issues": ["This field is required."],
        }
        response = api.post(url, json={"relation_type": None})
        assert response.status_code == 400, response.text
        assert response.json() == {
            "relation_type": ["This field may not be null."],
            "issues": ["This field is required."],
        }
        response = api.post(
            url, json={"relation_type": "bogus", "issues": [sibling["id"]]})
        assert response.status_code == 400, response.text
        assert response.json() == {
            "relation_type": ['"bogus" is not a valid choice.']}
        response = api.post(
            url, json={"relation_type": "relates_to", "issues": []})
        assert response.status_code == 400, response.text
        assert response.json() == {
            "issues": ["Ensure this field has at least 1 elements."]}
        response = api.post(
            url, json={"relation_type": "relates_to", "issues": "nope"})
        assert response.status_code == 400, response.text
        assert response.json() == {
            "issues": [
                'Expected a list of items but got type "str".']}

        # Indexed per-item errors, combined with the field error.
        response = api.post(
            url,
            json={"relation_type": "bogus",
                  "issues": [None, "bad", 1.5, 5]},
        )
        assert response.status_code == 400, response.text
        assert response.json() == {
            "relation_type": ['"bogus" is not a valid choice.'],
            "issues": {
                "0": ["This field may not be null."],
                "1": ["Must be a valid UUID."],
                "2": ["Must be a valid UUID."],
            },
        }

        # Unknown but valid UUID target hits the FK and maps to the
        # payload-invalid body.
        missing_id = str(uuid.uuid4())
        response = api.post(
            url, json={"relation_type": "relates_to", "issues": [missing_id]})
        assert response.status_code == 400, response.text
        assert response.json() == PAYLOAD_NOT_VALID

        # Malformed JSON and unsupported media type.
        response = api.post(
            url, content=b"{not json",
            headers={"Content-Type": "application/json"})
        assert response.status_code == 400, response.text
        detail = response.json()
        assert set(detail) == {"detail"}
        assert detail["detail"].startswith("JSON parse error - ")
        response = api.post(
            url, content=b"{}", headers={"Content-Type": "text/plain"})
        assert response.status_code == 415, response.text
        assert response.json() == {
            "detail": 'Unsupported media type "text/plain" in request.'}
    finally:
        _delete_relations(db, world)


def test_v1_relation_post_permissions(
    api, world, seeder, settings, guest_client
):
    issue_id = world["issue"]["id"]
    sibling = _create(api, world, "I09 Post Perm Sibling")
    url = _sub_url(world, issue_id, "relations")
    extra_clients = []
    try:
        payload = {"relation_type": "relates_to",
                   "issues": [sibling["id"]]}
        response = guest_client.post(url, json=payload)
        assert response.status_code == 403, response.text
        assert response.json() == GATE_DENIED

        wsadmin, wsadmin_client = _member_client(
            seeder, settings, world, workspace_role=20, project_role=5)
        member, member_client = _member_client(
            seeder, settings, world, workspace_role=15, project_role=15)
        nonmember, nonmember_client = _member_client(
            seeder, settings, world, workspace_role=15, project_role=None)
        extra_clients.extend([wsadmin_client, member_client, nonmember_client])

        for client in (wsadmin_client, nonmember_client):
            response = client.post(url, json=payload)
            assert response.status_code == 403, response.text
            assert response.json() == GATE_DENIED

        response = member_client.post(url, json=payload)
        assert response.status_code == 201, response.text
    finally:
        for client in extra_clients:
            client.close()
        seeder.db.execute(
            "DELETE FROM issue_relations WHERE workspace_id = %s",
            (world["workspace"]["id"],))


# ---------------------------------------------------------------------------
# relation.add agent endpoint (v1 /relations/relate/) and
# relation.remove (v1 /relations/unrelate/)
# ---------------------------------------------------------------------------

def test_v1_relate_outcomes_and_audit_pin(api, world, seeder, db):
    issue_id = world["issue"]["id"]
    owner_id = world["owner"]["id"]
    source_ident = _ident(world["issue"])
    sib1 = _create(api, world, "I09 Relate One")
    sib2 = _create(api, world, "I09 Relate Two")
    sib3 = _create(api, world, "I09 Relate Three")
    relate_url = _sub_url(world, issue_id, "relations", "relate")
    try:
        response = api.post(
            relate_url,
            json={"relation_type": "relates_to",
                  "issues": [sib1["id"], sib2["id"], sib1["id"]]},
        )
        assert response.status_code == 200, response.text
        body = response.json()
        assert set(body) == {
            "issue", "relation_type", "created", "unchanged", "conflicts",
            "relations",
        }
        assert body["issue"] == source_ident
        assert body["relation_type"] == "relates_to"
        assert body["created"] == [_ident(sib1), _ident(sib2)]
        assert body["unchanged"] == []
        assert body["conflicts"] == []
        assert set(body["relations"]) == GROUPED_RELATION_KEYS
        listed = {entry["id"] for entry in body["relations"]["relates_to"]}
        assert listed == {sib1["id"], sib2["id"]}

        # PB-1928: relate rows leave updated_by NULL and stamp created_by.
        row = db.fetchone(
            "SELECT created_by_id, updated_by_id FROM issue_relations"
            " WHERE issue_id = %s AND related_issue_id = %s"
            " AND relation_type = 'relates_to' AND deleted_at IS NULL",
            (issue_id, sib1["id"]),
        )
        assert row is not None
        assert str(row["created_by_id"]) == owner_id
        assert row["updated_by_id"] is None

        # Repeating the same relate reports both as unchanged.
        response = api.post(
            relate_url,
            json={"relation_type": "relates_to",
                  "issues": [sib1["id"], sib2["id"]]},
        )
        assert response.status_code == 200, response.text
        again = response.json()
        assert again["created"] == []
        assert set(again["unchanged"]) == {_ident(sib1), _ident(sib2)}

        # A pair with an existing relation of another type is a conflict.
        response = api.post(
            relate_url,
            json={"relation_type": "blocking", "issues": [sib3["id"]]})
        assert response.status_code == 200, response.text
        assert response.json()["created"] == [_ident(sib3)]
        response = api.post(
            relate_url,
            json={"relation_type": "relates_to", "issues": [sib3["id"]]})
        assert response.status_code == 200, response.text
        conflict = response.json()
        assert conflict["created"] == []
        assert len(conflict["conflicts"]) == 1
        assert conflict["conflicts"][0]["identifier"] == _ident(sib3)
        assert conflict["conflicts"][0]["existing_relation"] in {
            "blocking", "blocked_by"}

        # Uppercase relation_type is stripped and lowercased.
        sib4 = _create(api, world, "I09 Relate Four")
        response = api.post(
            relate_url,
            json={"relation_type": " RELATES_TO ", "issues": [sib4["id"]]})
        assert response.status_code == 200, response.text
        assert response.json()["created"] == [_ident(sib4)]
    finally:
        _delete_relations(db, world)


def test_v1_relate_and_unrelate_validation_and_precedence(
    api, world, seeder, settings, other_world, db
):
    issue_id = world["issue"]["id"]
    source_ident = _ident(world["issue"])
    sibling = _create(api, world, "I09 Unrelate Sibling")
    relate_url = _sub_url(world, issue_id, "relations", "relate")
    unrelate_url = _sub_url(world, issue_id, "relations", "unrelate")
    try:
        # Missing / empty / wrong-shaped issues body: exact 400 body.
        for payload in (
            {}, {"issues": []}, {"issues": 5}, {"issues": None},
            {"issues": {"a": 1}}, {"relation_type": "relates_to"},
        ):
            response = api.post(relate_url, json=payload)
            assert response.status_code == 400, (payload, response.text)
            assert response.json() == ISSUES_NONEMPTY, payload

        # Non-object JSON body 500s on `.get`.
        response = api.post(relate_url, json=[1])
        assert response.status_code == 500, response.text
        assert response.json() == SERVER_ERROR

        # relation_type validation: falsy/missing/unknown → 400 exact message;
        # truthy non-strings 500 (PB-1934).
        for bad_type in (None, "", False, 0, [], {}, "bogus"):
            response = api.post(
                relate_url,
                json={"relation_type": bad_type, "issues": [sibling["id"]]})
            assert response.status_code == 400, (bad_type, response.text)
            assert response.json() == {
                "error": f"relation_type must be one of: {RELATION_TYPE_CHOICES}"
            }, bad_type
        for bad_type in (5, ["x"], {"a": 1}, True):
            response = api.post(
                relate_url,
                json={"relation_type": bad_type, "issues": [sibling["id"]]})
            assert response.status_code == 500, (bad_type, response.text)
            assert response.json() == SERVER_ERROR

        # Self target refused; bare-string issues wrap.
        response = api.post(
            relate_url,
            json={"relation_type": "relates_to", "issues": issue_id})
        assert response.status_code == 400, response.text
        assert response.json() == {
            "error": f"{source_ident} cannot be related to itself"}

        # A foreign-tenant issue id is invisible and treated as unresolved
        # (tenant isolation via the visible pool).
        foreign_id = other_world["issue"]["id"]
        response = api.post(
            relate_url,
            json={"relation_type": "relates_to", "issues": [foreign_id]},
        )
        assert response.status_code == 404, response.text
        assert response.json() == {
            "error": f"work items not found or not accessible: {foreign_id}",
            "unresolved": [foreign_id],
        }

        # Unresolved refs answer the 404 body with the unresolved list.
        response = api.post(
            relate_url,
            json={"relation_type": "relates_to", "issues": ["NOPE-999999"]})
        assert response.status_code == 404, response.text
        assert response.json() == {
            "error": "work items not found or not accessible: NOPE-999999",
            "unresolved": ["NOPE-999999"],
        }

        # PB-1933: numeric-but-not-decimal sequence 500s in the isdigit gap.
        response = api.post(
            relate_url,
            json={"relation_type": "relates_to", "issues": ["CT-²"]})
        assert response.status_code == 500, response.text
        assert response.json() == SERVER_ERROR

        # Source is fetched before body parse: malformed body on a missing
        # issue still 404s.
        missing_url = _sub_url(
            world, str(uuid.uuid4()), "relations", "relate")
        response = api.post(
            missing_url, content=b"{not json",
            headers={"Content-Type": "application/json"})
        assert response.status_code == 404, response.text
        assert response.json() == NOT_FOUND

        # Unrelate roundtrip and idempotence; soft delete stamps updated_by.
        response = api.post(
            relate_url,
            json={"relation_type": "relates_to", "issues": [sibling["id"]]})
        assert response.status_code == 200, response.text
        response = api.post(
            unrelate_url,
            json={"relation_type": "relates_to", "issues": [sibling["id"]]})
        assert response.status_code == 200, response.text
        body = response.json()
        assert set(body) == {
            "issue", "relation_type", "removed", "not_related", "relations",
        }
        assert body["issue"] == source_ident
        assert body["relation_type"] == "relates_to"
        assert body["removed"] == [_ident(sibling)]
        assert body["not_related"] == []
        row = db.fetchone(
            "SELECT deleted_at, updated_by_id FROM issue_relations"
            " WHERE issue_id = %s AND related_issue_id = %s",
            (issue_id, sibling["id"]))
        assert row["deleted_at"] is not None
        assert str(row["updated_by_id"]) == world["owner"]["id"]
        response = api.post(
            unrelate_url,
            json={"relation_type": "relates_to", "issues": [sibling["id"]]})
        assert response.status_code == 200, response.text
        assert response.json()["removed"] == []
        assert response.json()["not_related"] == [_ident(sibling)]

        # Flipped viewpoint: relating `blocking` is removed by unrelating
        # `blocking`.
        response = api.post(
            relate_url,
            json={"relation_type": "blocking", "issues": [sibling["id"]]})
        assert response.status_code == 200, response.text
        response = api.post(
            unrelate_url,
            json={"relation_type": "blocking", "issues": [sibling["id"]]})
        assert response.status_code == 200, response.text
        assert response.json()["removed"] == [_ident(sibling)]
    finally:
        _delete_relations(db, world)


# ---------------------------------------------------------------------------
# Timezone handling shared by relations/workpad/links
# ---------------------------------------------------------------------------

def test_v1_timezone_validation_and_empty_timezone_pin(
    api, world, db
):
    issue_id = world["issue"]["id"]
    owner_id = world["owner"]["id"]
    rel_url = _sub_url(world, issue_id, "relations")
    try:
        db.execute(
            "UPDATE users SET user_timezone = %s WHERE id = %s",
            ("", owner_id))
        response = api.get(rel_url)
        assert response.status_code == 500, response.text
        assert response.json() == SERVER_ERROR
        response = api.patch(
            _sub_url(world, issue_id, "workpad"), json={"body": "x"})
        assert response.status_code == 500, response.text
        assert response.json() == SERVER_ERROR

        db.execute(
            "UPDATE users SET user_timezone = %s WHERE id = %s",
            ("Bogus/Zone", owner_id))
        response = api.get(rel_url)
        assert response.status_code == 400, response.text
        assert response.json() == {
            "error": "The required key does not exist."}
        # The timezone activation runs before body parse on writes.
        response = api.post(
            rel_url, content=b"{not json",
            headers={"Content-Type": "application/json"})
        assert response.status_code == 400, response.text
        assert response.json() == {
            "error": "The required key does not exist."}
    finally:
        db.execute(
            "UPDATE users SET user_timezone = 'UTC' WHERE id = %s", (owner_id,))


# ---------------------------------------------------------------------------
# workpad (v1)
# ---------------------------------------------------------------------------

def test_v1_workpad_get_patch_shape_and_stale_guard(
    api, world, seeder, settings, db
):
    issue_id = world["issue"]["id"]
    owner_id = world["owner"]["id"]
    url = _sub_url(world, issue_id, "workpad")
    empty_sha = hashlib.sha256(b"").hexdigest()

    response = api.get(url)
    assert response.status_code == 200, response.text
    body = response.json()
    assert set(body) == WORKPAD_GET_KEYS
    assert body["body"] == ""
    assert body["body_sha256"] == empty_sha
    assert isinstance(body["updated_at"], str)

    response = api.patch(url, json={"body": "  # notes\n"})
    assert response.status_code == 200, response.text
    patched = response.json()
    assert set(patched) == WORKPAD_PATCH_KEYS
    expected_sha = hashlib.sha256(b"# notes").hexdigest()
    assert patched["body_sha256"] == expected_sha
    stored = db.fetchone(
        "SELECT workpad, updated_by_id FROM issues WHERE id = %s", (issue_id,))
    assert stored["workpad"] == "# notes"
    assert str(stored["updated_by_id"]) == owner_id

    gotten = api.get(url).json()
    assert gotten["body"] == "# notes"
    assert gotten["body_sha256"] == expected_sha

    # Stale if_body_sha256 answers 412 with the current hash echo.
    response = api.patch(
        url, json={"body": "next", "if_body_sha256": "deadbeef"})
    assert response.status_code == 412, response.text
    assert response.json() == {
        "error": "workpad changed since you read it",
        "body_sha256": expected_sha,
    }
    assert api.get(url).json()["body"] == "# notes"
    response = api.patch(
        url, json={"body": "next", "if_body_sha256": expected_sha})
    assert response.status_code == 200, response.text
    assert api.get(url).json()["body"] == "next"

    # Empty string and whitespace-only bodies store "".
    assert api.patch(url, json={"body": "   "}).status_code == 200
    assert api.get(url).json()["body"] == ""

    # Numeric body coerces to a string; null/composite are invalid strings.
    response = api.patch(url, json={"body": 123})
    assert response.status_code == 200, response.text
    assert api.get(url).json()["body"] == "123"
    response = api.patch(url, json={"body": None})
    assert response.status_code == 400, response.text
    assert response.json() == {"body": ["This field may not be null."]}
    for bad in (["x"], {"a": 1}, True):
        response = api.patch(url, json={"body": bad})
        assert response.status_code == 400, (bad, response.text)
        assert response.json() == {"body": ["Not a valid string."]}

    # Missing body key: exact 400 body, before the issue existence probe.
    response = api.patch(url, json={"workpad": "wrong key"})
    assert response.status_code == 400, response.text
    assert response.json() == WORKPAD_MISSING_BODY
    missing_url = _sub_url(world, str(uuid.uuid4()), "workpad")
    response = api.patch(missing_url, json={"workpad": "wrong key"})
    assert response.status_code == 400, response.text
    assert response.json() == WORKPAD_MISSING_BODY
    response = api.patch(missing_url, json={"body": "x"})
    assert response.status_code == 404, response.text
    assert response.json() == NOT_FOUND

    # Scalar JSON bodies raise TypeError on the membership test → 500.
    for scalar in (5, True):
        response = api.patch(url, json=scalar)
        assert response.status_code == 500, (scalar, response.text)
        assert response.json() == SERVER_ERROR

    # Agent run header enables the 16 000-character cap.
    run_headers = {"X-Pi-Dash-Run-Id": "11111111-1111-1111-1111-111111111111"}
    response = api.patch(
        url, json={"body": "x" * 16001}, headers=run_headers)
    assert response.status_code == 400, response.text
    assert response.json() == WORKPAD_TOO_LONG
    response = api.patch(
        url, json={"body": "x" * 16000}, headers=run_headers)
    assert response.status_code == 200, response.text
    # Without the run header the same oversized body is accepted.
    response = api.patch(url, json={"body": "y" * 16001})
    assert response.status_code == 200, response.text


def test_v1_workpad_hook_side_effects_pins(api, world, seeder, db):
    ws_id = world["workspace"]["id"]
    pid = world["project"]["id"]
    owner_id = world["owner"]["id"]

    # PB-1930 / PB-1929: PATCH on a stateless issue assigns the default state
    # and recomputes description_stripped from the stored description_html.
    backlog = seeder.create_state(ws_id, pid, name="I09 Backlog",
                                  group="backlog")
    bare = seeder.create_issue(ws_id, pid, None, name="I09 Bare State")
    db.execute(
        "UPDATE issues SET description_html = %s, description_stripped = %s"
        " WHERE id = %s",
        ("<p>Hello</p>", "stale", bare["id"]),
    )
    response = api.patch(
        _sub_url(world, bare["id"], "workpad"), json={"body": "# note"})
    assert response.status_code == 200, response.text
    after = db.fetchone(
        "SELECT state_id, description_stripped, completed_at, updated_by_id"
        " FROM issues WHERE id = %s", (bare["id"],))
    assert str(after["state_id"]) == backlog["id"]
    assert after["description_stripped"] == "Hello"
    assert after["completed_at"] is None
    assert str(after["updated_by_id"]) == owner_id

    # DIFF-62: a completed issue's completed_at stamp survives a workpad
    # write untouched (same state group).
    done = seeder.create_state(ws_id, pid, name="I09 Done",
                               group="completed")
    completed = seeder.create_issue(ws_id, pid, done["id"],
                                    name="I09 Completed")
    db.execute(
        "UPDATE issues SET completed_at = %s WHERE id = %s",
        ("2026-11-13T18:57:37+00:00", completed["id"]),
    )
    before = db.fetchone(
        "SELECT completed_at FROM issues WHERE id = %s", (completed["id"],))
    response = api.patch(
        _sub_url(world, completed["id"], "workpad"),
        json={"body": "# completed note"})
    assert response.status_code == 200, response.text
    after = db.fetchone(
        "SELECT completed_at, state_id FROM issues WHERE id = %s",
        (completed["id"],))
    assert str(after["state_id"]) == done["id"]
    assert after["completed_at"] == before["completed_at"]
    assert after["completed_at"] is not None


def test_v1_workpad_permissions_and_archived(
    api, world, seeder, settings, guest_client
):
    issue_id = world["issue"]["id"]
    url = _sub_url(world, issue_id, "workpad")
    extra_clients = []
    try:
        response = guest_client.get(url)
        assert response.status_code == 200, response.text
        response = guest_client.patch(url, json={"body": "guest"})
        assert response.status_code == 403, response.text
        assert response.json() == GATE_DENIED

        wsadmin, wsadmin_client = _member_client(
            seeder, settings, world, workspace_role=20, project_role=5)
        member, member_client = _member_client(
            seeder, settings, world, workspace_role=15, project_role=15)
        nonmember, nonmember_client = _member_client(
            seeder, settings, world, workspace_role=15, project_role=None)
        extra_clients.extend([wsadmin_client, member_client, nonmember_client])

        assert wsadmin_client.get(url).status_code == 200
        response = wsadmin_client.patch(url, json={"body": "x"})
        assert response.status_code == 403
        assert response.json() == GATE_DENIED

        response = member_client.patch(url, json={"body": "member note"})
        assert response.status_code == 200, response.text
        assert api.get(url).json()["body"] == "member note"

        for client in (nonmember_client,):
            assert client.get(url).status_code == 403
            response = client.patch(url, json={"body": "x"})
            assert response.status_code == 403
            assert response.json() == GATE_DENIED
    finally:
        for client in extra_clients:
            client.close()

    _archive_project(seeder, world["project"]["id"])
    try:
        _assert_archived(api.get(url), world["project"]["identifier"])
        _assert_archived(
            api.patch(url, json={}), world["project"]["identifier"])
    finally:
        _unarchive_project(seeder, world["project"]["id"])


# ---------------------------------------------------------------------------
# pr_link.* (v1)
# ---------------------------------------------------------------------------

def test_v1_pr_link_list_shape_permissions_isolation_and_probe(
    api, world, seeder, settings, guest_client, other_api, other_world, db
):
    ws_id = world["workspace"]["id"]
    pid = world["project"]["id"]
    issue_id = world["issue"]["id"]
    link = seeder.create_code_review_link(ws_id, pid, issue_id, external_iid="7")
    url = _sub_url(world, issue_id, "github", "pull-requests")
    extra_clients = []
    try:
        response = api.get(url)
        assert response.status_code == 200, response.text
        body = response.json()
        assert set(body) == ENVELOPE_KEYS
        assert body["total_results"] == 1
        assert body["count"] == 1
        assert len(body["results"]) == 1
        row = body["results"][0]
        assert set(row) == PR_LINK_KEYS
        assert row["id"] == link["id"]
        assert row["issue"] == issue_id
        assert row["repo_owner"] == "contract-owner"
        assert row["repo_name"] == "contract-repo"
        assert row["pr_number"] == 7
        assert row["url"] == (
            "https://github.com/contract-owner/contract-repo/pull/7")
        assert row["title"] == "Contract review"
        assert row["state"] == "open"
        assert row["merged"] is False
        assert row["draft"] is False
        assert row["pr_updated_at"] is None
        assert row["created_by"] is None

        response = guest_client.get(url)
        assert response.status_code == 200, response.text
        assert response.json()["total_results"] == 1

        wsadmin, wsadmin_client = _member_client(
            seeder, settings, world, workspace_role=20, project_role=5)
        member, member_client = _member_client(
            seeder, settings, world, workspace_role=15, project_role=15)
        nonmember, nonmember_client = _member_client(
            seeder, settings, world, workspace_role=15, project_role=None)
        extra_clients.extend([wsadmin_client, member_client, nonmember_client])
        assert wsadmin_client.get(url).status_code == 200
        assert member_client.get(url).status_code == 200
        response = nonmember_client.get(url)
        assert response.status_code == 403, response.text
        assert response.json() == GATE_DENIED

        # Cross-tenant token and foreign issue id: no leak.
        response = other_api.get(url)
        assert response.status_code == 403, response.text
        foreign = _sub_url(
            world, other_world["issue"]["id"], "github", "pull-requests")
        response = api.get(foreign)
        assert response.status_code == 200, response.text
        assert response.json()["total_results"] == 0

        if dbstats.available(db):
            _last, queries, median_ms, samples = _measure(api, url, db)
            print(
                f"PILOT_MEASURE v1_pr_link_list queries={queries} "
                f"median_ms={median_ms:.1f} samples={samples}"
            )
            assert queries > 0
            assert queries <= 200, queries
            assert median_ms <= 5000.0, median_ms
    finally:
        for client in extra_clients:
            client.close()

    _archive_project(seeder, pid)
    try:
        _assert_archived(api.get(url), world["project"]["identifier"])
    finally:
        _unarchive_project(seeder, pid)


def test_v1_pr_link_attach_relink_conflict_validation_and_destroy(
    api, world, seeder, settings, guest_client, db
):
    issue_id = world["issue"]["id"]
    owner_id = world["owner"]["id"]
    number = 9301
    url = _sub_url(world, issue_id, "github", "pull-requests")
    sibling = _create(api, world, "I09 PR Sibling")
    extra_clients = []
    try:
        payload = {
            "repo_owner": "acme",
            "repo_name": "web",
            "pr_number": number,
            "url": f"https://github.com/acme/web/pull/{number}",
            "title": "Fix it",
            "state": "open",
            "merged": False,
            "draft": False,
        }
        response = api.post(url, json=payload)
        assert response.status_code == 201, response.text
        created = response.json()
        assert set(created) == PR_LINK_KEYS
        assert created["issue"] == issue_id
        assert created["repo_owner"] == "acme"
        assert created["repo_name"] == "web"
        assert created["pr_number"] == number
        assert created["url"] == f"https://github.com/acme/web/pull/{number}"
        assert created["title"] == ""
        assert created["state"] == "open"
        assert created["merged"] is False
        assert created["draft"] is False
        assert created["created_by"] == owner_id
        link_id = created["id"]

        # v1 attach writes only the generic table (no legacy mirror).
        generic = db.fetchone(
            "SELECT provider, namespace, repo_name, external_iid,"
            " created_by_id, updated_by_id FROM git_code_review_links"
            " WHERE id = %s", (link_id,))
        assert generic is not None
        assert generic["provider"] == "github"
        assert generic["namespace"] == "acme"
        assert generic["repo_name"] == "web"
        assert generic["external_iid"] == str(number)
        assert str(generic["created_by_id"]) == owner_id
        assert generic["updated_by_id"] is None
        legacy = db.fetchone(
            "SELECT count(*) AS n FROM github_pull_request_links"
            " WHERE repo_owner = 'acme' AND repo_name = 'web'"
            " AND pr_number = %s", (number,))
        assert legacy["n"] == 0

        listed = api.get(url).json()
        assert listed["total_results"] == 1
        assert listed["results"][0]["id"] == link_id

        # Relink on the same issue is 200 with the same id and stamps
        # updated_by on the generic row.
        response = api.post(url, json=payload)
        assert response.status_code == 200, response.text
        assert response.json()["id"] == link_id
        relinked = db.fetchone(
            "SELECT updated_by_id FROM git_code_review_links WHERE id = %s",
            (link_id,))
        assert str(relinked["updated_by_id"]) == owner_id

        # Same PR on another issue is a 409 naming the owner.
        response = api.post(
            _sub_url(world, sibling["id"], "github", "pull-requests"),
            json=payload)
        assert response.status_code == 409, response.text
        assert response.json() == {
            "error": f"This pull request is already linked to issue {issue_id}."
        }

        # Validation rules and PB pins.
        for body in ({}, {"url": "not-a-url"}, {"url": None}):
            response = api.post(url, json=body)
            assert response.status_code == 400, (body, response.text)
            assert response.json() == {
                "error": "A valid github.com pull request URL is required."}
        for bad in (5, {"a": 1}):
            response = api.post(url, json={"url": bad})
            assert response.status_code == 500, (bad, response.text)
            assert response.json() == SERVER_ERROR
        response = api.post(url, json=[1])
        assert response.status_code == 500, response.text
        assert response.json() == SERVER_ERROR

        missing = _sub_url(
            world, str(uuid.uuid4()), "github", "pull-requests")
        response = api.post(
            missing, json={"url": "https://github.com/acme/web/pull/9399"})
        assert response.status_code == 404, response.text
        assert response.json() == WORK_ITEM_NOT_FOUND

        # Permission outcomes for writes.
        write_body = {"url": "https://github.com/acme/web/pull/9398"}
        response = guest_client.post(url, json=write_body)
        assert response.status_code == 403, response.text
        assert response.json() == GATE_DENIED

        wsadmin, wsadmin_client = _member_client(
            seeder, settings, world, workspace_role=20, project_role=5)
        member, member_client = _member_client(
            seeder, settings, world, workspace_role=15, project_role=15)
        nonmember, nonmember_client = _member_client(
            seeder, settings, world, workspace_role=15, project_role=None)
        extra_clients.extend([wsadmin_client, member_client, nonmember_client])
        for client in (wsadmin_client, nonmember_client):
            response = client.post(url, json=write_body)
            assert response.status_code == 403, response.text
            assert response.json() == GATE_DENIED

        response = member_client.post(url, json=write_body)
        assert response.status_code == 201, response.text
        member_link = response.json()["id"]
        response = guest_client.delete(
            _sub_url(world, issue_id, "github", "pull-requests", member_link))
        assert response.status_code == 403, response.text
        response = member_client.delete(
            _sub_url(world, issue_id, "github", "pull-requests", member_link))
        assert response.status_code == 204, response.text

        # Destroy soft-deletes the generic row and stamps updated_by.
        response = api.delete(
            _sub_url(world, issue_id, "github", "pull-requests", link_id))
        assert response.status_code == 204, response.text
        assert response.content == b""
        after = db.fetchone(
            "SELECT deleted_at, updated_by_id FROM git_code_review_links"
            " WHERE id = %s", (link_id,))
        assert after["deleted_at"] is not None
        assert str(after["updated_by_id"]) == owner_id
        assert api.get(url).json()["total_results"] == 0
        response = api.delete(
            _sub_url(world, issue_id, "github", "pull-requests", link_id))
        assert response.status_code == 404, response.text
        assert response.json() == NOT_FOUND
    finally:
        for client in extra_clients:
            client.close()

    _archive_project(seeder, world["project"]["id"])
    try:
        _assert_archived(
            api.post(url, json={"url": "https://github.com/acme/web/pull/9397"}),
            world["project"]["identifier"],
        )
        _assert_archived(
            api.delete(
                _sub_url(world, issue_id, "github", "pull-requests",
                         str(uuid.uuid4()))),
            world["project"]["identifier"],
        )
    finally:
        _unarchive_project(seeder, world["project"]["id"])


# ---------------------------------------------------------------------------
# code_review_link.* (v1)
# ---------------------------------------------------------------------------

def test_v1_review_link_list_shape_permissions_isolation_and_probe(
    api, world, seeder, settings, guest_client, other_api, db
):
    ws_id = world["workspace"]["id"]
    pid = world["project"]["id"]
    issue_id = world["issue"]["id"]
    link = seeder.create_code_review_link(ws_id, pid, issue_id, external_iid="7")
    url = _sub_url(world, issue_id, "code-reviews")
    extra_clients = []
    try:
        response = api.get(url)
        assert response.status_code == 200, response.text
        body = response.json()
        assert set(body) == ENVELOPE_KEYS
        assert body["total_results"] == 1
        row = body["results"][0]
        assert set(row) == REVIEW_LINK_KEYS
        assert row["id"] == link["id"]
        assert row["issue"] == issue_id
        assert row["provider"] == "github"
        assert row["host_url"] == "https://github.com"
        assert row["namespace"] == "contract-owner"
        assert row["repo_name"] == "contract-repo"
        assert row["external_iid"] == "7"
        assert row["url"] == (
            "https://github.com/contract-owner/contract-repo/pull/7")
        assert row["title"] == "Contract review"
        assert row["state"] == "open"
        assert row["merged"] is False
        assert row["draft"] is False
        assert row["remote_updated_at"] is None
        assert row["metadata"] == {}
        assert row["created_by"] is None

        response = guest_client.get(url)
        assert response.status_code == 200, response.text

        wsadmin, wsadmin_client = _member_client(
            seeder, settings, world, workspace_role=20, project_role=5)
        member, member_client = _member_client(
            seeder, settings, world, workspace_role=15, project_role=15)
        nonmember, nonmember_client = _member_client(
            seeder, settings, world, workspace_role=15, project_role=None)
        extra_clients.extend([wsadmin_client, member_client, nonmember_client])
        assert wsadmin_client.get(url).status_code == 200
        assert member_client.get(url).status_code == 200
        response = nonmember_client.get(url)
        assert response.status_code == 403, response.text
        assert response.json() == GATE_DENIED

        response = other_api.get(url)
        assert response.status_code == 403, response.text

        if dbstats.available(db):
            _last, queries, median_ms, samples = _measure(api, url, db)
            print(
                f"PILOT_MEASURE v1_code_review_link_list queries={queries} "
                f"median_ms={median_ms:.1f} samples={samples}"
            )
            assert queries > 0
            assert queries <= 200, queries
            assert median_ms <= 5000.0, median_ms
    finally:
        for client in extra_clients:
            client.close()

    _archive_project(seeder, pid)
    try:
        _assert_archived(api.get(url), world["project"]["identifier"])
    finally:
        _unarchive_project(seeder, pid)


def test_v1_review_link_create_relink_conflict_validation_and_delete(
    api, world, seeder, settings, guest_client, db
):
    issue_id = world["issue"]["id"]
    owner_id = world["owner"]["id"]
    iid = 9401
    url = _sub_url(world, issue_id, "code-reviews")
    sibling = _create(api, world, "I09 Review Sibling")
    extra_clients = []
    try:
        payload = {
            "provider": "github",
            "host_url": "https://github.com",
            "namespace": "acme",
            "repo_name": "web",
            "repo_external_id": "",
            "external_id": f"mr-{iid}",
            "external_iid": str(iid),
            "url": f"https://github.com/acme/web/pull/{iid}",
            "title": "Review me",
            "state": "open",
            "merged": False,
            "draft": False,
        }
        response = api.post(url, json=payload)
        assert response.status_code == 201, response.text
        created = response.json()
        assert set(created) == REVIEW_LINK_KEYS
        assert created["issue"] == issue_id
        assert created["provider"] == "github"
        assert created["host_url"] == "https://github.com"
        assert created["namespace"] == "acme"
        assert created["repo_name"] == "web"
        assert created["external_iid"] == str(iid)
        assert created["url"] == f"https://github.com/acme/web/pull/{iid}"
        assert created["title"] == ""
        assert created["state"] == "open"
        assert created["merged"] is False
        assert created["draft"] is False
        assert created["created_by"] == owner_id
        link_id = created["id"]

        stored = db.fetchone(
            "SELECT created_by_id, updated_by_id, deleted_at"
            " FROM git_code_review_links WHERE id = %s", (link_id,))
        assert str(stored["created_by_id"]) == owner_id
        assert stored["updated_by_id"] is None
        assert stored["deleted_at"] is None
        assert api.get(url).json()["total_results"] == 1

        response = api.post(url, json=payload)
        assert response.status_code == 200, response.text
        assert response.json()["id"] == link_id

        response = api.post(
            _sub_url(world, sibling["id"], "code-reviews"), json=payload)
        assert response.status_code == 409, response.text
        assert response.json() == {
            "error": f"This code review is already linked to issue {issue_id}."
        }

        for body in ({}, {"url": "not-a-url"}, {"url": None}):
            response = api.post(url, json=body)
            assert response.status_code == 400, (body, response.text)
            assert response.json() == {
                "error": "A supported GitHub pull request or GitLab merge "
                "request URL is required."}
        for bad in (5, {"a": 1}):
            response = api.post(url, json={"url": bad})
            assert response.status_code == 500, (bad, response.text)
            assert response.json() == SERVER_ERROR
        response = api.post(url, json=[1])
        assert response.status_code == 500, response.text
        assert response.json() == SERVER_ERROR

        missing = _sub_url(world, str(uuid.uuid4()), "code-reviews")
        response = api.post(
            missing,
            json={"url": "https://github.com/acme/web/pull/9499"})
        assert response.status_code == 404, response.text
        assert response.json() == WORK_ITEM_NOT_FOUND

        write_body = {"url": "https://github.com/acme/web/pull/9498"}
        response = guest_client.post(url, json=write_body)
        assert response.status_code == 403, response.text
        assert response.json() == GATE_DENIED

        wsadmin, wsadmin_client = _member_client(
            seeder, settings, world, workspace_role=20, project_role=5)
        member, member_client = _member_client(
            seeder, settings, world, workspace_role=15, project_role=15)
        nonmember, nonmember_client = _member_client(
            seeder, settings, world, workspace_role=15, project_role=None)
        extra_clients.extend([wsadmin_client, member_client, nonmember_client])
        for client in (wsadmin_client, nonmember_client):
            response = client.post(url, json=write_body)
            assert response.status_code == 403, response.text
            assert response.json() == GATE_DENIED
        response = member_client.post(url, json=write_body)
        assert response.status_code == 201, response.text
        member_link = response.json()["id"]
        response = member_client.delete(
            _sub_url(world, issue_id, "code-reviews", member_link))
        assert response.status_code == 204, response.text

        response = api.delete(_sub_url(world, issue_id, "code-reviews", link_id))
        assert response.status_code == 204, response.text
        assert response.content == b""
        after = db.fetchone(
            "SELECT deleted_at FROM git_code_review_links WHERE id = %s",
            (link_id,))
        assert after["deleted_at"] is not None
        assert api.get(url).json()["total_results"] == 0
        response = api.delete(_sub_url(world, issue_id, "code-reviews", link_id))
        assert response.status_code == 404, response.text
        assert response.json() == NOT_FOUND
    finally:
        for client in extra_clients:
            client.close()

    _archive_project(seeder, world["project"]["id"])
    try:
        _assert_archived(
            api.post(
                url,
                json={"url": "https://github.com/acme/web/pull/9497"}),
            world["project"]["identifier"],
        )
        _assert_archived(
            api.delete(
                _sub_url(world, issue_id, "code-reviews", str(uuid.uuid4()))),
            world["project"]["identifier"],
        )
    finally:
        _unarchive_project(seeder, world["project"]["id"])


# ---------------------------------------------------------------------------
# read probes: relations and workpad
# ---------------------------------------------------------------------------

def test_v1_relation_and_workpad_read_probes(api, world, db):
    if not dbstats.available(db):
        pytest.skip("pg_stat_statements not preloaded")
    issue_id = world["issue"]["id"]
    for name, url in (
        ("v1_relation_list", _sub_url(world, issue_id, "relations")),
        ("v1_workpad_get", _sub_url(world, issue_id, "workpad")),
    ):
        _last, queries, median_ms, samples = _measure(api, url, db)
        print(
            f"PILOT_MEASURE {name} queries={queries} "
            f"median_ms={median_ms:.1f} samples={samples}"
        )
        assert queries > 0
        assert queries <= 200, (name, queries)
        assert median_ms <= 5000.0, (name, median_ms)

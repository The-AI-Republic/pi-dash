"""I-11 coverage: pin today's v1 label behaviour before the family moves
onto shared operations.

Covers ``label.list``, ``label.get``, ``label.create``, ``label.update``
(PATCH) and ``label.delete`` on api-v1: response shapes, ordering, the
envelope and paging, permission outcomes per role, archived-project
behaviour, validation, the ported-bug arms (PB-1958..PB-1961 and the
project-null UniqueValidator scope), error precedence (gate before query
parsing, row lookup before validation) and query count/timing for the
reads.

The query-count and timing probes print ``LABEL_MEASURE`` lines and assert
only generous ceilings, so the same tests stay green once the operation
changes the query plan.
"""

import threading
import time
import uuid
from concurrent.futures import ThreadPoolExecutor

import httpx
import pytest

from _harness import dbstats

from .conftest import ENVELOPE_KEYS, item_url

pytestmark = pytest.mark.contract

LABEL_KEYS = {
    "id", "created_at", "updated_at", "deleted_at", "name", "description",
    "color", "sort_order", "external_source", "external_id", "created_by",
    "updated_by", "workspace", "project", "parent",
}
UNAUTHENTICATED = {"detail": "Authentication credentials were not provided."}
INVALID_TOKEN = {"detail": "Given API token is not valid"}
DENIED = {"detail": "You do not have permission to perform this action."}
NOT_FOUND = {"error": "The requested resource does not exist."}
PROJECT_NOT_FOUND = {"detail": "Project not found"}
PAYLOAD_INVALID = {"error": "The payload is not valid"}
NAME_UNIQUE = {"name": ["label with this name already exists."]}


def label_url(world, label_id=None):
    base = item_url(world, "labels")
    return base if label_id is None else f"{base}{label_id}/"


def _create(api, world, **body):
    resp = api.post(label_url(world), json=body)
    assert resp.status_code == 201, resp.text
    return resp.json()


@pytest.fixture()
def label_roles(seeder, settings, world, db):
    """Extra principals for the v1 label permission matrix:

    * ``member``: workspace MEMBER + project MEMBER (15).
    * ``wsadmin``: workspace ADMIN, no project membership.
    * ``projadmin_guestws``: project ADMIN (20), workspace GUEST (5).
    * ``inactive``: active member whose user row is deactivated after the
      token is minted (token auth refuses).
    """
    handles = {}

    def mk(ws_role=None, proj_role=None, inactive=False):
        user = seeder.create_user()
        if ws_role is not None:
            seeder.create_workspace_member(
                world["workspace"]["id"], user["id"], role=ws_role)
        if proj_role is not None:
            seeder.create_project_member(
                world["workspace"]["id"], world["project"]["id"], user["id"],
                role=proj_role,
            )
        token = seeder.create_api_token(user["id"], world["workspace"]["id"])
        if inactive:
            db.execute(
                "UPDATE users SET is_active = false WHERE id = %s",
                (user["id"],),
            )
        return httpx.Client(
            base_url=settings.base_url, timeout=30,
            headers={"X-Api-Key": token["token"]},
        )

    handles["member"] = mk(ws_role=15, proj_role=15)
    handles["wsadmin"] = mk(ws_role=20, proj_role=None)
    handles["projadmin_guestws"] = mk(ws_role=5, proj_role=20)
    handles["inactive"] = mk(ws_role=15, proj_role=15, inactive=True)
    yield handles
    for handle in handles.values():
        handle.close()


def _set_created_at(db, rows):
    """rows: list of (label_id, iso_timestamp)."""
    for label_id, ts in rows:
        db.execute(
            "UPDATE labels SET created_at = %s WHERE id = %s", (ts, label_id)
        )


# ---------------------------------------------------------------------------
# label.list / label.get
# ---------------------------------------------------------------------------

def test_v1_label_list_shape_order_and_paging(api, world, db):
    oldest = _create(api, world, name="Oldest", color="#111")["id"]
    middle = _create(api, world, name="Middle", color="#222")["id"]
    newest = _create(api, world, name="Newest", color="#333")["id"]
    gone = _create(api, world, name="Gone", color="#444")["id"]
    _set_created_at(db, [
        (oldest, "2021-01-01T00:00:00+00:00"),
        (middle, "2021-01-02T00:00:00+00:00"),
        (newest, "2021-01-03T00:00:00+00:00"),
    ])
    db.execute("UPDATE labels SET deleted_at = now() WHERE id = %s", (gone,))

    resp = api.get(label_url(world))
    assert resp.status_code == 200, resp.text
    body = resp.json()
    assert set(body) == ENVELOPE_KEYS
    assert body["total_results"] == 3
    assert set(body["results"][0]) == LABEL_KEYS
    ids = [row["id"] for row in body["results"]]
    assert ids == [newest, middle, oldest]
    assert gone not in ids

    # PB-1958: the list ignores ?order_by= and stays -created_at.
    reordered = api.get(label_url(world) + "?order_by=name")
    assert reordered.status_code == 200
    assert [row["id"] for row in reordered.json()["results"]] == ids

    # Per-page window with cursor.
    paged = api.get(label_url(world) + "?per_page=2")
    assert paged.status_code == 200, paged.text
    page_body = paged.json()
    assert page_body["total_results"] == 3
    assert [row["id"] for row in page_body["results"]] == [newest, middle]
    assert page_body["next_cursor"] is not None


def test_v1_label_list_permissions_and_gate_precedence(
    api, anon, guest_client, world, other_world, other_api, label_roles, db,
):
    label_id = _create(api, world, name="Visible")["id"]

    for name in ("member", "projadmin_guestws"):
        resp = label_roles[name].get(label_url(world))
        assert resp.status_code == 200, (name, resp.text)
        assert {row["id"] for row in resp.json()["results"]} == {label_id}
    guest_resp = guest_client.get(label_url(world))
    assert guest_resp.status_code == 200, guest_resp.text
    assert guest_resp.json()["total_results"] == 1

    denied = label_roles["wsadmin"].get(label_url(world))
    assert denied.status_code == 403 and denied.json() == DENIED
    denied = label_roles["inactive"].get(label_url(world))
    assert denied.status_code == 403 and denied.json() == INVALID_TOKEN
    anon_resp = anon.get(label_url(world))
    assert anon_resp.status_code == 401
    assert anon_resp.json() == UNAUTHENTICATED

    # Another tenant's token on this workspace's route is denied, not a list.
    denied = other_api.get(label_url(world))
    assert denied.status_code == 403 and denied.json() == DENIED

    # Gate before query parsing: a denied caller with a bad per_page still
    # gets 403; an allowed caller gets the paginator's 400.
    bad = label_url(world) + "?per_page=abc"
    denied = label_roles["wsadmin"].get(bad)
    assert denied.status_code == 403 and denied.json() == DENIED
    too_big = label_url(world) + "?per_page=1001"
    denied = label_roles["wsadmin"].get(too_big)
    assert denied.status_code == 403 and denied.json() == DENIED
    invalid = api.get(bad)
    assert invalid.status_code == 400
    assert invalid.json() == {"detail": "Invalid per_page parameter."}
    invalid = api.get(too_big)
    assert invalid.status_code == 400
    assert invalid.json() == {
        "detail": "Invalid per_page value. Cannot exceed 1000."}

    # Unknown identifier: the project rewrite 404s.
    slug = world["workspace"]["slug"]
    miss = api.get(
        f"/api/v1/workspaces/{slug}/projects/NOPE-{uuid.uuid4().hex[:6]}"
        f"/labels/"
    )
    assert miss.status_code == 404 and miss.json() == PROJECT_NOT_FOUND
    # Unknown UUID passes rewrite and fails the project-membership gate.
    miss_uuid = api.get(
        f"/api/v1/workspaces/{slug}/projects/{uuid.uuid4()}/labels/"
    )
    assert miss_uuid.status_code == 403 and miss_uuid.json() == DENIED

    # Archived project: list is empty 200 (label_scope's live-project
    # filter), detail misses.
    db.execute(
        "UPDATE projects SET archived_at = now() WHERE id = %s",
        (world["project"]["id"],),
    )
    archived = api.get(label_url(world))
    assert archived.status_code == 200
    assert archived.json()["total_results"] == 0
    gone = api.get(label_url(world, label_id))
    assert gone.status_code == 404 and gone.json() == NOT_FOUND

    # Tenant isolation: the foreign label id is not readable here.
    other_label = _create(other_api, other_world, name="Foreign")["id"]
    foreign = api.get(label_url(world, other_label))
    assert foreign.status_code == 404 and foreign.json() == NOT_FOUND


def test_v1_label_get_shape_and_permissions(
    api, anon, guest_client, world, other_world, other_api, label_roles,
    seeder, db,
):
    created = _create(
        api, world, name="Detail", color="#abcdef", description="desc",
        external_source="src", external_id="ext",
    )
    label_id = created["id"]

    resp = api.get(label_url(world, label_id))
    assert resp.status_code == 200, resp.text
    body = resp.json()
    assert set(body) == LABEL_KEYS
    assert body["id"] == label_id
    assert body["name"] == "Detail"
    assert body["color"] == "#abcdef"
    assert body["description"] == "desc"
    assert body["external_source"] == "src"
    assert body["external_id"] == "ext"
    assert body["sort_order"] == 65535.0
    assert body["workspace"] == world["workspace"]["id"]
    assert body["project"] == world["project"]["id"]
    assert body["parent"] is None
    assert body["deleted_at"] is None
    assert body["created_by"] == world["owner"]["id"]
    assert body["updated_by"] is None

    for name in ("member", "projadmin_guestws"):
        ok = label_roles[name].get(label_url(world, label_id))
        assert ok.status_code == 200, (name, ok.text)
    assert guest_client.get(label_url(world, label_id)).status_code == 200

    denied = label_roles["wsadmin"].get(label_url(world, label_id))
    assert denied.status_code == 403 and denied.json() == DENIED
    denied = label_roles["inactive"].get(label_url(world, label_id))
    assert denied.status_code == 403 and denied.json() == INVALID_TOKEN
    anon_resp = anon.get(label_url(world, label_id))
    assert anon_resp.status_code == 401
    assert anon_resp.json() == UNAUTHENTICATED

    unknown = api.get(label_url(world, str(uuid.uuid4())))
    assert unknown.status_code == 404 and unknown.json() == NOT_FOUND

    # A label of another project (same tenant) is not reachable through
    # this project's route.
    other_project = seeder.create_project(world["workspace"]["id"])
    other_label = seeder.create_label(
        world["workspace"]["id"], other_project["id"], name="OtherProject")
    resp = api.get(label_url(world, other_label["id"]))
    assert resp.status_code == 404 and resp.json() == NOT_FOUND

    # Tenant isolation: foreign label id is 404 through this route.
    foreign_label = _create(other_api, other_world, name="Foreign")["id"]
    resp = api.get(label_url(world, foreign_label))
    assert resp.status_code == 404 and resp.json() == NOT_FOUND


def test_v1_label_timezone_validation(api, world, db):
    owner = world["owner"]["id"]
    try:
        db.execute(
            "UPDATE users SET user_timezone = %s WHERE id = %s",
            ("Not/AZone", owner),
        )
        resp = api.get(label_url(world))
        assert resp.status_code == 400, resp.text
        assert resp.json() == {"error": "The required key does not exist."}
    finally:
        db.execute(
            "UPDATE users SET user_timezone = 'UTC' WHERE id = %s", (owner,)
        )


# ---------------------------------------------------------------------------
# label.create
# ---------------------------------------------------------------------------

def test_v1_label_create_success_and_validation(api, world, other_api,
                                                other_world, seeder, db):
    created = api.post(
        label_url(world),
        json={
            "name": "  Alpha  ", "color": " #abc ", "description": "desc",
            "external_source": "src", "external_id": "ext-1",
            "sort_order": 42.5, "id": str(uuid.uuid4()),
            "workspace": str(uuid.uuid4()), "unknown": "ignored",
        },
    )
    assert created.status_code == 201, created.text
    alpha = created.json()
    assert set(alpha) == LABEL_KEYS
    assert alpha["name"] == "Alpha"
    assert alpha["color"] == "#abc"
    assert alpha["description"] == "desc"
    assert alpha["external_source"] == "src"
    assert alpha["external_id"] == "ext-1"
    assert alpha["sort_order"] == 42.5  # first label keeps explicit value
    assert alpha["parent"] is None
    assert alpha["workspace"] == world["workspace"]["id"]
    assert alpha["project"] == world["project"]["id"]
    assert alpha["created_by"] == world["owner"]["id"]
    assert alpha["updated_by"] is None
    assert alpha["deleted_at"] is None

    # PB-1961: once the project has labels, Label.save overwrites the
    # supplied sort_order with max+10000 (and the default when omitted).
    second = api.post(
        label_url(world), json={"name": "Beta", "sort_order": 7.0})
    assert second.status_code == 201, second.text
    assert second.json()["sort_order"] == 10042.5
    third = api.post(label_url(world), json={"name": "Gamma"})
    assert third.status_code == 201, third.text
    assert third.json()["sort_order"] == 20042.5

    # Default 65535 on an empty project (other tenant's fresh world).
    empty = other_api.post(label_url(other_world), json={"name": "Default"})
    assert empty.status_code == 201, empty.text
    assert empty.json()["sort_order"] == 65535.0
    assert empty.json()["color"] == ""
    assert empty.json()["description"] == ""

    # parent set, blank and explicit null.
    child = api.post(
        label_url(world), json={"name": "Child", "parent": alpha["id"]})
    assert child.status_code == 201, child.text
    assert child.json()["parent"] == alpha["id"]
    blank_parent = api.post(
        label_url(world), json={"name": "BlankParent", "parent": ""})
    assert blank_parent.status_code == 201, blank_parent.text
    assert blank_parent.json()["parent"] is None
    null_parent = api.post(
        label_url(world), json={"name": "NullParent", "parent": None})
    assert null_parent.status_code == 201, null_parent.text
    assert null_parent.json()["parent"] is None

    # Field validation.
    def bad(body, expected, *, raw=None):
        if raw is not None:
            resp = api.post(
                label_url(world), content=raw,
                headers={"content-type": "application/json"},
            )
        else:
            resp = api.post(label_url(world), json=body)
        assert resp.status_code == 400, (body, resp.text)
        assert resp.json() == expected, (body, resp.text)

    bad({}, {"name": ["This field is required."]})
    bad({"name": "   "}, {"name": ["This field may not be blank."]})
    bad({"name": None}, {"name": ["This field may not be null."]})
    bad({"name": ["x"]}, {"name": ["Not a valid string."]})
    bad({"name": "n" * 256}, {
        "name": ["Ensure this field has no more than 255 characters."]})
    bad({"name": "c1", "color": None},
        {"color": ["This field may not be null."]})
    bad({"name": "c1", "color": "c" * 256},
        {"color": ["Ensure this field has no more than 255 characters."]})
    bad({"name": "s1", "sort_order": "abc"},
        {"sort_order": ["A valid number is required."]})
    bad({"name": "s1", "sort_order": None},
        {"sort_order": ["This field may not be null."]})
    bad({"name": "p1", "parent": "nope"},
        {"parent": ["\u201cnope\u201d is not a valid UUID."]})
    missing_parent = str(uuid.uuid4())
    bad({"name": "p1", "parent": missing_parent},
        {"parent": [f'Invalid pk "{missing_parent}" - object does not exist.']})
    bad(None, {"non_field_errors": ["No data provided"]}, raw="null")
    bad(None, {"non_field_errors": [
        "Invalid data. Expected a dictionary, but got list."]}, raw="[1]")

    # Within-project exact-name clash: uncaught IntegrityError arm -> 409
    # reporting the existing row's id (PB-1959 happy arm).
    dup = api.post(label_url(world), json={"name": "Alpha"})
    assert dup.status_code == 409, dup.text
    assert dup.json() == {
        "error": "Label with the same name already exists in the project",
        "id": alpha["id"],
    }
    # Case-different name is a distinct name in the v1 project constraint.
    case_diff = api.post(label_url(world), json={"name": "alpha"})
    assert case_diff.status_code == 201, case_diff.text

    # The project-null UniqueValidator scope: a null-project label with
    # the same exact name is a field error even though the new label is
    # created inside a project.
    seeder.create_label(world["workspace"]["id"], None, name="NullOnly")
    bad({"name": "NullOnly"}, NAME_UNIQUE)

    # External-pair duplicate: 409 naming the existing row.
    ext = api.post(label_url(world), json={
        "name": "ExtA", "external_source": "s1", "external_id": "e1"})
    assert ext.status_code == 201, ext.text
    dup_ext = api.post(label_url(world), json={
        "name": "ExtB", "external_source": "s1", "external_id": "e1"})
    assert dup_ext.status_code == 409, dup_ext.text
    assert dup_ext.json() == {
        "error": "Label with the same external id and external source already exists",
        "id": ext.json()["id"],
    }


def test_v1_label_create_permissions(api, anon, guest_client, world,
                                            label_roles, db):
    def post(client, body, **kwargs):
        return client.post(label_url(world), json=body, **kwargs)

    ok = post(api, {"name": "AdminMade"})
    assert ok.status_code == 201, ok.text
    # v1 ProjectEntity allows project MEMBER (15) and project ADMIN (20)
    # writes (drift against web's ADMIN decorator).
    ok = post(label_roles["member"], {"name": "MemberMade"})
    assert ok.status_code == 201, ok.text
    ok = post(label_roles["projadmin_guestws"], {"name": "ProjAdminMade"})
    assert ok.status_code == 201, ok.text

    denied = post(guest_client, {"name": "GuestMade"})
    assert denied.status_code == 403 and denied.json() == DENIED
    denied = post(label_roles["wsadmin"], {"name": "WsAdminMade"})
    assert denied.status_code == 403 and denied.json() == DENIED
    denied = post(label_roles["inactive"], {"name": "InactiveMade"})
    assert denied.status_code == 403 and denied.json() == INVALID_TOKEN
    anon_resp = anon.post(label_url(world), json={"name": "AnonMade"})
    assert anon_resp.status_code == 401
    assert anon_resp.json() == UNAUTHENTICATED

    # Gate before body parsing/validation.
    for client in (guest_client, label_roles["wsadmin"]):
        resp = client.post(
            label_url(world), content="{bad",
            headers={"content-type": "application/json"},
        )
        assert resp.status_code == 403, resp.text

    # Archived project: create has no archived check.
    db.execute(
        "UPDATE projects SET archived_at = now() WHERE id = %s",
        (world["project"]["id"],),
    )
    archived = post(api, {"name": "ArchivedMade"})
    assert archived.status_code == 201, archived.text


# ---------------------------------------------------------------------------
# label.update (PATCH)
# ---------------------------------------------------------------------------

def test_v1_label_patch_semantics(api, world, seeder, db):
    base = _create(
        api, world, name="PatchBase", color="#111", description="orig",
        external_source="es", external_id="ei",
    )["id"]

    resp = api.patch(label_url(world, base), json={"name": "PatchNew"})
    assert resp.status_code == 200, resp.text
    body = resp.json()
    assert set(body) == LABEL_KEYS
    assert body["name"] == "PatchNew"
    assert body["color"] == "#111"
    assert body["description"] == "orig"
    assert body["external_source"] == "es"
    assert body["external_id"] == "ei"
    assert body["sort_order"] == 65535.0
    assert body["updated_by"] == world["owner"]["id"]

    # Empty PATCH is a no-op 200.
    noop = api.patch(label_url(world, base), json={})
    assert noop.status_code == 200 and noop.json()["name"] == "PatchNew"

    # parent set / null / "" clears.
    parent = _create(api, world, name="PatchParent")["id"]
    resp = api.patch(label_url(world, base), json={"parent": parent})
    assert resp.status_code == 200 and resp.json()["parent"] == parent
    resp = api.patch(label_url(world, base), json={"parent": None})
    assert resp.status_code == 200 and resp.json()["parent"] is None
    resp = api.patch(label_url(world, base), json={"parent": parent})
    assert resp.status_code == 200 and resp.json()["parent"] == parent
    resp = api.patch(label_url(world, base), json={"parent": ""})
    assert resp.status_code == 200 and resp.json()["parent"] is None

    # Other writable fields update and persist.
    resp = api.patch(label_url(world, base), json={
        "color": "#222", "description": "new",
        "external_source": "es2", "external_id": "ei2",
    })
    assert resp.status_code == 200, resp.text
    body = resp.json()
    assert body["color"] == "#222"
    assert body["description"] == "new"
    assert body["external_source"] == "es2"
    assert body["external_id"] == "ei2"

    # Same name on itself is allowed.
    resp = api.patch(label_url(world, base), json={"name": "PatchNew"})
    assert resp.status_code == 200 and resp.json()["name"] == "PatchNew"

    # PB-1960: renaming onto another live label in the same project skips
    # the null-project UniqueValidator and hits the constraint -> generic
    # 400 payload-not-valid.
    other = _create(api, world, name="OtherName")["id"]
    resp = api.patch(label_url(world, other), json={"name": "PatchNew"})
    assert resp.status_code == 400 and resp.json() == PAYLOAD_INVALID

    # Null-project exact-name clash is the UniqueValidator field error.
    seeder.create_label(world["workspace"]["id"], None, name="NullPatch")
    resp = api.patch(label_url(world, other), json={"name": "NullPatch"})
    assert resp.status_code == 400 and resp.json() == NAME_UNIQUE

    # External-pair duplicate on PATCH reports the PATCHED row's id.
    ext = _create(api, world, name="ExtC",
                  external_source="s3", external_id="e3")["id"]
    resp = api.patch(label_url(world, other), json={
        "external_source": "s3", "external_id": "e3"})
    assert resp.status_code == 409, resp.text
    assert resp.json() == {
        "error": "Label with the same external id and external source already exists",
        "id": other,
    }

    # Field validation on PATCH.
    resp = api.patch(label_url(world, other), json={"parent": "bad"})
    assert resp.status_code == 400
    assert resp.json() == {"parent": ["\u201cbad\u201d is not a valid UUID."]}
    missing_parent = str(uuid.uuid4())
    resp = api.patch(
        label_url(world, other), json={"parent": missing_parent})
    assert resp.status_code == 400
    assert resp.json() == {
        "parent": [f'Invalid pk "{missing_parent}" - object does not exist.']}
    resp = api.patch(label_url(world, other), json={"name": "   "})
    assert resp.status_code == 400
    assert resp.json() == {"name": ["This field may not be blank."]}
    resp = api.patch(label_url(world, other), json={"name": None})
    assert resp.status_code == 400
    assert resp.json() == {"name": ["This field may not be null."]}

    # Row lookup precedes validation: an unknown pk 404s even with an
    # invalid body.
    missing = str(uuid.uuid4())
    resp = api.patch(label_url(world, missing), json={"name": ["x"]})
    assert resp.status_code == 404 and resp.json() == NOT_FOUND
    resp = api.patch(label_url(world, missing), json={"name": "NullPatch"})
    assert resp.status_code == 404 and resp.json() == NOT_FOUND


def test_v1_label_patch_permissions(api, anon, guest_client, world,
                                    other_api, label_roles, db):
    base = _create(api, world, name="PatchPerm")["id"]

    ok = label_roles["member"].patch(
        label_url(world, base), json={"color": "#111"})
    assert ok.status_code == 200, ok.text
    ok = label_roles["projadmin_guestws"].patch(
        label_url(world, base), json={"color": "#222"})
    assert ok.status_code == 200, ok.text

    denied = guest_client.patch(label_url(world, base), json={"color": "#333"})
    assert denied.status_code == 403 and denied.json() == DENIED
    denied = label_roles["wsadmin"].patch(
        label_url(world, base), json={"color": "#333"})
    assert denied.status_code == 403 and denied.json() == DENIED
    denied = label_roles["inactive"].patch(
        label_url(world, base), json={"color": "#333"})
    assert denied.status_code == 403 and denied.json() == INVALID_TOKEN
    anon_resp = anon.patch(label_url(world, base), json={"color": "#333"})
    assert anon_resp.status_code == 401
    assert anon_resp.json() == UNAUTHENTICATED
    denied = other_api.patch(label_url(world, base), json={"color": "#333"})
    assert denied.status_code == 403 and denied.json() == DENIED

    resp = guest_client.patch(
        label_url(world, base), content="{bad",
        headers={"content-type": "application/json"})
    assert resp.status_code == 403

    # Archived project: the scoped row lookup misses -> 404.
    db.execute(
        "UPDATE projects SET archived_at = now() WHERE id = %s",
        (world["project"]["id"],),
    )
    gone = api.patch(label_url(world, base), json={"color": "#444"})
    assert gone.status_code == 404 and gone.json() == NOT_FOUND


# ---------------------------------------------------------------------------
# label.delete
# ---------------------------------------------------------------------------

def test_v1_label_delete_semantics(api, world, other_world, other_api, db):
    label_id = _create(api, world, name="DeleteMe")["id"]
    resp = api.delete(label_url(world, label_id))
    assert resp.status_code == 204, resp.text
    assert resp.content == b""
    row = db.fetchone(
        "SELECT deleted_at, updated_by_id FROM labels WHERE id = %s",
        (label_id,),
    )
    assert row["deleted_at"] is not None
    assert str(row["updated_by_id"]) == world["owner"]["id"]
    assert api.get(label_url(world, label_id)).status_code == 404
    assert label_id not in [
        r["id"] for r in api.get(label_url(world)).json()["results"]]
    again = api.delete(label_url(world, label_id))
    assert again.status_code == 404 and again.json() == NOT_FOUND
    unknown = api.delete(label_url(world, str(uuid.uuid4())))
    assert unknown.status_code == 404 and unknown.json() == NOT_FOUND

    # Cross-tenant id through this route is a scope miss.
    foreign = _create(other_api, other_world, name="NotOurs")["id"]
    alien = api.delete(label_url(world, foreign))
    assert alien.status_code == 404 and alien.json() == NOT_FOUND

    # Archived project: lookup misses -> 404 and the row survives.
    arch = _create(api, world, name="ArchDelete")["id"]
    try:
        db.execute(
            "UPDATE projects SET archived_at = now() WHERE id = %s",
            (world["project"]["id"],),
        )
        gone = api.delete(label_url(world, arch))
        assert gone.status_code == 404 and gone.json() == NOT_FOUND
        row = db.fetchone(
            "SELECT deleted_at FROM labels WHERE id = %s", (arch,))
        assert row["deleted_at"] is None
    finally:
        db.execute(
            "UPDATE projects SET archived_at = NULL WHERE id = %s",
            (world["project"]["id"],),
        )


def test_v1_label_delete_permissions(api, anon, guest_client, world,
                                     other_api, label_roles, db):
    for_member = _create(api, world, name="MemberDelete")["id"]
    for_projadmin = _create(api, world, name="ProjAdminDelete")["id"]
    keep = _create(api, world, name="KeepMe")["id"]

    assert label_roles["member"].delete(
        label_url(world, for_member)).status_code == 204
    assert label_roles["projadmin_guestws"].delete(
        label_url(world, for_projadmin)).status_code == 204

    denied = guest_client.delete(label_url(world, keep))
    assert denied.status_code == 403 and denied.json() == DENIED
    denied = label_roles["wsadmin"].delete(label_url(world, keep))
    assert denied.status_code == 403 and denied.json() == DENIED
    denied = label_roles["inactive"].delete(label_url(world, keep))
    assert denied.status_code == 403 and denied.json() == INVALID_TOKEN
    anon_resp = anon.delete(label_url(world, keep))
    assert anon_resp.status_code == 401
    assert anon_resp.json() == UNAUTHENTICATED
    denied = other_api.delete(label_url(world, keep))
    assert denied.status_code == 403 and denied.json() == DENIED
    assert api.get(label_url(world, keep)).status_code == 200


# ---------------------------------------------------------------------------
# Query count and timing
# ---------------------------------------------------------------------------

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


def test_v1_label_concurrent_create_same_name(world, settings, db):
    name = f"Race-{uuid.uuid4().hex[:8]}"
    barrier = threading.Barrier(2)

    def attempt():
        with httpx.Client(
            base_url=settings.base_url, timeout=30,
            headers=world["headers"],
        ) as client:
            barrier.wait(timeout=10)
            return client.post(label_url(world), json={"name": name})

    with ThreadPoolExecutor(max_workers=2) as pool:
        responses = list(pool.map(lambda _: attempt(), range(2)))

    statuses = sorted(r.status_code for r in responses)
    assert statuses == [201, 409], [r.text for r in responses]
    created = next(r for r in responses if r.status_code == 201)
    duplicate = next(r for r in responses if r.status_code == 409)
    assert set(created.json()) == LABEL_KEYS
    assert duplicate.json() == {
        "error": "Label with the same name already exists in the project",
        "id": created.json()["id"],
    }
    count = db.fetchone(
        "SELECT count(*) AS n FROM labels WHERE project_id = %s AND name = %s"
        " AND deleted_at IS NULL",
        (world["project"]["id"], name),
    )["n"]
    assert count == 1


def test_v1_label_query_count_and_timing(api, world, db):
    if not dbstats.available(db):
        pytest.skip("pg_stat_statements not preloaded: statement counting impossible")
    label_id = _create(api, world, name="Measure")["id"]
    probes = (
        ("v1_label_list", label_url(world)),
        ("v1_label_get", label_url(world, label_id)),
    )
    for name, url in probes:
        _, queries, median_ms, samples = _measure(api, url, db)
        print(
            f"LABEL_MEASURE {name} queries={queries} median_ms={median_ms:.1f} "
            f"samples={samples}"
        )
        assert queries > 0
        assert queries <= 300, (name, queries)
        assert median_ms <= 5000.0, (name, median_ms)

"""I-16 coverage: pin the web asset family actions before they move onto
shared operations.

In scope on this frontend: ``user_asset.create``, ``user_asset.patch``,
``user_asset.delete``, ``workspace_asset.create``, ``workspace_asset.patch``
and ``workspace_asset.get`` across the v2 user/workspace routes and the
legacy ``/api/workspaces|users/file-assets/`` surface.

Every case pins today's response, permission outcome, validation precedence,
ported bug and tenant boundary. The read probe prints ``PILOT_MEASURE`` lines
and asserts only generous ceilings so it stays green once the operation
removes statements.
"""

import time
import urllib.parse
import uuid

import pytest
from psycopg.rows import dict_row

from _harness import dbstats, seed

from . import seed_assets as seed_a

pytestmark = pytest.mark.contract

ANON = {"detail": "Authentication credentials were not provided."}
DOES_NOT_EXIST = {"error": "The required object does not exist."}
PAGE_NOT_FOUND = {"error": "Page not found."}
INVALID_ENTITY = {"error": "Invalid entity type.", "status": False}
INVALID_TYPE = {
    "error": "Invalid file type. Only JPEG, PNG, WebP, JPG and GIF files are allowed.",
    "status": False,
}
PAYLOAD_NOT_VALID = {"error": "The payload is not valid"}
NOT_UPLOADED = {"error": "The requested asset could not be found."}
SERVER_ERROR = {"error": "Something went wrong please try again later"}
NO_FILE = {"asset": ["No file was submitted."]}
MISS = {"error": "Asset key does not exist", "status": False}

ROLES = ("admin", "member", "guest", "outsider")
USER_MIMES = ("image/jpeg", "image/png", "image/webp", "image/jpg", "image/gif")
ARCHIVED_AT = "2026-11-13T18:57:37+00:00"

USER_BASE = "/api/assets/v2/user-assets/"


def user_payload(**kw):
    body = {
        "name": "avatar.png",
        "type": "image/png",
        "size": 512,
        "entity_type": "USER_AVATAR",
    }
    body.update(kw)
    return body


def user_detail(asset_id):
    return f"{USER_BASE}{asset_id}/"


def ws_base(org):
    return f"/api/assets/v2/workspaces/{org.workspace['slug']}/"


def ws_detail(org, asset_id):
    return f"/api/assets/v2/workspaces/{org.workspace['slug']}/{asset_id}/"


def ws_payload(org, name="logo.png", **kw):
    body = {
        "name": name,
        "type": "image/png",
        "size": 1024,
        "entity_type": "WORKSPACE_LOGO",
        "entity_identifier": org.workspace["id"],
    }
    body.update(kw)
    return body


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


def _measure(client, url, stats, expect=302, runs=5):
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


def _userId(org, role):
    return org.__getattribute__(role)["id"]


def _ws_row(org, asset_id):
    return seed_a.fetch(org.conn, asset_id)


# ---------------------------------------------------------------------------
# user_asset.create (web v2 POST /api/assets/v2/user-assets/)
# ---------------------------------------------------------------------------


@pytest.mark.parametrize("role", ROLES)
def test_web_user_create_roles_and_shape(org, role):
    r = org.request("POST", USER_BASE, role, json=user_payload())
    assert r.status_code == 200, r.text
    body = r.json()
    assert list(body) == ["upload_data", "asset_id", "asset_url"]
    assert set(body["upload_data"]) == {"url", "fields"}
    assert body["upload_data"]["fields"]["Content-Type"] == "image/png"
    assert body["upload_data"]["fields"]["key"].endswith("-avatar.png")
    assert "/" not in body["upload_data"]["fields"]["key"]
    assert body["asset_url"] == f"/api/assets/v2/static/{body['asset_id']}/"
    row = _ws_row(org, body["asset_id"])
    assert row["user_id"] == _userId(org, role)
    assert row["workspace_id"] is None
    assert row["entity_type"] == "USER_AVATAR"
    assert row["is_uploaded"] is False
    assert row["is_deleted"] is False
    assert row["attributes"] == {"name": "avatar.png", "type": "image/png", "size": 512}


def test_web_user_create_anonymous_401(org):
    r = org.request("POST", USER_BASE, None, json=user_payload())
    assert r.status_code == 401
    assert r.json() == ANON


def test_web_user_create_entity_type_validation(org):
    for bad in ("WORKSPACE_LOGO", "ISSUE_ATTACHMENT", "NOPE", None, 1):
        r = org.request("POST", USER_BASE, "admin", json=user_payload(entity_type=bad))
        assert r.status_code == 400, (bad, r.text)
        assert r.json() == INVALID_ENTITY, bad
    body = user_payload()
    del body["entity_type"]
    r = org.request("POST", USER_BASE, "admin", json=body)
    assert r.status_code == 400
    assert r.json() == INVALID_ENTITY
    r = org.request(
        "POST", USER_BASE, "admin", json=user_payload(entity_type="USER_COVER")
    )
    assert r.status_code == 200, r.text
    assert r.json()["asset_url"].startswith("/api/assets/v2/static/")


def test_web_user_create_file_type_validation(org):
    for mime in USER_MIMES:
        r = org.request("POST", USER_BASE, "admin", json=user_payload(type=mime))
        assert r.status_code == 200, (mime, r.text)
        assert _ws_row(org, r.json()["asset_id"])["attributes"]["type"] == mime
    r = org.request(
        "POST", USER_BASE, "admin", json=user_payload(type="application/pdf")
    )
    assert r.status_code == 400
    assert r.json() == INVALID_TYPE
    # Omitted type defaults to image/jpeg; an explicit null fails the guard.
    body = user_payload()
    del body["type"]
    r = org.request("POST", USER_BASE, "admin", json=body)
    assert r.status_code == 200, r.text
    assert _ws_row(org, r.json()["asset_id"])["attributes"]["type"] == "image/jpeg"
    r = org.request("POST", USER_BASE, "admin", json=user_payload(type=None))
    assert r.status_code == 400
    assert r.json() == INVALID_TYPE


def test_web_user_create_size_validation_and_precedence(org):
    # Omitted size defaults to FILE_SIZE_LIMIT.
    body = user_payload()
    del body["size"]
    r = org.request("POST", USER_BASE, "admin", json=body)
    assert r.status_code == 200, r.text
    row = _ws_row(org, r.json()["asset_id"])
    assert row["size"] > 0
    assert row["size"] == row["attributes"]["size"]
    # int(...) runs before the entity/type guards.
    r = org.request("POST", USER_BASE, "admin", json=user_payload(size="abc"))
    assert r.status_code == 500
    assert r.json() == SERVER_ERROR
    r = org.request("POST", USER_BASE, "admin", json=user_payload(size=None))
    assert r.status_code == 500
    assert r.json() == SERVER_ERROR
    r = org.request(
        "POST", USER_BASE, "admin",
        json=user_payload(entity_type="NOPE", size="abc"),
    )
    assert r.status_code == 500
    assert r.json() == SERVER_ERROR
    # Clamped to the limit (no upper rejection), no floor for negatives,
    # floats truncate toward zero, and zero is accepted.
    r = org.request("POST", USER_BASE, "admin", json=user_payload(size=10**9))
    assert r.status_code == 200, r.text
    row = _ws_row(org, r.json()["asset_id"])
    assert row["size"] < 10**9
    assert row["size"] == row["attributes"]["size"]
    r = org.request("POST", USER_BASE, "admin", json=user_payload(size=-5))
    assert r.status_code == 200, r.text
    assert _ws_row(org, r.json()["asset_id"])["size"] == -5
    r = org.request("POST", USER_BASE, "admin", json=user_payload(size=3.7))
    assert r.status_code == 200, r.text
    assert _ws_row(org, r.json()["asset_id"])["size"] == 3
    r = org.request("POST", USER_BASE, "admin", json=user_payload(size=0))
    assert r.status_code == 200, r.text
    assert _ws_row(org, r.json()["asset_id"])["size"] == 0


def test_web_user_create_missing_name_and_ignored_owner_fields(org):
    body = user_payload()
    del body["name"]
    body["user_id"] = org.member["id"]
    body["created_by_id"] = org.member["id"]
    body["workspace_id"] = org.workspace["id"]
    r = org.request("POST", USER_BASE, "outsider", json=body)
    assert r.status_code == 200, r.text
    out = r.json()
    row = _ws_row(org, out["asset_id"])
    assert row["asset"] == f"{uuid.UUID(out['asset_id']).hex}-None"
    assert row["attributes"]["name"] is None
    assert row["user_id"] == org.outsider["id"]
    assert row["workspace_id"] is None
    created_by = org.conn.execute(
        "SELECT created_by_id FROM file_assets WHERE id = %s", (out["asset_id"],)
    ).fetchone()[0]
    assert str(created_by) == org.outsider["id"]


# ---------------------------------------------------------------------------
# user_asset.patch (web v2 PATCH /api/assets/v2/user-assets/{id}/)
# ---------------------------------------------------------------------------


@pytest.mark.parametrize("role", ROLES)
def test_web_user_patch_roles_and_shape(org, role):
    asset_id = org.request("POST", USER_BASE, role, json=user_payload()).json()["asset_id"]
    r = org.request(
        "PATCH", user_detail(asset_id), role,
        json={"attributes": {"name": "avatar.png", "picked": True}},
    )
    assert r.status_code == 204, r.text
    assert r.text == ""
    row = _ws_row(org, asset_id)
    assert row["is_uploaded"] is True
    assert row["attributes"] == {"name": "avatar.png", "picked": True}
    link = org.conn.execute(
        "SELECT avatar_asset_id FROM users WHERE id = %s", (_userId(org, role),)
    ).fetchone()[0]
    assert str(link) == asset_id


def test_web_user_patch_cover_links_cover_and_defaults(org):
    asset_id = org.request(
        "POST", USER_BASE, "admin",
        json=user_payload(entity_type="USER_COVER", name="cover.png"),
    ).json()["asset_id"]
    r = org.request("PATCH", user_detail(asset_id), "admin", json={})
    assert r.status_code == 204, r.text
    row = _ws_row(org, asset_id)
    assert row["is_uploaded"] is True
    assert row["attributes"] == {"name": "cover.png", "type": "image/png", "size": 512}
    link = org.conn.execute(
        "SELECT cover_image_asset_id FROM users WHERE id = %s", (org.admin["id"],)
    ).fetchone()[0]
    assert str(link) == asset_id


def _new_user_asset(org, role="admin", **kw):
    r = org.request("POST", USER_BASE, role, json=user_payload(**kw))
    assert r.status_code == 200, r.text
    return r.json()["asset_id"]


def test_web_user_patch_errors_precedence_and_isolation(org):
    # URL resolution precedes auth: garbage uuid 404s even anonymously.
    r = org.request("PATCH", user_detail("not-a-uuid"), None, json={})
    assert r.status_code == 404
    assert r.json() == PAGE_NOT_FOUND
    r = org.request("PATCH", user_detail("not-a-uuid"), "admin", json={})
    assert r.status_code == 404
    assert r.json() == PAGE_NOT_FOUND
    r = org.request("PATCH", user_detail(str(uuid.uuid4())), None, json={})
    assert r.status_code == 401
    assert r.json() == ANON
    # Unknown id -> DoesNotExist body.
    r = org.request("PATCH", user_detail(str(uuid.uuid4())), "admin", json={})
    assert r.status_code == 404
    assert r.json() == DOES_NOT_EXIST
    # Another user's row is invisible to every other role, even with a
    # malformed body (the scoped lookup runs before request.data parses).
    asset_id = _new_user_asset(org)
    for role in ("member", "guest", "outsider"):
        r = org.client(role).patch(
            user_detail(asset_id),
            content=b"{bad",
            headers={"Content-Type": "application/json"},
        )
        assert r.status_code == 404, role
        assert r.json() == DOES_NOT_EXIST, role
    # Malformed JSON on the caller's own row -> DRF ParseError 400. Each
    # failing confirm still runs the entity save first (linking the asset).
    r = org.client("admin").patch(
        user_detail(asset_id),
        content=b"{bad",
        headers={"Content-Type": "application/json"},
    )
    assert r.status_code == 400
    assert "JSON parse error" in r.text
    # Non-object JSON hits the `.get` AttributeError -> generic 500.
    r = org.request("PATCH", user_detail(_new_user_asset(org)), "admin", json=[])
    assert r.status_code == 500
    assert r.json() == SERVER_ERROR
    # Explicit null attributes violates NOT NULL -> 400 payload body.
    null_asset = _new_user_asset(org)
    r = org.request(
        "PATCH", user_detail(null_asset), "admin", json={"attributes": None}
    )
    assert r.status_code == 400
    assert r.json() == PAYLOAD_NOT_VALID
    assert _ws_row(org, null_asset)["is_uploaded"] is False
    # Explicit attributes replace the stored object; omitted attributes
    # keeps the stored object.
    replace_asset = _new_user_asset(org)
    r = org.request(
        "PATCH", user_detail(replace_asset), "admin",
        json={"attributes": {"k": "v"}},
    )
    assert r.status_code == 204
    assert _ws_row(org, replace_asset)["attributes"] == {"k": "v"}
    keep_asset = _new_user_asset(org)
    r = org.request("PATCH", user_detail(keep_asset), "admin", json={})
    assert r.status_code == 204
    assert _ws_row(org, keep_asset)["attributes"] == {
        "name": "avatar.png", "type": "image/png", "size": 512
    }
    # Confirming an asset already linked as the avatar deletes itself via
    # the previous-link cleanup (Django's entity_asset_save save order):
    # the second confirm still answers 204 and leaves the row soft-deleted.
    self_asset = _new_user_asset(org)
    assert org.request(
        "PATCH", user_detail(self_asset), "admin", json={"attributes": {"n": 1}}
    ).status_code == 204
    r = org.request(
        "PATCH", user_detail(self_asset), "admin", json={"attributes": {"n": 2}}
    )
    assert r.status_code == 204
    row = _ws_row(org, self_asset)
    assert row["is_deleted"] is True
    assert row["deleted_at"] is not None
    assert row["is_uploaded"] is True
    assert row["attributes"] == {"n": 2}
    r = org.request("PATCH", user_detail(self_asset), "admin", json={})
    assert r.status_code == 404
    assert r.json() == DOES_NOT_EXIST
    # Soft-deleted rows leave the lookup for an explicit delete too.
    del_asset = _new_user_asset(org)
    assert org.request("DELETE", user_detail(del_asset), "admin").status_code == 204
    r = org.request("PATCH", user_detail(del_asset), "admin", json={})
    assert r.status_code == 404
    assert r.json() == DOES_NOT_EXIST


# ---------------------------------------------------------------------------
# user_asset.delete (web v2 DELETE /api/assets/v2/user-assets/{id}/)
# ---------------------------------------------------------------------------


@pytest.mark.parametrize("role", ROLES)
def test_web_user_delete_roles_and_shape(org, role):
    asset_id = org.request("POST", USER_BASE, role, json=user_payload()).json()["asset_id"]
    org.conn.execute(
        "UPDATE users SET avatar_asset_id = %s WHERE id = %s",
        (asset_id, _userId(org, role)),
    )
    r = org.request("DELETE", user_detail(asset_id), role)
    assert r.status_code == 204, r.text
    assert r.text == ""
    row = _ws_row(org, asset_id)
    assert row["is_deleted"] is True
    assert row["deleted_at"] is not None
    link = org.conn.execute(
        "SELECT avatar_asset_id FROM users WHERE id = %s", (_userId(org, role),)
    ).fetchone()[0]
    assert link is None
    avatar = org.conn.execute(
        "SELECT avatar FROM users WHERE id = %s", (_userId(org, role),)
    ).fetchone()[0]
    assert avatar == ""  # PB-0087: avatar clear writes "" (cover writes None)
    r = org.request("DELETE", user_detail(asset_id), role)
    assert r.status_code == 404
    assert r.json() == DOES_NOT_EXIST


def test_web_user_delete_cover_clear_and_errors(org):
    asset_id = org.request(
        "POST", USER_BASE, "admin",
        json=user_payload(entity_type="USER_COVER"),
    ).json()["asset_id"]
    org.conn.execute(
        "UPDATE users SET cover_image_asset_id = %s WHERE id = %s",
        (asset_id, org.admin["id"]),
    )
    r = org.request("DELETE", user_detail(asset_id), "admin")
    assert r.status_code == 204
    link = org.conn.execute(
        "SELECT cover_image_asset_id FROM users WHERE id = %s", (org.admin["id"],)
    ).fetchone()[0]
    assert link is None
    cover = org.conn.execute(
        "SELECT cover_image FROM users WHERE id = %s", (org.admin["id"],)
    ).fetchone()[0]
    assert cover is None  # PB-0087: cover clear writes None
    # URL resolution precedes auth; garbage uuid 404s anonymously.
    r = org.request("DELETE", user_detail("not-a-uuid"), None)
    assert r.status_code == 404
    assert r.json() == PAGE_NOT_FOUND
    r = org.request("DELETE", user_detail(str(uuid.uuid4())), None)
    assert r.status_code == 401
    assert r.json() == ANON
    # Cross-user isolation: another user's asset 404s and stays live.
    own = org.request("POST", USER_BASE, "admin", json=user_payload()).json()["asset_id"]
    for role in ("member", "guest", "outsider"):
        r = org.request("DELETE", user_detail(own), role)
        assert r.status_code == 404, role
        assert r.json() == DOES_NOT_EXIST, role
    assert _ws_row(org, own)["is_deleted"] is False
    r = org.request("DELETE", user_detail(str(uuid.uuid4())), "admin")
    assert r.status_code == 404
    assert r.json() == DOES_NOT_EXIST


# ---------------------------------------------------------------------------
# workspace_asset.create (web v2 POST /api/assets/v2/workspaces/{slug}/)
# ---------------------------------------------------------------------------


@pytest.mark.parametrize("role", ROLES)
def test_web_workspace_create_roles_and_shape(org, role):
    r = org.request("POST", ws_base(org), role, json=ws_payload(org))
    assert r.status_code == 200, r.text
    body = r.json()
    assert list(body) == ["upload_data", "asset_id", "asset_url"]
    assert set(body["upload_data"]) == {"url", "fields"}
    assert body["upload_data"]["fields"]["key"].startswith(f"{org.workspace['id']}/")
    assert body["upload_data"]["fields"]["key"].endswith("-logo.png")
    assert body["asset_url"] == f"/api/assets/v2/static/{body['asset_id']}/"
    row = _ws_row(org, body["asset_id"])
    assert row["workspace_id"] == org.workspace["id"]
    assert row["entity_type"] == "WORKSPACE_LOGO"
    assert row["attributes"] == {"name": "logo.png", "type": "image/png", "size": 1024}
    assert row["is_uploaded"] is False
    created_by = org.conn.execute(
        "SELECT created_by_id FROM file_assets WHERE id = %s", (body["asset_id"],)
    ).fetchone()[0]
    assert str(created_by) == _userId(org, role)


def test_web_workspace_create_anonymous_401(org):
    r = org.request("POST", ws_base(org), None, json=ws_payload(org))
    assert r.status_code == 401
    assert r.json() == ANON


def test_web_workspace_create_validation_matrix(org):
    # Entity type allowlist is the full 10-value set.
    for bad in ("NOPE", "", None, 1):
        r = org.request("POST", ws_base(org), "admin", json=ws_payload(org, entity_type=bad))
        assert r.status_code == 400, (bad, r.text)
        assert r.json() == INVALID_ENTITY, bad
    body = ws_payload(org)
    del body["entity_type"]
    r = org.request("POST", ws_base(org), "admin", json=body)
    assert r.status_code == 400
    assert r.json() == INVALID_ENTITY
    # USER_AVATAR is in the 10-value workspace set, so it passes here.
    r = org.request(
        "POST", ws_base(org), "admin",
        json=ws_payload(org, entity_type="USER_AVATAR",
                        entity_identifier=org.admin["id"]),
    )
    assert r.status_code == 200, r.text
    # File type: allowed set, default image/jpeg, explicit null rejected.
    r = org.request("POST", ws_base(org), "admin", json=ws_payload(org, type="image/webp"))
    assert r.status_code == 200, r.text
    body = ws_payload(org)
    del body["type"]
    r = org.request("POST", ws_base(org), "admin", json=body)
    assert r.status_code == 200, r.text
    assert _ws_row(org, r.json()["asset_id"])["attributes"]["type"] == "image/jpeg"
    r = org.request("POST", ws_base(org), "admin", json=ws_payload(org, type=None))
    assert r.status_code == 400
    assert r.json() == INVALID_TYPE
    r = org.request(
        "POST", ws_base(org), "admin", json=ws_payload(org, type="application/pdf")
    )
    assert r.status_code == 400
    assert r.json() == INVALID_TYPE
    # Size: int() before guards; clamped; negatives kept; floats truncate.
    r = org.request("POST", ws_base(org), "admin", json=ws_payload(org, size="abc"))
    assert r.status_code == 500
    assert r.json() == SERVER_ERROR
    r = org.request("POST", ws_base(org), "admin", json=ws_payload(org, size=None))
    assert r.status_code == 500
    assert r.json() == SERVER_ERROR
    r = org.request(
        "POST", ws_base(org), "admin",
        json=ws_payload(org, entity_type="NOPE", size="abc"),
    )
    assert r.status_code == 500
    assert r.json() == SERVER_ERROR
    body = ws_payload(org)
    del body["size"]
    r = org.request("POST", ws_base(org), "admin", json=body)
    assert r.status_code == 200, r.text
    row = _ws_row(org, r.json()["asset_id"])
    assert row["size"] > 0 and row["size"] == row["attributes"]["size"]
    r = org.request("POST", ws_base(org), "admin", json=ws_payload(org, size=10**9))
    assert r.status_code == 200, r.text
    row = _ws_row(org, r.json()["asset_id"])
    assert row["size"] < 10**9
    r = org.request("POST", ws_base(org), "admin", json=ws_payload(org, size=-5))
    assert r.status_code == 200, r.text
    assert _ws_row(org, r.json()["asset_id"])["size"] == -5
    r = org.request("POST", ws_base(org), "admin", json=ws_payload(org, size=3.7))
    assert r.status_code == 200, r.text
    assert _ws_row(org, r.json()["asset_id"])["size"] == 3


def test_web_workspace_create_entity_identifier_bugs_and_fk(org):
    # PB-0085: missing identifier for an FK-bearing type spreads False -> 500.
    body = ws_payload(org)
    del body["entity_identifier"]
    r = org.request("POST", ws_base(org), "admin", json=body)
    assert r.status_code == 500
    assert r.json() == SERVER_ERROR
    # Malformed identifier fails the uuid bind -> 500.
    r = org.request(
        "POST", ws_base(org), "admin",
        json=ws_payload(org, entity_identifier="not-a-uuid"),
    )
    assert r.status_code == 500
    assert r.json() == SERVER_ERROR
    # PB-0086: WORKSPACE_LOGO spreads entity_identifier over workspace_id.
    ws2 = seed.create_workspace(
        org.conn, slug=f"ws2-{org.tag}", name=f"WS2 {org.tag}",
        owner_id=org.outsider["id"],
    )
    r = org.request(
        "POST", ws_base(org), "admin",
        json=ws_payload(org, entity_identifier=ws2["id"]),
    )
    assert r.status_code == 200, r.text
    out = r.json()
    row = _ws_row(org, out["asset_id"])
    assert row["workspace_id"] == ws2["id"]
    assert out["upload_data"]["fields"]["key"].startswith(f"{org.workspace['id']}/")
    # Empty identifier rewrites to NULL: the workspace_id overwrite clears it.
    r = org.request(
        "POST", ws_base(org), "admin", json=ws_payload(org, entity_identifier="")
    )
    assert r.status_code == 200, r.text
    row = _ws_row(org, r.json()["asset_id"])
    assert row["workspace_id"] is None
    assert r.json()["upload_data"]["fields"]["key"].startswith(f"{org.workspace['id']}/")
    # COMMENT_DESCRIPTION "" sets comment_id NULL but keeps workspace_id.
    r = org.request(
        "POST", ws_base(org), "admin",
        json=ws_payload(org, entity_type="COMMENT_DESCRIPTION", entity_identifier=""),
    )
    assert r.status_code == 200, r.text
    out = r.json()
    row = _ws_row(org, out["asset_id"])
    assert row["workspace_id"] == org.workspace["id"]
    comment_id = org.conn.execute(
        "SELECT comment_id FROM file_assets WHERE id = %s", (out["asset_id"],)
    ).fetchone()[0]
    assert comment_id is None
    # PROJECT_COVER binds the project FK; workspace-scoped entity types with
    # no spread (DRAFT_ISSUE_ATTACHMENT) raise no identifier requirement.
    r = org.request(
        "POST", ws_base(org), "admin",
        json=ws_payload(org, entity_type="PROJECT_COVER",
                        entity_identifier=org.project["id"]),
    )
    assert r.status_code == 200, r.text
    out = r.json()
    row = _ws_row(org, out["asset_id"])
    assert row["project_id"] == org.project["id"]
    assert row["workspace_id"] == org.workspace["id"]
    body = ws_payload(org, entity_type="DRAFT_ISSUE_ATTACHMENT")
    del body["entity_identifier"]
    r = org.request("POST", ws_base(org), "admin", json=body)
    assert r.status_code == 200, r.text
    assert r.json()["asset_url"] is None  # PB-1620: DRAFT asset_url null
    assert _ws_row(org, r.json()["asset_id"])["workspace_id"] == org.workspace["id"]


def test_web_workspace_create_name_precedence_and_slug(org):
    # Missing name renders "-None" and attributes name null (PB-1619).
    body = ws_payload(org)
    del body["name"]
    r = org.request("POST", ws_base(org), "admin", json=body)
    assert r.status_code == 200, r.text
    out = r.json()
    row = _ws_row(org, out["asset_id"])
    assert row["asset"].endswith("-None")
    assert row["attributes"]["name"] is None
    # Validation runs before the workspace lookup: invalid entity/type wins
    # over an unknown slug; size conversion 500 wins over both.
    unknown = f"/api/assets/v2/workspaces/nope-{org.tag}/"
    r = org.request("POST", unknown, "admin", json=ws_payload(org, entity_type="NOPE"))
    assert r.status_code == 400
    assert r.json() == INVALID_ENTITY
    r = org.request("POST", unknown, "admin", json=ws_payload(org, type="application/pdf"))
    assert r.status_code == 400
    assert r.json() == INVALID_TYPE
    r = org.request("POST", unknown, "admin", json=ws_payload(org, size="abc"))
    assert r.status_code == 500
    assert r.json() == SERVER_ERROR
    # Valid payload + unknown slug -> DoesNotExist 404.
    r = org.request("POST", unknown, "admin", json=ws_payload(org))
    assert r.status_code == 404
    assert r.json() == DOES_NOT_EXIST


def test_web_workspace_create_cross_tenant_archived_and_body_fields(org):
    # Auth-only: any authenticated caller may mint in any workspace; an
    # archived project does not gate the mint.
    ws2 = seed.create_workspace(
        org.conn, slug=f"ws2-{org.tag}", name=f"WS2 {org.tag}",
        owner_id=org.outsider["id"],
    )
    org.conn.execute(
        "UPDATE projects SET archived_at = %s WHERE id = %s",
        (ARCHIVED_AT, org.project["id"]),
    )
    try:
        r = org.request(
            "POST", f"/api/assets/v2/workspaces/{ws2['slug']}/", "member",
            json=ws_payload(org, entity_type="PROJECT_COVER",
                            entity_identifier=org.project["id"]),
        )
        assert r.status_code == 200, r.text
        row = _ws_row(org, r.json()["asset_id"])
        assert row["workspace_id"] == ws2["id"]
        assert row["project_id"] == org.project["id"]
    finally:
        org.conn.execute(
            "UPDATE projects SET archived_at = NULL WHERE id = %s",
            (org.project["id"],),
        )


# ---------------------------------------------------------------------------
# workspace_asset.patch (web v2 PATCH /api/assets/v2/workspaces/{slug}/{id}/)
# ---------------------------------------------------------------------------


@pytest.mark.parametrize("role", ROLES)
def test_web_workspace_patch_roles_and_shape(org, role):
    asset_id = org.request("POST", ws_base(org), "admin", json=ws_payload(org)).json()["asset_id"]
    r = org.request(
        "PATCH", ws_detail(org, asset_id), role,
        json={"attributes": {"name": "logo.png", "custom": 7}},
    )
    assert r.status_code == 204, r.text
    assert r.text == ""
    row = _ws_row(org, asset_id)
    assert row["is_uploaded"] is True
    assert row["attributes"] == {"name": "logo.png", "custom": 7}
    link = org.conn.execute(
        "SELECT logo_asset_id FROM workspaces WHERE id = %s", (org.workspace["id"],)
    ).fetchone()[0]
    assert str(link) == asset_id


def _new_ws_asset(org, role="admin", **kw):
    r = org.request("POST", ws_base(org), role, json=ws_payload(org, **kw))
    assert r.status_code == 200, r.text
    return r.json()["asset_id"]


def test_web_workspace_patch_errors_precedence_and_isolation(org):
    asset_id = _new_ws_asset(org)
    # URL resolution precedes auth; garbage uuid 404s anonymously.
    r = org.request(
        "PATCH", f"/api/assets/v2/workspaces/{org.workspace['slug']}/not-a-uuid/",
        None, json={},
    )
    assert r.status_code == 404
    assert r.json() == PAGE_NOT_FOUND
    r = org.request("PATCH", ws_detail(org, str(uuid.uuid4())), None, json={})
    assert r.status_code == 401
    assert r.json() == ANON
    r = org.request("PATCH", ws_detail(org, str(uuid.uuid4())), "admin", json={})
    assert r.status_code == 404
    assert r.json() == DOES_NOT_EXIST
    # Unknown slug / cross-slug lookup misses with the same body, before
    # body parsing (malformed body on a missing row still 404s).
    r = org.request(
        "PATCH", f"/api/assets/v2/workspaces/nope-{org.tag}/{asset_id}/",
        "admin", json={},
    )
    assert r.status_code == 404
    assert r.json() == DOES_NOT_EXIST
    r = org.client("admin").patch(
        ws_detail(org, str(uuid.uuid4())),
        content=b"{bad",
        headers={"Content-Type": "application/json"},
    )
    assert r.status_code == 404
    assert r.json() == DOES_NOT_EXIST
    # Own row: malformed JSON 400, non-object 500, null attributes 400.
    # Each failing confirm still runs the entity save first (linking logo).
    r = org.client("admin").patch(
        ws_detail(org, asset_id), content=b"{bad",
        headers={"Content-Type": "application/json"},
    )
    assert r.status_code == 400
    assert "JSON parse error" in r.text
    r = org.request("PATCH", ws_detail(org, _new_ws_asset(org)), "admin", json=[])
    assert r.status_code == 500
    assert r.json() == SERVER_ERROR
    null_asset = _new_ws_asset(org)
    r = org.request(
        "PATCH", ws_detail(org, null_asset), "admin", json={"attributes": None}
    )
    assert r.status_code == 400
    assert r.json() == PAYLOAD_NOT_VALID
    assert _ws_row(org, null_asset)["is_uploaded"] is False
    # Explicit attributes replace the stored object; omitted attributes
    # keeps the stored object.
    replace_asset = _new_ws_asset(org)
    assert org.request(
        "PATCH", ws_detail(org, replace_asset), "admin",
        json={"attributes": {"k": "v"}},
    ).status_code == 204
    assert _ws_row(org, replace_asset)["attributes"] == {"k": "v"}
    keep_asset = _new_ws_asset(org)
    assert org.request(
        "PATCH", ws_detail(org, keep_asset), "admin", json={}
    ).status_code == 204
    assert _ws_row(org, keep_asset)["attributes"] == {
        "name": "logo.png", "type": "image/png", "size": 1024
    }
    # Confirming an asset already linked as the workspace logo deletes itself
    # via the previous-link cleanup; the second confirm still answers 204.
    self_asset = _new_ws_asset(org)
    assert org.request(
        "PATCH", ws_detail(org, self_asset), "admin",
        json={"attributes": {"n": 1}},
    ).status_code == 204
    assert org.request(
        "PATCH", ws_detail(org, self_asset), "admin",
        json={"attributes": {"n": 2}},
    ).status_code == 204
    row = _ws_row(org, self_asset)
    assert row["is_deleted"] is True
    assert row["deleted_at"] is not None
    assert row["is_uploaded"] is True
    assert row["attributes"] == {"n": 2}
    r = org.request("PATCH", ws_detail(org, self_asset), "admin", json={})
    assert r.status_code == 404
    assert r.json() == DOES_NOT_EXIST
    # Tenant boundary: a second workspace's slug does not resolve the row
    # even for its owner.
    ws2 = seed.create_workspace(
        org.conn, slug=f"ws2-{org.tag}", name=f"WS2 {org.tag}",
        owner_id=org.outsider["id"],
    )
    r = org.request(
        "PATCH", f"/api/assets/v2/workspaces/{ws2['slug']}/{keep_asset}/",
        "outsider", json={},
    )
    assert r.status_code == 404
    assert r.json() == DOES_NOT_EXIST
    # Soft-deleted rows leave the lookup.
    del_asset = _new_ws_asset(org)
    assert org.request("DELETE", ws_detail(org, del_asset), "admin").status_code == 204
    r = org.request("PATCH", ws_detail(org, del_asset), "admin", json={})
    assert r.status_code == 404
    assert r.json() == DOES_NOT_EXIST


# ---------------------------------------------------------------------------
# workspace_asset.get (web v2 GET /api/assets/v2/workspaces/{slug}/{id}/)
# ---------------------------------------------------------------------------


@pytest.mark.parametrize("role", ROLES)
def test_web_workspace_get_roles_and_redirect_shape(org, role):
    asset_id = org.request("POST", ws_base(org), "admin", json=ws_payload(org)).json()["asset_id"]
    seed_a.mark_uploaded(org.conn, asset_id)
    r = org.request("GET", ws_detail(org, asset_id), role)
    assert r.status_code == 302, r.text
    assert r.text == ""
    assert r.headers["content-type"] == "text/html; charset=utf-8"
    location = r.headers["location"]
    row = _ws_row(org, asset_id)
    assert row["asset"] in location
    disposition = urllib.parse.parse_qs(
        urllib.parse.urlparse(location).query
    )["response-content-disposition"][0]
    assert disposition.startswith("attachment; filename*=UTF-8''logo.png")


def test_web_workspace_get_errors_precedence_and_isolation(org):
    asset_id = org.request("POST", ws_base(org), "admin", json=ws_payload(org)).json()["asset_id"]
    # Before upload -> 404 not-uploaded body; anonymous is still 401 first.
    r = org.request("GET", ws_detail(org, asset_id), None)
    assert r.status_code == 401
    assert r.json() == ANON
    r = org.request("GET", ws_detail(org, asset_id), "admin")
    assert r.status_code == 404
    assert r.json() == NOT_UPLOADED
    seed_a.mark_uploaded(org.conn, asset_id)
    # URL resolution precedes auth.
    r = org.request(
        "GET", f"/api/assets/v2/workspaces/{org.workspace['slug']}/not-a-uuid/", None
    )
    assert r.status_code == 404
    assert r.json() == PAGE_NOT_FOUND
    r = org.request("GET", ws_detail(org, str(uuid.uuid4())), "admin")
    assert r.status_code == 404
    assert r.json() == DOES_NOT_EXIST
    r = org.request(
        "GET", f"/api/assets/v2/workspaces/nope-{org.tag}/{asset_id}/", "admin"
    )
    assert r.status_code == 404
    assert r.json() == DOES_NOT_EXIST
    # Auth-only: an outsider and a different workspace's owner read the
    # asset through its own workspace slug; the other slug 404s.
    for role in ("outsider",):
        assert org.request("GET", ws_detail(org, asset_id), role).status_code == 302
    ws2 = seed.create_workspace(
        org.conn, slug=f"ws2-{org.tag}", name=f"WS2 {org.tag}",
        owner_id=org.outsider["id"],
    )
    r = org.request(
        "GET", f"/api/assets/v2/workspaces/{ws2['slug']}/{asset_id}/", "outsider"
    )
    assert r.status_code == 404
    assert r.json() == DOES_NOT_EXIST
    # Archived project does not gate the redirect.
    org.conn.execute(
        "UPDATE projects SET archived_at = %s WHERE id = %s",
        (ARCHIVED_AT, org.project["id"]),
    )
    try:
        assert org.request("GET", ws_detail(org, asset_id), "admin").status_code == 302
    finally:
        org.conn.execute(
            "UPDATE projects SET archived_at = NULL WHERE id = %s",
            (org.project["id"],),
        )
    # attributes NULL or a non-string name 500; a missing/null name signs
    # a bare attachment disposition.
    for stmt in (
        "UPDATE file_assets SET attributes = 'null'::jsonb WHERE id = %s",
        "UPDATE file_assets SET attributes = '{\"name\": 5}'::jsonb WHERE id = %s",
    ):
        org.conn.execute(stmt, (asset_id,))
        r = org.request("GET", ws_detail(org, asset_id), "admin")
        assert r.status_code == 500, stmt
        assert r.json() == SERVER_ERROR, stmt
    # Empty name is falsy -> bare disposition; missing name mints a fresh hex.
    org.conn.execute(
        "UPDATE file_assets SET attributes = '{\"name\": \"\"}'::jsonb WHERE id = %s",
        (asset_id,),
    )
    r = org.request("GET", ws_detail(org, asset_id), "admin")
    assert r.status_code == 302
    disposition = urllib.parse.parse_qs(
        urllib.parse.urlparse(r.headers["location"]).query
    )["response-content-disposition"][0]
    assert disposition == "attachment"
    org.conn.execute(
        "UPDATE file_assets SET attributes = '{}'::jsonb WHERE id = %s", (asset_id,)
    )
    r = org.request("GET", ws_detail(org, asset_id), "admin")
    assert r.status_code == 302
    disposition = urllib.parse.parse_qs(
        urllib.parse.urlparse(r.headers["location"]).query
    )["response-content-disposition"][0]
    prefix, _, suffix = disposition.partition("; filename*=UTF-8''")
    assert prefix == "attachment"
    assert len(suffix) == 32 and all(c in "0123456789abcdef" for c in suffix)
    # Soft-deleted rows leave the lookup.
    assert org.request("DELETE", ws_detail(org, asset_id), "admin").status_code == 204
    r = org.request("GET", ws_detail(org, asset_id), "admin")
    assert r.status_code == 404
    assert r.json() == DOES_NOT_EXIST


def test_web_workspace_get_query_count_and_timing(org):
    stats = _StatsDb(org.conn)
    if not dbstats.available(stats):
        pytest.skip("pg_stat_statements not preloaded: statement counting impossible")
    asset_id = org.request("POST", ws_base(org), "admin", json=ws_payload(org)).json()["asset_id"]
    seed_a.mark_uploaded(org.conn, asset_id)
    url = ws_detail(org, asset_id)
    _, queries, median_ms, samples = _measure(
        org.client("admin"), url, stats, expect=302
    )
    print(
        f"PILOT_MEASURE web_workspace_asset_get queries={queries} "
        f"median_ms={median_ms:.1f} samples={samples}"
    )
    assert queries > 0
    assert queries <= 100, queries
    assert median_ms <= 5000.0, median_ms


# ---------------------------------------------------------------------------
# Legacy web surface: /api/workspaces|users/file-assets/
# ---------------------------------------------------------------------------


@pytest.mark.parametrize("role", ROLES)
def test_web_legacy_workspace_create_roles_and_errors(org, role):
    base = f"/api/workspaces/{org.workspace['slug']}/file-assets/"
    r = org.request("POST", base, role, data={})
    assert r.status_code == 400, role
    assert r.json() == NO_FILE
    # No file -> 400 before the workspace lookup (PB-0079).
    r = org.request(
        "POST", f"/api/workspaces/nope-{org.tag}/file-assets/", role, data={}
    )
    assert r.status_code == 400
    assert r.json() == NO_FILE
    # A real file + unknown slug -> 404 DoesNotExist.
    r = org.client(role).post(
        f"/api/workspaces/nope-{org.tag}/file-assets/",
        files={"asset": ("f.txt", b"hello", "text/plain")},
    )
    assert r.status_code == 404
    assert r.json() == DOES_NOT_EXIST
    # A real file + known slug dies in the uninitialised storage -> 500.
    r = org.client(role).post(
        base, files={"asset": ("f.txt", b"hello", "text/plain")}
    )
    assert r.status_code == 500
    assert r.json() == SERVER_ERROR
    # JSON is parsed by the workspace endpoint: still no file -> 400.
    r = org.request("POST", base, role, json={"x": 1})
    assert r.status_code == 400
    assert r.json() == NO_FILE


def test_web_legacy_workspace_create_anonymous_401(org):
    base = f"/api/workspaces/{org.workspace['slug']}/file-assets/"
    r = org.request("POST", base, None, data={})
    assert r.status_code == 401
    assert r.json() == ANON


@pytest.mark.parametrize("role", ROLES)
def test_web_legacy_user_create_roles_and_errors(org, role):
    # No file -> 400 NO_FILE; a real file -> storage 500; JSON -> 415 (PB-0078).
    r = org.request("POST", "/api/users/file-assets/", role, data={})
    assert r.status_code == 400, role
    assert r.json() == NO_FILE
    r = org.client(role).post(
        "/api/users/file-assets/", files={"asset": ("u.txt", b"hi", "text/plain")}
    )
    assert r.status_code == 500
    assert r.json() == SERVER_ERROR
    r = org.request("POST", "/api/users/file-assets/", role, json={"x": 1})
    assert r.status_code == 415
    assert r.json()["detail"].startswith("Unsupported media type")


def test_web_legacy_user_create_anonymous_401(org):
    r = org.request("POST", "/api/users/file-assets/", None, data={})
    assert r.status_code == 401
    assert r.json() == ANON


def test_web_legacy_workspace_get_permissions_and_isolation(org):
    row = seed_a.create_asset(
        org.conn, workspace_id=org.workspace["id"], created_by_id=org.admin["id"],
        name="shape.txt", entity_type="ISSUE_ATTACHMENT", uploaded=True,
    )
    leaf = row["key"].split("/", 1)[1]
    path = f"/api/workspaces/file-assets/{org.workspace['id']}/{leaf}/"
    # Canonical uuid converter precedes auth: garbage 404s even anonymously.
    r = org.request("GET", "/api/workspaces/file-assets/not-a-uuid/x/", None)
    assert r.status_code == 404
    assert r.json() == PAGE_NOT_FOUND
    r = org.request("GET", path, None)
    assert r.status_code == 401
    assert r.json() == ANON
    # Auth-only: every signed-in role reads, including the non-member outsider.
    for role in ROLES:
        r = org.request("GET", path, role)
        assert r.status_code == 200, (role, r.text)
        body = r.json()
        assert body["status"] is True
        assert body["data"][0]["id"] == row["id"]
    # Cross-tenant: a second workspace's row is readable by its workspace id
    # path (no membership predicate), and the miss body answers a wrong key.
    ws2 = seed.create_workspace(
        org.conn, slug=f"ws2-{org.tag}", name=f"WS2 {org.tag}",
        owner_id=org.outsider["id"],
    )
    row2 = seed_a.create_asset(
        org.conn, workspace_id=ws2["id"], created_by_id=org.outsider["id"],
        name="other.txt", entity_type="ISSUE_ATTACHMENT", uploaded=True,
    )
    leaf2 = row2["key"].split("/", 1)[1]
    r = org.request(
        "GET", f"/api/workspaces/file-assets/{ws2['id']}/{leaf2}/", "admin"
    )
    assert r.status_code == 200, r.text
    assert r.json()["data"][0]["id"] == row2["id"]
    r = org.request("GET", path.replace(leaf, "nope.txt"), "admin")
    assert r.status_code == 200
    assert r.json() == MISS
    # Soft-deleted with deleted_at set leaves the manager scope -> miss body.
    dead = seed_a.create_asset(
        org.conn, workspace_id=org.workspace["id"], created_by_id=org.admin["id"],
        name="dead.txt", entity_type="ISSUE_ATTACHMENT", uploaded=True,
        deleted=True, with_deleted_at=True,
    )
    dead_leaf = dead["key"].split("/", 1)[1]
    r = org.request(
        "GET", f"/api/workspaces/file-assets/{org.workspace['id']}/{dead_leaf}/",
        "admin",
    )
    assert r.status_code == 200
    assert r.json() == MISS


def test_web_legacy_user_delete_and_get(org):
    row = seed_a.create_asset(
        org.conn, workspace_id=None, created_by_id=org.admin["id"],
        user_id=org.admin["id"], name="bye.txt", uploaded=True,
    )
    leaf = row["key"]
    path = f"/api/users/file-assets/{leaf}/"
    r = org.request("DELETE", path, None)
    assert r.status_code == 401
    assert r.json() == ANON
    # Creator scope: other roles 404 and the row stays live.
    for role in ("member", "guest", "outsider"):
        r = org.request("DELETE", path, role)
        assert r.status_code == 404, role
        assert r.json() == DOES_NOT_EXIST, role
    assert _ws_row(org, row["id"])["is_deleted"] is False
    r = org.request("DELETE", path, "admin")
    assert r.status_code == 204
    assert r.text == ""
    stored = _ws_row(org, row["id"])
    assert stored["is_deleted"] is True
    assert stored["deleted_at"] is None  # PB-0080: deleted_at stays NULL
    # PB-0081: GET still finds the row (deleted_at NULL) and 500s; miss 200s.
    r = org.request("GET", path, "admin")
    assert r.status_code == 500
    assert r.json() == SERVER_ERROR
    r = org.request("GET", "/api/users/file-assets/no-such-key/", "admin")
    assert r.status_code == 200
    assert r.json() == MISS
    # PB-0080 twin: a second DELETE resolves the row again (deleted_at NULL).
    r = org.request("DELETE", path, "admin")
    assert r.status_code == 204
    r = org.request("DELETE", "/api/users/file-assets/no-such-key/", "admin")
    assert r.status_code == 404
    assert r.json() == DOES_NOT_EXIST


def test_web_legacy_workspace_get_query_count_and_timing(org):
    stats = _StatsDb(org.conn)
    if not dbstats.available(stats):
        pytest.skip("pg_stat_statements not preloaded: statement counting impossible")
    row = seed_a.create_asset(
        org.conn, workspace_id=org.workspace["id"], created_by_id=org.admin["id"],
        name="measure.txt", entity_type="ISSUE_ATTACHMENT", uploaded=True,
    )
    leaf = row["key"].split("/", 1)[1]
    url = f"/api/workspaces/file-assets/{org.workspace['id']}/{leaf}/"
    _, queries, median_ms, samples = _measure(
        org.client("admin"), url, stats, expect=200
    )
    print(
        f"PILOT_MEASURE web_legacy_workspace_asset_get queries={queries} "
        f"median_ms={median_ms:.1f} samples={samples}"
    )
    assert queries > 0
    assert queries <= 100, queries
    assert median_ms <= 5000.0, median_ms

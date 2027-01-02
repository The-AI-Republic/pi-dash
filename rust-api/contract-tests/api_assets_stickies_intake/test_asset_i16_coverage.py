"""I-16 coverage: pin the api-v1 asset family actions before they move onto
shared operations.

In scope on this frontend: ``user_asset.create``, ``user_asset.patch``,
``user_asset.delete`` (user and ``/server/`` twins),
``workspace_asset.create``, ``workspace_asset.patch`` and
``workspace_asset.get``.

Every case pins today's response, permission outcome (API-key auth-only:
role by role, anonymous, invalid token), validation precedence, ported bug
and tenant boundary. The read probe prints ``PILOT_MEASURE`` lines and
asserts only generous ceilings so it stays green once the operation removes
statements.
"""

import time
import uuid
from urllib.parse import parse_qs, urlparse

import pytest
from psycopg.rows import dict_row

from _harness import dbstats

from . import seed_d21

pytestmark = pytest.mark.contract

ANON = {"detail": "Authentication credentials were not provided."}
INVALID_TOKEN = {"detail": "Given API token is not valid"}
PAGE_NOT_FOUND = {"error": "Page not found."}
INVALID_ENTITY = {"error": "Invalid entity type.", "status": False}
INVALID_TYPE = {
    "error": "Invalid file type. Only JPEG and PNG files are allowed.",
    "status": False,
}
NOT_FOUND = {"error": "The requested resource does not exist."}
PAYLOAD_NOT_VALID = {"error": "The payload is not valid"}
INVALID_DETAIL = {"error": "Please provide valid detail"}
SERVER_ERROR = {"error": "Something went wrong please try again later"}
GET_SERVER_ERROR = {"error": "Internal server error"}
WORKSPACE_NOT_FOUND = {"error": "Workspace not found"}
ASSET_NOT_FOUND = {"error": "Asset not found"}
NOT_UPLOADED = {"error": "Asset not yet uploaded"}
MISSING_FIELDS = {"error": "Name and size are required fields.", "status": False}
BAD_TYPE = {"error": "Invalid file type.", "status": False}
DEDUPE_MESSAGE = "Asset with same external id and source already exists"
ARCHIVED_AT = "2026-11-13T18:57:37+00:00"

ROLES = ("admin", "member", "guest", "outsider")
USER_MIMES = ("image/jpeg", "image/png", "image/webp", "image/jpg", "image/gif")

USER = "/api/v1/assets/user-assets/"
SERVER = "/api/v1/assets/user-assets/server/"


def user_payload(**kw):
    body = {
        "name": "profile.jpg",
        "type": "image/jpeg",
        "size": 1024000,
        "entity_type": "USER_AVATAR",
    }
    body.update(kw)
    return body


def generic_base(org):
    return f"/api/v1/workspaces/{org.workspace['slug']}/assets/"


def generic_detail(org, asset_id):
    return f"{generic_base(org)}{asset_id}/"


def generic_payload(**kw):
    body = {"name": "report.pdf", "type": "application/pdf", "size": 204800}
    body.update(kw)
    return body


def _upload_user(org, role="admin", base=USER, **kw):
    r = org.request("POST", base, role, json=user_payload(**kw))
    assert r.status_code == 200, r.text[:500]
    return r.json()


def _upload_generic(org, role="admin", **kw):
    r = org.request("POST", generic_base(org), role, json=generic_payload(**kw))
    assert r.status_code == 200, r.text[:500]
    return r.json()


def _row(org, asset_id):
    row = org.conn.execute(
        """SELECT id, asset, workspace_id, user_id, project_id, entity_type,
            attributes, size, is_uploaded, is_deleted, deleted_at,
            storage_metadata, external_id, external_source, created_by_id,
            updated_at
        FROM file_assets WHERE id = %s""",
        (asset_id,),
    ).fetchone()
    keys = (
        "id", "asset", "workspace_id", "user_id", "project_id", "entity_type",
        "attributes", "size", "is_uploaded", "is_deleted", "deleted_at",
        "storage_metadata", "external_id", "external_source", "created_by_id",
        "updated_at",
    )
    out = dict(zip(keys, row))
    for key in ("id", "workspace_id", "user_id", "project_id", "created_by_id"):
        if out[key] is not None:
            out[key] = str(out[key])
    return out


def _mark_uploaded(org, asset_id):
    org.conn.execute(
        "UPDATE file_assets SET is_uploaded = true WHERE id = %s", (asset_id,)
    )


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


def _measure(client, url, stats, headers=None, expect=200, runs=5):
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


# ---------------------------------------------------------------------------
# user_asset.create (v1 POST /api/v1/assets/user-assets/ and /server/)
# ---------------------------------------------------------------------------


@pytest.mark.parametrize("role", ROLES)
def test_v1_user_create_roles_and_shape(org, role):
    body = _upload_user(org, role)
    assert list(body) == ["upload_data", "asset_id", "asset_url"]
    assert set(body["upload_data"]) == {"url", "fields"}
    assert body["upload_data"]["url"].startswith("http")
    assert body["upload_data"]["fields"]["key"].endswith("-profile.jpg")
    assert body["asset_url"] == f"/api/assets/v2/static/{body['asset_id']}/"
    row = _row(org, body["asset_id"])
    assert row["user_id"] == org.__getattribute__(role)["id"]
    assert row["created_by_id"] == org.__getattribute__(role)["id"]
    assert row["workspace_id"] is None
    assert row["entity_type"] == "USER_AVATAR"
    assert row["is_uploaded"] is False
    assert row["is_deleted"] is False
    assert row["attributes"] == {
        "name": "profile.jpg", "type": "image/jpeg", "size": 1024000
    }


def test_v1_user_create_anonymous_and_invalid_token(org):
    r = org.request("POST", USER, None, json=user_payload())
    assert r.status_code == 401
    assert r.json() == ANON
    r = org.client().post(USER, json=user_payload(), headers={"X-Api-Key": "pi_dash_api_nope"})
    assert r.status_code == 403
    assert r.json() == INVALID_TOKEN


def test_v1_user_create_entity_type_validation(org):
    for bad in ("ISSUE_ATTACHMENT", "WORKSPACE_LOGO", "NOPE", None, 1):
        r = org.request("POST", USER, "admin", json=user_payload(entity_type=bad))
        assert r.status_code == 400, (bad, r.text)
        assert r.json() == INVALID_ENTITY, bad
    body = user_payload()
    del body["entity_type"]
    r = org.request("POST", USER, "admin", json=body)
    assert r.status_code == 400
    assert r.json() == INVALID_ENTITY
    body = _upload_user(org, entity_type="USER_COVER")
    assert body["asset_url"].startswith("/api/assets/v2/static/")


def test_v1_user_create_file_type_validation(org):
    for mime in USER_MIMES:
        body = _upload_user(org, type=mime)
        assert _row(org, body["asset_id"])["attributes"]["type"] == mime
    r = org.request(
        "POST", USER, "admin", json=user_payload(type="application/pdf")
    )
    assert r.status_code == 400
    assert r.json() == INVALID_TYPE  # PB-1625: message claims JPEG/PNG only
    # Omitted type defaults to image/jpeg; explicit null fails the guard.
    body = user_payload()
    del body["type"]
    r = org.request("POST", USER, "admin", json=body)
    assert r.status_code == 200, r.text
    assert _row(org, r.json()["asset_id"])["attributes"]["type"] == "image/jpeg"
    r = org.request("POST", USER, "admin", json=user_payload(type=None))
    assert r.status_code == 400
    assert r.json() == INVALID_TYPE


def test_v1_user_create_size_validation_and_precedence(org):
    # Omitted size defaults to FILE_SIZE_LIMIT.
    body = user_payload()
    del body["size"]
    r = org.request("POST", USER, "admin", json=body)
    assert r.status_code == 200, r.text
    row = _row(org, r.json()["asset_id"])
    assert row["size"] > 0
    assert row["size"] == row["attributes"]["size"]
    # PB-1624: int(size) runs before the guards -> null/non-numeric 500.
    r = org.request("POST", USER, "admin", json=user_payload(size="abc"))
    assert r.status_code == 500
    assert r.json() == SERVER_ERROR
    r = org.request("POST", USER, "admin", json=user_payload(size=None))
    assert r.status_code == 500
    assert r.json() == SERVER_ERROR
    r = org.request(
        "POST", USER, "admin",
        json=user_payload(entity_type="NOPE", size="abc"),
    )
    assert r.status_code == 500
    assert r.json() == SERVER_ERROR
    # Clamped to the limit; negatives kept; floats truncate; zero accepted.
    r = org.request("POST", USER, "admin", json=user_payload(size=10**9))
    assert r.status_code == 200, r.text
    row = _row(org, r.json()["asset_id"])
    assert row["size"] < 10**9 and row["size"] == row["attributes"]["size"]
    r = org.request("POST", USER, "admin", json=user_payload(size=-5))
    assert r.status_code == 200, r.text
    assert _row(org, r.json()["asset_id"])["size"] == -5
    r = org.request("POST", USER, "admin", json=user_payload(size=3.7))
    assert r.status_code == 200, r.text
    assert _row(org, r.json()["asset_id"])["size"] == 3
    r = org.request("POST", USER, "admin", json=user_payload(size=0))
    assert r.status_code == 200, r.text
    assert _row(org, r.json()["asset_id"])["size"] == 0


def test_v1_user_create_missing_name_and_ignored_owner_fields(org):
    body = user_payload()
    del body["name"]
    body["user_id"] = org.member["id"]
    body["created_by_id"] = org.member["id"]
    r = org.request("POST", USER, "outsider", json=body)
    assert r.status_code == 200, r.text
    out = r.json()
    row = _row(org, out["asset_id"])
    prefix, sep, suffix = row["asset"].partition("-None")  # PB-1619
    assert sep and suffix == ""
    assert len(prefix) == 32 and all(c in "0123456789abcdef" for c in prefix)
    assert row["attributes"]["name"] is None
    assert row["user_id"] == org.outsider["id"]
    assert row["created_by_id"] == org.outsider["id"]
    assert row["workspace_id"] is None


def test_v1_server_variant_shape_and_errors(org):
    body = _upload_user(org, base=SERVER)
    assert body["upload_data"]["url"].startswith("https://")
    assert body["upload_data"]["fields"]["key"].endswith("-profile.jpg")
    assert body["asset_url"] == f"/api/assets/v2/static/{body['asset_id']}/"
    asset_id = body["asset_id"]
    r = org.request(
        "PATCH", f"/api/v1/assets/user-assets/{asset_id}/server/", "admin",
        json={"attributes": {"a": 1}},
    )
    assert r.status_code == 204
    assert r.text == ""
    assert _row(org, asset_id)["is_uploaded"] is True
    r = org.request("DELETE", f"/api/v1/assets/user-assets/{asset_id}/server/", "admin")
    assert r.status_code == 204
    assert _row(org, asset_id)["is_deleted"] is True
    r = org.request("POST", SERVER, "admin", json=user_payload(entity_type="NOPE"))
    assert r.status_code == 400
    assert r.json() == INVALID_ENTITY
    r = org.request("POST", SERVER, None, json=user_payload())
    assert r.status_code == 401
    assert r.json() == ANON


# ---------------------------------------------------------------------------
# user_asset.patch (v1 PATCH /api/v1/assets/user-assets/{id}/)
# ---------------------------------------------------------------------------


@pytest.mark.parametrize("role", ROLES)
def test_v1_user_patch_roles_and_shape(org, role):
    asset_id = _upload_user(org, role)["asset_id"]
    before = _row(org, asset_id)["updated_at"]
    r = org.request(
        "PATCH", f"{USER}{asset_id}/", role, json={"attributes": {"caption": "me"}}
    )
    assert r.status_code == 204, r.text
    assert r.text == ""
    row = _row(org, asset_id)
    assert row["is_uploaded"] is True
    assert row["attributes"] == {"caption": "me"}
    assert row["updated_at"] == before  # update_fields leaves updated_at


def test_v1_user_patch_defaults_errors_and_isolation(org):
    asset_id = _upload_user(org, "admin")["asset_id"]
    # URL resolution precedes auth: garbage uuid 404s even anonymously.
    r = org.request("PATCH", f"{USER}not-a-uuid/", None, json={})
    assert r.status_code == 404
    assert r.json() == PAGE_NOT_FOUND
    r = org.request("PATCH", f"{USER}not-a-uuid/", "admin", json={})
    assert r.status_code == 404
    assert r.json() == PAGE_NOT_FOUND
    r = org.request("PATCH", f"{USER}{uuid.uuid4()}/", None, json={})
    assert r.status_code == 401
    assert r.json() == ANON
    r = org.client().patch(
        f"{USER}{uuid.uuid4()}/", json={}, headers={"X-Api-Key": "pi_dash_api_nope"}
    )
    assert r.status_code == 403
    assert r.json() == INVALID_TOKEN
    # Unknown id -> DoesNotExist body.
    r = org.request("PATCH", f"{USER}{uuid.uuid4()}/", "admin", json={})
    assert r.status_code == 404
    assert r.json() == NOT_FOUND
    # Other users' rows are invisible even with a body (lookup before parse).
    for role in ("member", "guest", "outsider"):
        r = org.request(
            "PATCH", f"{USER}{asset_id}/", role, json={"attributes": {"x": 1}}
        )
        assert r.status_code == 404, role
        assert r.json() == NOT_FOUND, role
    assert _row(org, asset_id)["is_uploaded"] is False
    # Explicit null attributes violates NOT NULL -> 400 payload body.
    r = org.request("PATCH", f"{USER}{asset_id}/", "admin", json={"attributes": None})
    assert r.status_code == 400
    assert r.json() == PAYLOAD_NOT_VALID
    assert _row(org, asset_id)["is_uploaded"] is False
    # Omitted attributes keeps the stored attributes; patch links no avatar
    # (unlike web v2: the v1 patch writes only is_uploaded + attributes).
    r = org.request("PATCH", f"{USER}{asset_id}/", "admin", json={})
    assert r.status_code == 204
    row = _row(org, asset_id)
    assert row["is_uploaded"] is True
    assert row["attributes"]["name"] == "profile.jpg"
    link = org.conn.execute(
        "SELECT avatar_asset_id FROM users WHERE id = %s", (org.admin["id"],)
    ).fetchone()[0]
    assert link is None
    # Soft-deleted rows leave the lookup.
    assert org.request("DELETE", f"{USER}{asset_id}/", "admin").status_code == 204
    r = org.request("PATCH", f"{USER}{asset_id}/", "admin", json={})
    assert r.status_code == 404
    assert r.json() == NOT_FOUND


# ---------------------------------------------------------------------------
# user_asset.delete (v1 DELETE /api/v1/assets/user-assets/{id}/)
# ---------------------------------------------------------------------------


@pytest.mark.parametrize("role", ROLES)
def test_v1_user_delete_roles_and_shape(org, role):
    asset_id = _upload_user(org, role)["asset_id"]
    org.conn.execute(
        "UPDATE users SET avatar_asset_id = %s WHERE id = %s",
        (asset_id, org.__getattribute__(role)["id"]),
    )
    r = org.request("DELETE", f"{USER}{asset_id}/", role)
    assert r.status_code == 204, r.text
    assert r.text == ""
    row = _row(org, asset_id)
    assert row["is_deleted"] is True
    assert row["deleted_at"] is not None
    link = org.conn.execute(
        "SELECT avatar_asset_id FROM users WHERE id = %s",
        (org.__getattribute__(role)["id"],),
    ).fetchone()[0]
    assert link is None
    r = org.request("DELETE", f"{USER}{asset_id}/", role)
    assert r.status_code == 404
    assert r.json() == NOT_FOUND


def test_v1_user_delete_cover_clear_and_errors(org):
    asset_id = _upload_user(org, entity_type="USER_COVER")["asset_id"]
    org.conn.execute(
        "UPDATE users SET cover_image_asset_id = %s WHERE id = %s",
        (asset_id, org.admin["id"]),
    )
    assert org.request("DELETE", f"{USER}{asset_id}/", "admin").status_code == 204
    link = org.conn.execute(
        "SELECT cover_image_asset_id FROM users WHERE id = %s", (org.admin["id"],)
    ).fetchone()[0]
    assert link is None
    # URL resolution precedes auth; garbage uuid 404s anonymously.
    r = org.request("DELETE", f"{USER}not-a-uuid/", None)
    assert r.status_code == 404
    assert r.json() == PAGE_NOT_FOUND
    r = org.request("DELETE", f"{USER}{uuid.uuid4()}/", None)
    assert r.status_code == 401
    assert r.json() == ANON
    r = org.client().delete(
        f"{USER}{uuid.uuid4()}/", headers={"X-Api-Key": "pi_dash_api_nope"}
    )
    assert r.status_code == 403
    assert r.json() == INVALID_TOKEN
    # Cross-user isolation: another user's asset 404s and stays live.
    own = _upload_user(org, "admin")["asset_id"]
    for role in ("member", "guest", "outsider"):
        r = org.request("DELETE", f"{USER}{own}/", role)
        assert r.status_code == 404, role
        assert r.json() == NOT_FOUND, role
    assert _row(org, own)["is_deleted"] is False
    r = org.request("DELETE", f"{USER}{uuid.uuid4()}/", "admin")
    assert r.status_code == 404
    assert r.json() == NOT_FOUND


# ---------------------------------------------------------------------------
# workspace_asset.create (v1 POST /api/v1/workspaces/{slug}/assets/)
# ---------------------------------------------------------------------------


@pytest.mark.parametrize("role", ROLES)
def test_v1_generic_create_roles_and_shape(org, role):
    body = _upload_generic(org, role)
    assert list(body) == ["upload_data", "asset_id", "asset_url"]
    assert set(body["upload_data"]) == {"url", "fields"}
    assert body["upload_data"]["url"].startswith("http")
    assert body["upload_data"]["fields"]["key"].startswith(f"{org.workspace['id']}/")
    assert body["upload_data"]["fields"]["key"].endswith("-report.pdf")
    asset_id = body["asset_id"]
    assert body["asset_url"] == (
        f"/api/assets/v2/workspaces/{org.workspace['slug']}/projects/None"
        f"/issues/None/attachments/{asset_id}/"
    )
    row = _row(org, asset_id)
    assert row["workspace_id"] == org.workspace["id"]
    assert row["entity_type"] == "ISSUE_ATTACHMENT"
    assert row["created_by_id"] == org.__getattribute__(role)["id"]
    assert row["project_id"] is None
    assert row["attributes"] == {
        "name": "report.pdf", "type": "application/pdf", "size": 204800
    }
    assert row["storage_metadata"] == {}
    assert row["is_uploaded"] is False


def test_v1_generic_create_anonymous_and_invalid_token(org):
    r = org.request("POST", generic_base(org), None, json=generic_payload())
    assert r.status_code == 401
    assert r.json() == ANON
    r = org.client().post(
        generic_base(org), json=generic_payload(),
        headers={"X-Api-Key": "pi_dash_api_nope"},
    )
    assert r.status_code == 403
    assert r.json() == INVALID_TOKEN


def test_v1_generic_create_validation_matrix(org):
    base = generic_base(org)
    # int(size) before the required check: null/non-numeric 500.
    r = org.request("POST", base, "admin", json={"type": "application/pdf", "size": "abc"})
    assert r.status_code == 500
    assert r.json() == SERVER_ERROR
    r = org.request("POST", base, "admin", json={"name": "x.pdf", "size": None})
    assert r.status_code == 500
    assert r.json() == SERVER_ERROR
    # Missing name / zero size -> required-fields body.
    r = org.request("POST", base, "admin", json={"type": "application/pdf"})
    assert r.status_code == 400
    assert r.json() == MISSING_FIELDS
    r = org.request(
        "POST", base, "admin", json={"name": "x.pdf", "type": "application/pdf", "size": 0}
    )
    assert r.status_code == 400
    assert r.json() == MISSING_FIELDS
    r = org.request(
        "POST", base, "admin", json={"name": "", "type": "application/pdf", "size": 10}
    )
    assert r.status_code == 400
    assert r.json() == MISSING_FIELDS
    # MIME guard: missing/null/unknown -> BAD_TYPE; allowed types pass.
    for bad in (None, "application/x-sh"):
        r = org.request(
            "POST", base, "admin", json=generic_payload(type=bad)
        )
        assert r.status_code == 400, (bad, r.text)
        assert r.json() == BAD_TYPE, bad
    body = generic_payload()
    del body["type"]
    r = org.request("POST", base, "admin", json=body)
    assert r.status_code == 400
    assert r.json() == BAD_TYPE
    for mime in ("text/plain", "image/png", "application/pdf"):
        r = org.request("POST", base, "admin", json=generic_payload(type=mime))
        assert r.status_code == 200, (mime, r.text)
        assert _row(org, r.json()["asset_id"])["attributes"]["type"] == mime
    # Validation runs before the workspace lookup; valid + unknown slug 404s
    # with the post-specific missing body (PB-1654).
    unknown = f"/api/v1/workspaces/nope-{org.tag}/assets/"
    r = org.request("POST", unknown, "admin", json={"type": "application/pdf"})
    assert r.status_code == 400
    assert r.json() == MISSING_FIELDS
    r = org.request("POST", unknown, "admin", json=generic_payload(type="application/x-sh"))
    assert r.status_code == 400
    assert r.json() == BAD_TYPE
    r = org.request("POST", unknown, "admin", json=generic_payload())
    assert r.status_code == 404
    assert r.json() == NOT_FOUND
    # entity_type in the body is ignored: rows always store ISSUE_ATTACHMENT.
    r = org.request(
        "POST", base, "admin", json=generic_payload(entity_type="WORKSPACE_LOGO")
    )
    assert r.status_code == 200, r.text
    assert _row(org, r.json()["asset_id"])["entity_type"] == "ISSUE_ATTACHMENT"
    # Size clamps to the limit; negative kept; float truncates.
    r = org.request("POST", base, "admin", json=generic_payload(size=10**9))
    assert r.status_code == 200, r.text
    row = _row(org, r.json()["asset_id"])
    assert row["size"] < 10**9 and row["size"] == row["attributes"]["size"]
    r = org.request("POST", base, "admin", json=generic_payload(size=-5))
    assert r.status_code == 200, r.text
    assert _row(org, r.json()["asset_id"])["size"] == -5
    r = org.request("POST", base, "admin", json=generic_payload(size=3.7))
    assert r.status_code == 200, r.text
    assert _row(org, r.json()["asset_id"])["size"] == 3
    # PB-1630: int(1_0) and int(1.0) spellings parse.
    r = org.request("POST", base, "admin", json=generic_payload(size="1_0"))
    assert r.status_code == 200, r.text
    assert _row(org, r.json()["asset_id"])["size"] == 10
    r = org.request("POST", base, "admin", json=generic_payload(size=1.0))
    assert r.status_code == 200, r.text
    assert _row(org, r.json()["asset_id"])["size"] == 1


def test_v1_generic_create_dedupe_project_and_archived(org):
    base = generic_base(org)
    first = _upload_generic(org, external_id="dup-1", external_source="github")
    r = org.request(
        "POST", base, "admin",
        json=generic_payload(external_id="dup-1", external_source="github"),
    )
    assert r.status_code == 409
    body = r.json()
    assert set(body) == {"message", "asset_id", "asset_url"}
    assert body["message"] == DEDUPE_MESSAGE
    assert body["asset_id"] == first["asset_id"]
    # Dedupe needs both halves truthy: one-sided repeats mint again.
    r = org.request(
        "POST", base, "admin", json=generic_payload(external_id="only-id")
    )
    assert r.status_code == 200, r.text
    r = org.request(
        "POST", base, "admin", json=generic_payload(external_source="only-source")
    )
    assert r.status_code == 200, r.text
    # PB-1652: project_id is stored raw; ""/null -> NULL; valid UUID binds;
    # garbage/float -> 400 InvalidDetail; unknown UUID/int -> 400 payload.
    r = org.request(
        "POST", base, "admin", json=generic_payload(project_id=org.project["id"])
    )
    assert r.status_code == 200, r.text
    out = r.json()
    assert _row(org, out["asset_id"])["project_id"] == org.project["id"]
    assert f"/projects/{org.project['id']}/" in out["asset_url"]
    r = org.request("POST", base, "admin", json=generic_payload(project_id=""))
    assert r.status_code == 200, r.text
    assert _row(org, r.json()["asset_id"])["project_id"] is None
    r = org.request("POST", base, "admin", json=generic_payload(project_id=None))
    assert r.status_code == 200, r.text
    assert _row(org, r.json()["asset_id"])["project_id"] is None
    for bad in ("not-a-uuid", 1.5, []):
        r = org.request("POST", base, "admin", json=generic_payload(project_id=bad))
        assert r.status_code == 400, (bad, r.text)
        assert r.json() == INVALID_DETAIL, bad
    for bad in (str(uuid.uuid4()), 1, True):
        r = org.request("POST", base, "admin", json=generic_payload(project_id=bad))
        assert r.status_code == 400, (bad, r.text)
        assert r.json() == PAYLOAD_NOT_VALID, bad
    # Archived project does not gate the mint.
    org.conn.execute(
        "UPDATE projects SET archived_at = %s WHERE id = %s",
        (ARCHIVED_AT, org.project["id"]),
    )
    try:
        r = org.request(
            "POST", base, "admin", json=generic_payload(project_id=org.project["id"])
        )
        assert r.status_code == 200, r.text
    finally:
        org.conn.execute(
            "UPDATE projects SET archived_at = NULL WHERE id = %s",
            (org.project["id"],),
        )


# ---------------------------------------------------------------------------
# workspace_asset.get (v1 GET /api/v1/workspaces/{slug}/assets/{id}/)
# ---------------------------------------------------------------------------


@pytest.mark.parametrize("role", ROLES)
def test_v1_generic_get_roles_and_shape(org, role):
    asset_id = _upload_generic(org)["asset_id"]
    _mark_uploaded(org, asset_id)
    r = org.request("GET", generic_detail(org, asset_id), role)
    assert r.status_code == 200, r.text
    body = r.json()
    assert list(body) == ["asset_id", "asset_url", "asset_name", "asset_type"]
    assert body["asset_id"] == asset_id
    assert body["asset_name"] == "report.pdf"
    assert body["asset_type"] == "application/pdf"
    assert body["asset_url"].startswith("http")
    disposition = parse_qs(urlparse(body["asset_url"]).query)[
        "response-content-disposition"
    ][0]
    assert disposition.startswith("inline; filename*=UTF-8''report.pdf")


def test_v1_generic_get_errors_precedence_and_isolation(org):
    asset_id = _upload_generic(org)["asset_id"]
    # Not uploaded -> 400 not-yet-uploaded body.
    r = org.request("GET", generic_detail(org, asset_id), "admin")
    assert r.status_code == 400
    assert r.json() == NOT_UPLOADED
    _mark_uploaded(org, asset_id)
    # URL resolution precedes auth: garbage uuid 404s even anonymously.
    r = org.request(
        "GET", f"/api/v1/workspaces/{org.workspace['slug']}/assets/not-a-uuid/", None
    )
    assert r.status_code == 404
    assert r.json() == PAGE_NOT_FOUND
    r = org.request("GET", generic_detail(org, asset_id), None)
    assert r.status_code == 401
    assert r.json() == ANON
    r = org.client().get(
        generic_detail(org, asset_id), headers={"X-Api-Key": "pi_dash_api_nope"}
    )
    assert r.status_code == 403
    assert r.json() == INVALID_TOKEN
    # Workspace miss and asset miss answer different bodies.
    r = org.request(
        "GET", f"/api/v1/workspaces/nope-{org.tag}/assets/{asset_id}/", "admin"
    )
    assert r.status_code == 404
    assert r.json() == WORKSPACE_NOT_FOUND
    r = org.request("GET", generic_detail(org, uuid.uuid4()), "admin")
    assert r.status_code == 404
    assert r.json() == ASSET_NOT_FOUND
    # Tenant boundary: the same asset id under workspace2's slug misses for
    # its owner; the non-member outsider reads it under the owning slug
    # (auth-only surface).
    r = org.request(
        "GET",
        f"/api/v1/workspaces/{org.workspace2['slug']}/assets/{asset_id}/",
        "other_admin",
    )
    assert r.status_code == 404
    assert r.json() == ASSET_NOT_FOUND
    r = org.request("GET", generic_detail(org, asset_id), "outsider")
    assert r.status_code == 200, r.text
    # A machine token bound to a workspace member reads the download shape.
    raw = seed_d21.create_machine_token(
        org.conn, user_id=org.admin["id"], workspace_id=org.workspace["id"]
    )
    r = org.client().get(
        generic_detail(org, asset_id), headers={"X-Api-Key": raw}
    )
    assert r.status_code == 200, r.text
    assert set(r.json()) == {"asset_id", "asset_url", "asset_name", "asset_type"}
    # Archived project does not gate the read.
    org.conn.execute(
        "UPDATE projects SET archived_at = %s WHERE id = %s",
        (ARCHIVED_AT, org.project["id"]),
    )
    try:
        assert org.request("GET", generic_detail(org, asset_id), "admin").status_code == 200
    finally:
        org.conn.execute(
            "UPDATE projects SET archived_at = NULL WHERE id = %s",
            (org.project["id"],),
        )
    # attributes NULL / non-object / non-string name -> blanket 500 body.
    for stmt in (
        "UPDATE file_assets SET attributes = 'null'::jsonb WHERE id = %s",
        "UPDATE file_assets SET attributes = '[]'::jsonb WHERE id = %s",
        "UPDATE file_assets SET attributes = '{\"name\": 5}'::jsonb WHERE id = %s",
    ):
        org.conn.execute(stmt, (asset_id,))
        r = org.request("GET", generic_detail(org, asset_id), "admin")
        assert r.status_code == 500, stmt
        assert r.json() == GET_SERVER_ERROR, stmt
    # Null name: asset_name null and a bare inline disposition.
    org.conn.execute(
        "UPDATE file_assets SET attributes = '{\"name\": null, \"type\": \"application/pdf\"}'::jsonb"
        " WHERE id = %s",
        (asset_id,),
    )
    r = org.request("GET", generic_detail(org, asset_id), "admin")
    assert r.status_code == 200, r.text
    assert r.json()["asset_name"] is None
    disposition = parse_qs(urlparse(r.json()["asset_url"]).query)[
        "response-content-disposition"
    ][0]
    prefix, _, suffix = disposition.partition("; filename*=UTF-8''")
    assert prefix == "inline"
    assert len(suffix) == 32 and all(c in "0123456789abcdef" for c in suffix)
    # Soft-deleted rows are excluded.
    org.conn.execute(
        "UPDATE file_assets SET deleted_at = NOW() WHERE id = %s", (asset_id,)
    )
    r = org.request("GET", generic_detail(org, asset_id), "admin")
    assert r.status_code == 404
    assert r.json() == ASSET_NOT_FOUND


def test_v1_generic_get_query_count_and_timing(org):
    stats = _StatsDb(org.conn)
    if not dbstats.available(stats):
        pytest.skip("pg_stat_statements not preloaded: statement counting impossible")
    asset_id = _upload_generic(org)["asset_id"]
    _mark_uploaded(org, asset_id)
    url = generic_detail(org, asset_id)
    headers = {"X-Api-Key": org.tokens["admin"]}
    _, queries, median_ms, samples = _measure(
        org.client(), url, stats, headers=headers
    )
    print(
        f"PILOT_MEASURE v1_workspace_asset_get queries={queries} "
        f"median_ms={median_ms:.1f} samples={samples}"
    )
    assert queries > 0
    assert queries <= 100, queries
    assert median_ms <= 5000.0, median_ms


# ---------------------------------------------------------------------------
# workspace_asset.patch (v1 PATCH /api/v1/workspaces/{slug}/assets/{id}/)
# ---------------------------------------------------------------------------


@pytest.mark.parametrize("role", ROLES)
def test_v1_generic_patch_roles_and_shape(org, role):
    asset_id = _upload_generic(org)["asset_id"]
    before = _row(org, asset_id)["updated_at"]
    r = org.request(
        "PATCH", generic_detail(org, asset_id), role,
        json={"is_uploaded": True, "attributes": {"ignored": True}},
    )
    assert r.status_code == 204, r.text
    assert r.text == ""
    row = _row(org, asset_id)
    assert row["is_uploaded"] is True
    assert row["attributes"] == {
        "name": "report.pdf", "type": "application/pdf", "size": 204800
    }  # PB-1653: attributes ignored
    assert row["updated_at"] == before


def test_v1_generic_patch_is_uploaded_forms_and_errors(org):
    base = generic_base(org)
    asset_id = _upload_generic(org)["asset_id"]
    # Bodyless-ish "{}" keeps the current flag and answers 204.
    r = org.request("PATCH", generic_detail(org, asset_id), "admin", json={})
    assert r.status_code == 204
    assert _row(org, asset_id)["is_uploaded"] is False
    # Boolean spellings: 1/0, "True"/"0" accepted; 2/null/"maybe" rejected.
    for value, expected in ((1, True), (0, False), ("True", True), ("0", False)):
        r = org.request(
            "PATCH", generic_detail(org, asset_id), "admin",
            json={"is_uploaded": value},
        )
        assert r.status_code == 204, (value, r.text)
        assert _row(org, asset_id)["is_uploaded"] is expected, value
    r = org.request(
        "PATCH", generic_detail(org, asset_id), "admin", json={"is_uploaded": None}
    )
    assert r.status_code == 400
    assert r.json() == PAYLOAD_NOT_VALID
    for bad in (2, "maybe", [], {}):
        r = org.request(
            "PATCH", generic_detail(org, asset_id), "admin",
            json={"is_uploaded": bad},
        )
        assert r.status_code == 400, (bad, r.text)
        assert r.json() == INVALID_DETAIL, bad
    # URL resolution precedes auth.
    r = org.request(
        "PATCH", f"/api/v1/workspaces/{org.workspace['slug']}/assets/not-a-uuid/",
        None, json={},
    )
    assert r.status_code == 404
    assert r.json() == PAGE_NOT_FOUND
    r = org.request("PATCH", generic_detail(org, uuid.uuid4()), None, json={})
    assert r.status_code == 401
    assert r.json() == ANON
    r = org.client().patch(
        generic_detail(org, uuid.uuid4()), json={},
        headers={"X-Api-Key": "pi_dash_api_nope"},
    )
    assert r.status_code == 403
    assert r.json() == INVALID_TOKEN
    # Unknown asset / unknown workspace answer the same Asset-not-found body.
    r = org.request("PATCH", generic_detail(org, uuid.uuid4()), "admin", json={})
    assert r.status_code == 404
    assert r.json() == ASSET_NOT_FOUND
    r = org.request(
        "PATCH", f"/api/v1/workspaces/nope-{org.tag}/assets/{asset_id}/",
        "admin", json={},
    )
    assert r.status_code == 404
    assert r.json() == ASSET_NOT_FOUND
    # Cross-workspace slug misses even with a malformed body (lookup first).
    r = org.client().patch(
        f"/api/v1/workspaces/{org.workspace2['slug']}/assets/{asset_id}/",
        content=b"{bad",
        headers={
            "X-Api-Key": org.tokens["other_admin"],
            "Content-Type": "application/json",
        },
    )
    assert r.status_code == 404
    assert r.json() == ASSET_NOT_FOUND
    # Soft-deleted rows are excluded from the lookup.
    org.conn.execute(
        "UPDATE file_assets SET deleted_at = NOW() WHERE id = %s", (asset_id,)
    )
    r = org.request("PATCH", generic_detail(org, asset_id), "admin", json={})
    assert r.status_code == 404
    assert r.json() == ASSET_NOT_FOUND


def test_v1_user_lookup_ignores_is_deleted_flag(org):
    """PB-1642/PB-1657: the scoped lookup has no is_deleted predicate.

    A row soft-deleted by the legacy path (is_deleted true, deleted_at NULL)
    stays visible to the v1 user patch/delete lookups.
    """
    asset_id = _upload_user(org, "admin")["asset_id"]
    org.conn.execute(
        "UPDATE file_assets SET is_deleted = true WHERE id = %s", (asset_id,)
    )
    r = org.request(
        "PATCH", f"{USER}{asset_id}/", "admin", json={"attributes": {"re": 1}}
    )
    assert r.status_code == 204, r.text
    row = _row(org, asset_id)
    assert row["is_uploaded"] is True
    assert row["is_deleted"] is True
    assert row["attributes"] == {"re": 1}
    r = org.request("DELETE", f"{USER}{asset_id}/", "admin")
    assert r.status_code == 204, r.text
    assert _row(org, asset_id)["deleted_at"] is not None

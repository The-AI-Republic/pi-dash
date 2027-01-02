"""I-13 coverage: pin web ``workspace_invitation.*`` and
``workspace_member.list`` before they move onto shared typed operations.

Every case pins today's response, permission outcomes, guest read scope,
tenant isolation, validation precedence and the concurrent duplicate-invite
guard. The read probes print ``PILOT_MEASURE`` lines and assert generous
ceilings only.
"""

import threading
import time
import uuid

import psycopg
import pytest
from psycopg.rows import dict_row

from _harness import dbstats
from _harness.http import user_client
from _harness.settings import secret_key

from .test_workspace_core import INVITE_KEYS, MEMBER_KEYS, MEMBER_USER_KEYS

pytestmark = pytest.mark.contract

ANON = {"detail": "Authentication credentials were not provided."}
CLASS_DENIED = {"detail": "You do not have permission to perform this action."}
FORBIDDEN = {"error": "You don't have the required permissions."}
EMAILS_REQUIRED = {"error": "Emails are required"}
HIGHER_ROLE = {"error": "You cannot invite a user with higher role"}
INVITE_NOT_FOUND = {
    "detail": "No WorkspaceMemberInvite matches the given query."
}
MISSING_OBJECT = {"error": "The required object does not exist."}
INVITES_SENT = {"message": "Emails sent successfully"}
MEMBER_USER_KEYS_LITE = {
    "avatar", "avatar_url", "display_name", "first_name", "id", "is_bot",
    "last_name",
}


class _StatsDb:
    """dbstats adapter over the database-url-backed Database fixture."""

    def __init__(self, database):
        self.database = database

    def _connect(self):
        return psycopg.connect(self.database.conninfo, autocommit=True)

    def execute(self, sql, params=None):
        with self._connect() as conn, conn.cursor() as cur:
            cur.execute(sql, params or ())

    def fetchone(self, sql, params=None):
        with self._connect() as conn, conn.cursor(row_factory=dict_row) as cur:
            cur.execute(sql, params or ())
            return cur.fetchone()

    def fetchall(self, sql, params=None):
        with self._connect() as conn, conn.cursor(row_factory=dict_row) as cur:
            cur.execute(sql, params or ())
            return list(cur.fetchall())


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


@pytest.fixture
def i13(world):
    """Workspace with admin/member/guest personas plus a separate tenant.

    - ``user`` (world): workspace ADMIN (20) and owner.
    - ``other`` (world): workspace MEMBER (15).
    - ``guest``: workspace GUEST (5).
    - ``outsider``: ADMIN (20) of ``other_ws``, not a member of ``ws``.
    - ``bot`` (world): a workspace MEMBER (15) of ``ws`` (user row is_bot).
    """
    db = world["db"]
    user = world["user"]
    member = world["other"]
    ws = db.make_workspace("Acme I13", "i13ws", user["id"])
    db.make_workspace_member(ws["id"], user["id"], role=20)
    db.make_workspace_member(ws["id"], member["id"], role=15)
    db.make_workspace_member(ws["id"], world["bot"]["id"], role=15)

    guest = db.make_user("guest-i13@example.com", first_name="Guest", last_name="User")
    db.make_profile(guest["id"])
    db.make_workspace_member(ws["id"], guest["id"], role=5)

    outsider = db.make_user("outsider-i13@example.com", first_name="Out", last_name="Sider")
    db.make_profile(outsider["id"])
    other_ws = db.make_workspace("Other I13", "i13other", outsider["id"])
    db.make_workspace_member(other_ws["id"], outsider["id"], role=20)

    secret = secret_key()
    guest_key = db.mint_user_session(guest, secret)
    outsider_key = db.mint_user_session(outsider, secret)
    with user_client(world["user_key"]) as admin_api, \
            user_client(world["other_key"]) as member_api, \
            user_client(world["bot_key"]) as bot_api, \
            user_client(guest_key) as guest_api, \
            user_client(outsider_key) as outsider_api:
        yield {
            "db": db,
            "ws": ws,
            "other_ws": other_ws,
            "user": user,
            "member": member,
            "guest": guest,
            "bot": world["bot"],
            "outsider": outsider,
            "admin_api": admin_api,
            "member_api": member_api,
            "bot_api": bot_api,
            "guest_api": guest_api,
            "outsider_api": outsider_api,
            "admin_key": world["user_key"],
        }


def _base(ws):
    return f"/api/workspaces/{ws['slug']}/invitations/"


def _member_count(db, ws_id, email):
    with db.connect() as conn:
        row = conn.execute(
            "SELECT COUNT(*) FROM workspace_member_invites"
            " WHERE workspace_id = %s AND email = %s AND deleted_at IS NULL",
            (ws_id, email),
        ).fetchone()
    return row[0]


# ---------------------------------------------------------------------------
# workspace_invitation.list
# ---------------------------------------------------------------------------


def test_invitation_list_matrix_shape_and_isolation(i13, anon_api):
    db, ws, other_ws = i13["db"], i13["ws"], i13["other_ws"]
    first = db.make_invite(
        ws["id"], "first@example.com", role=15, created_by_id=i13["user"]["id"])
    db.make_invite(ws["id"], "second@example.com", role=5)
    gone = db.make_invite(ws["id"], "gone@example.com", role=5)
    with db.connect() as conn:
        conn.execute(
            "UPDATE workspace_member_invites SET deleted_at = now() WHERE id = %s",
            (gone["id"],))
        conn.commit()
    db.make_invite(other_ws["id"], "tenant@example.com", role=15)

    # Admin (20) and member (15) both pass the ClassAdmin gate.
    for client in (i13["admin_api"], i13["member_api"]):
        resp = client.get(_base(ws))
        assert resp.status_code == 200, resp.text[:300]
        body = resp.json()
        assert isinstance(body, list)
        assert [row["email"] for row in body] == [
            "second@example.com", "first@example.com"]
        for row in body:
            assert set(row.keys()) == INVITE_KEYS
        assert body[1]["id"] == first["id"]
        assert body[1]["workspace"]["slug"] == ws["slug"]
        assert body[1]["invite_link"].startswith(
            "/workspace-invitations/?invitation_id=")

    # Guest (5) and outsider refuse with the class denial; anon 401.
    for client in (i13["guest_api"], i13["outsider_api"]):
        resp = client.get(_base(ws))
        assert resp.status_code == 403, resp.text[:300]
        assert resp.json() == CLASS_DENIED
    resp = anon_api.get(_base(ws))
    assert resp.status_code == 401
    assert resp.json() == ANON

    # Tenant isolation: the other workspace's admin sees only its own row.
    resp = i13["outsider_api"].get(_base(other_ws))
    assert resp.status_code == 200
    assert [row["email"] for row in resp.json()] == ["tenant@example.com"]


def test_invitation_list_read_probe(i13):
    db = i13["db"]
    for n in range(3):
        db.make_invite(i13["ws"]["id"], "probe%d@example.com" % n, role=5)
    stats = _StatsDb(db)
    if not dbstats.available(stats):
        pytest.skip("pg_stat_statements not preloaded: statement counting impossible")
    _, queries, median_ms, samples = _measure(i13["admin_api"], _base(i13["ws"]), stats)
    print(
        f"PILOT_MEASURE web_workspace_invitation_list queries={queries} "
        f"median_ms={median_ms:.1f} samples={samples}"
    )
    assert queries > 0
    assert queries <= 200, queries
    assert median_ms <= 5000.0, median_ms


# ---------------------------------------------------------------------------
# workspace_invitation.create
# ---------------------------------------------------------------------------


def test_invitation_create_matrix_validation_and_effects(i13, anon_api):
    db, ws = i13["db"], i13["ws"]
    url = _base(ws)

    # Guest (5) / outsider / anon refuse before the body.
    for client in (i13["guest_api"], i13["outsider_api"]):
        resp = client.post(url, json={"emails": [
            {"email": "nope@example.com", "role": 5}]})
        assert resp.status_code == 403
        assert resp.json() == CLASS_DENIED
    resp = anon_api.post(url, json={"emails": [
        {"email": "nope@example.com", "role": 5}]})
    assert resp.status_code == 401
    assert resp.json() == ANON

    # Emails-required precedes role/body checks.
    for payload in ({}, {"emails": []}, {"emails": None}):
        resp = i13["admin_api"].post(url, json=payload)
        assert resp.status_code == 400
        assert resp.json() == EMAILS_REQUIRED

    # Role cap runs before the already-member check: a member (15) cannot
    # invite a role-20 address even when the address is already a member.
    resp = i13["member_api"].post(url, json={"emails": [
        {"email": i13["member"]["email"], "role": 20}]})
    assert resp.status_code == 400
    assert resp.json() == HIGHER_ROLE

    # Already-member 400 carries the workspace_users rendering.
    resp = i13["admin_api"].post(url, json={"emails": [
        {"email": i13["member"]["email"], "role": 5}]})
    assert resp.status_code == 400
    body = resp.json()
    assert body["error"] == "Some users are already member of workspace"
    member_row = body["workspace_users"][0]["member"]
    assert member_row["id"] == str(i13["member"]["id"])
    assert set(member_row.keys()) == MEMBER_USER_KEYS_LITE
    assert set(body["workspace_users"][0].keys()) == MEMBER_KEYS

    # PB-0829: invalid email interpolates the Python repr of the whole job
    # (single quotes, insertion order) between the fixed message halves.
    resp = i13["admin_api"].post(url, json={"emails": [
        {"email": "nope", "role": 5}]})
    assert resp.status_code == 400
    assert resp.json() == {
        "error": "Invalid email - {'email': 'nope', 'role': 5}"
        " provided a valid email address is required to send the invite"
    }

    # Success as member (15): invitees held for the email error precede the
    # bulk insert (nothing created when a later entry is invalid).
    resp = i13["member_api"].post(url, json={"emails": [
        {"email": "ok-i13@example.com", "role": 5},
        {"email": "bad-i13", "role": 5}]})
    assert resp.status_code == 400
    assert _member_count(db, ws["id"], "ok-i13@example.com") == 0

    # Whitespace around the address fails validation on the raw value
    # (validation runs before the strip/lower that builds the stored row).
    resp = i13["member_api"].post(url, json={"emails": [
        {"email": "  Mixed-Case@Example.com "}]})
    assert resp.status_code == 400
    assert resp.json()["error"].startswith("Invalid email - ")

    # Success: 200 message, row created; omitted role defaults to 5 and the
    # stored address is lower-cased.
    resp = i13["member_api"].post(url, json={"emails": [
        {"email": "Mixed-Case@Example.com"}]})
    assert resp.status_code == 200, resp.text[:300]
    assert resp.json() == INVITES_SENT
    with db.connect() as conn:
        row = conn.execute(
            "SELECT role, accepted, created_by_id, token FROM workspace_member_invites"
            " WHERE workspace_id = %s AND email = %s AND deleted_at IS NULL",
            (ws["id"], "mixed-case@example.com"),
        ).fetchone()
    assert row[0] == 5
    assert row[1] is False
    assert str(row[2]) == i13["member"]["id"]
    assert row[3]

    # Admin (20) can invite a role-20 address; duplicate live invite is
    # silently skipped (ignore_conflicts) and still 200 with one row.
    resp = i13["admin_api"].post(url, json={"emails": [
        {"email": "boss-i13@example.com", "role": 20}]})
    assert resp.status_code == 200
    resp = i13["admin_api"].post(url, json={"emails": [
        {"email": "boss-i13@example.com", "role": 20}]})
    assert resp.status_code == 200
    assert resp.json() == INVITES_SENT
    assert _member_count(db, ws["id"], "boss-i13@example.com") == 1


# ---------------------------------------------------------------------------
# workspace_invitation.get
# ---------------------------------------------------------------------------


def test_invitation_get_matrix_and_missing(i13, anon_api):
    db, ws, other_ws = i13["db"], i13["ws"], i13["other_ws"]
    inv = db.make_invite(
        ws["id"], "one@example.com", role=15, created_by_id=i13["user"]["id"])
    foreign = db.make_invite(other_ws["id"], "foreign@example.com", role=5)
    gone = db.make_invite(ws["id"], "gone@example.com", role=5)
    with db.connect() as conn:
        conn.execute(
            "UPDATE workspace_member_invites SET deleted_at = now() WHERE id = %s",
            (gone["id"],))
        conn.commit()
    url = f"{_base(ws)}{inv['id']}/"

    for client in (i13["admin_api"], i13["member_api"]):
        resp = client.get(url)
        assert resp.status_code == 200, resp.text[:300]
        body = resp.json()
        assert set(body.keys()) == INVITE_KEYS
        assert body["id"] == inv["id"]
        assert body["role"] == 15

    for client in (i13["guest_api"], i13["outsider_api"]):
        resp = client.get(url)
        assert resp.status_code == 403
        assert resp.json() == CLASS_DENIED
    resp = anon_api.get(url)
    assert resp.status_code == 401
    assert resp.json() == ANON

    # Missing, soft-deleted and cross-workspace identities all 404 with the
    # inherited-retrieve detail body.
    for bad in (uuid.uuid4(), uuid.UUID(gone["id"]), uuid.UUID(foreign["id"])):
        resp = i13["admin_api"].get(f"{_base(ws)}{bad}/")
        assert resp.status_code == 404
        assert resp.json() == INVITE_NOT_FOUND

    stats = _StatsDb(db)
    if not dbstats.available(stats):
        pytest.skip("pg_stat_statements not preloaded: statement counting impossible")
    _, queries, median_ms, samples = _measure(i13["admin_api"], url, stats)
    print(
        f"PILOT_MEASURE web_workspace_invitation_get queries={queries} "
        f"median_ms={median_ms:.1f} samples={samples}"
    )
    assert queries > 0
    assert queries <= 200, queries
    assert median_ms <= 5000.0, median_ms


# ---------------------------------------------------------------------------
# workspace_invitation.update
# ---------------------------------------------------------------------------


def test_invitation_patch_matrix_validation_and_ignored_email(i13, anon_api):
    db, ws = i13["db"], i13["ws"]
    inv = db.make_invite(
        ws["id"], "patch@example.com", role=15,
        created_by_id=i13["user"]["id"], token="tok-i13")
    url = f"{_base(ws)}{inv['id']}/"

    # Admin and member both update; updated_by stamps the caller.
    resp = i13["admin_api"].patch(url, json={"role": 5, "accepted": True})
    assert resp.status_code == 200, resp.text[:400]
    body = resp.json()
    assert set(body.keys()) == INVITE_KEYS
    assert body["role"] == 5
    assert body["accepted"] is True
    assert body["updated_by"] == i13["user"]["id"]

    resp = i13["member_api"].patch(url, json={"role": "15"})
    assert resp.status_code == 200, resp.text[:400]
    assert resp.json()["role"] == 15
    assert resp.json()["updated_by"] == i13["member"]["id"]

    # `email` is not a serializer field: it is ignored on PATCH.
    resp = i13["admin_api"].patch(url, json={"email": "changed@example.com"})
    assert resp.status_code == 200
    assert resp.json()["email"] == "patch@example.com"

    # Empty PATCH re-saves and 200s.
    assert i13["admin_api"].patch(url, json={}).status_code == 200

    # Field errors accumulate in serializer field order and never write.
    resp = i13["admin_api"].patch(url, json={
        "deleted_at": "not-a-date",
        "accepted": "maybe",
        "role": 99,
        "created_by": "not-a-uuid",
    })
    assert resp.status_code == 400
    body = resp.json()
    assert list(body.keys()) == ["deleted_at", "accepted", "role", "created_by"]
    assert body["role"] == ['"99" is not a valid choice.']
    assert body["accepted"] == ["Must be a valid boolean."]
    with db.connect() as conn:
        row = conn.execute(
            "SELECT role, accepted, email, deleted_at, updated_by_id"
            " FROM workspace_member_invites WHERE id = %s",
            (inv["id"],),
        ).fetchone()
    assert row[0] == 15
    assert row[1] is True
    assert row[2] == "patch@example.com"
    assert row[3] is None
    assert str(row[4]) == i13["user"]["id"]

    # A non-dict body reaches the serializer 400 (not a 500 on this route).
    resp = i13["admin_api"].patch(url, json=["role"])
    assert resp.status_code == 400
    assert resp.json() == {
        "non_field_errors": [
            "Invalid data. Expected a dictionary, but got list."
        ]
    }

    # Guest / outsider / anon gates.
    for client in (i13["guest_api"], i13["outsider_api"]):
        resp = client.patch(url, json={"role": 5})
        assert resp.status_code == 403
        assert resp.json() == CLASS_DENIED
    resp = anon_api.patch(url, json={"role": 5})
    assert resp.status_code == 401
    assert resp.json() == ANON

    # Missing invite: inherited retrieve miss body.
    resp = i13["admin_api"].patch(f"{_base(ws)}{uuid.uuid4()}/", json={"role": 5})
    assert resp.status_code == 404
    assert resp.json() == INVITE_NOT_FOUND


# ---------------------------------------------------------------------------
# workspace_invitation.delete
# ---------------------------------------------------------------------------


def test_invitation_delete_matrix_soft_delete_and_missing(i13, anon_api):
    db, ws = i13["db"], i13["ws"]

    # Member (15) may delete too (ClassAdmin gate admits members).
    inv = db.make_invite(ws["id"], "del@example.com", role=5)
    url = f"{_base(ws)}{inv['id']}/"
    resp = i13["member_api"].delete(url)
    assert resp.status_code == 204, resp.text[:300]
    with db.connect() as conn:
        row = conn.execute(
            "SELECT deleted_at, updated_by_id FROM workspace_member_invites"
            " WHERE id = %s",
            (inv["id"],),
        ).fetchone()
    assert row[0] is not None
    assert str(row[1]) == i13["member"]["id"]
    assert i13["admin_api"].get(_base(ws)).json() == []
    # Second delete misses through the custom destroy error body.
    resp = i13["admin_api"].delete(url)
    assert resp.status_code == 404
    assert resp.json() == MISSING_OBJECT

    # An accepted invite still soft-deletes on the web route.
    accepted = db.make_invite(ws["id"], "acc@example.com", role=15, accepted=True)
    resp = i13["admin_api"].delete(f"{_base(ws)}{accepted['id']}/")
    assert resp.status_code == 204

    # Guest / outsider / anon gates.
    live = db.make_invite(ws["id"], "live@example.com", role=5)
    live_url = f"{_base(ws)}{live['id']}/"
    for client in (i13["guest_api"], i13["outsider_api"]):
        resp = client.delete(live_url)
        assert resp.status_code == 403
        assert resp.json() == CLASS_DENIED
    resp = anon_api.delete(live_url)
    assert resp.status_code == 401
    assert resp.json() == ANON

    resp = i13["admin_api"].delete(f"{_base(ws)}{uuid.uuid4()}/")
    assert resp.status_code == 404
    assert resp.json() == MISSING_OBJECT


# ---------------------------------------------------------------------------
# workspace_member.list
# ---------------------------------------------------------------------------


def test_workspace_member_list_shapes_scope_and_read_probe(i13, anon_api):
    db, ws = i13["db"], i13["ws"]
    url = f"/api/workspaces/{ws['slug']}/members/"

    # Admin and member requesters get the admin shape: MEMBER_KEYS with the
    # 9-key admin user lite.
    for client in (i13["admin_api"], i13["member_api"]):
        resp = client.get(url)
        assert resp.status_code == 200, resp.text[:300]
        body = resp.json()
        assert isinstance(body, list) and len(body) == 4
        for row in body:
            assert set(row.keys()) == MEMBER_KEYS
            assert set(row["member"].keys()) == MEMBER_USER_KEYS
        by_member = {row["member"]["id"]: row for row in body}
        assert by_member[i13["user"]["id"]]["role"] == 20
        assert by_member[i13["member"]["id"]]["role"] == 15
        assert by_member[i13["guest"]["id"]]["role"] == 5

    # Guest read scope: the guest passes the workspace gate and sees the
    # 7-key lite user shape (no email / last_login_medium).
    resp = i13["guest_api"].get(url)
    assert resp.status_code == 200, resp.text[:300]
    body = resp.json()
    assert len(body) == 4
    for row in body:
        assert set(row.keys()) == MEMBER_KEYS
        assert set(row["member"].keys()) == MEMBER_USER_KEYS_LITE

    # Soft-deleted members are excluded from the list.
    with db.connect() as conn:
        conn.execute(
            "UPDATE workspace_members SET deleted_at = now()"
            " WHERE workspace_id = %s AND member_id = %s",
            (ws["id"], i13["guest"]["id"]),
        )
        conn.commit()
    body = i13["admin_api"].get(url).json()
    assert len(body) == 3
    assert i13["guest"]["id"] not in {row["member"]["id"] for row in body}

    # Outsider and anon gates.
    resp = i13["outsider_api"].get(url)
    assert resp.status_code == 403
    assert resp.json() == FORBIDDEN
    resp = anon_api.get(url)
    assert resp.status_code == 401
    assert resp.json() == ANON

    stats = _StatsDb(db)
    if not dbstats.available(stats):
        pytest.skip("pg_stat_statements not preloaded: statement counting impossible")
    _, queries, median_ms, samples = _measure(i13["admin_api"], url, stats)
    print(
        f"PILOT_MEASURE web_workspace_member_list queries={queries} "
        f"median_ms={median_ms:.1f} samples={samples}"
    )
    assert queries > 0
    assert queries <= 200, queries
    assert median_ms <= 5000.0, median_ms


# ---------------------------------------------------------------------------
# Concurrent guard
# ---------------------------------------------------------------------------


def _concurrently(calls):
    barrier = threading.Barrier(len(calls))
    results = {}

    def runner(label, fn):
        barrier.wait(timeout=10)
        results[label] = fn()

    threads = [threading.Thread(target=runner, args=item) for item in calls]
    for thread in threads:
        thread.start()
    for thread in threads:
        thread.join(timeout=20)
    assert not any(t.is_alive() for t in threads), "concurrent call hung"
    return results


def test_concurrent_invitation_create_same_email_one_row(i13, world):
    db, ws = i13["db"], i13["ws"]
    url = _base(ws)
    email = "race-i13@example.com"

    def post():
        with user_client(world["user_key"]) as client:
            return client.post(url, json={"emails": [{"email": email, "role": 5}]})

    results = _concurrently([("a", post), ("b", post)])
    for label, resp in results.items():
        assert resp.status_code == 200, (label, resp.status_code, resp.text[:300])
        assert resp.json() == INVITES_SENT
    # The partial unique index plus ignore_conflicts leaves one live row.
    assert _member_count(db, ws["id"], email) == 1

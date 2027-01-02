"""I-16 coverage: pin the web sticky family actions before they move onto
shared operations.

In scope on this frontend: ``sticky.create``, ``sticky.update``,
``sticky.delete``, ``sticky.get`` and ``sticky.list`` under
``/api/workspaces/<slug>/stickies/``.

Every case pins today's response shape, permission outcomes (role by role,
creator, workspace admin, non-member/outsider), validation precedence,
ported-bug pins and tenant isolation. Read probes print ``PILOT_MEASURE``
lines and assert only generous ceilings so they stay green once the
operation removes statements.
"""

import json
import time
import uuid

import pytest
from psycopg.rows import dict_row

from _harness import dbstats, user_client
from _harness.api import anon_client
from _harness.settings import secret_key

pytestmark = pytest.mark.contract

FORBIDDEN = {"error": "You don't have the required permissions."}
ANON = {"detail": "Authentication credentials were not provided."}
STICKY_NOT_FOUND = {"detail": "No Sticky matches the given query."}
PAGE_NOT_FOUND = {"error": "Page not found."}
NULL_MSG = "This field may not be null."
INVALID_STR = "Not a valid string."
FLOAT_MSG = "A valid number is required."
SERVER_ERROR = {"error": "Something went wrong please try again later"}
INVALID_UUID_MSG = "\u201cnot-a-uuid\u201d is not a valid UUID."

STICKY_KEYS = [
    "id",
    "created_at",
    "updated_at",
    "deleted_at",
    "name",
    "description",
    "description_html",
    "description_stripped",
    "description_binary",
    "logo_props",
    "color",
    "background_color",
    "sort_order",
    "created_by",
    "updated_by",
    "workspace",
    "owner",
]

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

ROLES = ("admin", "member", "guest")


class Org:
    def __init__(self, db, conn, workspace, workspace2, users, keys):
        self.db = db
        self.conn = conn
        self.workspace = workspace
        self.workspace2 = workspace2
        self.users = users
        self.keys = keys

    def client(self, role=None):
        if role is None:
            return anon_client()
        return user_client(self.keys[role])

    def request(self, method, path, role=None, **kw):
        with self.client(role) as client:
            return client.request(method, path, **kw)

    def uid(self, role):
        return self.users[role]["id"]


@pytest.fixture
def org(world):
    db = world["db"]
    admin = world["user"]
    member = world["other"]
    guest = db.make_user("guest-i16-sticky@example.com", first_name="Guest", last_name="Sticky")
    outsider = db.make_user(
        "outsider-i16-sticky@example.com", first_name="Out", last_name="Sider"
    )
    other_admin = db.make_user(
        "other-admin-i16-sticky@example.com", first_name="Other", last_name="Admin"
    )
    for user in (guest, outsider, other_admin):
        db.make_profile(user["id"])
    ws = db.make_workspace("Acme I16", "acme-i16", admin["id"])
    db.make_workspace_member(ws["id"], admin["id"], role=20)
    db.make_workspace_member(ws["id"], member["id"], role=15)
    db.make_workspace_member(ws["id"], guest["id"], role=5)
    ws2 = db.make_workspace("Beta I16", "beta-i16", other_admin["id"])
    db.make_workspace_member(ws2["id"], other_admin["id"], role=20)
    secret = secret_key()
    conn = db.connect()
    org_obj = Org(
        db,
        conn,
        ws,
        ws2,
        {
            "admin": admin,
            "member": member,
            "guest": guest,
            "outsider": outsider,
            "other_admin": other_admin,
        },
        {
            "admin": world["user_key"],
            "member": world["other_key"],
            "guest": db.mint_user_session(guest, secret),
            "outsider": db.mint_user_session(outsider, secret),
            "other_admin": db.mint_user_session(other_admin, secret),
        },
    )
    try:
        yield org_obj
    finally:
        conn.close()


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


def _measure(client, url, stats, expect=200, runs=5):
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


def base(org, ws="workspace"):
    slug = org.workspace["slug"] if ws == "workspace" else org.workspace2["slug"]
    return f"/api/workspaces/{slug}/stickies/"


def detail(org, pk, ws="workspace"):
    return f"{base(org, ws)}{pk}/"


def _slot(org, role):
    return org.uid(role)


def _insert_sticky(org, *, owner="admin", created_by=None, ws="workspace", **over):
    row_id = over.pop("id", str(uuid.uuid4()))
    workspace = org.workspace if ws == "workspace" else org.workspace2
    owner_id = org.uid(owner)
    created_by_id = org.uid(created_by) if created_by is not None else owner_id
    fields = {
        "deleted_at": None,
        "name": "seeded",
        "description": "{}",
        "description_html": "<p>seeded</p>",
        "description_stripped": "seeded",
        "description_binary": None,
        "logo_props": "{}",
        "color": None,
        "background_color": None,
        "sort_order": 100.0,
        "updated_by_id": None,
    }
    fields.update(over)
    with org.conn.cursor() as cur:
        cur.execute(
            """INSERT INTO stickies
               (id, created_at, updated_at, deleted_at, name, description,
                description_html, description_stripped, description_binary,
                logo_props, color, background_color, sort_order,
                created_by_id, updated_by_id, workspace_id, owner_id)
               VALUES (%s, now(), now(), %s, %s, %s::jsonb, %s, %s, %s,
                       %s::jsonb, %s, %s, %s, %s, %s, %s, %s)""",
            (
                row_id,
                fields["deleted_at"],
                fields["name"],
                fields["description"],
                fields["description_html"],
                fields["description_stripped"],
                fields["description_binary"],
                fields["logo_props"],
                fields["color"],
                fields["background_color"],
                fields["sort_order"],
                created_by_id,
                fields["updated_by_id"],
                workspace["id"],
                owner_id,
            ),
        )
    org.conn.commit()
    return row_id


def _row(org, pk):
    with org.conn.cursor(row_factory=dict_row) as cur:
        cur.execute("SELECT * FROM stickies WHERE id = %s", (pk,))
        return cur.fetchone()


def _create(org, role="admin", ws="workspace", **payload):
    r = org.request("POST", base(org, ws), role, json=payload)
    assert r.status_code == 201, r.text
    return r.json()


# ---------------------------------------------------------------------------
# sticky.create
# ---------------------------------------------------------------------------


@pytest.mark.parametrize("role", ROLES)
def test_web_sticky_create_roles_and_shape(org, role):
    r = org.request(
        "POST",
        base(org),
        role,
        json={"name": "note", "description_html": "<p>hello world</p>"},
    )
    assert r.status_code == 201, r.text
    body = r.json()
    assert list(body) == STICKY_KEYS
    assert body["name"] == "note"
    assert body["description"] == {}
    assert body["description_html"] == "<p>hello world</p>"
    assert body["description_stripped"] == "hello world"
    assert body["description_binary"] is None
    assert body["logo_props"] == {}
    assert body["color"] is None
    assert body["background_color"] is None
    assert body["sort_order"] == 65535.0
    assert body["created_by"] == org.uid(role)
    assert body["updated_by"] is None
    assert body["deleted_at"] is None
    assert body["workspace"] == org.workspace["id"]
    assert body["owner"] == org.uid(role)
    stored = _row(org, body["id"])
    assert str(stored["owner_id"]) == org.uid(role)
    assert str(stored["created_by_id"]) == org.uid(role)
    assert stored["updated_by_id"] is None


def test_web_sticky_create_anonymous_and_outsider(org):
    r = org.request("POST", base(org), None, json={"name": "x"})
    assert r.status_code == 401
    assert r.json() == ANON
    r = org.request("POST", base(org), "outsider", json={"name": "x"})
    assert r.status_code == 403
    assert r.json() == FORBIDDEN
    r = org.request("POST", base(org, "workspace2"), "outsider", json={"name": "x"})
    assert r.status_code == 403
    # A member of workspace 1 is an outsider on workspace 2.
    r = org.request("POST", base(org, "workspace2"), "admin", json={"name": "x"})
    assert r.status_code == 403
    assert r.json() == FORBIDDEN


def test_web_sticky_create_sort_sequence_pb0857(org):
    first = _create(org, "admin", name="first", sort_order=42)
    assert first["sort_order"] == 42.0
    # PB-0857: explicit sort_order is ignored once the workspace has rows.
    second = _create(org, "admin", name="second", sort_order=7)
    assert second["sort_order"] == 10042.0
    # Soft-deleted rows do not count towards MAX(sort_order).
    assert org.request("DELETE", detail(org, second["id"]), "admin").status_code == 204
    third = _create(org, "admin", name="third", sort_order=1)
    assert third["sort_order"] == 10042.0
    # A row in another workspace does not affect this workspace's sequence.
    other = _create(org, "other_admin", ws="workspace2", name="other", sort_order=999)
    assert other["sort_order"] == 999.0
    # An empty body creates a row with model defaults.
    r = org.request("POST", base(org), "member", json={})
    assert r.status_code == 201, r.text
    body = r.json()
    assert body["name"] is None
    assert body["description"] == {}
    assert body["description_html"] == "<p></p>"
    assert body["description_stripped"] == ""
    assert body["logo_props"] == {}
    assert body["sort_order"] == 20042.0


def test_web_sticky_create_defaults_first_row(org):
    r = org.request("POST", base(org), "admin", json={})
    assert r.status_code == 201, r.text
    assert r.json()["sort_order"] == 65535.0


def test_web_sticky_create_read_only_and_binary_input_pb0864(org):
    # Read-only keys are silently dropped; invalid description_binary input
    # never validates (PB-0864).
    r = org.request(
        "POST",
        base(org),
        "member",
        json={
            "name": "kept",
            "description_binary": "not-base64!!!___",
            "id": str(uuid.uuid4()),
            "created_at": "2000-01-01T00:00:00Z",
            "updated_at": "2000-01-01T00:00:00Z",
            "workspace": str(uuid.uuid4()),
            "owner": str(uuid.uuid4()),
            "unknown_key": {"ignored": True},
        },
    )
    assert r.status_code == 201, r.text
    body = r.json()
    assert body["name"] == "kept"
    assert body["description_binary"] is None
    assert body["workspace"] == org.workspace["id"]
    assert body["owner"] == org.uid("member")
    assert body["created_at"].startswith("20") and not body["created_at"].startswith("2000")


def test_web_sticky_create_audit_and_deleted_at_input(org):
    # created_by input is overwritten with the actor on create; updated_by
    # stays null.
    body = _create(
        org,
        "admin",
        name="audit",
        created_by=org.uid("member"),
        updated_by=org.uid("member"),
    )
    assert body["created_by"] == org.uid("admin")
    assert body["updated_by"] is None
    # deleted_at input is honored: a row can be born deleted and the create
    # still answers 201 with the row.
    born = _create(org, "admin", name="born-deleted", deleted_at="2026-01-02T03:04:05Z")
    assert born["deleted_at"] is not None
    assert org.request("GET", detail(org, born["id"]), "admin").status_code == 404
    listed = org.request("GET", base(org), "admin").json()["results"]
    assert born["id"] not in [row["id"] for row in listed]
    stored = _row(org, born["id"])
    assert stored["deleted_at"] is not None


def test_web_sticky_create_html_sanitization_and_aliases(org):
    body = _create(
        org,
        "admin",
        name=123,
        description={"blocks": [{"type": "paragraph"}]},
        description_html='<p onclick="x()">hi <strong>there</strong><script>e()</script></p>',
        description_stripped="ignored",
        logo_props={"icon": "a"},
        color="#112233",
        background_color="#445566",
    )
    assert body["name"] == "123"
    assert body["description"] == {"blocks": [{"type": "paragraph"}]}
    assert body["description_html"] == "<p>hi <strong>there</strong></p>"
    assert body["description_stripped"] == "hi there"
    assert body["logo_props"] == {"icon": "a"}
    assert body["color"] == "#112233"
    assert body["background_color"] == "#445566"
    # Empty html collapses description_stripped to null.
    empty = _create(org, "member", name="empty-html", description_html="")
    assert empty["description_html"] == ""
    assert empty["description_stripped"] is None
    # Float and integer values coerce through str() for CharFields and
    # numbers for sort_order.
    coerced = _create(org, "member", name=1.5, color=7)
    assert coerced["name"] == "1.5"
    assert coerced["color"] == "7"


def test_web_sticky_create_body_parsing_errors(org):
    for raw, expected in (
        (b"{not json", None),
        (b"null", {"non_field_errors": ["No data provided"]}),
        (b"[]", {"non_field_errors": ["Invalid data. Expected a dictionary, but got list."]}),
        (b"5", {"non_field_errors": ["Invalid data. Expected a dictionary, but got int."]}),
        (b"1.5", {"non_field_errors": ["Invalid data. Expected a dictionary, but got float."]}),
        (b"true", {"non_field_errors": ["Invalid data. Expected a dictionary, but got bool."]}),
        (b'"text"', {"non_field_errors": ["Invalid data. Expected a dictionary, but got str."]}),
    ):
        r = org.request(
            "POST",
            base(org),
            "admin",
            content=raw,
            headers={"Content-Type": "application/json"},
        )
        assert r.status_code == 400, (raw, r.text)
        body = r.json()
        if expected is None:
            assert body["detail"].startswith("JSON parse error - ")
        else:
            assert body == expected
    # A form-encoded body is not JSON for this handler.
    r = org.request(
        "POST",
        base(org),
        "admin",
        content=b"name=form",
        headers={"Content-Type": "application/x-www-form-urlencoded"},
    )
    assert r.status_code == 400
    assert r.json()["detail"].startswith("JSON parse error - ")


def test_web_sticky_create_field_validation(org):
    cases = [
        ({"description": None}, {"description": [NULL_MSG]}),
        ({"logo_props": None}, {"logo_props": [NULL_MSG]}),
        ({"description_html": None}, {"description_html": [NULL_MSG]}),
        ({"sort_order": None}, {"sort_order": [NULL_MSG]}),
        ({"sort_order": "abc"}, {"sort_order": [FLOAT_MSG]}),
        ({"name": {"a": 1}}, {"name": [INVALID_STR]}),
        ({"name": True}, {"name": [INVALID_STR]}),
        ({"description_html": ["x"]}, {"description_html": [INVALID_STR]}),
        ({"description_stripped": ["x"]}, {"description_stripped": [INVALID_STR]}),
        (
            {"color": "x" * 256},
            {"color": ["Ensure this field has no more than 255 characters."]},
        ),
        (
            {"background_color": "x" * 256},
            {"background_color": ["Ensure this field has no more than 255 characters."]},
        ),
        ({"created_by": "not-a-uuid"}, {"created_by": [INVALID_UUID_MSG]}),
        ({"created_by": 5}, {"created_by": ['Invalid pk "5" - object does not exist.']}),
        ({"created_by": True}, {"created_by": ["Incorrect type. Expected pk value, received bool."]}),
        ({"updated_by": "not-a-uuid"}, {"updated_by": [INVALID_UUID_MSG]}),
        ({"deleted_at": "not-a-date"}, {"deleted_at": ["Datetime has wrong format."]}),
    ]
    for payload, expected in cases:
        r = org.request("POST", base(org), "admin", json=payload)
        assert r.status_code == 400, (payload, r.text)
        body = r.json()
        for field, messages in expected.items():
            assert field in body, (payload, body)
            assert body[field][0].startswith(messages[0]), (payload, body)
    # Nonexistent FK user is a field error after shape validation.
    missing = str(uuid.uuid4())
    r = org.request("POST", base(org), "admin", json={"created_by": missing})
    assert r.status_code == 400
    assert r.json() == {
        "created_by": [f'Invalid pk "{missing}" - object does not exist.']
    }
    # Multiple invalid fields report together in field order.
    r = org.request(
        "POST",
        base(org),
        "admin",
        json={"description": None, "sort_order": "abc", "name": []},
    )
    assert r.status_code == 400
    assert list(r.json()) == ["name", "description", "sort_order"]


# ---------------------------------------------------------------------------
# sticky.list
# ---------------------------------------------------------------------------


@pytest.mark.parametrize("role", ROLES)
def test_web_sticky_list_roles_scope_and_shape(org, role):
    mine = _create(org, role, name=f"{role}-note", description_html="<p>mine</p>")
    other_role = "admin" if role != "admin" else "member"
    _create(org, other_role, name="other-note")
    r = org.request("GET", base(org), role)
    assert r.status_code == 200, r.text
    body = r.json()
    assert set(body) == LIST_KEYS
    assert [row["id"] for row in body["results"]] == [mine["id"]]
    assert list(body["results"][0]) == STICKY_KEYS
    assert body["total_count"] == 1
    assert body["count"] == 1
    assert body["total_pages"] == 1
    assert body["next_page_results"] is False
    assert body["prev_page_results"] is False


def test_web_sticky_list_anonymous_and_outsider(org):
    r = org.request("GET", base(org), None)
    assert r.status_code == 401
    assert r.json() == ANON
    r = org.request("GET", base(org), "outsider")
    assert r.status_code == 403
    assert r.json() == FORBIDDEN


def test_web_sticky_list_order_and_filters(org):
    old_high = _insert_sticky(
        org,
        name="high",
        sort_order=300.0,
        description_stripped="needle one",
    )
    new_low = _insert_sticky(
        org,
        name="low",
        sort_order=100.0,
        description_stripped="haystack",
        deleted_at="2026-01-01T00:00:00Z",
    )
    percent = _insert_sticky(
        org, name="percent", sort_order=200.0, description_stripped="100% match"
    )
    underscore = _insert_sticky(
        org, name="underscore", sort_order=150.0, description_stripped="a_b"
    )
    # Backdate high so -created_at would put it last; web order is -sort_order.
    with org.conn.cursor() as cur:
        cur.execute(
            "UPDATE stickies SET created_at = now() - interval '10 days' WHERE id = %s",
            (old_high,),
        )
    org.conn.commit()
    rows = org.request("GET", base(org), "admin").json()["results"]
    assert [row["id"] for row in rows] == [old_high, percent, underscore]
    # ?query= matches description_stripped case-insensitively.
    rows = org.request("GET", base(org), "admin", params={"query": "NEEDLE"}).json()["results"]
    assert [row["id"] for row in rows] == [old_high]
    # Empty / falsy query is unfiltered.
    assert len(org.request("GET", base(org), "admin", params={"query": ""}).json()["results"]) == 3
    # LIKE wildcards are escaped: '%' matches only the literal percent row.
    rows = org.request("GET", base(org), "admin", params={"query": "%"}).json()["results"]
    assert [row["id"] for row in rows] == [percent]
    rows = org.request("GET", base(org), "admin", params={"query": "_"}).json()["results"]
    assert [row["id"] for row in rows] == [underscore]
    # Soft-deleted rows never appear.
    assert new_low not in [row["id"] for row in rows]


def test_web_sticky_list_pagination_and_errors(org):
    first = _create(org, "admin", name="first")
    second = _create(org, "admin", name="second")
    r = org.request("GET", base(org), "admin", params={"per_page": 1})
    assert r.status_code == 200, r.text
    body = r.json()
    assert len(body["results"]) == 1
    assert body["results"][0]["id"] == second["id"]
    assert body["total_count"] == 2
    assert body["total_pages"] == 2
    assert body["next_page_results"] is True
    assert body["prev_page_results"] is False
    assert body["next_cursor"]
    # Following the next cursor yields the remaining row.
    r2 = org.request(
        "GET", base(org), "admin", params={"per_page": 1, "cursor": body["next_cursor"]}
    )
    assert r2.status_code == 200, r2.text
    page2 = r2.json()
    assert [row["id"] for row in page2["results"]] == [first["id"]]
    for params in (
        {"per_page": "abc"},
        {"per_page": 1001},
        {"cursor": "garbage"},
    ):
        r = org.request("GET", base(org), "admin", params=params)
        assert r.status_code == 400, (params, r.text)
        assert "detail" in r.json(), (params, r.text)
    # Zero / negative per_page divide by zero or slice negatively -> 500.
    for params in ({"per_page": 0}, {"per_page": -1}):
        r = org.request("GET", base(org), "admin", params=params)
        assert r.status_code == 500, (params, r.text)
        assert r.json() == SERVER_ERROR


def test_web_sticky_list_query_count_and_timing(org):
    stats = _StatsDb(org.conn)
    if not dbstats.available(stats):
        pytest.skip("pg_stat_statements not preloaded: statement counting impossible")
    for i in range(3):
        _create(org, "admin", name=f"measure-{i}", description_html="<p>m</p>")
    _, queries, median_ms, samples = _measure(org.client("admin"), base(org), stats)
    print(
        f"PILOT_MEASURE web_sticky_list queries={queries} "
        f"median_ms={median_ms:.1f} samples={samples}"
    )
    assert queries > 0
    assert queries <= 100, queries
    assert median_ms <= 5000.0, median_ms


# ---------------------------------------------------------------------------
# sticky.get
# ---------------------------------------------------------------------------


def test_web_sticky_get_roles_scope_and_non_member_pb0769_pb0856(org):
    # Creator-owner rows: each role reads its own row.
    rows = {}
    for role in ROLES:
        rows[role] = _create(org, role, name=f"{role}-note")
    for role in ROLES:
        r = org.request("GET", detail(org, rows[role]["id"]), role)
        assert r.status_code == 200, (role, r.text)
        assert r.json() == rows[role]
        assert list(r.json()) == STICKY_KEYS
    # Another owner's row 404s; non-canonical pk 404s at the resolver gate
    # before auth; canonical unknown pk is a scoped 404 after auth.
    r = org.request("GET", detail(org, rows["admin"]["id"]), "member")
    assert r.status_code == 404
    assert r.json() == STICKY_NOT_FOUND
    r = org.request("GET", detail(org, "not-a-uuid"), "member")
    assert r.status_code == 404
    assert r.json() == PAGE_NOT_FOUND
    r = org.request("GET", detail(org, "not-a-uuid"), None)
    assert r.status_code == 404
    assert r.json() == PAGE_NOT_FOUND
    r = org.request("GET", detail(org, str(uuid.uuid4()).upper()), "member")
    assert r.status_code == 404
    assert r.json() == PAGE_NOT_FOUND
    r = org.request("GET", detail(org, str(uuid.uuid4())), "member")
    assert r.status_code == 404
    assert r.json() == STICKY_NOT_FOUND
    r = org.request("GET", detail(org, rows["admin"]["id"]), None)
    assert r.status_code == 401
    assert r.json() == ANON
    # PB-0769 / PB-0856: retrieve is the auth-only ModelViewSet default with
    # no workspace membership gate. A non-member with an owned row (seeded)
    # reads it with 200.
    orphan = _insert_sticky(org, owner="outsider", name="outsider-own")
    r = org.request("GET", detail(org, orphan), "outsider")
    assert r.status_code == 200, r.text
    assert r.json()["name"] == "outsider-own"
    assert r.json()["owner"] == org.uid("outsider")
    # Without an owned row the same non-member gets the scoped 404, never 403.
    r = org.request("GET", detail(org, rows["guest"]["id"]), "outsider")
    assert r.status_code == 404
    assert r.json() == STICKY_NOT_FOUND
    # Wrong workspace slug 404s even for the row's owner.
    r = org.request("GET", detail(org, rows["admin"]["id"], "workspace2"), "admin")
    assert r.status_code == 404
    assert r.json() == STICKY_NOT_FOUND
    # Soft-deleted rows 404.
    assert org.request("DELETE", detail(org, rows["member"]["id"]), "member").status_code == 204
    r = org.request("GET", detail(org, rows["member"]["id"]), "member")
    assert r.status_code == 404
    assert r.json() == STICKY_NOT_FOUND


def test_web_sticky_get_seeded_binary_renders_base64(org):
    # PB-0706: the binary arm is dead through the serializer on input, but a
    # stored value (seeded here raw) renders base64 like Django's BinaryField.
    pk = _insert_sticky(org, name="binary", description_binary=b"\x01\x02\x03")
    r = org.request("GET", detail(org, pk), "admin")
    assert r.status_code == 200, r.text
    assert r.json()["description_binary"] == "AQID"


def test_web_sticky_get_query_count_and_timing(org):
    stats = _StatsDb(org.conn)
    if not dbstats.available(stats):
        pytest.skip("pg_stat_statements not preloaded: statement counting impossible")
    created = _create(org, "admin", name="measure-get", description_html="<p>m</p>")
    _, queries, median_ms, samples = _measure(
        org.client("admin"), detail(org, created["id"]), stats
    )
    print(
        f"PILOT_MEASURE web_sticky_get queries={queries} "
        f"median_ms={median_ms:.1f} samples={samples}"
    )
    assert queries > 0
    assert queries <= 100, queries
    assert median_ms <= 5000.0, median_ms


# ---------------------------------------------------------------------------
# sticky.update
# ---------------------------------------------------------------------------


@pytest.mark.parametrize("role", ROLES)
def test_web_sticky_update_creator_roles_and_shape(org, role):
    created = _create(org, role, name="before", description_html="<p>before</p>")
    r = org.request(
        "PATCH",
        detail(org, created["id"]),
        role,
        json={"name": "after", "color": "#ff0000", "description_html": "<p>after text</p>"},
    )
    assert r.status_code == 200, r.text
    body = r.json()
    assert list(body) == STICKY_KEYS
    assert body["name"] == "after"
    assert body["color"] == "#ff0000"
    assert body["description_html"] == "<p>after text</p>"
    assert body["description_stripped"] == "after text"
    assert body["updated_by"] == org.uid(role)
    assert body["updated_at"] != created["updated_at"]
    assert body["created_at"] == created["created_at"]
    stored = _row(org, created["id"])
    assert str(stored["updated_by_id"]) == org.uid(role)


def test_web_sticky_update_gate_creator_only_pb0792_pb0858(org):
    created = _create(org, "admin", name="owned")
    # Non-creator workspace admin and member are denied 403 (roles=[]).
    for role in ("member", "guest"):
        r = org.request("PATCH", detail(org, created["id"]), role, json={"name": "no"})
        assert r.status_code == 403, (role, r.text)
        assert r.json() == FORBIDDEN
    # Another admin (workspace admin non-creator) is also denied.
    with org.conn.cursor() as cur:
        cur.execute(
            "UPDATE workspace_members SET role = 20 WHERE workspace_id = %s AND member_id = %s",
            (org.workspace["id"], org.uid("guest")),
        )
    org.conn.commit()
    r = org.request("PATCH", detail(org, created["id"]), "guest", json={"name": "no"})
    assert r.status_code == 403
    assert r.json() == FORBIDDEN
    # PB-0858: a missing canonical pk answers 403 (the gate runs before the
    # lookup) for a non-creator and for a creator alike.
    missing = str(uuid.uuid4())
    for role in ("member", "admin"):
        r = org.request("PATCH", detail(org, missing), role, json={"name": "x"})
        assert r.status_code == 403, (role, r.text)
        assert r.json() == FORBIDDEN
    # The pk converter runs before auth: non-canonical pk is a resolver 404.
    for role in (None, "admin"):
        r = org.request("PATCH", detail(org, "not-a-uuid"), role, json={"name": "x"})
        assert r.status_code == 404
        assert r.json() == PAGE_NOT_FOUND
    r = org.request("PATCH", detail(org, created["id"]), None, json={"name": "x"})
    assert r.status_code == 401
    assert r.json() == ANON
    # Outsider (even as the row's creator/owner) is denied: the app creator
    # gate requires active workspace membership first.
    orphan = _insert_sticky(org, owner="outsider", name="outsider-own")
    r = org.request("PATCH", detail(org, orphan), "outsider", json={"name": "no"})
    assert r.status_code == 403
    assert r.json() == FORBIDDEN


def test_web_sticky_update_creator_scoped_lookup_and_deleted(org):
    # Creator fact is global (id + created_by, live), but the lookup is
    # slug + owner scoped: a creator who is not the owner is a 404 after the
    # gate passes.
    not_owned = _insert_sticky(org, owner="admin", created_by="member", name="creator-member")
    r = org.request("PATCH", detail(org, not_owned), "member", json={"name": "no"})
    assert r.status_code == 404
    assert r.json() == STICKY_NOT_FOUND
    # Creator on a row in another workspace is a 404 through the wrong slug.
    foreign = _insert_sticky(
        org, owner="admin", created_by="admin", ws="workspace2", name="foreign"
    )
    r = org.request("PATCH", detail(org, foreign), "admin", json={"name": "no"})
    assert r.status_code == 404
    assert r.json() == STICKY_NOT_FOUND
    # Creator on a soft-deleted row fails the creator fact (deleted_at null
    # filter) and answers 403, not 404.
    dead = _create(org, "admin", name="dead")
    assert org.request("DELETE", detail(org, dead["id"]), "admin").status_code == 204
    r = org.request("PATCH", detail(org, dead["id"]), "admin", json={"name": "no"})
    assert r.status_code == 403
    assert r.json() == FORBIDDEN


def test_web_sticky_update_fields_audit_and_deleted_at(org):
    created = _create(org, "admin", name="base", description_html="<p>base</p>")
    # Empty body bumps updated_at/updated_by and recomputes stripped text.
    r = org.request("PATCH", detail(org, created["id"]), "admin", json={})
    assert r.status_code == 200, r.text
    body = r.json()
    assert body["updated_by"] == org.uid("admin")
    assert body["updated_at"] != created["updated_at"]
    # Every writable field applies; description_stripped is always
    # recomputed from the final html even when supplied.
    r = org.request(
        "PATCH",
        detail(org, created["id"]),
        "admin",
        json={
            "description": {"type": "doc"},
            "description_html": "<p>new <em>text</em></p>",
            "description_stripped": "ignored",
            "logo_props": {"x": 1},
            "color": "#000000",
            "background_color": "#ffffff",
            "sort_order": 12.5,
            "created_by": org.uid("member"),
            "updated_by": org.uid("member"),
        },
    )
    assert r.status_code == 200, r.text
    body = r.json()
    assert body["description"] == {"type": "doc"}
    assert body["description_html"] == "<p>new <em>text</em></p>"
    assert body["description_stripped"] == "new text"
    assert body["logo_props"] == {"x": 1}
    assert body["color"] == "#000000"
    assert body["background_color"] == "#ffffff"
    assert body["sort_order"] == 12.5
    assert body["created_by"] == org.uid("member")
    assert body["updated_by"] == org.uid("admin")
    # Changing created_by moves the creator fact: the previous creator can
    # no longer pass the creator-only gate (403), and the new creator is
    # not the owner, so the scoped lookup answers 404.
    r = org.request("PATCH", detail(org, created["id"]), "admin", json={"name": "no"})
    assert r.status_code == 403
    assert r.json() == FORBIDDEN
    r = org.request("PATCH", detail(org, created["id"]), "member", json={"name": "no"})
    assert r.status_code == 404
    assert r.json() == STICKY_NOT_FOUND
    # Read-only keys are dropped on update too.
    fresh = _create(org, "admin", name="fresh", description_html="<p>f</p>")
    r = org.request(
        "PATCH",
        detail(org, fresh["id"]),
        "admin",
        json={"id": str(uuid.uuid4()), "owner": org.uid("member"), "workspace": str(uuid.uuid4())},
    )
    assert r.status_code == 200, r.text
    body = r.json()
    assert body["id"] == fresh["id"]
    assert body["owner"] == org.uid("admin")
    assert body["workspace"] == org.workspace["id"]
    # deleted_at input tombstones the row and returns 200 with the row.
    r = org.request(
        "PATCH",
        detail(org, fresh["id"]),
        "admin",
        json={"deleted_at": "2026-01-02T00:00:00Z"},
    )
    assert r.status_code == 200, r.text
    tomb = r.json()
    assert tomb["deleted_at"] is not None
    assert org.request("GET", detail(org, fresh["id"]), "admin").status_code == 404


def test_web_sticky_update_errors_and_precedence(org):
    created = _create(org, "admin", name="before")
    # Gate and lookup run before body parsing: a creator with a wrong slug
    # sending malformed JSON gets 404, not 400.
    foreign = _insert_sticky(
        org, owner="admin", created_by="admin", ws="workspace2", name="foreign"
    )
    r = org.request(
        "PATCH",
        detail(org, foreign),
        "admin",
        content=b"{not json",
        headers={"Content-Type": "application/json"},
    )
    assert r.status_code == 404
    assert r.json() == STICKY_NOT_FOUND
    # On the owned row malformed JSON is 400.
    r = org.request(
        "PATCH",
        detail(org, created["id"]),
        "admin",
        content=b"{not json",
        headers={"Content-Type": "application/json"},
    )
    assert r.status_code == 400
    assert r.json()["detail"].startswith("JSON parse error - ")
    r = org.request("PATCH", detail(org, created["id"]), "admin", json=[])
    assert r.status_code == 400
    assert r.json() == {
        "non_field_errors": ["Invalid data. Expected a dictionary, but got list."]
    }
    r = org.request(
        "PATCH", detail(org, created["id"]), "admin", json={"description": None}
    )
    assert r.status_code == 400
    assert r.json() == {"description": [NULL_MSG]}
    r = org.request(
        "PATCH", detail(org, created["id"]), "admin", json={"created_by": "not-a-uuid"}
    )
    assert r.status_code == 400
    assert r.json() == {"created_by": [INVALID_UUID_MSG]}
    # The failed writes left the row untouched.
    r = org.request("GET", detail(org, created["id"]), "admin")
    assert r.json()["name"] == "before"


# ---------------------------------------------------------------------------
# sticky.delete
# ---------------------------------------------------------------------------


@pytest.mark.parametrize("role", ROLES)
def test_web_sticky_delete_creator_roles_and_soft_delete(org, role):
    created = _create(org, role, name="to-delete")
    r = org.request("DELETE", detail(org, created["id"]), role)
    assert r.status_code == 204, r.text
    assert r.text == ""
    stored = _row(org, created["id"])
    assert stored["deleted_at"] is not None
    assert str(stored["updated_by_id"]) == org.uid(role)
    assert stored["updated_at"] > stored["created_at"]
    r = org.request("GET", detail(org, created["id"]), role)
    assert r.status_code == 404
    assert r.json() == STICKY_NOT_FOUND
    # A second delete fails the creator fact (deleted_at is now set) and
    # answers 403, not 404.
    r = org.request("DELETE", detail(org, created["id"]), role)
    assert r.status_code == 403
    assert r.json() == FORBIDDEN


def test_web_sticky_delete_gate_and_errors(org):
    created = _create(org, "admin", name="owned")
    # Non-creator member and guest are denied 403.
    for role in ("member", "guest"):
        r = org.request("DELETE", detail(org, created["id"]), role)
        assert r.status_code == 403, (role, r.text)
        assert r.json() == FORBIDDEN
    # Missing canonical pk: gate first -> 403 for everyone.
    missing = str(uuid.uuid4())
    for role in ("admin", "member"):
        r = org.request("DELETE", detail(org, missing), role)
        assert r.status_code == 403
        assert r.json() == FORBIDDEN
    # Non-canonical pk: resolver 404 before auth.
    for role in (None, "admin"):
        r = org.request("DELETE", detail(org, "not-a-uuid"), role)
        assert r.status_code == 404
        assert r.json() == PAGE_NOT_FOUND
    r = org.request("DELETE", detail(org, created["id"]), None)
    assert r.status_code == 401
    assert r.json() == ANON
    # Outsider as row creator/owner is still denied by the membership gate.
    orphan = _insert_sticky(org, owner="outsider", name="outsider-own")
    r = org.request("DELETE", detail(org, orphan), "outsider")
    assert r.status_code == 403
    assert r.json() == FORBIDDEN
    # Creator non-owner / wrong slug: gate passes, scoped lookup 404s.
    not_owned = _insert_sticky(org, owner="admin", created_by="member", name="creator-member")
    r = org.request("DELETE", detail(org, not_owned), "member")
    assert r.status_code == 404
    assert r.json() == STICKY_NOT_FOUND
    foreign = _insert_sticky(
        org, owner="admin", created_by="admin", ws="workspace2", name="foreign"
    )
    r = org.request("DELETE", detail(org, foreign), "admin")
    assert r.status_code == 404
    assert r.json() == STICKY_NOT_FOUND


# ---------------------------------------------------------------------------
# Tenant isolation
# ---------------------------------------------------------------------------


def test_web_sticky_tenant_isolation(org):
    ws1_row = _create(org, "admin", name="ws1")
    # other_admin is an active admin of workspace2 only: list is denied 403,
    # get is a scoped 404 (auth-only), patch/delete are gate 403s on ws1.
    assert org.request("GET", base(org), "other_admin").status_code == 403
    r = org.request("GET", detail(org, ws1_row["id"]), "other_admin")
    assert r.status_code == 404
    assert r.json() == STICKY_NOT_FOUND
    assert org.request("PATCH", detail(org, ws1_row["id"]), "other_admin", json={}).status_code == 403
    assert org.request("DELETE", detail(org, ws1_row["id"]), "other_admin").status_code == 403
    # ws1 admin cannot read or mutate workspace2's stickies through ws2 slug.
    ws2_row = _create(org, "other_admin", ws="workspace2", name="ws2")
    assert org.request("GET", base(org, "workspace2"), "admin").status_code == 403
    r = org.request("GET", detail(org, ws2_row["id"], "workspace2"), "admin")
    assert r.status_code == 404
    assert r.json() == STICKY_NOT_FOUND

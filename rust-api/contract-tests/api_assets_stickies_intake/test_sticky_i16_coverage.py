"""I-16 coverage: pin the v1 sticky family actions before they move onto
shared operations.

In scope on this frontend: ``sticky.create``, ``sticky.update``,
``sticky.delete``, ``sticky.get`` and ``sticky.list`` under
``/api/v1/workspaces/<slug>/stickies/``.

Every case pins today's response shape, permission outcomes (role by role,
owner scope, non-member/outsider), validation precedence, ported-bug pins
and tenant isolation. Read probes print ``PILOT_MEASURE`` lines and assert
only generous ceilings so they stay green once the operation removes
statements.
"""

import json
import time
import uuid

import pytest
from psycopg.rows import dict_row

from _harness import dbstats

pytestmark = pytest.mark.contract

ANON = {"detail": "Authentication credentials were not provided."}
INVALID_TOKEN = {"detail": "Given API token is not valid"}
FORBIDDEN = {"detail": "You do not have permission to perform this action."}
WORKSPACE_NOT_FOUND = {"error": "The required object does not exist."}
STICKY_NOT_FOUND = {"detail": "No Sticky matches the given query."}
NOT_FOUND_DETAIL = {"detail": "Not found."}
SERVER_ERROR = {"error": "Something went wrong please try again later"}
PAYLOAD_NOT_VALID = {"error": "The payload is not valid"}
NULL_MSG = "This field may not be null."
INVALID_STR = "Not a valid string."
FLOAT_MSG = "A valid number is required."
STRING_TOO_LARGE = "String value too large."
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


def base(org, ws="workspace"):
    slug = org.workspace["slug"] if ws == "workspace" else org.workspace2["slug"]
    return f"/api/v1/workspaces/{slug}/stickies/"


def detail(org, pk, ws="workspace"):
    return f"{base(org, ws)}{pk}/"


def _uid(org, role):
    return org.__getattribute__(role)["id"]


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


def _insert_sticky(org, *, owner="admin", created_by=None, ws="workspace", **over):
    row_id = over.pop("id", str(uuid.uuid4()))
    workspace = org.workspace if ws == "workspace" else org.workspace2
    owner_id = _uid(org, owner)
    created_by_id = _uid(org, created_by) if created_by is not None else owner_id
    fields = {
        "created_at": None,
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
               VALUES (%s, COALESCE(%s::timestamptz, now()), now(), %s, %s,
                       %s::jsonb, %s, %s, %s, %s::jsonb, %s, %s, %s, %s, %s,
                       %s, %s)""",
            (
                row_id,
                fields["created_at"],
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
def test_v1_sticky_create_roles_and_shape(org, role):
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
    assert body["created_by"] == _uid(org, role)
    assert body["updated_by"] is None
    assert body["deleted_at"] is None
    assert body["workspace"] == org.workspace["id"]
    assert body["owner"] == _uid(org, role)
    stored = _row(org, body["id"])
    assert str(stored["owner_id"]) == _uid(org, role)
    assert str(stored["created_by_id"]) == _uid(org, role)
    assert stored["updated_by_id"] is None


def test_v1_sticky_create_auth_and_non_members(org):
    r = org.request("POST", base(org), None, json={"name": "x"})
    assert r.status_code == 401
    assert r.json() == ANON
    r = org.request("POST", base(org), "outsider", json={"name": "x"})
    assert r.status_code == 403
    assert r.json() == FORBIDDEN
    r = org.request(
        "POST",
        base(org),
        None,
        json={"name": "x"},
        headers={"X-Api-Key": "not-a-token"},
    )
    assert r.status_code == 403
    assert r.json() == INVALID_TOKEN
    # A member of workspace 1 is an outsider on workspace 2.
    r = org.request("POST", base(org, "workspace2"), "admin", json={"name": "x"})
    assert r.status_code == 403
    assert r.json() == FORBIDDEN
    r = org.request("POST", base(org, "workspace2"), "other_admin", json={"name": "ok"})
    assert r.status_code == 201, r.text


def test_v1_sticky_create_workspace_lookup_precedes_validation(org):
    # Soft-deleting the workspace leaves the membership row matching the
    # gate, then the workspace lookup misses -> 404 before body validation.
    with org.conn.cursor() as cur:
        cur.execute(
            "UPDATE workspaces SET deleted_at = now() WHERE id = %s",
            (org.workspace["id"],),
        )
    org.conn.commit()
    r = org.request("POST", base(org), "admin", content=b"{bad", headers={"Content-Type": "application/json"})
    assert r.status_code == 404, r.text
    assert r.json() == WORKSPACE_NOT_FOUND


def test_v1_sticky_create_sort_sequence_and_defaults(org):
    first = _create(org, "admin", name="first", sort_order=42)
    assert first["sort_order"] == 42.0
    # sort_order is ignored whenever the workspace already has rows.
    second = _create(org, "admin", name="second", sort_order=7)
    assert second["sort_order"] == 10042.0
    # Soft-deleted rows do not count towards MAX(sort_order).
    assert org.request("DELETE", detail(org, second["id"]), "admin").status_code == 204
    third = _create(org, "admin", name="third", sort_order=1)
    assert third["sort_order"] == 10042.0
    # Another workspace's rows do not affect this workspace's sequence.
    other = _create(org, "other_admin", ws="workspace2", name="other", sort_order=999)
    assert other["sort_order"] == 999.0
    # Empty body: model defaults, no name, empty html -> stripped "".
    r = org.request("POST", base(org), "member", json={})
    assert r.status_code == 201, r.text
    body = r.json()
    assert body["name"] is None
    assert body["description"] == {}
    assert body["description_html"] == "<p></p>"
    assert body["description_stripped"] == ""
    assert body["logo_props"] == {}
    assert body["sort_order"] == 20042.0


def test_v1_sticky_create_defaults_first_row(org):
    body = _create(org, "guest", name="first")
    assert body["sort_order"] == 65535.0


def test_v1_sticky_create_audit_and_binary_input_pb1659_pb1660_pb1673_pb1675(org):
    # Read-only keys and description_binary input are silently dropped.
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
    assert body["owner"] == _uid(org, "member")
    # created_by input is validated then discarded on create (PB-1660);
    # updated_by validates then is overwritten (PB-1673).
    body = _create(
        org,
        "admin",
        name="audit",
        created_by=_uid(org, "member"),
        updated_by=_uid(org, "member"),
        description_stripped="ignored",
    )
    assert body["created_by"] == _uid(org, "admin")
    assert body["updated_by"] is None
    assert body["description_stripped"] == ""
    # deleted_at input is honored: a row can be born deleted and the create
    # still answers 201 with the row.
    born = _create(org, "admin", name="born-deleted", deleted_at="2026-01-02T03:04:05Z")
    assert born["deleted_at"] is not None
    r = org.request("GET", detail(org, born["id"]), "admin")
    assert r.status_code == 404
    assert r.json() == STICKY_NOT_FOUND
    listed = org.request("GET", base(org), "admin").json()["results"]
    assert born["id"] not in [row["id"] for row in listed]


def test_v1_sticky_create_text_coercion_and_sanitization(org):
    body = _create(
        org,
        "admin",
        name=123,
        description={"blocks": [{"type": "paragraph"}]},
        description_html='<p onclick="x()">hi <strong>there</strong><script>e()</script></p>',
        description_stripped="ignored",
        logo_props={"icon": "a"},
        color=7,
        background_color="#445566",
    )
    assert body["name"] == "123"
    assert body["description"] == {"blocks": [{"type": "paragraph"}]}
    assert body["description_html"] == "<p>hi <strong>there</strong></p>"
    assert body["description_stripped"] == "hi there"
    assert body["logo_props"] == {"icon": "a"}
    assert body["color"] == "7"
    assert body["background_color"] == "#445566"
    # PB-1663: int and float inputs coerce via str(); sort_order accepts
    # bools and numeric strings with CPython float() rules. A first row in
    # an empty workspace keeps the parsed value.
    coerced = _create(org, "other_admin", ws="workspace2", name=1.5, color=1.0, sort_order="1_0")
    assert coerced["name"] == "1.5"
    assert coerced["color"] == "1.0"
    assert coerced["sort_order"] == 10.0
    booleans = _create(org, "other_admin", ws="workspace2", name="bool", sort_order=True)
    assert booleans["sort_order"] == 10010.0
    # PB-1662: blank CharFields collapse to "".
    blank = _create(org, "member", name="   ", color="  ", description_html="  ")
    assert blank["name"] == ""
    assert blank["color"] == ""
    assert blank["description_html"] == ""
    assert blank["description_stripped"] is None
    # Empty html collapses description_stripped to null.
    empty = _create(org, "member", name="empty-html", description_html="")
    assert empty["description_html"] == ""
    assert empty["description_stripped"] is None


def test_v1_sticky_create_body_parsing_errors_pb1664(org):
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
    # Unsupported media type with a non-empty body is 415.
    r = org.request(
        "POST",
        base(org),
        "admin",
        content=b"name=form",
        headers={"Content-Type": "application/xml"},
    )
    assert r.status_code == 415, r.text
    assert r.json() == {"detail": 'Unsupported media type "application/xml" in request.'}
    # An empty body is {} whatever the content type claims.
    r = org.request(
        "POST",
        base(org),
        "admin",
        content=b"",
        headers={"Content-Type": "application/xml"},
    )
    assert r.status_code == 201, r.text


def test_v1_sticky_create_field_validation(org):
    cases = [
        ({"description": None}, {"description": [NULL_MSG]}),
        ({"logo_props": None}, {"logo_props": [NULL_MSG]}),
        ({"description_html": None}, {"description_html": [NULL_MSG]}),
        ({"sort_order": None}, {"sort_order": [NULL_MSG]}),
        ({"sort_order": "abc"}, {"sort_order": [FLOAT_MSG]}),
        ({"sort_order": "9" * 1001}, {"sort_order": [STRING_TOO_LARGE]}),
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
    missing = str(uuid.uuid4())
    r = org.request("POST", base(org), "admin", json={"created_by": missing})
    assert r.status_code == 400
    assert r.json() == {"created_by": [f'Invalid pk "{missing}" - object does not exist.']}
    r = org.request(
        "POST",
        base(org),
        "admin",
        json={"description": None, "sort_order": "abc", "name": []},
    )
    assert r.status_code == 400
    assert list(r.json()) == ["name", "description", "sort_order"]


def test_v1_sticky_create_form_body_rules(org):
    # urlencoded body: JSONField text is json.loads-ed; '' clears nullable
    # fields and skips not-required sort_order.
    r = org.request(
        "POST",
        base(org),
        "admin",
        content=b'name=%20%20&description=%7B%22a%22%3A1%7D&sort_order=&deleted_at=',
        headers={"Content-Type": "application/x-www-form-urlencoded"},
    )
    assert r.status_code == 201, r.text
    body = r.json()
    assert body["name"] == ""
    assert body["description"] == {"a": 1}
    assert body["sort_order"] == 65535.0
    # Form description text invalid JSON is a field error; text 'null'
    # parses to None and fails at save with the payload-not-valid 400.
    r = org.request(
        "POST",
        base(org),
        "admin",
        content=b"name=x&description=foo",
        headers={"Content-Type": "application/x-www-form-urlencoded"},
    )
    assert r.status_code == 400
    assert r.json() == {"description": ["Value must be valid JSON."]}
    r = org.request(
        "POST",
        base(org),
        "admin",
        content=b"name=x&description=null",
        headers={"Content-Type": "application/x-www-form-urlencoded"},
    )
    assert r.status_code == 400
    assert r.json() == PAYLOAD_NOT_VALID
    r = org.request(
        "POST",
        base(org),
        "admin",
        content=b"name=x&logo_props=null",
        headers={"Content-Type": "application/x-www-form-urlencoded"},
    )
    assert r.status_code == 400
    assert r.json() == PAYLOAD_NOT_VALID


# ---------------------------------------------------------------------------
# sticky.list
# ---------------------------------------------------------------------------


@pytest.mark.parametrize("role", ROLES)
def test_v1_sticky_list_roles_scope_and_shape(org, role):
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


def test_v1_sticky_list_auth_and_outsider(org):
    r = org.request("GET", base(org), None)
    assert r.status_code == 401
    assert r.json() == ANON
    r = org.request("GET", base(org), "outsider")
    assert r.status_code == 403
    assert r.json() == FORBIDDEN
    r = org.request(
        "GET", base(org), None, headers={"X-Api-Key": "not-a-token"}
    )
    assert r.status_code == 403
    assert r.json() == INVALID_TOKEN


def test_v1_sticky_list_order_and_filters(org):
    high = _insert_sticky(
        org,
        name="high",
        sort_order=300.0,
        description_stripped="needle one",
        created_at="2026-01-01T00:00:00Z",
    )
    low = _insert_sticky(
        org,
        name="low",
        sort_order=100.0,
        description_stripped="haystack",
        created_at="2026-01-02T00:00:00Z",
    )
    percent = _insert_sticky(
        org,
        name="percent",
        sort_order=200.0,
        description_stripped="100% match",
        created_at="2026-01-03T00:00:00Z",
    )
    underscore = _insert_sticky(
        org,
        name="underscore",
        sort_order=150.0,
        description_stripped="a_b",
        created_at="2026-01-04T00:00:00Z",
    )
    dead = _insert_sticky(
        org,
        name="dead",
        created_at="2026-01-05T00:00:00Z",
        deleted_at="2026-01-06T00:00:00Z",
    )
    # v1 order is -created_at (not -sort_order).
    rows = org.request("GET", base(org), "admin").json()["results"]
    assert [row["id"] for row in rows] == [underscore, percent, low, high]
    rows = org.request("GET", base(org), "admin", params={"query": "NEEDLE"}).json()["results"]
    assert [row["id"] for row in rows] == [high]
    assert len(org.request("GET", base(org), "admin", params={"query": ""}).json()["results"]) == 4
    rows = org.request("GET", base(org), "admin", params={"query": "%"}).json()["results"]
    assert [row["id"] for row in rows] == [percent]
    rows = org.request("GET", base(org), "admin", params={"query": "_"}).json()["results"]
    assert [row["id"] for row in rows] == [underscore]
    assert dead not in [row["id"] for row in rows]


def test_v1_sticky_list_pagination_and_errors(org):
    first = _insert_sticky(
        org, name="first", created_at="2026-01-01T00:00:00Z"
    )
    second = _insert_sticky(
        org, name="second", created_at="2026-01-02T00:00:00Z"
    )
    r = org.request("GET", base(org), "admin", params={"per_page": 1})
    assert r.status_code == 200, r.text
    body = r.json()
    assert len(body["results"]) == 1
    assert body["results"][0]["id"] == second
    assert body["total_count"] == 2
    assert body["total_pages"] == 2
    assert body["next_page_results"] is True
    assert body["prev_page_results"] is False
    assert body["next_cursor"]
    r2 = org.request(
        "GET", base(org), "admin", params={"per_page": 1, "cursor": body["next_cursor"]}
    )
    assert r2.status_code == 200, r2.text
    assert [row["id"] for row in r2.json()["results"]] == [first]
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


def test_v1_sticky_list_query_count_and_timing(org):
    stats = _StatsDb(org.conn)
    if not dbstats.available(stats):
        pytest.skip("pg_stat_statements not preloaded: statement counting impossible")
    for i in range(3):
        _create(org, "admin", name=f"measure-{i}", description_html="<p>m</p>")
    headers = {"X-Api-Key": org.tokens["admin"]}
    _, queries, median_ms, samples = _measure(
        org.client(), base(org), stats, headers=headers
    )
    print(
        f"PILOT_MEASURE v1_sticky_list queries={queries} "
        f"median_ms={median_ms:.1f} samples={samples}"
    )
    assert queries > 0
    assert queries <= 100, queries
    assert median_ms <= 5000.0, median_ms


# ---------------------------------------------------------------------------
# sticky.get
# ---------------------------------------------------------------------------


@pytest.mark.parametrize("role", ROLES)
def test_v1_sticky_get_roles_scope_and_shape(org, role):
    created = _create(org, role, name=f"{role}-note")
    r = org.request("GET", detail(org, created["id"]), role)
    assert r.status_code == 200, r.text
    assert r.json() == created
    assert list(r.json()) == STICKY_KEYS


def test_v1_sticky_get_auth_gate_and_misses(org):
    created = _create(org, "admin", name="owned")
    # Another workspace member (member/guest) is owner-scoped: 404.
    for role in ("member", "guest"):
        r = org.request("GET", detail(org, created["id"]), role)
        assert r.status_code == 404, (role, r.text)
        assert r.json() == STICKY_NOT_FOUND
    r = org.request("GET", detail(org, created["id"]), None)
    assert r.status_code == 401
    assert r.json() == ANON
    r = org.request("GET", detail(org, created["id"]), "outsider")
    assert r.status_code == 403
    assert r.json() == FORBIDDEN
    r = org.request(
        "GET", detail(org, created["id"]), None, headers={"X-Api-Key": "not-a-token"}
    )
    assert r.status_code == 403
    assert r.json() == INVALID_TOKEN
    # Unknown canonical pk: 404 model message.
    r = org.request("GET", detail(org, str(uuid.uuid4())), "admin")
    assert r.status_code == 404
    assert r.json() == STICKY_NOT_FOUND
    # PB-1658: bad-UUID dotless pk is a 404 {"detail":"Not found."} after the
    # gate (anonymous gets 401 first, unlike web's pre-auth resolver 404).
    r = org.request("GET", detail(org, "not-a-uuid"), "admin")
    assert r.status_code == 404
    assert r.json() == NOT_FOUND_DETAIL
    r = org.request("GET", detail(org, "not-a-uuid"), None)
    assert r.status_code == 401
    assert r.json() == ANON
    # Uppercase and unhyphenated UUID spellings resolve to the same row.
    upper = created["id"].upper()
    r = org.request("GET", detail(org, upper), "admin")
    assert r.status_code == 200, r.text
    assert r.json()["id"] == created["id"]
    r = org.request("GET", detail(org, created["id"].replace("-", "")), "admin")
    assert r.status_code == 200, r.text
    assert r.json()["id"] == created["id"]
    # Wrong workspace slug: gate membership on the slug denies 403.
    r = org.request("GET", detail(org, created["id"], "workspace2"), "admin")
    assert r.status_code == 403
    assert r.json() == FORBIDDEN
    # Soft-deleted rows 404.
    assert org.request("DELETE", detail(org, created["id"]), "admin").status_code == 204
    r = org.request("GET", detail(org, created["id"]), "admin")
    assert r.status_code == 404
    assert r.json() == STICKY_NOT_FOUND


def test_v1_sticky_get_seeded_binary_500s_pb1675(org):
    pk = _insert_sticky(org, name="binary", description_binary=b"\x01\x02\x03")
    r = org.request("GET", detail(org, pk), "admin")
    assert r.status_code == 500, r.text
    assert r.json() == SERVER_ERROR


def test_v1_sticky_get_query_count_and_timing(org):
    stats = _StatsDb(org.conn)
    if not dbstats.available(stats):
        pytest.skip("pg_stat_statements not preloaded: statement counting impossible")
    created = _create(org, "admin", name="measure-get", description_html="<p>m</p>")
    headers = {"X-Api-Key": org.tokens["admin"]}
    _, queries, median_ms, samples = _measure(
        org.client(), detail(org, created["id"]), stats, headers=headers
    )
    print(
        f"PILOT_MEASURE v1_sticky_get queries={queries} "
        f"median_ms={median_ms:.1f} samples={samples}"
    )
    assert queries > 0
    assert queries <= 100, queries
    assert median_ms <= 5000.0, median_ms


# ---------------------------------------------------------------------------
# sticky.update
# ---------------------------------------------------------------------------


@pytest.mark.parametrize("role", ROLES)
def test_v1_sticky_update_owner_roles_and_shape(org, role):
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
    assert body["updated_by"] == _uid(org, role)
    assert body["updated_at"] != created["updated_at"]
    assert body["created_at"] == created["created_at"]
    stored = _row(org, created["id"])
    assert str(stored["updated_by_id"]) == _uid(org, role)


def test_v1_sticky_update_non_owner_is_404_unlike_web(org):
    created = _create(org, "admin", name="owned")
    # Any workspace member passes the gate on v1; the owner-scoped lookup
    # then answers 404 (the web creator gate answers 403 instead).
    for role in ("member", "guest"):
        r = org.request("PATCH", detail(org, created["id"]), role, json={"name": "no"})
        assert r.status_code == 404, (role, r.text)
        assert r.json() == STICKY_NOT_FOUND
    # Wrong workspace slug: gate 403.
    r = org.request("PATCH", detail(org, created["id"], "workspace2"), "admin", json={"name": "no"})
    assert r.status_code == 403
    assert r.json() == FORBIDDEN
    # Outsider 403; anonymous 401; invalid token 403.
    assert org.request("PATCH", detail(org, created["id"]), "outsider", json={}).status_code == 403
    r = org.request("PATCH", detail(org, created["id"]), None, json={})
    assert r.status_code == 401
    assert r.json() == ANON
    r = org.request(
        "PATCH", detail(org, created["id"]), None, json={}, headers={"X-Api-Key": "bad"}
    )
    assert r.status_code == 403
    assert r.json() == INVALID_TOKEN
    # Missing canonical pk: 404 model message (gate passes first).
    r = org.request("PATCH", detail(org, str(uuid.uuid4())), "admin", json={})
    assert r.status_code == 404
    assert r.json() == STICKY_NOT_FOUND
    # Bad dotless pk: 404 detail after gate.
    r = org.request("PATCH", detail(org, "not-a-uuid"), "admin", json={})
    assert r.status_code == 404
    assert r.json() == NOT_FOUND_DETAIL
    # Soft-deleted row 404s.
    assert org.request("DELETE", detail(org, created["id"]), "admin").status_code == 204
    r = org.request("PATCH", detail(org, created["id"]), "admin", json={"name": "no"})
    assert r.status_code == 404
    assert r.json() == STICKY_NOT_FOUND


def test_v1_sticky_update_fields_audit_and_deleted_at(org):
    created = _create(org, "admin", name="base", description_html="<p>base</p>")
    # Empty body bumps updated_at/updated_by and recomputes stripped text.
    r = org.request("PATCH", detail(org, created["id"]), "admin", json={})
    assert r.status_code == 200, r.text
    body = r.json()
    assert body["updated_by"] == _uid(org, "admin")
    assert body["updated_at"] != created["updated_at"]
    # Every writable field applies; description_stripped is recomputed from
    # the final html even when supplied.
    r = org.request(
        "PATCH",
        detail(org, created["id"]),
        "admin",
        json={
            "description": {"type": "doc"},
            "description_html": "<p>new <em>text</em></p>",
            "description_stripped": "ignored",
            "description_binary": "not-base64!!!",
            "logo_props": {"x": 1},
            "color": "#000000",
            "background_color": "#ffffff",
            "sort_order": 12.5,
            "created_by": _uid(org, "member"),
            "updated_by": _uid(org, "member"),
        },
    )
    assert r.status_code == 200, r.text
    body = r.json()
    assert body["description"] == {"type": "doc"}
    assert body["description_html"] == "<p>new <em>text</em></p>"
    assert body["description_stripped"] == "new text"
    assert body["description_binary"] is None
    assert body["logo_props"] == {"x": 1}
    assert body["color"] == "#000000"
    assert body["background_color"] == "#ffffff"
    assert body["sort_order"] == 12.5
    # PB-1660: created_by input persists on update (validated FK).
    assert body["created_by"] == _uid(org, "member")
    # updated_by input validates then is overwritten by the request user.
    assert body["updated_by"] == _uid(org, "admin")
    # Read-only keys are dropped on update too.
    r = org.request(
        "PATCH",
        detail(org, created["id"]),
        "admin",
        json={"id": str(uuid.uuid4()), "owner": _uid(org, "member"), "workspace": str(uuid.uuid4())},
    )
    assert r.status_code == 200
    body = r.json()
    assert body["id"] == created["id"]
    assert body["owner"] == _uid(org, "admin")
    assert body["workspace"] == org.workspace["id"]
    # deleted_at input tombstones the row and returns 200 with the row
    # (rendered unscoped by pk).
    r = org.request(
        "PATCH",
        detail(org, created["id"]),
        "admin",
        json={"deleted_at": "2026-01-02T00:00:00Z"},
    )
    assert r.status_code == 200, r.text
    tomb = r.json()
    assert tomb["deleted_at"] is not None
    assert org.request("GET", detail(org, created["id"]), "admin").status_code == 404


def test_v1_sticky_update_errors_and_precedence(org):
    created = _create(org, "admin", name="before")
    # Lookup runs before body parsing: a non-owner sending malformed JSON
    # gets 404, not 400.
    r = org.request(
        "PATCH",
        detail(org, created["id"]),
        "member",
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
def test_v1_sticky_delete_owner_roles_and_soft_delete(org, role):
    created = _create(org, role, name="to-delete")
    r = org.request("DELETE", detail(org, created["id"]), role)
    assert r.status_code == 204, r.text
    assert r.text == ""
    stored = _row(org, created["id"])
    assert stored["deleted_at"] is not None
    assert str(stored["updated_by_id"]) == _uid(org, role)
    assert stored["updated_at"] > stored["created_at"]
    # Detail-after-delete is 404 (the lookup filters deleted_at).
    r = org.request("GET", detail(org, created["id"]), role)
    assert r.status_code == 404
    assert r.json() == STICKY_NOT_FOUND
    r = org.request("DELETE", detail(org, created["id"]), role)
    assert r.status_code == 404
    assert r.json() == STICKY_NOT_FOUND


def test_v1_sticky_delete_auth_and_non_owner(org):
    created = _create(org, "admin", name="owned")
    # Any workspace member passes the gate; non-owner lookup is 404 (web
    # creator gate answers 403).
    for role in ("member", "guest"):
        r = org.request("DELETE", detail(org, created["id"]), role)
        assert r.status_code == 404, (role, r.text)
        assert r.json() == STICKY_NOT_FOUND
    r = org.request("DELETE", detail(org, created["id"]), None)
    assert r.status_code == 401
    assert r.json() == ANON
    r = org.request("DELETE", detail(org, created["id"]), "outsider")
    assert r.status_code == 403
    assert r.json() == FORBIDDEN
    r = org.request(
        "DELETE", detail(org, created["id"]), None, headers={"X-Api-Key": "bad"}
    )
    assert r.status_code == 403
    assert r.json() == INVALID_TOKEN
    # Missing canonical pk: 404 model message.
    r = org.request("DELETE", detail(org, str(uuid.uuid4())), "admin")
    assert r.status_code == 404
    assert r.json() == STICKY_NOT_FOUND
    # Bad dotless pk: 404 detail after gate; anonymous gets 401 first.
    r = org.request("DELETE", detail(org, "not-a-uuid"), "admin")
    assert r.status_code == 404
    assert r.json() == NOT_FOUND_DETAIL
    r = org.request("DELETE", detail(org, "not-a-uuid"), None)
    assert r.status_code == 401
    assert r.json() == ANON
    # Wrong workspace slug: gate 403.
    r = org.request("DELETE", detail(org, created["id"], "workspace2"), "admin")
    assert r.status_code == 403
    assert r.json() == FORBIDDEN


# ---------------------------------------------------------------------------
# Tenant isolation
# ---------------------------------------------------------------------------


def test_v1_sticky_tenant_isolation(org):
    ws1_row = _create(org, "admin", name="ws1")
    # other_admin is an active admin of workspace2 only: every action on
    # workspace1's slug is a gate 403.
    for method, path, kw in (
        ("GET", base(org), {}),
        ("POST", base(org), {"json": {"name": "x"}}),
        ("GET", detail(org, ws1_row["id"]), {}),
        ("PATCH", detail(org, ws1_row["id"]), {"json": {}}),
        ("DELETE", detail(org, ws1_row["id"]), {}),
    ):
        r = org.request(method, path, "other_admin", **kw)
        assert r.status_code == 403, (method, path, r.text)
        assert r.json() == FORBIDDEN
    # ws1 admin cannot reach workspace2's sticky through the ws2 slug.
    ws2_row = _create(org, "other_admin", ws="workspace2", name="ws2")
    for method, path, kw in (
        ("GET", base(org, "workspace2"), {}),
        ("GET", detail(org, ws2_row["id"], "workspace2"), {}),
        ("PATCH", detail(org, ws2_row["id"], "workspace2"), {"json": {"name": "no"}}),
        ("DELETE", detail(org, ws2_row["id"], "workspace2"), {}),
    ):
        r = org.request(method, path, "admin", **kw)
        assert r.status_code == 403, (method, path, r.text)
        assert r.json() == FORBIDDEN
    # Owner scoping separates two members of the same workspace.
    member_row = _create(org, "member", name="member")
    listed = org.request("GET", base(org), "admin").json()["results"]
    assert member_row["id"] not in [row["id"] for row in listed]
    assert org.request("GET", detail(org, member_row["id"]), "admin").status_code == 404
    assert org.request("PATCH", detail(org, member_row["id"]), "admin", json={}).status_code == 404
    assert org.request("DELETE", detail(org, member_row["id"]), "admin").status_code == 404

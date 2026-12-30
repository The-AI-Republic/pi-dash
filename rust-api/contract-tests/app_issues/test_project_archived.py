"""Contract: app issue routes on an archived project (DIFF-45, NEWPIDASH-236).

Rust answers 409 `project_archived` with identifier + archived_at on
every project-scoped app issue route after auth and the role gate.
Django hides inconsistently (200 empty list, 200 full detail, 500 create,
404 patch, `[]` comments).
"""

import pytest

from _harness.diffs import expect

pytestmark = pytest.mark.contract

ARCHIVED_AT = "2026-11-13T18:57:37+00:00"
ARCHIVED_AT_Z = "2026-11-13T18:57:37Z"


def _base(ws, pid):
    return f"/api/workspaces/{ws}/projects/{pid}"


def _issue(ws, pid, iid):
    return f"{_base(ws, pid)}/issues/{iid}"


@pytest.fixture()
def archived_project(seed, db_conn):
    with db_conn.cursor() as cur:
        cur.execute(
            "UPDATE projects SET archived_at = %s WHERE id = %s",
            (ARCHIVED_AT, seed["project"]),
        )
        cur.execute("SELECT identifier FROM projects WHERE id = %s", (seed["project"],))
        identifier = cur.fetchone()[0]
    yield identifier
    with db_conn.cursor() as cur:
        cur.execute(
            "UPDATE projects SET archived_at = NULL WHERE id = %s", (seed["project"],)
        )


def _assert_archived_body(response, identifier):
    body = response.json()
    assert set(body) == {
        "error",
        "code",
        "project",
        "project_identifier",
        "archived_at",
    }, body
    assert body["code"] == "project_archived"
    assert body["project"] == identifier
    assert body["project_identifier"] == identifier
    assert body["archived_at"] == ARCHIVED_AT_Z
    assert body["error"] == (
        f"Project {identifier} is archived (since {ARCHIVED_AT_Z}). "
        "Unarchive it to read or change its work items."
    )


def test_archived_list_409(clients, seed, archived_project):
    admin = clients["admin"]
    ws, pid, i1 = seed["ws_slug"], seed["project"], seed["issue1"]
    response = admin.get(f"{_base(ws, pid)}/issues/list/?issues={i1}")
    assert response.status_code == expect("DIFF-45", django=200, rust=409)
    if response.status_code == 409:
        _assert_archived_body(response, archived_project)


def test_archived_detail_uuid_409(clients, seed, archived_project):
    admin = clients["admin"]
    ws, pid, i1 = seed["ws_slug"], seed["project"], seed["issue1"]
    response = admin.get(f"{_issue(ws, pid, i1)}/")
    assert response.status_code == expect("DIFF-45", django=200, rust=409)
    if response.status_code == 409:
        _assert_archived_body(response, archived_project)


def test_archived_list_by_identifier_409(clients, seed, archived_project):
    admin = clients["admin"]
    ws = seed["ws_slug"]
    response = admin.get(f"{_base(ws, archived_project)}/issues/list/?issues={seed['issue1']}")
    assert response.status_code == expect("DIFF-45", django=200, rust=409)
    if response.status_code == 409:
        _assert_archived_body(response, archived_project)


def _drop_leaked_issue(db_conn, pid, name):
    """Delete an issue a 500 left behind, with every row that points at it.

    Django's create saves the issue before it 500s (DIFF-45), and the
    session-scoped seed would otherwise carry it into later suites (the
    rich-filter state counts).

    One transaction, with the issue rows locked first: the create also queues
    ``issue_activity``, and a live Celery worker can insert its row at any
    time. Under the lock that insert waits for the commit and then fails its
    foreign key, instead of landing between the child sweep and the issue
    delete and blocking the latter.
    """
    with db_conn.transaction(), db_conn.cursor() as cur:
        cur.execute(
            "SELECT id FROM issues WHERE project_id = %s AND name = %s FOR UPDATE",
            (pid, name),
        )
        ids = [row[0] for row in cur.fetchall()]
        if not ids:
            return
        cur.execute(
            "SELECT table_name FROM information_schema.columns"
            " WHERE table_schema = 'public' AND column_name = 'issue_id'"
        )
        for (table,) in cur.fetchall():
            cur.execute(f"DELETE FROM {table} WHERE issue_id = ANY(%s)", (ids,))
        cur.execute("DELETE FROM issues WHERE id = ANY(%s)", (ids,))


def test_archived_create_409(clients, seed, archived_project, db_conn):
    admin = clients["admin"]
    ws, pid = seed["ws_slug"], seed["project"]
    try:
        response = admin.post(f"{_base(ws, pid)}/issues/", json={"name": "Nope"})
        assert response.status_code == expect("DIFF-45", django=500, rust=409)
        if response.status_code == 409:
            _assert_archived_body(response, archived_project)
        # Django saves the issue before it 500s; Rust's 409 writes nothing.
        with db_conn.cursor() as cur:
            cur.execute(
                "SELECT count(*) FROM issues WHERE project_id = %s AND name = 'Nope'",
                (pid,),
            )
            assert cur.fetchone()[0] == expect("DIFF-45", django=1, rust=0)
    finally:
        _drop_leaked_issue(db_conn, pid, "Nope")


def test_archived_patch_409(clients, seed, archived_project):
    admin = clients["admin"]
    ws, pid, i1 = seed["ws_slug"], seed["project"], seed["issue1"]
    response = admin.patch(f"{_issue(ws, pid, i1)}/", json={"name": "Nope"})
    assert response.status_code == expect("DIFF-45", django=404, rust=409)
    if response.status_code == 409:
        _assert_archived_body(response, archived_project)


def test_archived_put_409(clients, seed, archived_project):
    """OPENDASH-511 (DIFF-82): PUT on an archived project matches PATCH."""
    admin = clients["admin"]
    guest = clients["guest"]
    outsider = clients["outsider"]
    ws, pid, i1 = seed["ws_slug"], seed["project"], seed["issue1"]
    url = f"{_issue(ws, pid, i1)}/"

    patch_resp = admin.patch(url, json={"name": "Nope"})
    put_resp = admin.put(url, json={"name": "Nope"})
    assert put_resp.status_code == expect("DIFF-82", django=404, rust=409)
    if put_resp.status_code == 409:
        _assert_archived_body(put_resp, archived_project)
        assert put_resp.json() == patch_resp.json()

    # Archived check runs before validation (empty body missing `name`).
    put_invalid = admin.put(url, json={})
    assert put_invalid.status_code == expect("DIFF-82", django=404, rust=409)
    if put_invalid.status_code == 409:
        _assert_archived_body(put_invalid, archived_project)

    # Role gate runs before the archived-project check, matching PATCH.
    for client in (guest, outsider):
        patch_denied = client.patch(url, json={"name": "Nope"})
        put_denied = client.put(url, json={"name": "Nope"})
        assert patch_denied.status_code == 403
        assert put_denied.status_code == expect("DIFF-82", django=404, rust=403)
        if put_denied.status_code == 403:
            assert put_denied.json() == patch_denied.json()


def test_archived_comments_409(clients, seed, archived_project):
    admin = clients["admin"]
    ws, pid, i1 = seed["ws_slug"], seed["project"], seed["issue1"]
    response = admin.get(f"{_issue(ws, pid, i1)}/comments/")
    assert response.status_code == expect("DIFF-45", django=200, rust=409)
    if response.status_code == 409:
        _assert_archived_body(response, archived_project)


def test_archived_identifier_409(clients, seed, archived_project):
    admin = clients["admin"]
    ws = seed["ws_slug"]
    response = admin.get(f"/api/workspaces/{ws}/work-items/{archived_project}-1/")
    assert response.status_code == expect("DIFF-45", django=200, rust=409)
    if response.status_code == 409:
        _assert_archived_body(response, archived_project)


def test_archived_identifier_lite_409(clients, seed, archived_project):
    admin = clients["admin"]
    ws = seed["ws_slug"]
    response = admin.get(
        f"/api/workspaces/{ws}/work-items/{archived_project}-1/?lite=true"
    )
    assert response.status_code == expect("DIFF-45", django=200, rust=409)
    if response.status_code == 409:
        _assert_archived_body(response, archived_project)


def test_archived_bulk_archive_409(clients, seed, archived_project, db_conn):
    admin = clients["admin"]
    ws, pid, i3 = seed["ws_slug"], seed["project"], seed["issue3"]
    try:
        response = admin.post(
            f"{_base(ws, pid)}/bulk-archive-issues/", json={"issue_ids": [i3]}
        )
        assert response.status_code == expect("DIFF-45", django=200, rust=409)
        if response.status_code == 409:
            _assert_archived_body(response, archived_project)
            with db_conn.cursor() as cur:
                cur.execute(
                    "SELECT archived_at FROM issues WHERE id = %s", (i3,)
                )
                assert cur.fetchone()[0] is None
    finally:
        with db_conn.cursor() as cur:
            cur.execute(
                "UPDATE issues SET archived_at = NULL WHERE id = %s", (i3,)
            )


def test_active_list_unchanged(clients, seed):
    admin = clients["admin"]
    ws, pid, i1 = seed["ws_slug"], seed["project"], seed["issue1"]
    response = admin.get(f"{_base(ws, pid)}/issues/list/?issues={i1}")
    assert response.status_code == 200, response.text


def test_active_detail_unchanged(clients, seed):
    admin = clients["admin"]
    ws, pid, i1 = seed["ws_slug"], seed["project"], seed["issue1"]
    response = admin.get(f"{_issue(ws, pid, i1)}/")
    assert response.status_code == 200, response.text


def test_active_comments_unchanged(clients, seed):
    admin = clients["admin"]
    ws, pid, i1 = seed["ws_slug"], seed["project"], seed["issue1"]
    response = admin.get(f"{_issue(ws, pid, i1)}/comments/")
    assert response.status_code == 200, response.text

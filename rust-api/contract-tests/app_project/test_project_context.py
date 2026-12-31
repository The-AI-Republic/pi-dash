"""Contract tests: app project ``project_context`` (PDASHOSS01-294).

The agent-facing context lives in ``projects.settings.project_context`` on
Rust (DIFF-85); Django has no such field and ignores the key. It is
readable and writable on create/update/detail, and deliberately absent
from the compact and ``/details/`` list payloads.
"""

from psycopg.rows import dict_row

from _harness.diffs import expect, is_rust

CONTEXT = "Never push to main.\nRun the unit tests before opening a PR."


def _create(client, slug, **extra):
    import uuid

    tag = uuid.uuid4().hex[:8].upper()
    body = {
        "name": "Context Project %s" % tag,
        "identifier": "X%s" % tag[:9],
        **extra,
    }
    return client.post(f"/api/workspaces/{slug}/projects/", json=body)


def _stored_settings(db, project_id):
    with db.cursor(row_factory=dict_row) as cur:
        cur.execute(
            "SELECT settings FROM projects WHERE id = %s", (str(project_id),))
        return cur.fetchone()["settings"]


def test_create_round_trips_project_context(world, db):
    client, _, ws, _ = world.full_stack()
    resp = _create(client, ws["slug"], description="Summary",
                   project_context=CONTEXT)
    assert resp.status_code == 201, resp.text[:500]
    body = resp.json()
    assert body["description"] == "Summary"
    assert body.get("project_context") == expect("DIFF-85", django=None, rust=CONTEXT)
    if is_rust():
        keys = list(body.keys())
        assert keys.index("project_context") == keys.index("description") + 1
        assert _stored_settings(db, body["id"])["project_context"] == CONTEXT
        detail = client.get(
            f"/api/workspaces/{ws['slug']}/projects/{body['id']}/")
        assert detail.json()["project_context"] == CONTEXT
        assert detail.json()["settings"]["project_context"] == CONTEXT


def test_create_without_context_stays_unset(world, db):
    client, _, ws, _ = world.full_stack()
    resp = _create(client, ws["slug"], description="Summary")
    assert resp.status_code == 201, resp.text[:500]
    body = resp.json()
    assert body.get("project_context") == expect("DIFF-85", django=None, rust="")
    if is_rust():
        assert "project_context" not in _stored_settings(db, body["id"])
        # Detail is readable and still empty.
        detail = client.get(
            f"/api/workspaces/{ws['slug']}/projects/{body['id']}/")
        assert detail.json()["project_context"] == ""


def test_patch_context_leaves_description(world, db):
    client, _, ws, _ = world.full_stack()
    created = _create(client, ws["slug"], description="Summary",
                      project_context="old")
    assert created.status_code == 201
    project_id = created.json()["id"]
    url = f"/api/workspaces/{ws['slug']}/projects/{project_id}/"
    resp = client.patch(url, json={"project_context": CONTEXT})
    assert resp.status_code == 200, resp.text[:500]
    assert resp.json()["description"] == "Summary"
    assert resp.json().get("project_context") == expect(
        "DIFF-85", django=None, rust=CONTEXT)
    if is_rust():
        assert _stored_settings(db, project_id)["project_context"] == CONTEXT
        detail = client.get(url).json()
        assert detail["project_context"] == CONTEXT
        assert detail["description"] == "Summary"
        # Explicitly clearing context keeps the description untouched.
        cleared = client.patch(url, json={"project_context": ""})
        assert cleared.status_code == 200, cleared.text[:500]
        assert cleared.json()["project_context"] == ""
        assert cleared.json()["description"] == "Summary"
        assert _stored_settings(db, project_id)["project_context"] == ""


def test_null_context_is_400(world):
    client, _, ws, project = world.full_stack()
    url = f"/api/workspaces/{ws['slug']}/projects/{project['id']}/"
    resp = client.patch(url, json={"project_context": None})
    assert resp.status_code == expect("DIFF-85", django=200, rust=400)
    if is_rust():
        assert resp.json() == {
            "project_context": ["This field may not be null."]}


def test_context_is_absent_from_list_payloads(world):
    client, _, ws, _ = world.full_stack()
    created = _create(client, ws["slug"], description="Summary",
                      project_context=CONTEXT)
    assert created.status_code == 201
    compact = client.get(f"/api/workspaces/{ws['slug']}/projects/").json()
    assert all("project_context" not in row for row in compact)
    details = client.get(
        f"/api/workspaces/{ws['slug']}/projects/details/").json()
    row = next(r for r in details if r["id"] == created.json()["id"])
    assert "project_context" not in row
    if is_rust():
        assert "project_context" not in (row.get("settings") or {})


def test_settings_patch_accepts_project_context(world, db):
    client, _, ws, project = world.full_stack()
    url = f"/api/workspaces/{ws['slug']}/projects/{project['id']}/"
    resp = client.patch(
        url, json={"settings": {"project_context": CONTEXT}})
    assert resp.status_code == 200, resp.text[:500]
    if is_rust():
        # The top-level field mirrors the settings-bag write.
        assert resp.json()["project_context"] == CONTEXT
        assert _stored_settings(db, project["id"])["project_context"] == CONTEXT
        bad = client.patch(
            url, json={"settings": {"project_context": 1}})
        assert bad.status_code == 400
        assert bad.json() == {
            "settings": ["invalid value for project_context: must be a string"]
        }

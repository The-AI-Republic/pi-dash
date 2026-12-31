"""Contract tests: api-v1 project ``project_context`` (PDASHOSS01-294)."""

import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

from _harness import db, http  # noqa: E402
from _harness.diffs import expect, is_rust  # noqa: E402

KEY = "projects"
CONTEXT = "Never push to main.\nRun the unit tests before opening a PR."


def base(seed):
    return f"/api/v1/workspaces/{seed['ws_a']['slug']}/projects"


def _create(seed, **extra):
    tag = db.new_tag()
    body = {"name": f"CT Context {tag}", "identifier": f"X{tag.upper()}"[:12],
            **extra}
    with http.client(seed["keys"][KEY]) as c:
        return c.post(base(seed) + "/", json=body)


def test_create_round_trips_project_context(seed, conn):
    r = _create(seed, description="Summary", project_context=CONTEXT)
    assert r.status_code == 201, r.text[:500]
    body = r.json()
    assert body["description"] == "Summary"
    assert body.get("project_context") == expect("DIFF-85", django=None, rust=CONTEXT)
    if is_rust():
        keys = list(body.keys())
        assert keys.index("project_context") == keys.index("description") + 1
        stored = db.fetch_one(
            conn, "SELECT settings FROM projects WHERE id = %s", (body["id"],))
        assert stored["settings"]["project_context"] == CONTEXT
        detail = http.get(seed["keys"][KEY], f"{base(seed)}/{body['id']}/").json()
        assert detail["project_context"] == CONTEXT


def test_create_without_context_defaults_empty(seed, conn):
    r = _create(seed, description="Summary")
    assert r.status_code == 201, r.text[:500]
    body = r.json()
    assert body.get("project_context") == expect("DIFF-85", django=None, rust="")
    if is_rust():
        stored = db.fetch_one(
            conn, "SELECT settings FROM projects WHERE id = %s", (body["id"],))
        assert "project_context" not in stored["settings"]


def test_patch_context_leaves_description(seed, conn):
    created = _create(seed, description="Summary", project_context="old").json()
    url = f"{base(seed)}/{created['id']}/"
    r = http.patch(seed["keys"][KEY], url, json={"project_context": CONTEXT},
                   expect=200)
    assert r.json()["description"] == "Summary"
    assert r.json().get("project_context") == expect(
        "DIFF-85", django=None, rust=CONTEXT)
    if is_rust():
        stored = db.fetch_one(
            conn, "SELECT settings FROM projects WHERE id = %s", (created["id"],))
        assert stored["settings"]["project_context"] == CONTEXT
        cleared = http.patch(seed["keys"][KEY], url,
                             json={"project_context": ""}, expect=200)
        assert cleared.json()["project_context"] == ""
        stored = db.fetch_one(
            conn, "SELECT settings FROM projects WHERE id = %s", (created["id"],))
        assert stored["settings"]["project_context"] == ""


def test_null_context_is_400(seed):
    url = f"{base(seed)}/{seed['project']['id']}/"
    with http.client(seed["keys"][KEY]) as c:
        r = c.patch(url, json={"project_context": None})
    assert r.status_code == expect("DIFF-85", django=200, rust=400)
    if is_rust():
        assert r.json() == {"project_context": ["This field may not be null."]}


def test_context_is_absent_from_list_payload(seed):
    created = _create(seed, description="Summary", project_context=CONTEXT)
    assert created.status_code == 201
    body = http.get(seed["keys"][KEY], base(seed) + "/").json()
    row = next(p for p in body["results"] if p["id"] == created.json()["id"])
    assert "project_context" not in row
    if is_rust():
        assert "project_context" not in (row.get("settings") or {})

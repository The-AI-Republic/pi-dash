"""Contract tests: estimate write routes reject foreign estimate/point ids.

DIFF-73 (NEWPIDASH-370, old bug fix for PB-0584 + two unrecorded halves):
the bulk PATCH estimate lookup, the point create and the point destroy
used the URL's estimate/point id without scoping it to the URL's project
(or workspace), so any project member — even in another workspace —
could rename another project's estimate, inject points into it, or
delete its points. Django still answers the old 200s; Rust scopes all
three lookups to (workspace slug, project id) and answers 404 with the
victim estimate/points unchanged.
"""

from psycopg.rows import dict_row

from _harness.diffs import expect

NOT_FOUND = {"error": "The required object does not exist."}

PWN_NAME = "Pwned DIFF-73"
PWN_VALUE = "pw64"


def _make_estimate(client, ws, project, name="Victim Est", points=None):
    if points is None:
        points = [{"key": 1, "value": "S"},
                  {"key": 2, "value": "M"},
                  {"key": 3, "value": "L"}]
    resp = client.post(
        f"/api/workspaces/{ws['slug']}/projects/{project['id']}/estimates/",
        json={"estimate": {"name": name, "type": "categories"},
              "estimate_points": points})
    assert resp.status_code == 200, resp.text[:500]
    return resp.json()


def _setup_private_victim(world, tag):
    """Private project with a 3-point categories estimate; returns dict."""
    owner = world.user(name="victim")
    ws = world.workspace(owner, slug="ws-victim")
    world.ws_member(ws, owner, 20)
    client = world.client(owner)
    project = world.project(client, ws["slug"], name="Victim Private")
    with world.conn.cursor() as cur:
        cur.execute("UPDATE projects SET network=0 WHERE id=%s",
                    (str(project["id"]),))
    world.conn.commit()
    estimate = _make_estimate(client, ws, project, name="est-EP %s" % tag)
    return {"client": client, "ws": ws, "project": project,
            "estimate": estimate}


def _setup_attacker(world, tag):
    """Unrelated workspace + project + one estimate; returns dict."""
    user = world.user(name="attacker")
    ws = world.workspace(user, slug="ws-attacker")
    world.ws_member(ws, user, 20)
    client = world.client(user)
    project = world.project(client, ws["slug"], name="Attacker Proj")
    estimate = _make_estimate(client, ws, project, name="atk-est %s" % tag,
                              points=[{"key": 1, "value": "x"}])
    return {"client": client, "ws": ws, "project": project,
            "estimate": estimate}


def _setup_same_workspace_outsider(world, victim, tag):
    """Workspace member who is not a member of the victim project."""
    user = world.user(name="outsider")
    world.ws_member(victim["ws"], user, 15)
    client = world.client(user)
    project = world.project(client, victim["ws"]["slug"], name="Outsider Proj")
    estimate = _make_estimate(client, victim["ws"], project,
                              name="out-est %s" % tag,
                              points=[{"key": 1, "value": "y"}])
    return {"client": client, "project": project, "estimate": estimate}


def _victim_points(client, ws, project, estimate_id):
    resp = client.get(
        f"/api/workspaces/{ws['slug']}/projects/{project['id']}/estimates/{estimate_id}/")
    assert resp.status_code == 200, resp.text[:500]
    body = resp.json()
    return body["name"], sorted((p["key"], p["value"]) for p in body["points"])


def test_bulk_partial_update_foreign_estimate(world, db):
    victim = _setup_private_victim(world, "xw")
    attacker = _setup_attacker(world, "xw")
    vpoint = victim["estimate"]["points"][0]
    resp = attacker["client"].patch(
        f"/api/workspaces/{attacker['ws']['slug']}/projects/{attacker['project']['id']}"
        f"/estimates/{victim['estimate']['id']}/",
        json={"estimate": {"name": PWN_NAME},
              "estimate_points": [{"id": vpoint["id"]}]})
    assert resp.status_code == expect("DIFF-73", django=200, rust=404)
    if resp.status_code == 404:
        assert resp.json() == NOT_FOUND
    name, points = _victim_points(victim["client"], victim["ws"],
                                 victim["project"], victim["estimate"]["id"])
    assert name == expect("DIFF-73", django=PWN_NAME,
                          rust=victim["estimate"]["name"])
    assert points == expect("DIFF-73", django=[(1, "S"), (2, "M"), (3, "L")],
                             rust=[(1, "S"), (2, "M"), (3, "L")])


def test_point_create_foreign_estimate(world, db):
    victim = _setup_private_victim(world, "xw")
    attacker = _setup_attacker(world, "xw")
    resp = attacker["client"].post(
        f"/api/workspaces/{attacker['ws']['slug']}/projects/{attacker['project']['id']}"
        f"/estimates/{victim['estimate']['id']}/estimate-points/",
        json={"key": 9, "value": PWN_VALUE})
    assert resp.status_code == expect("DIFF-73", django=200, rust=404)
    if resp.status_code == 404:
        assert resp.json() == NOT_FOUND
    with db.cursor(row_factory=dict_row) as cur:
        cur.execute(
            "SELECT COUNT(*) AS n FROM estimate_points "
            "WHERE estimate_id=%s AND key=9 AND value=%s AND deleted_at IS NULL",
            (victim["estimate"]["id"], PWN_VALUE))
        assert cur.fetchone()["n"] == expect("DIFF-73", django=1, rust=0)
    _, points = _victim_points(victim["client"], victim["ws"],
                              victim["project"], victim["estimate"]["id"])
    assert len(points) == expect("DIFF-73", django=4, rust=3)


def test_point_destroy_foreign_point(world, db):
    victim = _setup_private_victim(world, "xw")
    attacker = _setup_attacker(world, "xw")
    # Delete the victim's lowest-key point so Django's decremented set is
    # non-empty ([M, L] re-keyed to 1, 2).
    target = [p for p in victim["estimate"]["points"] if p["key"] == 1][0]
    resp = attacker["client"].request(
        "DELETE",
        f"/api/workspaces/{attacker['ws']['slug']}/projects/{attacker['project']['id']}"
        f"/estimates/{attacker['estimate']['id']}/estimate-points/{target['id']}/",
        json={})
    assert resp.status_code == expect("DIFF-73", django=200, rust=404)
    if resp.status_code == 404:
        assert resp.json() == NOT_FOUND
    else:
        # Django decrements keys above the victim point's key on the
        # *attacker's own* estimate (estimate_id from the URL), whose
        # single key-1 point is not above 1: the set is empty.
        assert resp.json() == []
    with db.cursor(row_factory=dict_row) as cur:
        cur.execute("SELECT deleted_at FROM estimate_points WHERE id=%s",
                    (target["id"],))
        assert (cur.fetchone()["deleted_at"] is None) == expect(
            "DIFF-73", django=False, rust=True)
    _, points = _victim_points(victim["client"], victim["ws"],
                              victim["project"], victim["estimate"]["id"])
    assert points == expect("DIFF-73", django=[(2, "M"), (3, "L")],
                             rust=[(1, "S"), (2, "M"), (3, "L")])


def test_same_workspace_outsider_rename_404(world, db):
    victim = _setup_private_victim(world, "sw")
    outsider = _setup_same_workspace_outsider(world, victim, "sw")
    vpoint = victim["estimate"]["points"][0]
    resp = outsider["client"].patch(
        f"/api/workspaces/{victim['ws']['slug']}/projects/{outsider['project']['id']}"
        f"/estimates/{victim['estimate']['id']}/",
        json={"estimate": {"name": PWN_NAME},
              "estimate_points": [{"id": vpoint["id"]}]})
    assert resp.status_code == expect("DIFF-73", django=200, rust=404)
    if resp.status_code == 404:
        assert resp.json() == NOT_FOUND
    name, _ = _victim_points(victim["client"], victim["ws"],
                            victim["project"], victim["estimate"]["id"])
    assert name == expect("DIFF-73", django=PWN_NAME,
                          rust=victim["estimate"]["name"])


def test_same_workspace_outsider_inject_404(world, db):
    victim = _setup_private_victim(world, "sw")
    outsider = _setup_same_workspace_outsider(world, victim, "sw")
    resp = outsider["client"].post(
        f"/api/workspaces/{victim['ws']['slug']}/projects/{outsider['project']['id']}"
        f"/estimates/{victim['estimate']['id']}/estimate-points/",
        json={"key": 9, "value": PWN_VALUE})
    assert resp.status_code == expect("DIFF-73", django=200, rust=404)
    if resp.status_code == 404:
        assert resp.json() == NOT_FOUND
    with db.cursor(row_factory=dict_row) as cur:
        cur.execute(
            "SELECT COUNT(*) AS n FROM estimate_points "
            "WHERE estimate_id=%s AND key=9 AND value=%s AND deleted_at IS NULL",
            (victim["estimate"]["id"], PWN_VALUE))
        assert cur.fetchone()["n"] == expect("DIFF-73", django=1, rust=0)


def test_same_workspace_outsider_delete_404(world, db):
    victim = _setup_private_victim(world, "sw")
    outsider = _setup_same_workspace_outsider(world, victim, "sw")
    target = [p for p in victim["estimate"]["points"] if p["key"] == 3][0]
    resp = outsider["client"].request(
        "DELETE",
        f"/api/workspaces/{victim['ws']['slug']}/projects/{outsider['project']['id']}"
        f"/estimates/{outsider['estimate']['id']}/estimate-points/{target['id']}/",
        json={})
    assert resp.status_code == expect("DIFF-73", django=200, rust=404)
    if resp.status_code == 404:
        assert resp.json() == NOT_FOUND
    with db.cursor(row_factory=dict_row) as cur:
        cur.execute("SELECT deleted_at FROM estimate_points WHERE id=%s",
                    (target["id"],))
        assert (cur.fetchone()["deleted_at"] is None) == expect(
            "DIFF-73", django=False, rust=True)

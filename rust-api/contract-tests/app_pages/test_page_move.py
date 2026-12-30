"""Contract: app page move (NEWPIDASH-240 route, PDASHOSS01-347 writes).

``POST /api/workspaces/<slug>/projects/<project_id>/pages/<page_id>/move/``
with ``{"target_project_id": <target>}`` (``project_id``, ``new_project_id``
and other aliases are accepted), the action the web UI calls. Success
answers 200 with the page detail under the target. The page's live
sub-pages move with it, source-project favourites are dropped and one
``page_logs`` row records the move.

Permission rule (PDASHOSS01-347): the caller must be an ADMIN or MEMBER of
BOTH projects. A member of only the source, only the target, or a guest of
the source is refused (403) and nothing is written.
"""

import pytest

from _harness.auth import login_session
from _harness.http import api_client

pytestmark = pytest.mark.contract

LOCKED = {"error": "Page is locked"}
MISSING_TARGET = {"error": "Missing target project"}


def move_url(world, page_id, project_id=None):
    project_id = project_id or world["project"]["id"]
    return (
        f"/api/workspaces/{world['workspace']['slug']}/projects/{project_id}"
        f"/pages/{page_id}/move/"
    )


def add_target(seeder, world, *, role=20, user_id=None):
    project = seeder.create_project(world["workspace"]["id"])
    if role is not None:
        seeder.create_project_member(
            world["workspace"]["id"],
            project["id"],
            user_id or world["owner"]["id"],
            role=role,
        )
    return project


def live_links(db, page_id):
    rows = db.fetchall(
        "SELECT project_id FROM project_pages WHERE page_id=%s AND deleted_at IS NULL",
        (page_id,),
    )
    return sorted(str(row["project_id"]) for row in rows)


def logged_in(settings, user):
    client = api_client(settings.base_url)
    login_session(client, email=user["email"], password=user["password"])
    return client


def user_with_roles(seeder, world, target, *, source_role, target_role):
    user = seeder.create_user()
    seeder.create_workspace_member(world["workspace"]["id"], user["id"], role=15)
    if source_role is not None:
        seeder.create_project_member(
            world["workspace"]["id"],
            world["project"]["id"],
            user["id"],
            role=source_role,
        )
    if target_role is not None:
        seeder.create_project_member(
            world["workspace"]["id"], target["id"], user["id"], role=target_role
        )
    return user


def test_move_relinks_page_and_sub_pages(user_client, world, seeder, db):
    target = add_target(seeder, world)
    root = world["page"]
    child = seeder.create_page(
        world["workspace"]["id"],
        world["owner"]["id"],
        name="Child",
        parent_id=root["id"],
    )
    seeder.link_page_project(
        world["workspace"]["id"], world["project"]["id"], child["id"]
    )
    favorite = seeder.create_favorite(
        world["workspace"]["id"],
        world["project"]["id"],
        world["owner"]["id"],
        root["id"],
    )
    before = db.fetchone(
        "SELECT name, owned_by_id, description_html FROM pages WHERE id=%s",
        (root["id"],),
    )

    response = user_client.post(
        move_url(world, root["id"]), json={"target_project_id": target["id"]}
    )
    assert response.status_code == 200, response.text
    assert response.json()["id"] == root["id"]
    assert response.json()["project_status"] == "active"

    for page in (root, child):
        assert live_links(db, page["id"]) == [target["id"]]
        assert (
            str(
                db.fetchval(
                    "SELECT moved_to_project FROM pages WHERE id=%s", (page["id"],)
                )
            )
            == target["id"]
        )
    assert (
        str(db.fetchval("SELECT parent_id FROM pages WHERE id=%s", (child["id"],)))
        == root["id"]
    )
    after = db.fetchone(
        "SELECT name, owned_by_id, description_html FROM pages WHERE id=%s",
        (root["id"],),
    )
    assert after == before
    assert (
        db.fetchval(
            "SELECT deleted_at FROM user_favorites WHERE id=%s", (favorite["id"],)
        )
        is not None
    )
    log = db.fetchone(
        "SELECT entity_identifier, entity_type, created_by_id FROM page_logs"
        " WHERE page_id=%s AND entity_name='moved_to_project'",
        (root["id"],),
    )
    assert str(log["entity_identifier"]) == target["id"]
    assert log["entity_type"] == "project"
    assert str(log["created_by_id"]) == world["owner"]["id"]

    # The page now reads under the target and 404s under the source.
    detail = f"/api/workspaces/{world['workspace']['slug']}/projects/{{}}/pages/{root['id']}/"
    assert user_client.get(detail.format(target["id"])).status_code == 200
    assert user_client.get(detail.format(world["project"]["id"])).status_code == 404


def test_child_moved_alone_loses_parent(user_client, world, seeder, db):
    target = add_target(seeder, world)
    child = seeder.create_page(
        world["workspace"]["id"],
        world["owner"]["id"],
        name="Child",
        parent_id=world["page"]["id"],
    )
    seeder.link_page_project(
        world["workspace"]["id"], world["project"]["id"], child["id"]
    )
    response = user_client.post(
        move_url(world, child["id"]), json={"project_id": target["id"]}
    )
    assert response.status_code == 200, response.text
    assert (
        db.fetchval("SELECT parent_id FROM pages WHERE id=%s", (child["id"],)) is None
    )
    assert live_links(db, world["page"]["id"]) == [world["project"]["id"]]


@pytest.mark.parametrize(
    "source_role, target_role", [(20, 20), (15, 15), (15, 20), (20, 15)]
)
def test_member_of_both_projects_can_move(
    settings, world, seeder, db, source_role, target_role
):
    """``aa``: a writer in the source and the target moves the page."""
    target = add_target(seeder, world, role=None)
    user = user_with_roles(
        seeder, world, target, source_role=source_role, target_role=target_role
    )
    client = logged_in(settings, user)
    try:
        response = client.post(
            move_url(world, world["page"]["id"]), json={"project_id": target["id"]}
        )
    finally:
        client.close()
    assert response.status_code == 200, response.text
    assert live_links(db, world["page"]["id"]) == [target["id"]]


@pytest.mark.parametrize(
    "source_role, target_role",
    [
        (15, None),  # bb: member of the source only
        (20, None),  # admin of the source, not in the target
        (None, 15),  # cc: member of the target only
        (5, 20),  # guest of the source
        (15, 5),  # guest of the target
    ],
)
def test_not_a_writer_in_both_projects_is_refused(
    settings, world, seeder, db, source_role, target_role
):
    target = add_target(seeder, world, role=None)
    user = user_with_roles(
        seeder, world, target, source_role=source_role, target_role=target_role
    )
    client = logged_in(settings, user)
    try:
        response = client.post(
            move_url(world, world["page"]["id"]), json={"project_id": target["id"]}
        )
    finally:
        client.close()
    assert response.status_code == 403, response.text
    assert live_links(db, world["page"]["id"]) == [world["project"]["id"]]


def test_same_project_is_a_no_op(user_client, world, db):
    response = user_client.post(
        move_url(world, world["page"]["id"]),
        json={"project_id": world["project"]["id"]},
    )
    assert response.status_code == 200, response.text
    assert live_links(db, world["page"]["id"]) == [world["project"]["id"]]


def test_missing_target_is_bad_request(user_client, world):
    response = user_client.post(move_url(world, world["page"]["id"]), json={})
    assert response.status_code == 400
    assert response.json() == MISSING_TARGET


def test_archived_target_is_conflict(user_client, world, seeder, db):
    target = add_target(seeder, world)
    db.execute("UPDATE projects SET archived_at=now() WHERE id=%s", (target["id"],))
    response = user_client.post(
        move_url(world, world["page"]["id"]), json={"project_id": target["id"]}
    )
    assert response.status_code == 409
    assert response.json()["code"] == "project_archived"
    assert live_links(db, world["page"]["id"]) == [world["project"]["id"]]


def test_locked_page_is_refused(user_client, world, seeder, db):
    target = add_target(seeder, world)
    db.execute("UPDATE pages SET is_locked=true WHERE id=%s", (world["page"]["id"],))
    response = user_client.post(
        move_url(world, world["page"]["id"]), json={"project_id": target["id"]}
    )
    assert response.status_code == 400
    assert response.json() == LOCKED
    assert live_links(db, world["page"]["id"]) == [world["project"]["id"]]


def test_anonymous_is_refused(anon_client, world):
    response = anon_client.post(
        move_url(world, world["page"]["id"]), json={"project_id": "x"}
    )
    assert response.status_code in (401, 403)

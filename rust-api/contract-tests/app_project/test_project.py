"""Contract tests: project URL module (20 routes).

Every test pins the live Django wire shape: status code plus the exact
response key set. Value assertions only where the test controls the value.
"""

from psycopg.rows import dict_row

from _harness.diffs import expect, is_rust

from .conftest import assert_keys

LIST_KEYS = [
    "archived_at", "created_at", "created_by", "cycle_view",
    "guest_view_all_features", "id", "identifier", "inbox_view",
    "intake_count", "is_default", "issue_views_view", "logo_props",
    "member_role", "module_view", "name", "network", "page_view",
    "project_lead", "sort_order", "updated_at", "updated_by", "workspace",
]

DETAIL_KEYS = [
    "agent_default_interval_seconds", "agent_default_max_ticks",
    "agent_executor_options", "agent_review_default_interval_seconds",
    "agent_test_default_interval_seconds", "agent_ticking_enabled", "anchor",
    "archive_in", "archived_at", "base_branch", "close_in",
    "created_at", "created_by",
    "cycle_view", "dedicated_runner_lost_action", "default_agent_executor", "default_assignee",
    "default_state", "default_work_type", "deleted_at", "description", "description_html",
    "description_text", "emoji", "estimate", "external_id", "external_source",
    "guest_view_all_features", "icon_prop", "id", "identifier", "inbox_view",
    "intake_view", "is_default", "is_favorite", "is_issue_type_enabled",
    "is_time_tracking_enabled", "issue_views_view", "logo_props",
    "member_role", "members", "members_can_edit_states", "module_view",
    "name", "network", "next_work_item_sequence", "page_view",
    "project_lead", "repo_url", "settings", "sort_order", "timezone", "updated_at",
    "updated_by", "workspace",
]
if is_rust():
    # DIFF-75 (NEWPIDASH-409): the merged `settings.repos` + legacy
    # columns list. Django renders no `repos` key.
    DETAIL_KEYS = DETAIL_KEYS + ["repos"]

INVITE_KEYS = [
    "accepted", "created_at", "created_by", "deleted_at", "email", "id",
    "message", "project", "responded_at", "role", "token", "updated_at",
    "updated_by", "workspace",
]


def test_list_projects_shape(world):
    client, _, ws, project = world.full_stack()
    resp = client.get(f"/api/workspaces/{ws['slug']}/projects/")
    assert resp.status_code == 200
    body = resp.json()
    assert isinstance(body, list) and len(body) == 1
    assert_keys(body[0], LIST_KEYS, "list")
    assert body[0]["id"] == project["id"]
    assert body[0]["member_role"] == 20


def test_list_projects_with_intake_rows(world):
    """NEWPIDASH-130: the intake_count CASE must qualify its columns.

    The list joins projects (deleted_at/id) to intake_issues
    (deleted_at/id); bare columns are Postgres 42702 (500 on Rust).
    Seeds one live intake_issue (status=-2) plus a non-pending one
    (status=1) and pins 200 + intake_count==1 on both backends. The
    project is seeded via SQL, not POST, because Rust project create
    is still drift-broken on dedicated_runner_lost_action — this case
    isolates the list query.
    """
    from _harness import seed as _seed

    user = world.user()
    ws = world.workspace(user)
    world.ws_member(ws, user, 20)
    client = world.client(user)
    project = _seed.project(
        world.conn, ws["id"], network=2,
        dedicated_runner_lost_action="fail_to_backlog",
    )
    _seed.project_member(world.conn, project["id"], ws["id"], user["id"], role=20)
    state = _seed.state(world.conn, project["id"], ws["id"])
    intake = _seed.intake(world.conn, ws["id"], project["id"], is_default=True)

    def _issue(name):
        return _seed.insert_row(
            world.conn,
            "issues",
            {
                "workspace_id": str(ws["id"]),
                "project_id": str(project["id"]),
                "state_id": str(state["id"]),
                "name": name,
                "description_json": {},
                "description_html": "<p></p>",
                "priority": "none",
                "complexity_score": 0,
                "sequence_id": 1,
                "sort_order": 65535,
                "is_draft": False,
                "git_work_branch": "",
                "workpad": "",
            },
        )

    pending = _issue("pending intake")
    other = _issue("other intake")
    _seed.intake_issue(
        world.conn, ws["id"], project["id"], intake["id"], pending["id"],
        status=-2,
    )
    _seed.intake_issue(
        world.conn, ws["id"], project["id"], intake["id"], other["id"],
        status=1,
    )

    resp = client.get(f"/api/workspaces/{ws['slug']}/projects/")
    assert resp.status_code == 200, resp.text[:500]
    body = resp.json()
    assert isinstance(body, list) and len(body) == 1
    assert_keys(body[0], LIST_KEYS, "list_with_intake")
    assert body[0]["id"] == str(project["id"])
    assert body[0]["intake_count"] == 1
    assert body[0]["member_role"] == 20


def test_list_detail_shape(world):
    client, user, ws, project = world.full_stack()
    resp = client.get(f"/api/workspaces/{ws['slug']}/projects/details/")
    assert resp.status_code == 200
    body = resp.json()
    assert isinstance(body, list) and len(body) == 1
    assert_keys(body[0], DETAIL_KEYS, "list_detail")
    assert body[0]["id"] == project["id"]
    assert body[0]["members"] == [str(user["id"])]


def test_retrieve_project_shape(world):
    client, _, ws, project = world.full_stack()
    resp = client.get(f"/api/workspaces/{ws['slug']}/projects/{project['id']}/")
    assert resp.status_code == 200
    assert_keys(resp.json(), DETAIL_KEYS, "retrieve")


def test_retrieve_missing_project_404(world):
    client, _, ws, _ = world.full_stack()
    resp = client.get(
        f"/api/workspaces/{ws['slug']}/projects/00000000-0000-0000-0000-000000000000/")
    assert resp.status_code == 404
    assert resp.json() == {"error": "Project does not exist"}


def test_retrieve_archived_project_404(world):
    client, _, ws, project = world.full_stack()
    resp = client.post(f"/api/workspaces/{ws['slug']}/projects/{project['id']}/archive/")
    assert resp.status_code == 200
    assert_keys(resp.json(), ["archived_at"], "archive")
    resp = client.get(f"/api/workspaces/{ws['slug']}/projects/{project['id']}/")
    assert resp.status_code == 404


def test_create_project_shape_and_side_effects(world, db):
    import uuid
    from _harness import seed as _seed
    user = world.user("creator")
    ws = world.workspace(user, "createshape")
    world.ws_member(ws, user, 20)
    client = world.client(user)
    tag = uuid.uuid4().hex[:8].upper()
    ident = "S%s" % tag[:9]
    resp = client.post(f"/api/workspaces/{ws['slug']}/projects/",
                       json={"name": "Shaped %s" % tag, "identifier": ident})
    assert resp.status_code == 201
    assert_keys(resp.json(), DETAIL_KEYS, "create")
    pid = resp.json()["id"]
    with db.cursor(row_factory=dict_row) as cur:
        cur.execute("SELECT COUNT(*) AS n FROM states WHERE project_id=%s", (pid,))
        assert cur.fetchone()["n"] == 10  # NEWPIDASH-417: +Paused
        # Default pod (runner post_save signal): one active row, named
        # {identifier}_pod_1, carrying the signal's description verbatim.
        cur.execute(
            "SELECT name, description, is_default, created_by_id, workspace_id,"
            " deleted_at FROM pod WHERE project_id=%s AND deleted_at IS NULL",
            (pid,))
        pods = cur.fetchall()
        assert len(pods) == 1
        assert pods[0]["name"] == "%s_pod_1" % ident
        assert pods[0]["description"] == \
            "Auto-created default pod. Add tier pods anytime."
        assert pods[0]["is_default"] is True
        assert pods[0]["created_by_id"] is None
        assert str(pods[0]["workspace_id"]) == str(ws["id"])
        assert pods[0]["deleted_at"] is None
        # The triage row carries group='triage' (is_triage stays False;
        # TriageStateManager filters on group).
        cur.execute(
            "SELECT COUNT(*) AS n FROM states WHERE project_id=%s AND \"group\"='triage'",
            (pid,))
        assert cur.fetchone()["n"] == 1
        cur.execute(
            "SELECT COUNT(*) AS n FROM states WHERE project_id=%s AND \"group\"<>'triage'",
            (pid,))
        assert cur.fetchone()["n"] == 9  # NEWPIDASH-417: +Paused
        cur.execute(
            "SELECT role FROM project_members WHERE project_id=%s AND member_id=%s",
            (pid, str(user["id"])))
        assert cur.fetchone()["role"] == 20


def test_create_project_empty_data_400(world):
    client, _, ws, _ = world.full_stack()
    resp = client.post(f"/api/workspaces/{ws['slug']}/projects/", json={})
    assert resp.status_code == 400


def test_create_project_duplicate_identifier_400(world):
    client, _, ws, project = world.full_stack()
    resp = client.post(f"/api/workspaces/{ws['slug']}/projects/",
                       json={"name": "Dupe Other", "identifier": project["identifier"]})
    assert resp.status_code == 400


def test_executor_options_carry_deprecated(world, db):
    # #2903: every agent_executor_options entry gains "deprecated",
    # true for cloud_agent/managed_runner, false for local_runner.
    client, _, ws, project = world.full_stack()
    resp = client.get(f"/api/workspaces/{ws['slug']}/projects/{project['id']}/")
    assert resp.status_code == 200, resp.text
    rows = resp.json()["agent_executor_options"]
    options = {row["kind"]: row for row in rows}
    assert [row["kind"] for row in rows] == [
        "cloud_agent", "local_runner", "managed_runner",
    ]
    assert options["local_runner"]["deprecated"] is False
    assert options["cloud_agent"]["deprecated"] is True
    assert options["managed_runner"]["deprecated"] is True


def test_default_executor_write_translates(world, db):
    # #2903: a deprecated default is normalized to local_runner on write.
    client, _, ws, project = world.full_stack()
    resp = client.patch(
        f"/api/workspaces/{ws['slug']}/projects/{project['id']}/",
        json={"default_agent_executor": "managed_runner"},
    )
    assert resp.status_code == 200, resp.text
    with db.cursor(row_factory=dict_row) as cur:
        cur.execute(
            "SELECT default_agent_executor FROM projects WHERE id=%s",
            (str(project["id"]),),
        )
        assert cur.fetchone()["default_agent_executor"] == "local_runner"


def test_partial_update_project(world):
    client, _, ws, project = world.full_stack()
    resp = client.patch(f"/api/workspaces/{ws['slug']}/projects/{project['id']}/",
                        json={"name": "Renamed Project", "description": "new desc"})
    assert resp.status_code == 200
    assert_keys(resp.json(), DETAIL_KEYS, "partial_update")
    assert resp.json()["name"] == "Renamed Project"


def test_cover_image_body_keys_ignored(world):
    # PDASHOSS01-237: the cover columns are gone, so `cover_image` /
    # `cover_image_asset` are unknown to the `__all__` serializer and
    # silently dropped on create and partial update.
    client, _, ws, project = world.full_stack()
    resp = client.patch(f"/api/workspaces/{ws['slug']}/projects/{project['id']}/",
                        json={"cover_image": "https://example.com/c.png",
                              "cover_image_asset": "not-a-uuid"})
    assert resp.status_code == 200, resp.text[:300]
    assert_keys(resp.json(), DETAIL_KEYS, "partial_update_cover")


def test_partial_update_archived_project_400(world):
    client, _, ws, project = world.full_stack()
    client.post(f"/api/workspaces/{ws['slug']}/projects/{project['id']}/archive/")
    resp = client.patch(f"/api/workspaces/{ws['slug']}/projects/{project['id']}/",
                        json={"name": "Nope"})
    assert resp.status_code == 400
    assert resp.json() == {"error": "Archived projects cannot be updated"}


def test_project_patch_intake_view_false_flips_off(world, db):
    """NEWPIDASH-263 (DIFF-30): PATCH {intake_view: false} turns intake off.

    Django's app view reads only ``inbox_view``
    (``app/views/project/base.py:342``), so ``intake_view`` PATCHes
    no-op (200, flag stays true). Rust prefers ``intake_view`` and
    falls back to ``inbox_view`` (DIFF-30), so the stored flag flips
    to false and both response keys reflect it. The setup PATCH via
    ``inbox_view`` works on both backends (the old/new frontends
    send that key).
    """
    client, _, ws, project = world.full_stack()
    url = f"/api/workspaces/{ws['slug']}/projects/{project['id']}/"
    resp = client.patch(url, json={"inbox_view": True})
    assert resp.status_code == 200, resp.text
    assert resp.json()["intake_view"] is True
    assert resp.json()["inbox_view"] is True

    resp = client.patch(url, json={"intake_view": False})
    assert resp.status_code == 200, resp.text
    assert resp.json()["intake_view"] == expect("DIFF-30", django=True, rust=False)
    assert resp.json()["inbox_view"] == expect("DIFF-30", django=True, rust=False)
    with db.cursor(row_factory=dict_row) as cur:
        cur.execute(
            "SELECT intake_view FROM projects WHERE id=%s",
            (str(project["id"]),),
        )
        assert cur.fetchone()["intake_view"] == expect(
            "DIFF-30", django=True, rust=False
        )


def test_project_patch_intake_view_true_flips_on(world, db):
    """NEWPIDASH-263 (DIFF-30): PATCH {intake_view: true} turns intake on.

    Django reads only ``inbox_view``, so this no-ops on a disabled
    project (200, flag stays false, no default intake ensured).
    Rust honors ``intake_view`` and ensures the default intake
    (DIFF-30), so the flag and response flip to true and one
    default intake row exists. Inbox-only PATCHes still work on
    both backends (see ``test_project_patch_inbox_view_still_works``).
    """
    client, _, ws, project = world.full_stack()
    url = f"/api/workspaces/{ws['slug']}/projects/{project['id']}/"
    assert project["intake_view"] is False
    resp = client.patch(url, json={"intake_view": True})
    assert resp.status_code == 200, resp.text
    assert resp.json()["intake_view"] == expect("DIFF-30", django=False, rust=True)
    assert resp.json()["inbox_view"] == expect("DIFF-30", django=False, rust=True)
    with db.cursor(row_factory=dict_row) as cur:
        cur.execute(
            "SELECT intake_view FROM projects WHERE id=%s",
            (str(project["id"]),),
        )
        assert cur.fetchone()["intake_view"] == expect(
            "DIFF-30", django=False, rust=True
        )
        cur.execute(
            "SELECT count(*) AS n FROM intakes "
            "WHERE project_id=%s AND is_default=true AND deleted_at IS NULL",
            (str(project["id"]),),
        )
        assert cur.fetchone()["n"] == expect("DIFF-30", django=0, rust=1)


def test_project_patch_inbox_view_still_works(world, db):
    """Old/new frontends PATCH ``inbox_view``; both backends honor it.

    Guards the coexistence fallback of DIFF-30: toggling via the
    legacy alias must keep working identically on Django and Rust,
    including the default-intake ensure on enable.
    """
    client, _, ws, project = world.full_stack()
    url = f"/api/workspaces/{ws['slug']}/projects/{project['id']}/"
    resp = client.patch(url, json={"inbox_view": True})
    assert resp.status_code == 200, resp.text
    assert resp.json()["intake_view"] is True
    assert resp.json()["inbox_view"] is True
    with db.cursor(row_factory=dict_row) as cur:
        cur.execute(
            "SELECT count(*) AS n FROM intakes "
            "WHERE project_id=%s AND is_default=true AND deleted_at IS NULL",
            (str(project["id"]),),
        )
        assert cur.fetchone()["n"] == 1
    resp = client.patch(url, json={"inbox_view": False})
    assert resp.status_code == 200, resp.text
    assert resp.json()["intake_view"] is False
    assert resp.json()["inbox_view"] is False
    with db.cursor(row_factory=dict_row) as cur:
        cur.execute(
            "SELECT intake_view FROM projects WHERE id=%s",
            (str(project["id"]),),
        )
        assert cur.fetchone()["intake_view"] is False


def test_project_patch_both_keys_intake_view_wins(world, db):
    """NEWPIDASH-263 (DIFF-30): when both keys are sent, `intake_view` wins.

    Django forces the ``inbox_view`` value over any ``intake_view``
    key (``base.py:348-350``). Rust prefers ``intake_view``
    (DIFF-30), so a disagreeing pair resolves to the canonical value.
    """
    client, _, ws, project = world.full_stack()
    url = f"/api/workspaces/{ws['slug']}/projects/{project['id']}/"
    resp = client.patch(url, json={"inbox_view": True})
    assert resp.status_code == 200, resp.text
    resp = client.patch(url, json={"intake_view": False, "inbox_view": True})
    assert resp.status_code == 200, resp.text
    assert resp.json()["intake_view"] == expect("DIFF-30", django=True, rust=False)
    assert resp.json()["inbox_view"] == expect("DIFF-30", django=True, rust=False)
    with db.cursor(row_factory=dict_row) as cur:
        cur.execute(
            "SELECT intake_view FROM projects WHERE id=%s",
            (str(project["id"]),),
        )
        assert cur.fetchone()["intake_view"] == expect(
            "DIFF-30", django=True, rust=False
        )


def test_destroy_project(world, db):
    client, _, ws, _ = world.full_stack()
    # The first project per workspace is auto-default and cannot be deleted,
    # so delete a second one.
    second = world.project(client, ws["slug"], name="Deletable")
    assert second["is_default"] is False
    resp = client.delete(f"/api/workspaces/{ws['slug']}/projects/{second['id']}/")
    assert resp.status_code == 204
    # Deletes are soft: the row stays with deleted_at set.
    with db.cursor(row_factory=dict_row) as cur:
        cur.execute("SELECT deleted_at FROM projects WHERE id=%s", (str(second["id"]),))
        assert cur.fetchone()["deleted_at"] is not None


def test_destroy_default_project_400(world):
    client, _, ws, project = world.full_stack()
    assert project["is_default"] is True
    resp = client.delete(f"/api/workspaces/{ws['slug']}/projects/{project['id']}/")
    assert resp.status_code == 400
    assert resp.json() == {"error": "Default project cannot be deleted"}


def test_full_update_put_400(world):
    # PUT maps to the inherited full update, which demands the read-only
    # deleted_at/workspace fields, so it always 400s. Pinned as-is.
    client, _, ws, project = world.full_stack()
    resp = client.put(f"/api/workspaces/{ws['slug']}/projects/{project['id']}/",
                      json={"name": "Full Put", "identifier": project["identifier"]})
    assert resp.status_code == 400
    assert_keys(resp.json(), ["deleted_at", "workspace"], "put")


def test_identifiers_lookup(world):
    client, _, ws, project = world.full_stack()
    resp = client.get(f"/api/workspaces/{ws['slug']}/project-identifiers/",
                      params={"name": project["identifier"].lower()})
    assert resp.status_code == 200
    assert_keys(resp.json(), ["exists", "identifiers"], "identifiers")
    assert resp.json()["exists"] == 1


def test_identifiers_missing_name_400(world):
    client, _, ws, _ = world.full_stack()
    resp = client.get(f"/api/workspaces/{ws['slug']}/project-identifiers/")
    assert resp.status_code == 400
    assert resp.json() == {"error": "Name is required"}


def test_identifiers_delete_unknown_204(world):
    client, _, ws, _ = world.full_stack()
    resp = client.request(
        "DELETE", f"/api/workspaces/{ws['slug']}/project-identifiers/",
        json={"name": "NOPEZZZ"})
    assert resp.status_code == 204


def test_identifiers_delete_live_project_400(world):
    client, _, ws, project = world.full_stack()
    resp = client.request(
        "DELETE", f"/api/workspaces/{ws['slug']}/project-identifiers/",
        json={"name": project["identifier"]})
    assert resp.status_code == 400
    assert resp.json() == {"error": "Cannot delete an identifier of an existing project"}


MEMBER_ROLE_KEYS = ["created_at", "id", "member", "original_role", "project", "role"]

MEMBER_ADMIN_KEYS = [
    "comment", "created_at", "created_by", "default_props", "deleted_at",
    "id", "is_active", "member", "preferences", "project", "role",
    "sort_order", "updated_at", "updated_by", "view_props", "workspace",
]


def test_members_list_shape(world):
    client, user, ws, project = world.full_stack()
    resp = client.get(f"/api/workspaces/{ws['slug']}/projects/{project['id']}/members/")
    assert resp.status_code == 200
    body = resp.json()
    assert isinstance(body, list) and len(body) == 1
    assert_keys(body[0], MEMBER_ROLE_KEYS, "members-list")
    assert body[0]["role"] == 20


def test_members_create_shape(world, db):
    from _harness import seed as _seed
    client, _, ws, project = world.full_stack()
    newcomer = world.user("newcomer")
    world.ws_member(ws, newcomer, 15)
    resp = client.post(
        f"/api/workspaces/{ws['slug']}/projects/{project['id']}/members/",
        json={"members": [{"member_id": str(newcomer["id"]), "role": 15}]})
    assert resp.status_code == 201
    body = resp.json()
    assert isinstance(body, list) and len(body) == 1
    assert_keys(body[0], MEMBER_ROLE_KEYS, "members-create")
    assert body[0]["role"] == 15
    with db.cursor(row_factory=dict_row) as cur:
        cur.execute(
            "SELECT COUNT(*) AS n FROM project_user_properties "
            "WHERE project_id=%s AND user_id=%s",
            (str(project["id"]), str(newcomer["id"])))
        assert cur.fetchone()["n"] == 1


def test_members_create_empty_400(world):
    client, _, ws, project = world.full_stack()
    resp = client.post(
        f"/api/workspaces/{ws['slug']}/projects/{project['id']}/members/",
        json={"members": []})
    assert resp.status_code == 400
    assert resp.json() == {"error": "At least one member is required"}


def test_member_retrieve_admin_shape(world):
    client, _, ws, project = world.full_stack()
    member_id = client.get(
        f"/api/workspaces/{ws['slug']}/projects/{project['id']}/members/").json()[0]["id"]
    resp = client.get(
        f"/api/workspaces/{ws['slug']}/projects/{project['id']}/members/{member_id}/")
    assert resp.status_code == 200
    assert_keys(resp.json(), MEMBER_ADMIN_KEYS, "member-retrieve-admin")


def test_member_retrieve_guest_shape(world):
    client, _, ws, project = world.full_stack()
    _, guest_client = world.add_member(ws, project, ws_role=5, proj_role=5, name="guestv")
    member_id = client.get(
        f"/api/workspaces/{ws['slug']}/projects/{project['id']}/members/").json()[0]["id"]
    resp = guest_client.get(
        f"/api/workspaces/{ws['slug']}/projects/{project['id']}/members/{member_id}/")
    assert resp.status_code == 200
    # Guests receive the same role-serializer shape as the member list here.
    assert_keys(resp.json(), MEMBER_ROLE_KEYS, "member-retrieve-guest")


def test_member_partial_update_role(world):
    client, _, ws, project = world.full_stack()
    _, member_client = world.add_member(ws, project, ws_role=15, proj_role=15, name="upd")
    member_id = [m for m in client.get(
        f"/api/workspaces/{ws['slug']}/projects/{project['id']}/members/").json()
        if m["role"] == 15][0]["id"]
    resp = client.patch(
        f"/api/workspaces/{ws['slug']}/projects/{project['id']}/members/{member_id}/",
        json={"role": 5})
    assert resp.status_code == 200
    # Partial update returns the full member serializer, same keys as retrieve.
    assert_keys(resp.json(), MEMBER_ADMIN_KEYS, "member-partial")
    assert resp.json()["role"] == 5


def test_member_destroy_deactivates(world, db):
    client, _, ws, project = world.full_stack()
    _, member_client = world.add_member(ws, project, ws_role=15, proj_role=15, name="doomed")
    member_id = [m for m in client.get(
        f"/api/workspaces/{ws['slug']}/projects/{project['id']}/members/").json()
        if m["role"] == 15][0]["id"]
    resp = client.delete(
        f"/api/workspaces/{ws['slug']}/projects/{project['id']}/members/{member_id}/")
    assert resp.status_code == 204
    with db.cursor(row_factory=dict_row) as cur:
        cur.execute("SELECT is_active FROM project_members WHERE id=%s", (member_id,))
        assert cur.fetchone()["is_active"] is False
    # An admin cannot remove themselves; leave is the only path out.
    own_id = client.get(
        f"/api/workspaces/{ws['slug']}/projects/{project['id']}/members/").json()[0]["id"]
    resp = client.delete(
        f"/api/workspaces/{ws['slug']}/projects/{project['id']}/members/{own_id}/")
    assert resp.status_code == 400
    assert resp.json() == {
        "error": "You cannot remove yourself from the workspace. Please use leave workspace"}


def test_member_destroy_and_leave(world, db):
    client, _, ws, project = world.full_stack()
    _, member_client = world.add_member(ws, project, ws_role=15, proj_role=15, name="leaver")
    member_id = [m for m in client.get(
        f"/api/workspaces/{ws['slug']}/projects/{project['id']}/members/").json()
        if m["role"] == 15][0]["id"]
    resp = member_client.post(
        f"/api/workspaces/{ws['slug']}/projects/{project['id']}/members/leave/")
    assert resp.status_code == 204
    with db.cursor(row_factory=dict_row) as cur:
        cur.execute("SELECT is_active FROM project_members WHERE id=%s", (member_id,))
        assert cur.fetchone()["is_active"] is False
    # Sole admin cannot leave: re-login as the admin and try
    resp = client.post(
        f"/api/workspaces/{ws['slug']}/projects/{project['id']}/members/leave/")
    assert resp.status_code == 400


def test_member_me_shape(world):
    client, user, ws, project = world.full_stack()
    resp = client.get(
        f"/api/workspaces/{ws['slug']}/projects/{project['id']}/project-members/me/")
    assert resp.status_code == 200
    assert_keys(resp.json(), MEMBER_ADMIN_KEYS, "member-me")


def test_project_views_update_204(world, db):
    client, _, ws, project = world.full_stack()
    resp = client.post(
        f"/api/workspaces/{ws['slug']}/projects/{project['id']}/project-views/",
        json={"view_props": {"kanban": True}, "sort_order": 3})
    assert resp.status_code == 204
    with db.cursor(row_factory=dict_row) as cur:
        cur.execute(
            "SELECT sort_order FROM project_members WHERE project_id=%s",
            (str(project["id"]),))
        assert cur.fetchone()["sort_order"] == 3


def test_invitations_list_and_retrieve_shape(world):
    from _harness import seed as _seed
    client, _, ws, project = world.full_stack()
    inv = _seed.project_invite(world.conn, project["id"], ws["id"])
    resp = client.get(f"/api/workspaces/{ws['slug']}/projects/{project['id']}/invitations/")
    assert resp.status_code == 200
    body = resp.json()
    assert isinstance(body, list) and len(body) == 1
    assert_keys(body[0], INVITE_KEYS, "invitations-list")
    resp = client.get(
        f"/api/workspaces/{ws['slug']}/projects/{project['id']}/invitations/{inv['id']}/")
    assert resp.status_code == 200
    assert_keys(resp.json(), INVITE_KEYS, "invitations-retrieve")


def test_invitations_create_guest_matching_role(world, db):
    # Mirrors Django test_invite_workspace_guest_with_matching_role
    # (d656243d): a workspace guest invited with their own role succeeds.
    client, _, ws, project = world.full_stack()
    guest = world.user("guest")
    world.ws_member(ws, guest, 5)
    resp = client.post(
        f"/api/workspaces/{ws['slug']}/projects/{project['id']}/invitations/",
        json={"emails": [{"email": guest["email"], "role": 5}]})
    assert resp.status_code == 200
    assert resp.json() == {"message": "Email sent successfully"}
    with db.cursor(row_factory=dict_row) as cur:
        cur.execute(
            "SELECT role, accepted FROM project_member_invites "
            "WHERE project_id=%s AND email=%s",
            (str(project["id"]), guest["email"]))
        row = cur.fetchone()
        assert row is not None and row["role"] == 5 and row["accepted"] is False


def test_invitations_create_non_member(world, db):
    # Mirrors Django test_invite_non_workspace_member (d656243d): the
    # role lookup finds nothing, so the check passes the invite through.
    client, _, ws, project = world.full_stack()
    resp = client.post(
        f"/api/workspaces/{ws['slug']}/projects/{project['id']}/invitations/",
        json={"emails": [{"email": "outsider-cte@example.com", "role": 15}]})
    assert resp.status_code == 200
    assert resp.json() == {"message": "Email sent successfully"}
    with db.cursor(row_factory=dict_row) as cur:
        cur.execute(
            "SELECT role FROM project_member_invites "
            "WHERE project_id=%s AND email=%s",
            (str(project["id"]), "outsider-cte@example.com"))
        row = cur.fetchone()
        assert row is not None and row["role"] == 15


def test_invitations_create_role_mismatch(world, db):
    # Mirrors Django test_invite_workspace_guest_with_different_role (d656243d):
    # a workspace guest invited with a different role is rejected with 200
    # (yes, 200, ported as-is) and nothing is created or enqueued.
    client, _, ws, project = world.full_stack()
    guest = world.user("guest")
    world.ws_member(ws, guest, 5)
    resp = client.post(
        f"/api/workspaces/{ws['slug']}/projects/{project['id']}/invitations/",
        json={"emails": [{"email": guest["email"], "role": 15}]})
    assert resp.status_code == 200
    assert resp.json() == {
        "error": "You cannot invite a user with different role than workspace role"}
    with db.cursor(row_factory=dict_row) as cur:
        cur.execute(
            "SELECT COUNT(*) AS n FROM project_member_invites WHERE project_id=%s",
            (str(project["id"]),))
        assert cur.fetchone()["n"] == 0


def test_invitations_create_empty_400(world):
    client, _, ws, project = world.full_stack()
    resp = client.post(
        f"/api/workspaces/{ws['slug']}/projects/{project['id']}/invitations/",
        json={"emails": []})
    assert resp.status_code == 400
    assert resp.json() == {"error": "Emails are required"}


def test_invitations_create_bad_later_batch_writes_nothing(world, db):
    # PIDASHCONV-1376: bulk_create(batch_size=10) runs inside one
    # transaction, so a bad row in batch 2 rolls back batch 1: the
    # whole request writes all invitations or none.
    import uuid
    client, _, ws, project = world.full_stack()
    tag = uuid.uuid4().hex[:8]
    emails = [
        {"email": "atomic%s-%02d@example.com" % (tag, n), "role": 15}
        for n in range(1, 11)
    ]
    emails.append({"email": "atomic%s-11@example.com" % tag, "role": None})
    resp = client.post(
        f"/api/workspaces/{ws['slug']}/projects/{project['id']}/invitations/",
        json={"emails": emails})
    assert resp.status_code == 400
    assert resp.json() == {"error": "The payload is not valid"}
    with db.cursor(row_factory=dict_row) as cur:
        cur.execute(
            "SELECT COUNT(*) AS n FROM project_member_invites WHERE project_id=%s",
            (str(project["id"]),))
        assert cur.fetchone()["n"] == 0


def test_invitations_create_bad_role_string_in_later_batch_writes_nothing(world, db):
    # PIDASHCONV-1376: a role int() conversion failure in batch 2
    # (ValueError -> 500) rolls back batch 1.
    import uuid
    client, _, ws, project = world.full_stack()
    tag = uuid.uuid4().hex[:8]
    emails = [
        {"email": "atomic%s-%02d@example.com" % (tag, n), "role": 15}
        for n in range(1, 11)
    ]
    emails.append({"email": "atomic%s-11@example.com" % tag, "role": "abc"})
    resp = client.post(
        f"/api/workspaces/{ws['slug']}/projects/{project['id']}/invitations/",
        json={"emails": emails})
    assert resp.status_code == 500
    assert resp.json() == {"error": "Something went wrong please try again later"}
    with db.cursor(row_factory=dict_row) as cur:
        cur.execute(
            "SELECT COUNT(*) AS n FROM project_member_invites WHERE project_id=%s",
            (str(project["id"]),))
        assert cur.fetchone()["n"] == 0


def test_invitations_create_batch1_db_error_beats_batch2_conversion_error(world, db):
    # PIDASHCONV-1376: Django prepares each batch's values just before
    # inserting that batch, so a batch-1 INSERT failure (400) wins over
    # a batch-2 role conversion failure (500). There is no upfront
    # validation of all roles; an implementation that validates every
    # role before the first INSERT answers 500 here instead of 400.
    import uuid
    client, _, ws, project = world.full_stack()
    tag = uuid.uuid4().hex[:8]
    emails = [
        {"email": "atomic%s-%02d@example.com" % (tag, n), "role": 15}
        for n in range(1, 11)
    ]
    emails[4] = {"email": "atomic%s-05@example.com" % tag, "role": None}
    emails.append({"email": "atomic%s-11@example.com" % tag, "role": "abc"})
    resp = client.post(
        f"/api/workspaces/{ws['slug']}/projects/{project['id']}/invitations/",
        json={"emails": emails})
    assert resp.status_code == 400
    assert resp.json() == {"error": "The payload is not valid"}
    with db.cursor(row_factory=dict_row) as cur:
        cur.execute(
            "SELECT COUNT(*) AS n FROM project_member_invites WHERE project_id=%s",
            (str(project["id"]),))
        assert cur.fetchone()["n"] == 0


def test_invitations_destroy_204(world, db):
    from _harness import seed as _seed
    client, _, ws, project = world.full_stack()
    inv = _seed.project_invite(world.conn, project["id"], ws["id"])
    resp = client.delete(
        f"/api/workspaces/{ws['slug']}/projects/{project['id']}/invitations/{inv['id']}/")
    assert resp.status_code == 204


def test_user_invitations_list_shape(world):
    from _harness import seed as _seed
    client, user, ws, project = world.full_stack()
    _seed.project_invite(world.conn, project["id"], ws["id"], email=user["email"])
    resp = client.get(f"/api/users/me/workspaces/{ws['slug']}/projects/invitations/")
    assert resp.status_code == 200
    body = resp.json()
    assert isinstance(body, list) and len(body) == 1
    assert_keys(body[0], INVITE_KEYS, "user-invitations-list")


def test_user_invitations_join_public_project(world, db):
    client, user, ws, project = world.full_stack()
    with world.conn.cursor() as cur:
        cur.execute("UPDATE projects SET network=2 WHERE id=%s", (str(project["id"]),))
    world.conn.commit()
    joiner = world.user("joiner")
    world.ws_member(ws, joiner, 15)
    joiner_client = world.client(joiner)
    resp = joiner_client.post(
        f"/api/users/me/workspaces/{ws['slug']}/projects/invitations/",
        json={"project_ids": [str(project["id"])]})
    assert resp.status_code == 201
    assert resp.json() == {"message": "Projects joined successfully"}
    with db.cursor(row_factory=dict_row) as cur:
        cur.execute(
            "SELECT role FROM project_members WHERE project_id=%s AND member_id=%s",
            (str(project["id"]), str(joiner["id"])))
        assert cur.fetchone()["role"] == 15


def test_project_roles_shape(world):
    client, user, ws, project = world.full_stack()
    resp = client.get(f"/api/users/me/workspaces/{ws['slug']}/project-roles/")
    assert resp.status_code == 200
    assert resp.json() == {str(project["id"]): 20}


def test_join_get_shape(world):
    from _harness import seed as _seed
    client, _, ws, project = world.full_stack()
    inv = _seed.project_invite(world.conn, project["id"], ws["id"])
    resp = client.get(
        f"/api/workspaces/{ws['slug']}/projects/{project['id']}/join/{inv['id']}/")
    assert resp.status_code == 200
    assert_keys(resp.json(), INVITE_KEYS, "join-get")


def test_join_accept_creates_memberships(world, db):
    from _harness import seed as _seed
    client, _, ws, project = world.full_stack()
    newcomer = world.user("invited")
    inv = _seed.project_invite(world.conn, project["id"], ws["id"],
                               email=newcomer["email"])
    newcomer_client = world.client(newcomer)
    resp = newcomer_client.post(
        f"/api/workspaces/{ws['slug']}/projects/{project['id']}/join/{inv['id']}/",
        json={"email": newcomer["email"], "accepted": True})
    assert resp.status_code == 200
    assert resp.json() == {"message": "Project Invitation Accepted"}
    with db.cursor(row_factory=dict_row) as cur:
        cur.execute(
            "SELECT is_active FROM workspace_members WHERE workspace_id=%s AND member_id=%s",
            (str(ws["id"]), str(newcomer["id"])))
        assert cur.fetchone()["is_active"] is True
        cur.execute(
            "SELECT role FROM project_members WHERE project_id=%s AND member_id=%s",
            (str(project["id"]), str(newcomer["id"])))
        assert cur.fetchone()["role"] == 15


def test_join_declined_message(world):
    from _harness import seed as _seed
    client, user, ws, project = world.full_stack()
    inv = _seed.project_invite(world.conn, project["id"], ws["id"], email=user["email"])
    resp = client.post(
        f"/api/workspaces/{ws['slug']}/projects/{project['id']}/join/{inv['id']}/",
        json={"email": user["email"], "accepted": False})
    assert resp.status_code == 200
    assert resp.json() == {"message": "Project Invitation was not accepted"}


def test_join_accepted_string_false_accepts(world, db):
    # PIDASHCONV-1377: Django stores "False" as false (BooleanField)
    # but branches on the raw string's truthiness, so it accepts and
    # creates the memberships (the workspace join keeps this too).
    from _harness import seed as _seed
    client, _, ws, project = world.full_stack()
    newcomer = world.user("strfalse")
    inv = _seed.project_invite(world.conn, project["id"], ws["id"],
                               email=newcomer["email"])
    newcomer_client = world.client(newcomer)
    resp = newcomer_client.post(
        f"/api/workspaces/{ws['slug']}/projects/{project['id']}/join/{inv['id']}/",
        json={"email": newcomer["email"], "accepted": "False"})
    assert resp.status_code == 200
    assert resp.json() == {"message": "Project Invitation Accepted"}
    with db.cursor(row_factory=dict_row) as cur:
        cur.execute(
            "SELECT accepted, responded_at FROM project_member_invites WHERE id=%s",
            (str(inv["id"]),))
        row = cur.fetchone()
        assert row["accepted"] is False
        assert row["responded_at"] is not None
        cur.execute(
            "SELECT is_active FROM workspace_members WHERE workspace_id=%s AND member_id=%s",
            (str(ws["id"]), str(newcomer["id"])))
        assert cur.fetchone()["is_active"] is True
        cur.execute(
            "SELECT role FROM project_members WHERE project_id=%s AND member_id=%s",
            (str(project["id"]), str(newcomer["id"])))
        assert cur.fetchone()["role"] == 15


def test_join_wrong_email_403(world):
    from _harness import seed as _seed
    client, _, ws, project = world.full_stack()
    inv = _seed.project_invite(world.conn, project["id"], ws["id"])
    resp = client.post(
        f"/api/workspaces/{ws['slug']}/projects/{project['id']}/join/{inv['id']}/",
        json={"email": "someone-else@example.com", "accepted": True})
    assert resp.status_code == 403


BOARD_NONE_KEYS = [
    "created_by", "deleted_at", "entity_identifier", "entity_name", "intake",
    "is_activity_enabled", "is_comments_enabled", "is_disabled",
    "is_reactions_enabled", "is_votes_enabled", "updated_by", "view_props",
]

BOARD_KEYS = [
    "anchor", "created_at", "created_by", "deleted_at", "entity_identifier",
    "entity_name", "id", "intake", "is_activity_enabled",
    "is_comments_enabled", "is_disabled", "is_reactions_enabled",
    "is_votes_enabled", "project", "project_details", "updated_at",
    "updated_by", "view_props", "workspace", "workspace_detail",
]


def test_deploy_boards_empty_shape(world):
    client, _, ws, project = world.full_stack()
    resp = client.get(
        f"/api/workspaces/{ws['slug']}/projects/{project['id']}/project-deploy-boards/")
    assert resp.status_code == 200
    assert_keys(resp.json(), BOARD_NONE_KEYS, "boards-empty")


def test_deploy_boards_crud(world, db):
    client, _, ws, project = world.full_stack()
    base = f"/api/workspaces/{ws['slug']}/projects/{project['id']}/project-deploy-boards/"
    resp = client.post(base, json={"is_comments_enabled": True, "is_votes_enabled": True})
    # Create is get_or_create with an explicit 200 (never 201).
    assert resp.status_code == 200
    created = resp.json()
    assert_keys(created, BOARD_KEYS, "boards-create")
    assert created["is_comments_enabled"] is True
    assert created["is_votes_enabled"] is True
    assert created["entity_identifier"] == str(project["id"])
    board_id = created["id"]
    resp = client.get(base)
    assert resp.status_code == 200
    assert_keys(resp.json(), BOARD_KEYS, "boards-get")
    assert resp.json()["entity_identifier"] == str(project["id"])
    resp = client.get(f"{base}{board_id}/")
    assert resp.status_code == 200
    assert_keys(resp.json(), BOARD_KEYS, "boards-retrieve")
    resp = client.patch(f"{base}{board_id}/", json={"is_reactions_enabled": True})
    assert resp.status_code == 200
    assert resp.json()["is_reactions_enabled"] is True
    resp = client.delete(f"{base}{board_id}/")
    assert resp.status_code == 204


def test_archive_unarchive_cycle(world, db):
    client, _, ws, project = world.full_stack()
    url = f"/api/workspaces/{ws['slug']}/projects/{project['id']}/archive/"
    resp = client.post(url)
    assert resp.status_code == 200
    assert_keys(resp.json(), ["archived_at"], "archive")
    with db.cursor(row_factory=dict_row) as cur:
        cur.execute("SELECT archived_at FROM projects WHERE id=%s", (str(project["id"]),))
        assert cur.fetchone()["archived_at"] is not None
    resp = client.delete(url)
    assert resp.status_code == 204
    with db.cursor(row_factory=dict_row) as cur:
        cur.execute("SELECT archived_at FROM projects WHERE id=%s", (str(project["id"]),))
        assert cur.fetchone()["archived_at"] is None


FAVORITE_KEYS = ["id", "entity_type", "entity_identifier", "entity_data", "name",
                 "is_folder", "sequence", "parent", "workspace_id", "project_id"]


def test_favorites_list_empty(world):
    # PDASHOSS01-293 (PB-0500 retired): the viewset now lists through
    # UserFavoriteSerializer, so an empty list is 200 [] instead of 500.
    client, _, ws, _ = world.full_stack()
    resp = client.get(f"/api/workspaces/{ws['slug']}/user-favorite-projects/")
    assert resp.status_code == 200
    assert resp.json() == []


def test_favorites_list_shape(world):
    client, _, ws, project = world.full_stack()
    url = f"/api/workspaces/{ws['slug']}/user-favorite-projects/"
    assert client.post(url, json={"project": str(project["id"])}).status_code == 204
    resp = client.get(url)
    assert resp.status_code == 200
    body = resp.json()
    assert len(body) == 1
    fav = body[0]
    assert list(fav.keys()) == FAVORITE_KEYS
    assert fav["entity_type"] == "project"
    assert fav["entity_identifier"] == str(project["id"])
    assert fav["project_id"] == str(project["id"])
    assert fav["workspace_id"] == str(ws["id"])
    assert fav["name"] is None
    assert fav["is_folder"] is False
    assert fav["parent"] is None
    assert fav["sequence"] == 65535.0
    assert list(fav["entity_data"].keys()) == ["id", "name", "logo_props"]
    assert fav["entity_data"]["id"] == str(project["id"])
    assert fav["entity_data"]["name"] == project["name"]


def test_favorites_list_only_callers_rows_newest_first(world, db):
    client, user, ws, project = world.full_stack()
    url = f"/api/workspaces/{ws['slug']}/user-favorite-projects/"
    assert client.post(url, json={"project": str(project["id"])}).status_code == 204
    # A second live row of the caller's (a folder, older) and a deleted
    # row: the list keeps every live entity type, drops the deleted one.
    with db.cursor() as cur:
        cur.execute(
            "INSERT INTO user_favorites (id, workspace_id, project_id, user_id, entity_type,"
            " entity_identifier, name, is_folder, sequence, parent_id, created_at, updated_at,"
            " deleted_at) VALUES (gen_random_uuid(), %s, NULL, %s, 'folder', NULL, 'F', true,"
            " 1, NULL, now() - interval '1 day', now(), NULL),"
            " (gen_random_uuid(), %s, NULL, %s, 'folder', NULL, 'gone', true, 2, NULL,"
            " now(), now(), now())",
            (str(ws["id"]), str(user["id"]), str(ws["id"]), str(user["id"])))
    db.commit()
    body = client.get(url).json()
    assert [(f["entity_type"], f["name"]) for f in body] == [("project", None), ("folder", "F")]
    assert body[1]["entity_data"] is None


def test_favorites_create_and_destroy(world, db):
    client, _, ws, project = world.full_stack()
    resp = client.post(f"/api/workspaces/{ws['slug']}/user-favorite-projects/",
                       json={"project": str(project["id"])})
    assert resp.status_code == 204
    with db.cursor(row_factory=dict_row) as cur:
        cur.execute(
            "SELECT COUNT(*) AS n FROM user_favorites WHERE project_id=%s",
            (str(project["id"]),))
        assert cur.fetchone()["n"] == 1
    resp = client.delete(
        f"/api/workspaces/{ws['slug']}/user-favorite-projects/{project['id']}/")
    assert resp.status_code == 204
    with db.cursor(row_factory=dict_row) as cur:
        cur.execute(
            "SELECT COUNT(*) AS n FROM user_favorites WHERE project_id=%s",
            (str(project["id"]),))
        assert cur.fetchone()["n"] == 0


def test_member_preference_get_and_patch(world):
    client, user, ws, project = world.full_stack()
    url = (f"/api/workspaces/{ws['slug']}/projects/{project['id']}/"
           f"preferences/member/{user['id']}/")
    resp = client.patch(url, json={"theme": "dark"})
    assert resp.status_code == 200
    assert_keys(resp.json(), ["preferences"], "preference-patch")
    resp = client.get(url)
    assert resp.status_code == 200
    assert_keys(resp.json(), ["preferences", "project_id", "member_id", "workspace_id"],
                "preference-get")

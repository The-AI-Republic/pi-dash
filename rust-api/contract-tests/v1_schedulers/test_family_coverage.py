"""I-12 scheduler family coverage for the v1 surface.

Pins the full role-by-role permission matrix (including workspace-admin
bypass variants, inactive memberships and guest read scope), archived
project behaviour, workspace list visibility across readable/unreadable/
archived projects, validation differences from web, real-transaction
concurrency guards and query-count/timing probes for the read endpoints.
"""

import threading
import time

import psycopg
import pytest
from psycopg.rows import dict_row

from _harness import db, dbstats, http

DTSTART = "2026-10-01T00:00:00+00:00"
NEXT_RUN_AT = "2026-10-20T00:00:00+00:00"
PROMPT = "Scan the project for stalled issues."

BINDING_KEYS = [
    "id", "scheduler", "scheduler_slug", "scheduler_name", "project",
    "workspace", "dtstart", "tzid", "rrule", "rdates", "exdates",
    "extra_context", "enabled", "outcome_mode", "pod", "pod_name",
    "next_run_at", "last_run", "last_run_status", "last_run_started_at",
    "last_run_ended_at", "last_error", "created_at", "updated_at",
]
SCHEDULER_KEYS = [
    "id", "workspace", "slug", "name", "description", "prompt", "color",
    "source", "is_builtin", "is_enabled", "bindings", "created_at", "updated_at",
]
BINDING_WRITABLE = [
    "extra_context", "enabled", "dtstart", "rrule", "tzid", "rdates",
    "exdates", "outcome_mode", "pod",
]
DEFINITION_WRITABLE = ["prompt", "name", "description", "color", "is_enabled"]

CLASS_DENIED = {"detail": "You do not have permission to perform this action."}
ROLE_DENIED = {"error": "You don't have the required permissions."}
UNAUTHENTICATED = {"detail": "Authentication credentials were not provided."}
INVALID_TOKEN = {"detail": "Given API token is not valid"}
NOT_FOUND_BINDING = {"detail": "No SchedulerBinding matches the given query."}
NOT_FOUND_SCHEDULER = {"detail": "No Scheduler matches the given query."}
NOT_AN_OBJECT = {"error": "The request body must be a JSON object"}
ARCHIVED_AT = "2026-11-13T18:57:37Z"


def _scheduler(
    conn, workspace_id, tag, *, name, slug=None, is_enabled=True, created_by_id
):
    row = db.insert_row(
        conn,
        "schedulers",
        {
            "workspace_id": workspace_id,
            "slug": slug or name.lower().replace(" ", "-") + "-" + tag,
            "name": name,
            "description": "Coverage scheduler.",
            "prompt": PROMPT,
            "source": "builtin",
            "is_enabled": is_enabled,
            "color": "#3b82f6",
            "created_by_id": created_by_id,
        },
    )
    return {**row, "id": str(row["id"])}


def _binding(
    conn, *, workspace_id, project_id, scheduler_id, actor_id, **overrides
):
    values = {
        "workspace_id": workspace_id,
        "project_id": project_id,
        "scheduler_id": scheduler_id,
        "dtstart": DTSTART,
        "tzid": "UTC",
        "rrule": "FREQ=HOURLY",
        "rdates": [],
        "exdates": [],
        "extra_context": "",
        "enabled": True,
        "outcome_mode": "create_issue",
        "next_run_at": NEXT_RUN_AT,
        "last_error": "",
        "actor_id": actor_id,
    }
    values.update(overrides)
    row = db.insert_row(conn, "scheduler_bindings", values)
    return {**row, "id": str(row["id"])}


@pytest.fixture
def fam(conn):
    tag = db.new_tag()
    roles = (
        "owner", "padmin", "member", "guest", "wsmember", "wsguest",
        "wsadmin_guest", "wsadmin_member", "wsadmin_none", "inactive",
        "outsider",
    )
    users = {
        role: db.create_user(conn, tag + role, first_name=f"Ct{role}")
        for role in roles
    }
    ws = db.create_workspace(conn, tag + "a", users["owner"]["id"])
    ws_b = db.create_workspace(conn, tag + "b", users["outsider"]["id"])
    for role, ws_role in (
        ("owner", db.ADMIN),
        ("padmin", db.MEMBER),
        ("member", db.MEMBER),
        ("guest", db.MEMBER),
        ("wsmember", db.MEMBER),
        ("wsguest", db.GUEST),
        ("wsadmin_guest", db.ADMIN),
        ("wsadmin_member", db.ADMIN),
        ("wsadmin_none", db.ADMIN),
        ("inactive", db.MEMBER),
    ):
        db.add_workspace_member(conn, ws["id"], users[role]["id"], ws_role)
    db.add_workspace_member(conn, ws_b["id"], users["outsider"]["id"], db.ADMIN)

    p1 = db.create_project(
        conn, ws["id"], tag + "1", name=f"N1 {tag}",
        identifier=f"PA{tag[:6]}".upper(), created_by_id=users["owner"]["id"],
    )
    p2 = db.create_project(
        conn, ws["id"], tag + "2", name=f"N2 {tag}",
        identifier=f"PB{tag[:6]}".upper(), created_by_id=users["owner"]["id"],
    )
    p3 = db.create_project(
        conn, ws["id"], tag + "3", name=f"N3 {tag}",
        identifier=f"PC{tag[:6]}".upper(), created_by_id=users["owner"]["id"],
    )
    p4 = db.create_project(
        conn, ws["id"], tag + "4", name=f"N4 {tag}",
        identifier=f"PD{tag[:6]}".upper(), created_by_id=users["owner"]["id"],
    )
    for role, project_id, project_role in (
        ("owner", p1["id"], db.ADMIN),
        ("padmin", p1["id"], db.ADMIN),
        ("member", p1["id"], db.MEMBER),
        ("guest", p1["id"], db.GUEST),
        ("wsadmin_guest", p1["id"], db.GUEST),
        ("wsadmin_member", p1["id"], db.MEMBER),
        ("inactive", p1["id"], db.ADMIN),
        ("member", p2["id"], db.MEMBER),
        ("padmin", p3["id"], db.ADMIN),
        ("member", p4["id"], db.MEMBER),
        ("padmin", p4["id"], db.ADMIN),
    ):
        db.add_project_member(
            conn, ws["id"], project_id, users[role]["id"], project_role
        )
    db.execute(
        db.get_database_url(),
        "UPDATE projects SET archived_at=%s WHERE id=%s",
        ("2026-11-13T18:57:37+00:00", p4["id"]),
    )
    db.execute(
        db.get_database_url(),
        "UPDATE workspace_members SET is_active=false WHERE member_id=%s",
        (users["inactive"]["id"],),
    )
    db.execute(
        db.get_database_url(),
        "UPDATE project_members SET is_active=false WHERE member_id=%s",
        (users["inactive"]["id"],),
    )

    owner_id = users["owner"]["id"]
    sched = {
        key: _scheduler(
            conn, ws["id"], tag, name=f"{letter} Sched {tag}",
            slug=f"{key}-{tag}", created_by_id=owner_id,
        )
        for key, letter in (("a", "A"), ("b", "B"), ("c", "C"), ("d", "D"), ("e", "E"))
    }
    bindings = {
        "a": _binding(
            conn, workspace_id=ws["id"], project_id=p1["id"],
            scheduler_id=sched["a"]["id"], actor_id=owner_id,
        ),
        "b": _binding(
            conn, workspace_id=ws["id"], project_id=p2["id"],
            scheduler_id=sched["b"]["id"], actor_id=owner_id,
        ),
        "c": _binding(
            conn, workspace_id=ws["id"], project_id=p3["id"],
            scheduler_id=sched["c"]["id"], actor_id=owner_id,
        ),
        "d": _binding(
            conn, workspace_id=ws["id"], project_id=p4["id"],
            scheduler_id=sched["d"]["id"], actor_id=owner_id,
        ),
    }
    keys = {
        role: db.create_api_token(conn, user["id"], tag + "k" + role)["token"]
        for role, user in users.items()
    }
    keys["anon"] = None
    keys["bad"] = "ct-bogus-token"
    return {
        "tag": tag,
        "users": users,
        "ws": ws,
        "ws_b": ws_b,
        "projects": {"p1": p1, "p2": p2, "p3": p3, "p4": p4},
        "sched": sched,
        "bindings": bindings,
        "keys": keys,
    }


def send(method, key, path, *, json=None, headers=None, content=None):
    with http.client(key) as c:
        return c.request(method, path, json=json, headers=headers, content=content)


def ws_list_url(f):
    return f"/api/v1/workspaces/{f['ws']['slug']}/schedulers/"


def project_list_url(f, project):
    return (
        f"/api/v1/workspaces/{f['ws']['slug']}/projects/{project['id']}"
        f"/schedulers/"
    )


def detail_url(f, scheduler, project=None):
    project = project or f["projects"]["p1"]
    return (
        f"/api/v1/workspaces/{f['ws']['slug']}/projects/{project['id']}"
        f"/schedulers/{scheduler['id']}/"
    )


def binding_url(f, scheduler, project=None):
    project = project or f["projects"]["p1"]
    return detail_url(f, scheduler, project) + "binding/"


def run_now_url(f, scheduler, project=None):
    project = project or f["projects"]["p1"]
    return detail_url(f, scheduler, project) + "run-now/"


def runs_url(f, scheduler, project=None):
    project = project or f["projects"]["p1"]
    return detail_url(f, scheduler, project) + "runs/"


def definition_url(f, scheduler):
    return (
        f"/api/v1/workspaces/{f['ws']['slug']}/schedulers/{scheduler['id']}/"
    )


def _fresh_scheduler(conn, f, suffix, *, is_enabled=True, created_by_id=None):
    return _scheduler(
        conn,
        f["ws"]["id"], f["tag"],
        name=f"Fresh {suffix} {f['tag']}",
        slug=f"fresh-{suffix}-{f['tag']}",
        is_enabled=is_enabled,
        created_by_id=created_by_id or f["users"]["owner"]["id"],
    )


def _fresh_binding(conn, f, scheduler, project=None):
    return _binding(
        conn,
        workspace_id=f["ws"]["id"],
        project_id=(project or f["projects"]["p1"])["id"],
        scheduler_id=scheduler["id"],
        actor_id=f["users"]["owner"]["id"],
    )


def _install_payload(scheduler):
    return {
        "scheduler": scheduler["id"],
        "dtstart": DTSTART,
        "tzid": "UTC",
        "rrule": "FREQ=HOURLY",
    }


# ---------------------------------------------------------------------------
# Permission matrix
# ---------------------------------------------------------------------------


def test_v1_permission_matrix_all_actions(fam, conn):
    f = fam
    keys = f["keys"]

    workspace_read_ok = {
        "owner": 200, "padmin": 200, "member": 200, "guest": 200,
        "wsmember": 200, "wsguest": 200, "wsadmin_guest": 200,
        "wsadmin_member": 200, "wsadmin_none": 200,
        "inactive": 403, "outsider": 403,
    }
    project_read_ok = {
        "owner": 200, "padmin": 200, "member": 200, "guest": 200,
        "wsadmin_guest": 200, "wsadmin_member": 200,
        "wsmember": 403, "wsguest": 403, "wsadmin_none": 403,
        "inactive": 403, "outsider": 403,
    }
    for action, path, matrix in (
        ("scheduler.list (workspace)", ws_list_url(f), workspace_read_ok),
        ("scheduler.list (project)", project_list_url(f, f["projects"]["p1"]), project_read_ok),
        ("scheduler.get", detail_url(f, f["sched"]["a"]), project_read_ok),
        ("scheduler.runs", runs_url(f, f["sched"]["a"]), project_read_ok),
    ):
        for role, expected in matrix.items():
            r = send("GET", keys[role], path)
            assert r.status_code == expected, (action, role, r.text)
            if expected == 403:
                assert r.json() == CLASS_DENIED, (action, role)
        anon = send("GET", keys["anon"], path)
        assert (anon.status_code, anon.json()) == (401, UNAUTHENTICATED), action
        bad = send("GET", keys["bad"], path)
        assert (bad.status_code, bad.json()) == (403, INVALID_TOKEN), action

    # Definition writes: workspace-admin only on the workspace gate.
    write_matrix = {
        "owner": True, "wsadmin_guest": True, "wsadmin_member": True,
        "wsadmin_none": True,
        "padmin": "role", "member": "role", "guest": "role",
        "wsmember": "role",
        "wsguest": "class", "inactive": "class", "outsider": "class",
    }
    for role, expected in write_matrix.items():
        r = send(
            "POST", keys[role], ws_list_url(f),
            json={"slug": f"new-{role.replace('_', '-')}-{f['tag']}", "name": "N", "prompt": "x"},
        )
        if expected is True:
            assert r.status_code == 201, ("scheduler.create", role, r.text)
        else:
            want = ROLE_DENIED if expected == "role" else CLASS_DENIED
            assert (r.status_code, r.json()) == (403, want), (
                "scheduler.create", role, r.text,
            )
    anon = send("POST", keys["anon"], ws_list_url(f), json={})
    assert (anon.status_code, anon.json()) == (401, UNAUTHENTICATED)

    for role, expected in write_matrix.items():
        r = send(
            "PATCH", keys[role], definition_url(f, f["sched"]["a"]),
            json={"prompt": f"patched {role}"},
        )
        if expected is True:
            # `a` was deleted by a previous loop? No — delete loop is next.
            assert r.status_code == 200, ("scheduler.patch", role, r.text)
        else:
            want = ROLE_DENIED if expected == "role" else CLASS_DENIED
            assert (r.status_code, r.json()) == (403, want), (
                "scheduler.patch", role, r.text,
            )
    anon = send("PATCH", keys["anon"], definition_url(f, f["sched"]["a"]), json={})
    assert (anon.status_code, anon.json()) == (401, UNAUTHENTICATED)

    for role, expected in write_matrix.items():
        target = _fresh_scheduler(conn, f, f"del-{role}", created_by_id=f["users"]["owner"]["id"])
        r = send("DELETE", keys[role], definition_url(f, target))
        if expected is True:
            assert r.status_code == 204, ("scheduler.delete", role, r.text)
        else:
            want = ROLE_DENIED if expected == "role" else CLASS_DENIED
            assert (r.status_code, r.json()) == (403, want), (
                "scheduler.delete", role, r.text,
            )
    anon = send("DELETE", keys["anon"], definition_url(f, _fresh_scheduler(conn, f, "del-anon")))
    assert (anon.status_code, anon.json()) == (401, UNAUTHENTICATED)

    # Binding writes: project class gate (Admin/Member) then the workspace-
    # admin decorator bypass (workspace admin + project Member, not Guest).
    project_write_matrix = {
        "owner": True, "padmin": True, "wsadmin_member": True,
        "member": "role",
        "guest": "class", "wsmember": "class", "wsadmin_guest": "class",
        "wsadmin_none": "class", "wsguest": "class",
        "inactive": "class", "outsider": "class",
    }
    for role, expected in project_write_matrix.items():
        r = send(
            "PATCH", keys[role], binding_url(f, f["sched"]["a"]),
            json={"extra_context": f"ct-{role}"},
        )
        if expected is True:
            assert r.status_code == 200, ("scheduler_binding.patch", role, r.text)
        else:
            want = ROLE_DENIED if expected == "role" else CLASS_DENIED
            assert (r.status_code, r.json()) == (403, want), (
                "scheduler_binding.patch", role, r.text,
            )
    anon = send("PATCH", keys["anon"], binding_url(f, f["sched"]["a"]), json={})
    assert (anon.status_code, anon.json()) == (401, UNAUTHENTICATED)

    for role, expected in project_write_matrix.items():
        target = _fresh_scheduler(conn, f, f"inst-{role}")
        r = send(
            "POST", keys[role], project_list_url(f, f["projects"]["p1"]),
            json=_install_payload(target),
        )
        if expected is True:
            assert r.status_code == 201, ("scheduler_binding.install", role, r.text)
        else:
            want = ROLE_DENIED if expected == "role" else CLASS_DENIED
            assert (r.status_code, r.json()) == (403, want), (
                "scheduler_binding.install", role, r.text,
            )
    anon = send(
        "POST", keys["anon"], project_list_url(f, f["projects"]["p1"]),
        json=_install_payload(_fresh_scheduler(conn, f, "inst-anon")),
    )
    assert (anon.status_code, anon.json()) == (401, UNAUTHENTICATED)

    for role, expected in project_write_matrix.items():
        target_sched = _fresh_scheduler(conn, f, f"uninst-{role}")
        target_bind = _fresh_binding(conn, f, target_sched)
        r = send("DELETE", keys[role], binding_url(f, target_sched))
        if expected is True:
            assert r.status_code == 204, (
                "scheduler_binding.uninstall", role, r.text,
            )
            assert db.fetch_one(
                conn, "SELECT deleted_at FROM scheduler_bindings WHERE id=%s",
                (target_bind["id"],),
            )["deleted_at"] is not None
        else:
            want = ROLE_DENIED if expected == "role" else CLASS_DENIED
            assert (r.status_code, r.json()) == (403, want), (
                "scheduler_binding.uninstall", role, r.text,
            )
    anon = send("DELETE", keys["anon"], binding_url(f, _fresh_scheduler(conn, f, "uninst-anon")))
    assert (anon.status_code, anon.json()) == (401, UNAUTHENTICATED)

    for role, expected in project_write_matrix.items():
        target_sched = _fresh_scheduler(conn, f, f"run-{role}")
        _fresh_binding(conn, f, target_sched)
        r = send("POST", keys[role], run_now_url(f, target_sched))
        if expected is True:
            assert r.status_code == 200, ("scheduler.run_now", role, r.text)
        else:
            want = ROLE_DENIED if expected == "role" else CLASS_DENIED
            assert (r.status_code, r.json()) == (403, want), (
                "scheduler.run_now", role, r.text,
            )
    anon = send(
        "POST", keys["anon"], run_now_url(f, _fresh_scheduler(conn, f, "run-anon"))
    )
    assert (anon.status_code, anon.json()) == (401, UNAUTHENTICATED)


def test_v1_no_creator_exception(fam, conn):
    f = fam
    # The member created the scheduler definition; no creator bypass exists
    # on any scheduler route (reads stay open to project members only).
    created = _scheduler(
        conn, f["ws"]["id"], f["tag"], name=f"Creator {f['tag']}",
        slug=f"creator-{f['tag']}", created_by_id=f["users"]["member"]["id"],
    )
    _binding(
        conn, workspace_id=f["ws"]["id"], project_id=f["projects"]["p1"]["id"],
        scheduler_id=created["id"], actor_id=f["users"]["member"]["id"],
    )
    key = f["keys"]["member"]
    for method, path, payload in (
        ("PATCH", definition_url(f, created), {"prompt": "x"}),
        ("DELETE", definition_url(f, created), None),
        ("PATCH", binding_url(f, created), {"extra_context": "x"}),
        ("DELETE", binding_url(f, created), None),
        ("POST", run_now_url(f, created), None),
    ):
        r = send(method, key, path, json=payload)
        assert (r.status_code, r.json()) == (403, ROLE_DENIED), (method, path)
    assert send("GET", key, detail_url(f, created)).status_code == 200


def test_v1_guest_read_scope_ignores_project_setting(fam, conn):
    f = fam
    db.execute(
        db.get_database_url(),
        "UPDATE projects SET guest_view_all_features=false WHERE id=%s",
        (f["projects"]["p1"]["id"],),
    )
    key = f["keys"]["guest"]
    for path in (
        ws_list_url(f), project_list_url(f, f["projects"]["p1"]),
        detail_url(f, f["sched"]["a"]), runs_url(f, f["sched"]["a"]),
    ):
        assert send("GET", key, path).status_code == 200, path
    # Guest (ws Member, project Guest) cannot run-now or patch the binding.
    for method, path, payload in (
        ("POST", run_now_url(f, f["sched"]["a"]), None),
        ("PATCH", binding_url(f, f["sched"]["a"]), {"enabled": False}),
    ):
        r = send(method, key, path, json=payload)
        assert (r.status_code, r.json()) == (403, CLASS_DENIED), (method, path)
    db.execute(
        db.get_database_url(),
        "UPDATE projects SET guest_view_all_features=true WHERE id=%s",
        (f["projects"]["p1"]["id"],),
    )
    assert send("GET", key, project_list_url(f, f["projects"]["p1"])).status_code == 200


# ---------------------------------------------------------------------------
# Archived project behaviour
# ---------------------------------------------------------------------------


def test_v1_archived_project_reads_and_run_now(fam, conn):
    f = fam
    f["_conn"] = conn
    p4 = f["projects"]["p4"]
    member_key = f["keys"]["member"]
    padmin_key = f["keys"]["padmin"]
    identifier = p4["identifier"]

    # Workspace list hides the archived binding but keeps the definition.
    listing = send("GET", member_key, ws_list_url(f))
    assert listing.status_code == 200
    rows = {row["id"]: row for row in listing.json()["results"]}
    assert rows[f["sched"]["d"]["id"]]["bindings"] == []
    assert [b["id"] for b in rows[f["sched"]["a"]["id"]]["bindings"]] == [
        f["bindings"]["a"]["id"]
    ]

    # Project list/detail/runs do NOT filter archived projects.
    project_rows = send("GET", member_key, project_list_url(f, p4)).json()["results"]
    assert [row["id"] for row in project_rows] == [f["sched"]["d"]["id"]]
    assert [b["id"] for b in project_rows[0]["bindings"]] == [
        f["bindings"]["d"]["id"]
    ]
    detail = send("GET", member_key, detail_url(f, f["sched"]["d"], p4))
    assert detail.status_code == 200
    assert [b["id"] for b in detail.json()["bindings"]] == [
        f["bindings"]["d"]["id"]
    ]
    assert send("GET", member_key, runs_url(f, f["sched"]["d"], p4)).status_code == 200

    # Run-now on an archived project answers the exact 409 body.
    run = send("POST", padmin_key, run_now_url(f, f["sched"]["d"], p4))
    assert run.status_code == 409, run.text
    assert run.json() == {
        "error": (
            f"Project {identifier} is archived (since {ARCHIVED_AT}). "
            "Unarchive it to read or change its work items."
        ),
        "code": "project_archived",
        "project": identifier,
        "project_identifier": identifier,
        "archived_at": ARCHIVED_AT,
    }

    # Auth and the permission gate run before the archived check.
    anon = send("POST", f["keys"]["anon"], run_now_url(f, f["sched"]["d"], p4))
    assert (anon.status_code, anon.json()) == (401, UNAUTHENTICATED)
    outsider = send("POST", f["keys"]["outsider"], run_now_url(f, f["sched"]["d"], p4))
    assert (outsider.status_code, outsider.json()) == (403, CLASS_DENIED)
    # Project Member passes the class gate, then the admin decorator denies
    # before the archived check.
    member = send("POST", member_key, run_now_url(f, f["sched"]["d"], p4))
    assert (member.status_code, member.json()) == (403, ROLE_DENIED)

    # Other writes still work on an archived project.
    patched = send(
        "PATCH", padmin_key, binding_url(f, f["sched"]["d"], p4),
        json={"enabled": False},
    )
    assert patched.status_code == 200, patched.text
    conn = fam["_conn"]
    fresh = _scheduler(
        conn, f["ws"]["id"], f["tag"],
        name=f"Arch Install {f['tag']}", slug=f"arch-install-{f['tag']}",
        created_by_id=f["users"]["owner"]["id"],
    )
    installed = send(
        "POST", padmin_key, project_list_url(f, p4),
        json=_install_payload(fresh),
    )
    assert installed.status_code == 201, installed.text
    uninstalled = send("DELETE", padmin_key, binding_url(f, f["sched"]["d"], p4))
    assert uninstalled.status_code == 204
    owner_patch = send(
        "PATCH", f["keys"]["owner"], definition_url(f, f["sched"]["d"]),
        json={"prompt": "archived definition edit"},
    )
    assert owner_patch.status_code == 200, owner_patch.text


# ---------------------------------------------------------------------------
# Workspace list visibility, ordering and pagination
# ---------------------------------------------------------------------------


def test_v1_workspace_list_visibility_and_pagination(fam, conn):
    f = fam
    key = f["keys"]["member"]

    listing = send("GET", key, ws_list_url(f))
    assert listing.status_code == 200
    body = listing.json()
    rows = body["results"]
    names = [row["name"] for row in rows]
    assert names == sorted(names)
    by_id = {row["id"]: row for row in rows}
    # A (P1) and B (P2) are readable; C (P3) is not a member; D (P4) is
    # archived; E is uninstalled. Only readable bindings are rendered.
    assert [b["id"] for b in by_id[f["sched"]["a"]["id"]]["bindings"]] == [
        f["bindings"]["a"]["id"]
    ]
    assert [b["id"] for b in by_id[f["sched"]["b"]["id"]]["bindings"]] == [
        f["bindings"]["b"]["id"]
    ]
    assert by_id[f["sched"]["c"]["id"]]["bindings"] == []
    assert by_id[f["sched"]["d"]["id"]]["bindings"] == []
    assert by_id[f["sched"]["e"]["id"]]["bindings"] == []

    # One ordered, limited list spanning two readable projects (P1/P2),
    # excluding the unreadable third project and the archived fourth.
    page1 = send("GET", key, ws_list_url(f) + "?per_page=2")
    p1_body = page1.json()
    assert page1.status_code == 200
    assert [row["id"] for row in p1_body["results"]] == [
        f["sched"]["a"]["id"], f["sched"]["b"]["id"],
    ]
    assert [row["bindings"][0]["project"] for row in p1_body["results"]] == [
        f["projects"]["p1"]["id"], f["projects"]["p2"]["id"],
    ]
    assert p1_body["total_count"] == len(rows)
    assert p1_body["count"] == 2
    assert p1_body["next_page_results"] is True
    cursor = p1_body["next_cursor"]
    assert cursor
    page2 = send("GET", key, ws_list_url(f) + f"?per_page=2&cursor={cursor}")
    p2_body = page2.json()
    assert page2.status_code == 200
    assert [row["id"] for row in p2_body["results"]] == [
        f["sched"]["c"]["id"], f["sched"]["d"]["id"],
    ]
    assert all(row["bindings"] == [] for row in p2_body["results"])
    cursor2 = p2_body["next_cursor"]
    assert cursor2
    page3 = send("GET", key, ws_list_url(f) + f"?per_page=2&cursor={cursor2}")
    assert [row["id"] for row in page3.json()["results"]] == [f["sched"]["e"]["id"]]

    # Per-page ceiling: 1000 is accepted, anything above is a 400 detail.
    at_max = send("GET", key, ws_list_url(f) + "?per_page=1000")
    assert at_max.status_code == 200
    assert len(at_max.json()["results"]) == len(rows)
    over = send("GET", key, ws_list_url(f) + "?per_page=5000")
    assert over.status_code == 400
    assert over.json() == {
        "detail": "Invalid per_page value. Cannot exceed 1000."
    }

    # A workspace member with no project memberships sees definitions only.
    bare = send("GET", f["keys"]["wsmember"], ws_list_url(f)).json()["results"]
    assert all(row["bindings"] == [] for row in bare)
    assert {row["id"] for row in bare} >= {f["sched"]["a"]["id"]}

    # Project list: ordered, limited, binding references echoed to the
    # project in the URL. The name starts with a digit so it sorts before
    # "A Sched ..." under every database collation.
    owner_key = f["keys"]["owner"]
    second = _scheduler(
        conn, f["ws"]["id"], f["tag"],
        name=f"0 Second {f['tag']}", slug=f"second-{f['tag']}",
        created_by_id=f["users"]["owner"]["id"],
    )
    installed = send(
        "POST", owner_key, project_list_url(f, f["projects"]["p1"]),
        json=_install_payload(second),
    )
    assert installed.status_code == 201, installed.text
    listing = send("GET", key, project_list_url(f, f["projects"]["p1"]))
    assert listing.status_code == 200
    project_rows = listing.json()["results"]
    assert [row["id"] for row in project_rows] == [
        second["id"], f["sched"]["a"]["id"],
    ]
    for row in project_rows:
        for binding in row["bindings"]:
            assert binding["project"] == f["projects"]["p1"]["id"]
    limited = send(
        "GET", key, project_list_url(f, f["projects"]["p1"]) + "?per_page=1"
    )
    limited_body = limited.json()
    assert [row["id"] for row in limited_body["results"]] == [second["id"]]
    assert limited_body["total_count"] == 2
    assert limited_body["next_page_results"] is True
    next_page = send(
        "GET", key,
        project_list_url(f, f["projects"]["p1"])
        + f"?per_page=1&cursor={limited_body['next_cursor']}",
    ).json()
    assert [row["id"] for row in next_page["results"]] == [f["sched"]["a"]["id"]]
    # Project-list per-page ceiling is the same 1000.
    clamped_project = send(
        "GET", key, project_list_url(f, f["projects"]["p1"]) + "?per_page=1000"
    )
    assert clamped_project.status_code == 200
    assert len(clamped_project.json()["results"]) == 2
    over_project = send(
        "GET", key, project_list_url(f, f["projects"]["p1"]) + "?per_page=5000"
    )
    assert over_project.status_code == 400
    assert over_project.json() == {
        "detail": "Invalid per_page value. Cannot exceed 1000."
    }


# ---------------------------------------------------------------------------
# Validation and wire differences from web
# ---------------------------------------------------------------------------


def test_v1_validation_differences_from_web(fam, conn):
    f = fam
    key = f["keys"]["owner"]
    binding_path = binding_url(f, f["sched"]["a"])
    definition_path = definition_url(f, f["sched"]["a"])

    # Empty / token-only PATCH bodies are rejected, not no-ops.
    for payload in ({}, {"expected_updated_at": "*"}):
        r = send("PATCH", key, binding_path, json=payload)
        assert r.status_code == 400, payload
        assert r.json() == {
            "error": "No fields to update",
            "writable_fields": BINDING_WRITABLE,
        }, payload
    for payload in ({}, {"expected_updated_at": "*"}):
        r = send("PATCH", key, definition_path, json=payload)
        assert r.status_code == 400, payload
        assert r.json() == {
            "error": "No fields to update",
            "writable_fields": DEFINITION_WRITABLE,
        }, payload

    # Unknown / read-only fields are rejected with the writable list.
    r = send("PATCH", key, binding_path, json={"prompt": "x", "unknown": 1})
    assert r.status_code == 400
    assert r.json() == {
        "error": "Not writable on a scheduler binding: prompt, unknown",
        "writable_fields": BINDING_WRITABLE,
    }
    r = send("PATCH", key, definition_path, json={"slug": "renamed"})
    assert r.status_code == 400
    assert r.json() == {
        "error": "Not writable on a scheduler definition: slug",
        "writable_fields": DEFINITION_WRITABLE,
    }
    r = send(
        "POST", key, project_list_url(f, f["projects"]["p1"]),
        json={**_install_payload(f["sched"]["e"]), "project": f["projects"]["p1"]["id"]},
    )
    assert r.status_code == 400
    assert r.json() == {
        "error": "Not writable on a scheduler install: project",
        "writable_fields": ["scheduler"] + BINDING_WRITABLE,
    }
    # Web accepts these bodies (empty PATCH 200, unknown ignored); v1 400s.
    r = send("PATCH", key, binding_path, json=["extra_context"])
    assert (r.status_code, r.json()) == (400, NOT_AN_OBJECT)
    r = send("PATCH", key, definition_path, json=["prompt"])
    assert (r.status_code, r.json()) == (400, NOT_AN_OBJECT)

    # Duplicate binding unique body and missing binding 404.
    r = send("PATCH", key, binding_url(f, f["sched"]["e"]), json={"enabled": False})
    assert (r.status_code, r.json()) == (404, NOT_FOUND_BINDING)
    r = send("PATCH", key, definition_url(f, f["sched"]["e"]), json={"prompt": "x"})
    # `e` is not installed, but definition PATCH is workspace scoped and
    # succeeds; unknown scheduler id is the 404.
    assert r.status_code == 200, r.text
    missing = "00000000-0000-0000-0000-000000000000"
    r = send(
        "PATCH", key,
        f"/api/v1/workspaces/{f['ws']['slug']}/schedulers/{missing}/",
        json={"prompt": "x"},
    )
    assert (r.status_code, r.json()) == (404, NOT_FOUND_SCHEDULER)


# ---------------------------------------------------------------------------
# Concurrent writes with real transactions
# ---------------------------------------------------------------------------


def _token_for_binding(f, key, scheduler, project=None):
    response = http.get(key, detail_url(f, scheduler, project))
    return response.json()["bindings"][0]["updated_at"]


def _token_for_scheduler(f, key, scheduler, project=None):
    response = http.get(key, detail_url(f, scheduler, project))
    return response.json()["updated_at"]


def _while_row_locked(table, row_id, mutate_sql, mutate_params, request_fn):
    locker = psycopg.connect(db.get_database_url())
    try:
        with locker.cursor() as cur:
            cur.execute(
                f"SELECT id FROM {table} WHERE id = %s FOR UPDATE", (row_id,)
            )
            cur.fetchone()
        result = {}

        def call():
            result["response"] = request_fn()

        thread = threading.Thread(target=call)
        thread.start()
        time.sleep(0.5)
        with locker.cursor() as cur:
            cur.execute(mutate_sql, mutate_params)
        locker.commit()
        thread.join(timeout=20)
        assert not thread.is_alive(), "request did not finish after lock release"
        return result["response"]
    finally:
        locker.close()


def test_v1_binding_patch_lock_precondition(fam, conn):
    f = fam
    key = f["keys"]["owner"]
    scheduler = f["sched"]["a"]
    binding = f["bindings"]["a"]
    token = _token_for_binding(f, key, scheduler)
    r = _while_row_locked(
        "scheduler_bindings",
        binding["id"],
        "UPDATE scheduler_bindings SET extra_context=%s, "
        "updated_at=now() + interval '2 seconds' WHERE id=%s",
        ("locked-value", binding["id"]),
        lambda: send(
            "PATCH", key, binding_url(f, scheduler),
            json={"extra_context": "request-value"},
            headers={"If-Match": token},
        ),
    )
    assert r.status_code == 412, r.text
    body = r.json()
    assert set(body) == {"error", "updated_at"}
    assert body["error"] == "The scheduler binding changed since it was read"
    row = db.fetch_one(
        conn, "SELECT extra_context FROM scheduler_bindings WHERE id=%s",
        (binding["id"],),
    )
    assert row["extra_context"] == "locked-value"


def test_v1_definition_patch_lock_precondition(fam, conn):
    f = fam
    key = f["keys"]["owner"]
    scheduler = f["sched"]["a"]
    token = _token_for_scheduler(f, key, scheduler)
    r = _while_row_locked(
        "schedulers",
        scheduler["id"],
        "UPDATE schedulers SET prompt=%s, "
        "updated_at=now() + interval '2 seconds' WHERE id=%s",
        ("locked-prompt", scheduler["id"]),
        lambda: send(
            "PATCH", key, definition_url(f, scheduler),
            json={"prompt": "request-prompt"},
            headers={"If-Match": token},
        ),
    )
    assert r.status_code == 412, r.text
    body = r.json()
    assert set(body) == {"error", "updated_at"}
    assert body["error"] == "The scheduler changed since it was read"
    row = db.fetch_one(
        conn, "SELECT prompt FROM schedulers WHERE id=%s", (scheduler["id"],)
    )
    assert row["prompt"] == "locked-prompt"


def test_v1_binding_uninstall_lock_precondition(fam, conn):
    f = fam
    key = f["keys"]["owner"]
    scheduler = f["sched"]["a"]
    binding = f["bindings"]["a"]
    token = _token_for_binding(f, key, scheduler)
    r = _while_row_locked(
        "scheduler_bindings",
        binding["id"],
        "UPDATE scheduler_bindings SET extra_context=%s, "
        "updated_at=now() + interval '2 seconds' WHERE id=%s",
        ("locked-uninstall", binding["id"]),
        lambda: send(
            "DELETE", key, binding_url(f, scheduler),
            headers={"If-Match": token},
        ),
    )
    assert r.status_code == 412, r.text
    assert r.json()["error"] == "The scheduler binding changed since it was read"
    row = db.fetch_one(
        conn, "SELECT deleted_at FROM scheduler_bindings WHERE id=%s",
        (binding["id"],),
    )
    assert row["deleted_at"] is None


def test_v1_definition_delete_lock_precondition(fam, conn):
    f = fam
    key = f["keys"]["owner"]
    scheduler = f["sched"]["a"]
    token = _token_for_scheduler(f, key, scheduler)
    r = _while_row_locked(
        "schedulers",
        scheduler["id"],
        "UPDATE schedulers SET prompt=%s, "
        "updated_at=now() + interval '2 seconds' WHERE id=%s",
        ("locked-delete", scheduler["id"]),
        lambda: send(
            "DELETE", key, definition_url(f, scheduler),
            headers={"If-Match": token},
        ),
    )
    assert r.status_code == 412, r.text
    assert r.json()["error"] == "The scheduler changed since it was read"
    row = db.fetch_one(
        conn, "SELECT deleted_at FROM schedulers WHERE id=%s", (scheduler["id"],)
    )
    assert row["deleted_at"] is None


def test_v1_run_now_lock_precondition(fam, conn):
    f = fam
    key = f["keys"]["owner"]
    scheduler = f["sched"]["a"]
    binding = f["bindings"]["a"]
    token = _token_for_binding(f, key, scheduler)
    before = db.fetch_one(
        conn, "SELECT next_run_at FROM scheduler_bindings WHERE id=%s",
        (binding["id"],),
    )
    r = _while_row_locked(
        "scheduler_bindings",
        binding["id"],
        "UPDATE scheduler_bindings SET extra_context=%s, "
        "updated_at=now() + interval '2 seconds' WHERE id=%s",
        ("locked-run-now", binding["id"]),
        lambda: send(
            "POST", key, run_now_url(f, scheduler),
            headers={"If-Match": token},
        ),
    )
    assert r.status_code == 412, r.text
    assert r.json()["error"] == "The scheduler binding changed since it was read"
    after = db.fetch_one(
        conn, "SELECT next_run_at, extra_context FROM scheduler_bindings WHERE id=%s",
        (binding["id"],),
    )
    assert after["next_run_at"] == before["next_run_at"]
    assert after["extra_context"] == "locked-run-now"


def test_v1_concurrent_binding_patches_one_wins(fam, conn):
    f = fam
    key = f["keys"]["owner"]
    scheduler = f["sched"]["a"]
    binding = f["bindings"]["a"]
    token = _token_for_binding(f, key, scheduler)
    barrier = threading.Barrier(3)
    results = {}

    def worker(name, value):
        barrier.wait()
        results[name] = send(
            "PATCH", key, binding_url(f, scheduler),
            json={"extra_context": value, "expected_updated_at": token},
        )

    threads = [
        threading.Thread(target=worker, args=("first", "one")),
        threading.Thread(target=worker, args=("second", "two")),
    ]
    for thread in threads:
        thread.start()
    barrier.wait()
    for thread in threads:
        thread.join(timeout=20)
        assert not thread.is_alive()
    statuses = sorted(r.status_code for r in results.values())
    assert statuses == [200, 412], {
        name: (r.status_code, r.text) for name, r in results.items()
    }
    winner = next(name for name, r in results.items() if r.status_code == 200)
    row = db.fetch_one(
        conn, "SELECT extra_context FROM scheduler_bindings WHERE id=%s",
        (binding["id"],),
    )
    assert row["extra_context"] == ("one" if winner == "first" else "two")


def test_v1_concurrent_definition_patches_one_wins(fam, conn):
    f = fam
    key = f["keys"]["owner"]
    scheduler = f["sched"]["a"]
    token = _token_for_scheduler(f, key, scheduler)
    barrier = threading.Barrier(3)
    results = {}

    def worker(name, prompt):
        barrier.wait()
        results[name] = send(
            "PATCH", key, definition_url(f, scheduler),
            json={"prompt": prompt, "expected_updated_at": token},
        )

    threads = [
        threading.Thread(target=worker, args=("first", "prompt one")),
        threading.Thread(target=worker, args=("second", "prompt two")),
    ]
    for thread in threads:
        thread.start()
    barrier.wait()
    for thread in threads:
        thread.join(timeout=20)
        assert not thread.is_alive()
    statuses = sorted(r.status_code for r in results.values())
    assert statuses == [200, 412], {
        name: (r.status_code, r.text) for name, r in results.items()
    }
    winner = next(name for name, r in results.items() if r.status_code == 200)
    row = db.fetch_one(
        conn, "SELECT prompt FROM schedulers WHERE id=%s", (scheduler["id"],)
    )
    assert row["prompt"] == ("prompt one" if winner == "first" else "prompt two")


# ---------------------------------------------------------------------------
# Query-count and timing probes (reads)
# ---------------------------------------------------------------------------


class _StatsDb:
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


def test_v1_read_query_and_timing_probes(seed, conn):
    stats = _StatsDb(conn)
    if not dbstats.available(stats):
        pytest.skip("pg_stat_statements not available")
    slug = seed["ws_a"]["slug"]
    project_id = seed["project"]["id"]
    scheduler_id = seed["scheduler"]["id"]
    reads = {
        "workspace_list": (
            seed["keys"]["ws"],
            f"/api/v1/workspaces/{slug}/schedulers/",
        ),
        "project_list": (
            seed["keys"]["pl"],
            f"/api/v1/workspaces/{slug}/projects/{project_id}/schedulers/",
        ),
        "project_detail": (
            seed["keys"]["dt"],
            f"/api/v1/workspaces/{slug}/projects/{project_id}/schedulers/{scheduler_id}/",
        ),
        "runs": (
            seed["keys"]["rn"],
            f"/api/v1/workspaces/{slug}/projects/{project_id}/schedulers/{scheduler_id}/runs/",
        ),
    }
    for name, (key, path) in reads.items():
        counts, times = [], []
        for _ in range(5):
            before = dbstats.snapshot(stats)
            start = time.perf_counter()

            def call():
                with http.client(key) as client:
                    return client.get(path)

            response = call()
            elapsed_ms = (time.perf_counter() - start) * 1000.0
            assert response.status_code == 200, (name, response.text)
            counts.append(sum(dbstats.delta(stats, before).values()))
            times.append(elapsed_ms)
        counts.sort()
        times.sort()
        median_q = counts[len(counts) // 2]
        median_ms = times[len(times) // 2]
        print(
            f"PILOT_MEASURE v1_{name} queries={median_q} "
            f"median_ms={median_ms:.1f} samples=5"
        )
        assert median_q <= 300, (name, median_q)
        assert median_ms <= 5000.0, (name, median_ms)

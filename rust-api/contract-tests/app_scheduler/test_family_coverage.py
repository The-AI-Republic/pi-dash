"""I-12 scheduler family coverage: pin today's web behaviour before the
family moves onto shared operations.

Covers every in-scope web action of the Scheduler family: scheduler
create/patch/delete/get/list, scheduler_binding install/list/patch/uninstall
and scheduler runs. Pins the role-by-role permission matrix (including the
workspace-admin project bypass, the missing creator exception, inactive
memberships and archived projects), guest read scope, validation rules and
the ported-bug rows cited by the scheduler handlers, plus query-count and
timing probes for the read endpoints.

The query probes print ``PILOT_MEASURE`` lines and assert only generous
ceilings so they stay green when the operation removes statements.
"""

import time

import pytest
from psycopg.rows import dict_row

from _harness import dbstats, seed, sessions
from _harness.seed import ADMIN, GUEST, MEMBER

from . import seed_scheduler as seed_s
from .test_project_binding_detail import bind_detail
from .test_project_bindings import BINDING_KEYS, bind_list
from .test_workspace_scheduler_detail import sched_detail
from .test_workspace_schedulers import SCHEDULER_KEYS, sched_list

DENIED = {"error": "You don't have the required permissions."}
ANON = {"detail": "Authentication credentials were not provided."}
NOT_FOUND_BINDING = {"detail": "No SchedulerBinding matches the given query."}
NOT_FOUND_SCHEDULER = {"detail": "No Scheduler matches the given query."}
SERVER_ERROR = {"error": "Something went wrong please try again later"}
INVALID_PAYLOAD = {"error": "The payload is not valid"}
VALID_DETAIL = {"error": "Please provide valid detail"}


def bind_runs(org, bid):
    return f"{bind_list(org)}{bid}/runs/"


def _scheduler(org, slug, name="S", *, is_enabled=True, created_by_id=None):
    created = seed_s.create_scheduler(
        org.conn,
        workspace_id=org.workspace["id"],
        slug=slug,
        name=name,
        is_enabled=is_enabled,
        created_by_id=created_by_id or org.admin["id"],
    )
    return {"id": created["id"], "slug": slug, "name": name}


def _binding(org, scheduler_id, project_id=None, *, enabled=True):
    created = seed_s.create_binding(
        org.conn,
        workspace_id=org.workspace["id"],
        project_id=project_id or org.project["id"],
        scheduler_id=scheduler_id,
        dtstart=seed_s.hours_ago(1),
        enabled=enabled,
    )
    return {"id": created["id"]}


def _install_payload(org, scheduler_id, **extra):
    payload = {
        "scheduler": scheduler_id,
        "project": org.project["id"],
        "dtstart": seed_s.hours_ago(1),
        "tzid": "UTC",
        "rrule": "FREQ=HOURLY",
    }
    payload.update(extra)
    return payload


def _add_actor(org, key, *, ws_role=None, project_role=None):
    user = seed.create_user(
        org.conn,
        email=f"{key}-{org.tag}@ct.example.com",
        username=f"{key}-{org.tag}",
        password_field=sessions.make_password_hash(f"pw-{org.tag}"),
    )
    if ws_role is not None:
        seed.add_workspace_member(
            org.conn,
            workspace_id=org.workspace["id"],
            user_id=user["id"],
            role=ws_role,
        )
    if project_role is not None:
        seed.add_project_member(
            org.conn,
            project_id=org.project["id"],
            workspace_id=org.workspace["id"],
            user_id=user["id"],
            role=project_role,
        )
    org.cookies[key] = sessions.login(
        org.conn, user["id"], user["password_field"]
    )
    return user


def _deactivate(org, user_id):
    org.conn.execute(
        "UPDATE workspace_members SET is_active=false WHERE member_id=%s",
        (user_id,),
    )
    org.conn.execute(
        "UPDATE project_members SET is_active=false WHERE member_id=%s",
        (user_id,),
    )


def _empty_patch(org, path, method="PATCH"):
    return org.client("admin").request(
        method, path, content=b"", headers={"Content-Type": "application/json"}
    )


# ---------------------------------------------------------------------------
# Permission matrix (role by role, plus workspace-admin project bypass)
# ---------------------------------------------------------------------------


def test_web_permission_matrix_all_actions(org):
    sched = _scheduler(org, "perm-main", "Perm Main")
    binding = _binding(org, sched["id"])

    _add_actor(org, "wsadmin_guest", ws_role=ADMIN, project_role=GUEST)
    _add_actor(org, "wsadmin_member", ws_role=ADMIN, project_role=MEMBER)
    _add_actor(org, "wsadmin_none", ws_role=ADMIN, project_role=None)
    inactive = _add_actor(org, "inactive", ws_role=MEMBER, project_role=ADMIN)
    _deactivate(org, inactive["id"])

    # Reads: (role, expected status) per endpoint.
    list_ok = {
        "admin": 200, "member": 200, "guest": 200,
        "wsadmin_guest": 200, "wsadmin_member": 200, "wsadmin_none": 200,
        "inactive": 403, "outsider": 403,
    }
    detail_ok = {
        "admin": 200, "member": 403, "guest": 403,
        "wsadmin_guest": 200, "wsadmin_member": 200, "wsadmin_none": 200,
        "inactive": 403, "outsider": 403,
    }
    project_read_ok = {
        "admin": 200, "member": 200, "guest": 200,
        "wsadmin_guest": 200, "wsadmin_member": 200, "wsadmin_none": 403,
        "inactive": 403, "outsider": 403,
    }
    read_paths = {
        "scheduler.list": (sched_list(org), list_ok),
        "scheduler.get": (sched_detail(org, sched["id"]), detail_ok),
        "scheduler_binding.list": (bind_list(org), project_read_ok),
        "scheduler.runs": (bind_runs(org, binding["id"]), project_read_ok),
    }
    for action, (path, matrix) in read_paths.items():
        for role, expected in matrix.items():
            r = org.request("GET", path, role)
            assert r.status_code == expected, (action, role, r.text)
            if expected == 403:
                assert r.json() == DENIED, (action, role)
        anon = org.request("GET", path, None)
        assert anon.status_code == 401, action
        assert anon.json() == ANON, action

    # scheduler.create: workspace admin only.
    create_matrix = {
        "admin": 201, "member": 403, "guest": 403,
        "wsadmin_guest": 201, "wsadmin_member": 201, "wsadmin_none": 201,
        "inactive": 403, "outsider": 403,
    }
    for role, expected in create_matrix.items():
        r = org.request(
            "POST", sched_list(org), role,
            json={"slug": f"create-{role.replace('_', '-')}", "name": "N", "prompt": "x"},
        )
        assert r.status_code == expected, ("scheduler.create", role, r.text)
        if expected == 403:
            assert r.json() == DENIED, role
    anon = org.request(
        "POST", sched_list(org), None,
        json={"slug": "anon", "name": "N", "prompt": "x"},
    )
    assert (anon.status_code, anon.json()) == (401, ANON)

    # scheduler.patch: workspace admin only.
    for role, expected in detail_ok.items():
        r = org.request(
            "PATCH", sched_detail(org, sched["id"]), role,
            json={"name": f"Renamed {role}"},
        )
        assert r.status_code == expected, ("scheduler.patch", role, r.text)
        if expected == 403:
            assert r.json() == DENIED, role
    anon = org.request(
        "PATCH", sched_detail(org, sched["id"]), None, json={"name": "x"}
    )
    assert (anon.status_code, anon.json()) == (401, ANON)

    # scheduler.delete: workspace admin only; fresh row per allowed caller.
    for role, expected in detail_ok.items():
        target = _scheduler(org, f"delete-{role}", f"D {role}")
        r = org.request("DELETE", sched_detail(org, target["id"]), role)
        assert r.status_code == (204 if expected == 200 else expected), (
            "scheduler.delete", role, r.text,
        )
        if r.status_code == 403:
            assert r.json() == DENIED, role
    anon = org.request("DELETE", sched_detail(org, _scheduler(org, "del-anon")["id"]), None)
    assert (anon.status_code, anon.json()) == (401, ANON)

    # scheduler_binding.install: ProjectAdmin gate; a workspace admin with
    # ANY active project membership (including project Guest) passes, and a
    # workspace admin with no project membership is denied (PB-0611).
    install_matrix = {
        "admin": 201, "member": 403, "guest": 403,
        "wsadmin_guest": 201, "wsadmin_member": 201, "wsadmin_none": 403,
        "inactive": 403, "outsider": 403,
    }
    for role, expected in install_matrix.items():
        fresh = _scheduler(org, f"install-{role}", f"I {role}")
        r = org.request(
            "POST", bind_list(org), role,
            json=_install_payload(org, fresh["id"]),
        )
        assert r.status_code == expected, ("scheduler_binding.install", role, r.text)
        if expected == 403:
            assert r.json() == DENIED, role
    anon = org.request(
        "POST", bind_list(org), None,
        json=_install_payload(org, _scheduler(org, "install-anon")["id"]),
    )
    assert (anon.status_code, anon.json()) == (401, ANON)

    # scheduler_binding.patch: ProjectAdmin gate, same matrix.
    for role, expected in install_matrix.items():
        fresh_sched = _scheduler(org, f"patch-{role}", f"P {role}")
        fresh_binding = _binding(org, fresh_sched["id"])
        r = org.request(
            "PATCH", bind_detail(org, fresh_binding["id"]), role,
            json={"enabled": False},
        )
        assert r.status_code == (200 if expected == 201 else expected), (
            "scheduler_binding.patch", role, r.text,
        )
        if expected == 403:
            assert r.json() == DENIED, role
    anon = org.request(
        "PATCH", bind_detail(org, binding["id"]), None, json={"enabled": False}
    )
    assert (anon.status_code, anon.json()) == (401, ANON)

    # scheduler_binding.uninstall: ProjectAdmin gate, same matrix.
    for role, expected in install_matrix.items():
        fresh_sched = _scheduler(org, f"uninstall-{role}", f"U {role}")
        fresh_binding = _binding(org, fresh_sched["id"])
        r = org.request("DELETE", bind_detail(org, fresh_binding["id"]), role)
        assert r.status_code == (204 if expected == 201 else expected), (
            "scheduler_binding.uninstall", role, r.text,
        )
        if r.status_code == 403:
            assert r.json() == DENIED, role
    anon = org.request("DELETE", bind_detail(org, binding["id"]), None)
    assert (anon.status_code, anon.json()) == (401, ANON)


def test_web_gate_runs_before_body_parsing(org):
    # Denied and anonymous callers never reach body parsing: malformed JSON
    # still answers 403/401, not 400.
    sched = _scheduler(org, "prec", "Prec")
    bind = _binding(org, sched["id"])
    paths = [
        ("POST", sched_list(org)),
        ("POST", bind_list(org)),
        ("PATCH", sched_detail(org, sched["id"])),
        ("PATCH", bind_detail(org, bind["id"])),
    ]
    for method, path in paths:
        for role, status in (("member", 403), ("outsider", 403), (None, 401)):
            r = org.client(role).request(
                method, path,
                content=b"{not json",
                headers={"Content-Type": "application/json"},
            )
            assert r.status_code == status, (method, path, role, r.text)
        # Unknown workspace slug: 403 before any lookups/body.
        r = org.request(method, path.replace(org.workspace["slug"], "ws-nope"), "admin", json={})
        assert r.status_code == 403


def test_web_creator_has_no_special_exception(org):
    # Schedulers carry no creator bypass: the member who created a
    # scheduler/binding is still denied every scheduler route except the
    # open workspace list.
    sched = _scheduler(
        org, "creator", "Creator", created_by_id=org.member["id"]
    )
    bind = seed_s.create_binding(
        org.conn,
        workspace_id=org.workspace["id"],
        project_id=org.project["id"],
        scheduler_id=sched["id"],
        dtstart=seed_s.hours_ago(1),
        actor_id=org.member["id"],
    )
    for method, path, payload in (
        ("GET", sched_detail(org, sched["id"]), None),
        ("PATCH", sched_detail(org, sched["id"]), {"name": "N"}),
        ("DELETE", sched_detail(org, sched["id"]), None),
        ("POST", bind_list(org), _install_payload(org, _scheduler(org, "c2")["id"])),
        ("PATCH", bind_detail(org, bind["id"]), {"enabled": False}),
        ("DELETE", bind_detail(org, bind["id"]), None),
    ):
        r = org.request(method, path, "member", json=payload)
        assert (r.status_code, r.json()) == (403, DENIED), (method, path)
    # The workspace list is open to the member, as for any member.
    assert org.request("GET", sched_list(org), "member").status_code == 200


def test_web_guest_read_scope_ignores_project_setting(org):
    org.conn.execute(
        "UPDATE projects SET guest_view_all_features=false WHERE id=%s",
        (org.project["id"],),
    )
    sched = _scheduler(org, "guest-scope", "Guest Scope")
    bind = _binding(org, sched["id"])
    assert org.request("GET", sched_list(org), "guest").status_code == 200
    listing = org.request("GET", bind_list(org), "guest")
    assert listing.status_code == 200
    assert [row["id"] for row in listing.json()] == [bind["id"]]
    assert org.request("GET", bind_runs(org, bind["id"]), "guest").status_code == 200
    # Scheduler detail stays admin-only on web even with the flag off.
    r = org.request("GET", sched_detail(org, sched["id"]), "guest")
    assert r.status_code == 403
    # Turning the flag on changes nothing for scheduler reads.
    org.conn.execute(
        "UPDATE projects SET guest_view_all_features=true WHERE id=%s",
        (org.project["id"],),
    )
    assert org.request("GET", bind_list(org), "guest").status_code == 200
    assert org.request("GET", sched_list(org), "guest").status_code == 200


def test_web_archived_project_has_no_special_handling(org):
    org.conn.execute(
        "UPDATE projects SET archived_at='2026-12-01T12:00:00+00:00' WHERE id=%s",
        (org.project["id"],),
    )
    sched = _scheduler(org, "archived", "Archived")
    bind = _binding(org, sched["id"])

    # Reads include archived-project bindings.
    listing = org.request("GET", bind_list(org), "admin")
    assert listing.status_code == 200
    assert [row["id"] for row in listing.json()] == [bind["id"]]
    assert org.request("GET", bind_runs(org, bind["id"]), "admin").status_code == 200
    detail = org.request("GET", sched_detail(org, sched["id"]), "admin")
    assert detail.status_code == 200
    assert detail.json()["active_binding_count"] == 1
    rows = org.request("GET", sched_list(org), "admin").json()
    row = next(row for row in rows if row["id"] == sched["id"])
    assert row["active_binding_count"] == 1

    # Writes still work on an archived project.
    patched = org.request(
        "PATCH", bind_detail(org, bind["id"]), "admin", json={"enabled": False}
    )
    assert patched.status_code == 200
    fresh = _scheduler(org, "archived-install", "Archived Install")
    installed = org.request(
        "POST", bind_list(org), "admin",
        json=_install_payload(org, fresh["id"]),
    )
    assert installed.status_code == 201, installed.text
    deleted = org.request("DELETE", bind_detail(org, bind["id"]), "admin")
    assert deleted.status_code == 204

    # Auth and the gate still run first on an archived project.
    assert org.request("GET", bind_list(org), None).status_code == 401
    outside = org.request("GET", bind_list(org), "outsider")
    assert (outside.status_code, outside.json()) == (403, DENIED)


# ---------------------------------------------------------------------------
# Validation and ported-bug pins
# ---------------------------------------------------------------------------


def test_web_scheduler_validation_and_pb_pins(org):
    url = sched_list(org)

    # Empty body -> every required field in declaration order.
    r = org.request("POST", url, "admin", json={})
    assert r.status_code == 400
    assert r.json() == {
        "slug": ["This field is required."],
        "name": ["This field is required."],
        "prompt": ["This field is required."],
    }

    # Field rules: blank, null, type, max length, slug format, color, bool.
    r = org.request(
        "POST", url, "admin",
        json={"slug": "UPPER", "name": "n" * 256, "prompt": "x",
              "color": "red", "is_enabled": "maybe"},
    )
    assert r.status_code == 400
    body = r.json()
    assert body["slug"] == ["Use lowercase letters, numbers, and dashes only."]
    assert body["name"] == [
        "Ensure this field has no more than 255 characters."
    ]
    assert body["color"] == [
        "color must be a 7-character hex string like '#3b82f6'"
    ]
    assert body["is_enabled"] == ["Must be a valid boolean."]

    r = org.request(
        "POST", url, "admin",
        json={"slug": "ok", "name": None, "prompt": "x"},
    )
    assert r.status_code == 400
    assert r.json() == {"name": ["This field may not be null."]}

    r = org.request(
        "POST", url, "admin",
        json={"slug": "has-nul", "name": "a\u0000b", "prompt": "x"},
    )
    assert r.status_code == 400
    assert r.json() == {"name": ["Null characters are not allowed."]}

    r = org.request(
        "POST", url, "admin",
        json={"slug": "s" * 65, "name": "N", "prompt": "x"},
    )
    assert r.status_code == 400
    assert r.json() == {
        "slug": ["Ensure this field has no more than 64 characters."]
    }

    # Non-object bodies: null rewrites to No data provided (PB-0616);
    # other types name the JSON type.
    for raw, expected in (
        (b"null", {"non_field_errors": ["No data provided"]}),
        (b"[]", {"non_field_errors": [
            "Invalid data. Expected a dictionary, but got list."
        ]}),
        (b"true", {"non_field_errors": [
            "Invalid data. Expected a dictionary, but got bool."
        ]}),
    ):
        r = org.client("admin").post(
            url, content=raw, headers={"Content-Type": "application/json"}
        )
        assert r.status_code == 400, raw
        assert r.json() == expected, raw

    # Malformed / whitespace-only JSON on scheduler routes.
    for raw in (b"{", b"  "):
        r = org.client("admin").post(
            url, content=raw, headers={"Content-Type": "application/json"}
        )
        assert r.status_code == 400, raw
        assert r.json() == {"detail": "JSON parse error"}, raw

    # Unknown/read-only keys are ignored; optionals take defaults.
    r = org.request(
        "POST", url, "admin",
        json={"slug": "ignored", "name": "Ignored", "prompt": "x",
              "unknown": 1, "active_binding_count": 99, "is_builtin": True},
    )
    assert r.status_code == 201, r.text
    body = r.json()
    assert set(body) == SCHEDULER_KEYS
    assert body["active_binding_count"] == 0
    assert body["is_builtin"] is False
    created = body["id"]

    # Duplicate slug is a 400 slug field body, never 409 (PB-0615 path).
    dup = org.request(
        "POST", url, "admin",
        json={"slug": "ignored", "name": "Dup", "prompt": "x"},
    )
    assert dup.status_code == 400
    assert dup.json() == {
        "slug": ["This slug is already in use in this workspace."]
    }

    # PATCH: empty JSON and zero content-length body are accepted no-ops;
    # null body is PB-0616; unknown keys ignored.
    detail = sched_detail(org, created)
    for r in (
        org.request("PATCH", detail, "admin", json={}),
        _empty_patch(org, detail),
    ):
        assert r.status_code == 200, r.text
        assert r.json()["name"] == "Ignored"
    null_patch = org.client("admin").request(
        "PATCH", detail, content=b"null",
        headers={"Content-Type": "application/json"},
    )
    assert null_patch.status_code == 400
    assert null_patch.json() == {"non_field_errors": ["No data provided"]}
    unknown = org.request("PATCH", detail, "admin", json={"unknown": 1})
    assert unknown.status_code == 200

    # PATCH keeps the pre-save active_binding_count (PB-0613 observable).
    bind = _binding(org, created)
    patched = org.request(
        "PATCH", detail, "admin", json={"name": "Counted"}
    )
    assert patched.status_code == 200
    assert patched.json()["active_binding_count"] == 1

    # DELETE cascades to bindings by setting only deleted_at; the binding's
    # updated_at is untouched (ported quirk; PB-0614 distinct-now waived).
    before = org.conn.execute(
        "SELECT updated_at FROM scheduler_bindings WHERE id=%s", (bind["id"],)
    ).fetchone()
    row_before = org.conn.execute(
        "SELECT updated_at FROM schedulers WHERE id=%s", (created,)
    ).fetchone()
    assert org.request("DELETE", detail, "admin").status_code == 204
    after_bind = org.conn.execute(
        "SELECT deleted_at, updated_at FROM scheduler_bindings WHERE id=%s",
        (bind["id"],),
    ).fetchone()
    after_sched = org.conn.execute(
        "SELECT deleted_at, updated_at FROM schedulers WHERE id=%s", (created,)
    ).fetchone()
    assert after_bind[0] is not None
    assert after_bind[1] == before[0]
    assert after_sched[0] is not None
    assert after_sched[1] is not None and after_sched[1] != row_before[0]


def test_web_binding_validation_and_pb_pins(org):
    second_project = seed.create_project(
        org.conn,
        workspace_id=org.workspace["id"],
        identifier=f"S{org.tag}".upper(),
        name="Second",
        created_by_id=org.admin["id"],
    )
    seed.add_project_member(
        org.conn,
        project_id=second_project["id"],
        workspace_id=org.workspace["id"],
        user_id=org.admin["id"],
        role=ADMIN,
    )
    sched = _scheduler(org, "bind-val", "Bind Val")
    binding = _binding(org, sched["id"])
    detail = bind_detail(org, binding["id"])

    # Install requires `project` in the body (PB-0627).
    fresh = _scheduler(org, "install-noproject", "No Project")
    r = org.request(
        "POST", bind_list(org), "admin",
        json={"scheduler": fresh["id"], "dtstart": seed_s.hours_ago(1),
              "tzid": "UTC", "rrule": "FREQ=HOURLY"},
    )
    assert r.status_code == 400
    assert r.json() == {"project": ["This field is required."]}

    # Explicit null `project` skips the unique check and save pins the URL
    # project (PB-0628).
    null_proj = _scheduler(org, "install-nullproject", "Null Project")
    r = org.request(
        "POST", bind_list(org), "admin",
        json=_install_payload(org, null_proj["id"], project=None),
    )
    assert r.status_code == 201, r.text
    assert r.json()["project"] == org.project["id"]

    # A mismatched body project that passes the unique check IntegrityErrors
    # into the generic payload-invalid body (PB-0623).
    mismatch = _scheduler(org, "install-mismatch", "Mismatch")
    first = org.request(
        "POST", bind_list(org), "admin",
        json=_install_payload(org, mismatch["id"]),
    )
    assert first.status_code == 201, first.text
    r = org.request(
        "POST", bind_list(org), "admin",
        json=_install_payload(
            org, mismatch["id"], project=second_project["id"]
        ),
    )
    assert (r.status_code, r.json()) == (400, INVALID_PAYLOAD)

    # Malformed scheduler guard id escapes into the generic valid-detail
    # body (PB-0618); missing/null scheduler is a 404.
    r = org.request(
        "POST", bind_list(org), "admin",
        json=_install_payload(org, "bogus"),
    )
    assert (r.status_code, r.json()) == (400, VALID_DETAIL)
    r = org.request(
        "POST", bind_list(org), "admin",
        json=_install_payload(org, None),
    )
    assert (r.status_code, r.json()) == (404, NOT_FOUND_SCHEDULER)

    # Install non-object body 500s (PB-0622); PATCH non-object 400s.
    r = org.client("admin").post(
        bind_list(org), content=b"[]",
        headers={"Content-Type": "application/json"},
    )
    assert r.status_code == 500
    assert r.json() == SERVER_ERROR
    for raw, expected in (
        (b"[]", {"non_field_errors": [
            "Invalid data. Expected a dictionary, but got list."
        ]}),
        (b"null", {"non_field_errors": ["No data provided"]}),
    ):
        r = org.client("admin").request(
            "PATCH", detail, content=raw,
            headers={"Content-Type": "application/json"},
        )
        assert r.status_code == 400, raw
        assert r.json() == expected, raw

    # Web ignores unknown/read-only keys and accepts empty PATCH bodies.
    for payload in ({}, {"unknown": 1}, {"prompt": "ignored"}):
        r = org.request("PATCH", detail, "admin", json=payload)
        assert r.status_code == 200, payload

    # POD bogus is a field-level UUID error (PB-0619).
    r = org.request("PATCH", detail, "admin", json={"pod": "bogus"})
    assert r.status_code == 400
    assert r.json() == {"pod": ["\u201cbogus\u201d is not a valid UUID."]}

    # Malformed ZoneInfo key raises into the 500 (PB-0621).
    r = org.request("PATCH", detail, "admin", json={"tzid": "/etc/passwd"})
    assert r.status_code == 500
    assert r.json() == SERVER_ERROR

    # PATCH unique check runs before the lock message (PB-0629): scheduler
    # is installed on both projects; repointing P1's binding to P2
    # collides on the unique pair before the project lock check.
    other_bind = org.request(
        "POST",
        f"/api/workspaces/{org.workspace['slug']}/projects/{second_project['id']}/scheduler-bindings/",
        "admin",
        json={"scheduler": sched["id"], "project": second_project["id"],
              "dtstart": seed_s.hours_ago(1), "tzid": "UTC",
              "rrule": "FREQ=HOURLY"},
    )
    assert other_bind.status_code == 201, other_bind.text
    r = org.request(
        "PATCH", detail, "admin", json={"project": second_project["id"]}
    )
    assert r.status_code == 400
    assert r.json() == {
        "non_field_errors": [
            "The fields scheduler, project must make a unique set."
        ]
    }

    # Zero content-length body validates as `{}` (PB-0630); whitespace-only
    # JSON carries json.load's exact position message (PB-0631).
    r = _empty_patch(org, detail)
    assert r.status_code == 200, r.text
    r = org.client("admin").request(
        "PATCH", detail, content=b"  ",
        headers={"Content-Type": "application/json"},
    )
    assert r.status_code == 400
    assert r.json() == {
        "detail": "JSON parse error - Expecting value: line 1 column 3 (char 2)"
    }

    # PATCH recomputes on trigger-key presence even when the rrule is
    # unchanged (PB-0626): move the stored next fire to a sentinel first.
    org.conn.execute(
        "UPDATE scheduler_bindings SET next_run_at='2031-01-01T00:00:00Z' WHERE id=%s",
        (binding["id"],),
    )
    r = org.request("PATCH", detail, "admin", json={"rrule": "FREQ=HOURLY"})
    assert r.status_code == 200, r.text
    assert r.json()["next_run_at"] != "2031-01-01T00:00:00Z"

    # Soft-deleted pods still render their stale pod_name (PB-0617).
    pod = seed_s.create_pod(
        org.conn, workspace_id=org.workspace["id"],
        project_id=org.project["id"], name=f"stale-pod-{org.tag}",
    )
    r = org.request("PATCH", detail, "admin", json={"pod": pod["id"]})
    assert r.status_code == 200, r.text
    assert r.json()["pod_name"] == f"stale-pod-{org.tag}"
    org.conn.execute(
        "UPDATE pod SET deleted_at=now() WHERE id=%s", (pod["id"],)
    )
    rows = org.request("GET", bind_list(org), "admin").json()
    row = next(row for row in rows if row["id"] == binding["id"])
    assert row["pod_name"] == f"stale-pod-{org.tag}"

    # Uninstall response is 204 and removes the row from the list.
    gone = org.request("DELETE", detail, "admin")
    assert gone.status_code == 204
    rows = org.request("GET", bind_list(org), "admin").json()
    assert binding["id"] not in {row["id"] for row in rows}
    assert org.request("GET", detail, "admin").status_code == 404


# ---------------------------------------------------------------------------
# Tenant isolation
# ---------------------------------------------------------------------------


def test_web_cross_workspace_objects_invisible(org, pg):
    from .conftest import make_world

    other = make_world(pg)
    try:
        sched = _scheduler(other, "other", "Other")
        bind = _binding(other, sched["id"])
        # Admin of `other` uses this workspace's slug: the row belongs to a
        # different workspace, so it is a 404 after the gate passes.
        detail = sched_detail(org, sched["id"])
        assert org.request("GET", detail, "admin").status_code == 404
        assert org.request("PATCH", detail, "admin", json={"name": "x"}).status_code == 404
        assert org.request("DELETE", detail, "admin").status_code == 404
        # Another tenant's binding is not reachable through this project.
        assert org.request(
            "GET", bind_detail(org, bind["id"]), "admin"
        ).status_code == 404
        assert org.request(
            "PATCH", bind_detail(org, bind["id"]), "admin", json={"enabled": False}
        ).status_code == 404
        assert org.request(
            "DELETE", bind_detail(org, bind["id"]), "admin"
        ).status_code == 404
        assert org.request(
            "GET", bind_runs(org, bind["id"]), "admin"
        ).status_code == 404
    finally:
        other.close()


# ---------------------------------------------------------------------------
# Query-count and timing probes (reads)
# ---------------------------------------------------------------------------


class _StatsDb:
    """dbstats adapter over the suite's psycopg connection."""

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


def _measure_web_read(stats, name, request_fn, samples=5):
    if not dbstats.available(stats):
        pytest.skip("pg_stat_statements not available")
    counts, times = [], []
    for _ in range(samples):
        before = dbstats.snapshot(stats)
        start = time.perf_counter()
        response = request_fn()
        elapsed_ms = (time.perf_counter() - start) * 1000.0
        assert response.status_code == 200, (name, response.text)
        counts.append(sum(dbstats.delta(stats, before).values()))
        times.append(elapsed_ms)
    counts.sort()
    times.sort()
    median_q = counts[len(counts) // 2]
    median_ms = times[len(times) // 2]
    print(
        f"PILOT_MEASURE web_{name} queries={median_q} "
        f"median_ms={median_ms:.1f} samples={samples}"
    )
    assert median_q <= 200, (name, median_q)
    assert median_ms <= 5000.0, (name, median_ms)


def test_web_read_query_and_timing_probes(org, pg):
    stats = _StatsDb(pg)
    sched = _scheduler(org, "probe", "Probe")
    bind = _binding(org, sched["id"])
    reads = {
        "scheduler_list": lambda: org.request("GET", sched_list(org), "admin"),
        "scheduler_get": lambda: org.request(
            "GET", sched_detail(org, sched["id"]), "admin"
        ),
        "scheduler_binding_list": lambda: org.request(
            "GET", bind_list(org), "admin"
        ),
        "scheduler_runs": lambda: org.request(
            "GET", bind_runs(org, bind["id"]), "admin"
        ),
    }
    for name, request_fn in reads.items():
        _measure_web_read(stats, name, request_fn)

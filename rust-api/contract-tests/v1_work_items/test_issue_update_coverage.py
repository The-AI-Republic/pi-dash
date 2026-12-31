"""Coverage for the v1 issue write surface (I-05 / UOP-20).

Pins today's Rust behaviour for
``PATCH /api/v1/workspaces/<slug>/projects/<pid>/work-items/<pk>/`` and
the create-path quirks of the same serializer: every row of design §5.3
and every PB- row citing the v1 issue handlers. No production change —
this is the coverage PR that lands before the write-pilot code PRs.
"""

from __future__ import annotations

import json
import threading
import time
import uuid

import httpx
import pytest

from .conftest import issue_url
from _harness.db import fetchone, get_database_url
from _harness.diffs import expect, is_rust

ISSUE_TASK = "pi_dash.bgtasks.issue_activities_task.issue_activity"
MODEL_TASK = "pi_dash.bgtasks.webhook_task.model_activity"
VERSION_TASK = "pi_dash.bgtasks.issue_description_version_task.issue_description_version_task"

SERVER_ERROR = {"error": "Something went wrong please try again later"}
RESOURCE_NOT_FOUND = {"error": "The requested resource does not exist."}
CLASS_DENIAL = {"detail": "You do not have permission to perform this action."}
NOT_RUNNER_MESSAGE = (
    "Only the issue's creator and assignees can do this in this project. "
    "Ask the creator to assign you, or ask a project admin to change the "
    "project's 'Who can run issues' setting."
)
NOT_RUNNER_BODY = {"error": NOT_RUNNER_MESSAGE, "reason": "not_issue_runner"}
WORK_TYPE_LOCKED = {
    "error": "work_type is locked while the issue is being worked; only a human can change it"
}
EXECUTOR_UNKNOWN = {"agent_executor": ["unknown agent executor"]}
INVALID_HTML = {"non_field_errors": ["Invalid HTML passed"]}
START_EXCEEDS_TARGET = {"non_field_errors": ["Start date cannot exceed target date"]}
POD_WRONG_PROJECT = {"assigned_pod": ["pod is in a different project"]}
POD_REASSIGN = {
    "assigned_pod": ["cannot reassign pod while the issue has an active run"]
}
ACTIVE_RUN_RUNNER = {
    "assigned_runner": [
        "the issue has an active run; changes take effect on the next run"
    ]
}

DONE_AGENT_REFUSAL = (
    '"Done" is for a person to set; stay where it is and finish with `waiting_on_human`'
)


@pytest.fixture()
def states(db, seeder, world):
    """Backlog (marked default), Todo, Doing, Review, Done for the world project."""
    ws, project = world["workspace"]["id"], world["project"]["id"]
    created = {
        "backlog": seeder.create_state(ws, project, name="Backlog", group="backlog"),
        "todo": seeder.create_state(ws, project, name="Todo", group="unstarted"),
        "doing": seeder.create_state(ws, project, name="Doing", group="started"),
        "review": seeder.create_state(ws, project, name="Review", group="review"),
        "done": seeder.create_state(ws, project, name="Done", group="completed"),
    }
    db.execute('UPDATE states SET "default" = true WHERE id = %s', (created["backlog"]["id"],))
    out = {key: value["id"] for key, value in created.items()}
    yield out
    # Untracked API-created issues may still point at these states; clear
    # the reference so the tracker's state deletes do not FK-fail.
    db.execute(
        "UPDATE issues SET state_id = NULL WHERE project_id = %s",
        (project,),
    )


def _create(api, world, **payload):
    payload.setdefault("name", f"V1 cov {uuid.uuid4().hex[:8]}")
    response = api.post(issue_url(world), json=payload)
    assert response.status_code == 201, response.text
    return response.json()


def _get(api, world, iid):
    response = api.get(issue_url(world, iid))
    assert response.status_code == 200, response.text
    return response.json()


def _member_client(seeder, world, settings, *, role=15):
    user = seeder.create_user()
    seeder.create_workspace_member(world["workspace"]["id"], user["id"], role=role)
    seeder.create_project_member(
        world["workspace"]["id"], world["project"]["id"], user["id"], role=role
    )
    token = seeder.create_api_token(user["id"], world["workspace"]["id"])
    client = httpx.Client(
        base_url=settings.base_url, timeout=30, headers={"X-Api-Key": token["token"]}
    )
    return user, client, token


def _seed_runner(seeder, world, pod, owner_id, suffix):
    runner_id = str(uuid.uuid4())
    seeder.db.execute(
        """INSERT INTO runner
           (id, owner_id, workspace_id, pod_id, name, host_label,
            provisioning, visibility, status, capabilities,
            os, arch, runner_version,
            refresh_token_hash, refresh_token_fingerprint,
            refresh_token_generation, previous_refresh_token_hash,
            access_token_signing_key_version,
            enrollment_token_hash, enrollment_token_fingerprint,
            revoked_reason, dev_metadata, protocol_version, last_heartbeat_at,
            created_at, updated_at)
           VALUES (%s,%s,%s,%s,%s,'', 'manual',0,'online','[]',
                   '','','', '','',0,'',1, '','', '', '{}',1,
                   '2026-11-27T16:59:30+00:00', now(), now())""",
        (runner_id, owner_id, world["workspace"]["id"], pod["id"],
         f"runner-{seeder.tag}-{suffix}"),
    )
    seeder._put("runner", runner_id)
    return runner_id


def _queue_baseline(seeder):
    row = seeder.db.fetchone("SELECT to_regclass('public.rust_job_queue') AS t")
    if row is None or row["t"] is None:
        return 0
    return seeder.db.fetchval("SELECT COALESCE(MAX(id), 0) FROM rust_job_queue")


def _rows_since(seeder, baseline):
    row = seeder.db.fetchone("SELECT to_regclass('public.rust_job_queue') AS t")
    if row is None or row["t"] is None:
        return []
    rows = seeder.db.fetchall(
        "SELECT task, args, kwargs FROM rust_job_queue WHERE id > %s ORDER BY id",
        (baseline,),
    )
    out = []
    for item in rows:
        args = item["args"] if isinstance(item["args"], list) else json.loads(item["args"])
        kwargs = item["kwargs"] if isinstance(item["kwargs"], dict) else json.loads(item["kwargs"])
        out.append({"task": item["task"], "args": args, "kwargs": kwargs})
    return out


def _rows_for_issue(seeder, baseline, task, issue_id):
    return [
        row["kwargs"]
        for row in _rows_since(seeder, baseline)
        if row["task"] == task
        and str(row["kwargs"].get("issue_id", row["kwargs"].get("model_id")))
        == str(issue_id)
    ]


def _seed_issue_type(seeder, world, name, *, is_default=False):
    type_id = str(uuid.uuid4())
    link_id = str(uuid.uuid4())
    seeder.db.execute(
        """INSERT INTO issue_types
           (created_at, updated_at, id, name, description, logo_props,
            created_by_id, workspace_id, is_active, is_default, level, is_epic)
           VALUES (now(), now(), %s, %s, '', '{}', %s, %s, true, %s, 1, false)""",
        (type_id, name, world["owner"]["id"], world["workspace"]["id"], is_default),
    )
    seeder.db.execute(
        """INSERT INTO project_issue_types
           (created_at, updated_at, id, level, is_default, created_by_id,
            issue_type_id, project_id, workspace_id)
           VALUES (now(), now(), %s, 1, %s, %s, %s, %s, %s)""",
        (link_id, is_default, world["owner"]["id"], type_id,
         world["project"]["id"], world["workspace"]["id"]),
    )
    seeder._put("issue_types", type_id)
    seeder._put("project_issue_types", link_id)
    return type_id


# --- PB-1946 / PB-1947: state null and completed_at ------------------------


def test_patch_state_null_resolves_default(api, world, states):
    """PB-1946: an explicit null state resolves the project's default state;
    a null-state save never touches completed_at (PB-1947)."""
    issue_id = world["issue"]["id"]
    # World issue starts stateless: PATCH state null assigns the default.
    response = api.patch(issue_url(world, issue_id), json={"state": None})
    assert response.status_code == 200, response.text
    assert response.json()["state"] == states["backlog"]
    assert _get(api, world, issue_id)["state"] == states["backlog"]

    # A completed issue patched to state null keeps its validated stamp
    # while resolving the default state.
    created = _create(api, world, state=states["done"])
    assert created["completed_at"] is not None
    response = api.patch(
        issue_url(world, created["id"]),
        json={"state": None, "completed_at": "2026-01-02T03:04:05Z"},
    )
    assert response.status_code == 200, response.text
    body = response.json()
    assert body["state"] == states["backlog"]
    assert body["completed_at"] == "2026-01-02T03:04:05Z"
    detail = _get(api, world, created["id"])
    assert detail["state"] == states["backlog"]
    assert detail["completed_at"] == "2026-01-02T03:04:05Z"


def test_patch_completed_at_arms(api, world, states):
    """PB-1947: validated completed_at is honored when the state does not
    cross the completed boundary, and the boundary transition stamps now /
    clears the stamp."""
    issue = _create(api, world, state=states["todo"])
    url = issue_url(world, issue["id"])

    # State omitted: the validated value is stored.
    response = api.patch(url, json={"completed_at": "2026-01-02T03:04:05Z"})
    assert response.status_code == 200, response.text
    assert response.json()["completed_at"] == "2026-01-02T03:04:05Z"
    assert _get(api, world, issue["id"])["completed_at"] == "2026-01-02T03:04:05Z"

    # Non-completed state provided: no boundary, validated value honored.
    response = api.patch(
        url,
        json={"state": states["backlog"], "completed_at": "2026-01-03T03:04:05Z"},
    )
    assert response.status_code == 200, response.text
    assert response.json()["completed_at"] == "2026-01-03T03:04:05Z"

    # Entering completed: the save stamps now, discarding the input.
    response = api.patch(
        url,
        json={"state": states["done"], "completed_at": "2026-01-04T03:04:05Z"},
    )
    assert response.status_code == 200, response.text
    entered = response.json()
    assert entered["state"] == states["done"]
    assert entered["completed_at"] is not None
    assert entered["completed_at"] != "2026-01-04T03:04:05Z"

    # Leaving completed: the stamp is cleared, discarding the input.
    response = api.patch(
        url,
        json={"state": states["todo"], "completed_at": "2026-01-05T03:04:05Z"},
    )
    assert response.status_code == 200, response.text
    assert response.json()["completed_at"] is None
    assert _get(api, world, issue["id"])["completed_at"] is None


# --- PB-1945: duplicate external id ----------------------------------------


def test_patch_external_dup_409_carries_current_issue_id(api, world):
    """PB-1945: the duplicate guard 409 carries the patched issue's id."""
    first = _create(api, world, name="Ext first")
    second = _create(api, world, name="Ext second")
    seeded = api.patch(
        issue_url(world, first["id"]),
        json={"external_source": "github", "external_id": "DUP-1"},
    )
    assert seeded.status_code == 200, seeded.text
    response = api.patch(
        issue_url(world, second["id"]),
        json={"external_source": "github", "external_id": "DUP-1"},
    )
    assert response.status_code == 409, response.text
    assert response.json() == {
        "error": "Issue with the same external id and external source already exists",
        "id": second["id"],
    }


# --- PB-1948 / PB-1949: sequence_id, m2m legs -------------------------------


def test_patch_sequence_id_and_overflow_keeps_m2m(api, world, seeder, settings):
    """PB-1948: sequence_id stores on patch; beyond int4 it 500s and rolls
    the assignee leg back with the issue (DR-13 / DIFF-85)."""
    issue = _create(api, world, name="Seq target")
    url = issue_url(world, issue["id"])
    ok = api.patch(url, json={"sequence_id": 42})
    assert ok.status_code == 200, ok.text
    assert ok.json()["sequence_id"] == 42
    assert _get(api, world, issue["id"])["sequence_id"] == 42

    member, client, _ = _member_client(seeder, world, settings)
    try:
        failed = api.patch(
            url, json={"sequence_id": 2147483648, "assignees": [member["id"]]}
        )
        assert failed.status_code == 500, failed.text
        assert failed.json() == SERVER_ERROR
        detail = _get(api, world, issue["id"])
        assert detail["sequence_id"] == 42
        assert detail["assignees"] == expect(
            "DIFF-85", django=[member["id"]], rust=[]
        )
    finally:
        client.close()


def test_patch_m2m_delete_all_and_reinsert(api, world, seeder):
    """PB-1949: an update label write soft-deletes the old links and inserts
    fresh rows instead of an incremental sync."""
    ws, project = world["workspace"]["id"], world["project"]["id"]
    label1 = seeder.create_label(ws, project, name=f"l1-{seeder.tag[:6]}")
    label2 = seeder.create_label(ws, project, name=f"l2-{seeder.tag[:6]}")
    issue = _create(api, world, name="M2M target")
    url = issue_url(world, issue["id"])
    first = api.patch(url, json={"labels": [label1["id"]]})
    assert first.status_code == 200, first.text
    assert _get(api, world, issue["id"])["labels"] == [label1["id"]]
    second = api.patch(url, json={"labels": [label2["id"]]})
    assert second.status_code == 200, second.text
    assert _get(api, world, issue["id"])["labels"] == [label2["id"]]
    rows = seeder.db.fetchall(
        "SELECT label_id, deleted_at FROM issue_labels WHERE issue_id = %s",
        (issue["id"],),
    )
    assert len(rows) == 2, rows
    live = [row for row in rows if row["deleted_at"] is None]
    dead = [row for row in rows if row["deleted_at"] is not None]
    assert len(live) == 1 and str(live[0]["label_id"]) == label2["id"]
    assert len(dead) == 1 and str(dead[0]["label_id"]) == label1["id"]


# --- DR-17 / PB-1951-ish: created_by roles ---------------------------------


def test_patch_created_by_roles(api, world, seeder, settings, guest_client):
    """DR-17: a project member may change created_by; a guest who created
    the issue is refused."""
    member, client, _ = _member_client(seeder, world, settings)
    try:
        issue = _create(api, world, name="Creator target")
        response = client.patch(
            issue_url(world, issue["id"]), json={"created_by": member["id"]}
        )
        assert response.status_code == 200, response.text
        assert response.json()["created_by"] == member["id"]
        assert _get(api, world, issue["id"])["created_by"] == member["id"]
    finally:
        client.close()

    # A guest (role 5) who created the issue is refused the change.
    guest_issue = _create(api, world, name="Guest created")
    guest_row = seeder.db.fetchone(
        "SELECT user_id FROM api_tokens WHERE token = %s",
        (guest_client.headers["X-Api-Key"],),
    )
    guest_user = str(guest_row["user_id"])
    seeder.db.execute(
        "UPDATE issues SET created_by_id = %s WHERE id = %s",
        (guest_user, guest_issue["id"]),
    )
    refused = guest_client.patch(
        issue_url(world, guest_issue["id"]), json={"created_by": guest_user}
    )
    assert refused.status_code == 403, refused.text
    assert refused.json() == CLASS_DENIAL
    stored = seeder.db.fetchval(
        "SELECT created_by_id FROM issues WHERE id = %s", (guest_issue["id"],)
    )
    assert str(stored) == guest_user


def test_guest_creator_and_workspace_admin_can_update_plain_fields(
    api, world, seeder, settings, guest_client
):
    """DR-03 / DIFF-86: the creator and workspace-admin exceptions apply to
    v1 plain-field updates; created_by stays role-only for both."""
    guest_row = seeder.db.fetchone(
        "SELECT user_id FROM api_tokens WHERE token = %s",
        (guest_client.headers["X-Api-Key"],),
    )
    guest_user = str(guest_row["user_id"])
    guest_issue = _create(api, world, name="Guest creator plain")
    seeder.db.execute(
        "UPDATE issues SET created_by_id = %s WHERE id = %s",
        (guest_user, guest_issue["id"]),
    )
    updated = guest_client.patch(
        issue_url(world, guest_issue["id"]), json={"name": "Guest creator edited"}
    )
    assert updated.status_code == expect("DIFF-86", django=403, rust=200), updated.text
    if is_rust():
        assert updated.json()["name"] == "Guest creator edited"
    assert _get(api, world, guest_issue["id"])["name"] == expect(
        "DIFF-86", django="Guest creator plain", rust="Guest creator edited"
    )

    # A workspace admin who is only a project guest is still admitted.
    admin = seeder.create_user()
    seeder.create_workspace_member(world["workspace"]["id"], admin["id"], role=20)
    seeder.create_project_member(
        world["workspace"]["id"], world["project"]["id"], admin["id"], role=5
    )
    token = seeder.create_api_token(admin["id"], world["workspace"]["id"])
    issue = _create(api, world, name="Admin plain")
    with httpx.Client(
        base_url=settings.base_url, timeout=30, headers={"X-Api-Key": token["token"]}
    ) as client:
        patched = client.patch(
            issue_url(world, issue["id"]), json={"name": "Admin edited"}
        )
    assert patched.status_code == expect("DIFF-86", django=403, rust=200), patched.text
    assert _get(api, world, issue["id"])["name"] == expect(
        "DIFF-86", django="Admin plain", rust="Admin edited"
    )


# --- DR-06 / DR-21: pods, runners, response agreement ----------------------


def test_patch_pod_runner_v1_rules_and_get_agreement(api, world, seeder):
    """DR-06/DR-21: v1 refuses any pod change while a run is active; a
    deleted pod is an invalid-pk field error; after the run finishes the
    pod/runner reassignments agree with the following GET."""
    ws, project = world["workspace"]["id"], world["project"]["id"]
    pod1 = seeder.create_pod(ws, project, name=f"p1-{seeder.tag[:6]}")
    pod2 = seeder.create_pod(ws, project, name=f"p2-{seeder.tag[:6]}")
    deleted_pod = seeder.create_pod(ws, project, name=f"pdel-{seeder.tag[:6]}")
    other_project = seeder.create_project(ws, name="Other project")
    other_pod = seeder.create_pod(ws, other_project["id"], name=f"pother-{seeder.tag[:6]}")
    runner1 = _seed_runner(seeder, world, pod1, world["owner"]["id"], "one")

    issue = _create(api, world, name="Pod target")
    url = issue_url(world, issue["id"])
    run = seeder.create_agent_run(
        ws, world["owner"]["id"], pod1["id"], issue["id"], status="running"
    )

    # Deleted pod: field error names the raw pk.
    seeder.db.execute("UPDATE pod SET deleted_at = now() WHERE id = %s", (deleted_pod["id"],))
    gone = api.patch(url, json={"assigned_pod": deleted_pod["id"]})
    assert gone.status_code == 400, gone.text
    assert gone.json() == {
        "assigned_pod": [f'Invalid pk "{deleted_pod["id"]}" - object does not exist.']
    }
    # Wrong-project pod before the active-run rule.
    wrong = api.patch(url, json={"assigned_pod": other_pod["id"]})
    assert wrong.status_code == 400, wrong.text
    assert wrong.json() == POD_WRONG_PROJECT
    # Any pod change (even from None) is refused while the run is active.
    refuse_from_none = api.patch(url, json={"assigned_pod": pod1["id"]})
    assert refuse_from_none.status_code == 400, refuse_from_none.text
    assert refuse_from_none.json() == POD_REASSIGN
    # Runner change is refused by E8 while the run blocks.
    refuse_runner = api.patch(url, json={"assigned_runner": runner1})
    assert refuse_runner.status_code == 400, refuse_runner.text
    assert refuse_runner.json() == ACTIVE_RUN_RUNNER
    assert _get(api, world, issue["id"])["assigned_pod"] is None

    # Finish the run: pod assign, runner assign, then pod-only change clears
    # the runner; every response agrees with the next GET.
    seeder.db.execute("UPDATE agent_run SET status = 'completed' WHERE id = %s", (run["id"],))
    pod_set = api.patch(url, json={"assigned_pod": pod1["id"]})
    assert pod_set.status_code == 200, pod_set.text
    assert pod_set.json()["assigned_pod"] == pod1["id"]
    assert pod_set.json()["assigned_runner"] is None

    runner_set = api.patch(url, json={"assigned_runner": runner1})
    assert runner_set.status_code == 200, runner_set.text
    runner_body = runner_set.json()
    assert runner_body["assigned_runner"] == runner1
    assert runner_body["assigned_pod"] == pod1["id"]
    assert runner_body["assigned_runner_detail"] is not None
    detail = _get(api, world, issue["id"])
    for key in ("assigned_pod", "assigned_runner", "assigned_runner_detail"):
        assert detail[key] == runner_body[key], key

    moved = api.patch(url, json={"assigned_pod": pod2["id"]})
    assert moved.status_code == 200, moved.text
    moved_body = moved.json()
    assert moved_body["assigned_pod"] == pod2["id"]
    assert moved_body["assigned_runner"] is None
    detail = _get(api, world, issue["id"])
    assert detail["assigned_pod"] == pod2["id"]
    assert detail["assigned_runner"] is None
    # Re-assigning the dedicated runner sets the pod to its pod again.
    re_runner = api.patch(url, json={"assigned_runner": runner1, "assigned_pod": pod1["id"]})
    assert re_runner.status_code == 200, re_runner.text
    assert re_runner.json()["assigned_pod"] == pod1["id"]
    # Clearing the runner with a fresh blocking run is refused E8.
    seeder.create_agent_run(ws, world["owner"]["id"], pod1["id"], issue["id"], status="running")
    clear_refused = api.patch(url, json={"assigned_runner": None})
    assert clear_refused.status_code == 400, clear_refused.text
    assert clear_refused.json() == ACTIVE_RUN_RUNNER


# --- run rule order against field validation --------------------------------


def _run_rule_setup(api, world, states):
    """Issue in Doing (started) with an active owner run on it."""
    issue = _create(api, world, name="Run target", state=states["doing"])
    return issue


def test_run_rules_explicit_header(api, world, states, seeder):
    """Explicit X-Pi-Dash-Run-Id: work-type lock, own-run human-only gate,
    then field validation — all before field errors."""
    ws = world["workspace"]["id"]
    pod = seeder.create_pod(ws, world["project"]["id"], name=f"hr-{seeder.tag[:6]}")
    issue = _run_rule_setup(api, world, states)
    url = issue_url(world, issue["id"])
    run = seeder.create_agent_run(ws, world["owner"]["id"], pod["id"], issue["id"], status="running")
    headers = {"X-Pi-Dash-Run-Id": run["id"]}

    locked = api.patch(
        url, headers=headers, json={"work_type": "general", "priority": "bogus"}
    )
    assert locked.status_code == 403, locked.text
    assert locked.json() == WORK_TYPE_LOCKED

    human_only = api.patch(
        url, headers=headers, json={"state": states["done"], "priority": "bogus"}
    )
    assert human_only.status_code == 400, human_only.text
    assert human_only.json() == {"error": DONE_AGENT_REFUSAL}

    # A header-resolved run skips the human run-policy gate; the custom
    # Review state is allowed, so field validation answers 400.
    allowed = api.patch(
        url, headers=headers, json={"state": states["review"], "priority": "bogus"}
    )
    assert allowed.status_code == 400, allowed.text
    assert allowed.json() == {"priority": ['"bogus" is not a valid choice.']}


def test_run_rules_inferred_headerless(api, world, states, seeder, settings, db):
    """Headerless: an active run is inferred for its owner. The work-type
    lock stays header-only and the human run-policy gate still runs."""
    ws = world["workspace"]["id"]
    pod = seeder.create_pod(ws, world["project"]["id"], name=f"inf-{seeder.tag[:6]}")
    issue = _run_rule_setup(api, world, states)
    url = issue_url(world, issue["id"])
    owner_run = seeder.create_agent_run(
        ws, world["owner"]["id"], pod["id"], issue["id"], status="running"
    )

    # No header: no work-type lock, field validation answers.
    work_type = api.patch(url, json={"work_type": "general", "priority": "bogus"})
    assert work_type.status_code == 400, work_type.text
    assert work_type.json() == {"priority": ['"bogus" is not a valid choice.']}

    # Inferred own run still reaches the agent human-only state gate.
    done = api.patch(url, json={"state": states["done"], "priority": "bogus"})
    assert done.status_code == 400, done.text
    assert done.json() == {"error": DONE_AGENT_REFUSAL}

    # A non-runner member with their own active run on the issue is gated
    # as a human (agent context needs the explicit header) -> 403.
    member, client, _ = _member_client(seeder, world, settings)
    try:
        # One active run per work item: complete the owner's run first.
        db.execute(
            "UPDATE agent_run SET status = 'completed' WHERE id = %s",
            (owner_run["id"],),
        )
        seeder.create_agent_run(ws, member["id"], pod["id"], issue["id"], status="running")
        gated = client.patch(url, json={"state": states["review"], "priority": "bogus"})
        assert gated.status_code == 403, gated.text
        assert gated.json() == NOT_RUNNER_BODY
        # Without a state key the same member reaches field validation.
        plain = client.patch(url, json={"priority": "bogus"})
        assert plain.status_code == 400, plain.text
        assert plain.json() == {"priority": ['"bogus" is not a valid choice.']}
    finally:
        client.close()


def test_run_rules_absent_run(api, world, states, seeder, settings):
    """No run at all: non-runner members are refused 403 on a state move
    before field validation; the creator reaches validation."""
    issue = _create(api, world, name="Absent run", state=states["doing"])
    url = issue_url(world, issue["id"])

    owner_bad = api.patch(url, json={"state": states["review"], "priority": "bogus"})
    assert owner_bad.status_code == 400, owner_bad.text
    assert owner_bad.json() == {"priority": ['"bogus" is not a valid choice.']}
    owner_work = api.patch(url, json={"work_type": "general", "priority": "bogus"})
    assert owner_work.status_code == 400, owner_work.text
    assert owner_work.json() == {"priority": ['"bogus" is not a valid choice.']}

    _member, client, _ = _member_client(seeder, world, settings)
    try:
        gated = client.patch(url, json={"state": states["review"], "priority": "bogus"})
        assert gated.status_code == 403, gated.text
        assert gated.json() == NOT_RUNNER_BODY
    finally:
        client.close()


def test_run_header_errors(api, world, states, seeder):
    """A malformed or foreign X-Pi-Dash-Run-Id answers the view-inline 400."""
    url = issue_url(world, world["issue"]["id"])
    bad = api.patch(url, headers={"X-Pi-Dash-Run-Id": "not-a-uuid"}, json={"name": "x"})
    assert bad.status_code == 400, bad.text
    assert bad.json() == {"error": "X-Pi-Dash-Run-Id is not a UUID"}

    ws = world["workspace"]["id"]
    pod = seeder.create_pod(ws, world["project"]["id"], name=f"own-{seeder.tag[:6]}")
    stranger = seeder.create_user()
    run = seeder.create_agent_run(
        ws, stranger["id"], pod["id"], world["issue"]["id"], status="running"
    )
    foreign = api.patch(
        url, headers={"X-Pi-Dash-Run-Id": run["id"]}, json={"name": "x"}
    )
    assert foreign.status_code == 400, foreign.text
    assert foreign.json() == {"error": "X-Pi-Dash-Run-Id names a run that is not yours"}


def test_run_header_after_gate_archived_timezone_and_lookup(
    api, world, seeder, guest_client, db
):
    """I-05 precedence: auth -> project/route gate -> archived -> timezone
    -> issue lookup -> run header. A malformed or foreign run header on an
    unauthorized, archived or missing issue keeps that refusal, and a bad
    stored timezone beats both the missing-issue 404 and the run-header 400."""
    ws = world["workspace"]["id"]
    project_id = world["project"]["id"]
    owner_id = world["owner"]["id"]
    malformed = {"X-Pi-Dash-Run-Id": "not-a-uuid"}
    missing_url = issue_url(world, str(uuid.uuid4()))

    # Missing issue: issue lookup precedes run-header parsing -> 404.
    missing = api.patch(missing_url, headers=malformed, json={"name": "x"})
    assert missing.status_code == 404, missing.text
    assert missing.json() == RESOURCE_NOT_FOUND

    # Foreign run header on a missing issue is also an issue-lookup 404.
    pod = seeder.create_pod(ws, project_id, name=f"prec-{seeder.tag[:6]}")
    stranger = seeder.create_user()
    foreign_run = seeder.create_agent_run(
        ws, stranger["id"], pod["id"], world["issue"]["id"], status="running"
    )
    foreign = api.patch(
        missing_url,
        headers={"X-Pi-Dash-Run-Id": foreign_run["id"]},
        json={"name": "x"},
    )
    assert foreign.status_code == 404, foreign.text
    assert foreign.json() == RESOURCE_NOT_FOUND

    # Unauthorized caller (guest, not the creator): route gate 403 first.
    refused = guest_client.patch(
        issue_url(world, world["issue"]["id"]), headers=malformed, json={"name": "x"}
    )
    assert refused.status_code == 403, refused.text
    assert refused.json() == CLASS_DENIAL

    # Archived project: archived check precedes the run header.
    db.execute(
        "UPDATE projects SET archived_at = %s WHERE id = %s",
        ("2026-11-13T18:57:37Z", project_id),
    )
    try:
        archived = api.patch(
            issue_url(world, world["issue"]["id"]), headers=malformed, json={"name": "x"}
        )
        assert archived.status_code == expect(
            "DIFF-45", django=200, rust=409
        ), archived.text
        if is_rust():
            assert archived.json()["code"] == "project_archived"
    finally:
        db.execute("UPDATE projects SET archived_at = NULL WHERE id = %s", (project_id,))

    # Bad stored timezone: timezone check precedes issue lookup and run header.
    previous_tz = fetchone(
        get_database_url(),
        "SELECT user_timezone FROM users WHERE id = %s",
        (owner_id,),
    )["user_timezone"]
    db.execute(
        "UPDATE users SET user_timezone = %s WHERE id = %s", ("No/Such", owner_id)
    )
    try:
        tz_missing = api.patch(missing_url, headers=malformed, json={"name": "x"})
        assert tz_missing.status_code == 400, tz_missing.text
        assert tz_missing.json() == {"error": "The required key does not exist."}
        tz_existing = api.patch(
            issue_url(world, world["issue"]["id"]), headers=malformed, json={"name": "x"}
        )
        assert tz_existing.status_code == 400, tz_existing.text
        assert tz_existing.json() == {"error": "The required key does not exist."}
    finally:
        db.execute(
            "UPDATE users SET user_timezone = %s WHERE id = %s",
            (previous_tz, owner_id),
        )


# --- DR-11: missing issue vs unreadable body --------------------------------


def test_missing_issue_before_body_parse(api, world):
    """DR-11: v1 resolves the issue before parsing; a missing issue 404s
    even with an unreadable body, an existing one 415/400s."""
    missing = str(uuid.uuid4())
    missing_url = issue_url(world, missing)
    valid = api.patch(missing_url, json={"name": "x"})
    assert valid.status_code == 404 and valid.json() == RESOURCE_NOT_FOUND
    unreadable = api.patch(
        missing_url, content=b"plain", headers={"Content-Type": "text/plain"}
    )
    assert unreadable.status_code == 404
    assert unreadable.json() == RESOURCE_NOT_FOUND
    malformed = api.patch(
        missing_url, content=b"{bad", headers={"Content-Type": "application/json"}
    )
    assert malformed.status_code == 404

    existing_url = issue_url(world, world["issue"]["id"])
    wrong_type = api.patch(
        existing_url, content=b"plain", headers={"Content-Type": "text/plain"}
    )
    assert wrong_type.status_code == 415, wrong_type.text
    assert wrong_type.json() == {
        "Detail": 'Unsupported media type "text/plain" in request.'
    }
    bad_json = api.patch(
        existing_url, content=b"{bad", headers={"Content-Type": "application/json"}
    )
    assert bad_json.status_code == 400, bad_json.text
    assert bad_json.json()["Detail"].startswith("JSON parse error - ")


# --- activity jobs: form vs JSON -------------------------------------------


def test_patch_form_and_json_activity_jobs(api, world, seeder):
    """JSON bodies emit issue_activity and model_activity; v1 emits no
    version task. A form list field now validates as an array (DR-32 /
    DIFF-90): Rust stores the ids and emits both jobs with the old
    last-wins scalar projection in the activity payload; Django still 400s
    the projected scalar before any job. Scalar form fields emit the same
    tasks as JSON."""
    label = seeder.create_label(
        world["workspace"]["id"], world["project"]["id"], name=f"act-{seeder.tag[:6]}"
    )
    issue_json = _create(api, world, name="Act JSON")
    issue_form = _create(api, world, name="Act Form")
    issue_form_scalar = _create(api, world, name="Act Form Scalar")
    issue_json_scalar = _create(api, world, name="Act JSON Scalar")

    def pick(rows, task, issue_id):
        out = [
            row["kwargs"]
            for row in rows
            if row["task"] == task
            and str(row["kwargs"].get("issue_id", row["kwargs"].get("model_id")))
            == str(issue_id)
        ]
        assert len(out) == 1, (task, rows)
        return out[0]

    baseline = _queue_baseline(seeder)
    json_resp = api.patch(
        issue_url(world, issue_json["id"]), json={"labels": [label["id"]]}
    )
    assert json_resp.status_code == 200, json_resp.text
    json_rows = _rows_since(seeder, baseline)
    json_baseline = baseline

    baseline = _queue_baseline(seeder)
    form_resp = api.patch(
        issue_url(world, issue_form["id"]), data={"labels": label["id"]}
    )
    assert form_resp.status_code == expect(
        "DIFF-90", django=400, rust=200
    ), form_resp.text
    if is_rust():
        assert form_resp.json()["labels"] == [label["id"]]
    else:
        assert form_resp.json() == {
            "labels": ['Expected a list of items but got type "str".']
        }
    form_rows = _rows_since(seeder, baseline)
    if is_rust():
        form_issue = pick(form_rows, ISSUE_TASK, issue_form["id"])
        assert json.loads(form_issue["requested_data"]) == {
            "labels": label["id"]
        }
        form_model = pick(form_rows, MODEL_TASK, issue_form["id"])
        assert form_model["requested_data"] == {"labels": label["id"]}
        assert not [
            row
            for row in form_rows
            if row["task"] == VERSION_TASK
            and str(row["kwargs"].get("issue_id")) == str(issue_form["id"])
        ], form_rows
    else:
        assert not [
            row
            for row in form_rows
            if row["task"] in (ISSUE_TASK, MODEL_TASK, VERSION_TASK)
        ], form_rows

    json_issue = pick(json_rows, ISSUE_TASK, issue_json["id"])
    assert json.loads(json_issue["requested_data"]) == {"labels": [label["id"]]}
    json_model = pick(json_rows, MODEL_TASK, issue_json["id"])
    assert json_model["requested_data"] == {"labels": [label["id"]]}

    baseline = _queue_baseline(seeder)
    form_scalar = api.patch(
        issue_url(world, issue_form_scalar["id"]), data={"priority": "high"}
    )
    assert form_scalar.status_code == 200, form_scalar.text
    form_scalar_rows = _rows_since(seeder, baseline)
    baseline = _queue_baseline(seeder)
    json_scalar = api.patch(
        issue_url(world, issue_json_scalar["id"]), json={"priority": "high"}
    )
    assert json_scalar.status_code == 200, json_scalar.text
    json_scalar_rows = _rows_since(seeder, baseline)
    assert json.loads(
        pick(form_scalar_rows, ISSUE_TASK, issue_form_scalar["id"])["requested_data"]
    ) == {"priority": "high"}
    assert json.loads(
        pick(json_scalar_rows, ISSUE_TASK, issue_json_scalar["id"])["requested_data"]
    ) == {"priority": "high"}
    assert pick(form_scalar_rows, MODEL_TASK, issue_form_scalar["id"])[
        "requested_data"
    ] == {"priority": "high"}
    assert pick(json_scalar_rows, MODEL_TASK, issue_json_scalar["id"])[
        "requested_data"
    ] == {"priority": "high"}

    for rows, issue_id in (
        (json_rows, issue_json["id"]),
        (form_scalar_rows, issue_form_scalar["id"]),
        (json_scalar_rows, issue_json_scalar["id"]),
    ):
        assert not [
            row
            for row in rows
            if row["task"] == VERSION_TASK
            and str(row["kwargs"].get("issue_id")) == str(issue_id)
        ], rows
    assert _get(api, world, issue_json["id"])["labels"] == [label["id"]]
    assert _get(api, world, issue_form["id"])["labels"] == expect(
        "DIFF-90", django=[], rust=[label["id"]]
    )
    assert _get(api, world, issue_form_scalar["id"])["priority"] == "high"
    assert _get(api, world, issue_json_scalar["id"])["priority"] == "high"
    assert json_baseline < baseline


# --- create-path quirks -----------------------------------------------------


def test_create_overrides_render_pre_override(api, world, seeder):
    """PB-1943/PB-1951: create renders the insert-time created_at and the
    request actor as created_by, while the raw overrides persist."""
    guest = seeder.create_user()
    response = api.post(
        issue_url(world),
        json={
            "name": "Override target",
            "created_by": guest["id"],
            "created_at": "2020-01-01T00:00:00Z",
        },
    )
    assert response.status_code == 201, response.text
    body = response.json()
    assert body["created_by"] == world["owner"]["id"]
    assert not body["created_at"].startswith("2020-01-01")
    row = fetchone(
        get_database_url(),
        "SELECT created_by_id, created_at FROM issues WHERE id = %s",
        (body["id"],),
    )
    assert str(row["created_by_id"]) == guest["id"]
    assert str(row["created_at"]).startswith("2020-01-01 00:00:00")
    # The following GET renders the stored overrides (unlike the create
    # response, which rendered the insert-time instance).
    detail = _get(api, world, body["id"])
    assert detail["created_by"] == guest["id"]
    assert detail["created_at"].startswith("2020-01-01")


def test_create_sort_order_and_sequence_id(api, world, states):
    """PB-1952/PB-1948: sort_order input survives only with no (project,
    state) siblings; sequence_id input is always ignored on create."""
    first = _create(
        api, world, name="No siblings", state=states["done"], sort_order=7.5, sequence_id=42
    )
    assert first["sort_order"] == 7.5
    assert first["sequence_id"] == 2
    second = _create(
        api, world, name="With sibling", state=states["done"], sort_order=7.5, sequence_id=42
    )
    assert second["sort_order"] == 10007.5
    assert second["sequence_id"] == 3


def test_patch_description_binary_is_dropped(api, world):
    """PB-1953: description_binary writes are silently ignored."""
    issue = _create(api, world, name="Binary target")
    response = api.patch(
        issue_url(world, issue["id"]), json={"description_binary": "aGVsbG8="}
    )
    assert response.status_code == 200, response.text
    assert response.json()["description_binary"] is None
    assert _get(api, world, issue["id"])["description_binary"] is None


def test_patch_type_wins_over_type_id(api, world, seeder):
    """PB-1954: `type` wins over `type_id` when both are sent."""
    win = _seed_issue_type(seeder, world, f"win-{seeder.tag[:6]}")
    lose = _seed_issue_type(seeder, world, f"lose-{seeder.tag[:6]}")
    issue = _create(api, world, name="Type target")
    response = api.patch(
        issue_url(world, issue["id"]), json={"type": win, "type_id": lose}
    )
    assert response.status_code == 200, response.text
    body = response.json()
    assert body["type_id"] == win
    assert body["type"] == win
    detail = _get(api, world, issue["id"])
    assert detail["type_id"] == win
    assert detail["type"] == win


def test_patch_deleted_at_and_archived_at_writable(api, world):
    """PB-1955: deleted_at and archived_at are directly writable; each set
    on its own issue (an archived issue is no longer found for a patch)."""
    archived_issue = _create(api, world, name="Archived target")
    archived = api.patch(
        issue_url(world, archived_issue["id"]), json={"archived_at": "2026-01-03"}
    )
    assert archived.status_code == 200, archived.text
    assert archived.json()["archived_at"] == "2026-01-03"

    deleted_issue = _create(api, world, name="Deleted target")
    deleted_url = issue_url(world, deleted_issue["id"])
    pre = _get(api, world, deleted_issue["id"])
    assert pre["deleted_at"] is None
    # The write persists deleted_at, then rendering the response re-reads
    # through the soft-delete scope and answers 404.
    deleted = api.patch(deleted_url, json={"deleted_at": "2026-01-02T03:04:05Z"})
    assert deleted.status_code == 404, deleted.text
    assert deleted.json() == RESOURCE_NOT_FOUND
    row = fetchone(
        get_database_url(),
        "SELECT deleted_at FROM issues WHERE id = %s",
        (deleted_issue["id"],),
    )
    assert row["deleted_at"] is not None
    gone = api.get(deleted_url)
    assert gone.status_code == 404
    assert gone.json() == RESOURCE_NOT_FOUND


def test_create_default_issue_type_fallback(api, world, seeder):
    """DR-25: v1 falls back to the project's default issue type on create."""
    default_type = _seed_issue_type(seeder, world, f"def-{seeder.tag[:6]}", is_default=True)
    issue = _create(api, world, name="Default typed")
    assert issue["type_id"] == default_type
    assert issue["type"] == default_type


def test_v1_has_no_git_sync_lock(api, world, seeder):
    """DR-05 / DIFF-87: the git-sync lock now applies to v1 too; Django
    still renames a synced issue."""
    ws, project = world["workspace"]["id"], world["project"]["id"]
    account = seeder.create_git_provider_account(ws)
    repo = seeder.create_git_repository()
    binding = seeder.create_git_binding(
        ws, project, world["owner"]["id"], repo["id"], account["id"]
    )
    issue = _create(api, world, name="Synced target")
    seeder.create_git_issue_sync(ws, project, binding["id"], issue["id"])
    url = issue_url(world, issue["id"])
    seeded = api.patch(url, json={"external_source": "github"})
    assert seeded.status_code == 200, seeded.text
    renamed = api.patch(url, json={"name": "Synced renamed"})
    assert renamed.status_code == expect(
        "DIFF-87", django=200, rust=400
    ), renamed.text
    if is_rust():
        assert renamed.json() == {
            "name": [
                "This field is synced from a Git provider and is read-only. "
                "Unbind the project's repository to edit."
            ]
        }
    else:
        assert renamed.json()["name"] == "Synced renamed"
    assert _get(api, world, issue["id"])["name"] == expect(
        "DIFF-87", django="Synced renamed", rust="Synced target"
    )


# --- DR-22 / DR-23: description inputs and HTML checking --------------------


def test_description_markdown_input_and_html_check(api, world):
    """DR-22/DR-23: v1 accepts description_markdown and lxml-checks
    description_html (empty string fails the round-trip)."""
    issue = _create(api, world, name="Desc target")
    url = issue_url(world, issue["id"])
    markdown = api.patch(url, json={"description_markdown": "hello markdown"})
    assert markdown.status_code == 200, markdown.text
    assert "hello markdown" in markdown.json()["description_html"]
    empty_html = api.patch(url, json={"description_html": ""})
    assert empty_html.status_code == 400, empty_html.text
    assert empty_html.json() == INVALID_HTML


# --- DR-26: validation order -------------------------------------------------


def test_validation_order_and_dates(api, world, seeder):
    """DR-26: field order, then dates, executor, pod, runner. Field errors
    beat non-field ones; dates beat the executor check."""
    url = issue_url(world, world["issue"]["id"])
    field_first = api.patch(url, json={"priority": "bogus", "name": ""})
    assert field_first.status_code == 400, field_first.text
    body = field_first.json()
    assert list(body) == ["name", "priority"]
    assert body == {
        "name": ["This field may not be blank."],
        "priority": ['"bogus" is not a valid choice.'],
    }

    dates = api.patch(
        url, json={"start_date": "2026-02-01", "target_date": "2026-01-01"}
    )
    assert dates.status_code == 400, dates.text
    assert dates.json() == START_EXCEEDS_TARGET

    field_beats_dates = api.patch(
        url,
        json={
            "start_date": "2026-02-01",
            "target_date": "2026-01-01",
            "priority": "bogus",
        },
    )
    assert field_beats_dates.status_code == 400, field_beats_dates.text
    assert field_beats_dates.json() == {"priority": ['"bogus" is not a valid choice.']}

    # Dates run before the executor normalize.
    dates_before_executor = api.patch(
        url,
        json={
            "start_date": "2026-02-01",
            "target_date": "2026-01-01",
            "agent_executor": "",
        },
    )
    assert dates_before_executor.status_code == 400, dates_before_executor.text
    assert dates_before_executor.json() == START_EXCEEDS_TARGET

    # Executor runs before the pod project check.
    other_project = seeder.create_project(world["workspace"]["id"], name="Order other")
    other_pod = seeder.create_pod(
        world["workspace"]["id"], other_project["id"], name=f"op-{seeder.tag[:6]}"
    )
    executor_before_pod = api.patch(
        url, json={"agent_executor": "", "assigned_pod": other_pod["id"]}
    )
    assert executor_before_pod.status_code == 400, executor_before_pod.text
    assert executor_before_pod.json() == expect(
        "DIFF-88", django=EXECUTOR_UNKNOWN, rust=POD_WRONG_PROJECT
    )


# --- PB-1950: PUT is 405 -----------------------------------------------------


def test_put_is_405(api, world):
    """PB-1950: PUT on work-item detail stays the proxied 405."""
    response = api.put(issue_url(world, world["issue"]["id"]), json={"name": "x"})
    assert response.status_code == 405, response.text
    assert response.json() == {"detail": 'Method "PUT" not allowed.'}


# --- DIFF-83: deactivated user on the token path ----------------------------


def test_deactivated_token_refused(api, world, seeder, settings):
    """DIFF-83: a deactivated user's API token is refused 403 and the token
    is not stamped used."""
    user = seeder.create_user()
    seeder.create_workspace_member(world["workspace"]["id"], user["id"], role=20)
    seeder.create_project_member(
        world["workspace"]["id"], world["project"]["id"], user["id"], role=20
    )
    token = seeder.create_api_token(user["id"], world["workspace"]["id"])
    seeder.db.execute("UPDATE users SET is_active = false WHERE id = %s", (user["id"],))
    with httpx.Client(
        base_url=settings.base_url, timeout=30, headers={"X-Api-Key": token["token"]}
    ) as client:
        response = client.patch(
            issue_url(world, world["issue"]["id"]), json={"name": "Deactivated"}
        )
    assert response.status_code == 403, response.text
    assert response.json() == {"Detail": "Given API token is not valid"}
    row = seeder.db.fetchone(
        "SELECT last_used FROM api_tokens WHERE id = %s", (token["id"],)
    )
    assert row["last_used"] is None


# --- PB-1942: by-identifier lookup ------------------------------------------


def test_by_identifier_greedy_split_and_non_numeric_500(api, world, seeder):
    """PB-1942: by-identifier splits at the last dash; non-numeric sequence
    ids answer 500."""
    seeder.db.execute(
        "UPDATE projects SET identifier = %s WHERE id = %s",
        ("AB-CD", world["project"]["id"]),
    )
    slug = world["workspace"]["slug"]
    ok = api.get(f"/api/v1/workspaces/{slug}/work-items/AB-CD-1/")
    assert ok.status_code == 200, ok.text
    assert ok.json()["id"] == world["issue"]["id"]
    bad = api.get(f"/api/v1/workspaces/{slug}/work-items/AB-CD-xyz/")
    assert bad.status_code == 500, bad.text
    assert bad.json() == SERVER_ERROR


# --- DR-14: moved issue ------------------------------------------------------


def test_moved_issue_written_only_under_new_project(api, world, seeder):
    """DR-14: once moved, the old project path 404s and the new path is
    the only write route."""
    target = seeder.create_project(world["workspace"]["id"], name="Move target")
    seeder.create_project_member(
        world["workspace"]["id"], target["id"], world["owner"]["id"], role=20
    )
    seeder.create_state(world["workspace"]["id"], target["id"], name="Backlog", group="backlog")
    issue = _create(api, world, name="Moved issue")
    moved = api.post(
        issue_url(world, issue["id"]) + "move/", json={"project": target["id"]}
    )
    assert moved.status_code == 200, moved.text
    assert moved.json()["project"] == target["id"]

    old_resp = api.patch(issue_url(world, issue["id"]), json={"name": "Old path"})
    assert old_resp.status_code == 404, old_resp.text
    assert old_resp.json() == RESOURCE_NOT_FOUND
    new_url = (
        f"/api/v1/workspaces/{world['workspace']['slug']}/projects/{target['id']}"
        f"/work-items/{issue['id']}/"
    )
    assert api.get(new_url).json()["name"] == "Moved issue"
    patched = api.patch(new_url, json={"name": "New path"})
    assert patched.status_code == 200, patched.text
    assert api.get(new_url).json()["name"] == "New path"


# --- DR-12: concurrent updates ----------------------------------------------


def test_concurrent_updates_lose_one_write(api, world, seeder, settings):
    """DR-12 / DIFF-89: the shared operation locks the row, so two
    concurrent PATCHes to different fields both take effect; Django loses
    the rename."""
    issue = _create(api, world, name="Concurrency start", priority="high")
    url = issue_url(world, issue["id"])
    func = f"is_v1_conc_{uuid.uuid4().hex[:8]}"
    trg = f"{func}_trg"
    seeder.db.execute(
        f"CREATE OR REPLACE FUNCTION {func}() RETURNS trigger AS $$ "
        "BEGIN IF NEW.name = 'Concurrency A' THEN PERFORM pg_sleep(1.0); "
        "END IF; RETURN NEW; END; $$ LANGUAGE plpgsql"
    )
    seeder.db.execute(
        f"CREATE TRIGGER {trg} BEFORE UPDATE ON issues FOR EACH ROW "
        f"EXECUTE FUNCTION {func}()"
    )
    try:
        results = {}

        def first():
            with httpx.Client(
                base_url=settings.base_url, timeout=30, headers=world["headers"]
            ) as client:
                results["a"] = client.patch(url, json={"name": "Concurrency A"}).status_code

        def second():
            with httpx.Client(
                base_url=settings.base_url, timeout=30, headers=world["headers"]
            ) as client:
                results["b"] = client.patch(url, json={"priority": "low"}).status_code

        ta = threading.Thread(target=first)
        ta.start()
        time.sleep(0.25)
        tb = threading.Thread(target=second)
        tb.start()
        ta.join(15)
        tb.join(15)
        assert results == {"a": 200, "b": 200}, results
        detail = _get(api, world, issue["id"])
        assert detail["priority"] == "low"
        assert detail["name"] == expect(
            "DIFF-89", django="Concurrency start", rust="Concurrency A"
        )
    finally:
        seeder.db.execute(f"DROP TRIGGER IF EXISTS {trg} ON issues")
        seeder.db.execute(f"DROP FUNCTION IF EXISTS {func}()")


# --- I-05: project reference precedence -------------------------------------


def test_patch_project_ref_denies_before_lookup(api, world, guest_client, other_world):
    """I-05: v1 PATCH authorizes against the URL project before any project
    or issue lookup. An unknown workspace slug and a missing or foreign
    project UUID answer the 403 class denial (no 404 existence oracle); a
    project identifier miss keeps its 404 Detail Project not found."""
    ws_key = world["workspace"]["slug"]
    project_id = world["project"]["id"]
    issue_id = world["issue"]["id"]
    unknown_slug = f"no-such-{uuid.uuid4().hex[:8]}"
    missing_project = str(uuid.uuid4())
    other_project = other_world["project"]["id"]

    def url(slug, project):
        return f"/api/v1/workspaces/{slug}/projects/{project}/work-items/{issue_id}/"

    # A guest project member is refused 403 on every unresolved project
    # reference, including the foreign-tenant project UUID.
    for label, target in {
        "unknown_slug": url(unknown_slug, project_id),
        "missing_project": url(ws_key, missing_project),
        "foreign_project": url(ws_key, other_project),
        "other_tenant_slug": url(other_world["workspace"]["slug"], other_project),
    }.items():
        resp = guest_client.patch(target, json={"name": "Denied"})
        assert resp.status_code == 403, (label, resp.text)
        assert resp.json() == CLASS_DENIAL, (label, resp.text)

    # The workspace member and issue creator is also refused on an unknown
    # workspace slug: the creator exception needs workspace membership.
    unknown = api.patch(url(unknown_slug, project_id), json={"name": "Denied"})
    assert unknown.status_code == 403, unknown.text
    assert unknown.json() == CLASS_DENIAL

    # Unknown project identifier: rewrite miss -> 404 Detail Project not found.
    bad_identifier = api.patch(
        url(ws_key, "NO-SUCH-PROJECT"), json={"name": "Denied"}
    )
    assert bad_identifier.status_code == 404, bad_identifier.text
    assert bad_identifier.json() == {"Detail": "Project not found"}

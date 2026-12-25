"""Terminal-run orchestration behind the daemon ``complete`` endpoint.

A daemon terminal transition runs the post-run follow-ups through the api
plane's ``RunnerPorts`` implementation *before* it stamps
``terminal_hooks_applied_at`` / ``terminal_capacity_released_at``. When those
ports are warn-logged no-ops the markers are still stamped, so the worker's
live executors skip and the follow-ups are lost: the freed runner never drains
the pod's queued run, a ``stop_ticking`` done signal never disarms the ticker,
and a cap-hit deferred pause never lands. These tests drive the daemon
``complete`` endpoint and read the engine tables.

Every assertion runs against both backends: Django is the oracle, the Rust
binary must match it. On pre-fix ``rust-dev`` the follow-ups do not run, so the
drain disarms / pause assertions fail.

The capacity drain is not guaranteed to be visible when ``complete`` returns.
The endpoint enqueues ``runner.apply_agent_run_terminal_effects`` for the
worker and then runs the same effects inline (``_publish_effects``: emit first,
then inline), and both drains lock the runner with ``FOR UPDATE SKIP LOCKED``.
When the worker takes the runner row first, the inline drain skips it and the
response goes out before the worker's assignment commits (PDASHOSS01-514). So
the drain assertions poll for the assignment instead of reading once.
"""

from __future__ import annotations

import json
import uuid

import pytest

from _harness.db import wait_for_condition

from .conftest import DAEMON

pytestmark = pytest.mark.contract


# -- seeding helpers --------------------------------------------------------


def _make_state(seeder, workspace_id, project_id, name, group):
    state_id = str(uuid.uuid4())
    seeder.db.execute(
        """INSERT INTO states
               (id, workspace_id, project_id, name, description, color, slug,
                sequence, "group", is_triage, "default", created_at, updated_at)
           VALUES (%s,%s,%s,%s,'','#808080',%s,65535,%s,false,false,now(),now())""",
        (state_id, workspace_id, project_id, name, name.lower().replace(" ", "-"), group),
    )
    seeder._put("states", state_id)
    return state_id


def _set_ticker(seeder, issue_id, **fields):
    row = {
        "id": str(uuid.uuid4()),
        "issue_id": issue_id,
        "user_disabled": False,
        "used": 0,
        "enabled": True,
        "next_run_at": None,
        "last_tick_at": None,
        "disarm_reason": "",
        "granted": 0,
        "pending_entry": False,
        "pending_entry_free": False,
        "pending_entry_actor_id": None,
        "pending_entry_trigger": "",
        "resume_parent_run_id": None,
        "waited": 0,
    }
    row.update(fields)
    cols = ",".join(row)
    vals = ",".join(["%s"] * len(row))
    seeder.db.execute(
        f"INSERT INTO issue_agent_ticker ({cols}, created_at, updated_at) "
        f"VALUES ({vals}, now(), now())",
        tuple(row.values()),
    )
    seeder._put("issue_agent_ticker", row["id"])
    return row["id"]


def _set_runner_online(seeder, runner_id):
    seeder.db.execute(
        "UPDATE runner SET status = 'online', last_heartbeat_at = now() WHERE id = %s",
        (runner_id,),
    )


def _make_online_runner(seeder, owner_id, workspace_id, pod_id):
    runner_id = str(uuid.uuid4())
    seeder.db.execute(
        """INSERT INTO runner
           (id, name, capabilities, status, os, arch, runner_version,
            protocol_version, last_heartbeat_at, created_at, updated_at,
            owner_id, workspace_id, pod_id, host_label,
            refresh_token_hash, refresh_token_fingerprint,
            refresh_token_generation, previous_refresh_token_hash,
            access_token_signing_key_version, enrollment_token_hash,
            enrollment_token_fingerprint, revoked_reason, visibility,
            dev_metadata, provisioning)
           VALUES (%s,%s,'[]','online','','','',1,now(),now(),now(),%s,%s,%s,'',
                   '','',0,'',1,'','','',0,'{}','manual')""",
        (runner_id, f"handoff-{uuid.uuid4().hex[:8]}", owner_id, workspace_id, pod_id),
    )
    seeder._put("runner", runner_id)
    return runner_id


def _delete_child_runs(seeder, run_id):
    """Remove server-created replacement runs of a seeded run.

    The seed tracker only knows seeded rows, and ``agent_run`` FKs
    (``parent_run_id``, ``runner_id``, ``pod_id``) silently block the tracked
    deletes while a replacement survives — so drop each child's event,
    approval and dedupe rows, then the children themselves.
    """
    replacements = seeder.db.fetchall(
        "SELECT id FROM agent_run WHERE parent_run_id = %s", (run_id,)
    )
    for replacement in replacements:
        seeder.db.execute(
            "DELETE FROM run_message_dedupe WHERE run_id = %s", (replacement["id"],)
        )
        seeder.db.execute(
            "DELETE FROM agent_run_event WHERE agent_run_id = %s", (replacement["id"],)
        )
        seeder.db.execute(
            "DELETE FROM agent_run_approval WHERE agent_run_id = %s", (replacement["id"],)
        )
    seeder.db.execute("DELETE FROM agent_run WHERE parent_run_id = %s", (run_id,))


# The worker's drain commits a few milliseconds after the response when it
# wins the runner lock; a run that is never assigned still fails, just later.
DRAIN_TIMEOUT_SECONDS = 15.0


def _wait_for_assigned(seeder, sql, params, what):
    """Poll until the row ``sql`` selects is ``assigned``; return it."""
    last = {}

    def assigned():
        last["row"] = seeder.db.fetchone(sql, params)
        row = last["row"]
        return row if row is not None and row["status"] == "assigned" else None

    try:
        return wait_for_condition(assigned, timeout=DRAIN_TIMEOUT_SECONDS, what=what)
    except TimeoutError:
        raise AssertionError(f"{what}: never assigned, last row {last.get('row')!r}") from None


def _complete(machine_client, run_id, done_payload):
    machine_client.post(f"{DAEMON}/runs/{run_id}/accept/", json={})
    response = machine_client.post(
        f"{DAEMON}/runs/{run_id}/complete/",
        json={"done_payload": done_payload},
        headers={"Idempotency-Key": uuid.uuid4().hex},
    )
    assert response.status_code == 200, response.text
    assert response.json() == {"ok": True}, response.text


# -- fixtures ---------------------------------------------------------------


@pytest.fixture()
def issue_world(seeder, daemon_world):
    """An In Progress issue (created by the runner owner) plus a Paused state.

    Both are needed by the deferred-pause gate: a ticking ``started`` state and
    a project state literally named ``Paused``.
    """
    workspace_id = daemon_world["workspace"]["id"]
    project_id = daemon_world["project"]["id"]
    in_progress = _make_state(seeder, workspace_id, project_id, "In Progress", "started")
    _make_state(seeder, workspace_id, project_id, "Paused", "backlog")
    issue = seeder.create_issue(workspace_id, project_id, in_progress, name="orch issue")
    # A second issue for the QUEUED run: ``agent_run_one_active_per_work_item``
    # allows one non-terminal run per work item, and ``run_with_issue`` already
    # holds the first.
    queued_issue = seeder.create_issue(workspace_id, project_id, in_progress, name="orch queued")
    # The runner is private: ``filter_runs_usable_by_runner`` grants it work
    # whose work item the owner created, so stamp ``created_by``.
    seeder.db.execute(
        "UPDATE issues SET created_by_id = %s WHERE id = ANY(%s)",
        (daemon_world["owner"]["id"], [issue["id"], queued_issue["id"]]),
    )
    return {
        "id": issue["id"],
        "queued_id": queued_issue["id"],
        "state": in_progress,
        "owner": daemon_world["owner"]["id"],
    }


@pytest.fixture()
def run_with_issue(seeder, daemon_world, machine_flow, issue_world):
    """A daemon run bound to the flow runner, pointed at ``issue_world``."""
    run = seeder.create_daemon_run(
        daemon_world["owner"]["id"],
        daemon_world["workspace"]["id"],
        daemon_world["pod"]["id"],
        machine_flow["runner_id"],
        status="assigned",
    )
    seeder.db.execute(
        "UPDATE agent_run SET work_item_id = %s WHERE id = %s",
        (issue_world["id"], run["id"]),
    )
    yield run
    _delete_child_runs(seeder, run["id"])
    seeder.db.execute("DELETE FROM run_message_dedupe WHERE run_id = %s", (run["id"],))
    seeder.db.execute("DELETE FROM agent_run_event WHERE agent_run_id = %s", (run["id"],))
    seeder.db.execute("DELETE FROM agent_run_approval WHERE agent_run_id = %s", (run["id"],))


# -- tests ------------------------------------------------------------------


def test_complete_drains_freed_runner_and_assigns_queued_run(
    machine_client, seeder, daemon_world, machine_flow, issue_world, run_with_issue
):
    """The completed run frees its runner; the pod's QUEUED run is assigned.

    ``drain_for_runner_by_id`` (matcher.py) picks the oldest usable QUEUED run
    in the runner's pod (personal queue first, then the pod queue).
    """
    _set_runner_online(seeder, machine_flow["runner_id"])
    queued = seeder.create_agent_run(
        daemon_world["workspace"]["id"],
        daemon_world["owner"]["id"],
        daemon_world["pod"]["id"],
        issue_world["queued_id"],
        status="queued",
    )
    _complete(machine_client, run_with_issue["id"], {"summary": "done"})

    row = _wait_for_assigned(
        seeder,
        "SELECT status, runner_id FROM agent_run WHERE id = %s",
        (queued["id"],),
        "queued run drained onto the freed runner",
    )
    assert str(row["runner_id"]) == machine_flow["runner_id"], row


def test_complete_stop_ticking_disarms_ticker(
    machine_client, seeder, daemon_world, machine_flow, issue_world, run_with_issue
):
    """An explicit ``done_payload.stop_ticking`` stops the issue's clock."""
    _set_runner_online(seeder, machine_flow["runner_id"])
    _set_ticker(seeder, issue_world["id"], enabled=True)

    _complete(machine_client, run_with_issue["id"], {"stop_ticking": True})

    assert seeder.db.fetchval(
        "SELECT enabled FROM issue_agent_ticker WHERE issue_id = %s", (issue_world["id"],)
    ) is False


def test_complete_applies_deferred_cap_hit_pause(
    machine_client, seeder, daemon_world, machine_flow, issue_world, run_with_issue
):
    """A cap-hit disarm on a ticking issue auto-pauses it after the run ends."""
    _set_runner_online(seeder, machine_flow["runner_id"])
    # The ticker was disarmed by the timer tick that burned the last run of the
    # pool (CAP_HIT); the terminating run then applies the deferred pause.
    _set_ticker(
        seeder,
        issue_world["id"],
        enabled=False,
        disarm_reason="cap_hit",
        used=3,
        granted=3,
    )

    _complete(machine_client, run_with_issue["id"], {"summary": "done"})

    paused_state = seeder.db.fetchval(
        "SELECT id FROM states WHERE project_id = %s AND name = 'Paused'",
        (daemon_world["project"]["id"],),
    )
    assert (
        str(seeder.db.fetchval("SELECT state_id FROM issues WHERE id = %s", (issue_world["id"],)))
        == str(paused_state)
    )


def test_complete_move_handoff_drains_target_pod(
    machine_client, seeder, daemon_world, machine_flow, issue_world, run_with_issue
):
    """A terminal source run's move handoff assigns the replacement now.

    ``complete_project_move_handoff`` creates the replacement in the target
    project's pod and dispatches it; for a local-runner run dispatch leaves a
    ``PodDrain`` decision to the caller, which must drain that pod so the
    replacement does not sit QUEUED until an unrelated poll.
    """
    _set_runner_online(seeder, machine_flow["runner_id"])
    workspace_id = daemon_world["workspace"]["id"]
    target_project = seeder.create_project(workspace_id)
    target_state = seeder.create_state(
        workspace_id, target_project["id"], name="In Progress", group="started"
    )
    target_pod = seeder.create_pod(
        workspace_id, target_project["id"], name="handoff target", is_default=True
    )
    target_runner = _make_online_runner(
        seeder, daemon_world["owner"]["id"], workspace_id, target_pod["id"]
    )
    seeder.db.execute(
        "UPDATE issues SET project_id = %s, state_id = %s WHERE id = %s",
        (target_project["id"], target_state["id"], issue_world["id"]),
    )
    seeder.db.execute(
        "UPDATE agent_run SET run_config = %s::jsonb WHERE id = %s",
        (
            json.dumps(
                {
                    "_project_move_handoff": {
                        "target_project_id": target_project["id"],
                        "target_pod_id": target_pod["id"],
                    }
                }
            ),
            run_with_issue["id"],
        ),
    )

    _complete(machine_client, run_with_issue["id"], {"summary": "done"})

    # Whichever executor applies the hooks completes the handoff after its
    # hooks commit, so the replacement can land just after the response.
    replacement = _wait_for_assigned(
        seeder,
        "SELECT status, runner_id, pod_id FROM agent_run WHERE parent_run_id = %s",
        (run_with_issue["id"],),
        "handoff replacement drained onto the target pod's runner",
    )
    assert str(replacement["pod_id"]) == target_pod["id"], replacement
    assert str(replacement["runner_id"]) == target_runner, replacement


@pytest.fixture()
def handoff_failure_world(
    seeder, daemon_world, machine_flow, issue_world, run_with_issue
):
    """A moved issue whose handoff replacement cannot build its prompt.

    The issue moves to a target project (with the ``_project_move_handoff``
    marker on the source run), and a workspace-level override replaces the
    ``autonomy`` section — overridable, in the coding-task recipe — with an
    unrenderable body, so ``build_first_turn`` raises on both template
    engines (Django's sandboxed Jinja2 and Rust's strict minijinja) and the
    replacement finalizes FAILED with ``prompt_build_failed`` (PIDASHCONV-1514).

    Server-created rows (replacement run, comment, description) are removed
    afterwards — the seed tracker only knows seeded rows.
    """
    _set_runner_online(seeder, machine_flow["runner_id"])
    workspace_id = daemon_world["workspace"]["id"]
    target_project = seeder.create_project(workspace_id)
    target_state = seeder.create_state(
        workspace_id, target_project["id"], name="In Progress", group="started"
    )
    target_pod = seeder.create_pod(
        workspace_id, target_project["id"], name="handoff target", is_default=True
    )
    seeder.db.execute(
        "UPDATE issues SET project_id = %s, state_id = %s WHERE id = %s",
        (target_project["id"], target_state["id"], issue_world["id"]),
    )
    seeder.db.execute(
        "UPDATE agent_run SET run_config = %s::jsonb WHERE id = %s",
        (
            json.dumps(
                {
                    "_project_move_handoff": {
                        "target_project_id": target_project["id"],
                        "target_pod_id": target_pod["id"],
                    }
                }
            ),
            run_with_issue["id"],
        ),
    )
    override_id = str(uuid.uuid4())
    seeder.db.execute(
        """INSERT INTO prompt_section_override
           (id, workspace_id, user_id, section_key, body, is_active,
            version, needs_attention, updated_by_id, created_at, updated_at)
           VALUES (%s,%s,NULL,'autonomy',%s,true,1,false,NULL,now(),now())""",
        (override_id, workspace_id, "{% if %}"),
    )
    seeder._put("prompt_section_override", override_id)
    world = {
        "issue_id": issue_world["id"],
        "run_id": run_with_issue["id"],
        "owner_id": daemon_world["owner"]["id"],
    }
    yield world
    _delete_child_runs(seeder, world["run_id"])
    descriptions = seeder.db.fetchall(
        "SELECT description_id FROM issue_comments WHERE issue_id = %s",
        (world["issue_id"],),
    )
    seeder.db.execute(
        "DELETE FROM issue_comments WHERE issue_id = %s", (world["issue_id"],)
    )
    for row in descriptions:
        if row["description_id"] is not None:
            seeder.db.execute(
                "DELETE FROM descriptions WHERE id = %s", (row["description_id"],)
            )


def test_complete_move_handoff_failure_comment_stamped_with_requester(
    machine_client, seeder, handoff_failure_world
):
    """A failed replacement posts its SYSTEM comment as the requester.

    The handoff runs inline in the daemon ``complete`` request, so Django
    stamps the crum user (the runner owner) on the replacement's failure
    comment and its description row; Rust must match (PIDASHCONV-1514).
    """
    _complete(machine_client, handoff_failure_world["run_id"], {"summary": "done"})

    replacement = seeder.db.fetchone(
        "SELECT id, status, COALESCE(error_details->>'code', '') AS error_code"
        " FROM agent_run WHERE parent_run_id = %s",
        (handoff_failure_world["run_id"],),
    )
    assert replacement is not None, "no replacement run created by the handoff"
    assert replacement["status"] == "failed", replacement
    assert replacement["error_code"] == "prompt_build_failed", replacement
    comments = seeder.db.fetchall(
        "SELECT id, created_by_id, updated_by_id, description_id, comment_html"
        " FROM issue_comments"
        " WHERE issue_id = %s AND speaker_agent_run_id = %s AND deleted_at IS NULL",
        (handoff_failure_world["issue_id"], replacement["id"]),
    )
    assert len(comments) == 1
    comment = comments[0]
    assert "Run failed — Unclassified agent error." in comment["comment_html"]
    assert str(comment["created_by_id"]) == handoff_failure_world["owner_id"]
    assert comment["updated_by_id"] is None
    description = seeder.db.fetchone(
        "SELECT created_by_id, updated_by_id FROM descriptions WHERE id = %s",
        (comment["description_id"],),
    )
    assert description is not None
    assert str(description["created_by_id"]) == handoff_failure_world["owner_id"]
    assert description["updated_by_id"] is None

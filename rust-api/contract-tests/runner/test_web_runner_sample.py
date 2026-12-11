"""First-run sample ticket (``POST /api/runners/<id>/sample/``, PDASHOSS01-395).

Port of the start / dedupe / verified-result behaviour of Django's
``RunnerSampleEndpoint`` and ``runner/services/sample.py``: a start gives
the runner's project one sample issue (pinned to the runner, in a
non-ticking state: the first visible backlog state) and one run whose
``run_config`` carries the sample spec; a repeated start on the same runner
returns the same run, a run in flight on another runner refuses the start,
and a restart puts the issue back in its start state; the runner's verified
completion posts the content on the issue and moves it to Done, while an
unverifiable completion only comments. Refusals answer ``{error, code}``.
"""

from __future__ import annotations

import hashlib
import uuid

import pytest

from _harness.web import web_post

from .conftest import DAEMON

WEB = "/api/runners"
FILE_NAME = "hello-pidash.txt"
CONTENT = "Hello from Open Dash!"

pytestmark = pytest.mark.contract


def _idem() -> dict:
    return {"Idempotency-Key": uuid.uuid4().hex}


def _open_session(machine_client, runner_id, hello=None):
    """A live daemon session, so the start's assign frame delivers
    (``enqueue_for_runner`` raises ``RunnerOfflineError`` without one).
    The Hello reports the sample launch policy by default, as a runner
    that applies it does."""
    body = {"sample_policy": 1} if hello is None else hello
    response = machine_client.post(f"{DAEMON}/runners/{runner_id}/sessions/", json=body)
    assert response.status_code == 201, response.text


def _go_online(seeder, runner_id):
    seeder.db.execute(
        "UPDATE runner SET status = 'online', last_heartbeat_at = now() WHERE id = %s",
        (runner_id,),
    )


@pytest.fixture()
def sample_world(seeder, daemon_world, machine_flow, machine_client):
    """States + membership for the world's project, and a sweep of every
    row the sample start and its completion create there."""
    workspace_id = daemon_world["workspace"]["id"]
    project_id = daemon_world["project"]["id"]
    owner_id = daemon_world["owner"]["id"]
    backlog = seeder.create_state(workspace_id, project_id, name="Backlog", group="backlog")
    todo = seeder.create_state(workspace_id, project_id, name="Todo", group="unstarted")
    started = seeder.create_state(workspace_id, project_id, name="In Progress", group="started")
    done = seeder.create_state(workspace_id, project_id, name="Done", group="completed")
    seeder.create_project_member(workspace_id, project_id, owner_id, role=20)
    _open_session(machine_client, machine_flow["runner_id"])
    _go_online(seeder, machine_flow["runner_id"])
    world = {
        "project_id": project_id,
        "runner_id": machine_flow["runner_id"],
        "states": {"backlog": backlog, "todo": todo, "started": started, "done": done},
    }
    yield world
    db = seeder.db
    issues = "SELECT id FROM issues WHERE project_id = %s"
    runs = f"SELECT id FROM agent_run WHERE work_item_id IN ({issues})"
    db.execute(f"DELETE FROM issue_agent_ticker WHERE issue_id IN ({issues})", (project_id,))
    db.execute(f"DELETE FROM agent_run_event WHERE agent_run_id IN ({runs})", (project_id,))
    db.execute(f"DELETE FROM run_message_dedupe WHERE run_id IN ({runs})", (project_id,))
    db.execute(f"DELETE FROM agent_run_tool_call WHERE agent_run_id IN ({runs})", (project_id,))
    db.execute(f"DELETE FROM agent_run WHERE work_item_id IN ({issues})", (project_id,))
    db.execute("DELETE FROM issue_activities WHERE project_id = %s", (project_id,))
    db.execute(
        "UPDATE issue_comments SET description_id = NULL WHERE project_id = %s", (project_id,)
    )
    db.execute("DELETE FROM issue_comments WHERE project_id = %s", (project_id,))
    db.execute("DELETE FROM descriptions WHERE project_id = %s", (project_id,))
    db.execute("DELETE FROM issue_sequences WHERE project_id = %s", (project_id,))
    db.execute("DELETE FROM issues WHERE project_id = %s", (project_id,))


def _start(user_client, runner_id):
    return web_post(user_client, f"{WEB}/{runner_id}/sample/", {})


def _complete(seeder, machine_client, runner_id, run_id, done_payload):
    """Hand the run to the runner (as the matcher would) and complete it
    through the daemon endpoint, which runs the terminal hooks."""
    seeder.db.execute(
        "UPDATE agent_run SET status = 'assigned', runner_id = %s, assigned_at = now() "
        "WHERE id = %s",
        (runner_id, run_id),
    )
    accepted = machine_client.post(f"{DAEMON}/runs/{run_id}/accept/", json={})
    assert accepted.status_code == 200, accepted.text
    response = machine_client.post(
        f"{DAEMON}/runs/{run_id}/complete/",
        json={"done_payload": done_payload},
        headers=_idem(),
    )
    assert response.status_code == 200, response.text


def _sample_result(content=CONTENT, *, file_name=FILE_NAME, sha=None):
    return {
        "file_name": file_name,
        "content": content,
        "sha256": sha or hashlib.sha256(content.encode()).hexdigest(),
        "verified": True,
    }


def _issue_row(seeder, issue_id):
    return seeder.db.fetchone(
        "SELECT i.name, i.state_id, i.assigned_runner_id, i.assigned_pod_id, "
        "i.external_source, i.external_id, i.priority, i.created_via, "
        "i.completed_at, s.name AS state_name "
        "FROM issues i JOIN states s ON s.id = i.state_id WHERE i.id = %s",
        (issue_id,),
    )


def _comments(seeder, issue_id):
    return seeder.db.fetchall(
        "SELECT comment_html, speaker_type, speaker_label FROM issue_comments "
        "WHERE issue_id = %s AND deleted_at IS NULL ORDER BY created_at",
        (issue_id,),
    )


def test_start_creates_one_pinned_issue_and_run(
    user_client, sample_world, daemon_world, seeder
):
    runner_id = sample_world["runner_id"]
    response = _start(user_client, runner_id)
    assert response.status_code == 201, response.text
    body = response.json()
    assert list(body) == ["created", "issue", "run"]
    assert body["created"] is True
    issue = body["issue"]
    assert list(issue) == ["id", "project_id", "sequence_id", "name"]
    assert issue["project_id"] == sample_world["project_id"]
    assert issue["name"] == "Sample ticket: write hello-pidash.txt"
    assert isinstance(issue["sequence_id"], int)
    run = body["run"]
    assert run["work_item"] == issue["id"]
    assert run["pinned_runner"] == runner_id
    assert run["pin_kind"] == "dedicated"

    row = _issue_row(seeder, issue["id"])
    # A non-ticking state: the first visible backlog one.
    assert row["state_name"] == "Backlog"
    assert str(row["assigned_runner_id"]) == runner_id
    assert str(row["assigned_pod_id"]) == daemon_world["pod"]["id"]
    assert row["external_source"] == "pidash_sample"
    assert row["external_id"] == sample_world["project_id"]
    assert row["priority"] == "none"
    assert row["created_via"] is None
    assert row["completed_at"] is None
    stored = seeder.db.fetchone(
        "SELECT prompt, executor_kind, tool_plan, required_capabilities, trigger, run_config "
        "FROM agent_run WHERE id = %s",
        (run["id"],),
    )
    assert "Create a file named hello-pidash.txt" in stored["prompt"]
    assert stored["executor_kind"] == "local_runner"
    assert stored["tool_plan"] == {}
    assert stored["required_capabilities"] == []
    assert stored["trigger"] == "direct"
    assert stored["run_config"] == {
        "sample": {"file_name": FILE_NAME, "expected_content": CONTENT}
    }


def test_repeated_start_returns_the_run_in_flight(user_client, sample_world, seeder):
    runner_id = sample_world["runner_id"]
    first = _start(user_client, runner_id)
    assert first.status_code == 201, first.text
    second = _start(user_client, runner_id)
    assert second.status_code == 200, second.text
    assert second.json()["created"] is False
    assert second.json()["run"]["id"] == first.json()["run"]["id"]
    assert second.json()["issue"] == first.json()["issue"]
    count = seeder.db.fetchval(
        "SELECT count(*) FROM agent_run WHERE work_item_id = %s",
        (first.json()["issue"]["id"],),
    )
    assert count == 1


def test_verified_completion_posts_content_and_moves_to_done(
    user_client, machine_client, sample_world, seeder
):
    runner_id = sample_world["runner_id"]
    started = _start(user_client, runner_id).json()
    issue_id = started["issue"]["id"]
    run_id = started["run"]["id"]
    result = _sample_result()
    _complete(seeder, machine_client, runner_id, run_id, {"sample_result": result})

    row = _issue_row(seeder, issue_id)
    assert row["state_name"] == "Done"
    assert row["completed_at"] is not None
    comments = _comments(seeder, issue_id)
    assert [c["comment_html"] for c in comments] == [
        "<p>The sample passed. The runner checked <code>hello-pidash.txt</code> in its "
        "working directory and found:</p><pre><code>Hello from Open Dash!</code></pre>"
        f"<p>sha256: <code>{result['sha256']}</code></p>"
    ]
    assert comments[0]["speaker_type"] == "system"
    assert comments[0]["speaker_label"] == ""
    activity = seeder.db.fetchone(
        "SELECT verb, field, old_value, new_value, comment, old_identifier, new_identifier "
        "FROM issue_activities WHERE issue_id = %s AND field = 'state'",
        (issue_id,),
    )
    assert activity["verb"] == "updated"
    assert (activity["old_value"], activity["new_value"]) == ("Backlog", "Done")
    assert activity["comment"] == "updated the state to"
    assert str(activity["old_identifier"]) == sample_world["states"]["backlog"]["id"]
    assert str(activity["new_identifier"]) == sample_world["states"]["done"]["id"]

    # A start after the pass returns the passed run, not a new one.
    again = _start(user_client, runner_id)
    assert again.status_code == 200, again.text
    assert again.json()["run"]["id"] == run_id


@pytest.mark.parametrize(
    "done_payload, why",
    [
        (
            {"summary": "old runner"},
            "The runner did not report a checked result. Update the Open Dash CLI on the "
            "runner&#x27;s machine and run the sample again.",
        ),
        (
            {"sample_result": _sample_result("Something else")},
            "The reported file content is not the text the sample asked for.",
        ),
        (
            {"sample_result": _sample_result(file_name="other.txt")},
            "The runner reported a different file than the sample asked for.",
        ),
        (
            {"sample_result": _sample_result(sha="0" * 64)},
            "The reported checksum does not match the reported content.",
        ),
    ],
    ids=["no-result", "content", "file", "checksum"],
)
def test_unverified_completion_only_comments(
    user_client, machine_client, sample_world, seeder, done_payload, why
):
    runner_id = sample_world["runner_id"]
    started = _start(user_client, runner_id).json()
    issue_id = started["issue"]["id"]
    _complete(seeder, machine_client, runner_id, started["run"]["id"], done_payload)
    assert _issue_row(seeder, issue_id)["state_name"] == "Backlog"
    assert [c["comment_html"] for c in _comments(seeder, issue_id)] == [
        f"<p>The sample run finished, but its result could not be confirmed. {why}</p>"
    ]
    # Nothing passed, nothing in flight: the next start runs again on the
    # same issue.
    again = _start(user_client, runner_id)
    assert again.status_code == 201, again.text
    assert again.json()["issue"]["id"] == issue_id
    assert again.json()["run"]["id"] != started["run"]["id"]


@pytest.mark.parametrize(
    "setup, status, code",
    [
        ("UPDATE runner SET revoked_at = now() WHERE id = %s", 409, "runner_revoked"),
        ("UPDATE runner SET paused_at = now() WHERE id = %s", 409, "runner_paused"),
        ("UPDATE runner SET status = 'offline' WHERE id = %s", 409, "runner_offline"),
        (
            "UPDATE runner SET last_heartbeat_at = now() - interval '10 minutes' WHERE id = %s",
            409,
            "runner_offline",
        ),
    ],
    ids=["revoked", "paused", "offline", "stale-heartbeat"],
)
def test_start_refusals(user_client, sample_world, seeder, setup, status, code):
    runner_id = sample_world["runner_id"]
    seeder.db.execute(setup, (runner_id,))
    response = _start(user_client, runner_id)
    assert response.status_code == status, response.text
    assert list(response.json()) == ["error", "code"]
    assert response.json()["code"] == code
    assert (
        seeder.db.fetchval(
            "SELECT count(*) FROM issues WHERE project_id = %s", (sample_world["project_id"],)
        )
        == 0
    )


def test_start_on_busy_runner_with_fresh_heartbeat(user_client, sample_world, seeder):
    runner_id = sample_world["runner_id"]
    seeder.db.execute("UPDATE runner SET status = 'busy' WHERE id = %s", (runner_id,))
    response = _start(user_client, runner_id)
    assert response.status_code == 201, response.text


def test_start_needs_project_membership(user_client, sample_world, seeder):
    seeder.db.execute(
        "UPDATE project_members SET role = 5 WHERE project_id = %s",
        (sample_world["project_id"],),
    )
    response = _start(user_client, sample_world["runner_id"])
    assert response.status_code == 403, response.text
    assert response.json() == {
        "error": "you are not a member of the runner's project",
        "code": "not_project_member",
    }


def test_start_unknown_runner_is_404(user_client, sample_world):
    response = _start(user_client, str(uuid.uuid4()))
    assert response.status_code == 404, response.text
    assert response.json() == {"error": "runner not found", "code": "runner_not_found"}


def test_start_on_paused_runner_still_returns_the_run_in_flight(
    user_client, sample_world, seeder
):
    runner_id = sample_world["runner_id"]
    first = _start(user_client, runner_id)
    assert first.status_code == 201, first.text
    seeder.db.execute("UPDATE runner SET paused_at = now() WHERE id = %s", (runner_id,))
    second = _start(user_client, runner_id)
    assert second.status_code == 200, second.text
    assert second.json()["run"]["id"] == first.json()["run"]["id"]


def test_start_state_skips_hidden_states(user_client, sample_world, daemon_world, seeder):
    """``State.objects`` leaves out hidden states (NEWPIDASH-417): a hidden
    default backlog state is never the sample's start state."""
    hidden = seeder.create_state(
        daemon_world["workspace"]["id"],
        sample_world["project_id"],
        name="Hidden Backlog",
        group="backlog",
    )
    seeder.db.execute(
        'UPDATE states SET is_hidden = true, "default" = true WHERE id = %s', (hidden["id"],)
    )
    response = _start(user_client, sample_world["runner_id"])
    assert response.status_code == 201, response.text
    assert _issue_row(seeder, response.json()["issue"]["id"])["state_name"] == "Backlog"


def _second_runner(seeder, runner_id):
    """Another offline runner of the same owner in the same pod (a copy of
    the world's runner with fresh identity and no tokens)."""
    other = str(uuid.uuid4())
    columns = [
        row["column_name"]
        for row in seeder.db.fetchall(
            "SELECT column_name FROM information_schema.columns "
            "WHERE table_name = 'runner' AND table_schema = current_schema() "
            "ORDER BY ordinal_position"
        )
    ]
    override = {
        "id": "%s",
        "name": "%s",
        "status": "'offline'",
        "last_heartbeat_at": "NULL",
        "dev_machine_id": "NULL",
        "refresh_token_hash": "''",
        "refresh_token_fingerprint": "''",
        "previous_refresh_token_hash": "''",
        "enrollment_token_hash": "''",
        "enrollment_token_fingerprint": "''",
    }
    select = ", ".join(override.get(c, f'"{c}"') for c in columns)
    names = ", ".join(f'"{c}"' for c in columns)
    seeder.db.execute(
        f"INSERT INTO runner ({names}) SELECT {select} FROM runner WHERE id = %s",
        (other, f"sample-second-{other[:8]}", runner_id),
    )
    return {"id": other}


def test_start_on_another_runner_while_one_is_in_flight(
    user_client, sample_world, daemon_world, seeder
):
    first = _start(user_client, sample_world["runner_id"])
    assert first.status_code == 201, first.text
    other = _second_runner(seeder, sample_world["runner_id"])
    response = _start(user_client, other["id"])
    assert response.status_code == 409, response.text
    assert response.json() == {
        "error": "the sample is already running on another runner of this project; "
        "try again when it ends",
        "code": "sample_running_elsewhere",
    }
    seeder.db.execute("DELETE FROM runner WHERE id = %s", (other["id"],))


def test_another_runners_passed_run_is_not_reused(
    user_client, machine_client, sample_world, daemon_world, seeder
):
    runner_id = sample_world["runner_id"]
    started = _start(user_client, runner_id).json()
    _complete(
        seeder,
        machine_client,
        runner_id,
        started["run"]["id"],
        {"sample_result": _sample_result()},
    )
    other = _second_runner(seeder, sample_world["runner_id"])
    # The second runner has not passed: it needs a new run, and it is
    # offline, so the start is refused instead of answering with the
    # first runner's run.
    response = _start(user_client, other["id"])
    assert response.status_code == 409, response.text
    assert response.json()["code"] == "runner_offline"
    seeder.db.execute("DELETE FROM runner WHERE id = %s", (other["id"],))


def test_restart_puts_the_issue_back_in_its_start_state(
    user_client, machine_client, sample_world, seeder
):
    runner_id = sample_world["runner_id"]
    started = _start(user_client, runner_id).json()
    issue_id = started["issue"]["id"]
    _complete(seeder, machine_client, runner_id, started["run"]["id"], {"summary": "old"})
    seeder.db.execute(
        "UPDATE issues SET state_id = %s WHERE id = %s",
        (sample_world["states"]["started"]["id"], issue_id),
    )
    again = _start(user_client, runner_id)
    assert again.status_code == 201, again.text
    row = _issue_row(seeder, issue_id)
    assert row["state_name"] == "Backlog"
    assert row["completed_at"] is None
    activity = seeder.db.fetchone(
        "SELECT verb, old_value, new_value, comment, old_identifier, new_identifier "
        "FROM issue_activities WHERE issue_id = %s AND field = 'state'",
        (issue_id,),
    )
    assert (activity["old_value"], activity["new_value"]) == ("In Progress", "Backlog")
    assert activity["comment"] == "updated the state to"
    assert str(activity["old_identifier"]) == sample_world["states"]["started"]["id"]
    assert str(activity["new_identifier"]) == sample_world["states"]["backlog"]["id"]


def _arm_ticker(seeder, issue_id):
    """An armed clock row, as a ticking state leaves it."""
    seeder.db.execute(
        "INSERT INTO issue_agent_ticker (id, issue_id, user_disabled, used, enabled, "
        "next_run_at, disarm_reason, granted, pending_entry, pending_entry_free, "
        "pending_entry_trigger, waited, created_at, updated_at) "
        "VALUES (%s, %s, false, 0, true, now() + interval '1 hour', '', 0, false, false, "
        "'', 0, now(), now())",
        (str(uuid.uuid4()), issue_id),
    )


def _ticker(seeder, issue_id):
    return seeder.db.fetchone(
        "SELECT enabled, disarm_reason, next_run_at FROM issue_agent_ticker WHERE issue_id = %s",
        (issue_id,),
    )


def test_session_open_records_the_sample_policy(
    user_client, machine_client, sample_world, seeder
):
    runner_id = sample_world["runner_id"]
    policy = "SELECT dev_metadata -> 'sample_policy' FROM runner WHERE id = %s"
    assert seeder.db.fetchval(policy, (runner_id,)) == 1
    _open_session(machine_client, runner_id, hello={})
    assert seeder.db.fetchval(policy, (runner_id,)) is None


def test_start_on_a_runner_without_the_sample_policy_is_refused(
    user_client, machine_client, sample_world, seeder
):
    """A runner that predates the sample policy would ignore the ``sample``
    field and run the prompt under the operator's own agent config."""
    runner_id = sample_world["runner_id"]
    _open_session(machine_client, runner_id, hello={})
    _go_online(seeder, runner_id)
    response = _start(user_client, runner_id)
    assert response.status_code == 409, response.text
    assert response.json() == {
        "error": "the runner's Open Dash CLI is too old to run the sample safely; "
        "update it and try again",
        "code": "runner_outdated",
    }
    assert (
        seeder.db.fetchval(
            "SELECT count(*) FROM issues WHERE project_id = %s", (sample_world["project_id"],)
        )
        == 0
    )


def test_restart_from_a_ticking_state_disarms_the_ticker(
    user_client, machine_client, sample_world, seeder
):
    """The reset is an ``issue.save()``: leaving In Progress puts the clock
    to sleep, so the scheduler does not also pick the issue up."""
    runner_id = sample_world["runner_id"]
    started = _start(user_client, runner_id).json()
    issue_id = started["issue"]["id"]
    _complete(seeder, machine_client, runner_id, started["run"]["id"], {"summary": "old"})
    seeder.db.execute(
        "UPDATE issues SET state_id = %s WHERE id = %s",
        (sample_world["states"]["started"]["id"], issue_id),
    )
    _arm_ticker(seeder, issue_id)
    again = _start(user_client, runner_id)
    assert again.status_code == 201, again.text
    assert _issue_row(seeder, issue_id)["state_name"] == "Backlog"
    ticker = _ticker(seeder, issue_id)
    assert ticker["enabled"] is False
    assert ticker["disarm_reason"] == "left_ticking_state"
    assert ticker["next_run_at"] is None


def test_verified_completion_from_a_ticking_state_disarms_the_ticker(
    user_client, machine_client, sample_world, seeder
):
    runner_id = sample_world["runner_id"]
    started = _start(user_client, runner_id).json()
    issue_id = started["issue"]["id"]
    seeder.db.execute(
        "UPDATE issues SET state_id = %s WHERE id = %s",
        (sample_world["states"]["started"]["id"], issue_id),
    )
    _arm_ticker(seeder, issue_id)
    _complete(
        seeder,
        machine_client,
        runner_id,
        started["run"]["id"],
        {"sample_result": _sample_result()},
    )
    assert _issue_row(seeder, issue_id)["state_name"] == "Done"
    ticker = _ticker(seeder, issue_id)
    assert ticker["enabled"] is False
    assert ticker["disarm_reason"] == "left_ticking_state"


def test_restart_without_a_backlog_or_unstarted_state_keeps_the_state(
    user_client, machine_client, sample_world, seeder
):
    """``_initial_state`` is ``None`` without a visible backlog or unstarted
    state: a restart leaves the issue where it is (the default-state
    fallback belongs to ``Issue.save`` on create only)."""
    runner_id = sample_world["runner_id"]
    started = _start(user_client, runner_id).json()
    issue_id = started["issue"]["id"]
    _complete(
        seeder,
        machine_client,
        runner_id,
        started["run"]["id"],
        {"sample_result": _sample_result(sha="0" * 64)},
    )
    states = sample_world["states"]
    seeder.db.execute(
        "UPDATE issues SET state_id = %s WHERE id = %s", (states["done"]["id"], issue_id)
    )
    seeder.db.execute(
        "UPDATE states SET is_hidden = true WHERE id IN (%s, %s)",
        (states["backlog"]["id"], states["todo"]["id"]),
    )
    seeder.db.execute(
        'UPDATE states SET "default" = true WHERE id = %s', (states["started"]["id"],)
    )
    again = _start(user_client, runner_id)
    assert again.status_code == 201, again.text
    assert _issue_row(seeder, issue_id)["state_name"] == "Done"

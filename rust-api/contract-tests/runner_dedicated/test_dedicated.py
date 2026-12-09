"""Dedicated-runner backend contract (PDASHOSS01-297, design §18 rows).

The same suite must pass byte-for-byte against Django (the #3000
branch) and the Rust server (§17). Read: issue + project fields.
Write: E-code rejections. Dispatch: run-ai H-11 refusal, release-pin
H-13 refusal, cross-project pod-move refusal.
"""

from _harness.diffs import expect


def _issue_url(world, issue_id):
    return f"/api/workspaces/{world['ws']['slug']}/projects/{world['project']['id']}/issues/{issue_id}/"


def test_issue_detail_carries_dedicated_read_fields(admin_client, world, dedicated_issue, online_runner):
    resp = admin_client.get(_issue_url(world, world["issue1"]["id"]))
    assert resp.status_code == 200, resp.text[:500]
    body = resp.json()
    assert body["assigned_runner_id"] == online_runner["id"]
    detail = body["assigned_runner_detail"]
    assert detail["id"] == online_runner["id"]
    assert detail["name"] == online_runner["name"]


def test_issue_detail_plain_issue_has_null_runner(admin_client, world):
    resp = admin_client.get(_issue_url(world, world["issue2"]["id"]))
    assert resp.status_code == 200, resp.text[:500]
    assert resp.json()["assigned_runner_id"] is None


def test_project_carries_lost_action_default(admin_client, world):
    resp = admin_client.get(
        f"/api/workspaces/{world['ws']['slug']}/projects/{world['project']['id']}/"
    )
    assert resp.status_code == 200, resp.text[:500]
    assert resp.json()["dedicated_runner_lost_action"] == "fail_to_backlog"


def test_patch_assigns_runner(admin_client, world, online_runner):
    resp = admin_client.patch(
        _issue_url(world, world["issue2"]["id"]),
        json={"assigned_runner_id": online_runner["id"], "assigned_pod_id": world["pod"]["id"]},
    )
    assert resp.status_code in (200, 204), resp.text[:500]


def test_patch_runner_wrong_project_rejected(admin_client, world, other_project_runner):
    resp = admin_client.patch(
        _issue_url(world, world["issue2"]["id"]),
        json={"assigned_runner_id": other_project_runner["id"]},
    )
    assert resp.status_code == 400, resp.text[:500]
    # DRF field-error shape: ErrorDetail renders as its string; the
    # E-code is carried in the unit tests, the wire is the detail.
    assert resp.json()["assigned_runner"][0] == "runner is in a different project"


def test_patch_foreign_runner_rejected(admin_client, world, foreign_runner):
    resp = admin_client.patch(
        _issue_url(world, world["issue2"]["id"]),
        json={"assigned_runner_id": foreign_runner["id"]},
    )
    assert resp.status_code == 400, resp.text[:500]
    assert resp.json()["assigned_runner"][0] == "runner not found"


def test_run_ai_refuses_offline_dedicated(admin_client, world, dedicated_issue, offline_runner):
    # Point the issue at the OFFLINE runner: H-11 refuses the human run.
    assign = admin_client.patch(
        _issue_url(world, world["issue1"]["id"]),
        json={"assigned_runner_id": offline_runner["id"], "assigned_pod_id": world["pod"]["id"]},
    )
    assert assign.status_code in (200, 204), assign.text[:500]
    resp = admin_client.post(
        "/api/runners/runs/",
        json={"triggered_by": "run_ai", "work_item": world["issue1"]["id"]},
    )
    assert resp.status_code == 409, resp.text[:500]
    assert resp.json()["reason"] == "assigned_runner_offline"
    assert resp.json()["options"] == ["pod_once", "change_runner"]


def test_run_ai_queues_behind_busy_dedicated(admin_client, seeder, world, online_runner):
    # PDASHOSS01-419: a busy runner with a fresh heartbeat is online
    # (design §11.1 "Busy is not unavailable"): the person's run is
    # queued for it, not refused as assigned_runner_offline.
    assign = admin_client.patch(
        _issue_url(world, world["issue1"]["id"]),
        json={"assigned_runner_id": online_runner["id"], "assigned_pod_id": world["pod"]["id"]},
    )
    assert assign.status_code in (200, 204), assign.text[:500]
    seeder.db.execute(
        "UPDATE runner SET status='busy', last_heartbeat_at=now() WHERE id=%s",
        (online_runner["id"],),
    )
    # It is working on another issue right now.
    seeder.create_daemon_run(
        world["admin"]["id"], world["ws"]["id"], world["pod"]["id"], online_runner["id"], status="running"
    )
    resp = admin_client.post(
        "/api/runners/runs/",
        json={"triggered_by": "run_ai", "work_item": world["issue1"]["id"]},
    )
    assert resp.status_code == 201, resp.text[:500]
    # The server created this run; track it so teardown removes it before
    # the runner, issue, pod and workspace it references.
    seeder.track.add("agent_run", resp.json()["id"])
    assert resp.json()["dispatch_wait"]["reason"] == "runner_busy"
    run = seeder.db.fetchone(
        "SELECT status, pinned_runner_id FROM agent_run WHERE id = %s",
        (resp.json()["id"],),
    )
    assert run["status"] == "queued"
    assert str(run["pinned_runner_id"]) == online_runner["id"]


def test_release_pin_refused_for_dedicated(admin_client, world, dedicated_run, online_runner):
    resp = admin_client.post(f"/api/runners/runs/{dedicated_run['id']}/release-pin/")
    assert resp.status_code == 409, resp.text[:500]
    body = resp.json()
    assert body["code"] == "dedicated_pin_not_releasable"
    assert online_runner["name"] in body["error"]
    assert "dr-pod" in body["error"]


def test_merge_moves_dedicated_assignment(admin_client, world, merge_world):
    resp = admin_client.post(
        f"/api/v1/runner/dev-machines/{merge_world['source_id']}/merge-into/",
        json={"target_dev_machine_id": merge_world["target_id"]},
    )
    assert resp.status_code == 200, resp.text[:500]
    assert resp.json()["collisions"] == [
        {"revoked_runner_id": merge_world["loser_id"],
         "survivor_runner_id": merge_world["survivor_id"]}
    ]
    body = admin_client.get(_issue_url(world, world["issue1"]["id"])).json()
    assert body["assigned_runner_id"] == merge_world["survivor_id"]
    assert body["assigned_pod_id"] == merge_world["pod_b_id"]


def test_merge_repoints_queued_same_pod(admin_client, world, merge_world, merge_run):
    resp = admin_client.post(
        f"/api/v1/runner/dev-machines/{merge_world['source_id']}/merge-into/",
        json={"target_dev_machine_id": merge_world["target_id"]},
    )
    assert resp.status_code == 200, resp.text[:500]
    body = admin_client.get(f"/api/runners/runs/{merge_run['id']}/").json()
    assert body["pinned_runner"] == str(merge_world["survivor_id"])


def test_fallback_moves_to_default_pod(admin_client, world, pod2, doomed_runner, online_runner):
    """§13.1 fall_back step 2: with no eligible runner in the issue's own
    pod, revoking the dedicated runner moves the issue to the project's
    default pod (which has an eligible runner) and clears the assignment.
    PDASHOSS01-362: the Rust must check the pod branch (pod_once), not the
    still-set dedicated pin, or step 2 never fires."""
    assign = admin_client.patch(
        _issue_url(world, world["issue1"]["id"]),
        json={"assigned_runner_id": doomed_runner["id"], "assigned_pod_id": pod2["id"]},
    )
    assert assign.status_code in (200, 204), assign.text[:500]
    lost = admin_client.patch(
        f"/api/workspaces/{world['ws']['slug']}/projects/{world['project']['id']}/",
        json={"dedicated_runner_lost_action": "fall_back"},
    )
    assert lost.status_code in (200, 204), lost.text[:500]
    revoke = admin_client.post(f"/api/runners/{doomed_runner['id']}/revoke/", json={})
    assert revoke.status_code == 200, revoke.text[:500]
    body = admin_client.get(_issue_url(world, world["issue1"]["id"])).json()
    assert body["assigned_runner_id"] is None
    assert body["assigned_pod_id"] == world["pod"]["id"]


def test_lost_action_rejects_unknown_choice(admin_client, world):
    """Django ChoiceField parity: an unknown dedicated_runner_lost_action
    is a 400 field error, not silently stored (PDASHOSS01-362)."""
    resp = admin_client.patch(
        f"/api/workspaces/{world['ws']['slug']}/projects/{world['project']['id']}/",
        json={"dedicated_runner_lost_action": "bogus"},
    )
    assert resp.status_code == 400, resp.text[:500]
    assert resp.json()["dedicated_runner_lost_action"] == [
        '"bogus" is not a valid choice.'
    ]


def test_cross_project_pod_move_refused(admin_client, world, dedicated_issue, online_runner, project2, seeder):
    seeder.create_pod(world["ws"]["id"], project2["id"], name="dr-pod2")
    pods = admin_client.get(f"/api/runners/pods/?project={project2['id']}")
    assert pods.status_code == 200, pods.text[:500]
    pod2 = pods.json()[0]
    resp = admin_client.patch(
        f"/api/runners/{online_runner['id']}/",
        json={"pod": pod2["id"]},
    )
    # DIFF-71: Rust fixes a runner's project at registration, so any
    # cross-project pod move is refused, dedicated issues or not (#3399).
    # Django refuses this one only because the runner still has a
    # dedicated issue.
    assert resp.status_code == expect("DIFF-71", django=409, rust=400), resp.text[:500]
    assert resp.json()["code"] == expect(
        "DIFF-71", django="runner_has_assigned_issues", rust="runner_project_fixed"
    )


def test_dedicated_wait_counts_borrowable_pin_ahead(admin_client, seeder, world, online_runner):
    # PDASHOSS01-419 / §10.2: after a dedicated run the runner owes one
    # shared run, and another busy runner's locality pin is shared work it
    # would borrow, so the next dedicated run reports one run ahead.
    w = (world["admin"]["id"], world["ws"]["id"], world["pod"]["id"])
    mine = online_runner["id"]
    busy = seeder.enroll_runner(*w, "dr-busy-token")["id"]
    seeder.db.execute("UPDATE runner SET status='busy', last_heartbeat_at=now() WHERE id=%s", (busy,))
    seeder.create_daemon_run(*w, busy, status="running")
    served = seeder.create_daemon_run(*w, mine, status="completed")["id"]
    seeder.db.execute(
        "UPDATE agent_run SET pinned_runner_id=%s, pin_kind='dedicated', assigned_at=now() - interval '1 minute' "
        "WHERE id=%s",
        (mine, served),
    )
    waiting = seeder.create_daemon_run(*w, mine, status="queued")["id"]
    seeder.db.execute(
        "UPDATE agent_run SET runner_id=NULL, pinned_runner_id=%s, pin_kind='dedicated' WHERE id=%s",
        (mine, waiting),
    )
    borrowable = seeder.create_daemon_run(*w, busy, status="queued")["id"]
    seeder.db.execute(
        "UPDATE agent_run SET runner_id=NULL, pinned_runner_id=%s, pin_kind='locality' WHERE id=%s",
        (busy, borrowable),
    )
    body = admin_client.get(f"/api/runners/runs/{waiting}/").json()
    assert body["dispatch_wait"]["runs_ahead"] == 1, body.get("dispatch_wait")
    assert body["dispatch_wait"]["reason"] == "runner_busy"


def _dedicated_after_dedicated_run(seeder, w, mine):
    """``mine`` last served a dedicated run; its next one is queued."""
    served = seeder.create_daemon_run(*w, mine, status="completed")["id"]
    seeder.db.execute(
        "UPDATE agent_run SET pinned_runner_id=%s, pin_kind='dedicated', assigned_at=now() - interval '1 minute' "
        "WHERE id=%s",
        (mine, served),
    )
    waiting = seeder.create_daemon_run(*w, mine, status="queued")["id"]
    seeder.db.execute(
        "UPDATE agent_run SET runner_id=NULL, pinned_runner_id=%s, pin_kind='dedicated' WHERE id=%s",
        (mine, waiting),
    )
    return waiting


def _borrowable_pin(seeder, w, busy, creator_id):
    seeder.db.execute("UPDATE runner SET status='busy', last_heartbeat_at=now() WHERE id=%s", (busy,))
    seeder.create_daemon_run(*w, busy, status="running")
    borrowable = seeder.create_daemon_run(creator_id, w[1], w[2], busy, status="queued")["id"]
    seeder.db.execute(
        "UPDATE agent_run SET runner_id=NULL, pinned_runner_id=%s, pin_kind='locality' WHERE id=%s",
        (busy, borrowable),
    )
    return borrowable


def test_pinned_only_dedicated_wait_skips_borrowable_pin(admin_client, seeder, world, online_runner):
    # PDASHOSS01-425: a pinned_only runner never borrows, so another busy
    # runner's locality pin is not the shared run it serves first.
    w = (world["admin"]["id"], world["ws"]["id"], world["pod"]["id"])
    mine = online_runner["id"]
    seeder.db.execute("UPDATE runner SET pod_dispatch='pinned_only' WHERE id=%s", (mine,))
    busy = seeder.enroll_runner(*w, "dr-busy-token")["id"]
    waiting = _dedicated_after_dedicated_run(seeder, w, mine)
    _borrowable_pin(seeder, w, busy, world["admin"]["id"])
    body = admin_client.get(f"/api/runners/runs/{waiting}/").json()
    assert body["dispatch_wait"]["runs_ahead"] == 0, body.get("dispatch_wait")
    assert body["dispatch_wait"]["reason"] == "dispatching"


def test_dedicated_wait_skips_pin_the_runner_may_not_use(admin_client, seeder, world, online_runner):
    # PDASHOSS01-425: a borrowable pin that fails the dedicated runner's
    # usage rule (another user's run on a private runner) is not ahead.
    w = (world["admin"]["id"], world["ws"]["id"], world["pod"]["id"])
    mine = online_runner["id"]
    busy = seeder.enroll_runner(world["foreign"]["id"], w[1], w[2], "dr-busy-token")["id"]
    waiting = _dedicated_after_dedicated_run(seeder, w, mine)
    _borrowable_pin(seeder, w, busy, world["foreign"]["id"])
    body = admin_client.get(f"/api/runners/runs/{waiting}/").json()
    assert body["dispatch_wait"]["runs_ahead"] == 0, body.get("dispatch_wait")
    assert body["dispatch_wait"]["reason"] == "dispatching"

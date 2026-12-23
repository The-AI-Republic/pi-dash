"""Dispatch on signal: entering / moving between / leaving ticking states.

Phase registry pinned here: started→"In Progress", review→"In Review",
test→"In Test" (literal names only); pool default 10, cadence 10800 s.
"""

from _harness import broker_redis as broker, db, world
from _harness.db import get_database_url


def _issue_state(issue_id):
    # Trunk db returns raw UUIDs (no str-ify): normalize for str comparisons.
    return str(db.fetchone(get_database_url(), "SELECT state_id FROM issues WHERE id=%s", (issue_id,))["state_id"])


def _ticker(issue_id):
    return db.fetchone(get_database_url(), "SELECT * FROM issue_agent_ticker WHERE issue_id=%s", (issue_id,))


def test_enter_bucket_arms_ticker_without_runner_dispatch(api_client):
    """Backlog → In Progress (human): clock arms, no run without a pod.

    No pod exists, so dispatch stops at `no-pod-available`: the issue stays
    In Progress, the ticker is enabled with a fresh `next_run_at`, and no
    AgentRun row appears.
    """
    w, client = api_client
    issue = world.make_issue(w, "enter", "Backlog")
    assert _ticker(issue) is None

    before_runs = db.fetchone(get_database_url(), "SELECT count(*) AS n FROM agent_run")["n"]
    r = client.patch_issue(w.workspace_slug, w.project_id, issue,
                           {"state": w.states["In Progress"]["id"]})
    assert r.status_code == 200, r.text

    assert _issue_state(issue) == w.states["In Progress"]["id"]
    tick = _ticker(issue)
    assert tick is not None
    assert tick["enabled"] is True
    assert tick["disarm_reason"] == ""
    assert tick["next_run_at"] is not None
    assert tick["used"] == 0
    assert db.fetchone(get_database_url(), "SELECT count(*) AS n FROM agent_run")["n"] == before_runs


def test_enter_bucket_keeps_human_move_when_pod_has_no_runner(api_client):
    """Backlog → In Progress (human) with a runnerless default pod.

    PDASHOSS01-366 (#3274): an explicit human state change is preserved.
    The preflight finds no eligible runner, so the issue stays In Progress
    (no bounce to Backlog), a system comment explains why, the ticker is
    disarmed with `left_ticking_state` so the next tick stays calm, and no
    AgentRun is created.
    """
    w, client = api_client
    world.make_pod(w.workspace_id, w.project_id, is_default=True)
    issue = world.make_issue(w, "bounce", "Backlog")

    comments_before = db.fetchone(get_database_url(), 
        "SELECT count(*) AS n FROM issue_comments WHERE issue_id=%s", (issue,))["n"]
    r = client.patch_issue(w.workspace_slug, w.project_id, issue,
                           {"state": w.states["In Progress"]["id"]})
    assert r.status_code == 200, r.text

    assert _issue_state(issue) == w.states["In Progress"]["id"]
    tick = _ticker(issue)
    assert tick is not None
    assert tick["enabled"] is False
    assert tick["disarm_reason"] == "left_ticking_state"
    assert tick["next_run_at"] is None
    assert db.fetchone(get_database_url(),
        "SELECT count(*) AS n FROM agent_run WHERE work_item_id=%s", (issue,))["n"] == 0
    comments = db.fetchall(get_database_url(), 
        "SELECT comment_html FROM issue_comments WHERE issue_id=%s ORDER BY created_at",
        (issue,))
    assert len(comments) == comments_before + 1
    assert "no eligible runner" in comments[-1]["comment_html"]


def test_enter_bucket_counts_pod_member_engine(api_client):
    """#2903: a pod-member engine alone in the pod defeats the tick
    preflight — the issue stays In Progress, the ticker arms, no bounce."""
    w, client = api_client
    pod = world.make_pod(w.workspace_id, w.project_id, is_default=True)
    machine = world.uid()
    db.execute(
        get_database_url(),
        """INSERT INTO dev_machine
           (id, owner_id, host_label, visibility, provisioning, last_seen_at, label, created_at,
            updated_at)
           VALUES (%s,%s,%s,0,'manual',now(),'',now(),now())""",
        (machine, w.user_id, "eng-bucket"),
    )
    engine = world.make_online_runner(w.user_id, w.workspace_id, pod)
    db.execute(
        get_database_url(),
        """UPDATE runner SET provisioning='desktop_bundled',
           pod_dispatch='pod_member', dev_machine_id=%s, status='online',
           last_heartbeat_at=now() WHERE id=%s""",
        (machine, engine),
    )
    db.execute(
        get_database_url(),
        "INSERT INTO runner_session (id, runner_id, protocol_version,"
        " created_at, last_seen_at, revoked_at, revoked_reason)"
        " VALUES (%s,%s,4,now(),now(),NULL,'')",
        (world.uid(), engine),
    )
    issue = world.make_issue(w, "engbucket", "Backlog")

    r = client.patch_issue(w.workspace_slug, w.project_id, issue,
                           {"state": w.states["In Progress"]["id"]})
    assert r.status_code == 200, r.text

    assert _issue_state(issue) == w.states["In Progress"]["id"]
    tick = _ticker(issue)
    assert tick is not None
    assert tick["enabled"] is True


def test_move_between_rooms_retimes_clock(api_client):
    """In Progress → In Review (human, no active run): still no pod, no run,
    clock stays armed and `next_run_at` moves to now + the review cadence."""
    w, client = api_client
    issue = world.make_issue(w, "move", "In Progress")
    world.set_ticker(issue)

    r = client.patch_issue(w.workspace_slug, w.project_id, issue,
                           {"state": w.states["In Review"]["id"]})
    assert r.status_code == 200, r.text

    assert _issue_state(issue) == w.states["In Review"]["id"]
    tick = _ticker(issue)
    assert tick["enabled"] is True
    assert tick["next_run_at"] is not None
    assert db.fetchone(get_database_url(), 
        "SELECT count(*) AS n FROM agent_run WHERE work_item_id=%s", (issue,))["n"] == 0


def test_leave_bucket_disarms_and_keeps_pool(api_client):
    """In Progress → Done: the clock goes dormant, `next_run_at` cleared,
    budget counters untouched."""
    w, client = api_client
    issue = world.make_issue(w, "leave", "In Progress")
    world.set_ticker(issue, used=3, granted=0, waited=0)

    r = client.patch_issue(w.workspace_slug, w.project_id, issue,
                           {"state": w.states["Done"]["id"]})
    assert r.status_code == 200, r.text

    tick = _ticker(issue)
    assert tick["enabled"] is False
    assert tick["disarm_reason"] == "left_ticking_state"
    assert tick["next_run_at"] is None
    assert (tick["used"], tick["granted"], tick["waited"]) == (3, 0, 0)


def test_non_trigger_state_creates_no_ticker(api_client):
    """Backlog → Unstarted: not a delegation trigger, clock untouched."""
    w, client = api_client
    issue = world.make_issue(w, "notrigger", "Backlog")

    r = client.patch_issue(w.workspace_slug, w.project_id, issue,
                           {"state": w.states["Unstarted"]["id"]})
    assert r.status_code == 200, r.text
    assert _ticker(issue) is None


# ---------------------------------------------------------------------------
# PIDASHCONV-1216: entering/leaving the bucket from the web (app-tier) surface
# and the v1 create path, with an eligible runner so the entry run is created.
# ---------------------------------------------------------------------------


def _web_base(w):
    return f"/api/workspaces/{w.workspace_slug}/projects/{w.project_id}"


def _issue_run(issue_id):
    return db.fetchone(
        get_database_url(),
        "SELECT status, trigger FROM agent_run WHERE work_item_id=%s "
        "ORDER BY created_at DESC LIMIT 1",
        (issue_id,),
    )


def _runner_world(w):
    """A default pod with one online runner owned by the issue creator."""
    pod = world.make_pod(w.workspace_id, w.project_id, is_default=True)
    world.make_online_runner(w.user_id, w.workspace_id, pod)
    return pod


def test_web_enter_bucket_arms_ticker_and_creates_queued_run(web_client):
    """Web PATCH Backlog → In Progress with an eligible runner: the ticker
    arms (enabled, next_run_at) and a QUEUED/assigned state-transition run
    appears for the issue (PIDASHCONV-1216)."""
    w, client = web_client
    _runner_world(w)
    issue = world.make_issue(w, "webenter", "Backlog")
    assert _ticker(issue) is None

    r = client.patch(
        f"{_web_base(w)}/issues/{issue}/",
        json={"state": w.states["In Progress"]["id"]},
    )
    assert r.status_code == 204, r.text

    assert _issue_state(issue) == w.states["In Progress"]["id"]
    tick = _ticker(issue)
    assert tick is not None
    assert tick["enabled"] is True
    assert tick["next_run_at"] is not None
    run = _issue_run(issue)
    assert run is not None, "entry run was not created"
    assert run["status"] in ("queued", "assigned")
    assert run["trigger"] == "state_transition"


def test_v1_enter_bucket_creates_queued_run(api_client):
    """v1 PATCH Backlog → In Progress with an eligible runner: ticker arms and
    the entry run is created (PIDASHCONV-1216)."""
    w, client = api_client
    _runner_world(w)
    issue = world.make_issue(w, "v1enter", "Backlog")

    r = client.patch_issue(
        w.workspace_slug, w.project_id, issue, {"state": w.states["In Progress"]["id"]}
    )
    assert r.status_code == 200, r.text

    tick = _ticker(issue)
    assert tick is not None
    assert tick["enabled"] is True
    assert tick["next_run_at"] is not None
    run = _issue_run(issue)
    assert run is not None, "entry run was not created"
    assert run["status"] in ("queued", "assigned")
    assert run["trigger"] == "state_transition"


def test_v1_create_directly_in_progress_creates_queued_run(api_client):
    """v1 POST create directly in In Progress: the new row has no prior state,
    so the fire arms the clock and creates the entry run (PIDASHCONV-1216)."""
    w, client = api_client
    _runner_world(w)

    r = client.client.post(
        f"/api/v1/workspaces/{w.workspace_slug}/projects/{w.project_id}/work-items/",
        json={"name": "v1-create-in-progress", "state": w.states["In Progress"]["id"]},
    )
    assert r.status_code == 201, r.text
    issue = r.json()["id"]

    tick = _ticker(issue)
    assert tick is not None
    assert tick["enabled"] is True
    assert tick["next_run_at"] is not None
    run = _issue_run(issue)
    assert run is not None, "entry run was not created"
    assert run["status"] in ("queued", "assigned")
    assert run["trigger"] == "state_transition"


def test_web_leave_bucket_disarms(web_client):
    """Web PATCH In Progress → Done disarms the ticker (left_ticking_state)."""
    w, client = web_client
    issue = world.make_issue(w, "webleave", "In Progress")
    world.set_ticker(issue, used=3, granted=0, waited=0)

    r = client.patch(
        f"{_web_base(w)}/issues/{issue}/", json={"state": w.states["Done"]["id"]}
    )
    assert r.status_code == 204, r.text

    tick = _ticker(issue)
    assert tick["enabled"] is False
    assert tick["disarm_reason"] == "left_ticking_state"
    assert tick["next_run_at"] is None
    assert (tick["used"], tick["granted"], tick["waited"]) == (3, 0, 0)


def test_v1_leave_bucket_disarms(api_client):
    """v1 PATCH In Progress → Done disarms the ticker (left_ticking_state)."""
    w, client = api_client
    issue = world.make_issue(w, "v1leave", "In Progress")
    world.set_ticker(issue, used=3, granted=0, waited=0)

    r = client.patch_issue(
        w.workspace_slug, w.project_id, issue, {"state": w.states["Done"]["id"]}
    )
    assert r.status_code == 200, r.text

    tick = _ticker(issue)
    assert tick["enabled"] is False
    assert tick["disarm_reason"] == "left_ticking_state"
    assert tick["next_run_at"] is None
    assert (tick["used"], tick["granted"], tick["waited"]) == (3, 0, 0)


def test_web_enter_bucket_keeps_human_move_without_runner(web_client):
    """Web PATCH Backlog → In Progress with a runnerless pod: PDASHOSS01-366
    (#3274) keeps the human-chosen state, comments, disarms the ticker and
    creates no AgentRun."""
    w, client = web_client
    world.make_pod(w.workspace_id, w.project_id, is_default=True)
    issue = world.make_issue(w, "webbounce", "Backlog")

    comments_before = db.fetchone(
        get_database_url(),
        "SELECT count(*) AS n FROM issue_comments WHERE issue_id=%s",
        (issue,),
    )["n"]
    r = client.patch(
        f"{_web_base(w)}/issues/{issue}/",
        json={"state": w.states["In Progress"]["id"]},
    )
    assert r.status_code == 204, r.text

    assert _issue_state(issue) == w.states["In Progress"]["id"]
    tick = _ticker(issue)
    assert tick is not None
    assert tick["enabled"] is False
    assert tick["disarm_reason"] == "left_ticking_state"
    assert db.fetchone(
        get_database_url(),
        "SELECT count(*) AS n FROM agent_run WHERE work_item_id=%s",
        (issue,),
    )["n"] == 0
    comments = db.fetchall(
        get_database_url(),
        "SELECT comment_html FROM issue_comments WHERE issue_id=%s ORDER BY created_at",
        (issue,),
    )
    assert len(comments) == comments_before + 1
    assert "no eligible runner" in comments[-1]["comment_html"]

"""Coverage for the web issue write surface (I-05 / UOP-20).

Pins today's Rust behaviour for web ``PATCH .../issues/<pk>/`` and
``PUT .../issues/<pk>/`` (plus the create-path quirks the same handler
carries): every row of design §5.3 and every PB- row citing the handler.
No production change — this is the coverage PR that lands before the
write-pilot code PRs.
"""

from __future__ import annotations

import json
import threading
import time
import uuid

import pytest
from _harness.auth import authed_client

from app_issues.conftest import NOW

ISSUE_TASK = "pi_dash.bgtasks.issue_activities_task.issue_activity"
MODEL_TASK = "pi_dash.bgtasks.webhook_task.model_activity"
VERSION_TASK = "pi_dash.bgtasks.issue_description_version_task.issue_description_version_task"
RECENT_VISIT_TASK = "pi_dash.bgtasks.recent_visited_task.recent_visited_task"

NOT_RUNNER_MESSAGE = (
    "Only the issue's creator and assignees can do this in this project. "
    "Ask the creator to assign you, or ask a project admin to change the "
    "project's 'Who can run issues' setting."
)
NOT_RUNNER_BODY = {"error": NOT_RUNNER_MESSAGE, "reason": "not_issue_runner"}
FORBIDDEN = {"error": "You don't have the required permissions."}
SERVER_ERROR = {"error": "Something went wrong please try again later"}
STATE_INVALID = {"non_field_errors": ["State is not valid please pass a valid state_id"]}
PARENT_INVALID = {
    "non_field_errors": ["Parent is not valid issue_id please pass a valid issue_id"]
}
ESTIMATE_INVALID = {
    "non_field_errors": ["Estimate point is not valid please pass a valid estimate_point_id"]
}
KEY_ERROR = {"error": "The required key does not exist."}
EXECUTOR_UNKNOWN = {"agent_executor": ["unknown agent executor"]}
SYNC_LOCKED = {
    "name": [
        "This field is synced from a Git provider and is read-only. "
        "Unbind the project's repository to edit."
    ]
}
POD_DIFFERENT = {"assigned_pod_id": ["pod is in a different project"]}
POD_REASSIGN = {"assigned_pod_id": ["cannot reassign pod while the issue has an active run"]}
RUNNER_ACTIVE = {
    "assigned_runner": [
        "the issue has an active run; changes take effect on the next run"
    ]
}

# IssueCreateSerializer's 43-key representation (PUT 200 body).
PUT_KEYS = [
    "id", "state_id", "parent_id", "assigned_pod_id", "assigned_runner_id",
    "project_id", "workspace_id", "created_at", "updated_at", "deleted_at",
    "point", "name", "description_json", "description_html",
    "description_stripped", "description_binary", "priority",
    "complexity_score", "start_date", "target_date", "sequence_id",
    "sort_order", "completed_at", "archived_at", "is_draft",
    "external_source", "external_id", "git_work_branch", "created_via",
    "agent_executor", "work_type", "created_by", "updated_by", "project",
    "workspace", "parent", "state", "estimate_point", "type",
    "assignees", "labels", "assignee_ids", "label_ids",
]


def _base(ws, pid):
    return f"/api/workspaces/{ws}/projects/{pid}"


def _iurl(seed, iid, project=None, ws=None):
    return f"{_base(ws or seed['ws_slug'], project or seed['project'])}/issues/{iid}/"


def _create(client, seed, **payload):
    payload.setdefault("name", f"Cov {uuid.uuid4().hex[:8]}")
    response = client.post(
        f"{_base(seed['ws_slug'], seed['project'])}/issues/", json=payload
    )
    assert response.status_code == 201, response.text
    return response.json()["id"]


def _get(client, seed, iid):
    response = client.get(_iurl(seed, iid))
    assert response.status_code == 200, response.text
    return response.json()


def _cleanup_issue(client, seed, iid, project=None):
    try:
        client.delete(_iurl(seed, iid, project=project))
    except Exception:
        pass


# --- rust_job_queue helpers -------------------------------------------------


def _queue_baseline(db_conn):
    with db_conn.cursor() as cur:
        cur.execute("SELECT to_regclass('public.rust_job_queue')")
        if cur.fetchone()[0] is None:
            return 0
        cur.execute("SELECT COALESCE(MAX(id), 0) FROM rust_job_queue")
        return cur.fetchone()[0]


def _rows_since(db_conn, baseline):
    with db_conn.cursor() as cur:
        cur.execute("SELECT to_regclass('public.rust_job_queue')")
        if cur.fetchone()[0] is None:
            return []
        cur.execute(
            "SELECT task, args, kwargs FROM rust_job_queue"
            " WHERE id > %s ORDER BY id",
            (baseline,),
        )
        out = []
        for task, args, kwargs in cur.fetchall():
            if not isinstance(args, list):
                args = json.loads(args)
            if not isinstance(kwargs, dict):
                kwargs = json.loads(kwargs)
            out.append({"task": task, "args": args, "kwargs": kwargs})
        return out


def _rows_for_task(db_conn, baseline, task, issue_id=None):
    out = []
    for row in _rows_since(db_conn, baseline):
        if row["task"] != task:
            continue
        if issue_id is not None and str(row["kwargs"].get("issue_id")) != str(issue_id):
            continue
        out.append(row)
    return out


# --- execution-target helpers ----------------------------------------------


def _insert_pod(db_conn, ws, project, name):
    pod_id = str(uuid.uuid4())
    with db_conn.cursor() as cur:
        cur.execute(
            "INSERT INTO pod (id, name, description, is_default,"
            " workspace_id, project_id, created_at, updated_at)"
            " VALUES (%s,%s,'',false,%s,%s,%s,%s)",
            (pod_id, name, ws, project, NOW, NOW),
        )
    return pod_id


def _insert_runner(db_conn, ws, pod_id, owner_id, name):
    runner_id = str(uuid.uuid4())
    with db_conn.cursor() as cur:
        cur.execute(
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
            (runner_id, owner_id, ws, pod_id, name),
        )
    return runner_id


def _insert_run(db_conn, ws, owner_id, pod_id, issue_id, status="running"):
    run_id = str(uuid.uuid4())
    with db_conn.cursor() as cur:
        cur.execute(
            "INSERT INTO agent_run (id, workspace_id, owner_id, created_by_id,"
            " pod_id, work_item_id, status, prompt, trigger, executor_kind,"
            " run_config, required_capabilities, thread_id, agent_metadata,"
            " tool_plan, usage, dispatch_attempts, error_details,"
            " failure_reason, llm_model, cancel_reason, phase_kind,"
            " pin_kind, created_at)"
            " VALUES (%s,%s,%s,%s,%s,%s,%s,'','human','local_runner',"
            "'{}','[]','{}','{}','{}','{}',0,'{}','','','','','locality',%s)",
            (run_id, ws, owner_id, owner_id, pod_id, issue_id, status, NOW),
        )
    return run_id


def _cleanup_exec(db_conn, *, runs=(), runners=(), pods=()):
    with db_conn.cursor() as cur:
        for rid in runs:
            cur.execute("DELETE FROM agent_run WHERE id = %s", (rid,))
        for rid in runners:
            cur.execute("DELETE FROM runner WHERE id = %s", (rid,))
        for pid in pods:
            cur.execute("DELETE FROM pod WHERE id = %s", (pid,))


def _insert_estimate(db_conn, ws, project):
    est_id, pt_id = str(uuid.uuid4()), str(uuid.uuid4())
    with db_conn.cursor() as cur:
        cur.execute(
            "INSERT INTO estimates (id, workspace_id, project_id, name, description,"
            " type, last_used, created_at, updated_at)"
            " VALUES (%s,%s,%s,'ep-est','','points', false, now(), now())",
            (est_id, ws, project),
        )
        cur.execute(
            'INSERT INTO estimate_points (id, workspace_id, project_id, estimate_id,'
            ' "key", description, value, created_at, updated_at)'
            " VALUES (%s,%s,%s,%s,1,'','1',now(),now())",
            (pt_id, ws, project, est_id),
        )
    return est_id, pt_id


# --- web PATCH / PUT basics -------------------------------------------------


def test_patch_204_has_no_content_type(clients, seed):
    """PB-0287: a 204 carries no Content-Type header and an empty body."""
    admin = clients["admin"]
    iid = _create(admin, seed)
    try:
        response = admin.patch(_iurl(seed, iid), json={"name": "Renamed"})
        assert response.status_code == 204, response.text
        assert response.content == b""
        assert "content-type" not in {k.lower() for k in response.headers}
        assert _get(admin, seed, iid)["name"] == "Renamed"
    finally:
        _cleanup_issue(admin, seed, iid)


def test_put_shape_and_validation(clients, seed, db_conn):
    """PUT returns the 43-key create representation and its context-less
    validation quirks (PB-0290, PB-0291)."""
    admin = clients["admin"]
    iid = _create(admin, seed, name="Put target", priority="high")
    url = _iurl(seed, iid)
    est_id, pt_id = _insert_estimate(db_conn, seed["ws"], seed["project"])
    try:
        ok = admin.put(url, json={"name": "Put renamed"})
        assert ok.status_code == 200, ok.text
        body = ok.json()
        assert list(body) == PUT_KEYS
        assert body["id"] == iid
        assert body["name"] == "Put renamed"
        assert body["priority"] == "high"
        assert body["project_id"] == seed["project"]
        assert body["project"] == seed["project"]
        assert body["workspace_id"] == seed["ws"]
        assert body["workspace"] == seed["ws"]
        assert body["state_id"] == seed["state_backlog"]
        assert body["state"] == seed["state_backlog"]
        assert body["assignees"] == []
        assert body["labels"] == []
        assert body["assignee_ids"] == []
        assert body["label_ids"] == []
        assert _get(admin, seed, iid)["name"] == "Put renamed"

        missing = admin.put(url, json={})
        assert missing.status_code == 400
        assert missing.json() == {"name": ["This field is required."]}

        for payload, expected in (
            ({"name": "x", "state_id": seed["state_backlog"]}, STATE_INVALID),
            ({"name": "x", "parent_id": seed["issue1"]}, PARENT_INVALID),
            ({"name": "x", "estimate_point": pt_id}, ESTIMATE_INVALID),
            ({"name": "x", "assignee_ids": [seed["member"]]}, KEY_ERROR),
        ):
            response = admin.put(url, json=payload)
            assert response.status_code == 400, payload
            assert response.json() == expected, payload
    finally:
        _cleanup_issue(admin, seed, iid)
        with db_conn.cursor() as cur:
            cur.execute("DELETE FROM estimate_points WHERE id = %s", (pt_id,))
            cur.execute("DELETE FROM estimates WHERE id = %s", (est_id,))


def test_put_gate_matches_patch(clients, seed):
    """PB-0289 / DIFF-82: PUT carries the same role gate as PATCH."""
    guest = clients["guest"]
    ws, pid = seed["ws_slug"], seed["project"]
    for method in ("patch", "put"):
        response = getattr(guest, method)(
            f"{_base(ws, pid)}/issues/{seed['issue1']}/", json={"name": "g"}
        )
        assert response.status_code == 403, method
        assert response.json() == FORBIDDEN, method


def test_put_label_ids_are_ignored(clients, seed):
    """PB-0292 / DIFF-96: PUT ignores the label_ids input, so the existing
    labels stay; the response renders the saved labels and echoes the raw
    label_ids."""
    admin = clients["admin"]
    created = admin.post(
        f"{_base(seed['ws_slug'], seed['project'])}/issues/",
        json={"name": "Label put", "label_ids": [seed["label1"]]},
    )
    assert created.status_code == 201, created.text
    iid = created.json()["id"]
    try:
        body = _get(admin, seed, iid)
        assert body["label_ids"] == [seed["label1"]]
        response = admin.put(
            _iurl(seed, iid), json={"name": "Label put v2", "label_ids": [seed["label2"]]}
        )
        assert response.status_code == 200, response.text
        put_body = response.json()
        assert put_body["labels"] == [seed["label1"]]
        assert put_body["label_ids"] == [seed["label2"]]
        assert _get(admin, seed, iid)["label_ids"] == [seed["label1"]]
    finally:
        _cleanup_issue(admin, seed, iid)


def test_patch_ignores_created_by(clients, seed):
    """DR-24: web ignores `created_by` on update (creator stays)."""
    admin, member = clients["admin"], clients["member"]
    iid = _create(admin, seed)
    try:
        response = admin.patch(_iurl(seed, iid), json={"created_by": seed["guest"]})
        assert response.status_code == 204, response.text
        assert _get(admin, seed, iid)["created_by"] == seed["admin"]
        # A guest-created seeded issue keeps its creator too.
        response = admin.patch(
            _iurl(seed, seed["j2"], project=seed["project2"]),
            json={"created_by": seed["member"]},
        )
        assert response.status_code == 204, response.text
        detail = admin.get(
            _iurl(seed, seed["j2"], project=seed["project2"])
        ).json()
        assert detail["created_by"] == seed["guest"]
    finally:
        _cleanup_issue(admin, seed, iid)


def test_validation_runs_before_web_run_policy_gate(clients, seed):
    """DR-10 / DIFF-93: the shared operation checks the run-policy gate
    before field validation, so a non-runner's state move is refused 403
    even when the same body has an invalid field."""
    member = clients["member"]
    url = _iurl(seed, seed["issue2"])
    both = member.patch(
        url, json={"state_id": seed["state_done"], "priority": "bogus"}
    )
    assert both.status_code == 403, both.text
    assert both.json() == NOT_RUNNER_BODY
    gated = member.patch(url, json={"state_id": seed["state_done"]})
    assert gated.status_code == 403, gated.text
    assert gated.json() == NOT_RUNNER_BODY
    assert _get(clients["admin"], seed, seed["issue2"])["state_id"] == seed["state_backlog"]


def test_web_ignores_run_header_for_work_type_and_state(clients, seed, db_conn):
    """DR-01/02: web ignores `X-Pi-Dash-Run-Id`; no work-type lock and no
    own-issue-run refusal (the creator's state move succeeds)."""
    admin = clients["admin"]
    iid = _create(admin, seed)
    pod_id = _insert_pod(db_conn, seed["ws"], seed["project"], "web-hdr-pod")
    run_id = _insert_run(db_conn, seed["ws"], seed["admin"], pod_id, iid)
    try:
        with db_conn.cursor() as cur:
            cur.execute(
                "UPDATE issues SET state_id = %s WHERE id = %s",
                (
                    seed["state_backlog"],
                    iid,
                ),
            )
        headers = {"X-Pi-Dash-Run-Id": run_id}
        response = admin.patch(
            _iurl(seed, iid),
            headers=headers,
            json={"work_type": "general", "state_id": seed["state_done"]},
        )
        assert response.status_code == 204, response.text
        detail = _get(admin, seed, iid)
        assert detail["work_type"] == "general"
        assert detail["state_id"] == seed["state_done"]
    finally:
        _cleanup_issue(admin, seed, iid)
        _cleanup_exec(db_conn, runs=[run_id], pods=[pod_id])


def test_missing_issue_unreadable_body(clients, seed):
    """DR-11 / DIFF-94: the shared update resolves the issue before parsing
    the body, so a missing issue answers its endpoint 404 before an
    unsupported media type or malformed JSON is parsed."""
    admin = clients["admin"]
    ws, pid = seed["ws_slug"], seed["project"]
    missing = str(uuid.uuid4())
    p_url = f"{_base(ws, pid)}/issues/{missing}/"
    put_url = f"{_base(ws, pid)}/issues/{missing}/"
    unreadable = [
        (b"plain", {"Content-Type": "text/plain"}),
        (b"{bad", {"Content-Type": "application/json"}),
    ]
    for content, headers in unreadable:
        resp = admin.patch(p_url, content=content, headers=headers)
        assert resp.status_code == 404, resp.text
        assert resp.json() == {"error": "Issue not found"}
    # Readable body on a missing issue: the same 404.
    resp = admin.patch(p_url, json={"name": "x"})
    assert resp.status_code == 404
    assert resp.json() == {"error": "Issue not found"}
    for content, headers in unreadable:
        resp = admin.put(put_url, content=content, headers=headers)
        assert resp.status_code == 404, resp.text
        assert resp.json() == {"detail": "No Issue matches the given query."}
    resp = admin.put(put_url, json={"name": "x"})
    assert resp.status_code == 404
    assert resp.json() == {"detail": "No Issue matches the given query."}


def test_patch_form_and_json_activity_jobs(clients, seed, db_conn):
    """A form body and a JSON body with the same labels emit the same
    activity task payloads (issue_activity, model_activity, version)."""
    admin = clients["admin"]
    iid_json = _create(admin, seed, name="Act JSON")
    iid_form = _create(admin, seed, name="Act Form")
    try:
        baseline = _queue_baseline(db_conn)
        json_resp = admin.patch(
            _iurl(seed, iid_json), json={"label_ids": [seed["label2"]]}
        )
        assert json_resp.status_code == 204, json_resp.text
        json_rows = _rows_since(db_conn, baseline)
        json_base = baseline
        baseline = _queue_baseline(db_conn)
        form_resp = admin.patch(
            _iurl(seed, iid_form), data={"label_ids": seed["label2"]}
        )
        assert form_resp.status_code == 204, form_resp.text
        form_rows = _rows_since(db_conn, baseline)

        def pick(rows, task, issue_id):
            out = [
                row["kwargs"]
                for row in rows
                if row["task"] == task
                and str(
                    row["kwargs"].get("issue_id", row["kwargs"].get("model_id"))
                )
                == str(issue_id)
            ]
            assert len(out) == 1, (task, rows)
            return out[0]

        for task in (ISSUE_TASK, MODEL_TASK, VERSION_TASK):
            a = pick(json_rows, task, iid_json)
            b = pick(form_rows, task, iid_form)
            if task == ISSUE_TASK:
                assert json.loads(a["requested_data"]) == {
                    "label_ids": [seed["label2"]]
                }
                assert json.loads(b["requested_data"]) == {
                    "label_ids": [seed["label2"]]
                }
            elif task == MODEL_TASK:
                assert a["requested_data"] == {"label_ids": [seed["label2"]]}
                assert b["requested_data"] == {"label_ids": [seed["label2"]]}
        assert _get(admin, seed, iid_json)["label_ids"] == [seed["label2"]]
        assert _get(admin, seed, iid_form)["label_ids"] == [seed["label2"]]
        assert json_rows and form_rows
    finally:
        _cleanup_issue(admin, seed, iid_json)
        _cleanup_issue(admin, seed, iid_form)


def test_put_emits_no_activity_tasks(clients, seed, db_conn):
    """PUT has no activity/version enqueues (its activity differs from PATCH)."""
    admin = clients["admin"]
    iid = _create(admin, seed, name="No act put")
    try:
        baseline = _queue_baseline(db_conn)
        response = admin.put(_iurl(seed, iid), json={"name": "No act put v2"})
        assert response.status_code == 200, response.text
        rows = _rows_since(db_conn, baseline)
        for task in (ISSUE_TASK, MODEL_TASK, VERSION_TASK):
            assert not _rows_for_task(db_conn, baseline, task, iid), (
                task,
                rows,
            )
    finally:
        _cleanup_issue(admin, seed, iid)


def test_validation_error_order_and_dates(clients, seed):
    """DR-09/DR-26: field errors follow the field table order; the dates
    rule is the first non-field rule and fires only after the field pass."""
    admin = clients["admin"]
    url = _iurl(seed, seed["issue2"])
    both = admin.patch(url, json={"priority": "bogus", "name": ""})
    assert both.status_code == 400, both.text
    body = both.json()
    assert list(body) == ["name", "priority"]
    assert body == {
        "name": ["This field may not be blank."],
        "priority": ['"bogus" is not a valid choice.'],
    }
    dates = admin.patch(
        url, json={"start_date": "2026-02-01", "target_date": "2026-01-01"}
    )
    assert dates.status_code == 400, dates.text
    assert dates.json() == {"non_field_errors": ["Start date cannot exceed target date"]}
    with_field = admin.patch(
        url,
        json={
            "start_date": "2026-02-01",
            "target_date": "2026-01-01",
            "priority": "bogus",
        },
    )
    assert with_field.status_code == 400
    assert with_field.json() == {"priority": ['"bogus" is not a valid choice.']}


def test_unknown_keys_ignored_and_self_parent(clients, seed):
    """PB-0283 unknown keys are ignored; PB-0307 self-parent PATCH is 204."""
    admin = clients["admin"]
    iid = _create(admin, seed)
    try:
        resp = admin.patch(
            _iurl(seed, iid), json={"name": "Known", "bogus_key": "ignored"}
        )
        assert resp.status_code == 204, resp.text
        assert _get(admin, seed, iid)["name"] == "Known"
        resp = admin.patch(_iurl(seed, iid), json={"parent_id": iid})
        assert resp.status_code == 204, resp.text
        assert _get(admin, seed, iid)["parent_id"] == iid
    finally:
        _cleanup_issue(admin, seed, iid)


def test_create_ported_quirks(clients, seed, db_conn):
    """PB-0278/0279/0280/0281/0282/0286 create-path quirks."""
    admin = clients["admin"]
    ws, pid = seed["ws_slug"], seed["project"]
    base = f"{_base(ws, pid)}/issues/"
    draft_id = ordered_id = es_id = None
    try:
        # PB-0278: draft create 500s after persisting the row and its activity.
        with db_conn.cursor() as cur:
            cur.execute(
                "SELECT COALESCE(MAX(sequence), 0) FROM issue_sequences"
                " WHERE project_id = %s AND deleted_at IS NULL",
                (seed["project"],),
            )
            seq_before = cur.fetchone()[0]
            cur.execute(
                "SELECT COALESCE(MAX(sort_order), 0) FROM issues"
                " WHERE project_id = %s AND deleted_at IS NULL"
                " AND state_id = %s",
                (seed["project"], seed["state_backlog"]),
            )
            sort_before = float(cur.fetchone()[0])
        baseline = _queue_baseline(db_conn)
        draft_name = f"Draft cov {uuid.uuid4().hex[:8]}"
        draft = admin.post(base, json={"name": draft_name, "is_draft": True})
        assert draft.status_code == 500, draft.text
        assert draft.json() == SERVER_ERROR
        with db_conn.cursor() as cur:
            cur.execute(
                "SELECT id, is_draft, state_id, sort_order FROM issues"
                " WHERE name = %s AND deleted_at IS NULL",
                (draft_name,),
            )
            rows = cur.fetchall()
            assert len(rows) == 1 and rows[0][1] is True
            draft_id = rows[0][0]
            draft_state = rows[0][2]
            draft_sort = float(rows[0][3])
        assert _rows_for_task(db_conn, baseline, ISSUE_TASK, draft_id)
        # PB-0279/0280: explicit sequence_id and sort_order are overwritten on
        # create (sequence = max(issue_sequences)+1, sort = sibling max + 10000).
        with db_conn.cursor() as cur:
            cur.execute(
                "SELECT COALESCE(MAX(sort_order), 0) FROM issues"
                " WHERE project_id = %s AND deleted_at IS NULL"
                " AND state_id = %s",
                (seed["project"], seed["state_backlog"]),
            )
            expected_sort = float(cur.fetchone()[0]) + 10000.0
        created = admin.post(
            base,
            json={"name": "Ordered cov", "sequence_id": 99, "sort_order": 7.5},
        )
        assert created.status_code == 201, created.text
        body = created.json()
        ordered_id = body["id"]
        assert body["sequence_id"] == seq_before + 2  # draft consumed +1
        assert body["sort_order"] == expected_sort, (sort_before, draft_sort, draft_state)
        with db_conn.cursor() as cur:
            cur.execute(
                "SELECT sequence_id, sort_order FROM issues WHERE id = %s", (ordered_id,)
            )
            stored = cur.fetchone()
            assert stored == (seq_before + 2, expected_sort)
        # No siblings in the target state: sort_order survives, sequence does not.
        empty_state = admin.post(
            base,
            json={
                "name": "No siblings",
                "state_id": seed["state_cancelled"],
                "sequence_id": 98,
                "sort_order": 7.5,
            },
        )
        assert empty_state.status_code == 201, empty_state.text
        es_body = empty_state.json()
        es_id = es_body["id"]
        assert es_body["sort_order"] == 7.5
        assert es_body["sequence_id"] == seq_before + 3

        # PB-0281: empty agent_executor is accepted by the field pass and 400s
        # in validate() with the unknown-executor message.
        bad_exec = admin.post(base, json={"name": "Bad exec", "agent_executor": ""})
        assert bad_exec.status_code == 400, bad_exec.text
        assert bad_exec.json() == EXECUTOR_UNKNOWN
        bad_patch = admin.patch(_iurl(seed, ordered_id), json={"agent_executor": ""})
        assert bad_patch.status_code == 400
        assert bad_patch.json() == EXECUTOR_UNKNOWN

        # PB-0282: description_binary input is silently dropped.
        binary = admin.patch(
            _iurl(seed, ordered_id), json={"description_binary": "aGVsbG8="}
        )
        assert binary.status_code == 204, binary.text
        with db_conn.cursor() as cur:
            cur.execute(
                "SELECT description_binary FROM issues WHERE id = %s", (ordered_id,)
            )
            assert cur.fetchone()[0] is None

        # PB-0286: completed_at input is discarded on PATCH and PUT.
        for method, code in (("patch", 204), ("put", 200)):
            response = getattr(admin, method)(
                _iurl(seed, ordered_id),
                json={"name": "Completed discard", "completed_at": "2026-01-02T03:04:05Z"},
            )
            assert response.status_code == code, response.text
            detail = _get(admin, seed, ordered_id)
            assert detail["completed_at"] is None
    finally:
        for iid in (ordered_id, es_id):
            if iid:
                _cleanup_issue(admin, seed, iid)
        if draft_id:
            with db_conn.cursor() as cur:
                cur.execute(
                    "DELETE FROM issue_sequences WHERE issue_id = %s", (draft_id,)
                )
                cur.execute("DELETE FROM issues WHERE id = %s", (draft_id,))
        with db_conn.cursor() as cur:
            cur.execute(
                "DELETE FROM issues WHERE project_id = %s AND name = %s",
                (seed["project"], "Bad exec"),
            )


def test_create_completed_at_and_timezone_rendering(clients, seed, db_conn):
    """PB-0284/PB-0286: create without state_id keeps completed_at; the
    create row shifts only created_at/updated_at to the user's timezone,
    leaving completed_at UTC; detail renders every datetime in user tz."""
    admin = clients["admin"]
    created_id = None
    try:
        with db_conn.cursor() as cur:
            cur.execute(
                "UPDATE users SET user_timezone = 'Asia/Kolkata' WHERE id = %s",
                (seed["admin"],),
            )
        response = admin.post(
            f"{_base(seed['ws_slug'], seed['project'])}/issues/",
            json={"name": "TZ create", "completed_at": "2026-01-02T03:04:05Z"},
        )
        assert response.status_code == 201, response.text
        body = response.json()
        created_id = body["id"]
        assert body["created_at"].endswith("+05:30")
        assert body["updated_at"].endswith("+05:30")
        assert body["completed_at"] == "2026-01-02T03:04:05Z"
        detail = _get(admin, seed, created_id)
        assert detail["completed_at"] == "2026-01-02T08:34:05+05:30"
        assert detail["created_at"].endswith("+05:30")
    finally:
        with db_conn.cursor() as cur:
            cur.execute(
                "UPDATE users SET user_timezone = 'UTC' WHERE id = %s",
                (seed["admin"],),
            )
        if created_id:
            _cleanup_issue(admin, seed, created_id)


def test_expand_sub_issues_500_enqueues_visit(clients, seed, db_conn):
    """PB-0285: GET `?expand=sub_issues` 500s while the recent-visit task
    still fires."""
    admin = clients["admin"]
    baseline = _queue_baseline(db_conn)
    response = admin.get(f"{_iurl(seed, seed['issue1'])}?expand=sub_issues")
    assert response.status_code == 500, response.text
    assert response.json() == SERVER_ERROR
    visits = _rows_since(db_conn, baseline)
    assert any(row["task"] == RECENT_VISIT_TASK for row in visits), visits


def test_bulk_delete_coercion_and_distinct_count(clients, seed, db_conn):
    """PB-0288: bulk delete coerces int/bool/None/braced/urn ids and counts
    distinct rows."""
    admin = clients["admin"]
    iid = _create(admin, seed, name="Bulk A")
    other = _create(admin, seed, name="Bulk B")
    try:
        payload = {
            "issue_ids": [1, True, None, "{" + iid + "}", "urn:uuid:" + iid, iid]
        }
        response = admin.request(
            "DELETE",
            f"{_base(seed['ws_slug'], seed['project'])}/bulk-delete-issues/",
            json=payload,
        )
        assert response.status_code == 200, response.text
        assert response.json() == {"message": "1 issues were deleted"}
        assert admin.get(_iurl(seed, iid)).status_code == 404
        assert admin.get(_iurl(seed, other)).status_code == 200
    finally:
        _cleanup_issue(admin, seed, other)
        _cleanup_issue(admin, seed, iid)


def test_git_sync_lock(clients, seed, db_conn):
    """DR-05: web locks name/description for a git-synced issue; other fields
    stay writable."""
    admin = clients["admin"]
    iid = _create(admin, seed, name="Synced issue", external_source="github")
    account_id = str(uuid.uuid4())
    repo_id = str(uuid.uuid4())
    binding_id = str(uuid.uuid4())
    sync_id = str(uuid.uuid4())
    try:
        with db_conn.cursor() as cur:
            cur.execute(
                """INSERT INTO git_provider_accounts
                   (id, provider, host_url, auth_type, external_account_id,
                    external_account_login, display_name, capabilities,
                    credential_config, status, verified_at, last_check_error,
                    metadata, workspace_id, created_at, updated_at)
                   VALUES (%s,'github','https://github.com','pat',%s,%s,%s,
                           '{}','{}','connected',now(),'', '{}',%s,now(),now())""",
                (account_id, f"contract:{account_id[:8]}", "contract-octocat",
                 "contract-octocat", seed["ws"]),
            )
            cur.execute(
                """INSERT INTO git_repositories
                   (id, provider, host_url, external_id, namespace, name, full_name,
                    web_url, clone_url_http, clone_url_ssh, default_branch,
                    is_private, metadata, created_at, updated_at)
                   VALUES (%s,'github','https://github.com',%s,'contract-owner',
                           'repo','contract-owner/repo',
                           'https://github.com/contract-owner/repo',
                           'https://github.com/contract-owner/repo.git',
                           'git@github.com:contract-owner/repo.git',
                           'main',false,'{}',now(),now())""",
                (repo_id, f"contract:{repo_id[:8]}"),
            )
            cur.execute(
                """INSERT INTO git_repository_bindings
                   (id, project_id, workspace_id, repository_id, provider_account_id,
                    actor_id, created_by_id, updated_by_id, is_sync_enabled,
                    clone_auth_mode, last_sync_error, metadata, created_at, updated_at)
                   VALUES (%s,%s,%s,%s,%s,%s,%s,%s,false,'public','','{}',
                           now(),now())""",
                (binding_id, seed["project"], seed["ws"], repo_id, account_id,
                 seed["admin"], seed["admin"], seed["admin"]),
            )
            cur.execute(
                """INSERT INTO git_issue_syncs
                   (id, binding_id, issue_id, project_id, workspace_id, provider,
                    external_id, external_iid, web_url, remote_state, metadata,
                    deleted_at, created_at, updated_at)
                   VALUES (%s,%s,%s,%s,%s,'github','e1','1',
                           'https://github.com/contract-owner/repo/issues/1',
                           'open','{}',NULL,now(),now())""",
                (sync_id, binding_id, iid, seed["project"], seed["ws"]),
            )
        locked = admin.patch(_iurl(seed, iid), json={"name": "Changed"})
        assert locked.status_code == 400, locked.text
        assert locked.json() == SYNC_LOCKED
        allowed = admin.patch(_iurl(seed, iid), json={"priority": "low"})
        assert allowed.status_code == 204, allowed.text
        detail = _get(admin, seed, iid)
        assert detail["name"] == "Synced issue"
        assert detail["priority"] == "low"
    finally:
        with db_conn.cursor() as cur:
            cur.execute("DELETE FROM git_issue_syncs WHERE id = %s", (sync_id,))
            cur.execute("DELETE FROM git_repository_bindings WHERE id = %s", (binding_id,))
            cur.execute("DELETE FROM git_repositories WHERE id = %s", (repo_id,))
            cur.execute("DELETE FROM git_provider_accounts WHERE id = %s", (account_id,))
        _cleanup_issue(admin, seed, iid)


def test_pod_reassign_rule_and_response_agrees_with_get(clients, seed, db_conn):
    """DR-06/DR-21 / DIFF-92 + reassignment agreement: web refuses any pod
    change while a run is active, a first assignment included; the response
    agrees with the next GET."""
    admin = clients["admin"]
    iid = _create(admin, seed, name="Pod target")
    pod1 = _insert_pod(db_conn, seed["ws"], seed["project"], "pod-one")
    pod2 = _insert_pod(db_conn, seed["ws"], seed["project"], "pod-two")
    other_pod = _insert_pod(db_conn, seed["ws"], seed["project2"], "pod-other")
    runner_id = _insert_runner(db_conn, seed["ws"], pod1, seed["admin"], "runner-one")
    run_id = _insert_run(db_conn, seed["ws"], seed["admin"], pod1, iid)
    try:
        # Other-project pod is refused.
        wrong = admin.patch(_iurl(seed, iid), json={"assigned_pod_id": other_pod})
        assert wrong.status_code == 400, wrong.text
        assert wrong.json() == POD_DIFFERENT
        # Any pod change while a run is active is refused, a first
        # assignment included.
        assign = admin.patch(_iurl(seed, iid), json={"assigned_pod_id": pod1})
        assert assign.status_code == 400, assign.text
        assert assign.json() == POD_REASSIGN
        assert _get(admin, seed, iid)["assigned_pod_id"] is None
        # Assigning a runner while the run is active is refused (E8).
        runner_assign = admin.patch(
            _iurl(seed, iid), json={"assigned_runner_id": runner_id}
        )
        assert runner_assign.status_code == 400, runner_assign.text
        assert runner_assign.json() == RUNNER_ACTIVE
        assert _get(admin, seed, iid)["assigned_runner_id"] is None
        # After the run completes, a first pod assignment works and GET agrees.
        with db_conn.cursor() as cur:
            cur.execute(
                "UPDATE agent_run SET status = 'completed' WHERE id = %s", (run_id,)
            )
        assigned = admin.patch(_iurl(seed, iid), json={"assigned_pod_id": pod1})
        assert assigned.status_code == 204, assigned.text
        assert _get(admin, seed, iid)["assigned_pod_id"] == pod1
        # While a run is active, changing or clearing an existing pod is refused.
        with db_conn.cursor() as cur:
            cur.execute(
                "UPDATE agent_run SET status = 'running' WHERE id = %s", (run_id,)
            )
        for value in (pod2, None):
            refused = admin.patch(_iurl(seed, iid), json={"assigned_pod_id": value})
            assert refused.status_code == 400, refused.text
            assert refused.json() == POD_REASSIGN
        # After the run completes, reassignment works and GET agrees.
        with db_conn.cursor() as cur:
            cur.execute(
                "UPDATE agent_run SET status = 'completed' WHERE id = %s", (run_id,)
            )
        moved = admin.patch(_iurl(seed, iid), json={"assigned_pod_id": pod2})
        assert moved.status_code == 204, moved.text
        detail = _get(admin, seed, iid)
        assert detail["assigned_pod_id"] == pod2
        # Assigning a runner re-points the pod to the runner's pod; the PUT
        # response agrees with the following GET.
        runner_set = admin.patch(
            _iurl(seed, iid), json={"assigned_runner_id": runner_id}
        )
        assert runner_set.status_code == 204, runner_set.text
        detail = _get(admin, seed, iid)
        assert detail["assigned_pod_id"] == pod1
        assert detail["assigned_runner_id"] == runner_id
        # An explicit runner on PUT re-reads the applied row, so the
        # response agrees with the following GET (the runner's pod wins).
        put = admin.put(
            _iurl(seed, iid),
            json={
                "name": "Pod target",
                "assigned_pod_id": pod2,
                "assigned_runner_id": runner_id,
            },
        )
        assert put.status_code == 200, put.text
        put_body = put.json()
        assert put_body["assigned_runner_id"] == runner_id
        detail = _get(admin, seed, iid)
        assert detail["assigned_pod_id"] == put_body["assigned_pod_id"]
        assert detail["assigned_runner_id"] == put_body["assigned_runner_id"] == runner_id
    finally:
        with db_conn.cursor() as cur:
            cur.execute(
                "UPDATE issues SET assigned_pod_id = NULL, assigned_runner_id = NULL"
                " WHERE id = %s",
                (iid,),
            )
        _cleanup_issue(admin, seed, iid)
        _cleanup_exec(db_conn, runs=[run_id], runners=[runner_id], pods=[pod1, pod2, other_pod])


def test_external_dup_guard_absent_on_web(clients, seed, db_conn):
    """DR-04 / DIFF-91: the external-id duplicate guard now applies on web:
    the second issue with the same source and id answers 409 carrying the
    patched issue's id and the write does not land."""
    admin = clients["admin"]
    first = _create(admin, seed, name="Ext A")
    second = _create(admin, seed, name="Ext B")
    try:
        resp = admin.patch(
            _iurl(seed, first),
            json={"external_source": "github", "external_id": "DUP-1"},
        )
        assert resp.status_code == 204, resp.text
        resp = admin.patch(
            _iurl(seed, second),
            json={"external_source": "github", "external_id": "DUP-1"},
        )
        assert resp.status_code == 409, resp.text
        assert resp.json() == {
            "error": "Issue with the same external id and external source already exists",
            "id": second,
        }
        with db_conn.cursor() as cur:
            cur.execute(
                "SELECT external_id, external_source FROM issues WHERE id = %s",
                (second,),
            )
            assert cur.fetchone() == (None, None)
    finally:
        _cleanup_issue(admin, seed, first)
        _cleanup_issue(admin, seed, second)


def test_moved_issue_not_written_through_old_project_path(clients, seed):
    """DR-14: after a move the issue is only writable under the new project."""
    admin = clients["admin"]
    iid = _create(admin, seed, name="Move target")
    old_url = _iurl(seed, iid)
    new_url = _iurl(seed, iid, project=seed["project2"])
    try:
        move = admin.post(
            f"{_base(seed['ws_slug'], seed['project'])}/work-items/{iid}/move/",
            json={"project": "IS2"},
        )
        assert move.status_code == 200, move.text
        assert move.json()["project_id"] == seed["project2"]
        old = admin.patch(old_url, json={"name": "Through old path"})
        assert old.status_code == 404, old.text
        assert old.json() == {"error": "Issue not found"}
        assert admin.get(new_url).json()["name"] == "Move target"
        new = admin.patch(new_url, json={"name": "Through new path"})
        assert new.status_code == 204, new.text
        assert admin.get(new_url).json()["name"] == "Through new path"
    finally:
        _cleanup_issue(admin, seed, iid, project=seed["project2"])


def test_concurrent_updates_lose_one_write(clients, seed, db_conn, base_url):
    """DR-12 / DIFF-95: the shared operation locks the issue row, so two
    concurrent PATCHes to different fields both take effect."""
    ws, pid = seed["ws_slug"], seed["project"]
    admin = clients["admin"]
    iid = _create(admin, seed, name="Concurrency start", priority="high")
    func = f"is_conc_{uuid.uuid4().hex[:8]}"
    trg = f"{func}_trg"
    with db_conn.cursor() as cur:
        cur.execute(
            f"CREATE OR REPLACE FUNCTION {func}() RETURNS trigger AS $$ "
            "BEGIN IF NEW.name = 'Concurrency A' THEN PERFORM pg_sleep(0.8); "
            "END IF; RETURN NEW; END; $$ LANGUAGE plpgsql"
        )
        cur.execute(
            f"CREATE TRIGGER {trg} BEFORE UPDATE ON issues FOR EACH ROW "
            f"EXECUTE FUNCTION {func}()"
        )
    try:
        results = {}

        def first():
            with authed_client(base_url, seed["sessions"]["admin"]) as client:
                results["a"] = client.patch(
                    _iurl(seed, iid), json={"name": "Concurrency A"}
                ).status_code

        def second():
            with authed_client(base_url, seed["sessions"]["admin"]) as client:
                results["b"] = client.patch(
                    _iurl(seed, iid), json={"priority": "low"}
                ).status_code

        ta = threading.Thread(target=first)
        ta.start()
        time.sleep(0.2)
        tb = threading.Thread(target=second)
        tb.start()
        ta.join(10)
        tb.join(10)
        assert results == {"a": 204, "b": 204}, results
        detail = _get(admin, seed, iid)
        assert detail["priority"] == "low"
        assert detail["name"] == "Concurrency A"
    finally:
        with db_conn.cursor() as cur:
            cur.execute(f"DROP TRIGGER IF EXISTS {trg} ON issues")
            cur.execute(f"DROP FUNCTION IF EXISTS {func}()")
        _cleanup_issue(admin, seed, iid)


# --- I-05: project reference precedence -------------------------------------


def test_patch_and_put_project_ref_denies_before_lookup(clients, seed):
    """I-05: PATCH/PUT authorize against the URL project before any project
    or issue lookup. An unknown workspace slug or a missing/foreign project
    UUID answers the 403 allow body (no 404 existence oracle); a project
    identifier miss keeps its 404 Project not found; and the issue creator
    still passes the creator gate on a missing or foreign project UUID
    before the issue lookup 404s."""
    member = clients["member"]
    admin = clients["admin"]  # creator of issue1
    iid = seed["issue1"]
    unknown_slug = f"no-such-{uuid.uuid4().hex[:8]}"
    missing_project = str(uuid.uuid4())
    other_project = seed["other_project"]  # belongs to another workspace

    urls = {
        "unknown_slug": _iurl(seed, iid, ws=unknown_slug),
        "missing_project": _iurl(seed, iid, project=missing_project),
        "foreign_project": _iurl(seed, iid, project=other_project),
    }
    for label, url in urls.items():
        for method in ("patch", "put"):
            resp = getattr(member, method)(url, json={"name": "Denied"})
            assert resp.status_code == 403, (label, method, resp.text)
            assert resp.json() == FORBIDDEN, (label, method, resp.text)

    # Non-member on the unknown slug or a missing/foreign project: same 403.
    for label, url in urls.items():
        for method in ("patch", "put"):
            resp = getattr(clients["outsider"], method)(
                url, json={"name": "Denied"}
            )
            assert resp.status_code == 403, (label, method, resp.text)
            assert resp.json() == FORBIDDEN, (label, method, resp.text)

    # The issue creator passes the creator gate on a missing or foreign
    # project UUID, then misses the issue inside that project.
    for label in ("missing_project", "foreign_project"):
        patch = admin.patch(urls[label], json={"name": "Creator"})
        assert patch.status_code == 404, (label, patch.text)
        assert patch.json() == {"error": "Issue not found"}, (label, patch.text)
        put = admin.put(urls[label], json={"name": "Creator"})
        assert put.status_code == 404, (label, put.text)
        assert put.json() == {
            "detail": "No Issue matches the given query."
        }, (label, put.text)

    # Unknown project identifier: the Project.resolve miss answers 404
    # either way, never a permission denial.
    bad_identifier = _iurl(seed, iid, project="NO-SUCH-PROJECT")
    for method in ("patch", "put"):
        resp = getattr(member, method)(bad_identifier, json={"name": "Denied"})
        assert resp.status_code == 404, (method, resp.text)
        assert resp.json() == {"detail": "Project not found"}, (method, resp.text)

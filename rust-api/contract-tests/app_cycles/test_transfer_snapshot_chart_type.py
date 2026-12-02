"""Transfer snapshot points chart keeps integer typing (NEWPIDASH-290).

Django ``sum([])`` is the int ``0`` (``analytics_plot.py`` burndown_plot)
so the transfer snapshot's
``progress_snapshot.estimate_distribution.completion_chart`` renders int
``0`` per past day when no cycle work item carries an estimate point.
``burndown_chart_float`` (``handlers_misc.rs``) coerced the int total via
``total.as_f64()`` and rendered ``0.0`` on every day — the transfer twin
of NEWPIDASH-215 (analytics path), which fixed the same split for
``analytics ?type=points``.

Stored snapshot is read back from Postgres (``::text`` for the byte
compare), so this pins the tier-1 stored JSON, not just the response.
"""

import json
import uuid
from datetime import datetime, timedelta, timezone

import pytest

from .conftest import cycle_urls

pytestmark = pytest.mark.contract


def _past_range(days_ago_start=15, days_ago_end=5):
    now = datetime.now(timezone.utc).date()
    return (
        (now - timedelta(days=days_ago_start)).isoformat(),
        (now - timedelta(days=days_ago_end)).isoformat(),
    )


def _future_range(days_ahead_start=1, days_ahead_end=10):
    now = datetime.now(timezone.utc).date()
    return (
        (now + timedelta(days=days_ahead_start)).isoformat(),
        (now + timedelta(days=days_ahead_end)).isoformat(),
    )


def _seed_points_estimate(conn, *, project_id, workspace_id, value="5"):
    """A ``points`` estimate with one point, linked to the project."""
    now = datetime.now(timezone.utc)
    est_id, ep_id = str(uuid.uuid4()), str(uuid.uuid4())
    with conn.cursor() as cur:
        cur.execute(
            "insert into estimates (id, name, description, project_id,"
            " workspace_id, type, last_used, created_at, updated_at)"
            " values (%s,%s,'',%s,%s,'points',false,%s,%s)",
            (est_id, f"Points {est_id[:8]}", project_id, workspace_id, now, now),
        )
        cur.execute(
            "insert into estimate_points (id, key, description, value,"
            " estimate_id, project_id, workspace_id, created_at, updated_at)"
            " values (%s,1,'',%s,%s,%s,%s,%s,%s)",
            (ep_id, value, est_id, project_id, workspace_id, now, now),
        )
        cur.execute(
            "update projects set estimate_id=%s where id=%s", (est_id, project_id)
        )
    return ep_id


def _seed_issue(
    conn, *, workspace_id, project_id, state_id, created_by_id, name,
    sequence_id, estimate_point_id=None,
):
    issue_id = str(uuid.uuid4())
    now = datetime.now(timezone.utc)
    with conn.cursor() as cur:
        cur.execute(
            "insert into issues (id, name, description_json, priority,"
            " sequence_id, project_id, workspace_id, state_id, description_html,"
            " sort_order, is_draft, git_work_branch, workpad, complexity_score,"
            " estimate_point_id, created_at, updated_at, created_by_id)"
            " values (%s,%s,'{}','high',%s,%s,%s,%s,'<p></p>',65535,false,'','',0,"
            " %s,%s,%s,%s)",
            (issue_id, name, sequence_id, project_id, workspace_id, state_id,
             estimate_point_id, now, now, created_by_id),
        )
    return issue_id


def _create_dated_cycle(
    seed, conn, *, workspace_id, project_id, owner_id, name, start_date,
    end_date,
):
    cycle_id = str(uuid.uuid4())
    now = datetime.now(timezone.utc)
    with conn.cursor() as cur:
        cur.execute(
            "insert into cycles (id, name, description, start_date, end_date,"
            " owned_by_id, project_id, workspace_id, view_props, sort_order,"
            " external_source, external_id, progress_snapshot, archived_at,"
            " logo_props, timezone, version, created_by_id, created_at, updated_at)"
            " values (%s,%s,'',%s,%s,%s,%s,%s,'{}',65535,null,null,'{}',null,'{}',"
            " 'UTC',1,%s,%s,%s)",
            (cycle_id, name, start_date, end_date, owner_id, project_id,
             workspace_id, owner_id, now, now),
        )
    seed.track("cycles", "id", cycle_id)
    return cycle_id


def _add_to_cycle(conn, *, cycle_id, issue_id, project_id, workspace_id):
    now = datetime.now(timezone.utc)
    with conn.cursor() as cur:
        cur.execute(
            "insert into cycle_issues (id, cycle_id, issue_id, project_id,"
            " workspace_id, created_at, updated_at)"
            " values (%s,%s,%s,%s,%s,%s,%s)",
            (str(uuid.uuid4()), cycle_id, issue_id, project_id, workspace_id,
             now, now),
        )


@pytest.fixture()
def points_tenant(make_tenant):
    tenant = make_tenant()
    yield tenant
    ws = tenant["workspace"]["id"]
    with tenant["conn"].cursor() as cur:
        cur.execute(
            "update projects set estimate_id = null where workspace_id = %s", (ws,)
        )
        cur.execute("delete from issue_labels where workspace_id = %s", (ws,))
        cur.execute("delete from issue_assignees where workspace_id = %s", (ws,))
        cur.execute("delete from cycle_issues where workspace_id = %s", (ws,))
        cur.execute("delete from issues where workspace_id = %s", (ws,))
        cur.execute("delete from estimate_points where workspace_id = %s", (ws,))
        cur.execute("delete from estimates where workspace_id = %s", (ws,))


def _build_cycles(points_tenant, *, estimated):
    """Src (past) + dst (future) cycles with one open issue in src."""
    tenant = points_tenant
    conn = tenant["conn"]
    ws = tenant["workspace"]["id"]
    proj = tenant["project"]["id"]
    state = tenant["state"]["id"]
    owner = tenant["user"]["id"]

    ep_id = _seed_points_estimate(conn, project_id=proj, workspace_id=ws)
    start, end = _past_range()
    src = _create_dated_cycle(
        tenant["seed"], conn, workspace_id=ws, project_id=proj, owner_id=owner,
        name="Src unestimated" if not estimated else "Src estimated",
        start_date=start, end_date=end,
    )
    dst = _create_dated_cycle(
        tenant["seed"], conn, workspace_id=ws, project_id=proj, owner_id=owner,
        name="Dst future", start_date=_future_range()[0], end_date=_future_range()[1],
    )
    issue = _seed_issue(
        conn, workspace_id=ws, project_id=proj, state_id=state,
        created_by_id=owner, name="Estimated open" if estimated else "Unestimated open",
        sequence_id=9301, estimate_point_id=ep_id if estimated else None,
    )
    _add_to_cycle(conn, cycle_id=src, issue_id=issue,
                  project_id=proj, workspace_id=ws)
    return src, dst


def _stored_snapshot_text(conn, src):
    with conn.cursor() as cur:
        cur.execute(
            "SELECT progress_snapshot::text FROM cycles WHERE id=%s", (src,)
        )
        row = cur.fetchone()
    assert row is not None and row[0], "transfer must store a snapshot"
    return row[0]


def _run_transfer(points_tenant, src, dst):
    urls = cycle_urls(points_tenant)
    r = points_tenant["client"].post(
        urls["transfer"](src), json={"new_cycle_id": dst}
    )
    assert r.status_code == 200, r.text[:500]
    assert r.json() == {"message": "Success"}
    return urls


def test_transfer_snapshot_points_chart_int_when_unestimated(points_tenant):
    """NEWPIDASH-290: no estimated issue renders int 0, not 0.0 (stored)."""
    src, dst = _build_cycles(points_tenant, estimated=False)
    _run_transfer(points_tenant, src, dst)

    raw = _stored_snapshot_text(points_tenant["conn"], src)
    snapshot = json.loads(raw)
    chart = snapshot["estimate_distribution"]["completion_chart"]

    assert chart, chart
    start, end = _past_range()
    assert sorted(chart.keys()), chart
    for key, value in chart.items():
        assert type(value) is int, (key, value, raw[:1200])
        assert value == 0, (key, value)
    # Exact bytes: every value is :0, never :0.0 (the Rust bug).
    # Postgres ``::text`` separates with ": ", so the raw checks carry the
    # space; the compact JSON below is the spaceless form.
    compact = json.dumps(chart, separators=(",", ":"))
    assert '":0.0' not in compact, compact[:400]
    assert '":0' in compact, compact[:400]
    assert '": 0' in raw, raw[:1200]
    assert '": 0.0"' not in raw, raw[:1200]


def test_transfer_snapshot_points_chart_float_when_estimated(points_tenant):
    """NEWPIDASH-290 control: estimated-but-uncompleted stays float (stored)."""
    src, dst = _build_cycles(points_tenant, estimated=True)
    _run_transfer(points_tenant, src, dst)

    raw = _stored_snapshot_text(points_tenant["conn"], src)
    snapshot = json.loads(raw)
    chart = snapshot["estimate_distribution"]["completion_chart"]

    assert chart, chart
    for key, value in chart.items():
        assert type(value) is float, (key, value, raw[:1200])
        assert value == 5.0, (key, value)
    compact = json.dumps(chart, separators=(",", ":"))
    assert '":5.0' in compact, compact[:400]

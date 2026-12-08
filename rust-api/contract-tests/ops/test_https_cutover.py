# Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.

"""HTTPS cutover oracle (PDASHOSS01-402): ``https_cutover [--yes]``.

Drives ``manage.py https_cutover`` (the Django oracle) and ``pidash-api
ops https_cutover`` (the Rust port) as subprocesses against one scratch
``DATABASE_URL`` and asserts the same stdout/stderr/exit and the same
effects on two identically seeded worlds: browser sessions deleted;
pending run and chat approvals expired (``decision_source=https_cutover``)
and the runs waiting on them cancelled; machine tokens, engine
credentials, live hand-off codes and legacy runner refresh tokens
revoked; runner and machine sessions closed; runners offline.

The cutover is instance-wide, so each test first runs it once (Rust leg,
output ignored) to clear whatever the scratch database already holds;
each leg then sees only its own world and prints the same counts.

Run from ``rust-api/contract-tests`` (the binary must be built)::

    export DATABASE_URL=postgresql://...   # a Django-migrated scratch database
    export REDIS_URL=redis://...           # eviction signals (both legs)
    export DJANGO_SETTINGS_MODULE=pi_dash.settings.test
    cargo build --bin pidash-api           # in rust-api/
    pytest -p no:django ops/test_https_cutover.py -v

``PIDASH_MANAGE_PY`` / ``PIDASH_RUST_BIN`` override the driver paths.
"""

from __future__ import annotations

import os
import subprocess
import sys
import uuid
from datetime import datetime, timedelta, timezone
from pathlib import Path

import pytest

from _harness import config, rust_queue
from _harness.seed import Seeder, SeedTracker

REPO_ROOT = Path(__file__).resolve().parents[3]
MANAGE_PY = os.environ.get("PIDASH_MANAGE_PY", str(REPO_ROOT / "apps/api/manage.py"))
RUST_BIN = os.environ.get(
    "PIDASH_RUST_BIN", str(REPO_ROOT / "rust-api/target/debug/pidash-api")
)

HTTPS_ORIGIN = "https://pidash.example.com"
UTC = timezone.utc


def _env(web_url: str) -> dict:
    env = dict(os.environ)
    env["WEB_URL"] = web_url
    return env


def run_django(*args: str, web_url: str = HTTPS_ORIGIN) -> subprocess.CompletedProcess:
    return subprocess.run(
        [sys.executable, MANAGE_PY, "https_cutover", *args],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        env=_env(web_url),
        timeout=300,
    )


def run_rust(*args: str, web_url: str = HTTPS_ORIGIN) -> subprocess.CompletedProcess:
    return subprocess.run(
        [RUST_BIN, "ops", "https_cutover", *args],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        env=_env(web_url),
        timeout=300,
    )


@pytest.fixture(scope="module", autouse=True)
def _rust_job_queue_schema():
    """The Rust leg enqueues the cancelled runs' terminal effects onto
    ``rust_job_queue``; no API/worker boot creates it here."""
    if os.environ.get(config.DATABASE_URL):
        rust_queue.ensure_schema()


@pytest.fixture()
def seeder(db):
    return Seeder(db, SeedTracker(db), tag=uuid.uuid4().hex[:10], secret_key="contract-test-secret")


def _uid() -> str:
    return str(uuid.uuid4())


def _seed_world(db, seeder: Seeder) -> dict:
    """One instance's worth of HTTP-era state; returns the row ids."""
    user = seeder.create_user()
    workspace = seeder.create_workspace(user["id"])
    project = seeder.create_project(workspace["id"])
    pod = seeder.create_pod(workspace["id"], project["id"], is_default=True)
    machine = seeder.create_dev_machine(user["id"])
    db.execute(
        "UPDATE dev_machine SET engine_sign_in_state = 'active', engine_paused_by_owner = false,"
        " engine_auto_pause_reason = '' WHERE id = %s",
        (machine["id"],),
    )
    # One live token per (workspace, machine): the earlier one is revoked first.
    old_token = seeder.create_machine_token(
        user["id"], workspace["id"], "mt_" + uuid.uuid4().hex, dev_machine_id=machine["id"]
    )
    old_revoked = datetime(2024, 1, 1, tzinfo=UTC)
    db.execute("UPDATE machine_token SET revoked_at = %s WHERE id = %s", (old_revoked, old_token["id"]))
    token = seeder.create_machine_token(
        user["id"], workspace["id"], "mt_" + uuid.uuid4().hex, dev_machine_id=machine["id"]
    )

    now = datetime.now(UTC)
    credential = _uid()
    db.execute(
        "INSERT INTO engine_credential (id, user_id, dev_machine_id, token_hash, fingerprint,"
        " created_at, expires_at, revoked_reason) VALUES (%s,%s,%s,%s,%s,now(),%s,'')",
        (credential, user["id"], machine["id"], uuid.uuid4().hex, uuid.uuid4().hex[:16], now + timedelta(days=14)),
    )
    live_code, consumed_code = _uid(), _uid()
    for code_id, consumed in ((live_code, None), (consumed_code, now)):
        db.execute(
            "INSERT INTO desktop_handoff_code (id, code_hash, fingerprint, challenge, created_at,"
            " expires_at, consumed_at, dev_machine_id, user_id) VALUES (%s,%s,'','c',now(),%s,%s,%s,%s)",
            (code_id, uuid.uuid4().hex, now + timedelta(minutes=5), consumed, machine["id"], user["id"]),
        )

    session_keys = [uuid.uuid4().hex for _ in range(2)]
    for key in session_keys:
        db.execute(
            "INSERT INTO sessions (session_key, session_data, expire_date, user_id) VALUES (%s,'x',%s,%s)",
            (key, now + timedelta(days=7), user["id"]),
        )

    runner = seeder.enroll_runner(user["id"], workspace["id"], pod["id"], "enr_" + uuid.uuid4().hex)
    db.execute(
        "UPDATE runner SET dev_machine_id = %s, status = 'online', last_heartbeat_at = now() WHERE id = %s",
        (machine["id"], runner["id"]),
    )
    legacy = seeder.enroll_runner(user["id"], workspace["id"], pod["id"], "enr_" + uuid.uuid4().hex)
    db.execute(
        "UPDATE runner SET status = 'busy', refresh_token_hash = 'abc',"
        " previous_refresh_token_hash = 'def', refresh_token_generation = 3 WHERE id = %s",
        (legacy["id"],),
    )
    runner_session, old_runner_session = _uid(), _uid()
    for sid, revoked in ((runner_session, None), (old_runner_session, old_revoked)):
        db.execute(
            "INSERT INTO runner_session (id, protocol_version, created_at, revoked_at, revoked_reason,"
            " runner_id, capabilities) VALUES (%s,4,now(),%s,%s,%s,'[]')",
            (sid, revoked, "superseded" if revoked else "", runner["id"]),
        )
    machine_session = _uid()
    db.execute(
        "INSERT INTO machine_session (id, protocol_version, created_at, revoked_reason,"
        " dev_machine_id, machine_token_id) VALUES (%s,1,now(),'',%s,%s)",
        (machine_session, machine["id"], token["id"]),
    )

    waiting_run = seeder.create_daemon_run(
        user["id"], workspace["id"], pod["id"], runner["id"], status="awaiting_approval"
    )
    running_run = seeder.create_daemon_run(
        user["id"], workspace["id"], pod["id"], runner["id"], status="running"
    )
    pending, decided, running_pending = _uid(), _uid(), _uid()
    for approval_id, run_id, status in (
        (pending, waiting_run["id"], "pending"),
        (decided, waiting_run["id"], "accepted"),
        (running_pending, running_run["id"], "pending"),
    ):
        db.execute(
            "INSERT INTO agent_run_approval (id, kind, payload, reason, status, decision_source,"
            " requested_at, agent_run_id) VALUES (%s,'command_execution','{}','',%s,'',now(),%s)",
            (approval_id, status, run_id),
        )
    chat = seeder.create_chat_session(workspace["id"], runner["id"], pod["id"], user["id"])
    chat_pending = _uid()
    db.execute(
        "INSERT INTO agent_chat_approval (id, local_approval_id, kind, payload, reason, status,"
        " decision_source, requested_at, session_id) VALUES (%s,'a1','file_change','{}','',"
        "'pending','',now(),%s)",
        (chat_pending, chat["id"]),
    )
    return {
        "machine": machine["id"],
        "token": token["id"],
        "old_token": old_token["id"],
        "credential": credential,
        "live_code": live_code,
        "consumed_code": consumed_code,
        "session_keys": session_keys,
        "runner": runner["id"],
        "legacy": legacy["id"],
        "runner_session": runner_session,
        "old_runner_session": old_runner_session,
        "machine_session": machine_session,
        "waiting_run": waiting_run["id"],
        "running_run": running_run["id"],
        "pending": pending,
        "decided": decided,
        "running_pending": running_pending,
        "chat_pending": chat_pending,
    }


def _one(db, sql: str, params) -> tuple:
    return db.execute(sql, params).fetchone()


def _effects(db, world: dict, started: datetime) -> dict:
    """The world's post-cutover state, normalized (timestamps -> facts)."""

    def stamped(value) -> str:
        if value is None:
            return "null"
        return "this_run" if value >= started else "earlier"

    out = {}
    for name in ("token", "old_token"):
        (revoked_at,) = _one(db, "SELECT revoked_at FROM machine_token WHERE id = %s", (world[name],))
        out[name] = stamped(revoked_at)
    out["credential"] = _one(
        db, "SELECT revoked_at IS NOT NULL, revoked_reason FROM engine_credential WHERE id = %s", (world["credential"],)
    )
    out["machine"] = _one(
        db,
        "SELECT engine_sign_in_state, engine_auto_pause_reason, engine_credential_expires_at IS NULL"
        " FROM dev_machine WHERE id = %s",
        (world["machine"],),
    )
    for name in ("live_code", "consumed_code"):
        (expires_at,) = _one(db, "SELECT expires_at FROM desktop_handoff_code WHERE id = %s", (world[name],))
        out[name] = "expired" if expires_at <= datetime.now(UTC) else "live"
    (out["sessions_left"],) = _one(
        db, "SELECT count(*) FROM sessions WHERE session_key = ANY(%s)", (world["session_keys"],)
    )
    for name in ("runner", "legacy"):
        out[name] = _one(
            db,
            "SELECT status, refresh_token_hash, previous_refresh_token_hash FROM runner WHERE id = %s",
            (world[name],),
        )
    out["legacy_force_refresh"] = _one(
        db, "SELECT min_rtg, reason FROM runner_force_refresh WHERE runner_id = %s", (world["legacy"],)
    )
    out["runner_force_refresh"] = _one(
        db, "SELECT count(*) FROM runner_force_refresh WHERE runner_id = %s", (world["runner"],)
    )
    for name, table in (
        ("runner_session", "runner_session"),
        ("old_runner_session", "runner_session"),
        ("machine_session", "machine_session"),
    ):
        revoked_at, reason = _one(db, f"SELECT revoked_at, revoked_reason FROM {table} WHERE id = %s", (world[name],))
        out[name] = (stamped(revoked_at), reason)
    for name, table in (
        ("pending", "agent_run_approval"),
        ("decided", "agent_run_approval"),
        ("running_pending", "agent_run_approval"),
        ("chat_pending", "agent_chat_approval"),
    ):
        status, source, decided_at = _one(
            db, f"SELECT status, decision_source, decided_at FROM {table} WHERE id = %s", (world[name],)
        )
        out[name] = (status, source, stamped(decided_at))
    for name in ("waiting_run", "running_run"):
        out[name] = _one(
            db,
            "SELECT status, cancel_reason, error_details, ended_at IS NOT NULL FROM agent_run WHERE id = %s",
            (world[name],),
        )
    return out


def _clear_instance():
    result = run_rust("--yes")
    assert result.returncode == 0, result.stderr


def test_refuses_while_the_origin_is_still_http(db):
    django = run_django("--yes", web_url="http://pidash.example.com")
    rust = run_rust("--yes", web_url="http://pidash.example.com")
    assert django.returncode == rust.returncode == 1
    assert rust.stderr == (
        b"CommandError: WEB_URL is http://pidash.example.com; switch the instance"
        b" to its https:// origin first, then run this.\n"
    )
    assert (rust.stdout, rust.stderr) == (django.stdout, django.stderr)


def test_refuses_without_confirmation(db, seeder):
    keep = uuid.uuid4().hex
    db.execute(
        "INSERT INTO sessions (session_key, session_data, expire_date, user_id) VALUES (%s,'x',now() + interval '1 day',NULL)",
        (keep,),
    )
    django = run_django()
    rust = run_rust()
    assert django.returncode == rust.returncode == 1
    assert rust.stderr == b"CommandError: This signs out every user and computer. Re-run with --yes to proceed.\n"
    assert (rust.stdout, rust.stderr) == (django.stdout, django.stderr)
    # Nothing was revoked.
    assert _one(db, "SELECT count(*) FROM sessions WHERE session_key = %s", (keep,)) == (1,)


def test_cutover_effects_match(db, seeder):
    _clear_instance()
    django_world = _seed_world(db, seeder)
    started = datetime.now(UTC)
    django = run_django("--yes")
    assert django.returncode == 0, django.stderr
    django_effects = _effects(db, django_world, started)

    rust_world = _seed_world(db, seeder)
    started = datetime.now(UTC)
    rust = run_rust("--yes")
    assert rust.returncode == 0, rust.stderr
    rust_effects = _effects(db, rust_world, started)

    assert rust.stdout == django.stdout
    assert rust.stdout == (
        b'{"origin": "https://pidash.example.com", "browser_sessions_deleted": 2,'
        b' "approvals_expired": 3, "runs_cancelled": 1, "machine_tokens_revoked": 1,'
        b' "engine_credentials_revoked": 1, "handoff_codes_expired": 1,'
        b' "legacy_runner_tokens_revoked": 1, "runner_sessions_closed": 1,'
        b' "machine_sessions_closed": 1, "runners_set_offline": 2}\n'
    )
    assert rust_effects == django_effects

    # The behaviour itself, not just parity.
    assert rust_effects["token"] == "this_run"
    assert rust_effects["old_token"] == "earlier"
    assert rust_effects["credential"] == (True, "signed_out")
    assert rust_effects["machine"] == ("signed_out", "engine_sign_in_required", True)
    assert (rust_effects["live_code"], rust_effects["consumed_code"]) == ("expired", "live")
    assert rust_effects["sessions_left"] == 0
    assert rust_effects["runner"] == ("offline", "", "")
    assert rust_effects["legacy"] == ("offline", "", "")
    assert rust_effects["legacy_force_refresh"] == (4, "https_cutover")
    assert rust_effects["runner_force_refresh"] == (0,)
    assert rust_effects["runner_session"] == ("this_run", "https_cutover")
    assert rust_effects["old_runner_session"] == ("earlier", "superseded")
    assert rust_effects["machine_session"] == ("this_run", "https_cutover")
    assert rust_effects["pending"] == ("expired", "https_cutover", "this_run")
    assert rust_effects["decided"] == ("accepted", "", "null")
    assert rust_effects["running_pending"] == ("expired", "https_cutover", "this_run")
    assert rust_effects["chat_pending"] == ("expired", "https_cutover", "this_run")
    status, cancel_reason, error_details, ended = rust_effects["waiting_run"]
    assert (status, cancel_reason, ended) == ("cancelled", "https_cutover", True)
    assert error_details.get("code") == "https_cutover"
    # Only the run waiting on an answer is cancelled.
    assert rust_effects["running_run"][0] == "running"


def test_running_twice_is_safe(db, seeder):
    _clear_instance()
    _seed_world(db, seeder)
    assert run_rust("--yes").returncode == 0
    django = run_django("--yes")
    rust = run_rust("--yes")
    assert django.returncode == rust.returncode == 0
    assert rust.stdout == django.stdout
    assert b'"machine_tokens_revoked": 0' in rust.stdout
    assert b'"runs_cancelled": 0' in rust.stdout

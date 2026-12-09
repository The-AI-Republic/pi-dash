# Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.
# DEPRECATED (2026-12-07): the Python/Django backend is deprecated and frozen.
# The active backend is rust-api/. Do not change or build on this file —
# make the change in rust-api/ instead.

"""HTTPS cutover (``manage.py https_cutover``).

Everything a client obtained while the instance served plain HTTP may have
crossed the network in clear text, so moving to HTTPS ends all of it:
browser sessions, pending approvals, machine credentials and the open
runner/machine control sessions. A runner that connected before the cutover
gets no work until its machine signs in again; after that it works as usual.
"""

from __future__ import annotations

from datetime import timedelta
from io import StringIO

import pytest
from django.core.management import CommandError, call_command
from django.test import override_settings
from django.urls import reverse
from django.utils import timezone

from pi_dash.db.models import Session
from pi_dash.runner.models import (
    AgentChatApprovalRequest,
    AgentChatSession,
    AgentRun,
    AgentRunStatus,
    ApprovalKind,
    ApprovalRequest,
    ApprovalStatus,
    DesktopHandoffCode,
    EngineCredential,
    MachineSession,
    MachineToken,
    Runner,
    RunnerForceRefresh,
    RunnerSession,
    RunnerStatus,
)
from pi_dash.runner.services import matcher
from pi_dash.runner.services.engine_credentials import issue_engine_credential

from .conftest import _client, _mint_mt

pytestmark = [pytest.mark.contract, pytest.mark.usefixtures("_isolate")]

HTTPS = {"WEB_URL": "https://pidash.example.com"}


def _cutover(*args):
    out = StringIO()
    call_command("https_cutover", "--yes", *args, stdout=out)
    return out.getvalue()


def _open_runner_session(bearer, runner):
    return _client(bearer=bearer).post(
        reverse("runner:runner-session-open", kwargs={"runner_id": runner.id}), {}, format="json"
    )


def _open_machine_session(bearer, machine):
    return _client(bearer=bearer).post(
        reverse("runner:machine-session-open", kwargs={"dev_machine_id": machine.id}), {}, format="json"
    )


def _machine_poll(bearer, machine, sid):
    return _client(bearer=bearer).post(
        reverse("runner:machine-session-poll", kwargs={"dev_machine_id": machine.id, "sid": sid}),
        {},
        format="json",
    )


@pytest.fixture
def runner(create_user, workspace, machine):
    return Runner.objects.create(
        owner=create_user, workspace=workspace, dev_machine=machine, name="r1", host_label=machine.host_label
    )


@pytest.fixture
def queued_run(create_user, workspace):
    return AgentRun.objects.create(owner=create_user, workspace=workspace, prompt="do X", status=AgentRunStatus.QUEUED)


def _browser_session(user):
    store = Session.get_session_store_class()()
    store["_auth_user_id"] = str(user.id)
    store.create()
    Session.objects.filter(session_key=store.session_key).update(user_id=str(user.id))
    return store.session_key


@override_settings(**HTTPS)
def test_refuses_while_the_canonical_origin_is_still_http(db):
    with override_settings(WEB_URL="http://pidash.example.com"):
        with pytest.raises(CommandError, match="https://"):
            _cutover()


@override_settings(**HTTPS)
def test_refuses_without_confirmation(db):
    with pytest.raises(CommandError, match="--yes"):
        call_command("https_cutover", stdout=StringIO())


@override_settings(**HTTPS)
def test_browser_sessions_are_invalidated(db, create_user):
    _browser_session(create_user)
    _browser_session(create_user)
    _cutover()
    assert Session.objects.count() == 0


@override_settings(**HTTPS)
def test_pending_approvals_are_invalidated(db, create_user, workspace, runner):
    run = AgentRun.objects.create(
        owner=create_user,
        workspace=workspace,
        prompt="p",
        runner=runner,
        status=AgentRunStatus.AWAITING_APPROVAL,
    )
    pending = ApprovalRequest.objects.create(agent_run=run, kind=ApprovalKind.COMMAND_EXECUTION)
    decided = ApprovalRequest.objects.create(
        agent_run=run, kind=ApprovalKind.COMMAND_EXECUTION, status=ApprovalStatus.ACCEPTED
    )
    chat = AgentChatSession.objects.create(workspace=workspace, runner=runner, created_by=create_user, pod=runner.pod)
    chat_pending = AgentChatApprovalRequest.objects.create(
        session=chat, local_approval_id="a1", kind=ApprovalKind.FILE_CHANGE
    )

    _cutover()

    pending.refresh_from_db()
    decided.refresh_from_db()
    chat_pending.refresh_from_db()
    run.refresh_from_db()
    assert pending.status == ApprovalStatus.EXPIRED
    assert pending.decision_source == "https_cutover"
    assert pending.decided_at is not None
    assert chat_pending.status == ApprovalStatus.EXPIRED
    assert decided.status == ApprovalStatus.ACCEPTED
    # The run was waiting on an answer nobody can give any more.
    assert run.status == AgentRunStatus.CANCELLED
    assert run.error_code == "https_cutover"


@override_settings(**HTTPS)
def test_machine_credentials_are_revoked_and_connections_closed(db, create_user, workspace, machine, runner, mt):
    issue_engine_credential(user=create_user, dev_machine=machine)
    handoff = DesktopHandoffCode.objects.create(
        code_hash="h",
        user=create_user,
        dev_machine=machine,
        challenge="c",
        expires_at=timezone.now() + timedelta(minutes=5),
    )
    runner_sid = _open_runner_session(mt, runner)
    assert runner_sid.status_code == 201, runner_sid.data
    machine_sid = _open_machine_session(mt, machine)
    assert machine_sid.status_code == 201, machine_sid.data
    Runner.objects.filter(pk=runner.pk).update(status=RunnerStatus.ONLINE, last_heartbeat_at=timezone.now())

    out = _cutover()

    assert not MachineToken.objects.filter(revoked_at__isnull=True).exists()
    assert not EngineCredential.objects.filter(revoked_at__isnull=True).exists()
    handoff.refresh_from_db()
    assert handoff.expires_at <= timezone.now()
    session = RunnerSession.objects.get(pk=runner_sid.data["session_id"])
    assert session.revoked_at is not None and session.revoked_reason == "https_cutover"
    msession = MachineSession.objects.get(pk=machine_sid.data["session_id"])
    assert msession.revoked_at is not None and msession.revoked_reason == "https_cutover"
    # An open long-poll is told its session is gone.
    resp = _machine_poll(mt, machine, machine_sid.data["session_id"])
    assert resp.status_code in (401, 409)
    assert '"machine_tokens_revoked": 1' in out


@override_settings(**HTTPS)
def test_legacy_runner_refresh_tokens_are_revoked(db, create_user, workspace):
    legacy = Runner.objects.create(
        owner=create_user,
        workspace=workspace,
        name="legacy",
        refresh_token_hash="abc",
        previous_refresh_token_hash="def",
        refresh_token_generation=3,
    )
    _cutover()
    legacy.refresh_from_db()
    assert legacy.refresh_token_hash == ""
    assert legacy.previous_refresh_token_hash == ""
    # Access tokens minted before the cutover stop verifying.
    assert RunnerForceRefresh.objects.get(runner=legacy).min_rtg == 4


@override_settings(**HTTPS)
def test_pre_cutover_runner_gets_no_work_until_it_signs_in_again(
    db, create_user, workspace, machine, runner, mt, queued_run
):
    assert _open_runner_session(mt, runner).status_code == 201
    Runner.objects.filter(pk=runner.pk).update(status=RunnerStatus.ONLINE, last_heartbeat_at=timezone.now())
    assert matcher.select_runner_for_run(queued_run) == runner

    _cutover()

    runner.refresh_from_db()
    assert runner.status == RunnerStatus.OFFLINE
    assert matcher.select_runner_for_run(queued_run) is None
    # The old credential cannot reconnect.
    resp = _open_runner_session(mt, runner)
    assert resp.status_code == 401
    assert "machine_token_revoked" in str(resp.data)

    # The machine signs in again (a new machine token for the same computer)
    # and the same runner reconnects and is eligible for work.
    fresh = _mint_mt(create_user, workspace, machine)
    resp = _open_runner_session(fresh, runner)
    assert resp.status_code == 201, resp.data
    assert _open_machine_session(fresh, machine).status_code == 201
    Runner.objects.filter(pk=runner.pk).update(status=RunnerStatus.ONLINE, last_heartbeat_at=timezone.now())
    assert matcher.select_runner_for_run(queued_run) == runner


@override_settings(**HTTPS)
def test_running_twice_is_safe(db, create_user, machine, mt):
    _cutover()
    out = _cutover()
    assert '"machine_tokens_revoked": 0' in out


@override_settings(**HTTPS)
def test_uploads_are_signed_for_the_https_origin_after_cutover(db, monkeypatch):
    from django.test import RequestFactory

    from pi_dash.settings.storage import S3Storage

    env = {
        "USE_MINIO": "1",
        "MINIO_ENDPOINT_SSL": "1",
        "AWS_ACCESS_KEY_ID": "k",
        "AWS_SECRET_ACCESS_KEY": "s",
        "AWS_S3_BUCKET_NAME": "uploads",
        "AWS_REGION": "us-east-1",
        "AWS_S3_ENDPOINT_URL": "http://pi-dash-minio:9000",
    }
    for key, value in env.items():
        monkeypatch.setenv(key, value)
    _cutover()
    # The proxy in front speaks plain HTTP to the API; the signed URL must
    # still use the https origin or the browser blocks it as mixed content.
    request = RequestFactory().get("/", HTTP_HOST="pidash.example.com")
    post = S3Storage(request=request).generate_presigned_post("k/a.png", "image/png", 10)
    assert post["url"].startswith("https://pidash.example.com/uploads"), post["url"]
    get = S3Storage(request=request).generate_presigned_url("k/a.png")
    assert get.startswith("https://pidash.example.com/uploads/k/a.png?"), get


@override_settings(**HTTPS)
def test_new_origin_sign_in_rebinds_the_runner_through_replace(
    db, create_user, workspace, machine, runner, mt, queued_run
):
    """`pidash auth login --url https://… --force` on the same computer.

    The daemon treats the new origin as another cloud: it enrolls a fresh
    machine and offers "Replace <label>", which moves the old machine's
    runners onto it. The pre-cutover runner then works with the new token.
    """
    assert _open_machine_session(mt, machine).status_code == 201
    _cutover()

    fresh_machine = machine.__class__.objects.create(owner=create_user, host_label=machine.host_label)
    fresh = _mint_mt(create_user, workspace, fresh_machine)
    candidates = _client(bearer=fresh).get(
        reverse("runner:dev-machine-replace-candidates", kwargs={"dev_machine_id": fresh_machine.id})
    )
    assert candidates.status_code == 200, candidates.data
    assert str(machine.id) in str(candidates.data)
    merged = _client(bearer=fresh).post(
        reverse("runner:dev-machine-merge-into", kwargs={"dev_machine_id": machine.id}),
        {"target_dev_machine_id": str(fresh_machine.id)},
        format="json",
    )
    assert merged.status_code == 200, merged.data

    runner.refresh_from_db()
    assert runner.dev_machine_id == fresh_machine.id
    assert _open_runner_session(fresh, runner).status_code == 201
    Runner.objects.filter(pk=runner.pk).update(status=RunnerStatus.ONLINE, last_heartbeat_at=timezone.now())
    assert matcher.select_runner_for_run(queued_run) == runner

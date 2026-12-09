# Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.
# DEPRECATED (2026-12-07): the Python/Django backend is deprecated and frozen.
# The active backend is rust-api/. Do not change or build on this file —
# make the change in rust-api/ instead.

"""End every credential issued while the instance served plain HTTP.

Run once, after the instance answers on its ``https://`` origin
(``manage.py https_cutover``). Anything a client obtained before that may
have crossed the network in clear text, so it all stops working:

* browser sessions (everyone signs in again);
* pending approvals, and the runs waiting on them;
* machine tokens, engine credentials, unredeemed desktop hand-off codes and
  legacy per-runner refresh/access tokens;
* open runner and machine control sessions. Their long-polls are woken and
  answer ``session_evicted``, and the runners go offline so the matcher
  hands them no work until their machine signs in again.

Idempotent: a second run finds nothing left to revoke.
"""

from __future__ import annotations

import logging
from dataclasses import asdict, dataclass
from typing import List, Tuple

from django.db import transaction
from django.utils import timezone

from pi_dash.db.models import Session
from pi_dash.runner.models import (
    AgentChatApprovalRequest,
    AgentRunStatus,
    ApprovalRequest,
    ApprovalStatus,
    DesktopHandoffCode,
    DevMachine,
    EngineCredential,
    EngineCredentialRevokeReason,
    MachineSession,
    MachineToken,
    Runner,
    RunnerForceRefresh,
    RunnerSession,
    RunnerStatus,
)

logger = logging.getLogger(__name__)

#: Stored on revoked sessions, expired approvals and cancelled runs.
REASON = "https_cutover"


@dataclass
class CutoverResult:
    browser_sessions_deleted: int = 0
    approvals_expired: int = 0
    runs_cancelled: int = 0
    machine_tokens_revoked: int = 0
    engine_credentials_revoked: int = 0
    handoff_codes_expired: int = 0
    legacy_runner_tokens_revoked: int = 0
    runner_sessions_closed: int = 0
    machine_sessions_closed: int = 0
    runners_set_offline: int = 0

    def as_dict(self) -> dict:
        return asdict(self)


def run_https_cutover() -> CutoverResult:
    result = CutoverResult()
    now = timezone.now()

    with transaction.atomic():
        result.browser_sessions_deleted, _ = Session.objects.all().delete()
        result.machine_tokens_revoked = MachineToken.objects.filter(revoked_at__isnull=True).update(revoked_at=now)
        result.handoff_codes_expired = DesktopHandoffCode.objects.filter(
            consumed_at__isnull=True, expires_at__gt=now
        ).update(expires_at=now)
        result.legacy_runner_tokens_revoked = _revoke_legacy_runner_tokens()

        runner_sessions: List[Tuple[str, str]] = list(
            RunnerSession.objects.filter(revoked_at__isnull=True).values_list("id", "runner_id")
        )
        RunnerSession.objects.filter(id__in=[sid for sid, _ in runner_sessions]).update(
            revoked_at=now, revoked_reason=REASON
        )
        result.runner_sessions_closed = len(runner_sessions)

        machine_sessions: List[Tuple[str, str]] = list(
            MachineSession.objects.filter(revoked_at__isnull=True).values_list("id", "dev_machine_id")
        )
        MachineSession.objects.filter(id__in=[sid for sid, _ in machine_sessions]).update(
            revoked_at=now, revoked_reason=REASON
        )
        result.machine_sessions_closed = len(machine_sessions)

        # A runner without a live session must not be picked for new work.
        result.runners_set_offline = Runner.objects.filter(status__in=[RunnerStatus.ONLINE, RunnerStatus.BUSY]).update(
            status=RunnerStatus.OFFLINE
        )

    # Each machine is locked and updated on its own (sign-in state, pause).
    machine_ids = list(
        EngineCredential.objects.filter(revoked_at__isnull=True).values_list("dev_machine_id", flat=True).distinct()
    )
    from pi_dash.runner.services.engine_credentials import revoke_engine_credential

    for machine in DevMachine.objects.filter(pk__in=machine_ids):
        if revoke_engine_credential(machine, reason=EngineCredentialRevokeReason.SIGNED_OUT):
            result.engine_credentials_revoked += 1

    expired, cancelled = _expire_pending_approvals(now)
    result.approvals_expired = expired
    result.runs_cancelled = cancelled

    _wake_closed_sessions(runner_sessions, machine_sessions)
    logger.info("https_cutover %s", result.as_dict())
    return result


def _revoke_legacy_runner_tokens() -> int:
    """Refresh tokens of pre-MachineToken installs, and their access tokens.

    Clearing both hashes stops refresh; a force-refresh row one generation
    ahead makes every access token already minted fail verification.
    """
    legacy = list(
        Runner.objects.exclude(refresh_token_hash="", previous_refresh_token_hash="").values_list(
            "id", "refresh_token_generation"
        )
    )
    for runner_id, generation in legacy:
        RunnerForceRefresh.objects.update_or_create(
            runner_id=runner_id, defaults={"min_rtg": generation + 1, "reason": REASON}
        )
    Runner.objects.filter(id__in=[rid for rid, _ in legacy]).update(
        refresh_token_hash="",
        previous_refresh_token_hash="",
    )
    return len(legacy)


def _expire_pending_approvals(now) -> Tuple[int, int]:
    from pi_dash.runner.services.agent_run_finalization import finalize_agent_run

    values = {"status": ApprovalStatus.EXPIRED, "decided_at": now, "decision_source": REASON}
    expired = AgentChatApprovalRequest.objects.filter(status=ApprovalStatus.PENDING).update(**values)

    cancelled = 0
    pending = list(ApprovalRequest.objects.filter(status=ApprovalStatus.PENDING).values_list("id", "agent_run_id"))
    expired += ApprovalRequest.objects.filter(id__in=[aid for aid, _ in pending], status=ApprovalStatus.PENDING).update(
        **values
    )
    for run_id in {run_id for _, run_id in pending}:
        if finalize_agent_run(
            run_id,
            AgentRunStatus.CANCELLED,
            updates={
                "error_code": REASON,
                "error": "approval request ended by the move to HTTPS",
                "cancel_reason": REASON,
            },
            expected_status=AgentRunStatus.AWAITING_APPROVAL,
        ):
            cancelled += 1
    return expired, cancelled


def _wake_closed_sessions(runner_sessions, machine_sessions) -> None:
    """Wake open long-polls so they answer ``session_evicted`` now."""
    from pi_dash.runner.services import machine_outbox, outbox

    for sid, runner_id in runner_sessions:
        try:
            outbox.clear_session_marker(sid)
            outbox.publish_session_eviction(runner_id, old_session_id=str(sid), new_session_id="")
        except Exception:
            logger.exception("https_cutover: eviction signal failed for runner %s", runner_id)
    for sid, machine_id in machine_sessions:
        try:
            machine_outbox.clear_session_marker(sid)
            machine_outbox.publish_session_eviction(machine_id, old_session_id=str(sid), new_session_id="")
        except Exception:
            logger.exception("https_cutover: eviction signal failed for machine %s", machine_id)

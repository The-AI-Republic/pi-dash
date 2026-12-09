# Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.
# DEPRECATED (2026-12-07): the Python/Django backend is deprecated and frozen.
# The active backend is rust-api/. Do not change or build on this file —
# make the change in rust-api/ instead.

"""DRF authentication for runner-daemon REST traffic.

The current runner transport uses a dev-machine MachineToken as the shared
bearer credential. The runner identity still matters, but it is carried by
the URL ``runner_id`` or the ``X-Runner-Id`` header, not by a different
secret per runner. The legacy per-runner refresh/access-token path remains
accepted for older installs.

``runner_gone`` (PDASHOSS01-306): once a caller has proven who it is —
a MachineToken that exists, is unrevoked, sits on an unrevoked dev
machine and whose user is still a workspace member, or a legacy JWT whose
signature and expiry verify — a runner id that no longer exists answers
the distinct code ``runner_gone`` instead of the generic
``runner_not_found``. Runner ids are server-generated UUIDs, so a verified
machine asking for a missing one means the runner was deleted. The daemon
counts these answers and purges the runner locally after enough
confirmations. Every failure *before* that point keeps its own code, so a
server running against an empty or wrong database fails the token lookup
and can never send ``runner_gone``. Revoked runners still answer
``runner_revoked``.

Auth classes:

- :class:`RunnerAccessTokenAuthentication` — accepts the shared
  MachineToken plus runner id, and still accepts legacy bearer JWTs.
- :class:`RunnerRefreshTokenAuthentication` — bearer refresh token used
  only on ``POST /runners/<rid>/refresh/``. Verified inside the view
  (because the algorithm depends on row-locked DB state); this class
  parses the bearer header into ``request.auth_refresh_token`` and is
  otherwise a no-op.
- :class:`MachineTokenAuthentication` — machine-scoped credential helper for
  explicit MachineToken-only endpoints.
"""

from __future__ import annotations

import logging
from typing import Optional, Tuple
from uuid import UUID

from django.utils import timezone
from rest_framework import authentication, exceptions

from pi_dash.runner.models import MACHINE_TOKEN_IDLE_TTL, MachineToken, Runner, RunnerForceRefresh
from pi_dash.runner.services.permissions import is_workspace_member
from pi_dash.runner.services.tokens import (
    AccessTokenError,
    decode_access_token,
    hash_token,
)

logger = logging.getLogger(__name__)

#: Auth failure code for "a verified caller asked for a runner that was
#: deleted". The daemon matches it exactly; see the module docstring.
RUNNER_GONE = "runner_gone"


def _is_uuid(value) -> bool:
    try:
        UUID(str(value))
    except (TypeError, ValueError, AttributeError):
        return False
    return True


def _bearer(request) -> Optional[str]:
    header = authentication.get_authorization_header(request)
    if not header:
        return None
    parts = header.split()
    if len(parts) != 2 or parts[0].decode().lower() != "bearer":
        return None
    return parts[1].decode()


def touch_machine_token(token: MachineToken) -> None:
    """Record a use of ``token`` and renew its 60-day idle expiry.

    Best-effort: a failed bump never fails the request it rides on.
    """
    now = timezone.now()
    expires_at = now + MACHINE_TOKEN_IDLE_TTL
    try:
        MachineToken.objects.filter(pk=token.pk).update(last_used_at=now, expires_at=expires_at)
    except Exception:  # pragma: no cover - best-effort
        logger.debug("failed to bump machine token last_used_at", exc_info=True)
        return
    token.last_used_at = now
    token.expires_at = expires_at


def resolve_machine_token(raw: str, *, touch: bool = True) -> MachineToken:
    """Verify a raw ``mt_`` daemon credential and return its row.

    The one place every MachineToken-authenticated path checks a token:
    unknown, revoked, expired (60 days without use, design §4.3), a revoked
    or merged machine, and lapsed workspace membership are all refused with
    ``AuthenticationFailed`` carrying a stable code. With ``touch`` the use
    is recorded and the idle expiry renewed.
    """
    try:
        token = MachineToken.objects.select_related("user", "workspace", "dev_machine").get(token_hash=hash_token(raw))
    except MachineToken.DoesNotExist:
        raise exceptions.AuthenticationFailed("machine_token_invalid")
    # The machine first: removing a computer on the web revokes its tokens
    # too, and the daemon must read that as "removed" (dev_machine_revoked),
    # not as a plain token revoke (desktop_unified_signin §12 rule 1).
    if token.dev_machine_id is not None and token.dev_machine.revoked_at is not None:
        raise exceptions.AuthenticationFailed("dev_machine_revoked")
    if token.revoked_at is not None:
        raise exceptions.AuthenticationFailed("machine_token_revoked")
    if token.is_expired():
        raise exceptions.AuthenticationFailed("machine_token_expired")
    if not is_workspace_member(token.user, token.workspace_id):
        token.revoke()
        raise exceptions.AuthenticationFailed("membership_revoked")
    if touch:
        touch_machine_token(token)
    return token


class RunnerAccessTokenAuthentication(authentication.BaseAuthentication):
    """Runner runtime authentication.

    Preferred path: a shared MachineToken (``mt_...``) plus explicit runner
    identity via URL ``runner_id`` or ``X-Runner-Id``.

    Legacy path: per-runner JWT bearer authentication.

    Verification order (``design.md`` §5.4):

    1. signature by ``kid`` + ``exp``
    2. load ``Runner`` by ``sub``; reject if revoked
    3. ``rtg >= runner.refresh_token_generation - 1``
    4. ``RunnerForceRefresh.min_rtg`` if a row exists
    5. ``token.sub == url_runner_id`` for runner-scoped URLs

    Membership is **not** re-checked here — that lives at refresh time
    (``design.md`` §5.3 step 4). Membership-staleness is bounded by the
    access-token TTL.
    """

    keyword = "Bearer"

    def authenticate(self, request) -> Optional[Tuple[object, None]]:
        raw = _bearer(request)
        if not raw:
            return None
        if raw.startswith("mt_"):
            return self._authenticate_machine_token(request, raw)
        try:
            payload = decode_access_token(raw)
        except AccessTokenError as exc:
            raise exceptions.AuthenticationFailed(exc.code)

        runner_id = payload.get("sub")
        if not _is_uuid(runner_id):
            raise exceptions.AuthenticationFailed("runner_not_found")
        try:
            runner = Runner.objects.select_related("workspace", "pod", "dev_machine").get(id=runner_id)
        except Runner.DoesNotExist:
            # The token's signature verified, so ``sub`` is an id this
            # server minted: the runner was deleted (PDASHOSS01-306).
            raise exceptions.AuthenticationFailed(RUNNER_GONE)

        # Per-request live revocation check. design.md §5.4 mandates this:
        # Runner.revoke() does not bump rtg, so without this an access
        # token issued before revocation survives until expiry.
        if runner.revoked_at is not None:
            raise exceptions.AuthenticationFailed("runner_revoked")
        if runner.dev_machine_id is not None and runner.dev_machine.revoked_at is not None:
            raise exceptions.AuthenticationFailed("dev_machine_revoked")

        rtg = int(payload.get("rtg") or 0)
        if rtg < (runner.refresh_token_generation - 1):
            raise exceptions.AuthenticationFailed("access_token_stale_rtg")

        force_refresh = RunnerForceRefresh.objects.filter(runner=runner).first()
        if force_refresh is not None and rtg < force_refresh.min_rtg:
            raise exceptions.AuthenticationFailed("force_refresh_required")

        url_runner_id = self._url_runner_id(request)
        if url_runner_id is not None and str(url_runner_id) != str(runner.id):
            raise exceptions.AuthenticationFailed("runner_id_mismatch")

        request.auth_runner = runner
        request.auth_token_payload = payload
        return (runner.owner, None)

    def _authenticate_machine_token(self, request, raw: str) -> Tuple[object, None]:
        token = resolve_machine_token(raw, touch=False)

        runner_id = self._request_runner_id(request)
        if runner_id is None:
            raise exceptions.AuthenticationFailed("runner_id_required")
        if not _is_uuid(runner_id):
            raise exceptions.AuthenticationFailed("runner_not_found")
        try:
            runner = Runner.objects.select_related("workspace", "pod", "dev_machine").get(id=runner_id)
        except Runner.DoesNotExist:
            # Token, dev machine and membership all checked out above, so
            # this is a verified machine asking for a runner id that no
            # longer exists: it was deleted (PDASHOSS01-306).
            raise exceptions.AuthenticationFailed(RUNNER_GONE)
        if runner.revoked_at is not None:
            raise exceptions.AuthenticationFailed("runner_revoked")
        if runner.dev_machine_id is not None and runner.dev_machine.revoked_at is not None:
            raise exceptions.AuthenticationFailed("dev_machine_revoked")
        if runner.owner_id != token.user_id or runner.workspace_id != token.workspace_id:
            raise exceptions.AuthenticationFailed("runner_not_bound_to_machine_token")
        if token.dev_machine_id is not None:
            if runner.dev_machine_id != token.dev_machine_id:
                raise exceptions.AuthenticationFailed("runner_not_bound_to_machine_token")
        elif runner.dev_machine_id is not None or runner.host_label != token.host_label:
            raise exceptions.AuthenticationFailed("runner_not_bound_to_machine_token")

        touch_machine_token(token)
        request.auth_runner = runner
        request.auth_machine_token = token
        request.auth_token_payload = {
            "sub": str(runner.id),
            "uid": str(token.user_id),
            "wid": str(token.workspace_id),
            "machine_token": str(token.id),
        }
        return (token.user, None)

    def authenticate_header(self, request) -> str:
        return self.keyword

    @staticmethod
    def _url_runner_id(request) -> Optional[str]:
        match = getattr(request, "resolver_match", None)
        if match is None:
            return None
        return match.kwargs.get("runner_id")

    @classmethod
    def _request_runner_id(cls, request) -> Optional[str]:
        url_runner_id = cls._url_runner_id(request)
        if url_runner_id is not None:
            return str(url_runner_id)
        header = (request.headers.get("X-Runner-Id") or "").strip()
        return header or None


class RunnerRefreshTokenAuthentication(authentication.BaseAuthentication):
    """Parse the bearer header into ``request.auth_refresh_token``.

    The actual refresh algorithm is row-locked and lives in the view.
    This class only extracts the token from the header.
    """

    keyword = "Bearer"

    def authenticate(self, request) -> Optional[Tuple[object, None]]:
        raw = _bearer(request)
        if not raw:
            return None
        request.auth_refresh_token = raw
        # No user is established at this point — the view will resolve
        # the runner row itself.
        return (None, None)

    def authenticate_header(self, request) -> str:
        return self.keyword


class MachineTokenAuthentication(authentication.BaseAuthentication):
    """Bearer machine-scoped token.

    Per-request workspace-membership check (no refresh chokepoint),
    best-effort ``last_used_at`` update.
    """

    keyword = "Bearer"

    def authenticate(self, request) -> Optional[Tuple[object, None]]:
        raw = _bearer(request)
        if not raw or not raw.startswith("mt_"):
            return None
        token = resolve_machine_token(raw)
        request.auth_machine_token = token
        return (token.user, None)

    def authenticate_header(self, request) -> str:
        return self.keyword


def resolve_runner_for_run(run, request) -> bool:
    """Per-run authorization helper (``design.md`` §7.5).

    Require ``run.runner_id == request.auth_runner.id``. Returns True
    when the run is owned by the authenticated runner, False otherwise.
    """
    runner = getattr(request, "auth_runner", None)
    if runner is None:
        return False
    if run.runner_id is None:
        return False
    return UUID(str(run.runner_id)) == UUID(str(runner.id))

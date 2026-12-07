# Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.
# DEPRECATED (2026-12-07): the Python/Django backend is deprecated and frozen.
# The active backend is rust-api/. Do not change or build on this file —
# make the change in rust-api/ instead.

"""Builtin scheduler definitions and the per-workspace upsert helper.

The list ``BUILTINS`` is the single source of truth. The seed migration
and the ``Workspace.post_save`` signal both call
:func:`ensure_builtin_schedulers` so existing and new workspaces both get
the catalog without divergent code paths.

Currently empty (NEWPIDASH-256): the two outdated audit templates
(`security-audit`, `fable-security-audit`) were removed. The mechanism
(catalog, seeding, ``is_builtin``, edit/delete protection, reserved
slugs) is kept so new built-ins can be added later.

See ``.ai_design/project_scheduler/design.md`` §6.6.
"""

from __future__ import annotations

from dataclasses import dataclass
from typing import Iterable, List


@dataclass(frozen=True)
class BuiltinScheduler:
    """One row to upsert into the ``Scheduler`` table for every workspace."""

    slug: str
    name: str
    description: str
    prompt: str


# Former templates (NEWPIDASH-256 removed): `security-audit`
# ("Security Audit") and `fable-security-audit` ("Claude Mythos/Fable
# System Security Audit") were outdated and seeded into every workspace.
# The catalog is now empty; the mechanism below is kept so new
# built-ins can be added later.

BUILTINS: List[BuiltinScheduler] = []


def ensure_builtin_schedulers(workspace, *, builtins: Iterable[BuiltinScheduler] | None = None) -> int:
    """Idempotent upsert of every BUILTINS entry for ``workspace``.

    Returns the number of rows touched (created or updated). Safe to call
    concurrently — relies on the ``(workspace, slug)`` conditional unique
    constraint to make racing inserts collapse to update-or-create.

    Importable from migrations (does not import the model module at
    file-import time; resolves it via ``apps.get_model`` if needed).
    """
    # Lazy import keeps this module safe to import at migration time.
    from django.db import IntegrityError, transaction

    from pi_dash.db.models.scheduler import Scheduler, SchedulerSource

    if builtins is None:
        builtins = BUILTINS

    def _apply_defaults(row: Scheduler, builtin: BuiltinScheduler) -> None:
        row.name = builtin.name
        row.description = builtin.description
        row.prompt = builtin.prompt
        row.source = SchedulerSource.BUILTIN
        row.save(update_fields=["name", "description", "prompt", "source", "updated_at"])

    touched = 0
    for builtin in builtins:
        # Manually match on active (non-deleted) rows — Django's
        # update_or_create takes model fields, not filter lookups, so we
        # can't pass deleted_at__isnull to it. Two callers (migration +
        # post_save signal) can race on first deploy; the conditional
        # unique constraint will reject the second create with
        # IntegrityError, so wrap the create in a savepoint and retry as
        # an update on conflict.
        existing = Scheduler.objects.filter(
            workspace=workspace,
            slug=builtin.slug,
            deleted_at__isnull=True,
        ).first()
        if existing is not None:
            _apply_defaults(existing, builtin)
        else:
            try:
                with transaction.atomic():
                    Scheduler.objects.create(
                        workspace=workspace,
                        slug=builtin.slug,
                        name=builtin.name,
                        description=builtin.description,
                        prompt=builtin.prompt,
                        source=SchedulerSource.BUILTIN,
                    )
            except IntegrityError:
                # The other caller created it between our SELECT and
                # INSERT. Re-fetch and apply defaults so both callers
                # converge to the same state.
                winner = Scheduler.objects.filter(
                    workspace=workspace,
                    slug=builtin.slug,
                    deleted_at__isnull=True,
                ).first()
                if winner is not None:
                    _apply_defaults(winner, builtin)
        touched += 1
    return touched

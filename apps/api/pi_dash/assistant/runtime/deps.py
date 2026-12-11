# Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.
# DEPRECATED (2026-12-07): the Python/Django backend is deprecated and frozen.
# The active backend is rust-api/. Do not change or build on this file —
# make the change in rust-api/ instead.

"""Per-run tenant context injected into the stateless agent.

This object carries the requesting user's identity and workspace scope. Every
tool reads tenancy from ``ctx.deps`` — never from module globals or model
arguments — which is what makes one shared ``Agent`` safe across tenants.
See ``.ai_design/integrate_ai_agent/02-backend.md`` §2.
"""

from __future__ import annotations

import uuid
from dataclasses import dataclass, field


@dataclass
class RunBudget:
    """Mutable per-run counters. Lives on the (frozen) deps via default_factory
    so each run gets a fresh budget without touching every construction site.
    Tools mutate it in place — frozen only forbids reassigning the field, not
    mutating the object it points to.
    """

    pr_lookups: int = 0


@dataclass(frozen=True)
class AssistantDeps:
    user_id: uuid.UUID
    user_display: str
    workspace_id: uuid.UUID
    workspace_slug: str
    workspace_name: str
    workspace_role: int  # 20 admin / 15 member / 5 guest
    thread_id: uuid.UUID
    turn_id: uuid.UUID
    # "chat" = user-driven turn; "loop" = unattended Auto Project Management run.
    # Derived from the thread's kind in _load_context.
    mode: str = "chat"
    # Per-run mutable counters. compare=False keeps them out of __eq__/__hash__
    # so the frozen deps stays hashable and two runs with identical identity
    # compare equal regardless of how much budget each has spent.
    budget: RunBudget = field(default_factory=RunBudget, compare=False)

    @property
    def created_via(self) -> str:
        """The ``Issue.created_via`` marker for writes made in this run."""
        return "assistant" if self.mode == "chat" else "loop"

# Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.
# DEPRECATED (2026-12-07): the Python/Django backend is deprecated and frozen.
# The active backend is rust-api/. Do not change or build on this file —
# make the change in rust-api/ instead.

"""Tool-return helpers: untrusted-content delimiting and write-activity rows.

Only the model-facing dict is returned to the agent loop; the human-facing
transcript row (with links) is persisted separately so write actions are always
visible in the chat. See ``.ai_design/integrate_ai_agent/02-backend.md`` §4.3.
"""

from __future__ import annotations

from typing import Any, Optional

from pi_dash.assistant.models import AssistantThread, AssistantTurn, MessageKind
from pi_dash.assistant.runtime import events
from pi_dash.assistant.runtime.instructions import wrap_untrusted

# Re-exported so ``_results.wrap_untrusted`` keeps working for the tool modules.
# The definition moved next to the system-prompt rule that gives the tag its
# meaning, because MCP tool-server results need the same delimiter and
# ``runtime`` must not import back up into ``tools``.
__all__ = ["wrap_untrusted", "truncate", "issue_link", "record_write"]


def truncate(text: Optional[str], limit: int) -> tuple[str, bool]:
    s = text or ""
    if len(s) <= limit:
        return s, False
    return s[:limit], True


def issue_link(deps, issue) -> dict[str, Any]:
    return {
        "type": "issue",
        "workspace_slug": deps.workspace_slug,
        "project_id": str(issue.project_id),
        "issue_id": str(issue.id),
        "url_path": f"/{deps.workspace_slug}/projects/{issue.project_id}/issues/{issue.id}",
    }


def record_write(deps, summary: str, links: Optional[list[dict[str, Any]]] = None) -> None:
    """Persist a tool-activity row + event so the user sees what changed."""
    thread = AssistantThread.objects.get(pk=deps.thread_id)
    turn = AssistantTurn.objects.filter(pk=deps.turn_id).first()
    message = events.create_message(
        thread,
        MessageKind.TOOL_RESULT,
        turn=turn,
        display_content=summary,
        payload={"links": links or []},
    )
    events.append_event(
        thread,
        "tool_result",
        payload={
            "turn_id": str(deps.turn_id),
            "message": events.message_envelope(message),
        },
        message=message,
        turn=turn,
    )

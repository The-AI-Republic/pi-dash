# Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.
# DEPRECATED (2026-12-07): the Python/Django backend is deprecated and frozen.
# The active backend is rust-api/. Do not change or build on this file —
# make the change in rust-api/ instead.

"""Human-facing diagnostics for terminal agent runs.

These helpers intentionally derive from the persisted ``AgentRun.error`` text
instead of adding new columns. That lets old failed runs become more legible as
soon as the API ships.
"""

from __future__ import annotations

import re
from typing import Any

_ENRICHED_RAW_ERROR_MARKER = "Raw agent error:"
_AUTH_HEADER_SUFFIX = "authentication_failed"
_AUTH_STATUS_RE = re.compile(r"\b(401|403)\b")


def _auth_header(detail: str) -> str:
    """Synthetic header line for an enriched auth failure.

    Derives the HTTP status from the raw error when present instead of
    assuming ``401`` — a ``403`` or a code-less token-refresh failure also
    classifies as an auth error and must not be mislabeled as a 401.
    """

    match = _AUTH_STATUS_RE.search(detail)
    if match:
        return f"{match.group(1)} {_AUTH_HEADER_SUFFIX}"
    return _AUTH_HEADER_SUFFIX


def _first_non_empty_line(value: str) -> str:
    for line in value.splitlines():
        line = line.strip()
        if line:
            return line
    return ""


def _iter_text_values(value: Any):
    if isinstance(value, str):
        yield value
        return
    if isinstance(value, dict):
        for key, item in value.items():
            yield from _iter_text_values(key)
            yield from _iter_text_values(item)
        return
    if isinstance(value, (list, tuple, set)):
        for item in value:
            yield from _iter_text_values(item)


def _match_agent_label(value: str, *, from_model: bool = False) -> str:
    """Map one text signal to an agent display name, "" when it says nothing.

    ``from_model`` marks the value as a model slug rather than a
    runner-scoped signal. Agents that drive another vendor's models make a
    slug weak evidence: Cursor's own catalog ships ``grok-4.3``
    (see ``runner-models.ts:CURSOR_OPTIONS``), so a Grok slug does not mean
    the run used the Grok CLI. Naming the wrong vendor actively misdirects
    an operator to re-authenticate the wrong account, which is worse than
    falling through to the generic label, so Grok is not inferred from a
    model. Genuine Grok runners are still matched on name / host label.
    """
    lowered = value.lower()
    if "claude_code" in lowered or "claude-code" in lowered or "claude code" in lowered or "claude" in lowered:
        return "Claude Code"
    if "codex" in lowered:
        return "Codex"
    if "cursor_agent" in lowered or "cursor-agent" in lowered or "cursor" in lowered:
        return "Cursor"
    if "openclaw" in lowered or "open-claw" in lowered or "open_claw" in lowered or "acpx" in lowered:
        return "OpenClaw"
    if not from_model and re.search(r"\bgrok\b", lowered):
        return "Grok"
    # "muse" is a common English substring ("museum", "amused" — the latter
    # shows up in generated host names), so the bare form needs a word
    # boundary. The explicit spellings stay substring matches because
    # "muse_code" has no boundary between "muse" and "_code".
    if "muse_code" in lowered or "muse-code" in lowered or "muse code" in lowered or re.search(r"\bmuse\b", lowered):
        return "Muse Code"
    return ""


def _agent_label_from_enriched_error(detail: str) -> str:
    for line in detail.splitlines():
        line = line.strip()
        if not line.lower().startswith("ai agent:"):
            continue
        body = line.split(":", 1)[1].strip()
        marker = " auth "
        idx = body.lower().find(marker)
        if idx > 0:
            return body[:idx].strip()
    return ""


def infer_agent_label(*, runner: Any = None, error: str = "", model: Any = None) -> str:
    """Best-effort display name for the local agent behind a run.

    Structured, runner-scoped signals (the model id, the runner's declared
    capabilities, its name/host label) are checked before the raw error
    text. The error string can incidentally mention an unrelated agent —
    a path like ``/Users/claude/...`` or a URL — which would otherwise
    misattribute the run; it is only consulted as a last resort.
    """

    label = _match_agent_label(str(model or ""), from_model=True)
    if label:
        return label

    capabilities = getattr(runner, "capabilities", None)
    for value in _iter_text_values(capabilities):
        label = _match_agent_label(value)
        if label:
            return label

    for attr in ("name", "host_label"):
        label = _match_agent_label(str(getattr(runner, attr, "") or ""))
        if label:
            return label

    return _match_agent_label(str(error or ""))


def _runner_location(runner: Any = None) -> str:
    runner_name = str(getattr(runner, "name", "") or "").strip()
    dev_machine = getattr(runner, "dev_machine", None)
    machine_label = ""
    if dev_machine is not None:
        machine_label = str(getattr(dev_machine, "label", "") or getattr(dev_machine, "host_label", "") or "").strip()
    if not machine_label:
        machine_label = str(getattr(runner, "host_label", "") or "").strip()

    if machine_label and runner_name:
        return f'dev machine "{machine_label}" for runner "{runner_name}"'
    if runner_name:
        return f'dev machine for runner "{runner_name}"'
    if machine_label:
        return f'dev machine "{machine_label}"'
    return "dev machine"


def enrich_run_error(error: str, *, runner: Any = None, model: Any = None, failure_reason: str = "") -> str:
    """Add operator guidance before persisting known agent failures.

    ``failure_reason`` is the canonical reason the write path just stored;
    a provider-quota failure gets a header naming the provider, the runner,
    the reset time and the provider's own message (PDASHOSS01-435).
    """

    detail = (error or "").strip()
    if not detail or _ENRICHED_RAW_ERROR_MARKER in detail:
        return detail

    if str(failure_reason or "").strip() == _QUOTA_REASON:
        return _enrich_quota_error(detail, runner=runner, model=model)

    diagnostic = classify_run_error(detail)
    if diagnostic is None or diagnostic["kind"] != "agent_authentication":
        return detail

    agent_label = infer_agent_label(runner=runner, error=detail, model=model)
    auth_subject = f"{agent_label} auth" if agent_label else "AI agent auth"
    agent_command = agent_label or "the AI agent"
    return (
        f"{_auth_header(detail)}\n"
        f"AI agent: {auth_subject} appears expired or invalid. "
        f"Go to the {_runner_location(runner)} and re-authenticate {agent_command}, "
        "then restart the Pi Dash runner.\n\n"
        f"{_ENRICHED_RAW_ERROR_MARKER}\n"
        f"{detail}"
    )


# -- Provider-quota context (PDASHOSS01-435) --------------------------------
#
# A quota failure must say which provider account ran out, on which runner,
# and when the limit resets, so an operator (or an automation) can route the
# retry to a runner that still has quota. The write path stores that as a
# header above the raw error (``_enrich_quota_error``); the read path parses
# it back into ``error_diagnostic["quota"]``, falling back to extracting the
# provider message and reset time from an un-enriched error (older rows).

_QUOTA_REASON = "agent_error.provider_quota_limit"
_QUOTA_HEADER_PREFIX = "Provider quota limit:"
_QUOTA_FIELD_PROVIDER = "Provider: "
_QUOTA_FIELD_RUNNER = "Runner: "
_QUOTA_FIELD_RESETS = "Resets at: "
_QUOTA_FIELD_MESSAGE = "Provider message: "
_QUOTA_UNKNOWN = "unknown"
_QUOTA_NOT_REPORTED = "not reported"
_QUOTA_MESSAGE_MAX_CHARS = 500
#: Line prefixes the runner's failure-detail assembly puts in front of the
#: provider's text (``supervisor.rs::assemble_failure_detail``), stripped in
#: this order so the message reads as the provider wrote it.
_QUOTA_LINE_PREFIXES = (
    "Core error:",
    "watchdog:",
    "diagnostic signal:",
    "stderr JSON error:",
    "stderr:",
)

_RESET_EPOCH_RE = re.compile(r"usage limit reached\|([0-9]{9,11})", re.IGNORECASE)
_RESET_JSON_NUM_RE = re.compile(r'"resets_?at"\s*:\s*([0-9]{9,11})', re.IGNORECASE)
_RESET_JSON_STR_RE = re.compile(r'"resets_?at"\s*:\s*"([^"\n]{1,64})"', re.IGNORECASE)
_RESET_TRY_AGAIN_RE = re.compile(r"\btry again (at|in)\s+([^\n;|]{1,120})", re.IGNORECASE)
_RESET_RESETS_RE = re.compile(r"\bresets?\s+(?:(at|on|in)\s+)?([^\n;|]{1,120})", re.IGNORECASE)


def _epoch_iso(raw: str) -> str:
    from datetime import datetime, timezone

    return datetime.fromtimestamp(int(raw), tz=timezone.utc).isoformat()


def _clean_reset_text(value: str) -> str:
    cut = value.find(". ")
    if cut >= 0:
        value = value[:cut]
    return value.strip().rstrip(".").strip()


def extract_quota_reset(detail: str) -> str | None:
    """The limit's reset time as the provider reported it, ``None`` when it
    reported none. Epoch values become ISO-8601 UTC; wording such as
    ``3:05 PM`` or ``in 4 days`` is kept verbatim (relative to the failure).
    Rules are tried in order and the first one that matches wins."""

    text = str(detail or "")
    for pattern in (_RESET_EPOCH_RE, _RESET_JSON_NUM_RE):
        match = pattern.search(text)
        if match:
            return _epoch_iso(match.group(1))
    match = _RESET_JSON_STR_RE.search(text)
    if match:
        value = match.group(1).strip()
        if value:
            return value
    for pattern in (_RESET_TRY_AGAIN_RE, _RESET_RESETS_RE):
        match = pattern.search(text)
        if not match:
            continue
        value = _clean_reset_text(match.group(2))
        if not value:
            continue
        if (match.group(1) or "").lower() == "in":
            return f"in {value}"
        return value
    return None


def _quota_text_pattern():
    from pi_dash.runner.failure import RunFailureReason, _AGENT_TEXT_RULES

    for reason, pattern in _AGENT_TEXT_RULES:
        if reason == RunFailureReason.AGENT_PROVIDER_QUOTA:
            return pattern
    raise LookupError("quota text rule missing")


def extract_quota_message(detail: str) -> str | None:
    """The provider's own quota message: the first line of ``detail`` the
    quota classifier rule matches, with the runner's assembly prefixes
    removed. ``None`` when no line says anything quota-like."""

    pattern = _quota_text_pattern()
    for line in str(detail or "").splitlines():
        cleaned = line.strip()
        if cleaned.startswith("- "):
            cleaned = cleaned[2:].strip()
        for prefix in _QUOTA_LINE_PREFIXES:
            if cleaned.startswith(prefix):
                cleaned = cleaned[len(prefix) :].strip()
        if cleaned and pattern.search(cleaned):
            return cleaned[:_QUOTA_MESSAGE_MAX_CHARS]
    return None


def _single_line(value: str) -> str:
    return " ".join(str(value or "").split())


def _enrich_quota_error(detail: str, *, runner: Any = None, model: Any = None) -> str:
    provider = infer_agent_label(runner=runner, error=detail, model=model)
    runner_name = _single_line(getattr(runner, "name", "") or "")
    resets_at = extract_quota_reset(detail)
    message = extract_quota_message(detail)

    subject = provider or "the AI agent"
    if runner_name:
        subject = f'{subject} on runner "{runner_name}"'
    reset_clause = f"resets at {resets_at}" if resets_at else "reset time not reported"
    return (
        f"{_QUOTA_HEADER_PREFIX} {subject}; {reset_clause}.\n"
        f"{_QUOTA_FIELD_PROVIDER}{provider or _QUOTA_UNKNOWN}\n"
        f"{_QUOTA_FIELD_RUNNER}{runner_name or _QUOTA_UNKNOWN}\n"
        f"{_QUOTA_FIELD_RESETS}{resets_at or _QUOTA_NOT_REPORTED}\n"
        f"{_QUOTA_FIELD_MESSAGE}{message or _QUOTA_NOT_REPORTED}\n\n"
        f"{_ENRICHED_RAW_ERROR_MARKER}\n"
        f"{detail}"
    )


def quota_context(detail: str) -> dict[str, str | None]:
    """``error_diagnostic["quota"]``: provider, runner, reset time and the
    provider's message for a quota failure. Read from the enriched header
    when the write path stored one, otherwise extracted from the raw text
    (provider and runner are then unknown)."""

    text = str(detail or "")
    if text.startswith(_QUOTA_HEADER_PREFIX) and _ENRICHED_RAW_ERROR_MARKER in text:
        header = text.split(_ENRICHED_RAW_ERROR_MARKER, 1)[0]
        fields: dict[str, str] = {}
        for line in header.splitlines():
            for prefix in (_QUOTA_FIELD_PROVIDER, _QUOTA_FIELD_RUNNER, _QUOTA_FIELD_RESETS, _QUOTA_FIELD_MESSAGE):
                if line.startswith(prefix) and prefix not in fields:
                    fields[prefix] = line[len(prefix) :].strip()

        def _value(prefix: str, missing: str) -> str | None:
            value = fields.get(prefix, "")
            return None if not value or value == missing else value

        return {
            "provider": _value(_QUOTA_FIELD_PROVIDER, _QUOTA_UNKNOWN),
            "runner_name": _value(_QUOTA_FIELD_RUNNER, _QUOTA_UNKNOWN),
            "resets_at": _value(_QUOTA_FIELD_RESETS, _QUOTA_NOT_REPORTED),
            "provider_message": _value(_QUOTA_FIELD_MESSAGE, _QUOTA_NOT_REPORTED),
        }
    return {
        "provider": None,
        "runner_name": None,
        "resets_at": extract_quota_reset(text),
        "provider_message": extract_quota_message(text),
    }


def _quota_action(context: dict[str, str | None]) -> str:
    provider = context.get("provider")
    runner_name = context.get("runner_name")
    resets_at = context.get("resets_at")
    subject = f"The {provider} account" if provider else "The provider account"
    if runner_name:
        subject = f'{subject} on runner "{runner_name}"'
    reset_clause = f" (resets {resets_at})" if resets_at else ""
    return f"{subject} is out of quota or credits{reset_clause}. Add credits or raise the limit, then re-run."


# Display routing for the stored canonical taxonomy
# (``pi_dash.runner.failure.RunFailureReason``): reason → (kind, source,
# source_label, action). ``kind`` keeps the pre-taxonomy token where one
# existed (``agent_authentication``, ``agent_model_access``,
# ``runner_lifecycle``, ``agent_stalled``) so existing UI switches keep
# matching; new reasons introduce new tokens, which the UI renders via its
# raw-token fallback. Deriving this from the stored reason is what keeps
# the display and the ticker policy from drifting (PDASHOSS01-183).
_REASON_DISPLAY: dict[str, tuple[str, str, str, str]] = {
    "workspace_setup": (
        "workspace_setup",
        "pidash_runner",
        "Pi Dash runner",
        "Fix the runner machine's workspace / repository clone configuration, then re-run.",
    ),
    "git_auth": (
        "git_auth",
        "pidash_runner",
        "Pi Dash runner",
        "Fix the runner machine's git credentials for this repository, then re-run.",
    ),
    "network": (
        "runner_network",
        "pidash_runner",
        "Pi Dash runner",
        "Retried automatically — check the runner machine's network if it persists.",
    ),
    "runner_offline": (
        "runner_lifecycle",
        "pidash_runner",
        "Pi Dash runner",
        "Check runner service status and restart the runner if it should still accept work.",
    ),
    "daemon_restart": (
        "runner_lifecycle",
        "pidash_runner",
        "Pi Dash runner",
        "The runner daemon restarted; the next run picks the work back up.",
    ),
    "assign_rejected_busy": (
        "runner_lifecycle",
        "pidash_runner",
        "Pi Dash runner",
        "Retried automatically — the runner was still finishing its previous run.",
    ),
    "timeout": (
        "agent_stalled",
        "agent",
        "Agent CLI",
        "Inspect the runner machine for a stuck agent process or long-running tool call.",
    ),
    "max_turns": (
        "max_turns",
        "agent",
        "Agent CLI",
        "The agent hit its turn budget; re-run to continue, or split the task.",
    ),
    "internal": ("internal", "pidash_cloud", "Pi Dash cloud", ""),
    "agent_error.provider_auth_or_access": (
        "agent_authentication",
        "agent",
        "Agent CLI",
        "",  # action is composed with the inferred agent label below
    ),
    "agent_error.provider_quota_limit": (
        "agent_quota",
        "agent",
        "Agent CLI",
        "The provider account is out of quota or credits. Add credits or raise the limit, then re-run.",
    ),
    "agent_error.provider_capacity_or_rate_limit": (
        "agent_rate_limit",
        "agent",
        "Agent CLI",
        "The provider is rate-limiting or at capacity; this usually clears on its own. Re-run later.",
    ),
    "agent_error.provider_server_error": (
        "provider_server_error",
        "agent",
        "Agent CLI",
        "Provider-side server error; re-run later.",
    ),
    "agent_error.provider_network": (
        "provider_network",
        "agent",
        "Agent CLI",
        "Retried automatically — check the runner machine's network if it persists.",
    ),
    "agent_error.context_overflow": (
        "agent_context_overflow",
        "agent",
        "Agent CLI",
        "The session outgrew the model's context window; the next run starts a fresh session automatically.",
    ),
    "agent_error.model_not_found_or_unavailable": (
        "agent_model_access",
        "agent",
        "Agent CLI",
        "Choose a model the agent account can access, then retry the run.",
    ),
    "agent_error.missing_executable": (
        "agent_missing_executable",
        "agent",
        "Agent CLI",
        "Install the agent CLI on the runner machine (or fix its PATH), then restart the Pi Dash runner.",
    ),
    "agent_error.missing_config": (
        "agent_missing_config",
        "agent",
        "Agent CLI",
        "Fix the agent CLI's configuration (API key / config file) on the runner machine, then re-run.",
    ),
    "agent_error.unsupported_version": (
        "agent_unsupported_version",
        "agent",
        "Agent CLI",
        "Update the agent CLI on the runner machine to a supported version, then re-run.",
    ),
    "agent_error.empty_or_unparseable_output": (
        "agent_output",
        "agent",
        "Agent CLI",
        "The agent produced no parseable output; re-run. If it persists, inspect the agent CLI on the runner machine.",
    ),
    "agent_error.process_failure": (
        "agent_crash",
        "agent",
        "Agent CLI",
        "Inspect the run's error detail / stderr tail on the runner machine.",
    ),
    "agent_error.unknown": ("unknown", "unknown", "Unknown", ""),
}


def _diagnostic_from_reason(reason: str, detail: str) -> dict[str, Any] | None:
    display = _REASON_DISPLAY.get(reason)
    if display is None:
        return None
    kind, source, source_label, action = display
    summary = _first_non_empty_line(detail)
    agent_label = _agent_label_from_enriched_error(detail)
    if kind == "agent_authentication":
        action_agent = agent_label or "the agent CLI"
        action = f"Re-authenticate {action_agent} on the runner machine, then restart the Pi Dash runner."
    if source == "agent" and agent_label:
        source_label = agent_label
    quota = None
    if reason == _QUOTA_REASON:
        quota = quota_context(detail)
        action = _quota_action(quota)
        if quota["provider"]:
            source_label = quota["provider"]
    diagnostic = {
        "source": source,
        "source_label": source_label,
        "kind": kind,
        "summary": summary,
        "action": action,
        "failure_reason": reason,
    }
    if quota is not None:
        diagnostic["quota"] = quota
    return diagnostic


def classify_run_error(error: str, failure_reason: str = "") -> dict[str, Any] | None:
    """Return a compact diagnostic for a stored run error.

    ``source`` answers the operator question "did Pi Dash fail, or did the
    spawned agent fail?" while ``kind`` is a stable-ish category the UI can
    render without brittle text matching.

    When the run carries a stored ``failure_reason`` (every run failed
    since PDASHOSS01-183, plus the backfill), the diagnostic is derived
    from it — the same value the ticker policy reads — so display and
    policy cannot drift. The text rules below remain as the fallback for
    rows without one.
    """

    detail = (error or "").strip()
    reason = str(failure_reason or "").strip()
    if reason:
        diagnostic = _diagnostic_from_reason(reason, detail)
        if diagnostic is not None:
            return diagnostic
    if not detail:
        return None

    lowered = detail.lower()
    summary = _first_non_empty_line(detail)
    agent_label = _agent_label_from_enriched_error(detail)

    if (
        "invalid authentication credentials" in lowered
        or "authentication_failed" in lowered
        or "failed to authenticate" in lowered
    ):
        action_agent = agent_label or "the agent CLI"
        return {
            "source": "agent",
            "source_label": agent_label or "Agent CLI",
            "kind": "agent_authentication",
            "summary": summary,
            "action": f"Re-authenticate {action_agent} on the runner machine, then restart the Pi Dash runner.",
        }

    if "selected model" in lowered and ("may not exist" in lowered or "may not have access" in lowered):
        return {
            "source": "agent",
            "source_label": "Agent CLI",
            "kind": "agent_model_access",
            "summary": summary,
            "action": "Choose a model the agent account can access, then retry the run.",
        }

    if "runner_not_found" in lowered or "runner_gone" in lowered or "run_not_owned_by_runner" in lowered:
        return {
            "source": "pidash_cloud",
            "source_label": "Pi Dash cloud",
            "kind": "runner_registration",
            "summary": summary,
            "action": "Remove or re-add the stale local runner registration.",
        }

    if "daemon shutdown requested" in lowered or "runner revoked" in lowered or "session_evicted" in lowered:
        return {
            "source": "pidash_runner",
            "source_label": "Pi Dash runner",
            "kind": "runner_lifecycle",
            "summary": summary,
            "action": "Check runner service status and restart the runner if it should still accept work.",
        }

    if "agent stalled" in lowered or "without new agent events" in lowered:
        return {
            "source": "agent",
            "source_label": "Agent CLI",
            "kind": "agent_stalled",
            "summary": summary,
            "action": "Inspect the runner machine for a stuck agent process or long-running tool call.",
        }

    return {
        "source": "unknown",
        "source_label": "Unknown",
        "kind": "unknown",
        "summary": summary,
        "action": "",
    }

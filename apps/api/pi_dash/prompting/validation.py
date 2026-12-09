# Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.
# DEPRECATED (2026-12-07): the Python/Django backend is deprecated and frozen.
# The active backend is rust-api/. Do not change or build on this file —
# make the change in rust-api/ instead.

"""Save-time override validation (design §6.3).

An override body cannot be saved unless it (1) parses as Jinja and (2) renders
cleanly as part of the *full* prompt — for **every kind whose recipe contains
the section** — against two synthetic contexts: one fully populated and one
minimal (all optionals empty). This catches typo'd variables, kind-mismatched
variables (a shared section referencing ``issue.*`` while also used by the
scheduler kind), missing-``{% if %}`` traps, and cross-section interactions
before they can fail a real run.

The sample contexts mirror the keys emitted by ``context.build_context`` /
``context.build_scheduler_context``; ``tests/unit/prompting/test_validation.py``
asserts they stay in sync with the builders.
"""

from __future__ import annotations

from typing import Any, Dict, List

from pi_dash.prompting import recipes, registry, work_types
from pi_dash.prompting.composer import ResolvedSection, _assemble, resolve_section
from pi_dash.prompting.renderer import (
    PromptRenderError,
    PromptSyntaxError,
    render,
    validate_syntax,
)

#: Mirrors ``registry.MAX_SECTION_BODY_LENGTH`` — restated for the validator's
#: own error message.
MAX_BODY_LENGTH = registry.MAX_SECTION_BODY_LENGTH


class OverrideValidationError(Exception):
    """Raised when a candidate override body fails save-time validation."""


def _issue_sample(kind: str, *, populated: bool) -> Dict[str, Any]:
    """Issue-context sample matching ``context.build_context`` keys."""
    if populated:
        return {
            "issue": {
                "id": "00000000-0000-0000-0000-000000000001",
                "identifier": "SAMPLE-1",
                "title": "Sample issue title",
                "description": "Sample description body.",
                "state": "In Progress",
                "state_group": "started",
                "priority": "medium",
                "labels": ["backend", "bug"],
                "assignees": ["Sample Assignee"],
                "url": "/sample/projects/p/issues/i",
                "target_date": "2026-01-01",
                "project_states": [
                    {"name": "In Progress", "group": "started", "description": "Active"},
                    {"name": "In Review", "group": "review", "description": "Awaiting human review"},
                    {"name": "In Test", "group": "test", "description": "Testing / QA"},
                    {"name": "AI Completed", "group": "completed", "description": "Finished by agent"},
                    {"name": "Done", "group": "completed", "description": "Finished"},
                ],
            },
            "workspace": {"slug": "sample-ws", "name": "Sample Workspace"},
            "project": {
                "id": "00000000-0000-0000-0000-000000000002",
                "identifier": "SAMPLE",
                "name": "Sample Project",
                "description": "Sample project description.",
            },
            "work_type": {"key": "software", "title": "Software"},
            "repo": {
                "url": "https://example.com/repo.git",
                "base_branch": "main",
                "work_branch": "pi-dash/sample-1",
                "provider": "github",
                "provider_display_name": "GitHub",
                "host_url": "https://github.com",
                "full_name": "sample-org/sample-repo",
                "code_review_term": "pull request",
            },
            "code_reviews": [
                {
                    "url": "https://github.com/sample-org/sample-repo/pull/7",
                    "title": "Sample PR title",
                    "state": "open",
                    "merged": False,
                    "draft": False,
                    "provider": "github",
                    "external_iid": "7",
                },
            ],
            "parent": {
                "identifier": "SAMPLE-0",
                "title": "Parent issue",
                "state": "In Test",
                "work_branch": "pi-dash/sample-0",
                "description": "Parent description.",
                "comments_count": 3,
            },
            "lineage": [
                {"identifier": "SAMPLE-1", "title": "Sample issue title"},
                {"identifier": "SAMPLE-0", "title": "Parent issue"},
                {"identifier": "SAMPLE-root", "title": "Root issue"},
            ],
            "children": [
                {"identifier": "SAMPLE-2", "title": "Child issue", "state": "Backlog"},
            ],
            "related": [
                {"identifier": "SAMPLE-9", "title": "Related issue", "state": "Cancelled"},
            ],
            "blocked_by": [
                {"identifier": "SAMPLE-3", "title": "Blocker issue", "state": "In Review", "state_group": "review"},
            ],
            "blocking": [
                {"identifier": "SAMPLE-4", "title": "Dependent issue", "state": "Todo", "state_group": "unstarted"},
            ],
            "other_relations": [
                {
                    "identifier": "SAMPLE-5",
                    "title": "Implementing issue",
                    "state": "Backlog",
                    "state_group": "backlog",
                    "relation": "Implemented by",
                },
            ],
            "open_blockers": ["SAMPLE-3"],
            "has_open_blockers": True,
            "run": {
                "id": "00000000-0000-0000-0000-000000000003",
                "kind": kind,
                "attempt": 2,
                "turn_number": 1,
                "trigger": "tick",
                "executor_kind": "local_runner",
            },
            "available_tools": [],
            "unavailable_capabilities": [],
            # Populated means every optional branch renders: this run carries
            # deployment-provided toolsets, so the section's extra-tools block and
            # its schema-fetch instruction are both exercised. With both samples
            # False the block never rendered here and a broken override inside it
            # saved cleanly, then failed at run time under StrictUndefined.
            "extra_toolsets": True,
            "extra_toolsets_schema_tool": "sample_get_tool_schema",
            "limits": {},
            "tick": {
                # A wait run is a run (PDASHOSS01-211): with two waits the cap
                # is the pool plus those two, so 5 of 12 with 7 remaining. The
                # netted shape this used to carry is no longer producible.
                "count": 5,
                "cap": 12,
                "remaining": 7,
                "waited": 2,
                "wait_allowance": 8,
                "spent": False,
                "clock_live": True,
                "interval_seconds": 10800,
                "interval_human": "3 hours",
            },
            "comments_section": "### Comment 1 — Human: Sample at 2026-01-01\n\nHello.",
            "parent_done_payload": '{\n  "pr_url": "https://example.com/pr/1"\n}',
            "workpad_body": "### Phase\n- investigating",
        }
    # Minimal: every key present, all optionals empty/None.
    return {
        "issue": {
            "id": "00000000-0000-0000-0000-000000000001",
            "identifier": "SAMPLE-1",
            "title": "",
            "description": "",
            "state": "",
            "state_group": "",
            "priority": "none",
            "labels": [],
            "assignees": [],
            "url": "",
            "target_date": None,
            "project_states": [],
        },
        "workspace": {"slug": "sample-ws", "name": ""},
        "project": {"id": "", "identifier": "SAMPLE", "name": "", "description": ""},
        "work_type": {"key": "general", "title": "General"},
        "repo": {
            "url": None,
            "base_branch": None,
            "work_branch": None,
            "provider": None,
            "provider_display_name": "Git provider",
            "host_url": None,
            "full_name": None,
            "code_review_term": "code review",
        },
        "code_reviews": [],
        "parent": None,
        "lineage": None,
        "children": [],
        "related": [],
        "blocked_by": [],
        "blocking": [],
        "other_relations": [],
        "open_blockers": [],
        "has_open_blockers": False,
        "run": {
            "id": "00000000-0000-0000-0000-000000000003",
            "kind": kind,
            "attempt": 1,
            "turn_number": 1,
            "trigger": "state_transition",
            "executor_kind": "local_runner",
        },
        "available_tools": [],
        "unavailable_capabilities": [],
        "extra_toolsets": False,
        "extra_toolsets_schema_tool": "",
        "limits": {},
        "tick": None,
        "comments_section": "(no comments on this issue yet)",
        "parent_done_payload": "(no parent run done payload available)",
        "workpad_body": "",
    }


def _scheduler_sample(*, populated: bool) -> Dict[str, Any]:
    """Scheduler-context sample matching ``context.build_scheduler_context``."""
    if populated:
        return {
            "workspace": {"slug": "sample-ws", "name": "Sample Workspace"},
            "project": {
                "id": "00000000-0000-0000-0000-000000000002",
                "identifier": "SAMPLE",
                "name": "Sample Project",
                "description": "Sample project description.",
            },
            "scheduler": {
                "slug": "nightly-audit",
                "name": "Nightly Audit",
                "description": "Scan for issues nightly.",
            },
            "run": {
                "id": "00000000-0000-0000-0000-000000000003",
                "kind": recipes.KIND_SCHEDULER,
                "attempt": 1,
                "turn_number": 1,
                "executor_kind": "local_runner",
            },
            "available_tools": [],
            "unavailable_capabilities": [],
            # Populated means every optional branch renders: this run carries
            # deployment-provided toolsets, so the section's extra-tools block and
            # its schema-fetch instruction are both exercised. With both samples
            # False the block never rendered here and a broken override inside it
            # saved cleanly, then failed at run time under StrictUndefined.
            "extra_toolsets": True,
            "extra_toolsets_schema_tool": "sample_get_tool_schema",
            "limits": {},
            "scheduler_task_body": "Audit the codebase for TODOs.",
        }
    return {
        "workspace": {"slug": "sample-ws", "name": ""},
        "project": {"id": "", "identifier": "SAMPLE", "name": "", "description": ""},
        "scheduler": {"slug": "s", "name": "", "description": ""},
        "run": {
            "id": "00000000-0000-0000-0000-000000000003",
            "kind": recipes.KIND_SCHEDULER,
            "attempt": 1,
            "turn_number": 1,
            "executor_kind": "local_runner",
        },
        "available_tools": [],
        "unavailable_capabilities": [],
        "extra_toolsets": False,
        "extra_toolsets_schema_tool": "",
        "limits": {},
        "scheduler_task_body": "",
    }


def sample_contexts(kind: str) -> List[Dict[str, Any]]:
    """Return the (populated, minimal) sample contexts for ``kind``."""
    if kind == recipes.KIND_SCHEDULER:
        return [_scheduler_sample(populated=True), _scheduler_sample(populated=False)]
    return [_issue_sample(kind, populated=True), _issue_sample(kind, populated=False)]


def compositions_for_section(section_key: str) -> List[tuple]:
    """All ``(kind, work_type)`` compositions containing ``section_key``.

    Recipes carry work-type slots, so membership depends on the work type: a
    core section appears for every work type, a work-type section
    (``software.execute``) only where its work type fills the slot. Cloud
    recipes have no slots and contribute one entry per matching kind (the
    work type is irrelevant there and recorded as the default).
    """
    combos: List[tuple] = []
    for table in (recipes.RECIPES, recipes.MANAGED_RECIPES):
        for kind, entries in table.items():
            for work_type in work_types.WORK_TYPES:
                combo = (kind, work_type)
                if combo not in combos and section_key in work_types.expand(entries, work_type):
                    combos.append(combo)
    for kind, keys in recipes.CLOUD_RECIPES.items():
        combo = (kind, work_types.DEFAULT_WORK_TYPE)
        if section_key in keys and combo not in combos:
            combos.append(combo)
    return combos


def kinds_for_section(section_key: str) -> List[str]:
    """All recipe kinds whose recipe can contain ``section_key`` (under any
    work type)."""
    kinds: List[str] = []
    for kind, _work_type in compositions_for_section(section_key):
        if kind not in kinds:
            kinds.append(kind)
    return kinds


def _compose_with_candidate(
    kind: str, work_type: str, section_key: str, candidate_body: str, *, workspace, project, user
):
    """Assemble ``kind`` (for ``work_type``) with ``section_key`` forced to
    ``candidate_body``.

    Other sections resolve normally (existing overrides + defaults) so the
    candidate is validated in the real assembled context, not in isolation.
    """
    section = registry.get_section(section_key)
    resolved: List[ResolvedSection] = []
    for key in work_types.expand(recipes.recipe_for(kind), work_type):
        if key == section_key:
            resolved.append(
                ResolvedSection(
                    key=section.key,
                    title=section.title,
                    customizable=section.customizable,
                    body=candidate_body,
                    source="candidate",
                    version=0,
                )
            )
        else:
            resolved.append(resolve_section(key, workspace=workspace, project=project, user=user))
    template_body, _manifest = _assemble(resolved)
    return template_body


def validate_override(section_key: str, candidate_body: str, *, workspace, project=None, user=None) -> None:
    """Validate a candidate override body. Raises on the first failure.

    Steps (design §6.3):
    1. Length cap + Jinja syntax parse.
    2. For every kind containing the section: assemble the full prompt with the
       candidate slotted in and render it against the populated AND minimal
       sample contexts for that kind.
    """
    section = registry.get_section(section_key)
    if section.is_locked:
        raise OverrideValidationError(f"section {section_key!r} is locked and cannot be overridden")
    if len(candidate_body) > MAX_BODY_LENGTH:
        raise OverrideValidationError(
            f"override body exceeds {MAX_BODY_LENGTH}-character limit (got {len(candidate_body)} characters)"
        )
    try:
        validate_syntax(candidate_body)
    except PromptSyntaxError as exc:
        raise OverrideValidationError(f"invalid Jinja syntax: {exc}") from exc

    combos = compositions_for_section(section_key)
    if not combos:
        # Fail closed: a section present in the registry but in no recipe would
        # otherwise be saved with zero render validation, and silently become
        # live if a future recipe adds it. Refuse rather than save unvalidated.
        raise OverrideValidationError(
            f"section {section_key!r} is not used by any prompt kind; "
            "it cannot be overridden until a recipe references it"
        )
    for kind, work_type in combos:
        template_body = _compose_with_candidate(
            kind, work_type, section_key, candidate_body, workspace=workspace, project=project, user=user
        )
        for ctx in sample_contexts(kind):
            try:
                render(template_body, ctx)
            except PromptRenderError as exc:
                raise OverrideValidationError(
                    f"override for section {section_key!r} fails to render as part of the {kind!r} prompt "
                    f"(work type {work_type!r}): {exc}"
                ) from exc

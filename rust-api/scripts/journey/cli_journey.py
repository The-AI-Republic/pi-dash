# Copyright (c) Open Dash contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.
"""CLI journeys: drive the `pidash` binary against the local stack.

Covers create, edit, comment, change state, assign, relate and unrelate,
search/list, project list, states, labels, members, issue move and page
basics (create, get, update, list, archive). Delete, attachments, cycles
and modules have no CLI command and are covered on the web app.

Reads the seeded world from ``JOURNEY_SEED_FILE`` and the binary path from
``JOURNEY_CLI_BIN``; API access uses ``JOURNEY_API_TOKEN`` with
``JOURNEY_API_URL`` (never printed).
"""

from __future__ import annotations

import json
import os
import subprocess
import sys
import time
from pathlib import Path
from typing import Any

CLI = os.environ.get("JOURNEY_CLI_BIN", "")
API_URL = os.environ.get("JOURNEY_API_URL", "")
TOKEN = os.environ.get("JOURNEY_API_TOKEN", "")
SEED_FILE = os.environ.get("JOURNEY_SEED_FILE", "")
TMPDIR = os.environ.get("TMPDIR", "/tmp")


def _load_seed() -> dict[str, Any]:
    if not SEED_FILE:
        raise SystemExit("cli journey: JOURNEY_SEED_FILE is not set")
    return json.loads(Path(SEED_FILE).read_text(encoding="utf-8"))


SEED = _load_seed()
CONFIG_DIR = str(Path(TMPDIR) / "cli-config")
DATA_DIR = str(Path(TMPDIR) / "cli-data")

# Unique suffix per process so reruns against one database do not collide.
RUN = f"{int(time.time()) % 100000}-{os.getpid()}"


def _env() -> dict[str, str]:
    env = dict(os.environ)
    env["PIDASH_API_URL"] = API_URL
    env["PIDASH_WORKSPACE_SLUG"] = SEED["workspace_slug"]
    env["PIDASH_TOKEN"] = TOKEN
    return env


def run(*args: str, expect_ok: bool = True, timeout: int = 60) -> subprocess.CompletedProcess[str]:
    cmd = [CLI, "--config-dir", CONFIG_DIR, "--data-dir", DATA_DIR, "--log", "error", *args]
    proc = subprocess.run(cmd, capture_output=True, text=True, env=_env(), timeout=timeout)
    if expect_ok and proc.returncode != 0:
        raise AssertionError(
            f"`pidash {' '.join(args[:3])}` exited {proc.returncode}: {proc.stderr.strip()[-600:]}"
        )
    return proc


def run_json(*args: str, expect_ok: bool = True) -> Any:
    proc = run(*args, expect_ok=expect_ok)
    text = proc.stdout.strip()
    if not text:
        raise AssertionError(f"`pidash {' '.join(args[:3])}` printed no JSON")
    try:
        return json.loads(text)
    except json.JSONDecodeError as exc:
        raise AssertionError(f"`pidash {' '.join(args[:3])}` output is not JSON: {text[:400]}") from exc


def _issue_identifier(payload: Any) -> str:
    if isinstance(payload, str):
        return payload.strip()
    if isinstance(payload, dict):
        for key in ("identifier", "issue_identifier"):
            if payload.get(key):
                return str(payload[key])
        issue = payload.get("issue")
        if isinstance(issue, dict):
            for key in ("identifier", "issue_identifier"):
                if issue.get(key):
                    return str(issue[key])
    raise AssertionError(f"no identifier in payload: {str(payload)[:300]}")


def _state_of(payload: dict[str, Any]) -> str:
    state = payload.get("state")
    if isinstance(state, dict):
        return str(state.get("name") or state.get("group") or "")
    detail = payload.get("state_detail")
    if isinstance(detail, dict) and detail.get("name"):
        return str(detail["name"])
    if isinstance(state, str):
        for name, state_id in SEED["states"].items():
            if state_id == state:
                return name
        return state
    return ""


def _assignee_names(payload: dict[str, Any]) -> list[str]:
    for key in ("assignees", "assignee_detail", "assignee_ids"):
        value = payload.get(key)
        if isinstance(value, list):
            names = []
            for row in value:
                if isinstance(row, dict):
                    names.append(str(row.get("display_name") or row.get("name") or row.get("id") or ""))
                else:
                    names.append(str(row))
            return names
    return []


def _issue_key(payload: dict[str, Any]) -> str:
    return str(payload.get("identifier") or payload.get("issue_identifier") or payload.get("id") or "")


def journey(name: str):
    def wrapper(fn):
        fn._journey_name = name
        return fn

    return wrapper


@journey("project list and members")
def project_list_and_members(ctx: dict[str, Any]) -> None:
    projects = run_json("project", "list")
    rows = projects.get("results") if isinstance(projects, dict) else projects
    if rows is None and isinstance(projects, dict):
        rows = projects.get("projects")
    assert isinstance(rows, list) and rows, f"project list empty: {str(projects)[:200]}"
    identifiers = {str(p.get("identifier")) for p in rows if isinstance(p, dict)}
    assert SEED["project_identifier"] in identifiers, f"project {SEED['project_identifier']} missing from {identifiers}"

    members = run_json("member", "list", "--project", SEED["project_identifier"])
    rows = members.get("results") if isinstance(members, dict) else members
    assert isinstance(rows, list) and rows, "member list empty"
    names = json.dumps(rows)
    assert SEED["member_name"] in names or SEED["member_email"] in names, "seeded member missing from member list"


@journey("workflow states and labels")
def states_and_labels(ctx: dict[str, Any]) -> None:
    states = run_json("state", "list", "--project", SEED["project_identifier"])
    rows = states.get("results") if isinstance(states, dict) else states
    assert isinstance(rows, list), f"state list not a list: {str(states)[:200]}"
    names = {str(s.get("name")) for s in rows if isinstance(s, dict)}
    for expected in ("Backlog", "In Progress", "In Review", "Done"):
        assert expected in names, f"state {expected} missing from {names}"

    label_name = f"journey-label-{RUN}"
    created = run_json("label", "create", "--project", SEED["project_identifier"], "--name", label_name)
    assert label_name in json.dumps(created), f"label create did not return {label_name}"
    labels = run_json("label", "list", "--project", SEED["project_identifier"])
    assert label_name in json.dumps(labels), "created label missing from label list"
    run("label", "delete", "--project", SEED["project_identifier"], label_name)


@journey("create work item")
def create_issue(ctx: dict[str, Any]) -> None:
    title = f"CLI created {RUN}"
    created = run_json(
        "issue", "create",
        "--project", SEED["project_identifier"],
        "--title", title,
        "--description", "Created by the CLI journey.",
        "--priority", "high",
        "--state", "In Progress",
        "--assignee", SEED["member_name"],
    )
    identifier = _issue_identifier(created)
    ctx["issue"] = identifier
    ctx["title"] = title
    fetched = run_json("issue", "get", identifier)
    issue = fetched.get("issue", fetched) if isinstance(fetched, dict) else fetched
    assert issue.get("name") == title or issue.get("title") == title, f"title not stored: {str(issue)[:300]}"
    assert _state_of(issue) == "In Progress", f"state not In Progress: {_state_of(issue)!r}"
    assert issue.get("priority") == "high", f"priority not high: {issue.get('priority')!r}"
    names = _assignee_names(issue)
    assert any(SEED["member_name"] in n or n == SEED["member_id"] for n in names), f"assignee missing: {names}"


@journey("edit work item, change state, reassign")
def edit_issue(ctx: dict[str, Any]) -> None:
    identifier = ctx["issue"]
    new_title = f"CLI edited {RUN}"
    run_json(
        "issue", "patch", identifier,
        "--title", new_title,
        "--description", "Edited by the CLI journey.",
        "--priority", "medium",
        "--state", "In Review",
        "--clear-assignees",
    )
    fetched = run_json("issue", "get", identifier)
    issue = fetched.get("issue", fetched) if isinstance(fetched, dict) else fetched
    assert issue.get("name") == new_title or issue.get("title") == new_title
    assert _state_of(issue) == "In Review", f"state not In Review: {_state_of(issue)!r}"
    assert issue.get("priority") == "medium", f"priority not medium: {issue.get('priority')!r}"
    assert not _assignee_names(issue), f"assignees not cleared: {_assignee_names(issue)}"

    # Put the member back so the assign flow is exercised in both directions.
    run_json("issue", "patch", identifier, "--assignee", SEED["member_name"])
    fetched = run_json("issue", "get", identifier)
    issue = fetched.get("issue", fetched) if isinstance(fetched, dict) else fetched
    assert _assignee_names(issue), "assignee not restored"

    listed = run_json("issue", "list", "--project", SEED["project_identifier"])
    assert identifier in json.dumps(listed), f"issue {identifier} missing from issue list"


@journey("comment add, list and update")
def comments(ctx: dict[str, Any]) -> None:
    identifier = ctx["issue"]
    body = f"CLI comment {RUN}"
    added = run_json("comment", "add", identifier, "--body", body)
    comment_id = added.get("id") if isinstance(added, dict) else None
    if comment_id is None and isinstance(added, dict):
        data = added.get("comment") or added.get("data")
        if isinstance(data, dict):
            comment_id = data.get("id")
    assert comment_id, f"comment add returned no id: {str(added)[:300]}"
    listed = run_json("comment", "list", identifier)
    assert body in json.dumps(listed), "posted comment missing from list"

    edited = f"CLI comment edited {RUN}"
    run_json("comment", "update", identifier, str(comment_id), "--body", edited)
    listed = run_json("comment", "list", identifier)
    assert edited in json.dumps(listed), "edited comment missing from list"
    assert body not in json.dumps(listed), "old comment body still present"


@journey("relate and unrelate work items")
def relations(ctx: dict[str, Any]) -> None:
    identifier = ctx["issue"]
    other = run(
        "issue", "create",
        "--project", SEED["project_identifier"],
        "--title", f"CLI relation target {RUN}",
        "--output", "id",
    ).stdout.strip()
    assert other, "relation target create returned no identifier"
    ctx["relation_target"] = other
    run_json("issue", "relate", identifier, "--blocked-by", other)
    rels = run_json("issue", "relations", identifier)
    assert other in json.dumps(rels), f"relation to {other} missing: {str(rels)[:300]}"
    run_json("issue", "unrelate", identifier, "--blocked-by", other)
    rels = run_json("issue", "relations", identifier)
    assert other not in json.dumps(rels), f"relation to {other} still present after unrelate"


@journey("move work item to another project")
def move_issue(ctx: dict[str, Any]) -> None:
    identifier = ctx["issue"]
    moved = run_json("issue", "move", identifier, "--project", SEED["other_project_identifier"])
    new_identifier = ""
    if isinstance(moved, dict):
        url = str(moved.get("url") or "")
        if "/browse/" in url:
            new_identifier = url.rsplit("/", 1)[-1]
        if not new_identifier and moved.get("sequence_id") is not None:
            new_identifier = f"{SEED['other_project_identifier']}-{moved['sequence_id']}"
    assert new_identifier.startswith(SEED["other_project_identifier"] + "-"), (
        f"issue move returned no new identifier: {str(moved)[:300]}"
    )
    fetched = run_json("issue", "get", new_identifier)
    issue = fetched.get("issue", fetched) if isinstance(fetched, dict) else fetched
    assert str(issue.get("project")) == str(SEED["other_project_id"]), (
        f"issue did not move to {SEED['other_project_identifier']}: {str(issue)[:300]}"
    )
    assert issue.get("id") == moved.get("id"), "moved issue changed id"


@journey("page create, update, list and archive")
def pages(ctx: dict[str, Any]) -> None:
    page_title = f"CLI page {RUN}"
    created = run_json(
        "page", "create",
        "--project", SEED["project_identifier"],
        "--title", page_title,
        "--body", "CLI page body",
    )
    page_id = created.get("id") if isinstance(created, dict) else None
    if page_id is None and isinstance(created, dict):
        page = created.get("page")
        if isinstance(page, dict):
            page_id = page.get("id")
    assert page_id, f"page create returned no id: {str(created)[:300]}"

    body = run("page", "get", "--project", SEED["project_identifier"], str(page_id), "--body-only").stdout
    assert "CLI page body" in body, f"page body missing: {body[:200]!r}"

    updated_title = f"CLI page edited {RUN}"
    run_json(
        "page", "update",
        "--project", SEED["project_identifier"],
        str(page_id),
        "--title", updated_title,
        "--body", "CLI page body edited",
    )
    listed = run_json("page", "list", "--project", SEED["project_identifier"])
    assert updated_title in json.dumps(listed), "edited page title missing from list"

    run_json("page", "archive", "--project", SEED["project_identifier"], str(page_id))
    listed = run_json("page", "list", "--project", SEED["project_identifier"])
    assert updated_title not in json.dumps(listed), "archived page still listed"
    archived = run_json("page", "list", "--project", SEED["project_identifier"], "--include-archived")
    assert updated_title in json.dumps(archived), "archived page missing with --include-archived"


JOURNEYS = [
    project_list_and_members,
    states_and_labels,
    create_issue,
    edit_issue,
    comments,
    relations,
    move_issue,
    pages,
]


def main() -> int:
    if not CLI or not API_URL or not TOKEN:
        raise SystemExit("cli journey: JOURNEY_CLI_BIN, JOURNEY_API_URL and JOURNEY_API_TOKEN must be set")
    Path(CONFIG_DIR).mkdir(parents=True, exist_ok=True)
    Path(DATA_DIR).mkdir(parents=True, exist_ok=True)
    ctx: dict[str, Any] = {}
    failed = 0
    for fn in JOURNEYS:
        name = fn._journey_name
        try:
            fn(ctx)
        except Exception as exc:  # noqa: BLE001 - each journey reports its own result
            failed += 1
            print(f"JOURNEY_RESULT cli {name} FAIL")
            print(f"cli journey [{name}]: {exc}", file=sys.stderr)
        else:
            print(f"JOURNEY_RESULT cli {name} PASS")
    return 1 if failed else 0


if __name__ == "__main__":
    raise SystemExit(main())

#!/usr/bin/env python3
# Copyright (c) 2023-present AI Republic, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.
"""Select the contract suites affected by a PR or requested explicitly.

The path -> suite table lives in AFFECTED_SUITES.json (one file). A changed
file under rust-api/ must match at least one entry in that table; if it does
not, selection fails and asks for an entry instead of silently running nothing.
The most specific matching pattern (longest pattern string) wins; equally
specific matches are unioned. PR body suites are added to the mapping result,
never subtracted from it.

An entry whose suite list is the sentinel ["*"] expands to every suite listed
in HTTP_SUITES.txt. Shared paths (the harness, crate sources, fixtures, the
runner script) use it so a change there always selects every affected suite,
including suites added to HTTP_SUITES.txt later.

The selected suites can also be split into shards for parallel workflow jobs
(--shards N writes shards_json); sharding never drops or duplicates suites.
"""

from __future__ import annotations

import argparse
import fnmatch
import json
import re
import sys
from pathlib import Path

HEADER_RE = re.compile(
    r"^\s*(?:[-*]\s*)?(?:\*\*)?(?:contract\s+)?(?:affected\s+)?suites?(?:\*\*)?\s*[:：]\s*(.*?)\s*$",
    re.IGNORECASE,
)
LIST_ITEM_RE = re.compile(r"^\s*[-*]\s+(.*?)\s*$")

# Mapping value that expands to every suite in HTTP_SUITES.txt.
ALL_SUITES = "*"


class SelectionError(Exception):
    pass


def load_http_suites(path: Path) -> list[str]:
    if not path.is_file():
        raise SelectionError(f"HTTP_SUITES file not found: {path}")
    suites = []
    for raw in path.read_text(encoding="utf-8").splitlines():
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        if not re.fullmatch(r"[A-Za-z0-9_]+", line):
            raise SelectionError(f"invalid suite name in {path}: {line!r}")
        suites.append(line)
    if not suites:
        raise SelectionError(f"HTTP_SUITES file has no suites: {path}")
    if len(set(suites)) != len(suites):
        raise SelectionError(f"duplicate suite name in {path}")
    return suites


def load_mapping(path: Path, http_suites: list[str]) -> list[tuple[str, list[str]]]:
    known = set(http_suites)
    if not path.is_file():
        raise SelectionError(f"affected suites mapping not found: {path}")
    try:
        data = json.loads(path.read_text(encoding="utf-8"))
    except json.JSONDecodeError as exc:
        raise SelectionError(f"invalid JSON in {path}: {exc}") from exc
    if not isinstance(data, dict) or not data:
        raise SelectionError(f"{path} must be a non-empty JSON object mapping glob patterns to suite lists")
    rules: list[tuple[str, list[str]]] = []
    for pattern, suites in data.items():
        if not isinstance(pattern, str) or not pattern:
            raise SelectionError(f"invalid pattern in {path}: {pattern!r}")
        if isinstance(suites, str):
            suites = [suites]
        if not isinstance(suites, list) or not all(isinstance(s, str) for s in suites):
            raise SelectionError(f"entry {pattern!r} in {path} must map to a list of suite names")
        if ALL_SUITES in suites:
            if suites != [ALL_SUITES]:
                raise SelectionError(
                    f"entry {pattern!r} in {path}: {ALL_SUITES!r} (all HTTP suites) must be the only suite value"
                )
            rules.append((pattern, list(http_suites)))
            continue
        for suite in suites:
            if suite not in known:
                raise SelectionError(
                    f"entry {pattern!r} in {path} names unknown suite {suite!r} (not in HTTP_SUITES.txt)"
                )
        rules.append((pattern, list(suites)))
    return rules


def split_tokens(value: str) -> list[str]:
    tokens = []
    for raw in re.split(r"[\s,;]+", value):
        token = raw.strip("`'\"*_.,:;()[]{}")
        if token:
            tokens.append(token)
    return tokens


def validate_suites(tokens: list[str], http_suites: set[str], source: str) -> list[str]:
    unknown = sorted({t for t in tokens if t not in http_suites})
    if unknown:
        raise SelectionError(
            f"{source} names unknown contract suite(s): {', '.join(unknown)} "
            "(add the suite to HTTP_SUITES.txt or fix the name)"
        )
    return tokens


def parse_pr_body_suites(body: str, http_suites: set[str]) -> list[str]:
    known = set(http_suites)
    found: list[str] = []
    saw_header = False
    in_empty_header = False
    for line in body.splitlines():
        match = HEADER_RE.match(line)
        if match:
            saw_header = True
            rest = match.group(1).strip()
            if rest:
                in_empty_header = False
                found.extend(validate_suites(split_tokens(rest), known, "PR body"))
            else:
                in_empty_header = True
            continue
        if in_empty_header:
            if not line.strip():
                in_empty_header = False
                continue
            item = LIST_ITEM_RE.match(line)
            if item:
                found.extend(validate_suites(split_tokens(item.group(1)), known, "PR body"))
                continue
            # A bare continuation line of suite names is also accepted.
            tokens = split_tokens(line)
            if tokens and all(t in known for t in tokens):
                found.extend(tokens)
                continue
            in_empty_header = False
    if saw_header:
        return dedupe(found)
    # Fallback: any whole-word mention of an HTTP suite name in the body.
    for suite in http_suites:
        if re.search(rf"(?<![A-Za-z0-9_]){re.escape(suite)}(?![A-Za-z0-9_])", body):
            found.append(suite)
    return dedupe(found)


def dedupe(values: list[str]) -> list[str]:
    seen: set[str] = set()
    out = []
    for value in values:
        if value not in seen:
            seen.add(value)
            out.append(value)
    return out


def select_mapped(
    changed_files: list[str],
    rules: list[tuple[str, list[str]]],
) -> tuple[list[str], list[str]]:
    suites: list[str] = []
    uncovered: list[str] = []
    for rel in sorted(set(changed_files)):
        if not (rel == "rust-api" or rel.startswith("rust-api/")):
            continue
        matches = [
            (len(pattern), pattern, entry_suites)
            for pattern, entry_suites in rules
            if fnmatch.fnmatchcase(rel, pattern)
        ]
        if not matches:
            uncovered.append(rel)
            continue
        longest = max(length for length, _, _ in matches)
        for length, _, entry_suites in matches:
            if length == longest:
                suites.extend(entry_suites)
    return dedupe(suites), uncovered


def split_shards(suites: list[str], shards: int) -> list[str]:
    """Split suites round-robin into at most `shards` space-joined groups."""
    if not suites:
        return []
    count = max(1, min(shards, len(suites)))
    groups: list[list[str]] = [[] for _ in range(count)]
    for index, suite in enumerate(suites):
        groups[index % count].append(suite)
    return [" ".join(group) for group in groups]


def write_github_output(path: str | None, outputs: dict[str, str]) -> None:
    if not path:
        return
    with open(path, "a", encoding="utf-8") as fh:
        for key, value in outputs.items():
            fh.write(f"{key}={value}\n")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--http-suites", required=True, type=Path)
    parser.add_argument("--mapping", required=True, type=Path)
    parser.add_argument("--event", required=True, choices=["pull_request", "workflow_dispatch"])
    parser.add_argument("--contract-label", default="false")
    parser.add_argument("--from-gate", default="false")
    parser.add_argument("--changed-files", type=Path)
    parser.add_argument("--pr-body-file", type=Path)
    parser.add_argument("--dispatch-suites", default="")
    parser.add_argument("--shards", type=int, default=1)
    parser.add_argument("--github-output")
    args = parser.parse_args()

    try:
        if args.shards < 1:
            raise SelectionError("--shards must be at least 1")
        http_suites = load_http_suites(args.http_suites)
        known = set(http_suites)
        mapping_path = args.mapping
        rules = load_mapping(mapping_path, http_suites)
        contract_label = args.contract_label.lower() == "true"
        from_gate = args.from_gate.lower() == "true"

        if args.event == "workflow_dispatch":
            requested = validate_suites(
                split_tokens(args.dispatch_suites), known, "workflow_dispatch suites input"
            )
            if not requested:
                raise SelectionError(
                    "workflow_dispatch needs a non-empty suites input (space- or comma-separated HTTP suite names)"
                )
            suites = dedupe(requested)
            run = True
            reason = "workflow_dispatch suite list"
        else:
            changed: list[str] = []
            if args.changed_files and args.changed_files.is_file():
                changed = [
                    line.strip()
                    for line in args.changed_files.read_text(encoding="utf-8").splitlines()
                    if line.strip()
                ]
            rust_changed = [p for p in changed if p == "rust-api" or p.startswith("rust-api/")]
            active = bool(rust_changed) if from_gate else contract_label
            if not active:
                suites = []
                run = False
                reason = (
                    "no rust-api/ changes on this PR"
                    if from_gate
                    else "PR is not labelled 'contract' (required gate runs rust-api/ changes)"
                )
            else:
                body = ""
                if args.pr_body_file and args.pr_body_file.is_file():
                    body = args.pr_body_file.read_text(encoding="utf-8")
                body_suites = parse_pr_body_suites(body, http_suites)
                if rust_changed:
                    mapped, uncovered = select_mapped(rust_changed, rules)
                    if uncovered:
                        raise SelectionError(
                            "changed file(s) under rust-api/ are not covered by any entry in "
                            f"{mapping_path}: {', '.join(uncovered)}. Add a path-to-suite entry "
                            "(or an explicit [] entry when no HTTP contract suite applies)."
                        )
                    if not body_suites:
                        raise SelectionError(
                            "PR changes rust-api/ but names no contract suites in its body; "
                            "add a line like 'Contract suites: web_edge body_limit' using suite "
                            "names from rust-api/contract-tests/HTTP_SUITES.txt"
                        )
                    suites = [s for s in http_suites if s in set(mapped) | set(body_suites)]
                    reason = "changes under rust-api/ (changed-file mapping + PR body)"
                else:
                    if not body_suites:
                        raise SelectionError(
                            "PR is labelled 'contract' but names no contract suites in its body; "
                            "add a line like 'Contract suites: web_edge body_limit' using suite "
                            "names from rust-api/contract-tests/HTTP_SUITES.txt"
                        )
                    suites = [s for s in http_suites if s in set(body_suites)]
                    reason = "PR labelled 'contract' (PR body suites)"
                run = True

        shards = split_shards(suites, args.shards) if run else []
        outputs = {
            "run": "true" if run else "false",
            "suites": " ".join(suites),
            "suites_json": json.dumps(suites),
            "shards_json": json.dumps(shards),
        }
        write_github_output(args.github_output, outputs)
        if run:
            print(f"contract-affected: running {len(suites)} suite(s) ({reason}): {' '.join(suites)}")
        else:
            print(f"contract-affected: nothing to run ({reason})")
        return 0
    except SelectionError as exc:
        print(f"contract-affected: error: {exc}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())

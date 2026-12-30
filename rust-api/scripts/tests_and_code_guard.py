#!/usr/bin/env python3
"""Refuse a pull request that changes production code and contract tests together.

Tests and production code never share a pull request: the contract cases
that pin an action's behaviour are merged before the code that changes it.
A PR into `new_bk_dev` that changes production code under `rust-api/crates/`
while it also changes files under `rust-api/contract-tests/` or
`rust-api/fixtures/` fails, unless it cites a `DIFF-n` row that it adds in
the same PR to `.ai_design/validation/differences.md`.

Production code under `rust-api/crates/` is every changed file there except
test targets and test-only helpers: files inside a crate's `tests/`
directory, and Rust files named `tests.rs`, `test_*.rs` or `*_test.rs`.

A DIFF row is added in the same PR when an added line of the ledger diff is
a table row `| DIFF-n | ...`. It is cited when the PR body mentions the same
`DIFF-n` id as a whole word.

Pure stdlib, no DB, no git calls.

Usage:
    python3 scripts/tests_and_code_guard.py \
        --changed-files CHANGED --ledger-diff LEDGER.diff --pr-body-file BODY
"""

from __future__ import annotations

import argparse
import re
import sys
from pathlib import Path

PRODUCTION_ROOT = "rust-api/crates/"
CONTRACT_TESTS_ROOT = "rust-api/contract-tests/"
FIXTURES_ROOT = "rust-api/fixtures/"
LEDGER_PATH = ".ai_design/validation/differences.md"

# An added markdown table row whose first cell is a DIFF-n id.
RE_ADDED_DIFF_ROW = re.compile(r"^\+\s*\|\s*(DIFF-\d+)\s*\|")
RE_DIFF_CITE = re.compile(r"\bDIFF-\d+\b")


def is_test_path(rel: str) -> bool:
    """Return True for test targets and test-only helpers under a crate."""
    parts = rel.split("/")
    # rust-api/crates/<crate>/<rest...>
    rest = parts[3:]
    if "tests" in rest[:-1]:
        return True
    name = parts[-1]
    return name == "tests.rs" or name.startswith("test_") or name.endswith("_test.rs")


def is_production_code(rel: str) -> bool:
    return rel.startswith(PRODUCTION_ROOT) and not is_test_path(rel)


def is_protected_test_file(rel: str) -> bool:
    return rel.startswith(CONTRACT_TESTS_ROOT) or rel.startswith(FIXTURES_ROOT)


def read_lines(path: Path | None) -> list[str]:
    if path is None or not path.is_file():
        return []
    return [line.strip() for line in path.read_text(encoding="utf-8").splitlines() if line.strip()]


def read_text(path: Path | None) -> str:
    if path is None or not path.is_file():
        return ""
    return path.read_text(encoding="utf-8")


def added_diff_ids(ledger_diff: str) -> list[str]:
    found: list[str] = []
    for line in ledger_diff.splitlines():
        match = RE_ADDED_DIFF_ROW.match(line)
        if match and match.group(1) not in found:
            found.append(match.group(1))
    return found


def cited_diff_ids(body: str) -> set[str]:
    return set(RE_DIFF_CITE.findall(body))


def check(changed: list[str], ledger_diff: str, pr_body: str) -> tuple[bool, str]:
    """Return (ok, message) for one pull request."""
    production = sorted({p for p in changed if is_production_code(p)})
    protected = sorted({p for p in changed if is_protected_test_file(p)})
    if not production or not protected:
        return True, (
            "tests_and_code_guard: ok "
            f"(production_files={len(production)}, protected_test_files={len(protected)})"
        )

    added = added_diff_ids(ledger_diff)
    cited_and_added = [d for d in added if d in cited_diff_ids(pr_body)]
    if cited_and_added:
        return True, (
            "tests_and_code_guard: ok (DIFF row added in this PR and cited: "
            + ", ".join(cited_and_added)
            + ")"
        )

    message = [
        "tests_and_code_guard: FAIL",
        "This PR changes production code under rust-api/crates/ and also changes files under",
        "rust-api/contract-tests/ or rust-api/fixtures/:",
        "  production code:",
        *(f"    {p}" for p in production),
        "  protected test files:",
        *(f"    {p}" for p in protected),
        "",
        "Merge the tests in a separate PR before the code they protect.",
        "If this PR deliberately changes behaviour, add a DIFF-n row to",
        f"{LEDGER_PATH} in this PR and cite that DIFF-n id in the PR body.",
    ]
    if added:
        message.append(
            "DIFF rows added in this PR but not cited in the PR body: " + ", ".join(added)
        )
    elif ledger_diff.strip():
        message.append(
            f"The diff of {LEDGER_PATH} adds no DIFF-n table row in this PR."
        )
    return False, "\n".join(message)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--changed-files", type=Path, required=True)
    parser.add_argument("--ledger-diff", type=Path)
    parser.add_argument("--pr-body-file", type=Path)
    args = parser.parse_args()

    ok, message = check(
        read_lines(args.changed_files),
        read_text(args.ledger_diff),
        read_text(args.pr_body_file),
    )
    stream = sys.stdout if ok else sys.stderr
    print(message, file=stream)
    return 0 if ok else 1


if __name__ == "__main__":
    raise SystemExit(main())

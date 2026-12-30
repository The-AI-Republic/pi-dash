# Copyright (c) Open Dash contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.
"""Turn a Playwright JSON report into ``JOURNEY_RESULT`` lines.

Usage: collect_playwright.py <report.json> [surface]
"""

from __future__ import annotations

import json
import sys


def _spec_status(spec: dict) -> str:
    tests = spec.get("tests") or []
    if not tests:
        return "FAIL"
    statuses = [t.get("status") for t in tests]
    if all(s == "skipped" for s in statuses):
        return "SKIP"
    if all(s == "expected" for s in statuses):
        return "PASS"
    return "FAIL"


def _walk(suite: dict, out: list[dict]) -> None:
    for spec in suite.get("specs") or []:
        out.append(spec)
    for child in suite.get("suites") or []:
        _walk(child, out)


def main() -> int:
    if len(sys.argv) < 2:
        raise SystemExit("usage: collect_playwright.py <report.json> [surface]")
    path = sys.argv[1]
    surface = sys.argv[2] if len(sys.argv) > 2 else "web"
    with open(path, encoding="utf-8") as handle:
        report = json.load(handle)
    specs: list[dict] = []
    for suite in report.get("suites") or []:
        _walk(suite, specs)
    if not specs:
        print(f"JOURNEY_RESULT {surface} playwright-harness FAIL")
        return 1
    for spec in specs:
        title = " ".join(str(spec.get("title", "")).split())
        status = _spec_status(spec)
        print(f"JOURNEY_RESULT {surface} {title} {status}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())

#!/usr/bin/env python3
"""Unit tests for tests_and_code_guard.py (pure stdlib, temporary files only)."""

import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPT = Path(__file__).resolve().parent / "tests_and_code_guard.py"


def run(changed, ledger_diff="", pr_body=""):
    with tempfile.TemporaryDirectory() as name:
        root = Path(name)
        changed_file = root / "changed"
        changed_file.write_text("\n".join(changed) + ("\n" if changed else ""), encoding="utf-8")
        diff_file = root / "ledger.diff"
        diff_file.write_text(ledger_diff, encoding="utf-8")
        body_file = root / "body"
        body_file.write_text(pr_body, encoding="utf-8")
        return subprocess.run(
            [
                sys.executable,
                str(SCRIPT),
                "--changed-files",
                str(changed_file),
                "--ledger-diff",
                str(diff_file),
                "--pr-body-file",
                str(body_file),
            ],
            capture_output=True,
            text=True,
        )


DIFF_ROW = "+++ b/.ai_design/validation/differences.md\n+@@ -1,2 +1,3 @@\n+| DIFF-84 | area | old | new |\n"


class TestsAndCodeGuardTest(unittest.TestCase):
    def test_production_with_contract_tests_fails(self):
        result = run(
            ["rust-api/crates/services/src/operations/issue.rs", "rust-api/contract-tests/app_issues/test_x.py"]
        )
        self.assertEqual(result.returncode, 1)
        self.assertIn("FAIL", result.stderr)
        self.assertIn("rust-api/crates/services/src/operations/issue.rs", result.stderr)
        self.assertIn("rust-api/contract-tests/app_issues/test_x.py", result.stderr)

    def test_production_with_fixtures_fails(self):
        result = run(
            ["rust-api/crates/api/src/app_issues/handlers.rs", "rust-api/fixtures/app_issues/x.json"]
        )
        self.assertEqual(result.returncode, 1)
        self.assertIn("rust-api/fixtures/app_issues/x.json", result.stderr)

    def test_production_alone_passes(self):
        result = run(["rust-api/crates/services/src/operations/issue.rs"])
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("tests_and_code_guard: ok", result.stdout)

    def test_contract_tests_alone_passes(self):
        result = run(["rust-api/contract-tests/app_issues/test_x.py"])
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("tests_and_code_guard: ok", result.stdout)

    def test_non_crate_change_with_contract_tests_passes(self):
        result = run(["rust-api/scripts/write_guard.py", "rust-api/contract-tests/web_edge/test_x.py"])
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_test_paths_under_crates_are_not_production_code(self):
        result = run(
            [
                "rust-api/crates/api/tests/edge_proxy.rs",
                "rust-api/crates/services/src/operations/issue_test.rs",
                "rust-api/crates/services/src/read/test_support.rs",
                "rust-api/crates/services/src/operations/tests.rs",
                "rust-api/contract-tests/app_issues/test_x.py",
            ]
        )
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_added_and_cited_diff_row_passes(self):
        result = run(
            ["rust-api/crates/services/src/operations/issue.rs", "rust-api/contract-tests/app_issues/test_x.py"],
            ledger_diff=DIFF_ROW,
            pr_body="Behaviour change recorded as DIFF-84.\n",
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("DIFF-84", result.stdout)

    def test_cited_row_not_added_in_same_pr_fails(self):
        result = run(
            ["rust-api/crates/services/src/operations/issue.rs", "rust-api/contract-tests/app_issues/test_x.py"],
            ledger_diff="--- a/.ai_design/validation/differences.md\n+++ b/.ai_design/validation/differences.md\n+context line\n",
            pr_body="See DIFF-84.\n",
        )
        self.assertEqual(result.returncode, 1)
        self.assertIn("adds no DIFF-n table row", result.stderr)

    def test_added_row_without_citation_fails(self):
        result = run(
            ["rust-api/crates/services/src/operations/issue.rs", "rust-api/contract-tests/app_issues/test_x.py"],
            ledger_diff=DIFF_ROW,
            pr_body="Tests and code together.\n",
        )
        self.assertEqual(result.returncode, 1)
        self.assertIn("not cited in the PR body: DIFF-84", result.stderr)

    def test_one_of_several_added_rows_cited_passes(self):
        diff = (
            "+++ b/.ai_design/validation/differences.md\n"
            "+| DIFF-84 | area | old | new |\n"
            "+| DIFF-85 | area | old | new |\n"
        )
        result = run(
            ["rust-api/crates/services/src/operations/issue.rs", "rust-api/fixtures/app_issues/x.json"],
            ledger_diff=diff,
            pr_body="This fixes DIFF-85.\n",
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("DIFF-85", result.stdout)


if __name__ == "__main__":
    unittest.main()

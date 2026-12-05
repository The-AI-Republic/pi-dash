# Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.
"""Unit tests for tools/rename/guard.py (run with python3 -I -m unittest)."""

import os
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

import guard  # noqa: E402
import rename  # noqa: E402

TOOL_DIR = Path(__file__).resolve().parent.parent

DOC_V1 = """# Frozen

```frozen
frozen-one
```

```frozen
frozen-two
```
"""

MAP = """[cargo]
"aaa" = "bbb"

[npm]
"@x/aaa" = "@x/bbb"

[compat_aliases]
enabled = false
"""


def git(repo, *args):
    subprocess.run(["git", "-C", str(repo)] + list(args),
                   check=True, capture_output=True)


class SyntheticRepo(unittest.TestCase):
    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp(prefix="guard-test-"))
        self.repo = self.tmp / "repo"
        self.repo.mkdir()
        git(self.repo, "init", "-q")
        git(self.repo, "config", "user.email", "t@t.t")
        git(self.repo, "config", "user.name", "t")
        (self.repo / "docs" / "rename").mkdir(parents=True)
        (self.repo / "docs" / "rename" / "frozen-identifiers.md").write_text(DOC_V1)
        (self.repo / "tools" / "rename").mkdir(parents=True)
        (self.repo / "tools" / "rename" / "rename.py").write_text(
            (TOOL_DIR / "rename.py").read_text())
        (self.repo / "tools" / "rename" / "code-map.toml").write_text(MAP)
        git(self.repo, "add", "-A")
        git(self.repo, "commit", "-qm", "base")
        self.base = subprocess.run(
            ["git", "-C", str(self.repo), "rev-parse", "HEAD"],
            capture_output=True, check=True, text=True).stdout.strip()

    def tearDown(self):
        shutil.rmtree(self.tmp, ignore_errors=True)

    def commit_head(self):
        git(self.repo, "add", "-A")
        git(self.repo, "commit", "-qm", "head")
        return subprocess.run(
            ["git", "-C", str(self.repo), "rev-parse", "HEAD"],
            capture_output=True, check=True, text=True).stdout.strip()

    def run_guard(self, head, body=None):
        body_file = None
        if body is not None:
            body_file = self.tmp / "body.md"
            body_file.write_text(body)
        return guard.main([
            "--repo", str(self.repo), "--base", self.base, "--head", head,
            "--tool-dir", str(self.repo / "tools" / "rename"),
        ] + (["--pr-body-file", str(body_file)] if body_file else []))


class MigrationTest(SyntheticRepo):
    def test_migration_edit_fails(self):
        mig = self.repo / "rust-api" / "crates" / "migration" / "src"
        mig.mkdir(parents=True)
        (mig / "lib.rs").write_text("frozen-one\n")
        head = self.commit_head()
        (mig / "lib.rs").write_text("frozen-one\nfrozen-one\n")
        head = self.commit_head()
        self.assertEqual(self.run_guard(head), 1)


class FrozenCountTest(SyntheticRepo):
    def test_equal_counts_pass(self):
        (self.repo / "note.txt").write_text("nothing frozen here\n")
        head = self.commit_head()
        self.assertEqual(self.run_guard(head), 0)

    def test_changed_count_fails(self):
        (self.repo / "note.txt").write_text("nothing frozen here\n")
        self.commit_head()
        (self.repo / "note.txt").write_text("nothing frozen here\nfrozen-one\n")
        head = self.commit_head()
        self.assertEqual(self.run_guard(head), 1)

    def test_added_entry_is_notice_not_failure(self):
        doc = self.repo / "docs" / "rename" / "frozen-identifiers.md"
        doc.write_text(DOC_V1 + "\n```frozen\nbrand-new\n```\n")
        (self.repo / "note.txt").write_text("nothing frozen here\n")
        head = self.commit_head()
        self.assertEqual(self.run_guard(head), 0)

    def test_removed_entry_is_notice_not_failure(self):
        doc = self.repo / "docs" / "rename" / "frozen-identifiers.md"
        doc.write_text(DOC_V1.replace("frozen-two\n", ""))
        (self.repo / "note.txt").write_text("nothing frozen here\n")
        head = self.commit_head()
        self.assertEqual(self.run_guard(head), 0)


class WorkflowTest(SyntheticRepo):
    WF = "on: push\njobs:\n  build:\n    runs-on: ubuntu\n  lint:\n    runs-on: ubuntu\n"

    def stage_workflow(self):
        wf = self.repo / ".github" / "workflows"
        wf.mkdir(parents=True, exist_ok=True)
        (wf / "ci.yml").write_text(self.WF)
        # The guard diffs base...head: the workflow must pre-date the base.
        self.base = self.commit_head()
        return wf

    def test_content_change_passes(self):
        wf = self.stage_workflow()
        (wf / "ci.yml").write_text(self.WF.replace("ubuntu", "ubuntu-latest"))
        head = self.commit_head()
        self.assertEqual(self.run_guard(head), 0)

    def test_job_id_change_fails(self):
        wf = self.stage_workflow()
        (wf / "ci.yml").write_text(self.WF.replace("  lint:", "  vet:"))
        head = self.commit_head()
        self.assertEqual(self.run_guard(head), 1)

    def test_workflow_rename_fails(self):
        wf = self.stage_workflow()
        (wf / "ci.yml").rename(wf / "ci2.yml")
        head = self.commit_head()
        self.assertEqual(self.run_guard(head), 1)


class CodeOutputTest(SyntheticRepo):
    def test_matching_tool_output_passes(self):
        (self.repo / "Cargo.toml").write_text(
            '[package]\nname = "aaa"\n\n[dependencies]\n'
            'aaa = { path = "x" }\n')
        # The Cargo.toml must pre-date the base; only its rename is the PR.
        self.base = self.commit_head()
        # Apply the tool's own output: the PR equals tool output.
        edit = rename.CodeEdit()
        cargo, npm, compat = rename.load_code_map(
            str(self.repo / "tools" / "rename" / "code-map.toml"))
        text = (self.repo / "Cargo.toml").read_text()
        out, _ = rename.rewrite_cargo(text, cargo, "Cargo.toml", edit)
        (self.repo / "Cargo.toml").write_text(out)
        head = self.commit_head()
        self.assertEqual(
            self.run_guard(head, body="do it\nrename-phase: code\n"), 0)

    def test_extra_line_fails(self):
        (self.repo / "Cargo.toml").write_text('[package]\nname = "aaa"\n')
        self.base = self.commit_head()
        (self.repo / "Cargo.toml").write_text(
            '[package]\nname = "bbb"\n# extra\n')
        head = self.commit_head()
        self.assertEqual(self.run_guard(head, body="rename-phase: code"), 1)


class JobIdParseTest(unittest.TestCase):
    def test_basic(self):
        self.assertEqual(
            guard.parse_job_ids("on: x\njobs:\n  build:\n    a: b\n  lint:\n"),
            {"build", "lint"})

    def test_no_jobs(self):
        self.assertIsNone(guard.parse_job_ids("on: push\n"))


if __name__ == "__main__":
    unittest.main()

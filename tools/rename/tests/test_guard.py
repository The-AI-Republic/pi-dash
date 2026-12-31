# Copyright (c) 2023-present AI Republic, Inc. and contributors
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

    def stage_migration_cargo(self):
        cargo = self.repo / "rust-api" / "crates" / "migration" / "Cargo.toml"
        cargo.parent.mkdir(parents=True)
        cargo.write_text('[package]\nname = "migration"\n\n[dependencies]\n'
                         'aaa = { path = "x" }\n')
        return cargo

    def test_cargo_toml_dep_keys_pass_for_code_phase(self):
        # The code phase necessarily adds `package =` dep keys to the
        # migration crates' Cargo.toml (design §6.1 slot); check 3 pins the
        # exact content, so check 1 exempts it for code-phase PRs.
        cargo = self.stage_migration_cargo()
        self.base = self.commit_head()
        edit = rename.CodeEdit()
        cargo_map, _, _ = rename.load_code_map(
            str(self.repo / "tools" / "rename" / "code-map.toml"))
        out, _ = rename.rewrite_cargo(cargo.read_text(), cargo_map,
                                       "rust-api/crates/migration/Cargo.toml",
                                       edit)
        cargo.write_text(out)
        head = self.commit_head()
        self.assertEqual(
            self.run_guard(head, body="x\nrename-phase: code\n"), 0)

    def test_cargo_toml_edit_fails_without_code_phase(self):
        cargo = self.stage_migration_cargo()
        self.base = self.commit_head()
        cargo.write_text(cargo.read_text() + 'aaa = { path = "x" }\n')
        head = self.commit_head()
        self.assertEqual(self.run_guard(head), 1)

    def test_cargo_toml_edit_fails_for_text_phase_body(self):
        # A body without the code-phase marker gets no exemption.
        cargo = self.stage_migration_cargo()
        self.base = self.commit_head()
        cargo.write_text(cargo.read_text() + "# touch\n")
        head = self.commit_head()
        self.assertEqual(self.run_guard(head, body="plain text PR"), 1)


class MultilineBlockTest(SyntheticRepo):
    BIN_DOC = DOC_V1 + '\n```frozen\n[[bin]]\nname = "my-bin"\n```\n'
    CARGO = ('[package]\nname = "my-bin"\n\n[[bin]]\nname = "my-bin"\n'
             'path = "src/main.rs"\n')

    def stage_block(self):
        (self.repo / "docs" / "rename" / "frozen-identifiers.md").write_text(
            self.BIN_DOC)
        app = self.repo / "app" / "Cargo.toml"
        app.parent.mkdir(parents=True)
        app.write_text(self.CARGO)
        self.base = self.commit_head()
        return app

    def test_package_rename_keeps_block_count(self):
        # Same shape as D3/E1: `[package] name` equals the `[[bin]]` name.
        # Renaming the package must not move the whole-block count.
        app = self.stage_block()
        app.write_text(self.CARGO.replace('name = "my-bin"',
                                          'name = "my-new"', 1))
        head = self.commit_head()
        self.assertEqual(self.run_guard(head), 0)

    def test_bin_rename_fails(self):
        app = self.stage_block()
        app.write_text(self.CARGO.replace('[[bin]]\nname = "my-bin"',
                                          '[[bin]]\nname = "my-new"'))
        head = self.commit_head()
        self.assertEqual(self.run_guard(head), 1)

    def test_count_block_counts_blobs(self):
        self.stage_block()
        exact, _ = rename.parse_frozen_doc(self.BIN_DOC)
        block = "[[bin]]\nname = \"my-bin\""
        self.assertIn(block, exact)
        # The block occurs once in app/Cargo.toml and once in the doc itself.
        self.assertEqual(guard.count_block(self.repo, self.base, block), 2)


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


class PinnedDocsTest(SyntheticRepo):
    """Repeated --frozen-doc combines the lists (private reads OSS + own)."""

    def run_pinned(self, head):
        first = self.tmp / "oss.md"
        first.write_text(DOC_V1)
        second = self.tmp / "private.md"
        second.write_text("```frozen\nprivate-only\n```\n")
        return guard.main([
            "--repo", str(self.repo), "--base", self.base, "--head", head,
            "--frozen-doc", str(first), "--frozen-doc", str(second),
        ])

    def test_second_doc_entry_is_counted(self):
        (self.repo / "note.txt").write_text("private-only\n")
        head = self.commit_head()
        self.assertEqual(self.run_pinned(head), 1)

    def test_first_doc_entry_is_counted(self):
        (self.repo / "note.txt").write_text("frozen-one\n")
        head = self.commit_head()
        self.assertEqual(self.run_pinned(head), 1)

    def test_unchanged_counts_pass(self):
        (self.repo / "note.txt").write_text("nothing frozen here\n")
        head = self.commit_head()
        self.assertEqual(self.run_pinned(head), 0)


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

    def test_rustfmt_reformatting_passes_code_output_check(self):
        (self.repo / "tools" / "rename" / "code-map.toml").write_text(
            MAP + '\n[crate_imports]\n"pidash_db" = "opendash_db"\n')
        src_dir = self.repo / "rust-api" / "crates" / "api" / "src"
        src_dir.mkdir(parents=True)
        (src_dir / "lib.rs").write_text(
            "use openssl::sha;\n"
            "use pidash_db::{b, a};\n"
            "pub fn f(x: usize) -> usize { pidash_db::call(x) }\n"
        )
        self.base = self.commit_head()
        # Simulate rename.py + cargo fmt (reordered imports, wrapped lines,
        # trailing comma).
        (src_dir / "lib.rs").write_text(
            "use opendash_db::{a, b};\n"
            "use openssl::sha;\n"
            "pub fn f(\n"
            "    x: usize,\n"
            ") -> usize {\n"
            "    opendash_db::call(\n"
            "        x,\n"
            "    )\n"
            "}\n"
        )
        head = self.commit_head()
        self.assertEqual(
            self.run_guard(head, body="rename-phase: code\n"), 0)

    def test_rust_hand_edit_beyond_rustfmt_fails_code_output_check(self):
        (self.repo / "tools" / "rename" / "code-map.toml").write_text(
            MAP + '\n[crate_imports]\n"pidash_db" = "opendash_db"\n')
        src_dir = self.repo / "rust-api" / "crates" / "api" / "src"
        src_dir.mkdir(parents=True)
        (src_dir / "lib.rs").write_text(
            'pub fn f() -> &\'static str { let _ = pidash_db::ok(); "wire" }\n'
        )
        self.base = self.commit_head()
        (src_dir / "lib.rs").write_text(
            'pub fn f() -> &\'static str { let _ = opendash_db::ok(); "edited" }\n'
        )
        head = self.commit_head()
        self.assertEqual(
            self.run_guard(head, body="rename-phase: code\n"), 1)


class RustfmtEquivalentTest(unittest.TestCase):
    def test_reordered_use_and_wrapping_equivalent(self):
        a = (b"// keep comment\n"
             b"use openssl::a;\n"
             b"use opendash_db::{y, x};\n"
             b"fn f(a: i32, b: i32) { g(a, b) }\n")
        b = (b"  // keep comment\n"
             b"use opendash_db::{x, y};\n"
             b"use openssl::a;\n"
             b"fn f(\n    a: i32,\n    b: i32,\n) {\n    g(a, b,)\n}\n")
        self.assertTrue(guard.rustfmt_equivalent(a, b))

    def test_changed_string_not_equivalent(self):
        self.assertFalse(guard.rustfmt_equivalent(
            b'const X: &str = "a";\n', b'const X: &str = "b";\n'))

    def test_changed_comment_not_equivalent(self):
        self.assertFalse(guard.rustfmt_equivalent(
            b"// old\nfn f() {}\n", b"// new\nfn f() {}\n"))

    def test_reordered_statements_not_equivalent(self):
        self.assertFalse(guard.rustfmt_equivalent(
            b"fn f() { a(); b(); }\n", b"fn f() { b(); a(); }\n"))

    def test_attributed_use_not_reordered_across_sibling(self):
        a = b"#[cfg(test)]\nuse opendash_db::a;\nuse std::fmt;\n"
        b = b"#[cfg(test)]\nuse std::fmt;\nuse opendash_db::a;\n"
        self.assertFalse(guard.rustfmt_equivalent(a, b))

    def test_generic_trailing_comma_and_arm_block_equivalent(self):
        a = (
            b"fn f() -> Result<Vec<String>, MyErr> {\n"
            b"    let x = items.map(|s| s.trim());\n"
            b"    match x {\n"
            b"        Some(v) => Some(v),\n"
            b"        None => None,\n"
            b"    }\n"
            b"}\n"
        )
        b = (
            b"fn f() -> Result<\n"
            b"    Vec<String>,\n"
            b"    MyErr,\n"
            b"> {\n"
            b"    let x = items.map(|s| {\n"
            b"        s.trim()\n"
            b"    });\n"
            b"    match x {\n"
            b"        Some(v) => {\n"
            b"            Some(v)\n"
            b"        }\n"
            b"        None => None,\n"
            b"    }\n"
            b"}\n"
        )
        self.assertTrue(guard.rustfmt_equivalent(a, b))


class JobIdParseTest(unittest.TestCase):
    def test_basic(self):
        self.assertEqual(
            guard.parse_job_ids("on: x\njobs:\n  build:\n    a: b\n  lint:\n"),
            {"build", "lint"})

    def test_no_jobs(self):
        self.assertIsNone(guard.parse_job_ids("on: push\n"))


if __name__ == "__main__":
    unittest.main()

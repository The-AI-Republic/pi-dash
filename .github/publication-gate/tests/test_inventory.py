# Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.

"""Tests for the history and artifact inventory.

1. The public tree passes the publication gate's scanner: every tracked file,
   with the private denylist too when PUBLICATION_DENYLIST is set.
2. Every file under .ai_design/ has a disposition in INVENTORY.md, and the
   tree obeys it: a removed file is gone, a kept or redacted one is present.
   A new design doc fails here until someone marks it public.
   A kept or redacted doc carries no private detail the redaction rules
   name: private issue keys, overlay source lines, secret-store parameters.
3. The inventory dispositions history, public refs, releases and images.
4. The history scan finds a leak that only an old commit holds, or a blob
   only a tag reaches, and refuses a shallow clone.

Run with: python -m unittest discover -s .github/publication-gate/tests
"""

import os
import pathlib
import subprocess
import sys
import tempfile
import unittest

HERE = pathlib.Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))

import gate  # noqa: E402
import inventory  # noqa: E402

REPO = inventory.REPO_ROOT


def _git(repo, *args):
    subprocess.run(["git", "-C", str(repo), *args], check=True, capture_output=True)


def _repo(tmp):
    repo = pathlib.Path(tmp)
    repo.mkdir(parents=True, exist_ok=True)
    _git(repo, "init", "-q", "-b", "main")
    _git(repo, "config", "user.email", "test@example.com")
    _git(repo, "config", "user.name", "test")
    _git(repo, "config", "commit.gpgsign", "false")
    return repo


def _commit(repo, files, message):
    for rel, text in files.items():
        path = repo / rel
        if text is None:
            path.unlink()
            continue
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text)
    _git(repo, "add", "-A")
    _git(repo, "commit", "-q", "-m", message)


# Joined at runtime so this file never holds a match itself.
FAKE_KEY = "".join(["AKIA", "Q7ZW" * 4])
PRIVATE_KEY_PREFIX = "".join(["PRIVATE", "PI1"])


class PublicTree(unittest.TestCase):
    def test_tracked_tree_passes_the_scanner(self):
        denylist = gate.denylist_from_env("PUBLICATION_DENYLIST")
        findings = inventory.scan_tree(REPO, denylist=denylist)
        self.assertEqual([str(f) for f in findings], [])

    def test_tree_scan_sees_a_tracked_file(self):
        with tempfile.TemporaryDirectory() as tmp:
            repo = _repo(tmp)
            _commit(repo, {"app/settings.env": f"key={FAKE_KEY}\n"}, "add")
            findings = inventory.scan_tree(repo, allowlist=[])
            self.assertEqual([(f.rule, f.location) for f in findings], [("aws-access-key", "app/settings.env")])


class DesignDocs(unittest.TestCase):
    def test_every_design_doc_is_dispositioned(self):
        self.assertEqual(inventory.design_doc_problems(REPO), [])

    def test_a_new_or_removed_doc_is_caught(self):
        with tempfile.TemporaryDirectory() as tmp:
            repo = _repo(tmp)
            table = (
                "| Path | Disposition | Reason |\n| --- | --- | --- |\n"
                "| `.ai_design/a/design.md` | keep | public |\n"
                "| `.ai_design/b/design.md` | removed | private detail |\n"
            )
            _commit(repo, {
                inventory.INVENTORY_PATH: table,
                ".ai_design/a/design.md": "a\n",
                ".ai_design/b/design.md": "b\n",
                ".ai_design/c/design.md": "c\n",
            }, "docs")
            problems = inventory.design_doc_problems(repo)
            self.assertEqual(problems, [
                f".ai_design/c/design.md: no disposition in {inventory.INVENTORY_PATH}",
                ".ai_design/b/design.md: marked removed but still in the tree",
            ])

    def test_kept_or_redacted_docs_carry_no_private_detail(self):
        with tempfile.TemporaryDirectory() as tmp:
            repo = _repo(tmp)
            table = (
                "| Path | Disposition | Reason |\n| --- | --- | --- |\n"
                "| `.ai_design/a/design.md` | keep | public |\n"
                "| `.ai_design/b/design.md` | redacted | private detail |\n"
                "| `.ai_design/c/design.md` | keep | public |\n"
            )
            _commit(repo, {
                inventory.INVENTORY_PATH: table,
                ".ai_design/a/design.md": f"Follows {PRIVATE_KEY_PREFIX}-136.\nShipped as PDASHOSS01-12.\n",
                ".ai_design/b/design.md": (
                    "Drop it (`rust-cloud/crates/x/src/lib.rs:12`).\n"
                    "- Overlay `.github/workflows/release.yml:480`: drop it.\n"
                    "- SSM `SOME_SECRET_KEY`, tighter limits.\n"
                    "- Remove the `OLD_*` parameters from SSM.\n"
                ),
                ".ai_design/c/design.md": "The cloud may later move secrets to AWS SSM.\nSee `runner/src/main.rs:10`.\n",
            }, "docs")
            self.assertEqual(inventory.design_doc_problems(repo), [
                ".ai_design/a/design.md:1: private-issue-key (marked keep)",
                ".ai_design/b/design.md:1: overlay-source-line (marked redacted)",
                ".ai_design/b/design.md:2: overlay-source-line (marked redacted)",
                ".ai_design/b/design.md:3: secret-store-parameter (marked redacted)",
                ".ai_design/b/design.md:4: secret-store-parameter (marked redacted)",
            ])

    def test_inventory_covers_every_public_surface(self):
        text = (REPO / inventory.INVENTORY_PATH).read_text()
        for section in ("## Reachable history", "## Public refs", "## Releases", "## Images", "## Design docs"):
            self.assertIn(section, text)
            body = text.split(section, 1)[1].split("\n## ", 1)[0]
            self.assertIn("**Disposition:**", body, f"{section} has no disposition")


class History(unittest.TestCase):
    def test_a_blob_only_a_tag_reaches_is_scanned(self):
        with tempfile.TemporaryDirectory() as tmp:
            repo = _repo(tmp)
            _commit(repo, {"README.md": "hi\n"}, "init")
            blob = subprocess.run(["git", "-C", str(repo), "hash-object", "-w", "--stdin"],
                                  input=f"key={FAKE_KEY}\n", capture_output=True, text=True,
                                  check=True).stdout.strip()
            _git(repo, "tag", "loose", blob)
            count, findings = inventory.scan_history(repo, refs=["--all"], allowlist=[])
            self.assertEqual(count, 2)
            self.assertEqual([f.rule for f in findings], ["aws-access-key"])
            self.assertIn(blob[:12], str(findings[0]))

    def test_history_allowlist_applies_digests_only(self):
        # A path entry added for today's placeholder must not hide an old key at that path.
        with tempfile.TemporaryDirectory() as tmp:
            repo = _repo(tmp)
            _commit(repo, {"app/settings.env": f"key={FAKE_KEY}\n"}, "leak")
            _commit(repo, {"app/settings.env": "key=\n"}, "fix")
            _, findings = inventory.scan_history(repo, allowlist=[("aws-access-key", "app/settings.env")])
            self.assertEqual([f.rule for f in findings], ["aws-access-key"])

    def test_a_shallow_clone_is_refused(self):
        with tempfile.TemporaryDirectory() as tmp:
            repo = _repo(pathlib.Path(tmp) / "full")
            _commit(repo, {"a.txt": "1\n"}, "one")
            _commit(repo, {"a.txt": "2\n"}, "two")
            shallow = pathlib.Path(tmp) / "shallow"
            subprocess.run(["git", "clone", "-q", "--depth", "1", repo.as_uri(), str(shallow)],
                           check=True, capture_output=True)
            self.assertFalse(inventory.is_shallow(repo))
            self.assertTrue(inventory.is_shallow(shallow))
            with self.assertRaises(inventory.ShallowClone):
                inventory.scan_history(shallow, allowlist=[])

    def test_a_clean_result_says_when_no_denylist_was_applied(self):
        self.assertEqual(inventory.summary("tracked tree", [], []),
                         "tracked tree: clean (generic rules only; no denylist applied)")
        self.assertEqual(inventory.summary("tracked tree", [], ["m"]), "tracked tree: clean")

    def test_a_leak_only_in_an_old_commit_is_found(self):
        with tempfile.TemporaryDirectory() as tmp:
            repo = _repo(tmp)
            _commit(repo, {"app/settings.env": f"key={FAKE_KEY}\n"}, "leak")
            _commit(repo, {"app/settings.env": "key=\n"}, "fix")
            self.assertEqual(inventory.scan_tree(repo, allowlist=[]), [])
            count, findings = inventory.scan_history(repo, refs=["--all"], allowlist=[])
            self.assertEqual(count, 2)
            self.assertEqual([(f.rule, f.location) for f in findings], [("aws-access-key", "app/settings.env")])
            first = subprocess.run(["git", "-C", str(repo), "rev-list", "--max-parents=0", "HEAD"],
                                   capture_output=True, text=True, check=True).stdout.strip()
            self.assertIn(first[:12], findings[0].detail)
            self.assertNotIn(FAKE_KEY, str(findings[0]))

    def test_a_denylisted_marker_is_withheld(self):
        with tempfile.TemporaryDirectory() as tmp:
            repo = _repo(tmp)
            _commit(repo, {"notes.md": "see the zebra-quartz service\n"}, "note")
            _, findings = inventory.scan_history(repo, denylist=["zebra-quartz"], allowlist=[])
            self.assertEqual([f.rule for f in findings], ["denylist"])
            self.assertNotIn("zebra-quartz", str(findings[0]))


if __name__ == "__main__":
    unittest.main()

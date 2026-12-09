# Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.

"""Tests for the publication gate.

The gate's promises, each pinned by a test below:

1. An unscanned ref or artifact cannot reach the public repo: only the
   protected publisher job may create refs, releases or pushed images, and it
   runs only after the scan job and only on the exact scanned files.
2. Ordinary identities cannot push in-scope refs: the tag ruleset covers every
   release tag pattern and only the publisher identity may bypass it.
3. Creating an approved public tag cannot trigger publication on its own: no
   workflow starts on a tag push, a ref creation or a release event.

Run with: python -m unittest discover -s .github/publication-gate/tests
"""

import base64
import gzip
import io
import json
import os
import pathlib
import sys
import tarfile
import tempfile
import unittest
import unittest.mock
import zipfile

HERE = pathlib.Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))

import gate  # noqa: E402

REPO = gate.REPO_ROOT

_GUARD_STEP = '''      - run: |
          if [ "$GITHUB_REF" != "refs/heads/main" ]; then
            echo "::error::start this workflow from main"; exit 1
          fi
'''


def _workflow(text):
    import yaml

    return yaml.safe_load(text)


class LiveWorkflowPolicy(unittest.TestCase):
    """The workflows in this checkout satisfy the gate."""

    def test_no_workflow_starts_on_tag_or_release_events(self):
        problems = []
        for path in sorted((REPO / ".github" / "workflows").glob("*.y*ml")):
            problems += gate.trigger_problems(path.name, gate.load_yaml(path))
        self.assertEqual(problems, [])

    def test_publishing_workflows_pass_the_gate(self):
        for name in gate.PUBLISHING_WORKFLOWS:
            with self.subTest(workflow=name):
                path = REPO / ".github" / "workflows" / name
                self.assertEqual(gate.workflow_problems(path), [])

    def test_whole_policy_passes(self):
        self.assertEqual(gate.check_policy(), [])


class WorkflowPolicyCatchesViolations(unittest.TestCase):
    """The checker rejects each way publication could bypass the gate."""

    GOOD = """
name: ok
on:
  workflow_dispatch:
permissions:
  contents: read
jobs:
  build:
    runs-on: ubuntu-22.04
    steps:
      - run: |
          if [ "$GITHUB_REF" != "refs/heads/main" ]; then
            echo "::error::start this workflow from main"; exit 1
          fi
      - run: make
  scan:
    needs: [build]
    environment: publication-scan
    runs-on: ubuntu-22.04
    steps:
      - uses: actions/checkout@v4
        with:
          path: gate
          persist-credentials: false
      - run: python3 -I gate/.github/publication-gate/gate.py scan --denylist-env PUBLICATION_DENYLIST candidate
        env:
          PUBLICATION_DENYLIST: ${{ secrets.PUBLICATION_DENYLIST }}
  publish:
    needs: [scan]
    environment: release-publisher
    if: ${{ !cancelled() && needs.scan.result == 'success' }}
    permissions:
      contents: write
    runs-on: ubuntu-22.04
    steps:
      - uses: actions/checkout@v4
        with:
          path: gate
          ref: ${{ github.sha }}
          persist-credentials: false
      - run: python3 -I gate/.github/publication-gate/gate.py verify-manifest candidate --expect-digest "$D"
      - run: gh release create v1.0.0 candidate/*
        env:
          GH_TOKEN: ${{ secrets.PUBLISHER_TOKEN }}
"""

    def problems(self, text):
        return gate.policy_problems("wf.yml", _workflow(text), REPO)

    def test_good_workflow_passes(self):
        self.assertEqual(self.problems(self.GOOD), [])

    def test_tag_push_trigger_is_rejected(self):
        bad = self.GOOD.replace("  workflow_dispatch:\n", "  push:\n    tags: ['v*']\n")
        self.assertTrue(any("tag" in p for p in self.problems(bad)))

    def test_push_without_branch_filter_is_rejected(self):
        # A push trigger with no branch filter also fires on tag pushes
        # (path filters are not evaluated for tags).
        for trigger in ("  push:\n", "  push:\n    paths: ['src/**']\n"):
            with self.subTest(trigger=trigger):
                bad = self.GOOD.replace("  workflow_dispatch:\n", trigger)
                self.assertTrue(any("tag" in p for p in self.problems(bad)))
        ok = self.GOOD.replace("  workflow_dispatch:\n", "  push:\n    branches: [main]\n")
        self.assertFalse([p for p in self.problems(ok) if "tag" in p])

    def test_release_and_create_triggers_are_rejected(self):
        for event in ("release", "create"):
            with self.subTest(event=event):
                bad = self.GOOD.replace("  workflow_dispatch:\n", f"  {event}:\n")
                self.assertTrue(self.problems(bad))

    def test_publish_credential_outside_publisher_is_rejected(self):
        bad = self.GOOD.replace("      - run: make\n", "      - run: make\n        env:\n          T: ${{ secrets.DOCKERHUB_TOKEN }}\n")
        self.assertTrue(any("DOCKERHUB_TOKEN" in p for p in self.problems(bad)))

    def test_write_permission_outside_publisher_is_rejected(self):
        bad = self.GOOD.replace("permissions:\n  contents: read\n", "permissions:\n  contents: write\n", 1)
        self.assertTrue(self.problems(bad))

    def test_missing_top_level_permissions_is_rejected(self):
        bad = self.GOOD.replace("permissions:\n  contents: read\n", "", 1)
        self.assertTrue(self.problems(bad))

    def test_publishing_command_outside_publisher_is_rejected(self):
        for cmd in ("git push origin v1.0.0", "gh release create v1", "skopeo copy a b", "docker push x"):
            with self.subTest(cmd=cmd):
                bad = self.GOOD.replace("      - run: make\n", f"      - run: {cmd}\n")
                self.assertTrue(self.problems(bad))

    def test_read_only_git_commands_are_allowed(self):
        ok = self.GOOD.replace("      - run: make\n", "      - run: git tag --list 'v*' --merged HEAD\n")
        self.assertEqual(self.problems(ok), [])
        bad = self.GOOD.replace("      - run: make\n", "      - run: git tag v1.0.0\n")
        self.assertTrue(self.problems(bad))

    def test_publisher_without_scan_dependency_is_rejected(self):
        bad = self.GOOD.replace("    needs: [scan]\n", "    needs: [build]\n")
        self.assertTrue(any("scan" in p for p in self.problems(bad)))

    def test_publisher_without_manifest_check_is_rejected(self):
        bad = self.GOOD.replace("      - run: python3 -I gate/.github/publication-gate/gate.py verify-manifest candidate --expect-digest \"$D\"\n", "")
        self.assertTrue(any("verify-manifest" in p for p in self.problems(bad)))

    def test_publisher_without_protected_environment_is_rejected(self):
        bad = self.GOOD.replace("    environment: release-publisher\n", "")
        self.assertTrue(self.problems(bad))


class TagRuleset(unittest.TestCase):
    """Ordinary identities cannot create, move or delete in-scope tags."""

    def setUp(self):
        self.ruleset = json.loads((REPO / gate.RULESET_PATH).read_text())

    def test_committed_ruleset_passes(self):
        self.assertEqual(gate.ruleset_problems(self.ruleset), [])

    def test_every_release_tag_shape_is_covered(self):
        for ref in ("refs/tags/pidash-v1.2.3", "refs/tags/platform-v1.2.3", "refs/tags/v1.2.3", "refs/tags/v1.2.3-rc.1"):
            with self.subTest(ref=ref):
                self.assertTrue(gate.ruleset_covers(self.ruleset, ref))

    def test_ruleset_missing_a_rule_is_rejected(self):
        bad = json.loads(json.dumps(self.ruleset))
        bad["rules"] = [r for r in bad["rules"] if r["type"] != "creation"]
        self.assertTrue(gate.ruleset_problems(bad))

    def test_extra_bypass_actor_is_rejected(self):
        bad = json.loads(json.dumps(self.ruleset))
        bad["bypass_actors"].append({"actor_id": 5, "actor_type": "RepositoryRole", "bypass_mode": "always"})
        self.assertTrue(gate.ruleset_problems(bad))

    def test_evaluate_mode_is_rejected(self):
        bad = dict(self.ruleset, enforcement="evaluate")
        self.assertTrue(gate.ruleset_problems(bad))

    def test_live_ruleset_must_name_the_publisher_app(self):
        live = json.loads(json.dumps(self.ruleset))
        live["bypass_actors"][0]["actor_id"] = 42
        self.assertEqual(gate.live_ruleset_problems([live], app_id=42), [])
        self.assertTrue(gate.live_ruleset_problems([live], app_id=43))
        self.assertTrue(gate.live_ruleset_problems([], app_id=42))


def _fake(*parts):
    # Assemble look-alike secrets at runtime so this file holds no literal
    # that a scanner of this repository would flag.
    return "".join(parts)


SYNTHETIC_AWS = _fake("AKIA", "Z7Q2", "W9X4", "K1M3", "P8R5")
SYNTHETIC_GH = _fake("ghp", "_", "a1B2c3D4e5F6g7H8i9J0k1L2m3N4o5P6q7R8s9")
SYNTHETIC_KEY = _fake("-----BEGIN ", "OPENSSH PRIVATE", " KEY-----\n", "b3BlbnNzaC1rZXktdjEAAAAABG5vbmUAAAAEbm9uZQ")
KEY_HEADER_ONLY = _fake("-----BEGIN ", "RSA PRIVATE", " KEY-----")
SYNTHETIC_MARKER = _fake("not-for-", "public-", "canary-7f3a")


class Scanner(unittest.TestCase):
    """A synthetic leak anywhere in a candidate is rejected."""

    def setUp(self):
        self.tmp = pathlib.Path(tempfile.mkdtemp())
        (self.tmp / "README.md").write_text("clean text\n")

    def scan(self, denylist=()):
        return gate.scan_paths([self.tmp], denylist=list(denylist), allowlist=[])

    def test_clean_candidate_passes(self):
        self.assertEqual(self.scan(), [])

    def test_plain_file_leaks_are_found(self):
        for leak in (SYNTHETIC_AWS, SYNTHETIC_GH, SYNTHETIC_KEY):
            with self.subTest(leak=leak[:6]):
                (self.tmp / "notes.txt").write_text(f"x = {leak}\n")
                self.assertTrue(self.scan())

    def test_denylist_marker_is_found(self):
        (self.tmp / "install.sh").write_text(f"echo {SYNTHETIC_MARKER}\n")
        self.assertEqual(self.scan(), [])
        self.assertTrue(self.scan(denylist=[SYNTHETIC_MARKER]))

    def test_leak_nested_in_archives_is_found(self):
        inner = io.BytesIO()
        with tarfile.open(fileobj=inner, mode="w:gz") as tar:
            data = f"token={SYNTHETIC_GH}\n".encode()
            info = tarfile.TarInfo("app/config.env")
            info.size = len(data)
            tar.addfile(info, io.BytesIO(data))
        with zipfile.ZipFile(self.tmp / "pidash-x86_64-pc-windows-msvc.zip", "w") as zf:
            # A blob with no extension, as in an OCI layout.
            zf.writestr("blobs/sha256/abc", inner.getvalue())
        findings = self.scan()
        self.assertTrue(findings)
        self.assertIn("config.env", findings[0].location)

    def test_a_bare_key_header_is_not_a_key(self):
        # Compiled PEM parsers carry the header text without any key.
        (self.tmp / "pidash").write_bytes(b"\x7fELF" + KEY_HEADER_ONLY.encode() + b"\x00\x01")
        self.assertEqual(self.scan(), [])

    def test_leak_in_an_image_layer_is_found(self):
        # An OCI image archive: an uncompressed tar whose blobs are gzipped
        # layer tars with no file extension.
        layer = io.BytesIO()
        with tarfile.open(fileobj=layer, mode="w:gz") as tar:
            data = b"\0" * 100_000 + f"KEY={SYNTHETIC_AWS}".encode()
            info = tarfile.TarInfo("srv/app/settings.py")
            info.size = len(data)
            tar.addfile(info, io.BytesIO(data))
        with tarfile.open(self.tmp / "pi-dash-backend.tar", "w") as oci:
            blob = layer.getvalue()
            info = tarfile.TarInfo("blobs/sha256/" + "0" * 64)
            info.size = len(blob)
            oci.addfile(info, io.BytesIO(blob))
        findings = self.scan()
        self.assertEqual([f.rule for f in findings], ["aws-access-key"])
        self.assertIn("srv/app/settings.py", findings[0].location)

    def test_leak_across_a_read_boundary_is_found(self):
        old = gate.CHUNK
        gate.CHUNK = 64  # the leak straddles reads after the 512-byte sniff
        try:
            (self.tmp / "big.txt").write_text("x" * 1000 + " " + SYNTHETIC_GH + "\n")
            self.assertTrue(self.scan())
        finally:
            gate.CHUNK = old

    def test_findings_never_echo_the_secret(self):
        (self.tmp / "notes.txt").write_text(f"x = {SYNTHETIC_GH}\n")
        report = "\n".join(str(f) for f in self.scan())
        self.assertNotIn(SYNTHETIC_GH, report)

    def test_package_trees_get_the_generic_rules_and_the_denylist(self):
        def layer(text):
            buf = io.BytesIO()
            with tarfile.open(fileobj=buf, mode="w:gz") as tar:
                data = text.encode()
                info = tarfile.TarInfo("app/node_modules/pkg/test.pem")
                info.size = len(data)
                tar.addfile(info, io.BytesIO(data))
            return buf.getvalue()

        (self.tmp / "layer.tar.gz").write_bytes(layer(SYNTHETIC_KEY + "\n"))
        self.assertEqual([f.rule for f in self.scan()], ["private-key"])
        (self.tmp / "layer.tar.gz").write_bytes(layer(SYNTHETIC_MARKER + "\n"))
        self.assertTrue(gate.scan_paths([self.tmp], denylist=[SYNTHETIC_MARKER], allowlist=[]))

    def test_allowlist_entry_suppresses_one_path(self):
        (self.tmp / "fixture.py").write_text(SYNTHETIC_KEY + "\n")
        allow = gate.parse_allowlist("private-key fixture.py\n")
        self.assertEqual(gate.scan_paths([self.tmp], denylist=[], allowlist=allow), [])

    def test_self_test_proves_the_scanner_is_live(self):
        self.assertTrue(gate.self_test(denylist=[SYNTHETIC_MARKER]))

    def test_denylist_env_is_decoded(self):
        os.environ["PG_TEST_DENYLIST"] = base64.b64encode(f"# comment\n{SYNTHETIC_MARKER}\n".encode()).decode()
        try:
            self.assertEqual(gate.denylist_from_env("PG_TEST_DENYLIST"), [SYNTHETIC_MARKER])
        finally:
            del os.environ["PG_TEST_DENYLIST"]

    def test_scan_cli_fails_on_a_leak(self):
        (self.tmp / "notes.txt").write_text(f"x = {SYNTHETIC_AWS}\n")
        self.assertNotEqual(gate.main(["scan", str(self.tmp)]), 0)


class Manifest(unittest.TestCase):
    """The publisher publishes exactly the files that were scanned."""

    def setUp(self):
        self.tmp = pathlib.Path(tempfile.mkdtemp())
        (self.tmp / "a.tar.xz").write_bytes(gzip.compress(b"a"))
        (self.tmp / "notes.md").write_text("release notes\n")
        self.manifest = gate.build_manifest(self.tmp, tag="pidash-v1.2.3", sha="a" * 40)

    def test_unchanged_candidate_verifies(self):
        self.assertEqual(gate.verify_manifest(self.tmp, self.manifest), [])

    def test_changed_file_is_rejected(self):
        (self.tmp / "notes.md").write_text("swapped after the scan\n")
        self.assertTrue(gate.verify_manifest(self.tmp, self.manifest))

    def test_added_file_is_rejected(self):
        (self.tmp / "extra.sh").write_text("echo hi\n")
        self.assertTrue(gate.verify_manifest(self.tmp, self.manifest))

    def test_removed_file_is_rejected(self):
        (self.tmp / "notes.md").unlink()
        self.assertTrue(gate.verify_manifest(self.tmp, self.manifest))

    def test_manifest_digest_pins_the_whole_set(self):
        other = gate.build_manifest(self.tmp, tag="pidash-v1.2.4", sha="a" * 40)
        self.assertNotEqual(gate.manifest_digest(self.manifest), gate.manifest_digest(other))



# --------------------------------------------------------------------------
# Rework after the first manual review: each class pins one finding.
# --------------------------------------------------------------------------


class ScannerCoversFirstPartyBundles(unittest.TestCase):
    """M1: web bundles under usr/share/ and lib/ are first-party code."""

    def test_key_in_an_nginx_bundle_is_found(self):
        for rel in ("usr/share/nginx/html/assets/index.js", "lib/app/server.js", "usr/local/lib/app/main.js"):
            with self.subTest(rel=rel):
                layer = io.BytesIO()
                with tarfile.open(fileobj=layer, mode="w:gz") as tar:
                    data = f"const k='{SYNTHETIC_AWS}';".encode()
                    info = tarfile.TarInfo(rel)
                    info.size = len(data)
                    tar.addfile(info, io.BytesIO(data))
                findings = []
                gate._scan_bytes(layer.getvalue(), "blobs/sha256/x", [], [], findings)
                self.assertEqual([f.rule for f in findings], ["aws-access-key"])

    def test_package_trees_in_an_image_layer_are_scanned(self):
        # No path is skipped: a credential baked into an installed package
        # tree ships in the image like any other file.
        for rel in ("app/node_modules/pkg/test.pem", "usr/lib/python3/site-packages/pkg/key.pem",
                    "usr/lib/python3/dist-packages/pkg/key.pem"):
            with self.subTest(rel=rel):
                layer = io.BytesIO()
                with tarfile.open(fileobj=layer, mode="w:gz") as tar:
                    data = SYNTHETIC_KEY.encode()
                    info = tarfile.TarInfo(rel)
                    info.size = len(data)
                    tar.addfile(info, io.BytesIO(data))
                findings = []
                gate._scan_bytes(layer.getvalue(), "images/web.tar", [], [], findings)
                self.assertEqual([f.rule for f in findings], ["private-key"])

    def test_cargo_and_source_tree_package_paths_are_scanned(self):
        # A committed key under .cargo/ or node_modules/ in the source tree
        # (or a plain candidate file) becomes public at the tag.
        for rel in ("runner/.cargo/config.toml", "app/node_modules/pkg/key.env", "layer.tar!/root/.cargo/credentials.toml"):
            with self.subTest(rel=rel):
                findings = []
                gate._scan_bytes(f'AWS_ACCESS_KEY_ID = "{SYNTHETIC_AWS}"'.encode(), rel, [], [], findings)
                self.assertEqual([f.rule for f in findings], ["aws-access-key"])

    def test_key_under_cargo_in_a_scanned_tree_is_found(self):
        tree = pathlib.Path(tempfile.mkdtemp())
        (tree / "runner" / ".cargo").mkdir(parents=True)
        (tree / "runner" / ".cargo" / "config.toml").write_text(f'AWS_ACCESS_KEY_ID = "{SYNTHETIC_AWS}"\n')
        findings = gate.scan_paths([tree], denylist=[], allowlist=[])
        self.assertEqual([f.rule for f in findings], ["aws-access-key"])


class PolicyCheckerRunsFromTheBase(unittest.TestCase):
    """M2: the policy check cannot run code the pull request supplies."""

    def setUp(self):
        self.wf = _workflow((REPO / ".github/workflows/publication-gate.yml").read_text())

    def _runs(self, job):
        return [s.get("run", "") or "" for s in self.wf["jobs"][job]["steps"]]

    def test_base_checker_runs_isolated_from_its_own_checkout(self):
        job = next(j for j, v in self.wf["jobs"].items() if v.get("name") == "publication gate policy")
        steps = self.wf["jobs"][job]["steps"]
        checkouts = [s for s in steps if str(s.get("uses", "")).startswith("actions/checkout")]
        base = [s for s in checkouts if "base" in str((s.get("with") or {}).get("ref", ""))]
        self.assertTrue(base, "the base ref is checked out")
        base_path = base[0]["with"].get("path")
        self.assertTrue(base_path and base_path not in (".", ""), "into its own directory")
        runs = "\n".join(self._runs(job))
        self.assertIn(f"python -I {base_path}/.github/publication-gate/gate.py check-policy", runs)
        self.assertNotIn("gate.py.base.py", runs)
        # No pull request code runs in the job before the base checker.
        self.assertNotIn("unittest", runs)

    def test_check_policy_accepts_a_repo_root(self):
        self.assertEqual(gate.main(["check-policy", "--repo-root", str(REPO)]), 0)

    def test_codeowners_cover_the_gate(self):
        owners = (REPO / "CODEOWNERS").read_text()
        paths = [line.split()[0] for line in owners.splitlines() if line.strip() and not line.startswith("#")]
        for path in ("/.github/publication-gate/", "/.github/workflows/", "/.github/actions/build-image/", "/CODEOWNERS"):
            self.assertIn(path, paths)
        self.assertNotIn("/.github/actions/build-push/", paths)


class EveryWorkflowIsChecked(unittest.TestCase):
    """M3: a new workflow cannot publish just by having a new name."""

    ROGUE = """
name: rogue
on:
  pull_request_target:
permissions: write-all
jobs:
  ship:
    runs-on: ubuntu-22.04
    steps:
      - uses: docker/login-action@v3
        with:
          username: ${{ secrets.DOCKERHUB_USERNAME }}
          password: ${{ secrets.DOCKERHUB_TOKEN }}
      - run: docker push airepublic/x:latest
      - run: gh release upload v1 x.tar
"""

    def _repo_with(self, name, text):
        root = pathlib.Path(tempfile.mkdtemp())
        (root / ".github" / "workflows").mkdir(parents=True)
        (root / ".github" / "publication-gate").mkdir(parents=True)
        (root / gate.RULESET_PATH).write_text((REPO / gate.RULESET_PATH).read_text())
        (root / ".github" / "workflows" / name).write_text(text)
        return root

    def test_rogue_workflow_fails_every_check(self):
        problems = gate.check_policy(self._repo_with("rogue.yml", self.ROGUE))
        text = "\n".join(problems)
        for needle in ("pull_request_target", "write-all", "docker/login-action", "DOCKERHUB_TOKEN", "docker push", "gh release"):
            with self.subTest(needle=needle):
                self.assertIn(needle, text)

    def test_workflow_run_trigger_is_rejected(self):
        wf = "on:\n  workflow_run:\n    workflows: [x]\npermissions:\n  contents: read\njobs: {}\n"
        self.assertTrue(any("workflow_run" in p for p in gate.check_policy(self._repo_with("w.yml", wf))))

    def test_publisher_environment_only_in_publishing_workflows(self):
        wf = (
            "on: workflow_dispatch\npermissions:\n  contents: read\njobs:\n  p:\n"
            "    environment: release-publisher\n    runs-on: x\n    steps:\n      - run: echo\n"
        )
        self.assertTrue(any("release-publisher" in p for p in gate.check_policy(self._repo_with("w.yml", wf))))

    def test_ordinary_ci_workflow_passes(self):
        wf = (
            "on:\n  pull_request:\njobs:\n  t:\n    runs-on: x\n    permissions:\n      security-events: write\n"
            "    steps:\n      - run: make test\n        env:\n          DB: ${{ secrets.TEST_DATABASE_URL }}\n"
        )
        self.assertEqual(gate.check_policy(self._repo_with("ci.yml", wf)), [])


class SymlinksAreRefused(unittest.TestCase):
    """M4: a symlink cannot smuggle an outside file past the scan."""

    def setUp(self):
        self.outside = pathlib.Path(tempfile.mkdtemp()) / "secret.env"
        self.outside.write_text(f"KEY={SYNTHETIC_AWS}\n")
        self.tmp = pathlib.Path(tempfile.mkdtemp())
        (self.tmp / "notes.md").write_text("ok\n")
        (self.tmp / "config.env").symlink_to(self.outside)

    def test_scan_rejects_a_symlink(self):
        findings = gate.scan_paths([self.tmp], denylist=[], allowlist=[])
        self.assertTrue(any(f.rule == "symlink" for f in findings))

    def test_scan_rejects_a_symlinked_directory(self):
        (self.tmp / "config.env").unlink()
        (self.tmp / "dir").symlink_to(self.outside.parent, target_is_directory=True)
        self.assertTrue(any(f.rule == "symlink" for f in gate.scan_paths([self.tmp], denylist=[], allowlist=[])))

    def test_manifest_refuses_a_symlink(self):
        with self.assertRaises(ValueError):
            gate.build_manifest(self.tmp, tag="v1", sha="a" * 40)

    def test_verify_refuses_a_symlink_added_after_the_scan(self):
        (self.tmp / "config.env").unlink()
        manifest = gate.build_manifest(self.tmp, tag="v1", sha="a" * 40)
        (self.tmp / "config.env").symlink_to(self.outside)
        self.assertTrue(any("symlink" in p for p in gate.verify_manifest(self.tmp, manifest)))

    def test_verify_refuses_a_file_swapped_for_a_symlink(self):
        (self.tmp / "config.env").unlink()
        (self.tmp / "config.env").write_text(self.outside.read_text())
        manifest = gate.build_manifest(self.tmp, tag="v1", sha="a" * 40)
        (self.tmp / "config.env").unlink()
        (self.tmp / "config.env").symlink_to(self.outside)
        self.assertTrue(any("symlink" in p for p in gate.verify_manifest(self.tmp, manifest)))


class SecretExpressions(unittest.TestCase):
    """S1: every way an expression can read secrets is caught."""

    def problems(self, text):
        return gate.policy_problems("wf.yml", _workflow(text), REPO)

    def test_whole_secrets_context_is_rejected(self):
        for expr in ("${{ toJSON(secrets) }}", "${{ toJson( secrets ) }}", "${{ format('{0}', secrets) }}"):
            with self.subTest(expr=expr):
                bad = WorkflowPolicyCatchesViolations.GOOD.replace(
                    "      - run: make\n", f"      - run: make\n        env:\n          ALL: \"{expr}\"\n"
                )
                self.assertTrue(any("secret" in p for p in self.problems(bad)))

    def test_secret_in_an_if_is_checked(self):
        bad = WorkflowPolicyCatchesViolations.GOOD.replace(
            "      - run: make\n", "      - run: make\n        if: secrets.DOCKERHUB_TOKEN != ''\n"
        )
        self.assertTrue(any("DOCKERHUB_TOKEN" in p for p in self.problems(bad)))


class PublisherOrdering(unittest.TestCase):
    """S2: the publisher runs only after a successful scan, verifying first."""

    GOOD = WorkflowPolicyCatchesViolations.GOOD

    def problems(self, text):
        return gate.policy_problems("wf.yml", _workflow(text), REPO)

    def test_good_publisher_passes(self):
        self.assertEqual(self.problems(self.GOOD), [])

    def test_publisher_if_must_require_scan_success(self):
        for cond in ("", "    if: ${{ always() }}\n", "    if: ${{ always() && needs.scan.result == 'success' }}\n",
                     "    if: ${{ needs.scan.result == 'success' || true }}\n"):
            with self.subTest(cond=cond):
                bad = self.GOOD.replace("    if: ${{ !cancelled() && needs.scan.result == 'success' }}\n", cond)
                self.assertTrue(self.problems(bad))

    def test_action_before_verify_is_rejected(self):
        for uses in ("docker/login-action@v3", "some/other-action@v1"):
            with self.subTest(uses=uses):
                bad = self.GOOD.replace(
                    "      - run: python3 -I gate/.github/publication-gate/gate.py verify-manifest",
                    f"      - uses: {uses}\n      - run: python3 -I gate/.github/publication-gate/gate.py verify-manifest",
                )
                self.assertTrue(any("before verify-manifest" in p for p in self.problems(bad)))

    def test_publisher_must_pass_an_expected_digest(self):
        bad = self.GOOD.replace(" --expect-digest \"$D\"", "")
        self.assertTrue(any("expect-digest" in p for p in self.problems(bad)))

    def test_job_level_secret_reaches_steps_before_verify(self):
        # Job env is visible to every step, including those before the check.
        bad = self.GOOD.replace(
            "    environment: release-publisher\n",
            "    environment: release-publisher\n    env:\n      T: ${{ secrets.DOCKERHUB_TOKEN }}\n",
        )
        self.assertTrue(any("before verify-manifest" in p for p in self.problems(bad)))

    def test_verify_step_cannot_be_skipped_or_allowed_to_fail(self):
        verify = "      - run: python3 -I gate/.github/publication-gate/gate.py verify-manifest candidate --expect-digest \"$D\"\n"
        for extra in ("        continue-on-error: true\n", "        if: ${{ false }}\n"):
            with self.subTest(extra=extra):
                bad = self.GOOD.replace(verify, verify + extra)
                self.assertTrue(any("verify-manifest" in p for p in self.problems(bad)))
        bad = self.GOOD.replace("    environment: release-publisher\n",
                                "    environment: release-publisher\n    continue-on-error: true\n")
        self.assertTrue(any("continue-on-error" in p for p in self.problems(bad)))


class MorePublishingCommands(unittest.TestCase):
    """S3: other ways to publish are caught outside the publisher."""

    def test_each_command_is_rejected(self):
        cmds = (
            "docker buildx build --push -t x .",
            "docker buildx imagetools create -t x y",
            "gh api -X POST repos/o/r/releases",
            "curl -X POST https://uploads.github.com/repos/o/r/releases/1/assets",
            "oras push ghcr.io/o/x:1 f",
            "aws s3 cp f s3://bucket/f",
        )
        for cmd in cmds:
            with self.subTest(cmd=cmd):
                bad = WorkflowPolicyCatchesViolations.GOOD.replace("      - run: make\n", f"      - run: {cmd}\n")
                self.assertTrue(gate.policy_problems("wf.yml", _workflow(bad), REPO))

    def test_push_by_expression_is_rejected(self):
        bad = WorkflowPolicyCatchesViolations.GOOD.replace(
            "      - run: make\n", "      - uses: docker/build-push-action@0000000000000000000000000000000000000000\n        with:\n          push: ${{ inputs.push }}\n"
        )
        self.assertTrue(any("pushes an image" in p for p in gate.policy_problems("wf.yml", _workflow(bad), REPO)))


class ExpectDigestIsRequired(unittest.TestCase):
    """S4: verify-manifest always checks against an approved digest."""

    def setUp(self):
        self.tmp = pathlib.Path(tempfile.mkdtemp())
        (self.tmp / "a.txt").write_text("a\n")
        gate.main(["build-manifest", str(self.tmp), "--tag", "v1", "--sha", "a" * 40])
        self.digest = gate.manifest_digest(json.loads((self.tmp / gate.MANIFEST_NAME).read_text()))

    def test_missing_or_empty_digest_fails(self):
        self.assertNotEqual(gate.main(["verify-manifest", str(self.tmp)]), 0)
        self.assertNotEqual(gate.main(["verify-manifest", str(self.tmp), "--expect-digest", ""]), 0)

    def test_matching_digest_passes(self):
        self.assertEqual(gate.main(["verify-manifest", str(self.tmp), "--expect-digest", self.digest]), 0)


class DenylistReports(unittest.TestCase):
    """S5, S7: denylist findings reveal nothing about the marker."""

    def test_finding_has_no_marker_hash(self):
        import hashlib

        tmp = pathlib.Path(tempfile.mkdtemp())
        (tmp / "a.txt").write_text(f"one\ntwo {SYNTHETIC_MARKER}\n")
        findings = gate.scan_paths([tmp], denylist=[SYNTHETIC_MARKER], allowlist=[])
        report = "\n".join(str(f) for f in findings)
        self.assertIn("line 2", report)
        for salt in (b"denylist\0", b""):
            self.assertNotIn(hashlib.sha256(salt + SYNTHETIC_MARKER.lower().encode()).hexdigest()[:12], report)

    def test_marker_in_a_member_name_is_found(self):
        buf = io.BytesIO()
        with tarfile.open(fileobj=buf, mode="w") as tar:
            info = tarfile.TarInfo(f"srv/{SYNTHETIC_MARKER}/readme.txt")
            info.size = 2
            tar.addfile(info, io.BytesIO(b"ok"))
        findings = []
        gate._scan_bytes(buf.getvalue(), "image.tar", [SYNTHETIC_MARKER], [], findings)
        self.assertTrue(any(f.rule == "denylist" for f in findings))

    def test_marker_in_a_file_path_is_found(self):
        tmp = pathlib.Path(tempfile.mkdtemp())
        (tmp / f"{SYNTHETIC_MARKER}.txt").write_text("ok\n")
        self.assertTrue(gate.scan_paths([tmp], denylist=[SYNTHETIC_MARKER], allowlist=[]))


class DenylistLocationsAreWithheld(unittest.TestCase):
    """A marker in a path must not reach the public scan log."""

    def report(self, findings):
        return "\n".join(str(f) for f in findings).lower()

    def test_marker_in_a_file_name_never_appears_in_the_output(self):
        tmp = pathlib.Path(tempfile.mkdtemp())
        (tmp / "docs").mkdir()
        (tmp / "docs" / f"{SYNTHETIC_MARKER}-notes.md").write_text(f"also {SYNTHETIC_MARKER} and {SYNTHETIC_AWS}\n")
        os.environ["PG_TEST_DENYLIST"] = base64.b64encode(SYNTHETIC_MARKER.encode()).decode()
        out = io.StringIO()
        try:
            from contextlib import redirect_stdout

            with redirect_stdout(out):
                rc = gate.main(["scan", "--denylist-env", "PG_TEST_DENYLIST", str(tmp)])
        finally:
            del os.environ["PG_TEST_DENYLIST"]
        self.assertNotEqual(rc, 0)
        self.assertIn("marker #1", out.getvalue())
        self.assertNotIn(SYNTHETIC_MARKER.lower(), out.getvalue().lower())
        # The non-denylist finding on that file is reported, location withheld.
        self.assertIn("aws-access-key", out.getvalue())

    def test_marker_in_an_archive_member_name_never_appears(self):
        buf = io.BytesIO()
        with tarfile.open(fileobj=buf, mode="w") as tar:
            data = f"k={SYNTHETIC_GH}\n".encode()
            info = tarfile.TarInfo(f"srv/{SYNTHETIC_MARKER.upper()}/readme.txt")
            info.size = len(data)
            tar.addfile(info, io.BytesIO(data))
        tmp = pathlib.Path(tempfile.mkdtemp())
        (tmp / "image.tar").write_bytes(buf.getvalue())
        findings = gate.scan_paths([tmp], denylist=[SYNTHETIC_MARKER], allowlist=[])
        self.assertEqual(sorted({f.rule for f in findings}), ["denylist", "github-token"])
        self.assertNotIn(SYNTHETIC_MARKER.lower(), self.report(findings))

    def test_denylist_content_finding_hides_the_path(self):
        tmp = pathlib.Path(tempfile.mkdtemp())
        (tmp / "install.sh").write_text(f"echo {SYNTHETIC_MARKER}\n")
        findings = gate.scan_paths([tmp], denylist=[SYNTHETIC_MARKER], allowlist=[])
        self.assertEqual([f.rule for f in findings], ["denylist"])
        self.assertNotIn("install.sh", self.report(findings))
        self.assertIn("marker #1", self.report(findings))


class ScannerReadsGitDirectoriesInACandidate(unittest.TestCase):
    """A .git directory inside a candidate is approved by the manifest, so it is scanned."""

    def test_leak_inside_a_candidate_git_directory_is_found(self):
        tmp = pathlib.Path(tempfile.mkdtemp())
        (tmp / ".git").mkdir()
        (tmp / ".git" / "config").write_text(f"token={SYNTHETIC_GH}\n")
        findings = gate.scan_paths([tmp], denylist=[], allowlist=[])
        self.assertEqual([f.rule for f in findings], ["github-token"])


class BranchImageTags(unittest.TestCase):
    """Non-release images keep main's tag names: disallowed characters become '-'."""

    def _line(self, var):
        text = (REPO / ".github/workflows/build-branch.yml").read_text()
        return next(line.strip() for line in text.splitlines() if line.strip().startswith(f"{var}=$("))

    def _run(self, line, **env):
        import subprocess

        out = subprocess.run(
            ["bash", "-c", f'set -euo pipefail; {line}; printf "%s" "${line.split("=", 1)[0]}"'],
            env={"PATH": os.environ.get("PATH", "/usr/bin:/bin"), **env},
            capture_output=True,
            text=True,
            check=True,
        )
        return out.stdout

    def test_branch_with_slash_and_underscore_maps_like_main(self):
        line = self._line("BR_NAME")
        for branch, tag in (("feature/foo_bar", "feature-foo-bar"), ("main", "main"), ("pi-dash/x.1", "pi-dash-x.1")):
            with self.subTest(branch=branch):
                self.assertEqual(self._run(line, TARGET_BRANCH=branch), tag)

    def test_release_version_is_validated_not_rewritten(self):
        """A release publishes the version it checked; an unusable one fails instead of being renamed."""
        import subprocess

        text = (REPO / ".github/workflows/build-branch.yml").read_text()
        self.assertNotIn("FLAT_RELEASE_VERSION", text)
        self.assertRegex(text, r"(?m)^\s*RELVERSION=\$RELEASE_VERSION\s*$")
        regex_line = next(line.strip() for line in text.splitlines() if line.strip().startswith("semver_regex="))
        for version, ok in (
            ("v1.2.3", True),
            ("v1.2.3-beta.2", True),
            ("v1.2.3+12", False),
            ("v1.2.3;x", False),
            ("platform-v1.2.3", False),
        ):
            with self.subTest(version=version):
                rc = subprocess.run(
                    ["bash", "-c", f'{regex_line}; [[ "$V" =~ $semver_regex ]]'],
                    env={"PATH": os.environ.get("PATH", "/usr/bin:/bin"), "V": version},
                ).returncode
                self.assertEqual(rc == 0, ok)


class UnknownCompression(unittest.TestCase):
    """S6: a compressed blob the scanner cannot open is not clean."""

    def test_zstd_and_other_formats_are_unreadable(self):
        for magic in (b"\x28\xb5\x2f\xfd", b"\x04\x22\x4d\x18", b"7z\xbc\xaf\x27\x1c", b"Rar!\x1a\x07", b"\x1f\x9d", b"LZIP"):
            with self.subTest(magic=magic):
                findings = []
                gate._scan_bytes(magic + b"\x00" * 64, "blobs/sha256/y", [], [], findings)
                self.assertTrue(findings)


class PublishingWorkflowHygiene(unittest.TestCase):
    """S8-S12 on the real workflows and ruleset."""

    def _wf(self, name):
        return _workflow((REPO / ".github/workflows" / name).read_text())

    def test_denylist_secret_is_scoped_to_its_steps(self):
        for name in gate.PUBLISHING_WORKFLOWS:
            for job_name, job in self._wf(name)["jobs"].items():
                with self.subTest(workflow=name, job=job_name):
                    self.assertNotIn("PUBLICATION_DENYLIST", json.dumps(job.get("env") or {}))
                    for step in job.get("steps") or []:
                        if "PUBLICATION_DENYLIST" in json.dumps(step.get("env") or {}):
                            self.assertRegex(step.get("run", ""), r"gate\.py (self-test|scan)\b")

    def test_third_party_actions_are_pinned(self):
        self.assertEqual([p for p in gate.check_policy() if "pinned" in p], [])
        bad = WorkflowPolicyCatchesViolations.GOOD.replace("      - run: make\n", "      - uses: docker/setup-qemu-action@v3\n")
        self.assertTrue(any("pinned" in p for p in gate.policy_problems("release.yml", _workflow(bad), REPO)))

    def test_untrusted_expressions_stay_out_of_run(self):
        bad = WorkflowPolicyCatchesViolations.GOOD.replace(
            "      - run: make\n", "      - run: echo \"${{ github.event.inputs.releaseVersion }}\"\n"
        )
        self.assertTrue(any("expression" in p for p in gate.policy_problems("release.yml", _workflow(bad), REPO)))

    def test_platform_tag_is_created_before_images_and_floating_tags_last(self):
        steps = self._wf("build-branch.yml")["jobs"]["publish"]["steps"]
        runs = [s.get("run", "") or "" for s in steps]
        tag_at = next(i for i, r in enumerate(runs) if "/git/refs" in r)
        push_at = next(i for i, r in enumerate(runs) if "skopeo copy" in r)
        self.assertLess(tag_at, push_at)
        push = runs[push_at]
        self.assertLess(push.index('for tag in'), push.index('for archive in'))

    def test_ruleset_protects_every_tag(self):
        ruleset = json.loads((REPO / gate.RULESET_PATH).read_text())
        for ref in ("refs/tags/rust-platform-v1", "refs/tags/anything", "refs/tags/a/b"):
            with self.subTest(ref=ref):
                self.assertTrue(gate.ruleset_covers(ruleset, ref))
        narrowed = json.loads(json.dumps(ruleset))
        narrowed["conditions"]["ref_name"]["include"] = ["refs/tags/v*"]
        self.assertTrue(gate.ruleset_problems(narrowed))


class PublishRunsAreNotInterrupted(unittest.TestCase):
    """Review SHOULDs: a publish is never cancelled midway, the publisher
    leaves no token on disk, and stage never reads an error as 'tag absent'."""

    def _wf(self, name):
        return _workflow((REPO / ".github/workflows" / name).read_text())

    def _publisher(self, wf):
        return next(job for job in wf["jobs"].values() if job.get("environment") == "release-publisher")

    def test_no_dispatch_cancels_a_running_publish(self):
        for name in gate.PUBLISHING_WORKFLOWS:
            with self.subTest(name=name):
                wf = self._wf(name)
                top = wf.get("concurrency") or {}
                self.assertFalse(isinstance(top, dict) and top.get("cancel-in-progress"))
                job = self._publisher(wf).get("concurrency") or {}
                self.assertIsInstance(job, dict)
                self.assertTrue(job.get("group"))
                self.assertIs(job.get("cancel-in-progress"), False)

    def test_publisher_checkout_keeps_no_credentials(self):
        for name in gate.PUBLISHING_WORKFLOWS:
            with self.subTest(name=name):
                for step in self._publisher(self._wf(name))["steps"]:
                    if str(step.get("uses", "")).startswith("actions/checkout@"):
                        self.assertIs((step.get("with") or {}).get("persist-credentials"), False)

    def test_tag_existence_check_tells_errors_from_absence(self):
        for name in gate.PUBLISHING_WORKFLOWS:
            with self.subTest(name=name):
                text = (REPO / ".github/workflows" / name).read_text()
                self.assertIn("git ls-remote --exit-code", text)
                self.assertNotIn("if git ls-remote", text)
                self.assertIn('-ne 2 ]', text)


if __name__ == "__main__":
    unittest.main()


# --------------------------------------------------------------------------
# Third automated review (PR at e46af5a)
# --------------------------------------------------------------------------


def _tar_gz(members):
    buf = io.BytesIO()
    with tarfile.open(fileobj=buf, mode="w:gz") as tar:
        for name, data in members.items():
            info = tarfile.TarInfo(name)
            info.size = len(data)
            tar.addfile(info, io.BytesIO(data))
    return buf.getvalue()


def _oci_archive(layer):
    """An image archive the way buildx exports one: a tar holding layer blobs."""
    buf = io.BytesIO()
    with tarfile.open(fileobj=buf, mode="w") as tar:
        info = tarfile.TarInfo("blobs/sha256/" + "a" * 64)
        info.size = len(layer)
        tar.addfile(info, io.BytesIO(layer))
    return buf.getvalue()


class PackageTreeSkipNeedsAnImage(unittest.TestCase):
    """Only archives named as image archives skip package trees."""

    KEY_LINE = f'AWS_ACCESS_KEY_ID = "{SYNTHETIC_AWS}"\n'.encode()

    def setUp(self):
        self.tmp = pathlib.Path(tempfile.mkdtemp())

    def test_bang_in_a_plain_directory_name_gets_every_rule(self):
        d = self.tmp / "tree" / "docs!" / "node_modules"
        d.mkdir(parents=True)
        (d / "creds.env").write_bytes(self.KEY_LINE)
        findings = gate.scan_paths([self.tmp / "tree"], denylist=[], allowlist=[])
        self.assertEqual([f.rule for f in findings], ["aws-access-key"])

    def test_committed_zip_with_a_package_tree_is_flagged(self):
        (self.tmp / "tree" / "tools").mkdir(parents=True)
        buf = io.BytesIO()
        with zipfile.ZipFile(buf, "w") as zf:
            zf.writestr("node_modules/pkg/.env", self.KEY_LINE)
        (self.tmp / "tree" / "tools" / "bundle.zip").write_bytes(buf.getvalue())
        findings = gate.scan_paths([self.tmp / "tree"], denylist=[], allowlist=[])
        self.assertEqual([f.rule for f in findings], ["aws-access-key"])

    def test_committed_tarball_with_a_package_tree_is_flagged(self):
        (self.tmp / "tree").mkdir()
        (self.tmp / "tree" / "vendor.tar.gz").write_bytes(_tar_gz({"app/node_modules/pkg/.env": self.KEY_LINE}))
        findings = gate.scan_paths([self.tmp / "tree"], denylist=[], allowlist=[])
        self.assertEqual([f.rule for f in findings], ["aws-access-key"])

    def _candidate(self):
        images = self.tmp / "candidate" / "images"
        images.mkdir(parents=True)
        layer = _tar_gz({"usr/lib/node_modules/pkg/test.env": self.KEY_LINE})
        (images / "pi-dash-web.tar").write_bytes(_oci_archive(layer))
        return self.tmp / "candidate", images

    def test_package_tree_inside_an_image_archive_is_flagged(self):
        candidate, _ = self._candidate()
        findings = gate.scan_paths([candidate], denylist=[], allowlist=[])
        self.assertEqual([f.rule for f in findings], ["aws-access-key"])

    def test_scan_cli_has_no_package_tree_skip(self):
        candidate, images = self._candidate()
        self.assertNotEqual(gate.main(["scan", str(candidate)]), 0)
        with self.assertRaises(SystemExit):
            gate.main(["scan", "--image-archives", str(images), str(candidate)])

    def test_no_workflow_asks_for_a_package_tree_skip(self):
        for path in sorted((REPO / ".github/workflows").glob("*.y*ml")):
            with self.subTest(workflow=path.name):
                self.assertNotIn("--image-archives", path.read_text())


class NarrowAllowlist(unittest.TestCase):
    """Noise is handled by exact digests or exact paths, never a path pattern."""

    KEY_LINE = f'AWS_ACCESS_KEY_ID = "{SYNTHETIC_AWS}"\n'.encode()

    def setUp(self):
        self.tmp = pathlib.Path(tempfile.mkdtemp())

    def test_digest_entry_suppresses_only_that_content(self):
        import hashlib

        images = self.tmp / "images"
        images.mkdir()
        fixture = b"fixture: " + self.KEY_LINE
        layer = _tar_gz({"usr/lib/node_modules/pkg/test.env": fixture, "usr/lib/node_modules/pkg/real.env": self.KEY_LINE})
        (images / "web.tar").write_bytes(_oci_archive(layer))
        allow = gate.parse_allowlist(f"aws-access-key sha256:{hashlib.sha256(fixture).hexdigest()}\n")
        findings = gate.scan_paths([images], denylist=[], allowlist=allow)
        self.assertEqual([f.rule for f in findings], ["aws-access-key"])
        self.assertTrue(findings[0].location.endswith("real.env"))

    def test_digest_entry_never_covers_the_denylist(self):
        import hashlib

        data = (SYNTHETIC_MARKER + "\n").encode()
        (self.tmp / "a.txt").write_bytes(data)
        entry = f"denylist sha256:{hashlib.sha256(data).hexdigest()}"
        with self.assertRaises(ValueError):
            gate.parse_allowlist(entry + "\n")
        allow = [tuple(entry.split(" "))]
        self.assertEqual([f.rule for f in gate.scan_paths([self.tmp], denylist=[SYNTHETIC_MARKER], allowlist=allow)], ["denylist"])

    def test_exact_path_entry_matches_only_that_path(self):
        (self.tmp / "tests").mkdir()
        (self.tmp / "tests" / "fixture.env").write_bytes(self.KEY_LINE)
        (self.tmp / "other").mkdir()
        (self.tmp / "other" / "fixture.env").write_bytes(self.KEY_LINE)
        allow = gate.parse_allowlist("aws-access-key tests/fixture.env\n")
        findings = gate.scan_paths([self.tmp], denylist=[], allowlist=allow)
        self.assertEqual([f.location for f in findings], ["other/fixture.env"])

    def test_path_patterns_and_wildcard_rules_are_refused(self):
        for entry in ("aws-access-key */node_modules/*", "aws-access-key node_modules/?", "aws-access-key [a]",
                      "* tests/fixture.env", "aws-access-key", "aws-access-key sha256:abc"):
            with self.subTest(entry=entry):
                with self.assertRaises(ValueError):
                    gate.parse_allowlist(entry + "\n")

    def test_checked_in_allowlist_parses(self):
        gate.load_allowlist()


class PolicyCheckFailsClosedWithoutABaseChecker(unittest.TestCase):
    """The policy job never runs the pull request's own checker."""

    def test_change_checker_is_never_run(self):
        wf = _workflow((REPO / ".github/workflows/publication-gate.yml").read_text())
        job = next(v for v in wf["jobs"].values() if v.get("name") == "publication gate policy")
        runs = "\n".join(s.get("run", "") or "" for s in job["steps"])
        self.assertNotIn("change/.github/publication-gate/gate.py", runs)
        self.assertNotRegex(runs, r"python[^\n]*\bchange/")
        self.assertIn("exit 1", runs)


class ScannerReportsWhatItCannotRead(unittest.TestCase):
    def setUp(self):
        self.tmp = pathlib.Path(tempfile.mkdtemp())

    def test_corrupt_deflate_data_is_unreadable_not_a_crash(self):
        good = gzip.compress(b"x" * 100000)
        bad = good[:10] + b"\xff" * 64 + good[74:]
        findings = []
        gate._scan_bytes(bad, "blobs/sha256/z", [], [], findings)
        self.assertEqual([f.rule for f in findings], ["unreadable"])

    @unittest.skipIf(hasattr(os, "geteuid") and os.geteuid() == 0, "root reads every directory")
    def test_unlistable_directory_is_reported_and_refused(self):
        locked = self.tmp / "locked"
        locked.mkdir()
        (locked / "a.txt").write_text(f"{SYNTHETIC_AWS}\n")
        locked.chmod(0)
        try:
            findings = gate.scan_paths([self.tmp], denylist=[], allowlist=[])
            self.assertEqual([f.rule for f in findings], ["unreadable-directory"])
            with self.assertRaises(ValueError):
                gate.build_manifest(self.tmp, "v0", "0" * 40)
        finally:
            locked.chmod(0o755)


class PublishingWorkflowCleanup(unittest.TestCase):
    def _steps(self, name, job):
        return _workflow((REPO / ".github/workflows" / name).read_text())["jobs"][job]["steps"]

    def test_scan_checkouts_leave_no_token(self):
        for name, job in (("release.yml", "scan"), ("build-branch.yml", "branch_build_scan")):
            with self.subTest(workflow=name):
                for s in self._steps(name, job):
                    if str(s.get("uses", "")).startswith("actions/checkout"):
                        self.assertIs((s.get("with") or {}).get("persist-credentials"), False)

    def test_registry_logout_runs_even_when_a_push_fails(self):
        runs = [s.get("run", "") or "" for s in self._steps("build-branch.yml", "publish")]
        push = next(r for r in runs if "skopeo copy" in r)
        self.assertRegex(push, r"trap\b[^\n]*skopeo logout[^\n]*EXIT")


class ReleasesStartOnlyFromMain(unittest.TestCase):
    """A dispatch from another ref runs that ref's copy of the gate, so refuse it."""

    def _guard(self, name):
        wf = _workflow((REPO / ".github/workflows" / name).read_text())
        for job in wf["jobs"].values():
            steps = job.get("steps") or []
            if steps and gate.MAIN_REF_GUARD.search(steps[0].get("run", "") or ""):
                return steps[0]["run"]
        self.fail(f"{name} has no main-ref guard")

    def _run(self, script, ref):
        import subprocess

        return subprocess.run(["bash", "-c", script], env={"PATH": os.environ.get("PATH", "/usr/bin:/bin"),
                              "GITHUB_REF": ref}, capture_output=True, text=True).returncode

    def test_guard_rejects_a_non_main_ref(self):
        for name in gate.PUBLISHING_WORKFLOWS:
            script = self._guard(name)
            for ref in ("refs/heads/feature/x", "refs/heads/mainline", "refs/tags/v1.0.0", "refs/pull/1/merge", ""):
                with self.subTest(workflow=name, ref=ref):
                    self.assertNotEqual(self._run(script, ref), 0)
            with self.subTest(workflow=name, ref="refs/heads/main"):
                self.assertEqual(self._run(script, "refs/heads/main"), 0)

    def test_publisher_must_depend_on_the_guard(self):
        good = WorkflowPolicyCatchesViolations.GOOD
        no_guard = good.replace(_GUARD_STEP, "")
        self.assertTrue(any("main" in p for p in gate.policy_problems("wf.yml", _workflow(no_guard), REPO)))
        # The guard must be the job's first step, unconditional.
        late = good.replace(_GUARD_STEP + "      - run: make\n", "      - run: make\n" + _GUARD_STEP)
        self.assertTrue(any("main" in p for p in gate.policy_problems("wf.yml", _workflow(late), REPO)))
        skippable = good.replace(_GUARD_STEP, _GUARD_STEP.replace("      - run: |", "      - if: false\n        run: |"))
        self.assertTrue(any("main" in p for p in gate.policy_problems("wf.yml", _workflow(skippable), REPO)))
        # A guarded job the publisher does not wait for protects nothing.
        detached = good.replace("    needs: [build]\n", "")
        self.assertTrue(any("main" in p for p in gate.policy_problems("wf.yml", _workflow(detached), REPO)))

    def test_readme_documents_the_environment_branch_rule(self):
        text = (REPO / ".github/publication-gate/README.md").read_text()
        self.assertIn("refs/heads/main", text)


class VersionCheckUsesTheStagedCommit(unittest.TestCase):
    """build-branch.yml runs check-release-version.mjs as of the staged SHA."""

    def _step(self):
        wf = _workflow((REPO / ".github/workflows/build-branch.yml").read_text())
        return next(s for s in wf["jobs"]["branch_build_setup"]["steps"] if "check-release-version" in (s.get("run") or ""))

    def test_script_comes_from_the_staged_sha(self):
        import shutil
        import subprocess

        if not shutil.which("node") or not shutil.which("git"):
            self.skipTest("needs node and git")
        repo = pathlib.Path(tempfile.mkdtemp())
        run = lambda *a: subprocess.run(a, cwd=repo, check=True, capture_output=True, text=True)  # noqa: E731
        run("git", "init", "-q")
        (repo / ".github" / "scripts").mkdir(parents=True)
        script = repo / ".github" / "scripts" / "check-release-version.mjs"
        script.write_text('console.log("staged " + process.argv.slice(2).length);\n')
        (repo / "package.json").write_text('{"version": "1.2.3"}\n')
        run("git", "add", ".")
        run("git", "-c", "user.name=t", "-c", "user.email=t@example.invalid", "commit", "-qm", "staged")
        sha = run("git", "rev-parse", "HEAD").stdout.strip()
        script.write_text('console.log("dispatched ref");\n')
        tmp = repo / "tmp"
        tmp.mkdir()
        out = subprocess.run(["bash", "-c", self._step()["run"]], cwd=repo, capture_output=True, text=True, env={
            "PATH": os.environ.get("PATH", "/usr/bin:/bin"), "SHA": sha, "BUILD_TYPE": "Release",
            "RELEASE_VERSION": "v1.2.3", "RUNNER_TEMP": str(tmp)})
        self.assertEqual(out.returncode, 0, out.stderr)
        self.assertIn("staged 2", out.stdout)
        self.assertNotIn("dispatched ref", out.stdout)


class ReleaseVersionScriptHeader(unittest.TestCase):
    def test_header_does_not_describe_platform_v_tags(self):
        text = (REPO / ".github/scripts/check-release-version.mjs").read_text()
        header = "\n".join(line for line in text.splitlines() if line.startswith("//"))
        self.assertNotIn("platform-v", header)
        self.assertIn("build-branch.yml", header)


def _mszip_cab(name, payload):
    """A one-file cabinet whose data is MSZIP-compressed, as MSI payloads are."""
    import struct
    import zlib

    assert len(payload) <= 32768
    deflate = zlib.compressobj(9, zlib.DEFLATED, -15)
    block = b"CK" + deflate.compress(payload) + deflate.flush()
    fname = name.encode() + b"\0"
    header_len, folder_len = 36, 8
    file_len = 16 + len(fname)
    data_start = header_len + folder_len + file_len
    total = data_start + 8 + len(block)
    header = b"MSCF" + struct.pack("<IIIIIBBHHHHH", 0, total, 0, header_len + folder_len, 0, 3, 1, 1, 1, 0, 0, 0)
    folder = struct.pack("<IHH", data_start, 1, 1)  # one data block, MSZIP
    cffile = struct.pack("<IIHHHH", len(payload), 0, 0, 0x5A21, 0, 0x20) + fname
    cfdata = struct.pack("<IHH", 0, len(block), len(payload)) + block
    return header + folder + cffile + cfdata


def _with_archive_tool():
    return gate._archive_tool() is not None


class InstallerContainers(unittest.TestCase):
    """An MSI (an OLE compound file holding a compressed cabinet) or a bare
    cabinet hides its payload from a byte scan. It must be opened and its
    files scanned, or reported as unreadable; never passed as clean."""

    MARKER = "zq-private-marker-7"

    def setUp(self):
        self.tmp = pathlib.Path(tempfile.mkdtemp())

    def _cab(self, payload):
        cab = _mszip_cab("pidash.exe", payload)
        self.assertNotIn(payload[:12], cab, "the payload must be compressed in the test cabinet")
        path = self.tmp / "pidash.cab"
        path.write_bytes(cab)
        return path

    def test_marker_in_a_compressed_cabinet_is_rejected(self):
        path = self._cab(f"build={self.MARKER}\n".encode() * 50)
        findings = gate.scan_paths([path], denylist=[self.MARKER], allowlist=[])
        self.assertTrue(findings, "a cabinet with a marker inside was reported clean")
        self.assertNotIn(self.MARKER, "\n".join(str(f) for f in findings))

    def test_credential_in_a_compressed_cabinet_is_rejected(self):
        path = self._cab(f"key={SYNTHETIC_AWS}\n".encode() * 50)
        self.assertTrue(gate.scan_paths([path], denylist=[], allowlist=[]))

    def test_without_7zip_a_cabinet_is_unreadable(self):
        path = self._cab(b"harmless\n" * 50)
        with unittest.mock.patch.object(gate, "_archive_tool", return_value=None):
            findings = gate.scan_paths([path], denylist=[], allowlist=[])
        self.assertEqual([f.rule for f in findings], ["unreadable"])

    def test_without_7zip_an_msi_is_unreadable(self):
        path = self.tmp / "pidash.msi"
        path.write_bytes(b"\xd0\xcf\x11\xe0\xa1\xb1\x1a\xe1" + b"\x00" * 4096)
        with unittest.mock.patch.object(gate, "_archive_tool", return_value=None):
            findings = gate.scan_paths([path], denylist=[], allowlist=[])
        self.assertEqual([f.rule for f in findings], ["unreadable"])

    def test_a_broken_msi_is_unreadable_not_clean(self):
        path = self.tmp / "pidash.msi"
        path.write_bytes(b"\xd0\xcf\x11\xe0\xa1\xb1\x1a\xe1" + b"\x00" * 4096)
        findings = gate.scan_paths([path], denylist=[], allowlist=[])
        self.assertEqual([f.rule for f in findings], ["unreadable"])

    @unittest.skipUnless(_with_archive_tool() if hasattr(gate, "_archive_tool") else False, "7-Zip is not installed")
    def test_with_7zip_the_cabinet_files_are_scanned(self):
        path = self._cab(f"build={self.MARKER}\nkey={SYNTHETIC_AWS}\n".encode() * 50)
        findings = gate.scan_paths([path], denylist=[self.MARKER], allowlist=[])
        self.assertEqual(sorted(f.rule for f in findings), ["aws-access-key", "denylist"])
        self.assertTrue(all("pidash.cab!/" in f.location or f.withheld or f.rule == "denylist" for f in findings))
        clean = self._cab(b"harmless\n" * 50)
        self.assertEqual(gate.scan_paths([clean], denylist=[self.MARKER], allowlist=[]), [])

    @unittest.skipUnless(_with_archive_tool() if hasattr(gate, "_archive_tool") else False, "7-Zip is not installed")
    def test_a_marker_in_a_cabinet_file_name_is_rejected(self):
        cab = _mszip_cab(f"{self.MARKER}.exe", b"harmless\n" * 50)
        path = self.tmp / "pidash.cab"
        path.write_bytes(cab)
        findings = gate.scan_paths([path], denylist=[self.MARKER], allowlist=[])
        self.assertIn("denylist", [f.rule for f in findings])
        self.assertNotIn(self.MARKER, "\n".join(str(f) for f in findings))


class SmokeTestVersionIsExact(unittest.TestCase):
    """The release smoke test compares the binary's version exactly."""

    def _case_block(self):
        wf = _workflow((REPO / ".github/workflows/release.yml").read_text())
        run = next(s["run"] for s in wf["jobs"]["scan"]["steps"] if "--version" in (s.get("run") or ""))
        start = run.index("case ")
        return run[start : run.index("esac", start) + 4]

    def _ok(self, out, tag):
        import subprocess

        script = 'out="$OUT"\n' + self._case_block()
        env = {"PATH": os.environ.get("PATH", "/usr/bin:/bin"), "OUT": out, "TAG": tag}
        return subprocess.run(["bash", "-c", script], env=env, capture_output=True).returncode == 0

    def test_only_the_exact_version_passes(self):
        self.assertTrue(self._ok("pidash 0.1.10", "pidash-v0.1.10"))
        self.assertFalse(self._ok("pidash 0.1.10", "pidash-v0.1.1"))
        self.assertFalse(self._ok("pidash 10.1.1", "pidash-v0.1.1"))
        self.assertFalse(self._ok("pidash 0.1.1-rc.1", "pidash-v0.1.1"))
        self.assertFalse(self._ok("", "pidash-v0.1.1"))


class LocalActionsStayInTheCheckout(unittest.TestCase):
    def test_a_local_action_outside_the_checkout_is_refused_and_not_read(self):
        root = pathlib.Path(tempfile.mkdtemp())
        repo = root / "repo"
        (repo / ".github/workflows").mkdir(parents=True)
        outside = root / "outside"
        outside.mkdir()
        (outside / "action.yml").write_text("runs:\n  using: composite\n  steps: [\n")  # not YAML
        wf = _workflow(
            "on: workflow_dispatch\npermissions:\n  contents: read\njobs:\n  a:\n    runs-on: ubuntu-22.04\n"
            "    steps:\n      - uses: ./../outside\n"
        )
        problems = gate.policy_problems("wf.yml", wf, repo)
        self.assertTrue(any("outside the checkout" in p for p in problems), problems)


class LegacyEncryptedPrivateKey(unittest.TestCase):
    def test_proc_type_pem_key_is_found(self):
        pem = (
            "-----BEGIN RSA PRIVATE KEY-----\nProc-Type: 4,ENCRYPTED\nDEK-Info: AES-128-CBC,"
            + "0F" * 16
            + "\n\n"
            + "Qk" * 40
            + "\n-----END RSA PRIVATE KEY-----\n"
        )
        findings = []
        gate._scan_bytes(pem.encode(), "keys/id_rsa", [], [], findings)
        self.assertEqual([f.rule for f in findings], ["private-key"])


class CargoDistHostIsNotInTheGatedPath(unittest.TestCase):
    """`cargo dist host` is cargo-dist's own publish path. The publisher
    creates the tag and the release, so no job may run `dist host`; the plan
    job plans the staged tag with `cargo dist plan --tag=...` instead."""

    def test_dist_host_outside_the_publisher_is_refused(self):
        for cmd in (
            "cargo dist host --steps=create --tag=pidash-v1.0.0 --output-format=json",
            "dist host --steps=upload --steps=release",
        ):
            wf = _workflow(
                "on: workflow_dispatch\npermissions:\n  contents: read\njobs:\n  plan:\n    runs-on: ubuntu-22.04\n"
                f"    steps:\n      - run: {cmd}\n"
            )
            problems = gate.policy_problems("wf.yml", wf, REPO)
            self.assertTrue(any("dist host" in p for p in problems), (cmd, problems))

    def test_dist_plan_is_allowed(self):
        wf = _workflow(
            "on: workflow_dispatch\npermissions:\n  contents: read\njobs:\n  plan:\n    runs-on: ubuntu-22.04\n"
            "    steps:\n      - run: cargo dist plan --tag=pidash-v1.0.0 --output-format=json\n"
        )
        self.assertFalse(any("dist host" in p for p in gate.policy_problems("wf.yml", wf, REPO)))

    def test_release_plan_job_plans_the_staged_tag_without_hosting(self):
        wf = _workflow((REPO / ".github/workflows/release.yml").read_text())
        runs = "\n".join(s.get("run") or "" for s in wf["jobs"]["plan"]["steps"])
        self.assertNotIn("dist host", runs)
        step = next(s["run"] for s in wf["jobs"]["plan"]["steps"] if s.get("id") == "plan")
        self.assertRegex(step, r"cargo dist plan\b")
        self.assertIn("needs.stage.outputs.tag", step)

    def test_no_workflow_runs_dist_host(self):
        for path in sorted((REPO / ".github/workflows").glob("*.y*ml")):
            self.assertNotRegex(path.read_text(), r"\bdist\s+host\b", path.name)


def _zip_with_corrupt_first_member(corrupt="crc"):
    """A stored a.txt (corrupted) listed before a deflated b/.env holding a token."""
    buf = io.BytesIO()
    with zipfile.ZipFile(buf, "w") as zf:
        zf.writestr(zipfile.ZipInfo("a.txt"), b"plain-text-payload-" * 20, compress_type=zipfile.ZIP_STORED)
        zf.writestr("b/.env", (f"token={SYNTHETIC_GH}\n" + "pad\n" * 200).encode(), compress_type=zipfile.ZIP_DEFLATED)
    data = bytearray(buf.getvalue())
    if corrupt == "crc":
        i = data.index(b"plain-text-payload-")
        data[i] ^= 0x01
    else:
        # Damage the deflated stream of b/.env so reading it raises zlib.error.
        with zipfile.ZipFile(io.BytesIO(bytes(data))) as zf:
            info = zf.getinfo("b/.env")
        start = info.header_offset + 30 + len(info.filename.encode()) + len(info.extra)
        for k in range(start, start + 8):
            data[k] = 0xFF
    return bytes(data)


class CorruptZipMembers(unittest.TestCase):
    """A member that fails to read is unreadable, never passed as a raw-byte scan."""

    def test_bad_crc_member_next_to_a_deflated_secret_is_not_clean(self):
        findings = []
        gate._scan_bytes(_zip_with_corrupt_first_member("crc"), "bundle.zip", [], [], findings)
        self.assertTrue(findings)
        self.assertIn("unreadable", [f.rule for f in findings])

    def test_corrupt_deflate_member_is_unreadable(self):
        findings = []
        gate._scan_bytes(_zip_with_corrupt_first_member("deflate"), "bundle.zip", [], [], findings)
        self.assertIn("unreadable", [f.rule for f in findings])

    def test_corrupt_member_in_a_tree_fails_the_scan(self):
        tmp = pathlib.Path(tempfile.mkdtemp())
        (tmp / "bundle.zip").write_bytes(_zip_with_corrupt_first_member("crc"))
        findings = gate.scan_paths([tmp], denylist=[], allowlist=[])
        self.assertIn("unreadable", [f.rule for f in findings])

    def test_unparseable_zip_is_unreadable_not_raw_scanned(self):
        # A zip whose central directory cannot be read: its members were not
        # seen, so it is not clean, whatever its raw bytes hold.
        findings = []
        data = b"PK\x03\x04" + b"\0" * 40 + f" token={SYNTHETIC_GH}\n".encode()
        gate._scan_bytes(data, "fake.zip", [], [], findings)
        self.assertEqual([f.rule for f in findings], ["unreadable"])

    def test_truncated_zip_with_a_deflated_secret_is_unreadable(self):
        buf = io.BytesIO()
        with zipfile.ZipFile(buf, "w") as zf:
            zf.writestr("b/.env", (f"token={SYNTHETIC_GH}\n" + "pad\n" * 200).encode(),
                        compress_type=zipfile.ZIP_DEFLATED)
        data = buf.getvalue()
        truncated = data[: data.rindex(b"PK\x01\x02")]  # drop the central directory
        with self.assertRaises(zipfile.BadZipFile):
            zipfile.ZipFile(io.BytesIO(truncated))
        findings = []
        gate._scan_bytes(truncated, "runner.zip", [], [], findings)
        self.assertEqual([f.rule for f in findings], ["unreadable"])
        tmp = pathlib.Path(tempfile.mkdtemp())
        (tmp / "runner.zip").write_bytes(truncated)
        self.assertIn("unreadable", [f.rule for f in gate.scan_paths([tmp], denylist=[], allowlist=[])])


class GateRunsFromTheGuardedMainCheckout(unittest.TestCase):
    """The scanner, self-test, manifest checks, live-ruleset check and the
    approval digest come from a checkout of the commit the guarded dispatch
    ran on (main), never from the staged commit being released."""

    GOOD = WorkflowPolicyCatchesViolations.GOOD

    def problems(self, text):
        return gate.policy_problems("wf.yml", _workflow(text), REPO)

    def test_good_workflow_passes(self):
        self.assertEqual(self.problems(self.GOOD), [])

    def test_checker_from_the_staged_checkout_is_refused(self):
        for path in ("source/.github/publication-gate/gate.py", ".github/publication-gate/gate.py", "gate.py",
                     "../source/.github/publication-gate/gate.py"):
            with self.subTest(path=path):
                bad = self.GOOD.replace("gate/.github/publication-gate/gate.py verify-manifest", f"{path} verify-manifest")
                self.assertTrue(any("guarded main checkout" in p for p in self.problems(bad)), self.problems(bad))

    def test_approval_digest_from_the_staged_checkout_is_refused(self):
        bad = self.GOOD.replace(
            "      - run: python3 -I gate/.github/publication-gate/gate.py scan",
            "      - run: python3 -c 'import sys; sys.path.insert(0,\"source/.github/publication-gate\"); import gate'\n"
            "      - run: python3 -I gate/.github/publication-gate/gate.py scan",
        )
        self.assertTrue(any("guarded main checkout" in p for p in self.problems(bad)))

    def test_gate_checkout_must_be_the_dispatched_commit(self):
        for ref in ("${{ needs.plan.outputs.sha }}", "refs/heads/feature"):
            with self.subTest(ref=ref):
                bad = self.GOOD.replace("          ref: ${{ github.sha }}\n", f"          ref: {ref}\n")
                self.assertTrue(any("gate checkout" in p for p in self.problems(bad)), self.problems(bad))
        other_repo = self.GOOD.replace("          ref: ${{ github.sha }}\n", "          repository: someone/fork\n")
        self.assertTrue(any("gate checkout" in p for p in self.problems(other_repo)))

    def test_job_without_the_gate_checkout_is_refused(self):
        bad = self.GOOD.replace(
            "      - uses: actions/checkout@v4\n        with:\n          path: gate\n          persist-credentials: false\n", "", 1
        )
        self.assertTrue(any("gate checkout" in p for p in self.problems(bad)), self.problems(bad))

    def test_release_workflows_run_every_gate_step_from_the_main_checkout(self):
        for name in gate.PUBLISHING_WORKFLOWS:
            wf = _workflow((REPO / ".github/workflows" / name).read_text())
            seen = 0
            for job_name, job in wf["jobs"].items():
                for step in job.get("steps") or []:
                    run = step.get("run") or ""
                    if "publication-gate" in run or "gate.py" in run:
                        seen += 1
                        with self.subTest(workflow=name, job=job_name, step=step.get("name")):
                            self.assertNotIn("source/.github/publication-gate", run)
                            self.assertRegex(run, r"(\.\./)?gate/\.github/publication-gate")
            self.assertGreaterEqual(seen, 6, name)


class RulesetIsCheckedAgainstTheBaseBranch(unittest.TestCase):
    """check-policy takes the tag ruleset from the base branch, and a pull
    request may not loosen it: the ruleset is one of the rules the change is
    checked against."""

    def setUp(self):
        self.good = json.loads((REPO / gate.RULESET_PATH).read_text())

    def _root(self, ruleset):
        root = pathlib.Path(tempfile.mkdtemp())
        (root / ".github" / "workflows").mkdir(parents=True)
        (root / ".github" / "publication-gate").mkdir(parents=True)
        if ruleset is not None:
            (root / gate.RULESET_PATH).write_text(json.dumps(ruleset))
        return root

    def _weakened(self):
        drop_deletion = json.loads(json.dumps(self.good))
        drop_deletion["rules"] = [r for r in drop_deletion["rules"] if r["type"] != "deletion"]
        extra_actor = json.loads(json.dumps(self.good))
        extra_actor["bypass_actors"].append({"actor_id": 5, "actor_type": "RepositoryRole", "bypass_mode": "always"})
        other_app = json.loads(json.dumps(self.good))
        other_app["bypass_actors"][0]["actor_id"] = "12345"
        other_mode = json.loads(json.dumps(self.good))
        other_mode["bypass_actors"][0]["bypass_mode"] = "pull_request"
        return {
            "drop deletion rule": drop_deletion,
            "extra bypass actor": extra_actor,
            "other bypass app": other_app,
            "other bypass mode": other_mode,
        }

    def test_unchanged_ruleset_passes(self):
        self.assertEqual(gate.check_policy(self._root(self.good), base_root=self._root(self.good)), [])

    def test_weakened_change_ruleset_fails_against_the_base(self):
        base = self._root(self.good)
        for label, bad in self._weakened().items():
            with self.subTest(label):
                self.assertTrue(gate.check_policy(self._root(bad), base_root=base))

    def test_tightened_change_ruleset_passes(self):
        tighter = json.loads(json.dumps(self.good))
        tighter["rules"].append({"type": "required_signatures"})
        self.assertEqual(gate.check_policy(self._root(tighter), base_root=self._root(self.good)), [])

    def test_missing_change_ruleset_fails(self):
        self.assertTrue(gate.check_policy(self._root(None), base_root=self._root(self.good)))

    def test_base_without_a_ruleset_fails_closed(self):
        self.assertTrue(gate.check_policy(self._root(self.good), base_root=self._root(None)))

    def test_cli_takes_a_base_root(self):
        base, change = self._root(self.good), self._root(self._weakened()["other bypass app"])
        with unittest.mock.patch("sys.stdout", new_callable=io.StringIO):
            self.assertEqual(gate.main(["check-policy", "--repo-root", str(change), "--base-root", str(base)]), 1)
            self.assertEqual(gate.main(["check-policy", "--repo-root", str(base), "--base-root", str(base)]), 0)

    def test_policy_job_passes_the_base_checkout(self):
        wf = gate.load_yaml(REPO / ".github" / "workflows" / "publication-gate.yml")
        runs = [s.get("run", "") for s in wf["jobs"]["policy"]["steps"] if "check-policy" in s.get("run", "")]
        self.assertEqual(len(runs), 1)
        self.assertIn("--repo-root change --base-root base", runs[0])


WIDE_ENCODINGS = ("utf-16-le", "utf-16-be", "utf-32-le", "utf-32-be")


class WideTextIsScanned(unittest.TestCase):
    """Windows artifacts store strings as UTF-16 (PE version and resource
    strings), and a text file may be saved as UTF-16 or UTF-32. A marker or a
    credential in that form is a leak like any other."""

    MARKER = _fake("acme-", "internal-", "codename")

    def setUp(self):
        self.tmp = pathlib.Path(tempfile.mkdtemp())

    def _scan(self, data, name="asset.bin", denylist=()):
        (self.tmp / name).write_bytes(data)
        return gate.scan_paths([self.tmp / name], denylist=list(denylist), allowlist=[])

    def test_wide_marker_in_a_plain_file_is_found(self):
        for enc in WIDE_ENCODINGS:
            with self.subTest(enc):
                findings = self._scan(b"\x00MZ" + f"ProductName {self.MARKER}\n".encode(enc), denylist=[self.MARKER])
                self.assertIn("denylist", [f.rule for f in findings])
                self.assertNotIn(self.MARKER, "\n".join(str(f) for f in findings))

    def test_wide_marker_matches_regardless_of_case(self):
        findings = self._scan(self.MARKER.upper().encode("utf-16-le"), denylist=[self.MARKER])
        self.assertIn("denylist", [f.rule for f in findings])

    def test_utf16_text_with_a_bom_is_matched(self):
        findings = self._scan(f"note: {self.MARKER}\n".encode("utf-16"), name="notes.txt", denylist=[self.MARKER])
        self.assertIn("denylist", [f.rule for f in findings])

    def test_utf16_credentials_are_found(self):
        for enc in ("utf-16-le", "utf-16-be"):
            for leak, rule in ((SYNTHETIC_AWS, "aws-access-key"), (SYNTHETIC_GH, "github-token"), (SYNTHETIC_KEY, "private-key")):
                with self.subTest(enc=enc, rule=rule):
                    # An odd byte first, so the text starts at an odd offset.
                    findings = self._scan(b"\x01" + f"key={leak}\n".encode(enc))
                    self.assertIn(rule, [f.rule for f in findings])

    def test_utf16_line_number_counts_wide_newlines(self):
        findings = self._scan(f"a\nb\nkey={SYNTHETIC_AWS}\n".encode("utf-16-le"))
        self.assertEqual([f.rule for f in findings], ["aws-access-key"])
        self.assertIn("line 3", findings[0].detail)

    def test_wide_public_example_is_still_ignored(self):
        self.assertEqual(self._scan(f"key={_fake('AKIAIOSFOD', 'NN7EXAMPLE')}\n".encode("utf-16-le")), [])

    def test_clean_utf16_text_passes(self):
        self.assertEqual(self._scan("nothing to see here\n".encode("utf-16"), denylist=[self.MARKER]), [])

    def test_wide_marker_inside_a_zip_is_found(self):
        buf = io.BytesIO()
        with zipfile.ZipFile(buf, "w", zipfile.ZIP_DEFLATED) as zf:
            zf.writestr("pidash.exe", b"MZ\x90\x00" + f"FileDescription {self.MARKER}".encode("utf-16-le") * 20)
        findings = self._scan(buf.getvalue(), name="pidash-windows.zip", denylist=[self.MARKER])
        self.assertIn("denylist", [f.rule for f in findings])

    def test_wide_credential_inside_a_zip_is_found(self):
        buf = io.BytesIO()
        with zipfile.ZipFile(buf, "w", zipfile.ZIP_DEFLATED) as zf:
            zf.writestr("pidash.exe", b"MZ\x90\x00" + f"k={SYNTHETIC_AWS}".encode("utf-16-le"))
        self.assertIn("aws-access-key", [f.rule for f in self._scan(buf.getvalue(), name="w.zip")])

    @unittest.skipUnless(_with_archive_tool() if hasattr(gate, "_archive_tool") else False, "7-Zip is not installed")
    def test_wide_marker_inside_a_compressed_cabinet_is_found(self):
        payload = b"MZ\x90\x00" + f"ProductName {self.MARKER}\x00".encode("utf-16-le") * 40
        cab = _mszip_cab("pidash.exe", payload)
        self.assertNotIn(self.MARKER.encode("utf-16-le"), cab)
        findings = self._scan(cab, name="pidash.cab", denylist=[self.MARKER])
        self.assertIn("denylist", [f.rule for f in findings])
        self.assertNotIn(self.MARKER, "\n".join(str(f) for f in findings))

    def test_self_test_plants_wide_leaks(self):
        planted = []
        real = gate.scan_paths

        def recording(paths, denylist, allowlist):
            for p in paths:
                p = pathlib.Path(p)
                if p.name.endswith(".tar.gz"):
                    with tarfile.open(p) as tar:
                        for m in tar.getmembers():
                            planted.append(tar.extractfile(m).read())
            return real(paths, denylist, allowlist)

        with unittest.mock.patch.object(gate, "scan_paths", side_effect=recording):
            self.assertTrue(gate.self_test([self.MARKER]))
        for leak in (SYNTHETIC_AWS[:4], self.MARKER):
            with self.subTest(leak=leak[:4]):
                self.assertTrue(
                    any(leak.encode("utf-16-le") in p for p in planted),
                    "self-test must plant a UTF-16 leak, so a scanner that stops matching wide text fails",
                )

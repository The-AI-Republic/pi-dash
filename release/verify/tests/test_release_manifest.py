# Copyright (c) 2023-present AI Republic, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.

"""Tests for the signed release manifest of both release families.

Each published release (runner `pidash-vX.Y.Z`, platform `vX.Y.Z`) carries a
`release-manifest.json` listing every asset with its SHA-256 (and, for the
platform, every image digest), plus a Sigstore bundle signed by that family's
release workflow. The verifier must refuse:

- a manifest of the other family (signed by the other workflow, or naming the
  other family);
- a listed asset that is missing;
- an asset whose digest differs from the manifest;
- a manifest whose signature does not verify.

Signature checks go through `cosign verify-blob`. These tests use a stand-in
cosign that accepts a bundle only if it holds the SHA-256 of the exact blob,
and records the identity it was asked to pin.

Run with: python -m unittest discover -s release/verify/tests
"""

import hashlib
import io
import json
import os
import pathlib
import stat
import sys
import tempfile
import unittest
from contextlib import redirect_stderr, redirect_stdout

HERE = pathlib.Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))

import release_manifest as rm  # noqa: E402

REPO = "The-AI-Republic/pi-dash"
SHA = "0123456789abcdef0123456789abcdef01234567"
ISSUER = "https://token.actions.githubusercontent.com"

FAKE_COSIGN = """#!/usr/bin/env python3
import hashlib, json, os, sys
args = sys.argv[1:]
with open(os.environ["FAKE_COSIGN_LOG"], "a") as log:
    log.write(json.dumps(args) + "\\n")
if args[:1] != ["verify-blob"]:
    sys.exit(2)
opts, blob = {}, None
it = iter(args[1:])
for a in it:
    if a.startswith("--"):
        opts[a] = next(it)
    else:
        blob = a
want = hashlib.sha256(open(blob, "rb").read()).hexdigest()
got = open(opts["--bundle"]).read().strip()
if got != want:
    print("Error: none of the signatures verified", file=sys.stderr)
    sys.exit(1)
print("Verified OK", file=sys.stderr)
"""


def sign(manifest_path, bundle_path):
    """What the stand-in cosign accepts as a valid signature of the blob."""
    bundle_path.write_text(hashlib.sha256(manifest_path.read_bytes()).hexdigest() + "\n")


class Release:
    """A downloaded release directory with a signed manifest."""

    def __init__(self, root, family, tag, files, images=None, names=None):
        self.dir = root / "release"
        self.dir.mkdir()
        for name, data in files.items():
            (self.dir / name).write_bytes(data)
        self.images_dir = None
        if images is not None:
            self.images_dir = root / "images"
            self.images_dir.mkdir()
            for name, digest in images.items():
                (self.images_dir / f"{name}.tar").write_bytes(b"oci archive")
                (self.images_dir / f"{name}.digest").write_text(digest + "\n")
        manifest = rm.build_manifest(
            self.dir,
            family=family,
            tag=tag,
            commit=SHA,
            repository=REPO,
            images_dir=self.images_dir,
            image_repository="docker.io/airepublic" if images is not None else None,
        )
        manifest_name, bundle_name = names or (rm.MANIFEST_NAME, rm.BUNDLE_NAME)
        self.manifest = self.dir / manifest_name
        rm.write_manifest(manifest, self.manifest)
        self.bundle = self.dir / bundle_name
        sign(self.manifest, self.bundle)


class Base(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.root = pathlib.Path(self._tmp.name)
        self.cosign = self.root / "cosign"
        self.cosign.write_text(FAKE_COSIGN)
        self.cosign.chmod(self.cosign.stat().st_mode | stat.S_IXUSR)
        self.log = self.root / "cosign.log"
        self._env = os.environ.get("FAKE_COSIGN_LOG")
        os.environ["FAKE_COSIGN_LOG"] = str(self.log)

    def tearDown(self):
        if self._env is None:
            os.environ.pop("FAKE_COSIGN_LOG", None)
        else:
            os.environ["FAKE_COSIGN_LOG"] = self._env
        self._tmp.cleanup()

    def runner_release(self):
        return Release(
            self.root,
            "runner",
            "pidash-v0.1.2",
            {
                "pidash-x86_64-unknown-linux-gnu.tar.xz": b"linux archive",
                "pidash-x86_64-unknown-linux-gnu.tar.xz.sha256": b"abc *pidash-x86_64-unknown-linux-gnu.tar.xz\n",
                "pidash-installer.sh": b"#!/bin/sh\n",
                "install.sh": b"#!/bin/sh\n",
            },
        )

    def platform_release(self):
        return Release(
            self.root,
            "platform",
            "v1.4.0",
            {"setup.sh": b"#!/bin/bash\n", "docker-compose.yml": b"services: {}\n"},
            images={
                "pi-dash-backend": "sha256:" + "a" * 64,
                "pi-dash-web-new": "sha256:" + "b" * 64,
            },
        )

    def verify(self, rel, family, tag=None, *extra):
        argv = ["verify", "--family", family, "--cosign", str(self.cosign), str(rel.dir)]
        if tag:
            argv[1:1] = ["--tag", tag]
        argv += list(extra)
        out, err = io.StringIO(), io.StringIO()
        with redirect_stdout(out), redirect_stderr(err):
            code = rm.main(argv)
        return code, out.getvalue() + err.getvalue()

    def cosign_calls(self):
        if not self.log.exists():
            return []
        return [json.loads(line) for line in self.log.read_text().splitlines()]


class AcceptsAGoodRelease(Base):
    def test_runner_release_verifies(self):
        rel = self.runner_release()
        code, out = self.verify(rel, "runner", "pidash-v0.1.2")
        self.assertEqual(code, 0, out)
        self.assertIn("pidash-installer.sh", out)

    def test_runner_release_under_the_opendash_tag_verifies(self):
        # Every runner release is published under opendash-v<version> and the
        # legacy pidash-v<version>, each with a manifest naming its own tag.
        rel = Release(self.root, "runner", "opendash-v0.1.2", {"install.sh": b"#!/bin/sh\n"})
        code, out = self.verify(rel, "runner", "opendash-v0.1.2")
        self.assertEqual(code, 0, out)
        # One tag's manifest never passes for the other tag.
        code, out = self.verify(rel, "runner", "pidash-v0.1.2")
        self.assertEqual(code, 1, out)
        self.assertIn("wrong tag", out)

    def test_a_rev5_opendash_release_verifies_under_its_own_manifest_name(self):
        # From rev 5 on the opendash line publishes
        # opendash-release-manifest.json (rename design §5 "P2, rev 5").
        rel = Release(
            self.root,
            "runner",
            "opendash-v0.1.41",
            {"opendash-x86_64-unknown-linux-gnu.tar.xz": b"archive"},
            names=(rm.OPENDASH_MANIFEST_NAME, rm.OPENDASH_BUNDLE_NAME),
        )
        self.assertFalse((rel.dir / rm.MANIFEST_NAME).exists())
        code, out = self.verify(rel, "runner", "opendash-v0.1.41")
        self.assertEqual(code, 0, out)
        self.assertIn("opendash-x86_64-unknown-linux-gnu.tar.xz", out)
        # Without --tag, the one manifest present is the one checked.
        code, out = self.verify(rel, "runner")
        self.assertEqual(code, 0, out)

    def test_build_names_the_manifest_after_the_line(self):
        for tag, expected in (
            ("opendash-v0.1.41", rm.OPENDASH_MANIFEST_NAME),
            ("pidash-v0.1.41", rm.MANIFEST_NAME),
        ):
            d = self.root / tag
            d.mkdir()
            (d / "asset.tar.xz").write_bytes(b"x")
            out, err = io.StringIO(), io.StringIO()
            with redirect_stdout(out), redirect_stderr(err):
                code = rm.main(["build", str(d), "--family", "runner", "--tag", tag,
                                "--commit", SHA, "--repository", REPO])
            self.assertEqual(code, 0, err.getvalue())
            self.assertEqual(sorted(p.name for p in d.iterdir()), sorted(["asset.tar.xz", expected]))

    def test_platform_release_verifies_and_prints_pinned_images(self):
        rel = self.platform_release()
        code, out = self.verify(rel, "platform", "v1.4.0", "--print-images")
        self.assertEqual(code, 0, out)
        self.assertIn("docker.io/airepublic/pi-dash-backend@sha256:" + "a" * 64, out)

    def test_subset_of_assets_can_be_verified(self):
        rel = self.runner_release()
        (rel.dir / "install.sh").unlink()
        code, out = self.verify(rel, "runner", "pidash-v0.1.2", "--asset", "pidash-installer.sh")
        self.assertEqual(code, 0, out)


class PinsTheSignerPerFamily(Base):
    def identity(self):
        (call,) = self.cosign_calls()
        opts = dict(zip(call[1::2], call[2::2]))
        return opts.get("--certificate-identity"), opts.get("--certificate-oidc-issuer")

    def test_runner_must_be_signed_by_release_workflow_on_main(self):
        self.verify(self.runner_release(), "runner", "pidash-v0.1.2")
        self.assertEqual(
            self.identity(),
            (f"https://github.com/{REPO}/.github/workflows/release.yml@refs/heads/main", ISSUER),
        )

    def test_platform_must_be_signed_by_build_branch_workflow_on_main(self):
        self.verify(self.platform_release(), "platform", "v1.4.0")
        self.assertEqual(
            self.identity(),
            (f"https://github.com/{REPO}/.github/workflows/build-branch.yml@refs/heads/main", ISSUER),
        )

    def test_never_uses_an_identity_regexp(self):
        self.verify(self.runner_release(), "runner", "pidash-v0.1.2")
        (call,) = self.cosign_calls()
        self.assertFalse([a for a in call if "regexp" in a], call)


class RejectsWrongFamily(Base):
    def test_runner_manifest_checked_as_platform(self):
        rel = self.runner_release()
        code, out = self.verify(rel, "platform")
        self.assertEqual(code, 1, out)
        self.assertIn("family", out)

    def test_platform_manifest_checked_as_runner(self):
        rel = self.platform_release()
        code, out = self.verify(rel, "runner")
        self.assertEqual(code, 1, out)
        self.assertIn("family", out)

    def test_family_tag_shape_is_enforced(self):
        with self.assertRaises(ValueError):
            rm.build_manifest(self.root, family="runner", tag="v1.4.0", commit=SHA, repository=REPO)
        for tag in ("opendash-1.2.3", "open-dash-v1.2.3", "xopendash-v1.2.3"):
            with self.assertRaises(ValueError):
                rm.build_manifest(self.root, family="runner", tag=tag, commit=SHA, repository=REPO)
        with self.assertRaises(ValueError):
            rm.build_manifest(self.root, family="platform", tag="pidash-v0.1.2", commit=SHA, repository=REPO)

    def test_unknown_family_is_refused(self):
        rel = self.runner_release()
        code, out = self.verify(rel, "desktop")
        self.assertNotEqual(code, 0, out)

    def test_other_tag_of_same_family_is_refused(self):
        rel = self.runner_release()
        code, out = self.verify(rel, "runner", "pidash-v0.1.3")
        self.assertEqual(code, 1, out)
        self.assertIn("tag", out)


class RejectsMissingAsset(Base):
    def test_listed_asset_missing(self):
        rel = self.runner_release()
        (rel.dir / "pidash-installer.sh").unlink()
        code, out = self.verify(rel, "runner", "pidash-v0.1.2")
        self.assertEqual(code, 1, out)
        self.assertIn("missing asset: pidash-installer.sh", out)

    def test_requested_asset_not_in_manifest(self):
        rel = self.runner_release()
        code, out = self.verify(rel, "runner", "pidash-v0.1.2", "--asset", "pidash-evil.tar.xz")
        self.assertEqual(code, 1, out)
        self.assertIn("not in the signed manifest: pidash-evil.tar.xz", out)

    def test_missing_manifest_or_bundle(self):
        rel = self.runner_release()
        rel.bundle.unlink()
        code, out = self.verify(rel, "runner", "pidash-v0.1.2")
        self.assertEqual(code, 1, out)
        self.assertIn(rm.BUNDLE_NAME, out)

    def test_platform_manifest_without_images(self):
        rel = self.platform_release()
        data = json.loads(rel.manifest.read_text())
        data["images"] = {}
        rm.write_manifest(data, rel.manifest)
        sign(rel.manifest, rel.bundle)
        code, out = self.verify(rel, "platform", "v1.4.0")
        self.assertEqual(code, 1, out)
        self.assertIn("images", out)


class RejectsDigestMismatch(Base):
    def test_asset_changed_after_signing(self):
        rel = self.runner_release()
        (rel.dir / "pidash-x86_64-unknown-linux-gnu.tar.xz").write_bytes(b"swapped archive")
        code, out = self.verify(rel, "runner", "pidash-v0.1.2")
        self.assertEqual(code, 1, out)
        self.assertIn("digest mismatch: pidash-x86_64-unknown-linux-gnu.tar.xz", out)

    def test_size_matches_but_digest_differs(self):
        rel = self.runner_release()
        (rel.dir / "install.sh").write_bytes(b"#!/bin/sx\n")  # same size
        code, out = self.verify(rel, "runner", "pidash-v0.1.2")
        self.assertEqual(code, 1, out)
        self.assertIn("digest mismatch: install.sh", out)

    def test_symlinked_asset_is_refused(self):
        rel = self.runner_release()
        target = self.root / "elsewhere"
        target.write_bytes(b"#!/bin/sh\n")
        (rel.dir / "install.sh").unlink()
        (rel.dir / "install.sh").symlink_to(target)
        code, out = self.verify(rel, "runner", "pidash-v0.1.2")
        self.assertEqual(code, 1, out)
        self.assertIn("install.sh", out)


class RejectsBadSignature(Base):
    def test_manifest_edited_after_signing(self):
        rel = self.runner_release()
        data = json.loads(rel.manifest.read_text())
        data["assets"]["pidash-installer.sh"]["sha256"] = "0" * 64
        rm.write_manifest(data, rel.manifest)
        code, out = self.verify(rel, "runner", "pidash-v0.1.2")
        self.assertEqual(code, 1, out)
        self.assertIn("signature", out)
        # Nothing in an unverified manifest is acted on.
        self.assertNotIn("missing asset", out)
        self.assertNotIn("digest mismatch", out)

    def test_bundle_for_another_blob(self):
        rel = self.runner_release()
        rel.bundle.write_text("f" * 64 + "\n")
        code, out = self.verify(rel, "runner", "pidash-v0.1.2")
        self.assertEqual(code, 1, out)
        self.assertIn("signature", out)

    def test_cosign_not_installed(self):
        rel = self.runner_release()
        code, out = self.verify(rel, "runner", "pidash-v0.1.2", "--cosign", str(self.root / "no-such-cosign"))
        self.assertEqual(code, 1, out)
        self.assertIn("cosign", out)


class BuildsTheManifest(Base):
    def test_lists_every_asset_with_digest_and_size(self):
        rel = self.runner_release()
        data = json.loads(rel.manifest.read_text())
        self.assertEqual(data["schema"], 1)
        self.assertEqual(data["family"], "runner")
        self.assertEqual(data["tag"], "pidash-v0.1.2")
        self.assertEqual(data["commit"], SHA)
        self.assertEqual(data["repository"], REPO)
        self.assertEqual(
            data["assets"]["pidash-installer.sh"],
            {"sha256": hashlib.sha256(b"#!/bin/sh\n").hexdigest(), "size": len(b"#!/bin/sh\n")},
        )
        self.assertNotIn(rm.MANIFEST_NAME, data["assets"])
        self.assertNotIn(rm.BUNDLE_NAME, data["assets"])
        self.assertNotIn("images", data)

    def test_platform_records_image_digests(self):
        rel = self.platform_release()
        data = json.loads(rel.manifest.read_text())
        self.assertEqual(data["image_repository"], "docker.io/airepublic")
        self.assertEqual(data["images"]["pi-dash-backend"], "sha256:" + "a" * 64)

    def test_platform_requires_images(self):
        (self.root / "setup.sh").write_text("x")
        with self.assertRaises(ValueError):
            rm.build_manifest(self.root, family="platform", tag="v1.4.0", commit=SHA, repository=REPO)

    def test_refuses_symlinks_and_subdirectories(self):
        d = self.root / "d"
        d.mkdir()
        (d / "link").symlink_to("/etc/passwd")
        with self.assertRaises(ValueError):
            rm.build_manifest(d, family="runner", tag="pidash-v0.1.2", commit=SHA, repository=REPO)
        (d / "link").unlink()
        (d / "sub").mkdir()
        with self.assertRaises(ValueError):
            rm.build_manifest(d, family="runner", tag="pidash-v0.1.2", commit=SHA, repository=REPO)

    def test_refuses_bad_commit(self):
        with self.assertRaises(ValueError):
            rm.build_manifest(self.root, family="runner", tag="pidash-v0.1.2", commit="main", repository=REPO)

    def test_bad_image_digest_is_refused(self):
        imgs = self.root / "imgs"
        imgs.mkdir()
        (imgs / "pi-dash-backend.digest").write_text("latest\n")
        d = self.root / "d"
        d.mkdir()
        with self.assertRaises(ValueError):
            rm.build_manifest(
                d, family="platform", tag="v1.4.0", commit=SHA, repository=REPO,
                images_dir=imgs, image_repository="docker.io/airepublic",
            )

    def test_build_cli_writes_manifest(self):
        d = self.root / "d"
        d.mkdir()
        (d / "a.tar.xz").write_bytes(b"a")
        out = io.StringIO()
        with redirect_stdout(out):
            code = rm.main([
                "build", "--family", "runner", "--tag", "pidash-v0.1.2", "--commit", SHA,
                "--repository", REPO, str(d),
            ])
        self.assertEqual(code, 0)
        data = json.loads((d / rm.MANIFEST_NAME).read_text())
        self.assertEqual(list(data["assets"]), ["a.tar.xz"])


class RejectsUnsafeManifestContent(Base):
    def test_asset_name_with_path_is_refused(self):
        rel = self.runner_release()
        data = json.loads(rel.manifest.read_text())
        data["assets"]["../../etc/passwd"] = {"sha256": "0" * 64, "size": 1}
        rm.write_manifest(data, rel.manifest)
        sign(rel.manifest, rel.bundle)
        code, out = self.verify(rel, "runner", "pidash-v0.1.2")
        self.assertEqual(code, 1, out)
        self.assertIn("unsafe asset name", out)

    def test_other_repository_is_refused(self):
        rel = self.runner_release()
        code, out = self.verify(rel, "runner", "pidash-v0.1.2", "--repository", "someone/fork")
        self.assertEqual(code, 1, out)
        self.assertIn("repository", out)


if __name__ == "__main__":
    unittest.main()

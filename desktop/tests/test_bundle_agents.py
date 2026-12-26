# Copyright (c) 2023-present AI Republic, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.

"""Offline release packaging regressions for every advertised desktop target."""

import hashlib
import importlib.util
import io
import json
from pathlib import Path
import tarfile
import tempfile
import sys
import unittest
from unittest.mock import patch
import zipfile

ROOT = Path(__file__).resolve().parents[2]
SCRIPT = ROOT / "desktop/scripts/bundle_agents.py"
SPEC = importlib.util.spec_from_file_location("bundle_agents", SCRIPT)
bundle = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(bundle)


def archive_bytes(archive, members):
    output = io.BytesIO()
    if archive.endswith(".zip"):
        with zipfile.ZipFile(output, "w") as source:
            for name, value in members.items():
                source.writestr(name, value)
    else:
        with tarfile.open(fileobj=output, mode="w:gz") as source:
            for name, value in members.items():
                info = tarfile.TarInfo(name)
                info.size = len(value)
                source.addfile(info, io.BytesIO(value))
    return output.getvalue()


class BundleAgentTests(unittest.TestCase):
    def test_exact_linux_and_windows_asset_names(self):
        self.assertEqual(
            bundle.assets("x86_64-unknown-linux-gnu"),
            [
                (
                    "The-AI-Republic/pi-dash",
                    "opendash-x86_64-unknown-linux-gnu.tar.xz",
                    "opendash",
                    "opendash",
                )
            ],
        )
        self.assertEqual(
            bundle.assets("x86_64-pc-windows-msvc", "pidash"),
            [
                (
                    "The-AI-Republic/pi-dash",
                    "pidash-x86_64-pc-windows-msvc.zip",
                    "pidash.exe",
                    "pidash.exe",
                )
            ],
        )
        with self.assertRaises(ValueError):
            bundle.assets("x86_64-unknown-linux-gnu", "other")

    def test_the_release_layout_decides_the_command_and_manifest(self):
        mac = bundle.targets("universal-apple-darwin")
        rev5 = {
            "opendash-aarch64-apple-darwin.tar.xz",
            "opendash-x86_64-apple-darwin.tar.xz",
            "opendash-release-manifest.json",
        }
        self.assertEqual(
            bundle.layout("opendash-v0.1.41", mac, rev5),
            ("opendash", ("opendash-release-manifest.json", "opendash-release-manifest.json.sigstore.json")),
        )
        # An opendash-v release up to 0.1.40 is the pidash archive under the new tag.
        old = {
            "pidash-aarch64-apple-darwin.tar.xz",
            "pidash-x86_64-apple-darwin.tar.xz",
            "release-manifest.json",
        }
        self.assertEqual(
            bundle.layout("opendash-v0.1.40", mac, old),
            ("pidash", ("release-manifest.json", "release-manifest.json.sigstore.json")),
        )
        self.assertEqual(bundle.layout("pidash-v0.1.41", mac, old)[0], "pidash")
        # A rev-5 opendash-v release missing a slice is refused, never
        # quietly bundled as pidash.
        with self.assertRaises(ValueError) as caught:
            bundle.layout("opendash-v0.1.42", mac, rev5 - {"opendash-x86_64-apple-darwin.tar.xz"})
        self.assertIn("opendash-x86_64-apple-darwin.tar.xz", str(caught.exception))

    def test_no_target_stages_an_engine(self):
        # The engine ships in the CLI release; no desktop target may carry it.
        for target in ("universal-apple-darwin", "x86_64-unknown-linux-gnu", "x86_64-pc-windows-msvc"):
            for architecture in bundle.targets(target):
                for repo, _, _, destination in bundle.assets(architecture):
                    self.assertNotEqual(repo, "openai/codex")
                    self.assertNotIn("agent-engine", destination)

    def test_all_targets_produce_exact_native_filenames_and_mac_slices(self):
        tag = "opendash-v0.1.41"
        for target in (
            "universal-apple-darwin",
            "x86_64-unknown-linux-gnu",
            "x86_64-pc-windows-msvc",
        ):
            with (
                self.subTest(target=target),
                tempfile.TemporaryDirectory() as directory,
            ):
                downloads = []
                lipo_calls = []

                def verified(asked, archives, cosign="cosign", manifest=None):
                    self.assertEqual(asked, tag)
                    self.assertEqual(manifest[0], "opendash-release-manifest.json")
                    payloads = {}
                    for archive in archives:
                        downloads.append(archive)
                        for architecture in bundle.targets(target):
                            for _, expected, member, _ in bundle.assets(architecture):
                                if archive == expected:
                                    payloads[archive] = archive_bytes(
                                        archive, {f"package/{member}": architecture.encode()}
                                    )
                        if archive not in payloads:
                            raise AssertionError(archive)
                    return payloads

                def lipo(command, check):
                    lipo_calls.append(command)
                    self.assertTrue(check)
                    if command[1] == "-create":
                        self.assertEqual(len(command[2:-2]), 2)
                        payload = b"|".join(Path(p).read_bytes() for p in command[2:-2])
                        self.assertIn(b"aarch64-apple-darwin", payload)
                        self.assertIn(b"x86_64-apple-darwin", payload)
                        Path(command[-1]).write_bytes(payload)
                    else:
                        self.assertTrue(Path(command[1]).is_file())
                        self.assertEqual(command[2:], ["-verify_arch", "arm64", "x86_64"])

                published = {
                    archive
                    for architecture in bundle.targets(target)
                    for command in bundle.COMMANDS
                    for _, archive, _, _ in bundle.assets(architecture, command)
                } | {"opendash-release-manifest.json", "release-manifest.json"}
                with (
                    patch.object(bundle, "release_asset_names", return_value=published),
                    patch.object(bundle, "verified_runner_archives", side_effect=verified),
                    patch.object(bundle.subprocess, "run", side_effect=lipo),
                ):
                    staged = bundle.stage(target, tag, directory)
                suffix = ".exe" if "windows" in target else ""
                self.assertEqual(staged, "opendash")
                self.assertEqual(
                    {p.name for p in Path(directory).iterdir()},
                    {f"opendash{suffix}"},
                )
                self.assertEqual(len(downloads), 2 if target.startswith("universal") else 1)
                self.assertEqual(len(lipo_calls), 2 if target.startswith("universal") else 0)

    def test_missing_or_ambiguous_executables_are_refused(self):
        for archive in ("test.tar.gz", "test.zip"):
            for members in ({"pidash-helper": b"wrong"}, {"a/pidash": b"one", "b/pidash": b"two"}):
                with self.assertRaises(ValueError):
                    bundle.executable_bytes(archive_bytes(archive, members), archive, "pidash")

    def test_checksum_is_verified_before_using_download(self):
        payload = b"fake archive bytes"
        digest = f"sha256:{hashlib.sha256(payload).hexdigest()}"

        def download(command, check):
            Path(command[-1], "agent.tar.gz").write_bytes(payload)

        for advertised, valid in ((digest, True), ("sha256:wrong", False), (None, False)):
            metadata = json.dumps({"assets": [{"name": "agent.tar.gz", "digest": advertised}]})
            with (
                patch.object(bundle.subprocess, "check_output", return_value=metadata),
                patch.object(bundle.subprocess, "run", side_effect=download),
            ):
                if valid:
                    self.assertEqual(bundle.download("repo/agent", "v1", "agent.tar.gz"), payload)
                else:
                    with self.assertRaises(ValueError):
                        bundle.download("repo/agent", "v1", "agent.tar.gz")

    def test_a_published_digest_that_differs_from_the_pin_is_refused(self):
        payload = b"fake archive bytes"
        digest = f"sha256:{hashlib.sha256(payload).hexdigest()}"
        metadata = json.dumps({"assets": [{"name": "agent.tar.gz", "digest": digest}]})

        def fetch(command, check):
            Path(command[-1], "agent.tar.gz").write_bytes(payload)

        with (
            patch.object(bundle.subprocess, "check_output", return_value=metadata),
            patch.object(bundle.subprocess, "run", side_effect=fetch),
        ):
            self.assertEqual(
                bundle.download("repo/agent", "v1", "agent.tar.gz", pinned=digest), payload
            )
            with self.assertRaises(ValueError):
                bundle.download("repo/agent", "v1", "agent.tar.gz", pinned="sha256:" + "0" * 64)



# The signed-manifest fixtures (a stand-in cosign that accepts a bundle only
# when it holds the SHA-256 of the exact manifest bytes) come from the
# release verifier's own tests, so both test the same contract.
sys.path.insert(0, str(ROOT / "release/verify/tests"))
import test_release_manifest as fixtures  # noqa: E402

LINUX = "x86_64-unknown-linux-gnu"
LINUX_ARCHIVE = f"pidash-{LINUX}.tar.xz"
TAG = "pidash-v0.1.2"


class SignedRunnerReleaseTests(fixtures.Base):
    """The desktop bundle stages only bytes the signed runner manifest names,
    from the exact tag it was asked for, and stages nothing otherwise."""

    def setUp(self):
        super().setUp()
        self.output = self.root / "bin"
        self.downloads = []

    def release(self, family="runner", tag=TAG, files=None, images=None, names=None):
        files = files or {LINUX_ARCHIVE: archive_bytes(LINUX_ARCHIVE, {"pkg/pidash": b"signed pidash"})}
        if family == "platform" and images is None:
            images = {"api": "sha256:" + "a" * 64}
        return fixtures.Release(self.root, family, tag, files, images=images, names=names)

    def fake_gh(self, rel):
        real_run = bundle.subprocess.run

        def run(command, *args, **kwargs):
            # The verifier's own cosign call goes through the same module.
            if command[0] != "gh":
                return real_run(command, *args, **kwargs)
            self.assertTrue(kwargs.get("check"))
            self.assertEqual(command[:3], ["gh", "release", "download"])
            self.downloads.append(command)
            target = Path(command[command.index("--dir") + 1])
            patterns = [command[i + 1] for i, a in enumerate(command) if a == "--pattern"]
            # Like gh: a pattern that matches no asset fails the whole call.
            if any(not (rel.dir / name).exists() for name in patterns):
                raise bundle.subprocess.CalledProcessError(1, command)
            for name in patterns:
                (target / name).write_bytes((rel.dir / name).read_bytes())

        return run

    def fake_view(self, rel):
        def check_output(command, *args, **kwargs):
            self.assertEqual(command[:3], ["gh", "release", "view"])
            return "".join(f"{p.name}\n" for p in rel.dir.iterdir())

        return check_output

    def stage(self, rel, tag=TAG, target=LINUX):
        with (
            patch.object(bundle.subprocess, "run", side_effect=self.fake_gh(rel)),
            patch.object(bundle.subprocess, "check_output", side_effect=self.fake_view(rel)),
        ):
            return bundle.stage(target, tag, self.output, cosign=str(self.cosign))

    def assert_refused(self, rel, tag=TAG, target=LINUX):
        with self.assertRaises(ValueError) as caught:
            self.stage(rel, tag, target)
        self.assertFalse(self.output.exists(), "nothing may be staged")
        return str(caught.exception)

    def test_a_signed_runner_release_is_staged_from_the_verified_bytes(self):
        rel = self.release()
        self.stage(rel)
        self.assertEqual((self.output / "pidash").read_bytes(), b"signed pidash")
        (command,) = self.downloads
        self.assertEqual(command[3], TAG)
        self.assertEqual(command[command.index("--repo") + 1], "The-AI-Republic/pi-dash")
        patterns = {command[i + 1] for i, a in enumerate(command) if a == "--pattern"}
        self.assertEqual(patterns, {LINUX_ARCHIVE, "release-manifest.json", "release-manifest.json.sigstore.json"})
        (call,) = self.cosign_calls()
        identity = call[call.index("--certificate-identity") + 1]
        self.assertEqual(
            identity,
            "https://github.com/The-AI-Republic/pi-dash/.github/workflows/release.yml@refs/heads/main",
        )

    def test_an_opendash_release_is_staged_as_opendash(self):
        tag = "opendash-v0.1.41"
        archive = f"opendash-{LINUX}.tar.xz"
        rel = self.release(
            tag=tag,
            files={archive: archive_bytes(archive, {"pkg/opendash": b"signed opendash"})},
            names=("opendash-release-manifest.json", "opendash-release-manifest.json.sigstore.json"),
        )
        self.assertEqual(self.stage(rel, tag=tag), "opendash")
        self.assertEqual({p.name for p in self.output.iterdir()}, {"opendash"})
        self.assertEqual((self.output / "opendash").read_bytes(), b"signed opendash")
        (command,) = self.downloads
        patterns = {command[i + 1] for i, a in enumerate(command) if a == "--pattern"}
        self.assertEqual(
            patterns,
            {archive, "opendash-release-manifest.json", "opendash-release-manifest.json.sigstore.json"},
        )

    def test_an_opendash_release_from_before_rev_5_is_staged_as_pidash(self):
        tag = "opendash-v0.1.40"
        rel = self.release(tag=tag)
        self.assertEqual(self.stage(rel, tag=tag), "pidash")
        self.assertEqual((self.output / "pidash").read_bytes(), b"signed pidash")

    def test_an_unsigned_release_is_refused(self):
        rel = self.release()
        rel.bundle.unlink()
        message = self.assert_refused(rel)
        self.assertIn("could not download", message)
        self.assertIn("release-manifest.json.sigstore.json", message)

    def test_a_bad_signature_is_refused(self):
        rel = self.release()
        rel.bundle.write_text("0" * 64 + "\n")
        self.assertIn("signature", self.assert_refused(rel))

    def test_a_platform_manifest_is_refused(self):
        # A mixed release: the platform family's manifest beside runner assets.
        rel = self.release(family="platform", tag="v1.4.0")
        self.assert_refused(rel)

    def test_a_manifest_for_another_runner_tag_is_refused(self):
        rel = self.release(tag="pidash-v0.1.1")
        self.assertIn("wrong tag", self.assert_refused(rel))

    def test_an_archive_changed_after_signing_is_refused(self):
        rel = self.release()
        (rel.dir / LINUX_ARCHIVE).write_bytes(archive_bytes(LINUX_ARCHIVE, {"pkg/pidash": b"swapped"}))
        self.assertIn("digest mismatch", self.assert_refused(rel))

    def test_an_archive_the_manifest_does_not_list_is_refused(self):
        rel = self.release(files={"pidash-installer.sh": b"#!/bin/sh\n"})
        (rel.dir / LINUX_ARCHIVE).write_bytes(archive_bytes(LINUX_ARCHIVE, {"pkg/pidash": b"unsigned"}))
        self.assertIn("not in the signed manifest", self.assert_refused(rel))

    def test_every_mac_slice_is_verified_before_anything_is_staged(self):
        arm = "pidash-aarch64-apple-darwin.tar.xz"
        rel = self.release(files={arm: archive_bytes(arm, {"pkg/pidash": b"arm"})})
        # The x86_64 slice is present but unsigned: neither slice is staged.
        (rel.dir / "pidash-x86_64-apple-darwin.tar.xz").write_bytes(b"unsigned")
        self.assert_refused(rel, target="universal-apple-darwin")

    def test_only_an_explicit_runner_tag_is_accepted(self):
        rel = self.release()
        for tag in ("latest", "", "v1.4.0", "pidash-latest", "main"):
            with self.subTest(tag=tag):
                self.assertIn("runner release tag", self.assert_refused(rel, tag=tag))
        self.assertEqual(self.downloads, [], "a bad tag is refused before any download")


if __name__ == "__main__":
    unittest.main()

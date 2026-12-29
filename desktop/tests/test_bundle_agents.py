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

                def verified(asked, archives):
                    self.assertEqual(asked, tag)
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
                    patch.object(bundle, "published_runner_archives", side_effect=verified),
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



LINUX = "x86_64-unknown-linux-gnu"
LINUX_ARCHIVE = f"pidash-{LINUX}.tar.xz"
TAG = "pidash-v0.1.2"
BOT = "github-actions[bot]"


class PublishedRunnerReleaseTests(unittest.TestCase):
    """The desktop bundle stages only bytes GitHub records as uploaded by our
    release workflow, from the exact tag it was asked for, and stages nothing
    otherwise."""

    def setUp(self):
        self.directory = tempfile.TemporaryDirectory()
        self.output = Path(self.directory.name) / "bin"
        self.downloads = []

    def tearDown(self):
        self.directory.cleanup()

    def release(self, tag=TAG, files=None, author=BOT, uploader=BOT, extra=("release-manifest.json",)):
        """A fake release: the bytes gh serves, and GitHub's record of them."""
        files = files or {LINUX_ARCHIVE: archive_bytes(LINUX_ARCHIVE, {"pkg/pidash": b"published pidash"})}
        served = dict(files)
        for name in extra:
            served.setdefault(name, b"{}")
        metadata = {
            "tag_name": tag,
            "draft": False,
            "author": {"login": author},
            "assets": [
                {
                    "name": name,
                    "uploader": {"login": uploader},
                    "digest": f"sha256:{hashlib.sha256(payload).hexdigest()}",
                }
                for name, payload in served.items()
            ],
        }
        return {"served": served, "metadata": metadata}

    def stage(self, rel, tag=TAG, target=LINUX):
        def check_output(command, *args, **kwargs):
            if command[:3] == ["gh", "release", "view"]:
                return "".join(f"{name}\n" for name in rel["served"])
            self.assertEqual(command[:2], ["gh", "api"])
            self.assertEqual(command[2], f"repos/The-AI-Republic/pi-dash/releases/tags/{tag}")
            return json.dumps(rel["metadata"])

        def run(command, *args, **kwargs):
            self.assertTrue(kwargs.get("check"))
            self.assertEqual(command[:3], ["gh", "release", "download"])
            self.downloads.append(command)
            target_dir = Path(command[command.index("--dir") + 1])
            patterns = [command[i + 1] for i, a in enumerate(command) if a == "--pattern"]
            if any(name not in rel["served"] for name in patterns):
                raise bundle.subprocess.CalledProcessError(1, command)
            for name in patterns:
                (target_dir / name).write_bytes(rel["served"][name])

        with (
            patch.object(bundle.subprocess, "run", side_effect=run),
            patch.object(bundle.subprocess, "check_output", side_effect=check_output),
        ):
            return bundle.stage(target, tag, self.output)

    def assert_refused(self, rel, tag=TAG, target=LINUX):
        with self.assertRaises(ValueError) as caught:
            self.stage(rel, tag, target)
        self.assertFalse(self.output.exists(), "nothing may be staged")
        return str(caught.exception)

    def test_a_published_runner_release_is_staged_from_the_checked_bytes(self):
        self.stage(self.release())
        self.assertEqual((self.output / "pidash").read_bytes(), b"published pidash")
        (command,) = self.downloads
        self.assertEqual(command[3], TAG)
        self.assertEqual(command[command.index("--repo") + 1], "The-AI-Republic/pi-dash")
        patterns = {command[i + 1] for i, a in enumerate(command) if a == "--pattern"}
        self.assertEqual(patterns, {LINUX_ARCHIVE})

    def test_an_opendash_release_is_staged_as_opendash(self):
        tag = "opendash-v0.1.43"
        archive = f"opendash-{LINUX}.tar.xz"
        rel = self.release(
            tag=tag,
            files={archive: archive_bytes(archive, {"pkg/opendash": b"published opendash"})},
            extra=("opendash-release-manifest.json",),
        )
        self.assertEqual(self.stage(rel, tag=tag), "opendash")
        self.assertEqual({p.name for p in self.output.iterdir()}, {"opendash"})
        self.assertEqual((self.output / "opendash").read_bytes(), b"published opendash")

    def test_an_opendash_release_from_before_rev_5_is_staged_as_pidash(self):
        tag = "opendash-v0.1.40"
        self.assertEqual(self.stage(self.release(tag=tag), tag=tag), "pidash")
        self.assertEqual((self.output / "pidash").read_bytes(), b"published pidash")

    def test_a_release_created_by_a_person_is_refused(self):
        self.assertIn("created by 'someone'", self.assert_refused(self.release(author="someone")))
        self.assertEqual(self.downloads, [], "refused before any download")

    def test_an_archive_uploaded_by_a_person_is_refused(self):
        self.assertIn("uploaded by 'someone'", self.assert_refused(self.release(uploader="someone")))

    def test_an_archive_without_a_github_digest_is_refused(self):
        rel = self.release()
        for asset in rel["metadata"]["assets"]:
            asset["digest"] = None
        self.assertIn("no SHA-256 digest", self.assert_refused(rel))

    def test_bytes_that_differ_from_the_recorded_digest_are_refused(self):
        rel = self.release()
        rel["served"][LINUX_ARCHIVE] = archive_bytes(LINUX_ARCHIVE, {"pkg/pidash": b"swapped"})
        self.assertIn("does not match the digest", self.assert_refused(rel))

    def test_a_record_for_another_tag_is_refused(self):
        rel = self.release()
        rel["metadata"]["tag_name"] = "pidash-v0.1.1"
        self.assertIn("not the published release", self.assert_refused(rel))

    def test_a_draft_release_is_refused(self):
        rel = self.release()
        rel["metadata"]["draft"] = True
        self.assert_refused(rel)

    def test_every_mac_slice_is_checked_before_anything_is_staged(self):
        arm = "pidash-aarch64-apple-darwin.tar.xz"
        x86 = "pidash-x86_64-apple-darwin.tar.xz"
        rel = self.release(files={arm: archive_bytes(arm, {"pkg/pidash": b"arm"}), x86: b"x86"})
        # The x86_64 slice was uploaded by someone else: neither slice is staged.
        next(a for a in rel["metadata"]["assets"] if a["name"] == x86)["uploader"]["login"] = "someone"
        self.assert_refused(rel, target="universal-apple-darwin")
        self.assertEqual(self.downloads, [])

    def test_only_an_explicit_runner_tag_is_accepted(self):
        rel = self.release()
        for tag in ("latest", "", "v1.4.0", "pidash-latest", "main"):
            with self.subTest(tag=tag):
                self.assertIn("runner release tag", self.assert_refused(rel, tag=tag))
        self.assertEqual(self.downloads, [], "a bad tag is refused before any download")


if __name__ == "__main__":
    unittest.main()

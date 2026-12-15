"""Offline tests for pin_install_wrappers.py (release workflow step that
stamps install.sh / install.ps1 with their release tag and the digests of
the assets they install).

Run: python3 -m unittest discover -s runner/scripts -p 'test_*.py'
"""

import hashlib
import importlib.util
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
RUNNER = HERE.parent
SCRIPT = HERE / "pin_install_wrappers.py"

TARGETS = [
    "pidash-aarch64-apple-darwin.tar.xz",
    "pidash-aarch64-unknown-linux-gnu.tar.xz",
    "pidash-aarch64-unknown-linux-musl.tar.xz",
    "pidash-x86_64-apple-darwin.tar.xz",
    "pidash-x86_64-pc-windows-msvc.zip",
    "pidash-x86_64-unknown-linux-gnu.tar.xz",
    "pidash-x86_64-unknown-linux-musl.tar.xz",
    "pidash-installer.sh",
    "pidash-installer.ps1",
]


# cargo-dist's installer carries a glibc floor for each gnu archive, in
# this shape; the wrapper must choose gnu or musl with the same floor.
FAKE_INSTALLER = (
    "#!/bin/sh\n"
    '        "aarch64-unknown-linux-gnu")\n'
    '            _archive="pidash-aarch64-unknown-linux-gnu.tar.xz"\n'
    '            if ! check_glibc "2" "28"; then\n'
    '        "x86_64-unknown-linux-gnu")\n'
    '            _archive="pidash-x86_64-unknown-linux-gnu.tar.xz"\n'
    '            if ! check_glibc "2" "31"; then\n'
)


def content(name):
    if name == "pidash-installer.sh":
        return FAKE_INSTALLER.encode()
    return f"bytes of {name}".encode()


def load():
    spec = importlib.util.spec_from_file_location("pin_install_wrappers", SCRIPT)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def sha(data):
    return hashlib.sha256(data).hexdigest()


class PinTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.dir = Path(self.tmp.name)
        self.assets = self.dir / "assets"
        self.assets.mkdir()
        for name in TARGETS:
            (self.assets / name).write_bytes(content(name))

    def tearDown(self):
        self.tmp.cleanup()

    def run_pin(self, *wrappers, tag="pidash-v0.1.40", out=None):
        return subprocess.run(
            [sys.executable, "-I", str(SCRIPT), "--tag", tag, "--assets", str(self.assets)]
            + (["--out", str(out)] if out else [])
            + [str(w) for w in wrappers],
            capture_output=True,
            text=True,
        )

    def test_real_wrappers_are_stamped_with_the_tag_and_every_digest(self):
        result = self.run_pin(RUNNER / "install.sh", RUNNER / "install.ps1")
        self.assertEqual(result.returncode, 0, result.stderr)
        for name in ("install.sh", "install.ps1"):
            text = (self.assets / name).read_text()
            self.assertIn("pidash-v0.1.40", text)
            self.assertNotIn("@PIDASH_", text)
            self.assertNotIn("releases/latest", text)
        sh = (self.assets / "install.sh").read_text()
        for name in TARGETS:
            if name.endswith(".ps1") or name.endswith(".zip"):
                continue
            self.assertIn(sha(content(name)), sh, name)
        ps1 = (self.assets / "install.ps1").read_text()
        for name in ("pidash-x86_64-pc-windows-msvc.zip", "pidash-installer.ps1"):
            self.assertIn(sha(content(name)), ps1, name)

    def test_the_glibc_floors_come_from_cargo_dists_installer(self):
        result = self.run_pin(RUNNER / "install.sh")
        self.assertEqual(result.returncode, 0, result.stderr)
        sh = (self.assets / "install.sh").read_text()
        self.assertIn("pidash-aarch64-unknown-linux-gnu.tar.xz) echo '2 28'", sh)
        self.assertIn("pidash-x86_64-unknown-linux-gnu.tar.xz) echo '2 31'", sh)
        # No floor of its own in the source wrapper.
        self.assertNotIn("2.35", (RUNNER / "install.sh").read_text())

    def test_an_installer_without_a_glibc_floor_fails(self):
        (self.assets / "pidash-installer.sh").write_text(
            FAKE_INSTALLER.replace('if ! check_glibc "2" "31"; then', "")
        )
        result = self.run_pin(RUNNER / "install.sh")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("pidash-x86_64-unknown-linux-gnu.tar.xz", result.stderr)
        self.assertFalse((self.assets / "install.sh").exists())

    def test_the_source_wrappers_carry_no_release_and_no_latest_url(self):
        for name in ("install.sh", "install.ps1"):
            text = (RUNNER / name).read_text()
            self.assertIn("@PIDASH_RELEASE_TAG@", text, name)
            self.assertNotIn("releases/latest", text, name)
            self.assertNotIn(".msi", text, name)

    def test_a_missing_asset_fails(self):
        (self.assets / "pidash-x86_64-unknown-linux-musl.tar.xz").unlink()
        result = self.run_pin(RUNNER / "install.sh")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("pidash-x86_64-unknown-linux-musl.tar.xz", result.stderr)
        self.assertFalse((self.assets / "install.sh").exists())

    def test_a_wrapper_without_the_tag_placeholder_fails(self):
        wrapper = self.dir / "install.sh"
        wrapper.write_text("echo '@PIDASH_SHA256:pidash-installer.sh@'\n")
        result = self.run_pin(wrapper)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("@PIDASH_RELEASE_TAG@", result.stderr)

    def test_a_latest_url_fails(self):
        wrapper = self.dir / "install.sh"
        wrapper.write_text(
            "T='@PIDASH_RELEASE_TAG@'\n"
            "curl https://github.com/o/r/releases/latest/download/x\n"
        )
        result = self.run_pin(wrapper)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("releases/latest", result.stderr)

    def test_each_tag_of_a_dual_release_gets_its_own_wrappers(self):
        # The release is published as opendash-v<version> and pidash-v<version>
        # from the same assets; each tag's wrappers name that tag and pin the
        # same digests, and the assets directory is left alone.
        outs = {}
        for tag in ("opendash-v0.1.40", "pidash-v0.1.40"):
            out = self.dir / "tags" / tag
            result = self.run_pin(RUNNER / "install.sh", RUNNER / "install.ps1", tag=tag, out=out)
            self.assertEqual(result.returncode, 0, result.stderr)
            outs[tag] = out
        self.assertFalse((self.assets / "install.sh").exists())
        open_sh = (outs["opendash-v0.1.40"] / "install.sh").read_text()
        legacy_sh = (outs["pidash-v0.1.40"] / "install.sh").read_text()
        self.assertIn("RELEASE_TAG='opendash-v0.1.40'", open_sh)
        self.assertIn("RELEASE_TAG='pidash-v0.1.40'", legacy_sh)
        self.assertEqual(
            open_sh.replace("opendash-v0.1.40", "TAG"), legacy_sh.replace("pidash-v0.1.40", "TAG")
        )
        self.assertIn("'opendash-v0.1.40'", (outs["opendash-v0.1.40"] / "install.ps1").read_text())
        self.assertTrue(os.access(outs["opendash-v0.1.40"] / "install.sh", os.X_OK))

    def test_an_unknown_placeholder_fails(self):
        wrapper = self.dir / "install.sh"
        wrapper.write_text("T='@PIDASH_RELEASE_TAG@'\nX='@PIDASH_OTHER@'\n")
        result = self.run_pin(wrapper)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("@PIDASH_OTHER@", result.stderr)

    def test_a_tag_that_is_not_a_runner_tag_fails(self):
        for tag in (
            "v1.2.3",
            "latest",
            "pidash-v1.2",
            "pidash-v1.2.3;rm",
            "opendash-v1.2",
            "opendash-1.2.3",
            "xopendash-v1.2.3",
            "open-dash-v1.2.3",
        ):
            result = self.run_pin(RUNNER / "install.sh", tag=tag)
            self.assertNotEqual(result.returncode, 0, tag)

    def test_an_asset_that_is_a_symlink_fails(self):
        target = self.assets / "pidash-installer.sh"
        target.unlink()
        os.symlink(self.assets / "pidash-installer.ps1", target)
        result = self.run_pin(RUNNER / "install.sh")
        self.assertNotEqual(result.returncode, 0)

    def test_stamp_is_pure(self):
        module = load()
        digests = {"a.tar.xz": "0" * 64}
        out = module.stamp("t='@PIDASH_RELEASE_TAG@' d='@PIDASH_SHA256:a.tar.xz@'", "pidash-v1.0.0", digests)
        self.assertEqual(out, "t='pidash-v1.0.0' d='" + "0" * 64 + "'")


if __name__ == "__main__":
    unittest.main()

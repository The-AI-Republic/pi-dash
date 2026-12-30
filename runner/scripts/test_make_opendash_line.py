"""Offline tests for make_opendash_line.py (release workflow step that builds
the opendash line's archives and installers from the pidash line's).

Run: python3 -m unittest discover -s runner/scripts -p 'test_*.py'
"""

import hashlib
import importlib.util
import io
import subprocess
import sys
import tarfile
import tempfile
import unittest
import zipfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
SCRIPT = HERE / "make_opendash_line.py"

# The lines of cargo-dist 0.22's installers that name the app, in their
# shape, around a line that must survive untouched.
SH_INSTALLER = """#!/bin/sh
APP_NAME="pidash"
APP_VERSION="0.1.41"
ARTIFACT_DOWNLOAD_URL="${INSTALLER_DOWNLOAD_URL:-https://github.com/The-AI-Republic/pi-dash/releases/download/pidash-v0.1.41}"
RECEIPT='{"binaries":["CARGO_DIST_BINS"],"source":{"app_name":"pidash","name":"pi-dash","owner":"The-AI-Republic","release_type":"github"},"version":"0.1.41"}'
RECEIPT_HOME="${HOME}/.config/pidash"
usage() {
    cat <<EOF
pidash-installer.sh

The installer for pidash 0.1.41
EOF
}
    case "$_artifact_name" in
        "pidash-x86_64-unknown-linux-gnu.tar.xz")
            _bins="opendash pidash"
            _bins_js_array='"opendash","pidash"'
            ;;
        "pidash-x86_64-pc-windows-msvc.zip")
            _bins="opendash.exe pidash.exe"
            _bins_js_array='"opendash.exe","pidash.exe"'
            ;;
    esac
            _archive="pidash-x86_64-unknown-linux-gnu.tar.xz"
            if ! check_glibc "2" "31"; then
    if [ -n "${PIDASH_INSTALL_DIR:-}" ]; then
        _force_install_dir="$PIDASH_INSTALL_DIR"
    fi
"""

PS1_INSTALLER = """The installer for pidash 0.1.41
https://github.com/The-AI-Republic/pi-dash/releases/download/pidash-v0.1.41
param (
    [string]$ArtifactDownloadUrl = 'https://github.com/The-AI-Republic/pi-dash/releases/download/pidash-v0.1.41',
)
$app_name = 'pidash'
$receipt = @"
{"binaries":["CARGO_DIST_BINS"],"source":{"app_name":"pidash","name":"pi-dash","owner":"The-AI-Republic","release_type":"github"},"version":"0.1.41"}
"@
$receipt_home = "${env:LOCALAPPDATA}\\pidash"
$platforms = @{
  "x86_64-pc-windows-msvc" = @{
      "artifact_name" = "pidash-x86_64-pc-windows-msvc.zip"
      "bins" = @("opendash.exe", "pidash.exe")
  }
}
    $out_name = "$tmp\\pidash-update.exe"
  if (($env:PIDASH_INSTALL_DIR)) {
    $force_install_dir = $env:PIDASH_INSTALL_DIR
  }
  [IO.File]::WriteAllLines("$receipt_home/pidash-receipt.json", "$receipt", $Utf8NoBomEncoding)
"""


def load():
    spec = importlib.util.spec_from_file_location("make_opendash_line", SCRIPT)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


M = load()


def tarball(top, files):
    """A .tar.xz with ``top/<name>`` for each ``(name, bytes, mode)``."""
    out = io.BytesIO()
    with tarfile.open(fileobj=out, mode="w:xz") as tar:
        d = tarfile.TarInfo(top)
        d.type, d.mode = tarfile.DIRTYPE, 0o755
        tar.addfile(d)
        for name, data, mode in files:
            info = tarfile.TarInfo(f"{top}/{name}")
            info.size, info.mode = len(data), mode
            tar.addfile(info, io.BytesIO(data))
    return out.getvalue()


def zipped(files):
    out = io.BytesIO()
    with zipfile.ZipFile(out, "w") as z:
        for name, data in files:
            z.writestr(name, data)
    return out.getvalue()


class ArchiveTests(unittest.TestCase):
    def test_a_tarball_loses_pidash_and_keeps_everything_else(self):
        src = tarball(
            "pidash-x86_64-unknown-linux-gnu",
            [
                ("pidash", b"P", 0o755),
                ("opendash", b"O", 0o755),
                ("README.md", b"readme", 0o644),
                ("engine/0.1/pidash-agent-engine", b"E", 0o755),
            ],
        )
        new = M.convert_tarball(src, "x86_64-unknown-linux-gnu")
        with tarfile.open(fileobj=io.BytesIO(new), mode="r:xz") as tar:
            names = {m.name: m for m in tar.getmembers()}
            self.assertEqual(
                set(names),
                {
                    "opendash-x86_64-unknown-linux-gnu",
                    "opendash-x86_64-unknown-linux-gnu/opendash",
                    "opendash-x86_64-unknown-linux-gnu/README.md",
                    "opendash-x86_64-unknown-linux-gnu/engine/0.1/pidash-agent-engine",
                },
            )
            opendash = names["opendash-x86_64-unknown-linux-gnu/opendash"]
            self.assertEqual(opendash.mode, 0o755)
            self.assertEqual(tar.extractfile(opendash).read(), b"O")

    def test_a_tarball_without_opendash_is_refused(self):
        src = tarball("pidash-x86_64-apple-darwin", [("pidash", b"P", 0o755)])
        with self.assertRaises(M.ConvertError):
            M.convert_tarball(src, "x86_64-apple-darwin")

    def test_a_tarball_with_files_outside_its_directory_is_refused(self):
        out = io.BytesIO()
        with tarfile.open(fileobj=out, mode="w:xz") as tar:
            info = tarfile.TarInfo("elsewhere/opendash")
            info.size = 1
            tar.addfile(info, io.BytesIO(b"O"))
        with self.assertRaises(M.ConvertError):
            M.convert_tarball(out.getvalue(), "x86_64-apple-darwin")

    def test_a_zip_loses_pidash_exe(self):
        src = zipped([("pidash.exe", b"P"), ("opendash.exe", b"O"), ("README.md", b"r")])
        new = M.convert_zip(src, "x86_64-pc-windows-msvc")
        with zipfile.ZipFile(io.BytesIO(new)) as z:
            self.assertEqual(sorted(z.namelist()), ["README.md", "opendash.exe"])
            self.assertEqual(z.read("opendash.exe"), b"O")

    def test_a_zip_without_opendash_exe_is_refused(self):
        with self.assertRaises(M.ConvertError):
            M.convert_zip(zipped([("pidash.exe", b"P")]), "x86_64-pc-windows-msvc")


class InstallerTests(unittest.TestCase):
    def test_the_sh_installer_installs_opendash_only(self):
        out = M.convert_installer(SH_INSTALLER, M.SH_RULES, M.SH_OPTIONAL, "pidash-installer.sh")
        self.assertIn('APP_NAME="opendash"', out)
        self.assertIn("/releases/download/opendash-v0.1.41", out)
        self.assertIn('"app_name":"opendash","name":"pi-dash"', out)
        self.assertIn('RECEIPT_HOME="${HOME}/.config/opendash"', out)
        self.assertIn('"opendash-x86_64-unknown-linux-gnu.tar.xz")', out)
        self.assertIn('_archive="opendash-x86_64-unknown-linux-gnu.tar.xz"', out)
        self.assertIn('_bins="opendash"', out)
        self.assertIn("""_bins_js_array='"opendash.exe"'""", out)
        self.assertIn("OPENDASH_INSTALL_DIR", out)
        self.assertIn('APP_VERSION="0.1.41"', out)
        self.assertNotIn("pidash", out.lower())

    def test_the_ps1_installer_installs_opendash_only(self):
        out = M.convert_installer(PS1_INSTALLER, M.PS1_RULES, M.PS1_OPTIONAL, "pidash-installer.ps1")
        self.assertIn("$app_name = 'opendash'", out)
        self.assertIn('"bins" = @("opendash.exe")', out)
        self.assertIn('"artifact_name" = "opendash-x86_64-pc-windows-msvc.zip"', out)
        self.assertIn("\\opendash\"", out)
        self.assertIn("opendash-receipt.json", out)
        self.assertIn("opendash-update.exe", out)
        self.assertNotIn("pidash", out.lower())

    def test_a_local_build_url_without_a_tag_is_converted_too(self):
        text = SH_INSTALLER.replace("/download/pidash-v0.1.41", "/download/v0.1.41")
        out = M.convert_installer(text, M.SH_RULES, M.SH_OPTIONAL, "pidash-installer.sh")
        self.assertIn("/releases/download/opendash-v0.1.41", out)

    def test_a_changed_template_fails_instead_of_half_converting(self):
        text = SH_INSTALLER.replace('APP_NAME="pidash"', 'APP_NAME = "pidash"')
        with self.assertRaises(M.ConvertError) as caught:
            M.convert_installer(text, M.SH_RULES, M.SH_OPTIONAL, "pidash-installer.sh")
        self.assertIn("app name", str(caught.exception))

    def test_a_pidash_left_anywhere_fails(self):
        text = SH_INSTALLER + 'echo "see pidash docs"\n'
        with self.assertRaises(M.ConvertError) as caught:
            M.convert_installer(text, M.SH_RULES, M.SH_OPTIONAL, "pidash-installer.sh")
        self.assertIn("still names pidash", str(caught.exception))


class CommandTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.dir = Path(self.tmp.name)
        self.assets = self.dir / "assets"
        self.assets.mkdir()
        (self.assets / "pidash-x86_64-unknown-linux-gnu.tar.xz").write_bytes(
            tarball(
                "pidash-x86_64-unknown-linux-gnu",
                [("pidash", b"P", 0o755), ("opendash", b"O", 0o755)],
            )
        )
        (self.assets / "pidash-x86_64-pc-windows-msvc.zip").write_bytes(
            zipped([("pidash.exe", b"P"), ("opendash.exe", b"O")])
        )
        (self.assets / "pidash-x86_64-pc-windows-msvc.msi").write_bytes(b"msi")
        (self.assets / "pidash-installer.sh").write_text(SH_INSTALLER)
        (self.assets / "pidash-installer.ps1").write_text(PS1_INSTALLER)

    def tearDown(self):
        self.tmp.cleanup()

    def run_script(self):
        out = self.dir / "out"
        result = subprocess.run(
            [sys.executable, "-I", str(SCRIPT), "--assets", str(self.assets), "--out", str(out)],
            capture_output=True,
            text=True,
        )
        return result, out

    def test_it_writes_the_opendash_line(self):
        result, out = self.run_script()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(
            sorted(p.name for p in out.iterdir()),
            [
                "opendash-installer.ps1",
                "opendash-installer.sh",
                "opendash-x86_64-pc-windows-msvc.zip",
                "opendash-x86_64-pc-windows-msvc.zip.sha256",
                "opendash-x86_64-unknown-linux-gnu.tar.xz",
                "opendash-x86_64-unknown-linux-gnu.tar.xz.sha256",
            ],
            "no MSI on the opendash line yet",
        )
        name = "opendash-x86_64-unknown-linux-gnu.tar.xz"
        digest = hashlib.sha256((out / name).read_bytes()).hexdigest()
        self.assertEqual((out / (name + ".sha256")).read_text(), f"{digest} *{name}\n")

    def test_nothing_is_written_when_an_asset_fails(self):
        (self.assets / "pidash-x86_64-pc-windows-msvc.zip").write_bytes(zipped([("pidash.exe", b"P")]))
        result, out = self.run_script()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("opendash.exe", result.stderr)
        self.assertFalse(out.exists())


if __name__ == "__main__":
    unittest.main()

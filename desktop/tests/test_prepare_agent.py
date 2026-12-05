# Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.

"""`prepare-agent.sh` never builds the CLI from source unless asked to.

By default the script stages the *released* `pidash-v*` CLI for the target
platform by delegating to `desktop/scripts/bundle_agents.py` (pinned,
verified model): the tag comes from `PIDASH_BUNDLE_VERSION`, or from the
checkout's own runner version (`runner/Cargo.toml`) when the pin is unset.
Building from source is only available as an explicit opt-in for CLI
development (`PIDASH_BUNDLE_CLI_FROM_SOURCE=1`, with a loud warning).

These run the real script against a synthetic checkout with `rustc`,
`cargo` and `python3` stubbed out: the script derives its own paths from its
location, so nothing is compiled and nothing is downloaded. The python3 stub
stands in for `bundle_agents.py` (recording its `--target`/`--runner-tag`
and staging a fake binary plus `pidash.version`, like the real one). The
script stages the CLI only (`pidash` plus its licence and version record);
the built-in engine ships in the CLI release and is installed by
`pidash engine install`, so nothing here downloads or stages it.
"""

from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest

SCRIPT = Path(__file__).resolve().parents[1] / "scripts/prepare-agent.sh"

RUSTC_STUB = """#!/usr/bin/env bash
echo "host: x86_64-unknown-linux-gnu"
"""

# Records the requested profile/target and leaves a "binary" where cargo
# would, so the test can tell which target and profile dir were staged.
# Honors CARGO_TARGET_DIR the way cargo does.
CARGO_STUB = """#!/usr/bin/env bash
set -euo pipefail
manifest="" profile="" target=""
while (( $# )); do
  case "$1" in
    --manifest-path) manifest="$2"; shift 2;;
    --profile) profile="$2"; shift 2;;
    --target) target="$2"; shift 2;;
    *) shift;;
  esac
done
root="$(dirname "$manifest")"
out="$profile"
if [[ "$profile" == dev ]]; then out=debug; fi
dest="${CARGO_TARGET_DIR:-$root/target}"
if [[ -n "$target" ]]; then dest="$dest/$target"; fi
printf '%s %s\\n' "$profile" "${target:-host}" >> "$root/cargo-calls.log"
mkdir -p "$dest/$out"
printf 'pidash built for %s/%s\\n' "${target:-host}" "$out" > "$dest/$out/pidash"
case "${target:-}" in *-pc-windows-msvc) cp "$dest/$out/pidash" "$dest/$out/pidash.exe";; esac
"""

# Stands in for `python3 bundle_agents.py`: records --target/--runner-tag and
# stages a fake binary plus pidash.version, like the real script does after
# its signed-manifest verification.
PYTHON_STUB = """#!/usr/bin/env bash
set -euo pipefail
shift  # the bundle_agents.py path; the rest are its argv
target="" tag="" output=""
while (( $# )); do
  case "$1" in
    --target) target="$2"; shift 2;;
    --runner-tag) tag="$2"; shift 2;;
    --output) output="$2"; shift 2;;
    *) shift;;
  esac
done
printf '%s|%s|%s\\n' "$target" "$tag" "$output" >> "$BUNDLE_LOG"
mkdir -p "$output"
name="pidash"
case "$target" in *windows*) name="pidash.exe";; esac
printf 'released %s for %s\\n' "$tag" "$target" > "$output/$name"
chmod 755 "$output/$name"
printf '%s\\n' "${tag#pidash-v}" > "$output/pidash.version"
"""

RUNNER_CARGO_TOML = """[package]
name = "pidash"
version = "0.1.31"
"""


def write(path: Path, text: str, executable: bool = False) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text)
    if executable:
        path.chmod(0o755)


@unittest.skipIf(sys.platform == "win32", "stubs are POSIX shell scripts")
class PrepareAgentTests(unittest.TestCase):
    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp(prefix="prepare-agent-"))
        self.addCleanup(shutil.rmtree, self.tmp, True)

        # A synthetic OSS checkout. The script resolves the desktop dir as the
        # parent of the directory holding it, and the OSS root above that.
        self.script = self.tmp / "desktop/scripts/prepare-agent.sh"
        self.script.parent.mkdir(parents=True)
        shutil.copy2(SCRIPT, self.script)
        write(self.tmp / "Cargo.toml", "[workspace]\n")
        write(self.tmp / "LICENSE.txt", "license\n")
        write(self.tmp / "runner/Cargo.toml", RUNNER_CARGO_TOML)
        # Only its presence matters: the python3 stub answers the call.
        write(self.tmp / "desktop/scripts/bundle_agents.py", "# stubbed in tests\n")

        write(self.tmp / "stubs/rustc", RUSTC_STUB, executable=True)
        write(self.tmp / "stubs/cargo", CARGO_STUB, executable=True)
        write(self.tmp / "stubs/python3", PYTHON_STUB, executable=True)

        self.bin = self.tmp / "desktop/src-tauri/bin"
        self.licences = self.tmp / "desktop/src-tauri/licenses"
        self.bundle_log = self.tmp / "bundle-calls.log"

    def prepare(self, check=True, **env):
        return subprocess.run(
            ["bash", str(self.script)],
            capture_output=True,
            text=True,
            env={
                "PATH": f"{self.tmp / 'stubs'}:/usr/bin:/bin:/usr/local/bin",
                "BUNDLE_LOG": str(self.bundle_log),
                **env,
            },
            check=check,
        )

    def bundle_calls(self):
        return [
            line.split("|")
            for line in self.bundle_log.read_text().split()
        ]

    def cargo_calls(self):
        return (self.tmp / "cargo-calls.log").read_text().splitlines()

    def test_default_downloads_released_cli_for_host_target(self):
        self.prepare()

        (call,) = self.bundle_calls()
        target, tag, _output = call
        self.assertEqual(target, "x86_64-unknown-linux-gnu")
        self.assertEqual(tag, "pidash-v0.1.31")
        self.assertFalse((self.tmp / "cargo-calls.log").exists(), "no cargo build by default")
        self.assertEqual((self.bin / "pidash").read_text().strip(), "released pidash-v0.1.31 for x86_64-unknown-linux-gnu")
        self.assertEqual((self.bin / "pidash.version").read_text().strip(), "0.1.31")

    def test_pin_env_selects_the_release_tag(self):
        result = self.prepare(PIDASH_BUNDLE_VERSION="pidash-v0.1.29")

        (call,) = self.bundle_calls()
        self.assertEqual(call[1], "pidash-v0.1.29")
        self.assertIn("PIDASH_BUNDLE_VERSION=pidash-v0.1.29", result.stdout)
        self.assertEqual((self.bin / "pidash.version").read_text().strip(), "0.1.29")

    def test_tauri_target_triple_selects_the_target_platform(self):
        self.prepare(TAURI_ENV_TARGET_TRIPLE="x86_64-pc-windows-msvc")

        (call,) = self.bundle_calls()
        self.assertEqual(call[0], "x86_64-pc-windows-msvc")
        self.assertTrue((self.bin / "pidash.exe").is_file())
        self.assertFalse((self.bin / "pidash").exists())

    def test_mac_singles_bundle_a_universal_binary(self):
        self.prepare(TAURI_ENV_TARGET_TRIPLE="aarch64-apple-darwin")

        (call,) = self.bundle_calls()
        self.assertEqual(call[0], "universal-apple-darwin")

    def test_unsupported_target_fails_loudly(self):
        result = self.prepare(check=False, TAURI_ENV_TARGET_TRIPLE="aarch64-unknown-linux-gnu")

        self.assertNotEqual(result.returncode, 0)
        self.assertIn("unsupported", result.stderr.lower())
        self.assertFalse(self.bundle_log.exists(), "nothing downloaded for an unsupported target")

    def test_missing_pin_and_version_fails_loudly(self):
        (self.tmp / "runner/Cargo.toml").write_text('[package]\nname = "pidash"\n')
        result = self.prepare(check=False)

        self.assertNotEqual(result.returncode, 0)
        self.assertIn("PIDASH_BUNDLE_VERSION", result.stderr)
        self.assertFalse(self.bundle_log.exists())

    def test_pre_release_checkout_version_maps_to_its_tag(self):
        (self.tmp / "runner/Cargo.toml").write_text(
            '[package]\nname = "pidash"\nversion = "0.1.31-rc.1"\n'
        )
        self.prepare()

        (call,) = self.bundle_calls()
        self.assertEqual(call[1], "pidash-v0.1.31-rc.1")
        self.assertEqual((self.bin / "pidash.version").read_text().strip(), "0.1.31-rc.1")

    def test_from_source_builds_with_cargo_for_the_target_and_warns(self):
        result = self.prepare(
            PIDASH_BUNDLE_CLI_FROM_SOURCE="1",
            TAURI_ENV_TARGET_TRIPLE="x86_64-unknown-linux-gnu",
            **self.RELEASE_BUILD,
        )

        self.assertIn("PIDASH_BUNDLE_CLI_FROM_SOURCE=1", result.stderr)
        self.assertIn("WARNING", result.stderr)
        self.assertFalse(self.bundle_log.exists(), "opt-in builds do not download")
        self.assertIn("release x86_64-unknown-linux-gnu", self.cargo_calls())
        self.assertEqual((self.bin / "pidash").read_text().strip(), "pidash built for x86_64-unknown-linux-gnu/release")
        self.assertEqual((self.bin / "pidash.version").read_text().strip(), "0.1.31")

    def test_from_source_respects_cargo_target_dir(self):
        custom = self.tmp / "custom-target"
        self.prepare(
            PIDASH_BUNDLE_CLI_FROM_SOURCE="1",
            CARGO_TARGET_DIR=str(custom),
            TAURI_ENV_TARGET_TRIPLE="x86_64-unknown-linux-gnu",
        )

        built = custom / "x86_64-unknown-linux-gnu/debug/pidash"
        self.assertTrue(built.is_file(), "binary comes from CARGO_TARGET_DIR")
        self.assertEqual(
            (self.bin / "pidash").read_text(),
            built.read_text(),
            "the staged CLI is the one cargo built",
        )

    def test_from_source_release_build_without_a_profile_override_does_not_warn_about_the_profile(self):
        result = self.prepare(PIDASH_BUNDLE_CLI_FROM_SOURCE="1", **self.RELEASE_BUILD)

        # The opt-in itself always warns loudly; the profile warning stays quiet.
        self.assertIn("PIDASH_BUNDLE_CLI_FROM_SOURCE=1", result.stderr)
        self.assertNotIn("PIDASH_RUNNER_PROFILE", result.stderr)
        self.assertEqual(self.cargo_calls(), ["release x86_64-unknown-linux-gnu"])

    def test_from_source_explicit_dev_profile_in_a_release_build_is_honoured_loudly(self):
        result = self.prepare(
            PIDASH_BUNDLE_CLI_FROM_SOURCE="1", **self.RELEASE_BUILD, PIDASH_RUNNER_PROFILE="dev"
        )

        self.assertEqual(self.cargo_calls(), ["dev x86_64-unknown-linux-gnu"])
        self.assertEqual(
            (self.bin / "pidash").read_text().strip(), "pidash built for x86_64-unknown-linux-gnu/debug"
        )
        self.assertIn("WARNING", result.stderr)
        self.assertIn("PIDASH_RUNNER_PROFILE=dev", result.stderr)

    def test_only_the_cli_its_licence_and_version_are_staged(self):
        # The engine ships in the CLI release (`pidash engine install`); the
        # desktop bundle must not gain an engine binary, marker, or licence.
        # No `gh` stub: reaching for the network would fail this run (the
        # python3 stub answers instead).
        self.prepare()

        self.assertEqual({p.name for p in self.bin.iterdir()}, {"pidash", "pidash.version"})
        self.assertEqual(
            {p.name for p in self.licences.iterdir()}, {"pidash-LICENSE.txt"}
        )


    # The environment the Tauri CLI hands a before* hook.
    RELEASE_BUILD = {"TAURI_ENV_PLATFORM": "linux"}
    DEBUG_BUILD = {"TAURI_ENV_PLATFORM": "linux", "TAURI_ENV_DEBUG": "true"}


if __name__ == "__main__":
    unittest.main()

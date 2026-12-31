# Copyright (c) 2023-present AI Republic, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.

"""What `prepare-agent.sh` stages as the desktop app's bundled CLI.

By default it bundles a published runner release, staged through
`bundle_agents.py` exactly as release-desktop.yml does, so a local build is
tested with the CLI users get (`PrepareAgentReleaseTests`).
`PIDASH_BUNDLE_FROM_SOURCE=1` builds this checkout's runner instead; the rest
of this docstring is about which cargo profile that build uses.

`dev-prep.sh` is wired to both `beforeDevCommand` and `beforeBuildCommand`, so
the same script stages `src-tauri/bin/opendash` for `cargo tauri dev` and for a
local `cargo tauri build`. Whatever lands in `bin/` is sealed into the bundle
and is the daemon the shipped app spawns for every agent task, so a release
bundle must not pick up the unoptimized debug runner just because nobody set
`PIDASH_RUNNER_PROFILE`.

The Tauri CLI tells its before* hooks which kind of build they serve: every
hook gets `TAURI_ENV_PLATFORM`, and `TAURI_ENV_DEBUG=true` only for `tauri dev`
and `tauri build --debug`. tauri-cli 2.10 leaves `TAURI_ENV_DEBUG` unset for a
release build rather than setting it to `false`, so both spellings are covered.
The default profile follows that signal.

These run the real script against a synthetic checkout with `cargo` and
`rustc` stubbed out: the script derives its own paths from its location, so
nothing is compiled. The script stages the CLI only (one command plus its
licence); the built-in engine ships in the CLI release and is installed by
`opendash engine install`, so nothing here downloads or stages it.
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

# Records the requested profile and leaves a "binary" where cargo would, tagged
# with the directory it was built into so the test can tell which one was staged.
CARGO_STUB = """#!/usr/bin/env bash
set -euo pipefail
manifest="" profile="" bin=""
while (( $# )); do
  case "$1" in
    --manifest-path) manifest="$2"; shift ;;
    --profile) profile="$2"; shift ;;
    --bin) bin="$2"; shift ;;
  esac
  shift
done
root="$(dirname "$manifest")"
printf '%s\\n' "$profile" >> "$root/cargo-profiles.log"
out="$profile"
if [[ "$profile" == dev ]]; then out=debug; fi
mkdir -p "$root/target/$out"
printf '%s built into target/%s\\n' "$bin" "$out" > "$root/target/$out/$bin"
"""


def write(path: Path, text: str, executable: bool = False) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text)
    if executable:
        path.chmod(0o755)


@unittest.skipIf(sys.platform == "win32", "stubs are POSIX shell scripts")
class PrepareAgentProfileTests(unittest.TestCase):
    """PIDASH_BUNDLE_FROM_SOURCE=1: the cargo profile of the source build."""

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

        write(self.tmp / "stubs/rustc", RUSTC_STUB, executable=True)
        write(self.tmp / "stubs/cargo", CARGO_STUB, executable=True)

        self.bin = self.tmp / "desktop/src-tauri/bin"
        self.licences = self.tmp / "desktop/src-tauri/licenses"

    def prepare(self, **env):
        return subprocess.run(
            ["bash", str(self.script)],
            capture_output=True,
            text=True,
            env={
                "PATH": f"{self.tmp / 'stubs'}:/usr/bin:/bin:/usr/local/bin",
                # These cases cover the opt-in source build; the default
                # (a released CLI) is covered by PrepareAgentReleaseTests.
                "PIDASH_BUNDLE_FROM_SOURCE": "1",
                **env,
            },
            check=True,
        )

    def built_profiles(self):
        return (self.tmp / "cargo-profiles.log").read_text().split()

    def staged_runner(self):
        return (self.bin / "opendash").read_text().strip()

    def test_release_tauri_build_stages_a_release_runner(self):
        self.prepare(**self.RELEASE_BUILD)

        self.assertEqual(self.built_profiles(), ["release"])
        self.assertEqual(self.staged_runner(), "opendash built into target/release")

    def test_release_tauri_build_with_debug_spelled_false_stages_a_release_runner(self):
        self.prepare(**self.RELEASE_BUILD, TAURI_ENV_DEBUG="false")

        self.assertEqual(self.built_profiles(), ["release"])
        self.assertEqual(self.staged_runner(), "opendash built into target/release")

    def test_tauri_dev_stages_a_dev_runner(self):
        self.prepare(**self.DEBUG_BUILD)

        self.assertEqual(self.built_profiles(), ["dev"])
        self.assertEqual(self.staged_runner(), "opendash built into target/debug")

    def test_outside_tauri_stages_a_dev_runner(self):
        self.prepare()

        self.assertEqual(self.built_profiles(), ["dev"])
        self.assertEqual(self.staged_runner(), "opendash built into target/debug")

    def test_explicit_profile_wins_in_tauri_dev(self):
        self.prepare(**self.DEBUG_BUILD, PIDASH_RUNNER_PROFILE="release")

        self.assertEqual(self.built_profiles(), ["release"])
        self.assertEqual(self.staged_runner(), "opendash built into target/release")

    def test_explicit_dev_profile_in_a_release_build_is_honoured_loudly(self):
        result = self.prepare(**self.RELEASE_BUILD, PIDASH_RUNNER_PROFILE="dev")

        self.assertEqual(self.built_profiles(), ["dev"])
        self.assertEqual(self.staged_runner(), "opendash built into target/debug")
        self.assertIn("WARNING", result.stderr)
        self.assertIn("PIDASH_RUNNER_PROFILE=dev", result.stderr)

    def test_release_build_without_an_override_does_not_warn(self):
        result = self.prepare(**self.RELEASE_BUILD)

        self.assertNotIn("WARNING", result.stderr)

    def test_only_the_cli_and_its_licence_are_staged(self):
        # The engine ships in the CLI release (`pidash engine install`); the
        # desktop bundle must not gain an engine binary, marker, or licence.
        # No `gh` stub and no runner/ENGINE_VERSION: reaching for either would
        # fail this run.
        self.prepare(**self.RELEASE_BUILD)

        self.assertEqual({p.name for p in self.bin.iterdir()}, {"opendash"})
        self.assertEqual(
            {p.name for p in self.licences.iterdir()}, {"pidash-LICENSE.txt"}
        )

    def test_a_stale_pidash_is_not_bundled_beside_opendash(self):
        write(self.bin / "pidash", "old", executable=True)
        self.prepare(**self.RELEASE_BUILD)

        self.assertEqual({p.name for p in self.bin.iterdir()}, {"opendash"})


    def test_a_source_build_says_it_is_not_a_release(self):
        result = self.prepare(**self.RELEASE_BUILD)

        self.assertIn("not a release", result.stderr)

    # The environment the Tauri CLI hands a before* hook.
    RELEASE_BUILD = {"TAURI_ENV_PLATFORM": "linux"}
    DEBUG_BUILD = {"TAURI_ENV_PLATFORM": "linux", "TAURI_ENV_DEBUG": "true"}


# Each stub appends its argv to calls.log and does the least its real
# counterpart would, so the test sees what was asked of which tool.
HOST_RUSTC_STUB = """#!/usr/bin/env bash
echo "host: ${STUB_HOST:-x86_64-unknown-linux-gnu}"
"""

LATEST_TAG = "opendash-v9.9.9"

GH_STUB = f"""#!/usr/bin/env bash
echo "gh $*" >> "$STUB_LOG"
echo "{LATEST_TAG}"
"""

# Stands in for `python3 bundle_agents.py --target T --runner-tag R --output O`:
# stages a "binary" naming the release it came from, under the command the
# release carries (opendash from opendash-v from 0.1.41 on, else pidash).
PYTHON_STUB = """#!/usr/bin/env bash
set -euo pipefail
echo "python $*" >> "$STUB_LOG"
target="" tag="" output=""
shift
while (( $# )); do
  case "$1" in
    --target) target="$2"; shift ;;
    --runner-tag) tag="$2"; shift ;;
    --output) output="$2"; shift ;;
  esac
  shift
done
mkdir -p "$output"
command=opendash
case "$tag" in pidash-v*|opendash-v0.1.[0-3]*|opendash-v0.1.40) command=pidash ;; esac
printf 'released %s %s\\n' "$tag" "$target" > "$output/$command"
chmod +x "$output/$command"
"""

CURL_STUB = """#!/usr/bin/env bash
set -euo pipefail
echo "curl $*" >> "$STUB_LOG"
out="" url=""
while (( $# )); do
  case "$1" in
    -o) out="$2"; shift ;;
    http*) url="$1" ;;
  esac
  shift
done
printf 'licence from %s\\n' "$url" > "$out"
"""

FAILING_CARGO_STUB = """#!/usr/bin/env bash
echo "cargo $*" >> "$STUB_LOG"
exit 1
"""


@unittest.skipIf(sys.platform == "win32", "stubs are POSIX shell scripts")
class PrepareAgentReleaseTests(unittest.TestCase):
    """The default: the bundled CLI is a published release, as in the official app."""

    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp(prefix="prepare-agent-release-"))
        self.addCleanup(shutil.rmtree, self.tmp, True)
        self.script = self.tmp / "desktop/scripts/prepare-agent.sh"
        self.script.parent.mkdir(parents=True)
        shutil.copy2(SCRIPT, self.script)
        write(self.tmp / "Cargo.toml", "[workspace]\n")
        write(self.tmp / "LICENSE.txt", "checkout licence\n")
        stubs = self.tmp / "stubs"
        write(stubs / "rustc", HOST_RUSTC_STUB, executable=True)
        write(stubs / "gh", GH_STUB, executable=True)
        write(stubs / "python3", PYTHON_STUB, executable=True)
        write(stubs / "curl", CURL_STUB, executable=True)
        write(stubs / "cargo", FAILING_CARGO_STUB, executable=True)
        self.log = self.tmp / "calls.log"
        self.bin = self.tmp / "desktop/src-tauri/bin"
        self.licences = self.tmp / "desktop/src-tauri/licenses"

    def prepare(self, check=True, **env):
        return subprocess.run(
            ["bash", str(self.script)],
            capture_output=True,
            text=True,
            env={
                "PATH": f"{self.tmp / 'stubs'}:/usr/bin:/bin:/usr/local/bin",
                "STUB_LOG": str(self.log),
                "TAURI_ENV_PLATFORM": "linux",
                **env,
            },
            check=check,
        )

    def calls(self, tool):
        if not self.log.exists():
            return []
        return [l for l in self.log.read_text().splitlines() if l.startswith(f"{tool} ")]

    def test_default_bundles_the_newest_opendash_release(self):
        self.prepare()

        self.assertEqual(len(self.calls("gh")), 1)
        self.assertIn("release list -R The-AI-Republic/pi-dash", self.calls("gh")[0])
        self.assertIn('startswith("opendash-v")', self.calls("gh")[0])
        [staging] = self.calls("python")
        self.assertIn("bundle_agents.py", staging)
        self.assertIn(f"--runner-tag {LATEST_TAG}", staging)
        self.assertIn("--target x86_64-unknown-linux-gnu", staging)
        self.assertEqual(
            (self.bin / "opendash").read_text().strip(),
            f"released {LATEST_TAG} x86_64-unknown-linux-gnu",
        )
        self.assertEqual(
            (self.licences / "pidash-LICENSE.txt").read_text().strip(),
            f"licence from https://raw.githubusercontent.com/The-AI-Republic/pi-dash/{LATEST_TAG}/LICENSE.txt",
        )
        self.assertEqual(self.calls("cargo"), [], "a release bundle must not build the runner")

    def test_a_pinned_release_is_bundled_without_looking_up_the_latest(self):
        self.prepare(PIDASH_BUNDLE_VERSION="opendash-v0.1.39")

        self.assertEqual(self.calls("gh"), [])
        self.assertIn("--runner-tag opendash-v0.1.39", self.calls("python")[0])

    def test_bundle_version_seam_prefers_opendash_with_legacy_fallback(self):
        # 1. Only new name present.
        self.prepare(OPENDASH_BUNDLE_VERSION="opendash-v0.1.40")
        self.assertEqual(self.calls("gh"), [])
        self.assertIn("--runner-tag opendash-v0.1.40", self.calls("python")[0])

        # 2. Both present: new wins.
        self.prepare(
            OPENDASH_BUNDLE_VERSION="opendash-v0.1.41",
            PIDASH_BUNDLE_VERSION="opendash-v0.1.39",
        )
        self.assertEqual(self.calls("gh"), [])
        self.assertIn("--runner-tag opendash-v0.1.41", self.calls("python")[-1])

    def test_offline_keeps_the_release_already_staged(self):
        self.prepare()
        write(self.tmp / "stubs/gh", "#!/usr/bin/env bash\necho \"gh $*\" >> \"$STUB_LOG\"\nexit 1\n", executable=True)
        result = self.prepare()

        self.assertIn("keeping the staged", result.stderr)
        self.assertEqual(len(self.calls("python")), 1, "nothing is fetched again")

    def test_offline_with_nothing_staged_says_how_to_name_a_release(self):
        write(self.tmp / "stubs/gh", "#!/usr/bin/env bash\nexit 1\n", executable=True)
        result = self.prepare(check=False)

        self.assertNotEqual(result.returncode, 0)
        self.assertIn("PIDASH_BUNDLE_VERSION", result.stderr)

    def test_macos_bundles_the_universal_binary_the_release_ships(self):
        self.prepare(STUB_HOST="aarch64-apple-darwin")

        self.assertIn("--target universal-apple-darwin", self.calls("python")[0])

    def test_the_same_release_is_not_downloaded_twice(self):
        self.prepare()
        self.prepare()

        self.assertEqual(len(self.calls("python")), 1)
        self.assertEqual(len(self.calls("curl")), 1)

    def test_another_release_replaces_the_staged_one(self):
        self.prepare()
        self.prepare(PIDASH_BUNDLE_VERSION="opendash-v0.1.39")

        self.assertEqual(len(self.calls("python")), 2)
        # An older release carries pidash; the opendash staged before is gone.
        self.assertEqual({p.name for p in self.bin.iterdir()}, {"pidash"})
        self.assertIn("opendash-v0.1.39", (self.bin / "pidash").read_text())

    def test_nothing_sealed_into_the_app_records_the_cache(self):
        # tauri.conf.json seals every file of bin/ and licenses/ into the app.
        self.prepare()

        self.assertEqual({p.name for p in self.bin.iterdir()}, {"opendash"})
        self.assertEqual({p.name for p in self.licences.iterdir()}, {"pidash-LICENSE.txt"})

    def test_a_host_without_a_release_build_is_told_to_build_from_source(self):
        result = self.prepare(check=False, STUB_HOST="aarch64-unknown-linux-gnu")

        self.assertNotEqual(result.returncode, 0)
        self.assertIn("PIDASH_BUNDLE_FROM_SOURCE=1", result.stderr)
        self.assertEqual(self.calls("python"), [])

    def test_a_runner_profile_alone_does_not_switch_to_a_source_build(self):
        result = self.prepare(PIDASH_RUNNER_PROFILE="release")

        self.assertEqual(self.calls("cargo"), [])
        self.assertIn("PIDASH_RUNNER_PROFILE applies only", result.stderr)


if __name__ == "__main__":
    unittest.main()

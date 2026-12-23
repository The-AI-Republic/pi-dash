#!/usr/bin/env bash
# Copyright (c) 2023-present AI Republic, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.
#
# Stage the CLI the desktop app bundles into `src-tauri/bin/`, with its
# licence: `opendash` from an `opendash-v` release (rename design rev 5), or
# `pidash` from an older release. One command only.
#
# By default this is the same CLI the official desktop release bundles: a
# published runner release, downloaded and checked against its signed
# manifest by bundle_agents.py, exactly as release-desktop.yml does. A local
# build is then tested with the CLI users get, not with whatever this
# checkout's runner happens to be.
#
#   PIDASH_BUNDLE_VERSION=opendash-vX.Y.Z   bundle that release (as the
#                                           release workflow's variable does);
#                                           default: the newest opendash-v
#                                           release
#   PIDASH_BUNDLE_FROM_SOURCE=1             build this checkout's runner instead,
#                                           to test unreleased runner changes.
#                                           The bundle then differs from any
#                                           release; the script says so.
#   PIDASH_RUNNER_PROFILE                   cargo profile for that source build
set -euo pipefail
desktop_dir="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
oss_dir="$(cd -- "$desktop_dir/.." && pwd)"
# The built-in engine is owned by the CLI release (`engine/<version>/`
# installed by `opendash engine install`); the desktop bundle carries only the
# CLI. There is no engine download, marker, or licence staging here.

repository="The-AI-Republic/pi-dash"
host="$(rustc -vV | sed -n 's/^host: //p')"
suffix=""
case "$host" in
  *-unknown-linux-gnu|*-apple-darwin) ;;
  *-pc-windows-msvc) suffix=".exe" ;;
  *) echo "Unsupported desktop build target: $host" >&2; exit 1 ;;
esac
bin_dir="$desktop_dir/src-tauri/bin"
license_dir="$desktop_dir/src-tauri/licenses"
# Records what bin/ holds, so a rebuild against the same release skips the
# download. Absent after a source build: the next released stage refetches.
# Kept outside bin/ and licenses/, whose every file is sealed into the app.
marker="$desktop_dir/src-tauri/target/.bundled-release"
mkdir -p "$bin_dir" "$license_dir" "$(dirname "$marker")"
# The app installs whichever command bin/ holds, preferring opendash: a stale
# copy of the other one must never ride along.
clear_staged() { rm -f "$bin_dir/opendash$suffix" "$bin_dir/pidash$suffix"; }

if [[ "${PIDASH_BUNDLE_FROM_SOURCE:-}" == 1 ]]; then
  # dev-prep.sh runs this for both beforeDevCommand and beforeBuildCommand, and
  # whatever lands in src-tauri/bin/ is sealed into the bundle as the daemon the
  # app spawns, so the default profile follows the build being served. The
  # Tauri CLI always exports TAURI_ENV_PLATFORM to its hooks, and
  # TAURI_ENV_DEBUG=true only for `tauri dev` / `tauri build --debug` (2.10
  # leaves it unset for a release build rather than setting it to false). Run
  # by hand, default to dev.
  default_profile=dev
  if [[ -n "${TAURI_ENV_PLATFORM:-}" && "${TAURI_ENV_DEBUG:-}" != true ]]; then
    default_profile=release
  fi
  runner_profile="${PIDASH_RUNNER_PROFILE:-$default_profile}"
  if [[ "$default_profile" == release && "$runner_profile" == dev ]]; then
    echo "[prepare-agent] WARNING: PIDASH_RUNNER_PROFILE=dev in a release build — the bundle will ship an unoptimized debug runner." >&2
  fi
  echo "[prepare-agent] NOTICE: PIDASH_BUNDLE_FROM_SOURCE=1 — bundling this checkout's runner, not a release. This app's CLI is not the one users get." >&2
  echo "[prepare-agent] Building the bundled runner with cargo profile: $runner_profile"
  cargo build --manifest-path "$oss_dir/Cargo.toml" --profile "$runner_profile" --bin opendash
  output_profile="$runner_profile"
  if [[ "$runner_profile" == dev ]]; then output_profile=debug; fi
  rm -f "$marker"
  clear_staged
  cp "$oss_dir/target/$output_profile/opendash$suffix" "$bin_dir/opendash$suffix"
  cp "$oss_dir/LICENSE.txt" "$license_dir/pidash-LICENSE.txt"
  exit 0
fi

if [[ -n "${PIDASH_RUNNER_PROFILE:-}" ]]; then
  echo "[prepare-agent] WARNING: PIDASH_RUNNER_PROFILE applies only with PIDASH_BUNDLE_FROM_SOURCE=1; bundling a release." >&2
fi

# The release workflow's targets: one universal macOS binary, x64 Windows and
# x64 Linux. A host outside them has no release to bundle.
case "$host" in
  *-apple-darwin) target=universal-apple-darwin ;;
  x86_64-unknown-linux-gnu|x86_64-pc-windows-msvc) target="$host" ;;
  *)
    echo "[prepare-agent] ERROR: runner releases have no build for $host." >&2
    echo "[prepare-agent] Set PIDASH_BUNDLE_FROM_SOURCE=1 to bundle this checkout's runner." >&2
    exit 1
    ;;
esac

tag="${PIDASH_BUNDLE_VERSION:-}"
if [[ -z "$tag" ]]; then
  # GitHub's "Latest" release is a pidash-v one (installed runners update
  # from it), so ask for the newest published opendash-v release instead.
  if command -v gh >/dev/null 2>&1; then
    tag="$(gh release list -R "$repository" --limit 100 --exclude-drafts --exclude-pre-releases \
      --json tagName -q '[.[] | select(.tagName | startswith("opendash-v"))][0].tagName // ""')" || tag=""
  fi
  # Offline, with gh signed out or missing: keep the release already staged.
  staged="$(cut -d' ' -f1 "$marker" 2>/dev/null || true)"
  if [[ -z "$tag" && -n "$staged" ]]; then
    echo "[prepare-agent] WARNING: could not ask GitHub for the newest opendash-v release; keeping the staged $staged." >&2
    tag="$staged"
  fi
fi
if [[ -z "$tag" ]]; then
  echo "[prepare-agent] ERROR: could not find a runner release to bundle." >&2
  echo "[prepare-agent] Finding the newest opendash-v release needs the GitHub CLI (gh), signed in;" >&2
  echo "[prepare-agent] or name one with PIDASH_BUNDLE_VERSION=opendash-vX.Y.Z." >&2
  exit 1
fi

if [[ -f "$marker" && "$(cat "$marker")" == "$tag $target" \
  && ( -x "$bin_dir/opendash$suffix" || -x "$bin_dir/pidash$suffix" ) \
  && -f "$license_dir/pidash-LICENSE.txt" ]]; then
  echo "[prepare-agent] Bundled CLI: runner release $tag ($target), already staged"
  exit 0
fi

cosign="${COSIGN:-cosign}"
if ! command -v "$cosign" >/dev/null 2>&1; then
  echo "[prepare-agent] ERROR: verifying the runner release needs cosign (macOS: brew install cosign)." >&2
  echo "[prepare-agent] Or set PIDASH_BUNDLE_FROM_SOURCE=1 to bundle this checkout's runner." >&2
  exit 1
fi
python="python3"
command -v python3 >/dev/null 2>&1 || python="python"

echo "[prepare-agent] Bundled CLI: runner release $tag ($target)"
rm -f "$marker"
clear_staged
# Verifies the release's signed manifest and stages its command from exactly
# the checked bytes; any failure stages nothing.
"$python" "$desktop_dir/scripts/bundle_agents.py" \
  --target "$target" --runner-tag "$tag" --output "$bin_dir" --cosign "$cosign"
# The licence from the same release, as release-desktop.yml fetches it.
curl -fsSL "https://raw.githubusercontent.com/$repository/$tag/LICENSE.txt" \
  -o "$license_dir/pidash-LICENSE.txt"
printf '%s %s\n' "$tag" "$target" > "$marker"

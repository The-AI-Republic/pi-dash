#!/usr/bin/env bash
# Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.
#
# Stage the CLI the desktop app bundles (`pidash` only): by default, download
# the released `pidash-v*` binary for the target platform (no cargo build of
# the CLI). A dirty or unreleased checkout can never reach users through the
# desktop app.
#
# The release to bundle is pinned, like the release builds: PIDASH_BUNDLE_VERSION
# names the exact `pidash-vX.Y.Z` tag (what the release workflows pass to
# bundle_agents.py --runner-tag). When it is unset, the checkout's own runner
# version (runner/Cargo.toml) is used, so a local build tracks the release the
# checkout would produce. When that release does not exist yet, the download
# fails loudly: set PIDASH_BUNDLE_VERSION to a released tag, or opt in below.
#
# Building the CLI from source is only available as an explicit opt-in for
# CLI development: PIDASH_BUNDLE_CLI_FROM_SOURCE=1 (with a loud warning).
#
# The built-in engine is owned by the CLI release (`engine/<version>/`
# installed by `pidash engine install`); the desktop bundle carries only the
# CLI. There is no engine download, marker, or licence staging here.
set -euo pipefail
desktop_dir="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
oss_dir="$(cd -- "$desktop_dir/.." && pwd)"
bin_dir="$desktop_dir/src-tauri/bin"
license_dir="$desktop_dir/src-tauri/licenses"
mkdir -p "$bin_dir" "$license_dir"

# Target platform: TAURI_ENV_TARGET_TRIPLE when set (what `tauri build
# --target <triple>` exports), otherwise the host triple. A cross-target
# build must bundle the *target* binary, not the host's. macOS always ships
# universal (lipo of the arm64 + x86_64 slices).
tauri_triple="${TAURI_ENV_TARGET_TRIPLE:-}"
if [[ -n "$tauri_triple" ]]; then
  target="$tauri_triple"
else
  target="$(rustc -vV | sed -n 's/^host: //p')"
fi
case "$target" in
  aarch64-apple-darwin|x86_64-apple-darwin) target="universal-apple-darwin" ;;
esac
case "$target" in
  universal-apple-darwin|x86_64-unknown-linux-gnu|x86_64-pc-windows-msvc) ;;
  *)
    echo "[prepare-agent] ERROR: unsupported desktop build target: $target" >&2
    echo "[prepare-agent] bundle_agents.py only ships universal-apple-darwin, x86_64-unknown-linux-gnu and x86_64-pc-windows-msvc." >&2
    exit 1
    ;;
esac

runner_cargo_toml="$oss_dir/runner/Cargo.toml"
checkout_version() {
  awk '/^[[:space:]]*\[package\]/{pkg=1; next} /^[[:space:]]*\[/{pkg=0} pkg && /^[[:space:]]*version[[:space:]]*=/ {print; exit}' "$runner_cargo_toml" \
    | sed -E 's/^[^"]*"([^"]+)".*/\1/'
}

from_source="${PIDASH_BUNDLE_CLI_FROM_SOURCE:-0}"
if [[ "$from_source" == "1" ]]; then
  echo "[prepare-agent] WARNING: PIDASH_BUNDLE_CLI_FROM_SOURCE=1 — building the bundled CLI from this checkout with cargo instead of downloading the pinned pidash-v* release. Do not ship this build." >&2
  # dev-prep.sh runs this for both beforeDevCommand and beforeBuildCommand, and
  # whatever lands in src-tauri/bin/ is sealed into the bundle as the daemon the
  # app spawns, so the default profile follows the build being served. The Tauri
  # CLI always exports TAURI_ENV_PLATFORM to its hooks, and TAURI_ENV_DEBUG=true
  # only for `tauri dev` / `tauri build --debug` (2.10 leaves it unset for a
  # release build rather than setting it to false). Run by hand, default to dev.
  default_profile=dev
  if [[ -n "${TAURI_ENV_PLATFORM:-}" && "${TAURI_ENV_DEBUG:-}" != true ]]; then
    default_profile=release
  fi
  runner_profile="${PIDASH_RUNNER_PROFILE:-$default_profile}"
  if [[ "$default_profile" == release && "$runner_profile" == dev ]]; then
    echo "[prepare-agent] WARNING: PIDASH_RUNNER_PROFILE=dev in a release build — the bundle will ship an unoptimized debug runner." >&2
  fi
  echo "[prepare-agent] Building the bundled runner with cargo profile: $runner_profile (target $target)"
  output_profile="$runner_profile"
  if [[ "$runner_profile" == dev ]]; then output_profile=debug; fi
  target_dir="${CARGO_TARGET_DIR:-$oss_dir/target}"
  suffix=""
  case "$target" in
    *-pc-windows-msvc) suffix=".exe" ;;
  esac

  build_one() {
    local arch="$1"
    local sfx=""
    case "$arch" in *-pc-windows-msvc) sfx=".exe" ;; esac
    cargo build --manifest-path "$oss_dir/Cargo.toml" --profile "$runner_profile" --bin pidash --target "$arch"
    local src="$target_dir/$arch/$output_profile/pidash$sfx"
    if [[ ! -f "$src" ]]; then
      echo "[prepare-agent] ERROR: built pidash not found at $src (CARGO_TARGET_DIR=$target_dir, target=$arch)" >&2
      exit 1
    fi
    printf '%s' "$src"
  }

  if [[ "$target" == "universal-apple-darwin" ]]; then
    arm_src="$(build_one aarch64-apple-darwin)"
    x86_src="$(build_one x86_64-apple-darwin)"
    lipo -create "$arm_src" "$x86_src" -output "$bin_dir/pidash"
    lipo "$bin_dir/pidash" -verify_arch arm64 x86_64
    chmod 755 "$bin_dir/pidash"
  else
    src="$(build_one "$target")"
    cp "$src" "$bin_dir/pidash$suffix"
  fi

  cp "$oss_dir/LICENSE.txt" "$license_dir/pidash-LICENSE.txt"
  # Record the bundled version (the checkout's runner version) so the app can
  # compare at runtime without running the binary.
  version="$(checkout_version || true)"
  if [[ -z "${version:-}" ]]; then
    echo "[prepare-agent] ERROR: cannot read the runner version from $runner_cargo_toml" >&2
    exit 1
  fi
  printf '%s\n' "$version" > "$bin_dir/pidash.version"
  echo "[prepare-agent] From-source CLI version $version -> $bin_dir/pidash.version"
  exit 0
fi

# Default: download the pinned released CLI for the target platform.
bundle_py="$desktop_dir/scripts/bundle_agents.py"
if [[ ! -f "$bundle_py" ]]; then
  echo "[prepare-agent] ERROR: bundle_agents.py not found at $bundle_py" >&2
  exit 1
fi
runner_tag="${PIDASH_BUNDLE_VERSION:-}"
if [[ -z "$runner_tag" ]]; then
  version="$(checkout_version || true)"
  if [[ -z "${version:-}" ]]; then
    echo "[prepare-agent] ERROR: PIDASH_BUNDLE_VERSION is unset and the runner version cannot be read from $runner_cargo_toml." >&2
    echo "[prepare-agent] Set PIDASH_BUNDLE_VERSION to a released pidash-vX.Y.Z tag." >&2
    exit 1
  fi
  runner_tag="pidash-v$version"
  echo "[prepare-agent] PIDASH_BUNDLE_VERSION is unset; using the checkout's runner version: $runner_tag"
else
  echo "[prepare-agent] Using PIDASH_BUNDLE_VERSION=$runner_tag"
fi
echo "[prepare-agent] Downloading released CLI $runner_tag for target $target (no cargo build)"
python3 "$bundle_py" --target "$target" --runner-tag "$runner_tag" --output "$bin_dir"
cp "$oss_dir/LICENSE.txt" "$license_dir/pidash-LICENSE.txt"

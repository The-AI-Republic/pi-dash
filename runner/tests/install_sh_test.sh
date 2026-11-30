#!/usr/bin/env bash
# Regression tests for runner/install.sh and the release pinning of both
# install wrappers.
#
# install.sh is run the way users run it, against a fake cargo-dist
# installer (via the PIDASH_INSTALLER_URL seam) that drops a fake `pidash`
# which prints its arguments. Nothing is downloaded or installed for real.
# A terminal is provided with util-linux `script`; a headless run uses
# `setsid` so there is no controlling terminal.
#
# Usage: bash runner/tests/install_sh_test.sh [path/to/install.sh]
set -u

here="$(cd "$(dirname "$0")" && pwd)"
runner_dir="$(cd "$here/.." && pwd)"
install_sh="${1:-$runner_dir/install.sh}"
install_ps1="$runner_dir/install.ps1"
pin="$runner_dir/scripts/pin_install_wrappers.sh"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

passed=0
failed=0
ok() { passed=$((passed + 1)); echo "  ok   $1"; }
fail() { failed=$((failed + 1)); echo "  FAIL $1"; printf '%s\n' "$2" | sed 's/^/       /'; }
check() { if eval "$2"; then ok "$1"; else fail "$1" "$3"; fi; }

# The hosted origin the binary falls back to, read from the source so this
# test never has to spell it.
hosted="$(sed -n 's/^pub const DEFAULT_CLOUD_URL: &str = "\(.*\)";$/\1/p' "$runner_dir/src/lib.rs")"
[ -n "$hosted" ] || { echo "could not read DEFAULT_CLOUD_URL from src/lib.rs"; exit 1; }
hosted_host="${hosted#https://}"

cat >"$work/fake-installer.sh" <<'FAKE'
mkdir -p "$HOME/.local/bin"
cat >"$HOME/.local/bin/pidash" <<'BIN'
#!/bin/sh
echo "fake-pidash: $*"
BIN
chmod +x "$HOME/.local/bin/pidash"
echo "fake-installer: installed"
FAKE

# run_install <tty|headless> [VAR=value...]: run install.sh in a fresh HOME
# with only the given variables added; prints its output.
run_install() {
  mode="$1"
  shift
  home="$(mktemp -d "$work/home.XXXX")"
  set -- env -i PATH="/usr/bin:/bin" HOME="$home" \
    PIDASH_INSTALLER_URL="$work/fake-installer.sh" "$@" sh "$install_sh"
  if [ "$mode" = tty ]; then
    cmd=""
    for a in "$@"; do cmd="$cmd '$(printf '%s' "$a" | sed "s/'/'\\\\''/g")'"; done
    script -qec "$cmd" /dev/null </dev/null 2>&1 | tr -d '\r'
  else
    setsid -w "$@" </dev/null 2>&1
  fi
}

echo "== install.sh"

out="$(run_install tty PIDASH_URL=https://pd.example.test)"
check "self-host URL is passed to login" \
  'printf "%s\n" "$out" | grep -qx "fake-pidash: auth login --url https://pd.example.test"' "$out"
check "self-host install still installs the engine" \
  'printf "%s\n" "$out" | grep -qx "fake-pidash: engine install"' "$out"

out="$(run_install tty)"
check "without PIDASH_URL the wrapper names no server" \
  'printf "%s\n" "$out" | grep -qx "fake-pidash: auth login"' "$out"
check "the wrapper never passes --force" '! printf "%s\n" "$out" | grep -q -- "--force"' "$out"

out="$(run_install headless PIDASH_URL=https://pd.example.test)"
check "headless self-host run skips login" \
  'printf "%s\n" "$out" | grep -q "skipping auto-auth" && ! printf "%s\n" "$out" | grep -q "fake-pidash: auth"' "$out"
check "headless hint names the self-host URL" \
  'printf "%s\n" "$out" | grep -qF -- "--url https://pd.example.test"' "$out"

echo "== wrappers never select the hosted origin"
for w in "$install_sh" "$install_ps1"; do
  check "$(basename "$w") does not name the hosted origin" \
    '! grep -qiF "$hosted_host" "$w"' "$(grep -niF "$hosted_host" "$w")"
  # Comments may explain the rule; no command line may break it.
  check "$(basename "$w") never adds --force" '! grep -v "^[[:space:]]*#" "$w" | grep -q -- "--force"' \
    "$(grep -n -- --force "$w")"
done

echo "== release pinning"
mkdir -p "$work/pinned"
cp "$install_sh" "$work/pinned/install.sh"
cp "$install_ps1" "$work/pinned/install.ps1"
pinned_sh="$work/pinned/install.sh"
pinned_ps1="$work/pinned/install.ps1"
pin_out="$(sh "$pin" pidash-v9.8.7 "$pinned_sh" "$pinned_ps1" 2>&1)"
check "pinning succeeds" '[ $? -eq 0 ]' "$pin_out"
check "no 'latest' address is left" '! grep -q "releases/latest" "$pinned_sh" "$pinned_ps1"' \
  "$(grep -n "releases/latest" "$pinned_sh" "$pinned_ps1")"
check "install.sh fetches the release's own installer" \
  'grep -qF "/releases/download/pidash-v9.8.7/pidash-installer.sh" "$pinned_sh"' ""
check "install.sh's PowerShell hint names the same release" \
  'grep -qF "/releases/download/pidash-v9.8.7/install.ps1" "$pinned_sh"' ""
check "install.ps1 fetches the release's own installer" \
  'grep -qF "/releases/download/pidash-v9.8.7/pidash-installer.ps1" "$pinned_ps1"' ""
check "install.ps1's MSI fallback names the same release" \
  'grep -qF "/releases/download/pidash-v9.8.7/pidash-x86_64-pc-windows-msvc.msi" "$pinned_ps1"' ""
check "a pinned wrapper is still valid sh" 'sh -n "$pinned_sh"' "$(sh -n "$pinned_sh" 2>&1)"
for bad in latest v1.2.3 "pidash-v1.2.3|x" "pidash-v1.2"; do
  cp "$install_sh" "$work/bad.sh"
  sh "$pin" "$bad" "$work/bad.sh" >/dev/null 2>&1
  status=$?
  check "tag '$bad' is refused" '[ $status -ne 0 ] && cmp -s "$install_sh" "$work/bad.sh"' "exit $status"
done
printf 'x https://github.com/o/r/releases/latest/foo\n' >"$work/stray.sh"
sh "$pin" pidash-v1.2.3 "$work/stray.sh" >/dev/null 2>&1
check "a 'latest' address pinning can't rewrite fails the pin" '[ $? -ne 0 ]' ""

echo ""
if [ "$failed" -gt 0 ]; then
  echo "$failed failed, $passed passed"
  exit 1
fi
echo "all $passed checks passed"

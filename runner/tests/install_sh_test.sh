#!/usr/bin/env sh
# Regression tests for runner/install.sh.
#
# install.sh must install only bytes it has verified: the release tag and
# the digests of the archives and of cargo-dist's installer are stamped into
# it at release time (runner/scripts/pin_install_wrappers.py), the new
# pidash checks the release's Sigstore-signed manifest and its Open Dash Agent
# payload (`pidash engine install --from`), and only then does cargo-dist's
# installer install those same local bytes. Any failure must leave the
# installed pidash as it was.
#
# Each case runs the wrapper against a fake release on disk (through the
# PIDASH_RELEASE_DOWNLOAD_URL seam), a fake pidash inside the archives and a
# fake cargo-dist installer, with HOME pointed at a temp directory. Nothing
# is downloaded or installed for real.
#
# With CARGO_DIST_INSTALLER pointing at the installer cargo-dist really
# generates for this repo (`cargo dist build --artifacts=lies` writes it to
# target/distrib/pidash-installer.sh), two more cases run the wrapper with
# that installer in place of the fake one: it must fetch the verified local
# copy through INSTALLER_DOWNLOAD_URL=file://, install pidash where the
# wrapper looks for it and write its install receipt. CI sets it.
#
# Usage: [CARGO_DIST_INSTALLER=<path>] sh runner/tests/install_sh_test.sh
# Needs: python3, tar with xz support, curl, sha256sum or shasum.
set -eu

HERE="$(cd "$(dirname "$0")" && pwd)"
RUNNER="$(cd "$HERE/.." && pwd)"
# Every release is published under both tags; the cases run the Open Dash
# one, and case_legacy_tag_release the legacy one.
TAG="opendash-v0.1.40"
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT

failures=0
pass() { echo "ok   - $1"; }
fail() {
  echo "FAIL - $1"
  [ -f "$WORK/out" ] && sed 's/^/       | /' "$WORK/out"
  failures=$((failures + 1))
}

# ------------------------------------------------------------------ fixtures

write_fake_pidash() {
  # $1: path, $2: label printed by --version
  cat >"$1" <<EOF
#!/bin/sh
echo "\$0 \$*" >>"\$FAKE_LOG"
case "\${1:-}" in
  engine) exit "\${FAKE_ENGINE_EXIT:-0}" ;;
  --version) echo "pidash $2" ;;
  auth) echo "fake auth \$*" ;;
esac
EOF
  chmod 0755 "$1"
}

# A release on disk: every archive the wrapper may pick, cargo-dist's
# installer (a fake that installs the one archive it is pointed at), the
# signed manifest and its bundle (contents are the new pidash's business;
# the wrapper only has to fetch them), and the stamped wrapper.
#
# $1 (optional): a real cargo-dist installer to publish instead of the fake.
# FAKE_GLIBC_FLOOR (optional, "major minor"): the glibc floor the fake
# installer declares for the gnu archives, the way cargo-dist writes it.
make_release() {
  real_installer="${1:-}"
  rel="$WORK/releases/$TAG"
  rm -rf "$WORK/releases"
  mkdir -p "$rel"
  for target in aarch64-apple-darwin aarch64-unknown-linux-gnu \
    aarch64-unknown-linux-musl x86_64-apple-darwin \
    x86_64-unknown-linux-gnu x86_64-unknown-linux-musl; do
    src="$WORK/src/pidash-$target"
    rm -rf "$WORK/src"
    mkdir -p "$src/engine/0.153.4"
    write_fake_pidash "$src/pidash" NEW
    # The runner package has two binaries (rename design §5 "P2, rev 5"):
    # cargo-dist's real installer moves both out of the archive.
    write_fake_pidash "$src/opendash" NEW
    echo engine >"$src/engine/0.153.4/pidash-agent-engine"
    tar -cJf "$rel/pidash-$target.tar.xz" -C "$WORK/src" "pidash-$target"
  done
  rm -rf "$WORK/src"
  echo "not used on this host" >"$rel/pidash-x86_64-pc-windows-msvc.zip"
  echo "not used on this host" >"$rel/pidash-installer.ps1"
  cat >"$rel/pidash-installer.sh" <<'EOF'
#!/bin/sh
set -eu
echo "INSTALLER_DOWNLOAD_URL=$INSTALLER_DOWNLOAD_URL" >>"$FAKE_INSTALLER_LOG"
[ -z "${FAKE_INSTALLER_EXIT:-}" ] || exit "$FAKE_INSTALLER_EXIT"
dir="${INSTALLER_DOWNLOAD_URL#file://}"
set -- "$dir"/pidash-*.tar.xz
if [ "$#" -ne 1 ] || [ ! -f "$1" ]; then
  echo "fake installer: expected exactly one archive in $dir" >&2
  exit 1
fi
echo "ARCHIVE=$(basename "$1")" >>"$FAKE_INSTALLER_LOG"
tmp="$(mktemp -d)"
tar -xJf "$1" -C "$tmp"
echo "PIDASH_INSTALL_DIR=${PIDASH_INSTALL_DIR:-}" >>"$FAKE_INSTALLER_LOG"
echo "CARGO_DIST_FORCE_INSTALL_DIR=${CARGO_DIST_FORCE_INSTALL_DIR:-}" >>"$FAKE_INSTALLER_LOG"
# Only the generic override: the wrapper must pass the directory explicitly
# rather than rely on cargo-dist reading PIDASH_INSTALL_DIR from the user.
dest="${CARGO_DIST_FORCE_INSTALL_DIR:-$HOME/.local/bin}"
mkdir -p "$dest"
cp "$tmp"/*/pidash "$dest/.pidash.tmp"
mv "$dest/.pidash.tmp" "$dest/pidash"
rm -rf "$tmp"
EOF
  # The glibc floors, in the shape cargo-dist's installer carries them
  # (pin_install_wrappers.py reads them from there).
  set -- ${FAKE_GLIBC_FLOOR:-2 17}
  for target in aarch64-unknown-linux-gnu x86_64-unknown-linux-gnu; do
    printf '#        _archive="pidash-%s.tar.xz"\n#        if ! check_glibc "%s" "%s"; then\n' \
      "$target" "$1" "$2" >>"$rel/pidash-installer.sh"
  done
  if [ -n "$real_installer" ]; then
    cp "$real_installer" "$rel/pidash-installer.sh"
  fi
  echo '{"schema":1}' >"$rel/release-manifest.json"
  echo '{}' >"$rel/release-manifest.json.sigstore.json"
  python3 -I "$RUNNER/scripts/pin_install_wrappers.py" --tag "$TAG" \
    --assets "$rel" "$RUNNER/install.sh" >/dev/null
}

# A home with an older pidash already installed.
make_home() {
  rm -rf "$WORK/home" "$WORK/log" "$WORK/installer.log"
  mkdir -p "$WORK/home/.local/bin"
  write_fake_pidash "$WORK/home/.local/bin/pidash" OLD
  : >"$WORK/log"
}

# Run a wrapper the way `curl … | sh` does, without a terminal.
run_wrapper() {
  # $1: wrapper path; extra env comes from the caller.
  detach=""
  command -v setsid >/dev/null 2>&1 && detach="setsid"
  set +e
  HOME="$WORK/home" \
    PIDASH_RELEASE_DOWNLOAD_URL="file://$WORK/releases" \
    FAKE_LOG="$WORK/log" FAKE_INSTALLER_LOG="$WORK/installer.log" \
    $detach sh "$1" </dev/null >"$WORK/out" 2>&1
  status=$?
  set -e
  return 0
}

installed_version() { FAKE_LOG=/dev/null "$WORK/home/.local/bin/pidash" --version; }

assert_untouched() {
  # $1: case name
  if [ "$(installed_version)" != "pidash OLD" ]; then
    fail "$1: the installed pidash was replaced"
    return 1
  fi
  if [ -f "$WORK/installer.log" ]; then
    fail "$1: cargo-dist's installer ran"
    return 1
  fi
  return 0
}

# --------------------------------------------------------------------- cases

case_good_release() {
  make_release
  make_home
  run_wrapper "$WORK/releases/$TAG/install.sh"
  name="a verified release installs from the verified local bytes"
  if [ "$status" -ne 0 ]; then fail "$name (exit $status)"; return; fi
  if [ "$(installed_version)" != "pidash NEW" ]; then fail "$name: pidash not installed"; return; fi
  engine_line="$(grep ' engine install ' "$WORK/log" || true)"
  case "$engine_line" in
    "$WORK/home/"*) fail "$name: the engine was installed by the old pidash: $engine_line"; return ;;
  esac
  case "$engine_line" in
    *" engine install --from "*" --install-dir $WORK/home/.local/bin") ;;
    *) fail "$name: unexpected engine install call: $engine_line"; return ;;
  esac
  if ! grep -q '^INSTALLER_DOWNLOAD_URL=file:///' "$WORK/installer.log"; then
    fail "$name: cargo-dist's installer was not pointed at the verified local copy"
    return
  fi
  if grep -q "releases/$TAG" "$WORK/installer.log"; then
    fail "$name: cargo-dist's installer was pointed at the release, not the verified copy"
    return
  fi
  pass "$name"
}

case_custom_install_dir() {
  make_release
  make_home
  dest="$WORK/custom/bin"
  PIDASH_INSTALL_DIR="$dest"
  export PIDASH_INSTALL_DIR
  run_wrapper "$WORK/releases/$TAG/install.sh"
  unset PIDASH_INSTALL_DIR
  name="PIDASH_INSTALL_DIR is passed to cargo-dist's installer explicitly"
  if [ "$status" -ne 0 ]; then fail "$name (exit $status)"; return; fi
  if [ "$(FAKE_LOG=/dev/null "$dest/pidash" --version 2>/dev/null)" != "pidash NEW" ]; then
    fail "$name: pidash not installed in $dest"
    return
  fi
  grep -qx "PIDASH_INSTALL_DIR=$dest" "$WORK/installer.log" &&
    grep -qx "CARGO_DIST_FORCE_INSTALL_DIR=$dest" "$WORK/installer.log" ||
    { fail "$name: the installer was not told to install into $dest"; return; }
  grep -q " engine install --from .* --install-dir $dest\$" "$WORK/log" ||
    { fail "$name: the agent was not installed for $dest"; return; }
  if [ "$(installed_version)" != "pidash OLD" ]; then
    fail "$name: the pidash in the default directory was replaced"
    return
  fi
  pass "$name"
}

case_mixed_archive() {
  make_release
  # Swap this host's archives for ones from another build after stamping:
  # what a mixed or tampered release looks like to the wrapper.
  for archive in "$WORK/releases/$TAG"/pidash-*.tar.xz; do
    printf 'other build' >"$archive"
  done
  make_home
  run_wrapper "$WORK/releases/$TAG/install.sh"
  name="an archive that is not the pinned one installs nothing"
  if [ "$status" -eq 0 ]; then fail "$name (exit 0)"; return; fi
  assert_untouched "$name" || return
  if [ -s "$WORK/log" ]; then fail "$name: a pidash from the archive ran"; return; fi
  grep -q 'does not match' "$WORK/out" || { fail "$name: no digest error"; return; }
  pass "$name"
}

case_tampered_installer() {
  make_release
  echo 'echo tampered' >>"$WORK/releases/$TAG/pidash-installer.sh"
  make_home
  run_wrapper "$WORK/releases/$TAG/install.sh"
  name="a cargo-dist installer that is not the pinned one installs nothing"
  if [ "$status" -eq 0 ]; then fail "$name (exit 0)"; return; fi
  assert_untouched "$name" || return
  if [ -s "$WORK/log" ]; then fail "$name: a pidash from the archive ran"; return; fi
  pass "$name"
}

case_unsigned_release() {
  make_release
  rm "$WORK/releases/$TAG/release-manifest.json.sigstore.json"
  make_home
  run_wrapper "$WORK/releases/$TAG/install.sh"
  name="a release without its signature installs nothing"
  if [ "$status" -eq 0 ]; then fail "$name (exit 0)"; return; fi
  assert_untouched "$name" || return
  if [ -s "$WORK/log" ]; then fail "$name: a pidash from the archive ran"; return; fi
  pass "$name"
}

case_signature_or_payload_fails() {
  make_release
  make_home
  FAKE_ENGINE_EXIT=3
  export FAKE_ENGINE_EXIT
  run_wrapper "$WORK/releases/$TAG/install.sh"
  unset FAKE_ENGINE_EXIT
  name="runner assets pass but the agent payload (or signature) fails: nothing is replaced"
  if [ "$status" -eq 0 ]; then fail "$name (exit 0)"; return; fi
  assert_untouched "$name" || return
  grep -q ' engine install --from ' "$WORK/log" || { fail "$name: the release was never verified"; return; }
  grep -q 'Nothing was installed' "$WORK/out" || { fail "$name: does not say nothing was installed"; return; }
  # The active install still works.
  if ! installed_version >/dev/null; then fail "$name: the old pidash no longer runs"; return; fi
  pass "$name"
}

# The gnu archive needs the glibc that cargo-dist's installer was generated
# for; the wrapper must pick the archive the installer would pick, or the
# installer finds nothing to install after the agent is in.
case_glibc_floor_follows_the_installer() {
  host_glibc="$(ldd --version 2>&1 | awk 'NR==1 { print $NF }' || true)"
  case "$(uname -s):$host_glibc" in
    Linux:[0-9]*.[0-9]*) ;;
    *) echo "skip - the glibc floor case (not a glibc Linux host)"; return ;;
  esac
  case "$(uname -m)" in
    x86_64 | amd64) cpu=x86_64 ;;
    aarch64 | arm64) cpu=aarch64 ;;
    *) echo "skip - the glibc floor case (CPU $(uname -m))"; return ;;
  esac
  name="the gnu or musl choice follows the floor in cargo-dist's installer"
  major="${host_glibc%%.*}"
  for floor in "$major 0:gnu" "$major 999:musl"; do
    FAKE_GLIBC_FLOOR="${floor%%:*}"
    make_release
    unset FAKE_GLIBC_FLOOR
    make_home
    run_wrapper "$WORK/releases/$TAG/install.sh"
    if [ "$status" -ne 0 ]; then fail "$name (floor ${floor%%:*}: exit $status)"; return; fi
    grep -qx "ARCHIVE=pidash-$cpu-unknown-linux-${floor#*:}.tar.xz" "$WORK/installer.log" ||
      { fail "$name: floor ${floor%%:*} did not install the ${floor#*:} build"; return; }
  done
  pass "$name"
}

# cargo-dist's installer failing comes after the new agent version is in, so
# the error must not claim nothing was installed.
case_installer_fails_after_the_agent() {
  make_release
  make_home
  FAKE_INSTALLER_EXIT=4
  export FAKE_INSTALLER_EXIT
  run_wrapper "$WORK/releases/$TAG/install.sh"
  unset FAKE_INSTALLER_EXIT
  name="a failing cargo-dist installer reports the added agent, and leaves pidash as it was"
  if [ "$status" -eq 0 ]; then fail "$name (exit 0)"; return; fi
  if [ "$(installed_version)" != "pidash OLD" ]; then fail "$name: the installed pidash was replaced"; return; fi
  if grep -q 'Nothing was installed' "$WORK/out"; then fail "$name: claims nothing was installed"; return; fi
  grep -q 'Open Dash Agent' "$WORK/out" || { fail "$name: does not mention the added agent"; return; }
  pass "$name"
}

case_unstamped_wrapper() {
  make_release
  make_home
  run_wrapper "$RUNNER/install.sh"
  name="the wrapper from the source tree (no release tag) refuses to run"
  if [ "$status" -eq 0 ]; then fail "$name (exit 0)"; return; fi
  assert_untouched "$name" || return
  if [ -s "$WORK/log" ]; then fail "$name: a pidash ran"; return; fi
  grep -q 'not from an Open Dash runner release' "$WORK/out" || { fail "$name: no clear error"; return; }
  pass "$name"
}

# The same release under its legacy tag (pidash-v<version>), with its own
# stamped wrapper, installs the same way.
case_legacy_tag_release() {
  saved_tag="$TAG"
  TAG="pidash-v0.1.40"
  make_release
  make_home
  run_wrapper "$WORK/releases/$TAG/install.sh"
  TAG="$saved_tag"
  name="the release's legacy-tag wrapper (pidash-v<version>) installs from its own tag"
  if [ "$status" -ne 0 ]; then fail "$name (exit $status)"; return; fi
  if [ "$(installed_version)" != "pidash NEW" ]; then fail "$name: the new pidash was not installed"; return; fi
  grep -q "Downloading pidash pidash-v0.1.40 " "$WORK/out" || { fail "$name: did not download from its tag"; return; }
  pass "$name"
}

# A wrapper stamped with a tag that is neither runner tag refuses to run.
case_foreign_tag() {
  make_release
  make_home
  sed "s/^RELEASE_TAG='$TAG'\$/RELEASE_TAG='v0.1.40'/" "$WORK/releases/$TAG/install.sh" >"$WORK/foreign.sh"
  grep -q "^RELEASE_TAG='v0.1.40'\$" "$WORK/foreign.sh" || { fail "foreign tag: could not restamp the wrapper"; return; }
  run_wrapper "$WORK/foreign.sh"
  name="a wrapper stamped with a platform tag refuses to run"
  if [ "$status" -eq 0 ]; then fail "$name (exit 0)"; return; fi
  assert_untouched "$name" || return
  grep -q 'not from an Open Dash runner release' "$WORK/out" || { fail "$name: no clear error"; return; }
  pass "$name"
}

# The installer cargo-dist really generates, not the fake: the wrapper's
# file:// hand-off must work with it, it must install where the wrapper
# looks (its default, or PIDASH_INSTALL_DIR), and it must write the install
# receipt `pidash update` needs.
case_real_cargo_dist_installer() {
  # $1: install dir override ("" for cargo-dist's default)
  make_release "$CARGO_DIST_INSTALLER"
  make_home
  if [ -n "$1" ]; then
    name="the real cargo-dist installer installs the verified copy into PIDASH_INSTALL_DIR"
    PIDASH_INSTALL_DIR="$1"
    export PIDASH_INSTALL_DIR
    dest="$1"
  else
    name="the real cargo-dist installer installs the verified copy"
    dest="$WORK/home/.local/bin"
  fi
  run_wrapper "$WORK/releases/$TAG/install.sh"
  unset PIDASH_INSTALL_DIR
  if [ "$status" -ne 0 ]; then fail "$name (exit $status)"; return; fi
  if [ "$(FAKE_LOG=/dev/null "$dest/pidash" --version 2>/dev/null)" != "pidash NEW" ]; then
    fail "$name: pidash not installed in $dest"
    return
  fi
  receipt="$WORK/home/.config/pidash/pidash-receipt.json"
  if [ ! -f "$receipt" ]; then fail "$name: no install receipt"; return; fi
  grep -q "\"install_prefix\":\"$dest\"" "$receipt" ||
    { fail "$name: the receipt does not name $dest"; return; }
  grep -q " engine install --from .* --install-dir $dest\$" "$WORK/log" ||
    { fail "$name: the agent was not installed for $dest"; return; }
  # Headless here, so the wrapper ends at its no-terminal auth hint.
  grep -q 'skipping auto-auth' "$WORK/out" || { fail "$name: the wrapper did not finish"; return; }
  pass "$name"
}

# The same wrapper with a terminal (util-linux `script`), so it reaches
# `pidash auth login`. Extra env (PIDASH_URL) comes from the caller.
run_wrapper_tty() {
  # $1: wrapper path
  set +e
  HOME="$WORK/home" \
    PIDASH_RELEASE_DOWNLOAD_URL="file://$WORK/releases" \
    FAKE_LOG="$WORK/log" FAKE_INSTALLER_LOG="$WORK/installer.log" \
    script -qec "sh '$1'" /dev/null </dev/null >"$WORK/out.raw" 2>&1
  status=$?
  set -e
  tr -d '\r' <"$WORK/out.raw" >"$WORK/out"
  return 0
}

# The new pidash's `auth login` call, as the fake logged it.
login_call() { grep ' auth login' "$WORK/log" | sed 's|^[^ ]* ||' || true; }

case_self_host_url_reaches_login() {
  name="PIDASH_URL reaches \`pidash auth login --url\` unchanged"
  # BSD/macOS `script` takes different options; only util-linux's fits.
  if ! script -V 2>/dev/null | grep -q util-linux; then
    echo "skip - $name (util-linux script not installed)"
    return
  fi
  make_release
  make_home
  PIDASH_URL="https://pd.example.test" run_wrapper_tty "$WORK/releases/$TAG/install.sh"
  if [ "$status" -ne 0 ]; then fail "$name (exit $status)"; return; fi
  call="$(login_call)"
  if [ "$call" != "auth login --url https://pd.example.test" ]; then
    fail "$name: login was called as: $call"
    return
  fi
  pass "$name"

  name="without PIDASH_URL the wrapper names no server and never adds --force"
  make_home
  run_wrapper_tty "$WORK/releases/$TAG/install.sh"
  if [ "$status" -ne 0 ]; then fail "$name (exit $status)"; return; fi
  call="$(login_call)"
  if [ "$call" != "auth login" ]; then fail "$name: login was called as: $call"; return; fi
  pass "$name"
}

case_self_host_url_headless_hint() {
  make_release
  make_home
  PIDASH_URL="https://pd.example.test" run_wrapper "$WORK/releases/$TAG/install.sh"
  name="headless, the sign-in hint names PIDASH_URL and nothing is signed in"
  if [ "$status" -ne 0 ]; then fail "$name (exit $status)"; return; fi
  if ! grep -qF 'pidash auth login --no-browser --url https://pd.example.test' "$WORK/out"; then
    fail "$name: no --url hint"
    return
  fi
  if grep -q ' auth login' "$WORK/log"; then fail "$name: login ran without a terminal"; return; fi
  pass "$name"
}

# The install lays an `opendash` symlink beside `pidash` (design §5 P2),
# refreshed by `pidash update` on every update.
case_opendash_alias() {
  make_release
  make_home
  run_wrapper "$WORK/releases/$TAG/install.sh"
  name="install.sh installs an opendash symlink beside pidash"
  if [ "$status" -ne 0 ]; then fail "$name (exit $status)"; return; fi
  if [ ! -L "$WORK/home/.local/bin/opendash" ]; then
    fail "$name: $WORK/home/.local/bin/opendash is not a symlink"
    return
  fi
  if [ "$(readlink "$WORK/home/.local/bin/opendash")" != "pidash" ]; then
    fail "$name: opendash does not point at pidash"
    return
  fi
  pass "$name"
}

# Neither wrapper chooses a server: no hosted address (read from the
# binary's own default) and no `--force` outside comments.
case_wrappers_never_select_a_server() {
  hosted="$(sed -n 's/^pub const DEFAULT_CLOUD_URL: &str = "\(.*\)";$/\1/p' "$RUNNER/src/lib.rs")"
  if [ -z "$hosted" ]; then fail "could not read DEFAULT_CLOUD_URL from src/lib.rs"; return; fi
  hosted_host="${hosted#https://}"
  for w in "$RUNNER/install.sh" "$RUNNER/install.ps1"; do
    name="$(basename "$w") names no hosted server and never adds --force"
    if grep -qiF "$hosted_host" "$w"; then fail "$name: names $hosted_host"; continue; fi
    if grep -v '^[[:space:]]*#' "$w" | grep -q -- '--force'; then fail "$name: passes --force"; continue; fi
    pass "$name"
  done
}

case_good_release
if [ -n "${CARGO_DIST_INSTALLER:-}" ]; then
  [ -f "$CARGO_DIST_INSTALLER" ] || { echo "CARGO_DIST_INSTALLER=$CARGO_DIST_INSTALLER is not a file"; exit 1; }
  CARGO_DIST_INSTALLER="$(cd "$(dirname "$CARGO_DIST_INSTALLER")" && pwd)/$(basename "$CARGO_DIST_INSTALLER")"
  case_real_cargo_dist_installer ""
  case_real_cargo_dist_installer "$WORK/custom/bin"
else
  echo "skip - the real cargo-dist installer cases (CARGO_DIST_INSTALLER not set)"
fi
case_custom_install_dir
case_opendash_alias
case_mixed_archive
case_tampered_installer
case_unsigned_release
case_signature_or_payload_fails
case_glibc_floor_follows_the_installer
case_installer_fails_after_the_agent
case_unstamped_wrapper
case_legacy_tag_release
case_foreign_tag
case_self_host_url_reaches_login
case_self_host_url_headless_hint
case_wrappers_never_select_a_server

if [ "$failures" -ne 0 ]; then
  echo "$failures case(s) failed"
  exit 1
fi
echo "all install.sh cases passed"

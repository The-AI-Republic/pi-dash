#!/usr/bin/env sh
# Open Dash runner installer.
#
# Installs this release's runner, verified, and then launches
# `<command> auth login` so the user lands in the device-code flow on the
# same install one-liner.
#
# Each release line has its own copy (rename design §5 "P2, rev 5"): the one
# attached to an opendash-v<version> release installs the `opendash` command
# only; the one attached to a pidash-v<version> release installs `pidash` and
# `opendash`. The commands come from the release archive; this script only
# places what the archive holds and creates no name of its own. Installing
# the opendash line where a pidash install is takes it over: the pidash
# daemon is stopped, `opendash` is installed, `pidash` and its install
# receipt are removed, and the service is rewritten for `opendash`.
#
# The runner is a "set up once, forget" daemon driven by Open Dash cloud, so
# the natural moment to authenticate is right now while the user is at the
# terminal — not the first time they happen to type the command themselves
# (which may be never).
#
# Usage (each release attaches its own copy, pinned to that release and line):
#   curl --proto '=https' --tlsv1.2 -LsSf \
#     https://github.com/The-AI-Republic/pi-dash/releases/download/opendash-v<version>/install.sh | sh
#
# What gets installed is exactly what was verified:
#
# 1. The release workflow stamps this file with its release tag, its line and
#    the SHA-256 of every archive and of the line's cargo-dist installer
#    (runner/scripts/pin_install_wrappers.py). The copy in the source tree
#    carries placeholders and refuses to run.
# 2. This platform's archive, the line's installer and the release's signed
#    manifest (release-manifest.json, or opendash-release-manifest.json on
#    the opendash line, and its Sigstore bundle) are
#    downloaded from that one tag. The archive and the installer must match
#    the digests stamped here.
# 3. The line's new binary, unpacked from that archive into a temp
#    directory, checks the manifest's Sigstore signature, the archive against
#    its signed digest and the archive's Open Dash Agent payload, and installs
#    the agent (`<command> engine install --from`). That writes only the new
#    agent version, beside any version already installed; the installed
#    runner and the agent it uses are left as they were.
# 4. The line's cargo-dist installer installs the archive's commands from the
#    verified local copy (INSTALLER_DOWNLOAD_URL), writing its install receipt
#    and PATH setup, so `<command> update` keeps working.
#
# There is no fallback: any failure stops the install and leaves an already
# installed runner as it was.
#
# Self-hosted Open Dash: name your server, and sign-in goes there:
#   curl --proto '=https' --tlsv1.2 -LsSf \
#     https://github.com/The-AI-Republic/pi-dash/releases/download/opendash-v<version>/install.sh \
#     | OPENDASH_URL=https://pidash.example.com sh
#
# The wrapper never picks a server itself. With OPENDASH_URL it passes exactly
# that address to `opendash auth login --url`; without it, `opendash auth login`
# keeps a server this computer is already bound to, and otherwise says which
# one it is about to use. A computer bound to a different server is refused
# by `opendash auth login` (the wrapper never adds `--force`).
#
# Test seam: OPENDASH_RELEASE_DOWNLOAD_URL overrides where releases are
# downloaded from (a mirror; `<base>/<tag>/<asset>`), over https or from a
# local directory (file://); plain http is still refused. The stamped digests
# and the signature check still apply. See runner/tests/install_sh_test.sh.
set -eu

# Stamped at release time. The copy in the source tree is not a release.
RELEASE_TAG='@PIDASH_RELEASE_TAG@'
# The release line: `pidash` (pidash-v, both commands) or `opendash`
# (opendash-v, `opendash` only). It names the archives, the installer, the
# manifest and the command this script installs and runs.
LINE='@PIDASH_LINE@'
RELEASES="https://github.com/The-AI-Republic/pi-dash/releases/download"
CURL_PROTO='=https'

# Warn once on stderr if any retired PIDASH_* installer variable is set without
# its OPENDASH_* twin. Legacy values are never used (OPENDASH-522, 0.1.44).
_legacy_vars=""
if [ -n "${PIDASH_RELEASE_DOWNLOAD_URL:-}" ] && [ -z "${OPENDASH_RELEASE_DOWNLOAD_URL:-}" ]; then
  _legacy_vars="${_legacy_vars:+$_legacy_vars, }PIDASH_RELEASE_DOWNLOAD_URL -> OPENDASH_RELEASE_DOWNLOAD_URL"
fi
if [ -n "${PIDASH_INSTALL_DIR:-}" ] && [ -z "${OPENDASH_INSTALL_DIR:-}" ]; then
  _legacy_vars="${_legacy_vars:+$_legacy_vars, }PIDASH_INSTALL_DIR -> OPENDASH_INSTALL_DIR"
fi
if [ -n "${PIDASH_URL:-}" ] && [ -z "${OPENDASH_URL:-}" ]; then
  _legacy_vars="${_legacy_vars:+$_legacy_vars, }PIDASH_URL -> OPENDASH_URL"
fi
if [ -n "$_legacy_vars" ]; then
  echo "warning: legacy PIDASH_* variables are no longer used and were ignored; rename: $_legacy_vars." >&2
fi

RELEASES_OVERRIDE="${OPENDASH_RELEASE_DOWNLOAD_URL:-}"
if [ -n "$RELEASES_OVERRIDE" ]; then
  RELEASES="$RELEASES_OVERRIDE"
  CURL_PROTO='=https,file'
fi
RELEASE_URL="${RELEASES%/}/$RELEASE_TAG"
SERVER_URL="${OPENDASH_URL:-}"

fail() {
  echo "" >&2
  echo "Error: $*" >&2
  echo "Nothing was installed and an existing install was left as it was." >&2
  exit 1
}

# After the Open Dash Agent step: the new agent version is in, beside any
# version already there, but pidash itself was not replaced.
fail_after_agent() {
  echo "" >&2
  echo "Error: $*" >&2
  echo "The Open Dash Agent for $RELEASE_TAG was added beside any version already" >&2
  echo "installed; the runner itself may not be complete, and an existing install" >&2
  echo "still uses the agent it had. Run this installer again to finish." >&2
  exit 1
}

case "$LINE:$RELEASE_TAG" in
  opendash:opendash-v[0-9]* | pidash:pidash-v[0-9]*) ;;
  *) fail "this install.sh is not from an Open Dash runner release. Use the install.sh attached to an opendash-v<version> release on GitHub." ;;
esac
if [ "$LINE" = opendash ]; then
  MANIFEST=opendash-release-manifest.json
else
  MANIFEST=release-manifest.json
fi

# The SHA-256 of each asset this script may install, from this release.
pinned_sha256() {
  case "$1" in
    "$LINE-aarch64-apple-darwin.tar.xz") echo '@PIDASH_SHA256:LINE-aarch64-apple-darwin.tar.xz@' ;;
    "$LINE-aarch64-unknown-linux-gnu.tar.xz") echo '@PIDASH_SHA256:LINE-aarch64-unknown-linux-gnu.tar.xz@' ;;
    "$LINE-aarch64-unknown-linux-musl.tar.xz") echo '@PIDASH_SHA256:LINE-aarch64-unknown-linux-musl.tar.xz@' ;;
    "$LINE-x86_64-apple-darwin.tar.xz") echo '@PIDASH_SHA256:LINE-x86_64-apple-darwin.tar.xz@' ;;
    "$LINE-x86_64-unknown-linux-gnu.tar.xz") echo '@PIDASH_SHA256:LINE-x86_64-unknown-linux-gnu.tar.xz@' ;;
    "$LINE-x86_64-unknown-linux-musl.tar.xz") echo '@PIDASH_SHA256:LINE-x86_64-unknown-linux-musl.tar.xz@' ;;
    "$LINE-x86_64-pc-windows-msvc.zip") echo '@PIDASH_SHA256:LINE-x86_64-pc-windows-msvc.zip@' ;;
    "$LINE-installer.sh") echo '@PIDASH_SHA256:LINE-installer.sh@' ;;
    *) echo "" ;;
  esac
}

# The glibc floor ("<major> <minor>") of each gnu archive, read at release
# time from this release's cargo-dist installer, which applies the same one.
glibc_floor() {
  case "$1" in
    "$LINE-aarch64-unknown-linux-gnu.tar.xz") echo '@PIDASH_GLIBC_MIN:LINE-aarch64-unknown-linux-gnu.tar.xz@' ;;
    "$LINE-x86_64-unknown-linux-gnu.tar.xz") echo '@PIDASH_GLIBC_MIN:LINE-x86_64-unknown-linux-gnu.tar.xz@' ;;
    *) echo "" ;;
  esac
}

# This platform's archive, chosen the way cargo-dist's installer chooses it
# (it is pointed at a directory holding only this archive, so a different
# choice fails rather than installing something unverified).
glibc_is_new_enough() {
  # $1: the gnu archive. Older or musl systems get the static musl build.
  # Same test as cargo-dist's check_glibc: same major, minor at least the
  # floor's.
  _floor="$(glibc_floor "$1")"
  [ -n "$_floor" ] || return 1
  _ldd="$(ldd --version 2>&1 || true)"
  case "$_ldd" in *musl*) return 1 ;; esac
  _glibc="$(printf '%s\n' "$_ldd" | awk 'NR==1 { print $NF }')"
  _major="${_glibc%%.*}"
  _minor="${_glibc#*.}"
  _minor="${_minor%%.*}"
  case "$_major$_minor" in '' | *[!0-9]*) return 1 ;; esac
  [ "$_major" -eq "${_floor% *}" ] && [ "$_minor" -ge "${_floor#* }" ]
}

platform_archive() {
  _os="$(uname -s)"
  _cpu="$(uname -m)"
  case "$_cpu" in
    x86_64 | amd64) _cpu=x86_64 ;;
    aarch64 | arm64) _cpu=aarch64 ;;
    *) fail "there is no $LINE build for this CPU ($_cpu)." ;;
  esac
  case "$_os" in
    Darwin)
      # Under Rosetta `uname -m` says x86_64 on Apple silicon.
      if [ "$_cpu" = x86_64 ] && [ "$(sysctl -n hw.optional.arm64 2>/dev/null || true)" = 1 ]; then
        _cpu=aarch64
      fi
      echo "$LINE-$_cpu-apple-darwin.tar.xz"
      ;;
    Linux)
      if glibc_is_new_enough "$LINE-$_cpu-unknown-linux-gnu.tar.xz"; then
        echo "$LINE-$_cpu-unknown-linux-gnu.tar.xz"
      else
        echo "$LINE-$_cpu-unknown-linux-musl.tar.xz"
      fi
      ;;
    MINGW* | MSYS* | CYGWIN* | Windows_NT)
      # Git Bash / MSYS2 / Cygwin: the Windows build.
      echo "$LINE-x86_64-pc-windows-msvc.zip"
      ;;
    *) fail "there is no $LINE build for this system ($_os)." ;;
  esac
}

sha256_of() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | awk '{ print $1 }'
  elif command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$1" | awk '{ print $1 }'
  else
    fail "neither sha256sum nor shasum is installed, so the download cannot be verified."
  fi
}

download() {
  # $1: asset name, $2: destination
  curl --proto "$CURL_PROTO" --tlsv1.2 -fsSL "$RELEASE_URL/$1" -o "$2" ||
    fail "could not download $1 from $RELEASE_URL."
}

check_pinned() {
  # $1: asset name, $2: downloaded file
  _want="$(pinned_sha256 "$1")"
  [ -n "$_want" ] || fail "$1 is not an asset this install.sh may install."
  _got="$(sha256_of "$2")"
  [ "$_got" = "$_want" ] ||
    fail "$1 does not match the digest pinned in this install.sh for $RELEASE_TAG (got $_got). The release is mixed or was tampered with."
}

# Running under WSL installs the *Linux* build, which is usually not what a
# Windows user wants: it cannot see the Windows filesystem the way they expect
# and cannot drive coding agents installed on the Windows side. The install
# still succeeds, so warn loudly rather than failing — a runner that genuinely
# lives inside the WSL distro is a legitimate setup.
if grep -qi microsoft /proc/version 2>/dev/null || [ -n "${WSL_DISTRO_NAME:-}" ]; then
  echo ""
  echo "Warning: this looks like WSL, so the Linux build of $LINE will be installed."
  echo "It will drive coding agents inside this WSL distro only — not ones installed"
  echo "on Windows. If your agents live on the Windows side, cancel and run this"
  echo "from PowerShell instead:"
  echo ""
  echo "  irm https://github.com/The-AI-Republic/pi-dash/releases/download/$RELEASE_TAG/install.ps1 | iex"
  echo ""

  # Actually stop and ask, rather than printing advice the user cannot act on:
  # install and `auth login` follow immediately, so a bare warning would need
  # to be read and Ctrl-C'd faster than the download completes. stdin is the
  # `curl | sh` pipe, so read from /dev/tty — probed for openability because
  # the device node exists even where it cannot be opened (Docker without -t,
  # cron, systemd, SSH without -t).
  if (: </dev/tty) 2>/dev/null; then
    printf "Continue installing the Linux build? [y/N] "
    read -r _wsl_reply </dev/tty || _wsl_reply=""
    case "$_wsl_reply" in
      [yY] | [yY][eE][sS]) ;;
      *)
        echo "Cancelled."
        exit 0
        ;;
    esac
    echo ""
  else
    # Headless: nobody to ask, and erroring out would break legitimate
    # automated installs into a WSL distro. Warn and continue.
    echo "No terminal detected — continuing with the Linux build."
    echo ""
  fi
fi

ARCHIVE="$(platform_archive)"
INSTALL_DIR="${OPENDASH_INSTALL_DIR:-${CARGO_DIST_FORCE_INSTALL_DIR:-$HOME/.local/bin}}"
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
trap 'exit 130' INT TERM
# Only what the new binary verifies goes in here; the line's installer is
# pointed at this directory.
RELEASE_DIR="$WORK/release"
mkdir -p "$RELEASE_DIR" "$WORK/unpacked"

# Which install this computer already has in $INSTALL_DIR. A real `pidash`
# file is a pidash install; an `opendash` file with no `pidash` beside it is
# an opendash install. (A symlink `opendash` is an alias of `pidash` left by
# 0.1.38–0.1.40.)
HAVE_PIDASH=""
for _f in "$INSTALL_DIR/pidash" "$INSTALL_DIR/pidash.exe"; do
  if [ -f "$_f" ] && [ ! -L "$_f" ]; then HAVE_PIDASH="$_f"; fi
done
HAVE_OPENDASH_ONLY=""
if [ -z "$HAVE_PIDASH" ]; then
  for _f in "$INSTALL_DIR/opendash" "$INSTALL_DIR/opendash.exe"; do
    if [ -f "$_f" ] && [ ! -L "$_f" ]; then HAVE_OPENDASH_ONLY="$_f"; fi
  done
fi
if [ "$LINE" = pidash ] && [ -n "$HAVE_OPENDASH_ONLY" ]; then
  fail "this computer has the opendash install ($HAVE_OPENDASH_ONLY), which replaced pidash. Update it with \`opendash update\`, or use the install.sh attached to an opendash-v<version> release."
fi
TAKEOVER=""
if [ "$LINE" = opendash ] && [ -n "$HAVE_PIDASH" ]; then
  TAKEOVER="$HAVE_PIDASH"
fi
# A pidash elsewhere (another install dir, a package manager, or a link in
# the install dir to one) is not taken over: installing opendash beside it
# would give the computer two runners.
if [ "$LINE" = opendash ] && [ -z "$TAKEOVER" ] && [ -L "$INSTALL_DIR/pidash" ]; then
  fail "$INSTALL_DIR/pidash is a link to another pidash install. Remove that install (or the link) first."
fi
if [ "$LINE" = opendash ] && [ -z "$TAKEOVER" ]; then
  _other="$(command -v pidash 2>/dev/null || true)"
  if [ -n "$_other" ] && [ -f "$_other" ]; then
    _other_dir="$(cd "$(dirname "$_other")" 2>/dev/null && pwd -P || dirname "$_other")"
    _install_dir="$(cd "$INSTALL_DIR" 2>/dev/null && pwd -P || echo "$INSTALL_DIR")"
    if [ "$_other_dir" != "$_install_dir" ]; then
      fail "pidash is installed at $_other, outside $INSTALL_DIR. Run this installer with OPENDASH_INSTALL_DIR=$(dirname "$_other") so opendash replaces it there, or remove that pidash first."
    fi
  fi
fi

echo "==> Downloading $LINE $RELEASE_TAG ($ARCHIVE)..."
download "$LINE-installer.sh" "$WORK/$LINE-installer.sh"
check_pinned "$LINE-installer.sh" "$WORK/$LINE-installer.sh"
download "$ARCHIVE" "$RELEASE_DIR/$ARCHIVE"
check_pinned "$ARCHIVE" "$RELEASE_DIR/$ARCHIVE"
download "$MANIFEST" "$RELEASE_DIR/$MANIFEST"
download "$MANIFEST.sigstore.json" "$RELEASE_DIR/$MANIFEST.sigstore.json"

case "$ARCHIVE" in
  *.zip)
    command -v unzip >/dev/null 2>&1 || fail "unzip is needed to unpack $ARCHIVE."
    unzip -q "$RELEASE_DIR/$ARCHIVE" -d "$WORK/unpacked" || fail "could not unpack $ARCHIVE."
    NEW_BIN="$WORK/unpacked/$LINE.exe"
    ;;
  *)
    tar -xJf "$RELEASE_DIR/$ARCHIVE" -C "$WORK/unpacked" || fail "could not unpack $ARCHIVE."
    NEW_BIN="$WORK/unpacked/${ARCHIVE%.tar.xz}/$LINE"
    ;;
esac
[ -f "$NEW_BIN" ] && [ ! -L "$NEW_BIN" ] ||
  fail "$ARCHIVE holds no $LINE executable."

# The new binary checks the signed manifest, the archive against it and the
# Open Dash Agent payload, then installs the agent for the install that will
# live in $INSTALL_DIR. The agent goes in beside any version already there,
# so the runner installed today keeps working if anything after this fails.
echo ""
echo "==> Verifying the signed release and installing the Open Dash Agent..."
"$NEW_BIN" engine install --from "$RELEASE_DIR" --install-dir "$INSTALL_DIR" ||
  fail "$LINE $RELEASE_TAG did not verify, or its Open Dash Agent could not be installed (see above)."

echo ""
echo "==> Installing $LINE..."
# Name the install directory explicitly, clearing any retired PIDASH_INSTALL_DIR
# so the commands land where the agent was just installed and where the check
# below looks. The installer moves each binary into place, which replaces an
# `opendash` alias link rather than writing through it.
OPENDASH_INSTALL_DIR="$INSTALL_DIR" PIDASH_INSTALL_DIR="" \
  CARGO_DIST_FORCE_INSTALL_DIR="$INSTALL_DIR" \
  INSTALLER_DOWNLOAD_URL="file://$RELEASE_DIR" sh "$WORK/$LINE-installer.sh" ||
  fail_after_agent "the $LINE installer failed (see above)."

# Under Git Bash / MSYS2 / Cygwin the installed file is `<command>.exe`.
# Those runtimes usually resolve a bare name to the `.exe` transparently,
# but that is a property of the emulation layer rather than something to
# rely on — check both names.
RUNNER_BIN="$INSTALL_DIR/$LINE"
if [ ! -x "$RUNNER_BIN" ] && [ -x "$RUNNER_BIN.exe" ]; then
  RUNNER_BIN="$RUNNER_BIN.exe"
fi
if [ ! -x "$RUNNER_BIN" ] || [ -L "$RUNNER_BIN" ]; then
  echo ""
  echo "$LINE binary not found at $INSTALL_DIR/$LINE after install."
  echo "Run this installer again, then \`$LINE auth login\`."
  exit 1
fi

# Rewrite legacy PIDASH_CONFIG_DIR / PIDASH_DATA_DIR lines in service units
# written by older installers (OPENDASH-522, runner 0.1.44). Only the two
# variables our service templates own are renamed; all other lines stay as-is.
migrate_legacy_service_units() {
  _unit="${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user/pidash.service"
  if [ -f "$_unit" ] && grep -qE '^Environment="?(PIDASH_CONFIG_DIR|PIDASH_DATA_DIR)=' "$_unit" 2>/dev/null; then
    _tmp="$_unit.opendash-migrate.$$"
    if sed -E 's/^(Environment="?)PIDASH_(CONFIG_DIR|DATA_DIR)=/\1OPENDASH_\2=/' "$_unit" >"$_tmp" 2>/dev/null && mv "$_tmp" "$_unit"; then
      systemctl --user daemon-reload >/dev/null 2>&1 || true
    else
      rm -f "$_tmp" 2>/dev/null || true
    fi
  fi
  _plist="$HOME/Library/LaunchAgents/so.pidash.daemon.plist"
  if [ -f "$_plist" ] && grep -qE '<key>PIDASH_(CONFIG_DIR|DATA_DIR)</key>' "$_plist" 2>/dev/null; then
    _tmp="$_plist.opendash-migrate.$$"
    if sed -E 's/<key>PIDASH_(CONFIG_DIR|DATA_DIR)<\/key>/<key>OPENDASH_\1<\/key>/g' "$_plist" >"$_tmp" 2>/dev/null && mv "$_tmp" "$_plist"; then
      :
    else
      rm -f "$_tmp" 2>/dev/null || true
    fi
  fi
}
migrate_legacy_service_units

if [ -n "$TAKEOVER" ]; then
  # The opendash install replaces the pidash one: one daemon per computer.
  # Its config, sign-in and runners stay. pidash keeps running until
  # opendash is in place. It is then stopped and moved aside, so that
  # `opendash install` sees an opendash-only install and writes the service
  # for opendash (an opendash with pidash beside it counts as the pidash
  # line and would write it for pidash). If that fails, pidash is put back
  # and its service started again as it was.
  TAKEOVER_ASIDE="$(dirname "$TAKEOVER")/.$(basename "$TAKEOVER").takeover"
  echo ""
  echo "==> Stopping the pidash daemon and moving the service to opendash..."
  "$TAKEOVER" stop >/dev/null 2>&1 || true
  if ! mv -f "$TAKEOVER" "$TAKEOVER_ASIDE"; then
    "$TAKEOVER" start >/dev/null 2>&1 || true
    fail_after_agent "could not move $TAKEOVER aside to hand the service to opendash; pidash was started again."
  fi
  if ! "$RUNNER_BIN" install; then
    if ! mv -f "$TAKEOVER_ASIDE" "$TAKEOVER"; then
      fail_after_agent "the service could not be moved to opendash, and pidash could not be put back: move $TAKEOVER_ASIDE back to $TAKEOVER, then run \`pidash install\`."
    fi
    "$TAKEOVER" install >/dev/null 2>&1 || true
    "$TAKEOVER" start >/dev/null 2>&1 || true
    fail_after_agent "opendash was installed beside pidash, but the service could not be moved to opendash; pidash was started again. Run this installer again, or \`opendash install\` to finish."
  fi
  if ! rm -f "$TAKEOVER_ASIDE"; then
    echo "Warning: opendash now runs the service, but $TAKEOVER_ASIDE could not be removed; delete it by hand." >&2
  fi
  rm -f "${XDG_CONFIG_HOME:-$HOME/.config}/pidash/pidash-receipt.json" "$HOME/.config/pidash/pidash-receipt.json"
fi

# The downloads are no longer needed, and `exec` below skips the EXIT trap.
rm -rf "$WORK"
trap - EXIT

if [ -n "$TAKEOVER" ]; then
  echo ""
  echo "pidash has been replaced by opendash on this computer; your sign-in,"
  echo "settings and runners are kept. Scripts that call \`pidash\` must now call"
  echo "\`opendash\`."
  exit 0
fi

echo ""
echo "==> Starting authentication..."
echo ""

# When this script is invoked as `curl … | sh`, sh's stdin is the curl
# pipe and an interactive prompt would see EOF. Reattach /dev/tty so
# the device-code flow can read keystrokes for the workspace and
# runner-add prompts.
#
# `[ -e /dev/tty ]` is not enough: the device node exists on disk even
# in headless contexts (Docker without -t, cron, systemd, SSH without
# -t), so the check would pass and then `< /dev/tty` would crash with
# "No such device or address". Probe openability by actually trying to
# read from /dev/tty in a subshell.
if (: </dev/tty) 2>/dev/null; then
  if [ -n "$SERVER_URL" ]; then
    exec "$RUNNER_BIN" auth login --url "$SERVER_URL" < /dev/tty
  fi
  exec "$RUNNER_BIN" auth login < /dev/tty
fi

# No TTY (CI, Dockerfile, piped without a terminal): don't try to
# auth — there's no one to approve the device code. Point at the
# headless path instead.
echo "No terminal detected — skipping auto-auth."
if [ -n "$SERVER_URL" ]; then
  echo "Run \`$LINE auth login --no-browser --url $SERVER_URL\`, approve the printed URL from"
  echo "another browser, then run \`$LINE runner add --project <PROJECT>\`."
else
  echo "Run \`$LINE auth login --no-browser\`, approve the printed URL from"
  echo "another browser, then run \`$LINE runner add --project <PROJECT>\`."
  echo "(Self-hosted Open Dash? Add \`--url <YOUR-URL>\` to the login command.)"
fi

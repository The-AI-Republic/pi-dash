#!/usr/bin/env sh
# Open Dash runner installer.
#
# Installs this release's pidash, verified, and then launches
# `pidash auth login` so the user lands in the device-code flow on the same
# install one-liner. The runner is a "set up once, forget" daemon driven by
# Open Dash cloud, so the natural moment to authenticate is right now while
# the user is at the terminal — not the first time they happen to type
# `pidash` themselves (which may be never).
#
# Usage (each release attaches its own copy, pinned to that release; every
# release is published as opendash-v<version> and, for runners installed
# before the rename, as pidash-v<version>, each tag with its own copy):
#   curl --proto '=https' --tlsv1.2 -LsSf \
#     https://github.com/The-AI-Republic/pi-dash/releases/download/opendash-v<version>/install.sh | sh
#
# What gets installed is exactly what was verified:
#
# 1. The release workflow stamps this file with its release tag and the
#    SHA-256 of every archive and of cargo-dist's installer
#    (runner/scripts/pin_install_wrappers.py). The copy in the source tree
#    carries placeholders and refuses to run.
# 2. This platform's archive, cargo-dist's installer and the release's
#    signed manifest (release-manifest.json and its Sigstore bundle) are
#    downloaded from that one tag. The archive and the installer must match
#    the digests stamped here.
# 3. The new pidash, unpacked from that archive into a temp directory, checks
#    the manifest's Sigstore signature, the archive against its signed
#    digest and the archive's Open Dash Agent payload, and installs the agent
#    (`pidash engine install --from`). That writes only the new agent
#    version, beside any version already installed; the installed pidash
#    and the agent it uses are left as they were.
# 4. cargo-dist's installer installs pidash from the verified local copy
#    (INSTALLER_DOWNLOAD_URL), writing its install receipt and PATH setup as
#    before, so `pidash update` keeps working.
#
# There is no fallback: any failure stops the install and leaves an already
# installed pidash as it was.
#
# Self-hosted Open Dash: name your server, and sign-in goes there:
#   curl --proto '=https' --tlsv1.2 -LsSf \
#     https://github.com/The-AI-Republic/pi-dash/releases/download/opendash-v<version>/install.sh \
#     | PIDASH_URL=https://pidash.example.com sh
#
# The wrapper never picks a server itself. With PIDASH_URL it passes exactly
# that address to `pidash auth login --url`; without it, `pidash auth login`
# keeps a server this computer is already bound to, and otherwise says which
# one it is about to use. A computer bound to a different server is refused
# by `pidash auth login` (the wrapper never adds `--force`).
#
# Test seam: PIDASH_RELEASE_DOWNLOAD_URL overrides where releases are
# downloaded from (a mirror; `<base>/<tag>/<asset>`), over https or from a
# local directory (file://); plain http is still refused. The stamped digests
# and the signature check still apply. See runner/tests/install_sh_test.sh.
set -eu

# Stamped at release time. The copy in the source tree is not a release.
RELEASE_TAG='@PIDASH_RELEASE_TAG@'
RELEASES="https://github.com/The-AI-Republic/pi-dash/releases/download"
CURL_PROTO='=https'
if [ -n "${PIDASH_RELEASE_DOWNLOAD_URL:-}" ]; then
  RELEASES="$PIDASH_RELEASE_DOWNLOAD_URL"
  CURL_PROTO='=https,file'
fi
RELEASE_URL="${RELEASES%/}/$RELEASE_TAG"
SERVER_URL="${PIDASH_URL:-}"

fail() {
  echo "" >&2
  echo "Error: $*" >&2
  echo "Nothing was installed and an existing pidash was left as it was." >&2
  exit 1
}

# After the Open Dash Agent step: the new agent version is in, beside any
# version already there, but pidash itself was not replaced.
fail_after_agent() {
  echo "" >&2
  echo "Error: $*" >&2
  echo "The Open Dash Agent for $RELEASE_TAG was added beside any version already" >&2
  echo "installed; pidash itself was not replaced, and an existing pidash still" >&2
  echo "uses the agent it had. Run this installer again to finish." >&2
  exit 1
}

case "$RELEASE_TAG" in
  opendash-v[0-9]* | pidash-v[0-9]*) ;;
  *) fail "this install.sh is not from an Open Dash runner release. Use the install.sh attached to an opendash-v<version> release on GitHub." ;;
esac

# The SHA-256 of each asset this script may install, from this release.
pinned_sha256() {
  case "$1" in
    pidash-aarch64-apple-darwin.tar.xz) echo '@PIDASH_SHA256:pidash-aarch64-apple-darwin.tar.xz@' ;;
    pidash-aarch64-unknown-linux-gnu.tar.xz) echo '@PIDASH_SHA256:pidash-aarch64-unknown-linux-gnu.tar.xz@' ;;
    pidash-aarch64-unknown-linux-musl.tar.xz) echo '@PIDASH_SHA256:pidash-aarch64-unknown-linux-musl.tar.xz@' ;;
    pidash-x86_64-apple-darwin.tar.xz) echo '@PIDASH_SHA256:pidash-x86_64-apple-darwin.tar.xz@' ;;
    pidash-x86_64-unknown-linux-gnu.tar.xz) echo '@PIDASH_SHA256:pidash-x86_64-unknown-linux-gnu.tar.xz@' ;;
    pidash-x86_64-unknown-linux-musl.tar.xz) echo '@PIDASH_SHA256:pidash-x86_64-unknown-linux-musl.tar.xz@' ;;
    pidash-x86_64-pc-windows-msvc.zip) echo '@PIDASH_SHA256:pidash-x86_64-pc-windows-msvc.zip@' ;;
    pidash-installer.sh) echo '@PIDASH_SHA256:pidash-installer.sh@' ;;
    *) echo "" ;;
  esac
}

# The glibc floor ("<major> <minor>") of each gnu archive, read at release
# time from this release's cargo-dist installer, which applies the same one.
glibc_floor() {
  case "$1" in
    pidash-aarch64-unknown-linux-gnu.tar.xz) echo '@PIDASH_GLIBC_MIN:pidash-aarch64-unknown-linux-gnu.tar.xz@' ;;
    pidash-x86_64-unknown-linux-gnu.tar.xz) echo '@PIDASH_GLIBC_MIN:pidash-x86_64-unknown-linux-gnu.tar.xz@' ;;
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
    *) fail "there is no pidash build for this CPU ($_cpu)." ;;
  esac
  case "$_os" in
    Darwin)
      # Under Rosetta `uname -m` says x86_64 on Apple silicon.
      if [ "$_cpu" = x86_64 ] && [ "$(sysctl -n hw.optional.arm64 2>/dev/null || true)" = 1 ]; then
        _cpu=aarch64
      fi
      echo "pidash-$_cpu-apple-darwin.tar.xz"
      ;;
    Linux)
      if glibc_is_new_enough "pidash-$_cpu-unknown-linux-gnu.tar.xz"; then
        echo "pidash-$_cpu-unknown-linux-gnu.tar.xz"
      else
        echo "pidash-$_cpu-unknown-linux-musl.tar.xz"
      fi
      ;;
    MINGW* | MSYS* | CYGWIN* | Windows_NT)
      # Git Bash / MSYS2 / Cygwin: the Windows build.
      echo "pidash-x86_64-pc-windows-msvc.zip"
      ;;
    *) fail "there is no pidash build for this system ($_os)." ;;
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
  echo "Warning: this looks like WSL, so the Linux build of pidash will be installed."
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
INSTALL_DIR="${PIDASH_INSTALL_DIR:-${CARGO_DIST_FORCE_INSTALL_DIR:-$HOME/.local/bin}}"
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
trap 'exit 130' INT TERM
# Only what the new pidash verifies goes in here; cargo-dist's installer
# is pointed at this directory.
RELEASE_DIR="$WORK/release"
mkdir -p "$RELEASE_DIR" "$WORK/unpacked"

echo "==> Downloading pidash $RELEASE_TAG ($ARCHIVE)..."
download pidash-installer.sh "$WORK/pidash-installer.sh"
check_pinned pidash-installer.sh "$WORK/pidash-installer.sh"
download "$ARCHIVE" "$RELEASE_DIR/$ARCHIVE"
check_pinned "$ARCHIVE" "$RELEASE_DIR/$ARCHIVE"
download release-manifest.json "$RELEASE_DIR/release-manifest.json"
download release-manifest.json.sigstore.json "$RELEASE_DIR/release-manifest.json.sigstore.json"

case "$ARCHIVE" in
  *.zip)
    command -v unzip >/dev/null 2>&1 || fail "unzip is needed to unpack $ARCHIVE."
    unzip -q "$RELEASE_DIR/$ARCHIVE" -d "$WORK/unpacked" || fail "could not unpack $ARCHIVE."
    NEW_PIDASH="$WORK/unpacked/pidash.exe"
    ;;
  *)
    tar -xJf "$RELEASE_DIR/$ARCHIVE" -C "$WORK/unpacked" || fail "could not unpack $ARCHIVE."
    NEW_PIDASH="$WORK/unpacked/${ARCHIVE%.tar.xz}/pidash"
    ;;
esac
[ -f "$NEW_PIDASH" ] && [ ! -L "$NEW_PIDASH" ] ||
  fail "$ARCHIVE holds no pidash executable."

# The new pidash checks the signed manifest, the archive against it and the
# Open Dash Agent payload, then installs the agent for the pidash that will
# live in $INSTALL_DIR. The agent goes in beside any version already there,
# so the pidash installed today keeps working if anything after this fails.
echo ""
echo "==> Verifying the signed release and installing the Open Dash Agent..."
"$NEW_PIDASH" engine install --from "$RELEASE_DIR" --install-dir "$INSTALL_DIR" ||
  fail "pidash $RELEASE_TAG did not verify, or its Open Dash Agent could not be installed (see above)."

echo ""
echo "==> Installing pidash..."
# Name the install directory explicitly, under both variables cargo-dist's
# installer reads, so pidash lands where the agent was just installed and
# where the check below looks.
PIDASH_INSTALL_DIR="$INSTALL_DIR" CARGO_DIST_FORCE_INSTALL_DIR="$INSTALL_DIR" \
  INSTALLER_DOWNLOAD_URL="file://$RELEASE_DIR" sh "$WORK/pidash-installer.sh" ||
  fail_after_agent "the pidash installer failed (see above)."

# Under Git Bash / MSYS2 / Cygwin the installed file is `pidash.exe`. Those
# runtimes usually resolve a bare `pidash` to `pidash.exe` transparently,
# but that is a property of the emulation layer rather than something to
# rely on — check both names.
PIDASH_BIN="$INSTALL_DIR/pidash"
if [ ! -x "$PIDASH_BIN" ] && [ -x "$PIDASH_BIN.exe" ]; then
  PIDASH_BIN="$PIDASH_BIN.exe"
fi
if [ ! -x "$PIDASH_BIN" ]; then
  echo ""
  echo "pidash binary not found at $INSTALL_DIR/pidash after install."
  echo "Run this installer again, then \`pidash auth login\`."
  exit 1
fi

# The `opendash` alias (design §5 P2: a symlink on Unix, refreshed by
# `pidash update` on every update). Under Git Bash the installed file is
# `pidash.exe`, where a bare symlink would not resolve: install a real
# `opendash.exe` copy there instead, mirroring what the MSI lays down.
case "$PIDASH_BIN" in
  *.exe)
    cp -f "$PIDASH_BIN" "$INSTALL_DIR/opendash.exe" ||
      fail "could not write $INSTALL_DIR/opendash.exe."
    ;;
  *)
    ln -sfn pidash "$INSTALL_DIR/opendash" ||
      fail "could not link $INSTALL_DIR/opendash."
    ;;
esac

# The downloads are no longer needed, and `exec` below skips the EXIT trap.
rm -rf "$WORK"
trap - EXIT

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
    exec "$PIDASH_BIN" auth login --url "$SERVER_URL" < /dev/tty
  fi
  exec "$PIDASH_BIN" auth login < /dev/tty
fi

# No TTY (CI, Dockerfile, piped without a terminal): don't try to
# auth — there's no one to approve the device code. Point at the
# headless path instead.
echo "No terminal detected — skipping auto-auth."
if [ -n "$SERVER_URL" ]; then
  echo "Run \`pidash auth login --no-browser --url $SERVER_URL\`, approve the printed URL from"
  echo "another browser, then run \`pidash runner add --project <PROJECT>\`."
else
  echo "Run \`pidash auth login --no-browser\`, approve the printed URL from"
  echo "another browser, then run \`pidash runner add --project <PROJECT>\`."
  echo "(Self-hosted Open Dash? Add \`--url <YOUR-URL>\` to the login command.)"
fi

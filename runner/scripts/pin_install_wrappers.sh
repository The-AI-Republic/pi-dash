#!/usr/bin/env sh
# Pin the install wrappers to one release.
#
# The wrappers in the repo download from `releases/latest/`, so a wrapper
# fetched from a tagged release would still install whatever release is
# newest. The release workflow runs this before it uploads the wrappers:
# every `releases/latest/download/` address in them (the cargo-dist
# installer, the MSI fallback, the cross-platform hints) becomes the
# release's own `releases/download/<tag>/`. It fails if any `releases/latest`
# address is left, so a wrapper edit cannot quietly break pinning.
#
# Usage: pin_install_wrappers.sh <tag> <wrapper>...
#   e.g. pin_install_wrappers.sh pidash-v0.1.30 runner/install.sh runner/install.ps1
# Tested by runner/tests/install_sh_test.sh.
set -eu

if [ "$#" -lt 2 ]; then
  echo "usage: $0 <tag> <wrapper>..." >&2
  exit 2
fi
tag="$1"
shift

# Only the runner's own release tags (release.yml: `pidash-v*.*.*`), so the
# tag can never be `latest` or carry characters that change the sed below.
if ! printf '%s\n' "$tag" | grep -Eq '^pidash-v[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$'; then
  echo "error: '$tag' is not a pidash release tag (pidash-vX.Y.Z)" >&2
  exit 2
fi

for wrapper in "$@"; do
  if [ ! -f "$wrapper" ]; then
    echo "error: no such wrapper: $wrapper" >&2
    exit 2
  fi
  tmp="$wrapper.pin.$$"
  sed "s|/releases/latest/download/|/releases/download/$tag/|g" "$wrapper" >"$tmp"
  mv "$tmp" "$wrapper"
done

if grep -n "releases/latest" "$@"; then
  echo "error: an install wrapper still points at 'latest' (lines above)" >&2
  exit 1
fi

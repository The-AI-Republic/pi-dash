#!/bin/bash
# Copyright (c) Pi Dash contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.
#
# Build every Pi Dash image from a source checkout, on this machine only.
#
#   deployments/pilot/build-images.sh <checkout> <tag>
#
# Builds the seven component images, then the all-in-one image on top of
# them, all tagged <tag> in the local Docker image store:
#   airepublic/pi-dash-{backend,frontend,web-new,space,admin,live,proxy}:<tag>
#   airepublic/pi-dash-aio-community:<tag>
# The names are the ones deployments/aio/community/Dockerfile and its
# docker-compose.yml expect. <tag> must start with "pilot-" so a local build
# can never be mistaken for, or shadow, a published release tag.
#
# Nothing is pushed, tagged remotely or published: publishing images, tags
# and releases is a maintainer's job (RELEASING.md).

set -euo pipefail

die() { printf 'build-images: %s\n' "$*" >&2; exit 1; }

[ $# -eq 2 ] || die "usage: build-images.sh <checkout> <tag>"
REPO="$(cd "$1" && pwd -P)" || die "no such checkout: $1"
TAG="$2"
[[ "$TAG" =~ ^pilot-[A-Za-z0-9._-]+$ ]] || die "tag must look like pilot-<something> (got '$TAG')"
[ -f "$REPO/deployments/aio/community/Dockerfile" ] || die "$REPO is not a Pi Dash checkout"

# name | build context | Dockerfile (both relative to the checkout)
COMPONENTS="
backend|apps/api|apps/api/Dockerfile.api
frontend|.|apps/web/Dockerfile.web
web-new|.|apps/web_new/Dockerfile.web-new
space|.|apps/space/Dockerfile.space
admin|.|apps/admin/Dockerfile.admin
live|.|apps/live/Dockerfile.live
proxy|apps/proxy|apps/proxy/Dockerfile.ce
"

for line in $COMPONENTS; do
  IFS='|' read -r name context dockerfile <<< "$line"
  printf 'build-images: airepublic/pi-dash-%s:%s\n' "$name" "$TAG"
  docker build -t "airepublic/pi-dash-$name:$TAG" -f "$REPO/$dockerfile" "$REPO/$context"
done

# The AIO image copies the component images above (PI_DASH_VERSION=<tag>)
# and two generated files from dist/. This mirrors what
# deployments/aio/community/build.sh prepares, without its yq install.
AIO_DIR="$REPO/deployments/aio/community"
DIST="$AIO_DIR/dist"
rm -rf "$DIST"
mkdir -p "$DIST"
cp "$REPO/apps/proxy/Caddyfile.aio.ce" "$DIST/Caddyfile"
# variables.env with these keys set (replaced in place, added if missing).
awk -v tag="$TAG" '
  BEGIN { want["APP_RELEASE_VERSION"] = tag; want["APP_RELEASE"] = tag
          want["APP_VERSION"] = tag; want["API_BASE_URL"] = "http://localhost:3004" }
  { k = $0; sub(/=.*/, "", k)
    if (index($0, "=") && (k in want)) { print k "=" want[k]; seen[k] = 1 } else print }
  END { for (k in want) if (!(k in seen)) print k "=" want[k] }
' "$AIO_DIR/variables.env" > "$DIST/pi_dash.env"

printf 'build-images: airepublic/pi-dash-aio-community:%s\n' "$TAG"
docker build -t "airepublic/pi-dash-aio-community:$TAG" \
  --build-arg "PI_DASH_VERSION=$TAG" \
  -f "$AIO_DIR/Dockerfile" "$AIO_DIR"

printf 'build-images: done; images are tagged %s on this machine only.\n' "$TAG"

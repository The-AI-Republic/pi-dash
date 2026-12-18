#!/bin/bash
# Copyright (c) Pi Dash contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.
#
# Start (or restart, or upgrade) a pilot install from this checkout.
#
#   deployments/pilot/quickstart.sh [--port <http-port>] [quickstart options]
#
# Runs ./setup.sh quickstart against the all-in-one compose bundle
# (deployments/aio/community/docker-compose.yml) with the images that
# deployments/pilot/build-images.sh built from this checkout's commit:
# tag pilot-<first 12 hex of HEAD>. No published image is pulled for Pi Dash
# itself. Settings, secrets and volumes are the quickstart's own and are kept
# across re-runs, so moving the checkout to a new commit, rebuilding and
# re-running this is the upgrade.
#
# Environment: PIDASH_PILOT_TAG overrides the image tag (must start with
# pilot-). PIDASH_QUICKSTART_* variables pass through to the quickstart.

set -euo pipefail

die() { printf 'pilot quickstart: %s\n' "$*" >&2; exit 1; }

REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd -P)"
TAG="${PIDASH_PILOT_TAG:-pilot-$(git -C "$REPO" rev-parse --short=12 HEAD)}"
[[ "$TAG" =~ ^pilot-[A-Za-z0-9._-]+$ ]] || die "image tag must start with pilot- (got '$TAG')"

PORT=8080
args=("$@")
for ((i = 0; i < ${#args[@]}; i++)); do
  [ "${args[$i]}" = "--port" ] && [ $((i + 1)) -lt ${#args[@]} ] && PORT="${args[$((i + 1))]}"
done

docker image inspect "airepublic/pi-dash-aio-community:$TAG" > /dev/null 2>&1 \
  || die "image airepublic/pi-dash-aio-community:$TAG is not on this machine; build it first: deployments/pilot/build-images.sh $REPO $TAG"

# Compose reads these from the environment; they win over the env file.
export APP_RELEASE="$TAG"
export PI_DASH_HTTP_PORT="$PORT"
export PIDASH_QUICKSTART_COMPOSE="$REPO/deployments/aio/community/docker-compose.yml"
exec bash "$REPO/setup.sh" quickstart "$@"

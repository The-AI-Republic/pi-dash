#!/bin/bash
# Copyright (c) Pi Dash contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.
#
# Run a Django management command inside the pilot install's aio container.
#
#   deployments/pilot/manage.sh rotate_setup_proof
#   deployments/pilot/manage.sh check_readiness
#
# Gets a terminal when this one is interactive (rotate_setup_proof prints the
# setup proof only to a terminal), and none otherwise.
# Environment: as deployments/pilot/quickstart.sh (PIDASH_PILOT_TAG,
# PIDASH_QUICKSTART_PROJECT, PIDASH_QUICKSTART_HOME, PI_DASH_HTTP_PORT).

set -euo pipefail

REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd -P)"
PROJECT="${PIDASH_QUICKSTART_PROJECT:-pidash-quickstart}"
QS_HOME="${PIDASH_QUICKSTART_HOME:-${XDG_DATA_HOME:-$HOME/.local/share}/pidash/quickstart}"
export APP_RELEASE="${PIDASH_PILOT_TAG:-pilot-$(git -C "$REPO" rev-parse --short=12 HEAD)}"
export PI_DASH_HTTP_PORT="${PI_DASH_HTTP_PORT:-8080}"

tty=(-T)
[ -t 0 ] && [ -t 1 ] && tty=()
exec docker compose -p "$PROJECT" -f "$REPO/deployments/aio/community/docker-compose.yml" \
  --env-file "$QS_HOME/pidash.env" exec ${tty[@]+"${tty[@]}"} aio \
  bash -c 'cd /app && export $(grep -v "^#" pi_dash.env | xargs) && cd backend && exec python manage.py "$@"' _ "$@"

#!/bin/bash
# Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.
#
# Container health check. Healthy only when the database answers, every
# migration is applied, the cache answers and the API serves HTTP. Supervisor
# starts the migrator first but does not wait for it to finish, so process
# state alone cannot say the instance is ready. Each run checks afresh, so the
# container turns healthy as soon as a failed migration is fixed and rerun.
set -e

# start.sh has written the final settings here; load them the same way it does.
cd /app
export $(grep -v '^#' pi_dash.env | xargs)

cd /app/backend
set +e
output=$(python manage.py check_readiness --http "http://localhost:3004/" 2>&1)
status=$?
set -e
if [ $status -ne 0 ] && grep -q "Unknown command" <<< "$output"; then
    # A backend image older than check_readiness (the Dockerfile's default
    # PI_DASH_VERSION can be one): same migration and HTTP checks, stock tools.
    python manage.py migrate --check > /dev/null 2>&1 || { echo "not ready: unapplied migrations"; exit 1; }
    python -c "import urllib.request; urllib.request.urlopen('http://localhost:3004/', timeout=5)" > /dev/null 2>&1 \
        || { echo "not ready: API is not answering HTTP"; exit 1; }
    echo "ready"
    exit 0
fi
echo "$output"
exit $status

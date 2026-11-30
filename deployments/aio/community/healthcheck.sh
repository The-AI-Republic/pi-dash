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
exec python manage.py check_readiness --http "http://localhost:3004/"

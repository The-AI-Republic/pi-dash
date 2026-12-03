#!/bin/bash
# Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.
#
# Container health check. Healthy only when the database answers, every
# migration is applied and the API serves HTTP. start.sh migrates before
# supervisord starts, but process state alone cannot say the instance is
# ready. Each run checks afresh, so the container turns healthy as soon as a
# failed migration is fixed and rerun.
#
# The checks are the Rust API's own (NEWPIDASH-383): `pidash-api ops
# check_migrations` is the read-only probe the api entrypoint gates on
# (NEWPIDASH-378), and /healthz is what `serve` answers once it is up.
set -e

# start.sh has written the final settings here; load them the same way it does.
cd /app
export $(grep -v '^#' pi_dash.env | xargs)

set +e
output=$(pidash-api ops check_migrations 2>&1)
status=$?
set -e
if [ $status -ne 0 ]; then
    echo "not ready: $(tail -n 1 <<< "$output")"
    exit 1
fi
if ! curl -fsS -o /dev/null --max-time 5 "http://localhost:3004/healthz"; then
    echo "not ready: API is not answering HTTP"
    exit 1
fi
echo "ready"

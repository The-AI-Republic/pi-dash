#!/bin/bash
# Copyright (c) Open Dash contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.
#
# The AIO bundle with no external services: boots its PostgreSQL, Valkey,
# RabbitMQ and MinIO, checks the bucket bootstrap (twice, it must be
# idempotent), then runs storage_roundtrip.py: a browser POST upload and a
# signed GET on the canonical loopback origin and through a forwarded port.
#
# With AIO_E2E_RELEASE=<tag> the airepublic/open-dash-aio-community:<tag>
# image is booted too and its own proxy serves the origin. Without it, the
# shipped apps/proxy/Caddyfile.aio.ce runs in caddy:2.10.0 on the bundle's
# network instead (e2e.override.yml).
#
# Needs Docker with Compose v2 and the backend's Python requirements.
# Run: bash deployments/aio/community/tests/e2e.sh
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../../../.." && pwd)
project="pidash-aio-e2e-$$"
port=${PI_DASH_HTTP_PORT:-18080}
minio_port=${E2E_MINIO_PORT:-19000}
workdir=$(mktemp -d)
chmod 700 "$workdir"
env_file="$workdir/.env"

# Throwaway secrets from the OS random source, in an owner-only file.
(
    umask 077
    {
        echo "APP_RELEASE=${AIO_E2E_RELEASE:-unused}"
        echo "PI_DASH_HTTP_PORT=$port"
        echo "E2E_MINIO_PORT=$minio_port"
        for key in SECRET_KEY LIVE_SERVER_SECRET_KEY POSTGRES_PASSWORD AWS_SECRET_ACCESS_KEY; do
            echo "$key=$(od -An -N32 -tx1 /dev/urandom | tr -d ' \n')"
        done
        echo "ASSISTANT_ENCRYPTION_KEY=$(head -c 32 /dev/urandom | base64 | tr '+/' '-_')"
    } > "$env_file"
)

compose() {
    docker compose -p "$project" --env-file "$env_file" \
        -f "$root/deployments/aio/community/docker-compose.yml" \
        -f "$here/e2e.override.yml" "$@"
}

cleanup() {
    compose --profile standin down -v > /dev/null 2>&1 || true
    rm -rf "$workdir"
}
trap cleanup EXIT

fail() {
    echo "::error::$1"
    compose --profile standin logs --tail 60 || true
    exit 1
}

echo "::group::dependencies and bucket bootstrap"
compose up -d --wait open-dash-db open-dash-redis open-dash-minio || fail "dependencies did not become healthy"
for run in 1 2; do
    compose up --exit-code-from open-dash-bucket open-dash-bucket || fail "bucket bootstrap run $run failed"
done
echo "PASS dependencies healthy, bucket bootstrap ran twice"
echo "::endgroup::"

if [ -n "${AIO_E2E_RELEASE:-}" ]; then
    echo "::group::AIO $AIO_E2E_RELEASE"
    compose up -d aio
    origin_service=aio
else
    echo "::group::shipped AIO Caddyfile (no AIO image given)"
    compose --profile standin up -d proxy-under-test
    origin_service=proxy-under-test
fi
# The origin answers once the proxy is up (and, with the image, the API).
# The stand-in has no web bundle, so any HTTP status from it means "up";
# the image must answer the API with a 2xx.
if [ "$origin_service" = aio ]; then
    probe="http://localhost:$port/api/instances/"
    answers() { curl -fsS -o /dev/null "$probe"; }
else
    probe="http://localhost:$port/"
    answers() { [ "$(curl -sS -o /dev/null -w '%{http_code}' "$probe" 2>/dev/null)" != 000 ]; }
fi
for _ in $(seq 1 150); do
    if answers; then break; fi
    sleep 2
done
answers || fail "$origin_service did not answer on $probe"
echo "PASS $origin_service answers on http://localhost:$port"
echo "::endgroup::"

echo "::group::browser upload and signed download"
secret=$(grep '^AWS_SECRET_ACCESS_KEY=' "$env_file" | cut -d= -f2)
USE_MINIO=1 AWS_REGION=us-east-1 AWS_ACCESS_KEY_ID=open-dash-aio AWS_SECRET_ACCESS_KEY="$secret" \
    AWS_S3_BUCKET_NAME=uploads AWS_S3_ENDPOINT_URL="http://127.0.0.1:$minio_port" ALLOWED_HOSTS=localhost \
    python "$here/storage_roundtrip.py" --origin "http://localhost:$port" --loopback-redirect || fail "storage round trip failed"
echo "::endgroup::"

#!/usr/bin/env bash
# Copyright (c) Open Dash contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.
#
# Run the end-to-end journey suite against a disposable local stack:
# private scratch Postgres, private Redis, private MinIO (file uploads),
# the Django fallback upstream, `pidash-api serve` (every PIDASH_RUST_*
# flag on), the built web app (served from the target checkout's
# dist/web), and then the journeys themselves on the web app
# (Playwright), the CLI and — through JOURNEY_EXTRA_JOURNEY_CMD — any
# additional client such as an MCP client.
#
# Usage:
#   rust-api/scripts/journey-run.sh
#
# The suite lives in this checkout. It tests the checkout named by
# JOURNEY_TARGET_REPO (default: this checkout), so the same suite can run
# against a `main` build and a `new_bk_dev` build by pointing it at the
# two checkouts (or their prebuilt binaries).
#
# See rust-api/docs/journey.md for the full contract.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
RUST_API_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"
SUITE_REPO="$(cd "$RUST_API_DIR/.." && pwd)"
TARGET_REPO="${JOURNEY_TARGET_REPO:-$SUITE_REPO}"
TARGET_REPO="$(cd "$TARGET_REPO" && pwd)"
SUITE_WEB_DIR="$SUITE_REPO/apps/web_new"
TARGET_WEB_DIR="$TARGET_REPO/apps/web_new"

usage() {
  cat <<'EOF'
Usage: rust-api/scripts/journey-run.sh

Runs the web, CLI and optional extra-client journeys against a throwaway
local stack and prints one JOURNEY_RESULT line per journey.

Environment overrides:
  JOURNEY_TARGET_REPO       checkout to build/serve (default: this checkout)
  JOURNEY_API_BIN           API binary (default <target>/rust-api/target/debug/pidash-api)
  JOURNEY_CLI_BIN           CLI binary (default <target>/target/debug/pidash)
  JOURNEY_MIGRATE_BIN       migrator binary; runs `<bin> up` (default: `pidash-api migrate up`)
  JOURNEY_MIGRATE_CMD       shell command for the migrate step (overrides JOURNEY_MIGRATE_BIN)
  JOURNEY_EXTRA_FLAGS       space-separated KEY=VALUE (or KEY) env entries added to the API server
  JOURNEY_EXTRA_JOURNEY_CMD shell command run as an extra surface after web and CLI
  JOURNEY_SKIP_WEB          set to 1 to skip the Playwright surface
  JOURNEY_SKIP_CLI          set to 1 to skip the CLI surface
  JOURNEY_REBUILD_WEB       set to 1 to rebuild dist/web even if present
  JOURNEY_KEEP              set to 1 to keep the run directory (logs) on exit
  JOURNEY_RESULTS_FILE      copy the JOURNEY_RESULT lines to this file
  JOURNEY_PYTHON            Python with Django + contract-test dependencies
  CONTRACT_PG_ADMIN_URL     existing Postgres server (own scratch DB only)
  CONTRACT_PG_BINDIR        directory holding initdb/pg_ctl
  JOURNEY_S3_ENDPOINT_URL   existing S3 endpoint instead of a MinIO container
  JOURNEY_S3_BUCKET         bucket name (default parity19-assets, the
                            bucket the web e2e server proxies at /parity19-assets)
EOF
}

case "${1:-}" in
  -h|--help) usage; exit 0 ;;
  "") ;;
  *) echo "journey-run: unexpected argument: $1 (see --help)" >&2; exit 2 ;;
esac

die() {
  echo "journey-run: $*" >&2
  exit 1
}

check_python() {
  "$1" -c 'import django, psycopg, httpx, redis, boto3, requests' >/dev/null 2>&1
}

PYTHON_BIN=""
if [ -n "${JOURNEY_PYTHON:-}" ]; then
  check_python "$JOURNEY_PYTHON" || die "JOURNEY_PYTHON cannot import django, psycopg, httpx, redis, boto3, requests"
  PYTHON_BIN="$JOURNEY_PYTHON"
else
  for candidate in python3 python3.12 "$SUITE_REPO/.venv/bin/python" "$SUITE_REPO/rust-api/contract-tests/.venv/bin/python"; do
    if command -v "$candidate" >/dev/null 2>&1 || [ -x "$candidate" ]; then
      if check_python "$candidate"; then
        PYTHON_BIN="$candidate"
        break
      fi
    fi
  done
fi
[ -n "$PYTHON_BIN" ] || die "no Python found with django, psycopg, httpx, redis, boto3 and requests (set JOURNEY_PYTHON)"

API_BIN="${JOURNEY_API_BIN:-$TARGET_REPO/rust-api/target/debug/pidash-api}"
if [ ! -x "$API_BIN" ]; then
  echo "journey-run: API binary missing at $API_BIN; building it from $TARGET_REPO"
  (cd "$TARGET_REPO/rust-api" && cargo build --bin pidash-api) || die "cargo build --bin pidash-api failed"
fi
[ -x "$API_BIN" ] || die "API binary not found at $API_BIN"

CLI_BIN="${JOURNEY_CLI_BIN:-$TARGET_REPO/target/debug/pidash}"
if [ ! -x "$CLI_BIN" ] && [ "${JOURNEY_SKIP_CLI:-0}" != "1" ]; then
  echo "journey-run: CLI binary missing at $CLI_BIN; building it from $TARGET_REPO"
  (cd "$TARGET_REPO" && cargo build --bin pidash) || die "cargo build --bin pidash failed"
fi

# --- Run state and cleanup ---------------------------------------------------

TMP_BASE="${TMPDIR:-/tmp}"
RUN_DIR="$(mktemp -d "${TMP_BASE%/}/pidash-journey.XXXXXX")"
LOG_DIR="$RUN_DIR/logs"
mkdir -p "$LOG_DIR" "$RUN_DIR/tmp" "$RUN_DIR/pycache" "$RUN_DIR/cache" "$RUN_DIR/config" "$RUN_DIR/redis"

RUN_TOKEN="$(od -An -N4 -tx1 /dev/urandom 2>/dev/null | tr -d ' \n' || true)"
[ -n "$RUN_TOKEN" ] || RUN_TOKEN="$(printf '%04x%04x' "$$" "$RANDOM")"
DB_NAME="pidash_jr_$$_${RUN_TOKEN}"
S3_BUCKET="${JOURNEY_S3_BUCKET:-parity19-assets}"

CLEANED=0
API_PID=""
LIVE_PID=""
DJANGO_PID=""
WEB_PID=""
REDIS_PID=""
REDIS_CONTAINER=""
PG_STARTED=0
PG_DATA=""
PG_BIN=""
PG_ADMIN_URL=""
S3_CONTAINER=""
S3_OWNED=0
CHILD_PIDS=()

pid_running() {
  local pid="$1" stat
  stat="$(ps -o stat= -p "$pid" 2>/dev/null | tr -d '[:space:]' || true)"
  [ -n "$stat" ] || return 1
  case "$stat" in
    Z*) return 1 ;;
    *) return 0 ;;
  esac
}

stop_pid() {
  local pid="$1" i
  [ -n "$pid" ] || return 0
  if ! pid_running "$pid"; then
    wait "$pid" 2>/dev/null || true
    return 0
  fi
  kill -TERM "$pid" 2>/dev/null || true
  for i in $(seq 1 50); do
    if ! pid_running "$pid"; then
      wait "$pid" 2>/dev/null || true
      return 0
    fi
    sleep 0.1
  done
  kill -KILL "$pid" 2>/dev/null || true
  wait "$pid" 2>/dev/null || true
}

run_py() {
  env -i "PATH=$PATH" "HOME=$HOME" "LANG=${LANG:-C.UTF-8}" "$PYTHON_BIN" "$@"
}

db_helper() {
  run_py - "$@" <<'PY'
import re
import sys
import urllib.parse

import psycopg

action = sys.argv[1]
admin_url = sys.argv[2]


def with_db(url, name):
    parts = urllib.parse.urlsplit(url)
    if parts.scheme not in ("postgresql", "postgres"):
        raise SystemExit("CONTRACT_PG_ADMIN_URL must be a postgresql:// URL")
    return urllib.parse.urlunsplit((parts.scheme, parts.netloc, "/" + name, parts.query, parts.fragment))


def redact(url):
    parts = urllib.parse.urlsplit(url)
    userinfo, sep, hostpart = parts.netloc.rpartition("@")
    if sep:
        user, colon, _password = userinfo.partition(":")
        userinfo = user + (":***" if colon else "")
        netloc = userinfo + "@" + hostpart
    else:
        netloc = parts.netloc
    return urllib.parse.urlunsplit((parts.scheme, netloc, parts.path, parts.query, parts.fragment))


def check_name(name):
    if not re.fullmatch(r"[a-z_][a-z0-9_]*", name):
        raise SystemExit(f"unsafe scratch database name: {name!r}")


if action == "redact":
    print(redact(admin_url))
    raise SystemExit(0)

name = sys.argv[3]
check_name(name)

if action == "create":
    with psycopg.connect(admin_url, autocommit=True, connect_timeout=15) as conn:
        conn.execute(f'CREATE DATABASE "{name}"')
    print(with_db(admin_url, name))
elif action == "drop":
    with psycopg.connect(admin_url, autocommit=True, connect_timeout=15) as conn:
        try:
            conn.execute(f'DROP DATABASE IF EXISTS "{name}" WITH (FORCE)')
        except psycopg.Error:
            conn.execute(
                "SELECT pg_terminate_backend(pid) FROM pg_stat_activity "
                "WHERE datname = %s AND pid <> pg_backend_pid()",
                (name,),
            )
            conn.execute(f'DROP DATABASE IF EXISTS "{name}"')
else:
    raise SystemExit(f"unknown db helper action: {action}")
PY
}

cleanup() {
  [ "$CLEANED" = 1 ] && return 0
  CLEANED=1
  set +e
  trap '' INT TERM HUP
  trap - EXIT

  for pid in "$WEB_PID" "$API_PID" "$LIVE_PID" "$DJANGO_PID"; do
    stop_pid "$pid"
  done
  if [ -n "$PG_ADMIN_URL" ] && [ -n "${DB_NAME:-}" ]; then
    if ! db_helper drop "$PG_ADMIN_URL" "$DB_NAME" >/dev/null 2>&1; then
      echo "journey-run: warning: could not drop scratch database $DB_NAME" >&2
    fi
  fi
  if [ "$PG_STARTED" = 1 ] && [ -n "$PG_DATA" ] && [ -n "$PG_BIN" ] && [ -f "$PG_DATA/postmaster.pid" ]; then
    "$PG_BIN/pg_ctl" -D "$PG_DATA" -m fast -w -t 30 stop >/dev/null 2>&1 \
      || "$PG_BIN/pg_ctl" -D "$PG_DATA" -m immediate -w -t 30 stop >/dev/null 2>&1 \
      || true
    PG_STARTED=0
  fi
  stop_pid "$REDIS_PID"
  if [ -n "$REDIS_CONTAINER" ]; then
    docker rm -f "$REDIS_CONTAINER" >/dev/null 2>&1 || true
  fi
  if [ "$S3_OWNED" = 1 ] && [ -n "$S3_CONTAINER" ]; then
    docker rm -f "$S3_CONTAINER" >/dev/null 2>&1 || true
  fi
  if [ "${#CHILD_PIDS[@]}" -gt 0 ]; then
    local p
    for p in "${CHILD_PIDS[@]}"; do
      stop_pid "$p"
    done
  fi
  if [ -n "$RUN_DIR" ] && [ -d "$RUN_DIR" ]; then
    if [ "${JOURNEY_KEEP:-0}" = "1" ]; then
      echo "journey-run: kept run directory $RUN_DIR" >&2
    else
      rm -rf "$RUN_DIR"
    fi
  fi
}

trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
trap 'exit 129' HUP

# --- Ports -------------------------------------------------------------------

PORT_POOL_PY='
import socket, sys
n = int(sys.argv[1])
socks = []
ports = []
for _ in range(n):
    s = socket.socket()
    s.bind(("127.0.0.1", 0))
    socks.append(s)
    ports.append(str(s.getsockname()[1]))
print(" ".join(ports))
'
PORT_POOL_OUT="$("$PYTHON_BIN" -c "$PORT_POOL_PY" 7)" || die "could not allocate local ports"
read -r -a PORT_POOL <<< "$PORT_POOL_OUT"
[ "${#PORT_POOL[@]}" -ge 7 ] || die "could not allocate local ports"
PG_PORT="${PORT_POOL[0]}"
REDIS_PORT="${PORT_POOL[1]}"
DJ_PORT="${PORT_POOL[2]}"
API_PORT="${PORT_POOL[3]}"
WEB_PORT="${PORT_POOL[4]}"
S3_PORT="${PORT_POOL[5]}"
LIVE_PORT="${PORT_POOL[6]}"

API_URL="http://127.0.0.1:$API_PORT"
DJ_URL="http://127.0.0.1:$DJ_PORT"
WEB_URL="http://127.0.0.1:$WEB_PORT"
LIVE_URL="http://127.0.0.1:$LIVE_PORT"
S3_ENDPOINT=""
S3_PROXY_PORT="$S3_PORT"
if [ -n "${JOURNEY_S3_ENDPOINT_URL:-}" ]; then
  S3_ENDPOINT="$JOURNEY_S3_ENDPOINT_URL"
  S3_PARTS="$("$PYTHON_BIN" -c '
import sys
from urllib.parse import urlsplit

url = urlsplit(sys.argv[1])
if url.scheme not in ("http", "https") or not url.hostname:
    raise SystemExit(1)
port = url.port or (443 if url.scheme == "https" else 80)
print(url.scheme, url.hostname, port)
' "$S3_ENDPOINT")" || die "JOURNEY_S3_ENDPOINT_URL must be an http(s) URL"
  read -r S3_SCHEME S3_HOST S3_PROXY_PORT <<< "$S3_PARTS"
  case "$S3_HOST" in
    localhost|127.0.0.1|::1) ;;
    *) echo "journey-run: warning: JOURNEY_S3_ENDPOINT_URL host $S3_HOST is not loopback; the web e2e server proxies /parity19-assets to localhost:$S3_PROXY_PORT" >&2 ;;
  esac
  if [ "$S3_SCHEME" != "http" ]; then
    echo "journey-run: warning: JOURNEY_S3_ENDPOINT_URL is not plain http; the web e2e /parity19-assets proxy speaks http to localhost:$S3_PROXY_PORT" >&2
  fi
else
  S3_ENDPOINT="http://127.0.0.1:$S3_PORT"
fi

wait_tcp() {
  local host="$1" port="$2" pid="$3" attempts="$4" i
  for i in $(seq 1 "$attempts"); do
    if timeout 1 bash -c "exec 3<>/dev/tcp/$host/$port" >/dev/null 2>&1; then
      return 0
    fi
    if [ -n "$pid" ] && ! pid_running "$pid"; then
      return 1
    fi
    sleep 0.25
  done
  return 1
}

tail_log() {
  local file="$1"
  if [ -n "$file" ] && [ -f "$file" ]; then
    echo "journey-run: last lines of $file" >&2
    tail -n 40 "$file" >&2 || true
  fi
}

# --- Private services --------------------------------------------------------

start_postgres() {
  if [ -n "${CONTRACT_PG_ADMIN_URL:-}" ]; then
    PG_ADMIN_URL="$CONTRACT_PG_ADMIN_URL"
    echo "journey-run: using the existing Postgres server from CONTRACT_PG_ADMIN_URL (own scratch database only)"
    return 0
  fi
  local bindir="${CONTRACT_PG_BINDIR:-}"
  if [ -z "$bindir" ] && command -v pg_config >/dev/null 2>&1; then
    bindir="$(pg_config --bindir 2>/dev/null || true)"
  fi
  if [ -z "$bindir" ] || [ ! -x "$bindir/initdb" ]; then
    if command -v initdb >/dev/null 2>&1; then
      bindir="$(dirname "$(command -v initdb)")"
    fi
  fi
  if [ -z "$bindir" ] || [ ! -x "$bindir/initdb" ]; then
    bindir="$(ls -d /usr/lib/postgresql/*/bin 2>/dev/null | sort -V | tail -n 1 || true)"
  fi
  [ -n "$bindir" ] && [ -x "$bindir/initdb" ] && [ -x "$bindir/pg_ctl" ] \
    || die "no PostgreSQL server binaries found; install PostgreSQL or set CONTRACT_PG_BINDIR / CONTRACT_PG_ADMIN_URL"

  PG_BIN="$bindir"
  PG_DATA="$RUN_DIR/pgdata"
  mkdir -p "$RUN_DIR/pgsock"
  echo "journey-run: starting a private Postgres cluster"
  if ! env -i "PATH=$PATH" "HOME=$HOME" "LANG=${LANG:-C.UTF-8}" "TZ=UTC" \
    "$PG_BIN/initdb" -D "$PG_DATA" -U postgres --auth=trust --no-sync --encoding=UTF8 \
    >"$LOG_DIR/initdb.log" 2>&1; then
    tail_log "$LOG_DIR/initdb.log"
    die "initdb failed"
  fi
  if ! env -i "PATH=$PATH" "HOME=$HOME" "LANG=${LANG:-C.UTF-8}" "TZ=UTC" \
    "$PG_BIN/pg_ctl" -D "$PG_DATA" -l "$LOG_DIR/postgres.log" \
    -o "-p $PG_PORT -k $RUN_DIR/pgsock -c listen_addresses=127.0.0.1 -c fsync=off -c full_page_writes=off" \
    -w -t 60 start >/dev/null 2>&1; then
    tail_log "$LOG_DIR/postgres.log"
    die "private Postgres failed to start"
  fi
  PG_STARTED=1
  PG_ADMIN_URL="postgresql://postgres@127.0.0.1:$PG_PORT/postgres"
}

redis_server_supported() {
  local bin="$1" version major minor
  version="$("$bin" --version 2>/dev/null | sed -n 's/.* v=\([0-9][0-9]*\)\.\([0-9][0-9]*\).*/\1.\2/p' | head -n 1)"
  [ -n "$version" ] || return 1
  major="${version%%.*}"
  minor="${version#*.}"
  [ "$major" -gt 7 ] || { [ "$major" -eq 7 ] && [ "$minor" -ge 2 ]; }
}

start_redis() {
  local redis_bin="" version=""
  if command -v redis-server >/dev/null 2>&1; then
    redis_bin="$(command -v redis-server)"
    version="$("$redis_bin" --version 2>/dev/null || true)"
  fi
  if [ -n "$redis_bin" ] && redis_server_supported "$redis_bin"; then
    echo "journey-run: starting a private Redis server"
    env -i "PATH=$PATH" "HOME=$HOME" "LANG=${LANG:-C.UTF-8}" \
      "$redis_bin" --bind 127.0.0.1 --port "$REDIS_PORT" --save "" --appendonly no \
      --dir "$RUN_DIR/redis" --logfile "$LOG_DIR/redis.log" --daemonize no \
      >/dev/null 2>&1 &
    REDIS_PID=$!
    CHILD_PIDS+=("$REDIS_PID")
    wait_tcp 127.0.0.1 "$REDIS_PORT" "$REDIS_PID" 120 || {
      tail_log "$LOG_DIR/redis.log"
      die "private Redis failed to start"
    }
    return 0
  fi
  command -v docker >/dev/null 2>&1 \
    || die "redis-server 7.2+ (or Docker for a redis:7 container) is required for the run's private Redis; ${version:-redis-server not found on PATH}"
  local image="${CONTRACT_REDIS_IMAGE:-redis:7}"
  local container="pidash-jr-redis-$$-$RUN_TOKEN"
  echo "journey-run: starting a private Redis container ($image)"
  if ! docker run -d --name "$container" -p "127.0.0.1:$REDIS_PORT:6379" "$image" \
    redis-server --save "" --appendonly no >"$LOG_DIR/redis-container.log" 2>&1; then
    tail_log "$LOG_DIR/redis-container.log"
    die "could not start the private Redis container"
  fi
  REDIS_CONTAINER="$container"
  wait_tcp 127.0.0.1 "$REDIS_PORT" "" 120 || {
    docker logs "$REDIS_CONTAINER" >&2 2>&1 || true
    die "private Redis container failed to start"
  }
}

start_s3() {
  [ -n "${JOURNEY_S3_ENDPOINT_URL:-}" ] && return 0
  command -v docker >/dev/null 2>&1 \
    || die "docker is required for the MinIO file-upload endpoint; start an endpoint and set JOURNEY_S3_ENDPOINT_URL"
  S3_CONTAINER="pidash-jr-s3-$$-$RUN_TOKEN"
  local image="${JOURNEY_S3_IMAGE:-minio/minio:latest}"
  echo "journey-run: starting a private MinIO container"
  if ! docker run -d --rm --name "$S3_CONTAINER" \
    -p "127.0.0.1:$S3_PORT:9000" \
    -e MINIO_ROOT_USER=minioadmin -e MINIO_ROOT_PASSWORD=minioadmin \
    "$image" server /data --address :9000 \
    >"$LOG_DIR/s3-container.log" 2>&1; then
    S3_CONTAINER=""
    tail_log "$LOG_DIR/s3-container.log"
    die "could not start the MinIO container"
  fi
  S3_OWNED=1
  local i
  for i in $(seq 1 120); do
    if env -i "PATH=$PATH" "HOME=$HOME" "LANG=${LANG:-C.UTF-8}" \
      "$PYTHON_BIN" -c 'import sys, urllib.request; r = urllib.request.urlopen(sys.argv[1], timeout=2); sys.exit(0 if r.status == 200 else 1)' \
      "$S3_ENDPOINT/minio/health/live" >/dev/null 2>&1; then
      break
    fi
    if ! docker inspect "$S3_CONTAINER" >/dev/null 2>&1; then
      tail_log "$LOG_DIR/s3-container.log"
      die "MinIO container exited before becoming ready"
    fi
    sleep 0.5
  done
  env -i "PATH=$PATH" "HOME=$HOME" "LANG=${LANG:-C.UTF-8}" \
    "AWS_ACCESS_KEY_ID=minioadmin" "AWS_SECRET_ACCESS_KEY=minioadmin" \
    "AWS_ENDPOINT_URL=$S3_ENDPOINT" "AWS_DEFAULT_REGION=us-east-1" \
    "$PYTHON_BIN" - "$S3_BUCKET" <<'PY' || die "could not create the MinIO bucket"
import sys
import boto3

bucket = sys.argv[1]
client = boto3.client("s3")
try:
    client.create_bucket(Bucket=bucket)
except client.exceptions.BucketAlreadyOwnedByYou:
    pass
PY
}

start_postgres
start_redis
start_s3

# --- Database, migrate, seed -------------------------------------------------

DB_URL="$(db_helper create "$PG_ADMIN_URL" "$DB_NAME")" || die "could not create the scratch database"
echo "journey-run: DATABASE_URL target before migrate: $(db_helper redact "$DB_URL")"

S3_ENV=(
  "USE_MINIO=1"
  "AWS_ACCESS_KEY_ID=minioadmin"
  "AWS_SECRET_ACCESS_KEY=minioadmin"
  "AWS_S3_BUCKET_NAME=$S3_BUCKET"
  "AWS_STORAGE_BUCKET_NAME=$S3_BUCKET"
  "AWS_REGION=us-east-1"
  "AWS_S3_ENDPOINT_URL=$S3_ENDPOINT"
)

BASE_ENV=(
  "PATH=$PATH"
  "HOME=$HOME"
  "LANG=${LANG:-C.UTF-8}"
  "LC_ALL=${LC_ALL:-C.UTF-8}"
  "TZ=UTC"
  "PGTZ=UTC"
  "TMPDIR=$RUN_DIR/tmp"
  "PYTHONPYCACHEPREFIX=$RUN_DIR/pycache"
  "XDG_CACHE_HOME=$RUN_DIR/cache"
  "XDG_CONFIG_HOME=$RUN_DIR/config"
  "REDIS_URL=redis://127.0.0.1:$REDIS_PORT/0"
  "AMQP_URL=redis://127.0.0.1:$REDIS_PORT/1"
  "CELERY_BROKER_URL=redis://127.0.0.1:$REDIS_PORT/1"
  "RABBITMQ_HOST=127.0.0.1"
  "RABBITMQ_PORT=1"
  "RABBITMQ_USER=pi_dash"
  "RABBITMQ_PASSWORD=pi_dash"
  "RABBITMQ_VHOST=pi_dash"
  "EMAIL_HOST=localhost"
  "API_KEY_RATE_LIMIT=100000/minute"
  "SECRET_KEY=journey-fixed-secret"
  "CONTRACT_SECRET_KEY=journey-fixed-secret"
  "CONTRACT_DJANGO_SECRET_KEY=journey-fixed-secret"
  "LLM_API_KEY=dummy-journey-key"
  "GITHUB_APP_PRIVATE_KEY=dummy-private-key"
  "GITHUB_APP_WEBHOOK_SECRET=journey-webhook-secret"
  "GITHUB_APP_CLIENT_SECRET=dummy-client-secret"
  "ASSISTANT_CRYPTO_BACKEND=fernet"
  "ASSISTANT_ENCRYPTION_KEY=-k26Q_XWFtfq5jzJTSUY483-H3-wrdJ67w2kQgLDmlU="
  "ASSISTANT_BLOCK_PRIVATE_URLS=True"
  "ENABLE_DRF_SPECTACULAR=1"
  "NO_PROXY=127.0.0.1,localhost"
  "${S3_ENV[@]}"
  "DATABASE_URL=$DB_URL"
  "MIGRATOR_DATABASE_URL=$DB_URL"
  "DJANGO_SETTINGS_MODULE=pi_dash.settings.test"
  "WEB_URL=$WEB_URL"
  "APP_BASE_URL=$WEB_URL"
  "SPACE_BASE_URL=$WEB_URL"
  "LIVE_BASE_URL=$LIVE_URL"
  "LIVE_BASE_PATH=/live/"
  "DJANGO_BASE_URL=$DJ_URL"
  "RUST_BASE_URL=$API_URL"
  "BASE_URL=$API_URL"
)
for suffix in WEB APP ASSISTANT LOOP PROMPTING SPACE LICENSE RUNNER_WEB API_V1 RUNNER AUTH; do
  BASE_ENV+=("PIDASH_RUST_${suffix}=1")
done

echo "journey-run: migrating $DB_NAME"
if [ -n "${JOURNEY_MIGRATE_CMD:-}" ]; then
  if ! env -i "${BASE_ENV[@]}" \
    "JOURNEY_TARGET_REPO=$TARGET_REPO" "JOURNEY_SUITE_REPO=$SUITE_REPO" \
    bash -c "$JOURNEY_MIGRATE_CMD" >"$LOG_DIR/migrate.log" 2>&1; then
    tail_log "$LOG_DIR/migrate.log"
    die "journey migrate command failed"
  fi
elif [ -n "${JOURNEY_MIGRATE_BIN:-}" ]; then
  if ! env -i "${BASE_ENV[@]}" "$JOURNEY_MIGRATE_BIN" up >"$LOG_DIR/migrate.log" 2>&1; then
    tail_log "$LOG_DIR/migrate.log"
    die "journey migrate failed"
  fi
else
  if ! env -i "${BASE_ENV[@]}" "$API_BIN" migrate up >"$LOG_DIR/migrate.log" 2>&1; then
    tail_log "$LOG_DIR/migrate.log"
    die "pidash-api migrate up failed"
  fi
fi

SEED_FILE="$RUN_DIR/seed.json"
SEED_PASSWORD="journey-pass-${RUN_TOKEN}"
API_TOKEN="pi_dash_api_journey_${RUN_TOKEN}"
if ! env -i "${BASE_ENV[@]}" "JOURNEY_SEED_FILE=$SEED_FILE" "JOURNEY_TARGET_REPO=$TARGET_REPO" \
  "JOURNEY_PASSWORD=$SEED_PASSWORD" "JOURNEY_SEED_API_TOKEN=$API_TOKEN" \
  "$PYTHON_BIN" "$SCRIPT_DIR/journey/seed.py" >"$LOG_DIR/seed.log" 2>&1; then
  tail_log "$LOG_DIR/seed.log"
  die "journey seed failed"
fi
cat "$LOG_DIR/seed.log"

world() {
  "$PYTHON_BIN" -c 'import json,sys; print(json.load(open(sys.argv[1]))[sys.argv[2]])' "$SEED_FILE" "$1"
}
WS_SLUG="$(world workspace_slug)"
EMAIL="$(world email)"
PASSWORD_VALUE="$SEED_PASSWORD"
MEMBER_NAME="$(world member_name)"
PROJECT_ID="$(world project_id)"
PROJECT_IDENTIFIER="$(world project_identifier)"
OTHER_PROJECT_IDENTIFIER="$(world other_project_identifier)"

# --- Services ----------------------------------------------------------------

start_live_stub() {
  local log="$LOG_DIR/live.log"
  ( exec env -i "PATH=$PATH" "HOME=$HOME" "LANG=${LANG:-C.UTF-8}" \
    "$PYTHON_BIN" "$SCRIPT_DIR/journey/live_stub.py" --bind "127.0.0.1:$LIVE_PORT" ) >"$log" 2>&1 &
  LIVE_PID=$!
  CHILD_PIDS+=("$LIVE_PID")
  if ! wait_tcp 127.0.0.1 "$LIVE_PORT" "$LIVE_PID" 60; then
    tail_log "$log"
    die "live-document stub did not start"
  fi
}

start_django() {
  local log="$LOG_DIR/django.log"
  ( cd "$TARGET_REPO/apps/api" && exec env -i "${BASE_ENV[@]}" \
    "HTTP_PROXY=" "$PYTHON_BIN" manage.py runserver "127.0.0.1:$DJ_PORT" --noreload ) >"$log" 2>&1 &
  DJANGO_PID=$!
  CHILD_PIDS+=("$DJANGO_PID")
  if ! wait_tcp 127.0.0.1 "$DJ_PORT" "$DJANGO_PID" 240; then
    tail_log "$log"
    die "Django upstream did not start"
  fi
}

start_api() {
  local log="$LOG_DIR/api.log"
  local -a env=(
    "${BASE_ENV[@]}"
    "PIDASH_DJANGO_UPSTREAM=$DJ_URL"
  )
  if [ -n "${JOURNEY_EXTRA_FLAGS:-}" ]; then
    local -a extra=()
    read -r -a extra <<< "$JOURNEY_EXTRA_FLAGS"
    local entry
    for entry in "${extra[@]}"; do
      case "$entry" in
        *=*) env+=("$entry") ;;
        *) env+=("$entry=1") ;;
      esac
    done
  fi
  ( cd "$TARGET_REPO/rust-api" && exec env -i "${env[@]}" "$API_BIN" serve --bind "127.0.0.1:$API_PORT" ) >"$log" 2>&1 &
  API_PID=$!
  CHILD_PIDS+=("$API_PID")
  if ! wait_tcp 127.0.0.1 "$API_PORT" "$API_PID" 240; then
    tail_log "$log"
    die "API server did not start"
  fi
}

start_web() {
  if [ ! -f "$TARGET_WEB_DIR/dist/web/index.html" ] || [ "${JOURNEY_REBUILD_WEB:-0}" = "1" ]; then
    if [ ! -d "$TARGET_REPO/node_modules" ]; then
      ( cd "$TARGET_REPO" && pnpm install --frozen-lockfile ) >"$LOG_DIR/web-install.log" 2>&1 || {
        tail_log "$LOG_DIR/web-install.log"
        die "pnpm install failed in $TARGET_REPO"
      }
    fi
    echo "journey-run: building web app from $TARGET_REPO"
    if [ ! -f "$TARGET_REPO/packages/kit/dist/kit.css" ]; then
      ( cd "$TARGET_REPO" && pnpm --filter @open-dash/kit build ) >"$LOG_DIR/kit-build.log" 2>&1 || {
        tail_log "$LOG_DIR/kit-build.log"
        die "@open-dash/kit build failed in $TARGET_REPO"
      }
    fi
    if ! ( cd "$TARGET_REPO" && pnpm --filter web_new build:web ) >"$LOG_DIR/web-build.log" 2>&1; then
      tail_log "$LOG_DIR/web-build.log"
      die "web build failed"
    fi
  fi
  local log="$LOG_DIR/web.log"
  ( cd "$TARGET_WEB_DIR" && exec env -i \
    "PATH=$PATH" "HOME=$HOME" "LANG=${LANG:-C.UTF-8}" "TMPDIR=$RUN_DIR/tmp" \
    "PARITY_NEW_PORT=$WEB_PORT" "PIDASH_API_ORIGIN=$API_URL" \
    "PARITY_MINIO_PORT=$S3_PROXY_PORT" "PARITY_LIVE_PORT=$LIVE_PORT" \
    node "$TARGET_WEB_DIR/e2e/parity/stack/serve-new-prod.mjs" ) >"$log" 2>&1 &
  WEB_PID=$!
  CHILD_PIDS+=("$WEB_PID")
  if ! wait_tcp 127.0.0.1 "$WEB_PORT" "$WEB_PID" 120; then
    tail_log "$log"
    die "web server did not start"
  fi
}

start_live_stub
start_django
start_api

# --- Journeys ----------------------------------------------------------------

RESULTS_FILE="$RUN_DIR/results.txt"
: > "$RESULTS_FILE"
FAILURES=0

collect_results() {
  local log="$1"
  [ -f "$log" ] || return 0
  grep -E '^JOURNEY_RESULT ' "$log" >> "$RESULTS_FILE" || true
}

run_web_journeys() {
  if [ "${JOURNEY_SKIP_WEB:-0}" = "1" ]; then
    echo "JOURNEY_RESULT web skipped SKIP" >> "$RESULTS_FILE"
    return 0
  fi
  start_web
  if [ "${JOURNEY_SKIP_WEB_TESTS:-0}" = "1" ]; then
    echo "JOURNEY_RESULT web skipped SKIP" >> "$RESULTS_FILE"
    return 0
  fi
  local web_json="$RUN_DIR/web-results.json"
  local web_log="$LOG_DIR/playwright.log"
  local web_extra=()
  if [ -n "${JOURNEY_WEB_GREP:-}" ]; then
    web_extra+=(--grep "$JOURNEY_WEB_GREP")
  fi
  set +e
  ( cd "$SUITE_WEB_DIR" && exec env -i \
    "PATH=$PATH" "HOME=$HOME" "LANG=${LANG:-C.UTF-8}" "TMPDIR=$RUN_DIR/tmp" \
    "XDG_CACHE_HOME=$RUN_DIR/cache" "XDG_CONFIG_HOME=$RUN_DIR/config" \
    "PLAYWRIGHT_BROWSERS_PATH=${JOURNEY_PLAYWRIGHT_BROWSERS:-${PLAYWRIGHT_BROWSERS_PATH:-$HOME/.cache/ms-playwright}}" \
    "JOURNEY_BASE_URL=$WEB_URL" \
    "JOURNEY_SEED_FILE=$SEED_FILE" \
    "JOURNEY_EMAIL=$EMAIL" \
    "JOURNEY_PASSWORD=$PASSWORD_VALUE" \
    "JOURNEY_WORKSPACE=$WS_SLUG" \
    "JOURNEY_PROJECT_ID=$PROJECT_ID" \
    "JOURNEY_PROJECT_IDENTIFIER=$PROJECT_IDENTIFIER" \
    "JOURNEY_MEMBER_NAME=$MEMBER_NAME" \
    "PLAYWRIGHT_JSON_OUTPUT_NAME=$web_json" \
    ./node_modules/.bin/playwright test --config playwright.journey.config.ts --reporter=json "${web_extra[@]}" ) >"$web_log" 2>&1
  local exit_code=$?
  set -e
  if [ -f "$web_json" ]; then
    "$PYTHON_BIN" "$SCRIPT_DIR/journey/collect_playwright.py" "$web_json" >> "$RESULTS_FILE" || true
  else
    echo "JOURNEY_RESULT web playwright-harness FAIL" >> "$RESULTS_FILE"
  fi
  if [ "$exit_code" -ne 0 ]; then
    tail_log "$web_log"
  fi
}

run_cli_journeys() {
  if [ "${JOURNEY_SKIP_CLI:-0}" = "1" ]; then
    echo "JOURNEY_RESULT cli skipped SKIP" >> "$RESULTS_FILE"
    return 0
  fi
  local cli_log="$LOG_DIR/cli.log"
  set +e
  env -i \
    "PATH=$PATH" "HOME=$HOME" "LANG=${LANG:-C.UTF-8}" \
    "JOURNEY_CLI_BIN=$CLI_BIN" \
    "JOURNEY_API_URL=$API_URL" \
    "JOURNEY_SEED_FILE=$SEED_FILE" \
    "JOURNEY_API_TOKEN=$API_TOKEN" \
    "TMPDIR=$RUN_DIR/tmp" \
    "$PYTHON_BIN" "$SCRIPT_DIR/journey/cli_journey.py" >"$cli_log" 2>&1
  local exit_code=$?
  set -e
  collect_results "$cli_log"
  if ! grep -qE '^JOURNEY_RESULT ' "$cli_log"; then
    echo "JOURNEY_RESULT cli cli-harness FAIL" >> "$RESULTS_FILE"
  elif [ "$exit_code" -ne 0 ] && ! grep -qE '^JOURNEY_RESULT .* FAIL$' "$cli_log"; then
    echo "JOURNEY_RESULT cli cli-harness FAIL" >> "$RESULTS_FILE"
  fi
  if [ "$exit_code" -ne 0 ]; then
    tail_log "$cli_log"
  fi
}

run_extra_journeys() {
  [ -n "${JOURNEY_EXTRA_JOURNEY_CMD:-}" ] || return 0
  local extra_log="$LOG_DIR/extra.log"
  set +e
  env -i \
    "PATH=$PATH" "HOME=$HOME" "LANG=${LANG:-C.UTF-8}" "TMPDIR=$RUN_DIR/tmp" \
    "JOURNEY_API_URL=$API_URL" \
    "JOURNEY_WEB_URL=$WEB_URL" \
    "JOURNEY_DATABASE_URL=$DB_URL" \
    "JOURNEY_SEED_FILE=$SEED_FILE" \
    "JOURNEY_API_TOKEN=$API_TOKEN" \
    "JOURNEY_TARGET_REPO=$TARGET_REPO" \
    "JOURNEY_SUITE_REPO=$SUITE_REPO" \
    "JOURNEY_RUN_DIR=$RUN_DIR" \
    bash -c "$JOURNEY_EXTRA_JOURNEY_CMD" >"$extra_log" 2>&1
  local exit_code=$?
  set -e
  collect_results "$extra_log"
  if ! grep -qE '^JOURNEY_RESULT ' "$extra_log"; then
    echo "JOURNEY_RESULT extra extra-journey FAIL" >> "$RESULTS_FILE"
  elif [ "$exit_code" -ne 0 ] && ! grep -qE '^JOURNEY_RESULT .* FAIL$' "$extra_log"; then
    echo "JOURNEY_RESULT extra extra-journey FAIL" >> "$RESULTS_FILE"
  fi
  if [ "$exit_code" -ne 0 ]; then
    tail_log "$extra_log"
  fi
}

run_web_journeys
run_cli_journeys
run_extra_journeys

# --- Summary -----------------------------------------------------------------

echo "=== journey results ==="
cat "$RESULTS_FILE"
if [ -n "${JOURNEY_RESULTS_FILE:-}" ]; then
  cp "$RESULTS_FILE" "$JOURNEY_RESULTS_FILE"
fi

declare -A SURF_PASS SURF_FAIL SURF_SKIP
ORDER=()
while IFS= read -r line; do
  case "$line" in JOURNEY_RESULT\ *) ;; *) continue ;; esac
  line="${line#JOURNEY_RESULT }"
  surface="${line%% *}"
  rest="${line#* }"
  status="${rest##* }"
  [ -n "$surface" ] && [ -n "$status" ] || continue
  if [ -z "${SURF_PASS[$surface]+x}" ]; then
    ORDER+=("$surface")
    SURF_PASS[$surface]=0
    SURF_FAIL[$surface]=0
    SURF_SKIP[$surface]=0
  fi
  case "$status" in
    PASS) SURF_PASS[$surface]=$(( ${SURF_PASS[$surface]} + 1 )) ;;
    SKIP) SURF_SKIP[$surface]=$(( ${SURF_SKIP[$surface]} + 1 )) ;;
    *) SURF_FAIL[$surface]=$(( ${SURF_FAIL[$surface]} + 1 )) ;;
  esac
done < "$RESULTS_FILE"

SUMMARY=""
for surface in "${ORDER[@]}"; do
  SUMMARY="${SUMMARY}${surface}:${SURF_PASS[$surface]}/${SURF_PASS[$surface]}+${SURF_SKIP[$surface]}+${SURF_FAIL[$surface]} "
  if [ "${SURF_FAIL[$surface]}" -ne 0 ]; then
    FAILURES=1
  fi
done
if [ "${#ORDER[@]}" -eq 0 ]; then
  FAILURES=1
fi
if [ "$FAILURES" -ne 0 ] && [ "${#ORDER[@]}" -gt 0 ] && ! grep -qE '^JOURNEY_RESULT .* FAIL$' "$RESULTS_FILE"; then
  FAILURES=1
fi
echo "JOURNEY_SUMMARY ${SUMMARY% }"
echo "JOURNEY_EXIT=$FAILURES"
exit "$FAILURES"

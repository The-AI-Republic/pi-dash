#!/usr/bin/env bash
# Copyright (c) 2023-present AI Republic, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.
#
# Run one or more Rust HTTP contract suites against a throwaway local stack:
# a private scratch database per suite, private Redis, Django only as the
# Rust edge's upstream (never as an oracle), `pidash-api serve`, and
# `pidash-api worker` for worker suites. Everything created for the run is
# unique to it and removed on exit, failure or interruption.
#
# Usage:
#   rust-api/scripts/contract-run.sh <suite> [<suite> ...]
#
# Suites must be listed in rust-api/contract-tests/HTTP_SUITES.txt. See
# rust-api/contract-tests/README.md, section "Run with contract-run.sh".

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
RUST_API_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"
REPO_ROOT="$(cd "$RUST_API_DIR/.." && pwd)"
CT_DIR="$RUST_API_DIR/contract-tests"
APPS_API_DIR="$REPO_ROOT/apps/api"

usage() {
  cat <<'EOF'
Usage: rust-api/scripts/contract-run.sh <suite> [<suite> ...]

Runs each named HTTP contract suite (from rust-api/contract-tests/HTTP_SUITES.txt)
against a disposable local stack with every PIDASH_RUST_* flag on and
PIDASH_CONTRACT_BACKEND=rust.

Environment overrides:
  CONTRACT_PYTHON           Python with apps/api + contract-tests requirements
  CONTRACT_PG_ADMIN_URL     PostgreSQL admin URL on an existing server; the
                            script creates and drops only its own scratch DBs
  CONTRACT_PG_BINDIR        Directory holding initdb/pg_ctl for a private cluster
  CONTRACT_API_BIN          pidash-api binary (default rust-api/target/debug/pidash-api)
  CONTRACT_REDIS_IMAGE      Redis container image used when local redis-server is older than 7.2 (default redis:7)
  CONTRACT_S3_ENDPOINT_URL  S3 endpoint for auth_oauth instead of a MinIO container
  CONTRACT_S3_IMAGE         MinIO-compatible image for auth_oauth (default minio/minio:latest)
EOF
}

die() {
  echo "contract-run: $*" >&2
  exit 1
}

if [ "$#" -lt 1 ]; then
  usage >&2
  exit 2
fi

# --- Validate suites ---------------------------------------------------------

SUITES=()
declare -A SEEN_SUITES=()
for arg in "$@"; do
  case "$arg" in
    -h|--help)
      usage
      exit 0
      ;;
  esac
  if ! [[ "$arg" =~ ^[A-Za-z0-9_]+$ ]]; then
    die "invalid suite name: $arg"
  fi
  if ! grep -qx "$arg" "$CT_DIR/HTTP_SUITES.txt"; then
    die "unknown suite '$arg' (not in rust-api/contract-tests/HTTP_SUITES.txt)"
  fi
  if [ -n "${SEEN_SUITES[$arg]:-}" ]; then
    die "duplicate suite '$arg'"
  fi
  SEEN_SUITES[$arg]=1
  SUITES+=("$arg")
done

# --- Tool detection ----------------------------------------------------------

check_python() {
  "$1" -c 'import django, psycopg, pytest, httpx, celery, kombu, redis, boto3, requests, aiosmtpd, bs4, jinja2, cryptography, pymongo, yaml, uvicorn' >/dev/null 2>&1
}

PYTHON_BIN=""
if [ -n "${CONTRACT_PYTHON:-}" ]; then
  check_python "$CONTRACT_PYTHON" || die "CONTRACT_PYTHON cannot import the Django server and contract-test modules"
  PYTHON_BIN="$CONTRACT_PYTHON"
else
  for candidate in python3 python3.12 "$CT_DIR/.venv/bin/python" "$REPO_ROOT/.venv/bin/python"; do
    if command -v "$candidate" >/dev/null 2>&1 || [ -x "$candidate" ]; then
      if check_python "$candidate"; then
        PYTHON_BIN="$candidate"
        break
      fi
    fi
  done
fi
[ -n "$PYTHON_BIN" ] || die "no Python found with both apps/api and contract-tests dependencies; install apps/api/requirements/base.txt and rust-api/contract-tests/requirements.txt, or set CONTRACT_PYTHON"

API_BIN="${CONTRACT_API_BIN:-$RUST_API_DIR/target/debug/pidash-api}"
if [ ! -x "$API_BIN" ]; then
  echo "contract-run: pidash-api binary missing at $API_BIN; building it"
  (cd "$RUST_API_DIR" && cargo build --bin pidash-api) || die "cargo build --bin pidash-api failed"
fi
[ -x "$API_BIN" ] || die "pidash-api binary not found at $API_BIN"

# --- Run state and cleanup ---------------------------------------------------

TMP_BASE="${TMPDIR:-/tmp}"
RUN_DIR="$(mktemp -d "${TMP_BASE%/}/pidash-contract.XXXXXX")"
LOG_DIR="$RUN_DIR/logs"
mkdir -p "$LOG_DIR" "$RUN_DIR/tmp" "$RUN_DIR/pycache" "$RUN_DIR/cache" "$RUN_DIR/config" "$RUN_DIR/redis"

RUN_TOKEN="$(od -An -N4 -tx1 /dev/urandom 2>/dev/null | tr -d ' \n' || true)"
[ -n "$RUN_TOKEN" ] || RUN_TOKEN="$(printf '%04x%04x' "$$" "$RANDOM")"
DB_PREFIX="pidash_ct_$$_${RUN_TOKEN}"

CLEANED=0
PYTEST_PID=""
WORKER_PID=""
RUST_PID=""
DJANGO_PID=""
REDIS_PID=""
REDIS_CONTAINER=""
PG_STARTED=0
PG_DATA=""
PG_BIN=""
PG_ADMIN_URL=""
S3_CONTAINER=""
S3_OWNED=0
CREATED_DBS=()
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

untrack_pid() {
  local pid="${1:-}" p
  local -a current=()
  if [ "${#CHILD_PIDS[@]}" -gt 0 ]; then
    current=("${CHILD_PIDS[@]}")
  fi
  CHILD_PIDS=()
  if [ "${#current[@]}" -gt 0 ]; then
    for p in "${current[@]}"; do
      [ "$p" = "$pid" ] || CHILD_PIDS+=("$p")
    done
  fi
}

stop_tracked() {
  local pid="${1:-}"
  stop_pid "$pid"
  if [ -n "$pid" ]; then
    untrack_pid "$pid"
  fi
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
elif action == "clone":
    template = sys.argv[4]
    check_name(template)
    with psycopg.connect(admin_url, autocommit=True, connect_timeout=15) as conn:
        conn.execute(f'CREATE DATABASE "{name}" TEMPLATE "{template}"')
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

  stop_tracked "$PYTEST_PID"
  PYTEST_PID=""
  stop_tracked "$WORKER_PID"
  WORKER_PID=""
  stop_tracked "$RUST_PID"
  RUST_PID=""
  stop_tracked "$DJANGO_PID"
  DJANGO_PID=""

  if [ -n "$PG_ADMIN_URL" ] && [ "${#CREATED_DBS[@]}" -gt 0 ]; then
    local i
    i=$(( ${#CREATED_DBS[@]} - 1 ))
    while [ "$i" -ge 0 ]; do
      if ! db_helper drop "$PG_ADMIN_URL" "${CREATED_DBS[$i]}" >/dev/null 2>&1; then
        echo "contract-run: warning: could not drop scratch database ${CREATED_DBS[$i]}" >&2
      fi
      i=$((i - 1))
    done
    CREATED_DBS=()
  fi

  if [ "$PG_STARTED" = 1 ] && [ -n "$PG_DATA" ] && [ -n "$PG_BIN" ] && [ -f "$PG_DATA/postmaster.pid" ]; then
    "$PG_BIN/pg_ctl" -D "$PG_DATA" -m fast -w -t 30 stop >/dev/null 2>&1 \
      || "$PG_BIN/pg_ctl" -D "$PG_DATA" -m immediate -w -t 30 stop >/dev/null 2>&1 \
      || true
    PG_STARTED=0
  fi

  stop_tracked "$REDIS_PID"
  REDIS_PID=""
  if [ -n "$REDIS_CONTAINER" ]; then
    docker rm -f "$REDIS_CONTAINER" >/dev/null 2>&1 || true
    REDIS_CONTAINER=""
  fi
  if [ "$S3_OWNED" = 1 ] && [ -n "$S3_CONTAINER" ]; then
    docker rm -f "$S3_CONTAINER" >/dev/null 2>&1 || true
    S3_CONTAINER=""
  fi
  if [ "${#CHILD_PIDS[@]}" -gt 0 ]; then
    local pid
    for pid in "${CHILD_PIDS[@]}"; do
      stop_pid "$pid"
    done
    CHILD_PIDS=()
  fi
  if [ -n "$RUN_DIR" ] && [ -d "$RUN_DIR" ]; then
    rm -rf "$RUN_DIR"
  fi
}

trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
trap 'exit 129' HUP

# --- Port allocation ---------------------------------------------------------
# Allocate the whole run's ports in one batch: distinct within the run, and
# released to this run's own processes as they start (never a shared default).

NEED_S3=0
EXTERNAL_S3_ENDPOINT="${CONTRACT_S3_ENDPOINT_URL:-}"
if [ -z "$EXTERNAL_S3_ENDPOINT" ]; then
  for suite in "${SUITES[@]}"; do
    if [ "$suite" = "auth_oauth" ]; then
      NEED_S3=1
    fi
  done
fi

PORT_COUNT=$((20 + 2 * ${#SUITES[@]}))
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
PORT_POOL_OUT="$("$PYTHON_BIN" -c "$PORT_POOL_PY" "$PORT_COUNT")" || die "could not allocate local ports"
read -r -a PORT_POOL <<< "$PORT_POOL_OUT"
[ "${#PORT_POOL[@]}" -ge "$PORT_COUNT" ] || die "could not allocate local ports"
PORT_INDEX=0
next_port() {
  REPLY="${PORT_POOL[$PORT_INDEX]}"
  PORT_INDEX=$((PORT_INDEX + 1))
}

next_port; PG_PORT="$REPLY"
next_port; REDIS_PORT="$REPLY"
next_port; LIVE_PORT="$REPLY"
next_port; POSTHOG_PORT="$REPLY"
next_port; WEBHOOK_PORT="$REPLY"
next_port; SMTP_PORT="$REPLY"
next_port; S3RETRY_PORT="$REPLY"
next_port; STALL_PORT="$REPLY"
next_port; GH_REDIRECT_PORT="$REPLY"
next_port; GH_OAUTH_PORT="$REPLY"
next_port; SIGNAL_LEGS_PORT="$REPLY"
next_port; BIND_REDIRECT_PORT="$REPLY"
next_port; CLOSED_RABBIT_PORT="$REPLY"
next_port; S3_PORT="$REPLY"
S3_ENDPOINT=""
if [ -n "$EXTERNAL_S3_ENDPOINT" ]; then
  S3_ENDPOINT="$EXTERNAL_S3_ENDPOINT"
elif [ "$NEED_S3" = 1 ]; then
  S3_ENDPOINT="http://127.0.0.1:$S3_PORT"
fi

# --- Private services --------------------------------------------------------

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

start_postgres() {
  if [ -n "${CONTRACT_PG_ADMIN_URL:-}" ]; then
    PG_ADMIN_URL="$CONTRACT_PG_ADMIN_URL"
    echo "contract-run: using the existing Postgres server from CONTRACT_PG_ADMIN_URL (own scratch databases only)"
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
  echo "contract-run: starting a private Postgres cluster"
  if ! env -i "PATH=$PATH" "HOME=$HOME" "LANG=${LANG:-C.UTF-8}" "TZ=UTC" \
    "$PG_BIN/initdb" -D "$PG_DATA" -U postgres --auth=trust --no-sync --encoding=UTF8 \
    >"$LOG_DIR/initdb.log" 2>&1; then
    tail -n 30 "$LOG_DIR/initdb.log" >&2 || true
    die "initdb failed"
  fi
  if ! env -i "PATH=$PATH" "HOME=$HOME" "LANG=${LANG:-C.UTF-8}" "TZ=UTC" \
    "$PG_BIN/pg_ctl" -D "$PG_DATA" -l "$LOG_DIR/postgres.log" \
    -o "-p $PG_PORT -k $RUN_DIR/pgsock -c listen_addresses=127.0.0.1 -c fsync=off -c full_page_writes=off" \
    -w -t 60 start >/dev/null 2>&1; then
    tail -n 30 "$LOG_DIR/postgres.log" >&2 || true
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
    echo "contract-run: starting a private Redis server"
    env -i "PATH=$PATH" "HOME=$HOME" "LANG=${LANG:-C.UTF-8}" \
      "$redis_bin" --bind 127.0.0.1 --port "$REDIS_PORT" --save "" --appendonly no \
      --dir "$RUN_DIR/redis" --logfile "$LOG_DIR/redis.log" --daemonize no \
      >/dev/null 2>&1 &
    REDIS_PID=$!
    CHILD_PIDS+=("$REDIS_PID")
    wait_tcp 127.0.0.1 "$REDIS_PORT" "$REDIS_PID" 120 || {
      tail -n 30 "$LOG_DIR/redis.log" >&2 || true
      die "private Redis failed to start"
    }
    return 0
  fi
  command -v docker >/dev/null 2>&1 \
    || die "redis-server 7.2+ (or Docker for a redis:7 container) is required for the run's private Redis; ${version:-redis-server not found on PATH}"
  local image="${CONTRACT_REDIS_IMAGE:-redis:7}"
  local container="pidash-ct-redis-$$-$RUN_TOKEN"
  echo "contract-run: starting a private Redis container ($image; local redis-server is missing or older than 7.2)"
  if ! docker run -d --name "$container" -p "127.0.0.1:$REDIS_PORT:6379" "$image" \
    redis-server --save "" --appendonly no >"$LOG_DIR/redis-container.log" 2>&1; then
    tail -n 30 "$LOG_DIR/redis-container.log" >&2 || true
    die "could not start the private Redis container"
  fi
  REDIS_CONTAINER="$container"
  wait_tcp 127.0.0.1 "$REDIS_PORT" "" 120 || {
    docker logs "$REDIS_CONTAINER" >&2 2>&1 || true
    die "private Redis container failed to start"
  }
}

start_s3() {
  [ "$NEED_S3" = 1 ] || return 0
  [ -n "$EXTERNAL_S3_ENDPOINT" ] && return 0
  command -v docker >/dev/null 2>&1 \
    || die "docker is required for auth_oauth's S3 endpoint; start an endpoint and set CONTRACT_S3_ENDPOINT_URL"
  S3_CONTAINER="pidash-ct-s3-$$-$RUN_TOKEN"
  local image="${CONTRACT_S3_IMAGE:-minio/minio:latest}"
  echo "contract-run: starting a private MinIO container for auth_oauth"
  if ! docker run -d --rm --name "$S3_CONTAINER" \
    -p "127.0.0.1:$S3_PORT:9000" \
    -e MINIO_ROOT_USER=minioadmin -e MINIO_ROOT_PASSWORD=minioadmin \
    "$image" server /data --address :9000 \
    >"$LOG_DIR/s3-container.log" 2>&1; then
    S3_CONTAINER=""
    tail -n 30 "$LOG_DIR/s3-container.log" >&2 || true
    die "could not start the MinIO container"
  fi
  S3_OWNED=1
  local i
  for i in $(seq 1 120); do
    if env -i "PATH=$PATH" "HOME=$HOME" "LANG=${LANG:-C.UTF-8}" \
      "$PYTHON_BIN" -c 'import sys, urllib.request; r = urllib.request.urlopen(sys.argv[1], timeout=2); sys.exit(0 if r.status == 200 else 1)' \
      "$S3_ENDPOINT/minio/health/live" >/dev/null 2>&1; then
      return 0
    fi
    if ! docker inspect "$S3_CONTAINER" >/dev/null 2>&1; then
      tail -n 30 "$LOG_DIR/s3-container.log" >&2 || true
      die "MinIO container exited before becoming ready"
    fi
    sleep 0.5
  done
  tail -n 30 "$LOG_DIR/s3-container.log" >&2 || true
  die "MinIO did not become ready"
}

start_postgres
start_redis
start_s3

# --- Migrated template database and per-run env ------------------------------

TEMPLATE_DB="${DB_PREFIX}_tpl"
TEMPLATE_URL="$(db_helper create "$PG_ADMIN_URL" "$TEMPLATE_DB")" || die "could not create the scratch database"
CREATED_DBS+=("$TEMPLATE_DB")

echo "contract-run: DATABASE_URL target before migrate: $(db_helper redact "$TEMPLATE_URL")"
if ! env -i "PATH=$PATH" "HOME=$HOME" "LANG=${LANG:-C.UTF-8}" \
  "DATABASE_URL=$TEMPLATE_URL" "MIGRATOR_DATABASE_URL=$TEMPLATE_URL" \
  "SECRET_KEY=contract-tests-fixed-secret" "DJANGO_SETTINGS_MODULE=pi_dash.settings.test" \
  "$API_BIN" migrate up >"$LOG_DIR/migrate.log" 2>&1; then
  tail -n 30 "$LOG_DIR/migrate.log" >&2 || true
  die "pidash-api migrate up failed"
fi

# Static environment shared by every suite process. Dynamic values (DB URL,
# service ports, profile) are appended per process; later entries win in env.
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
  "CONTRACT_REDIS_URL=redis://127.0.0.1:$REDIS_PORT/0"
  "AMQP_URL=redis://127.0.0.1:$REDIS_PORT/1"
  "CELERY_BROKER_URL=redis://127.0.0.1:$REDIS_PORT/1"
  "RABBITMQ_HOST=127.0.0.1"
  "RABBITMQ_PORT=$CLOSED_RABBIT_PORT"
  "RABBITMQ_USER=pi_dash"
  "RABBITMQ_PASSWORD=pi_dash"
  "RABBITMQ_VHOST=pi_dash"
  "EMAIL_HOST=localhost"
  "API_KEY_RATE_LIMIT=100000/minute"
  "LIVE_BASE_URL=http://127.0.0.1:$LIVE_PORT"
  "LIVE_DOC_STUB_BASE=http://127.0.0.1:$LIVE_PORT"
  "POSTHOG_SINK_BASE=http://127.0.0.1:$POSTHOG_PORT"
  "WEBHOOK_SINK_BASE=http://127.0.0.1:$WEBHOOK_PORT"
  "SMTP_SINK_HOST=127.0.0.1"
  "SMTP_SINK_PORT=$SMTP_PORT"
  "S3RETRY_S3_PORT=$S3RETRY_PORT"
  "STALL_S3_PORT=$STALL_PORT"
  "GITHUB_REDIRECT_STUB_PORT=$GH_REDIRECT_PORT"
  "GITHUB_OAUTH_STUB_PORT=$GH_OAUTH_PORT"
  "SIGNAL_LEGS_STUB_PORT=$SIGNAL_LEGS_PORT"
  "BIND_REDIRECT_STUB_PORT=$BIND_REDIRECT_PORT"
  "SECRET_KEY=contract-tests-fixed-secret"
  "CONTRACT_SECRET_KEY=contract-tests-fixed-secret"
  "CONTRACT_DJANGO_SECRET_KEY=contract-tests-fixed-secret"
  "LLM_API_KEY=dummy-contract-key"
  "GITHUB_APP_PRIVATE_KEY=dummy-private-key"
  "GITHUB_APP_WEBHOOK_SECRET=contract91-webhook-secret"
  "GITHUB_APP_CLIENT_SECRET=dummy-client-secret"
  "ASSISTANT_CRYPTO_BACKEND=fernet"
  "ASSISTANT_ENCRYPTION_KEY=-k26Q_XWFtfq5jzJTSUY483-H3-wrdJ67w2kQgLDmlU="
  "ASSISTANT_BLOCK_PRIVATE_URLS=True"
  "AWS_ACCESS_KEY_ID=minioadmin"
  "AWS_SECRET_ACCESS_KEY=minioadmin"
  "AWS_S3_BUCKET_NAME=pi-dash-contract"
  "AWS_STORAGE_BUCKET_NAME=pi-dash-contract"
  "AWS_REGION=us-east-1"
  "ENABLE_DRF_SPECTACULAR=1"
  "NO_PROXY=127.0.0.1,localhost"
)
for suffix in WEB APP ASSISTANT LOOP PROMPTING SPACE LICENSE RUNNER_WEB API_V1 RUNNER AUTH; do
  BASE_ENV+=("PIDASH_RUST_${suffix}=1")
done

# --- Suite execution ---------------------------------------------------------

tail_log() {
  local file="$1"
  if [ -n "$file" ] && [ -f "$file" ]; then
    echo "contract-run: last lines of $file" >&2
    tail -n 30 "$file" >&2 || true
  fi
}

start_django_service() {
  local suite="$1" db_url="$2" dj_url="$3" rust_url="$4" settings_module="$5" proxy="$6"
  local port="${dj_url##*:}"
  local log="$LOG_DIR/$suite-django.log"
  local -a env=(
    "${BASE_ENV[@]}"
    "DATABASE_URL=$db_url"
    "DJANGO_SETTINGS_MODULE=$settings_module"
    "WEB_URL=$dj_url"
    "APP_BASE_URL=$dj_url"
    "SPACE_BASE_URL=$dj_url"
    "DJANGO_BASE_URL=$dj_url"
    "RUST_BASE_URL=$rust_url"
    "HTTP_PROXY=$proxy"
    "TMPDIR=$RUN_DIR/tmp/$suite"
  )
  if grep -qx "$suite" "$CT_DIR/ASGI_SUITES.txt"; then
    ( cd "$APPS_API_DIR" && exec env -i "${env[@]}" "$PYTHON_BIN" -m uvicorn pi_dash.asgi:application --host 127.0.0.1 --port "$port" ) >"$log" 2>&1 &
  else
    ( cd "$APPS_API_DIR" && exec env -i "${env[@]}" "$PYTHON_BIN" manage.py runserver "127.0.0.1:$port" --noreload ) >"$log" 2>&1 &
  fi
  DJANGO_PID=$!
  CHILD_PIDS+=("$DJANGO_PID")
  if ! wait_tcp 127.0.0.1 "$port" "$DJANGO_PID" 240; then
    tail_log "$log"
    die "Django upstream did not start for $suite"
  fi
}

start_rust_service() {
  local suite="$1" db_url="$2" dj_url="$3" rust_url="$4" settings_module="$5" proxy="$6" s3_endpoint="$7"
  local port="${rust_url##*:}"
  local log="$LOG_DIR/$suite-rust-serve.log"
  local -a env=(
    "${BASE_ENV[@]}"
    "DATABASE_URL=$db_url"
    "DJANGO_SETTINGS_MODULE=$settings_module"
    "PIDASH_DJANGO_UPSTREAM=$dj_url"
    "WEB_URL=$rust_url"
    "APP_BASE_URL=$rust_url"
    "SPACE_BASE_URL=$rust_url"
    "DJANGO_BASE_URL=$dj_url"
    "RUST_BASE_URL=$rust_url"
    "HTTP_PROXY=$proxy"
    "TMPDIR=$RUN_DIR/tmp/$suite"
  )
  if [ -n "$s3_endpoint" ]; then
    env+=("AWS_S3_ENDPOINT_URL=$s3_endpoint")
  fi
  ( cd "$RUST_API_DIR" && exec env -i "${env[@]}" "$API_BIN" serve --bind "127.0.0.1:$port" ) >"$log" 2>&1 &
  RUST_PID=$!
  CHILD_PIDS+=("$RUST_PID")
  if ! wait_tcp 127.0.0.1 "$port" "$RUST_PID" 240; then
    tail_log "$log"
    die "pidash-api serve did not start for $suite"
  fi
}

start_worker_service() {
  local suite="$1" db_url="$2" dj_url="$3" rust_url="$4" settings_module="$5" proxy="$6" s3_endpoint="$7"
  local log="$LOG_DIR/$suite-rust-worker.log"
  local -a env=(
    "${BASE_ENV[@]}"
    "DATABASE_URL=$db_url"
    "DJANGO_SETTINGS_MODULE=$settings_module"
    "WEB_URL=$dj_url"
    "APP_BASE_URL=$dj_url"
    "SPACE_BASE_URL=$dj_url"
    "DJANGO_BASE_URL=$dj_url"
    "RUST_BASE_URL=$rust_url"
    "HTTP_PROXY=$proxy"
    "TMPDIR=$RUN_DIR/tmp/$suite"
  )
  if [ -n "$s3_endpoint" ]; then
    env+=("AWS_S3_ENDPOINT_URL=$s3_endpoint")
  fi
  ( cd "$RUST_API_DIR" && exec env -i "${env[@]}" "$API_BIN" worker --concurrency 1 ) >"$log" 2>&1 &
  WORKER_PID=$!
  CHILD_PIDS+=("$WORKER_PID")
  local i
  for i in $(seq 1 240); do
    if grep -q "worker + scheduler loops started" "$log" 2>/dev/null; then
      return 0
    fi
    if ! pid_running "$WORKER_PID"; then
      tail_log "$log"
      die "pidash-api worker exited before starting for $suite"
    fi
    sleep 0.25
  done
  tail_log "$log"
  die "pidash-api worker did not become ready for $suite"
}

SUITE_INDEX=0
OVERALL_EXIT=0
for suite in "${SUITES[@]}"; do
  SUITE_INDEX=$((SUITE_INDEX + 1))
  SUITE_DB="${DB_PREFIX}_s${SUITE_INDEX}"
  SUITE_URL="$(db_helper clone "$PG_ADMIN_URL" "$SUITE_DB" "$TEMPLATE_DB")" || die "could not create scratch database for $suite"
  CREATED_DBS+=("$SUITE_DB")

  next_port; DJ_PORT="$REPLY"
  next_port; RUST_PORT="$REPLY"
  DJ_URL="http://127.0.0.1:$DJ_PORT"
  RUST_URL="http://127.0.0.1:$RUST_PORT"

  SETTINGS_MODULE="pi_dash.settings.test"
  if grep -qx "$suite" "$CT_DIR/PRODUCTION_SUITES.txt"; then
    SETTINGS_MODULE="pi_dash.settings.production"
  fi
  PROXY_URL=""
  if [ "$suite" = "assistant" ]; then
    PROXY_URL="http://127.0.0.1:18097"
  fi
  S3_FOR_SUITE=""
  if [ "$suite" = "auth_oauth" ]; then
    S3_FOR_SUITE="$S3_ENDPOINT"
  fi

  mkdir -p "$RUN_DIR/tmp/$suite" "$RUN_DIR/pytest-cache/$suite"

  # Reset the run's private Redis so stale throttle/session keys from an
  # earlier suite cannot leak into this one (CI gives each job a fresh Redis).
  if ! run_py -c 'import redis, sys; redis.Redis(host="127.0.0.1", port=int(sys.argv[1]), socket_timeout=5).flushall()' "$REDIS_PORT" >/dev/null 2>&1; then
    die "could not reset the private Redis before $suite"
  fi

  echo "=== suite: $suite (scratch database $SUITE_DB) ==="
  start_django_service "$suite" "$SUITE_URL" "$DJ_URL" "$RUST_URL" "$SETTINGS_MODULE" "$PROXY_URL"
  start_rust_service "$suite" "$SUITE_URL" "$DJ_URL" "$RUST_URL" "$SETTINGS_MODULE" "$PROXY_URL" "$S3_FOR_SUITE"
  if grep -qx "$suite" "$CT_DIR/WORKER_SUITES.txt"; then
    start_worker_service "$suite" "$SUITE_URL" "$DJ_URL" "$RUST_URL" "$SETTINGS_MODULE" "$PROXY_URL" "$S3_FOR_SUITE"
  fi

  IGNORE_ARGS=()
  while IFS= read -r ignored; do
    [ -n "$ignored" ] || continue
    IGNORE_ARGS+=("--ignore=$ignored")
  done < <(grep "^$suite/" "$CT_DIR/TASK_ORACLE_IGNORES.txt" || true)

  PYTEST_LOG="$LOG_DIR/pytest-$suite.log"
  PYTEST_CACHE="$RUN_DIR/pytest-cache/$suite"
  PYTEST_ENV=(
    "${BASE_ENV[@]}"
    "DATABASE_URL=$SUITE_URL"
    "DJANGO_SETTINGS_MODULE=$SETTINGS_MODULE"
    "BASE_URL=$RUST_URL"
    "CONTRACT_WEB_URL=$RUST_URL"
    "CONTRACT_APP_BASE_URL=$RUST_URL"
    "DJANGO_BASE_URL=$DJ_URL"
    "RUST_BASE_URL=$RUST_URL"
    "WEB_URL=$DJ_URL"
    "APP_BASE_URL=$DJ_URL"
    "SPACE_BASE_URL=$DJ_URL"
    "PIDASH_CONTRACT_BACKEND=rust"
    "HTTP_PROXY=$PROXY_URL"
    "TMPDIR=$RUN_DIR/tmp/$suite"
    "PYTHONPYCACHEPREFIX=$RUN_DIR/pycache/$suite"
  )
  if [ -n "$S3_FOR_SUITE" ]; then
    PYTEST_ENV+=("AWS_S3_ENDPOINT_URL=$S3_FOR_SUITE")
  fi

  # Fixed-port provider proxy in the assistant suite: serialize two runs on
  # one machine around that port; every other port is per-run. Lock the
  # existing /tmp directory read-only so no shared lock file is created or
  # left behind; flock on a directory inode coordinates checkouts too.
  if [ "$suite" = "assistant" ] && command -v flock >/dev/null 2>&1; then
    exec 9<"${CONTRACT_LOCK_DIR:-/tmp}"
    flock 9
  fi

  set +e
  ( cd "$CT_DIR" && exec env -i "${PYTEST_ENV[@]}" "$PYTHON_BIN" -m pytest "$suite" "${IGNORE_ARGS[@]}" -q --tb=short -o "cache_dir=$PYTEST_CACHE" ) > >(tee "$PYTEST_LOG") 2>&1 &
  PYTEST_PID=$!
  CHILD_PIDS+=("$PYTEST_PID")
  wait "$PYTEST_PID"
  SUITE_EXIT=$?
  set -e
  untrack_pid "$PYTEST_PID"
  PYTEST_PID=""

  if [ "$suite" = "assistant" ] && command -v flock >/dev/null 2>&1; then
    flock -u 9 2>/dev/null || true
    exec 9>&- 2>/dev/null || true
  fi

  SUMMARY="$(tail -n 1 "$PYTEST_LOG" 2>/dev/null || true)"
  echo "RUST_SUMMARY=$SUMMARY"
  echo "RUST_EXIT=$SUITE_EXIT"
  if [ "$SUITE_EXIT" -ne 0 ]; then
    OVERALL_EXIT=1
  fi

  stop_tracked "$WORKER_PID"
  WORKER_PID=""
  stop_tracked "$RUST_PID"
  RUST_PID=""
  stop_tracked "$DJANGO_PID"
  DJANGO_PID=""

  if ! db_helper drop "$PG_ADMIN_URL" "$SUITE_DB" >/dev/null 2>&1; then
    echo "contract-run: warning: could not drop scratch database $SUITE_DB" >&2
    OVERALL_EXIT=1
  fi
done

exit "$OVERALL_EXIT"

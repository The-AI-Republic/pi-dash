#!/bin/bash
# Pi Dash quickstart: start a self-hosted Pi Dash with Docker Compose.
#
# Safe to re-run at any time, including after Ctrl-C or a crash:
#   - preflight checks run before anything is written or started;
#   - secrets are generated once from the OS random source and kept in an
#     owner-only directory outside the checkout; they are never passed on a
#     command line or printed;
#   - the compose project name is fixed and volumes are never removed, so a
#     re-run resumes the same installation with the same data.
#
# Usage: ./setup.sh quickstart [--port <http-port>] [--https-port <port>]
#
# Environment overrides:
#   PIDASH_QUICKSTART_HOME          install directory
#                                   (default: $XDG_DATA_HOME/pidash/quickstart)
#   PIDASH_QUICKSTART_COMPOSE       compose file to start
#   PIDASH_QUICKSTART_PROJECT       compose project name (default: pidash-quickstart)
#   PIDASH_QUICKSTART_MIN_MEM_MB    minimum Docker memory (default: 4096)
#   PIDASH_QUICKSTART_MIN_DISK_MB   minimum free disk (default: 10240)

set -euo pipefail
umask 077

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
REPO_DIR="$(cd "$SCRIPT_DIR/../.." && pwd -P)"

INSTALL_DIR="${PIDASH_QUICKSTART_HOME:-${XDG_DATA_HOME:-$HOME/.local/share}/pidash/quickstart}"
COMPOSE_FILE="${PIDASH_QUICKSTART_COMPOSE:-$REPO_DIR/deployments/cli/community/docker-compose.yml}"
PROJECT="${PIDASH_QUICKSTART_PROJECT:-pidash-quickstart}"
MIN_MEM_MB="${PIDASH_QUICKSTART_MIN_MEM_MB:-4096}"
MIN_DISK_MB="${PIDASH_QUICKSTART_MIN_DISK_MB:-10240}"
ENV_FILE="$INSTALL_DIR/pidash.env"
LOCK_DIR="$INSTALL_DIR/.lock"

# Keys whose values are secret: generated once, never rewritten, redacted.
SECRET_KEYS=(SECRET_KEY LIVE_SERVER_SECRET_KEY POSTGRES_PASSWORD RABBITMQ_PASSWORD
  AWS_ACCESS_KEY_ID AWS_SECRET_ACCESS_KEY)

HTTP_PORT=""
HTTPS_PORT=""
TMP_FILE=""
HAVE_LOCK=0

say() { printf '%s\n' "$*"; }
die() { printf 'quickstart: %s\n' "$*" >&2; exit 1; }

cleanup() {
  [ -n "$TMP_FILE" ] && rm -f "$TMP_FILE"
  [ "$HAVE_LOCK" = 1 ] && rm -rf "$LOCK_DIR"
  return 0
}
on_interrupt() {
  trap - INT TERM
  cleanup
  printf '\nquickstart: interrupted. Your settings, secrets and data are kept; re-run ./setup.sh quickstart to resume.\n' >&2
  exit 130
}
trap cleanup EXIT
trap on_interrupt INT TERM

while [ $# -gt 0 ]; do
  case "$1" in
    --port) [ $# -ge 2 ] || die "--port needs a value"; HTTP_PORT="$2"; shift 2 ;;
    --https-port) [ $# -ge 2 ] || die "--https-port needs a value"; HTTPS_PORT="$2"; shift 2 ;;
    -h|--help) sed -n '2,22p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'; exit 0 ;;
    *) die "unknown option: $1" ;;
  esac
done

valid_port() { [[ "$1" =~ ^[0-9]+$ ]] && [ "$1" -ge 1 ] && [ "$1" -le 65535 ]; }

# Read KEY=VALUE lines without evaluating them as shell. Prints the value.
env_get() {
  local key="$1" line
  [ -f "$ENV_FILE" ] || return 1
  while IFS= read -r line || [ -n "$line" ]; do
    if [ "${line%%=*}" = "$key" ] && [ "$line" != "$key" ]; then
      printf '%s' "${line#*=}"
      return 0
    fi
  done < "$ENV_FILE"
  return 1
}

compose() { docker compose -p "$PROJECT" -f "$COMPOSE_FILE" --env-file "$ENV_FILE" "$@"; }

# Replace secret values (read from the env file, never from argv) and signed
# URL parameters with [redacted].
redact() {
  awk -v secret_keys="${SECRET_KEYS[*]} DATABASE_URL AMQP_URL" '
    BEGIN { n = split(secret_keys, k, " "); for (i = 1; i <= n; i++) want[k[i]] = 1 }
    FNR == NR {
      p = index($0, "=")
      if (p > 1 && (substr($0, 1, p - 1) in want) && length(substr($0, p + 1)) >= 8)
        secrets[++count] = substr($0, p + 1)
      next
    }
    {
      line = $0
      for (i = 1; i <= count; i++) {
        s = secrets[i]; out = ""
        while ((p = index(line, s)) > 0) {
          out = out substr(line, 1, p - 1) "[redacted]"
          line = substr(line, p + length(s))
        }
        line = out line
      }
      print scrub(line); fflush()
    }
    # Signed URL parameters and user:password@ credentials in URLs.
    function scrub(l,   out, m) {
      out = ""
      while (match(l, /(X-Amz-(Signature|Credential|Security-Token)|Signature)=[^&" \t]*/)) {
        m = substr(l, RSTART, RLENGTH)
        out = out substr(l, 1, RSTART - 1) substr(m, 1, index(m, "=")) "[redacted]"
        l = substr(l, RSTART + RLENGTH)
      }
      l = out l; out = ""
      while (match(l, /:\/\/[^:\/@ \t]+:[^@\/ \t]+@/)) {
        m = substr(l, RSTART, RLENGTH)
        out = out substr(l, 1, RSTART - 1) substr(m, 1, index(substr(m, 4), ":") + 3) "[redacted]@"
        l = substr(l, RSTART + RLENGTH)
      }
      return out l
    }
  ' "$ENV_FILE" -
}

# --- preflight: read-only checks, nothing is written before they pass ---------

preflight() {
  local mem_bytes arch avail_kb probe root

  command -v docker >/dev/null 2>&1 || die "Docker is not installed. Install Docker Engine or Docker Desktop first."
  docker compose version >/dev/null 2>&1 || die "Docker Compose v2 is required (the 'docker compose' plugin was not found)."
  docker info >/dev/null 2>&1 || die "cannot reach the Docker daemon. Start Docker and check that your user may use it."
  [ -f "$COMPOSE_FILE" ] || die "compose file not found: $COMPOSE_FILE"

  arch="$(uname -m)"
  case "$arch" in
    x86_64|amd64|aarch64|arm64) ;;
    *) die "unsupported CPU architecture '$arch' (amd64 and arm64 are supported)." ;;
  esac

  mem_bytes="$(docker info --format '{{.MemTotal}}' 2>/dev/null || true)"
  [[ "$mem_bytes" =~ ^[0-9]+$ ]] || die "could not read Docker memory from 'docker info'."
  if [ $((mem_bytes / 1048576)) -lt "$MIN_MEM_MB" ]; then
    die "Docker has $((mem_bytes / 1048576)) MB of memory; at least $MIN_MEM_MB MB is required. Raise the Docker memory limit."
  fi

  probe="$INSTALL_DIR"
  while [ ! -d "$probe" ]; do probe="$(dirname "$probe")"; done
  root="$(docker info --format '{{.DockerRootDir}}' 2>/dev/null || true)"
  for dir in "$probe" ${root:+"$root"}; do
    [ -d "$dir" ] || continue
    avail_kb="$(df -Pk "$dir" | awk 'NR == 2 { print $4 }')"
    [[ "$avail_kb" =~ ^[0-9]+$ ]] || die "could not read free disk space for $dir."
    if [ $((avail_kb / 1024)) -lt "$MIN_DISK_MB" ]; then
      die "not enough free disk space at $dir: $((avail_kb / 1024)) MB free, $MIN_DISK_MB MB required."
    fi
  done

  # Ports are only checked on a fresh start; a running stack holds them itself.
  if [ -z "$(compose ps -q 2>/dev/null || true)" ]; then
    for port in "$HTTP_PORT" "$HTTPS_PORT"; do
      if (exec 3<>"/dev/tcp/127.0.0.1/$port") 2>/dev/null; then
        die "port $port is already in use on this machine. Free it or pass --port / --https-port."
      fi
    done
  fi
}

# --- install directory, lock and env file -------------------------------------

prepare_install_dir() {
  local parent resolved
  parent="$(dirname "$INSTALL_DIR")"
  mkdir -p "$parent"
  resolved="$(cd "$parent" && pwd -P)/$(basename "$INSTALL_DIR")"
  case "$resolved/" in
    "$REPO_DIR"/*) die "the install directory must be outside the source checkout ($resolved)." ;;
  esac
  if [ -e "$INSTALL_DIR" ]; then
    [ -d "$INSTALL_DIR" ] && [ ! -L "$INSTALL_DIR" ] || die "$INSTALL_DIR exists and is not a directory."
    [ -O "$INSTALL_DIR" ] || die "$INSTALL_DIR is owned by another user."
  else
    mkdir -m 700 "$INSTALL_DIR"
  fi
  chmod 700 "$INSTALL_DIR"
  if [ -e "$ENV_FILE" ]; then
    [ -f "$ENV_FILE" ] && [ ! -L "$ENV_FILE" ] && [ -O "$ENV_FILE" ] || die "$ENV_FILE is not a regular file owned by you."
    chmod 600 "$ENV_FILE"
  fi
}

take_lock() {
  local pid
  if ! mkdir "$LOCK_DIR" 2>/dev/null; then
    pid="$(cat "$LOCK_DIR/pid" 2>/dev/null || true)"
    if [[ "$pid" =~ ^[0-9]+$ ]] && kill -0 "$pid" 2>/dev/null; then
      die "another quickstart is already running (pid $pid)."
    fi
    rm -rf "$LOCK_DIR"   # left by a run that was killed
    mkdir "$LOCK_DIR" || die "could not take the lock at $LOCK_DIR."
  fi
  HAVE_LOCK=1
  printf '%s\n' "$$" > "$LOCK_DIR/pid"
}

new_secret() {
  local value
  value="$(od -An -tx1 -N32 /dev/urandom | tr -d ' \n')"
  [ "${#value}" -eq 64 ] || die "could not read the OS random source."
  printf '%s' "$value"
}

# Keep every stored secret; generate only missing ones. A stored value that is
# not plain alphanumeric is refused rather than replaced: replacing it would
# lock the existing database and storage volumes out.
# Volumes of this compose project hold data that was set up with the stored
# secrets, so a missing secret is only generated when no such volume exists.
project_volumes() {
  docker volume ls -q --filter "label=com.docker.compose.project=$PROJECT" 2>/dev/null || true
}

write_env_file() {
  local key value i=0 pg="" mq="" volumes_checked=0
  local secret=()
  for key in "${SECRET_KEYS[@]}"; do
    if value="$(env_get "$key")"; then
      [[ "$value" =~ ^[A-Za-z0-9]{16,}$ ]] || die "stored $key in $ENV_FILE is not a plain alphanumeric value of 16+ characters; fix or remove that line and re-run."
    else
      if [ "$volumes_checked" = 0 ] && [ -n "$(project_volumes)" ]; then
        die "$key is missing from $ENV_FILE but compose project '$PROJECT' already has data volumes made with the old secrets. Restore that file (or set PIDASH_QUICKSTART_HOME to where it is); a new secret would lock the existing data out."
      fi
      volumes_checked=1
      value="$(new_secret)"
    fi
    secret+=("$value")
    [ "$key" = POSTGRES_PASSWORD ] && pg="$value"
    [ "$key" = RABBITMQ_PASSWORD ] && mq="$value"
  done

  [ -n "$HTTP_PORT" ] || HTTP_PORT="$(env_get LISTEN_HTTP_PORT || echo 8080)"
  [ -n "$HTTPS_PORT" ] || HTTPS_PORT="$(env_get LISTEN_HTTPS_PORT || echo 8443)"
  valid_port "$HTTP_PORT" || die "invalid --port: $HTTP_PORT"
  valid_port "$HTTPS_PORT" || die "invalid --https-port: $HTTPS_PORT"

  TMP_FILE="$(mktemp "$INSTALL_DIR/.pidash.env.XXXXXX")"
  {
    echo "# Written by ./setup.sh quickstart. Contains secrets: keep it private."
    echo "# Secret values are kept across re-runs; other values are refreshed."
    for key in "${SECRET_KEYS[@]}"; do echo "$key=${secret[$i]}"; i=$((i + 1)); done
    echo "POSTGRES_USER=pi-dash"
    echo "POSTGRES_DB=pi-dash"
    echo "PGDATABASE=pi-dash"
    echo "DATABASE_URL=postgresql://pi-dash:$pg@pi-dash-db/pi-dash"
    echo "RABBITMQ_USER=pi-dash"
    echo "RABBITMQ_VHOST=pi-dash"
    echo "AMQP_URL=amqp://pi-dash:$mq@pi-dash-mq:5672/pi-dash"
    echo "USE_MINIO=1"
    echo "APP_DOMAIN=localhost"
    echo "WEB_URL=http://localhost:$HTTP_PORT"
    echo "CORS_ALLOWED_ORIGINS=http://localhost:$HTTP_PORT"
    echo "LISTEN_HTTP_PORT=$HTTP_PORT"
    echo "LISTEN_HTTPS_PORT=$HTTPS_PORT"
    echo "DEBUG=0"
  } > "$TMP_FILE"
  chmod 600 "$TMP_FILE"
  mv -f "$TMP_FILE" "$ENV_FILE"
  TMP_FILE=""
}

# --- main ----------------------------------------------------------------------

# Ports must be known for the preflight; use stored values on a re-run.
if [ -z "$HTTP_PORT" ] && [ -r "$ENV_FILE" ]; then HTTP_PORT="$(env_get LISTEN_HTTP_PORT || true)"; fi
if [ -z "$HTTPS_PORT" ] && [ -r "$ENV_FILE" ]; then HTTPS_PORT="$(env_get LISTEN_HTTPS_PORT || true)"; fi
HTTP_PORT="${HTTP_PORT:-8080}"
HTTPS_PORT="${HTTPS_PORT:-8443}"
valid_port "$HTTP_PORT" || die "invalid --port: $HTTP_PORT"
valid_port "$HTTPS_PORT" || die "invalid --https-port: $HTTPS_PORT"

say "Pi Dash quickstart: checking this machine..."
preflight
prepare_install_dir
take_lock
write_env_file
say "Settings and secrets: $ENV_FILE (owner-only)"

say "Starting Pi Dash (compose project '$PROJECT'); this can take a few minutes on first run..."
set +e
compose up -d 2>&1 | redact
status="${PIPESTATUS[0]}"
set -e
[ "$status" -eq 0 ] || die "docker compose failed (exit $status). Fix the problem above and re-run ./setup.sh quickstart; your data is kept."

say "Containers started. Pi Dash will be served at http://localhost:$HTTP_PORT once its services are up."
say "Re-run ./setup.sh quickstart at any time; it resumes this installation and keeps its data."

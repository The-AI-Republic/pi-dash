#!/bin/bash
# Open Dash quickstart: start a self-hosted Open Dash with Docker Compose.
#
# Safe to re-run at any time, including after Ctrl-C or a crash:
#   - preflight checks run before anything is written or started;
#   - secrets are generated once from the OS random source and kept in an
#     owner-only directory outside the checkout; they are never passed on a
#     command line or printed;
#   - settings you edit in the env file (and keys you add) are kept;
#   - the compose project name is fixed and volumes are never removed, so a
#     re-run resumes the same installation with the same data.
#
# Usage: ./setup.sh quickstart [--port <http-port>] [--https-port <port>]
#        ./setup.sh quickstart --setup-code
#
# --setup-code prints the one-time code that creating the instance admin at
# /god-mode/ asks for. Running it again replaces the code; it shows only in a
# terminal, never in a pipe or a log.
#
# Environment overrides:
#   PIDASH_QUICKSTART_HOME          install directory
#                                   (default: $XDG_DATA_HOME/opendash/quickstart)
#   PIDASH_QUICKSTART_COMPOSE       compose file to start (a custom file is
#                                   started as is, without the loopback override)
#   PIDASH_QUICKSTART_PROJECT       compose project name (default: opendash-quickstart)
#   PIDASH_QUICKSTART_MIN_MEM_MB    minimum Docker memory (default: 4096)
#   PIDASH_QUICKSTART_MIN_DISK_MB   minimum free disk (default: 10240)

set -euo pipefail
ORIG_UMASK="$(umask)"
umask 077

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
REPO_DIR="$(cd "$SCRIPT_DIR/../.." && pwd -P)"

INSTALL_DIR="${PIDASH_QUICKSTART_HOME:-${XDG_DATA_HOME:-$HOME/.local/share}/opendash/quickstart}"
DEFAULT_COMPOSE_FILE="$REPO_DIR/deployments/cli/community/docker-compose.yml"
COMPOSE_FILE="${PIDASH_QUICKSTART_COMPOSE:-$DEFAULT_COMPOSE_FILE}"
# Publishes the default stack's proxy on LISTEN_ADDRESS instead of every interface.
COMPOSE_ARGS=(-f "$COMPOSE_FILE")
[ "$COMPOSE_FILE" = "$DEFAULT_COMPOSE_FILE" ] && COMPOSE_ARGS+=(-f "$SCRIPT_DIR/loopback.compose.yml")
PROJECT="${PIDASH_QUICKSTART_PROJECT:-opendash-quickstart}"
MIN_MEM_MB="${PIDASH_QUICKSTART_MIN_MEM_MB:-4096}"
MIN_DISK_MB="${PIDASH_QUICKSTART_MIN_DISK_MB:-10240}"
ENV_FILE="$INSTALL_DIR/opendash.env"
LOCK="$INSTALL_DIR/.lock"
TAKEOVER_DIR="$INSTALL_DIR/.lock.takeover"

# Keys whose values are secret: generated once, never rewritten, redacted.
# (No RabbitMQ keys: the active system has no message broker, NEWPIDASH-383.
# An older install's RABBITMQ_*/AMQP_URL lines are kept as they are, unused.)
SECRET_KEYS=(SECRET_KEY LIVE_SERVER_SECRET_KEY POSTGRES_PASSWORD
  AWS_ACCESS_KEY_ID AWS_SECRET_ACCESS_KEY)
# The AI assistant's BYOK encryption key: a Fernet key (urlsafe base64 of 32
# random bytes), not hex, so it is generated and checked on its own.
FERNET_KEY=ASSISTANT_ENCRYPTION_KEY
# Other keys the quickstart writes when they are missing. An existing value is
# kept; only the listen ports (and URLs still on their default) follow --port.
SETTING_KEYS=(POSTGRES_USER POSTGRES_DB PGDATABASE DATABASE_URL USE_MINIO
  APP_DOMAIN WEB_URL CORS_ALLOWED_ORIGINS LISTEN_ADDRESS LISTEN_HTTP_PORT
  LISTEN_HTTPS_PORT DEBUG)

HTTP_PORT=""
SETUP_CODE=0
HTTPS_PORT=""
STORED_HTTP_PORT=""
STORED_HTTPS_PORT=""
TMP_FILE=""
HAVE_LOCK=0
HAVE_TAKEOVER=0

say() { printf '%s\n' "$*"; }
die() { printf 'quickstart: %s\n' "$*" >&2; exit 1; }

cleanup() {
  [ -n "$TMP_FILE" ] && rm -f "$TMP_FILE"
  [ "$HAVE_LOCK" = 1 ] && rm -f "$LOCK"
  [ "$HAVE_TAKEOVER" = 1 ] && rmdir "$TAKEOVER_DIR" 2>/dev/null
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
    --setup-code) SETUP_CODE=1; shift ;;
    -h|--help) sed -n '2,28p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'; exit 0 ;;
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

compose() { docker compose -p "$PROJECT" "${COMPOSE_ARGS[@]}" --env-file "$ENV_FILE" "$@"; }

# Replace secret values (read from the env file, never from argv) and signed
# URL parameters with [redacted].
redact() {
  awk -v secret_keys="${SECRET_KEYS[*]} $FERNET_KEY RABBITMQ_PASSWORD DATABASE_URL AMQP_URL" '
    BEGIN { n = split(secret_keys, k, " "); for (i = 1; i <= n; i++) want[k[i]] = 1 }
    FILENAME == ARGV[1] {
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

# The loopback override uses `!override`, which Compose understands from 2.24.4.
compose_version_ok() {
  local v major minor patch
  v="$(docker compose version 2>/dev/null | head -n1)"
  [[ "$v" =~ v?([0-9]+)\.([0-9]+)\.([0-9]+) ]] || return 1
  major="${BASH_REMATCH[1]}" minor="${BASH_REMATCH[2]}" patch="${BASH_REMATCH[3]}"
  [ "$major" -gt 2 ] && return 0
  [ "$major" -eq 2 ] || return 1
  [ "$minor" -gt 24 ] || { [ "$minor" -eq 24 ] && [ "$patch" -ge 4 ]; }
}

# --- preflight: read-only checks, nothing is written before they pass ---------

preflight() {
  local mem_bytes arch avail_kb probe root running

  command -v docker >/dev/null 2>&1 || die "Docker is not installed. Install Docker Engine or Docker Desktop first."
  docker compose version >/dev/null 2>&1 || die "Docker Compose v2 is required (the 'docker compose' plugin was not found)."
  compose_version_ok || die "Docker Compose 2.24.4 or newer is required (found: $(docker compose version 2>/dev/null | head -n1)). Update Docker or the Compose plugin."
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
  if [ -n "$root" ] && [ ! -d "$root" ]; then
    say "note: could not check free disk space in Docker's storage ($root is not on this machine, e.g. inside the Docker Desktop VM). Make sure it has $MIN_DISK_MB MB free."
    root=""
  fi
  for dir in "$probe" ${root:+"$root"}; do
    avail_kb="$(df -Pk "$dir" | awk 'NR == 2 { print $4 }')"
    [[ "$avail_kb" =~ ^[0-9]+$ ]] || die "could not read free disk space for $dir."
    if [ $((avail_kb / 1024)) -lt "$MIN_DISK_MB" ]; then
      die "not enough free disk space at $dir: $((avail_kb / 1024)) MB free, $MIN_DISK_MB MB required."
    fi
  done

  # A running stack holds its stored ports itself; any other port must be free.
  running="$(compose ps -q 2>/dev/null || true)"
  for port in "$HTTP_PORT" "$HTTPS_PORT"; do
    if [ -n "$running" ] && { [ "$port" = "$STORED_HTTP_PORT" ] || [ "$port" = "$STORED_HTTPS_PORT" ]; }; then
      continue
    fi
    if (exec 3<>"/dev/tcp/127.0.0.1/$port") 2>/dev/null; then
      die "port $port is already in use on this machine. Free it or pass --port / --https-port."
    fi
  done
}

# --- install directory, lock and env file -------------------------------------

prepare_install_dir() {
  local parent resolved
  parent="$(dirname "$INSTALL_DIR")"
  (umask "$ORIG_UMASK" && mkdir -p "$parent")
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

# The lock is a symlink whose target names the holder (pid and process start
# time), so it is created atomically together with its content.
lock_id() {
  local start
  start="$(ps -o lstart= -p "$1" 2>/dev/null | tr -s ' \t' ' ' || true)"
  start="${start# }"
  printf '%s %s' "$1" "${start% }"
}

lock_is_live() {
  local pid="${1%% *}"
  [[ "$pid" =~ ^[0-9]+$ ]] && kill -0 "$pid" 2>/dev/null && [ "$(lock_id "$pid")" = "$1" ]
}

take_lock() {
  local me holder
  me="$(lock_id $$)"
  if ln -s "$me" "$LOCK" 2>/dev/null; then HAVE_LOCK=1; return 0; fi
  holder="$(readlink "$LOCK" 2>/dev/null || true)"
  lock_is_live "$holder" && die "another quickstart is already running (pid ${holder%% *})."
  # Stale: its run was killed, or its pid now belongs to another process.
  # Replace it under a second lock so that two runs cannot both take it over.
  mkdir "$TAKEOVER_DIR" 2>/dev/null \
    || die "another quickstart is taking over the lock. If none is running, remove $TAKEOVER_DIR and re-run."
  HAVE_TAKEOVER=1
  if [ "$(readlink "$LOCK" 2>/dev/null || true)" = "$holder" ]; then
    rm -rf "$LOCK"
    ln -s "$me" "$LOCK" 2>/dev/null && HAVE_LOCK=1
  fi
  rmdir "$TAKEOVER_DIR"
  HAVE_TAKEOVER=0
  [ "$HAVE_LOCK" = 1 ] || die "another quickstart is already running."
}

new_secret() {
  local value
  value="$(od -An -tx1 -N32 /dev/urandom | tr -d ' \n')"
  [ "${#value}" -eq 64 ] || die "could not read the OS random source."
  printf '%s' "$value"
}

FERNET_RE='^[A-Za-z0-9_-]{43}=$'

new_fernet_key() {
  local value
  value="$(head -c 32 /dev/urandom | base64 | tr '+/' '-_')"
  [[ "$value" =~ $FERNET_RE ]] || die "could not read the OS random source."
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

# The value written for a key that is missing from the env file.
default_value() {
  case "$1" in
    POSTGRES_USER|POSTGRES_DB|PGDATABASE) echo "open-dash" ;;
    DATABASE_URL) echo "postgresql://open-dash:$2@open-dash-db/open-dash" ;;
    USE_MINIO) echo 1 ;;
    APP_DOMAIN) echo localhost ;;
    WEB_URL|CORS_ALLOWED_ORIGINS) echo "http://localhost:$HTTP_PORT" ;;
    LISTEN_ADDRESS) echo 127.0.0.1 ;;
    LISTEN_HTTP_PORT) echo "$HTTP_PORT" ;;
    LISTEN_HTTPS_PORT) echo "$HTTPS_PORT" ;;
    DEBUG) echo 0 ;;
  esac
}

# Rewrite the env file atomically: every existing line is kept as it is, except
# the listen ports and URLs still on their old default; missing keys are added.
write_env_file() {
  local key value line pg="" volumes_checked=0 seen=" "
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
    secret+=("$key=$value")
    [ "$key" = POSTGRES_PASSWORD ] && pg="$value"
  done
  # Encrypted assistant keys in the database need the stored key, so it is
  # never replaced; a missing one is generated (no volume guard: without it
  # nothing was ever encrypted).
  if value="$(env_get "$FERNET_KEY")" && [ -n "$value" ]; then
    [[ "$value" =~ $FERNET_RE ]] || die "stored $FERNET_KEY in $ENV_FILE is not a Fernet key; fix or remove that line and re-run."
  else
    value="$(new_fernet_key)"
  fi
  secret+=("$FERNET_KEY=$value")

  TMP_FILE="$(mktemp "$INSTALL_DIR/.opendash.env.XXXXXX")"
  {
    if [ -f "$ENV_FILE" ]; then
      while IFS= read -r line || [ -n "$line" ]; do
        key="${line%%=*}"
        case "$key" in
          LISTEN_HTTP_PORT) line="$key=$HTTP_PORT" ;;
          LISTEN_HTTPS_PORT) line="$key=$HTTPS_PORT" ;;
          WEB_URL|CORS_ALLOWED_ORIGINS)
            [ "${line#*=}" = "http://localhost:$STORED_HTTP_PORT" ] && line="$key=http://localhost:$HTTP_PORT" ;;
        esac
        # Only real KEY=VALUE lines count; a comment naming a key does not.
        [[ "$line" != "$key" && "$key" =~ ^[A-Za-z_][A-Za-z0-9_]*$ ]] && seen="$seen$key "
        printf '%s\n' "$line"
      done < "$ENV_FILE"
    else
      echo "# Written by ./setup.sh quickstart. Contains secrets: keep it private."
      echo "# Your edits are kept across re-runs; secrets are generated once."
    fi
    for line in "${secret[@]}"; do
      case "$seen" in *" ${line%%=*} "*) ;; *) printf '%s\n' "$line" ;; esac
    done
    for key in "${SETTING_KEYS[@]}"; do
      case "$seen" in *" $key "*) ;; *) echo "$key=$(default_value "$key" "$pg")" ;; esac
    done
  } > "$TMP_FILE"
  chmod 600 "$TMP_FILE"
  mv -f "$TMP_FILE" "$ENV_FILE"
  TMP_FILE=""
}

# --- main ----------------------------------------------------------------------

if [ "$SETUP_CODE" = 1 ]; then
  [ -r "$ENV_FILE" ] || die "no installation in $INSTALL_DIR yet: run ./setup.sh quickstart first."
  # The API prints the code only to a terminal; compose exec passes ours through.
  compose exec api pidash-api ops instance rotate-setup-proof
  exit $?
fi

# Ports must be known for the preflight; use stored values on a re-run.
if [ -r "$ENV_FILE" ]; then
  STORED_HTTP_PORT="$(env_get LISTEN_HTTP_PORT || true)"
  STORED_HTTPS_PORT="$(env_get LISTEN_HTTPS_PORT || true)"
fi
HTTP_PORT="${HTTP_PORT:-$STORED_HTTP_PORT}"
HTTPS_PORT="${HTTPS_PORT:-$STORED_HTTPS_PORT}"
HTTP_PORT="${HTTP_PORT:-8080}"
HTTPS_PORT="${HTTPS_PORT:-8443}"
valid_port "$HTTP_PORT" || die "invalid --port: $HTTP_PORT"
valid_port "$HTTPS_PORT" || die "invalid --https-port: $HTTPS_PORT"

say "Open Dash quickstart: checking this machine..."
preflight
prepare_install_dir
take_lock
write_env_file
say "Settings and secrets: $ENV_FILE (owner-only)"

say "Starting Open Dash (compose project '$PROJECT'); this can take a few minutes on first run..."
set +e
compose up -d 2>&1 | redact
status="${PIPESTATUS[0]}"
set -e
[ "$status" -eq 0 ] || die "docker compose failed (exit $status). Fix the problem above and re-run ./setup.sh quickstart; your data is kept."

say "Containers started. Open Dash will be served at http://localhost:$HTTP_PORT once its services are up."
listen="$(env_get LISTEN_ADDRESS || true)"
if [ "$listen" = 127.0.0.1 ]; then
  say "It listens on 127.0.0.1 only, so other machines cannot reach it. To serve it on the network, create the instance admin first, then set LISTEN_ADDRESS in $ENV_FILE and re-run."
else
  say "warning: LISTEN_ADDRESS in $ENV_FILE is '${listen:-every interface}', so other machines can reach Open Dash. Create the instance admin now."
fi
say ""
say "Next, create the instance admin:"
say "  1. ./setup.sh quickstart --setup-code   (prints a one-time setup code)"
say "  2. Open http://localhost:$HTTP_PORT/god-mode/, create the admin and enter the code."
say "  3. Sign in at http://localhost:$HTTP_PORT with the same account."
say ""
say "Re-run ./setup.sh quickstart at any time; it resumes this installation and keeps its data."

#!/bin/bash
# Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.
#
# `./setup.sh start` must never say the server is ready while a migration has
# failed or the API is not serving, and must report ready once that is fixed.
#
# Runs install.sh's startServices against a stub `docker` on PATH, so no
# Docker daemon is needed:
#
#   bash deployments/cli/community/tests/test_start_readiness.sh

set -u

HERE=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
INSTALL_SH="$HERE/../install.sh"
FAILURES=0

# --- stub docker -----------------------------------------------------------
# Behaviour is read from files in $STUB_STATE:
#   migrator_exit   exit code the migrator container finished with
#   migrator_status container status reported by inspect (default "exited")
#   ready           "yes" makes check_readiness succeed, anything else fails
#   ready_after     succeed from the Nth readiness call on (overrides ready)
#   legacy          "yes" makes the image predate check_readiness; then
#   legacy_migrate  is the exit code of `manage.py migrate --check`
make_stub() {
    local bin="$1"
    mkdir -p "$bin"
    cat > "$bin/docker" <<'STUB'
#!/bin/bash
state="$STUB_STATE"
read_state() { cat "$state/$1" 2>/dev/null || echo "$2"; }
echo "docker $*" >> "$state/calls"
case "$1" in
  compose) exit 0 ;;
  container)
    case "$*" in
      *migrator*) echo "migrator-id" ;;
      *api*) echo "api-id" ;;
    esac
    exit 0 ;;
  inspect)
    case "$*" in
      *State.Status*) read_state migrator_status exited ;;
      *State.ExitCode*) read_state migrator_exit 0 ;;
    esac
    exit 0 ;;
  ps) echo "api-id pi-dash-app-api-1"; exit 0 ;;
  exec)
    if [ "$(read_state legacy no)" = yes ]; then
      case "$*" in
        *check_readiness*) echo "Unknown command: 'check_readiness'" >&2; exit 1 ;;
        *"migrate --check"*) exit "$(read_state legacy_migrate 0)" ;;
        *) exit 0 ;;
      esac
    fi
    n=$(( $(read_state ready_calls 0) + 1 ))
    echo "$n" > "$state/ready_calls"
    after=$(read_state ready_after 0)
    if [ "$after" -gt 0 ] && [ "$n" -ge "$after" ]; then echo ready; exit 0; fi
    if [ "$(read_state ready no)" = yes ]; then echo ready; exit 0; fi
    echo "CommandError: not ready: 1 unapplied migration(s): db.0999_broken" >&2
    exit 1 ;;
esac
exit 0
STUB
    chmod +x "$bin/docker"
}

# Run startServices in a subshell; prints its combined output, returns its exit code.
start_services() {
    (
        cd "$WORK" || exit 99
        export PATH="$WORK/bin:$PATH" STUB_STATE
        export READINESS_TIMEOUT=6 READINESS_INTERVAL=1 SETUP_SH_SOURCE_ONLY=1
        # shellcheck source=/dev/null
        source "$INSTALL_SH" > /dev/null 2>&1
        COMPOSE_CMD="docker compose"
        startServices
    ) 2>&1
}

setup_case() {
    WORK=$(mktemp -d)
    STUB_STATE="$WORK/state"
    mkdir -p "$STUB_STATE" "$WORK/pi-dash-app"
    echo "WEB_URL=http://localhost" > "$WORK/pi-dash-app/pi_dash.env"
    make_stub "$WORK/bin"
}

expect() {
    local name="$1" want_code="$2" got_code="$3" output="$4" want_text="${5:-}"
    local ok=true
    if [ -n "$want_text" ] && ! grep -q -i -e "$want_text" <<< "$output"; then ok=false; fi
    if [ "$want_code" = 0 ] && [ "$got_code" -ne 0 ]; then ok=false; fi
    if [ "$want_code" != 0 ] && [ "$got_code" -eq 0 ]; then ok=false; fi
    if [ "$want_code" != 0 ] && grep -q -e "started successfully" -e "access the application" <<< "$output"; then
        ok=false
    fi
    if [ "$want_code" = 0 ] && ! grep -q "access the application" <<< "$output"; then
        ok=false
    fi
    if $ok; then
        echo "ok   - $name"
    else
        echo "FAIL - $name (exit $got_code)"
        sed 's/^/       | /' <<< "$output"
        FAILURES=$((FAILURES + 1))
    fi
    rm -rf "$WORK"
}

# 1. Migrator exits non-zero: never ready, no success line.
setup_case
echo 1 > "$STUB_STATE/migrator_exit"
echo yes > "$STUB_STATE/ready"
out=$(start_services); code=$?
expect "failed migration is never reported ready" 1 "$code" "$out" "migration failed"

# 2. Migrator stuck restarting after failures: never ready.
setup_case
echo restarting > "$STUB_STATE/migrator_status"
echo 1 > "$STUB_STATE/migrator_exit"
echo yes > "$STUB_STATE/ready"
out=$(start_services); code=$?
expect "restarting migrator is never reported ready" 1 "$code" "$out" "migration failed"

# 3. Migrator "succeeded" but migrations are still unapplied (or the API never
#    serves): readiness times out and start fails instead of continuing.
setup_case
echo 0 > "$STUB_STATE/migrator_exit"
echo no > "$STUB_STATE/ready"
out=$(start_services); code=$?
expect "readiness timeout is a failure, not a warning" 1 "$code" "$out" "db.0999_broken"

# 4. Fixed: rerunning start after the fault is cleared reports ready.
setup_case
echo 1 > "$STUB_STATE/migrator_exit"
out=$(start_services); code=$?
expect "broken start fails" 1 "$code" "$out" "migration failed"
setup_case
echo 0 > "$STUB_STATE/migrator_exit"
echo yes > "$STUB_STATE/ready"
out=$(start_services); code=$?
expect "recovers once the migration is fixed" 0 "$code" "$out"

# 5. Readiness that comes up partway through the wait is reported ready.
setup_case
echo 0 > "$STUB_STATE/migrator_exit"
echo 3 > "$STUB_STATE/ready_after"
out=$(start_services); code=$?
expect "becomes ready within the wait" 0 "$code" "$out"

# 6. An image without check_readiness still gates on unapplied migrations.
setup_case
echo yes > "$STUB_STATE/legacy"
echo 1 > "$STUB_STATE/legacy_migrate"
out=$(start_services); code=$?
expect "older image with unapplied migrations is not ready" 1 "$code" "$out" "unapplied migrations"
setup_case
echo yes > "$STUB_STATE/legacy"
echo 0 > "$STUB_STATE/legacy_migrate"
out=$(start_services); code=$?
expect "older image, fully migrated, is ready" 0 "$code" "$out"

if [ "$FAILURES" -gt 0 ]; then
    echo "$FAILURES failure(s)"
    exit 1
fi
echo "all passed"

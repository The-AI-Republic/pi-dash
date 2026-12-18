#!/bin/bash
# Copyright (c) Pi Dash contributors
# SPDX-License-Identifier: AGPL-3.0-only
# See the LICENSE file for details.
#
# Pilot smoke test: install Pi Dash from a pinned commit on a fresh host that
# has only Docker (plus git and curl), and walk the whole first run.
#
#   deployments/pilot/smoke.sh --commit <40-hex sha> [options]
#
# Steps, each timed (seconds) into <results>/results.tsv and summary.md:
#   preflight      docker, compose v2, git and curl are present
#   checkout       the checkout is at --commit with a clean tree and has the
#                  pilot prerequisites (see --check-prereqs)
#                  (--fresh-clone <dir>: clone the pin there first)
#   build          deployments/pilot/build-images.sh: every image from source
#   quickstart     deployments/pilot/quickstart.sh (./setup.sh quickstart)
#   readiness      the aio container turns healthy, /app/healthcheck.sh says
#                  ready and the API answers on the canonical origin
#   setup_guard    the public listener refuses the first-admin sign-up (403),
#                  the bundle publishes the setup listener on loopback only
#                  (read with docker compose port) and it answers there, and
#                  the setup proof is never printed to a non-interactive output
#   telemetry      telemetry is off on a fresh install (opt-in only)
#   first_admin    [operator] the first admin is claimed with a setup proof
#   checklist      [operator] the setup checklist made a workspace and project
#   runner         [operator] a runner is enrolled and online
#   sample         [operator] the sample ticket was verified and is Done
#   backup_restore volumes.sh backup, then restore, then ready again with
#                  the same admin
#
# Operator steps print what to do and then poll the instance until it is
# done (or --operator-timeout). With --no-operator they are skipped.
#
# Options:
#   --commit <sha>          required: the full 40-hex commit to install
#   --repo <dir>            checkout to use (default: the one holding this script)
#   --fresh-clone <dir>     clone --commit from --repo-url into <dir> and use it
#   --repo-url <url>        default https://github.com/The-AI-Republic/pi-dash.git
#   --port <port>           HTTP port of the install (default 8080)
#   --setup-port <port>     setup listener's container port (default 8090); the
#                           host port is whatever the bundle publishes it on
#   --only <a,b,...>        run only these steps (e.g. an upgrade:
#                           --only preflight,checkout,build,quickstart,readiness)
#   --no-operator           skip the operator steps
#   --operator-timeout <s>  how long to wait for each operator step (default 3600)
#   --ready-timeout <s>     how long to wait for readiness (default 900)
#   --results <dir>         where to write results (default
#                           ${XDG_STATE_HOME:-~/.local/state}/pidash/pilot-smoke/<utc time>,
#                           outside the checkout: a kept backup holds secrets)
#   --dry-run               print every step and command; run nothing
#   --check-prereqs         only check that the checkout (--repo) has what the
#                           pilot needs: the AIO compose bundle publishing the
#                           setup listener on loopback, the AIO Dockerfile with
#                           its HEALTHCHECK and healthcheck.sh, and ./setup.sh
#                           with its quickstart subcommand and script. No --commit needed; exit 0 or 1.
#
# Exit: 0 every selected step passed; 1 a step failed; 2 nothing failed but
# some steps were skipped (not a pass for pilot sign-off).
#
# Never pushes, tags remotely or publishes anything. Never prints secrets: the
# settings file is only ever read by docker compose.

set -uo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
ALL_STEPS="preflight checkout build quickstart readiness setup_guard telemetry first_admin checklist runner sample backup_restore"
OPERATOR_STEPS="first_admin checklist runner sample"
# A failure here leaves nothing to test after it.
FOUNDATION_STEPS="preflight checkout build quickstart readiness"
# Files the pilot scripts need in the pinned checkout, each for what runs it.
# All come from the OSS prerequisite PRs (AIO compose bundle, readiness,
# setup listener, quickstart):
#   docker-compose.yml   every compose call (quickstart, readiness, backup)
#   Dockerfile           build-images.sh; its HEALTHCHECK drives readiness
#   healthcheck.sh       the readiness step runs /app/healthcheck.sh
#   setup.sh             quickstart.sh runs `./setup.sh quickstart` ...
#   quickstart.sh        ... which runs deployments/quickstart/quickstart.sh
#   check_readiness.py   the guide's `manage.sh check_readiness` (readiness PR)
PREREQS="deployments/aio/community/docker-compose.yml deployments/aio/community/Dockerfile deployments/aio/community/healthcheck.sh setup.sh deployments/quickstart/quickstart.sh apps/api/pi_dash/db/management/commands/check_readiness.py"

COMMIT=""
REPO="$(cd "$SCRIPT_DIR/../.." && pwd -P)"
FRESH_CLONE=""
REPO_URL="https://github.com/The-AI-Republic/pi-dash.git"
PORT=8080
SETUP_PORT=8090
ONLY=""
NO_OPERATOR=0
OPERATOR_TIMEOUT=3600
READY_TIMEOUT=900
RESULTS=""
DRY_RUN=0
CHECK_PREREQS=0
POLL="${PIDASH_SMOKE_POLL:-5}"

PROJECT="${PIDASH_QUICKSTART_PROJECT:-pidash-quickstart}"
QS_HOME="${PIDASH_QUICKSTART_HOME:-${XDG_DATA_HOME:-$HOME/.local/share}/pidash/quickstart}"

die() { printf 'smoke: %s\n' "$*" >&2; exit 1; }
say() { printf '%s\n' "$*"; }

need_value() { [ "$2" -ge 2 ] || die "$1 needs a value"; }
while [ $# -gt 0 ]; do
  case "$1" in
    --commit) need_value "$1" $#; COMMIT="$2"; shift 2 ;;
    --repo) need_value "$1" $#; REPO="$2"; shift 2 ;;
    --fresh-clone) need_value "$1" $#; FRESH_CLONE="$2"; shift 2 ;;
    --repo-url) need_value "$1" $#; REPO_URL="$2"; shift 2 ;;
    --port) need_value "$1" $#; PORT="$2"; shift 2 ;;
    --setup-port) need_value "$1" $#; SETUP_PORT="$2"; shift 2 ;;
    --only) need_value "$1" $#; ONLY="$(printf '%s' "$2" | tr ',' ' ')"; shift 2 ;;
    --no-operator) NO_OPERATOR=1; shift ;;
    --operator-timeout) need_value "$1" $#; OPERATOR_TIMEOUT="$2"; shift 2 ;;
    --ready-timeout) need_value "$1" $#; READY_TIMEOUT="$2"; shift 2 ;;
    --results) need_value "$1" $#; RESULTS="$2"; shift 2 ;;
    --dry-run) DRY_RUN=1; shift ;;
    --check-prereqs) CHECK_PREREQS=1; shift ;;
    -h|--help) sed -n '2,60p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'; exit 0 ;;
    *) die "unknown option: $1 (see --help)" ;;
  esac
done

[[ "$SETUP_PORT" =~ ^[0-9]+$ ]] || die "not a number: $SETUP_PORT"

# A file without its comment lines (shell, Dockerfile and YAML all use #).
uncommented() { grep -v '^[[:space:]]*#' "$1"; }

# Prints one line per missing prerequisite in the checkout; silent when none.
missing_prereqs() {
  local f compose="$REPO/deployments/aio/community/docker-compose.yml"
  for f in $PREREQS; do
    [ -f "$REPO/$f" ] || printf 'missing %s\n' "$f"
  done
  if [ -f "$REPO/setup.sh" ] && ! uncommented "$REPO/setup.sh" | grep -Eq '"\$\{?1(:-)?\}?" *!?= *"?quickstart"?|^[[:space:]]*"?quickstart"?\)'; then
    printf 'setup.sh has no quickstart subcommand\n'
  fi
  if [ -f "$REPO/deployments/aio/community/Dockerfile" ] \
    && ! uncommented "$REPO/deployments/aio/community/Dockerfile" | grep -Eq '^[[:space:]]*HEALTHCHECK[[:space:]]'; then
    printf 'the AIO Dockerfile has no HEALTHCHECK (readiness needs it)\n'
  fi
  if [ -f "$compose" ] && ! uncommented "$compose" | grep -Eq "127\.0\.0\.1:[^\"' ]*:$SETUP_PORT([\"' /]|\$)"; then
    printf 'the compose bundle does not publish the setup listener (container port %s) on 127.0.0.1\n' "$SETUP_PORT"
  fi
}

if [ "$CHECK_PREREQS" = 1 ]; then
  [ -n "$FRESH_CLONE" ] && REPO="$FRESH_CLONE"
  problems="$(missing_prereqs)"
  if [ -n "$problems" ]; then
    printf 'smoke: %s lacks pilot prerequisites (they come with the OSS prerequisite PRs):\n' "$REPO" >&2
    printf '%s\n' "$problems" | sed 's/^/  /' >&2
    exit 1
  fi
  say "smoke: $REPO has every pilot prerequisite"
  exit 0
fi

[[ "$COMMIT" =~ ^[0-9a-f]{40}$ ]] || die "--commit must be a full 40-character lowercase commit sha (got '${COMMIT}')"
for n in "$PORT" "$SETUP_PORT" "$OPERATOR_TIMEOUT" "$READY_TIMEOUT"; do
  [[ "$n" =~ ^[0-9]+$ ]] || die "not a number: $n"
done
for s in $ONLY; do
  case " $ALL_STEPS " in *" $s "*) ;; *) die "unknown step in --only: $s" ;; esac
done
[ -n "$FRESH_CLONE" ] && REPO="$FRESH_CLONE"

TAG="pilot-${COMMIT:0:12}"
COMPOSE_FILE="$REPO/deployments/aio/community/docker-compose.yml"
ENV_FILE="$QS_HOME/pidash.env"
ORIGIN="http://localhost:$PORT"
SETUP_ORIGIN=""   # from the running bundle: resolve_setup_origin

if [ "$DRY_RUN" = 0 ]; then
  # Never inside the checkout by default: a failed backup rehearsal keeps a
  # backup there that holds pidash.env and its secrets.
  RESULTS="${RESULTS:-${XDG_STATE_HOME:-$HOME/.local/state}/pidash/pilot-smoke/$(date -u +%Y%m%dT%H%M%SZ)}"
  mkdir -p "$RESULTS" || die "cannot create results directory $RESULTS"
  RESULTS="$(cd "$RESULTS" && pwd -P)"
  printf 'step\tstatus\tseconds\tdetail\n' > "$RESULTS/results.tsv"
fi

# --- helpers ---------------------------------------------------------------

# Run a command, or only show it in a dry run.
run() {
  if [ "$DRY_RUN" = 1 ]; then printf '  + %s\n' "$*"; return 0; fi
  "$@"
}

compose() {
  APP_RELEASE="$TAG" PI_DASH_HTTP_PORT="$PORT" \
    docker compose -p "$PROJECT" -f "$COMPOSE_FILE" --env-file "$ENV_FILE" "$@"
}

# A Django management command in the aio container (deployments/pilot/manage.sh).
manage() {
  PIDASH_PILOT_TAG="$TAG" PI_DASH_HTTP_PORT="$PORT" PIDASH_QUICKSTART_PROJECT="$PROJECT" \
    PIDASH_QUICKSTART_HOME="$QS_HOME" bash "$REPO/deployments/pilot/manage.sh" "$@" < /dev/null
}

# Run Python in the instance's Django shell. The code prints one line
# "SMOKE_RESULT=<value>"; only that value is echoed back.
django() {
  local out
  out="$(manage shell -c "$1" 2>/dev/null)" || return 1
  printf '%s\n' "$out" | sed -n 's/^SMOKE_RESULT=//p' | tail -n 1
}

# Healthcheck output goes into results.tsv and summary.md, which operators
# paste into a public feedback issue: drop URLs and anything credential-like.
redact() {
  sed -E -e 's#[A-Za-z][A-Za-z0-9+.-]*://[^[:space:]]*#<url>#g' \
    -e 's#((pass(word)?|secret|token|key)[A-Za-z_]*[=:])[^[:space:]]*#\1<redacted>#Ig' | cut -c1-200
}

http_status() {  # method url -> status code (000 when nothing answers)
  curl -s -o /dev/null -w '%{http_code}' -X "$1" --max-time 10 "$2" 2>/dev/null || true
}

# poll <timeout seconds> <command...>: until the command succeeds.
poll() {
  local timeout="$1" start
  shift
  start="$(date +%s)"
  while :; do
    "$@" && return 0
    [ $(( $(date +%s) - start )) -ge "$timeout" ] && return 1
    sleep "$POLL"
  done
}

admin_count() { django 'from pi_dash.license.models import InstanceAdmin; print("SMOKE_RESULT=%d" % InstanceAdmin.objects.count())'; }
has_admin() { [ "$(admin_count)" -ge 1 ] 2>/dev/null; }
has_workspace_and_project() {
  local n
  n="$(django 'from pi_dash.db.models import Workspace, Project; print("SMOKE_RESULT=%d" % min(Workspace.objects.count(), Project.objects.count()))')"
  [ "${n:-0}" -ge 1 ] 2>/dev/null
}
has_online_runner() {
  local n
  n="$(django 'from pi_dash.runner.models import Runner; print("SMOKE_RESULT=%d" % Runner.objects.filter(status__in=["online", "busy"]).count())')"
  [ "${n:-0}" -ge 1 ] 2>/dev/null
}
sample_done() {
  local n
  n="$(django 'from pi_dash.db.models import Issue; print("SMOKE_RESULT=%d" % Issue.objects.filter(external_source="pidash_sample", state__group="completed").count())')"
  [ "${n:-0}" -ge 1 ] 2>/dev/null
}

# --- steps -----------------------------------------------------------------
# Each step returns 0 (pass) or 1 (fail) and sets DETAIL. In a dry run it
# only prints what it would do.

DETAIL=""

step_preflight() {
  local tool missing=""
  if [ "$DRY_RUN" = 1 ]; then
    say "  check: docker, docker compose (v2), docker daemon, git, curl"
    return 0
  fi
  for tool in docker git curl; do
    command -v "$tool" > /dev/null 2>&1 || missing="$missing $tool"
  done
  [ -z "$missing" ] || { DETAIL="missing:$missing"; return 1; }
  docker compose version > /dev/null 2>&1 || { DETAIL="docker compose v2 not found"; return 1; }
  docker info > /dev/null 2>&1 || { DETAIL="cannot reach the Docker daemon"; return 1; }
  DETAIL="docker $(docker version --format '{{.Server.Version}}' 2>/dev/null); $(docker compose version --short 2>/dev/null)"
}

step_checkout() {
  local head problems
  if [ -n "$FRESH_CLONE" ]; then
    # The guide's install commands: fetch exactly the pinned commit.
    if [ "$DRY_RUN" = 0 ] && [ -e "$FRESH_CLONE" ] && [ -n "$(ls -A "$FRESH_CLONE" 2>/dev/null)" ]; then
      DETAIL="--fresh-clone target $FRESH_CLONE is not empty"; return 1
    fi
    run git init -q "$FRESH_CLONE" || { DETAIL="git init failed"; return 1; }
    run git -C "$FRESH_CLONE" remote add origin "$REPO_URL" || { DETAIL="git remote add failed"; return 1; }
    run git -C "$FRESH_CLONE" fetch -q --depth 1 origin "$COMMIT" || { DETAIL="cannot fetch $COMMIT from $REPO_URL"; return 1; }
    run git -C "$FRESH_CLONE" checkout -q --detach FETCH_HEAD || { DETAIL="git checkout failed"; return 1; }
  fi
  if [ "$DRY_RUN" = 1 ]; then
    say "  check: $REPO is at $COMMIT with no local changes"
    say "  check: it has $PREREQS; setup.sh has the quickstart subcommand,"
    say "         the AIO Dockerfile a HEALTHCHECK, and the bundle publishes port $SETUP_PORT on 127.0.0.1"
    return 0
  fi
  head="$(git -C "$REPO" rev-parse HEAD 2>/dev/null)" || { DETAIL="$REPO is not a git checkout"; return 1; }
  [ "$head" = "$COMMIT" ] || { DETAIL="checkout is at $head, not the pin $COMMIT"; return 1; }
  [ -z "$(git -C "$REPO" status --porcelain --untracked-files=no)" ] || { DETAIL="checkout has local changes"; return 1; }
  problems="$(missing_prereqs | paste -sd ';' -)"
  [ -z "$problems" ] || { DETAIL="the pin lacks pilot prerequisites: $problems"; return 1; }
  DETAIL="$REPO at $COMMIT"
}

step_build() {
  run bash "$REPO/deployments/pilot/build-images.sh" "$REPO" "$TAG" || { DETAIL="image build failed"; return 1; }
  DETAIL="images tagged $TAG (local only)"
}

step_quickstart() {
  run bash "$REPO/deployments/pilot/quickstart.sh" --port "$PORT" || { DETAIL="quickstart failed"; return 1; }
  DETAIL="compose project $PROJECT on $ORIGIN"
}

aio_healthy() {
  local id
  id="$(compose ps -q aio 2>/dev/null)"
  [ -n "$id" ] && [ "$(docker inspect --format '{{.State.Health.Status}}' "$id" 2>/dev/null)" = healthy ]
}
api_answers() { case "$(http_status GET "$ORIGIN/api/instances/")" in 2??) return 0 ;; esac; return 1; }

step_readiness() {
  local why
  if [ "$DRY_RUN" = 1 ]; then
    say "  poll (up to ${READY_TIMEOUT}s): aio container health is 'healthy'"
    say "  check: /app/healthcheck.sh in the aio container says ready"
    say "  check: GET $ORIGIN/api/instances/ answers 2xx"
    return 0
  fi
  if ! poll "$READY_TIMEOUT" aio_healthy; then
    why="$(compose exec -T aio /app/healthcheck.sh < /dev/null 2>&1 | tail -n 1 | redact)"
    DETAIL="aio not healthy after ${READY_TIMEOUT}s: ${why:-no healthcheck output}"
    return 1
  fi
  why="$(compose exec -T aio /app/healthcheck.sh < /dev/null 2>&1 | tail -n 1 | redact)"
  [ "$why" = ready ] || { DETAIL="healthcheck.sh says: $why"; return 1; }
  poll "${PIDASH_SMOKE_API_TIMEOUT:-60}" api_answers || { DETAIL="$ORIGIN/api/instances/ does not answer 2xx"; return 1; }
  DETAIL="healthy; healthcheck ready; API answers on $ORIGIN"
}

# Sets SETUP_ORIGIN from where the running bundle publishes the setup
# listener. Returns 1 when it is not published, 2 when not on loopback.
resolve_setup_origin() {
  local addr
  SETUP_ORIGIN=""
  addr="$(compose port aio "$SETUP_PORT" 2>/dev/null | head -n 1)"
  case "$addr" in
    127.0.0.1:[1-9]*|"[::1]":[1-9]*) SETUP_ORIGIN="http://$addr" ;;
    ""|*:0) return 1 ;;
    *) SETUP_HOST_ADDR="$addr"; return 2 ;;
  esac
}

step_setup_guard() {
  local status out rc
  if [ "$DRY_RUN" = 1 ]; then
    say "  check: POST $ORIGIN/api/instances/admins/sign-up/ answers 403 (public listener)"
    say "  + docker compose -p $PROJECT ... port aio $SETUP_PORT   (must be 127.0.0.1:<port>)"
    say "  check: http://127.0.0.1:<that port>/god-mode/ answers (setup listener)"
    say "  check: rotate_setup_proof refuses a non-interactive output"
    return 0
  fi
  status="$(http_status POST "$ORIGIN/api/instances/admins/sign-up/")"
  [ "$status" = 403 ] || { DETAIL="public sign-up answered $status, expected 403"; return 1; }
  resolve_setup_origin
  case $? in
    1) DETAIL="the bundle does not publish the setup listener (container port $SETUP_PORT); it must be published on 127.0.0.1"; return 1 ;;
    2) DETAIL="the setup listener is published on $SETUP_HOST_ADDR, not on loopback (127.0.0.1)"; return 1 ;;
  esac
  status="$(http_status GET "$SETUP_ORIGIN/god-mode/")"
  case "$status" in
    000) DETAIL="setup listener does not answer on $SETUP_ORIGIN"; return 1 ;;
    5??) DETAIL="setup listener on $SETUP_ORIGIN answered $status"; return 1 ;;
  esac
  out="$(manage rotate_setup_proof 2>&1)"
  rc=$?
  if [ "$rc" -eq 0 ] || ! printf '%s' "$out" | grep -q "non-interactive"; then
    DETAIL="rotate_setup_proof did not refuse a non-interactive output"
    return 1
  fi
  DETAIL="public sign-up 403; setup listener answers on $SETUP_ORIGIN; proof needs a terminal"
}

step_telemetry() {
  local value
  if [ "$DRY_RUN" = 1 ]; then
    say "  check: Instance.is_telemetry_enabled is off before any admin opts in"
    return 0
  fi
  value="$(django 'from pi_dash.license.models import Instance; i = Instance.objects.first(); print("SMOKE_RESULT=%s" % ("missing" if i is None else ("on" if i.is_telemetry_enabled else "off")))')"
  case "$value" in
    off) DETAIL="off by default" ;;
    on) DETAIL="telemetry is on in a fresh install; it must be opt-in"; return 1 ;;
    *) DETAIL="could not read the instance (${value:-no answer})"; return 1 ;;
  esac
}

operator_wait() {  # <check function> <what it waits for>
  if [ "$DRY_RUN" = 1 ]; then
    say "  poll (up to ${OPERATOR_TIMEOUT}s): $2"
    return 0
  fi
  say "  waiting up to ${OPERATOR_TIMEOUT}s for: $2"
  poll "$OPERATOR_TIMEOUT" "$1" || { DETAIL="timed out waiting for: $2"; return 1; }
  DETAIL="$2"
}

step_first_admin() {
  local origin host_port
  [ -n "$SETUP_ORIGIN" ] || [ "$DRY_RUN" = 1 ] || resolve_setup_origin
  origin="${SETUP_ORIGIN:-http://127.0.0.1:<setup port>}"
  host_port="${origin##*:}"
  say "  OPERATOR: in another terminal on this host, issue a setup proof (shown once):"
  say "      cd $REPO && deployments/pilot/manage.sh rotate_setup_proof"
  say "    then open $origin/god-mode/ (from another machine: ssh -L $host_port:127.0.0.1:$host_port <host>)"
  say "    and create the first admin with that proof. Leave telemetry off unless you choose to share it."
  operator_wait has_admin "an instance admin exists"
}

step_checklist() {
  say "  OPERATOR: sign in at $ORIGIN and follow the setup checklist: create a workspace and a project."
  operator_wait has_workspace_and_project "a workspace and a project exist"
}

step_runner() {
  say "  OPERATOR: on the machine that has Claude Code, build the runner from commit $COMMIT"
  say "    (docs/pilot/README.md, 'Connect a runner'), then:"
  say "      pidash auth login --url $ORIGIN     (approve the device code in the browser)"
  say "    and register this machine as a runner with Claude Code as its agent, as the login offers."
  operator_wait has_online_runner "a runner is online"
}

step_sample() {
  say "  OPERATOR: in the setup checklist, start the sample ticket on the runner you just connected."
  operator_wait sample_done "the sample ticket was verified and is Done"
}

# On a failed rehearsal the backup stays for the operator to recover from or
# inspect; say so loudly, because it holds pidash.env and its secrets.
backup_kept() {  # <dir> <detail>
  DETAIL="$2"
  if [ -e "$1" ]; then
    DETAIL="$DETAIL; backup kept at $1 (holds secrets: delete it when done)"
    printf '  WARNING: backup kept at %s; it holds pidash.env and its secrets. Delete it when done.\n' "$1"
  fi
}

step_backup_restore() {
  local before after dir="$RESULTS/backup"
  if [ "$DRY_RUN" = 1 ]; then
    say "  + docker compose -p $PROJECT ... stop"
    say "  + deployments/pilot/volumes.sh backup <results>/backup"
    say "  + deployments/pilot/volumes.sh restore <results>/backup"
    say "  + deployments/pilot/quickstart.sh --port $PORT"
    say "  poll: ready again, with the same number of admins"
    return 0
  fi
  before="$(admin_count)"
  compose stop > /dev/null 2>&1 || { DETAIL="compose stop failed"; return 1; }
  PIDASH_QUICKSTART_PROJECT="$PROJECT" PIDASH_QUICKSTART_HOME="$QS_HOME" \
    bash "$REPO/deployments/pilot/volumes.sh" backup "$dir" || { backup_kept "$dir" "backup failed"; return 1; }
  PIDASH_QUICKSTART_PROJECT="$PROJECT" PIDASH_QUICKSTART_HOME="$QS_HOME" \
    bash "$REPO/deployments/pilot/volumes.sh" restore "$dir" || { backup_kept "$dir" "restore failed (the install is stopped)"; return 1; }
  bash "$REPO/deployments/pilot/quickstart.sh" --port "$PORT" || { backup_kept "$dir" "restart after restore failed"; return 1; }
  poll "$READY_TIMEOUT" aio_healthy || { backup_kept "$dir" "not healthy after restore"; return 1; }
  after="$(admin_count)"
  [ -n "$before" ] && [ "$before" = "$after" ] || { backup_kept "$dir" "admins before restore: ${before:-?}, after: ${after:-?}"; return 1; }
  rm -rf "$dir"   # it holds secrets; the rehearsal is done
  DETAIL="backup and restore of every volume; $after admin(s) kept"
}

# --- main ------------------------------------------------------------------

selected() { [ -z "$ONLY" ] && return 0; case " $ONLY " in *" $1 "*) return 0 ;; esac; return 1; }
is_in() { case " $2 " in *" $1 "*) return 0 ;; esac; return 1; }

FAILED=0
SKIPPED=0
STOP=""
OPERATOR_BROKEN=0
record() {  # step status seconds detail
  printf '  %-15s %-8s %5ss  %s\n' "$1" "$2" "$3" "$4"
  [ "$DRY_RUN" = 1 ] || printf '%s\t%s\t%s\t%s\n' "$1" "$2" "$3" "$4" >> "$RESULTS/results.tsv"
}

say "Pi Dash pilot smoke test: commit $COMMIT, images $TAG, origin $ORIGIN"
[ "$DRY_RUN" = 1 ] && say "(dry run: nothing is executed)"

for step in $ALL_STEPS; do
  selected "$step" || continue
  say ""
  say "== $step"
  if [ -n "$STOP" ]; then
    record "$step" "NOT RUN" 0 "after $STOP failed"; SKIPPED=1; continue
  fi
  if is_in "$step" "$OPERATOR_STEPS"; then
    if [ "$NO_OPERATOR" = 1 ]; then record "$step" SKIP 0 "--no-operator"; SKIPPED=1; continue; fi
    if [ "$OPERATOR_BROKEN" = 1 ]; then record "$step" "NOT RUN" 0 "an earlier operator step did not pass"; SKIPPED=1; continue; fi
  fi
  DETAIL=""
  started="$(date +%s)"
  if "step_$step"; then
    status=PASS
  else
    status=FAIL; FAILED=1
    is_in "$step" "$FOUNDATION_STEPS" && STOP="$step"
    is_in "$step" "$OPERATOR_STEPS" && OPERATOR_BROKEN=1
  fi
  [ "$DRY_RUN" = 1 ] && status=PLANNED
  record "$step" "$status" "$(( $(date +%s) - started ))" "$DETAIL"
done

say ""
if [ "$DRY_RUN" = 1 ]; then
  say "Dry run complete."
  exit 0
fi

{
  echo "# Pi Dash pilot smoke test"
  echo ""
  echo "- Commit: \`$COMMIT\` (images \`$TAG\`, built from source on this host)"
  echo "- Finished: $(date -u +%Y-%m-%dT%H:%M:%SZ)"
  echo "- Host: $(uname -srm); $(getconf _NPROCESSORS_ONLN 2>/dev/null || echo '?') CPUs"
  echo ""
  echo "| Step | Status | Seconds | Detail |"
  echo "| --- | --- | ---: | --- |"
  tail -n +2 "$RESULTS/results.tsv" | awk -F '\t' '{ printf "| %s | %s | %s | %s |\n", $1, $2, $3, $4 }'
} > "$RESULTS/summary.md"

say "Results: $RESULTS/summary.md"
if [ "$FAILED" = 1 ]; then say "RESULT: FAIL"; exit 1; fi
if [ "$SKIPPED" = 1 ]; then say "RESULT: PARTIAL (steps skipped; not a pilot sign-off)"; exit 2; fi
say "RESULT: PASS"
exit 0

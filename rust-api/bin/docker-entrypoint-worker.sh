#!/bin/bash
set -e

if command -v opendash-api >/dev/null 2>&1; then
  API_BIN=opendash-api
else
  API_BIN=pidash-api
fi
"$API_BIN" ops wait_for_db
# Fail fast when the schema is not current (NEWPIDASH-380): the release
# migrator owns upgrades; services never wait for migrations and never run DDL.
"$API_BIN" migrate check
# Run the processes
#
# ``--concurrency`` bounds the prefork pool. Left unset, Celery forks one child
# per CPU, and every child holds its own Postgres connection for the life of
# the worker — so on a large host the worker's connection footprint scales with
# the box rather than with the database, which here is shared with home-page.
# One child is one connection, so this number IS the worker's budget.
#
# The default is min(nproc, 8): a ceiling, never a floor. Defaulting to a flat
# 8 would *raise* the footprint on a small host (the prod API EC2 is a 2-vCPU
# t3.medium, where Celery would otherwise pick 2), which is the opposite of the
# intent. Set CELERY_WORKER_CONCURRENCY to override deliberately.
#
# Rust note: `pidash-api worker` multiplexes jobs over a shared pool (10
# connections on DATABASE_URL), so --concurrency bounds in-flight jobs, not
# Postgres backends. The min(nproc, 8) ceiling still applies as the job
# budget, and CELERY_WORKER_CONCURRENCY keeps its name and meaning.
concurrency="${CELERY_WORKER_CONCURRENCY:-}"
if [ -z "$concurrency" ]; then
  # ``|| echo 8`` so a missing nproc falls back to the ceiling rather than an
  # empty --concurrency. Plain `if`, not `[ … ] && …`: under `set -e` a false
  # test as the last command of the script's list would abort the container.
  concurrency=$(nproc 2>/dev/null || echo 8)
  if [ "$concurrency" -gt 8 ]; then
    concurrency=8
  fi
fi

# Phase 2: the queue label and the scheduler flag. The general worker
# keeps the default `celery` queue and runs the scheduler; the agent
# worker (`cloud_agent` queue) sets WORKER_QUEUE=cloud_agent and
# WORKER_NO_SCHEDULER=1. `PIDASH_BEAT_ONLY` is read inside the worker
# builder, not here; DATABASE_MAX_CONNECTIONS and
# PIDASH_WORKER_SHUTDOWN_GRACE_SECS likewise.
queue="${WORKER_QUEUE:-celery}"
worker_args=(--concurrency "$concurrency" --queue "$queue")
if [ "${WORKER_NO_SCHEDULER:-}" = "1" ] || [ "${WORKER_NO_SCHEDULER:-}" = "true" ]; then
  worker_args+=(--no-scheduler)
fi
# ``exec`` so celery is PID 1 of the container and receives SIGTERM directly:
# as a bash child it does not, and a redeploy then leaves its connections to be
# reaped by timeout instead of closed on shutdown.
exec "$API_BIN" worker "${worker_args[@]}"

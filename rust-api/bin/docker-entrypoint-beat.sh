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
# No `exec`, like Python (:8). The Rust worker also runs the scheduler
# loop (there is no scheduler-only mode); the scheduler lock keeps a
# worker + beat pair from double-scheduling.
"$API_BIN" worker

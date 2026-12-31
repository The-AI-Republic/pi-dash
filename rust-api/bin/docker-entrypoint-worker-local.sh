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

# watchmedo (Python-only) is dropped: local autoreload is `cargo watch`
# outside the image. No --concurrency flag, like Python (binary default 4;
# Celery would default to nproc).
exec "$API_BIN" worker

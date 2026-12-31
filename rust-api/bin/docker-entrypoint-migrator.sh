#!/bin/bash
set -e

if command -v opendash-api >/dev/null 2>&1; then
  API_BIN=opendash-api
else
  API_BIN=pidash-api
fi
# $1 is dropped here: the release step takes no arguments, and `ops
# wait_for_db` takes none (clap would exit 2).
"$API_BIN" ops wait_for_db

# The schema is owned by the native Rust migrator (NEWPIDASH-380): no
# Python, no Django. This runs once as the release/install step; if it
# fails or does not finish, the release fails and the old services keep
# running. Services never migrate — they run only `migrate check`.
"$API_BIN" migrate up

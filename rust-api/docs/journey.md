<!--
Copyright (c) Open Dash contributors
SPDX-License-Identifier: AGPL-3.0-only
See the LICENSE file for details.
-->

# End-to-end journey suite

`rust-api/scripts/journey-run.sh` walks the core user flows through the web
app, the CLI and (through an optional hook) any additional client such as an
MCP client, against a disposable local stack. It is the same suite for a
`main` build and a `new_bk_dev` build: point it at the checkout or prebuilt
binaries you want to test and compare the printed results.

## One command

From the checkout that contains this suite:

```bash
rust-api/scripts/journey-run.sh
```

It exits non-zero if any journey fails, and prints one `JOURNEY_RESULT` line
per journey plus a `JOURNEY_SUMMARY` line:

```text
JOURNEY_RESULT web create and edit a work item PASS
...
JOURNEY_RESULT cli create work item PASS
...
JOURNEY_SUMMARY web:9/9+0+0 cli:8/8+0+0
JOURNEY_EXIT=0
```

The summary format is `<surface>:<passed>/<passed>+<skipped>+<failed>` per
surface. `JOURNEY_EXIT` is `0` on success and `1` on any failure.

## What it starts

Everything is disposable and isolated per run:

- a private PostgreSQL cluster (or a scratch database on
  `CONTRACT_PG_ADMIN_URL`) on a random port;
- a private Redis server on a random port (a local `redis-server` 7.2+ if
  available, otherwise a `redis:7` container);
- a private MinIO container (or `JOURNEY_S3_ENDPOINT_URL`) for file uploads,
  with a bucket named by `JOURNEY_S3_BUCKET` (default `parity19-assets`, the
  bucket the web e2e server proxies at `/parity19-assets`);
- the Django fallback upstream (`manage.py runserver`, `test` settings) so
  endpoints not yet ported still answer;
- the API server (`pidash-api serve`, every `PIDASH_RUST_*` flag on, plus
  any `JOURNEY_EXTRA_FLAGS`);
- the built web app served from the target checkout's `dist/web`, plus a
  small live-document stub for page content;
- the journeys themselves: Playwright specs, the CLI journeys script, and
  the optional extra-client command.

It seeds a workspace, two projects with workflow states, an admin and a
member, and an API token, then runs the surfaces in this order: web, CLI,
extra client. On exit it stops the processes, drops the scratch database and
removes the run directory unless `JOURNEY_KEEP=1`.

## Prerequisites

- Rust toolchain; the runner builds `pidash-api` (and the `pidash` CLI when
  the CLI surface runs) if the binary is missing.
- Node/pnpm and installed workspace dependencies for the target checkout.
  The runner runs `pnpm install --frozen-lockfile` and
  `pnpm --filter web_new build:web` when `dist/web/index.html` is missing or
  `JOURNEY_REBUILD_WEB=1`.
- Playwright browsers for Chromium (default
  `~/.cache/ms-playwright`, override with `JOURNEY_PLAYWRIGHT_BROWSERS`).
- Docker for the MinIO container (or an existing S3 endpoint via
  `JOURNEY_S3_ENDPOINT_URL`) and, when no local `redis-server` 7.2+ is on
  `PATH`, for a `redis:7` container; PostgreSQL server binaries (`initdb`,
  `pg_ctl`) or an existing Postgres server via `CONTRACT_PG_ADMIN_URL`
  (optional `CONTRACT_PG_BINDIR`).
- Python 3 with `django`, `psycopg`, `httpx`, `redis`, `boto3` and
  `requests` (auto-detected, or set `JOURNEY_PYTHON`).
- The suite itself only needs Python's standard library for the CLI and
  extra-client hooks.

## Running against `main` and `new_bk_dev`

The suite lives in the checkout containing `rust-api/scripts/journey-run.sh`
(the _suite checkout_). The _target checkout_ is named by
`JOURNEY_TARGET_REPO` and supplies the built web app, the binaries and the
database migrations (it runs `pidash-api migrate up`, or `JOURNEY_MIGRATE_BIN` /
`JOURNEY_MIGRATE_CMD` when set; the Django fallback runs only as an upstream
server, not as the migrator). Run the same suite checkout against each
target so the journeys are identical, and give each run its own results file:

```bash
# new_bk_dev build (target defaults to the suite checkout)
JOURNEY_RESULTS_FILE=/tmp/journey-new.txt \
  rust-api/scripts/journey-run.sh

# main build (separate checkout/worktree with its own dist/web and binaries)
JOURNEY_TARGET_REPO=/path/to/pi-dash-main \
  JOURNEY_API_BIN=/path/to/pi-dash-main/rust-api/target/debug/pidash-api \
  JOURNEY_CLI_BIN=/path/to/pi-dash-main/target/debug/pidash \
  JOURNEY_RESULTS_FILE=/tmp/journey-main.txt \
  rust-api/scripts/journey-run.sh

diff -u /tmp/journey-new.txt /tmp/journey-main.txt
```

If the `main` checkout is older than the journey suite, keep the suite
checkout on the branch that carries it and point `JOURNEY_TARGET_REPO` at
the `main` checkout; the web specs still come from the suite checkout while
the served app comes from the target checkout.

Set `JOURNEY_RESULTS_FILE` on every run you want to compare. The file
contains only the `JOURNEY_RESULT` lines, so `diff -u` shows any result
difference directly. A build passes by producing the same result lines as
the other build, with no `FAIL` lines.

## Environment overrides

| Variable                      | Meaning                                                                                                                                                                                                                             |
| ----------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `JOURNEY_TARGET_REPO`         | Checkout to build/serve (default: suite checkout).                                                                                                                                                                                  |
| `JOURNEY_API_BIN`             | API binary (default `<target>/rust-api/target/debug/pidash-api`).                                                                                                                                                                   |
| `JOURNEY_CLI_BIN`             | CLI binary (default `<target>/target/debug/pidash`).                                                                                                                                                                                |
| `JOURNEY_MIGRATE_BIN`         | Migrator binary; runs `<bin> up` (default: `pidash-api migrate up`).                                                                                                                                                                |
| `JOURNEY_MIGRATE_CMD`         | Shell command for the migrate step; overrides `JOURNEY_MIGRATE_BIN`. Runs with `JOURNEY_TARGET_REPO` and `JOURNEY_SUITE_REPO` in the environment. Use this when the target needs a custom migration sequence before the API starts. |
| `JOURNEY_EXTRA_FLAGS`         | Space-separated `KEY=VALUE` (or bare `KEY`) entries added to the API server environment.                                                                                                                                            |
| `JOURNEY_EXTRA_JOURNEY_CMD`   | Shell command run as an extra surface after web and CLI. It must print `JOURNEY_RESULT <surface> <name> PASS` or `JOURNEY_RESULT <surface> <name> FAIL` lines (stderr goes to the run log).                                         |
| `JOURNEY_SKIP_WEB`            | `1` skips the Playwright surface (prints a SKIP result).                                                                                                                                                                            |
| `JOURNEY_SKIP_CLI`            | `1` skips the CLI surface (prints a SKIP result).                                                                                                                                                                                   |
| `JOURNEY_SKIP_WEB_TESTS`      | `1` starts the web server but skips the Playwright tests.                                                                                                                                                                           |
| `JOURNEY_WEB_GREP`            | Passed to Playwright as `--grep` to run a subset of web journeys.                                                                                                                                                                   |
| `JOURNEY_REBUILD_WEB`         | `1` rebuilds `dist/web` even if present.                                                                                                                                                                                            |
| `JOURNEY_KEEP`                | `1` keeps the run directory (logs, results) on exit and prints its path.                                                                                                                                                            |
| `JOURNEY_RESULTS_FILE`        | Copy the `JOURNEY_RESULT` lines to this file.                                                                                                                                                                                       |
| `JOURNEY_PYTHON`              | Python interpreter with the dependencies listed above.                                                                                                                                                                              |
| `JOURNEY_S3_ENDPOINT_URL`     | Existing S3 endpoint instead of starting MinIO. The web e2e server proxies `/parity19-assets` to `localhost:<endpoint port>`, so the endpoint must be reachable over plain HTTP on loopback.                                        |
| `JOURNEY_S3_BUCKET`           | Upload bucket name (default `parity19-assets`).                                                                                                                                                                                     |
| `JOURNEY_PLAYWRIGHT_BROWSERS` | Playwright browser cache directory.                                                                                                                                                                                                 |
| `CONTRACT_PG_ADMIN_URL`       | Existing Postgres server; the runner creates and drops its own scratch database.                                                                                                                                                    |
| `CONTRACT_PG_BINDIR`          | Directory holding `initdb`/`pg_ctl`.                                                                                                                                                                                                |

`JOURNEY_EXTRA_JOURNEY_CMD` receives the run's endpoints and secrets in its
environment: `JOURNEY_API_URL`, `JOURNEY_WEB_URL`, `JOURNEY_DATABASE_URL`,
`JOURNEY_SEED_FILE`, `JOURNEY_API_TOKEN`, `JOURNEY_TARGET_REPO`,
`JOURNEY_SUITE_REPO` and `JOURNEY_RUN_DIR`. Do not print or log values from
those variables in journey output.

## Coverage

The suite covers, per surface:

| Flow                                            | Web (`apps/web_new/e2e/journey`) | CLI (`rust-api/scripts/journey/cli_journey.py`) | Extra client (MCP client)                             |
| ----------------------------------------------- | -------------------------------- | ----------------------------------------------- | ----------------------------------------------------- |
| Create, edit, comment, relate, delete work item | yes                              | create/edit/comment/relate/move yes; delete no  | create/edit/comment/relate/move yes; delete no        |
| Change state, assign                            | yes (edit/state)                 | yes                                             | state via update yes; assign no                       |
| Attach file                                     | yes                              | no                                              | no                                                    |
| Project, cycle, module, page basics             | yes                              | project list/page basics yes; cycles/modules no | project/states discovery yes; cycles/modules/pages no |
| Workpad                                         | no                               | no                                              | yes                                                   |
| Workspace/project/states discovery              | n/a                              | yes                                             | yes                                                   |

Web journeys (9):

- issues: create and edit a work item; comment on a work item; relate two work
  items; attach and delete a work item attachment; delete a work item.
- planning: create a project; create a cycle; create a module; create, edit,
  archive and delete a page.

CLI journeys (8): project list and members; workflow states and labels;
create work item; edit work item, change state, reassign; comment add, list
and update; relate and unrelate work items; move work item to another
project; page create, update, list and archive.

An MCP client is run through `JOURNEY_EXTRA_JOURNEY_CMD` and reports its
journeys under an `mcp` surface, e.g.:

```bash
JOURNEY_EXTRA_JOURNEY_CMD="python3 /path/to/mcp_journey.py" \
JOURNEY_EXTRA_FLAGS="MY_SERVER_FLAG=1" \
  rust-api/scripts/journey-run.sh
```

A client that needs a migrator other than `pidash-api migrate up` can use
the same run through `JOURNEY_MIGRATE_CMD` (for example a sequence that
migrates an existing schema before starting its own API binary).

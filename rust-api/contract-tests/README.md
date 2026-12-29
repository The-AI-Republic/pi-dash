# Contract tests: Django behavior oracle for the Rust port

> **Django runs are paused.** The Django backend is officially deprecated.
> Run these suites against the Rust server only. Do not run new or changed
> cases against Django, and do not require it in acceptance criteria. The
> Django (oracle) setup below is kept for reference.

## Run with contract-run.sh (Rust, local)

`rust-api/scripts/contract-run.sh <suite> [<suite> ...]` runs one or more
suites listed in `HTTP_SUITES.txt` against a disposable local stack with
`PIDASH_CONTRACT_BACKEND=rust` and every `PIDASH_RUST_*` routing flag on.
Run it from any checkout; it resolves the repo from its own path.

```sh
rust-api/scripts/contract-run.sh web_edge
rust-api/scripts/contract-run.sh body_limit foundation runner_dedicated
# keep scratch files in a chosen directory (still removed when the run ends)
TMPDIR="$PWD/.tmp" rust-api/scripts/contract-run.sh prompting
# reuse a dev Postgres server that grants you create/drop database rights;
# the script creates and drops only its own pidash_ct_* databases
CONTRACT_PG_ADMIN_URL="postgresql://postgres@127.0.0.1:5432/postgres" \
  rust-api/scripts/contract-run.sh v1_schedulers
```

Requirements:

- Rust toolchain and `cargo` (the script builds `target/debug/pidash-api`
  with `cargo build --bin pidash-api` if the binary is missing, or use
  `CONTRACT_API_BIN`).
- Python 3.12 with both `apps/api` and
  `rust-api/contract-tests/requirements.txt` dependencies. The script
  checks `python3`, `python3.12`, `contract-tests/.venv/bin/python` and
  `.venv/bin/python` in order, or use `CONTRACT_PYTHON`.
- `initdb`/`pg_ctl` for a private Postgres cluster (found via
  `CONTRACT_PG_BINDIR`, `pg_config --bindir`, `PATH`, or the newest
  `/usr/lib/postgresql/*/bin`), unless `CONTRACT_PG_ADMIN_URL` points at
  an existing server.
- `redis-server` 7.2+ on `PATH` for the run's private Redis. When the local
  server is older (Ubuntu 24.04's apt package is 7.0) or missing, the
  script starts its own `redis:7` container instead (Docker required;
  override the image with `CONTRACT_REDIS_IMAGE`). Redis 7.2+ matches the
  full matrix's `redis:7` service image; older servers do not create an
  `XAUTOCLAIM` consumer on an empty PEL, which the `runner` suite pins.
- Docker for `auth_oauth` (the script starts its own unique MinIO
  container and removes it; override with `CONTRACT_S3_IMAGE`), unless
  `CONTRACT_S3_ENDPOINT_URL` names an existing S3 endpoint.
- `flock` to serialize the `assistant` suite around its hardcoded
  provider-proxy port 18097.

What a run does:

- Creates a private temp directory, cache/pycache namespaces, Postgres
  cluster (or own databases on the configured server), Redis server (or
  its own `redis:7` container when the local `redis-server` is older than
  7.2 or missing),
  and free ephemeral ports for every stub, Django upstream, `pidash-api
serve` and `pidash-api worker`. Database names and the MinIO container
  name include the run's PID and a random token, and the temp directory
  uses a `mktemp` random suffix. Nothing is shared with another run,
  including another checkout running the same suite at the same time.
- Prints the (password-redacted) `DATABASE_URL` target before the first
  migrate, migrates a template database once with `pidash-api migrate up`,
  and clones a fresh scratch database for each suite so suite teardown
  cannot disturb the next suite. The private Redis is flushed before each
  suite for the same reason.
- Boots Django only as the Rust edge's upstream (`runserver`, or `uvicorn
pi_dash.asgi:application` for `ASGI_SUITES.txt`) because the Rust edge
  still proxies some routes. Django is never the oracle here. Boots
  `pidash-api serve` with the CI env contract, and `pidash-api worker
--concurrency 1` for `WORKER_SUITES.txt`, waiting for its startup
  marker. Suites in `PRODUCTION_SUITES.txt` use the production settings
  profile. All child processes get a clean `env -i` environment; the
  script sets `TZ=UTC`/`PGTZ=UTC` to match CI.
- `auth_oauth` gets the run's own MinIO container (or
  `CONTRACT_S3_ENDPOINT_URL`); other suites do not start Docker.
- The `assistant` suite holds an advisory `flock` on the existing `/tmp`
  directory inode (no lock file is created) so two runs cannot bind port
  18097 at once. All other ports are per-run and fully parallel.
- Prints a `=== suite: <name> ===` header, the pytest summary line, and
  `RUST_SUMMARY=<line>` / `RUST_EXIT=<code>` per suite. Exits non-zero if
  any suite fails. Suites are run with their `TASK_ORACLE_IGNORES.txt`
  ignores, just like CI.
- On normal exit, failure, SIGINT, SIGTERM or SIGHUP, stops only the
  processes it started (tracked PIDs), drops only the databases it
  created, removes its own MinIO and Redis containers (if started),
  stops its private Redis process and Postgres, and deletes its own
  temp directory. It never kills
  processes, drops databases or removes containers it did not start.

## Affected contract suites on pull requests

`.github/workflows/rust-api-contract-affected.yml` runs only the contract
suites a pull request needs, using `rust-api/scripts/contract-run.sh`. It
never runs the full matrix; the full matrix is the scheduled/manual
`rust-api-contract-rust.yml` workflow.

- **Required on `new_bk_dev`.** For a PR into `new_bk_dev` that changes
  anything under `rust-api/`, the suites selection is part of the
  `new_bk_dev required` gate (the gate calls the workflow and lists
  `contract-affected` in the `required` job's `needs`).
- **Name suites in the PR body.** Every PR that changes `rust-api/` must
  name at least one suite from `HTTP_SUITES.txt` in its body, on a
  `Contract suites:` line:

  ```md
  Contract suites: web_edge body_limit foundation
  ```

  Comma- or space-separated names, optionally in backticks, are accepted.
  A `rust-api/` PR that names no suite fails the selector. The body can
  only add suites; suites selected from changed files are always kept.

- **Changed-file selection.** Path-to-suite mapping lives in one file:
  `rust-api/contract-tests/AFFECTED_SUITES.json`. Each changed file under
  `rust-api/` is matched against its glob patterns; the most specific
  (longest) matching pattern wins, equally specific matches are unioned,
  and the result is unioned with the PR body suites. An entry whose suite
  list is `["*"]` selects every suite in `HTTP_SUITES.txt`; shared paths
  that every suite loads (the harness, shared config, crate sources,
  fixtures, the runner script) use it, so a change there selects all
  affected suites, including ones added later. An explicit `[]`
  entry records that a path needs no HTTP contract suite (for example
  docs or this mapping itself). A changed file under `rust-api/` with no
  matching entry fails and asks for an entry in that file — it never
  passes silently. Keep the mapping in that one file.
- **PR label `contract`.** Adding the `contract` label to a PR into
  `new_bk_dev` runs the suites named in its body even when the PR changes
  nothing under `rust-api/` (useful for workflow or tooling changes).
- **Manual dispatch.** Run the workflow by hand with a space- or
  comma-separated `suites` input to run those suites against the selected
  ref. Optional `pr` (PR number, checks out `refs/pull/<pr>/merge`) and
  `ref` inputs choose the build to test.

The selector is `rust-api/scripts/contract_affected.py` (stdlib only). It
validates names against `HTTP_SUITES.txt`, validates the mapping file, and
writes `run`, `suites`, `suites_json`, and `shards_json` to
`GITHUB_OUTPUT`. The workflow runs the selected suites in six parallel
shards (each shard invokes `contract-run.sh` with its slice), so a change
to a shared path that selects all suites still finishes within the job
timeout; the shards together run exactly the selected suites. A PR that
changes nothing under `rust-api/` and has no `contract` label selects
nothing and passes the required gate immediately.

Each `<domain>/` suite pins the live Django backend's behavior —
same URL paths, same bytes — so the Rust server can be checked against
the same suite through the proxy. Never import Django or use its test
client here; the suite speaks HTTP (httpx) to a live server and seeds
data straight into Postgres.

Shared helpers live in `_harness/` (extend it, never fork per-domain
copies). Python `pytest` + `httpx` suites, one directory per domain
(`rust-api/contract-tests/<domain>/`), with shared helpers in `_harness/`
(created on first use; extend it, never fork it).
copies). Layout:

- `_harness/` shared helpers (created once, extended per domain, never forked)
- `<domain>/` one pytest package per ported domain (e.g. `space/`)

The same suite runs against Django today and against the Rust server
through the proxy tomorrow. Nothing here may import Django or touch its
test client: HTTP goes through httpx, seeding goes straight into
Postgres via `psycopg`, and authenticated sessions come from the real
sign-in endpoint (black box).

## Oracle Python version

Run the Django oracle on CPython **3.12.10** — the same interpreter as
the production image (`apps/api/Dockerfile.api`). `html.parser`
differs across 3.12 patch versions (PIDASHCONV-1693): distro 3.12.3
builds and later 3.12.x carry the HTML5 rewrite, while 3.12.10 has the
classic parser, and recorded fixtures pin the 3.12.10 behavior. CI
pins `python-version: "3.12.10"` on every `rust-api-*` workflow; match
it locally (e.g. a 3.12.10 venv or container) before recording or
re-recording fixtures.

## Layout

- `_harness/` — shared helpers. Extend, never fork: `env.py` (env
  plumbing), `seed.py` (row factories + cleanup), `djangocrypto.py`
  (stdlib-only session/machine-token forging), `client.py`, `db.py`,
  `broker.py` (Celery protocol-v2 publish), `sinks.py` (recording
  HTTP stub), plus `config.py` (BASE_URL/DATABASE_URL env config),
  `auth.py` (HTTP session login, plus forged DB sessions first added for
  PIDASHCONV-84), `factory.py`
  (user/workspace/notification factories) first added for
  PIDASHCONV-92.
- `web_edge/` — PIDASHCONV-14: web edge (`/`, `/robots.txt`).
- `v1_cli_auth/` — PIDASHCONV-80: api-v1 CLI auth + runner v1.
- `runner/` — PIDASHCONV-97: daemon-facing runner API
  (`/api/v1/runner/`: health, metrics, enroll/create/refresh/revoke,
  desktop-enroll gate, projects, runner + machine sessions incl.
  long-poll, command results, all `runs/*` and `chat/*` transitions,
  machine-token redeem). Same env contract, plus the server under test
  must run with a deterministic `SECRET_KEY` (the seed recomputes
  enrollment/machine-token hashes; see `_harness/tokens.py`), `WEB_URL`
  set (sign-in refuses without it), and Redis up (session open/poll,
  stream-upgrade tickets, machine-token redeem, DRF anon throttle), e.g.
  `SECRET_KEY=contract-test-secret WEB_URL=http://localhost:3000 python
apps/api/manage.py runserver 8000` after `manage.py migrate`. The anon
  throttle (30/min per IP) is shared across runs: re-running the suite
  within a minute of a previous run can 429 the AllowAny endpoints —
  either wait out the window or clear this run's key in Redis.
- `app_views_search/` — PIDASHCONV-87: app-tier views (project/global
  CRUD, view issues, favorites) + search (global, issue, entity) with
  FTS EXPLAIN parity on `issues_fts_idx`. Same env contract; any free
  port works (this suite was validated on 8124).
- `app_modules/` — PIDASHCONV-86 (D-28): app-tier modules CRUD,
  module-issue links, module links, favorites, user properties,
  archive/unarchive + archived list/detail. Same env contract; any
  free port works (this suite was validated on 8126; the dev server
  needs a Celery broker — `AMQP_URL=redis://127.0.0.1:6379/<db>` —
  because module writes publish activity tasks).
- `integrations/` — PIDASHCONV-19 (D-05 task oracle): black-box
  Celery-task oracle for the integrations library + git sync domain
  (file layout below).
- `app_notifications/` — PIDASHCONV-92 (D-34): app-tier notification
  list/detail/partial-update/destroy, read/unread, archive/unarchive,
  unread counts, mark-all-read, preferences get/patch. Same env
  contract, except no `CONTRACT_SECRET_KEY`/`CONTRACT_WEB_URL`: app
  endpoints use Django session auth (`session-id` cookie), so the
  harness logs in through the public flow — `GET /auth/get-csrf-token/`
  then `POST /auth/sign-in/` with a seeded `pbkdf2_sha256` password
  hash — and sends the session cookie as an explicit `Cookie` header.
  Seeded users get `user_timezone = "UTC"`; every run seeds under a
  unique tag (`ctn<hex8>`) and deletes its rows at teardown.
- `assistant/` — PIDASHCONV-20: assistant + SSE (threads, messages, SSE
  events, cancel, generate-title, BYOK/STT config + test, transcribe,
  agent profile/token, MCP servers). Same env contract; this suite was
  validated with a fernet BYOK key, a Redis-backed Celery broker, and
  the SSRF guard on (see "Backend under test (assistant domain)"
  below).
- `app_pages/` — PIDASHCONV-88 (D-30): app-tier pages (summary,
  list/create, retrieve/partial-update/destroy, favorite create/destroy,
  archive/unarchive, lock/unlock, access, description retrieve/patch,
  versions list/detail, duplicate). Same env contract, except no
  `CONTRACT_SECRET_KEY`/`CONTRACT_WEB_URL`: app endpoints use Django
  session auth (`session-id` cookie) via the public sign-in flow.
  Server knobs: `WEB_URL`/`APP_BASE_URL` must point at the server under
  test (sign-in redirects there); `CELERY_TASK_ALWAYS_EAGER=True` when
  no broker/worker is available (page writes enqueue `page_transaction`,
  which is DB-only, so eager is faithful); the harness rides out the
  stock `anon` 30/min throttle with a bounded Retry-After-honoring
  retry, so a full run goes green against stock settings.
- `app_issues/` — PIDASHCONV-84 (D-26): app-tier issues (list, detail,
  sub-issues, relations, activity, drafts, archive; 45 paths in
  `pi_dash/app/urls/issue.py`). Same env contract as the other DB-backed
  suites, except session auth uses forged DB rows (`_harness.auth`
  stdlib-only HMACs keyed by `SECRET_KEY`, which must equal the server's
  pinned test secret) instead of the public login flow.
- `app_assets/` — PIDASHCONV-89 (D-31): app-tier assets (v1 workspace and
  user file-assets plus v2 S3/MinIO presigned flows, static, restore,
  check, project assets, bulk, duplicate, downloads; 18 routes in
  `pi_dash/app/urls/asset.py`). Same env contract as the other DB-backed
  suites, except session auth uses forged DB rows (`_harness.sessions`
  stdlib-only HMACs keyed by `SECRET_KEY`, which must equal the server's
  pinned test secret) instead of the public login flow.
- `v1_work_items/` — PIDASHCONV-76: api-v1 work items (issue CRUD, move,
  links, comments, activity, attachments, search, relations, workpad,
  PR/review links, labels, pages). Same env contract as the other
  DB-backed suites, except auth is `X-Api-Key` (an `api_tokens` row seeded
  per user) and no `CONTRACT_SECRET_KEY`/`CONTRACT_WEB_URL` is needed.
- `app_intake/` — PIDASHCONV-90 (D-32): app-tier intake (intakes,
  intake-issues, the `inboxes`/`inbox-issues` aliases, intake-work-item
  description-versions; 10 paths in `pi_dash/app/urls/intake.py`). Same
  env contract as the other DB-backed suites; session auth goes through
  the public sign-in flow (`login_session`), like `app_pages/`. Pins two
  upstream bugs for the port: POST intakes/inboxes always 500
  (`@allow_permission` on `perform_create`), and creates require explicit
  `deleted_at`.
- `v1_openapi/` — PIDASHCONV-81 (D-23): api-v1 OpenAPI schema oracle —
  the three served drf-spectacular routes (`/api/schema/`,
  `/api/schema/swagger-ui/`, `/api/schema/redoc/`): document shape, hook
  invariants, exact route coverage via `routes_golden.json` (121 paths /
  189 ops), method denials, tenant-invariance, and the anonymous
  throttle. Same env contract (`BASE_URL` + `DATABASE_URL`; the latter
  only seeds the two tenant worlds in the isolation tests), except the
  schema routes only exist with spectacular enabled (`ENABLE_DRF_SPECTACULAR=1`
  in the migrate/runserver environment) and no worker is needed (the
  domain serves static introspection, publishes no jobs). Own database
  `pidash_contract_81`, port `8481`; see "Run: v1_openapi" below. The
  schema views take session auth only, so every request counts toward the
  global `AnonRateThrottle` (30/minute per IP, Redis-backed and therefore
  shared by every suite on the machine); the suite fetches the 1.4 MB
  document through session fixtures and waits out stale `429`s
  (`client.get_patient`, at most ~75 s).
- `space/` — PIDASHCONV-16: space public API (`api/public/`, 25 paths:
  project, issue, intake incl. inbox alias, asset incl. S3 presigned
  flows). Same env contract (`BASE_URL` + `DATABASE_URL`); session auth
  goes through the public sign-in flow (`login_session` in
  `_harness/auth.py`, cookie name from `SESSION_COOKIE_NAME`, default
  `session-id`, legacy `sessionid` fallback; the login POST never follows
  the redirect so an unreachable `APP_BASE_URL` can't break it). Server
  knobs: `CORS_ALLOWED_ORIGINS` must include an `http:` origin for the
  host under test (else `Secure` cookies + CSRF 403 over `http`),
  `APP_BASE_URL`/`WEB_URL` must point at the server under test, dummy
  `AWS_*` creds suffice for offline presigning but `AWS_S3_BUCKET_NAME`
  - `AWS_REGION` must also be set, one Redis db index per parallel run
    (anon throttle 30/min — pace full runs). Tripwire: `BaseViewSet`
    `permission_classes` is redundant with the global DRF
    `DEFAULT_PERMISSION_CLASSES`, so the demo removes BOTH layers — then
    `test_list_requires_auth`, `test_create_requires_auth`,
    `test_issue_reaction_list_requires_auth` flip 401/403 → 200 (revert
    afterwards). Pins two Django bugs for the port: project-boards 500 and
    always-empty reaction/vote lists.

## Run: web_edge

```sh
python3 -m venv .venv
source .venv/bin/activate
pip install -r requirements.txt

# Terminal 1: live Django server (from the repo root checkout)
cd apps/api
DATABASE_URL="postgresql://postgres@/pidash_contract?host=/tmp&port=5434" \
  WEB_URL=http://localhost APP_BASE_URL=http://localhost \
  EMAIL_HOST=localhost API_KEY_RATE_LIMIT="100000/minute" \
  SECRET_KEY=<a fixed test-only secret> \
  AMQP_URL=memory:// \
  DJANGO_SETTINGS_MODULE=pi_dash.settings.test \
  python manage.py runserver 127.0.0.1:8000

# Terminal 2: the suite (from this directory)
BASE_URL=http://127.0.0.1:8000 DATABASE_URL="postgresql://..." pytest web_edge
```

`BASE_URL` is required. `DATABASE_URL` is required only by domains that
seed data straight into Postgres (web_edge needs no DB).

## Run against Django (DB-backed domains)

```sh
cd rust-api/contract-tests
python3.12 -m venv .venv && .venv/bin/pip install -r requirements.txt

# Fresh database, migrated by Django itself:
psql postgres -c "CREATE DATABASE pidash_contract_80;"
cd ../../apps/api
SECRET_KEY=<fixed> DATABASE_URL="postgresql://<user>@/pidash_contract_80?host=/tmp" \
  WEB_URL=http://127.0.0.1:8123 APP_BASE_URL=http://127.0.0.1:8123 \
  REDIS_URL=redis://127.0.0.1:6379/1 \
  python manage.py migrate --no-input
SECRET_KEY=<same> DATABASE_URL=... WEB_URL=... APP_BASE_URL=... REDIS_URL=... \
  python manage.py runserver 127.0.0.1:8123

# The suite:
cd ../../rust-api/contract-tests
BASE_URL=http://127.0.0.1:8123 \
DATABASE_URL="postgresql://<user>@/pidash_contract_80?host=/tmp" \
CONTRACT_SECRET_KEY=<same SECRET_KEY> \
CONTRACT_WEB_URL=http://127.0.0.1:8123 \
.venv/bin/pytest v1_cli_auth -q
```

## Run against Rust (DB-backed domains)

NEWPIDASH-380: the Rust migrator owns the schema. `pidash-api serve`
and `pidash-api worker` gate startup on the read-only `migrate check`
and never run DDL, so after `manage.py migrate` above, run the release
migrator once on the same database before starting the Rust service:

```sh
cd ../../rust-api
export MIGRATOR_DATABASE_URL="postgresql://<user>@/pidash_contract_80?host=/tmp"
./target/debug/pidash-api migrate up
```

`MIGRATOR_DATABASE_URL` is the owner URL (DDL credentials); it must
target the same database as `DATABASE_URL`. On a Django-migrated
database `up` imports the baseline from `django_migrations` without
rerunning it, then applies the Rust-only migrations — the same step
every `rust-api-*` contract workflow runs between its build and start
steps.

Env contract:

| var                       | meaning                                                                                                                                                                                                                       |
| ------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `BASE_URL`                | server under test (default `http://127.0.0.1:8000`)                                                                                                                                                                           |
| `DATABASE_URL`            | psycopg conninfo for seeding (required)                                                                                                                                                                                       |
| `CONTRACT_SECRET_KEY`     | must equal the server's `SECRET_KEY`; only used to forge session cookies / machine-token hashes when seeding (required)                                                                                                       |
| `CONTRACT_WEB_URL`        | must equal the server's `WEB_URL`; expected `verification_uri` base (required)                                                                                                                                                |
| `PIDASH_CONTRACT_BACKEND` | which backend `BASE_URL` serves: `django` (default when unset) or `rust`; read by `_harness.diffs` (see "Deliberate differences" below). The Rust-matrix CI sets it explicitly per half; Django-only runs rely on the default |

## Run: app_issues (PIDASHCONV-84)

Same shape as above, except session auth uses forged DB rows instead of
the public login flow, so `SECRET_KEY` (not `CONTRACT_SECRET_KEY`) must
equal the server's pinned test secret:

```sh
cd rust-api/contract-tests
BASE_URL=http://127.0.0.1:8123 \
DATABASE_URL="postgresql://<user>@/pidash_contract_84?host=/tmp" \
SECRET_KEY=<same SECRET_KEY as the server> \
.venv/bin/pytest app_issues -q
```

`SECRET_KEY` must be pinned to a fixed test-only value before the server
starts: `_harness.auth` forges DB-backed session rows with HMACs keyed by
it (stdlib only, no Django import), so rotating server keys would
invalidate seeded sessions. `AMQP_URL=memory://` lets the export
endpoints enqueue their Celery tasks without a broker; no worker
consumes them.

## Run: app_assets (PIDASHCONV-89)

Same shape as above, except session auth uses forged DB rows instead of
the public login flow, so `SECRET_KEY` (not `CONTRACT_SECRET_KEY`) must
equal the server's pinned test secret:

```sh
cd rust-api/contract-tests
BASE_URL=http://127.0.0.1:8123 \
DATABASE_URL="postgresql://<user>@/pidash_contract_89?host=/tmp" \
SECRET_KEY=<same SECRET_KEY as the server> \
.venv/bin/pytest app_assets -q
```

## Throttle budget

The suite stays under Django's default brakes so a clean checkout passes
in one go: ~15 `device/start` calls (20/minute/IP), ~11 anonymous token
polls (30/minute/IP), a handful of requests per API key (120/minute/key).
Do not add start/token-poll calls casually; share fixtures instead.
Re-running within the same minute can 429 — wait for the window to slide.

## Run: integrations (D-05 task oracle, PIDASHCONV-19)

Black-box Celery-task oracle for the integrations library + git sync domain.
Nothing here imports Django. Tests publish jobs in Celery wire format to the
broker named by `CELERY_BROKER_URL`, let the live Django worker execute them,
and diff Postgres via `DATABASE_URL`.

```sh
cd rust-api/contract-tests
BASE_URL=http://api:8000 \
DATABASE_URL=postgresql://pidash:<pw>@db:5432/pidash \
CELERY_BROKER_URL=amqp://pidash:<pw>@mq:5672/pidash \
  pytest integrations -q
```

In this repo's docker dev stack the suite runs from a container on the
stack network so `db`/`mq`/`api` resolve; from the host use the published
ports. The checkout is mounted read-only at `/repo` for the static pins in
`test_beat.py`:

```sh
docker run --rm --network <stack>_default \
  -v $PWD/rust-api/contract-tests:/suite:ro -v $PWD:/repo:ro \
  -e DATABASE_URL=postgresql://pidash:<pw>@db:5432/pidash \
  -e CELERY_BROKER_URL=amqp://pidash:<pw>@mq:5672/pidash \
  -e BASE_URL=http://api:8000 \
  python:3.12-slim bash -c "pip install -q 'pika>=1.3' 'psycopg[binary]>=3.1' 'pytest>=8' \
    && cd /suite && python -m pytest integrations -q -p no:cacheprovider"
```

## Layout

- `_harness/` — shared helpers (first use; extend, never fork): `broker.py`
  (protocol-v2 publish, passive depth, drain-wait), `db.py` (raw SQL,
  `wait_for` polling), `sinks.py` (recording HTTP stub).
- `integrations/conftest.py` — env, read-only anchor rows, per-test `Scope`
  teardown that deletes every seeded row.
- `integrations/seed.py` — raw-SQL seed builders.
- `integrations/test_fanout.py` — beat fan-out tasks (payload/ack parity,
  disabled/empty no-ops, 4xx error-record + degrade).
- `integrations/test_single.py` — unknown-id no-ops (both providers),
  completion-comment idempotency + auth-failure error record, setup-ordering
  pin (unsupported provider fails silently), redelivery guards.
- `integrations/test_beat.py` — static pins read from the `/repo` checkout:
  beat entry identity, retry schedule, signal-hook wiring.

## Known oracle limits (pinned in stage 1)

- Provider HTTP has no black-box stub seam: the GitHub adapter hardcodes
  `api.github.com`; GitLab requires https + an allowlisted host. Happy-path
  sync diffs (mirror rows created from listings) cannot run hermetically, so
  the suite pins the deterministic surface: fan-out set, no-op cases, 4xx
  error recording (no retry), completion-comment idempotency, beat entry
  identity, redelivery guards.
- Live retry needs a real transient (e.g. provider 5xx → generic-except →
  `self.retry` with countdown 60 \* 2^retries, max_retries=3), which has no
  hermetic trigger from outside; the schedule is pinned statically in
  `test_beat.py`. Probing the unknown-provider path instead revealed a real
  ordering behavior the suite now pins: adapter lookup runs before the
  guarded `try`, so an unsupported provider fails with no record and no
  retry — in-try faults record + retry. The Rust port must keep this order.
- The completion-hook signal (`github_signals`) fires only via an
  authenticated HTTP state transition (SessionAuthentication), so firing is
  pinned on the source (dispatch_uids, completed-group transition check,
  already-commented skip, one `.delay()` per mirror type) while the delayed
  tasks themselves are proven executable via the broker in `test_single.py`.
- The domain beat entry (`github-issue-sync-every-4h`, 4h cadence) is not
  wall-clock observable in a test run: parity is pinned on entry identity
  (name → task → crontab) plus the target task being registered/executable.
- The deliberate-permission-removal check from the HTTP coverage floor has no
  library-domain equivalent (no permission classes); recorded as n/a.

`SECRET_KEY` must be pinned to a fixed test-only value before the server
starts: `_harness.auth` forges DB-backed session rows with HMACs keyed by
it (stdlib only, no Django import), so rotating server keys would
invalidate seeded sessions. `AMQP_URL=memory://` lets the export
endpoints enqueue their Celery tasks without a broker; no worker
consumes them.
Domains that mint auth sessions also require `SECRET_KEY` (`CONTRACT_SECRET_KEY`
on suites using the newer `_harness.env` contract — same value, same meaning):

````sh
cd rust-api/contract-tests
pip install -r requirements.txt
BASE_URL=http://127.0.0.1:8000 \
DATABASE_URL=postgresql://postgres:postgres@localhost:5432/pidash \
SECRET_KEY=<the backend's Django SECRET_KEY> \
  pytest app_scheduler

DB-seeding domains need the backend's Django `SECRET_KEY` as well:

```sh
cd rust-api/contract-tests
BASE_URL=http://127.0.0.1:8000 \
DATABASE_URL=postgresql://postgres:postgres@localhost:5432/pidash \
SECRET_KEY=<the backend's Django SECRET_KEY> \
  pytest <domain>
````

The suite runs against a **live** backend and seeds rows straight into
Postgres over `DATABASE_URL`. It never imports Django and never uses its
test client. The same suite runs against the Rust server through the proxy.

`SECRET_KEY` must match the backend under test: suites mint `session-id`
cookies with the backend's session-signing format instead of calling login
endpoints, so auth behaves identically on both backends.

Worker-path suites (`loop`) need two more variables plus a live worker:

- `RABBITMQ_URL` — AMQP URL of the backend's broker, e.g.
  `amqp://pidash:secret@127.0.0.1:5672/pidash`. Tests publish Celery tasks
  in wire format with a throwaway client and observe the effects over HTTP
  and `DATABASE_URL`.
- `RABBITMQ_MGMT_URL` — base URL of the broker's management API, e.g.
  `http://127.0.0.1:15672`. Tests assert queued-task wire format
  (task name, args) with peek-and-requeue reads that never consume.
- The worker must consume a **dedicated queue** (the suite publishes to it;
  default `ct17`, override with `WORKER_QUEUE`) and must **not** consume the
  default `celery` queue, so downstream tasks the suite only observes
  (`assistant.run_turn`) pile up instead of executing.
- The backend runs with `LOOP_RECONCILE_EVERY_MINUTES=1` so the scanner's
  reconcile branch runs on every tick instead of once per 15 minutes; the
  throttle timing itself is Django-unit covered.

```sh
BASE_URL=... DATABASE_URL=... SECRET_KEY=... \
RABBITMQ_URL=amqp://pidash:secret@127.0.0.1:5672/pidash \
RABBITMQ_MGMT_URL=http://127.0.0.1:15672 \
WORKER_QUEUE=ct17 \
  pytest loop
```

## Conventions

- One test module per URL group plus `test_permissions.py` (denied cases)
  and `test_tenant_isolation.py`.
- Every endpoint gets a response-shape assertion (exact key sets).
- One denied-permission case per restricted endpoint; the suite must fail
  when a permission class is deliberately removed.
- Tests seed uniquely-named rows (uuid tags) and never truncate tables, so
  reruns against the same database are safe.
- Raw-SQL seeding bypasses model signals (no builtin-scheduler seeding, no
  default-pod creation): each test sees exactly what it inserted.

## Deliberate differences (DIFF cases)

When an "Old bug fix" changes the new system on purpose, the contract case
that pinned the old behaviour pins _both_ behaviours with the per-backend
expectation marker, `_harness.diffs.expect`:

```python
from _harness.diffs import expect

def test_space_unknown_uuid_user(browser, user):
    res = browser.post(space_reset_url(user), data={"new_password": "x"})
    assert res.status_code == expect("DIFF-4", django=500, rust=302)
```

- `diff_id` names the row in `.ai_design/validation/differences.md` this
  divergence is recorded under (anything but `DIFF-<n>` fails the test).
- The `django=` arm pins the old system's real behaviour — run the case
  against live Django to prove it before converting.
- The `rust=` arm pins the fixed behaviour.
- Each arm is a fixed expectation: the case still fails if either backend
  drifts from its pinned value. Never delete the case and never weaken it
  to pass on both.

How the harness knows which backend is under test:
`PIDASH_CONTRACT_BACKEND` — `django` when unset or blank (the default),
`rust` for the Rust server; any other value fails the test. The Rust-matrix
CI (`.github/workflows/rust-api-contract-rust.yml`) exports it explicitly
per half (`django` for the oracle run, `rust` for the Rust run); Django-only
workflows and local Django runs rely on the default. New code branches on
`diffs.current_backend()` / `diffs.is_rust()` instead of reading the
variable ad hoc. Unit tests: `_harness/tests/test_diffs.py` (no backend
needed).

The server under test must be the full stack: Postgres (seeded directly),
Redis + a Celery worker (write endpoints enqueue activity tasks), and S3
credentials sufficient to mint presigned URLs offline (asset GET/POST pin
the redirect/upload-data shapes, never real objects).

Task-oracle suites (e.g. `dispatch/`) additionally need:

```sh
CELERY_BROKER_URL=redis://localhost:6379/0  # or AMQP_URL; redis scheme only
```

pointing at the same broker the worker consumes, and the server must run
with `CLOUD_AGENT_ENABLED=true` (dispatch execution branches and the
queue scanner are kill-switched otherwise).

Page-write suites (`v1_work_items`) additionally need the backend booted with
`LIVE_BASE_URL` pointing at the stub live-document server the tests bind
(`LIVE_DOC_STUB_BASE`, default `http://127.0.0.1:18096`):

```sh
LIVE_BASE_URL=http://127.0.0.1:18096  # on the backend under test (Django or Rust)
```

The stub (`_harness/sinks.py: LiveDocStub`) answers
`POST /live/convert-document/` with a fixed usable document and is up only
inside the create tests that hold it; with the stub down conversion fails,
so the 503 contract tests keep passing unchanged.

## Backend under test (assistant domain)

The assistant suite needs a live backend plus the Postgres it reads/writes.
Against Django (local run):

```sh
# Postgres + Redis running locally; then from apps/api:
DJANGO_SETTINGS_MODULE=pi_dash.settings.local \
DATABASE_URL=<same DATABASE_URL as above> \
REDIS_URL=redis://localhost:6379/5 \
SECRET_KEY=<fixed contract secret, see below> \
ASSISTANT_CRYPTO_BACKEND=fernet \
ASSISTANT_ENCRYPTION_KEY=<fernet key> \
WEB_URL=<same origin as BASE_URL> \
AMQP_URL=redis://localhost:6379/6 \
ASSISTANT_BLOCK_PRIVATE_URLS=True \
python -m uvicorn pi_dash.asgi:application --host 127.0.0.1 --port 8891
```

and for the suite itself:

```sh
export CONTRACT_DJANGO_SECRET_KEY=<same fixed contract secret>
```

The DeepSeek title regression test captures the provider wire body through a
recording HTTP proxy. Start the backend with these variables so both the
Django OpenAI SDK and Rust `reqwest` route the provider call through the
proxy, while the suite's own requests stay direct:

```sh
export HTTP_PROXY=http://127.0.0.1:18097
export http_proxy=$HTTP_PROXY
export NO_PROXY=127.0.0.1,localhost
export no_proxy=$NO_PROXY
```

Notes:

- Use private Redis DB numbers: the default DB is shared with other local
  services, which would merge throttle counters and pubsub traffic.
- `SECRET_KEY` must be fixed (and mirrored in `CONTRACT_DJANGO_SECRET_KEY`)
  because the harness mints session cookies with the backend's exact session
  encoding instead of driving the sign-in form — hundreds of per-test form
  logins would trip the 30/minute anonymous throttle. Sign-in itself is the
  authentication domain's contract, not this suite's.
- `AMQP_URL=redis://…` lets the message POST dispatch its Celery task without
  a worker; the turn stays queued, which is exactly what the suite asserts.
- `ASSISTANT_BLOCK_PRIVATE_URLS=True` is cloud parity; the SSRF cases pin
  the guard, and all other saved URLs are literal public IPs so no DNS is
  needed.
- The title regression test keeps the provider on the public
  `api.deepseek.com` host (the SSRF guard rejects loopback URLs) and starts
  a recording proxy on `127.0.0.1:18097`. `HTTP_PROXY` must be present in the
  backend process environment when the assistant suite runs.
- Every test seeds uniquely-suffixed rows and never tears down: the suite is
  re-runnable. The fixed recording-proxy port means the assistant suite must
  run serially.

## Conventions for new domains

- `BASE_URL` / `DATABASE_URL` from the environment; never hardcode hosts.
- Seed with SQL via `_harness` (`build_world`, `login_client`); never import
  Django or use its test client.
- Every endpoint gets a response-shape assertion, plus one denied-permission
  case and one tenant-isolation case per domain; the suite must fail if a
  permission class is removed.
- Outbound-provider behaviour that needs a live third party stays out; cover
  it with a local stub/proxy when the wire shape is the contract.

## Domain: v1_cycles_modules (D-20 oracle, PIDASHCONV-78)

- `v1_cycles_modules/` — D-20 oracle: api-v1 cycles (8 routes) + modules
  (7 routes). Fixtures live in the domain `conftest.py` (following the
  app_scheduler/ precedent); the root `conftest.py` stays a plain import
  shim for every suite.
- `_harness/api.py` — httpx clients + api-v1 URL builders (added here;
  extend, never fork).
- `_harness/db.py` — also carries the D-20 fixed-UUID seed set:
  `reset()` / fixed-UUID seeds (same module as the baseline helpers, never
  a per-domain fork).
- `_harness/contract_eager_settings.py` — local-boot Django settings shim
  (NOT imported by the suite): test settings plus eager Celery and
  in-memory cache so `runserver` works with no RabbitMQ/Redis. CI uses
  real services instead; HTTP behaviour is identical.

## Run against local Django (eager shim, D-20)

```sh
# 1. Postgres (any instance; must be migrated — see 3.)
export DATABASE_URL=postgres://postgres:postgres@localhost:5433/pidash_contract

# 2. Python env with the API deps
python3.12 -m venv /tmp/pidash-venv
/tmp/pidash-venv/bin/pip install -r ../../apps/api/requirements/test.txt
/tmp/pidash-venv/bin/pip install -r requirements.txt

# 3. Migrate
cd ../../apps/api
DATABASE_URL=$DATABASE_URL DJANGO_SETTINGS_MODULE=pi_dash.settings.test \
  /tmp/pidash-venv/bin/python manage.py migrate

# 4. Serve (from the repo root; the shim lives in _harness/)
cd ../..
PYTHONPATH=apps/api:rust-api/contract-tests/_harness DATABASE_URL=$DATABASE_URL \
  DJANGO_SETTINGS_MODULE=contract_eager_settings \
  /tmp/pidash-venv/bin/python apps/api/manage.py runserver 127.0.0.1:8471 --noreload

# 5. Run the suite (from THIS directory — paths assume that cwd)
cd rust-api/contract-tests
BASE_URL=http://127.0.0.1:8471 DATABASE_URL=$DATABASE_URL \
  /tmp/pidash-venv/bin/python -m pytest v1_cycles_modules
```

## Coverage contract (every domain suite)

1. A shape assertion for every routed drf-spectacular endpoint.
2. One denied-permission case (expects 403).
3. One tenant-isolation case (a valid token from another workspace, 403).
4. The suite must fail when a permission class is deliberately removed —
   demonstrated per domain by a one-line local patch (reverted, never
   committed); see the domain PR for the transcript.

## Ported upstream bugs (D-20, reproduced byte-for-byte)

- `GET .../cycles/?cycle_view=current` returns a bare JSON list, every
  other view returns the paginated envelope.
- `POST .../cycles/<draft>/archive/` (null `end_date`) → 500
  `{"error": "Something went wrong please try again later"}`.
- `PATCH` on a completed cycle with `{"sort_order": N}` → 200 but the
  value is silently dropped (serializer has no `sort_order` field).
- Deletes are soft (`deleted_at` set, row retained).

## Run: v1_openapi (PIDASHCONV-81)

Same shape as "Run against Django (DB-backed domains)" above, except the
schema routes only exist with spectacular enabled and no worker is needed:

```sh
export DATABASE_URL=postgresql://<user>@localhost:5432/pidash_contract_81
export REDIS_URL=redis://localhost:6379/8 AMQP_URL=redis://localhost:6379/8
export WEB_URL=http://127.0.0.1:8481 APP_BASE_URL=http://127.0.0.1:8481
export EMAIL_HOST=localhost API_KEY_RATE_LIMIT=100000/minute
export ENABLE_DRF_SPECTACULAR=1
export DJANGO_SETTINGS_MODULE=pi_dash.settings.test PYTHONPATH=apps/api
python apps/api/manage.py migrate --no-input
python apps/api/manage.py runserver 127.0.0.1:8481 --noreload

cd rust-api/contract-tests
BASE_URL=http://127.0.0.1:8481 DATABASE_URL=$DATABASE_URL \
  .venv/bin/pytest v1_openapi -q
```

Expected: all green (38 passed here, twice). First run on a cold throttle
cache takes ~25 s; a re-run within a minute waits out the shared 30/min
anonymous window (up to ~75 s) and still passes.

---

# Union note (PIDASHCONV-21 worker-plane oracle + PIDASHCONV-83 D-25 HTTP oracle).

# The sections below were written on a sibling branch against the same

# scaffolding and are kept verbatim so the second merger holds the union.

# Worker-plane contract tests (PIDASHCONV-21)

Task-only oracle for D-07 (mail + notifications), D-08 (webhooks + activity +
logging), D-09 (cleanup, versions, exports, deletion), D-10 (agent ticker +
scheduler + loop workers). The domain gates of PIDASHCONV-44…47 accept this
suite.

Shape per task: publish the job in Celery wire format (protocol v2, JSON) to
the broker named by `CELERY_BROKER_URL`, let the live Django worker execute
it, diff Postgres before/after via `DATABASE_URL`, and capture side effects
in sinks (SMTP sink for mail, local HTTP sink for webhooks). Nothing in the
suite imports Django — not even for parsing: task options and the beat
schedule are pinned by AST comparison in `_harness/taskspec.py`.

## Layout

- `_harness/` — shared helpers, created once here and extended, never forked:
  `config.py` (env contract), `celery_wire.py` (v2 publisher + wire-structure
  assertions, memory-mode needs no broker), `db.py` (snapshot/diff/wait,
  metadata-driven `insert_row`), `sinks.py` (SMTP + webhook sinks as
  pytest fixtures), `taskspec.py` (AST parity for decorator options, fan-out
  call sites, beat entries), `broker_probe.py` (worker registration via
  Celery inspect, queue depth/drain, requeue-safe fan-out collection),
  `seed.py` (canonical FK-chain builders).
- `tasks_mail/`, `tasks_webhooks/`, `tasks_cleanup/`, `tasks_ticker/` — one
  suite per stage-5 epic gate (`pytest tasks_mail`, …).

## Running

```sh
cd rust-api/contract-tests
pip install -r requirements.txt
pytest tasks_mail tasks_webhooks tasks_cleanup tasks_ticker
```

Static tests (wire structure, options/beat parity) need only
`PI_DASH_SOURCE_DIR` (defaults to `../../apps/api` — the Django checkout).
Live tests additionally need, all pointing at one dedicated contract stack:

| Variable                                                             | Meaning                                                                                               |
| -------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------- |
| `BASE_URL`                                                           | Django API base (health gate)                                                                         |
| `DATABASE_URL`                                                       | psycopg URL of the contract database                                                                  |
| `CELERY_BROKER_URL`                                                  | broker URL the Django worker consumes                                                                 |
| `EMAIL_HOST` / `EMAIL_PORT` (+ `EMAIL_USE_TLS=0`, `EMAIL_USE_SSL=0`) | Django-side delivery into the SMTP sink (`SMTP_SINK_HOST`/`SMTP_SINK_PORT`, default `127.0.0.1:1025`) |
| `HARD_DELETE_AFTER_DAYS=0`, `UNUPLOADED_ASSET_DELETE_DAYS=0`         | Django-side cleanup eligibility                                                                       |
| `USE_MINIO=1` + `AWS_*`                                              | Django-side object storage for export tests                                                           |
| `CONTRACT_TASK_TIMEOUT`                                              | seconds to wait per worker effect (default 60)                                                        |

Run the suite against a **dedicated** worker and beat: the oracle drains and
requeues broker messages and seeds rows straight into Postgres.

## Coverage floor (task analogue of the HTTP floor)

Every task gets wire-payload + worker-registration + decorator-options
assertions. Behavioural DB/sink coverage per group:

- mail: stack fan-out + `processed_at` diff + SMTP receipt; pure mail tasks
  via the SMTP sink; stack redelivery sends nothing twice.
- webhooks: POST success (headers, HMAC signature, `create` mapping,
  `webhook_logs` row), first-failure `retry_count=0` row, redelivery with
  distinct `X-Open-Dash-Delivery` ids (Rust; Django's space-named headers never reached the wire), `model_activity → webhook_activity →
webhook_send_task` chain, deactivation mail, `process_logs` Postgres
  fallback row; `track_event` and light tasks consumed + acked.
- cleanup: all five deletes behaviourally (page versions keep newest 20),
  unuploaded-asset delete, expired-exporter URL clear, tombstone hard
  delete, countdown ETA through the real worker, redelivery no-op.
- ticker: ticker/scheduler scan fan-out observed via worker `task-received`
  events (broadcast, so no race with the worker's own consumption —
  draining the queue always loses to prefetch; requires the contract
  worker's `-E` flag; counts are beat-tolerant), never executed (firing a
  real tick would dispatch live agent runs), not-due skips, unknown-id
  `fire_tick` dispatches nothing, redelivery fans out once per scan.

Known non-goals, pinned rather than skipped: full `retry_backoff=600`
multi-attempt timing (pinned by options parity; a cycle would take ~1h),
`crawl_work_item_link_title` against the live web, and S3-multipart export
beyond the minio-backed path.

## Deliberate-break check

The suite must fail when the contract is broken. Demonstrated per PR with a
one-line local patch that is reverted before merge, e.g. renaming the
`scan-due-agent-tickers` beat task in `pi_dash/celery.py` must fail
`tasks_ticker/test_ticker_scheduler_tasks.py::test_beat_entry_parity`.

---

# HTTP contract tests (PIDASHCONV-83, D-25 oracle)

Black-box HTTP suites for app-surface domains: pytest + httpx in
`rust-api/contract-tests/app_project/` (`test_project.py`, `test_state.py`,
`test_estimate.py`, `test_permissions.py` — 79 tests pinning all 29 routes
of the `project` (20), `state` (4) and `estimate` (5) URL modules).

```sh
cd rust-api/contract-tests
pip install -r requirements.txt
pytest app_project
```

Live tests need, all pointing at one dedicated contract stack:

| Variable              | Meaning                                        |
| --------------------- | ---------------------------------------------- |
| `BASE_URL`            | Django API base (e.g. `http://localhost:8000`) |
| `DATABASE_URL`        | psycopg URL of the contract database           |
| `SECRET_KEY`          | fixed key the contract Django runs with        |
| `CONTRACT_SECRET_KEY` | same value (read by `_harness/http.py`)        |

Auth: app views accept only session cookies (`BaseSessionAuthentication`,
CSRF disabled). The harness seeds users straight into Postgres and forges
`session-id` cookie rows with stdlib crypto (`_harness/http.py`), mirroring
Django 4.2's session signing over the project's custom `sessions` table —
no Django import anywhere. `CELERY_BROKER_URL` is needed only so the
`.delay()` side-calls inside the views (model/recent-visit activity) can
publish; no worker must consume.

Coverage floor per domain: every endpoint gets a response-shape assertion
(exact key sets), plus denied-permission cases (guest/member gates,
401/403 layering) and tenant-isolation cases (cross-workspace 403, SECRET
vs PUBLIC retrieve) in `test_permissions.py`. The suite must fail when a
permission class is deliberately removed: project create is gated only by
its `allow_permission` decorator, so deleting that line turns
`test_guest_cannot_create_project` from 403 to 201 (demonstrated per PR
with a one-line local patch, reverted).

Known bugs pinned, not fixed (the Rust port must reproduce them):
project-invitations create 500s (`.delay` called on the `bulk_create`
list); favorites list 500s; estimate bulk retrieve of a missing id 404s
via the shared `ObjectDoesNotExist` handler while project retrieve uses
its own 404 body.
(PIDASHCONV-83 contract tests: app project + states + estimates)

---

## Run: orchestration engine (D-12 oracle, PIDASHCONV-75)

Black-box engine-behavior oracle under `orchestration/` (35 tests): the
domain owns no routes — signals, state transitions, workpad, phase machine
(`blockers.py`, `workpad.py`, `service.py`, `scheduling.py`). Stimuli are
the surfaces that drive the engine: issue state PATCHes (with and without
`X-Pi-Dash-Run-Id`), the wait / re-tick endpoints, the workpad and relations
endpoints, and Celery tasks published in wire format. Asserts read the
engine's tables (`issue_agent_ticker`, `agent_run`, `issues`,
`issue_comments`): dispatch on signal, re-entrancy guards, wait/wake
transitions, ticker claim/rollback, redelivery, ETA, beat-schedule firing,
workpad wire rules, blocker open/closed semantics, permission floor.

Wire publishing uses `_harness/broker_redis.py` (kombu over the redis
transport named by `CELERY_BROKER_URL`, with `task_id=` redelivery and
`countdown=`/`eta=` support). `_harness/broker.py` (pika) targets AMQP
stacks and has neither; both modules stay — extend, never fork.

```sh
cd rust-api/contract-tests
export BASE_URL=http://127.0.0.1:8475
export DATABASE_URL=postgresql://irichard@localhost:5432/pidash_contract_75
export CELERY_BROKER_URL=redis://localhost:6379/9
pytest orchestration _harness/tests -q   # 37 passed (35 oracle + 2 sink loopbacks)
```

Boot a Django backend for the run (from the repo root; export form — the
runner scrubs inline `VAR=` prefixes):

```sh
# 1. migrated database
export DATABASE_URL=... REDIS_URL=... AMQP_URL=<same-as-CELERY_BROKER_URL>
export WEB_URL=$BASE_URL APP_BASE_URL=$BASE_URL EMAIL_HOST=localhost
export API_KEY_RATE_LIMIT=100000/minute
export DJANGO_SETTINGS_MODULE=pi_dash.settings.test PYTHONPATH=apps/api
python apps/api/manage.py migrate --no-input
# 2. http server
python apps/api/manage.py runserver 127.0.0.1:8475 --noreload
# 3. worker (separate shell, same env)
python -m celery -A pi_dash.celery worker -l INFO -P solo -c 1 --queues celery
```

Isolation: each run uses its own database, port, and broker DB number —
task redelivery assertions count queue entries, so never share one broker
DB between two live runs.

Deliberate-break check: removing the workpad permission guard turns
`test_anonymous_workpad_denied` and `test_cross_workspace_isolation` red
(demonstrated per PR with a one-line local patch, reverted).

Known oracle limits (pinned, not skipped): full dispatch-True run creation
needs an eligible runner (owned by the D-13+ runner gates);
`done_signal.py` has zero production callers and is excluded.
(PIDASHCONV-75 orchestration engine oracle)

## Domain: dispatch (NEWPIDASH-54 multi-tenant validation)

`dispatch/` is the cloud-agent task oracle (PIDASHCONV-22, D-11): every
test seeds its own world straight into Postgres and publishes jobs
through the live worker's channel (`_harness` auto-detects: Celery wire
when a Django worker answers inspect, else `rust_job_queue` rows for
`pidash-api worker`). The same modules run against Django (oracle) and
the Rust binary unchanged; whichever leg diverges is a parity defect.

NEWPIDASH-54 additions (multi-tenant, one worker, stub providers):

- `test_multi_tenant.py` — tenant isolation + BYOK credentials on the
  OpenAI lane (per-tenant keys, cross-workspace refusal, rotation,
  deletion → `llm_config_missing`). The Anthropic lane pins
  `api.anthropic.com` on both stacks with no base URL, so it is pinned
  by provider-failure parity + cross-tenant non-contamination only.
- `test_concurrency.py` — 20 runs across 10 tenants (per-run
  history/usage/output separation + key isolation), the isolated
  no-stall ordering proof, per-tenant provider-failure isolation with
  retry counts (429/5xx/timeout → 3 attempts, malformed → 1), a
  row-locked write tool blocked past `tool_timeout` that still runs
  to completion, the single-active-run DB constraint per issue, and
  per-tenant scan backpressure / stale-sweep parity.
- `test_budgets.py` — per-run counting: request limit and input-token
  limit trip `iteration_limit` only on the limited tenant (and on the
  limited tenant's next run — counting restarts per run), invalid
  output retries 3 times (`retries=2`) and ends `provider_error`,
  the 3-write budget lets exactly 3 writes succeed.
- `test_safety.py` — prompt-injection boundary (refused exactly as
  Django refuses), toolsets OSS parity (`extra_toolsets=True` is inert
  in OSS), and the SSRF cases. The SSRF cases need a **guard-on**
  worker stack (`ASSISTANT_BLOCK_PRIVATE_URLS=True` on both backends,
  read at worker start) and skip unless `PIDASH_N54_SSRF_GUARD=1` is
  set; the rest of the suite needs the guard off for the 127.0.0.1
  stubs.

Worker concurrency must be raised on both legs (`--concurrency 24` on
Celery prefork and on `pidash-api worker`) or the no-stall ordering
is unobservable by construction; the CI lanes below define it. The
stack also sets `CLOUD_AGENT_MODEL_REQUEST_TIMEOUT_SECONDS=5` /
`CLOUD_AGENT_TOOL_TIMEOUT_SECONDS=5` so the provider-timeout cases
take ~16s per leg.

CI lanes:

- Django half: the worker-plane oracle job in
  `.github/workflows/rust-api-contract-tests.yml` runs `dispatch/`
  (minus `test_create_project_issue_transition.py` — pre-existing
  failure on main, `found:` on NEWPIDASH-1) plus
  `assistant/test_turn_isolation.py`; the three ordering proofs that
  need concurrent claims (the stall test, the per-tenant failure
  isolation, and the hanging tool) are deselected there (the solo
  worker serialises claims) and run on the Rust lane instead.
- Rust half: `.github/workflows/rust-api-contract-tests-dispatch-rust.yml`
  boots `pidash-api worker --concurrency 24` and runs the
  backend-branched dispatch modules plus `test_turn_isolation.py`;
  the SSRF step then boots a second, guard-on worker and runs
  `test_safety.py::test_ssrf_blocks_internal_base_url_per_tenant`
  with `PIDASH_N54_SSRF_GUARD=1`.
  (NEWPIDASH-54)

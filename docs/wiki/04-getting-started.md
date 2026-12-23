# 04 — Getting Started Locally

This is the from-zero contributor onboarding. For the production install paths see the top-level `README.md`.

## Requirements

- **Docker Engine** with Compose v2, running locally
- **Node.js ≥ 22.18 LTS** with corepack (`setup.sh` runs `pnpm install` for the TS workspace)
- **RAM ≥ 12 GB** — 8 GB will OOM during the Docker builds / `pnpm install`
- **Rust toolchain** — only if you run `rust-api/` or `runner/` on the host (`cargo run`); the Compose files build the Rust image themselves
- No Python: the active system is the Rust API (`rust-api/`), `web_new` and `live`. Postgres 15+, Valkey 7+ and MinIO come from the Compose files.

## First-time bootstrap

```bash
git clone https://github.com/The-AI-Republic/pi-dash.git
cd pi-dash
chmod +x setup.sh
./setup.sh
```

`setup.sh` does four things, and is safe to re-run:

1. **Creates the env files** — `.env` (infra: Postgres, Valkey, MinIO, proxy ports), `rust-api/.env` (the Rust API, worker, migrator and `live`) and `apps/live/.env` (host `pnpm dev` for live). It copies each `.env.example` only when the `.env` is missing; existing files are never overwritten.
2. **Generates stable secrets** — `SECRET_KEY`, `LIVE_SERVER_SECRET_KEY` and the Fernet `ASSISTANT_ENCRYPTION_KEY` in `rust-api/.env` (and the same live key in `apps/live/.env`). A re-run keeps them.
3. **Migrates the database** — `docker compose run --rm --build migrator` builds the Rust image and runs `pidash-api migrate up` against the Compose Postgres. If it fails, setup stops with a nonzero exit and nothing else is started.
4. **Runs `pnpm install`.**

The defaults work for a loopback install on port 80. On another port, set `LISTEN_HTTP_PORT` (and `LISTEN_HTTPS_PORT`) in `.env` and the same origin in `WEB_URL` / `CORS_ALLOWED_ORIGINS` in `rust-api/.env` (for example `http://localhost:8080`) — the API builds its redirects and god-mode URLs from `WEB_URL`.

## Run the full stack

```bash
docker compose up -d
```

This builds and starts `web_new`, the Rust `api` and `worker`, `live`, the Caddy `proxy`, Postgres, Valkey and MinIO. `api` and `worker` start only after the `migrator` has completed. Open **`http://localhost`** (or your `LISTEN_HTTP_PORT`). Use this when you want the product exactly as it ships, including live page editing.

Upgrading after a pull: `docker compose run --rm migrator && docker compose up -d --build` (stops if the migration fails).

## Run the dev stack

```bash
docker compose -f docker-compose-local.yml up -d
```

This starts Postgres, Valkey, MinIO, the Rust `migrator`, `api` (port 8000) and `worker`, and the `web_new` Vite dev server on **`http://localhost:3010`**. The dev container mounts the repo, so frontend edits hot-reload; it proxies `/api` and `/auth` to the API.

- **Rust changes:** the dev `api` / `worker` run the built image, so rebuild with `docker compose -f docker-compose-local.yml build api worker`, or stop them and run the binary on the host for a tight loop (`cd rust-api && cargo run -p pidash-api-bin -- serve`, `... worker`) against the dev Postgres and Valkey. See [`rust-api/README.md`](../../rust-api/README.md).
- **Frontend on the host instead of the container:** stop the dev `web_new` service first (`docker compose -f docker-compose-local.yml stop web_new`; both use port 3010), then run `pnpm --filter web_new dev`.
- **Live editing:** the dev stack has no `live` service and the dev server does not proxy `/live`, so collaborative page editing needs the full stack above.

### Ports

| Service   | Full stack (`docker-compose.yml`)  | Dev stack (`docker-compose-local.yml`) |
| --------- | ---------------------------------- | -------------------------------------- |
| `web_new` | behind the proxy on `:80`          | **3010** (Vite dev server)             |
| `api`     | behind the proxy (`/api`, `/auth`) | **8000**                               |
| `live`    | behind the proxy (`/live`)         | not started                            |
| Postgres  | internal                           | 5432                                   |
| Valkey    | internal                           | 6379                                   |
| MinIO     | internal                           | 9000 (API), 9090 (console)             |

## First-run flow

1. Print a one-time setup code: `docker compose exec api pidash-api ops instance rotate-setup-proof` (add `-f docker-compose-local.yml` on the dev stack). It shows only in a terminal, and running it again replaces the code.
2. Open **`/god-mode/`** on your origin (`http://localhost/god-mode/`, or `http://localhost:3010/god-mode/` on the dev stack), register yourself as the **instance admin** and enter the setup code. You only do this once per instance.
3. Open the origin root (`http://localhost`) and log in with the same credentials. This is the actual product.
4. Create a workspace → create a project → invite yourself.
5. (Optional, for runner work) install the `pidash` CLI and point it at your origin — see [11 — Authentication](./11-authentication.md) for device-code login.

## Common gotchas

- **`api` or `worker` exits right after starting.** They run the read-only `pidash-api migrate check` and exit when the schema is not current. Run the migrator (`docker compose run --rm migrator`, or `-f docker-compose-local.yml`) and start them again; services never migrate on their own.
- **Turbo concurrency = 18.** If `pnpm dev` is choking your machine, lower it: `pnpm turbo run dev --concurrency=8`.
- **OxLint warning ceilings will block your commit.** Each app pins a `--max-warnings` ceiling in its `package.json`. Adding warnings past the ceiling fails `check:lint` and trips the pre-commit hook. Either fix the warning or — if you legitimately removed some — _lower_ the ceiling, don't raise it.
- **Husky + lint-staged run `oxfmt` and `oxlint --fix --deny-warnings` on commit.** A hook failure means the commit didn't happen — fix the underlying issue and re-commit, do **not** `--no-verify`.
- **Postgres data persists** in the named Docker volume. `docker compose down -v` (with the same `-f` file) wipes it; that's how you get a clean slate.

## Where to go next

- [13 — Development workflow](./13-development-workflow.md) — pnpm/turbo/lint/format day-to-day commands
- [14 — Testing](./14-testing.md) — running pytest / vitest / cargo test
- [05](./05-frontend-architecture.md), [06](./06-backend-architecture.md), [07](./07-runner-architecture.md) — the per-stack deep dives

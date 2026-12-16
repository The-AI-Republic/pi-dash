# 12 — Deployment Topologies

Open Dash ships three deploy paths plus a planned Kubernetes one. Pick by how much you want to manage yourself.

Every path runs the active system: the Rust API (`rust-api/`, image `airepublic/open-dash-api`, which also runs the background worker and the database migrator), the `web_new` frontend and the `live` realtime server, behind a Caddy proxy. It needs **Postgres**, **Redis / Valkey** and **S3-compatible** object storage. There is no RabbitMQ: background jobs queue in Postgres and the Rust worker runs them. The Compose files and the AIO compose bundle start their own Postgres, Valkey and MinIO; the bare AIO image and external-database setups point at yours.

The database schema is owned by the Rust migrator (`pidash-api migrate up`, NEWPIDASH-379/380). Every install path runs it once, before the API and worker start, and stops if it fails. The API and worker never migrate; they run the read-only `pidash-api migrate check` at startup and exit at once when the schema is not current. The Django backend and the old frontends (web, admin, space) are frozen and not part of any install.

| Path                                    | Best for                                | Trade-off                                                                                   |
| --------------------------------------- | --------------------------------------- | ------------------------------------------------------------------------------------------- |
| All-in-One (AIO) container              | Demos, homelab, evaluation, small teams | One container, internal `supervisord` — can't scale services independently                  |
| Docker Compose / Swarm                  | Anything beyond evaluation              | Real microservices stack: one container per service — more config, more flexibility         |
| Kubernetes / Helm                       | Production at scale                     | Helm chart **planned, not yet shipped** — see `deployments/kubernetes/community/README.md`  |
| Pi Dash Cloud (`pidash.airepublic.com`) | Don't want to run anything              | Hosted by the AI Republic team — see [pidash.airepublic.com](https://pidash.airepublic.com) |

## All-in-One Docker image

Folder: `deployments/aio/community/`.

A single container that bundles every Open Dash service: the Rust api and worker, live and the Caddy proxy run under `supervisord`, and the proxy serves the `web_new` files. `start.sh` runs the Rust migrator (`pidash-api migrate up`) before supervisord starts anything and exits if it fails. Simplest path: the compose bundle in the same folder, which adds its own Postgres, Valkey and MinIO, or a single `docker run` against yours.

**Run alone, the image needs:**

- Postgres
- Redis / Valkey
- S3-compatible storage (e.g. MinIO)

Use cases: demos, homelab, evaluation, small teams. The internal `supervisord` keeps everything alive but you can't scale individual services — the whole container scales as one unit.

See `deployments/aio/community/README.md` for the exact `docker run` invocation and env vars.

## Docker Compose / Swarm self-hosting

Folder: `deployments/cli/community/` (Compose, installed by `install.sh`), `deployments/swarm/community/` (Swarm, `swarm.sh`). `./setup.sh quickstart` from a checkout starts the same Compose stack in one command (`deployments/quickstart/`).

The full microservices stack: each app gets its own container, plus the data services. Independent scaling, rolling updates per service, easier debugging.

Services:

- `web_new` — the web app: product UI, instance admin (`/god-mode/`) and public spaces, one SPA
- `api` — the Rust API (`pidash-api serve`)
- `worker` — the Rust background worker (`pidash-api worker`; the scheduler runs inside it, there is no separate beat)
- `migrator` — one-shot `pidash-api migrate up`; exits after migrating, and `api` / `worker` start only after it succeeds
- `live` — Hocuspocus realtime server (see [10](./10-realtime-collaboration.md))
- `proxy` — Caddy reverse proxy (terminates TLS, fronts everything)
- data services: Postgres, Valkey, MinIO

Recommended for anything beyond evaluation.

See `deployments/cli/community/README.md` for the Compose file walkthrough.

## Kubernetes / Helm

Folder: `deployments/kubernetes/community/`.

Helm chart publishing is **planned but not yet shipped**. Raw manifests / kustomize bases are in the folder; treat them as a starting point rather than a turnkey deploy. See the folder's README for current status.

## Production reverse proxy: Caddy

`apps/proxy/` ships Caddyfiles for both topologies:

- `Caddyfile.aio.ce` — AIO single-container
- `Caddyfile.ce` — full Compose / Swarm

Caddy handles TLS termination automatically (Let's Encrypt). It is **not** part of the pnpm workspace.

## docker-compose files at the repo root

| File                       | Purpose                                                                                                                                                                                                        |
| -------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `docker-compose.yml`       | The full stack built from this checkout (web_new, api, worker, migrator, live, proxy + Postgres, Valkey, MinIO). `./setup.sh` runs its migrator; then `docker compose up -d`.                                  |
| `docker-compose-local.yml` | **Local dev** — Postgres + Valkey + MinIO, the Rust migrator, api (port 8000) and worker, and the `web_new` Vite dev server on port 3010 with hot reload. See [04 — Getting started](./04-getting-started.md). |

## Cloud overlay (`private-pi-dash`)

Open Dash Cloud is the hosted SaaS. Its proprietary additions live in a separate repo (`private-pi-dash`) and are **not** part of this OSS repo. Cloud-only features are gated by the OIDC `plan` claim (see [11 — Authentication](./11-authentication.md)). Do not fork OSS files into the private repo — extend, don't duplicate.

## Where to read next

- [13 — Development workflow](./13-development-workflow.md) — local commands that mirror prod containers
- `deployments/*/README.md` — per-topology install instructions
- `apps/proxy/Caddyfile.*` — the production routing rules

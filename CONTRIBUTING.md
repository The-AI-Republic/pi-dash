# Contributing to Open Dash

Thank you for your interest in contributing to Open Dash — an open-source AI agent orchestration platform built for **As Coding (asynchronous vibe coding)**. All kinds of contributions are valuable to us. This guide covers how to get started quickly.

## Submitting an issue

Before submitting a new issue, please search the [issues](https://github.com/The-AI-Republic/pi-dash/issues) tab or [discussions](https://github.com/The-AI-Republic/pi-dash/discussions). An existing thread might already address your question or inform you of workarounds.

When reporting a bug, please provide a minimal reproduction scenario using a repository or [Gist](https://gist.github.com/). A reproducible case lets us investigate without lengthy back-and-forth. Include:

- Steps to reproduce
- Expected vs actual behavior
- Relevant versions (Node.js, Python, Docker, browser, etc.)
- 3rd-party libraries or integrations involved

Without a minimal reproduction, we may not be able to investigate, and the issue might not be resolved.

You can open a new issue [here](https://github.com/The-AI-Republic/pi-dash/issues/new).

### Naming conventions for issues

Use a clear, concise title following this format:

- For bugs: `Bug: [short description]`
- For features: `Feature: [short description]`
- For improvements: `Improvement: [short description]`
- For documentation: `Docs: [short description]`

**Examples:**

- `Bug: Agent task status not updating after completion`
- `Docs: Clarify RAM requirement for local setup`
- `Feature: Support custom agent timeout per task`

## Local development

This section sets up a development environment: the services run in Docker and the apps run from source, with hot reload. To run Open Dash rather than work on it, use the [quickstart](./README.md#quickstart) instead.

### Requirements

- Docker Engine with the Compose v2 plugin
- Node.js 22.18 or newer, with pnpm through Corepack (`corepack enable`; the version is pinned in `package.json`)
- A Rust toolchain from [rustup](https://rustup.rs/), for `rust-api/` and `runner/`
- At least 12 GB of memory. With 8 GB, the container builds and the dependency install can fail or run out of memory; a cloud environment such as GitHub Codespaces is an alternative.

### Set up and run

```bash
git clone https://github.com/The-AI-Republic/pi-dash.git
cd pi-dash
./setup.sh
docker compose -f docker-compose-local.yml up -d
```

`./setup.sh` copies `.env.example`, `rust-api/.env.example` and `apps/live/.env.example` to their `.env` files, never overwriting one that exists. It generates `SECRET_KEY`, `LIVE_SERVER_SECRET_KEY` and `ASSISTANT_ENCRYPTION_KEY` once and keeps them on re-runs, runs the database migrator (`pidash-api migrate up`) and stops if it fails, and then runs `pnpm install`.

`docker-compose-local.yml` starts PostgreSQL, Valkey, MinIO, the migrator, the Rust `api` (port 8000) and `worker`, and the `web_new` dev server on http://localhost:3010, which reloads as you edit the frontend. There is no message broker: background jobs queue in PostgreSQL.

Then create the instance admin:

1. Print a one-time setup code: `docker compose -f docker-compose-local.yml exec api pidash-api ops instance rotate-setup-proof`
2. Open http://localhost:3010/god-mode/, create the instance admin and enter the setup code.
3. Open http://localhost:3010 and sign in with the same account.

[Getting started locally](./docs/wiki/04-getting-started.md) covers the ports, running the frontend on the host instead of in the container, and common problems.

### Project structure

The project is a monorepo. The active system is the Rust API in `rust-api/` (binary `pidash-api`: `serve`, `worker` and the `migrate` and `ops` commands) with the new React frontend in `apps/web_new/` (built on `packages/kit/` and `packages/api-client/`), the realtime server in `apps/live/`, the runner and `pidash` CLI in `runner/`, and the desktop app in `desktop/`. The Django backend (`apps/api/`) and the legacy frontends (`apps/web/`, `apps/admin/`, `apps/space/`) are frozen and kept only as a fallback: never build an "old half", new features and fixes go into the active system only. [AGENTS.md](./AGENTS.md) describes the layout in more detail.

### Checks

Run the checks for the parts you changed before you open a pull request.

TypeScript (format, lint and types for every package):

```bash
pnpm check
pnpm fix
```

`pnpm fix` applies the format and lint fixes that can be made automatically. To check one package, filter it, for example `pnpm --filter web_new typecheck`, `pnpm --filter web_new lint` and `pnpm --filter web_new test:changed`.

Rust API, from `rust-api/`, for the crates you changed:

```bash
cd rust-api
cargo fmt --all --check
cargo clippy -p opendash-api --all-targets -- -D warnings
cargo test -p opendash-api
```

Replace `opendash-api` with the crate you changed (the crates are in `rust-api/crates/`), and add a test name filter to `cargo test` when you can.

Runner and CLI:

```bash
cd runner
cargo fmt --all --check
cargo clippy --all-targets -- -D warnings
cargo test
```

Self-host files and these docs:

```bash
node --test deployments/checks/*.test.mjs
python3 -m unittest discover -s deployments/quickstart/tests
node --test docs/checks/*.test.mjs
```

The last command checks that the links and commands in the README, this file, SECURITY.md and the all-in-one guides still match the repository. [docs/wiki/14-testing.md](./docs/wiki/14-testing.md) covers the other test suites, including the contract tests and end-to-end tests.

### Development workflow

1. Create a feature branch from `main`.
2. Make your change, with tests.
3. Run the checks above for the parts you changed.
4. Open a pull request against `main`.

## Missing a feature?

If a feature is missing, you can request one by opening a [new issue](https://github.com/The-AI-Republic/pi-dash/issues/new). If you'd like to implement it yourself, please submit a proposal issue first so we can discuss the approach.

## Coding guidelines

To ensure consistency throughout the source code:

- All features or bug fixes must include tests (unit or integration).
- We lint with [OxLint](https://oxc.rs/docs/guide/usage/linter) using the shared `.oxlintrc.json` and format with [oxfmt](https://oxc.rs/docs/guide/usage/formatter) using `.oxfmtrc.json`.

## Ways to contribute

- Try Open Dash (cloud or self-hosted) and give feedback
- Add new agent integrations or connectors
- Add or update translations
- Help with open [issues](https://github.com/The-AI-Republic/pi-dash/issues) or [create your own](https://github.com/The-AI-Republic/pi-dash/issues/new/choose)
- Share your thoughts and suggestions with us
- Help create tutorials and blog posts
- Request a feature by submitting a proposal
- Report a bug
- **Improve documentation** — fix incomplete or missing [docs](https://airepublic.com/docs), bad wording, examples or explanations

## Contributing to language support

The open-source build ships **English only**. UI copy is wrapped in
`t("Source English text")`, using the English string itself as the message id —
there is no separate key catalogue to keep in sync, and no per-string entry to
add when you introduce new copy.

Self-hosters who want to run Open Dash in another language can add their own
locale files; the package is built for it, with no code changes required. The
full how-to (locale file shape, registering the language so it appears in the
picker, ICU MessageFormat) lives next to the code in
[`packages/i18n/README.md`](packages/i18n/README.md).

> The upstream multi-language locales and the key-sync / machine-translation
> tooling that maintains them are part of Open Dash Cloud, layered on top at build
> time, and are not maintained in this repository.

## Need help?

Questions, suggestions, and thoughts are most welcome. Reach us on [GitHub Discussions](https://github.com/The-AI-Republic/pi-dash/discussions) or visit [airepublic.com](https://airepublic.com/).

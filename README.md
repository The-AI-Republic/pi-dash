<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="./pi-symbol-dark.svg" />
    <source media="(prefers-color-scheme: light)" srcset="./pi-symbol-light.svg" />
    <img alt="Open Dash" src="./pi-symbol-light.svg" width="120" />
  </picture>
</p>

<p align="center"><b>Open Dash -- AI Agent Orchestration Platform</b></p>

<p align="center">
    <a href="https://pidash.airepublic.com"><b>Live</b></a> •
    <a href="https://airepublic.com/"><b>Website</b></a> •
    <a href="https://airepublic.com/docs"><b>Documentation</b></a> •
    <a href="https://airepublic.com/"><b>Community</b></a> •
    <a href="https://x.com/ai_republic"><b>X</b></a>
</p>

<p align="center">
    <b>English</b> •
    <a href="./README.zh-CN.md"><b>简体中文</b></a> •
    <a href="./README.ja.md"><b>日本語</b></a> •
    <a href="./README.pt-BR.md"><b>Português (BR)</b></a> •
    <a href="./README.es.md"><b>Español</b></a> •
    <a href="./README.ko.md"><b>한국어</b></a>
</p>

Open Dash is an open-source AI agent orchestration platform built for **As Coding (asynchronous vibe coding)** — a workflow where you define what needs to be built, and coding agents handle the implementation in the background. Instead of babysitting agent runs and watching terminals scroll, Open Dash lets you focus on the work that matters: scoping tasks, reviewing results, and shipping products.

Run it on your own machine with one command (see [Installation](#-installation)), or try the hosted version at **[pidash.airepublic.com](https://pidash.airepublic.com)** with no installation.

> Open Dash is evolving every day. Your suggestions, ideas, and reported bugs help us immensely.
> Do not hesitate to open a [GitHub discussion](https://github.com/The-AI-Republic/pi-dash/discussions) or [raise an issue](https://github.com/The-AI-Republic/pi-dash/issues). We read everything and respond to most.

## 🌟 Architecture

Open Dash is composed of three major components:

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="./images/pidash_diagram_white.png" />
    <source media="(prefers-color-scheme: light)" srcset="./images/pidash_diagram_black.png" />
    <img alt="Open Dash architecture diagram" src="./images/pidash_diagram_black.png" width="358" />
  </picture>
</p>

### Open Dash Platform

The web-based orchestration hub where you manage projects, define tasks, and monitor agent progress. Create work items, organize them into cycles and modules, review agent output, and track analytics — all from a single dashboard. This is where you spend your time instead of watching terminals. It is served by the Rust API (`rust-api/`) with the new React frontend (`apps/web_new/`) and the realtime server (`apps/live/`).

### Open Dash CLI & Runner Daemon

A local command-line tool and background daemon that runs on your development machine. The CLI connects to the Open Dash platform, picks up assigned tasks, dispatches them to your configured AI agent, and reports results back. The runner daemon keeps this loop going continuously so you don't have to trigger each task manually.

### AI Agent (user-provided)

Open Dash is agent-agnostic — bring your own coding agent. Today the runner ships first-class support for **Claude Code** and **Codex**; the dispatch layer is designed so additional agents can be wired in without changing the orchestration model. You configure which agent the runner invokes; Open Dash handles the rest.

## 🚀 Installation

> **Open Dash Cloud** is now live at
> **[pidash.airepublic.com](https://pidash.airepublic.com)** — sign up to get started without running your own infrastructure. Prefer to self-host? Follow the steps below.

Open Dash is built to run on your own machine. You need the platform (step 1), a runner on the machine where your coding agent works (step 2) and the agent itself (step 3).

### 1. Open Dash Platform (self-hosted)

The platform is the Rust API (`rust-api/`, which also runs the background worker and the database migrator), the React web app (`apps/web_new/`, which also serves instance admin and public spaces) and the realtime server (`apps/live/`), behind a Caddy proxy. Background jobs queue in Postgres, so there is no message broker.

#### Quickstart

You need:

- Docker Engine with the Compose v2 plugin (`docker compose version` works), and a user that can run `docker`
- At least 4 GB of memory available to Docker and 10 GB of free disk
- `git`

```bash
git clone https://github.com/The-AI-Republic/pi-dash.git
cd pi-dash
./setup.sh quickstart
```

The quickstart checks the machine first (Docker running, Compose installed, enough memory and disk, a free port) and stops with a clear message before it changes anything. It then generates the secrets once, writes them with the rest of the settings to an owner-only file outside the checkout (`~/.local/share/pidash/quickstart/pidash.env` by default) and starts the [Docker Compose stack](./deployments/cli/community/docker-compose.yml). Secrets are never printed.

When the containers are up:

1. Print the one-time setup code that proves you control this install: `./setup.sh quickstart --setup-code`
2. Open http://localhost:8080/god-mode/, create the instance admin and enter the setup code.
3. Open http://localhost:8080 and sign in with the same account.

Running the command again replaces the code; only the newest one works, and it stops working once the admin exists.

Open Dash listens on `127.0.0.1` only, so other machines cannot reach it, including the god-mode page before the instance admin exists. To serve it on your network, create the instance admin first, then set `LISTEN_ADDRESS` (for example `0.0.0.0`) in the settings file and re-run the quickstart.

Pass `--port <port>` (and `--https-port <port>`) to use other ports. Re-run `./setup.sh quickstart` whenever you like, including after Ctrl-C or a reboot: it resumes the same installation and keeps your settings, secrets and data. Run `./setup.sh quickstart --help` for the other options.

#### Other ways to run it

- **[All-in-one compose bundle](./deployments/aio/community/README.md#compose-bundle-no-external-services)**: one Open Dash container plus its own PostgreSQL, Valkey and MinIO, with the data in Docker volumes and Open Dash served on `127.0.0.1` only. Already running the all-in-one image against your own database and storage? [Move its data onto the bundle](./deployments/aio/community/MIGRATING.md).
- **[All-in-one image on its own](./deployments/aio/community/README.md#quick-start)**: a single `docker run` against PostgreSQL, Valkey (or Redis) and S3-compatible storage that you run.
- **[Docker Compose / Swarm](./deployments/cli/community/README.md)**: the full stack, one container per service, with independent scaling and rolling updates. This is the stack the quickstart starts.
- **Kubernetes / Helm**: a Helm chart is planned but not yet shipped; see [`deployments/kubernetes/community/README.md`](./deployments/kubernetes/community/README.md).

To work on Open Dash itself, set up a development environment instead: see [Local development](./CONTRIBUTING.md#local-development) in CONTRIBUTING.md.

#### Prefer not to host it?

**Open Dash Cloud** runs the platform for you at **[pidash.airepublic.com](https://pidash.airepublic.com)**. Sign up and continue with step 2.

### 2. Open Dash CLI & Runner Daemon

Install the CLI on any machine where you want agents to pick up and execute tasks. Currently supported platforms:

- **macOS** — Apple Silicon (arm64)
- **macOS** — Intel (x86_64)
- **Linux** — arm64 and x86_64
- **Windows** — x86_64

On macOS and Linux, run the following command in your dev machine terminal:

```bash
curl --proto '=https' --tlsv1.2 -LsSf \
  https://github.com/The-AI-Republic/pi-dash/releases/latest/download/pidash-installer.sh | sh
```

On Windows, download and run the MSI installer:

<https://github.com/The-AI-Republic/pi-dash/releases/latest/download/pidash-x86_64-pc-windows-msvc.msi>

To pin to a specific version (or install a prerelease), swap `latest` for the tag, e.g. `.../releases/download/pidash-v0.1.4/pidash-installer.sh`. Prereleases are excluded from `/latest/`, so the one-liners above always serve the last stable release. Full pinning recipes — wrapper, bare installer, Windows variants — are in [`runner/README.md`](./runner/README.md#installing-a-specific-version-pinning--prereleases).

Then authenticate the machine and register a runner. The standard flow is two commands:

```bash
# 1. Browser-based device-code login (like `gh auth login` / `stripe login`).
#    Stores a CLI token at ~/.config/pidash/config.toml. Use your
#    instance's address: http://localhost:8080 for a quickstart install on
#    this machine, https://pidash.airepublic.com for Open Dash Cloud.
pidash login --url https://your-pidash-instance.com

# 2. Register this host as a runner. Uses the token from step 1 — no
#    enrollment-token paste needed. On the first runner, installs the OS
#    service (systemd user unit on Linux, launchd agent on macOS, or a
#    per-user scheduled task on Windows) and starts the daemon.
pidash runner add --project <project-id>
```

`pidash login` (an alias of `pidash auth login`) prompts to add a runner inline when no runner exists yet, so a fresh dev laptop can be onboarded with a single command. Add more runners later with `pidash runner add --project <other-project-id>`.

The runner daemon runs in the background, polls for assigned tasks, dispatches them to your AI agent, and reports results back to the platform.

Useful commands:

| Command         | Description                                                                |
| --------------- | -------------------------------------------------------------------------- |
| `pidash status` | Print service and daemon status                                            |
| `pidash tui`    | Open interactive terminal UI to monitor the daemon                         |
| `pidash doctor` | Run preflight checks (agent installed, git configured, platform reachable) |
| `pidash stop`   | Stop the daemon                                                            |

See `pidash --help` for all available commands.

### 3. AI Agent (user-provided)

Open Dash does not ship an AI agent — you bring your own. Ensure your chosen agent CLI is installed and accessible on the machine running the Open Dash CLI. The runner currently supports two agent kinds out of the box:

- **Claude Code** — install [`claude`](https://docs.anthropic.com/en/docs/claude-code) and make sure `claude --version` works.
- **Codex** — install [`codex`](https://github.com/openai/codex) and make sure `codex --version` works.

`pidash doctor` verifies the configured agent is on `PATH` and the cloud is reachable before you go live.

### 4. Open Dash skill for the coding agent (optional)

[`skill/`](skill/) packages a portable agent skill so Claude Code or Codex can create, list, move, and inspect Open Dash issues directly from a coding session via the `pidash` CLI.

```bash
npx @airepublic/pidash-skill-installer           # installs to Claude Code, Codex, or both
```

The installer prompts for a target (default: all) — the skill ships inside the npm package, so no clone is required. Pass `--all`, `--claude-code`, or `--codex` to skip the prompt.

Codex users can also install via the built-in `$skill-installer` from inside a Codex session. See the [skill README](skill/README.md) for env-var overrides (`CLAUDE_HOME` / `CODEX_HOME`), the clone-based install path, and other alternatives.

## ⚙️ Built with

[![React Router](https://img.shields.io/badge/-React%20Router-CA4245?logo=react-router&style=for-the-badge&logoColor=white)](https://reactrouter.com/)
[![Rust](https://img.shields.io/badge/Rust-000000?style=for-the-badge&logo=rust&logoColor=white)](https://www.rust-lang.org/)
[![Node JS](https://img.shields.io/badge/node.js-339933?style=for-the-badge&logo=Node.js&logoColor=white)](https://nodejs.org/en)

## 📝 Documentation

Explore the [Open Dash documentation](https://airepublic.com/docs) to learn about features, setup, and usage.

## ❤️ Community

Join the conversation on [GitHub Discussions](https://github.com/The-AI-Republic/pi-dash/discussions), follow [@ai_republic](https://x.com/ai_republic) on X, or visit [airepublic.com](https://airepublic.com/) for updates. We follow a [Code of conduct](./CODE_OF_CONDUCT.md) in all our community channels.

Feel free to ask questions, report bugs, participate in discussions, share ideas, request features, or showcase your projects. We'd love to hear from you!

## 🛡️ Security

If you discover a security vulnerability in Open Dash, please report it responsibly instead of opening a public issue. See [SECURITY.md](./SECURITY.md) for more info.

To disclose any security issues, please email us at [privacy_security@airepublic.com](mailto:privacy_security@airepublic.com).

## 🤝 Contributing

There are many ways you can contribute to Open Dash:

- Report [bugs](https://github.com/The-AI-Republic/pi-dash/issues/new) or submit feature requests.
- Review the documentation and submit pull requests to improve it—whether it's fixing typos or adding new content.
- Show your support by upvoting [popular feature requests](https://github.com/The-AI-Republic/pi-dash/issues).

Please read [CONTRIBUTING.md](./CONTRIBUTING.md) for details on the process for submitting pull requests.

### We couldn't have done this without you.

<a href="https://github.com/The-AI-Republic/pi-dash/graphs/contributors">
  Our community contributors
</a>

## Acknowledgements

Open Dash is built on top of [Plane](https://github.com/makeplane/plane), an open-source project management tool. We are grateful to the Plane team and its contributors for laying the foundation that made Open Dash possible.

## License

This project is licensed under the [GNU Affero General Public License v3.0](./LICENSE.txt).

# Open Dash Runner

Local daemon + TUI (`pidash` binary) that connects a developer machine to the Open Dash cloud and drives `codex app-server` for assigned tasks.

## Developer-owned agent packages

OSS exposes an optional [agent package seam](docs/agent-packages.md) for
developers who supply their own executable or protocol adapter:

```bash
pidash runner use-package my-runner --manifest /path/to/agent-package.toml
```

The manifest selects an existing bridge protocol and a local executable. OSS
does not bundle, download, install, authenticate, or update the agent package.
The developer owns those responsibilities and restarts the owning daemon when
idle. Ordinary task folders do not require Git.

## Install

Prebuilt binaries for macOS (arm64, x86_64), Linux (arm64, x86_64 — glibc and musl), and Windows (x86_64) are published to GitHub Releases. The one-liners below download one release at its tag, verify it (the archive against the digests stamped into that release's `install.sh` / `install.ps1`, then the release's Sigstore-signed manifest and its Open Dash Agent payload), drop `pidash` into the standard install path, and immediately start the device-code login so the host is registered with your Open Dash cloud before you leave the terminal.

The commands below install `opendash-v0.1.39`. To install a newer release, replace the tag with one from the [releases page](https://github.com/The-AI-Republic/pi-dash/releases?q=opendash-v) (runner tags start with `opendash-v`; every release is also published as `pidash-v<version>` for runners installed before the rename). From the first release after 0.1.40, the two differ: an `opendash-v` release installs the `opendash` command only (and replaces a `pidash` install on the same computer, keeping its sign-in and runners), while a `pidash-v` release installs both `pidash` and `opendash`. The Windows MSI is published on `pidash-v` releases only.

**macOS and Linux:**

```bash
curl --proto '=https' --tlsv1.2 -LsSf \
  https://github.com/The-AI-Republic/pi-dash/releases/download/opendash-v0.1.39/install.sh | sh
```

**Windows (PowerShell):**

```powershell
irm https://github.com/The-AI-Republic/pi-dash/releases/download/opendash-v0.1.39/install.ps1 | iex
```

**Windows (Command Prompt):**

```bat
powershell -c "irm https://github.com/The-AI-Republic/pi-dash/releases/download/opendash-v0.1.39/install.ps1 | iex"
```

### Platform notes

| Environment               | Behaviour                                                                                                                                                                                                      |
| ------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| macOS arm64 / x86_64      | Native builds.                                                                                                                                                                                                 |
| Linux x86_64 / arm64      | Native glibc builds; the installer falls back to the static musl build on older distros (Ubuntu 20.04, Debian 11, RHEL 8, Amazon Linux 2).                                                                     |
| Alpine / musl             | Served by the same musl builds.                                                                                                                                                                                |
| Windows x86_64            | Native build.                                                                                                                                                                                                  |
| Windows arm64             | No native build; the installer serves the x86_64 build, which runs under Windows-on-ARM emulation.                                                                                                             |
| Git Bash / MSYS2 / Cygwin | Supported — `install.sh` maps `MINGW*`/`MSYS*`/`CYGWIN*` to the Windows build (it needs `unzip`) and accepts the resulting `pidash.exe`.                                                                       |
| WSL                       | Installs the **Linux** build, which can only drive agents inside the WSL distro. `install.sh` warns about this. If your coding agents are installed on the Windows side, use the PowerShell one-liner instead. |

The installer walks you through device-code approval in the browser and offers to register this host as a runner — for the typical dev-laptop case, that's the entire setup. The browser opens the server's approval page without the code; type the code the terminal shows. A sign-in whose approval page is not on the server you are signing in to stops before anything opens.

### Self-hosted Open Dash

Tell the wrapper your server with `OPENDASH_URL`, and pin the release (see below) so the runner you install is the one you chose:

```bash
curl --proto '=https' --tlsv1.2 -LsSf \
  https://github.com/The-AI-Republic/pi-dash/releases/download/opendash-v0.1.39/install.sh \
  | OPENDASH_URL=https://pidash.example.com sh
```

```powershell
$env:OPENDASH_URL = 'https://pidash.example.com'
irm https://github.com/The-AI-Republic/pi-dash/releases/download/opendash-v0.1.39/install.ps1 | iex
```

The wrappers never choose a server themselves. With `OPENDASH_URL` they run `pidash auth login --url <OPENDASH_URL>`; without it, `pidash auth login` keeps the server this computer is already bound to, or names the server it is about to use so you can cancel. A computer already bound to a different server is refused unless you run `pidash auth login --url <URL> --force` yourself.

### Installing a specific version (pinning / prereleases)

Each release's `install.sh` / `install.ps1` is pinned to that release: the release workflow stamps its tag and the SHA-256 of every archive into it, so the URL path picks the release and the wrapper installs nothing else. Use the tag you want:

```bash
# macOS / Linux — wrapper (with auto-auth)
curl --proto '=https' --tlsv1.2 -LsSf \
  https://github.com/The-AI-Republic/pi-dash/releases/download/opendash-v0.1.39/install.sh | sh
```

```powershell
# Windows — wrapper
irm https://github.com/The-AI-Republic/pi-dash/releases/download/opendash-v0.1.39/install.ps1 | iex
```

**Prereleases** (tags with a SemVer suffix like `-rc.1`, `-alpha.1`, `-beta.1`) are never what the one-liners above point at. To install a prerelease for testing, use the tag-pinned URL above with the rc tag, e.g.:

```bash
curl --proto '=https' --tlsv1.2 -LsSf \
  https://github.com/The-AI-Republic/pi-dash/releases/download/opendash-v0.1.40-rc.1/install.sh | sh
```

**Prerequisite:** the runner shells out to [Codex](https://github.com/openai/codex) — install it and make sure `codex --version` works before running `pidash configure`. `pidash doctor` checks this.

### Alternative install paths

#### Verify the wrapper before you run it

The wrapper checks everything it downloads, but piping it straight into a shell trusts the wrapper itself. To check it first, download it with the release's signed manifest and run the release verifier (this needs only Docker; [release/verify/README.md](../release/verify/README.md) shows how without a container):

```bash
TAG=opendash-v0.1.39
SCRIPT=install.sh   # or install.ps1
for f in "$SCRIPT" release-manifest.json release-manifest.json.sigstore.json; do
  curl --proto '=https' --tlsv1.2 -fsSLO "https://github.com/The-AI-Republic/pi-dash/releases/download/$TAG/$f"
done
docker build -t pidash-release-verify "https://github.com/The-AI-Republic/pi-dash.git#$TAG:release/verify"
docker run --rm -v "$PWD:/release:ro" pidash-release-verify \
  --family runner --tag "$TAG" --asset "$SCRIPT" /release
```

Continue only if it prints `OK install.sh` (or `OK install.ps1`), then run the file you checked: `sh install.sh`, or `.\install.ps1` in PowerShell.

If you'd rather install the binary without the auto-auth (e.g. for a base image or any CI context where auth happens later), run the same one-liner without a terminal: `install.sh` and `install.ps1` skip the login when there is no one to answer it, and print the headless enrollment steps instead.

The bare cargo-dist installers (`pidash-installer.sh`, `pidash-installer.ps1`) are still published, because the wrappers run them on the verified local copy, but on their own they download the archive without checking it. Use the wrappers.

Or on Windows, download and run the MSI installer. The MSI doesn't check the release itself, so verify it first as above, with `SCRIPT=pidash-x86_64-pc-windows-msvc.msi`:

<https://github.com/The-AI-Republic/pi-dash/releases/download/opendash-v0.1.39/pidash-x86_64-pc-windows-msvc.msi>

The MSI is a standard double-click Windows Installer. Its final screen carries a **"Sign in to Open Dash now"** checkbox: leave it ticked and clicking Finish opens a console window running `pidash auth login`, so an interactive install finishes setup in one sitting like every other install path.

Two properties of that flow are deliberate:

- **Silent installs spawn nothing.** `msiexec /qn` (Group Policy, Intune, SCCM) skips the installer UI entirely, so the checkbox never runs. Unattended IT deploys are unaffected.
- **Sign-in runs as the installing user, not SYSTEM.** The package is per-machine and its execute sequence runs elevated, but the ExitDialog runs unelevated — which matters, because `auth login` writes the CLI token and workspace binding into the current user's profile.

For silent installs, or if you clear the checkbox, sign in from a terminal: bare `pidash` with no config drops straight into `auth login`, as does `pidash auth login`. The MSI also installs a **Start Menu → Open Dash → "Sign in to Open Dash"** shortcut that runs the same flow — the discoverable path for silent/Group-Policy deploys where the ExitDialog never appears.

Windows release assets also include a `pidash-x86_64-pc-windows-msvc.zip` archive with `pidash.exe` for advanced/manual installs.

Then run the setup steps manually:

```bash
# 1. Log in as your user. Opens a browser to approve a short code shown in
#    the terminal — same idea as `gh auth login` or `stripe login`. Stores
#    a CLI token at ~/.config/pidash/config.toml. (`pidash auth login` is
#    the same command; `pidash auth status` / `logout` live under `auth`.)
pidash login --url https://pidash.example.com

# 2. Register this host as a runner. Uses the token from step 1 to mint
#    runner credentials cloud-side; no enrollment-token paste needed. On
#    the first runner, installs the systemd user unit, launchd agent, or
#    Windows per-user scheduled task and starts the daemon.
pidash runner add --project WEB

# 3. Optional: open the interactive UI.
pidash tui
```

`pidash login` prompts to add a runner inline when no runner exists yet on the host — for the dev-laptop case, that single command is enough. Bare `pidash` with no subcommand also drops into the login flow when no config exists, so if you installed via the MSI or skipped auto-auth, you can re-trigger setup just by typing `pidash`.

Useful follow-ups:

```bash
pidash auth status               # who am I logged in as; runner list
pidash auth logout               # revoke every workspace token server-side
pidash runner add --project X    # add another runner (no daemon restart)
pidash runner list / remove      # manage runners
pidash runner set-working-dir <runner> <path>   # move one runner, no restart
```

### Several workspaces on one computer

One daemon serves every workspace you sign in to on the computer. Each
workspace has its own dev-machine token; each runner authenticates with the
token of its block's `workspace_slug`, and the machine's control session is
opened with any signed-in workspace's token.

```bash
pidash auth login                    # signs in (or refreshes) the default workspace
pidash auth login --workspace beta   # adds workspace `beta`; the others stay signed in
pidash runner add --workspace beta --project API
pidash auth logout --workspace beta  # signs out only `beta`
```

The tokens live in `config.toml` (mode 0600):

```toml
[cli]
token = "mt_…"            # the default workspace's token
workspace_slug = "acme"   # the default workspace

[[cli.workspaces]]        # one table per further workspace
slug = "beta"
token = "mt_…"
```

A config written by an older `pidash` (just `[cli] token` + `workspace_slug`)
loads unchanged and is one workspace. When a workspace's token is revoked or
signed out, only that workspace's runners stop, and `pidash status` shows them
as `workspace_signed_out`; the other workspaces keep running. `pidash auth
login --workspace <slug>` signs it back in without a daemon restart.

### Runner changes without a restart

`pidash runner add` (and the TUI's add-runner form) writes the new
`[[runner]]` block and asks the running daemon to start that runner
in-process; the service is only (re)started when no daemon is running.
`pidash runner remove` tears the runner down in the daemon and waits until it
is gone, so it disappears from `pidash status` at once and the same id can be
added again. `pidash runner set-working-dir <runner> <path>` stops just that
runner, rewrites its block under the config lock, validates it and starts it
again; it is refused while the runner is mid-run. No other runner is touched.

### Agent CLI auto-install

`--agent` selects which coding agent the runner drives (`codex` by default;
also `claude-code`, `cursor-agent`, `open-claw`, `grok`, `muse-code`). If the
selected agent's CLI isn't present on the machine, `pidash runner add` installs
it for you by invoking **the vendor's own official install script** — Open Dash
never bundles, mirrors, or ships an agent binary, so you always get the vendor's
latest supported build:

```bash
pidash runner add --project WEB --agent claude-code
```

What happens when the agent is missing:

1. Open Dash prints which agent is missing and the exact official command it's
   about to run, then runs it with output streamed to your terminal
   (`curl … | bash` on macOS/Linux/WSL, PowerShell on Windows).
2. After the installer finishes, Open Dash re-detects the binary, resolves its
   **absolute path** (installers often drop it in `~/.local/bin`, which may not
   be on the current `PATH` yet), and records that path in the runner's config.
3. Installers don't authenticate the agent, so Open Dash prints the one login step
   still needed (e.g. run `claude` and follow `/login`, or `codex login`) before
   the runner can pick up work.

`runner add` never hard-fails on an install error: if the installer can't run
(no network, no scriptable installer for that agent), Open Dash prints the error,
falls back to opening the vendor's install page in your browser, and leaves
`pidash doctor` reporting the agent as missing. Agents that are already
installed are left untouched.

Verified official installers exist for `claude-code`, `codex`, and
`cursor-agent`; `open-claw`, `grok`, and `muse-code` currently use the
open-install-page fallback until a vendor script is confirmed.

Pass `--skip-agent-install` if you manage agent installs yourself:

```bash
pidash runner add --project WEB --agent claude-code --skip-agent-install
```

## Task folders and Git

Direct-mode runners can execute coding and non-coding tasks in an ordinary
working directory. No Git repository or project repository URL is required;
existing files are preserved, and the runner does not initialize Git for you.
This applies to user-connected agents and the built-in desktop agent alike.

Git is **context, not a gate**. The platform tells the agent what it knows
about the repository — url, base branch, work branch — and the agent decides
what, if anything, to do with Git. The platform performs no Git operation on
the agent's behalf beyond one convenience, and never fails a run over Git.

That convenience is clone bootstrap: when a repository URL is supplied **and**
the working directory is empty, the runner clones it so a fresh runner starts
on a checkout. Every other case runs the directory as an ordinary task folder:

| working dir           | repository URL | behaviour                                                         |
| --------------------- | -------------- | ----------------------------------------------------------------- |
| is a Git repo         | anything       | used as-is; the URL is never verified against the remote          |
| not a repo, empty     | none           | ordinary task folder                                              |
| not a repo, empty     | supplied       | cloned (best effort — a failed clone falls back to a task folder) |
| not a repo, has files | anything       | ordinary task folder; **never** cloned over                       |

The last row matters for multi-repo layouts: pointing a runner at a directory
that _contains_ clones (rather than at a clone) is supported — it runs there
and the agent drives Git itself. Files are always preserved, and the runner
never initializes Git for you. Branch checkout is the agent's job, not the
platform's (PDASHOSS01-136).

## Process containment

Every run starts in its own unit of containment, so whatever the agent
starts — backgrounded or detached via `setsid`/`nohup` — is found and
stopped when the run ends. At run end the runner sends SIGTERM to
everything in the unit, waits 10 seconds, then SIGKILLs what is left,
and logs one line per run with the count and the names of the processes
stopped. If the daemon crashes, the start-up sweep empties the units the
previous daemon left behind. The systemd unit pins `KillMode=control-group`
so stopping the daemon reaps every run's processes as well.

Backends (picked once per daemon, override with `OPENDASH_CONTAINMENT`):

| Value            | Behaviour                                                                                                               |
| ---------------- | ----------------------------------------------------------------------------------------------------------------------- |
| `auto` (default) | cgroup on Linux; process group elsewhere on Unix                                                                        |
| `cgroup`         | Child cgroup `pidash-run-<run_id>` under the daemon's cgroup (cgroup v2). Membership survives `setsid` and reparenting. |
| `process-group`  | Own process group per run, signalled via the group.                                                                     |
| `off`            | No containment (diagnosis escape hatch only; leaks apply).                                                              |

Limits, documented by design:

- The **process-group** backend cannot see a child that `setsid`s away,
  and cannot sweep after a crash (a dead PGID can be reused by the OS,
  so PGIDs are never persisted). On the **cgroup** backend
  `setsid`-detached children are still contained, and the sweep
  recovers them.
- **Windows** gets `kill_on_drop` only (direct child killed at run
  end); nothing there catches detached grandchildren.
- **Docker containers** the run started are not child processes; their
  teardown stays with the stack that started them (the parity stack
  handles its own). Memory/CPU limits per run are out of scope.
- A run that needs something to **outlive it** must opt in explicitly
  by writing a shell script to `<workspace>/.opendash/run-end-hook`
  (runners still honour `<workspace>/.pidash/run-end-hook` written during
  the current run for older scripts, never running a hook twice). The
  runner executes it — outside the run's unit, in the daemon's own
  context — after the unit is emptied, then deletes both paths. A hook left
  behind by a crashed daemon is run by the start-up sweep; a stale
  hook from a previous run is discarded from both `.opendash/` and
  `.pidash/` when a fresh run starts. The parity stack's teardown uses this
  (`parity-reaper.sh arm` writes the hook; the standalone `setsid` watcher
  is no longer the in-run teardown path).

### Work-folder layout (`.opendash/` and `.pidash/` fallback)

The runner and CLI store per-workspace context, workpad snapshots, and
run-end hooks in `<workspace>/.opendash/` (and the machine-level context in
`~/.opendash/context.md` when no config-directory override is set).

- If `.opendash/` already exists, it is used as-is without copying from `.pidash/`.
- If only `.pidash/` exists, its contents are safely copied (via a sibling
  temp folder and atomic rename, preserving permissions and symlinks) into
  `.opendash/`, and `.pidash/` is left untouched so downgrading to an older
  runner still works.
- If neither exists, `.opendash/` is created.
- Both `.opendash/` and `.pidash/` are added to `.git/info/exclude` before
  copying so neither folder shows up in `git status`.

## Built-in engine

Each release ships the built-in agent engine — the open-source
[OpenAI Codex](https://github.com/openai/codex) (Apache-2.0), unmodified and
renamed `pidash-agent-engine` — pinned in `runner/ENGINE_VERSION`. It is
installed next to `pidash` in a directory per engine version and is **never
on `PATH`**:

| Installed with                         | Engine directory                                |
| -------------------------------------- | ----------------------------------------------- |
| `install.sh` / `pidash-installer.sh`   | `~/.local/lib/pidash/engine/<version>/`         |
| `install.ps1` / `pidash-installer.ps1` | `%USERPROFILE%\.local\bin\engine\<version>\`    |
| MSI                                    | `C:\Program Files\pidash\bin\engine\<version>\` |
| extracted archive                      | `engine/<version>/` beside `pidash`             |

The cargo-dist installers only install executables, so `install.sh` and
`install.ps1` have the new `pidash` place the engine first, before they let
cargo-dist's installer install `pidash` from the same verified archive:
`pidash engine install --from <dir>` verifies the release's Sigstore-signed
manifest, the archive's signed digest and its Open Dash Agent payload, and only
then places the engine directory. `pidash engine install` on its own
downloads the release at its tag and checks it the same way. `pidash update` does the same for the new release and installs its
`pidash` from that verified archive; any failed check leaves the active
install as it was (see `release/verify/README.md`).
After a bare `pidash-installer.sh` / `.ps1` install, run `pidash engine install` yourself. The MSI
installs the engine itself. `pidash engine path` prints the engine the daemon
would use.

The daemon looks for the engine at start. If it is missing, it checks again
every second and on status/chat requests, so an engine installed later by the
desktop or another installer becomes usable without a daemon restart. This
discovery does not require a cargo-dist install receipt. Once found, the
daemon keeps that path for its lifetime. Availability checks still validate
the file: removing it reports `engine_not_installed`, and restoring it clears
that reason without a restart or a switch to a different engine version.
`pidash update` installs the new release's engine version directory beside the
old one before replacing `pidash`, so runs in flight keep their binary. It
skips the download when the new release pins an engine version already
installed. If an installer-managed daemon starts without an engine, it
installs it in the background, retrying with backoff until it succeeds.
The daemon removes older engine versions once no run or chat turn is in
flight (and, on Linux, no process still executes a binary from them),
retrying cleanup every 10 minutes.

For development, point the daemon at another build in `config.toml`:

```toml
[engine]
binary = "~/src/codex/codex-rs/target/debug/codex"
```

### Using the engine

```bash
pidash auth login                      # signs in the daemon and the engine
pidash runner add --agent engine --project WEB [--working-dir <dir>]
pidash engine status                   # available / signed out / expiring / unavailable (reason)
pidash engine pause                    # this computer's engine takes no new work …
pidash engine resume                   # … until resumed
pidash login --engine                  # renew the engine's 14-day credential alone
pidash auth status                     # both credentials, expiry, engine sign-in state
pidash config set engine-task-root ~/pidash-tasks   # or `default`
```

- **Two credentials.** `pidash auth login` stores the daemon credential
  (one `mt_` token per workspace) and, when the server can serve the engine,
  the engine credential (`ec_`, 14 days from issue, one per computer). The
  engine credential can only fetch short-lived model tokens; the daemon holds
  those **in memory only**, refreshes them when under 60 s remain, and hands
  them to the engine through its auth helper `pidash __engine model-token`
  (over the local socket). Nothing short-lived is written to disk.
- **One sign-in.** There is no engine-only sign-out: `pidash auth logout`
  signs the daemon and the engine out together, and the next sign-in on
  either side signs both in again. The engine credential is renewed silently
  by a signed-in desktop app (from `never` and `signed_out` too), and on a
  computer with no app `pidash login --engine` renews it alone.
  Signing in as another account parks the previous account's machine
  identity (machine id + runner blocks, under
  `<config dir>/parked/<cloud>/<account>.toml`) and restores the new
  account's own, restarting the daemon — nothing is deleted
  (`.ai_design/desktop_unified_signin/design.md` §6.4).
- **An engine runner** is `[runner.agent] kind = "engine"` with no paths: the
  daemon supplies the engine binary, a private `CODEX_HOME` at
  `<data dir>/engine/<account>/codex-home` (never `~/.codex`) and the Codex
  config it writes there from the server's model profile (fetched at start,
  on every sign-in and every 15 minutes). The server names engine runners.
- **Folders.** Each project gets `<task root>/<workspace>/<project>/`, with a
  numeric suffix when that folder is taken or not empty — whether the engine
  is turned on from the CLI, the app (`EngineRunnerAdd`) or the web ("Add
  runner", machine control's `create_runner`). The task root defaults to
  `<data dir>/engine/workdirs`; changing it moves nothing.
- **Reconcile.** At start and every 10 minutes the daemon reads its dev
  machine from the server: engine blocks whose runner row was revoked
  ("Remove from project") are removed (their folders are kept), and live
  engine runner rows of this machine with no block are re-added with a newly
  allocated folder.
- **`pidash status`** and the IPC `Hello` / `EngineStatus` report the
  machine-level engine state, including whether the owner paused it and the
  server's automatic pause reason (cached from the machine session's welcome,
  the reconcile and `pidash engine pause` / `resume`, which go through the
  daemon when it runs). The daemon also reports its state to the server in the
  machine session's heartbeat (`engine_state`).
- **Local chat** (the app's "This computer" contact) runs on the daemon's own
  engine profile: a `Chat*` IPC request with no `runner` selector and an
  absolute `cwd` uses the engine binary, the account's `CODEX_HOME` and the
  engine credential, with no project runner and no busy flag shared with runs.
  It works with zero or many runners, and a folder inside any runner's working
  dir is refused. With a `runner` selector, chat runs on that runner as before.

### Where credentials are stored

```toml
[auth]
credentials_store = "auto"   # "auto" (default) | "keyring" | "file"
```

- `auto`: the OS keychain (macOS Keychain, Windows Credential Manager, the
  Secret Service on Linux) when it answers, else `config.toml` (0600).
  Plaintext tokens move into the keychain at the next `pidash auth login`.
- `keyring`: the keychain only; a write fails rather than falling back.
- `file`: `config.toml` (0600), as before.

This covers the daemon and engine credentials, not the per-runner refresh
tokens. `pidash doctor` reports which store is in use. `OPENDASH_KEYRING=off`
makes the keychain count as unavailable (containers, CI). On a headless Linux
server with no Secret Service, `auto` keeps the 0600 file.

## Auto-update

`pidash` keeps itself current. When the cloud announces a newer `latest_runner_version` in the welcome frame, the running daemon swaps the on-disk `pidash` binary in place. The currently-running process is **never disturbed** — it keeps its loaded copy until the next natural restart (`pidash restart`, host reboot, or a service-manager respawn after a crash). This gives you the Claude-Code-style "always current" experience without ever killing in-flight work.

The toggle lives in the General tab's **Daemon settings** card (`pidash tui` → `auto_update`). Default is **on**; press Enter to flip, then `[w]` to save. With auto-update off, the runner instead surfaces a yellow `⚠ Update v0.1.x available` advisory in the Connection card and on `pidash status`, and you apply updates manually:

```bash
pidash update --restart    # swap and restart the daemon in one shot
pidash update              # swap binary only; apply on the next restart
pidash update --check      # report whether an update is available
```

`pidash update` only works for binaries installed via cargo-dist installers such as `pidash-installer.sh`, `pidash-installer.ps1`, or the Windows MSI (it reads the cargo-dist install receipt). Source builds, zip-only installs, and `cargo install`'d binaries don't have a receipt and get a clear "reinstall via the installer if you want self-update" error.

### What the advisory states mean

| State                                                     | TUI / `pidash status`                                            |
| --------------------------------------------------------- | ---------------------------------------------------------------- |
| Running version ≥ `latest_announced` and ≥ `min_required` | nothing shown                                                    |
| Newer `latest_announced`, swap already on disk            | yellow `⚠ Restart to apply v0.1.x`                               |
| Newer `latest_announced`, auto-update on, swap pending    | yellow `⚠ Update v0.1.x pending swap`                            |
| Newer `latest_announced`, auto-update off                 | yellow `⚠ Update v0.1.x available — run pidash update --restart` |
| Running version below `min_required` (cloud-set floor)    | red `⛔ Update required: cloud floor v0.1.x`                     |

`min_required` is advisory in the current implementation — the daemon does not refuse new tasks below the floor. The red banner is the user-facing signal that they should act before the cloud bumps the wire-protocol floor and disconnects them.

### Announcing a release from the cloud

The Open Dash backend reads two optional environment variables and folds them into every session-create welcome response:

| Env var                 | Effect                                                                                    |
| ----------------------- | ----------------------------------------------------------------------------------------- |
| `LATEST_RUNNER_VERSION` | Drives the yellow "update available" advisory and triggers auto-swap on opted-in runners. |
| `MIN_RUNNER_VERSION`    | Drives the red "update required" advisory.                                                |

Stable runner releases set `LATEST_RUNNER_VERSION` in Cloud SSM automatically (`RELEASING.md` walks through tagging). Set `MIN_RUNNER_VERSION` manually only when you need to force a floor. Leave both unset to skip the announcement in non-Cloud environments.

## Reconnecting and deleted runners

When a runner can't reach Open Dash (connection refused, DNS failure, timeout, any 5xx, a proxy error page, or 429), the daemon retries with exponential backoff: 30 s, 1 m, 2 m, 4 m, up to a 5-minute cap, with ±20% jitter on every wait so runners don't all reconnect at once. The cap is deliberately short so CLI-only machines (no desktop app to kick them) recover within minutes after the cloud returns instead of hours. A server outage never removes a runner. `pidash status` shows why a runner is offline and when it will try again:

```
  laptop — DISCONNECTED project=WEB (server unreachable; next retry in 4m 12s; last connected 3h ago; 9 failed attempts)
```

These retry immediately and start the backoff over:

- waking the machine from sleep
- a network change (an interface comes up, a new IP)
- `pidash reconnect [<runner>]` (all runners when no name is given)
- `pidash restart`

If a runner was deleted in Open Dash while the daemon was offline, the server answers `runner_gone`. The daemon removes the runner locally once it gets 10 of those answers in a row over at least 5 minutes: it stops the runner, deletes the runner's data directory and removes its `[[runner]]` block from `config.toml`. The runner's working directory (your checkout) is never touched. While it is confirming, `pidash status` shows `laptop — DELETED in cloud (removing: 4/10)`. Any other answer, including any error, resets the count.

`pidash runner remove` (with or without `--local-only`) stops all of that runner's network activity at once; no restart is needed.

## Readiness

A runner counts as ready only after the daemon itself has checked it: the
agent binary starts and the provider is signed in, as seen by the installed
service. The service often has a shorter `PATH` and a different environment
than your terminal, so a check from your shell (`pidash doctor`) can pass
while the service still can't find the agent. `pidash status` shows each
runner's readiness:

```
  laptop — Idle project=WEB
    idle
    readiness: NOT READY
      ✗ claude: claude --version exited exit status: 127: …
```

A passing check expires when the runner goes offline, when its block in
`config.toml` changes, or after 15 minutes; the daemon then checks again by
itself once the runner is online. If a run fails because the provider
sign-in is missing or rejected, the runner stays not ready until you fix
the sign-in and recheck.

After fixing `PATH` (for example in your shell profile, which the service
reads when it starts an agent) or signing the provider in again, run:

```
pidash recheck [<runner>]
```

It runs the checks in the service right away and keeps the runner's
enrollment: no new sign-in, no new registration. It exits 2 while any
runner is not ready; `--json` prints the result for scripts.

## Design docs

See `.ai_design/implement_runner/`:

- `runner-design.md` — architecture + committed decisions
- `github-runner-architecture.md` — reference model (GHA self-hosted runner)
- `tui-design.md` — TUI shape + views

## Layout

```
runner/
├── Cargo.toml                # binary crate, edition 2024, MSRV 1.93
├── src/
│   ├── main.rs               # tokio entrypoint
│   ├── lib.rs                # module root
│   ├── cli/                  # clap subcommands: configure / install / uninstall / start / stop / restart / status / tui / doctor / remove / rotate / issue / comment / state / workspace / __run (hidden)
│   ├── daemon/               # supervisor + state machine
│   ├── cloud/                # WS client, message schemas, registration HTTP
│   ├── codex/                # app-server subprocess + JSON-RPC bridge
│   ├── claude_code/          # `claude --print` stream-json subprocess + bridge
│   ├── cursor_agent/         # `cursor-agent --print` stream-json subprocess + bridge
│   ├── openclaw/             # `acpx ... openclaw exec` ACP (JSON-RPC) subprocess + bridge
│   ├── agent/                # agent-agnostic bridge abstraction over the above
│   ├── workspace/            # working_dir resolution + `git clone` on first task
│   ├── approval/             # policy engine + first-writer-wins router
│   ├── ipc/                  # local IPC between daemon and TUI/CLI
│   ├── history/              # JSONL per-run transcripts + recent-runs index
│   ├── service/              # systemd / launchd / Windows scheduled-task setup
│   ├── tui/                  # Ratatui app + views (Status / Runs / Config / Approvals)
│   ├── config/               # TOML config + credential files (0600)
│   └── util/                 # paths, logging, backoff, signal handling
└── tests/                    # integration tests
```

## Development commands

```bash
cargo build                                  # debug build
cargo test                                   # unit + integration tests
cargo check                                  # quick type-check
cargo clippy -- -D warnings                  # lint
```

From a debug build, substitute `./target/debug/pidash` for `pidash` in any of the commands above.

## Runtime paths and environment variables

- Config: platform config directory for `pidash` (override with `OPENDASH_CONFIG_DIR`)
- Data / logs: platform data directory for `pidash` (override with `OPENDASH_DATA_DIR`)
- Runtime dir: platform runtime directory for local IPC and the PID file
- Logging / containment / keychain: `OPENDASH_LOG`, `OPENDASH_CONTAINMENT`, `OPENDASH_KEYRING`
- Direct CLI overrides (when not using `config.toml`): `OPENDASH_API_URL`, `OPENDASH_WORKSPACE_SLUG`, `OPENDASH_TOKEN`
- Agent run context (set by the runner for spawned agents): `OPENDASH_RUN_ID`, `OPENDASH_ISSUE_IDENTIFIER`, `OPENDASH_PROJECT`, `OPENDASH_AGENT_NAME`
- Installer overrides (`install.sh` / `install.ps1`): `OPENDASH_INSTALL_DIR`, `OPENDASH_URL`, `OPENDASH_RELEASE_DOWNLOAD_URL`

> **Removed in runner `0.1.44`:** the older `PIDASH_*` environment variables no longer work and are ignored. Starting the runner or CLI with a `PIDASH_*` variable set and no `OPENDASH_*` twin prints a one-line warning naming the new variable. Re-running the installer or `opendash update` automatically rewrites `PIDASH_CONFIG_DIR` / `PIDASH_DATA_DIR` in existing systemd units and launchd plists to `OPENDASH_*`.

On Unix-like systems, secrets on disk are written with `0600` and the IPC socket is also `0600`. On Windows, files are stored under the user's profile directories and daemon IPC uses a local named pipe.

## Protocol

Wire version is `4` — bumped on incompatible shape changes. See `src/cloud/protocol.rs` for the exhaustive schema (including the v3→v4 move from WebSocket to per-runner HTTPS long-poll). The runner authenticates to the cloud with a per-runner access token issued from a refresh-token pair; the cloud echoes an accepted `protocol_version` and may include optional `latest_runner_version` / `min_runner_version` advisories in the `welcome` payload (consumed by the auto-update path).

## Test strategy

- **Unit:** `cargo test` — deterministic table-driven tests for protocol serde, approval policy, reconnect backoff, workspace resolve, config roundtrip.
- **Integration:** `tests/protocol_roundtrip.rs` — every client/server variant round-trips; router state machine invariants.
- **Manual QA** (per release): macOS arm64/x64 + Linux x64 + Windows x64 -> first-run `configure` -> `install` -> `start` -> TUI shows connected -> synthetic run via `/api/runners/runs/` -> approval prompt -> decision.

## Release

Managed by `cargo-dist` (see `dist-workspace.toml` + `.github/workflows/release.yml`). Pushing a SemVer tag (e.g. `v0.1.0`) triggers the workflow, which builds binaries for macOS arm64/x64, Linux arm64/x64, and Windows x64, generates shell, PowerShell, and MSI installers, and publishes everything to a GitHub Release.

To cut a release:

```bash
# bump version in runner/Cargo.toml, commit, then:
git tag v0.1.0
git push origin v0.1.0
```

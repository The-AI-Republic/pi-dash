# 15 — Releasing

Open Dash has two independent release streams:

1. **Runner** (`pidash` binary) — versioned, tag-driven, packaged by cargo-dist. **External contract** with installed users.
2. **Platform** (`web_new` + Rust API + `live`) — internal versioning; cloud and self-host follow their own paths.

## Runner releases

### Tooling

- `cargo-dist` — orchestrates the build matrix and packaging. Config in `dist-workspace.toml`.
- `.github/workflows/release.yml` — the GitHub Actions workflow, started by hand with the tag to create and a commit on `main`; it goes through the publication gate (`.github/publication-gate/README.md`).
- `runner/install.sh` / `runner/install.ps1` — opinionated wrapper installers (do auto-auth after install). The release workflow stamps each with its tag and the SHA-256 of the assets it installs (`runner/scripts/pin_install_wrappers.py`); the copies in the source tree refuse to run. They verify the archive against those digests, have the new `pidash` verify the signed manifest and the Open Dash Agent payload (`pidash engine install --from`), and only then run the cargo-dist installer on the verified local copy.
- The bare cargo-dist installers (`pidash-installer.sh`, `pidash-installer.ps1`, MSI) are also published. The 0.22 shell and PowerShell installers do not check the archive they download, so the wrappers are the supported entry points (they skip auto-auth when there is no terminal).

### Build matrix

Each tagged release produces binaries for:

- macOS arm64 (Apple Silicon)
- macOS x86_64 (Intel)
- Linux arm64
- Linux x86_64
- Windows x86_64 (zip + MSI)

Plus shell, PowerShell, and MSI installer scripts.

### Tag & ship

```bash
# Bump runner/Cargo.toml to X.Y.Z and merge that to main, then:
gh workflow run Release --ref main -f tag=opendash-vX.Y.Z -f sha="$(git rev-parse origin/main)"
```

The workflow builds, finishes and scans the candidate. After a release owner approves the `release-publisher` environment, the publisher creates the tags and publishes the scanned files to GitHub Releases. Do not push release tags yourself: the tag ruleset refuses them, and no workflow starts on a tag push.

### Dual tags (from 0.1.39)

Every runner release is published under **two tags at the same commit**, both titled "Open Dash runner vX.Y.Z", as **two release lines** (rename design §5 "P2, rev 5"):

| Tag               | For                                                                                                                                                                          | Commands in the package     |
| ----------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------- |
| `opendash-vX.Y.Z` | New installs. Every install link (site, READMEs, docs) points here. Installing it where a `pidash` install is replaces that install with `opendash`.                     | `opendash`                  |
| `pidash-vX.Y.Z`   | Runners already installed. Up to 0.1.38 their updater only fetches `pidash-v<version>`, so dropping this tag strands them for good.                                         | `pidash` and `opendash`     |

The `tag` input may name either one; the workflow derives the other and refuses to run if either already exists. cargo-dist builds the `pidash` line: the `pidash-<target>` archives (both commands), `pidash-installer.*` and the MSI. `runner/scripts/make_opendash_line.py` derives the `opendash` line from them: `opendash-<target>` archives without `pidash` and `opendash-installer.*` (cargo-dist's installers with the app name, tag, archive names, binary list, receipt and install-dir variable rewritten by fixed rules; a rule that stops matching fails the release). The `opendash` line has no MSI yet. Each tag also gets its own `install.sh` / `install.ps1` (stamped with its tag and line) and its own signed manifest (which names its tag; a runner refuses a manifest whose tag is not the one it downloaded from) with its Sigstore bundle. The `pidash` tag's manifest is `release-manifest.json`; the `opendash` tag's is **`opendash-release-manifest.json`**, because runners 0.1.39–0.1.40 ask `opendash-v` for `release-manifest.json` first and fall back to `pidash-v` only on a 404 — under the old name they would find a manifest without their `pidash-<target>` archive and refuse to update. The publication scan covers both sets.

The `pidash-v` release is GitHub's **Latest**. cargo-dist's updater (`axoupdater`, used by `pidash update` and auto-update to find the newest version) asks `/releases/latest` first and parses only `pidash-v` tags; with an `opendash-v` release as Latest it would fall back to paging the whole release list on every check. `/releases/latest/download/...` links keep working for the same reason.

A `pidash` install (runners from 0.1.39) asks `opendash-v<version>` for `release-manifest.json` and, getting a 404 there from rev 5 on, updates from `pidash-v<version>`. An `opendash` install updates from `opendash-v<version>` only; its updater, run for app `opendash`, skips the "Latest" `pidash-v` release (it has no `opendash-installer`) and lists the releases for the newest `opendash-v` one. Keep publishing both tags until no supported runner predates 0.1.39; stopping is a deliberate change to the release workflow and to `docs/rename/frozen-identifiers.md` (C2).

The publisher creates `pidash-v` first, then `opendash-v`, so a run that fails halfway leaves installed runners working. Each line's bare installer (`pidash-installer.*`, `opendash-installer.*`) downloads from its own tag; the stamped `install.sh` / `install.ps1` hand it a verified local copy instead. A re-run after a failed upload replaces the private draft it left behind.

Deploy order: the site's install links (`apps/web_new/src/shared/lib/runnerRelease.ts`) name the new `opendash-v` tag as soon as they merge, so publish the runner release before the next web deploy.

### Verifying a release

Every runner and platform release carries `release-manifest.json` and its Sigstore bundle, signed by that family's release workflow on `main`. `release/verify/README.md` explains how to check a download, with a container or with cosign alone.

### Prereleases

Tags with a SemVer suffix (`-rc.1`, `-alpha.1`, `-beta.1`) are deliberately **excluded** from `/releases/latest/`. The public install one-liners always serve the last stable release. To install a prerelease, use the tag-pinned URL:

```bash
curl --proto '=https' --tlsv1.2 -LsSf \
  https://github.com/The-AI-Republic/pi-dash/releases/download/opendash-vX.Y.Z-rc.1/install.sh | sh
```

### Announce the release to runners

The Rust backend reads two env vars and folds them into every `welcome` session response (see [08 — Cloud ↔ runner protocol](./08-cloud-runner-protocol.md)):

| Env var                 | Effect                                                                                                       |
| ----------------------- | ------------------------------------------------------------------------------------------------------------ |
| `LATEST_RUNNER_VERSION` | Drives the yellow "update available" advisory. With auto-update on (default), triggers in-place binary swap. |
| `MIN_RUNNER_VERSION`    | Drives the red "update required" advisory.                                                                   |

For stable runner releases, `.github/workflows/release.yml` automatically writes the release version to `/pidash/config/test/LATEST_RUNNER_VERSION` and `/pidash/config/prod/LATEST_RUNNER_VERSION` in SSM. It does **not** restart or redeploy the API; running containers pick up the value on their next normal restart/deploy. Leave `MIN_RUNNER_VERSION` alone unless you're forcing a floor (e.g. shedding an EOL wire version). Runners with auto-update disabled see a `pidash update --restart` hint so they can install and apply the release in one command.

For self-hosted or non-Cloud environments, leave both unset to skip the announcement entirely.

### In-place updates

`pidash` swaps its on-disk binary while running; the **running process is never disturbed**. The new binary takes effect on the next natural restart (`pidash restart`, host reboot, service-manager respawn after crash).

`pidash update --restart` swaps the binary and restarts the daemon in one command. `pidash update` without `--restart` only swaps the binary.

`pidash update` only works for installs done via cargo-dist installers (they leave a receipt). Source builds and `cargo install` builds get a clear "reinstall via the installer if you want self-update" error.

## Platform releases (`web_new` + Rust API)

The OSS platform (this repo) uses standard SemVer in `package.json` (currently `1.3.0`). The cut process is intentionally lightweight — see `RELEASING.md` at the repo root for the current procedure.

### Open Dash Cloud (`private-pi-dash`)

The hosted Cloud overlay lives in a separate repo. Its release tags are **date-based**: `vYYYY.M.D` (no zero-pad), starting from 2026-05-24. Prior cloud releases used SemVer. This OSS repo does not produce those tags.

## Versioning summary

| Component                       | Scheme                                                                                                  | Where tag lives                   |
| ------------------------------- | ------------------------------------------------------------------------------------------------------- | --------------------------------- |
| Runner (`pidash`)               | SemVer, published as both `opendash-vX.Y.Z` and `pidash-vX.Y.Z` (see [Dual tags](#dual-tags-from-0139)) | This repo                         |
| Runner wire protocol            | Integer (currently `4`)                                                                                 | `runner/src/cloud/protocol.rs`    |
| Platform (`web_new` + Rust API) | SemVer, root `package.json`                                                                             | This repo                         |
| Cloud overlay                   | Date tags `vYYYY.M.D`                                                                                   | `private-pi-dash` (separate repo) |

## Where to read next

- `RELEASING.md` at the repo root — current platform release procedure
- `runner/README.md` — install one-liners, version pinning recipes, advisory states
- [08 — Cloud ↔ runner protocol](./08-cloud-runner-protocol.md) — how the version advisories propagate

# Rename Pi Dash → Open Dash

Status: **draft for review, rev 2** (rev 1 reviewed 2026-12-04: one fact-check pass and one soundness pass against OSS `origin/main` 4ddca9d and private `main`; confirmed issues fixed here, see Appendix B). Rev 3 (2026-12-15) amends C11 only: prompts name the CLI by runner version. Rev 4 (2026-12-16) adds P6 (§5): the internal names frozen in §2.3 are renamed after all, each through a dual-name period; where P6 and an earlier section disagree, P6 wins. Rev 5 (2026-12-17) replaces P2 (§5 "P2, rev 5"): the release package carries the commands (`opendash-v*` → `opendash`; `pidash-v*` → `pidash` and `opendash`) instead of installers adding an `opendash` alias beside `pidash`; where rev 5 and an earlier section disagree, rev 5 wins.
Scope: OSS `The-AI-Republic/pi-dash` and private `The-AI-Republic/private-pi-dash`.
Analysis and plan only — no code yet.

## 1. Goal and rules

Rename the product, and the code that will survive, from **Pi Dash** to **Open Dash** in both repos, **without changing anything prod, self-hosters or installed clients depend on**.

1. **People read "Open Dash".** UI, docs, store listings, help text, emails.
2. **Anything another running thing depends on is frozen**: names on the wire, stored in rows or on users' machines, baked into installed clients, or used by prod/self-host infra (§2.3). Where a frozen name is something users type (the CLI), the new name is **added beside it, permanently**.
3. **The code rename changes identifiers, never string literals.** P4 renames Cargo package names and npm package names only. A string literal changes only in the text phases (P3, P5) and only through a reviewed list. This makes an incomplete frozen list fail safe instead of breaking prod.
4. **Accept before emit, and never assume a client's version.** Nothing emits a new name until every consumer — including runners and apps installed months ago — accepts it. Names whose only consumers are agents and scripts (`PIDASH_*` env vars) never switch. The CLI name in server-composed prompts is the one exception: it is chosen per executing runner version (C11, rev 3), so it never names a command the runner may lack.

### Non-goals

- **Code being deleted soon** (§3, excluded): Python backend and the old frontend stay "Pi Dash" until deleted.
- Renaming prod or self-host infra, stored data, migration history, or historical text (`.ai_design/`, issue identifiers, changelogs).
- Renaming the OSS GitHub repo (§5 P5, §2.3 R1).
- Switching the CLI name used in skills or env vars to `opendash` (rev 1's P6 is dropped). Server-composed prompts do switch, by runner version only (C11, rev 3).

## 2. Findings

### 2.1 Size

| Repo | Files mentioning the name | Mentions | Paths with the name |
|---|---|---|---|
| OSS (whole repo) | ~12.3k | ~67k | ~1,400 |
| OSS in scope (§3) | ~7.1k | ~44k | ~53 |
| private (whole repo) | 584 | ~9.4k | 165 |

In scope, by area: `rust-api/` ~2.1k files / 28k mentions (≈10.8k crate imports `pidash_db`, `pidash_services`, …; ≈4.9k issue-key refs); `apps/web_new` ~4.5k / 9.4k (≈4.5k copyright headers; 2,162 `@pidash/*` imports); `runner/` ~180 / 3.7k; `packages/{kit,api-client}` ~315 / 460; `desktop/` + `pidash-ipc/` ~45 / 700.

### 2.2 Spelling variants

`pidash` · `Pi Dash` (also `pi dash`, `Pi-Dash`, `Pidash`) · `pi_dash` · `PIDASH` / `PI_DASH` · `@pidash/` / `@pi-dash/` · `pi-dash` · `PiDash` / `piDash`. Target forms in §4.

### 2.3 Frozen names (contracts)

Every row is a string that crosses a process, machine, storage or version boundary. "Frozen" means no rename PR changes it; `rename-guard` (§6.3) enforces it. Evidence is `file:line` on `origin/main`.

**A. Server ↔ clients on the wire**

| # | String | Where | Why frozen |
|---|---|---|---|
| A1 | Job names `pi_dash.bgtasks.*`, `pi_dash.license.bgtasks.*` (~64) | `rust-api/crates/jobs`, `services`; the cloud edition's MCP and platform code | Stored in the Postgres job table `rust_job_queue` (no broker, `jobs/src/worker.rs:4-10`). During a rolling deploy a row written by an old pod and claimed by a new worker fails with `unknown task <name>` (`worker.rs:218-235`). Also diffed by `contract-tests/parity/job_inventory.py`. |
| A2 | `iss "pi-dash-cloud"` | `rust-api/crates/auth/src/jwt.rs:27,163`; `services/src/runner_enroll/tokens.rs:312` | Runner access tokens (≈1 h), minted and verified by rust-api. A rename rejects tokens in flight during the deploy (runners refresh, but it's a needless blip). |
| A3 | `aud "pi-dash"` (default of `PLATFORM_IOS_AUDIENCE`) | Cloud edition platform-federation code and config | iOS platform-federation token audience; the issuer side is outside these repos. |
| A4 | Cookies `pidash_access`, `pidash_refresh` | Cloud edition (names are configurable) | Live browser sessions. |
| A5 | Header `X-Pi-Dash-Run-Id` | `runner/src/api_client.rs:112`; `rust-api/.../v1_projects/handlers_project.rs:3454` | Sent by every installed runner; run lock. |
| A6 | Header `x-pi-dash-skip-immediate-dispatch` | `rust-api/.../app_issues/handlers_core.rs:232` | No in-repo caller; callers may be external. |
| A7 | ~~Webhook headers `X-Pi Dash-Event`, `X-Pi Dash-Delivery`, `X-Pi Dash-Signature`~~ (retired 2026-12-15) | `rust-api/crates/jobs/src/tasks_webhooks/webhook_send.rs` | Was: users' webhook receivers match them. The names were invalid HTTP (space), so receivers never got them or the body; replaced by `X-Open-Dash-*`. |
| A8 | Done-signal fence ```` ```pi-dash-done ```` | `rust-api/crates/types/src/orchestration/done_signal.rs:69` | Server parses it from agent output; prompts and agents emit it. |
| A9 | MCP tool names `pidash_*` (31), `serverInfo.name "pidash-cloud"` | Cloud edition MCP server | Claude.ai connector and users' MCP configs. |
| A10 | API-key prefix `pi_dash_api_`; webhook secret prefix `pi_dash_wh_` | minted at `app_integrations/handlers_github_ws.rs:1266`, `auth_oauth/device_flow.rs:1397`, `db/.../models_webhook.rs:90`; **checked** by the cloud edition's MCP OAuth | MCP OAuth userinfo refuses tokens without the prefix; changing the minting side alone breaks MCP sign-in for new keys. |
| A11 | Wire values: `RunErrorSource` `pidash_runner`/`pidash_cloud` (serde snake_case of the variant name), error code `pidash_agent_not_editable`, reserved slugs `pi-dash-{pro,ultimate,enterprise}` | `types/src/runner_runs/diagnostics.rs:304-318`; `api/src/runner_enroll/delete_cmds.rs:1513`; `types/src/license/serializers_workspace.rs:121` | Old desktop builds bundle their own web_new. **Renaming the Rust variant changes the serialized value** — variant renames are forbidden in P4 (rule 3 covers it). |
| A12 | Session key `pidash_client` | `rust-api/.../auth_oauth/handoff.rs:55`; `assistant/agent_profile.rs:106` | Stored in live sessions; distinguishes desktop from browser sessions. |
| A13 | Prometheus metrics `pi_dash_runner_*`, `pi_dash_runs_*`, `pi_dash_approvals_pending` | `rust-api/.../runner_runs/metrics.rs:147-177` | External scrapers/dashboards. |
| A14 | User agents `pidash/<v>`, `pidash-cli/<v>`, `pi-dash-github-sync`, `pi-dash-gitlab-sync`, `pi-dash-github-app`; Codex originator `pidash-cloud` | `runner/src/cloud/http.rs:174`; `api_client.rs:244`; `db/.../queries_github.rs:263`; cloud edition config | Low risk; frozen to avoid surprises with third-party allowlists. |

**B. Stored data**

| # | String | Where | Why frozen |
|---|---|---|---|
| B1 | Migration history tables: `pidash_schema_migrations` and the cloud edition's equivalent | `rust-api/crates/migration/src/lib.rs:45`; cloud edition migrator | **Critical.** Renaming makes the migrator see no history and re-apply the baseline. |
| B2 | Bot username `pi_dash_agent` | `services/src/domain/identity.rs:673` | Bot is looked up by username; a rename creates a second bot. |
| B3 | `pidash_sample` | `services/src/runner_runs/sample.rs:33` | Stored in `issues.external_source`, used as a filter. |
| B4 | `"Issued by pidash auth login (device-code flow)."` | `db/src/auth_oauth/models.rs:375`; filter at `services/src/domain/tokens.rs:413` | Stored in `api_tokens.description` and matched; a text edit orphans every existing CLI token. |
| B5 | `PI_DASH_COMMUNITY` | `db/src/license/models.rs:73,104` | Stored edition value. |
| B6 | `new_at_pi_dash` | `services/src/app_workspace/models_prefs.rs:170`; `packages/api-client/src/contracts/home.ts:79` | Stored widget key in preference rows. |
| B7 | Prompt section key `pidash-cli` (file `services/src/prompting/sections/pidash-cli.md`) | `prompt_section_override.section_key` rows | Renaming the file/key orphans users' overrides. Users' override bodies also contain `pidash …` commands, which code cannot rewrite. |
| B8 | Brand text already stored: bot display name "Pi Dash Bot", comment `speaker_label "Pi Dash"`, seed data | `identity.rs:678-685`, `lifecycle.rs:406`, `seeds_data/*.json` | Changing constants does not change existing rows. Policy in §6.5. Since #3706 / #3719 the code writes the new names; what stays frozen is the migrations' old-name constants and reverse-script SQL (`docs/rename/frozen-identifiers.md` B8). |

**C. Runner and CLI on users' machines**

| # | String | Where | Why frozen |
|---|---|---|---|
| C1 | Cargo package and binary `pidash`; axoupdater app name; release archives `pidash-<target>.*`, `pidash-installer.sh`/`.ps1` | `runner/Cargo.toml`, `runner/src/cli/update.rs:128`, `dist-workspace.toml` | `pidash update` and installers of every installed version look these up. Rev 5: frozen for the `pidash` line, whose archive now also contains `opendash`; the `opendash` line gets its own names (§5 "P2, rev 5"). |
| C2 | Release tag `pidash-v<ver>` | `runner/src/release.rs:66`; `pidash_agent/install.rs:37`; `web_new/src/shared/lib/runnerRelease.ts:11` | Installed runners build download URLs from it. |
| C3 | Engine `pidash-agent-engine[.exe]`, `engine/<ver>/` and `lib/pidash/engine` layout | `dist-workspace.toml`; `runner/src/pidash_agent`; `runner/wix/main.wxs:174` | Installed runners and desktop builds locate it. |
| C4 | Release signer identity `https://github.com/The-AI-Republic/pi-dash/.github/workflows/release.yml@refs/heads/main`, i.e. repo name from `CARGO_PKG_REPOSITORY` **and** the workflow file name `release.yml` | `runner/src/release.rs:56-73,182`; `release/verify/` | Installed runners accept only releases signed by exactly this identity. A repo rename or renaming `release.yml` makes every installed runner reject all future updates. |
| C5 | `ProjectDirs("so","pidash","pidash")` config/data dirs; `~/.pidash/` (machine `context.md`, default working dir) | `runner/src/util/paths.rs:8-10,78,166`; `desktop/src-tauri/src/daemon.rs:69` | Moving them loses config and credentials. |
| C6 | Keyring service `pidash` | `runner/src/config/secrets.rs:43` | Stored credentials. |
| C7 | Services: systemd `pidash.service`, launchd `so.pidash.daemon`, Windows task `PiDash` | `service/systemd.rs:9`, `service/launchd.rs:8`, `service/windows.rs:7` | A new name means a second daemon next to the old one. |
| C8 | IPC: `pidash.sock`, `\\.\pipe\pidash-<id>` | `pidash-ipc/src/lib.rs:43` | Desktop ↔ bundled runner across versions. |
| C9 | MSI `Name='pidash'`, `UpgradeCode` | `runner/wix/main.wxs:74-75` | Windows upgrade identity. |
| C10 | `PIDASH_*` env vars (28 read by the runner; agent-facing `PIDASH_ISSUE_IDENTIFIER`, `PIDASH_RUN_ID`, `PIDASH_PROJECT`, `PIDASH_WORKSPACE_SLUG`, `PIDASH_TOKEN`, `PIDASH_API_URL`, `PIDASH_AGENT_*`, `PIDASH_RUNNER_EXE`) | `runner/src` | Users' env, systemd units (`systemd.rs:60-80`), desktop spawn (`pidash_cli.rs:739`), agents, skills, users' prompt overrides. **No `OPENDASH_*` aliases** (§5 P2). |
| C11 | CLI name in prompts | `rust-api/crates/services/src/prompting/sections/` (`{{ cli }}`), `prompting/cli.rs` | Agents on runners of any version execute it. **Rev 3 (2026-12-15): named by runner version**: runners >= 0.1.38 get `opendash`, older or unknown versions get `pidash`. The prompt is rendered twice at creation; the assign frame picks the render once the runner is known. Runner-side text (chat guidance, `pidash docs`, help) keeps `pidash`. |
| C12 | `.pidash/workpad.md`, `.pidash/context.md` in repos | runner, prompts | Agents' working trees. |
| C13 | Codex config `model_provider = "pidash"` | `runner/src/pidash_agent/codex_config.rs:130` | Written into users' Codex config. |
| C14 | Shell profile markers `"Added by Pi Dash Desktop"`, `__PIDASH_PATH_BEGIN__`/`__PIDASH_PATH_END__` | `desktop/src-tauri/src/pidash_cli.rs:306,404`; `setup.rs:44-46` | Written into users' `.profile`/`.zshrc`/`.bashrc` and used to detect an existing block. **Looks like visible text but is a parse marker** — changing it in P3 gives every user a second PATH block. |

**D. Desktop and mobile apps**

| # | String | Where | Why frozen |
|---|---|---|---|
| D1 | Tauri `productName "Pi Dash"` (and "Pi Dash Test") | `desktop/src-tauri/tauri.conf.json:3`; cloud edition test config | Tauri derives the Windows MSI upgrade code (not pinned here) and the NSIS install folder/uninstall key from it, and Linux deb package names; the cloud edition's desktop and Mac App Store release workflows hardcode `"Pi Dash.app"`. Changing it installs a second app on Windows/Linux and breaks releases. Visible name changes go elsewhere (§5 P3). |
| D2 | Identifiers `com.airepublic.pidash.oss`, `com.airepublic.pidash`, `com.airepublic.pidash.test`; `PiDash.entitlements`; MSIX `Identity Name="AIRepublic.PiDash"`, `Application Id="PiDash"`, `uap:Protocol Name="pidash"` | `desktop/` in both repos, including the cloud edition's Store manifest | Store listings, signing, keychain, data dir. |
| D3 | Desktop binary `pi-dash-desktop` (`[[bin]]` and Tauri main binary) | `desktop/src-tauri/Cargo.toml:13`; the cloud edition's MSIX packaging | MSIX packaging and installed exe name. |
| D4 | Deep-link scheme `pidash://` (desktop, mobile), `pidash://auth/callback` | `tauri.conf.json:47`; mobile app config; cloud OAuth redirect config | OS registration by installed apps; OAuth redirect allowlists. |
| D5 | Updater manifest on `pidash.airepublic.com`; the desktop release bucket | Cloud edition desktop config | Installed apps' update channel. |
| D6 | Build-time env `PIDASH_DESKTOP_SESSION_REFRESH_PATH`, `PIDASH_DESKTOP_CSP_CONNECT_SRC` (read via `option_env!`) | `desktop/src-tauri/src/main.rs:522,558`; the cloud edition's desktop release workflow | A rename on one side compiles fine and silently disables session refresh / blocks S3. |
| D7 | Mobile `bundleIdentifier`/`package` `com.airepublic.pidash`, slug `pidash-mobile`, `scheme` | Mobile app config (cloud edition) | Store identity. |
| D8 | Mobile SecureStore keys `pidash.access_token`, `pidash.refresh_token`, `pidash.selected_workspace_id`, `pidash.preference.*` | Mobile app session and state stores (cloud edition) | Renaming signs out every installed app. |
| D9 | web_new storage: IndexedDB `pidash-web-new`, stores `pidash.web`/`pidash.desktop`, localStorage keys `pidash:*`, `pidash-builtin`, `pidash-install-log` | `apps/web_new/src/core/platform/storage.ts:91`, `web.ts:124`, `tauri.ts:1019` | Users' saved state. |

**E. Prod infra (private)**

| # | String | Where | Why frozen |
|---|---|---|---|
| E1 | Binaries inside images: `pidash-api`, `pidash-cloud`, `pidash-migrate` | `rust-api/bin/*`; the cloud edition's image and prod compose | Prod compose runs them by name. |
| E2 | Prod compose project, container registry repositories and CI runner group names | Cloud edition deployment config | Prod. The exact names are listed in the private repository. |
| E3 | Secret-store config paths; env keys `PIDASH_*`/`PI_DASH_*` (`PIDASH_CONFIG_ENV_KEYS`, `PIDASH_EDITION_MODULE`, `PIDASH_BEAT_ONLY`, `PI_DASH_URL`, …) | config registry; OSS `release.yml:677`; cloud edition deployment config | Prod config. |
| E4 | Domains `pidash.airepublic.com`, `apipidash.airepublic.com`; the desktop release bucket and `pi-dash-marketing` (image URLs in email templates) | everywhere; `rust-api/templates/emails/` | Users, OAuth, CORS, updater, already-sent emails. Buckets cannot be renamed. |

**F. Self-hosted installs (OSS `deployments/`)**

| # | String | Where | Why frozen |
|---|---|---|---|
| F1 | `SERVICE_FOLDER=pi-dash-app` (= compose project name = data volume prefix `pi-dash-app_*`); `pi_dash.env` | `deployments/cli/community/install.sh:5,18` | Renaming gives self-hosters an empty database on upgrade / loses their secrets file. |
| F2 | AIO compose `name: pi-dash-aio`; service names `pi-dash-db`, `pi-dash-redis`, …; default DB name/user `pi-dash` | `deployments/aio/community/docker-compose.yml:33`; `deployments/cli/community/docker-compose.yml` | Volumes, hostnames and existing databases. |
| F3 | Docker Hub images `airepublic/pi-dash-{api,web-new,live,proxy}`; `@PI_DASH_*@` pin placeholders; release asset names the installers download | `deployments/`, release workflows | Installed self-hosts pull these on upgrade. |

**G. Agents, skills, plugins, CI**

| # | String | Where | Why frozen |
|---|---|---|---|
| G1 | Skill name `pidash` (`skill/pidash/SKILL.md`, install path `~/.claude/skills/pidash`); plugin `name: "pidash"`; `pi-dash-skill` installer `REPO` and `skills/codex/pidash` folder | `skill/install.mjs:24`; the cloud edition's plugin manifests; the `pi-dash-skill` installer | Renaming installs a second skill beside the old one. |
| G2 | Workflow file names and job IDs (required checks); in particular `.github/workflows/release.yml` (C4) | `.github/workflows/` both repos | Branch protection matches check names; C4 matches the file name. |

### 2.4 Parity suites compare visible text against code being deleted

- **Rust ↔ Django contract tests** (`rust-api/contract-tests/`, ~31 `rust-api-contract*` workflows; Django is the default oracle when `PIDASH_CONTRACT_BACKEND` is unset, `_harness/diffs.py:44-69`) compare bytes, including emails, errors and rendered prompts.
- **web_new parity e2e** (`apps/web_new/e2e/parity/`) compares against the old frontend.

⇒ Server-side visible text and parity-asserted UI text change **after** the Django oracle and the old frontend are deleted (§5 P5). No equivalence helper (rev 1's normalizer is dropped).

### 2.5 Facts the plan relies on

- web_new centralizes the brand in `apps/web_new/src/features/instance/brand.ts:9` (`PRODUCT_NAME`).
- web_new's only workspace deps are `@pidash/api-client` and `@pidash/kit` (`apps/web_new/package.json:47-48`); `check-boundaries.mjs` bans `@pi-dash/*`.
- `rust-cloud` depends on OSS Rust only through `pidash-sdk` at `OSS_PIN`. **But** private CI, the desktop and Mac App Store release workflows (`OSS_REF: main`) and the cloud web image build (`pnpm --filter @pidash/kit build`) build against OSS **main HEAD**, so they break the moment an OSS rename merges, not when the pin moves. Private CI already supports pointing `OSS_REF` at a branch.
- private `ee-overlay/apps/web_new` imports `@pidash/api-client` and the Vite alias `@pidash/edition` (driven by `PIDASH_EDITION_MODULE`).
- private `apps/mobile` uses its own `@pi-dash/types` alias to a vendored copy.
- `min_runner_version` is **advisory only** (server echoes it, `runner_open.rs:1529-1535`; runner shows a banner, `supervisor.rs:3129-3137`). The server does store each runner's version (`runner.runner_version`). The plan no longer depends on either.
- Rust binaries already pin their names with `[[bin]]` (`rust-api/bin/pidash-api/Cargo.toml:8-10` → `pidash-api`; `desktop/src-tauri/Cargo.toml:12-14` → `pi-dash-desktop`), so package renames do not change binary names. Private `pidash-migrate` (package = binary) needs an explicit `[[bin]]` added before its package is renamed.
- Two copyright header variants in scope: `Copyright (c) Pi Dash contributors` (~4.8k files) and `Copyright (c) 2023-present Pi Dash Software, Inc. and contributors` (~313 files, e.g. `desktop/src-tauri/src/main.rs:1`). §9.

## 3. Scope

### In scope

**OSS:** `rust-api/` (except `contract-tests/`), `runner/`, `pidash-ipc/`, `desktop/`, `apps/web_new/`, `packages/kit/`, `packages/api-client/`, `apps/proxy/`, `docs/`, `skill/` (prose only, G1), root `README*.md`, `AGENTS.md`, `CONTRIBUTING.md`, `RELEASING.md`, `SECURITY.md`, `setup.sh`, root `Cargo.toml`, `package.json`, logos (`pi-symbol-*.svg`, `images/`). `deployments/` and `.github/`: **docs and comments only** (E, F, G2).

**Private:** `rust-cloud/`, `ee-overlay/apps/web_new/`, `desktop/`, `apps/mobile/`, `plugins/` (prose only), `docker/`, root docs. `deployments/` and `.github/`: docs and comments only, plus the P4 lockstep edits (§5).

### Excluded

| What | Why |
|---|---|
| OSS `apps/api`, `apps/web`, `apps/space`, `apps/admin`, `apps/live`, `packages/{ui,propel,editor,utils,services,types,constants,i18n,hooks,shared-state,decorators,logger,codemods,tailwind-config,typescript-config}` | Deleted soon (Q1). |
| Private `pi_dash_cloud/`, `pi_dash_cloud.egg-info/`, `ee-overlay/apps/{api,web,admin}`, `ee-overlay/packages/` | Deleted soon. |
| OSS `rust-api/contract-tests/` | Imports the Django code (`_harness/contract_eager_settings.py:15 from pi_dash.settings.test import *`, `parity/job_inventory.py:59`); dies with Django. |
| OSS `release/` | Release-verification identities (C4). |
| The cloud edition's migration sources and image build steps that read `apps/api/pi_dash` and `pi_dash_cloud` | Read excluded code at build time. |
| `packages/api-client/src/contracts/agent-run-wire.test.ts:56-58` (imports `apps/api/pi_dash/...py?raw`) | Coupled to Django; fix or delete with `apps/api`. |
| `.ai_design/`, issue identifiers, changelogs | History. |

## 4. Name map

| Form | Old | New | Applies to |
|---|---|---|---|
| Display | `Pi Dash` | `Open Dash` | Text phases (P3, P5), reviewed list |
| Cargo package | `pidash-*`, `pi-dash-desktop` | `opendash-*`, `open-dash-desktop` | P4 (package names only) |
| npm package | `@pidash/kit`, `@pidash/api-client` | `@open-dash/kit`, `@open-dash/api-client` | P4 |
| Root package | `pi-dash` | `open-dash` | P4 |
| CLI alias | `pidash` | `opendash` (added; `pidash` stays) | P2 |

Not mapped: `pidash_*` Rust identifiers (kept via Cargo dependency keys, §5 P4), `PIDASH_*`/`OPENDASH_*` env, PascalCase/camelCase symbols, module and file names inside crates. These have no user value and maximal conflict cost; revisit after the old code is deleted (Q8).

## 5. Phases

### P0 — Decisions (no code)

- Approve the name map (§4) and Q1–Q8.
- Availability and reservation: domain(s); npm scope `@open-dash`; GitHub names; trademark search for "Open Dash"/"OpenDash"; **store names**: App Store Connect, Microsoft Partner Center (reserve "Open Dash" as a name on product 9N6FM36ZX9ZM — required before the MSIX DisplayName changes), Google Play.
- Legal: copyright holder text (§9).

### P1 — Guardrails

1. `docs/rename/frozen-identifiers.md` (OSS; private links to it): §2.3 as exact strings, each with reason and owner.
2. `tools/rename/` (OSS; used by both repos): §6.1.
3. `rename-guard` CI job, **only on PRs labelled `rename`** (§6.3).
4. Freeze workflow file names and job IDs from here on (G2).
5. Hardening: pin `bundle.windows.wix.upgradeCode` in `desktop/src-tauri/tauri.conf.json` (and any private overlay that builds MSI) to the value Tauri derives today (`tauri inspect wix-upgrade-code`; by default a UUID v5 of `<productName>.exe.app.x64`, `tauri-utils-2.9.2/src/config.rs:746-755`). Behavior-neutral now; removes one way a future `productName` change would duplicate the app.

### P2 — `opendash` CLI alias (runner release)

> **Superseded by "P2, rev 5" below** (owner decision 2026-12-17). Kept as the record of what shipped in runner 0.1.38–0.1.40.

Ships alone; nothing emits `opendash` afterwards except docs. The runner package, binary, update channel, services and env vars are unchanged (C1–C10).

| Item | Design |
|---|---|
| Self-path resolution | One helper `self_exe()` in `runner/src/util/`: `std::fs::canonicalize(current_exe())`, then if the file name is `opendash[.exe]`, return the sibling `pidash[.exe]`. Use it at every self-path site: `cli/update.rs:188` (`replace_binary`), `service/launchd.rs:36`, `service/windows.rs:16`, systemd `ExecStart`, `util/shell.rs` runtime-bin link and the mismatch warning (`shell.rs:369-390`). Needed because `current_exe()` returns the symlink path on macOS and the invoked path on Windows. |
| Unix alias | `install.sh` and `pidash update` create `opendash → pidash` symlink in the install dir (`~/.local/bin`). |
| Windows alias | A real `opendash.exe` **copy**, written by `install.ps1`, by the MSI (extra component in `runner/wix/main.wxs`), and refreshed inside `replace_binary` on every `pidash update`. No `.cmd` shim (cmd.exe rewrites `% ^ & \| < > !` in arguments agents pass). |
| Agents | `ensure_daemon_pidash_link` also creates `opendash` in `runtime/bin` (the PATH entry agents get, `shell.rs:304-360`). Since it ships with the daemon, it is version-gated automatically. Server-composed prompts name `opendash` only for runners >= 0.1.38 (C11, rev 3). |
| Desktop-installed CLI | `desktop/src-tauri/src/pidash_cli.rs:337` copies `pidash` into `~/.local/bin`; also create `opendash` there (symlink on unix, copy on Windows). Marker text unchanged (C14). |
| Homebrew | cargo-dist generates the formula; add `bin.install_symlink "pidash" => "opendash"` via the formula template (or a post-generation patch in the release workflow). |
| Env vars | **No `OPENDASH_*` aliases.** Aliasing the dir/token vars would let a user's rc file override run-scoped values inside agent runs (the daemon re-exports only `PIDASH_*` after rc files, `shell.rs:225-235`) and break §8 rollback if units ever wrote the new names. |
| Help text | `about`/messages say "Open Dash"; usage shows the invoked name. |

Verify (§7) then release. Rollback: revert; an orphan `opendash` link is harmless.

### P3 — Visible text, clients

Text only, through the reviewed list in `tools/rename --phase text`. Frozen strings (C14, D1–D9, A-rows) are untouched even when they look like text.

| Area | Change | Not changed |
|---|---|---|
| web_new | `PRODUCT_NAME = "Open Dash"`; replace literal "Pi Dash" UI strings with `PRODUCT_NAME` **except** where parity e2e asserts them (those wait for P5); titles, meta, manifest, icons | storage keys (D9), wire values (A11) |
| Desktop | Window titles (`tauri.conf.json` `app.windows[].title`), tray tooltip, About, in-app text, icons; macOS `CFBundleDisplayName` "Open Dash" via `Info.plist` (Finder/Dock/menu name; the bundle folder stays `Pi Dash.app`); Windows Start-menu/desktop shortcut name via an NSIS hook and WiX fragment that only rename the shortcut; Linux `.desktop` `Name=` via `bundle.linux.deb.desktopTemplate` | `productName` (D1), identifiers (D2), binary (D3), scheme (D4), updater (D5), profile markers (C14) |
| Mobile | `app.json` `name` "Open Dash" (home-screen name); icons/splash | slug, scheme, ids (D7), SecureStore keys (D8) |
| Plugins / skill | `displayName`, descriptions, README prose | `name`, folders (G1) |
| Docs | OSS READMEs, `docs/`, `RELEASING.md`, `CONTRIBUTING.md`, runner README and installer messages, self-host docs | install commands, URLs, image names (F) |
| Stores | App Store, Play, MS Store listing names/screenshots (manual; MS Store needs the P0 reservation) | |

### P4 — Package names (OSS P4a → private → OSS P4b)

Identifiers only (rule 3). No literals, no module/type/variant renames, no file moves inside crates.

**Rust (both repos): rename packages, keep dependency keys.** Each dependent keeps its key so the ~10.8k `use pidash_db::…` lines stay untouched:

```toml
# before
pidash-db = { path = "../db" }
# after
pidash-db = { path = "../db", package = "opendash-db" }
```

- OSS packages: `pidash-{api,api-bin,auth,compat,db,jobs,ops,sdk,services,storage,types}` → `opendash-*`; `pidash-ipc` → `opendash-ipc` (folder may stay, Q8); `pi-dash-desktop` → `open-dash-desktop`. Binaries keep their names via existing `[[bin]]` (E1, D3). Runner package `pidash` unchanged (C1).
- Update `cargo -p <name>` uses in CI, Dockerfiles and scripts in the same PR. Workflow file names and job IDs stay (G2).
- Private: `pidash-cloud-{api,db,migration}`, `pidash-cloud-bin` → `opendash-cloud-*`; add explicit `[[bin]] name = "pidash-migrate"` before renaming that package. The OSS dependency becomes `pidash-sdk = { git = …, rev = <new OSS_PIN>, package = "opendash-sdk" }` when the pin moves. Rust is protected by `OSS_PIN`, so its order is free.

**npm: alias, switch, remove.** pnpm supports workspace aliases (`"name": "workspace:other@*"`).

1. **Private prep (before P4a):** switch name-based filters that build OSS packages to path filters (in the cloud web image build: `pnpm --filter ./packages/kit build`), which work before and after.
2. **OSS P4a:** rename `packages/kit` → `@open-dash/kit`, `packages/api-client` → `@open-dash/api-client`. `apps/web_new/package.json` lists both names, the old as aliases: `"@open-dash/api-client": "workspace:*"`, `"@pidash/api-client": "workspace:@open-dash/api-client@*"` (same for kit); tsconfig paths / Vite aliases accept both. Rewrite OSS imports to `@open-dash/*`. Private builds against OSS main keep working because `@pidash/*` still resolves.
3. **Private switch:** `ee-overlay/apps/web_new` imports → `@open-dash/*`; `@pidash/edition` alias → `@open-dash/edition` with both accepted in OSS Vite config during the window; run private CI with `OSS_REF` = OSS main after P4a.
4. **OSS P4b:** remove the `@pidash/*` aliases. Run private CI with `OSS_REF` = the P4b branch before merging.

**Merge conflicts.** 83+ open PRs touch in-scope folders, so there is no merge freeze. Because P4 touches only `Cargo.toml`/`package.json` files, imports of two npm packages, and CI `-p` flags, conflicts are small. `tools/rename --phase code` is idempotent: branches resolve conflicts by running it on their branch, then merging main (documented in the PR and in the agent PR flow).

Rollback: P4a/P4b are plain reverts; the private switch is reverted together with P4b if needed (paired revert, not a single-repo revert).

### P5 — After the old code is deleted: server text; domains; repos

**Server and parity-asserted text** (after Django oracle and old frontend are deleted, §2.4): Rust emails, error messages, prompt prose ("Open Dash" as the product name; CLI commands come from `{{ cli }}`, C11), web_new strings that parity tests asserted, regenerated `rust-api/fixtures/*` goldens. Done with the reviewed text list, so A7, A8, B4 and similar stay.

**Domains.** Add the new web and API hosts **beside** the old ones: TLS, CORS/CSRF trusted origins (Rust config registry + desktop allowlist), OAuth provider redirect URIs, email sender domain (SPF/DKIM) and From name. Old hosts stay served permanently; the desktop updater keeps `pidash.airepublic.com` (D5). API hosts never redirect. The web host may 301 to the new one after a soak (Q3).

**Repos.**
- **OSS `pi-dash`: not renamed** (C4). If it ever is: first ship a runner whose `release.rs` accepts both repo identities, wait until runner telemetry (`runner.runner_version`) shows essentially every active runner — including desktop-bundled ones — on it, update `release/verify/`, and never rename `release.yml`.
- Private `private-pi-dash` and `pi-dash-skill`: may be renamed (GitHub redirects git and HTTP URLs; nothing verifies their identity). Update references (`OSS_REPO`, installer `REPO`); keep the `skills/codex/pidash` folder (G1). Never recreate a repo under an old name.

**Other surfaces:** claude.ai connector listing and MCP OAuth consent display name (tool names stay, A9); GitHub App display name (check `GITHUB_APP_SLUG` and any `[bot]` login matching before changing the slug — default: keep slug); Homebrew formula description; marketing site/SEO; Docker Hub repo descriptions (image names stay, F3); `@airepublic/pidash-skill-installer` description (package name stays; optional new package name that installs the same `pidash` skill, Q4).

**Stored text** per §6.5.

### P6 — Internal names: both spellings, then the old one removed (rev 4)

Owner decision 2026-12-16: finish the rename for names users never see, because the installed base is still small. This reverses rule 4's "never switch" for `PIDASH_*` and most of §2.3, but keeps the rule itself: **accept before emit**.

Every name moves through the same three steps, and each name has one seam (a helper or constant pair) that knows both spellings, so step 3 is a one-line change per name:

1. **Accept.** Readers accept the old and the new spelling; writers are unchanged. Safe to deploy in any order.
2. **Emit.** Writers switch to the new spelling. Allowed only when every reader that can see the value is on step 1.
3. **Remove.** The old spelling is dropped once no client that emits it is left. The server already records each runner's version, so this is checked, not assumed.

Two techniques cover all names:

- **Wire names** (between server and clients): read new first, then old; write new at step 2.
- **Stored names** (on a user's machine, in a browser or a session): on first start of the new version, move the old value to the new name; keep reading the old name as a fallback until step 3.

| Names (§2.3 row) | Technique | Step 2 may happen when | Notes |
|---|---|---|---|
| Run header, skip-dispatch header (A5, A6) | Wire | Every server accepts the new header | New runners send both headers until then |
| Token issuer (A2) | Wire | Every server that verifies tokens accepts both | Tokens live about an hour, so step 3 can follow a day later |
| Done-signal fence (A8) | Wire | Server parser accepts both | Prompts name the fence per runner version, like the CLI name (C11) |
| Job names `pi_dash.*` (A1) | Wire | Every worker resolves `open_dash.*` | Queue rows written under the old name must still run after step 2 |
| Session cookies (A4) | Wire | Every server reads the twin spelling, including any route group still served by Django | At step 2, sign-in and sign-out also clear the old-name cookies, or a leftover old refresh cookie would outlive sign-out and a stale one could shadow a newer one after a rollback |
| API-key and webhook-secret prefixes (A10) | Wire | MCP OAuth userinfo accepts both | Existing keys keep the old prefix for life; step 3 never removes acceptance |
| Desktop session marker (A12) | Stored | Readers accept both keys | Server-side only |
| Error codes and sources (A11) | Wire | Web, desktop and runner clients accept both | Plan slugs stay: they are billing identifiers |
| Metrics (A13) | Rename outright | Dashboards and alerts updated in the same change | Internal |
| `PIDASH_*` environment variables (C10) | Wire | — | The runner makes both spellings agree at start and sets both for the agents it starts, so existing scripts and prompt overrides keep working. A recorded hash of the agreed values decides which spelling an override or an unset applied to; with nothing to decide by, `OPENDASH_X` wins and the runner warns |
| Config and data folders, keyring service (C5, C6) | Stored | — | Moved, not copied (owner decision: no downgrade across this change). Only the standard daemon moves them, at start; a link stays at each old path because service units, `config.toml` and git worktrees store paths into them. A populated legacy folder stays in use until moved; two populated folders are never merged. Keychain items are scoped by config-folder path, so both folder names count as one scope and items are read from the old service and scope as a fallback; only the daemon moves them. Windows: not moved yet |
| Services, IPC socket and pipe (C7, C8) | Stored | — | Installer writes the new service and removes the old one. The runner listens on the new socket; the desktop app tries new, then old |
| Agent working-tree files `.pidash/` (C12) | Stored | — | Write `.opendash/`, read either |
| Codex provider name (C13), shell profile marker (C14) | Stored | — | Detect either marker; write the new one only when none is present |
| web_new stored state, mobile SecureStore keys (D8, D9) | Stored | — | Copy old key to new on load |
| Skill and plugin names (G1) | Stored | — | Installer removes the old skill folder, as it already does for `pi-dash` |

**Stays frozen** (no dual-name route, or history): migration history tables (B1), bot username (B2), other stored values (B3–B7), store and bundle identifiers, the MSI upgrade code and MSIX identity (C9, D2, D3, D7), deep-link scheme registration (D4), update channel (D5), release-signer identity (C4), prod infra names (E), self-host layout (F), workflow names (G2). A new bundle identifier is a new app to Apple, Google and Microsoft; that would be a relaunch, not a rename.

**Guard.** As each name reaches step 2, its row in `docs/rename/frozen-identifiers.md` changes from "frozen" to "legacy spelling, allowed only in its seam", so `rename-guard` keeps counting the old spelling and fails a PR that adds a new use of it.

**Order of work.** (1) Server accepts everything on the wire, both repos. (2) Runner and desktop: env helper, folder and keyring move, service swap, socket. (3) Web and mobile storage keys; skill and shell marker. (4) Writers switch to the new names. (5) Old spellings removed.

### P2, rev 5 — the release package carries the commands

**Owner decision 2026-12-17.** The commands a user has come from the release package, never from the install path:

| Release line | Package contains | For |
|---|---|---|
| `opendash-v*` | `opendash` only | new installs |
| `pidash-v*` | `pidash` **and** `opendash`, both real files in the archive | existing installs: `pidash` keeps working and `opendash` works too |

This replaces rev-4 P2, where one build was published under both tags with byte-identical assets containing only `pidash`, and `opendash` was an alias that `install.sh`, `install.ps1`, the MSI, `pidash update` and the daemon created beside it.

#### Why rev-4 P2 is replaced

- The release package did not contain `opendash`; it existed only if the install path created it.
- Paths that copy the binary skip that step: a user unpacking the archive, and the desktop app, which copies `pidash` into `~/.local/bin`. Found in the 2026-12-17 end-to-end test: a desktop-updated install had no `opendash`. Fixing it path by path (desktop PR #3737, now closed) keeps the defect class open for every future path.
- Installing a release should give exactly the commands its package contains.

#### Design

| Item | Design |
|---|---|
| Binaries, one code base | The runner stays one library crate (`runner/`, lib `pidash`). A thin bin package `opendash` (e.g. `runner/opendash/`, `main` calls the shared entry point) is added beside the `pidash` bin. Both are built from the same commit in the same workflow run, so they never differ in behaviour, only in name. |
| Self-identity | The shared entry point takes the command name from its caller (a compile-time constant per binary), not from `current_exe()`, for what it shows the user: usage, help and hint text ("run `<name> restart`"). For what it updates and which binary the service runs, `self_exe()` maps an `opendash` that has a `pidash` file beside it to that `pidash` (the install is on the `pidash` line, whichever command was typed); an `opendash` alone is itself. |
| Install line | What an install updates from, and which binary its service runs, is a property of the install, not of the command typed. The line is read from the files: `opendash` with no `pidash` beside it is the `opendash` line; anything with `pidash` is the `pidash` line (the same rule in the runner, `self_exe.rs`, and the desktop app). The cargo-dist receipt of that line (`pidash-receipt.json` / `opendash-receipt.json`) is what `update` uses, and tells the desktop app that an installer owns the install. A `pidash-v` install: service runs `pidash` (C1, C7 unchanged), both `pidash update` and `opendash update` update from `pidash-v*` and replace **both** files from the same archive. An `opendash-v` install: service runs `opendash`, `opendash update` updates from `opendash-v*`. Running cargo-dist's `opendash-installer.sh` directly into a folder that still holds `pidash` leaves a `pidash`-line install; the takeover is the wrappers' job (below). |
| Release assets | One workflow run publishes two asset sets. `pidash-v<ver>`: `pidash-<target>.*` archives containing `pidash` and `opendash` (Windows: `pidash.exe` and `opendash.exe`), `pidash-installer.*`, stamped `install.sh`/`.ps1`, the `pidash` MSI (installing both executables), and a manifest of these. `opendash-v<ver>`: `opendash-<target>.*` archives containing `opendash` only, `opendash-installer.*`, and its manifest under a **new name, `opendash-release-manifest.json`** (plus its Sigstore bundle). The new name is required, not cosmetic: installed runners 0.1.39–0.1.40 fetch every update from `opendash-v` first and fall back to `pidash-v` only on a 404 for `release-manifest.json`; with the old name they would find a manifest listing no `pidash-<target>` archive and refuse to update. Under the new name they get the 404 and update from `pidash-v` as before. Every archive also carries the engine, licence and README. Installers place exactly what the archive contains and create nothing. cargo-dist builds one app, so the workflow derives the `opendash` line from the built `pidash` assets (`runner/scripts/make_opendash_line.py`: the archives minus `pidash`, and `opendash-installer.*` from `pidash-installer.*` by fixed rules that must all apply and leave no `pidash` behind). There is no `opendash` MSI yet (Q11 below): on Windows the `opendash` line is the zip and `install.ps1`, and the site's MSI links name the same version's `pidash-v` tag. |
| Same version in one install | In a `pidash-v` install both files come from one archive and are replaced by every update. The line's own command is replaced first; if the other cannot be (a locked `opendash.exe`), the update still succeeds and says so. `update` on the latest version then reinstalls that version when the other command is missing, an 0.1.38–0.1.40 alias, or reports another version, and the daemon tries the same once per run when auto-update is on; this also gives `opendash` to installs a pre-rev-5 runner updated (it copied `pidash` only). Either command may run any subcommand; the daemon is the one the service starts. |
| One daemon per computer | Every install runs one daemon: same config and data folders, credentials, service, socket (the P6 rows for C5–C8 apply to both lines). A computer has one install. Installing the `opendash` release where a `pidash-v` install lives **takes over**, in an order that never leaves the computer without a runner: (1) `opendash` is installed beside the running `pidash`; (2) `pidash stop`, and `pidash` is moved aside (`.pidash.takeover`) — with `pidash` beside it, `opendash install` would count the install as the `pidash` line and write the service for `pidash`; (3) `opendash install` rewrites the service for `opendash` and starts it; (4) only then are the aside copy and the receipt removed, and the user told that `pidash` is gone and scripts must call `opendash` (Q9, decided). If step 3 fails, `pidash` is moved back, and `pidash install` and `pidash start` put the old service back; the takeover fails with `pidash` in place. A `pidash` found elsewhere (on `PATH` outside the install folder, such as the `pidash` MSI under Program Files) is not taken over: the installer refuses and says to uninstall it or install into its folder, rather than add a second runner. Installing the `pidash` release over an `opendash-v` install is refused with a message. |
| Existing `opendash` aliases | Runners 0.1.38–0.1.40 left an `opendash → pidash` symlink (or an `opendash.exe` copy) beside `pidash`. The next `pidash-v` update replaces it with the `opendash` file from the archive (remove the link first, never write through it). An `opendash-v` takeover removes it like the rest of the `pidash-v` install. |
| Agents | The daemon's private `runtime/bin`, prepended to agent runs' `PATH` only, pins **both** `pidash` and `opendash` to the daemon's binary on every line. This adds no command to the user's install: agent guidance, skills and users' prompt overrides still say `pidash issue …`, so agents on an `opendash` install need it. Server-composed prompts keep naming `opendash` for runners ≥ 0.1.38 (C11). |
| Installers | `install.sh`/`install.ps1`/MSI install the commands of their release line. The `pidash` MSI installs the real `opendash.exe` beside `pidash.exe`. The `opendash` MSI is a follow-up: a new product with its own upgrade code (C9 stays for the `pidash` MSI) whose install removes the `pidash` product under the takeover rule (Q11, decided); until it exists, `install.ps1` refuses to install the `opendash` line beside a `pidash` MSI install. Homebrew: the `pidash` formula installs both commands from its archive; an `opendash` formula installs `opendash` and conflicts with `pidash`. |
| Desktop | Bundles the newest `opendash-v` release (`bundle_agents.py` stages `opendash` from it; an older release is staged as `pidash`), in the official release and, by default, in local builds. Detection looks for `opendash`, then `pidash`, in every known path, and reports a `pidash`-line install by its `pidash`. A found daemon is used as is, whichever line (one daemon). First set-up installs `opendash`. "Update Open Dash on this computer" keeps the install on its line, with one exception (decided 2026-12-17, "option A"): a `pidash` install the app put there itself (no receipt) is replaced by the carried `opendash` with the takeover above, even at the same version (only a downgrade is refused). A `pidash` install its installer owns (receipt) is left to `pidash update`, and the app says so. The update offer the app shows and the click make the same decision. |
| Env vars | Unchanged from P6: both spellings work on both lines. |
| Frozen list | C1/C2 stay frozen for the `pidash` line, now with `opendash` added to its archive contents. The `opendash` line's package, binary, archive, installer, receipt and tag names are added as frozen once released. |

#### Order of work

1. **Runner (no publishing)**, #3741: shared entry point with the command name; the `opendash` bin; the install line; the update swap replacing every file of the install's archive; alias replacement and the second-command repair; `runtime/bin` pins both names. The rev-4 alias code (`refresh_alias`, `ensure_installer_alias`) goes in the same PR.
2. **Release workflow**, #3742: two asset sets, the `pidash-v` archive with both binaries, per-tag manifests and installers, the `pidash` MSI with the real `opendash.exe`. The workflow only runs from `main`, so its dry run is the first release after merge (0.1.41).
3. **Installers and takeover**, #3742: `install.sh` / `install.ps1` takeover in the order above (Unix service, launchd, Windows task), refusing a `pidash` elsewhere. The `opendash` MSI and its takeover of the `pidash` MSI follow later.
4. **Desktop**, #3743: bundle and detect `opendash`; the update rule above. The cloud edition's `release-desktop.yml` must take the newest `opendash-v` release, not GitHub's "Latest" (a `pidash-v` one).
5. **After the first release:** site install links to `opendash-v0.1.41`; the frozen list gains the `opendash` line's names.

#### Verify

On macOS, Linux and Windows:
- A fresh `pidash-v` install, by installer or by unpacking the archive, has both `pidash` and `opendash` as real files, same version.
- A fresh `opendash-v` install has `opendash` and no `pidash`.
- On a `pidash-v` install, `pidash update` and `opendash update` both update both files from `pidash-v*`.
- A 0.1.38–0.1.40 install with the alias updates to a real `opendash` file.
- `opendash` installed over a `pidash-v` install leaves one daemon running as `opendash`, keeps sign-in, config and runners, and adds no keychain dialog beyond NEWPIDASH-506's.
- The desktop app finds either install and installs `opendash` on a clean computer; its update replaces a `pidash` it installed itself and leaves an installer's `pidash` to `pidash update`.
- A takeover whose service move fails leaves `pidash` installed and running.

#### Open questions (rev 5)

| # | Question | Decision / default if not decided |
|---|---|---|
| Q9 | On an `opendash` takeover of a `pidash-v` install, remove `pidash` outright, or keep it as a forwarder with a deprecation notice for a period? | **Decided 2026-12-17: remove**, with a clear message that `pidash` is gone and scripts should call `opendash` |
| Q10 | Does cargo-dist's updater find the newest `opendash-v` release while `pidash-v` is "Latest"? | **Resolved 2026-12-17: yes**, if each `opendash-v` release has an `opendash-installer.*` asset: axoupdater (0.10) skips a "Latest" release without `<app>-installer*` and lists releases for the newest one matching the app. An `opendash` install needs a receipt for app `opendash` |
| Q11 | Windows: should the `opendash` MSI remove the `pidash` MSI product, or refuse until it is uninstalled? | **Decided 2026-12-17: remove it** as part of the install (takeover) |
| Q12 | When does the `pidash` line stop getting releases? | Not decided; keep both until runner telemetry shows few `pidash-v` installs |

## 6. Mechanics

### 6.1 Rename tool (`tools/rename/`)

Python, run with `-I`. Two modes, both with `--dry-run` (per-folder table + every distinct rewrite) and idempotent:

- `--phase code` (P4): edits only `Cargo.toml` `[package] name` and dependency `package =` keys, `package.json` `name`/dependency entries, tsconfig paths, Vite aliases, `import … from "@pidash/…"` specifiers, and `cargo -p` / `pnpm --filter` arguments. It touches **no other line**. Anything else it finds is reported, not changed.
- `--phase text` (P3/P5): applies a **reviewed list** (`text-rewrites.toml`: file glob + exact old string + new string), generated from a scan and edited by hand. Never touches lines containing a frozen string, either copyright header, or anything in excluded paths.

Inputs: include list (§3), exclude list (§3), frozen list (§2.3, exact strings and patterns).

### 6.2 Version-skew rules

During deploys old and new server processes run together; runners, desktop and mobile builds stay installed for months; old desktop builds bundle their own web_new.

1. No rename PR changes a wire format, stored value, header, cookie, token prefix, job name, MCP name, env var, path on a user's machine, or service name (§2.3; `rename-guard`).
2. The only new user-visible name on a client boundary is the `opendash` CLI alias, which is additive.
3. Prompts emit `opendash` to an agent only when its runner reports version >= 0.1.38, which always puts `opendash` on the agent's `PATH`; every other runner gets `pidash` (C11, rev 3).

### 6.3 `rename-guard`

Runs only on PRs labelled `rename`. It fails if:
- the PR diff adds or edits a migration file (`rust-api/crates/migration`, `rust-cloud/crates/cloud-migration`, any `migrations/`);
- the **occurrence count of any frozen string** in the tree changes versus the base (a snapshot test: cheap, no per-line noise from `pidash` CLI text in docs);
- a `--phase code` PR changes any line that the tool's code mode would not produce (diff equals `tools/rename --phase code` output plus lock files).

### 6.4 Lock files

Regenerate `Cargo.lock` (root, `rust-api/`, `desktop/src-tauri/`, private `rust-cloud/`) and `pnpm-lock.yaml` in the same PR; never hand-edit.

### 6.5 Stored brand text

| Data | Policy |
|---|---|
| Existing comments' `speaker_label "Pi Dash"`, activity history, sent emails | Leave as history. |
| Bot user display name "Pi Dash Bot" (set at creation, `fire_tick_seam.rs:489-493`) | P5: one reviewed, reversible data update of the display name only (username `pi_dash_agent` stays, B2), shipped separately from rename PRs. New bots get "Open Dash Bot" from the constant changed in the same P5 text PR. |
| Other bot names "Pi Dash": the agent bot's first name, workspace-seed bots' first and display name | Same as the display name: new rows from the code, existing rows by native migration `rust/0004_bot_names_open_dash` (#3719). New failure comments get speaker label "Open Dash". The migration runs once: a bot created under the old name afterwards (an old server during the rollout, or the Django path) keeps it until the migration is re-run (`rust-api/scripts/rename_bot_names_reverse.sql` header). |
| Seed data (`seeds_data/*.json`) | P5 text phase (affects new workspaces only). |
| Users' prompt overrides containing `pidash …` | Left alone (user text is never rewritten); they may use `{{ cli }}` to follow the runner (C11). |

## 7. Verification

In the test environment before prod. "Previous" = the release before the phase.

| Check | P2 | P3 | P4 | P5 |
|---|---|---|---|---|
| `rename-guard` green; frozen-string counts unchanged; no migration in diff | ✓ | ✓ | ✓ | ✓ |
| Builds: rust-api, rust-cloud, runner (`dist plan`, all targets), desktop (all bundles), web_new, mobile | ✓ | ✓ | ✓ | |
| Contract tests (Django + Rust matrix), `KNOWN_RUST_FAILURES.md` unchanged | | | ✓ | |
| Migrator reports nothing pending on a copy of prod schema (both migration history tables intact) | | | ✓ | ✓ |
| A `rust_job_queue` row written by the previous server version runs after the deploy | | | ✓ | |
| `pidash` and `opendash` both work on Linux, macOS (symlink), Windows (copy); `opendash update` updates `pidash`; `opendash install` writes `pidash` into launchd/systemd/scheduled task; `opendash` visible inside an agent run | ✓ | | | |
| `pidash update` from the **previous** release succeeds; previous-release runner still enrolls, runs an issue, sends `X-Pi-Dash-Run-Id`, writes the workpad, finishes with `pi-dash-done` | ✓ | | ✓ | ✓ |
| Desktop in-place update from previous release via the real updater on macOS / Windows (NSIS and MSI) / Linux (deb, AppImage) and the MSIX Store package: exactly one app, data + sign-in kept, `pidash://` opens it, bundled runner IPC connects, no second PATH block in shell profiles | | ✓ | ✓ | |
| Mobile: update keeps the session (SecureStore keys) | | ✓ | | |
| Web: existing session survives deploy; saved UI state intact | | ✓ | ✓ | ✓ |
| MCP: Claude.ai connector sign-in (prefix check) + `pidash_*` tools | | | ✓ | ✓ |
| Webhook delivery verified by a receiver on `X-Open-Dash-Signature` | | | ✓ | ✓ |
| Self-host: install previous OSS release with CLI installer and AIO, upgrade to the new one, data persists, images pull | | ✓ | ✓ | ✓ |
| Login, OAuth and CORS across old and new domains | | | | ✓ |

Testing never runs `pidash runner add`/install/`systemctl` against the live service on a dev machine; use a throwaway user, VM or container.

## 8. Rollback

- P2, P3, P5 text: revert and redeploy; nothing stored or on the wire changed. Desktop/mobile text changes ride normal app updates; reverting is another update.
- P4: revert P4b (and the private switch together, if needed), then P4a. Reverts are within the identifier-only change set, so no data concerns.
- Domains: the old hosts are always served, so removing new hosts is safe.
- Bot display name update (§6.5): reversible with the inverse update.

## 9. Copyright headers (decided 2026-12-15)

The owner decided the legal entity: `AI Republic, Inc.` There is no "Pi Dash Software, Inc." The two header variants (counted below as they were before the change) became:

- `Copyright (c) Pi Dash contributors` (~4.8k files: web_new ~4.5k, api-client ~230, kit ~82) → `Copyright (c) Open Dash contributors`.
- `Copyright (c) 2023-present Pi Dash Software, Inc. and contributors` (~5k lines) → `Copyright (c) 2023-present AI Republic, Inc. and contributors`, together with the email footers (B9 retired), `COPYRIGHT.txt`, `COPYRIGHT_CHECK.md` and the web_new header check.

Done in one mechanical PR outside the `rename` label: it also edits header comments in Django migration files, which `rename-guard` check 1 rejects for any rename-labelled PR. The root `NOTICE` keeps the upstream Plane attribution and the copyright holder; only its product name follows the rename (Open Dash, with the bundled agent named "Open Dash Agent (formerly Pi Dash Agent)", shipped as `pidash-agent-engine`).

## 10. Open questions

| # | Question | Default if unanswered |
|---|---|---|
| Q1 | Are `apps/space`, `apps/admin`, `apps/live` deleted with `apps/web`? | Treated as excluded |
| Q2 | Cargo prefix `opendash-` vs `open-dash-` | `opendash-` |
| Q3 | New domain(s); should the web host 301 after a soak? | Add hosts, no redirect |
| Q4 | Publish a new skill installer package name? | No; description only |
| Q5 | Who renames store listings, and when | With P3 |
| Q6 | Copyright holder text (§9) | Unchanged |
| Q7 | Rename the OSS repo at all (§5 P5)? | No |
| Q8 | After the old code is deleted, also rename Rust identifiers, folders (`pidash-ipc/`, `runner/src/pidash_agent/`) and npm alias leftovers? | Not planned; revisit then |

## Appendix A — PR list

| Phase | OSS | Private |
|---|---|---|
| P1 | frozen list + `tools/rename` + `rename-guard` | link frozen list; `rename-guard` |
| P2 | rev 4 (shipped 0.1.38–0.1.40): runner `self_exe()` + aliases. Rev 5: `opendash` bin + self-identity; `pidash-v` archive with both commands, `opendash-v` archive with `opendash`; install line from the receipt; installers with takeover; desktop bundles and detects `opendash`; then remove alias code | desktop bundles the `opendash` release (`release-desktop.yml`, `PIDASH_BUNDLE_VERSION` → `opendash-v…`) |
| P3 | web_new brand text, desktop display names (titles, Info.plist, shortcuts, desktop entry), docs | desktop overlays' display names, mobile `name`, plugin display text, docs; store listings |
| P4 | P4a packages + aliases → P4b remove aliases | prep (path filters) → switch imports + `OSS_PIN` + cloud package names |
| P5 | server/parity text + fixtures, bot display update, seeds | domains/allowlists, connector listing, GitHub App display name, repo renames (private, skill) |

## Appendix B — Changes from rev 1 (review 2026-12-04)

| Rev 1 | Rev 2 |
|---|---|
| F1 said jobs go through a broker to Python workers | No broker; Postgres `rust_job_queue` + Rust worker (A1) |
| F2 tied JWT iss/aud to home-page logins | Runner access tokens (A2) and iOS federation audience (A3) |
| F5 said rust-api checks token prefixes | Only private MCP OAuth checks `pi_dash_api_` (A10) |
| F6 said Claude/Codex plugins use MCP tool names | Plugins use the CLI; plugin/skill names frozen (G1) |
| F15 froze private Django labels for tables | Those apps have no tables; row dropped (code excluded anyway) |
| F17 treated `pidash_cli_login` as storage | Tauri command names; bundled together, not a contract |
| F16 described ECS / RabbitMQ / private `pi-dash-db` | Compose on the cloud hosts, registry repos (E2); `pi-dash-*` services are self-host (F2) |
| ~25 contracts missing | Added: B1 migration history tables, A7 webhook headers, A5/A6 headers, A8 done fence, A12 session key, B2–B7 stored values, A13 metrics, C2/C3 release layout, C4 signer identity, C7 Windows task, C13 Codex provider, C14 profile markers, D3 desktop binary, D6 build-time env, D8 mobile keys, D9 web storage, F1–F3 self-host, G1 skill names, G2 workflow names |
| P2 symlink alias, "binary is argv[0]-agnostic" | `self_exe()` canonicalization at every self-path site; Windows `.exe` copy refreshed on update; alias in `runtime/bin`, desktop CLI and Homebrew |
| P2 `OPENDASH_*` env aliases | Dropped |
| P3 changed desktop `productName` | Frozen; display name changed via titles, Info.plist, shortcuts, desktop entry |
| P4 renamed identifiers by skipping a frozen list | Identifier-only tool; Cargo dependency keys keep `use` paths; no literal changes |
| P4 single OSS+private merge, one-day freeze | npm alias → private switch → remove; private path filters first; `OSS_REF` testing; no freeze |
| P5 renamed the OSS repo ("GitHub redirects") | Not renamed: installed runners pin repo + `release.yml` signer identity |
| P6 switched prompts/env to `opendash` via `min_runner_version` | Dropped; `min_runner_version` is advisory and agents never need the new name |
| §6.4 brand normalizer for parity tests | Dropped; server/parity text waits for the old code's deletion |
| §9 excluded one header variant | Both variants excluded, including the "Pi Dash Software, Inc." legal-entity header |
| — | Added: self-host section, stored-text policy (§6.5), store name reservation (P0), connector/GitHub App/Homebrew workstreams, excluded `rust-api/contract-tests/` and `release/` |

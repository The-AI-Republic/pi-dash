# Rename Pi Dash → Open Dash

Status: **draft for review**. Analysis and plan only — no code yet.
Scope: OSS `The-AI-Republic/pi-dash` and private `The-AI-Republic/private-pi-dash`.
Date: 2026-12-04.

## 1. Goal and the one rule

Rename the product, and the code that will survive, from **Pi Dash** to **Open Dash** in both repos, **without changing anything prod depends on**.

> **The rule:** everything a person *reads* becomes Open Dash. Every string another running thing *depends on* — prod infra, installed runners and desktop/mobile apps, stored rows, signed tokens, outside MCP clients — is **frozen**. Where a frozen name is also user-typed (CLI, env vars), the new name is **added beside it** and the old one keeps working.

If the rename PRs change no migration, no frozen string and no infra name, prod sees an ordinary code deploy.

### Non-goals

- **Python backend** (`apps/api`, private `pi_dash_cloud/`) and the **old frontend** (`apps/web`, `apps/space`, `apps/admin`, `apps/live`, all `@pi-dash/*` packages, `ee-overlay/apps/{api,web,admin}`, `ee-overlay/packages/*`): they are deleted soon, so they are **not touched**. They stay "Pi Dash" until deleted (§3).
- Renaming prod infra (SSM paths, ECR repos, ECS/EC2 services, S3 buckets, DB/queue/cache names).
- Renaming historical text: `.ai_design/`, issue identifiers (`PIDASHCONV-*`, `PIDESKAPP-*`, `NEWPIDASH-*`), changelogs.

## 2. Findings (what the research found)

### 2.1 Size

| Repo | Files mentioning the name | Mentions | Paths with the name in them |
|---|---|---|---|
| OSS (whole repo) | 12,187 | ~64k | 1,379 |
| OSS **in scope** (§3) | ~7,100 | ~43k | ~55 |
| private (whole repo) | 584 | ~9.4k | 165 |

In-scope OSS breakdown:

| Area | Files | Mentions | Notes |
|---|---|---|---|
| `rust-api/` | 2,048 | 27.6k | ~10.8k are crate imports (`pidash_db` 4.6k, `pidash_services` 2.6k, …); ~4.9k are `PIDASHCONV` issue refs (frozen); ~3.7k are `pi_dash/...` Python paths in port comments + `pi_dash.bgtasks.*` job names (frozen) |
| `apps/web_new` | 4,468 | 9.2k | ~4.4k are `// Copyright (c) Pi Dash contributors` headers; 2,162 `@pidash/*` imports |
| `runner/` | 157 | 2.9k | CLI binary, service units, env vars, self-update |
| `.github/` | 53 | 1.1k | workflow names, paths, image names |
| `packages/api-client`, `packages/kit` | 315 | 460 | `@pidash/api-client`, `@pidash/kit` (only `web_new` uses these) |
| `desktop/`, `pidash-ipc/` | 44 | 700 | Tauri config, IPC socket/pipe names |
| `deployments/`, `docs/`, `skill/`, root docs | ~45 | ~1.1k | |

### 2.2 Spelling variants

`pidash` (22.6k) · `Pi Dash` / `pi dash` / `Pi-Dash` / `Pidash` (~16k) · `pi_dash` (9.1k) · `PIDASH` / `PI_DASH` (8.2k) · `@pi-dash/` + `@pidash/` (5.8k) · `pi-dash` (2.3k) · `PiDash` / `piDash` (~100). Target map in §4.

### 2.3 Things that would break prod if renamed

The research found these **contracts with running systems**, which is why a blind `sed` is unsafe:

| # | String(s) | Location | Depended on by | Breaks if renamed |
|---|---|---|---|---|
| F1 | `pi_dash.bgtasks.*` (~30 Celery task names) | `rust-api/crates/jobs`, `services` | Python workers, messages already in the broker | Jobs routed to nobody; queued jobs fail |
| F2 | JWT `iss: "pi-dash-cloud"`, `aud: "pi-dash"` | rust-api auth, rust-cloud, home-page | Tokens signed by home-page; tokens in flight | Every login rejected |
| F3 | Cookies `pidash_access`, `pidash_refresh` | rust-cloud, web_new | Live browser sessions | Everyone logged out |
| F4 | Deep-link schemes `pidash://` (desktop `tauri.conf.json` `schemes`, mobile `app.json` `scheme`), `pidash://auth/callback` | desktop, mobile, rust-cloud auth | OS registration by installed apps; OAuth redirect allowlists | Desktop/mobile sign-in breaks for existing installs |
| F5 | Token prefixes `pi_dash_api_`, `pi_dash_wh_` | rust-api auth, webhooks | API keys and webhook secrets stored in DB / users' scripts | Existing keys/webhooks rejected |
| F6 | MCP tool names `pidash_*` (~25), `serverInfo.name: "pidash-cloud"` | `rust-cloud/crates/cloud-api/src/mcp` | Claude.ai connector, Claude/Codex plugins, users' MCP configs | Their tool calls fail |
| F7 | Runner CLI: binary `pidash`, cargo package `pidash` (cargo-dist app name + release asset names `pidash-<target>.*`, `pidash-installer.sh`, axoupdater receipt), `ProjectDirs("pidash","pidash")` config/data dirs, keyring service `pidash`, systemd `pidash.service`, launchd `so.pidash.daemon`, socket `pidash.sock`, Windows pipe `\\.\pipe\pidash-<id>`, MSI `Name='pidash'` + `UpgradeCode` | `runner/`, `pidash-ipc/`, `dist-workspace.toml`, `runner/wix/main.wxs` | Every installed runner; `pidash update`; desktop app ↔ bundled runner IPC | Updates 404; two daemons; config/credentials lost; desktop can't reach runner |
| F8 | Runner env vars `PIDASH_*` (30 read by runner; `PIDASH_ISSUE_IDENTIFIER`, `PIDASH_RUN_ID`, `PIDASH_PROJECT`, `PIDASH_WORKSPACE_SLUG`, `PIDASH_TOKEN`, `PIDASH_API_URL` exported to agents) | `runner/src` | Users' shell/service env; agent processes; skills | Runner misconfigured; agents lose issue context |
| F9 | `pidash` CLI command text in **server-rendered prompts** (~128 mentions in rust-api: `prompting.rs`, `fire_tick.rs`, `handlers_finish.rs`, …) | rust-api | Agents on runners of **any** installed version | Agents run `opendash …` on runners that don't have it |
| F10 | `.pidash/workpad.md`, `.pidash/context.md` in repos | runner, prompts | Agents' working trees, existing worktrees | Workpad history lost |
| F11 | Desktop app IDs: OSS `com.airepublic.pidash.oss`, cloud `com.airepublic.pidash`, Mac App Store/MS Store entitlements; updater manifest at `pidash.airepublic.com` + bucket `pidash-desktop-releases` | `desktop/` (both repos) | Installed apps, store listings, signing, keychain, auto-update | Store listing orphaned; data dir/keychain lost; updates stop |
| F12 | Mobile `bundleIdentifier`/`package` `com.airepublic.pidash`, Expo slug `pidash-mobile` | private `apps/mobile/app.json` | App Store / Play listings, EAS project | Becomes a different app |
| F13 | Binaries **inside images**: `pidash-api` (entrypoints), `pidash-cloud`, `pidash-migrate` (prod `docker-compose.rust.ecr.yaml` runs `exec pidash-migrate up`) | `rust-api/bin/*`, private `docker-compose.rust.ecr.yaml`, `.github/workflows/rust-cloud-image.yml` | Prod compose files and task commands | Container fails to start |
| F14 | Prod env/config keys `PIDASH_*`, `PI_DASH_*` (`PIDASH_CONFIG_ENV_KEYS`, `PIDASH_EDITION_MODULE`, `PIDASH_BEAT_ONLY`, `PI_DASH_URL`, …) and SSM paths `/pidash/config/{prod,test,rust-prod,rust-test}/` | config registry, private `deployments/`, `.github/` | Prod task env, SSM | Service boots with missing config |
| F15 | Private Django app labels `pi_dash_cloud_{quotas,billing,airepublic}` | `pi_dash_cloud/*/apps.py` | Table names + `django_migrations` rows | Missing tables |
| F16 | Infra: ECR repos, ECS/EC2 services (`pidash-web`, `pidash-live`, `pidash-cloud-*`, `pidash-migrate`), DB `pi-dash-db`, redis `pi-dash-redis`, RabbitMQ vhost `pidash`, S3 buckets (`pidash-desktop-releases`, `pi-dash-marketing`), CI runners `pidash-ci-runners` | private `deployments/`, `.github/` | Prod | Outage; S3 buckets cannot be renamed at all |
| F17 | Browser storage keys `pidash:*`, `pidash-builtin`, `pidash_cli_login`, … (~25) | `apps/web_new/src` | Users' saved UI state, in-flight CLI login handshakes | UI preferences reset; CLI login flows break mid-way |
| F18 | Domains `pidash.airepublic.com`, `apipidash.airepublic.com` | everywhere | Users, OAuth providers, CORS/CSRF allowlists, desktop updater | Sign-in, CORS, updates |

### 2.4 Two test suites that check visible text against the old code

- **Rust ↔ Django contract tests** (`rust-api/contract-tests/`, 29 workflows with `PIDASH_CONTRACT_BACKEND=django` and the Rust matrix) use **Django as the oracle** and compare bytes. Any Rust server-side text change (emails, error messages, rendered prompts, golden fixtures under `rust-api/fixtures/`) fails parity against unchanged Django. ⇒ Server-side **visible text** changes wait until the Django oracle is retired, or the harness gets a brand normalizer (§6.4).
- **web_new parity e2e** (`apps/web_new/e2e/parity/`) compares against the old frontend. Assertions that check product text need the same normalizer.

### 2.5 Useful facts

- web_new already centralizes the brand: `apps/web_new/src/features/instance/brand.ts` (`PRODUCT_NAME = "Pi Dash"`).
- The runner welcome payload already carries `min_runner_version` (`runner/src/cloud/protocol.rs:286`): the server can force runners to upgrade before it switches prompts to the new CLI name (F9).
- Private `rust-cloud` reaches OSS only through `pidash-sdk` as a git dependency at `OSS_PIN` (`rust-cloud/Cargo.toml`). The OSS crate rename therefore lands in private as a **single dependency-line change plus import rewrite**, gated by the pin bump.
- OSS Django app labels (`db`, `runner`, …) do not contain the name, so OSS tables are unaffected in any case.
- Copyright headers (`// Copyright (c) Pi Dash contributors`, ~4.8k files in scope) are a legal question tied to the open header-cleanup work (legal entity name not yet confirmed). Out of the mechanical rename (§9).

## 3. Scope

### In scope

**OSS:** `rust-api/`, `runner/`, `pidash-ipc/`, `desktop/`, `apps/web_new/`, `packages/kit/`, `packages/api-client/`, `apps/proxy/`, `deployments/`, `.github/`, `docs/`, `skill/`, root `README*.md`, `AGENTS.md`, `CONTRIBUTING.md`, `RELEASING.md`, `SECURITY.md`, `setup.sh`, root `Cargo.toml`, `dist-workspace.toml`, `package.json`, compose files, logos (`pi-symbol-*.svg`, `images/`).

**Private:** `rust-cloud/`, `ee-overlay/apps/web_new/`, `desktop/`, `apps/mobile/`, `plugins/`, `deployments/` (text only — infra names frozen), `.github/`, `docker/`, root docs.

### Excluded (leave as is until deleted)

**OSS:** `apps/api`, `apps/web`, `apps/space`, `apps/admin`, `apps/live`, `packages/{ui,propel,editor,utils,services,types,constants,i18n,hooks,shared-state,decorators,logger,codemods,tailwind-config,typescript-config}`, `.ai_design/`.
**Private:** `pi_dash_cloud/`, `pi_dash_cloud.egg-info/`, `ee-overlay/apps/{api,web,admin}`, `ee-overlay/packages/`, `.ai_design/`.

> Open question Q1: confirm `space`, `admin` and `live` are deleted along with `apps/web`. If one survives, it keeps the `@pi-dash/*` packages and is renamed in a follow-up after `apps/web` is gone.

## 4. Name map

| Form | Old | New | Used for |
|---|---|---|---|
| Display | `Pi Dash` | `Open Dash` | UI, docs, emails, window titles |
| Pascal | `PiDash` | `OpenDash` | Types, file names (`PiDash.entitlements` stays — F11) |
| camel | `piDash` | `openDash` | TS identifiers |
| kebab | `pi-dash` / `pidash-` (crate) | `open-dash` / `opendash-` | crates, folders, repo |
| snake | `pi_dash` / `pidash_` (crate ident) | `open_dash` / `opendash_` | Rust idents, modules |
| flat | `pidash` | `opendash` | new CLI alias, Rust idents |
| SCREAMING | `PIDASH_` / `PI_DASH_` | `OPENDASH_` / `OPEN_DASH_` | new env aliases only |
| npm scope | `@pidash/*` | `@open-dash/*` | `kit`, `api-client` |

Decision Q2: crates use `opendash-*` (mirrors today's `pidash-*` with no hyphen in the brand). Confirm before P1.

## 5. Phases

Each phase is shippable alone and prod-neutral. Order matters only where noted.

### P0 — Decisions (no code)

- Approve the name map (§4), Q1, Q2.
- Check availability: domain(s), npm scope `@open-dash`, crates.io names (if ever published), GitHub org/repo names, trademark search for "Open Dash"/"OpenDash".
- Legal: copyright-holder text for headers (§9).

### P1 — Guardrails (1 PR per repo)

1. `docs/rename/frozen-identifiers.md` (OSS) and the same in private: the exact strings from §2.3, each with its reason and owner. This file *is* the spec for F1–F18.
2. `tools/rename/` (OSS) — the rename tool (§6.1), with the include list (§3) and the frozen list as inputs; used by both repos.
3. CI check `rename-guard`:
   - fails if a PR changes or removes any line containing a frozen string, unless the PR carries a `rename-frozen-ok` label;
   - fails if a PR labelled `rename` adds or edits a migration (`rust-api/crates/db/migrations`, `rust-cloud/crates/cloud-migration`, any `migrations/`);
   - after P4: fails on new `pidash`/`Pi Dash` occurrences inside in-scope folders that are not on the frozen list.

### P2 — Make new names work beside the old ones (runner release, then wait)

Runner only. Released and adopted **before** anything starts emitting new names.

| Item | Change | Notes |
|---|---|---|
| CLI alias | Installers (`install.sh`, `install.ps1`, MSI) and `pidash update` create `opendash` next to `pidash` (symlink on unix; hardlink or `opendash.cmd` shim on Windows). The binary is argv[0]-agnostic. | Keep cargo package and binary named `pidash` (F7) so release assets, `pidash-installer.sh` and axoupdater keep working for every installed version. |
| Env vars (user-set) | Read `OPENDASH_X` first, fall back to `PIDASH_X`, for user-set vars: `API_URL`, `TOKEN`, `CONFIG_DIR`, `DATA_DIR`, `LOG`, `KEYRING`, `CONTAINMENT`, `ALLOW_OPERATOR`, `RELEASE_DOWNLOAD_URL`, `RELEASE_SOURCE_URL`. One helper `env_var("API_URL")` in `runner/src/util/`; no call site reads `PIDASH_*` directly afterwards. | Test-only vars (`PIDASH_TEST_*`) are not aliased. |
| Env vars (exported to agents) | Export **both** `PIDASH_*` and `OPENDASH_*` (`ISSUE_IDENTIFIER`, `RUN_ID`, `PROJECT`, `PROJECT_ID`, `WORKSPACE_SLUG`, `TOKEN`, `API_URL`, `AGENT_*`). | Skills and prompts keep using `PIDASH_*` until P6. |
| Frozen | Config/data dirs, keyring service, `pidash.service`, `so.pidash.daemon`, `pidash.sock`, named pipe, MSI identity, `.pidash/` workpad folder. | Users never type these; moving them risks two daemons or lost credentials. |
| Help text | `about`/`long_about` and messages say "Open Dash"; the command stays shown as `pidash` until P6. | |

Rollout: release → test env → prod. The server raises nothing yet.

### P3 — Visible text, clients (any time after P1)

Text only; no identifier changes. Can run in parallel with P2.

| Area | Change |
|---|---|
| web_new | `brand.ts` `PRODUCT_NAME = "Open Dash"`; replace remaining literal "Pi Dash" UI strings with `PRODUCT_NAME` (catches the long tail; ~650 non-header literals); page titles, meta, manifest `name`/`short_name`, favicon/logo assets. Parity e2e: assert against `PRODUCT_NAME` or the normalizer (§6.4). |
| Desktop (OSS + private overlays) | `productName` "Open Dash" (and "Open Dash Test" in `tauri.test.json`); window titles; About; icons. **Not** `identifier`, schemes, updater endpoint, entitlements (F4, F11). |
| Mobile | `app.json` `name` "Open Dash"; icons/splash. **Not** `slug`, `scheme`, `bundleIdentifier`, `package` (F4, F12). |
| Plugins | `displayName`, descriptions, README in `plugins/{claude,codex}/pidash`. **Not** plugin `name` or folder (F6). |
| Docs | READMEs (OSS), `docs/`, `RELEASING.md`, `CONTRIBUTING.md`, `skill/` prose, runner `README.md`, installer messages. Install commands keep `pidash` and the existing URLs. |
| Store listings | App Store / Play / MS Store display names and screenshots (manual, outside the repos). |

Must verify per OS before release (§7): changing `productName` changes the macOS bundle folder name (`Open Dash.app`), the Windows install folder and uninstall entry, and the Linux `.desktop` name. Test an **in-place update from the current release** on each OS through the real updater and confirm one app remains, data/sign-in persist, and the deep link still opens it.

### P4 — Code identifiers (one coordinated OSS + private pair)

Preconditions: P1 merged; open branches that touch in-scope folders merged or rebased (`pideskapp-19`, `pideskapp-44`, current feature branches); a short merge freeze announced (target: one working day).

**OSS PR (generated by `tools/rename`, plus hand fixes):**

| Item | Old → New |
|---|---|
| rust-api crates (package + lib names) | `pidash-{api,api-bin,auth,compat,db,jobs,ops,sdk,services,storage,types}` → `opendash-*`; idents `pidash_db` → `opendash_db`, … (~10.8k import sites) |
| IPC crate + folder | `pidash-ipc/` → `opendash-ipc/`, `pidash_ipc` → `opendash_ipc` (crate only — socket/pipe names frozen, F7) |
| Desktop crate | `pi-dash-desktop` → `open-dash-desktop` |
| Runner internals | modules such as `runner/src/pidash_agent/` → `opendash_agent/`, types `PiDash*` → `OpenDash*`; **package `pidash` and binary `pidash` unchanged** (F7) |
| Binaries inside images | `[[bin]]` names `pidash-api`, `pidash-cloud`, `pidash-migrate` **unchanged** (F13) — only package names change. Optional later: add `opendash-*` symlinks in the images. |
| npm | `@pidash/kit` → `@open-dash/kit`, `@pidash/api-client` → `@open-dash/api-client` (2,162 imports in web_new + tsconfig paths, vite aliases, turbo filters) |
| Root package | `pi-dash` → `open-dash` in root `package.json` |
| Paths | ~55 in-scope files/folders containing the name |
| Locks | regenerate `Cargo.lock` (root, `rust-api/`, `desktop/src-tauri/`) and `pnpm-lock.yaml` |
| CI | workflow names/filters that reference renamed paths and crates (`-p pidash-api` → `-p opendash-api`, cache keys, `paths:` filters) |

**Private PR (same tool, private include list):**

| Item | Old → New |
|---|---|
| OSS dependency | `pidash-sdk = { git = …, package = "pidash-sdk" }` → `opendash-sdk = { …, package = "opendash-sdk" }`; `OSS_PIN` → the P4 OSS merge commit |
| Cloud crates | `pidash-cloud-{api,db,migration}`, `pidash-cloud-bin` → `opendash-cloud-*` (package names); binaries `pidash-cloud`, `pidash-migrate` unchanged (F13) |
| ee-overlay web_new | `@pidash/*` → `@open-dash/*` imports (few) |
| Mobile | `@private-pi-dash/mobile` → `@private-open-dash/mobile` (package name only) |
| CI | crate names in `cargo -p`, workflow names |

Merge order: OSS PR first → private PR that moves `OSS_PIN` to it, in the same hour. Then deploy to test, then prod as a normal release.

Not renamed in P4: everything in §2.3 (enforced by `rename-guard`), comments that point at Python paths (`pi_dash/app/...` — they refer to excluded code and disappear with it), `PIDASHCONV-*` references.

### P5 — Server text, domains, repos

Server-side visible text (Rust emails, error messages, rendered prompt prose, `rust-api/fixtures/*` goldens) — **after the Django oracle is retired** (§2.4), or earlier with the normalizer from §6.4. Prompt prose says "Open Dash", but **CLI commands in prompts stay `pidash …`** until P6.

Domains:
1. Add `opendash.<tld>` (and API host) as **additional** hosts: TLS, load balancer, CORS/CSRF trusted origins (Rust config registry + the desktop allowlist documented in private `desktop/README.md`), OAuth provider redirect URIs (Google/GitHub/…), email sender domain (SPF/DKIM).
2. Serve both. The desktop updater manifest stays on `pidash.airepublic.com` (F11/F18) for good, or until a release that also knows the new host has saturated.
3. Optionally redirect the web app's old host → new host (301) after a soak. API hosts **do not redirect** (runners, CLI, MCP clients would hit cross-host auth issues); they stay served.

Repos: rename on GitHub `pi-dash` → `open-dash`, `private-pi-dash` → `private-open-dash`, `pi-dash-skill` → `open-dash-skill`. GitHub redirects git and web URLs, so installed runners (`releases/latest/download/...`), `OSS_PIN` git deps and CI checkouts keep working. Still update:
- `rust-cloud/Cargo.toml` git URL, installer URLs, README badges, `RELEASING.md`, the CI checkout path `/home/runner/work/pi-dash/pi-dash` (comment in `dist-workspace.toml`), `PIDASH_OSS_CHECKOUT` defaults;
- **never** create a new repo named `pi-dash` afterwards (that breaks the redirect).

Skill: publish `@airepublic/opendash-skill-installer`; deprecate `@airepublic/pidash-skill-installer` with `npm deprecate` pointing at it (keep it installable).

MCP (optional): register `opendash_*` tool names **beside** `pidash_*` (same handlers) and a new connector display name; keep `pidash_*` permanently (F6).

### P6 — Flip defaults, then clean up (after adoption data)

When runner telemetry shows ≥ the P2 release on essentially all active runners:
1. Raise `min_runner_version` to the P2 release (§2.5).
2. Prompts and skills switch CLI text to `opendash …` and env vars to `OPENDASH_*` (F9, F8).
3. CLI help shows `opendash` as the command name.

Never removed: everything in §2.3. Optionally removed after a further deprecation window: nothing user-facing is worth removing — the `pidash` alias costs nothing and outlives old tutorials and scripts.

## 6. Mechanics

### 6.1 Rename tool (`tools/rename/`)

A script (Python, run with `-I`), not `sed`:

- **Inputs:** `include.txt` (folders/files from §3), `frozen.txt` (exact strings and regexes from §2.3), `map.toml` (§4, ordered longest-first so `pidash_db` is handled before `pidash`).
- **Token-aware replace:** matches whole identifier tokens per variant (`\bpidash_(db|services|…)\b`, `@pidash/`, `"Pi Dash"` …); a match overlapping a frozen span is skipped. Frozen spans are found first per line.
- **Path moves** with `git mv`, then content rewrite, so history follows the files.
- **Modes:** `--phase text` (P3/P5: display forms only), `--phase code` (P4: crate/package/module identifiers), `--dry-run` prints a per-folder count table and a sample of every distinct rewrite, and lists every remaining occurrence it skipped and why.
- **Idempotent:** a second run is a no-op (CI runs `--dry-run` and requires zero diffs after P4).
- **Excluded always:** `.ai_design/`, `PIDASHCONV|PIDESKAPP|NEWPIDASH-\d+`, `Copyright (c) Pi Dash contributors` (until §9 is decided), lock files (regenerated instead), binary files.

### 6.2 Env-var alias helper (runner)

```rust
// runner/src/util/env.rs
pub fn var(suffix: &str) -> Option<String> {
    std::env::var(format!("OPENDASH_{suffix}")).ok()
        .or_else(|| std::env::var(format!("PIDASH_{suffix}")).ok())
}
pub fn export_both(cmd: &mut Command, suffix: &str, value: &str) { /* sets both */ }
```

A lint (grep in CI) bans new direct `env::var("PIDASH_` reads in `runner/src` outside this file.

### 6.3 Version-skew rules

During every deploy, old and new server pods, old and new runners and old desktop/mobile builds run together. Therefore:

1. **Accept before emit.** Any new name is first accepted (P2) and only later emitted (P6).
2. **Server never assumes the runner version** for names it renders into prompts; the switch is gated by `min_runner_version`.
3. **No rename PR changes a wire format** (JSON field names, header names, cookie names, token prefixes, MCP names, queue/task names). `rename-guard` enforces this via the frozen list.

### 6.4 Brand normalizer for parity tests

For the two parity suites (§2.4), a single helper replaces `Open Dash` with `Pi Dash` in the **Rust/web_new side's** response before comparison (contract harness `_harness/` and `apps/web_new/e2e/parity/drivers`). This lets P3/P5 text ship before Django and the old frontend are deleted. It is removed together with the oracles.

## 7. Verification

Per phase, in the test environment (`/pidash/config/rust-test/`) before prod:

| Check | P2 | P3 | P4 | P5 |
|---|---|---|---|---|
| `rename-guard` green; zero migrations in diff | ✓ | ✓ | ✓ | ✓ |
| Full builds: rust-api, rust-cloud, runner (all cargo-dist targets via `dist plan`), desktop, web_new, mobile | ✓ | ✓ | ✓ | |
| Contract tests: Django matrix + Rust matrix (`KNOWN_RUST_FAILURES.md` unchanged) | | | ✓ | ✓ |
| Web: existing session survives deploy (no re-login); saved UI state intact | | ✓ | ✓ | ✓ |
| CLI: `pidash` and `opendash` both work; `PIDASH_*` and `OPENDASH_*` both honored; `pidash update` from the **previous** release succeeds | ✓ | | ✓ | |
| Runner on the **previous** release still enrolls, runs an issue, writes the workpad, and its agent can call `pidash …` | ✓ | | ✓ | ✓ |
| Desktop: in-place update from current release on macOS/Windows/Linux; one app, data + sign-in kept, `pidash://` link opens it, bundled runner IPC connects | | ✓ | ✓ | |
| MCP: Claude.ai connector + Claude/Codex plugins call `pidash_*` tools | | | ✓ | ✓ |
| API key with `pi_dash_api_` prefix + webhook delivery with `pi_dash_wh_` secret | | | ✓ | ✓ |
| Queued Celery job published before the deploy runs after it | | | ✓ | |
| Login across new + old domains; OAuth providers; CORS from desktop | | | | ✓ |

Testing never runs `pidash runner add`/install/`systemctl` against the live service on the dev machine; use a throwaway user or container.

## 8. Rollback

- P2/P3/P4: plain revert-and-redeploy. Nothing stored changed, and no names on the wire changed.
- P2 is additive: an older runner simply lacks the alias; downgrading leaves an orphan `opendash` symlink (harmless).
- P5 domains: removing the new hosts is safe while the old ones are still served (they always are).
- P6: lower `min_runner_version` and revert the prompt text.

## 9. Copyright headers (separate decision)

~4.8k in-scope files carry `// Copyright (c) Pi Dash contributors` (web_new 4,447, api-client 228, kit 82); `COPYRIGHT_CHECK.md` and `.github/workflows/copyright-check.yml` enforce headers; private has `license-headers.toml`. Changing the holder text is a legal decision tied to the open header-cleanup work (blocked on confirming the legal entity name). Once decided, it is a one-line change to the header template plus one tool run (`tools/rename --phase headers`), in its own PR. Not a prerequisite for any other phase.

## 10. Open questions

| # | Question | Default if unanswered |
|---|---|---|
| Q1 | Are `apps/space`, `apps/admin`, `apps/live` deleted with `apps/web`? | Treated as excluded |
| Q2 | Crate prefix `opendash-` vs `open-dash-` | `opendash-` |
| Q3 | New domain(s), and should the web host 301 after a soak? | Add host, no redirect until decided |
| Q4 | Register `opendash_*` MCP tool aliases? | No; only display names change |
| Q5 | Store listing renames (App Store, Play, MS Store): who, when | With P3 |
| Q6 | Copyright holder text (§9) | Unchanged |
| Q7 | Freeze window for P4 | One working day, announced in advance |

## Appendix A — Phase → PR list

| Phase | OSS | Private |
|---|---|---|
| P1 | frozen list + `tools/rename` + `rename-guard` | frozen list + `rename-guard` |
| P2 | runner: alias install, env helper, dual export, help text | — |
| P3 | web_new brand, desktop productName, docs/README, parity normalizer | desktop overlays, mobile name, plugins display, docs |
| P4 | code rename (generated) | code rename + `OSS_PIN` (generated) |
| P5 | server text + fixtures; repo rename follow-ups | domains/infra allowlists (deployments), skill installer |
| P6 | prompts/skills/help → `opendash`; `min_runner_version` | plugin skills → `opendash` |

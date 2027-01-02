# Frozen identifiers

These names cross a process, machine, storage, or version boundary, so no
rename PR changes them. Source: `.ai_design/rename_open_dash/design.md`
§2.3 (rev 2); that section is the rationale, this file is the enforceable
list. `rename-guard` (`.github/workflows/rename-guard.yml`) fails a PR
labelled `rename` when the occurrence count of any string below changes
versus the base, when a migration file is added or edited, or when a
`--phase code` PR's diff differs from `tools/rename --phase code` output
(plus lock files). Workflow file add/delete/rename and job-ID changes are
also rejected (G2).

Machine-readable: every fenced `frozen` block holds exact strings, one per
line (a block may span lines for multi-line fragments). Every fenced
`frozen-re` block holds one Python regex per line. `tools/rename` and
`rename-guard` parse these blocks; prose around them is ignored. Keep each
entry on its own line(s) with no extra quoting.

Ownership: each row names its owner. `private-pi-dash` does not copy this
file: its guard reads this file plus its own
`docs/rename/frozen-identifiers.md`, which holds the private-only rows
(prod deployment names) that this public repo does not publish. One string may appear under several rows (different
owners); the guard counts each distinct string once.

Evolving this list (all must hold, otherwise the guard fails the PR):

- A string that stays listed in both base and PR must occur exactly as
  often in both trees.
- Added or removed entries are allowed only together with the code change
  they describe, and are surfaced by the guard for reviewer attention.

The PR that introduces this file is itself exempt: it must NOT carry the
`rename` label, because there is no baseline to count against yet.

## A. Server to clients on the wire

Since design P6 (rev 4) the server also accepts the Open Dash spelling of
A1, A2, A4, A5, A6, A8, A10 and A12 (job names, token issuer, session
cookies, run and skip-dispatch headers, done-signal fence, API-key prefix,
desktop session key). Nothing emits the new spelling yet, so every entry
below stays frozen: it is still what is sent and stored.

### A1. Job names `pi_dash.bgtasks.*`

Owner: OSS (`rust-api`); consumed by private `rust-cloud` and
`contract-tests/parity/job_inventory.py`. Reason: stored in the Postgres
`rust_job_queue` table (no broker); during a rolling deploy a row written
by an old pod and claimed by a new worker fails with
`unknown task <name>`. Job names are the full dotted task paths below.

```frozen
pi_dash.bgtasks.agent_ticker.fire_tick
```

```frozen
pi_dash.bgtasks.agent_ticker.scan_due_tickers
```

```frozen
pi_dash.bgtasks.analytic_plot_export.analytic_export_task
```

```frozen
pi_dash.bgtasks.analytic_plot_export.export_analytics_to_csv_email
```

```frozen
pi_dash.bgtasks.cleanup_task.delete_api_logs
```

```frozen
pi_dash.bgtasks.cleanup_task.delete_email_notification_logs
```

```frozen
pi_dash.bgtasks.cleanup_task.delete_issue_description_versions
```

```frozen
pi_dash.bgtasks.cleanup_task.delete_page_versions
```

```frozen
pi_dash.bgtasks.cleanup_task.delete_webhook_logs
```

```frozen
pi_dash.bgtasks.copy_s3_object.copy_s3_objects_of_description_and_assets
```

```frozen
pi_dash.bgtasks.deletion_task.hard_delete
```

```frozen
pi_dash.bgtasks.deletion_task.restore_related_objects
```

```frozen
pi_dash.bgtasks.deletion_task.soft_delete_related_objects
```

```frozen
pi_dash.bgtasks.dummy_data_task.create_dummy_data
```

```frozen
pi_dash.bgtasks.email_notification_task.send_email_notification
```

```frozen
pi_dash.bgtasks.email_notification_task.stack_email_notification
```

```frozen
pi_dash.bgtasks.event_tracking_task.track_event
```

```frozen
pi_dash.bgtasks.export_task.issue_export_task
```

```frozen
pi_dash.bgtasks.exporter_expired_task.delete_old_s3_link
```

```frozen
pi_dash.bgtasks.file_asset_task.delete_unuploaded_file_asset
```

```frozen
pi_dash.bgtasks.forgot_password_task.forgot_password
```

```frozen
pi_dash.bgtasks.git_sync_task.post_completion_comment
```

```frozen
pi_dash.bgtasks.git_sync_task.sync_all_bindings
```

```frozen
pi_dash.bgtasks.git_sync_task.sync_one_binding
```

```frozen
pi_dash.bgtasks.github_sync_task.sync_one_repo
```

```frozen
pi_dash.bgtasks.issue_activities_task.issue_activity
```

```frozen
pi_dash.bgtasks.issue_automation_task.archive_and_close_old_issues
```

```frozen
pi_dash.bgtasks.issue_automation_task.archive_old_issues
```

```frozen
pi_dash.bgtasks.issue_description_version_sync.schedule_issue_description_version
```

```frozen
pi_dash.bgtasks.issue_description_version_sync.sync_issue_description_version
```

```frozen
pi_dash.bgtasks.issue_description_version_task.issue_description_version_task
```

```frozen
pi_dash.bgtasks.issue_version_sync.issue_task
```

```frozen
pi_dash.bgtasks.issue_version_sync.schedule_issue_version
```

```frozen
pi_dash.bgtasks.issue_version_sync.sync_issue_version
```

```frozen
pi_dash.bgtasks.logger_task.process_logs
```

```frozen
pi_dash.bgtasks.loop.fire_loop_target
```

```frozen
pi_dash.bgtasks.loop.scan_due_targets
```

```frozen
pi_dash.bgtasks.magic_link_code_task.magic_link
```

```frozen
pi_dash.bgtasks.notification_task.notifications
```

```frozen
pi_dash.bgtasks.page_transaction_task.page_transaction
```

```frozen
pi_dash.bgtasks.page_version_task.track_page_version
```

```frozen
pi_dash.bgtasks.project_add_user_email_task.project_add_user_email
```

```frozen
pi_dash.bgtasks.project_invitation_task.project_invitation
```

```frozen
pi_dash.bgtasks.recent_visited_task.recent_visited_task
```

```frozen
pi_dash.bgtasks.scheduler.fire_scheduler_binding
```

```frozen
pi_dash.bgtasks.scheduler.scan_due_bindings
```

```frozen
pi_dash.bgtasks.storage_metadata_task.get_asset_object_metadata
```

```frozen
pi_dash.bgtasks.user_activation_email_task.user_activation_email
```

```frozen
pi_dash.bgtasks.user_deactivation_email_task.user_deactivation_email
```

```frozen
pi_dash.bgtasks.user_email_update_task.send_email_update_confirmation
```

```frozen
pi_dash.bgtasks.user_email_update_task.send_email_update_magic_code
```

```frozen
pi_dash.bgtasks.webhook_task.model_activity
```

```frozen
pi_dash.bgtasks.webhook_task.send_webhook_deactivation_email
```

```frozen
pi_dash.bgtasks.webhook_task.webhook_activity
```

```frozen
pi_dash.bgtasks.webhook_task.webhook_send_task
```

```frozen
pi_dash.bgtasks.work_item_link_task.crawl_work_item_link_title
```

```frozen
pi_dash.bgtasks.workspace_invitation_task.workspace_invitation
```

```frozen
pi_dash.bgtasks.workspace_seed_task.workspace_seed
```

```frozen
pi_dash.license.bgtasks.tracer.instance_traces
```

### A2. Runner-token issuer `pi-dash-cloud`

Owner: OSS. Reason: runner access tokens (~1 h TTL) are minted and
verified by rust-api; a rename rejects tokens in flight during the deploy.
P6 step 1 is done: `jwt::decode_access_token` accepts both this issuer
and `open-dash-cloud`. The writer stays on this issuer (OPENDASH-502):
the Django fallback verifier (`apps/api/pi_dash/runner/services/tokens.py`)
accepts only the old issuer and is still deployed as the prod rollback
target, so minting switches once that fallback is retired.

```frozen
pi-dash-cloud
```

### A3. iOS federation audience default

Owner: Private (`rust-cloud`); the issuer side is outside these repos.
Reason: the default audience of `PLATFORM_IOS_AUDIENCE`; anchored with the
config key because the bare value is renamed in P4 (root package). Exact
fragment from `rust-cloud/crates/cloud-db/src/config.rs`:

```frozen
PLATFORM_IOS_AUDIENCE", "pi-dash"
```

### A4. Session cookies

Owner: Private. Reason: live browser sessions.

```frozen
pidash_access
```

```frozen
pidash_refresh
```

### A5. Run-ID header

Owner: OSS (`runner`, `rust-api`). Legacy spelling, allowed only in its seam
(design §5 P6, OPENDASH-502). The runner now sends `X-Open-Dash-Run-Id`,
plus the legacy name (`runner/src/api_client.rs::LEGACY_RUN_ID_HEADER`)
while the Django fallback, which reads only the legacy name, stays the prod
rollback target; `rust-api` (`v1_work_items/perms.rs::run_id_header`) still accepts
`X-Pi-Dash-Run-Id` via its seam constant until P6 step 3 (`OPENDASH-503`):

```frozen
pub const RUN_ID_HEADER: &str = "X-Pi-Dash-Run-Id";
```

### A6. Skip-dispatch header

Owner: OSS. Legacy spelling, allowed only in its seam (design §5 P6,
OPENDASH-502). Callers now send `X-Open-Dash-Skip-Immediate-Dispatch`;
`rust-api` (`app_issues/handlers_core.rs`) still accepts
`x-pi-dash-skip-immediate-dispatch` via its seam constant until P6 step 3
(`OPENDASH-503`):

```frozen
const SKIP_DISPATCH_HEADER: &str = "x-pi-dash-skip-immediate-dispatch";
```

### A7. Webhook headers (retired)

Retired 2026-12-15. The space-named `X-Pi Dash-Event`, `-Delivery` and
`-Signature` headers were invalid HTTP: strict receivers rejected the
request (400) and lenient ones dropped the headers and the body, so no
receiver could rely on them. The Rust worker now sends
`X-Open-Dash-Event`, `X-Open-Dash-Delivery` and `X-Open-Dash-Signature`
(`rust-api/crates/jobs/src/tasks_webhooks/webhook_send.rs`). The legacy
Django `webhook_task.py` is unchanged. Nothing is frozen here any more.

### A8. Done-signal fence

Owner: OSS. Legacy spelling, allowed only in its seam (design §5 P6,
OPENDASH-502). No active prompt emits a done-signal fence; the server parser
(`rust-api/crates/types/src/orchestration/done_signal.rs`) accepts both
` ```open-dash-done ` and legacy ` ```pi-dash-done ` in one
regex seam until P6 step 3 (`OPENDASH-503`):

````frozen
regex::Regex::new(r"(?ms)^```(?:pi|open)-dash-done[ \t]*\n(?P<body>.*?)^```[ \t]*$")
````

### A9. MCP tool names and server name

Owner: Private (`rust-cloud`); consumed by Claude.ai connector and users'
MCP configs. Reason: tool names and server identity on the MCP wire.

```frozen
pidash_attach_github_pull_request
```

```frozen
pidash_comment_issue
```

```frozen
pidash_create_issue
```

```frozen
pidash_create_scheduler
```

```frozen
pidash_delete_scheduler
```

```frozen
pidash_get_issue
```

```frozen
pidash_get_project
```

```frozen
pidash_get_scheduler
```

```frozen
pidash_get_workpad
```

```frozen
pidash_install_scheduler
```

```frozen
pidash_list_all_projects
```

```frozen
pidash_list_comments
```

```frozen
pidash_list_github_pull_requests
```

```frozen
pidash_list_issue_relations
```

```frozen
pidash_list_issues
```

```frozen
pidash_list_projects
```

```frozen
pidash_list_scheduler_runs
```

```frozen
pidash_list_schedulers
```

```frozen
pidash_list_states
```

```frozen
pidash_move_issue
```

```frozen
pidash_relate_issues
```

```frozen
pidash_run_scheduler_now
```

```frozen
pidash_search_issues
```

```frozen
pidash_uninstall_scheduler
```

```frozen
pidash_unrelate_issues
```

```frozen
pidash_update_comment
```

```frozen
pidash_update_issue
```

```frozen
pidash_update_scheduler
```

```frozen
pidash_update_scheduler_binding
```

```frozen
pidash_update_workpad
```

```frozen
pidash_workspace_me
```

The server name value (frozen with its JSON quoting for precision):

```frozen
"name": "pidash-cloud"
```

### A10. API-key and webhook-secret prefixes

Owner: OSS (minting), Private (MCP OAuth check). Reason: MCP OAuth userinfo
refuses tokens without the prefix; changing the minting side alone breaks
MCP sign-in for new keys.

```frozen
pi_dash_api_
```

```frozen
pi_dash_wh_
```

### A11. Wire values: error source, error code, reserved slugs

Owner: OSS. Legacy spelling, allowed only in its seam (design §5 P6,
OPENDASH-502). Error sources (`opendash_runner`, `opendash_cloud`) and the
reconfigure error code (`opendash_agent_not_editable`) are now emitted under
the Open Dash spelling; legacy spellings are allowed only in their
client-acceptance and serde-alias seams until P6 step 3 (`OPENDASH-503`):

```frozen
#[serde(rename = "opendash_cloud", alias = "pidash_cloud")]
```

```frozen
#[serde(rename = "opendash_runner", alias = "pidash_runner")]
```

```frozen
case "pidash_agent_not_editable":
```

Reserved billing plan slugs stay frozen (design §5 P6: "Plan slugs stay:
they are billing identifiers"):

```frozen
pi-dash-pro
```

```frozen
pi-dash-ultimate
```

```frozen
pi-dash-enterprise
```

### A12. Session key

Owner: OSS. Legacy spelling, allowed only in its seam (design §5 P6,
OPENDASH-502). Desktop sign-in now writes `opendash_client`;
`pidash_auth::permissions::desktop::desktop_session_value` still reads
`pidash_client` as a fallback via its seam constant until P6 step 3
(`OPENDASH-503`):

```frozen
pub const DESKTOP_SESSION_KEY: &str = "pidash_client";
```

### A13. Prometheus metrics (retired)

Retired 2026-12-30 (design §5 P6, OPENDASH-502). Renamed outright in
`rust-api/crates/api/src/runner_runs/metrics.rs` from `pi_dash_*` to
`open_dash_runner_{online,busy,offline,paused}`, `open_dash_runs_active`,
`open_dash_approvals_pending`, and `open_dash_runs_failed_by_reason`.
Nothing is frozen here any more.

### A14. User agents and originator

Owner: OSS and Private. Reason: low risk individually, frozen to avoid
surprises with third-party allowlists. Frozen as the exact emission
literals (and the exact wire value for the originator): the bare `pidash/`
prefix is a substring of the `@pidash/` npm imports and `lib/pidash/`
paths that P4 renames, so it cannot be frozen as a substring.

```frozen
format!("pidash/{}", crate::RUNNER_VERSION)
```

```frozen
format!("pidash-cli/{}", crate::RUNNER_VERSION)
```

```frozen
pi-dash-github-sync
```

```frozen
pi-dash-gitlab-sync
```

```frozen
pi-dash-github-app
```

```frozen
"pidash-cloud"
```

The originator is frozen with its quoting: the bare value is a substring
of the `pidash-cloud-*` package names that P4 renames, while the quoted
wire value appears only where the binary or originator is meant
(originator emission, clap command name, tests, compose healthcheck).

## B. Stored data

### B1. Migration history tables

Owner: OSS and Private respectively. Reason: critical. Renaming makes the
migrator see no history and re-apply the baseline.

```frozen
pidash_schema_migrations
```

```frozen
pidash_cloud_schema_migrations
```

### B2. Bot username

Owner: OSS. Reason: the bot is looked up by username; a rename creates a
second bot.

```frozen
pi_dash_agent
```

### B3. Sample external source

Owner: OSS. Reason: stored in `issues.external_source`, used as a filter.

```frozen
pidash_sample
```

### B4. Device-flow token description

Owner: OSS. Reason: stored in `api_tokens.description` and matched; a text
edit orphans every existing CLI token.

```frozen
Issued by pidash auth login (device-code flow).
```

### B5. Community edition value

Owner: OSS. Reason: stored edition value.

```frozen
PI_DASH_COMMUNITY
```

### B6. Widget preference key

Owner: OSS (`rust-api`) and `apps/web_new`. Reason: stored widget key in
preference rows.

```frozen
new_at_pi_dash
```

### B7. Prompt section key and file

Owner: OSS. Reason: renaming the key or file orphans users' prompt-section
overrides; users' override bodies also contain `pidash …` commands, which
code cannot rewrite.

```frozen
pidash-cli
```

```frozen
prompting/sections/pidash-cli.md
```

### B8. Stored brand text

Owner: OSS. Reason: the P5 server-text PR (NEWPIDASH-455) changed the agent
display-name constant to the new product name (§6.5); existing rows keep
the old display name until the native migration
`rust/0003_agent_display_name_open_dash` (NEWPIDASH-456) renames them. The
old bot-name freeze is therefore spent and removed here (the guard reports
the removal as a notice). Frozen instead: the old-name constant the
migration's domain service matches on, and the manual reverse script's
exact SQL line, so no later text phase can rewrite either match. The remaining bot names (the agent's first name,
workspace-seed bot names, the failure-comment speaker label) moved to the
new name in #3719: new rows get it from the code, and native migration
`rust/0004_bot_names_open_dash` renames existing bot rows. Their old
code-line freezes are spent and removed here; frozen instead are that
migration's old-name constant and its reverse script's SQL lines (the
updates and the verification counts). The migration's test takes the old
name from that constant, so it needs no freeze of its own. Comments
already stored keep the old speaker label (§6.5: history). The bare
display fallback in `prompting/context.rs` and the OpenAPI meta name are
runtime-rendered, not stored, and stay unfrozen for P5.

```frozen
const AGENT_DISPLAY_NAME_BEFORE_OPEN_DASH: &str = "Pi Dash Bot";
```

```frozen
SET display_name = 'Pi Dash Bot' WHERE display_name = 'Open Dash Bot'
```

```frozen
const BOT_NAME_BEFORE_OPEN_DASH: &str = "Pi Dash";
```

```frozen
SET first_name = 'Pi Dash' WHERE first_name = 'Open Dash'
```

```frozen
SET display_name = 'Pi Dash' WHERE display_name = 'Open Dash'
```

```frozen
FROM users WHERE first_name = 'Pi Dash'
```

```frozen
FROM users WHERE display_name = 'Pi Dash'
```

### B9. Legal entity name in email footers (retired)

Retired 2026-12-15. The owner decided the legal entity is AI Republic, Inc.:
the email footers in `rust-api/templates/` and the copyright headers now
name it, and contributor headers read `Open Dash contributors` (design §9).
Nothing is frozen here any more.

## C. Runner and CLI on users' machines

### C1. Cargo package and binary `pidash`

Owner: OSS (`runner`). Reason: the package and binary name; the axoupdater
app name; `pidash update` and every installed version's installers look
these up. The MSI and installer file names below are stamped into release
tags, so they are frozen as literals.

```frozen
name = "pidash"
```

```frozen
new_for("pidash")
```

```frozen
pidash-installer.sh
```

```frozen
pidash-installer.ps1
```

Release archives match this shape (frozen as a pattern):

```frozen-re
pidash-(aarch64|x86_64)-[a-z0-9_.-]+\.(tar\.xz|zip)
```

### C2. Release tag (dual: `opendash-v` and legacy `pidash-v`)

Owner: OSS. Reason: installed runners up to 0.1.38 build download URLs
from `pidash-v<version>` (`tag_for`) and know no other tag, so every runner
release from 0.1.39 on is published under BOTH tags at the same commit,
`opendash-vX.Y.Z` (what new installs and every install link use) and
`pidash-vX.Y.Z` (what installed runners update from), with the same
binaries and per-tag install wrappers and signed manifests
(`docs/wiki/15-releasing.md`, "Dual tags"). Runners from 0.1.39 fetch
`opendash-v<version>` first and fall back to `pidash-v<version>` on a 404,
and accept a manifest for either tag of their version from a directory
(`install.sh` / `install.ps1`).

The bare `pidash-v` string was frozen here until 0.1.39; it is no longer
listed, so install links and docs may move to `opendash-v`. What keeps
the legacy tag alive is frozen instead: the legacy prefix in the runner,
the workflow deriving and publishing both tags, and the wrappers and
release tooling accepting both. Stopping the `pidash-v` tag is a
deliberate change to these entries, made only once no supported runner
predates 0.1.39.

```frozen
pub const LEGACY_TAG_PREFIX: &str = "pidash-v";
```

```frozen
pidash_tag="pidash-v$release"
```

```frozen
for t in "$TAG" "$OPENDASH_TAG"; do
```

```frozen
opendash-v[0-9]* | pidash-v[0-9]*) ;;
```

```frozen
-notlike 'pidash-v[0-9]*'
```

```frozen
(opendash|pidash)-v
```

### C3. Engine binary and layout

Owner: OSS. Reason: installed runners and desktop builds locate the
Pi Dash Agent relative to `pidash` / beside it.

```frozen
pidash-agent-engine
```

```frozen
pidash-agent-engine.exe
```

```frozen
lib/pidash/engine
```

### C4. Release-signer identity

Owner: OSS. Reason: installed runners accept only releases signed by
exactly this identity, built from the repo name (`CARGO_PKG_REPOSITORY`)
and the workflow file name. The workflow file itself is frozen under G2.
Neither the repo nor `release.yml` is ever renamed.

```frozen
The-AI-Republic/pi-dash
```

```frozen
"release.yml"
```

```frozen
"refs/heads/main"
```

### C5. Config/data dirs

Owner: OSS (`runner`, `desktop`). Reason: moving them loses config and
credentials. Frozen as the exact `ProjectDirs` constants. The home-folder
machine context moved to `~/.opendash/context.md` (with copy-on-first-use
from `~/.pidash/`) under C12 (OPENDASH-518).

```frozen
const QUALIFIER: &str = "so";
```

```frozen
const ORG: &str = "pidash";
```

```frozen
const APP: &str = "pidash";
```

```frozen
ProjectDirs::from(QUALIFIER, ORG, APP)
```

### C6. Keyring service

Owner: OSS. Reason: stored credentials.

```frozen
KEYRING_SERVICE: &str = "pidash"
```

### C7. Services

Owner: OSS (`runner/src/service/`). Legacy spelling, allowed only in its seam
(design §5 P6, OPENDASH-500). The runner installs and manages the Open Dash
background service (`opendash.service` on Linux systemd, `so.opendash.daemon`
on macOS launchd, `"OpenDash"` on Windows Task Scheduler). Install, update,
restart, and daemon startup handoff stop and remove the legacy Pi Dash service
when present so only one daemon runs on a machine (keeping the Open Dash
service when both exist after an interrupted install, and acting as a no-op
when only the Open Dash service exists). Uninstall removes either name.

The old spelling is pinned to its seam constants below until P6 step 3
(`OPENDASH-503`) removes it once no runners on the legacy service remain:

```frozen
pub(crate) const LEGACY_UNIT_NAME: &str = "pidash.service";
```

```frozen
pub(crate) const LEGACY_LABEL: &str = "so.pidash.daemon";
```

```frozen
pub(crate) const LEGACY_TASK_NAME: &str = "PiDash";
```

### C8. IPC socket and pipe

Owner: OSS (`pidash-ipc`). Legacy spelling, allowed only in its seam
(`pidash-ipc/src/lib.rs`, design §5 P6, OPENDASH-499). The runner listens on
`<runtime_dir>/opendash.sock` (and `\\.\pipe\opendash-<id>` on Windows, with
the same owner-only DACL from PIDESKAPP-152) and also dual-listens on the
legacy `pidash.sock` / `\\.\pipe\pidash-<id>` so older desktop and CLI builds
keep connecting. `pidash_ipc::Client::connect` tries the Open Dash socket or
pipe first and falls back to the legacy spelling when the primary endpoint is
absent, so new desktop and CLI builds talk to both older (e.g. 0.1.39) and new
runners.

The old spelling is pinned to its seam constants below until P6 step 3
(`OPENDASH-503`) removes it once runner telemetry (`runner.runner_version`)
shows no runners left that listen only on the old name:

```frozen
pub const LEGACY_IPC_SOCKET_NAME: &str = "pidash.sock";
```

```frozen
pub const LEGACY_WINDOWS_PIPE_PREFIX: &str = r"\\.\pipe\pidash-";
```

### C9. MSI identity

Owner: OSS (`runner/wix/main.wxs`). Reason: Windows upgrade identity.

```frozen
Name='pidash'
```

```frozen
28C00FE4-83DD-4D77-9AC9-22FC8736C353
```

### C10. `PIDASH_*` environment variables

Owner: OSS (`runner`, `desktop`, agents, skills, users' overrides).
Reason: users' env, systemd units, desktop spawn, agents, skills, and
users' prompt overrides. Since design P6 every one also works as
`OPENDASH_*`: the runner makes both spellings agree at start and sets both
for agents (`runner/src/util/env_names.rs`). The `PIDASH_*` names below stay
frozen as the legacy spelling until P6 step 3 removes them.
Exact names read by the runner:

```frozen
PIDASH_AGENT_CONFIG_DIR
```

```frozen
PIDASH_AGENT_CWD
```

```frozen
PIDASH_AGENT_DATA_DIR
```

```frozen
PIDASH_AGENT_NAME
```

```frozen
PIDASH_AGENT_PATH_PREPEND
```

```frozen
PIDASH_AGENT_RUNNER_EXE
```

```frozen
PIDASH_ALLOW_OPERATOR
```

```frozen
PIDASH_API_URL
```

```frozen
PIDASH_BUILD_TARGET
```

```frozen
PIDASH_CODEX_HOME
```

```frozen
PIDASH_CONFIG_DIR
```

```frozen
PIDASH_CONTAINMENT
```

```frozen
PIDASH_DATA_DIR
```

```frozen
PIDASH_GATEWAY_TOKEN
```

```frozen
PIDASH_ISSUE_IDENTIFIER
```

```frozen
PIDASH_KEYRING
```

```frozen
PIDASH_LOG
```

```frozen
PIDASH_MODEL_TOKEN_FILE
```

```frozen
PIDASH_PROJECT
```

```frozen
PIDASH_PROJECT_ID
```

```frozen
PIDASH_RELEASE_DOWNLOAD_URL
```

```frozen
PIDASH_RUNNER_BIN
```

```frozen
PIDASH_RUNNER_EXE
```

```frozen
PIDASH_TEST_BACKGROUND_ENGINE_DISCOVERY
```

```frozen
PIDASH_TEST_LATE_ENGINE_INSTALL
```

```frozen
PIDASH_TOKEN
```

```frozen
PIDASH_WORKSPACE_SLUG
```

### C11. CLI name in prompts (not frozen; named by runner version)

Owner: OSS (prompts; agents on runners of any version execute them).
Rule (replaces "the CLI name in prompts never switches"): server-composed
prompts name the CLI by the version of the runner that executes the run.
Runners >= 0.1.38 get `opendash`; older runners, runners that never
reported a version, and unparsable versions (including `0.1.38-*`
pre-releases) get `pidash`. From 0.1.38 the daemon always lays both
`pidash` and `opendash` in `runtime/bin`, which it prepends to every agent
run's `PATH` (`runner/src/util/shell.rs` `ensure_daemon_pidash_link`);
older runners may lack `opendash`.

How: prompt sections write the CLI as `{{ cli }}`. The composer renders the
prompt twice at run creation: `agent_run.prompt` keeps the `pidash` render,
and `run_config.prompt_opendash` holds the `opendash` render paired with a
hash of the stored prompt. The assign frame (drain or reconnect redelivery)
picks the render from the assignee's `runner.runner_version`
(`rust-api/crates/services/src/prompting/cli.rs`). Workspace prompt
overrides are user text and are never rewritten; they may use `{{ cli }}`.

So the `pidash <verb>` bigrams (`pidash issue`, `pidash comment`,
`pidash workpad`, `pidash run`, `pidash state`, `pidash docs`,
`pidash page`, `pidash config`) are no longer frozen strings: their
repo-wide counts change whenever prompt text moves between `pidash` and
`{{ cli }}`. Runner-side agent text (chat guidance, `pidash docs` topics,
help and refusal messages) still names `pidash`, because chat agents run
without the per-run `PATH` and may not have `opendash`. Changing that is a
runner change, not a rename-tool rewrite. User-facing hints in web_new and
rust-api say `opendash` (the CLI's new name; `pidash` still works with a
deprecation notice).

### C12. Agent working-tree files

Owner: OSS (`runner`, `rust-api`). Legacy spelling, allowed only in its
fallback seams (design §5 P6 step 2, OPENDASH-518). Runners from 0.1.44
write `.opendash/` (and `~/.opendash/context.md`), safely copying `.pidash/`
into `.opendash/` on first use while leaving `.pidash/` unchanged. Server
prompts teach `{{ work_dir }}` = `.opendash` for runners `>= 0.1.44` and
keep `.pidash` for older or unknown runners; `workpad update` still picks
up edits written to `.pidash/workpad.md` on a prompt mismatch, `run-end-hook`
still honours `.pidash/run-end-hook` (executing at most once and discarding
stale hooks from both folders at run start), and `.git/info/exclude` keeps
both `.opendash/` and `.pidash/`.

The old `.pidash` spelling is pinned to its fallback-seam constants below
until P6 step 3 removes it:

```frozen
pub const LEGACY_WORK_FOLDER_NAME: &str = ".pidash";
```

```frozen
pub const LEGACY_WORK_DIR: &str = ".pidash";
```

### C13. Codex provider name

Owner: OSS. Legacy spelling, allowed only in its seam (design §5 P6,
OPENDASH-502). `runner/src/pidash_agent/codex_config.rs` detects either
`opendash` or legacy `pidash` in an existing `config.toml`, and writes
`model_provider = "opendash"` when none is present. The legacy spelling is
pinned to its seam constant until P6 step 3 (`OPENDASH-503`):

```frozen
pub const LEGACY_CODEX_MODEL_PROVIDER: &str = "pidash";
```

### C14. Shell profile markers

Owner: OSS (`desktop`). Reason: written into users' `.profile`/`.zshrc`/
`.bashrc` and used to detect an existing block. Looks like visible text but
is a parse marker — changing it gives every user a second PATH block.
Since design P6 the app writes `Added by Open Dash Desktop` and recognises
both; the old text below stays frozen as the legacy marker it matches on.

```frozen
Added by Pi Dash Desktop
```

```frozen
__PIDASH_PATH_BEGIN__
```

```frozen
__PIDASH_PATH_END__
```

## D. Desktop and mobile apps

### D1. Tauri product name

Owner: OSS (`desktop`); Private overlays consume it. Changed from "Pi Dash"
to "Open Dash" (2026-12, owner decision, with the store listings under the
new name). Tauri derives the Windows NSIS install folder and uninstall key,
the MSI install folder and shortcuts, the Linux deb package name and the
macOS bundle name from it, so the change ships with a migration:

- NSIS (also how MSI users update): `windows-replace-pi-dash.nsh` removes a
  previous "Pi Dash" NSIS install (silently, keeping app data) or MSI install
  (its msiexec uninstall) before installing Open Dash, then recreates the
  shortcuts the old app had. A failed uninstall leaves the old app intact.
- MSI: the pinned upgrade code below makes it a major upgrade;
  `windows-replace-pi-dash.wxs` removes the old Start-menu leftovers.
- deb: the `open-dash` package `Provides`/`Conflicts`/`Replaces` `pi-dash`.
- macOS: fresh installs are "Open Dash.app"; in-place updates keep the old
  bundle file name (the updater swaps the contents), and the Dock/menu show
  `CFBundleDisplayName` "Open Dash". Release workflows reference
  `Open Dash.app`.

Frozen at the new values so no text phase rewrites them again:

```frozen
"productName": "Open Dash"
```

```frozen
"Open Dash Test"
```

Pinned upgrade code (P1 hardening). It is what lets an Open Dash MSI replace
a Pi Dash one, so it must never change:

```frozen
c0ff1a95-c156-5632-bbac-108c1634ba84
```

It is the Tauri default derived from the old product name (UUID v5 in the
DNS namespace of `Pi Dash.exe.app.x64`). `tauri inspect wix-upgrade-code`
now derives a different value from "Open Dash"; the pinned one in
`tauri.conf.json` wins. Frozen as a literal so a count change fails the
guard.

### D2. App identifiers

Owner: OSS and Private. Reason: store listings, signing, keychain, data dir.

```frozen
com.airepublic.pidash.oss
```

```frozen
com.airepublic.pidash
```

```frozen
com.airepublic.pidash.test
```

```frozen
PiDash.entitlements
```

```frozen
AIRepublic.PiDash
```

```frozen
Application Id="PiDash"
```

```frozen
uap:Protocol Name="pidash"
```

### D3. Desktop binary

Owner: OSS (`desktop`); Private MSIX packaging. Reason: MSIX packaging and
the installed exe name. Frozen as the `[[bin]]` block: the P4 package
rename changes `[package] name` (one line above it), which this fragment
does not contain.

```frozen
[[bin]]
name = "pi-dash-desktop"
```

### D4. Deep-link scheme

Owner: OSS, Private, and OS registrations. Reason: registered by installed
apps; OAuth redirect allowlists.

`opendash://` is added beside it, never in place of it: from 2026-12-15 the
desktop registers both schemes and its sign-in hand-off asks for `opendash`
(`desktop_scheme=opendash`); the mobile app registers both. Installed builds
that only know `pidash://` keep getting it, so `pidash://` stays registered
and accepted permanently.

```frozen
pidash://
```

### D5. Desktop update channel

Owner: Private. Reason: installed apps' update channel.

```frozen
pidash.airepublic.com
```

```frozen
pidash-desktop-releases
```

### D6. Desktop build-time env

Owner: OSS (`desktop`); Private release workflows set them. Reason: a
rename on one side compiles fine and silently disables session refresh or
breaks S3 asset URLs.

```frozen
PIDASH_DESKTOP_SESSION_REFRESH_PATH
```

```frozen
PIDASH_DESKTOP_CSP_CONNECT_SRC
```

### D7. Mobile store identity

Owner: Private (`apps/mobile`). Reason: store identity.

```frozen
com.airepublic.pidash
```

```frozen
pidash-mobile
```

The mobile `scheme` value `pidash` (bare, in `app.json`) is covered by D4's
scheme registration; it is too generic to freeze as a substring.

### D8. Mobile SecureStore keys

Owner: Private. Reason: renaming signs out every installed app. The
`preference.*` family is frozen as a pattern.

```frozen
pidash.access_token
```

```frozen
pidash.refresh_token
```

```frozen
pidash.selected_workspace_id
```

```frozen-re
pidash\.preference\..+
```

### D9. web_new stored state

Owner: OSS (`apps/web_new`, `desktop/src-tauri`). Legacy spelling, allowed
only in its seam (design §5 P6, OPENDASH-501). `web_new` now writes to the
Open Dash names (`opendash-web-new` IndexedDB, `opendash.web` /
`opendash.desktop` namespaces, `opendash:` localStorage/sessionStorage
prefix, `opendash-builtin` local agent id, and `opendash-install-log`
Tauri event). On load, missing Open Dash keys and the IndexedDB database
are copied from the legacy Pi Dash names before writing to the new store,
keeping the legacy keys and database intact so downgrades to older desktop
builds still find their data, and falling back to reading the legacy names
if a copy fails.

The old spellings are pinned to their seam constants in
`apps/web_new/src/core/platform/storageKeys.ts` (and the desktop chat
working-directory upgrade fallback in `desktop/src-tauri/src/chat_history.rs`)
until P6 step 3 (`OPENDASH-503`) removes them once no builds on the legacy
keys remain:

```frozen
export const LEGACY_INDEXED_DB_NAME = "pidash-web-new";
```

```frozen
export const LEGACY_WEB_STORAGE_NAMESPACE = "pidash.web";
```

```frozen
export const LEGACY_DESKTOP_STORAGE_NAMESPACE = "pidash.desktop";
```

```frozen
export const LEGACY_STORAGE_KEY_PREFIX = "pidash:";
```

```frozen
export const LEGACY_BUILTIN_CHAT_ID = "pidash-builtin";
```

```frozen
const LEGACY_BUILTIN_CHAT_ID: &str = "pidash-builtin";
```

```frozen
export const LEGACY_CLI_INSTALL_LOG_EVENT = "pidash-install-log";
```

## E. Prod infra (private)

### E1. Binaries inside images

Owner: Private (`rust-cloud`, compose). Reason: prod compose runs them by
name. Frozen as the `[[bin]]` name fragments
(D3 precedent: the P4 package rename changes `[package] name`, which these
fragments do not contain) and as the quoted invoked name: the bare package
names are substrings of the renamed `[package] name` and `cargo -p` lines,
so they cannot be frozen as substrings. The `pidash-migrate` `[[bin]]`
already exists in `rust-cloud/crates/cloud-migration/Cargo.toml`, so no
prep edit is needed before P4.

```frozen
[[bin]]
name = "pidash-api"
```

```frozen
"pidash-cloud"
```

```frozen
[[bin]]
name = "pidash-migrate"
```

### E2. Compose project, registry repositories, CI runners

Owner: Private. Reason: prod deployment and its image pulls. The exact
prod-only names are listed in `private-pi-dash`, not here.

```frozen
airepublic/pidash
```

### E3. Config paths and prod config keys

Owner: Private. Reason: prod config tree and the registry that reads it.

```frozen
/pidash/config/
```

```frozen
PIDASH_CONFIG_ENV_KEYS
```

```frozen
PIDASH_EDITION_MODULE
```

```frozen
PIDASH_BEAT_ONLY
```

```frozen
PI_DASH_URL
```

### E4. Domains and buckets

Owner: Private; OSS email templates reference the web host. Reason: users,
OAuth, CORS, updater, already-sent emails. Buckets cannot be renamed. The
old hosts stay served permanently.

```frozen
pidash.airepublic.com
```

```frozen
apipidash.airepublic.com
```

```frozen
pidash-desktop-releases
```

```frozen
pi-dash-marketing
```

## F. Self-hosted installs (OSS `deployments/`)

### F1. Community installer layout

Owner: OSS. Renamed from `pi-dash-app` / `pi_dash.env` to the Open Dash names
on 2026-12 (owner decision: no backward compatibility for self-hosters, so an
existing install does not upgrade in place; it starts fresh). Frozen at the
new values: renaming them again gives self-hosters an empty database on
upgrade (the folder is the compose project and volume prefix) and loses
their secrets file.

```frozen
SERVICE_FOLDER=open-dash-app
```

```frozen
open-dash-app
```

```frozen
open_dash.env
```

### F2. AIO compose names

Owner: OSS. Renamed to the Open Dash names on 2026-12 (same decision as F1).
Reason: volumes, hostnames, and existing databases. The compose
project/volume prefix, service hosts, and default DB name/user.

```frozen
open-dash-aio
```

```frozen
open-dash-db
```

```frozen
open-dash-redis
```

```frozen
POSTGRES_USER:-open-dash
```

```frozen
POSTGRES_DB:-open-dash
```

### F3. Self-host images and pins

Owner: OSS. Reason: installed self-hosts pull these on upgrade. Placehold
pins are stamped at release time. The images moved from `airepublic/pi-dash-*`
to `airepublic/open-dash-*` on 2026-12 (same decision as F1); installs on
the old compose files keep pulling the old, no longer updated names.

```frozen
airepublic/open-dash-api
```

```frozen
airepublic/open-dash-web-new
```

```frozen
airepublic/open-dash-live
```

```frozen
airepublic/open-dash-proxy
```

```frozen
@PI_DASH_
```

## G. Agents, skills, plugins, CI

### G1. Skill and plugin names

Owner: OSS (`skill/`); Private (`plugins/`). Reason: renaming installs a
second skill beside the old one. Only prose around these names may change.
Since design P6 the OSS skill is named `opendash` and its installer removes
an older `pidash` folder; the entries below still guard the installer
package name and the private plugins.

```frozen
name: pidash
```

```frozen
SKILL_NAME = "pidash"
```

```frozen
"@airepublic/pidash-skill-installer"
```

```frozen
"name": "pidash"
```

### G2. Workflow file names and job IDs

Owner: OSS and Private. Reason: branch protection matches check names; C4
matches the `release.yml` file name. From here on, rename PRs must not add,
delete, or rename files under `.github/workflows/`, nor change any job-ID
set — except this guard's own workflow file, which is allowed to evolve.
The guard enforces this structurally (name-status plus parsed job IDs), not
by string counts. The C4 signer pins this path:

```frozen
.github/workflows/release.yml
```

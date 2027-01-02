# Sub-Identities — Making the Actor Formal

> Directory: `.ai_design/create_sub_identity/`
>
> **Status:** proposed, revision 2 (2027-01-01). No code yet.
>
> **Scope:** the Rust backend (`rust-api/`) only. The Django backend
> (`apps/api`) is frozen and gets no change. Frontend work is listed in §9
> as a follow-up and is not designed here.
>
> **Code baseline:** `main` at `7974a845c`. Paths are relative to
> `rust-api/crates/` unless they start with another root. Line numbers are
> exact at the baseline only; the implementing change re-derives the ones
> it touches.
>
> **Revision 2 replaces revision 1 (2026-09-21)**, which was written
> against Django (`BaseModel.save()`, `crum`, DRF, Celery). The idea is
> unchanged; every mechanism is redone for the Rust backend. §11 lists what
> changed and how the review comments on PR #431 were resolved.

## 1. Problem

Humans and AI agents both act on an issue: they comment, create issues,
move state and edit fields. Every one of those actions is recorded against
a **user account**, because that is the only kind of principal the schema
knows:

- `issue_comments.actor_id`, `issue_activities.actor_id` → `users`
- `created_by_id` / `updated_by_id` on nearly every table → `users`

An agent running on a runner authenticates with the runner owner's
credential (§2.2), so everything it does is recorded as the human. The
`speaker_*` columns on `issue_comments` (`speaker_type`, `speaker_label`,
`speaker_agent_run_id`) were a first patch, and the new frontend already
uses them: an agent comment's header shows `speaker_label`
(`apps/web_new/src/features/issues/comments/model.ts:100`). What is still
wrong:

- **Comment-only.** An issue _created_ or _edited_ by a runner carries no
  trace of it. The activity feed says "Rich M created the issue".
- **Unverified.** `speaker_label` is a free string and
  `speaker_agent_run_id` a bare UUID with no foreign key. The v1 comment
  endpoint takes both from the request body
  (`api/src/v1_work_items/handlers_social.rs:4508`) and does not compare
  the run id with the run header. Any holder of the user's token can claim
  any label.
- **Not an identity.** `speaker_label` names the agent _program_ ("Codex",
  "Claude Code"), not the runner that did the work. There is no row to
  join, filter on, or give an avatar.

## 2. What exists today

### 2.1 Runners are per-user entities

```
users
  └─ dev_machine          owner → user               one row per host
       ├─ machine_token   (user, workspace, dev_machine)   shared mt_ credential
       └─ runner          owner → user, workspace, dev_machine, pod, name
            ├─ agent_run           runner (nullable), owner, created_by, work_item
            └─ agent_chat_session  runner, workspace, created_by
```

`runner` (`db/src/entity/runner.rs`) has a stable UUID, a `name`, exactly
one `owner_id`, and a `revoked_at`. `visibility` has one value, private
(`db/src/runner_enroll/columns.rs:261`). Runner rows are **hard-deleted**
on removal, and `agent_run.runner_id` is set to NULL by the delete service
(`services/src/runner_enroll/delete.rs`). The built-in Open Dash Agent is
also a `runner` row.

### 2.2 The write path carries the run, not the runner

All runners on one machine share one machine token per workspace. The
agent's `pidash` CLI sends it as `X-Api-Key`; the v1 preamble resolves it
to the token's user (`api/src/v1_work_items/handlers_core.rs:364`,
`:543`). The token carries no runner identity.

The daemon sets `OPENDASH_RUN_ID` on the agent process, and the CLI
forwards it on **every non-GET request** as `X-Open-Dash-Run-Id` plus the
legacy `X-Pi-Dash-Run-Id` (`runner/src/api_client.rs:112`, `:375`). The
server reads either name (`run_id_header`,
`api/src/v1_work_items/perms.rs:104`) and already has the ownership rule:

- `run_belongs_to(user, run)` (`perms.rs:450`): the user created the run,
  owns it, or owns the runner it executes on.
- `resolve_moved_by_run` (`perms.rs:512`): the stricter rule for state
  moves (the run must also be active on this issue).
- `run_facts_by_id` (`api/src/v1_work_items/auth_reads.rs:322`) loads the
  run with its runner's owner.

Only a few handlers read the header today (move, finish, yield, the agent
actions, the project patch lock). Nothing stores which runner wrote.

Two facts limit what the header can prove:

- **A run can execute on a runner its creator does not own.** The matcher
  lets a runner serve issues its owner created or is assigned to
  (`services/src/runner_sessions/pod_match.rs`). If Alice presses Run AI on
  an issue assigned to Rich, Rich's runner takes the run: `run.created_by`
  is Alice, the token and the runner belong to Rich.
- **Chat turns carry no run id.** The daemon exports the run environment
  only for issue runs; "chat turns never enter this scope"
  (`runner/src/daemon/supervisor.rs:5537`). A write made from runner direct
  chat, or from the desktop assistant (which runs on the Open Dash Agent
  through the daemon), reaches the server with no header.

### 2.3 Authorship is stamped explicitly, per write

There is no central stamp. Rust has no equivalent of Django's
`BaseModel.save()` plus `crum`:

- The shared write path takes a `WriteCtx`
  (`services/src/domain/ctx.rs:36`) whose `actor: WriteActor` holds the
  user id. Domain writes stamp `created_by` / `actor_id` from it. This path
  is used by `services/src/operations/*` (the v1 comment, issue, relation,
  workpad and pull-request writes) and by the cloud MCP connector, which
  builds a `WriteCtx` through `pidash_sdk` and calls the same operations.
- Everything else sets `created_by` by hand: about 20 per-module `Actor`
  structs in `api/src`, and the web-app (`app_*`) handlers, which use no
  shared operation.
- Row structs name their columns explicitly, for example `CommentRows`
  (`services/src/domain/comments.rs:548`) with `actor_id`, `created_by`
  and the three `speaker_*` fields.

### 2.4 Activity rows are written by a job

Handlers enqueue the `issue_activity` task with kwargs built by
`issue_activity_kwargs` (`services/src/v1_work_items/tasks.rs:220`),
including `actor_id`. The dispatcher
(`jobs/src/tasks_webhooks/activity_dispatch.rs`) calls the row builders in
`services/src/tasks_webhooks/` and inserts the batch.

### 2.5 The schema is owned by the Rust migrator

`rust-api/crates/migration` owns the schema
(`.ai_design/schema_ownership/design.md`). New changes are **native**
migrations appended to `NATIVE` (`migration/src/lib.rs:79`), one
transaction each, with no Django migration. SeaORM entities are
regenerated by the procedure in `db/src/entity/mod.rs`.

## 3. Design

### 3.1 The actor is a pair

```
actor = ( account       → users            always the responsible human
        , sub_identity  → sub_identities   NULL ⇒ the human acted directly )
```

- The **account** is a real person with an email, memberships and roles.
  It is what every existing `actor_id` / `created_by_id` column holds, and
  it keeps that meaning.
- A **sub-identity** is a non-human principal that acts under exactly one
  account: a runner, the MCP connector, or the assistant.
- Reading an actor answers two questions: _what did it_ (the sub-identity,
  or the account when NULL) and _who is accountable_ (always the account).

**The account is the credential's owner, not the person who asked.** In
the Alice-and-Rich case of §2.2 the write is recorded as
`(Rich, rich-mbp-1)`: Rich's token made it and Rich's machine ran it. The
person who asked is a third fact, already stored as `agent_run.created_by`
and reachable from the comment through `speaker_agent_run_id`. A reader
that wants "requested by Alice" takes it from the run. It is never the
account half.

There is deliberately **no `actors` table**: the account half is already
in every table, and re-pointing those foreign keys would rewrite the
schema for no gain.

Rejected alternative: **a bot user per runner** in `actor_id`. It would
need workspace and project memberships to pass permission checks, and
would then appear in member lists, assignee pickers, mentions and seat
counts. It would also lose the link to the responsible human. The existing
system bot ("Open Dash Bot", `services/src/domain/identity.rs:685`) is
unaffected: it is an account, it writes with `sub_identity = NULL`, and it
stays the author of system comments.

### 3.2 New table: `sub_identities`

A native migration (the next free `NATIVE` index, named
`sub_identities`):

```sql
CREATE TABLE sub_identities (
    id            uuid PRIMARY KEY,
    owner_id      uuid NOT NULL REFERENCES users (id)      ON DELETE CASCADE,
    workspace_id  uuid NOT NULL REFERENCES workspaces (id) ON DELETE CASCADE,
    kind          varchar(24)  NOT NULL CHECK (kind IN ('runner', 'mcp', 'assistant')),
    display_name  varchar(128) NOT NULL,
    runner_id     uuid REFERENCES runner (id) ON DELETE SET NULL,
    created_at    timestamptz NOT NULL,
    updated_at    timestamptz NOT NULL,
    CHECK (runner_id IS NULL OR kind = 'runner')
);
-- one sub-identity per runner
CREATE UNIQUE INDEX sub_identities_runner_uniq
    ON sub_identities (runner_id) WHERE runner_id IS NOT NULL;
-- one per account and workspace for the non-runner kinds
CREATE UNIQUE INDEX sub_identities_singleton_uniq
    ON sub_identities (owner_id, workspace_id, kind) WHERE kind <> 'runner';
CREATE INDEX sub_identities_owner_idx ON sub_identities (owner_id, workspace_id);
```

Decisions:

- **Its own table, not a foreign key straight to `runner`.** Runner rows
  are hard-deleted; history must still read "rich-mbp-1 created this
  issue" afterwards. The other kinds have no runner row.
- **Created on first use, not at enrollment.** The resolver (§3.4) inserts
  the row the first time a runner makes an attributed write
  (`INSERT … ON CONFLICT DO NOTHING`, then read). Runner rows are inserted
  and renamed in several places; creating lazily needs no hook in any of
  them, no backfill migration, and the table holds exactly the identities
  that have acted.
- **The name is synced on use.** Each resolve compares `runner.name` with
  `display_name` and updates it when they differ. A rename shows up from
  the runner's next write. There is no separate rename: one name, edited
  on the runner.
- **Database-level `ON DELETE`.** The Rust delete services replay Django's
  delete collector statement by statement, so a Django-style emulated
  `SET_NULL` would have to be added to each of them. A real
  `ON DELETE SET NULL` on `runner_id` covers every path that deletes a
  runner, including owner and workspace cascades. The row survives with
  its last `display_name`.
- **"Removed" is derived, not stored.** A runner sub-identity is removed
  when `runner_id IS NULL` or its runner has `revoked_at` set. There is no
  `revoked_at` column to keep in step. A removed sub-identity can never be
  resolved for a new write, because resolution starts from a live runner.
- **Workspace-scoped**, matching `runner` and `machine_token`. The same
  laptop serving two workspaces yields two sub-identities.
- **No avatar column yet.** The frontend draws a generic agent avatar. An
  avatar asset can be added when something uploads one.

### 3.3 New columns on existing tables

One nullable column on each of three tables, in the same migration:

| Table              | Account half (exists) | Sub-identity half (new)      |
| ------------------ | --------------------- | ---------------------------- |
| `issue_comments`   | `actor_id`            | `actor_sub_identity_id`      |
| `issue_activities` | `actor_id`            | `actor_sub_identity_id`      |
| `issues`           | `created_by_id`       | `created_by_sub_identity_id` |

Each is `uuid NULL REFERENCES sub_identities (id) ON DELETE SET NULL`, with
a partial index `WHERE <column> IS NOT NULL` for "written by agent X"
filters. The partial index stays tiny because almost every row is NULL.

- **Only these three.** Revision 1 added two columns to every audited
  table. Nothing reads them outside the issue surface, and without a
  central stamp every insert in the codebase would have to be edited.
  Other tables are added when a feature needs them.
- **No `updated_by_sub_identity` on `issues`.** Every edit already writes
  an `issue_activities` row, which carries the pair. A second copy on the
  issue row would need to be cleared at every human edit site.
- **No reactions or votes.** No agent surface writes them today.
- **No backfill.** NULL means "the human acted directly", the honest
  reading of every historical row (§8 has an optional upgrade).
- **Migration cost.** Adding a nullable column with no default is
  metadata-only. Add each foreign key `NOT VALID` and validate it in a
  second statement, so the validation scan does not hold a write-blocking
  lock. Building the partial indexes scans `issue_activities` once; if
  that is too long for production under the migrator's timeouts, use the
  concurrent-index phase the schema-ownership design allows.

**Invariant:** `sub_identity.owner_id` equals the account column beside
it. It is not a database constraint; it holds because one function
produces the pair (§3.4). A read-only `pidash-api ops` check reports
violations.

### 3.4 Resolving the sub-identity

**Where.** In the v1 preamble (`handlers_core.rs:543`), which already has
the headers, the pool, the authenticated user and the workspace. It gains
one field:

```rust
pub struct Preamble {
    pub pool: PgPool,
    pub actor: Actor,
    pub workspace_id: Option<Uuid>,
    pub agent: Option<ActingAgent>,   // new
}

// services/src/domain/ctx.rs
pub struct ActingAgent {
    pub sub_identity_id: Uuid,
    /// The verified run, when the sub-identity was resolved from one.
    pub run_id: Option<Uuid>,
}
```

The v1 modules that authenticate on their own (`v1_assets`,
`v1_cycles_modules`, `v1_projects`, `v1_schedulers`) are not changed: they
write none of the three tables.

**Rule.** A pure function beside `run_belongs_to` in `perms.rs`, fed by
`run_facts_by_id`. It returns `None` unless every step holds:

1. The run header is present, non-blank and a UUID.
2. The run exists.
3. `run_belongs_to(user, run)`.
4. The run has a runner, and `runner.owner_id == user`. This is the §3.3
   invariant: the account is the authenticated user, so the sub-identity
   must be theirs. A user who only _created_ a run on someone else's
   runner may speak for the run, but does not get that runner's identity.
5. The runner is not revoked and is in the request's workspace.

Then get-or-create the runner's `sub_identities` row and sync its name
(§3.2).

**Failure is never an error.** Attribution is best effort: any failed step
yields `None`, the write proceeds as the human, and steps 3 to 5 log a
warning. The state-move endpoint keeps its own 400 for a foreign run id
through `resolve_moved_by_run`; that rule is about ticker accounting and
is not widened to other writes.

Unlike `resolve_moved_by_run`, the rule does not require the run to be
active on _this_ issue. An agent legitimately comments on a sub-issue, or
posts its final note just after the run finishes.

**Cost.** The CLI sends the header only on writes, so reads pay nothing.
An attributed write pays one run lookup and one sub-identity lookup; the
insert and the name update happen only on first use and after a rename.

### 3.5 Stamping

The sub-identity travels in the write context, and each row struct names
the new column.

```rust
pub struct WriteCtx {
    pub actor: WriteActor,
    pub agent: Option<ActingAgent>,   // new; None = the human acted directly
    pub origin: Option<String>,
    pub scope: WriteScope,
    pub options: WriteOptions,
}
impl WriteCtx {
    pub fn with_agent(mut self, agent: Option<ActingAgent>) -> Self { … }
}
```

`WriteCtx::new(actor)` keeps its signature, so the cloud overlay's
existing calls compile unchanged. `WriteCtx` is part of the SDK surface
(`sdk/SURFACE.txt`), which is updated with the new type.

- **Comments.** `CommentRows` gains `actor_sub_identity_id`.
  `operations::comments::create` fills it from `ctx.agent`.
- **Issues.** The issue-create write (`CreateIssue`,
  `services/src/domain/issues.rs:1224`) gains
  `created_by_sub_identity_id`, filled from `ctx.agent`.
- **Activities.** `issue_activity_kwargs` and its siblings in
  `v1_work_items/tasks.rs` take the acting agent as a **required**
  `Option<&ActingAgent>` parameter and add a `sub_identity_id` kwarg when
  it is set. The dispatcher binds the kwarg as optional, so tasks enqueued
  before the deploy still run, and passes it to the row builders, which
  set `actor_sub_identity_id` on every row of the batch. The "issue
  created" activity, which the dispatcher inserts from the issue row, takes
  `created_by_sub_identity_id` from that row.

The required parameter and the explicit struct fields are the safety net.
Rust has neither default arguments nor partial struct literals, so every
call site that builds one of these rows or enqueues an activity fails to
compile until it states a value. Web-app handlers, jobs, seeds and system
writes pass `None`. No site can be missed silently.

Comment edits and deletes are not stamped on the comment row. The activity
row they produce carries the pair.

### 3.6 Other kinds

- **`mcp`.** The cloud connector already builds a `WriteCtx` and calls the
  shared operations
  (`private-pi-dash` `rust-cloud/crates/cloud-api/src/mcp/`). It calls a
  new SDK function `sub_identities::ensure_singleton(owner, workspace,
  Kind::Mcp)` and attaches the result with `with_agent`. No header, and no
  change to the public API.
- **`assistant`.** The assistant's server-side tools write as the chatting
  user with `speaker_label = "Open Dash AI"`
  (`api/src/turn/tools_local_store.rs:3226`). They set the column from the
  user's `assistant` singleton the same way.
- **No `cloud_agent` kind.** Under the agent naming convention
  (`.ai_design/agent_naming_convention/design.md`) the cloud agent is only
  the assistant's chat engine and never runs an issue. Revision 1's
  `cloud_agent` and `assistant` kinds are one kind.
- **Chat turns on a runner** (runner direct chat, the desktop assistant).
  Not attributed in this design: §2.2 shows they carry no run id, so their
  writes keep `sub_identity = NULL`, as today. Attributing them needs a
  runner change and is open question 1.

### 3.7 Authorization

Unchanged. Every permission check keeps reading the **account**. A
sub-identity is attribution, never authority: it cannot have access its
owner lacks. Edit and delete rights on an agent's comment stay with the
account.

### 3.8 API shape

Additive. Existing `actor`, `actor_detail` and `created_by` keep their
shape.

```json
"actor_info": {
  "account":      { "id": "…", "display_name": "Rich M", "avatar_url": "…" },
  "sub_identity": { "id": "…", "kind": "runner", "display_name": "rich-mbp-1",
                    "removed": false }
}
```

- Comments and activities expose `actor_info`; issues expose
  `created_by_info` with the same shape. `sub_identity` is `null` when the
  human acted directly.
- Both authenticated surfaces return it: v1 (`services/src/read/`,
  `services/src/v1_work_items/shape_social.rs`) and the web app
  (`api/src/app_issues/`). The two surfaces shape responses separately
  today, so the join and the shape go into one shared read helper that
  both call.
- **The public space surface does not return it.** Runner names are often
  hostnames. Space keeps its current `speaker_label` behaviour.
- The contract types in `packages/api-client/src/contracts/` gain the
  optional fields.
- List filters (`actor_sub_identity`, `created_by_sub_identity`) and a
  `GET …/sub-identities/` listing are follow-ups (§8, phase 4).

### 3.9 Fate of `speaker_*`

| Field                  | After                                                                                                   |
| ---------------------- | ------------------------------------------------------------------------------------------------------- |
| `speaker_type`         | Forced to `agent` when a sub-identity is resolved. Otherwise as sent, as today.                          |
| `speaker_label`        | Kept, client-supplied. It names the agent program, which is orthogonal to the runner.                    |
| `speaker_agent_run_id` | Server-filled from `ActingAgent.run_id` when resolved; a body value that disagrees is ignored.           |

The CLI flags `--as-agent` / `--agent-run-id` keep working.

An unattributed v1 write can still claim `speaker_type = agent` with any
label. That is today's behaviour and stays, so scripts that post as an
agent outside a run keep working. The verified signal is
`actor_info.sub_identity`, and readers that need to trust it use that.

The web-app surface also accepts `speaker_*` from the browser
(`api/src/app_issues/handlers_engage.rs:3023`). Making them read-only
there is open question 3.

## 4. Worked example

A Codex agent on runner `rich-mbp-1` comments from inside a run:

| Column                  | Today    | After                               |
| ----------------------- | -------- | ----------------------------------- |
| `actor_id`              | Rich M   | Rich M (permissions, edit rights)   |
| `actor_sub_identity_id` | —        | sub-identity of runner `rich-mbp-1` |
| `speaker_label`         | "Codex"  | "Codex"                             |
| `speaker_agent_run_id`  | run UUID | run UUID, now verified              |

An issue the same run files with `pidash issue create` gets
`created_by_id = Rich M`, `created_by_sub_identity_id = rich-mbp-1`, and
its "created" activity row carries the same pair.

If Alice started that run, nothing above changes. "Requested by Alice"
comes from `agent_run.created_by`.

## 5. Trust model

The run id is asserted by the client and verified for _ownership_, not for
_which runner sent it_. All runners on a machine share the machine token,
so a process there could present a sibling runner's run id. Step 4 of the
rule limits this to runners of the same human, so the account half, the
one that carries authority and accountability, is always right. That is
enough for attribution.

If sub-identities ever carry permissions ("this runner may not delete
issues"), the daemon should mint a short-lived token bound to
`(run, runner)` and the CLI should present that instead of the machine
token. Not needed for this design.

Visibility is private-only, so a runner's owner is always the token's
user for a legitimate write. If shared runners arrive, step 4 has to
become "owner, or a runner shared with the account".

## 6. What does not change

- The CLI, the daemon and the prompts. The header is already sent.
- The Django backend. It reads neither the new table nor the new columns.
  Because the migration is native, a fallback Django ignores the extra
  nullable columns.
- Permission checks, notifications' recipients, and webhook payloads.

## 7. Tests

- **Rule (unit, `perms.rs`)**: no header; malformed; unknown run; foreign
  run (resolves to none, no error); caller created the run but does not
  own the runner (none); run without a runner; revoked runner; workspace
  mismatch; finished run (resolves); run on another issue (resolves).
- **Get-or-create**: first use inserts; concurrent first use yields one
  row; rename updates `display_name`; deleting the runner nulls
  `runner_id` and keeps the row and its name.
- **Migration**: applies on a fresh and on an adopted database; the entity
  parity test passes after regenerating the four entities.
- **Contract (`rust-api/contract-tests/`, Rust server only)**: v1 comment
  create, issue create and issue patch with and without the header; the
  stored columns and `actor_info` in the response; a body
  `speaker_agent_run_id` that disagrees with the header is ignored; the
  web-app surface returns `actor_info` for the same rows; the space
  surface does not.
- **Activity job**: the kwarg lands on every row the task emits; a task
  without the kwarg still runs.
- **SDK**: the surface test covers `ActingAgent` and `with_agent`.

## 8. Rollout

Each phase ships alone: the columns are nullable and the API is additive.

1. **Schema, resolver, stamp.** The migration and entities; the rule and
   get-or-create; `Preamble.agent` and `WriteCtx.agent`; the comment,
   issue-create and activity stamps. No visible change; the columns start
   filling.
2. **Read shape.** The shared read helper; `actor_info` /
   `created_by_info` on the v1 and web-app surfaces; the api-client
   contracts; server-filled `speaker_agent_run_id`.
3. **Other kinds.** `ensure_singleton` in the SDK; the `assistant` stamp
   in the chat tools; the `mcp` stamp in the cloud overlay (a
   `private-pi-dash` change).
4. **Follow-ups.** List filters and the sub-identity listing; chat-turn
   attribution (open question 1); notification and webhook wording; an
   optional one-off upgrade of historical agent comments through
   `speaker_agent_run_id → agent_run.runner_id`, possible only where the
   runner still exists.

A runner on an old `pidash` build still sends the legacy header name, which
the server reads, so no runner upgrade is needed.

## 9. Frontend follow-up (not designed here)

`apps/web_new` already shows `speaker_label` as an agent comment's header
name. With `actor_info` it can show the runner, the program and the
account together, for example "rich-mbp-1 · Codex · on behalf of Rich M",
mark a removed runner, and name the sub-identity in the activity feed and
in an issue's "created by". That work starts after phase 2.

## 10. Open questions

1. **Chat turns.** To attribute writes from runner direct chat and the
   desktop assistant, the daemon would export the chat session id and the
   CLI would send it in a second header; the rule would resolve
   `agent_chat_session.runner_id` with the same owner check. This needs a
   runner release. Proposed: defer to phase 4.
2. **Admin visibility.** Should workspace admins see every sub-identity in
   the workspace, or only those that acted in projects they can see?
   Proposed: the latter, derived from activity, decided with the listing
   endpoint in phase 4.
3. **`speaker_*` on the web-app surface.** Proposed: make them read-only
   in phase 2, after confirming `apps/web_new` never sends them.

## 11. Changes from revision 1

| Revision 1 (Django)                                        | Revision 2 (Rust)                                                                    |
| ---------------------------------------------------------- | ------------------------------------------------------------------------------------ |
| Django model and migration                                 | Native migration in `rust-api/crates/migration`; SeaORM entities regenerated          |
| Two columns on every audited table (about 232 columns)     | Three columns: comments, activities, issues                                          |
| Central stamp in `BaseModel.save()` from a thread-local    | Explicit: `WriteCtx.agent`, named struct fields, a required activity parameter       |
| DRF hook on `BaseAPIView.initial()`                        | `Preamble.agent`, resolved in the v1 preamble                                        |
| Foreign run id → 400 on every write                        | Best effort: none plus a warning; only the state move keeps its 400                  |
| Sub-identity created at enrollment, renamed and revoked by hooks; backfill per runner | Created and name-synced on first use; "removed" derived; no hooks, no backfill |
| `revoked_at`, `avatar_asset` columns                       | Dropped                                                                              |
| Kinds `runner`, `mcp`, `cloud_agent`, `assistant`          | `runner`, `mcp`, `assistant`                                                         |
| MCP identifies itself with a header on the public API      | MCP attaches the sub-identity to the `WriteCtx` it already builds                    |
| `acting_as()` beside `crum.impersonate`                    | Not needed: server-side writers pass the value explicitly                            |
| Celery kwarg added at 24 call sites by hand                | Required parameter on the kwargs builders; the compiler finds every site             |
| "On behalf of" assumed to be the person who asked          | The account is the credential's owner; the asker comes from the run                  |
| Shared runners "flagged, not solved"                       | Non-owner runs exist today and are handled by step 4 of the rule                     |
| UI changes in `apps/web` and `apps/space`                  | Out of scope; `apps/web_new` follow-up; the space surface is excluded for privacy    |

The review comments on PR #431 map to: point 1 → §3.1 and §3.4 step 4;
point 2 → §3.3; point 3 → §3.5; point 4 → §3.4; point 5 → moot, there is
no `updated_by` sibling and no central stamp; point 6 → §3.2.

# Sub-Identities — Making the Actor Formal

> Directory: `.ai_design/create_sub_identity/`
>
> **Status:** ready for implementation, revision 3 (2027-01-01). Every
> decision is settled (§11). No code yet.
>
> **Scope:** the Rust backend (`rust-api/`), plus the contract types in
> `packages/api-client` and one change in the cloud overlay. The Django
> backend (`apps/api`) is frozen and gets no change. Frontend rendering is a
> follow-up (§10).
>
> **Code baseline:** `main` at `7974a845c`. Paths are relative to
> `rust-api/crates/` unless they start with another root. Line numbers are
> exact at the baseline only; each work unit (§8) re-derives the ones it
> touches against its own base commit.
>
> Revision 1 (2026-09-21) was written against Django. Revision 2 redid the
> mechanisms for Rust. Revision 3 is a second review against the code: it
> corrects two mechanisms revision 2 got wrong (§12), settles the open
> questions, and adds the work units.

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
agent's `pidash` CLI sends it as `X-Api-Key`; the v1 work-item preamble
resolves it to the token's user
(`api/src/v1_work_items/handlers_core.rs:364`, `:543`). The token carries
no runner identity.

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
  user id. `domain::*` writes stamp `created_by` / `actor_id` from it. The
  v1 work-item handlers build it from the preamble in four copies of
  `domain_write_ctx` (`handlers_core.rs:1491`, `handlers_social.rs:298`,
  `handlers_relations.rs:341`, `handlers_pr_links.rs:275`) and three inline
  sites (`handlers_finish.rs:666`, `handlers_move_search.rs:1222`,
  `handlers_labels_pages.rs:4303`). The cloud MCP connector builds one
  through `pidash_sdk` and calls the same `services/src/operations/*`.
- The web-app (`app_*`) handlers mostly set `created_by` by hand and use
  no shared operation. Only a browser session reaches them.
- Comment rows are inserted through `CommentRows`
  (`services/src/domain/comments.rs:548`), a struct that names `actor_id`,
  `created_by` and the three `speaker_*` fields. Issues are inserted by
  `domain::issues::create` (`services/src/domain/issues.rs:1224`), which
  takes the `WriteCtx`.

### 2.4 Activity rows are written by a job

Writers enqueue the `issue_activity` task
(`services/src/domain/activity.rs`, `ISSUE_ACTIVITY_TASK`) with a kwargs
map that includes `actor_id`. Two properties matter here:

- **There is no single kwargs builder.** "The per-view kwarg builders stay
  with their views" (`domain/activity.rs`). Outside the web-app and space
  surfaces the map is built in `services/src/v1_work_items/tasks.rs`,
  `services/src/domain/issues.rs:562`, `domain/comments.rs`,
  `operations/comments.rs`, `operations/relations.rs`,
  `orchestration/relations.rs`, three v1 handlers and the assistant tools.
- **The worker rejects unknown kwargs.** `bind_issue_activity`
  (`jobs/src/tasks_webhooks/activity_dispatch.rs:209`) mirrors Python's
  call binding: a key outside its eleven names fails the task
  (`:248`), and the activity rows are not written.

The dispatcher builds `ActivityRow`s
(`services/src/tasks_webhooks/activity_issue.rs:94`) and inserts the
batch. The "issue created" row is inserted separately and takes its actor
from the issue row, not from the caller (`CreatedIssueRef`, `:114`).

### 2.5 The schema is owned by the Rust migrator

`rust-api/crates/migration` owns the schema
(`.ai_design/schema_ownership/design.md`). New changes are **native**
migrations appended to `NATIVE` (`migration/src/lib.rs:79`) with a match
arm in `PortNative::up`. Each runs in its own transaction with
`lock_timeout = 30s` and `statement_timeout = 10min` (`lib.rs:283`). There
is no non-transactional path, so `CREATE INDEX CONCURRENTLY` is not
available. Existing foreign keys are Django's: `DEFERRABLE INITIALLY
DEFERRED` with no `ON DELETE` action; deletes are emulated in Rust.
Entities are maintained by the procedure in `db/src/entity/mod.rs`.

### 2.6 Responses are shaped per surface

Comment, activity and issue responses are rendered separately for v1
(`services/src/v1_work_items/shape_social.rs`, `services/src/read/`), the
web app (`api/src/app_issues/handlers_engage.rs`,
`services/src/app_issues/serializers_*.rs`) and the public space surface.
Golden fixtures under `rust-api/fixtures/` pin many of these bodies.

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
and reachable from the comment through `speaker_agent_run_id`. It is never
the account half.

There is deliberately **no `actors` table**: the account half is already
in every table, and re-pointing those foreign keys would rewrite the
schema for no gain.

Rejected alternative: **a bot user per runner** in `actor_id`. It would
need workspace and project memberships to pass permission checks, and
would then appear in member lists, assignee pickers, mentions and seat
counts. It would also lose the link to the responsible human. The existing
system bot ("Open Dash Bot", `services/src/domain/identity.rs:685`) is
unaffected: it is an account, it writes with `sub_identity = NULL`, and it
stays the author of system comments, including the run-failure notes in
`services/src/runner_runs/lifecycle.rs`.

### 3.2 New table: `sub_identities`

```sql
CREATE TABLE IF NOT EXISTS sub_identities (
    id            uuid PRIMARY KEY,
    owner_id      uuid NOT NULL REFERENCES users (id)      ON DELETE CASCADE,
    workspace_id  uuid NOT NULL REFERENCES workspaces (id) ON DELETE CASCADE,
    kind          varchar(24)  NOT NULL CHECK (kind IN ('runner', 'mcp', 'assistant')),
    display_name  varchar(128) NOT NULL,
    runner_id     uuid REFERENCES runner (id) ON DELETE SET NULL,
    created_at    timestamptz NOT NULL,
    updated_at    timestamptz NOT NULL,
    CONSTRAINT sub_identities_runner_kind CHECK (runner_id IS NULL OR kind = 'runner')
);
CREATE UNIQUE INDEX IF NOT EXISTS sub_identities_runner_uniq
    ON sub_identities (runner_id) WHERE runner_id IS NOT NULL;
CREATE UNIQUE INDEX IF NOT EXISTS sub_identities_singleton_uniq
    ON sub_identities (owner_id, workspace_id, kind) WHERE kind <> 'runner';
CREATE INDEX IF NOT EXISTS sub_identities_owner_idx
    ON sub_identities (owner_id, workspace_id);
CREATE INDEX IF NOT EXISTS sub_identities_workspace_idx
    ON sub_identities (workspace_id);
```

Decisions:

- **Its own table, not a foreign key straight to `runner`.** Runner rows
  are hard-deleted; history must still read "rich-mbp-1 created this
  issue" afterwards. The other kinds have no runner row.
- **Created on first use, not at enrollment.** The first attributed write
  by a runner inserts the row (§3.4). Runner rows are inserted and renamed
  in several places; creating lazily needs no hook in any of them and no
  backfill, and the table holds exactly the identities that have acted.
- **The name is synced on use.** Each resolve compares `runner.name` with
  `display_name` and updates it when they differ. A rename shows up from
  the runner's next write. There is no separate rename: one name, edited
  on the runner.
- **Real `ON DELETE` actions**, unlike the Django-era keys. The Rust delete
  services replay Django's delete collector statement by statement; an
  emulated action would have to be added to each of them and to the
  catalog-driven hard-delete job. A database action is correct on every
  path, including owner and workspace deletes. After a runner is deleted
  the row survives with its last `display_name`.
- **"Removed" is derived, not stored.** A runner sub-identity is removed
  when `runner_id IS NULL` or its runner has `revoked_at` set. A removed
  sub-identity can never be resolved for a new write, because resolution
  starts from a live runner.
- **Workspace-scoped**, matching `runner` and `machine_token`. The same
  laptop serving two workspaces yields two sub-identities.
- **No avatar column.** The frontend draws a generic agent avatar.

### 3.3 New columns on existing tables

| Table              | Account half (exists) | Sub-identity half (new)      |
| ------------------ | --------------------- | ---------------------------- |
| `issue_comments`   | `actor_id`            | `actor_sub_identity_id`      |
| `issue_activities` | `actor_id`            | `actor_sub_identity_id`      |
| `issues`           | `created_by_id`       | `created_by_sub_identity_id` |

Each is `uuid NULL`, referencing `sub_identities (id) ON DELETE SET NULL`.

- **Only these three.** Nothing reads attribution outside the issue
  surface, and without a central stamp every insert would have to be
  edited. Other tables are added when a feature needs them.
- **No `updated_by_sub_identity` on `issues`.** Every edit already writes
  an `issue_activities` row, which carries the pair. A second copy on the
  issue row would have to be cleared at every human edit site.
- **No reactions or votes.** No agent surface writes them.
- **No backfill.** NULL means "the human acted directly", the honest
  reading of every historical row.

**Three native migrations**, because each runs in one transaction and
holds its locks until commit:

1. `sub_identities_schema`: the table of §3.2; then for each of the three
   tables `ADD COLUMN IF NOT EXISTS …` and
   `ADD CONSTRAINT … FOREIGN KEY … NOT VALID`. Both are metadata-only, so
   the `ACCESS EXCLUSIVE` lock is held for milliseconds.
2. `sub_identities_validate`: `VALIDATE CONSTRAINT` for the three keys.
   It scans each table under `SHARE UPDATE EXCLUSIVE`, which does not block
   reads or writes.
3. `sub_identities_indexes`: one partial index per column,
   `CREATE INDEX IF NOT EXISTS … WHERE <column> IS NOT NULL`. They serve
   the `ON DELETE SET NULL` lookups now and the "written by agent X"
   filters later, and stay tiny because almost every row is NULL. A plain
   `CREATE INDEX` blocks writes to its table for one sequential scan.

Release check for migration 3: time
`SELECT count(*) FROM issue_activities` on the production database before
the release. Up to a few seconds, ship as written. Longer than that, ship
migrations 1 and 2 only and hold migration 3 until the migrator has a
non-transactional path; nothing in phases 1 to 3 needs the indexes to be
correct.

**Invariant:** `sub_identity.owner_id` equals the account column beside
it. It is not a database constraint; it holds because one function
produces the pair (§3.4) and is covered by tests (§7).

**Entities.** Add `db/src/entity/sub_identities.rs` and the new column to
`issue_comments.rs`, `issue_activities.rs` and `issues.rs`, following the
procedure in `db/src/entity/mod.rs` (port only the changed columns; keep
the hand edits).

### 3.4 Resolving the sub-identity

**Types** (`services/src/domain/ctx.rs`, re-exported through
`pidash_sdk::domain`):

```rust
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActingAgent {
    pub sub_identity_id: Uuid,
    /// The verified run, when the sub-identity was resolved from one.
    pub run_id: Option<Uuid>,
}
```

**Where.** In the v1 work-item preamble (`handlers_core.rs:543`), which
already has the headers, the pool, the authenticated user and the
workspace. `Preamble` gains `pub agent: Option<ActingAgent>`. The v1
modules with their own authentication (`v1_assets`, `v1_cycles_modules`,
`v1_projects`, `v1_schedulers`) are not changed: they write none of the
three tables.

**One read.** A new query in `auth_reads.rs`, `acting_runner_by_run_id`,
returns for a run id: the `RunFacts` columns, the runner's `name`,
`revoked_at` and `workspace_id`, and the runner's sub-identity `id` and
`display_name` if a row exists (`agent_run` → `runner` → `LEFT JOIN
sub_identities`).

**Rule.** A pure function `resolve_acting_agent` beside `run_belongs_to`
in `perms.rs`. It yields nothing unless every step holds:

1. The run header is present, non-blank and a UUID.
2. The run exists.
3. `run_belongs_to(user, run)`.
4. The run has a runner, and `runner.owner_id == user`. This is the §3.3
   invariant: the account is the authenticated user, so the sub-identity
   must be theirs. A user who only _created_ a run on someone else's
   runner may speak for the run, but does not get that runner's identity.
5. The runner is not revoked, and its workspace is the request's.

**Get-or-create** (`services/src/domain/sub_identities.rs`,
`ensure_for_runner`), called only when the rule passes and the read found
no row or a different name:

```sql
INSERT INTO sub_identities (id, owner_id, workspace_id, kind, display_name,
                            runner_id, created_at, updated_at)
VALUES ($1, $2, $3, 'runner', $4, $5, now(), now())
ON CONFLICT (runner_id) WHERE runner_id IS NOT NULL
DO UPDATE SET display_name = EXCLUDED.display_name, updated_at = now()
RETURNING id;
```

It runs on the primary pool outside the handler's transaction. It is
idempotent, so concurrent first writes converge on one row.

**Failure is never an error.** Attribution is best effort: any failed
step, or a database error in the read or the upsert, yields `None`, the
write proceeds as the human, and a warning is logged (steps 3 to 5 and
database errors; steps 1 and 2 are silent). The state-move endpoint keeps
its own 400 for a foreign run id through `resolve_moved_by_run`; that rule
is about ticker accounting and is not widened to other writes.

Unlike `resolve_moved_by_run`, the rule does not require the run to be
active on _this_ issue. An agent legitimately comments on a sub-issue, or
posts its final note just after the run finishes.

**Cost.** The CLI sends the header only on writes, so reads pay nothing.
An attributed write pays one extra query; the upsert happens only on first
use and after a rename.

### 3.5 Stamping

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

`WriteCtx::new(actor)` keeps its signature, so existing callers, including
the cloud overlay, compile unchanged and write `agent = None`. The SDK
surface (`sdk/SURFACE.txt`, `sdk/tests/surface.rs`) gains `ActingAgent`.

**Context.** The seven v1 construction sites of §2.3 add
`.with_agent(pre.agent.clone())`. Fold the four `domain_write_ctx` copies
into the one in `handlers_core.rs` while there.

**Comments.** `CommentRows` gains `actor_sub_identity_id: Option<Uuid>`.
It is a plain struct, so every constructor fails to compile until it
states a value: the domain comment writes pass
`ctx.agent.as_ref().map(|a| a.sub_identity_id)`; the web-app, space,
system and job constructors pass `None`.

**Issues.** `domain::issues::create` writes
`created_by_sub_identity_id` from `ctx.agent` in its insert
(`services/src/domain/issue_create_sql.rs`). Callers do not change.
Issue inserts outside the domain path (web-app handlers, seeds) leave the
column NULL.

**Activities.** One helper in `services/src/domain/activity.rs`:

```rust
pub const SUB_IDENTITY_KWARG: &str = "sub_identity_id";

/// Add the acting agent to an `issue_activity` kwargs map. No key when
/// `agent` is `None`, so a human's task is byte-identical to today's.
pub fn stamp_agent(kwargs: &mut Map<String, Value>, agent: Option<&ActingAgent>);
```

Because there is no single builder (§2.4), the helper is called at each
place that builds `issue_activity` kwargs **on a path an agent can
reach**. At the baseline those are:

| File                                            | `ISSUE_ACTIVITY_TASK` uses at the baseline  |
| ----------------------------------------------- | ------------------------------------------- |
| `services/src/domain/issues.rs`                 | 10, through its local `issue_activity_kwargs` (`:562`) and the move kwargs |
| `services/src/domain/comments.rs`               | 4                                           |
| `services/src/operations/comments.rs`           | 2                                           |
| `services/src/operations/relations.rs`          | 2                                           |
| `services/src/orchestration/relations.rs`       | 5                                           |
| `api/src/v1_work_items/handlers_social.rs`      | 4                                           |
| `api/src/v1_work_items/handlers_activity.rs`    | 2                                           |
| `api/src/v1_work_items/handlers_relations.rs`   | 1                                           |

Sites that only a browser session or a job reaches (`api/src/app_*`,
`api/src/space`, `jobs/src/*`) are not touched: they can never have an
agent. The assistant tools (`api/src/turn/tools_local_store.rs`) are
covered in §3.6.

The counts include imports and tests; U4 re-derives the enqueue sites
with `git grep ISSUE_ACTIVITY_TASK`. This list is the one part the
compiler does not enforce. The guard is the
contract matrix in §7: one case per agent write command, each asserting
the activity rows it produced carry the sub-identity.

**Worker.** `bind_issue_activity` accepts `sub_identity_id` as a twelfth,
optional name (absent or null → `None`; present → must be a UUID string).
`IssueActivityCall` and `ActivityRow` gain the optional id. The dispatcher
sets it on every row of the batch in the one place rows are bound for
insert (`bind_row`), not in each of the row builders. The separately
inserted "issue created" row takes `issues.created_by_sub_identity_id`
through `CreatedIssueRef`, the same way it takes `created_by_id`.

Because an older worker rejects the new key (§2.4), **the worker change
ships in a release before the first sender** (§8). Human writes never send
the key, so they are unaffected in any deploy order.

Comment edits and deletes are not stamped on the comment row. The activity
row they produce carries the pair.

### 3.6 Other kinds

Both use `ensure_singleton(owner, workspace, kind, display_name)` in
`services/src/domain/sub_identities.rs` (an upsert on
`sub_identities_singleton_uniq`), exported through the SDK.

- **`assistant`**, display name "Open Dash AI". The assistant's
  server-side tools write as the chatting user with that speaker label
  (`api/src/turn/tools_local_store.rs:3226`). Where the tool store builds
  `CommentRows`, creates issues or enqueues `issue_activity`
  (`tools_local_store.rs:2093`), it stamps the user's `assistant`
  singleton.
- **`mcp`**, display name "MCP". The cloud connector already builds a
  `WriteCtx` and calls the shared operations (`private-pi-dash`,
  `rust-cloud/crates/cloud-api/src/mcp/`). It attaches the singleton with
  `with_agent`, and calls `stamp_agent` where it builds its own activity
  kwargs. No header, and no change to the public API.
- **No `cloud_agent` kind.** Under the agent naming convention
  (`.ai_design/agent_naming_convention/design.md`) the cloud agent is only
  the assistant's chat engine and never runs an issue.

### 3.7 Authorization

Unchanged. Every permission check keeps reading the **account**. A
sub-identity is attribution, never authority: it cannot have access its
owner lacks. Edit and delete rights on an agent's comment stay with the
account.

### 3.8 API shape

Additive: one new nullable field beside each account field. Existing
`actor`, `actor_detail` and `created_by` keep their shape.

```json
"actor_sub_identity": { "id": "…", "kind": "runner",
                        "display_name": "rich-mbp-1", "removed": false }
```

| Response                      | New field                 |
| ----------------------------- | ------------------------- |
| comment (list, detail, write) | `actor_sub_identity`      |
| issue activity (list)         | `actor_sub_identity`      |
| issue (detail, write)         | `created_by_sub_identity` |

- The value is `null` when the human acted directly. `removed` is the
  derived flag of §3.2 and always `false` for the singleton kinds.
- Issue **list** responses do not carry it; the detail does.
- One read helper, `services/src/read/sub_identity.rs`: a batch lookup
  `sub_identities_by_id(db, ids)` (joined to `runner` for `removed`) and
  the JSON renderer. Each existing renderer calls it where it renders
  `actor_detail`: the v1 shapes and the web-app serializers of §2.6.
- **The public space surface does not return it.** Runner names are often
  hostnames. Space keeps its current `speaker_label` behaviour.
- Golden fixtures that pin these bodies are regenerated.
- `packages/api-client/src/contracts/` (`issue-comments.ts`, `issues.ts`
  and the activity contract) gain the optional field.

### 3.9 Fate of `speaker_*`

| Field                  | After                                                                                          |
| ---------------------- | ---------------------------------------------------------------------------------------------- |
| `speaker_type`         | Forced to `agent` when the write has an `ActingAgent`. Otherwise as sent, as today.            |
| `speaker_label`        | Kept, client-supplied. It names the agent program, which is orthogonal to the runner.          |
| `speaker_agent_run_id` | Set from `ActingAgent.run_id` when that is `Some`; a body value that disagrees is ignored.     |

These three rules live in `operations::comments::create` and `update`,
the single comment operation the v1 handlers and the MCP tools share. The
CLI flags `--as-agent` / `--agent-run-id` keep working.

An unattributed write can still claim `speaker_type = agent` with any
label. That is today's behaviour and stays, so scripts that post as an
agent outside a run keep working. The verified signal is
`actor_sub_identity`; readers that need to trust "an agent wrote this"
use that.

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

- The CLI, the daemon and the prompts. The header is already sent, and a
  runner on an old build still sends the legacy header name the server
  reads.
- The Django backend. It reads neither the new table nor the new columns,
  and ignores the extra nullable columns.
- Permission checks, notification recipients and webhook payloads.
- Every human write: same rows, same task payloads, same responses apart
  from the new `null` field.

## 7. Tests

- **Rule (unit, `perms.rs`)**: no header; malformed; unknown run; foreign
  run (none, no error); caller created the run but does not own the runner
  (none); run without a runner; revoked runner; workspace mismatch;
  finished run (resolves); run on another issue (resolves).
- **`sub_identities` (database tests)**: first use inserts; concurrent
  first use yields one row; a rename updates `display_name`; deleting the
  runner nulls `runner_id` and keeps the row and its name; deleting the
  owner removes the row and nulls the three sibling columns;
  `ensure_singleton` is idempotent per `(owner, workspace, kind)`.
- **Migration**: the three migrations apply on a fresh and on an adopted
  database and are no-ops when re-run; the entity parity test passes.
- **Worker**: `bind_issue_activity` accepts the key absent, null and set,
  and rejects a non-UUID; every row of a batch carries the id; the "issue
  created" row takes it from the issue; a task without the key writes
  NULL.
- **Contract matrix (`rust-api/contract-tests/`, Rust server only)**: for
  each agent write, once with a valid run header and once without, assert
  the stored sub-identity column on every row it writes, and the response
  field. Derive the command list from the CLI's non-GET calls that reach
  the three tables (`runner/src/cli/comment.rs`, `issue.rs`,
  `run_cmd.rs`); it includes at least comment add, comment update, issue
  create, issue patch (a field change and a state move) and run finish
  with a comment. Also: a body `speaker_agent_run_id` that
  disagrees with the header is ignored; a foreign run id does not fail a
  comment; the web-app surface returns the field for the same rows; the
  space surface does not.
- **SDK**: the surface test covers `ActingAgent`, `with_agent`,
  `stamp_agent` and `ensure_singleton`.

## 8. Work units

Each unit is one pull request. A pull request that touches `rust-api/`
may touch nothing outside it and the quarantine allowlist
(`.github/workflows/rust-api.yml`), so the contract types and the overlay
are separate units, and no unit edits this document.

| Unit | Content                                                                                                          | Needs   |
| ---- | ---------------------------------------------------------------------------------------------------------------- | ------- |
| U1   | Migrations 1 to 3 (§3.3), the four entities, parity test                                                         | —       |
| U2   | Worker: bind the optional kwarg, stamp rows, the "issue created" row (§3.5 Worker)                               | U1      |
| U3   | `ActingAgent`, `WriteCtx.agent`, `with_agent`, `stamp_agent`, `domain/sub_identities.rs`, SDK surface. No caller changes | U1 |
| U4   | Resolver and `Preamble.agent`; the seven context sites; comment and issue stamps; activity senders; `speaker_*` rules (§3.4, §3.5, §3.9); contract matrix | U2 released, U3 |
| U5   | Read helper and the new response fields on v1 and the web app; fixtures (§3.8)                                   | U1      |
| U6   | `packages/api-client` contract fields                                                                            | U5      |
| U7   | `assistant` kind in the chat tools (§3.6)                                                                        | U2 released, U3 |
| U8   | `mcp` kind in `private-pi-dash`, after its pinned OSS commit includes U3                                         | U2 released, U3 |

**Release gate.** "U2 released" means a release containing U2 is running
on every worker before a release containing U4, U7 or U8 is deployed. The
simplest way to honour it is to merge U4 only after the release with U2 is
in production.

**Rollback.** Rolling the API back is always safe. Rolling the worker back
to a build without U2 while attributed `issue_activity` tasks are queued
fails those tasks; let the queue drain first, or roll the API back first.

U1 to U3 and U5 change no behaviour on their own. The feature turns on
with U4: from then on agent writes through the CLI are attributed.

## 9. Not in this design

- **Chat turns.** Writes from runner direct chat and the desktop assistant
  carry no run id (§2.2) and stay `sub_identity = NULL`, as today.
  Attributing them needs the daemon to export the chat session id and the
  CLI to send it, that is, a runner release. It is a separate design.
- **List filters and a sub-identity listing endpoint**, including what a
  workspace admin may see. They follow once the frontend needs them; the
  partial indexes of §3.3 are in place for the filters.
- **Locking `speaker_*` on the web-app surface.** The browser session can
  still send them (`api/src/app_issues/handlers_engage.rs:3023`);
  `apps/web_new` does not. It is a separate hardening change, and not
  needed here because `actor_sub_identity` is the trusted signal.
- **Upgrading historical agent comments** through
  `speaker_agent_run_id → agent_run.runner_id`. Possible only where the
  runner still exists; not planned.
- **Notification and webhook wording.**

## 10. Frontend follow-up

`apps/web_new` already shows `speaker_label` as an agent comment's header
name. After U6 it can show the runner, the program and the account
together, for example "rich-mbp-1 · Codex · on behalf of Rich M", mark a
removed runner, and name the sub-identity in the activity feed and in an
issue's "created by".

## 11. Decisions

| #   | Decision                                                                                                   |
| --- | ---------------------------------------------------------------------------------------------------------- |
| D1  | The actor is `(account, sub_identity)`; no `actors` table; no bot user per runner.                         |
| D2  | The account is the credential's owner. The person who asked comes from the run.                            |
| D3  | Kinds are `runner`, `mcp`, `assistant`.                                                                    |
| D4  | Three columns only; no `updated_by` sibling; no backfill.                                                  |
| D5  | Runner sub-identities are created and name-synced on first use. No independent rename.                     |
| D6  | "Removed" is derived from the runner row.                                                                  |
| D7  | The new foreign keys use real `ON DELETE` actions.                                                         |
| D8  | Resolution is best effort and never rejects a write.                                                       |
| D9  | The sub-identity travels in `WriteCtx.agent`; activities carry it as an optional task kwarg.               |
| D10 | The worker accepts the kwarg one release before anything sends it.                                         |
| D11 | The API adds one nullable object per account field; the public space surface is excluded.                  |
| D12 | Chat turns, filters, the listing endpoint and `speaker_*` locking are out of scope (§9).                   |

## 12. Changes from earlier revisions

Corrected in revision 3 (found by reviewing revision 2 against the code):

- **Activity kwargs.** Revision 2 put a required parameter on "the" kwargs
  builder and relied on the compiler to find every site. There is no
  single builder (§2.4). Now: one `stamp_agent` helper, an explicit list
  of agent-reachable sites, and a contract matrix as the guard.
- **Worker compatibility.** Revision 2 said the kwarg was optional and old
  tasks keep running, which covered only one direction. An older worker
  _rejects_ the new key. Now: the worker ships first (D10), with a
  rollback rule.
- **Migration locking.** `NOT VALID` plus `VALIDATE` in one migration
  gains nothing, because the migrator holds one transaction per
  migration, and there is no concurrent-index path. Now: three
  migrations and a release check.
- **One resolver query** instead of a run lookup plus a sub-identity
  lookup; database errors in resolution also degrade to "no agent".
- **API shape.** `actor_info` with a repeated account half became a single
  `actor_sub_identity` object beside the existing `actor_detail`.
- **Open questions closed**: chat turns, admin visibility and `speaker_*`
  locking moved to §9; the `ops` integrity check was dropped in favour of
  tests.
- **System comments** (run-failure notes) are stated as unattributed.
- **Work units** with dependencies, the release gate and the CI
  quarantine constraint.

From revision 1 (Django) to revision 2 (Rust):

| Revision 1                                                 | Since revision 2                                                           |
| ---------------------------------------------------------- | -------------------------------------------------------------------------- |
| Django model and migration                                 | Native migrations; SeaORM entities                                         |
| Two columns on every audited table (about 232 columns)     | Three columns                                                              |
| Central stamp in `BaseModel.save()` from a thread-local    | Explicit: `WriteCtx.agent` and named struct fields                         |
| DRF hook on `BaseAPIView.initial()`                        | `Preamble.agent`, resolved in the v1 work-item preamble                    |
| Foreign run id → 400 on every write                        | Best effort; only the state move keeps its 400                             |
| Created at enrollment; rename and revoke hooks; backfill   | Created and name-synced on first use; "removed" derived                    |
| `revoked_at`, `avatar_asset` columns                       | Dropped                                                                    |
| Kinds `runner`, `mcp`, `cloud_agent`, `assistant`          | `runner`, `mcp`, `assistant`                                               |
| MCP identifies itself with a header on the public API      | MCP attaches the sub-identity to the `WriteCtx` it already builds          |
| `acting_as()` beside `crum.impersonate`                    | Not needed: server-side writers pass the value explicitly                  |
| "On behalf of" assumed to be the person who asked          | The account is the credential's owner                                      |
| Shared runners "flagged, not solved"                       | Non-owner runs exist today and are handled by step 4 of the rule           |
| UI changes in `apps/web` and `apps/space`                  | `apps/web_new` follow-up; the space surface is excluded                    |

The review comments on PR #431 map to: point 1 → §3.1 and §3.4 step 4;
point 2 → §3.3; point 3 → §3.5; point 4 → §3.4; point 5 → moot, there is
no `updated_by` sibling and no central stamp; point 6 → §3.2.

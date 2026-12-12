# Unified backend architecture: thin handlers, shared operations, one permission check

Status: **proposed** (awaiting maintainer decision; drafted 2026-12-09). Follows the
Django → Rust conversion (PIDASHCONV-1) now that `rust-api` is the production backend and
`apps/api` is deprecated. Issues are filed from [`execution.md`](execution.md); each issue
names its unit id (`UOP-xx`).

Companions: [`current-state.md`](current-state.md) holds the measurements and code
references; [`execution.md`](execution.md) holds the stages, units, issue templates and
the rules for the agents that do the work.

Research basis: OSS `main` at `5f28f7e47`, private overlay `main` at `5397677`. File:line
references were read at that basis and must be rechecked by the implementing run.

Public document: it describes OSS crates and the contract a downstream overlay relies
on. Overlay-side changes are described only as far as that contract requires.

## 1. Problem

The backend exposes the same user actions to several frontends: the web app, the v1 API
behind the `pidash` CLI, and MCP tools. The port from Django was done view by view, and
Django had separate web and v1 views, so the Rust code has a separate implementation of
each action per frontend. No phase after cutover consolidated them.

| Measure (at `5f28f7e47`)                                  | Value                                   |
| --------------------------------------------------------- | --------------------------------------- |
| Write actions exposed on two or more frontends            | 77                                      |
| Of those, with any shared entry point                     | 15                                      |
| Of those, where the web uses the shared entry point       | 0                                       |
| Production lines in web handlers (`crates/api/src/app_*`) | ~178,000                                |
| Production lines in v1 handlers (`crates/api/src/v1_*`)   | ~86,000                                 |
| Production lines in the shared operations layer           | 7,930                                   |
| Entity queries written inline in `crates/api`             | 1,193 finds, 471 writes                 |
| Permission tables / gate functions                        | ~20 / more than 100                     |
| Full validators for an issue write                        | 2 (plus one unused, plus the assistant) |
| Structs describing an issue row                           | 25 or more                              |
| Definitions of `Denial` / `pool_of` / `actor`             | 62 / 75 / 32                            |

Three consequences follow.

**Rules drift between frontends.** For "update an issue" the three frontends disagree on
who may do it and which rules apply (`current-state.md` §7.3). The web lets the issue's
creator and a workspace admin through; v1 and MCP do not. Web and v1 enforce the
project's run policy on a state change; MCP does not. v1 enforces the work-type lock and
the own-issue-run refusal; web and MCP do not. A fix lands in one copy: PDASHOSS01-328
was fixed on v1 in #3318 and stayed broken on the web.

**The shared layer that exists is the v1 endpoint in a function.** `operations::issues::update`
takes the raw JSON body, returns a pre-rendered v1 response string with an HTTP status,
checks no permission, and expects its caller to pre-fetch rows. The v1 handler still runs
about 200 lines of rules before calling it. MCP has to build a v1-shaped JSON body, parse
the response string back, and match errors by string. The web cannot use it at all.

**A new frontend or a new action has no obvious home.** Each new endpoint copies the
nearest handler, including its permission table and its plumbing.

## 2. Decision

**D1. Four layers, one direction.** A handler calls only operations. An operation calls
data access to read and the domain to write. The domain writes to the database itself
and may call data access for the reads a write needs. Data access calls nothing above
it, so a read can never cause a write.

```text
handler ──► operation ──► domain (writes) ──► database
                 │              │
                 └──────────────┴──► data access (reads) ──► database
```

A read request goes handler → operation → data access and never enters the domain. A
write request goes handler → operation → data access (load and check) and then
operation → domain (write). There is no other path: no handler reaches the domain or
data access directly, for a read or for a write (D14).

| Layer       | Crate and path                                  | Owns                                                                                                                                                                    | Must not contain                                         |
| ----------- | ----------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------- |
| Handler     | `crates/api/src/<surface>_*`; overlay MCP tools | Authenticate; parse the transport and wire format into the operation's typed input; call the operation; render the typed result or error in that frontend's wire format | Queries, role checks, business rules, transactions       |
| Operation   | `crates/services/src/operations/<aggregate>/`   | Authorization, read scope, policy gates, validation, loading current state, sequencing the write and its follow-ups                                                     | HTTP types, status codes, JSON bodies, wire field names  |
| Domain      | `crates/services/src/domain/`                   | The transaction, the row writes, the after-commit effects (activity, transition, jobs)                                                                                  | Permission decisions; per-frontend variants of one write |
| Data access | `crates/services/src/read/` and `crates/db/`    | Loaders and query builders, grouped by entity                                                                                                                           | Directories or functions named after a frontend          |

Presentation code that is neither transport nor rule (serializers, wire-name adapters)
stays per frontend in `crates/services/src/app_*` and `crates/services/src/v1_*`, and is
called only by that frontend's handlers.

**D2. An operation is one user action, with typed input and typed output.** One function
family per action ("update an issue"), named for the action and not for a route. Its
input is a typed change (`IssueChange`), never a JSON value. Its output is typed data
(the loaded entity before and after), never a rendered body. It returns a typed error.
An operation never mentions a status code, a wire field name, a content type, or a
frontend. A read is a user action like any other: "get an issue" and "list the issues of
a project" are operations, with a typed query as input and loaded entities as output.

**D3. Operations own authorization, and the type system makes it unskippable.** An
operation has two steps. `open` authorizes the actor for the action on the target and
loads the current state; it returns a grant with private fields that only `open` can
construct. `apply` takes the grant and the typed change. A caller cannot write without a
grant, the same way `ScopedIssue` already prevents writing a comment outside the gated
project.

The grant keeps the actor it was issued to, and `apply` has no actor parameter of its
own. The identity that was authorized is therefore the identity the run rules and the
audit fields use; a caller cannot authorize as one user and write as another.

The grant proves permission. It is not the state the write is built from: `apply`
reads the row again inside its transaction, under a row lock, and builds the write from
that (§5.2). Two requests that change different fields of one issue then both take
effect, where today the later full-row save can restore the earlier value of a field it
never touched.

The split keeps most of today's response precedence: a forbidden or archived target is
answered from `open`, before the handler parses the body, on every frontend. One case
moves. The web issue handlers read the body before they look the issue up, so a missing
issue sent with an unreadable body answers 415 or 400 today and answers 404 after the
change. The coverage unit pins each such case, and each is a `DIFF-n` row (§5.3).

**D4. One actor model.** Every frontend builds the same `Actor` and passes it to every
operation. It carries the user, the credential kind, the frontend, and the agent run if
there is one. The actor is always a user account: Pi Dash cannot tell today whether a
person or an AI agent is driving a request, on any frontend, and the actor model does
not pretend to (D17). It replaces `WriteActor`, the 24 `Actor` structs, the 9 `Preamble` pairs
and `MCPPrincipal`'s role in operations. Each frontend has one resolver that turns its
credentials (session, API token, machine token, session JWT) into an `Actor`, and every
resolver refuses a deactivated user. The actor keeps the credential kind instead of
discarding it, so a further kind of caller can be added later as a new variant without
changing any operation's signature.

**D5. One permission table, keyed by action.** `operations::authz` holds one `Action`
enum and one rule per action: the level (workspace or project), the roles allowed, the
creator and workspace-admin bypasses, and the archived-project rule. The rule format is
wide enough to hold the rules that exist today: a level for "any signed-in user" where
an action has no workspace or project; an owner-only option ("my comment"); project
settings as inputs (`members_can_edit_states`, `guest_view_all_features`, a secret
project); and, for the few rules that do not reduce to fields (the page owner, private
and locked rules), a custom check function that the entry names. Existing rules are
transcribed as they are, into a field or into a custom check. They are never
redesigned; the only changes are drift convergences under D10. Because the table is
keyed by action, a gate whose roles depend on the HTTP method becomes separate entries
for the read, the update and the delete. One loader builds
the membership facts. The pure deciders in `crates/auth/src/permissions/` remain the
kernel. The route-keyed `GATES` tables, the per-file `require_gate` copies and the MCP
guards are deleted as their actions migrate. Read actions (`IssueView`, `IssueList`, …)
are rows of the same table. For a list, authorization returns a scope: the set of rows
this actor may see. The list loaders take that scope as a required argument with
private fields, so a list cannot be loaded without it.

**D6. One validator per aggregate.** Field parsing uses one shared kernel for the scalar
rules (char, int, float, bool, date, datetime, choice, uuid) and their messages. Each
frontend has a thin wire adapter that maps its field names (`assignee_ids` or
`assignees`) onto the typed change and remembers the name the caller used, so an error
can echo it. The object-level rules run once, in the operation.

An adapter never rejects a field value. A value it cannot turn into the field's type is
carried as `Patch::Invalid` and reported by the operation with the other field errors.
The order of the gates and the field errors is then decided in one place, the
operation, and not by which frontend parsed the body.

**D7. Typed errors; frontends render them.** `OpError` names what went wrong
(`Forbidden(reason)`, `NotFound(entity)`, `ProjectArchived`, `Invalid(violations)`,
`Rule(violation)`, `Conflict(kind)`, `Stale`, `Internal`). Each frontend has one renderer
from `OpError` to its own status and body. This replaces the 62 `Denial` types as their
modules migrate.

**D8. One loaded type per entity.** `read::LoadedIssue` is the generated entity model
plus its joined references and optional annotations. Every operation loads through it.
Frontend-specific shapes such as `DecodedIssue` become views derived from it at render
time. Query scope (live only, or Django's `issue_objects`) is a parameter of the loader,
not a separate function.

**D9. Side effects are decided once.** The domain layer keeps its after-commit chain.
The operation chooses the effects through a small typed options struct. Follow-ups the
caller performs today (draining a pod after a re-pointed run, emitting the version task)
move inside the operation. Hook wiring and drain policy come from `Deps`, built once per
frontend at startup, not per request.

**D10. Classify every difference between copies before merging them.** This amends
`rust_orm` D6 for the period after Django's deprecation. When two frontends differ for
the same action, the difference is exactly one of:

| Class           | Meaning                                                                                    | Where it goes                                                                                                   |
| --------------- | ------------------------------------------------------------------------------------------ | --------------------------------------------------------------------------------------------------------------- |
| Wire            | Field names, body shape, datetime format, status code or error text for the same outcome   | The handler's adapter and renderer. No decision needed.                                                         |
| Caller context  | Something true of the caller, not the frontend: an agent run, a form body, a `pin` request | A field on `Actor` or on the typed input. No decision needed.                                                   |
| Intended policy | A deliberate product difference between frontends that is not about access (D17)           | A named option on the operation, with a comment saying why. Needs a maintainer decision recorded in the ledger. |
| Drift           | An accidental difference: one copy has a rule or a bug the other lacks                     | Converge. The default rules in §2.1 pick the winner; anything else is a decision issue.                         |

Every drift convergence is a behaviour change. It gets a `DIFF-n` row in
`.ai_design/validation/differences.md` and, if it fixes a ported bug, a note against its
`PB-` id.

**D11. Migrate by strangling, one action at a time.** The typed operations are built
beside the existing ones. For each action: pin behaviour with tests, build the typed
operation, repoint each frontend's handler, delete what is now unused. The legacy
`operations` modules stay callable until their last caller is gone. The project branch
(D18) works after every merged PR. Stopping early still gives a partial benefit, but only
by merging the branch to `main` in the state it has reached.

**D12. Behaviour is preserved by default, and tests come first.** A migration PR changes
no contract test and no fixture unless the change is a `DIFF-n` row approved in the
ledger. An action without contract coverage on every frontend that exposes it gets
coverage in a separate, earlier PR that changes no production code.

**D13. The layers are enforced by a ratchet.** A new guard counts, per file, the
constructs that break the layering (entity queries and transactions in handler files;
HTTP types and frontend-module imports in operations). Counts may only fall. A new
handler file starts at zero. This follows the existing `write_guard.py` and
`raw_sql_guard.py`.

**D14. Reads go through operations too; serializers stay per frontend.** There is no
exception for reads. A read handler is as thin as a write handler: it builds the actor,
parses the query parameters into the operation's typed query, calls the operation, and
renders the result. The read operation authorizes the actor against the permission
table (D5), applies the read scope, compiles the filters and ordering, and calls the
loaders. It returns loaded entities and paging data, never a rendered body.

Web, v1 and MCP return different wire shapes for the same entity on purpose
(`current-state.md` §5). Those renderers remain separate and are the only per-frontend
part of a read. Because the frontends show different columns and counts, a read
operation takes a typed `include` option naming the joined data and annotations to
load, so that no frontend pays for data it does not render.

Decided by the maintainer on 2026-12-10. It replaces the earlier position that handlers
call the loaders directly for list endpoints.

**D15. The action catalogue is the backlog and the progress measure.** A generated file
lists every action, the frontends that expose it, the function for each, its test
coverage, and its migration state. Issues are generated from it; progress is its
`migrated` count plus the ratchet totals.

**D16. Django parity is no longer a goal in itself.** Behaviour the web frontend, the
CLI, or a stored or wire value depends on is kept. Behaviour that exists only because
Django happened to do it (an HTTP 500 for a malformed body, the order of two
independent validation errors, an unpinned ported bug) may change when an action is
unified, through the same `DIFF-n` process. This replaces "same JSON byte for byte" in
`rust-api/README.md` for migrated actions and needs the maintainer's explicit approval
(§11).

**D17. Access depends on the actor, never on the frontend.** Pi Dash is built for people
and AI agents to work in the same system, and both reach it through all three
frontends. The web UI is mainly used by people and the CLI and MCP mainly by agents, but
that is a habit, not a rule the backend may rely on. So:

- There is one kind of caller: a user account. An AI agent reaches Pi Dash with a
  person's identity (CLI token, MCP token, or a browser it drives) and works under that
  person's access control. The backend has no reliable way to tell the two apart, so no
  rule may depend on "human" or "agent".
- What a caller may do is a function of the user (active or not), their workspace and
  project roles, their relation to the object (creator, assignee) and the project's
  settings. Nothing else.
- The frontend decides only how the caller is authenticated and how the request and
  response are encoded. `operations::authz` takes no `Surface` argument, so a rule that
  depends on the frontend cannot be written. `Actor.surface` is for audit fields and
  logs.
- A run id on a request (`X-Pi-Dash-Run-Id`, sent by the CLI) is request context, not
  identity: it says "this call is part of run X on this issue". The rules keyed on it
  today (the work-type lock, the own-issue-run refusal, skipping the run-policy gate for
  a run's own state move) stay keyed on it and behave as they do now. This design does
  not add a run id to the web or MCP frontends.
- Telling AI operations from human ones is a separate, later goal (§3).
- "Intended policy" in D10 can therefore never be an access rule.

Approved in principle by the maintainer on 2026-12-09.

**D18. All work lands on one project branch and reaches `main` in a single merge.** The
whole project, stage 0 included, is developed on a dedicated long-lived branch,
`new_bk_dev`, cut from `main` when the project starts. Every project PR targets that
branch. `main` keeps receiving unrelated work and is merged into the branch regularly.
The branch is tested until the done criteria (§10) hold, and then merged to `main` once,
by a merge commit and not a squash, so that each migration PR stays visible to
`git bisect`.

Two CI files land on `main` early. Neither is backend code.

- The layering guard and its allowlist (UOP-04). It stops handler files on `main` from
  gaining new queries and rules while the project runs. On `main` it enforces only the
  handler-side rules of §7; logic a new endpoint needs goes in `crates/services` until
  the typed operations arrive with the final merge.
- A scheduled workflow that starts the nightly contract matrix for `new_bk_dev`
  (UOP-09). GitHub starts scheduled workflows only from the default branch, so a
  schedule that exists only on the project branch never runs. This second file needs
  the maintainer's confirmation (§11).

The reason is isolation: a faulty migration cannot reach `main`, or anything deployed
from it, before the whole project has been verified together.

The costs are accepted with the decision and are handled in `execution.md` §3.1:

- A change on `main` to code the branch has already moved must be re-applied by hand in
  its new place. Git reports the conflict; it cannot resolve it.
- Endpoints added on `main` during the project do not use the typed operations and are
  migrated after they reach the branch. The guard on `main` keeps their handlers thin in
  the meantime.
- The final merge is large, and it is undone only as a whole.
- Nothing in the project is exercised by production traffic before the final merge.

The private overlay follows the same model on a branch of the same name.

Decided by the maintainer on 2026-12-10.

**D19. Outside systems are shared modules with a rule about who may call them.** Object
storage (S3), the Redis cache, rate limiting and the job queue are each implemented
once. Storage, cache and rate limiting are plain shared modules: the existing
`pidash-storage` crate and one module each for cache and rate limiting. They have one
implementation and nothing to substitute, so they are not interfaces on `Deps`. The
settings and connection handles they need (bucket, region, Redis client) are carried on
`Deps` and passed in. The job queue and the transition hook stay on `Deps` as injected
interfaces, as today: their implementations live in `pidash_jobs`, above `services`,
and the frontends drain queues differently (D9).

Which layer may call them:

| Outside system    | Operation                           | Domain, after commit             | Data access       | Handler                                                  |
| ----------------- | ----------------------------------- | -------------------------------- | ----------------- | -------------------------------------------------------- |
| Object storage    | yes (upload URLs, existence checks) | yes (delete a file with its row) | no                | no                                                       |
| Job queue         | only when no write is involved      | yes                              | no                | no                                                       |
| Cache, read       | yes                                 | no                               | read-through only | no                                                       |
| Cache, invalidate | no                                  | yes                              | no                | no                                                       |
| Rate limiting     | per-action limits                   | no                               | no                | per-request throttling, in middleware or `surface/` only |
| Session store     | no                                  | no                               | no                | authentication only, in middleware or `surface/`         |

An effect that must follow a successful write (queue a job, delete a file, clear a cache
entry) runs in the domain's after-commit step, so a rolled-back write leaves nothing
behind. A cached read is keyed by the caller's read scope (D5), so one user is never
served another user's view.

Any other outside service an in-scope action calls (the GitHub API, a mail that a queued
job sends) follows the same two rules. Its mechanism does not change: a shared module
stays a shared module and an injected interface stays injected; only the place it is
called from moves, to the operation or to the after-commit step. And no outside call is
made while a database transaction is open.

Approved by the maintainer on 2026-12-10.

**D20. The branch is validated as a whole before it is merged.** Per-action tests prove
each migration; they do not prove the system. Before the final merge the project passes
a dedicated validation stage (`execution.md` stage 6): automated user journeys on the
web app, the CLI and MCP; a replay of the same requests against the old and the new
build with every difference traced to a `DIFF-n` row; a performance comparison; a review
of the permission matrix for every action; a period in which the team uses the branch
deployment for its daily work; and a rehearsed rollback. The stage ends with a written
checklist that the maintainer signs.

Approved by the maintainer on 2026-12-10.

**D21. The scope is the actions that more than one frontend reaches.** The test for an
action is: can a user reach it from two or more of the web app, the CLI (v1 API) and
MCP? If yes, it is in scope, for its write and for its read. Those are the actions
whose rules exist in several copies today. In practice this is the work-item, project
and planning areas: issues, comments, relations, links, labels, attachments, workpad,
pull-request links, projects, states, members and invitations, cycles, modules, pages,
assets, intake and schedulers. The catalogue (D15) marks each action as in or out.

An action that only one frontend reaches is out of scope, and so is everything that is
not a user action on one of those three frontends. The layering guard (§7) still
counts every handler file, so out-of-scope code cannot gain new violations.

Decided by the maintainer on 2026-12-10.

### 2.1 Default rules for drift

These let an agent resolve most drift without a human. Approved by the maintainer on
2026-12-10. Two copies that give opposite answers still go to the maintainer case by
case.

| Situation                                                                      | Default                                                                                                                                                                                        |
| ------------------------------------------------------------------------------ | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| One frontend enforces a permission or policy check and another omits it        | The check applies on every frontend (D17).                                                                                                                                                     |
| One frontend grants an explicit exception (creator, workspace admin)           | The exception applies on every frontend (D17). The web copy is the reference for user access rules. The exception admits the action; it does not reach a field that carries authority (below). |
| One frontend applies a rule only when a run id is present                      | Caller context: the rule stays keyed on the run id and moves into the operation unchanged.                                                                                                     |
| Two copies give opposite answers for the same actor and neither is an omission | Decision issue. Do not guess.                                                                                                                                                                  |
| One frontend validates more strictly                                           | The stricter validation applies everywhere, unless the web frontend demonstrably sends the looser input.                                                                                       |
| A frontend accepts extra input fields (`description_markdown`, `created_by`)   | Caller context: keep them on that frontend's adapter only. A field that carries authority (`created_by`) keeps the access rule it has today: a widened exception does not reach it (§5.2).     |
| The same outcome has different status codes                                    | Wire: each frontend keeps its own until a decision says otherwise.                                                                                                                             |
| The same outcome has different error text or keys                              | Wire: each frontend keeps its own.                                                                                                                                                             |
| Two independent validation errors are reported in a different order            | The operation's order wins. Record a `DIFF-n` row only if a contract test pins the old order.                                                                                                  |
| A deactivated user is served on a token path but not on a session path         | Refuse the deactivated user on every path (D17; approved 2026-12-09).                                                                                                                          |
| A ported Django bug is present in one copy only                                | The fixed behaviour wins; note the `PB-` id.                                                                                                                                                   |
| Anything else                                                                  | Decision issue.                                                                                                                                                                                |

## 3. Non-goals

- **No schema change.** Any schema need goes through a Rust migration under
  `.ai_design/schema_ownership/design.md`, outside this work.
- **No change to URLs, wire shapes, or stored values**, except error responses changed
  through a `DIFF-n` row.
- **No single serializer.** Response shapes stay per frontend (D14).
- **No rewrite of the domain transaction kernel.** `domain::run`, `WriteTxn`, the hook
  registry and the after-commit chain stay. Forked per-frontend writers in `domain` are
  merged only when their action migrates.
- **No regrouping of `crates/db` up front.** It is the last stage, after callers have
  converged.
- **No human-versus-agent distinction.** Identifying which operations an AI performed
  and which a person performed, and giving agents their own identity or permissions, is
  future work. Until then an agent acts as the user whose credential it holds.
- **No change to actions that only one frontend reaches** (D21), or to the runner, auth,
  license, loop, prompting and assistant-turn surfaces and the background jobs.
- **No deletion of Django-parity machinery** (`crates/compat`, `edge.rs`,
  `PORTED_BUGS.md`) as part of this work. Removing the inert edge proxy is its own
  decision.
- **No new feature work.** Security gaps found are fixed only where convergence fixes
  them; anything larger is a separate issue.

## 4. Shape of the code

### 4.1 Directory layout at the end

```text
rust-api/crates/
  api/src/
    surface/                    # NEW: one copy of per-frontend plumbing
      web.rs                    #   session -> Actor; OpError -> web response; body negotiation
      v1.rs                     #   API key / machine token -> Actor; run header; OpError -> v1 response
    app_<area>/                 # web handlers: thin (parse -> open -> apply -> render; reads: parse -> get/list -> render)
    v1_<area>/                  # v1 handlers: thin
  services/src/
    operations/
      mod.rs
      actor.rs                  # Actor, Credential, Surface, RunContext
      authz.rs                  # Action, rule table, facts loader, grants
      error.rs                  # OpError and its parts
      deps.rs                   # Deps (pool, orm, hooks, effect policy, settings and handles for storage and cache)
      fields.rs                 # shared scalar parsing kernel (DRF rules and messages)
      issue/                    # one directory per aggregate
        mod.rs
        change.rs               #   IssueChange, Patch<T>
        validate.rs             #   the one object-level validator
        create.rs  update.rs  delete.rs  move_project.rs
        query.rs                #   IssueQuery (filters, ordering, paging), IssueInclude
        get.rs  list.rs         #   read operations
      comment/  relation/  link/  label/  attachment/  workpad/  pull_request/
      project/  member/  state/  invitation/
      cycle/  module/  page/
      asset/  sticky/  intake/  scheduler/
      legacy/                   # today's operations, unchanged, until their callers are gone
    domain/                     # unchanged role; forks merged as actions migrate
    read/                       # loaders by entity: LoadedIssue, LoadedProject, LoadedComment, ...
    app_<area>/                 # web presentation: wire adapters and serializers only
    v1_<area>/                  # v1 presentation: wire adapters and serializers only
  sdk/src/lib.rs                # re-exports operations::{actor, authz, error, issue, ...} for the overlay
```

Moving today's modules under `operations/legacy/` does not move any SDK path:
`pidash_sdk::operations::issues` is a re-export and keeps pointing at the same items.

### 4.2 Core types

These are sketches to fix the shape. Names and fields are settled by the foundation
units and the pilot.

```rust
// operations/actor.rs
pub struct Actor {
    pub user_id: Uuid,
    pub timezone: Option<String>,
    pub credential: Credential,
    pub surface: Surface,
    pub run: Option<RunContext>,
}
pub enum Credential { Session, ApiToken, MachineToken, SessionJwt, System }
pub enum Surface { Web, V1, Mcp, Space, Assistant, Job }
/// The agent run acting through this request. `explicit` is true when the caller named
/// the run (the `X-Pi-Dash-Run-Id` header); false when it was inferred.
pub struct RunContext { pub run_id: Uuid, pub explicit: bool }
```

```rust
// operations/authz.rs
pub enum Action { IssueCreate, IssueUpdate, IssueDelete, IssueMove, CommentCreate, /* ... */ }

pub struct Rule {
    pub level: Level,                    // Workspace | Project | SignedIn
    pub roles: RoleSet,                  // {Admin, Member, Guest}
    pub creator_bypass: bool,
    pub owner_only: bool,                // only the row's own author or owner
    pub workspace_admin_bypass: bool,
    pub archived: ArchivedRule,          // Refuse | Allow
    pub require_active_user: bool,
    pub settings: &'static [Setting],    // project settings the decision reads
    pub role_only_fields: &'static [Field], // fields a bypass does not cover (`created_by`)
    pub custom: Option<CustomCheck>,     // for rules that do not reduce to the fields above
}
pub const fn rule(action: Action) -> Rule { /* the one table */ }

/// Facts about one actor in one project, loaded once per request.
pub struct MemberFacts { /* private */ }

/// Proof that `authorize` passed for this action on this project.
pub struct ProjectGrant { /* private: action, project, facts, basis */ }

/// How the grant was earned. A grant earned through an exception is narrower than one
/// earned by role, and one earned as creator is re-checked on the locked row (§5.2).
pub enum GrantBasis { Role, Creator, WorkspaceAdmin }
impl ProjectGrant { pub fn basis(&self) -> GrantBasis; }

pub async fn authorize_project(
    deps: &Deps, actor: &Actor, action: Action, project: ProjectRef<'_>,
    creator_of: Option<Uuid>,
) -> Result<ProjectGrant, OpError>;
```

```rust
// operations/error.rs
pub enum OpError {
    Unauthenticated,
    Forbidden(ForbidReason),        // NotMember, RoleTooLow, NotIssueRunner, AgentRefused(..), ...
    NotFound(Entity),               // Workspace, Project, Issue, Comment, ...
    ProjectArchived(ArchivedInfo),
    Invalid(Vec<FieldViolation>),   // field id, rule id, and the wire name the caller used
    Rule(RuleViolation),            // StartExceedsTarget, PodWrongProject, WorkTypeLocked, ...
    Conflict(ConflictKind),         // ExternalDuplicate { existing }, GitSynced, ...
    Stale { current_sha: String },  // workpad compare-and-set
    Internal,
}
```

```rust
// operations/issue/change.rs
pub enum Patch<T> {                           // nullable fields use Patch<Option<T>>
    Absent,
    Set(T),
    Invalid(FieldViolation),                  // the adapter could not type the value; `apply` reports it
}

pub struct IssueChange {
    pub name: Patch<String>,
    pub description: Patch<Description>,      // Html | Markdown | Json, tagged by the adapter
    pub state: Patch<StateRef>,
    pub parent: Patch<Option<IssueRef>>,
    pub assignees: Patch<Vec<Uuid>>,
    pub labels: Patch<Vec<Uuid>>,
    pub priority: Patch<Priority>,
    pub start_date: Patch<Option<NaiveDate>>,
    pub target_date: Patch<Option<NaiveDate>>,
    pub assigned_pod: Patch<Option<PodRef>>,
    pub assigned_runner: Patch<Option<Uuid>>,
    pub work_type: Patch<Option<String>>,
    // ... every writable column, once
    pub wire: WireNames,                      // field -> the key the caller sent, for error echo
}
```

```rust
// operations/issue/update.rs
/// Proof that the actor may update this issue, with the state loaded to do it.
pub struct UpdateGrant { /* private: Actor, ProjectGrant, LoadedIssue, LoadedProject */ }
impl UpdateGrant {
    pub fn issue(&self) -> &LoadedIssue;      // the snapshot `open` loaded, for rendering only
}

pub async fn open(deps: &Deps, actor: &Actor, target: IssueRef<'_>)
    -> Result<UpdateGrant, OpError>;

pub struct UpdateOptions {
    pub activity: ActivityMode,               // Standard(ActivityPayload) | Suppressed
    pub notify: bool,
    pub pod_once: bool,
    pub dispatch_immediately: bool,
}

/// What the activity jobs store for this request, in the calling frontend's own
/// encoding. The operation passes it through and never reads it.
pub struct ActivityPayload {
    pub requested: String,                    // the request as the frontend records it
    pub raw_body: serde_json::Value,
    pub current_instance: String,             // the pre-image, rendered from `grant.issue()`
}

pub struct IssueUpdated { pub before: LoadedIssue, pub after: LoadedIssue }

/// The actor is the one the grant was issued to; there is no second actor argument.
pub async fn apply(deps: &Deps, grant: UpdateGrant,
                   change: IssueChange, options: UpdateOptions)
    -> Result<IssueUpdated, OpError>;
```

```rust
// read/issue.rs
pub struct LoadedIssue {
    pub model: issues::Model,
    pub refs: IssueRefs,                      // project identifier, workspace slug, state name and group
    pub annotations: Option<IssueAnnotations>, // counts, label/assignee/module ids, is_subscribed
}
pub enum IssueScope { Live, IssueObjects }    // Django's two managers, made explicit
```

### 4.3 What each layer may import

| From \ To              | `axum` / `http` | `sea_orm`, `sqlx`, `pidash_db::pool` | `services::domain` | `services::operations` | `services::read` | `services::app_*` / `v1_*` |
| ---------------------- | --------------- | ------------------------------------ | ------------------ | ---------------------- | ---------------- | -------------------------- |
| Handler (`crates/api`) | yes             | no                                   | no                 | yes                    | types only       | own frontend only          |
| Operation              | no              | no (through `read` and `domain`)     | yes                | yes                    | yes              | no                         |
| Domain                 | no              | yes                                  | yes                | no                     | yes              | no                         |
| Read                   | no              | yes                                  | no                 | no                     | yes              | no                         |
| Frontend presentation  | no              | no                                   | no                 | types only             | types only       | own frontend only          |

Today almost every "no" in the first row is violated; the ratchet (§7) records the
current count per file and only lets it fall.

## 5. Worked example: update an issue

### 5.1 Today

| Step                       | Web (`app_issues/handlers_core.rs`)       | v1 (`v1_work_items/handlers_core.rs`)                  | MCP (`private:mcp/tools_issues_write.rs`)   |
| -------------------------- | ----------------------------------------- | ------------------------------------------------------ | ------------------------------------------- |
| Authenticate               | `core_session` (291)                      | `preamble` (535)                                       | `authenticate_mcp_request`                  |
| Permission                 | `core_gate` + `GATE_PATCH`                | `require_gate` (652)                                   | `ensure_can_write_project`                  |
| Archived check             | inside `core_gate`                        | `project_archived::archived_by_id` (1774)              | scope SQL                                   |
| Load issue                 | `fetch_annotated_issue`                   | `fetch_issue_for_write`, then re-read in the operation | `resolve_issue`, then the operation's loads |
| Agent run context          | none                                      | `resolve_moved_by_run`                                 | none                                        |
| Parse fields               | `validate_issue_body`                     | `parse_issue_write` (in the operation)                 | arguments → v1 JSON → `parse_issue_write`   |
| Object rules               | `run_validate`                            | `run_write_validate` (in the operation)                | same, through the operation                 |
| Work-type lock             | none                                      | handler (1842–1861)                                    | none                                        |
| Run-policy gate            | `gate_web_state_change`                   | `gate_v1_state_change`                                 | none                                        |
| Own-issue-run refusal      | none                                      | `gate_agent_state_change`                              | none                                        |
| Write                      | `domain::issues::partial_update` directly | `operations::issues::update`                           | `operations::issues::update`                |
| Runner re-point, pod drain | handler                                   | operation + handler drain                              | operation; drain ignored                    |
| Response                   | 204, empty                                | 200, rendered issue (by the operation)                 | parse the operation's body, prune, add keys |

### 5.2 After

The web handler, in full:

```rust
pub async fn partial_update_issue(State(state): State<AppState>, path: IssuePath,
                                  session: WebSession, req: Request) -> WebResult {
    let actor = session.actor();                                  // surface::web
    let deps  = state.operation_deps();
    let grant = issue::update::open(&deps, &actor, path.issue_ref()).await?;   // 401/403/404/409
    let body  = web::negotiate(req).await?;                       // 400/415: transport only
    let change  = app_issues::wire::issue_change(&body);          // field names -> IssueChange
    let options = UpdateOptions::web(&body, grant.issue());       // activity payload, web encoding
    issue::update::apply(&deps, grant, change, options).await?;
    Ok(web::no_content())
}
```

The v1 handler is the same calls with `surface::v1`, `v1_work_items::wire`, and a
final `v1_work_items::render::issue(&updated.after, tz)`. The MCP tool is the same
calls with its own argument adapter and renderer; it no longer builds or parses JSON.

The activity jobs store the request and the pre-image as each frontend encodes them
today. A form body and a JSON body can give the same typed label list and still be
recorded differently: a form body's list fields are stored as their last value. The
typed change cannot reproduce that, so each frontend builds the `ActivityPayload`
itself and the operation passes it through. Stored activity values do not change (§3).

Inside `open`: resolve the project, load `MemberFacts`, apply `rule(Action::IssueUpdate)`,
check the archived rule, load the `LoadedIssue` in the right scope.

Inside `apply`, in one fixed order:

1. Open the transaction and read the issue row again under a row lock. The lookup uses
   the grant's workspace, project and visibility scope as well as the issue id. A row
   that has been deleted, or moved to another project, since `open` is `NotFound`: a
   grant for one project cannot write an issue that now sits in another. Every later
   step reads this row, not the grant's snapshot. The lock is `FOR NO KEY UPDATE`, the
   one the update itself takes, so other requests can still add comments and other
   child rows to the issue. The two access checks described below then run against
   this row, before any other rule.
2. Run rules, from the grant's actor:
   - the work-type lock, only when the run is explicit (`RunContext.explicit`);
   - the run-policy gate on a state change, skipped when the run is explicit;
   - the own-issue-run refusal, for an explicit or an inferred run.
3. Field-level rules on `IssueChange` (the shared kernel), including every
   `Patch::Invalid` the adapter carried.
4. Object-level rules (dates, pod, runner, executor, work type, HTML, assignees, labels,
   state, parent, estimate).
5. The duplicate guard for a changed external id.
6. Build the field set from the locked row, overlay the change, and write the assignee
   and label rows and the issue row through the transactional issue writer (below).
7. Still in the transaction: re-point or clear the dedicated runner, with
   `apply_execution_target_in`, the existing form of that step for a caller that
   already holds a transaction. It can change the issue's runner and pod and the queued
   run. Then commit.
8. After the commit, through `Deps`: the activity and transition effects, then the pod
   drain.
9. Return `IssueUpdated`: the locked row as `before`, the row as written by steps 6 and
   7 as `after`. A v1 response built from `after` must agree with a GET that follows
   it.

The runner step is inside the transaction because it writes the issue row. Run after
the commit, as it is today, it would write with the lock already released: of two
requests assigning different runners, the older one's follow-up could land last and
overwrite the newer assignment. Only the pod drain, which calls outside the database,
stays after the commit.

**An exception admits the action, not every field.** The grant records how it was
earned: by project role, as the issue's creator, or as a workspace admin
(`GrantBasis`). Two checks follow from that, both on the locked row.

- _A creator's grant is checked again._ `open` decided "this actor created the issue"
  from a row read before the lock. If the locked row names a different creator, the
  request is refused as forbidden.
- _A field that carries authority needs the role._ `created_by` is the one such field
  on this action. The web handler ignores it. v1 accepts it, and today requires a
  project admin or member, with no creator exception. D17 brings the creator and
  workspace-admin exceptions to v1; without this check they would bring `created_by`
  with them, and a guest who created an issue could hand it to another user. The
  creator decides who may update and delete the issue and which runs may work on it
  (`domain/issue_assignment.rs`). So a change to `created_by` is accepted only on a
  grant earned by role, which is today's rule. Nobody gains or loses the ability.

The fields are listed per action in the rule table (`role_only_fields`), so the check
is not written by hand in each operation. Each family's coverage issue lists the
fields of its action that decide access or run eligibility, and the build issue adds
them to the table.

**A transition effect that has been overtaken is dropped.** The transition hook runs
after the commit, with the old and new state the request captured, and the row lock
is released by then. Take two updates one after the other: A moves the issue from In
Progress to Backlog, B moves it back. If A's hook runs after B's, it switches the
issue's scheduler off, and the issue sits in In Progress with nothing scheduled. This
happens on `main` today (`orchestration/entries.rs`, `fire_state_transition`); the row
lock in step 1 does not prevent it.

The fix is in the transition handler, not in the operation. Under a lock that orders
transition effects for one issue, the handler reads the issue's current state. If it
is not the state the request moved to, a later change has overtaken this one: the
handler writes nothing and creates no run. The request that committed the current
state has its own hook. Today's handler takes the issue's scheduler row lock, which
serves when that row exists; the unit covers the case where it does not. The test
holds A's hook, lets B finish, releases A, and checks both the issue's state and its
scheduler. A second test covers three moves that end where the first one went, so two
hooks carry the same destination: at most one run is created. This is UOP-29.

**One connection from lock to commit.** Steps 1 to 7 run every statement on the
transaction's own connection: the validation probes, and the assignee and label writes
too. Nothing in those steps takes a second connection from the pool. If it did, a burst
of updates to one issue could hang: each waiting request holds a connection while it
waits for the row lock, and once they fill the pool, the request holding the lock can
never get the second connection it needs to finish.

This changes one behaviour. Today the assignee and label rows are written on a separate
connection before the issue row, so they stay written when the issue save then fails.
After the change they are rolled back with it. That is a `DIFF-n` row (§5.3), and a
test that pins the old outcome changes under that row. The maintainer approves the row
before the pilot's operation is built (UOP-24 is blocked on it).

**A writer of its own, for now.** `domain::issues::partial_update` is not changed in
place. It also serves the intake updates on web, v1 and the public space, which pass
real assignee and label values, and changing it would change those endpoints before
their own coverage exists. The typed operation gets a transactional entry beside it
that takes the caller's transaction for every write. The existing function keeps its
behaviour until each of its callers migrates or is declared out of scope, and UOP-92
then merges the two.

The run rules come before the field rules because that is v1's order, and contract tests
pin it: an explicit run that changes the work type of an issue being worked on is
refused with the lock's 403 even when the new value would fail validation, and a
request with no run header may change the work type while a run is active
(`contract-tests/v1_work_items/test_work_type.py`). How each gate treats a value it
cannot read is taken from today's code and pinned by the coverage unit. The web handler
validates first today, so its order changes (§5.3).

The activity pre-image is rendered from the grant's snapshot, before `apply`, as it is
today. In a race it can be one write behind the locked row. The stored row cannot.

### 5.3 What changes for callers of this action

| Change                                                                                                                                  | Class (D10)      | Needs a decision                          |
| --------------------------------------------------------------------------------------------------------------------------------------- | ---------------- | ----------------------------------------- |
| MCP starts enforcing the run-policy gate on a state change                                                                              | Drift            | no: D17                                   |
| Web and MCP start enforcing the work-type lock and the own-issue-run refusal                                                            | Caller context   | no: they only apply when a run is present |
| Creator and workspace-admin bypass: web only today                                                                                      | Drift            | no: D17, applies on every frontend        |
| External-id duplicate guard: v1 and MCP only today                                                                                      | Drift            | default rule (stricter wins)              |
| Git-sync lock on name and description: web only today                                                                                   | Drift            | default rule (stricter wins)              |
| Pod reassign refused on any change (v1) or only when a pod is already set (web)                                                         | Drift            | **yes**                                   |
| Deactivated users served on API-token paths                                                                                             | Drift (security) | no: refused everywhere (approved)         |
| `PUT .../issues/<pk>/` has no role gate                                                                                                 | Drift (security) | default rule; confirm                     |
| Order of two independent validation errors                                                                                              | Drift            | default rule                              |
| Web: the run-policy gate now runs before field validation, so a request that fails both answers 403, not 400                            | Drift            | default rule (the operation's order)      |
| Web: a missing issue sent with an unreadable body answers 404, not 415 or 400 (D3)                                                      | Drift            | default rule (the operation's order)      |
| Two concurrent updates to different fields of one issue both take effect (D3)                                                           | Fix              | no                                        |
| Assignee and label changes are rolled back when the issue save fails; today they stay written (§5.2)                                    | Fix              | confirm                                   |
| An issue moved to another project between `open` and `apply` is not written; the request answers not found                              | Fix              | no                                        |
| Changing `created_by` (v1) still needs a project admin or member role; the creator and workspace-admin exceptions do not cover it       | Caller context   | no: today's access is kept                |
| A grant earned as the issue's creator is refused when the locked row names another creator                                              | Fix              | no                                        |
| A transition effect overtaken by a later state change is dropped; today it can leave an issue in a running stage with its scheduler off | Fix              | no                                        |
| Field names, 204 vs 200, error text                                                                                                     | Wire             | no                                        |

### 5.4 A read: list issues

The web handler:

```rust
pub async fn list_issues(State(state): State<AppState>, path: ProjectPath,
                         session: WebSession, params: RawQuery) -> WebResult {
    let actor = session.actor();                                  // surface::web
    let deps  = state.operation_deps();
    let query = app_issues::wire::issue_query(&params)?;          // query params -> IssueQuery
    let page  = issue::list(&deps, &actor, IssueListScope::Project(path.project_ref()),
                            query, IssueInclude::web_list()).await?;   // 401/403/404
    Ok(app_issues::render::issue_page(&page, actor.timezone.as_deref()))
}
```

```rust
pub enum IssueListScope<'a> {
    Project(ProjectRef<'a>),
    Workspace(WorkspaceRef<'a>),              // every project the actor may read
}
```

Inside `issue::list`, for a project: resolve the project, load `MemberFacts`, apply
`rule(Action::IssueList)` to get the scope (for example, a guest sees only the issues
they created), compile the filters and ordering from `IssueQuery`, and call the
`read::issue` list loader with the scope.

For a workspace, the operation does the same across every project the actor may read,
in one query: the per-project scope, the ordering and the limit are all applied by the
loader. A frontend never loops over projects, because it would then own authorization,
ordering and paging across them. The MCP list tool needs this today: its project
argument is optional, and without one it returns the caller's visible issues across
the workspace, ordered and limited as one list.

The v1 handler and the MCP tool call the same function with their own query adapter,
their own `IssueInclude` and their own renderer.

## 6. Overlay contract

- The overlay keeps depending only on `pidash-sdk`. Each typed operation is re-exported
  as it lands, under `pidash_sdk::operations::<aggregate>`, alongside `actor`, `authz`
  and `error`.
- The legacy paths (`pidash_sdk::operations::{issues, comments, relations, workpad,
pull_requests}`) keep their exact signatures until the overlay has moved off them. They
  are then removed in one OSS PR that updates `lib.rs`, `tests/surface.rs` and
  `SURFACE.txt` together.
- Each overlay migration is a paired issue: the OSS unit lands first, the overlay unit
  bumps `OSS_PIN`, repoints the MCP tool, and re-freezes the overlay's guard allowlists.
- New input and option structs exported through the SDK are `#[non_exhaustive]` with a
  constructor, so adding a field stops being a compile break in the overlay.
- The MCP tools' own SQL in `private:mcp/resolve.rs` (project and issue resolution,
  membership guards) is replaced by `read` loaders and `authz`, exported through the
  SDK. The overlay's design rule already says a missing capability is an OSS issue.
- `v1_schedulers::service` moves from the api crate to `services/src/operations/scheduler/`;
  the SDK alias `operations::schedulers` keeps its path.

## 7. Enforcement

A new `rust-api/scripts/layering_guard.py` with a committed allowlist and a
`rust-api-layering-guard.yml` workflow, in the style of the existing guards (pure
standard-library Python, `--check` and `--seed`, a step-summary count).

| Rule                                                                                           | Scope                                                                                                                            | Mode                          |
| ---------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------- | ----------------------------- |
| No `Entity::`, `ActiveModel`, `sea_orm_connection(`, `TxConn::new(`, `.begin()`, `sqlx::query` | production code in the handler modules of `crates/api/src`: every module except `surface/`, `middleware/`, `startup/` and `ops/` | per-file count; may only fall |
| No direct `pidash_services::domain::` call                                                     | same                                                                                                                             | per-file count; may only fall |
| No direct call to a `pidash_services::read::` loader (its types may be named)                  | same                                                                                                                             | per-file count; may only fall |
| No `pidash_storage::`, `pidash_db::redis::` or task-enqueue call (D19)                         | same; `surface/` and middleware are exempt for throttling and sessions                                                           | per-file count; may only fall |
| No `axum`, `http::`, `StatusCode`, `HeaderMap`                                                 | `crates/services/src/operations/` except `legacy/`                                                                               | zero, from UOP-10 on          |
| No `crate::app_*` or `crate::v1_*` import                                                      | `crates/services/src/operations/` except `legacy/`                                                                               | zero, from UOP-10 on          |
| No new `struct Denial`, `fn pool_of`, `fn actor`, `fn preamble`, role-constant definition      | `crates/api/src`                                                                                                                 | total count; may only fall    |
| A handler file not on the allowlist has zero of the above                                      | same                                                                                                                             | hard                          |

The two rules on `operations/` cannot be met before the existing modules move: today
`operations/issues.rs` alone imports from `crate::app_issues` and `crate::v1_work_items`.
UOP-04 therefore ships the handler-side rules only, on both branches. The PR that moves
the existing modules under `legacy/` (UOP-10) switches the two `operations/` rules on.

The allowlist is the second progress measure next to the catalogue. `write_guard.py` and
`raw_sql_guard.py` keep applying unchanged: a covered-table write moved out of a handler
must land in `services/src/domain/`, and moved raw SQL must be converted or annotated in
the same PR.

## 8. Risks

| Risk                                                                               | Mitigation                                                                                                                                                                                                            |
| ---------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| A migration silently changes behaviour no test pins (971 ported bugs are unpinned) | D12: coverage first. The coverage unit for an action lists the `PB-` rows in its handler and pins or waives each.                                                                                                     |
| The contract matrix does not run on PRs, and `main` is often red                   | UOP-01 and UOP-02: a one-command local runner and a green baseline on the project branch. UOP-06: an on-demand PR job for the affected suites.                                                                        |
| `main` changes code the branch has already moved, and the change is lost           | UOP-80: `main` is merged into the branch at least daily, never rebased. UOP-81: each such change is ported into the operation under its own issue (`execution.md` §3.1).                                              |
| `main` gains endpoints in the old shape while the project runs                     | The layering guard also runs on `main` (UOP-04), so new handlers there stay thin. The catalogue check on every catch-up merge turns each new route into an inventory and a migration issue.                           |
| The final merge is one large change to `main`                                      | Stage 6 validates the branch as a whole (D20). Stage 7: a last catch-up, the contract matrix and the journeys green on the merge result, and a rehearsed rollback.                                                    |
| The branch gets no production traffic before the final merge                       | The branch is deployed to the test host continuously (UOP-09), exercised after every wave, and used by the team for its daily work during validation (UOP-87).                                                        |
| An agent edits a test or fixture to make it pass                                   | D12 as a CI rule: a migration PR that touches `contract-tests/` or `fixtures/` without a `DIFF-n` reference fails.                                                                                                    |
| Two agents edit the same 9,000-line handler file                                   | Lanes: one open migration issue per handler file (`execution.md` §5).                                                                                                                                                 |
| Merging the two validators changes error order or query count that a suite pins    | The kernel keeps lazy, ordered probes; the pilot measures how strictly suites pin them before the rest starts.                                                                                                        |
| The permission merge widens or narrows access by accident                          | Rules are transcribed per action from the existing tables, with a generated before-and-after matrix reviewed in the PR; bypass differences are decision issues, never defaults.                                       |
| Overlay breaks on an OSS change                                                    | Legacy signatures are frozen until the overlay moves. The overlay compile check runs on every project PR against the private `new_bk_dev`, and against the merge result before the final merge (`execution.md` §3.1). |
| A shared read path makes list endpoints slower or adds queries                     | `IssueInclude` lets each frontend load only what it renders. UOP-89 pilots list and get on issues and compares query count and timing with today before other reads start.                                            |
| The recipe is wrong in ways the pilot does not expose                              | Waves: five issues, review, fix the recipe, then widen.                                                                                                                                                               |
| The work stalls half-way, leaving two patterns                                     | The branch works after every PR, so it can be merged to `main` in a partial state; the ratchet prevents backsliding; the catalogue shows exactly what remains.                                                        |
| Handler shrinkage breaks 19,800 Python-citation comments and module docs           | Comments move with the code they describe; a citation on deleted parity behaviour is deleted with it.                                                                                                                 |
| Feature work continues in the old shape                                            | The ratchet blocks new violations on the branch and on `main` (UOP-04 lands on both); `rust-api/README.md` points new endpoints at the recipe.                                                                        |
| `lint-staged` reformats goldens in an unrelated commit                             | Migration PRs do not stage fixtures; the rule above catches it.                                                                                                                                                       |

## 9. Units

See [`execution.md`](execution.md) for the stages, the unit table, the issue templates
and the agent rules.

## 10. Done

- Every action in scope (D21), read or write, is `migrated`: each frontend's handler
  calls the same typed operation.
- `operations/legacy/` is empty and removed; the SDK exports only typed operations.
- No handler of an in-scope action has a layering violation. What remains on the
  allowlist belongs to out-of-scope handlers only.
- One `Actor`, one `OpError`, one `authz` table. No `GATES` slice, `require_gate`, or
  per-file `Denial` remains in migrated areas.
- `services/src/domain` has no function named after a frontend.
- Every behaviour change made along the way has a `DIFF-n` row.
- The contract matrix is green on `new_bk_dev`, and the affected suites ran on every
  migration PR.
- `new_bk_dev` contains the current `main`, and no porting issue (UOP-81) is open.
- The contract matrix and the browser, CLI and MCP journeys are green on the result of
  merging `new_bk_dev` into `main` (`execution.md` stage 7).
- The validation stage has passed and the maintainer has signed its exit checklist
  (D20, `execution.md` stage 6).
- `new_bk_dev` is merged to `main`, and the private branch of the same name is merged to
  the private `main` with `OSS_PIN` on the merge commit.

## 11. Decisions needed from the maintainer

1. **D16 and the amended D10:** approved 2026-12-09. Django is deprecated; the design is
   about the Rust backend only.
2. **Default drift rules (§2.1):** approved 2026-12-10.
3. **Creator and workspace-admin bypass on issue update:** settled by D17. It is a rule
   about the person, so it applies on every frontend.
4. **Run-policy gate on MCP state changes:** settled by D17. It applies to every user
   on every frontend; a request that carries its own run id stays exempt, as today.
5. **Deactivated users on API-token and MCP-token paths:** refused. Approved 2026-12-09.
6. **Waive the README rule** that foundation crates are read-only for agents, for issues
   in this project: approved 2026-12-10. The waiver is written into `rust-api/README.md`
   by PR #3703.
7. **Scope:** decided 2026-12-10 (D21). The scope is the actions that two or more of the
   web app, the CLI and MCP reach, writes and reads.
8. **Agent runner environment:** confirmed 2026-12-10. The dev machines assigned to this
   project will provide what the contract suites need: Postgres with the right to create
   and drop scratch databases, Redis with a database index per parallel run, a Rust
   toolchain matching CI, Python 3.12 for the suites themselves, and the storage
   settings the asset suites expect (`contract-tests/README.md`). UOP-01 is run on one
   machine first to find anything missing.
9. **Branch model (D18):** decided 2026-12-10. All work lands on `new_bk_dev` and reaches
   `main` in one merge.
10. **Ratchet on `main` during the project:** approved 2026-12-10. UOP-04 (the guard and
    its allowlist) lands on `main` as well as on the branch, as an exception to D18.
    **To confirm:** a second CI-only exception, the scheduled workflow on `main` that
    starts the nightly contract matrix for `new_bk_dev` (D18). Without it the nightly
    run cannot start.
11. **How the final merge is made:** a merge commit, decided 2026-12-10. The repository
    allows merge commits.
12. **Reads go through operations (D14):** decided 2026-12-10. No handler calls the
    loaders directly.
13. **Outside systems (D19):** approved 2026-12-10.
14. **Validation stage (D20):** approved 2026-12-10. Still to set: how long the team uses
    the branch deployment (two weeks proposed), the bug bar that ends it (no open
    severity 1 or 2 proposed), and the performance tolerance for UOP-85.
15. **How the merged build reaches production:** whether it can go to a share of traffic
    first, or with the previous build kept ready to switch back to. Not designed here;
    it depends on the deployment setup.
16. **Where the transition-ordering fix lands (§5.2, UOP-29):** production has the fault
    today. Default: fixed on `new_bk_dev` with the pilot. **To confirm:** or fix it on
    `main` now as an ordinary bug, and let the branch receive it by catch-up.

## 12. Future extension: telling AI operations from human ones

**Out of scope. Nothing in this section is built, filed as an issue, or decided by this
design.** It is recorded only so the migration does not close the door on it.

Today an agent acts as the user whose credential it holds, and the backend cannot tell
the two apart (D17). If Pi Dash later designs a reliable signal, for example a
credential issued to agents as agents or a signed delegation, the unified layers let it
be added in three places, each once:

| Place               | Future change                                                                   |
| ------------------- | ------------------------------------------------------------------------------- |
| `Actor`             | One new field: who is driving the request (human, agent, or unknown).           |
| Each frontend       | Its authentication step fills that field from the new signal.                   |
| `operations::authz` | Rules per action may read the field; one row applies on web, CLI and MCP alike. |

Activity and audit records are written in one place by then, so "done by an agent on
behalf of user X" is also a single change.

The unification does not supply the signal. An agent driving a browser on a person's
session looks exactly like that person; that is a product and security design of its
own.

The one thing this design does to keep the extension cheap: **every operation takes the
whole `&Actor`, never a bare user id** (`execution.md` §8, rule 13). `open` receives it
and the grant carries it into `apply` (D3). A new field on `Actor` then reaches every
operation without a signature change.

# Migration recipe

This is the working procedure for moving an in-scope action onto one typed
operation that the web API, the v1 API and MCP all call. It applies to reads as
well as writes. Read this file before changing code for a migration issue, and
keep the catalogue and the drift ledger up to date as you go.

The companion files live beside this one:

- `catalogue.json` / `catalogue.md` — the action backlog and progress measure.
- `drift.md` — one row for every difference found between frontend copies.
- `rust-api/scripts/layering_guard.py` — the ratchet that keeps handlers thin.

## 1. What is in scope

An action is in scope when **two or more of the three frontends reach it**:

- the web API,
- the v1 API,
- MCP.

For each in-scope action, both its writes and its reads are in scope, on every
frontend that exposes them. The v1 API counts as a whole: a v1 endpoint for the
action is in scope even when neither the CLI nor an MCP tool calls it today,
because any API-key client can. An action reached by one frontend only is out of
scope, as is anything that is not a user action on one of these three
frontends. The catalogue marks every action `in_scope: true` or
`in_scope: false`.

Do not widen or narrow this test in a migration PR. If an action's scope looks
wrong in the catalogue, record it in the PR and leave the action as it is.

## 2. Layers and what may be imported

The target shape has five layers:

1. **Frontend handlers** (`crates/api/src/app_*`, `crates/api/src/v1_*`):
   authenticate, parse the request into the operation's typed input, call the
   operation, and render the result in that frontend's wire shape.
2. **Operations** (`crates/services/src/operations/`): authorization,
   validation, object rules, transactions, and the typed change/query types.
3. **Domain** (`crates/services/src/domain/`): writes to covered tables and
   transactional writers.
4. **Read loaders** (`crates/services/src/read/`): loading and annotating
   entities; read operations authorize and call them.
5. **Frontend presentation** (`crates/services/src/app_*`,
   `crates/services/src/v1_*`): wire adapters and serializers only.

Allowed imports:

| From | `axum` / `http` | `sea_orm`, `sqlx`, `pidash_db::pool` | `services::domain` | `services::operations` | `services::read` | `services::app_*` / `v1_*` |
| --- | --- | --- | --- | --- | --- | --- |
| Handler (`crates/api`) | yes | no | no | yes | types only | own frontend only |
| Operation | no | no (through `read` and `domain`) | yes | yes | yes | no |
| Domain | no | yes | yes | no | yes | no |
| Read | no | yes | no | no | yes | no |
| Frontend presentation | no | no | no | types only | types only | own frontend only |

Rules that follow from the table:

- A handler calls operations only. It never calls a read loader and never calls
  domain, for a read or a write. It has no query, no role check and no business
  rule.
- An operation has no HTTP types, no status codes and no wire field names. It
  does not know which frontend called it.
- Writes to covered tables go in `crates/services/src/domain/`. Do not add raw
  SQL.
- Serializers stay per frontend. The same entity may have a different wire
  shape on web, v1 and MCP; those differences belong in the frontend's adapter
  and renderer, not in the operation.
- A handler may keep a transport concern (body negotiation, response framing)
  and an adapter that maps wire names to the typed input. The adapter owns the
  caller's encoding when it must be preserved (for example the web activity
  payload).
- `write_guard.py` and `raw_sql_guard.py` continue to apply alongside the
  layering ratchet. A moved handler file's count may only fall; a new handler
  file starts at zero.

## 3. Typed input, actor, grant and errors

### Actor

Every request resolves to one `Actor`:

```rust
pub struct Actor {
    pub user_id: Uuid,
    pub timezone: Option<String>,
    pub credential: Credential, // Session, ApiToken, MachineToken, SessionJwt, System
    pub surface: Surface,       // Web, V1, Mcp, Space, Assistant, Job (audit only)
    pub run: Option<RunContext>,
}
```

Pass the whole `Actor` into every operation and into authorization. Never
narrow it to a user id at the operation boundary. `surface` is for audit fields
and logs only: authorization takes no surface argument, so a rule cannot depend
on the frontend.

A run id (`X-Pi-Dash-Run-Id`) is request context, not identity. Rules that
depend on a run today (the work-type lock, the own-issue-run refusal, skipping
the run-policy gate for a run's own state move) stay keyed on it. Do not add a
run id to frontends that do not send one.

There is no human-versus-agent distinction. Both people and agents act as the
user whose credential the request carries. A rule may depend on the user (active
or not), workspace and project roles, the actor's relation to the object
(creator, assignee) and project settings — nothing else.

### Authorization rule and grant

Authorization is one table, one function:

```rust
pub enum Action { /* one variant per in-scope action */ }

pub struct Rule {
    pub level: Level, // Workspace | Project | SignedIn
    pub roles: RoleSet,
    pub creator_bypass: bool,
    pub owner_only: bool, // only the row's own author or owner
    pub workspace_admin_bypass: bool,
    pub archived: ArchivedRule, // Refuse | Allow
    pub require_active_user: bool,
    pub settings: &'static [Setting],
    pub role_only_fields: &'static [Field],
    pub custom: Option<CustomCheck>,
}

pub async fn authorize_project(
    deps: &Deps,
    actor: &Actor,
    action: Action,
    project: ProjectRef<'_>,
    creator_of: Option<Uuid>,
) -> Result<ProjectGrant, OpError>;
```

`authorize_project` loads `MemberFacts` once, decides against `rule(action)`,
checks the archived rule, and returns a `ProjectGrant`. A handler never decides
a role. An operation calls authorization once per action and passes the grant
on.

A grant records its actor and how it was earned (`GrantBasis`: `Role`,
`Creator`, `WorkspaceAdmin`). For a write, `open` authorizes and loads a
snapshot; `apply` takes the grant and **no second actor**. `apply` locks the
row again in its own transaction, using the grant's workspace, project and
visibility scope, and builds the write from the locked row rather than from
the snapshot. If the locked row was deleted or moved to another project, the
result is not found.

An exception admits the action, not every field:

- A creator's grant is checked again on the locked row; if the locked row names
  another creator, refuse.
- A field that carries authority needs a grant earned by role. The fields are
  listed per action in `role_only_fields`; the check is in the operation, not
  hand-written in each handler. For issue update, changing `created_by` keeps
  today's rule: a project admin or member role is required, and the creator or
  workspace-admin exception does not reach it.

### Errors and input changes

Use the shared `OpError` variants (`Unauthenticated`, `Forbidden`, `NotFound`,
`ProjectArchived`, `Invalid`, `Rule`, `Conflict`, `Stale`, `Internal`) and let
each frontend's surface layer render its own status and body. Do not leak HTTP
notions into operations.

Write inputs use a typed change with a patch per field:

```rust
pub enum Patch<T> {
    Absent,
    Set(T),
    Invalid(FieldViolation), // adapter could not parse it; apply reports it
}
```

Keep the wire names the caller used in the change (or a `WireNames` field) so
field errors can echo the caller's keys. The adapter owns scalar parsing and
DRF-compatible error shapes; the shared field kernel and object validator own
the rules. Keep checks in their fixed order (run rules before field rules, then
object rules, then duplicate guards) unless a DIFF row records a deliberate
change.

### Read operations

Reads go through operations too. A read handler parses the typed query and
calls the operation; the operation authorizes, applies the read scope (for
example, a guest sees only issues they created), compiles filters, ordering and
paging, calls the read loader, and returns loaded entities and paging data —
never a rendered body. A read operation takes a typed `include` option so each
frontend loads only the joins and annotations it renders. A workspace-wide read
does its per-project scope, ordering and limit in one loader query; a frontend
never loops over projects.

## 4. Outside systems: who may call what

Object storage, the cache, rate limiting and the job queue each have one
implementation. The settings and connection handles live on `Deps` and are
passed in. The job queue and transition hook are injected interfaces on `Deps`.

| Outside system | Operation | Domain, after commit | Data access | Handler |
| --- | --- | --- | --- | --- |
| Object storage | yes: upload URLs, existence checks | yes: delete a file with its row | no | no |
| Job queue | only when no write is involved | yes | no | no |
| Cache, read | yes | no | read-through only | no |
| Cache, invalidate | no | yes | no | no |
| Rate limiting | per-action limits | no | no | per-request throttling, in middleware or `surface/` only |
| Session store | no | no | no | authentication only, in middleware or `surface/` |

An effect that must follow a successful write (queue a job, delete a file,
clear a cache entry) runs in the domain's after-commit step, so a rolled-back
write leaves nothing behind. No outside call is made while a database
transaction is open; only the after-commit step and the operation (when no write
is involved) call outside systems. A cached read is keyed by the caller's read
scope so one user is never served another user's view.

Any other outside service an in-scope action calls (for example the GitHub API
or a mail sent by a queued job) follows the same rules: its mechanism does not
change, only the place it is called from moves to the operation or the
after-commit step.

## 5. Default rules for drift

When two frontend copies differ for the same action, first classify the
difference as one of:

- **Wire** — field names, body shape, datetime format, status code or error
  text for the same outcome. Each frontend keeps its own; no decision.
- **Caller context** — something true of the caller, not the frontend (an agent
  run, a form body, a `pin` request). Put it on `Actor` or the typed input; no
  decision.
- **Intended policy** — a deliberate non-access product difference. A named
  option on the operation with a comment explaining why, and a maintainer
  decision recorded in the ledger.
- **Drift** — an accidental difference where one copy has a rule or bug the
  other lacks. Converge using the default rules below; record a `DIFF-n` row when
  behaviour changes.

| Situation | Default |
| --- | --- |
| One frontend enforces a permission or policy check and another omits it | The check applies on every frontend. |
| One frontend grants an explicit exception (creator, workspace admin) | The exception applies on every frontend; the web copy is the reference for user access rules. An exception admits the action, not a role-only field. |
| One frontend applies a rule only when a run id is present | Caller context: keep it keyed on the run id and move it into the operation unchanged. |
| Two copies give opposite answers for the same actor and neither is an omission | File a decision issue. Do not guess. |
| One frontend validates more strictly | The stricter validation applies everywhere, unless the web frontend demonstrably sends the looser input. |
| A frontend accepts extra input fields (`description_markdown`, `created_by`) | Caller context: keep them on that frontend's adapter only. An authority-carrying field (`created_by`) keeps today's access rule; a widened exception does not reach it. |
| The same outcome has different status codes | Wire: each frontend keeps its own until a decision says otherwise. |
| The same outcome has different error text or keys | Wire: each frontend keeps its own. |
| Two independent validation errors are reported in a different order | The operation's order wins. Add a `DIFF-n` row only if a contract test pins the old order. |
| A deactivated user is served on a token path but not on a session path | Refuse the deactivated user on every path. |
| A ported Django bug is present in one copy only | The fixed behaviour wins; note the `PB-` id. |
| Anything else | File a decision issue. |

Do not make product decisions in a migration issue. Apply the default rule; if
none fits, file a decision issue, leave that action as it is, and continue with
the rest of the issue.

## 6. Migrating one action

Work in the order below. Tests and production code never share a PR unless the
PR adds a `DIFF-n` row under an approved rule.

1. **Read the catalogue record.** Find the action in `catalogue.json` (use
   `action_catalogue.py --family <family>` for its handlers and line ranges).
   Confirm it is in scope and list every endpoint on web, v1 and MCP. Note the
   handler files; if one belongs to another open issue, stop and report it.
2. **Pin today's behaviour with coverage tests.** Add contract cases on every
   frontend that exposes the action in a separate PR that changes no production
   code. List the `PB-` rows citing those handlers and pin or explicitly waive
   each in `drift.md`. Pin the differences found in the next step. Merge this
   PR before the operation's code PR.
3. **Record the drift.** For each difference between copies, write a row in
   `drift.md`: the action, the difference, its class, the rule applied or the
   decision issue, and the `DIFF-n` row when behaviour changes. Cite every
   `PB-` row your change touches in the PR body. Do not change a contract test
   or fixture for an unapproved behaviour change.
4. **Build the typed operation.** Put it under
   `crates/services/src/operations/<aggregate>/` (create/update/delete/move or
   get/list/query as appropriate). Move the shared validation, authorization,
   object rules and transaction into the operation. Add the rule to the single
   authorization table; do not write a role check in a handler. Reuse the
   shared field kernel and error types.
5. **Provide the domain writer and read loader.** A write uses a transactional
   writer in `crates/services/src/domain/` that takes the caller's transaction.
   Lock the target row with `FOR NO KEY UPDATE` (or the writer's equivalent),
   run every statement from lock to commit on that transaction's connection,
   and run post-commit effects after the commit. A read uses a loader in
   `crates/services/src/read/` with the operation's scope, ordering, paging and
   include. Do not change an existing shared writer in place while other
   callers still depend on its old behaviour; add the typed transactional entry
   beside it.
6. **Repoint every frontend handler.** Each handler becomes parse -> operation
   -> render: build the actor in the surface layer, parse into the typed input
   with the frontend's own adapter, call the operation, and render with that
   frontend's serializer. MCP adapts its arguments to the same operation and
   renders its own result; it does not duplicate JSON-building. Remove the old
   copy's query, gate, validation and write code once no caller uses it.
7. **Update the ledger and catalogue.** Update only the state of the action you
   migrated in `catalogue.json` (`inventoried`, `covered`, `operation-built`,
   `web-migrated`, `v1-migrated`, `mcp-migrated`, `migrated`, `cleaned`). Change
   only your own rows in `drift.md`, and only your own handler files' counts in
   the layering allowlist as those counts fall. Never weaken or delete a test;
   never add raw SQL; never change a URL, wire shape or stored value without an
   approved `DIFF-n` row.
8. **Run the checks.** Run the acceptance commands for the action and the
   contract suites named in the PR body, the catalogue `--check`, and the
   layering guard. Paste the summary lines in the report. Report any check that
   stays red rather than bypassing it.

## 7. Worked example: updating an issue

### Write flow

The web handler for issue update becomes:

```rust
pub async fn partial_update_issue(State(state): State<AppState>, path: IssuePath,
                                  session: WebSession, req: Request) -> WebResult {
    let actor = session.actor();
    let deps = state.operation_deps();
    let grant = issue::update::open(&deps, &actor, path.issue_ref()).await?;
    let body = web::negotiate(req).await?;
    let change = app_issues::wire::issue_change(&body);
    let options = UpdateOptions::web(&body, grant.issue());
    issue::update::apply(&deps, grant, change, options).await?;
    Ok(web::no_content())
}
```

The v1 handler makes the same calls with the v1 surface, v1 wire adapter and a
v1 renderer of `updated.after`. The MCP tool makes the same calls with its own
argument adapter and renderer.

`open` resolves the project, loads the actor's facts, applies the action's rule,
checks the archived rule and loads the issue in the right visibility scope.
`apply`:

1. Opens the transaction and re-reads the issue under a row lock using the
   grant's scope. A deleted or moved issue is not found.
2. Runs the run-keyed rules (work-type lock when the run id is explicit,
   run-policy gate on a state change, own-issue-run refusal), then field rules,
   then object rules, then the duplicate guard.
3. Builds the field set from the locked row, overlays the change, and writes
   through the transactional issue writer on the same connection.
4. Re-points or clears the dedicated runner inside the transaction when the
   change requires it.
5. Commits; then runs activity/transition effects and pod drain after the
   commit through `Deps`.
6. Returns `before` and `after`; a v1 response built from `after` must agree
   with a following GET.

The activity pre-image is rendered from the grant's snapshot before `apply`, as
today. Each frontend builds the activity payload in its own stored encoding; the
operation passes it through and never reads it.

An exception admits the action, not every field: the creator grant is checked
again on the locked row, and a `created_by` change requires a role-earned grant.
A transition effect overtaken by a later state change is dropped by reading the
issue's current state under an ordering lock before writing or creating a run.

Keep an existing shared writer in place while its other callers remain; the
typed operation uses the new transactional entry beside it until those callers
migrate or are declared out of scope.

### Read flow

A list-issues handler parses its query, calls the list operation with a scope
(project or workspace) and a typed include, and renders the returned page. The
operation authorizes the read, applies the actor's read scope, compiles filters
and ordering, and asks the read loader for one page. A workspace scope applies
per-project visibility, ordering and limit in one loader query. The handler
never calls the loader and never loops over projects.

## 8. Checklist before merging a migration PR

- [ ] The action is in scope in `catalogue.json`; its endpoints and handlers are
      recorded, including tests.
- [ ] Coverage tests are merged in an earlier PR and pass on every frontend
      that exposes the action.
- [ ] Every difference has a `drift.md` row; every behaviour change has its
      `DIFF-n` row and approved rule; `PB-` rows touched are listed.
- [ ] Handlers contain no query, role check, business rule, domain call or
      loader call.
- [ ] Operations contain no HTTP types, status codes or wire field names.
- [ ] The whole `Actor` is passed; the grant keeps its actor; no rule depends on
      frontend or human/agent.
- [ ] Role-only fields are in the rule table and enforced by the operation.
- [ ] Outside systems are called only from the allowed layer, never inside a
      transaction, and post-commit effects run after commit.
- [ ] Writes to covered tables are in domain; no raw SQL; no URL, wire or stored
      value changed without a `DIFF-n` row.
- [ ] `catalogue.json` state and the layering allowlist change only for this
      action's files; `action_catalogue.py --check` and the guards pass.
- [ ] The PR body names the contract suites on its `Contract suites:` line and
      pastes the acceptance summary lines.

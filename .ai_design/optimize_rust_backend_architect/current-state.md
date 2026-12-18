# Current state of the Rust backend: evidence for the unified-operations design

Companion to [`design.md`](design.md). This file holds the measurements and code
references the design rests on. It records what exists; it decides nothing.

Research basis: OSS `main` at `5f28f7e47`, private overlay `main` at `5397677`, read on
2026-12-09. Nothing was built or run. Counts come from static scripts and grep over
production code (text outside `#[cfg(test)]` modules), so treat them as close
approximations. Paths are relative to `rust-api/` unless they start with `private:`,
which means `private-pi-dash/rust-cloud/crates/cloud-api/src/`. Items that were inferred
and not confirmed are collected in §10.

## 1. Surfaces

The same user actions are exposed on several surfaces. Each has its own handlers.

| Surface           | Client                        | Handlers                            | Auth                                                   |
| ----------------- | ----------------------------- | ----------------------------------- | ------------------------------------------------------ |
| Web app           | `apps/web_new`                | `crates/api/src/app_*` (13 modules) | Django-format session cookie                           |
| v1 API            | `pidash` CLI, API-key clients | `crates/api/src/v1_*` (7 modules)   | `X-Api-Key`: API token or `mt_` machine token          |
| MCP               | MCP clients (cloud only)      | `private:mcp/tools_*.rs` (31 tools) | `X-Api-Key` or Bearer (same token tables), session JWT |
| Space (public)    | public boards                 | `crates/api/src/space`              | session or anonymous                                   |
| In-app assistant  | assistant tool calls          | `crates/api/src/turn/tools_local*`  | the turn's user                                        |
| Jobs and git sync | background workers            | `crates/jobs`                       | system                                                 |

Routes are registered in `crates/api/src/overlay.rs:183` (`oss_group_routes`), which
merges per-module `routes()` functions. There are 864 live method-and-path registrations
(357 GET, 265 POST, 13 PUT, 96 PATCH, 124 DELETE, 9 other). The overlay mounts MCP at
`private:registry.rs:49`.

## 2. Size of each layer

| Area                               | Production lines | Test lines | Notes                                                                |
| ---------------------------------- | ---------------- | ---------- | -------------------------------------------------------------------- |
| `crates/api/src` total             | ~380,500         | ~123,200   | 261 files                                                            |
| `crates/api/src/app_*`             | ~178,000         |            | 196 unique read handlers, 243 unique write handlers                  |
| `crates/api/src/v1_*` (no openapi) | ~86,000          |            | 53 unique read handlers, 85 unique write handlers                    |
| `crates/services/src` total        | ~194,000         | ~135,000   |                                                                      |
| `crates/services/src/domain`       | 23,804           | 18,032     | transactional and single-statement writers                           |
| `crates/services/src/operations`   | 7,930            | 2,668      | the existing shared layer                                            |
| `crates/services/src/read`         | 4,799            | 2,089      | embryonic shared read layer                                          |
| `crates/services/src/app_*`        | ~46,000          |            | mostly serializers, parameter parsing, list ordering                 |
| `crates/services/src/v1_*`         | ~35,000          |            | `v1_openapi/doc.rs` alone is 17.8k                                   |
| `crates/db/src`                    | ~98,000 total    |            | 14.5k generated entities; the rest is per-surface models and queries |
| `private:mcp/`                     | ~31,000 total    |            | 16 files                                                             |

Twenty-four `.rs` files exceed 5,000 lines. The largest handler file is
`crates/api/src/v1_assets/intake.rs` at 16,380 lines.

## 3. Where the logic lives today

The intended layering is handler → services → domain → db. In practice the handler files
carry most of it.

**Handlers.** A handler file bundles path constants and `routes()`, gate helpers, local
plumbing, fetch and render helpers, validators, the public handlers, and a test module.
For the web "update issue" action, every step except the final row write is a private
function in `crates/api/src/app_issues/handlers_core.rs` (6,661 lines):

| Step                                 | Function (line)                                                         |
| ------------------------------------ | ----------------------------------------------------------------------- |
| Permission gate                      | `core_gate` (334) with `GATE_PATCH` (262)                               |
| Field validation                     | `validate_issue_body` (1831), `validate_shape` (2020)                   |
| Object validation                    | `run_validate` (2519)                                                   |
| Load current issue                   | `fetch_annotated_issue` (3558)                                          |
| Pre-image render                     | `render_detail_body` (3923)                                             |
| Run-policy gate                      | `gate_web_state_change` (3988)                                          |
| Apply change to row                  | `apply_validated_to_existing` (4162)                                    |
| Orchestration (hooks, txn, activity) | `partial_update_inner` (4779–4985)                                      |
| Row write                            | `domain::issues::partial_update` (`services/src/domain/issues.rs:1458`) |

**Services per surface.** `crates/services/src/app_issues` (9.6k production lines) is
response serializers (`serializers_detail.rs`, `serializers_create.rs`, …), query-param
parsing and list ordering. The exceptions that hold real action logic are `move.rs` and
`pr_links.rs`. `v1_assets`, `v1_schedulers` and `v1_cli_auth` have no services module at
all; those surfaces live entirely in the api crate.

**Data access from handlers.** Raw sqlx is nearly gone (about 115 call sites in
`crates/api`, 104 carrying a `// raw-sql:` justification). What is scattered is SeaORM
written inline in handlers:

| Crate             | `Entity::find*` | write sites | `sea_orm_connection(` | `TxConn::new(` |
| ----------------- | --------------- | ----------- | --------------------- | -------------- |
| `crates/api`      | 1,193           | 471         | 1,034                 | 307            |
| `crates/services` | 272             | 349         | 90                    | 33             |
| `crates/jobs`     | 295             | 125         | 166                   | 238            |
| `crates/db`       | 68              | 177         | 47                    | 10             |

`crates/api` runs seventeen times more entity queries than `crates/db`. Of the 349
service-side writes, 303 are in `domain`. Handlers open their own transactions in 49
files. `domain::run` has 19 call sites in api and 4 in operations.

**Per-file plumbing.** The most duplicated function names are request plumbing copied
into each handler file:

| Function                          | Definitions |
| --------------------------------- | ----------- |
| `pool_of`                         | 75          |
| `status_and_body`                 | 57          |
| `json_string`                     | 54          |
| `is_py_strip_ws`                  | 35          |
| `actor`                           | 32          |
| `resolve_project_id`              | 29          |
| `actor_user_id`                   | 23          |
| `activate_timezone`               | 18          |
| `gate_for`                        | 18          |
| `rewrite_project_id`              | 13          |
| `Denial` (type)                   | 62          |
| `struct Preamble` + `fn preamble` | 9           |

Of 11,256 distinct function names in `crates/api/src` and `crates/services/src`, 1,760
are defined more than once.

## 4. The existing shared layers

### 4.1 `services/src/operations`

The module doc (`operations/mod.rs:1-34`) describes it as "the serializer step of the v1
write endpoints (OVL-14, PIDASHCONV-1649)", lifted verbatim so the overlay could reuse it.
"The v1 handler stays responsible for HTTP and auth (preamble, gate, route params,
settings)."

| Operation                                        | Signature summary                                                                 | Callers              |
| ------------------------------------------------ | --------------------------------------------------------------------------------- | -------------------- |
| `issues::create` (`issues.rs:3425`)              | `(deps, ctx, &IssueWrite, CreateOptions) -> Result<Outcome, Error>`               | v1, MCP              |
| `issues::update` (3695)                          | `(deps, ctx, pk, &IssueWrite, &UpdateTarget, UpdateOptions)`                      | v1, v1 `finish`, MCP |
| `issues::move_to_project` (4032)                 | `(deps, ctx, &MoveWrite, MoveOptions, Arc<dyn MovePostCommitHook>, CreationDeps)` | v1, MCP              |
| `comments::create` (`comments.rs:275`)           | `(deps, ctx, &CommentWrite, &CreatedAtResolver, CommentCreateOptions)`            | v1, MCP              |
| `comments::update` (569)                         | `(deps, ctx, &CommentUpdate, CommentUpdateOptions)`                               | v1, MCP              |
| `relations::relate` (`relations.rs:1384`)        | `(deps, ctx, &RelationWrite, RelateOptions)`                                      | v1, MCP              |
| `relations::unrelate` (1406)                     | `(deps, ctx, &RelationWrite, UnrelateOptions)`                                    | v1, MCP              |
| `workpad::update` (`workpad.rs:64`)              | `(deps, ctx, &WorkpadWrite)`                                                      | v1, MCP              |
| `pull_requests::attach` (`pull_requests.rs:162`) | `(deps, ctx, &PullRequestWrite)`                                                  | v1 only              |
| `issue_tree::issue_tree` (`issue_tree.rs:177`)   | read; `(pool, slug, user_id, project_id, issue_id, recursive)`                    | v1                   |

No `app_*` handler references `operations::` (zero hits across all 13 modules).

What is surface-specific inside these operations:

| Category                              | Where                                                                                                                               |
| ------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------- |
| Raw JSON body as input                | `IssueWrite.body`, `CommentWrite.body`, `RelationWrite.body`, `WorkpadWrite.body`, `MoveWrite.target_ref`                           |
| `from_form` flag                      | `IssueWrite`, `CommentWrite`, `CommentUpdate`                                                                                       |
| Pre-rendered v1 response body         | `Outcome.body: String`, every `Error` payload                                                                                       |
| HTTP status in the result             | `Outcome.status`, `Error::Rejection.status`, `Error::status_and_body`                                                               |
| Pre-fetched rows the caller must pass | `IssueWrite.project`, `UpdateTarget.current`, `UpdateTarget.current_instance`, `CommentUpdate.before`, `RelationWrite.source`       |
| Per-caller booleans                   | `emit_activity`, `emit_model_activity`, `pair_exact`, `newest_only`, `raw_targets`, `from_run`, `pod_once`                          |
| Side effect left to the caller        | `Outcome.drain_pod` (v1 drains it; MCP ignores it)                                                                                  |
| Handler-side callback                 | `CreatedAtResolver`                                                                                                                 |
| Imports from surface modules          | `crate::v1_work_items::{shape_issue, shape_social, shape_labels, tasks, …}`, `crate::app_issues::{pr_links, serializers_create, …}` |

`Outcome` and `Error` (`operations/error.rs`):

```rust
pub struct Outcome { pub status: u16, pub body: String, pub drain_pod: Option<uuid::Uuid> }

pub enum Error {
    BadError(String), FieldErrors(String), NotFound, NotFoundBody(String), ProjectNotFound,
    Conflict(String), PreconditionFailed(String), Rejection { status: u16, message: String },
    ServerError,
}
```

There is no generic "forbidden" variant, because no operation checks permissions.

Consequences visible at the call sites:

- The v1 "update issue" handler (`v1_work_items/handlers_core.rs:1756-1954`) runs about
  200 lines before the operation: auth, project rewrite, gate, archived check, issue and
  project fetch, run-header resolution, pre-image render, body parse, the work-type lock,
  `gate_v1_state_change`, and `gate_agent_state_change`.
- The MCP tool rebuilds a v1-shaped JSON body from its arguments, passes
  `emit_activity: false`, parses the returned body string back to JSON, emits its own
  activity, and matches error bodies by string
  (`private:mcp/tools_issues_write.rs:522-918`).
- A v1 PATCH loads the same issue three times (handler `DecodedIssue`, the operation's
  `issues::Model` re-read at `operations/issues.rs:3796`, and the post-save re-fetch for
  render). MCP adds a fourth with `resolve_issue`.

`pidash_sdk::operations::schedulers` is an alias for
`pidash_api::v1_schedulers::service` (`crates/sdk/src/lib.rs:497`): a non-HTTP entry
point with gates inside (`ServiceCtx -> Outcome/Denial`), which is closer to the target
than `services/src/operations`, but it lives in the api crate.

### 4.2 `services/src/domain`

The transactional kernel is sound:

- `domain::run(ctx, db, |txn| …)` (`domain/mod.rs:97`) begins a `WriteTxn`, commits, then
  awaits the after-commit queue.
- `WriteTxn` (`domain/txn.rs:182`) exposes `connection()`, `on_commit`, a per-transaction
  `HookRegistry`, and `advisory_xact_lock`. Its connection type does not implement
  `TransactionTrait`, so nested transactions do not compile.
- `ScopedIssue` and `ScopedComment` (`domain/scope.rs`) are proof-carrying handles with
  private fields; child-row writers take them, so a handler cannot write a comment for a
  work item outside the gated project.
- Issue saves queue one after-commit chain (`run_chain`, `domain/issues.rs:902`) of
  transition fire, assignee and label rows, activity, webhook and version tasks. The
  caller checks `outcome.chain.stopped()`.

Three weaknesses matter for this design:

1. **Inputs are assembled by the caller.** `PartialIssue`, `CreateIssue` and
   `SoftDeleteIssue` take the fully built row, the prior state, and pre-serialized
   activity strings, plus per-surface flags (`activity_notification`,
   `activity_require_origin`, `emit_version`, `completion`, `visit_delete`,
   `activity_subscriber`). The domain layer validates nothing and loads nothing.
2. **Most of the module is not transactional.** `projects.rs`, `workspaces.rs`,
   `relations.rs` and most of `comments.rs` are single-statement writers on a
   caller-supplied connection. The transactional comment API
   (`domain::comments::{create, update, soft_delete}`) has no production callers.
3. **It is forked per surface.**

| Entity and action       | Variants                                                                                                                             | What differs                                         |
| ----------------------- | ------------------------------------------------------------------------------------------------------------------------------------ | ---------------------------------------------------- |
| Comment soft delete     | `soft_delete_app_comment` (`comments.rs:1268`), `soft_delete_v1_comment` (1248), `soft_delete_space_comment` (1125)                  | clock handling, `deleted_at IS NULL` guard           |
| Comment update          | `save_app_comment_update` (1018), `save_v1_comment_update` (1180), `save_space_comment_update` (1076), `update_comment_row` (949)    | 18, 12, 16 and 5 columns                             |
| Project archive         | `archive`/`unarchive` (`projects.rs:730`), `archive_v1_project`/`unarchive_v1_project` (313)                                         | v1 also scopes by workspace and returns rows matched |
| Project update          | `apply_update` (670), `apply_project_patch` (436)                                                                                    | full row vs sparse dynamic SET                       |
| Project member update   | `members::patch_member` (1713), `members::update_member_identity` (1732)                                                             | sparse 9-field patch vs `member_id` and `role` only  |
| State update / delete   | `states::save` (2474) vs `states::update` (2642); `soft_delete` (2616) vs `soft_delete_app` (2721)                                   | argument shape                                       |
| Issue insert and update | transactional `create`/`partial_update`; `insert_tool_issue`/`update_tool_issue` (2301, 2429); mirror, seed, demo and sample inserts | the non-transactional ones skip the chain            |
| Issue delete flags      | `SoftDeleteIssue.completion` and `.visit_delete`                                                                                     | v1 `true/false`; web `false/true`                    |

### 4.3 Hook wiring

`services` sits below `jobs`, so hook implementations live in `pidash_jobs::hooks` and
are injected. Web and v1 build `AppTransitionHook` and `AppTaskEnqueueHook` per request
(`crates/api/src/domain_hooks.rs`, `issue_transition.rs`) and apply a finalized run's
terminal effects inline with settings from `AppState`. MCP builds `HookDeps` with queue
drains and process-global settings (`private:mcp/tools_issues_write.rs:457-475`). The
transition core is the same; the drain policy and settings source differ.

### 4.4 `crates/db`

`crates/db` holds generated SeaORM entities (`entity/`, 156 files), the transaction
bridges (`tx.rs`, `orm_tx.rs`), filter compilers, and per-surface directories named after
porting units (`app_issues`, `app_project`, `v1_projects`, `v1_cycles_modules`, …). It is
not a uniform repository layer:

- Duplicate full-row models exist inside the crate: `entity::projects::Model`,
  `app_project::models::Project` (`models.rs:476`) and `v1_projects::models::Project`
  (`models.rs:228`); `entity::issues::Model` and `app_issues::models_core::issue::Issue`
  (`models_core.rs:321`).
- Soft-delete scope is hand-written per query
  (`.filter(X::Column::DeletedAt.is_null())`): about 1,109 occurrences in `crates/api`.
- Three transaction mechanisms coexist: `pidash_db::tx::Transaction` (sqlx plus an
  on-commit queue), `domain::run`/`WriteTxn` (SeaORM), and `TxConn` (SeaORM over an sqlx
  transaction). Many handlers use none and auto-commit each statement.
- Actor stamping is explicit everywhere; there is no ambient current user.

Existing decisions: `.ai_design/rust_orm/design.md` (SeaORM; writes to covered tables
only through `services::domain`; D6 "translate, don't redesign") and
`rust-api/docs/orm-migration.md` (reads move to SeaORM too). Neither says where reads
should live.

## 5. Row shapes for one entity

At least 25 structs describe "an issue row". Six carry the full or near-full row:

| Type                        | Defined at                                       | Typing                                                                                                                                             |
| --------------------------- | ------------------------------------------------ | -------------------------------------------------------------------------------------------------------------------------------------------------- |
| `issues::Model`             | `crates/db/src/entity/issues.rs`                 | native; generated                                                                                                                                  |
| `IssueFieldSet`             | `services/src/domain/issues.rs:163`              | native; the domain write input; `From<&issues::Model>`                                                                                             |
| `CoreIssueRow`              | `api/src/app_issues/handlers_core.rs:3504`       | native; the save row plus annotations                                                                                                              |
| `DecodedIssue`              | `services/src/read/work_items.rs:289`            | ids and datetimes pre-rendered as strings in the request timezone; lacks `description_json`, `description_stripped`, `workpad`; public SDK surface |
| `models_core::issue::Issue` | `crates/db/src/app_issues/models_core.rs:321`    | native; hand-written, pre-ORM                                                                                                                      |
| `shape_issue::IssueRow<'a>` | `services/src/v1_work_items/shape_issue.rs:1310` | borrowed strings; v1 render input                                                                                                                  |

The MCP resolver has its own 11-field `IssueRow` (`private:mcp/resolve.rs:267`) loaded by
`format!`-built SQL. Projects have at least 35 row structs and about 110 loader
functions; "resolve project by id or identifier in a workspace" is implemented three
times. Comments have six full-row shapes besides the entity.

`DecodedIssue` is the obstacle to one loaded type: it is render-lossy, which is why
`operations::issues::update` re-reads the row.

## 6. Validation for issue writes

There are two full validators and one apparently unused third.

| Validator         | Field pass                                                                     | Object pass                                                                                                                            | Output                                                    | Errors                                                              |
| ----------------- | ------------------------------------------------------------------------------ | -------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------- | ------------------------------------------------------------------- |
| Web               | `validate_issue_body` over `FIELD_TABLE` (31 entries, `handlers_core.rs:1561`) | `run_validate` (2519) → pure kernel `issue_create_validate` (`services/src/app_issues/serializers_create.rs:758`) with injected probes | untyped `BTreeMap<&str, Validated>` plus `ValidatedAttrs` | typed `CreateValidateError`; the wrapper returns an HTTP `Response` |
| v1 and MCP        | `parse_issue_write` (`operations/issues.rs:1018`, ~640 lines)                  | `run_write_validate` (2872), probes inline                                                                                             | typed private `ParsedWrite` (774)                         | `Error::FieldErrors(String)`, pre-rendered                          |
| Unused third copy |                                                                                | `shape_issue::run_validate` (`shape_issue.rs:917`)                                                                                     | `ValidatedIssue`                                          | no production caller found; SDK-exported                            |

Each side also has its own complete set of DRF scalar parsers (char, int, float, bool,
date, datetime, choice, uuid) and Python-repr helpers: roughly 800 lines each
(`handlers_core.rs:686-1460` and `operations/issues.rs:53-760`).

Field comparison (web `IssueCreateSerializer` port vs v1 `IssueSerializer` port):

| Field or rule                                                                                                                     | Web                                                                                                                     | v1 / shared                                                                                                      |
| --------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------- |
| `name`, `priority`, `point`, `complexity_score`, dates, `sort_order`, `git_work_branch`, `created_via`, `work_type`, runner check | same rules on both sides, implemented twice                                                                             |                                                                                                                  |
| Assignees, labels                                                                                                                 | keys `assignee_ids`, `label_ids`                                                                                        | keys `assignees`, `labels`                                                                                       |
| State, parent                                                                                                                     | two keys each (`state_id` unscoped, `state` scoped; `parent_id`, `parent`)                                              | one key each                                                                                                     |
| Pod                                                                                                                               | key `assigned_pod_id`; deleted pod gives "pod has been deleted"; reassign refused only when the issue already has a pod | key `assigned_pod`; reassign refused on any change                                                               |
| `description_markdown`, `description`                                                                                             | not accepted                                                                                                            | accepted, converted to HTML                                                                                      |
| `description_json`                                                                                                                | accepted                                                                                                                | not writable                                                                                                     |
| HTML check                                                                                                                        | sanitizer only                                                                                                          | lxml round-trip, then sanitizer; both skipped for markdown input                                                 |
| External-id duplicate 409                                                                                                         | absent                                                                                                                  | present                                                                                                          |
| Git-sync lock on name and description                                                                                             | present                                                                                                                 | absent                                                                                                           |
| `created_by`, `created_at` override                                                                                               | read-only                                                                                                               | writable                                                                                                         |
| Default issue type on create                                                                                                      | not found                                                                                                               | falls back to the project default                                                                                |
| Rule order                                                                                                                        | sync lock → dates → pod → runner → executor → work type → sanitize → assignees → labels → state → parent → estimate     | dates → executor → pod → runner → lxml → work type → sanitize → assignees and labels → state → parent → estimate |

Both validators converge on the same domain input (`IssueFieldSet` plus assignee and
label lists). The duplication is upstream of the domain layer. The in-app assistant tools
(`crates/api/src/turn/tool_args.rs`) are a fourth validator writing through
`domain::issues::insert_tool_issue`.

## 7. Authentication and permission checks

### 7.1 Actor

No surface has a real actor type. Each reduces the caller to a user id and sometimes a
timezone.

| Surface | Resolver                                                                          | Result                            | Checks `users.is_active`            |
| ------- | --------------------------------------------------------------------------------- | --------------------------------- | ----------------------------------- |
| Web     | session layer (`api/src/middleware/session.rs`), then `actor_user_id` (24 copies) | bare `Uuid`                       | yes                                 |
| v1      | `preamble` → `actor` per handler file (`v1_work_items/handlers_core.rs:365,535`)  | `Actor { id, timezone }`          | no for API tokens ("port the wart") |
| MCP     | `authenticate_mcp_request` (`private:mcp/auth.rs:126`)                            | `MCPPrincipal { user_id, token }` | only on the session-JWT path        |

The token kind is discarded after resolution. Agent context exists only on v1, as the
`X-Pi-Dash-Run-Id` header resolved per request (`v1_work_items/perms.rs:95-604`).
`WriteCtx.actor` is `WriteActor { user_id, timezone }`; `WriteCtx.scope`, `.origin` and
`.options` have no readers.

### 7.2 Gates

A pure permission kernel exists in `crates/auth/src/permissions/` (`decide_allow`,
`decide_project_*`, `decide_workspace_*`, `check_project_role`), but callers pre-compute
its boolean inputs, so the role rule lives in handler-side "facts builders".

| Surface area                | Tables                                                                | Gate functions                            |
| --------------------------- | --------------------------------------------------------------------- | ----------------------------------------- |
| Web `app_issues`            | 1 (`RouteGate`, 5 rows) plus inline role slices                       | ~17 drivers across 10 handler files       |
| Other web modules           | 8 static `GATES` slices (292 rows), plus enum and function catalogues | ~45 drivers, ~70 pure decision functions  |
| v1 `v1_work_items`          | 1 (`V1WorkItemsRoute`, ~45 routes → 3 gates)                          | 6 `require_gate` copies with 3 signatures |
| Other v1, runner, assistant | 6                                                                     | ~45                                       |
| MCP                         | none; `WRITE_ROLES = [15, 20]` and scope SQL                          | 3 guards in `private:mcp/resolve.rs`      |

Roughly 20 tables and well over 100 gate functions. Role constants (`20`, `15`, `5`) are
redefined 65 times in `i16`, `i32` and `i64`. In the eight web `GATES` modules,
`decide_gate` never reads the row's `roles`; many facts builders hard-code the role set,
so table and behaviour agree only by coincidence.

The project-archived check (`api/src/project_archived.rs`) has 55 call sites and a
separate MCP copy. The run-policy check `can_run_issue`
(`services/src/domain/project_settings.rs:636`) is shared, but its callers are all in the
api crate.

### 7.3 "Update issue" compared

| Check                                                           | Web                                       | v1                           | MCP                          |
| --------------------------------------------------------------- | ----------------------------------------- | ---------------------------- | ---------------------------- |
| User active                                                     | yes                                       | no for API tokens            | only on the JWT path         |
| Project role Admin or Member                                    | yes                                       | yes                          | yes                          |
| Issue-creator bypass                                            | yes                                       | no                           | no                           |
| Workspace-admin bypass for a project guest                      | yes                                       | no                           | no                           |
| Project archived                                                | 409 after the gate                        | 409 after the gate           | error before the role check  |
| `issue_run_policy` on a state change                            | yes                                       | yes, humans only             | **no**                       |
| Agent rules (run header, work-type lock, own-issue-run refusal) | none                                      | yes                          | none                         |
| External-id uniqueness                                          | no                                        | inside the operation         | own pre-check                |
| Write path                                                      | `domain::issues::partial_update` directly | `operations::issues::update` | `operations::issues::update` |

`put_update_issue` (`app_issues/handlers_core.rs:4994`) has no role gate and no archived
check; its doc comment calls this "the recorded outsider hole".

## 8. Action inventory

Write actions by where they are exposed (PUT and PATCH counted as one "update"):

| Exposure                 | Actions | With a shared entry point today                                                |
| ------------------------ | ------- | ------------------------------------------------------------------------------ |
| Web + v1 + MCP           | 14      | 8 via `services::operations`, 6 via `v1_schedulers::service`; web uses neither |
| v1 + MCP                 | 2       | 2 (workpad update, scheduler run-now)                                          |
| Web + v1                 | 61      | 0                                                                              |
| **Two or more surfaces** | **77**  | **15, none of them called by the web**                                         |
| v1 only                  | 7       |                                                                                |
| Web only (`app_*`)       | ~158    | derived by subtraction, not enumerated                                         |

The 61 web + v1 actions by entity:

| Entity               | Actions                                                                        | Web module      | v1 module                                       |
| -------------------- | ------------------------------------------------------------------------------ | --------------- | ----------------------------------------------- |
| Issue                | delete                                                                         | `app_issues`    | `v1_work_items`                                 |
| Comment              | delete                                                                         | `app_issues`    | `v1_work_items`                                 |
| Issue link           | create, update, delete                                                         | `app_issues`    | `v1_work_items`                                 |
| PR link              | detach                                                                         | `app_issues`    | `v1_work_items`                                 |
| Code-review link     | create, delete                                                                 | `app_issues`    | `v1_work_items`                                 |
| Label                | create, update, delete                                                         | `app_issues`    | `v1_work_items`                                 |
| Attachment           | create, patch, delete                                                          | `app_issues`    | `v1_work_items`                                 |
| State                | create, update, delete                                                         | `app_project`   | `v1_projects`                                   |
| Project              | create, update, delete, archive, unarchive                                     | `app_project`   | `v1_projects`                                   |
| Project member       | add, update, remove                                                            | `app_project`   | `v1_projects`                                   |
| Workspace invitation | create, update, delete                                                         | `app_workspace` | `v1_projects`                                   |
| Cycle                | create, update, delete, archive, unarchive, add issues, remove issue, transfer | `app_cycles`    | `v1_cycles_modules`                             |
| Module               | create, update, delete, archive, unarchive, add issues, remove issue           | `app_modules`   | `v1_cycles_modules`                             |
| Page                 | create, update, archive, unarchive, move                                       | `app_pages`     | `v1_work_items`                                 |
| User asset           | create, patch, delete                                                          | `app_assets`    | `v1_assets`                                     |
| Workspace asset      | create, patch                                                                  | `app_assets`    | `v1_assets`                                     |
| Sticky               | create, update, delete                                                         | `app_workspace` | `v1_assets`                                     |
| Intake issue         | create, update, delete                                                         | `app_intake`    | `v1_assets`                                     |
| Runner               | delete                                                                         | `runner_enroll` | `v1_cli_auth`                                   |
| Issue                | re-tick                                                                        | `runner_runs`   | `v1_work_items` (web already calls the v1 core) |

Web-only write handlers by module: `app_workspace` ~42, `app_issues` ~29, `app_project`
~20, `app_integrations` 16, `app_assets` 12, `app_views_search` 10, `app_modules` 8,
`app_pages` 8, `app_notifications` 8, `app_analytics` 5, `app_cycles` 4, `app_intake` 3.

The CLI calls 28 of the 85 v1 write handlers (`runner/src/cli/`, client in
`runner/src/api_client.rs`): issue create, patch, move, re-tick, wait, run-ai; relate,
unrelate; comment create, update; workpad patch; code-review attach; label create,
update, delete; page create, update, archive, unarchive; asset create, patch; project
patch; the seven scheduler writes; run yield, finish; runner delete.

Per-action structure is inconsistent. `v1_projects`, `v1_cycles_modules`,
`v1_work_items` and `v1_schedulers` have a `<handler>_inner` or `_core` function per
action that is already a near-operation (it still returns an HTTP `Response`). Most
`app_*` modules have one monolithic `async fn <entity>_<verb>` per action. The same
action has three different names across surfaces, so the route table is the only reliable
index from action to function.

## 9. Tests, CI and constraints

### 9.1 Safety net

| Net                                        | Size                                                                                       | Runs on PRs                                                                                            |
| ------------------------------------------ | ------------------------------------------------------------------------------------------ | ------------------------------------------------------------------------------------------------------ |
| Contract tests (`rust-api/contract-tests`) | 5,321 test functions in 36 HTTP suites plus worker suites; black-box pytest over real HTTP | **no**: `rust-api-contract-rust.yml` runs on push to `main`, nightly and manual dispatch               |
| Web suites                                 | ~2,000 test functions over 13 `app_*` suites                                               |                                                                                                        |
| v1 suites                                  | ~970 test functions over 7 suites                                                          |                                                                                                        |
| Rust inline tests                          | ~8,100 `#[test]`, ~1,310 `#[tokio::test]`                                                  | yes (`cargo test --workspace`), but live-database tests return early because CI sets no `DATABASE_URL` |
| Fixtures (`rust-api/fixtures`)             | 723 files recorded from Django; consumed by 181 `include_str!` sites                       | through the Rust tests                                                                                 |
| MCP contract suite (private)               | 126 test functions in `rust-cloud/contract-tests/mcp_suite/`                               | in no workflow                                                                                         |
| Overlay compile check                      | `rust-api-private-overlay.yml`: `cargo check` of private `main` against the PR             | yes, compile only                                                                                      |

Facts that shape the plan:

- **The contract matrix was red on `main` when this was written.** Run 48424007180
  (2026-12-09) failed `app_workspace`, `orchestration` and `runner`, and
  `KNOWN_RUST_FAILURES.md` is empty. Nineteen of the last thirty matrix runs failed.
- **There is no wrapper script for the contract stack.** The boot sequence (scratch
  database, migrate, serve with eleven `PIDASH_RUST_*` flags, optional worker, pytest
  with `PIDASH_CONTRACT_BACKEND=rust`) lives only in the workflow YAML and the README.
- **Suites are per surface.** No suite asserts that web and v1 behave the same for the
  same action.
- **About 971 of roughly 2,007 ported-bug rows in `PORTED_BUGS.md` are marked
  `unpinned`.** No test pins them, so a consolidation can change them silently.
- **Fixtures have no re-record script** and Django runs are paused
  (`apps/api/DEPRECATED.md`, 2026-12-07). Deliberate changes go through a `DIFF-n` row in
  `.ai_design/validation/differences.md` (80 rows today) and
  `expect("DIFF-n", django=…, rust=…)` in the contract case.
- **Some suites appear to pin query count or order** (code comments such as
  "count-parity selects").

### 9.2 Existing guards

| Guard                            | Rule                                                                                     | Allowlist                                 |
| -------------------------------- | ---------------------------------------------------------------------------------------- | ----------------------------------------- |
| `scripts/write_guard.py`         | no write to 20 covered tables outside `services/src/domain/` and `db/src/entity/`        | empty                                     |
| `scripts/raw_sql_guard.py`       | per-file count of unannotated raw SQL may neither rise nor fall without editing the list | 3 files, 34 sites                         |
| `scripts/github_sunset_guard.py` | no production mention of legacy `github_*` tables                                        | a few entries                             |
| `crates/sdk/tests/surface.rs`    | SDK path removals and renames (872 paths in `SURFACE.txt`); not signatures               |                                           |
| `rust-api.yml` quarantine job    | a PR touching `rust-api/` may touch only allowlisted paths outside it                    | `.ai_design/validation/` and three others |

There is no check on import direction, handler size, or handlers calling the database.
There is no `clippy.toml` or `deny.toml`; the only workspace lint is
`unsafe_code = "forbid"`.

### 9.3 Overlay coupling

- `private-pi-dash/rust-cloud/Cargo.toml` pins `pidash-sdk` by git rev (also in
  `rust-cloud/OSS_PIN` and the Dockerfile). The pin at the research basis is a hotfix
  commit that is not an ancestor of OSS `main`.
- `pidash_sdk::operations` re-exports whole modules, so every public item in them is
  overlay-visible. The overlay constructs `IssueWrite`, `CreateOptions` and the like by
  struct literal; none has `Default` or `#[non_exhaustive]`, so adding a field is a
  compile break there.
- `pidash_sdk::domain` does not export issue, comment or relation writers. The overlay
  reaches those only through `operations`.
- The private repo has its own ratchets, including `copy_guard.py`, which fails on
  overlay functions at least 80% token-similar to a same-named OSS function.

### 9.4 Written rules that bind this work

- `rust_orm` D6: when copies differ, keep a difference Django also has as an explicit
  option with a Python file:line citation; treat a difference only Rust has as a bug.
- `rust-api/README.md`: "Foundation crates (`crates/{types,db,auth,services,api,jobs}`)
  are read-only for port agents; a needed change there is a new issue." This is a
  port-era rule.
- `rust-api/README.md`: "same URL paths, same JSON byte for byte … Port existing bugs and
  list them in the PR. No stubs, no skipped or weakened tests."
- `KNOWN_RUST_FAILURES.md`: "Never edit the test to match Rust; fix Rust."
- `AGENTS.md`: stored and wire values do not change; all features require unit tests.
- lint-staged runs `oxfmt` on staged `*.json` and `*.md`, which can reformat byte-pinned
  goldens.

### 9.5 Parity machinery still in the code

`crates/compat` (Python and DRF rendering helpers), `crates/api/src/edge.rs` and
`edge_shadow.rs` (proxy to Django and shadow comparison; inert in every committed
deployment file, where all eleven flags are on and the upstream is the discard port),
`PORTED_BUGS.md` (about 2,000 deliberately ported Django bugs), about 19,800
`file.py:NNN` citations in doc comments, and handler branches such as proxying a
non-UUID path segment to the edge or answering 500 for a non-object body because Python
would raise.

## 10. Not verified

- The web-only action count (~158) is a subtraction, not an enumeration.
- Web "workspace asset" and v1 "generic asset" are assumed equivalent from names.
- Whether `shape_issue::run_validate` is called by the overlay outside `mcp/`.
- Whether `app_issues::models_core::issue::Issue` and the two hand-written `Project`
  structs are otherwise dead.
- The v1 executor-before-pod rule order was read from code and not checked against the
  Python serializer or a contract test.
- Deleted-pod behaviour on v1 is inferred from the probe set name.
- Whether v1 enforces the git-sync lock elsewhere, and whether the web applies a default
  issue type on create.
- How strictly contract suites pin query count.
- The causes of the `runner` and `orchestration` matrix failures.
- Whether a database migrated only by `pidash-api migrate up` passes every suite.
- Whether the overlay CI check is a required check.
- PIDASHCONV-1 (the rulebook) and the porting-guide wiki page were not read.
- `crates/api/src/space` and `crates/api/src/turn` write paths were inventoried, not
  analysed.
- CLI `pidash ai` calls `/api/v1/workspaces/{slug}/assistant/threads/`; no matching Rust
  route was found in either repo.

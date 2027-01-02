//! Deletes + machine-command endpoints (D-13 handlers-D, PIDASHCONV-593).
//!
//! Ports `runner/views/runners.py:249-286` (`DevMachineDeleteEndpoint`),
//! `runners.py:427-452` (`RunnerDetailEndpoint.delete`) and
//! `runner/views/machine_commands.py:63-257` (`MachineCreateRunnerEndpoint`,
//! `MachineCreateRunnerStatusEndpoint`, `MachineCommandResultEndpoint`).
//!
//! # Execution model
//!
//! * Web handlers (`DELETE /api/runners/<id>/`,
//!   `DELETE /api/runners/dev-machines/<id>/`,
//!   `POST /api/runners/dev-machines/<id>/create-runner/`,
//!   `GET .../create-runner/<request_id>/`) run the manage.rs preamble
//!   (session → 401, workspace gate → 400/403, scope checks) and mirror
//!   its body/preamble helpers — the predicates are twinned, not
//!   imported, since they are private to the sibling file (the
//!   manage.rs `py_strip` twin precedent).
//! * The daemon result handler
//!   (`POST /api/v1/runner/dev-machines/<mid>/commands/<rid>/result/`)
//!   authenticates via D-13 [`crate::runner_enroll::auth`] and binds the
//!   token to the URL machine exactly like the D-14 machine handlers
//!   (the `machine.rs` `authed_machine_id` precedent); denials pass
//!   through untouched — `auth.rs` renders the byte-correct
//!   lowercase-`detail` DRF 401 (PIDASHCONV-718, per DRF 3.15.2
//!   `exception_handler`, `views.py:96`, and the live wire; the 589
//!   probe's capital-`D` reading does not survive byte-ordinal
//!   checks — the `exc.detail` attribute beside the key is the easy
//!   misread).
//! * SQL text comes from the merged builders
//!   ([`manage_reads`](opendash_services::runner_enroll::queries::manage_reads)
//!   M4/R2 plus the `_scoped_machine` read); the two create-endpoint
//!   reads no provider owns (workspace-by-id, project-exists) are
//!   spelled here from their verified twins (E6a/E6c + M4 shapes).
//! * Deletes execute through the services-C drivers
//!   ([`delete`](opendash_services::runner_enroll::delete)) over the jobs
//!   revoke service ([`revoke`](opendash_jobs::runner_enroll::revoke)),
//!   which owns the pool store, the tx execution, and the post-commit
//!   fire. Frames route through the D-14 pubsub drivers on the pool;
//!   post-commit effects drain after commit with Python's per-site
//!   isolation.
//! * Redis verbs call the D-14 providers, never inlined:
//!   `set_command_result` / `get_command_result` / `enqueue_for_machine`
//!   (`machine_outbox`), `send_to_machine` (pubsub driver), the runner
//!   outbox verbs for frames/close/cleanup.
//!
//! # Ported bugs and quirks (translate, don't redesign; also in the PR)
//!
//! * QUIRK-offline-None (`machine_commands.py:169-184`): a generic
//!   enqueue exception is logged and treated exactly like a `None`
//!   return — the marker is overwritten to `delivery_failed` and the
//!   view answers 503, not 202.
//! * QUIRK-delete-no-revoked-gate (`runners.py:281-286`): unlike revoke
//!   and rotate, the machine delete has no `revoked_at` guard — a
//!   revoked machine deletes cleanly (204).
//! * QUIRK-workspace-or-chain (`runners.py:128-129`): body wins over
//!   query on raw truthiness — a whitespace-only body value beats a
//!   valid query value and 400s ([`manage_reads::request_workspace_id`]).
//! * QUIRK-binding-blank (`machine_commands.py:211,241`): a marker whose
//!   `dev_machine_id` is missing, null, or `""` passes the machine
//!   binding — only a mismatched non-empty id 404s.
//! * QUIRK-pod-passthrough (`machine_commands.py:134` + F7): `pod` is
//!   NOT validated — passed to the daemon verbatim.
//! * QUIRK-close-noop: `close_runner_session` after a fresh nested
//!   revoke finds no active sessions (S2 revoked them all in-tx) and
//!   no-ops; the store skips the pool close outright for S2'd runners
//!   (a pool re-select would re-see the uncommitted rows and
//!   self-deadlock on S2's locks). Already-revoked runners keep the
//!   real close.
//!
//! # Documented approximations
//!
//! * Unhandled failures answer the JSON 500 (`SERVER_ERROR_BODY`): Django
//!   renders its HTML error page here, so only the status is
//!   contract-pinned (the `runner_runs` precedent).
//! * Non-canonical path segments fall through to Django, which renders
//!   its own framework 404: Django's `<uuid:…>` converter 404s at
//!   URL-resolve with its HTML page, before auth runs (the `enroll.rs`
//!   `strict_uuid` position, PIDASHCONV-798).
//! * Lone-surrogate strings in Redis-bound positions store lossy
//!   (`U+FFFD`): Python's `json.dumps(ensure_ascii)` escapes them, but
//!   `serde_json::Value` cannot hold a surrogate at all. In DB-bound
//!   positions they 500, matching Django's Postgres encode failure.
//! * Stored result payloads re-render through `serde_json` (compact):
//!   byte-exact for the string payloads both writers emit; exotic
//!   daemon-written floats could respell.
//! * Post-commit drains/handoffs warn-skip via [`LivePorts`] exactly like
//!   every merged Rust path — no live drain_pod/handoff executor exists
//!   in the tree yet (the `LivePorts` "provider pending" precedent).
//! * `close_runner_session`'s session-row revokes run on pool checkouts,
//!   not inside the delete transaction: the merged `PubsubStore` seam
//!   takes `&self`, so only pool (autocommit) statements fit. The
//!   close runs only for already-revoked runners (fresh revokes skip
//!   it — QUIRK-close-noop); only a mid-tail rollback after such a
//!   close would leave its revokes committed (Python rolls those back
//!   too).

// Every handler returns a fully-rendered `Response` by design (the
// manage.rs precedent, which carries the same allow).
#![allow(clippy::result_large_err)]

use axum::extract::{Extension, Path, Query, Request, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Router;
use chrono::{DateTime, Utc};
use http_body_util::BodyExt as _;
use serde_json::{Map, Value};
use sqlx::PgPool;
use uuid::Uuid;

use opendash_auth::permissions::membership;
use opendash_auth::permissions::runner as runner_perm;
use opendash_auth::scope::TenantScope;
use opendash_db::redis::client_from_settings;
use opendash_db::runner_sessions::machine_outbox;
use opendash_db::runner_sessions::machine_outbox::MachineOutboxError;
use opendash_db::runner_sessions::outbox as runner_outbox;
use opendash_db::runner_sessions::outbox::OutboxError;
use opendash_db::runner_sessions::RunnerSession;
use opendash_jobs::runner_enroll::{
    fire_revoke_bundle, revoke, RevokeBundle, RevokeCtx, RevokeScope,
};
use opendash_services::runner_enroll::queries::manage_reads;
use opendash_services::runner_enroll::revoke::{self};
use opendash_services::runner_enroll::serializers::shapes;
use opendash_services::runner_runs::finalization as finalize_kernel;
use opendash_services::runner_sessions::pubsub as pubsub_svc;
use opendash_services::runner_sessions::pubsub::PubsubStore;
use opendash_types::runner_sessions::responses::dev_machine_mismatch_drf;
use opendash_types::{UserId, WorkspaceId};

use crate::middleware::SessionHandle;
use crate::runner_enroll::auth::{authenticate_machine_token, MachineAuth, ALLOW_POST};
use crate::runner_runs::run_endpoints::execute_terminal_effects;
use crate::runner_runs::{json_response, pool_of, server_error, LivePorts, RunnerPorts};
use crate::state::AppState;
use crate::v1_cycles_modules::json::{self, JObject, JVal, JsonFail};
use opendash_compat::py::py_strip;

// ---------------------------------------------------------------------------
// Error bodies (D13-F7 `handlers/endpoints.golden.json`, key order verbatim
// from the Python dict literals)
// ---------------------------------------------------------------------------

/// `{"error": "workspace is required"}` — 400 (every web gate).
pub const WORKSPACE_REQUIRED_BODY: &str = r#"{"error":"workspace is required"}"#;
/// `{"error": "forbidden"}` — 403 (non-member / non-manager).
pub const FORBIDDEN_BODY: &str = r#"{"error":"forbidden"}"#;
/// `{"error": "not found"}` — 404 (miss, or present-but-unviewable).
pub const NOT_FOUND_BODY: &str = r#"{"error":"not found"}"#;
/// `{"error": "project is required"}` — 400 (`machine_commands.py:101-104`).
pub const PROJECT_REQUIRED_BODY: &str = r#"{"error":"project is required"}"#;
/// `{"error": "workspace_not_found"}` — 404 (`machine_commands.py:107`).
pub const WORKSPACE_NOT_FOUND_BODY: &str = r#"{"error":"workspace_not_found"}"#;
/// `{"error": "project_not_found"}` — 404 (`machine_commands.py:109`).
pub const PROJECT_NOT_FOUND_BODY: &str = r#"{"error":"project_not_found"}"#;
/// `{"error": "invalid_agent"}` — 400 (`machine_commands.py:126`).
pub const INVALID_AGENT_BODY: &str = r#"{"error":"invalid_agent"}"#;
/// `{"error": "machine_offline"}` — 409 (`machine_commands.py:166`).
pub const MACHINE_OFFLINE_BODY: &str = r#"{"error":"machine_offline"}"#;
/// `{"error": "delivery_failed"}` — 503 (`machine_commands.py:182`).
pub const DELIVERY_FAILED_BODY: &str = r#"{"error":"delivery_failed"}"#;
/// `{"error": "dev_machine_revoked"}` — 409 (`machine_commands.py:72`).
pub const DEV_MACHINE_REVOKED_BODY: &str = r#"{"error":"dev_machine_revoked"}"#;
/// `{"error": "unknown_request"}` — 404 (`machine_commands.py:212,242`).
pub const UNKNOWN_REQUEST_BODY: &str = r#"{"error":"unknown_request"}"#;
/// `{"error": "invalid_status"}` — 400 (`machine_commands.py:246`).
pub const INVALID_STATUS_BODY: &str = r#"{"error":"invalid_status"}"#;

/// `{"error": "invalid_runner_name", "error_description": ...}` — 400
/// (`machine_commands.py:113-122`; the description kernel is
/// [`shapes::RUNNER_NAME_VIEW_MESSAGE`]).
pub fn invalid_runner_name_body() -> String {
    format!(
        "{{\"error\":\"invalid_runner_name\",\"error_description\":\"{}\"}}",
        shapes::RUNNER_NAME_VIEW_MESSAGE
    )
}

/// `{"error": str(exc)}` — 400 for a bad `purge_local` flag
/// (`runners.py:279,450`).
pub fn purge_flag_body() -> String {
    format!(
        "{{\"error\":\"{}\"}}",
        opendash_services::runner_enroll::purge::PURGE_LOCAL_ERROR
    )
}

fn bad_request(body: &str) -> Response {
    json_response(StatusCode::BAD_REQUEST, body.to_owned())
}

fn forbidden() -> Response {
    json_response(StatusCode::FORBIDDEN, FORBIDDEN_BODY.to_owned())
}

fn not_found() -> Response {
    json_response(StatusCode::NOT_FOUND, NOT_FOUND_BODY.to_owned())
}

fn conflict(body: &str) -> Response {
    json_response(StatusCode::CONFLICT, body.to_owned())
}

fn unavailable(body: &str) -> Response {
    json_response(StatusCode::SERVICE_UNAVAILABLE, body.to_owned())
}

// ---------------------------------------------------------------------------
// Preamble (the manage.rs `web_actor` + `workspace_role` precedent,
// twinned — the sibling's helpers are private)
// ---------------------------------------------------------------------------

/// Session → `(pool, user_id)`: anonymous answers the DRF
/// `NotAuthenticated` 401, pool/db failures the JSON 500.
async fn web_actor(
    state: &AppState,
    extension: Option<Extension<SessionHandle>>,
) -> Result<(PgPool, Uuid), Response> {
    let pool = pool_of(state)?.clone();
    let secret = state.settings().secret_key.clone();
    let actor = crate::license::resolve_actor(&pool, secret.as_bytes(), extension)
        .await
        .map_err(|_| server_error())?;
    let Some(actor) = actor else {
        return Err(json_response(
            StatusCode::UNAUTHORIZED,
            crate::license::UNAUTHENTICATED_BODY.to_owned(),
        ));
    };
    Ok((pool, actor.id))
}

/// `workspace_role` (`core/permissions.py:37-45`): the caller's active
/// role, or `None`. Tombstones do not count; `-created_at` with
/// `.first()` → `LIMIT 1`.
async fn workspace_role(
    executor: &PgPool,
    workspace_id: Uuid,
    user_id: Uuid,
) -> Result<Option<i32>, Response> {
    let role = manage_reads::workspace_role(
        &opendash_db::pool::sea_orm_connection(executor),
        workspace_id,
        user_id,
    )
    .await
    .map_err(|_| server_error())?;
    Ok(role.map(i32::from))
}

/// UUID-typed query/body strings: Django's `UUIDField.get_prep_value`
/// raises `ValidationError` (an unhandled 500) on garbage — the
/// manage.rs precedent answers [`server_error`].
fn parse_uuid(raw: &str) -> Result<Uuid, Response> {
    raw.parse().map_err(|_| server_error())
}

/// Django's `<uuid:>` converter (`[0-9a-f]{8}-...`, lowercase-only):
/// the only segment form that reaches the view. `Uuid::parse_str`
/// alone also accepts uppercase/braced/simple forms, which Django
/// 404s before auth runs; comparing against the canonical lowercase
/// form reproduces the converter exactly (neither side checks
/// version bits). The `enroll.rs` position (PIDASHCONV-791), twinned —
/// the sibling's helper is private.
fn strict_uuid(segment: &str) -> Option<Uuid> {
    match segment.parse::<Uuid>() {
        Ok(id) if id.hyphenated().to_string() == segment => Some(id),
        _ => None,
    }
}

/// `timezone.now()` truncated to microseconds (Django datetimes are
/// microsecond-exact; Postgres would round stored nanos).
fn now_micros() -> DateTime<Utc> {
    let now = Utc::now();
    DateTime::from_timestamp_micros(now.timestamp_micros()).expect("micros in range")
}

/// `timezone.now().isoformat()`: `+00:00` suffix, microseconds iff
/// nonzero (the machine.rs precedent).
fn django_isoformat(now: DateTime<Utc>) -> String {
    now.to_rfc3339_opts(chrono::SecondsFormat::AutoSi, false)
}

// ---------------------------------------------------------------------------
// Request bodies (the manage.rs envelope over `json`, twinned)
// ---------------------------------------------------------------------------

/// Read `request.data`: content-length 0 validates as `{}` with the
/// body ignored; a non-JSON content type proxies to Django (form posts
/// stay on the Python plane); unparsable JSON 400s with DRF's
/// `ParseError` detail; past the depth cap is Django's JSON 500.
async fn read_request_data(state: &AppState, req: Request) -> Result<JVal, Response> {
    let content_length = req
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|raw| raw.trim().parse::<usize>().ok())
        .unwrap_or(0);
    if content_length == 0 {
        return Ok(JVal::Object(JObject::new()));
    }
    let raw_type = req
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    let main = raw_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_lowercase();
    if main != "application/json" {
        return Err(crate::edge::proxy(State(state.clone()), req).await);
    }
    let (_parts, body) = req.into_parts();
    let bytes = body
        .collect()
        .await
        .map(|collected| collected.to_bytes())
        .map_err(|_| server_error())?;
    match json::parse_request_data(&bytes) {
        Ok(value) => Ok(value),
        Err(JsonFail::Message(detail)) => Err(json_response(
            StatusCode::BAD_REQUEST,
            parse_error_body(&detail),
        )),
        Err(JsonFail::Recursion) => Err(server_error()),
    }
}

/// DRF `ParseError` body: lowercase `detail`, the
/// `JSON parse error - ` prefix, CPython's message.
fn parse_error_body(detail: &str) -> String {
    format!(
        "{{\"detail\":{}}}",
        serde_json::to_string(&format!("{}{detail}", json::JSON_PARSE_PREFIX))
            .expect("json string")
    )
}

/// Python truthiness over a parsed value (`None`/`False`/`0`/`""`/`[]`/`{}`
/// are falsy; everything else is truthy).
fn j_truthy(value: &JVal) -> bool {
    match value {
        JVal::Null => false,
        JVal::Bool(flag) => *flag,
        JVal::Num(number) => !number.is_zero(),
        JVal::Str(text) => !text.is_empty(),
        JVal::Array(items) => !items.is_empty(),
        JVal::Object(map) => !map.is_empty(),
    }
}

/// `request.data.get(key)`: dict lookup — `None` for a missing key;
/// any non-object is Python's `AttributeError` → 500.
fn data_get<'a>(data: &'a JVal, key: &str) -> Result<Option<&'a JVal>, Response> {
    match data {
        JVal::Object(map) => Ok(map.get(key)),
        JVal::Null | JVal::Bool(_) | JVal::Num(_) | JVal::Str(_) | JVal::Array(_) => {
            Err(server_error())
        }
    }
}

/// `(request.data.get(key) or "").strip()`: falsy maps to `""`,
/// strings strip (lossy — every caller stores or compares, never
/// binds to Postgres), truthy non-strings are the source's
/// `AttributeError` → 500.
fn or_empty_stripped(value: Option<&JVal>) -> Result<String, Response> {
    let Some(value) = value else {
        return Ok(String::new());
    };
    if !j_truthy(value) {
        return Ok(String::new());
    }
    match value {
        JVal::Str(text) => Ok(py_strip(&text.to_lossy_string()).to_owned()),
        JVal::Null | JVal::Bool(_) | JVal::Num(_) | JVal::Array(_) | JVal::Object(_) => {
            Err(server_error())
        }
    }
}

/// `str(request.data.get(key) or "")` for the Redis-bound result
/// fields: falsy maps to `""`, truthy values render via Python `str()`
/// (lossy for surrogate-carrying strings — see the module docs); a
/// `str()` recursion failure is Django's 500.
fn py_string(value: Option<&JVal>) -> Result<String, Response> {
    let Some(value) = value else {
        return Ok(String::new());
    };
    if !j_truthy(value) {
        return Ok(String::new());
    }
    json::py_str(value)
        .map(|rendered| rendered.to_lossy_string())
        .map_err(|_| server_error())
}

/// The raw (unstripped) body `workspace` for
/// [`manage_reads::request_workspace_id`]: falsy maps to `None` (the
/// or-chain falls through to the query value), strings pass through,
/// truthy non-strings are the source's `AttributeError` → 500.
fn body_opt_raw(value: Option<&JVal>) -> Result<Option<String>, Response> {
    let Some(value) = value else {
        return Ok(None);
    };
    if !j_truthy(value) {
        return Ok(None);
    }
    match value {
        JVal::Str(text) => Ok(Some(text.to_lossy_string())),
        JVal::Null | JVal::Bool(_) | JVal::Num(_) | JVal::Array(_) | JVal::Object(_) => {
            Err(server_error())
        }
    }
}

// ---------------------------------------------------------------------------
// Gates (rows + scope checks over the merged builders)
// ---------------------------------------------------------------------------

use manage_reads::RunnerGateRow as RunnerGate;

/// The R2 read plus the view gate (`runners.py:442-445`): missing
/// row (or present-but-unviewable) → 404 `not found`. Unlike the
/// manage.rs `get_runner` twin there is NO membership arm — Python's
/// `delete` never calls `_get_runner`, whose `is_workspace_member` →
/// 403 arm is get/patch-only, so a non-member owner still deletes.
/// The member query runs only for a present row; its role feeds the
/// manage gate's admin arm.
async fn get_runner(
    pool: &PgPool,
    user_id: Uuid,
    runner_id: Uuid,
) -> Result<(RunnerGate, Option<i32>), Response> {
    let runner = manage_reads::runner_gate(&opendash_db::pool::sea_orm_connection(pool), runner_id)
        .await
        .map_err(|_| server_error())?;
    let Some(runner) = runner else {
        return Err(not_found());
    };
    let role = workspace_role(pool, runner.workspace_id, user_id).await?;
    let can_view = runner_perm::can_view_runner(&runner_perm::RunnerFacts {
        workspace: WorkspaceId::from(runner.workspace_id.to_string()),
        authenticated: true,
        visibility: i32::from(runner.visibility),
        owned_by_requester: runner.owner_id == user_id,
    });
    if !can_view {
        return Err(not_found());
    }
    Ok((runner, role))
}

/// `can_manage_runner` (`permissions.py:126-137`) over the resolved
/// row: private runners are owner-managed only (the only reachable
/// arm — non-private rows already fail the view gate).
fn can_manage_gate(runner: &RunnerGate, user_id: Uuid, role: Option<i32>) -> bool {
    let workspace = WorkspaceId::from(runner.workspace_id.to_string());
    let scope = TenantScope::new(workspace.clone());
    runner_perm::can_manage_runner(
        &scope,
        &runner_perm::ManageFacts {
            workspace,
            requester: Some(UserId::from(user_id.to_string())),
            visibility: i32::from(runner.visibility),
            owned_by_requester: runner.owner_id == user_id,
            is_workspace_admin: membership::is_workspace_admin(role),
        },
    )
}

use manage_reads::MachineGateRow as MachineGate;

/// The unlocked machine read plus the M4 scope probes
/// (`machine_commands.py:63-73` minus the revoked arm): miss or
/// out-of-scope → 404 `not found`. The delete endpoint
/// (`runners.py:281-283`) runs this same read with no revoked gate
/// (QUIRK-delete-no-revoked-gate).
async fn scope_machine(
    pool: &PgPool,
    user_id: Uuid,
    workspace_id: Uuid,
    machine_id: Uuid,
) -> Result<MachineGate, Response> {
    let db = opendash_db::pool::sea_orm_connection(pool);
    let machine = manage_reads::machine_gate(&db, machine_id)
        .await
        .map_err(|_| server_error())?;
    let Some(machine) = machine else {
        return Err(not_found());
    };
    // `can_view_dev_machine` reduces to the same private-and-owned
    // kernel as the runner check (the kernel covers both).
    let can_view = runner_perm::can_view_runner(&runner_perm::RunnerFacts {
        workspace: WorkspaceId::from(workspace_id.to_string()),
        authenticated: true,
        visibility: i32::from(machine.visibility),
        owned_by_requester: machine.owner_id == user_id,
    });
    if !can_view {
        return Err(not_found());
    }
    let runner_hit =
        manage_reads::machine_scope_runner_exists(&db, machine_id, user_id, workspace_id)
            .await
            .map_err(|_| server_error())?;
    let token_hit =
        manage_reads::machine_scope_token_exists(&db, machine_id, user_id, workspace_id)
            .await
            .map_err(|_| server_error())?;
    if !runner_hit && !token_hit {
        return Err(not_found());
    }
    Ok(machine)
}

/// `_scoped_machine` (`machine_commands.py:63-73`) in full: the scope
/// read above, plus the 409 `dev_machine_revoked` arm the
/// machine-command endpoints carry.
async fn scoped_machine(
    pool: &PgPool,
    user_id: Uuid,
    workspace_id: Uuid,
    machine_id: Uuid,
) -> Result<MachineGate, Response> {
    let machine = scope_machine(pool, user_id, workspace_id, machine_id).await?;
    if machine.revoked_at.is_some() {
        return Err(conflict(DEV_MACHINE_REVOKED_BODY));
    }
    Ok(machine)
}

/// The shared web workspace gate: body-or-query `workspace` (stripped,
/// empty → 400), UUID parse (garbage → 500), membership (non-member →
/// 403).
async fn web_workspace(
    pool: &PgPool,
    user_id: Uuid,
    data: &JVal,
    params: &crate::license::QueryMap,
) -> Result<Uuid, Response> {
    let body_raw = body_opt_raw(data_get(data, "workspace")?)?;
    let query_raw = crate::license::query_last(params, "workspace");
    let picked = manage_reads::request_workspace_id(body_raw.as_deref(), query_raw.as_deref());
    if picked.is_empty() {
        return Err(bad_request(WORKSPACE_REQUIRED_BODY));
    }
    let workspace_id = parse_uuid(&picked)?;
    if !membership::is_workspace_member(workspace_role(pool, workspace_id, user_id).await?) {
        return Err(forbidden());
    }
    Ok(workspace_id)
}

// ---------------------------------------------------------------------------
// Handler-owned SQL (reads no provider owns, spelled from verified twins)
// ---------------------------------------------------------------------------

/// The workspace slug for the create message (`machine_commands.py:105`,
/// `Workspace.objects.filter(pk=ws).first()`). Miss → 404
/// `workspace_not_found`.
async fn fetch_workspace_slug(pool: &PgPool, workspace_id: Uuid) -> Result<String, Response> {
    let slug =
        manage_reads::workspace_slug(&opendash_db::pool::sea_orm_connection(pool), workspace_id)
            .await
            .map_err(|_| server_error())?;
    slug.ok_or_else(|| json_response(StatusCode::NOT_FOUND, WORKSPACE_NOT_FOUND_BODY.to_owned()))
}

/// The project-exists probe (`machine_commands.py:108`). False → 404
/// `project_not_found`.
async fn project_exists(
    pool: &PgPool,
    workspace_id: Uuid,
    identifier: &str,
) -> Result<bool, Response> {
    manage_reads::project_identifier_exists(
        &opendash_db::pool::sea_orm_connection(pool),
        workspace_id,
        identifier,
    )
    .await
    .map_err(|_| server_error())
}

// ---------------------------------------------------------------------------
// Command shapes (pure builders; D13-F6 `machine_commands_consts`)
// ---------------------------------------------------------------------------

/// `_VALID_AGENTS` (`machine_commands.py:56-58`), source order
/// (membership only — Python holds a frozenset).
pub const VALID_AGENTS: &[&str] = &[
    "claude-code",
    "codex",
    "cursor-agent",
    "open-claw",
    "grok",
    "antigravity",
    "muse-code",
];

/// The `agent` default (`machine_commands.py:124`).
pub const DEFAULT_AGENT: &str = "claude-code";

/// `_RESULT_STATUSES` (`machine_commands.py:60`), membership only.
pub const RESULT_STATUSES: &[&str] = &["ok", "error"];

/// The `create_runner` control message (`machine_commands.py:129-140`),
/// keys in source order. The `mid` envelope is added by the D-14
/// `send_to_machine` driver, not here.
#[allow(clippy::too_many_arguments)]
pub fn create_runner_message(
    request_id: &str,
    workspace_slug: &str,
    project: &str,
    pod: &str,
    name: &str,
    working_dir: &str,
    agent: &str,
    model: &str,
    reasoning_effort: &str,
) -> Map<String, Value> {
    let mut message = Map::with_capacity(10);
    message.insert(
        "type".to_string(),
        Value::String("create_runner".to_string()),
    );
    message.insert(
        "request_id".to_string(),
        Value::String(request_id.to_string()),
    );
    message.insert(
        "workspace_slug".to_string(),
        Value::String(workspace_slug.to_string()),
    );
    message.insert("project".to_string(), Value::String(project.to_string()));
    message.insert("pod".to_string(), Value::String(pod.to_string()));
    message.insert("name".to_string(), Value::String(name.to_string()));
    message.insert(
        "working_dir".to_string(),
        Value::String(working_dir.to_string()),
    );
    message.insert("agent".to_string(), Value::String(agent.to_string()));
    message.insert("model".to_string(), Value::String(model.to_string()));
    message.insert(
        "reasoning_effort".to_string(),
        Value::String(reasoning_effort.to_string()),
    );
    message
}

/// The pending marker (`machine_commands.py:150-157`), keys in source
/// order.
pub fn pending_marker(machine_id: &str, requested_at: &str) -> Map<String, Value> {
    let mut marker = Map::with_capacity(3);
    marker.insert("status".to_string(), Value::String("pending".to_string()));
    marker.insert(
        "dev_machine_id".to_string(),
        Value::String(machine_id.to_string()),
    );
    marker.insert(
        "requested_at".to_string(),
        Value::String(requested_at.to_string()),
    );
    marker
}

/// The offline/failed marker overwrites (`machine_commands.py:161-164,
/// 177-180`), keys in source order.
pub fn error_marker(kind: &str, machine_id: &str) -> Map<String, Value> {
    let mut marker = Map::with_capacity(3);
    marker.insert("status".to_string(), Value::String("error".to_string()));
    marker.insert("error".to_string(), Value::String(kind.to_string()));
    marker.insert(
        "dev_machine_id".to_string(),
        Value::String(machine_id.to_string()),
    );
    marker
}

/// The daemon result payload (`machine_commands.py:248-255`), keys in
/// source order. Truncation stays the caller's job (char-based
/// `[:128]` / `[:512]`, the porting-guide trap).
pub fn result_payload(
    status: &str,
    machine_id: &str,
    runner_id: &str,
    runner_name: &str,
    error: &str,
    reported_at: &str,
) -> Map<String, Value> {
    let mut payload = Map::with_capacity(6);
    payload.insert("status".to_string(), Value::String(status.to_string()));
    payload.insert(
        "dev_machine_id".to_string(),
        Value::String(machine_id.to_string()),
    );
    payload.insert(
        "runner_id".to_string(),
        Value::String(runner_id.to_string()),
    );
    payload.insert(
        "runner_name".to_string(),
        Value::String(runner_name.to_string()),
    );
    payload.insert("error".to_string(), Value::String(error.to_string()));
    payload.insert(
        "reported_at".to_string(),
        Value::String(reported_at.to_string()),
    );
    payload
}

/// The marker→machine binding (`machine_commands.py:211,241`):
/// `result.get("dev_machine_id") not in ("", None, str(machine))`
/// 404s. Missing/null/blank passes (QUIRK-binding-blank); any other
/// non-matching value — including non-strings — fails.
pub fn marker_bound_to(marker: &Map<String, Value>, machine_id: &str) -> bool {
    match marker.get("dev_machine_id") {
        None => true,
        Some(Value::Null) => true,
        Some(Value::String(bound)) => bound.is_empty() || bound == machine_id,
        Some(_) => false,
    }
}

/// A stored command result as an object: Python's `.get` on a
/// well-formed non-dict payload is `AttributeError` → 500 (only
/// `None`/corrupt read as unknown, and those never reach here).
pub fn marker_map(result: Value) -> Result<Map<String, Value>, Response> {
    match result {
        Value::Object(map) => Ok(map),
        _ => Err(server_error()),
    }
}

/// The status 200 body (`machine_commands.py:214`):
/// `{"request_id": ..., **result}` with `dev_machine_id` popped —
/// `request_id` first, then the stored keys in stored order, compact.
pub fn status_body(request_id: &Uuid, result: Map<String, Value>) -> String {
    let mut body = Map::with_capacity(result.len() + 1);
    body.insert(
        "request_id".to_string(),
        Value::String(request_id.to_string()),
    );
    for (key, value) in result {
        if key != "dev_machine_id" {
            body.insert(key, value);
        }
    }
    serde_json::to_string(&Value::Object(body)).expect("status body renders")
}

// ---------------------------------------------------------------------------
// Pool pubsub (the create endpoint's `send_to_machine`)
// ---------------------------------------------------------------------------

/// A pool-backed [`PubsubStore`](PubsubStore): SQL on pool checkouts,
/// Redis on the shared client. Serves the create endpoint's
/// `send_to_machine` (the delete frames/close moved with the store to
/// the jobs revoke service, which carries its own copy).
struct PoolPubsub<'a> {
    pool: &'a PgPool,
    redis: Option<&'a redis::Client>,
    runner: &'a opendash_db::config::RunnerSettings,
}

#[allow(async_fn_in_trait)]
impl PubsubStore for PoolPubsub<'_> {
    async fn enqueue_for_runner(
        &self,
        runner_id: Uuid,
        message: &Map<String, Value>,
    ) -> Result<Option<String>, OutboxError> {
        runner_outbox::enqueue_for_runner(self.redis, self.pool, self.runner, runner_id, message)
            .await
    }

    async fn enqueue_for_machine(
        &self,
        dev_machine_id: Uuid,
        message: &Map<String, Value>,
    ) -> Result<Option<String>, MachineOutboxError> {
        machine_outbox::enqueue_for_machine(
            self.redis,
            self.pool,
            self.runner,
            dev_machine_id,
            message,
        )
        .await
    }

    async fn active_runner_sessions(
        &self,
        runner_id: Uuid,
    ) -> Result<Vec<RunnerSession>, OutboxError> {
        pubsub_svc::active_runner_sessions(
            &opendash_db::pool::sea_orm_connection(self.pool),
            runner_id,
        )
        .await
        .map_err(|error| OutboxError::from(opendash_db::orm_tx::into_sqlx(error)))
    }

    async fn revoke_runner_session(
        &self,
        session_id: Uuid,
        reason: &str,
    ) -> Result<(), OutboxError> {
        opendash_services::domain::tokens::revoke_runner_session(
            &opendash_db::pool::sea_orm_connection(self.pool),
            session_id,
            Utc::now(),
            reason,
        )
        .await
        .map_err(OutboxError::from)
    }

    async fn clear_session_marker(&self, session_id: Uuid) -> Result<(), OutboxError> {
        runner_outbox::clear_session_marker(self.redis, &session_id.to_string()).await
    }

    async fn publish_session_eviction(
        &self,
        runner_id: Uuid,
        old_session_id: Uuid,
        new_session_id: &str,
    ) -> Result<(), OutboxError> {
        runner_outbox::publish_session_eviction(
            self.redis,
            &runner_id.to_string(),
            Some(&old_session_id.to_string()),
            new_session_id,
        )
        .await
    }
}

// ---------------------------------------------------------------------------
// Post-commit drain (Python's per-site `on_commit` isolation)
// ---------------------------------------------------------------------------

/// Enqueue one task message onto the Postgres-backed queue (`rust_job_queue`),
/// the `run_endpoints` `emit_celery` shape without the broker. Enqueue errors
/// propagate to the caller, which logs them — every emit site is isolated in
/// Python.
async fn emit_celery(pool: &PgPool, task: &str, args: Vec<Value>) -> Result<(), String> {
    let message = opendash_jobs::TaskMessage::new(task, args, Map::new());
    let job = opendash_jobs::queue::NewJob::new(
        message.task.clone(),
        Value::Array(message.args.clone()),
        Value::Object(message.kwargs.clone()),
    );
    opendash_jobs::queue::enqueue(pool, &job)
        .await
        .map(|_| ())
        .map_err(|error| error.to_string())
}

/// The revoke runtime facts: the pool, the api-owned Redis client,
/// and runner settings. Frames and close escape on the pool (see the
/// jobs module docs).
fn revoke_ctx(pool: &PgPool, state: &AppState) -> RevokeCtx {
    RevokeCtx {
        pool: pool.clone(),
        redis: client_from_settings(state.settings()),
        runner: state.settings().runner.clone(),
        atomic_effects: false,
    }
}

/// Fire one collected delete bundle in registration order: terminal
/// publishes (isolated each, direct queue emit), inline applies
/// (isolated each), handoffs (isolated each, swallowed after the
/// failure log), drains and cleanup propagating.
async fn fire_delete_bundle(
    pool: &PgPool,
    state: &AppState,
    ports: &LivePorts,
    ctx: &RevokeCtx,
    bundle: RevokeBundle,
    terminal_created_by: Option<Uuid>,
) -> Result<(), Response> {
    fire_revoke_bundle(
        ctx,
        bundle,
        |run_id| async move {
            if let Err(error) = emit_celery(
                pool,
                finalize_kernel::TERMINAL_EFFECTS_TASK,
                vec![Value::String(run_id.to_string())],
            )
            .await
            {
                tracing::error!(
                    run_id = %run_id,
                    error = %error,
                    "failed to publish terminal effects for run",
                );
            }
        },
        |run_id| async move {
            if let Err(error) =
                execute_terminal_effects(pool, ports, run_id, terminal_created_by).await
            {
                tracing::error!(
                    run_id = %run_id,
                    error = ?error,
                    "failed to apply terminal effects for run",
                );
            }
        },
        |runner_id, run_id| async move {
            if let Err(error) = ports
                .complete_project_move_handoff(run_id, terminal_created_by)
                .await
            {
                tracing::error!(
                    error = ?error,
                    "{}",
                    revoke::handoff_failure_log(&runner_id, &run_id),
                );
            }
        },
        // §13.1: the ticking-issue bounce for a lost runner.
        |issue_id, runner_name, reason, triggered_by| async move {
            let name = runner_name.unwrap_or_else(|| "the dedicated runner".to_owned());
            let now = Utc::now();
            match crate::v1_work_items::handlers_actions::dispatch_deps_for_ids(
                state,
                pool,
                Uuid::nil(),
                issue_id,
                now.timestamp(),
            )
            .await
            {
                Ok((deps, _)) => {
                    if let Err(error) =
                        opendash_jobs::orchestration::bounce_issue_no_eligible_runner(
                            pool,
                            deps,
                            now,
                            0.0,
                            issue_id,
                            &triggered_by,
                            &reason,
                            &name,
                            false,
                        )
                        .await
                    {
                        tracing::error!(%error, %issue_id, "dedicated-runner bounce failed");
                    }
                }
                Err(_) => {
                    tracing::error!(%issue_id, "dedicated-runner bounce: dispatch deps failed");
                }
            }
        },
        // §13.1 `fall_back` step 2: recreate in the default pod.
        |issue_id, _pod_id, trigger, creator| async move {
            let now = Utc::now();
            match crate::v1_work_items::handlers_actions::dispatch_deps_for_ids(
                state,
                pool,
                creator.unwrap_or(Uuid::nil()),
                issue_id,
                now.timestamp(),
            )
            .await
            {
                Ok((deps, matcher)) => {
                    if let Err(error) = opendash_jobs::orchestration::dispatch_continuation_run(
                        pool, deps, &matcher, now, 0.0, issue_id, &trigger, creator, false, false,
                    )
                    .await
                    {
                        tracing::error!(%error, %issue_id, "dedicated-runner recreate failed");
                    }
                }
                Err(_) => {
                    tracing::error!(%issue_id, "dedicated-runner recreate: dispatch deps failed");
                }
            }
        },
    )
    .await
    .map_err(|_| server_error())
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

/// `DELETE /api/runners/<runner_id>/` (`runners.py:427-452`): view /
/// manage gates, `purge_local` parse, the `delete_runner` service, 204.
/// `request.data` is never touched — only the query flag is parsed. A
/// non-canonical segment falls through to Django (which renders its
/// own 404) before auth runs.
pub async fn runner_delete(
    State(state): State<AppState>,
    extension: Option<Extension<SessionHandle>>,
    Path(raw_id): Path<String>,
    Query(params): Query<crate::license::QueryMap>,
    req: Request,
) -> Response {
    let Some(runner_id) = strict_uuid(&raw_id) else {
        return crate::edge::proxy(State(state.clone()), req).await;
    };
    let (pool, user_id) = match web_actor(&state, extension).await {
        Ok(preamble) => preamble,
        Err(response) => return response,
    };
    let (runner, role) = match get_runner(&pool, user_id, runner_id).await {
        Ok(hit) => hit,
        Err(response) => return response,
    };
    if !can_manage_gate(&runner, user_id, role) {
        return forbidden();
    }
    let purge = match opendash_services::runner_enroll::purge::parse_purge_local(
        crate::license::query_last(&params, "purge_local").as_deref(),
        true,
    ) {
        Ok(purge) => purge,
        Err(_) => return bad_request(&purge_flag_body()),
    };
    let ctx = revoke_ctx(&pool, &state);
    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(_) => return server_error(),
    };
    let bundle = match revoke(
        &ctx,
        &mut tx,
        RevokeScope::DeleteRunner {
            runner_id: runner.id,
            revoked_at: runner.revoked_at,
            purge_local: purge,
            now: now_micros(),
        },
    )
    .await
    {
        // Frame/enqueue warnings Python logs (`pubsub.py`
        // `logger.warning`/`logger.exception`, `models.py`
        // unknown-reason warning).
        Ok(collected) => {
            for warning in &collected.warnings {
                tracing::warn!(warning = %warning, "delete_runner driver warning");
            }
            collected.bundle
        }
        Err(_) => return server_error(),
    };
    if tx.commit().await.is_err() {
        return server_error();
    }
    // Web request: the crum user is the requester.
    let terminal_created_by = Some(user_id);
    let ports = LivePorts::new(pool.clone(), &state);
    if let Err(response) =
        fire_delete_bundle(&pool, &state, &ports, &ctx, bundle, terminal_created_by).await
    {
        return response;
    }
    StatusCode::NO_CONTENT.into_response()
}

/// `DELETE /api/runners/dev-machines/<machine_id>/`
/// (`runners.py:249-286`): workspace gate, scope check, `purge_local`
/// parse, the `delete_dev_machine` service, 204. The workspace id
/// reads body-first (so the body parses even on this DELETE).
pub async fn machine_delete(
    State(state): State<AppState>,
    extension: Option<Extension<SessionHandle>>,
    Path(raw_id): Path<String>,
    Query(params): Query<crate::license::QueryMap>,
    req: Request,
) -> Response {
    let Some(machine_id) = strict_uuid(&raw_id) else {
        return crate::edge::proxy(State(state.clone()), req).await;
    };
    let (pool, user_id) = match web_actor(&state, extension).await {
        Ok(preamble) => preamble,
        Err(response) => return response,
    };
    let data = match read_request_data(&state, req).await {
        Ok(data) => data,
        Err(response) => return response,
    };
    let workspace_id = match web_workspace(&pool, user_id, &data, &params).await {
        Ok(workspace_id) => workspace_id,
        Err(response) => return response,
    };
    let purge = match opendash_services::runner_enroll::purge::parse_purge_local(
        crate::license::query_last(&params, "purge_local").as_deref(),
        true,
    ) {
        Ok(purge) => purge,
        Err(_) => return bad_request(&purge_flag_body()),
    };
    // No revoked gate here (QUIRK-delete-no-revoked-gate).
    let machine = match scope_machine(&pool, user_id, workspace_id, machine_id).await {
        Ok(machine) => machine,
        Err(response) => return response,
    };
    let ctx = revoke_ctx(&pool, &state);
    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(_) => return server_error(),
    };
    let bundle = match revoke(
        &ctx,
        &mut tx,
        RevokeScope::DeleteMachine {
            machine_id: machine.id,
            purge_local: purge,
            now: now_micros(),
        },
    )
    .await
    {
        // Frame/enqueue warnings Python logs (same provenance as
        // the runner-delete arm above).
        Ok(collected) => {
            for warning in &collected.warnings {
                tracing::warn!(warning = %warning, "delete_dev_machine driver warning");
            }
            collected.bundle
        }
        Err(_) => return server_error(),
    };
    if tx.commit().await.is_err() {
        return server_error();
    }
    // Web request: the crum user is the requester.
    let terminal_created_by = Some(user_id);
    let ports = LivePorts::new(pool.clone(), &state);
    if let Err(response) =
        fire_delete_bundle(&pool, &state, &ports, &ctx, bundle, terminal_created_by).await
    {
        return response;
    }
    StatusCode::NO_CONTENT.into_response()
}

/// `POST /api/runners/dev-machines/<machine_id>/create-runner/`
/// (`machine_commands.py:76-186`): workspace gate, scope check,
/// project/agent/name validation, pending marker, `send_to_machine`
/// with the 409/503 arms, 202 `request_id`.
pub async fn machine_create_runner(
    State(state): State<AppState>,
    extension: Option<Extension<SessionHandle>>,
    Path(raw_id): Path<String>,
    Query(params): Query<crate::license::QueryMap>,
    req: Request,
) -> Response {
    let Some(machine_id) = strict_uuid(&raw_id) else {
        return crate::edge::proxy(State(state.clone()), req).await;
    };
    let (pool, user_id) = match web_actor(&state, extension).await {
        Ok(preamble) => preamble,
        Err(response) => return response,
    };
    let data = match read_request_data(&state, req).await {
        Ok(data) => data,
        Err(response) => return response,
    };
    let workspace_id = match web_workspace(&pool, user_id, &data, &params).await {
        Ok(workspace_id) => workspace_id,
        Err(response) => return response,
    };
    let machine = match scoped_machine(&pool, user_id, workspace_id, machine_id).await {
        Ok(machine) => machine,
        Err(response) => return response,
    };
    let project = match or_empty_stripped(match data_get(&data, "project") {
        Ok(project) => project,
        Err(response) => return response,
    }) {
        Ok(project) => project,
        Err(response) => return response,
    };
    if project.is_empty() {
        return bad_request(PROJECT_REQUIRED_BODY);
    }
    let workspace_slug = match fetch_workspace_slug(&pool, workspace_id).await {
        Ok(slug) => slug,
        Err(response) => return response,
    };
    match project_exists(&pool, workspace_id, &project).await {
        Ok(true) => {}
        Ok(false) => {
            return json_response(StatusCode::NOT_FOUND, PROJECT_NOT_FOUND_BODY.to_owned());
        }
        Err(response) => return response,
    }
    let name_raw = match or_empty_stripped(match data_get(&data, "name") {
        Ok(name) => name,
        Err(response) => return response,
    }) {
        Ok(name) => name,
        Err(response) => return response,
    };
    let name =
        opendash_services::runner_enroll::queries::catalog_reads::truncate_chars(&name_raw, 128);
    if !name.is_empty() && !shapes::runner_name_is_valid(&name) {
        return bad_request(&invalid_runner_name_body());
    }
    let agent_raw = match or_empty_stripped(match data_get(&data, "agent") {
        Ok(agent) => agent,
        Err(response) => return response,
    }) {
        Ok(agent) => agent,
        Err(response) => return response,
    };
    let agent = if agent_raw.is_empty() {
        DEFAULT_AGENT.to_string()
    } else {
        agent_raw
    };
    if !VALID_AGENTS.contains(&agent.as_str()) {
        return bad_request(INVALID_AGENT_BODY);
    }
    // `pod` is NOT validated (QUIRK-pod-passthrough).
    let pod = match or_empty_stripped(match data_get(&data, "pod") {
        Ok(pod) => pod,
        Err(response) => return response,
    }) {
        Ok(pod) => pod,
        Err(response) => return response,
    };
    let working_dir = match or_empty_stripped(match data_get(&data, "working_dir") {
        Ok(working_dir) => working_dir,
        Err(response) => return response,
    }) {
        Ok(working_dir) => working_dir,
        Err(response) => return response,
    };
    let model = match or_empty_stripped(match data_get(&data, "model") {
        Ok(model) => model,
        Err(response) => return response,
    }) {
        Ok(model) => model,
        Err(response) => return response,
    };
    let reasoning_effort = match or_empty_stripped(match data_get(&data, "reasoning_effort") {
        Ok(reasoning_effort) => reasoning_effort,
        Err(response) => return response,
    }) {
        Ok(reasoning_effort) => reasoning_effort,
        Err(response) => return response,
    };
    let request_id = Uuid::new_v4();
    let machine_id_str = machine.id.to_string();
    let message = create_runner_message(
        &request_id.to_string(),
        &workspace_slug,
        &project,
        &pod,
        &name,
        &working_dir,
        &agent,
        &model,
        &reasoning_effort,
    );
    let redis = client_from_settings(state.settings());
    let pending = pending_marker(&machine_id_str, &django_isoformat(now_micros()));
    if machine_outbox::set_command_result(redis.as_ref(), &request_id.to_string(), &pending)
        .await
        .is_err()
    {
        return server_error();
    }
    let shared = PoolPubsub {
        pool: &pool,
        redis: redis.as_ref(),
        runner: &state.settings().runner,
    };
    let delivered = match pubsub_svc::send_to_machine(&shared, machine.id, &message).await {
        Err(MachineOutboxError::MachineOffline { .. }) => {
            let marker = error_marker("machine_offline", &machine_id_str);
            if machine_outbox::set_command_result(redis.as_ref(), &request_id.to_string(), &marker)
                .await
                .is_err()
            {
                return server_error();
            }
            return conflict(MACHINE_OFFLINE_BODY);
        }
        Ok(delivered) => delivered,
        Err(other) => {
            // QUIRK-offline-None: a generic failure logs and falls into
            // the `None` arm below (503), exactly like the source's
            // `except Exception: delivered = None`.
            tracing::error!(
                machine_id = %machine_id_str,
                error = %other,
                "create_runner enqueue failed",
            );
            None
        }
    };
    if delivered.is_none() {
        let marker = error_marker("delivery_failed", &machine_id_str);
        if machine_outbox::set_command_result(redis.as_ref(), &request_id.to_string(), &marker)
            .await
            .is_err()
        {
            return server_error();
        }
        return unavailable(DELIVERY_FAILED_BODY);
    }
    json_response(
        StatusCode::ACCEPTED,
        format!("{{\"request_id\":\"{request_id}\"}}"),
    )
}

/// `GET /api/runners/dev-machines/<machine_id>/create-runner/<request_id>/`
/// (`machine_commands.py:189-214`): workspace gate, scope check, the
/// bound status read, 200. The workspace id reads body-first, so the
/// (usually absent) GET body parses too.
pub async fn machine_create_runner_status(
    State(state): State<AppState>,
    extension: Option<Extension<SessionHandle>>,
    Path((raw_mid, raw_rid)): Path<(String, String)>,
    Query(params): Query<crate::license::QueryMap>,
    req: Request,
) -> Response {
    let (Some(machine_id), Some(request_id)) = (strict_uuid(&raw_mid), strict_uuid(&raw_rid))
    else {
        return crate::edge::proxy(State(state.clone()), req).await;
    };
    let (pool, user_id) = match web_actor(&state, extension).await {
        Ok(preamble) => preamble,
        Err(response) => return response,
    };
    let data = match read_request_data(&state, req).await {
        Ok(data) => data,
        Err(response) => return response,
    };
    let workspace_id = match web_workspace(&pool, user_id, &data, &params).await {
        Ok(workspace_id) => workspace_id,
        Err(response) => return response,
    };
    match scoped_machine(&pool, user_id, workspace_id, machine_id).await {
        Ok(_) => {}
        Err(response) => return response,
    }
    let redis = client_from_settings(state.settings());
    let stored =
        match machine_outbox::get_command_result(redis.as_ref(), &request_id.to_string()).await {
            Ok(stored) => stored,
            Err(_) => return server_error(),
        };
    let Some(stored) = stored else {
        return json_response(StatusCode::NOT_FOUND, UNKNOWN_REQUEST_BODY.to_owned());
    };
    let marker = match marker_map(stored) {
        Ok(marker) => marker,
        Err(response) => return response,
    };
    // Bound against the URL machine id (the source compares
    // `str(machine_id)` — the kwarg, not the row).
    if !marker_bound_to(&marker, &machine_id.to_string()) {
        return json_response(StatusCode::NOT_FOUND, UNKNOWN_REQUEST_BODY.to_owned());
    }
    json_response(StatusCode::OK, status_body(&request_id, marker))
}

/// `_auth_dev_machine` (`machine_sessions.py:54-66`) as data (the
/// machine.rs precedent): the URL machine id iff the presented token
/// is bound to it, else `None`.
fn authed_machine_id(auth: Option<&MachineAuth>, url_id: Uuid) -> Option<Uuid> {
    match auth {
        Some(auth) if auth.token.dev_machine_id == Some(url_id) => Some(url_id),
        _ => None,
    }
}

fn dev_machine_mismatch() -> Response {
    let denial = dev_machine_mismatch_drf();
    let status = StatusCode::from_u16(denial.status).unwrap_or(StatusCode::FORBIDDEN);
    json_response(status, denial.body)
}

/// `POST /api/v1/runner/dev-machines/<mid>/commands/<rid>/result/`
/// (`machine_commands.py:217-257`): machine-token auth plus the
/// `_auth_dev_machine` binding, the pending-marker binding, the status
/// allow-list, the result write, 204. The body parses only after both
/// guards — an unknown marker beats a malformed body.
pub async fn machine_command_result(
    State(state): State<AppState>,
    Path((raw_mid, raw_rid)): Path<(String, String)>,
    headers: HeaderMap,
    req: Request,
) -> Response {
    let (Some(dev_machine_id), Some(request_id)) = (strict_uuid(&raw_mid), strict_uuid(&raw_rid))
    else {
        return crate::edge::proxy(State(state.clone()), req).await;
    };
    let pool = match pool_of(&state) {
        Ok(pool) => pool.clone(),
        Err(response) => return response,
    };
    let secret = state.settings().secret_key.clone();
    let auth =
        match authenticate_machine_token(&pool, secret.as_bytes(), &headers, ALLOW_POST).await {
            Ok(auth) => auth,
            // The D-13 denial already renders the byte-correct DRF 401
            // (lowercase `detail` + `Bearer` challenge + this view's `Allow`);
            // pass it through.
            Err(response) => return response,
        };
    if authed_machine_id(auth.as_ref(), dev_machine_id).is_none() {
        return dev_machine_mismatch();
    }
    let redis = client_from_settings(state.settings());
    let stored =
        match machine_outbox::get_command_result(redis.as_ref(), &request_id.to_string()).await {
            Ok(stored) => stored,
            Err(_) => return server_error(),
        };
    let Some(stored) = stored else {
        return json_response(StatusCode::NOT_FOUND, UNKNOWN_REQUEST_BODY.to_owned());
    };
    let marker = match marker_map(stored) {
        Ok(marker) => marker,
        Err(response) => return response,
    };
    if !marker_bound_to(&marker, &dev_machine_id.to_string()) {
        return json_response(StatusCode::NOT_FOUND, UNKNOWN_REQUEST_BODY.to_owned());
    }
    let data = match read_request_data(&state, req).await {
        Ok(data) => data,
        Err(response) => return response,
    };
    let status = match py_string(match data_get(&data, "status") {
        Ok(status) => status,
        Err(response) => return response,
    }) {
        Ok(status) => status,
        Err(response) => return response,
    };
    if !RESULT_STATUSES.contains(&status.as_str()) {
        return bad_request(INVALID_STATUS_BODY);
    }
    let runner_id = match py_string(match data_get(&data, "runner_id") {
        Ok(runner_id) => runner_id,
        Err(response) => return response,
    }) {
        Ok(runner_id) => runner_id,
        Err(response) => return response,
    };
    let runner_name_raw = match py_string(match data_get(&data, "runner_name") {
        Ok(runner_name) => runner_name,
        Err(response) => return response,
    }) {
        Ok(runner_name) => runner_name,
        Err(response) => return response,
    };
    let error_raw = match py_string(match data_get(&data, "error") {
        Ok(error) => error,
        Err(response) => return response,
    }) {
        Ok(error) => error,
        Err(response) => return response,
    };
    let runner_name = opendash_services::runner_enroll::queries::catalog_reads::truncate_chars(
        &runner_name_raw,
        128,
    );
    let error =
        opendash_services::runner_enroll::queries::catalog_reads::truncate_chars(&error_raw, 512);
    let payload = result_payload(
        &status,
        &dev_machine_id.to_string(),
        &runner_id,
        &runner_name,
        &error,
        &django_isoformat(now_micros()),
    );
    if machine_outbox::set_command_result(redis.as_ref(), &request_id.to_string(), &payload)
        .await
        .is_err()
    {
        return server_error();
    }
    StatusCode::NO_CONTENT.into_response()
}

// ---------------------------------------------------------------------------
// Runner reconfigure (edit a runner's local settings through its machine)
// ---------------------------------------------------------------------------

/// A reconfigure field that is present but not a string.
pub const INVALID_FIELD_BODY: &str = r#"{"error":"invalid_field"}"#;
/// `reasoning_effort` outside [`REASONING_EFFORTS`].
pub const INVALID_REASONING_EFFORT_BODY: &str = r#"{"error":"invalid_reasoning_effort"}"#;
/// The runner is revoked: there is no live daemon block to change.
pub const RECONFIGURE_REVOKED_BODY: &str = r#"{"error":"runner_revoked"}"#;
/// A legacy enrollment with no dev machine: no control channel reaches it.
pub const NO_DEV_MACHINE_BODY: &str = r#"{"error":"no_dev_machine"}"#;
/// The Open Dash Agent's settings come from Open Dash, not the runner block.
pub const OPENDASH_AGENT_NOT_EDITABLE_BODY: &str = r#"{"error":"opendash_agent_not_editable"}"#;
/// A run is in flight or queued for the runner.
pub const RECONFIGURE_BUSY_BODY: &str = r#"{"error":"runner_busy"}"#;

/// Every reasoning-effort tier some agent accepts (Codex's and Muse Code's,
/// see `runner_models::guards`); `""` clears back to the model default. The
/// body need not name the agent, so the daemon re-checks the tier against
/// the runner's agent and drops one that agent does not accept.
pub const REASONING_EFFORTS: &[&str] = &crate::runner_models::guards::KNOWN_EFFORTS;

/// The daemon-side settings a reconfigure may change. Absent means
/// unchanged; `model` / `reasoning_effort` `""` means the agent default.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RunnerReconfigure {
    pub working_dir: Option<String>,
    pub agent: Option<String>,
    pub model: Option<String>,
    pub reasoning_effort: Option<String>,
}

impl RunnerReconfigure {
    pub fn is_empty(&self) -> bool {
        self.working_dir.is_none()
            && self.agent.is_none()
            && self.model.is_none()
            && self.reasoning_effort.is_none()
    }
}

/// The `reconfigure_runner` control message. Only the changed settings
/// are sent; `name` always carries the cloud's current name so the
/// daemon's local block follows a rename made through PATCH.
pub fn reconfigure_runner_message(
    request_id: &str,
    runner_id: &str,
    name: &str,
    changes: &RunnerReconfigure,
) -> Map<String, Value> {
    let mut message = Map::with_capacity(7);
    message.insert(
        "type".to_string(),
        Value::String("reconfigure_runner".to_string()),
    );
    message.insert(
        "request_id".to_string(),
        Value::String(request_id.to_string()),
    );
    message.insert(
        "runner_id".to_string(),
        Value::String(runner_id.to_string()),
    );
    message.insert("name".to_string(), Value::String(name.to_string()));
    let fields = [
        ("working_dir", &changes.working_dir),
        ("agent", &changes.agent),
        ("model", &changes.model),
        ("reasoning_effort", &changes.reasoning_effort),
    ];
    for (key, value) in fields {
        if let Some(value) = value {
            message.insert(key.to_string(), Value::String(value.clone()));
        }
    }
    message
}

/// A reconfigure field: missing or `null` is "unchanged", a string is
/// stripped, anything else is a 400.
fn reconfigure_field(data: &JVal, key: &str) -> Result<Option<String>, Response> {
    match data_get(data, key)? {
        None | Some(JVal::Null) => Ok(None),
        Some(JVal::Str(text)) => Ok(Some(py_strip(&text.to_lossy_string()).to_owned())),
        Some(_) => Err(bad_request(INVALID_FIELD_BODY)),
    }
}

/// Validate the body into a [`RunnerReconfigure`]. A blank `working_dir`
/// or `agent` is "unchanged" (neither has a default to fall back to). An
/// empty result only syncs the runner's name to its machine.
pub fn parse_reconfigure(data: &JVal) -> Result<RunnerReconfigure, Response> {
    let blank_is_none = |value: Option<String>| value.filter(|v| !v.is_empty());
    let working_dir = blank_is_none(reconfigure_field(data, "working_dir")?).map(|dir| {
        opendash_services::runner_enroll::queries::catalog_reads::truncate_chars(&dir, 1024)
    });
    let agent = blank_is_none(reconfigure_field(data, "agent")?);
    if agent
        .as_deref()
        .is_some_and(|agent| !VALID_AGENTS.contains(&agent))
    {
        return Err(bad_request(INVALID_AGENT_BODY));
    }
    let model = reconfigure_field(data, "model")?.map(|model| {
        opendash_services::runner_enroll::queries::catalog_reads::truncate_chars(&model, 128)
    });
    let reasoning_effort = reconfigure_field(data, "reasoning_effort")?;
    if reasoning_effort
        .as_deref()
        .is_some_and(|effort| !effort.is_empty() && !REASONING_EFFORTS.contains(&effort))
    {
        return Err(bad_request(INVALID_REASONING_EFFORT_BODY));
    }
    let changes = RunnerReconfigure {
        working_dir,
        agent,
        model,
        reasoning_effort,
    };
    // An empty body is valid: it pushes the cloud's current name to the
    // machine (the message always carries it), so a rename made through
    // PATCH reaches the daemon's local block.
    Ok(changes)
}

/// The columns a reconfigure needs beyond the gate row.
struct ReconfigureTarget {
    name: String,
    provisioning: String,
    dev_machine_id: Option<Uuid>,
    /// The agent the runner reports through its `agent:<kind>` capability,
    /// in `--agent` spelling (`muse-code`); `None` for a daemon too old to
    /// report one.
    agent: Option<String>,
}

/// The `--agent` spelling of the runner's `agent:<kind>` capability. The
/// column is an array of strings or, on older rows, an object keyed by
/// capability (the same two shapes `machine_identity` reads).
fn reported_agent(capabilities: &serde_json::Value) -> Option<String> {
    let kind = match capabilities {
        serde_json::Value::Array(caps) => caps
            .iter()
            .find_map(|cap| cap.as_str()?.strip_prefix("agent:")),
        serde_json::Value::Object(map) => map.keys().find_map(|key| key.strip_prefix("agent:")),
        _ => None,
    }?;
    let kind = kind.trim();
    (!kind.is_empty()).then(|| kind.replace('_', "-"))
}

/// Whether `effort` is a tier the agent the runner will run accepts: the
/// body's new `agent` when it switches, else the runner's reported agent.
/// An unknown agent (old daemon) falls back to the union; the daemon
/// re-checks either way.
fn effort_fits_agent(changes: &RunnerReconfigure, reported: Option<&str>) -> bool {
    let Some(effort) = changes
        .reasoning_effort
        .as_deref()
        .filter(|e| !e.is_empty())
    else {
        return true;
    };
    let agent = changes.agent.as_deref().or(reported);
    crate::runner_models::guards::is_effort_for_agent(agent, effort)
}

async fn reconfigure_target(pool: &PgPool, runner_id: Uuid) -> Result<ReconfigureTarget, Response> {
    use opendash_db::entity::runner;
    use sea_orm::EntityTrait;
    let row = runner::Entity::find_by_id(runner_id)
        .one(&opendash_db::pool::sea_orm_connection(pool))
        .await
        .map_err(|_| server_error())?
        .ok_or_else(not_found)?;
    Ok(ReconfigureTarget {
        name: row.name,
        provisioning: row.provisioning,
        dev_machine_id: row.dev_machine_id,
        agent: reported_agent(&row.capabilities),
    })
}

/// `POST /api/runners/<runner_id>/reconfigure/`: change a runner's
/// working dir, agent, model or reasoning effort. These live only in the
/// daemon's `config.toml`, so the change is sent to the runner's machine
/// over its control channel and answered asynchronously: 202 with a
/// `request_id` to poll at `GET .../reconfigure/<request_id>/`. The
/// project is never changeable. Refused (409) while the machine is
/// offline or the runner is busy, revoked or machine-less; the Open Dash
/// Agent's settings are not editable here (400).
pub async fn runner_reconfigure(
    State(state): State<AppState>,
    extension: Option<Extension<SessionHandle>>,
    Path(raw_id): Path<String>,
    req: Request,
) -> Response {
    let Some(runner_id) = strict_uuid(&raw_id) else {
        return crate::edge::proxy(State(state.clone()), req).await;
    };
    let (pool, user_id) = match web_actor(&state, extension).await {
        Ok(preamble) => preamble,
        Err(response) => return response,
    };
    let (gate, role) = match get_runner(&pool, user_id, runner_id).await {
        Ok(hit) => hit,
        Err(response) => return response,
    };
    if !can_manage_gate(&gate, user_id, role) {
        return forbidden();
    }
    if gate.revoked_at.is_some() {
        return conflict(RECONFIGURE_REVOKED_BODY);
    }
    let data = match read_request_data(&state, req).await {
        Ok(data) => data,
        Err(response) => return response,
    };
    let changes = match parse_reconfigure(&data) {
        Ok(changes) => changes,
        Err(response) => return response,
    };
    let target = match reconfigure_target(&pool, runner_id).await {
        Ok(target) => target,
        Err(response) => return response,
    };
    if target.provisioning == "desktop_bundled" {
        return bad_request(OPENDASH_AGENT_NOT_EDITABLE_BODY);
    }
    if !effort_fits_agent(&changes, target.agent.as_deref()) {
        return bad_request(INVALID_REASONING_EFFORT_BODY);
    }
    let Some(machine_id) = target.dev_machine_id else {
        return conflict(NO_DEV_MACHINE_BODY);
    };
    match manage_reads::runner_is_busy(&opendash_db::pool::sea_orm_connection(&pool), runner_id)
        .await
    {
        Ok(false) => {}
        Ok(true) => return conflict(RECONFIGURE_BUSY_BODY),
        Err(_) => return server_error(),
    }
    let request_id = Uuid::new_v4();
    let machine_id_str = machine_id.to_string();
    let message = reconfigure_runner_message(
        &request_id.to_string(),
        &runner_id.to_string(),
        &target.name,
        &changes,
    );
    let redis = client_from_settings(state.settings());
    let pending = pending_marker(&machine_id_str, &django_isoformat(now_micros()));
    if machine_outbox::set_command_result(redis.as_ref(), &request_id.to_string(), &pending)
        .await
        .is_err()
    {
        return server_error();
    }
    let shared = PoolPubsub {
        pool: &pool,
        redis: redis.as_ref(),
        runner: &state.settings().runner,
    };
    let delivered = match pubsub_svc::send_to_machine(&shared, machine_id, &message).await {
        Err(MachineOutboxError::MachineOffline { .. }) => {
            let marker = error_marker("machine_offline", &machine_id_str);
            if machine_outbox::set_command_result(redis.as_ref(), &request_id.to_string(), &marker)
                .await
                .is_err()
            {
                return server_error();
            }
            return conflict(MACHINE_OFFLINE_BODY);
        }
        Ok(delivered) => delivered,
        Err(other) => {
            tracing::error!(
                machine_id = %machine_id_str,
                error = %other,
                "reconfigure_runner enqueue failed",
            );
            None
        }
    };
    if delivered.is_none() {
        let marker = error_marker("delivery_failed", &machine_id_str);
        if machine_outbox::set_command_result(redis.as_ref(), &request_id.to_string(), &marker)
            .await
            .is_err()
        {
            return server_error();
        }
        return unavailable(DELIVERY_FAILED_BODY);
    }
    json_response(
        StatusCode::ACCEPTED,
        format!("{{\"request_id\":\"{request_id}\"}}"),
    )
}

/// `GET /api/runners/<runner_id>/reconfigure/<request_id>/`: the
/// command's marker (`pending`, then the daemon's `ok` / `error`), bound
/// to the runner's machine. Anyone who can view the runner may read it.
pub async fn runner_reconfigure_status(
    State(state): State<AppState>,
    extension: Option<Extension<SessionHandle>>,
    Path((raw_id, raw_rid)): Path<(String, String)>,
    req: Request,
) -> Response {
    let (Some(runner_id), Some(request_id)) = (strict_uuid(&raw_id), strict_uuid(&raw_rid)) else {
        return crate::edge::proxy(State(state.clone()), req).await;
    };
    let (pool, user_id) = match web_actor(&state, extension).await {
        Ok(preamble) => preamble,
        Err(response) => return response,
    };
    if let Err(response) = get_runner(&pool, user_id, runner_id).await {
        return response;
    }
    let target = match reconfigure_target(&pool, runner_id).await {
        Ok(target) => target,
        Err(response) => return response,
    };
    let Some(machine_id) = target.dev_machine_id else {
        return json_response(StatusCode::NOT_FOUND, UNKNOWN_REQUEST_BODY.to_owned());
    };
    let redis = client_from_settings(state.settings());
    let stored =
        match machine_outbox::get_command_result(redis.as_ref(), &request_id.to_string()).await {
            Ok(stored) => stored,
            Err(_) => return server_error(),
        };
    let Some(stored) = stored else {
        return json_response(StatusCode::NOT_FOUND, UNKNOWN_REQUEST_BODY.to_owned());
    };
    let marker = match marker_map(stored) {
        Ok(marker) => marker,
        Err(response) => return response,
    };
    // A marker from another machine is not this runner's (and a daemon
    // result for a different runner on the same machine is refused too).
    if !marker_bound_to(&marker, &machine_id.to_string()) {
        return json_response(StatusCode::NOT_FOUND, UNKNOWN_REQUEST_BODY.to_owned());
    }
    let other_runner = match marker.get("runner_id") {
        Some(Value::String(reported)) => !reported.is_empty() && reported != &runner_id.to_string(),
        _ => false,
    };
    if other_runner {
        return json_response(StatusCode::NOT_FOUND, UNKNOWN_REQUEST_BODY.to_owned());
    }
    json_response(StatusCode::OK, status_body(&request_id, marker))
}

// ---------------------------------------------------------------------------
// Routes
// ---------------------------------------------------------------------------

/// An owned path: the listed methods serve from Rust, every other
/// method falls through to Django (the manage.rs precedent, twinned —
/// `HEAD` routes explicitly so Django's 405 survives byte for byte).
fn owned(
    handler: axum::routing::MethodRouter<AppState>,
    unowned: &[&str],
) -> axum::routing::MethodRouter<AppState> {
    let mut router = handler;
    for method in unowned {
        router = match *method {
            "POST" => router.post(crate::edge::proxy),
            "PUT" => router.put(crate::edge::proxy),
            "PATCH" => router.patch(crate::edge::proxy),
            "DELETE" => router.delete(crate::edge::proxy),
            "HEAD" => router.head(crate::edge::proxy),
            "OPTIONS" => router.options(crate::edge::proxy),
            _ => router.get(crate::edge::proxy),
        };
    }
    router
}

/// Register the web deletes + machine-command routes
/// (`runner/web_urls.py`: dev-machine delete + owner-controls patch,
/// create-runner post, the create-runner status get). Merged under
/// `RouteGroup::RunnerWeb` at the F-10 seam; the runner-detail DELETE
/// joins the sibling `manage::routes` registration for its path (axum
/// merges same-path `MethodRouter`s, so a second registration would
/// collide on the doubly-defined DELETE).
pub fn web_routes() -> Router<AppState> {
    use axum::routing::{get, patch, post};
    const PATCH_DELETE_ONLY: &[&str] = &["GET", "POST", "PUT", "HEAD", "OPTIONS"];
    const POST_ONLY: &[&str] = &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"];
    const GET_ONLY: &[&str] = &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"];
    Router::new()
        .route(
            "/api/runners/dev-machines/{machine_id}/",
            owned(
                patch(super::manage::dev_machine_patch).delete(machine_delete),
                PATCH_DELETE_ONLY,
            ),
        )
        .route(
            "/api/runners/dev-machines/{machine_id}/create-runner/",
            owned(post(machine_create_runner), POST_ONLY),
        )
        .route(
            "/api/runners/dev-machines/{machine_id}/create-runner/{request_id}/",
            owned(get(machine_create_runner_status), GET_ONLY),
        )
        .route(
            "/api/runners/{runner_id}/reconfigure/",
            owned(post(runner_reconfigure), POST_ONLY),
        )
        .route(
            "/api/runners/{runner_id}/reconfigure/{request_id}/",
            owned(get(runner_reconfigure_status), GET_ONLY),
        )
}

/// Register the daemon result route (`runner/urls.py`: the
/// machine-command result post). Merged under `RouteGroup::Runner` at
/// the F-10 seam.
pub fn daemon_routes() -> Router<AppState> {
    use axum::routing::post;
    const POST_ONLY: &[&str] = &["GET", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"];
    Router::new().route(
        "/api/v1/runner/dev-machines/{dev_machine_id}/commands/{request_id}/result/",
        owned(post(machine_command_result), POST_ONLY),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use tower::ServiceExt as _;

    use crate::edge::EdgeHandle;

    // -- runner reconfigure --

    fn body(raw: &str) -> JVal {
        json::parse_request_data(raw.as_bytes()).expect("json")
    }

    fn status_of(response: Response) -> u16 {
        response.status().as_u16()
    }

    #[test]
    fn reconfigure_parses_changed_fields_only() {
        let changes = parse_reconfigure(&body(
            r#"{"working_dir":" /w ","agent":"codex","model":"","reasoning_effort":null}"#,
        ))
        .expect("valid");
        assert_eq!(changes.working_dir.as_deref(), Some("/w"));
        assert_eq!(changes.agent.as_deref(), Some("codex"));
        // "" is "back to the agent default"; null is "unchanged".
        assert_eq!(changes.model.as_deref(), Some(""));
        assert_eq!(changes.reasoning_effort, None);
    }

    #[test]
    fn reconfigure_effort_is_checked_against_the_runner_agent() {
        let caps = serde_json::json!(["os:linux", "agent:muse_code"]);
        assert_eq!(reported_agent(&caps).as_deref(), Some("muse-code"));
        assert_eq!(reported_agent(&serde_json::json!(["os:linux"])), None);
        assert_eq!(
            reported_agent(&serde_json::json!({"os:linux": true, "agent:codex": true})).as_deref(),
            Some("codex")
        );

        let effort = |agent: Option<&str>, effort: &str| RunnerReconfigure {
            agent: agent.map(str::to_string),
            reasoning_effort: Some(effort.to_string()),
            ..Default::default()
        };
        // A Codex runner refuses a Muse-only tier; a Muse runner takes it.
        assert!(!effort_fits_agent(&effort(None, "max"), Some("codex")));
        assert!(effort_fits_agent(&effort(None, "max"), Some("muse-code")));
        // Switching agents checks against the new one.
        assert!(!effort_fits_agent(
            &effort(Some("codex"), "minimal"),
            Some("muse-code")
        ));
        assert!(effort_fits_agent(
            &effort(Some("muse-code"), "ultra"),
            Some("codex")
        ));
        // Agents without an effort setting take none.
        assert!(!effort_fits_agent(&effort(None, "high"), Some("grok")));
        assert!(!effort_fits_agent(
            &effort(None, "high"),
            Some("antigravity")
        ));
        // Claude Code takes `max` but not Muse's `ultra`.
        assert!(effort_fits_agent(&effort(None, "max"), Some("claude-code")));
        assert!(!effort_fits_agent(
            &effort(None, "ultra"),
            Some("claude-code")
        ));
        // Unknown agent (old daemon): the union; "" always clears.
        assert!(effort_fits_agent(&effort(None, "max"), None));
        assert!(effort_fits_agent(&effort(None, ""), Some("codex")));
    }

    #[test]
    fn reconfigure_treats_blank_dir_and_agent_as_unchanged() {
        let changes = parse_reconfigure(&body(r#"{"working_dir":"  ","agent":"","model":"m"}"#))
            .expect("valid");
        assert_eq!(changes.working_dir, None);
        assert_eq!(changes.agent, None);
        assert_eq!(changes.model.as_deref(), Some("m"));
    }

    #[test]
    fn reconfigure_refuses_bad_bodies() {
        assert!(
            parse_reconfigure(&body("{}")).unwrap().is_empty(),
            "an empty body only syncs the name"
        );
        assert!(
            parse_reconfigure(&body(r#"{"project":"OTHER"}"#))
                .unwrap()
                .is_empty(),
            "the project is not a reconfigurable field; it is ignored"
        );
        assert_eq!(
            status_of(parse_reconfigure(&body(r#"{"agent":"emacs"}"#)).unwrap_err()),
            400
        );
        assert_eq!(
            status_of(parse_reconfigure(&body(r#"{"reasoning_effort":"turbo"}"#)).unwrap_err()),
            400
        );
        // Muse Code's tiers pass the body check; the handler then checks the
        // tier against the runner's agent (`effort_fits_agent`).
        assert_eq!(
            parse_reconfigure(&body(r#"{"agent":"muse-code","reasoning_effort":"max"}"#))
                .unwrap()
                .reasoning_effort
                .as_deref(),
            Some("max")
        );
        assert_eq!(
            status_of(parse_reconfigure(&body(r#"{"model":7}"#)).unwrap_err()),
            400
        );
    }

    #[test]
    fn reconfigure_message_carries_name_and_changed_fields() {
        let changes = RunnerReconfigure {
            model: Some("gpt-5.5".to_string()),
            reasoning_effort: Some("high".to_string()),
            ..Default::default()
        };
        let message = reconfigure_runner_message("rid", "runner-1", "alpha", &changes);
        assert_eq!(
            Value::Object(message),
            serde_json::json!({
                "type": "reconfigure_runner",
                "request_id": "rid",
                "runner_id": "runner-1",
                "name": "alpha",
                "model": "gpt-5.5",
                "reasoning_effort": "high",
            })
        );
    }

    // -- UUID path gating (PIDASHCONV-798) --

    #[test]
    fn strict_uuid_pins_django_converter() {
        let lower = "12345678-1234-abcd-ef01-234567890abc";
        assert_eq!(
            strict_uuid(lower)
                .expect("lowercase")
                .hyphenated()
                .to_string(),
            lower
        );
        // Django's `<uuid:>` converter 404s every one of these
        // (several of which `Uuid::parse_str` would accept), so the
        // gate rejects them.
        for rejected in [
            lower.to_uppercase(),
            "not-a-uuid".to_owned(),
            "123".to_owned(),
            format!("{{{lower}}}"),
            lower.replace('-', ""),
            format!("urn:uuid:{lower}"),
            format!("{lower}/"),
        ] {
            assert!(strict_uuid(&rejected).is_none(), "{rejected}");
        }
    }

    const FIXTURE_ENDPOINTS: &str =
        include_str!("../../../../fixtures/runner_enroll/handlers/endpoints.golden.json");
    const FIXTURE_FLOWS: &str =
        include_str!("../../../../fixtures/runner_enroll/services/flows.golden.json");
    const FIXTURE_WIRE: &str =
        include_str!("../../../../fixtures/runner_enroll/external/wire_pins.json");

    fn endpoints() -> serde_json::Value {
        serde_json::from_str(FIXTURE_ENDPOINTS).expect("endpoints.golden.json parses")
    }

    fn flows() -> serde_json::Value {
        serde_json::from_str(FIXTURE_FLOWS).expect("flows.golden.json parses")
    }

    fn wire() -> serde_json::Value {
        serde_json::from_str(FIXTURE_WIRE).expect("wire_pins.json parses")
    }

    fn web_fixture(key: &str) -> serde_json::Value {
        endpoints()["web"][key].clone()
    }

    /// The `errors` array of a golden entry as `(status, compact body)` in
    /// fixture order. `...` bodies are prefix-pinned by the caller.
    fn golden_errors(entry: &serde_json::Value) -> Vec<(u16, String)> {
        entry["errors"]
            .as_array()
            .expect("errors array")
            .iter()
            .map(|case| {
                (
                    case["status"].as_u64().expect("status") as u16,
                    serde_json::to_string(&case["body"]).expect("body renders"),
                )
            })
            .collect()
    }

    // -- D13-F7 endpoint bodies ----------------------------------------------

    #[test]
    fn delete_runner_bodies_match_f7() {
        let entry = web_fixture("DELETE_runners_rid");
        assert_eq!(entry["route"], "DELETE /api/runners/<uuid:runner_id>/");
        assert_eq!(entry["source"], "runners.py:427-452");
        let errors = golden_errors(&entry);
        assert_eq!(
            errors,
            vec![
                (404, NOT_FOUND_BODY.to_string()),
                (403, FORBIDDEN_BODY.to_string()),
                (
                    400,
                    r#"{"error":"purge_local must be one of: ..."}"#.to_string()
                ),
            ]
        );
        assert!(purge_flag_body().starts_with(r#"{"error":"purge_local must be one of: "#));
    }

    #[test]
    fn delete_machine_bodies_match_f7() {
        let entry = web_fixture("DELETE_dev_machines_mid");
        assert_eq!(
            entry["route"],
            "DELETE /api/runners/dev-machines/<uuid:machine_id>/"
        );
        assert_eq!(entry["source"], "runners.py:249-286");
        let errors = golden_errors(&entry);
        assert_eq!(errors.len(), 4, "gate order pinned: {errors:?}");
        assert_eq!(errors[0], (400, WORKSPACE_REQUIRED_BODY.to_string()));
        assert_eq!(errors[1], (403, FORBIDDEN_BODY.to_string()));
        assert_eq!(errors[2].0, 400);
        assert!(errors[2].1.contains("purge_local must be one of: "));
        assert_eq!(errors[3], (404, NOT_FOUND_BODY.to_string()));
    }

    #[test]
    fn create_runner_bodies_match_f7() {
        let entry = web_fixture("POST_dev_machines_create_runner");
        assert_eq!(
            entry["route"],
            "POST /api/runners/dev-machines/<uuid:machine_id>/create-runner/"
        );
        assert_eq!(entry["source"], "machine_commands.py:76-186");
        let errors = golden_errors(&entry);
        let expected: Vec<(u16, String)> = vec![
            (400, WORKSPACE_REQUIRED_BODY.to_string()),
            (403, FORBIDDEN_BODY.to_string()),
            (404, NOT_FOUND_BODY.to_string()),
            (409, DEV_MACHINE_REVOKED_BODY.to_string()),
            (400, PROJECT_REQUIRED_BODY.to_string()),
            (404, WORKSPACE_NOT_FOUND_BODY.to_string()),
            (404, PROJECT_NOT_FOUND_BODY.to_string()),
            (
                400,
                r#"{"error":"invalid_runner_name","error_description":"name must start with ..."}"#
                    .to_string(),
            ),
            (400, INVALID_AGENT_BODY.to_string()),
            (409, MACHINE_OFFLINE_BODY.to_string()),
            (503, DELIVERY_FAILED_BODY.to_string()),
        ];
        assert_eq!(errors, expected);
        // The golden truncates the description; the full text pins here.
        assert_eq!(
            invalid_runner_name_body(),
            r#"{"error":"invalid_runner_name","error_description":"name must start with a letter, digit, or underscore and contain only letters, digits, underscore, dot, or dash"}"#
        );
        assert_eq!(
            serde_json::to_string(&flows()["invalid_runner_name_body"]["body"]).unwrap(),
            invalid_runner_name_body()
        );
    }

    #[test]
    fn create_status_bodies_match_f7() {
        let entry = web_fixture("GET_machine_create_runner_status");
        assert_eq!(
            entry["route"],
            "GET /api/runners/dev-machines/<uuid:machine_id>/create-runner/<uuid:request_id>/"
        );
        assert_eq!(entry["source"], "machine_commands.py:189-214");
        assert_eq!(
            golden_errors(&entry),
            vec![
                (400, WORKSPACE_REQUIRED_BODY.to_string()),
                (403, FORBIDDEN_BODY.to_string()),
                (404, NOT_FOUND_BODY.to_string()),
                (409, DEV_MACHINE_REVOKED_BODY.to_string()),
                (404, UNKNOWN_REQUEST_BODY.to_string()),
            ]
        );
    }

    #[test]
    fn command_result_bodies_match_f7() {
        let entry = endpoints()["daemon"]["POST_machine_command_result"].clone();
        assert_eq!(
            entry["route"],
            "POST /api/v1/runner/dev-machines/<uuid:dev_machine_id>/commands/<uuid:request_id>/result/"
        );
        assert_eq!(entry["source"], "machine_commands.py:217-257");
        assert_eq!(
            golden_errors(&entry),
            vec![
                (403, r#"{"error":"dev_machine_mismatch"}"#.to_string()),
                (404, UNKNOWN_REQUEST_BODY.to_string()),
                (400, INVALID_STATUS_BODY.to_string()),
            ]
        );
        let denial = dev_machine_mismatch_drf();
        assert_eq!(denial.status, 403);
        assert_eq!(denial.body, r#"{"error":"dev_machine_mismatch"}"#);
    }

    // -- D13-F6 service goldens ------------------------------------------------

    #[test]
    fn agent_allow_list_matches_f6() {
        let fixture_doc = flows();
        let fixture = fixture_doc["machine_commands_consts"]["_VALID_AGENTS"]
            .as_array()
            .expect("agents array");
        let mut ours = VALID_AGENTS.to_vec();
        ours.sort_unstable();
        let mut theirs: Vec<&str> = fixture
            .iter()
            .map(|agent| agent.as_str().expect("agent str"))
            .collect();
        theirs.sort_unstable();
        // NEWPIDASH-396: Antigravity is new-system-only — Django's
        // allow-list (frozen) has no such agent. Parity holds for every
        // agent Django knows; see DIFF-65 in
        // .ai_design/validation/differences.md.
        let mut ours_without_new = ours.clone();
        ours_without_new.retain(|agent| *agent != "antigravity");
        assert_eq!(ours_without_new, theirs);
        assert!(ours.contains(&"antigravity"));
        assert_eq!(DEFAULT_AGENT, "claude-code");
        let mut statuses = RESULT_STATUSES.to_vec();
        statuses.sort_unstable();
        assert_eq!(
            statuses,
            vec!["error", "ok"],
            "fixture RESULT_STATUSES order"
        );
        assert_eq!(
            flows()["machine_commands_consts"]["RESULT_STATUSES"],
            serde_json::json!(["error", "ok"])
        );
    }

    #[test]
    fn runner_name_cases_replay_f6() {
        let fixture_doc = flows();
        let cases = fixture_doc["runner_name_re"]["cases"]
            .as_array()
            .expect("cases array");
        assert_eq!(cases.len(), 13, "fixture case count pinned");
        for case in cases {
            let raw = case["name"].as_str().expect("name str");
            let name = match raw {
                "<128 x's>" => "x".repeat(128),
                "<129 x's>" => "x".repeat(129),
                other => other.to_string(),
            };
            assert_eq!(
                shapes::runner_name_is_valid(&name),
                case["match"].as_bool().expect("match bool"),
                "case {raw:?}"
            );
        }
    }

    #[test]
    fn message_and_marker_shapes_match_f6() {
        let message = create_runner_message("r", "s", "p", "po", "n", "w", "a", "m", "e");
        let keys: Vec<&str> = message.keys().map(String::as_str).collect();
        assert_eq!(
            keys,
            vec![
                "type",
                "request_id",
                "workspace_slug",
                "project",
                "pod",
                "name",
                "working_dir",
                "agent",
                "model",
                "reasoning_effort"
            ]
        );
        assert!(
            !message.contains_key("mid"),
            "the D-14 driver envelopes, not this builder"
        );
        let fixture_doc = flows();
        let shape = fixture_doc["machine_commands_consts"]["create_message_shape"]
            .as_object()
            .expect("shape object");
        for key in &keys {
            assert!(shape.contains_key(*key), "fixture covers {key}");
        }
        let marker = pending_marker("m", "t");
        let marker_keys: Vec<&str> = marker.keys().map(String::as_str).collect();
        assert_eq!(
            marker_keys,
            vec!["status", "dev_machine_id", "requested_at"]
        );
        let payload = result_payload("ok", "m", "r", "n", "e", "t");
        let payload_keys: Vec<&str> = payload.keys().map(String::as_str).collect();
        assert_eq!(
            payload_keys,
            vec![
                "status",
                "dev_machine_id",
                "runner_id",
                "runner_name",
                "error",
                "reported_at"
            ]
        );
        let failed = error_marker("delivery_failed", "m");
        assert_eq!(
            failed,
            serde_json::json!({"status": "error", "error": "delivery_failed", "dev_machine_id": "m"})
                .as_object()
                .unwrap()
                .clone()
        );
    }

    #[test]
    fn purge_flag_body_matches_source() {
        assert_eq!(
            purge_flag_body(),
            r#"{"error":"purge_local must be one of: true, false, 1, 0, yes, no"}"#
        );
    }

    // -- D13-F8 wire pins (called, never inlined) ---------------------------------

    #[test]
    fn command_result_wire_matches_f8() {
        use opendash_types::runner_sessions::keys::machine as keys;
        assert_eq!(
            wire()["machine_cmd_result"]["key"],
            "f'machine_cmd_result:{request_id}' (command_result_key)"
        );
        assert_eq!(wire()["machine_cmd_result"]["ttl_secs"], 900);
        assert_eq!(keys::COMMAND_RESULT_TTL_SECS, 900);
        assert_eq!(keys::command_result_key("abc"), "machine_cmd_result:abc");
    }

    #[test]
    fn offline_reject_set_matches_f8() {
        use opendash_types::runner_sessions::is_offline_reject_machine_type;
        assert!(is_offline_reject_machine_type("create_runner"));
        assert!(is_offline_reject_machine_type("config_push"));
        assert!(!is_offline_reject_machine_type("welcome"));
    }

    #[test]
    fn auth_binding_matrix_matches_f8() {
        use super::MachineAuth;
        use crate::runner_enroll::auth::MachineTokenAuthRow;
        let machine = Uuid::new_v4();
        let other = Uuid::new_v4();
        let row = |dev_machine_id| MachineTokenAuthRow {
            id: Uuid::new_v4(),
            user_id: Uuid::new_v4(),
            dev_machine_id,
            workspace_id: Uuid::new_v4(),
            host_label: String::new(),
            token_hash: String::new(),
            token_fingerprint: String::new(),
            label: String::new(),
            is_service: false,
            created_at: Utc::now(),
            last_used_at: None,
            revoked_at: None,
            expires_at: None,
            workspace_slug: None,
            dev_machine_revoked: false,
        };
        let auth = |dev_machine_id| {
            Some(MachineAuth {
                user_id: Uuid::new_v4(),
                token: row(dev_machine_id),
            })
        };
        assert_eq!(authed_machine_id(None, machine), None);
        assert_eq!(authed_machine_id(auth(None).as_ref(), machine), None);
        assert_eq!(authed_machine_id(auth(Some(other)).as_ref(), machine), None);
        assert_eq!(
            authed_machine_id(auth(Some(machine)).as_ref(), machine),
            Some(machine)
        );
    }

    // -- Pure gates -----------------------------------------------------------------

    #[test]
    fn marker_binding_matrix() {
        let mid = "m1";
        let case = |value: Option<Value>| {
            let mut marker = Map::new();
            if let Some(value) = value {
                marker.insert("dev_machine_id".to_string(), value);
            }
            marker_bound_to(&marker, mid)
        };
        assert!(case(None), "missing passes");
        assert!(case(Some(Value::Null)), "null passes");
        assert!(case(Some(Value::String(String::new()))), "blank passes");
        assert!(case(Some(Value::String(mid.to_string()))), "match passes");
        assert!(!case(Some(Value::String("other".to_string()))));
        assert!(!case(Some(Value::from(123))), "non-strings fail");
        assert!(!case(Some(Value::Bool(true))));
        assert!(!case(Some(Value::Array(vec![]))));
    }

    #[test]
    fn marker_map_rejects_non_objects() {
        assert!(marker_map(serde_json::json!({"a": 1})).is_ok());
        for value in [
            serde_json::json!([1]),
            serde_json::json!("x"),
            serde_json::json!(4),
            serde_json::json!(true),
        ] {
            let response = marker_map(value).expect_err("non-object 500s");
            assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
        }
    }

    #[test]
    fn status_body_orders_request_id_first_and_strips_binding() {
        let rid = Uuid::parse_str("11111111-2222-3333-4444-555555555555").unwrap();
        let mut stored = Map::new();
        stored.insert("status".to_string(), Value::String("ok".to_string()));
        stored.insert("dev_machine_id".to_string(), Value::String("m".to_string()));
        stored.insert("runner_name".to_string(), Value::String("r".to_string()));
        assert_eq!(
            status_body(&rid, stored),
            r#"{"request_id":"11111111-2222-3333-4444-555555555555","status":"ok","runner_name":"r"}"#
        );
    }

    #[test]
    fn body_value_semantics() {
        let data = json::parse_request_data(
            br#"{"s": "  x  ", "n": 123, "b": true, "nil": null, "e": "", "arr": [1]}"#,
        )
        .expect("parses");
        assert_eq!(
            or_empty_stripped(data_get(&data, "s").unwrap()).unwrap(),
            "x"
        );
        assert_eq!(
            or_empty_stripped(data_get(&data, "missing").unwrap()).unwrap(),
            ""
        );
        assert_eq!(
            or_empty_stripped(data_get(&data, "nil").unwrap()).unwrap(),
            ""
        );
        assert!(or_empty_stripped(data_get(&data, "n").unwrap()).is_err());
        assert!(or_empty_stripped(data_get(&data, "b").unwrap()).is_err());
        assert!(or_empty_stripped(data_get(&data, "arr").unwrap()).is_err());
        assert_eq!(py_string(data_get(&data, "n").unwrap()).unwrap(), "123");
        assert_eq!(py_string(data_get(&data, "b").unwrap()).unwrap(), "True");
        assert_eq!(py_string(data_get(&data, "nil").unwrap()).unwrap(), "");
        assert_eq!(
            body_opt_raw(data_get(&data, "s").unwrap()).unwrap(),
            Some("  x  ".to_string()),
            "raw for the or-chain (unstripped)"
        );
        assert_eq!(body_opt_raw(data_get(&data, "e").unwrap()).unwrap(), None);
        assert!(body_opt_raw(data_get(&data, "n").unwrap()).is_err());
        // Non-object bodies have no `.get` (AttributeError → 500).
        let array = json::parse_request_data(b"[1]").expect("parses");
        assert!(data_get(&array, "s").is_err());
    }

    #[test]
    fn truncations_count_chars_not_bytes() {
        use opendash_services::runner_enroll::queries::catalog_reads::truncate_chars;
        let wide = "é".repeat(200);
        assert_eq!(truncate_chars(&wide, 128).chars().count(), 128);
        assert_eq!(truncate_chars(&wide, 512).chars().count(), 200);
        assert_eq!(truncate_chars("ascii", 128), "ascii");
    }

    #[test]
    fn timestamps_are_microsecond_django_isoformat() {
        let stamped = now_micros();
        assert_eq!(stamped.timestamp_subsec_nanos() % 1000, 0);
        let frozen = chrono::DateTime::from_timestamp(1_700_000_000, 123_456_000).unwrap();
        assert_eq!(django_isoformat(frozen), "2023-11-14T22:13:20.123456+00:00");
        let whole = chrono::DateTime::from_timestamp(1_700_000_000, 0).unwrap();
        assert_eq!(django_isoformat(whole), "2023-11-14T22:13:20+00:00");
    }

    // -- Routes ------------------------------------------------------------------------

    fn test_state() -> AppState {
        AppState::with_edge("0.1.0", EdgeHandle::for_tests("http://127.0.0.1:1"))
    }

    async fn status_for(app: Router<AppState>, method: &str, path: &str) -> StatusCode {
        let app = app.with_state(test_state());
        let response = app
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri(path)
                    .body(Body::empty())
                    .expect("request builds"),
            )
            .await
            .expect("oneshot serves");
        response.status()
    }

    const MID: &str = "e985a543-b79a-48a8-bdfe-7e0aaa937914";
    const RID: &str = "399779fa-1d90-4aa0-8a64-501c6ba7ae0b";

    /// Owned methods reach Rust (pool-less state 500s inside the
    /// handler), unowned methods proxy to Django (502 against the dead
    /// test upstream), anything else 404s.
    #[tokio::test]
    async fn web_routes_register_all_three_paths() {
        let delete = format!("/api/runners/dev-machines/{MID}/");
        let create = format!("/api/runners/dev-machines/{MID}/create-runner/");
        let status = format!("/api/runners/dev-machines/{MID}/create-runner/{RID}/");
        assert_eq!(
            status_for(web_routes(), "DELETE", &delete).await,
            StatusCode::INTERNAL_SERVER_ERROR
        );
        assert_eq!(
            status_for(web_routes(), "POST", &delete).await,
            StatusCode::BAD_GATEWAY
        );
        assert_eq!(
            status_for(web_routes(), "POST", &create).await,
            StatusCode::INTERNAL_SERVER_ERROR
        );
        assert_eq!(
            status_for(web_routes(), "GET", &create).await,
            StatusCode::BAD_GATEWAY
        );
        assert_eq!(
            status_for(web_routes(), "GET", &status).await,
            StatusCode::INTERNAL_SERVER_ERROR
        );
        assert_eq!(
            status_for(web_routes(), "POST", &status).await,
            StatusCode::BAD_GATEWAY
        );
        assert_eq!(
            status_for(web_routes(), "DELETE", "/api/runners/dev-machines/nope/").await,
            StatusCode::BAD_GATEWAY,
            "a non-canonical segment proxies before the pool gate (502 here: dead test upstream)"
        );
    }

    #[tokio::test]
    async fn daemon_route_registers() {
        let result = format!("/api/v1/runner/dev-machines/{MID}/commands/{RID}/result/");
        assert_eq!(
            status_for(daemon_routes(), "POST", &result).await,
            StatusCode::INTERNAL_SERVER_ERROR
        );
        assert_eq!(
            status_for(daemon_routes(), "GET", &result).await,
            StatusCode::BAD_GATEWAY
        );
    }

    #[test]
    fn overlay_groups_merge_without_conflict() {
        // Building the group routers panics on same-path collisions:
        // this pins that the new registrations (and the DELETE joined
        // onto the sibling route) coexist with every merged router.
        use crate::overlay::{oss_group_routes, RouteGroup};
        let _ = oss_group_routes(RouteGroup::RunnerWeb);
        let _ = oss_group_routes(RouteGroup::Runner);
    }

    #[tokio::test]
    async fn runner_detail_delete_joins_the_sibling_route() {
        // The DELETE serves from Rust (500 pool-less), not Django (502):
        // the method joined manage.rs's existing registration.
        let path = format!("/api/runners/{RID}/");
        assert_eq!(
            status_for(super::super::manage::routes(), "DELETE", &path).await,
            StatusCode::INTERNAL_SERVER_ERROR
        );
    }
}

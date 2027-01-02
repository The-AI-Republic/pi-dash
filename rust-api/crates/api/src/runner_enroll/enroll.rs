#![forbid(unsafe_code)]
#![allow(clippy::result_large_err)]

//! Daemon enrollment handlers (D-13 handlers-A, PIDASHCONV-590).
//!
//! Port of `runner/views/enrollment.py` (the daemon enrollment units) plus
//! `HealthEndpoint` (`runner/views/register.py:19-28`):
//!
//! * `POST /api/v1/runner/runners/enroll/` (`:258-377`) — one-time
//!   enrollment-token redeem.
//! * `POST /api/v1/runner/runners/` (`:545-787`) — CLI runner creation.
//! * `POST /api/runners/machine-tokens/<ws>/tickets/` (`:799-850`) —
//!   web ticket mint (Redis `SET EX 60`).
//! * `POST /api/v1/runner/machine-tokens/` (`:853-932`) — ticket redeem.
//! * `GET /api/v1/runner/health/` — AllowAny probe.
//! * `POST /api/runners/invites/` (`:206-224`) and `POST
//!   /api/runners/<rid>/revive/` (`:479-500`) — 410 deprecations.
//!
//! Fixture ids D13-F2 (request shapes), D13-F3 (mint formats), D13-F4
//! (auth), D13-F5 (enroll SQL) and D13-F7 (endpoint bodies); the
//! auto-name / cap / name-charset helpers also pin their D13-F6 goldens.
//! Shelf reuse (all in-domain, merged): `validate_enroll_request` +
//! `runner_name_is_valid` (serializers), the `enroll_reads` statement
//! builders, the `tokens` mints, the `auth` extractors, the `throttle`
//! math, the `columns` orders, and `deactivate_api_token`
//! (`db::auth_oauth::queries`). Denial bodies render LOCALLY (lowercase
//! `detail`, verified against live Django): the `auth` denial renderers
//! emit capital-`Detail` (PIDASHCONV-589 follow-up filed separately).
//! Everything else (session resolve, throttle wiring, ticket Redis, tx
//! bodies) is owned here — no cross-domain code dependency.
//!
//! Ported bugs (translate, don't redesign; also listed in the PR):
//!
//! * Ticket `SET EX` is skipped when Redis is `None`, but the endpoint
//!   still 201s an unredeemable ticket (`:832-850`).
//! * Rotate drops `user` from the dev-machine filter while bootstrap
//!   keeps it (`:181-190`; the domain `revoke_tokens_for_machine_in_workspace`).
//! * An unknown `?pod=` name falls through to the project default pod
//!   instead of 404ing (`:671-675`).
//! * The managed-cap 409 returns from inside the attempt `atomic()`
//!   block, so the dev-machine touch/create commits (`:723-725`).
//! * A rotate-insert race surfaces as `runner_name_taken` / an
//!   auto-name retry: the attempt `except IntegrityError` cannot tell it
//!   from a `(pod, name)` collision (`:736-759`).
//! * The enroll request label is sliced without stripping while the
//!   D-path strips first (`:281` vs `:78`).

use std::net::SocketAddr;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::extract::{ConnectInfo, Extension, Path, State};
use axum::http::{header, HeaderMap, HeaderValue, Request, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Router;
use chrono::{DateTime, Utc};
use http_body_util::BodyExt as _;
use pidash_db::orm_tx::{is_integrity_violation, TxConn};
use sea_orm::DbErr;
use serde_json::{Map, Value};
use sqlx::postgres::Postgres;
use sqlx::{Connection as _, Transaction};
use uuid::Uuid;

use pidash_db::runner_enroll::columns::enums;
use pidash_services::domain::pidash_agent_credential as engine_cred;
use pidash_services::domain::tokens::cli_token::deactivate_api_token;
use pidash_services::runner_enroll::pidash_agent_naming;
use pidash_services::runner_enroll::queries::enroll_reads as enroll_sql;
use pidash_services::runner_enroll::serializers::shapes as enroll_shapes;
use pidash_services::runner_enroll::tokens as enroll_tokens;

use super::auth as enroll_auth;
use super::throttle as enroll_throttle;
use crate::middleware::SessionHandle;
use crate::state::AppState;
pub use pidash_compat::datetime::render_isoformat;
use pidash_compat::db::is_integrity_error;
use pidash_compat::py::py_strip;
pub use pidash_compat::response::{error_body, json_response, server_error, SERVER_ERROR_BODY};

// ---------------------------------------------------------------------------
// Wire consts (`enrollment.py`, `register.py`)
// ---------------------------------------------------------------------------

/// `HEALTH` body protocol version (`register.py:20`). The enroll/create
/// bodies report 4 (a literal in each view) — ported verbatim per F7.
pub const HEALTH_PROTOCOL_VERSION: i64 = 3;

/// Enroll/create body protocol version (`enrollment.py:372,782`).
pub const ENROLL_PROTOCOL_VERSION: i64 = 4;

/// Enroll/create `long_poll_interval_secs` (`:371,781`): a literal 25 in
/// both views, not the settings value.
pub const LONG_POLL_INTERVAL_SECS: i64 = 25;

/// Auto-name retry budget (`_MAX_AUTO_NAME_RETRIES`, `:542`).
pub const MAX_AUTO_NAME_RETRIES: u32 = 5;

/// Ticket TTL (`:846`; the 201 `expires_in_secs` mirrors it).
pub const TICKET_TTL_SECS: u64 = 60;

/// Ticket key prefix (`:837`).
pub const TICKET_KEY_PREFIX: &str = "machine_token_ticket:";

/// `BaseSessionAuthentication` backend gate: `AUTHENTICATION_BACKENDS` is
/// exactly `(ModelBackend,)` (`settings/common.py:125`).
const MODEL_BACKEND: &str = "django.contrib.auth.backends.ModelBackend";

use pidash_compat::http::verify_session_hash;

// ---------------------------------------------------------------------------
// Shared responses (the `runner_runs` shape, restated: no cross-domain dep)
// ---------------------------------------------------------------------------

/// The request pool, or the 500 when the server runs pool-less
/// (unreachable in `serve`, which fail-fasts at boot).
pub fn pool_of(state: &AppState) -> Result<&sqlx::PgPool, Response> {
    match state.pools().map(|pools| pools.primary()) {
        Some(pool) => Ok(pool),
        None => Err(json_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            SERVER_ERROR_BODY.to_owned(),
        )),
    }
}

/// DRF `Allow` for the GET-only health probe
/// (`APIView.default_response_headers`: `allowed_methods` in
/// `http_method_names` order; HEAD rides with GET). The six POST-only
/// views in this file reuse [`enroll_auth::ALLOW_POST`].
const ALLOW_HEALTH: &str = "GET, HEAD, OPTIONS";

/// Stamp a view's DRF `Allow` on a view-rendered response (the
/// `runner_runs::view_response` precedent): additive only — a
/// response that already carries `Allow` passes through untouched,
/// as does anything the Django proxy answered (marked
/// [`crate::edge::ProxiedUpstream`] — Django's own bytes, including
/// the `Allow`-less framework 404 on non-canonical path segments),
/// and so do the two non-view statuses, 500 (Django's HTML error
/// page) and 502 (the edge's dead-upstream answer). Every handler
/// below exits through this wrapper.
fn view_response(mut response: Response, allow: &'static str) -> Response {
    if response.headers().contains_key(header::ALLOW)
        || response
            .extensions()
            .get::<crate::edge::ProxiedUpstream>()
            .is_some()
        || response.status() == StatusCode::INTERNAL_SERVER_ERROR
        || response.status() == StatusCode::BAD_GATEWAY
    {
        return response;
    }
    response
        .headers_mut()
        .insert(header::ALLOW, HeaderValue::from_static(allow));
    response
}

/// `{"error": name, "error_description": desc}`.
pub fn error_desc_body(name: &str, desc: &str) -> String {
    serde_json::json!({ "error": name, "error_description": desc }).to_string()
}

/// Render a DRF `AuthenticationFailed(code)` denial: 401 + the
/// `WWW-Authenticate` challenge when the view's first authenticator
/// supplies one, else the DRF-default 403 — always with the lowercase
/// `detail` key stock DRF 3.15.2 emits (verified against live Django;
/// the `auth` renderers' capital-`Detail` is a PIDASHCONV-589 bug with
/// its own fix issue, so handlers-A renders locally).
pub fn auth_denied(code: &str, header: Option<&str>) -> Response {
    let builder = Response::builder()
        .status(if header.is_some() {
            StatusCode::UNAUTHORIZED
        } else {
            StatusCode::FORBIDDEN
        })
        .header(header::CONTENT_TYPE, "application/json");
    let builder = match header {
        Some(challenge) => builder.header(header::WWW_AUTHENTICATE, challenge),
        None => builder,
    };
    builder
        .body(axum::body::Body::from(
            serde_json::json!({ "detail": code }).to_string(),
        ))
        .expect("auth denial builds")
}

/// Render a `NotAuthenticated` denial: the project's
/// `auth_exception_handler` forces 401 with no challenge on these
/// views (verified against live Django).
pub fn not_authenticated() -> Response {
    json_response(
        StatusCode::UNAUTHORIZED,
        serde_json::json!({ "detail": "Authentication credentials were not provided." })
            .to_string(),
    )
}

// ---------------------------------------------------------------------------
// DRF request-data reader (`Request._parse`, DRF 3.15.2; the `runner_runs`
// `read_request_data` precedent, restated: no cross-domain dep)
// ---------------------------------------------------------------------------

/// Read `request.data` for a POST body: content-length 0 validates as
/// `{}` with the body ignored; a non-JSON content type proxies to
/// Django (form posts stay on the Python plane); whitespace-only JSON
/// 400s with CPython's `Expecting value` position; unparsable JSON
/// 400s `{"detail": "JSON parse error"}` (lowercase key; the message
/// keeps the merged precedent's truncation — Django appends the full
/// CPython message, which no contract test pins).
pub async fn read_request_data(
    state: &AppState,
    req: Request<axum::body::Body>,
) -> Result<Value, Response> {
    let content_length = req
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|raw| raw.trim().parse::<usize>().ok())
        .unwrap_or(0);
    if content_length == 0 {
        return Ok(Value::Object(Map::new()));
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
    let (parts, body) = req.into_parts();
    let _ = parts;
    let bytes = body
        .collect()
        .await
        .map(|collected| collected.to_bytes())
        .map_err(|_| server_error())?;
    if bytes.iter().all(|byte| byte.is_ascii_whitespace()) {
        let position = bytes.len();
        return Err(json_response(
            StatusCode::BAD_REQUEST,
            format!(
                "{{\"detail\":\"JSON parse error - Expecting value: line 1 column {} (char {})\"}}",
                position + 1,
                position
            ),
        ));
    }
    match serde_json::from_slice::<Value>(&bytes) {
        Ok(value) => Ok(value),
        Err(_) => Err(json_response(
            StatusCode::BAD_REQUEST,
            r#"{"detail":"JSON parse error"}"#.to_owned(),
        )),
    }
}

// ---------------------------------------------------------------------------
// Python scalar semantics (small twins of the `runner_runs` helpers)
// ---------------------------------------------------------------------------

/// Python truthiness for JSON frame values (`None`/`False`/`0`/`""`/
/// `[]`/`{}` are falsy; everything else is truthy).
pub fn py_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => {
            if n.is_i64() {
                n.as_i64() != Some(0)
            } else if n.is_u64() {
                n.as_u64() != Some(0)
            } else {
                n.as_f64().is_some_and(|f| f != 0.0)
            }
        }
        Value::String(s) => !s.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
    }
}

/// First `max` Unicode code points (`text[:max]`).
pub fn truncate_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    text.chars().take(max).collect()
}

/// `(request.data.get(key) or "")`: falsy values map to `""`, strings
/// pass through, truthy non-strings are the source's `AttributeError`
/// (500) — `int` has no `.strip()`. The body must be a dict: anything
/// else is the same 500 (`.get` on a list/str/int/`None`).
pub fn frame_raw(body: &Value, key: &str) -> Result<String, Response> {
    let Value::Object(obj) = body else {
        return Err(server_error());
    };
    let value = obj.get(key).unwrap_or(&Value::Null);
    if !py_truthy(value) {
        return Ok(String::new());
    }
    match value.as_str() {
        Some(text) => Ok(text.to_owned()),
        None => Err(server_error()),
    }
}

/// `(request.data.get(key) or "").strip()[:max]`.
pub fn frame_text(body: &Value, key: &str, max: usize) -> Result<String, Response> {
    Ok(truncate_chars(py_strip(&frame_raw(body, key)?), max))
}

/// `(request.data.get(key) or "").strip()` (no truncation).
pub fn frame_stripped(body: &Value, key: &str) -> Result<String, Response> {
    Ok(py_strip(&frame_raw(body, key)?).to_owned())
}

/// `json.dumps(..., ensure_ascii=True)` over compact `serde_json` output
/// (the `tokens::ensure_ascii` twin, which is private there):
/// `serde_json` already escapes `"`, `\` and control chars identically
/// and emits raw UTF-8 otherwise, so only DEL and non-ASCII (lowercase
/// `\uXXXX`, surrogate pairs above U+FFFF) need rewriting.
pub fn ensure_ascii(compact_json: &str) -> String {
    let mut out = String::with_capacity(compact_json.len());
    for c in compact_json.chars() {
        if c.is_ascii() && c != '\u{7f}' {
            out.push(c);
        } else if c == '\u{7f}' {
            out.push_str("\\u007f");
        } else {
            let n = c as u32;
            if n < 0x1_0000 {
                out.push_str(&format!("\\u{n:04x}"));
            } else {
                let v = n - 0x1_0000;
                let (hi, lo) = (0xd800 + (v >> 10), 0xdc00 + (v & 0x3ff));
                out.push_str(&format!("\\u{hi:04x}\\u{lo:04x}"));
            }
        }
    }
    out
}

/// The ticket payload bytes (`:838-844`): `json.dumps` with default
/// separators (`', '`, `': '`), `ensure_ascii`, insertion order
/// `user_id`, `workspace_id`, `host_label`.
pub fn ticket_payload_bytes(user_id: &Uuid, workspace_id: &Uuid, host_label: &str) -> String {
    let host = ensure_ascii(&serde_json::to_string(host_label).expect("host label serializes"));
    format!(
        "{{\"user_id\": \"{user_id}\", \"workspace_id\": \"{workspace_id}\", \"host_label\": {host}}}"
    )
}

/// The ticket cache key (`:837`).
pub fn ticket_key(ticket: &str) -> String {
    format!("{TICKET_KEY_PREFIX}{ticket}")
}

/// `f"runner_{count + 1:03d}"` (`:796`; F6 `next_auto_runner_name`):
/// minimum width 3, overflows past 999 (`runner_1000`).
pub fn next_auto_runner_name(pod_runner_count: i64) -> String {
    format!("runner_{:03}", pod_runner_count + 1)
}

// ---------------------------------------------------------------------------
// Session resolve (`BaseSessionAuthentication` + `IsAuthenticated`)
// ---------------------------------------------------------------------------

/// `request.user` from the Django session, or `None` for anonymous.
/// Mirrors `django.contrib.auth.get_user` + DRF `SessionAuthentication`
/// (CSRF is disabled on `BaseSessionAuthentication`): the session must
/// carry a UUID `_auth_user_id` for the `ModelBackend` with a matching
/// `_auth_user_hash`, and the user row must exist and be active.
pub async fn session_user_id(
    pool: &sqlx::PgPool,
    secret_key: &[u8],
    extension: Option<Extension<SessionHandle>>,
) -> Result<Option<Uuid>, Response> {
    let Some(Extension(handle)) = extension else {
        return Ok(None);
    };
    let mut session = handle.snapshot();
    let user_id_raw = session
        .get("_auth_user_id")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_owned();
    let backend = session
        .get("_auth_user_backend")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_owned();
    let session_hash = session
        .get("_auth_user_hash")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_owned();
    if backend != MODEL_BACKEND {
        return Ok(None);
    }
    let Ok(user_id) = user_id_raw.parse::<Uuid>() else {
        return Ok(None);
    };
    let row = enroll_sql::session_user(&pidash_db::pool::sea_orm_connection(pool), user_id)
        .await
        .map_err(|_| server_error())?;
    let Some((id, password, is_active)) = row else {
        return Ok(None);
    };
    if !is_active {
        return Ok(None);
    }
    if session_hash.is_empty() || !verify_session_hash(&session_hash, &password, secret_key) {
        return Ok(None);
    }
    Ok(Some(id))
}

// ---------------------------------------------------------------------------
// Anon throttle wiring (the `assistant::redis` precedent, restated)
// ---------------------------------------------------------------------------

/// Decode a cached throttle history: the JSON array of `time.time()`
/// floats this handler writes. Anything else decodes to the empty
/// history, i.e. fail-open to allow.
pub fn decode_throttle_history(raw: &str) -> Vec<f64> {
    serde_json::from_str(raw).unwrap_or_default()
}

/// Enforce the inherited `AnonRateThrottle` (30/minute) on an `AllowAny`
/// endpoint: DRF's sliding window over the cached timestamp history at
/// `throttle_anon_<ident>`. A missing client, a cache miss, an
/// unreadable value, and a failed re-cache all fail open to allow;
/// quota exhaustion answers the rewritten 429 (`Throttled_anon`).
pub async fn check_anon_throttle(
    state: &AppState,
    headers: &HeaderMap,
    remote: Option<SocketAddr>,
) -> Result<(), Response> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs_f64())
        .unwrap_or(0.0);
    let Some(redis) = state.redis() else {
        return Ok(());
    };
    let xff = headers
        .get("x-forwarded-for")
        .and_then(|value| value.to_str().ok());
    let remote = remote.map(|addr| addr.ip().to_string());
    let ident = enroll_throttle::get_ident(xff, remote.as_deref());
    let key = enroll_throttle::anon_cache_key(false, &ident).expect("anon key");
    let history: Vec<f64> = match redis.get_string(&key).await {
        Ok(Some(raw)) => decode_throttle_history(&raw),
        _ => Vec::new(),
    };
    let spec = enroll_throttle::ANON_THROTTLE;
    let trimmed: Vec<f64> = history
        .into_iter()
        .filter(|stamp| *stamp > now - spec.window_secs as f64)
        .collect();
    if !enroll_throttle::allow_request(&trimmed, now, spec.requests, spec.window_secs) {
        let wait = enroll_throttle::throttle_wait(&trimmed, now, spec.requests, spec.window_secs);
        return Err(enroll_throttle::AnonThrottled::new(wait).into_response());
    }
    let mut recached = Vec::with_capacity(trimmed.len() + 1);
    recached.push(now);
    recached.extend(trimmed);
    if let Err(error) = redis
        .set_ex(
            &key,
            &serde_json::to_string(&recached).unwrap_or_default(),
            spec.window_secs,
        )
        .await
    {
        tracing::debug!(%error, key = key.as_str(), "runner_enroll.throttle: re-cache failed; allowance stands");
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Ticket Redis (raw client: the `LivePorts` / `auth_session::magic`
// precedent — `RedisHandle` exposes no GETDEL/DEL and the kernel is
// read-only, so callers build the client from settings)
// ---------------------------------------------------------------------------

/// An api-crate-owned Redis client, or `None` when `REDIS_URL` is unset,
/// empty or unparsable — mirroring `redis_instance()` returning `None`.
pub fn ticket_redis_client(state: &AppState) -> Option<redis::Client> {
    state
        .settings()
        .redis
        .url
        .as_deref()
        .filter(|url| !url.is_empty())
        .and_then(|url| pidash_db::redis::open_client(url).ok())
}

/// Consume a ticket blob (`:876-884`): atomic `GETDEL`, falling back to
/// `GET` + `DELETE`-when-present on ANY `GETDEL` error (pre-6.2
/// servers). Transport failures outside the `GETDEL` attempt escape to
/// 500, exactly like the unguarded Python calls.
pub async fn redeem_ticket_blob(
    client: &redis::Client,
    key: &str,
) -> Result<Option<Vec<u8>>, Response> {
    let mut conn = client
        .get_multiplexed_async_connection()
        .await
        .map_err(|_| server_error())?;
    let getdel: Result<Option<Vec<u8>>, redis::RedisError> =
        redis::cmd("GETDEL").arg(key).query_async(&mut conn).await;
    match getdel {
        Ok(blob) => Ok(blob),
        Err(_) => {
            let blob: Option<Vec<u8>> = redis::cmd("GET")
                .arg(key)
                .query_async(&mut conn)
                .await
                .map_err(|_| server_error())?;
            if blob.is_some() {
                let _: i64 = redis::cmd("DEL")
                    .arg(key)
                    .query_async(&mut conn)
                    .await
                    .map_err(|_| server_error())?;
            }
            Ok(blob)
        }
    }
}

// ---------------------------------------------------------------------------
// Membership (the `auth::workspace_member_role` shape, restated: private)
// ---------------------------------------------------------------------------

/// `is_workspace_member(user, workspace_id)` (`core/permissions.py:28-34`):
/// an active, non-soft-deleted `WorkspaceMember` row.
pub async fn workspace_member_exists(
    pool: &sqlx::PgPool,
    workspace_id: Uuid,
    user_id: Uuid,
) -> Result<bool, Response> {
    enroll_sql::is_active_member(
        &pidash_db::pool::sea_orm_connection(pool),
        workspace_id,
        user_id,
    )
    .await
    .map_err(|_| server_error())
}

// ---------------------------------------------------------------------------
// Row shapes (decoded by name, `enroll_reads` SeaORM reads)
// ---------------------------------------------------------------------------

/// The E1 locked row (`:284-290`): runner + workspace slug + pod name +
/// project identifier.
pub use enroll_sql::EnrollRunnerRow as EnrollRow;

/// A locked dev-machine row (D1/D3): the touch inputs plus provisioning.
pub use enroll_sql::LockedDevMachineRow as LockedDevMachine;

/// A workspace hit (E6a/E6b): id + slug.
pub struct WorkspaceHit {
    pub id: Uuid,
    pub slug: String,
}

impl From<(Uuid, String)> for WorkspaceHit {
    fn from((id, slug): (Uuid, String)) -> Self {
        Self { id, slug }
    }
}

/// A pod hit (E6d): id + name + project.
pub struct PodHit {
    pub id: Uuid,
    pub name: String,
    pub project_id: Uuid,
}

impl From<enroll_sql::PodHitRow> for PodHit {
    fn from((id, name, project_id): enroll_sql::PodHitRow) -> Self {
        Self {
            id,
            name,
            project_id,
        }
    }
}

/// A project hit (E6c): id + identifier.
pub struct ProjectHit {
    pub id: Uuid,
    pub identifier: String,
}

/// A reused desktop runner row (E7 probe): id + name + generation + pod dispatch.
pub struct ReuseHit {
    pub id: Uuid,
    pub name: String,
    pub refresh_token_generation: i32,
    pub pod_dispatch: String,
}

/// The transaction's connection as a SeaORM connection.
fn orm<'t>(tx: &'t mut Transaction<'_, Postgres>) -> TxConn<'t> {
    TxConn::new(tx)
}

// ---------------------------------------------------------------------------
// E1: enroll locked read
// ---------------------------------------------------------------------------

/// E1 (`:284-290`): locked runner by one-time enrollment hash. Miss →
/// `None` (401); two rows → 500 (Django's `MultipleObjectsReturned`).
pub async fn fetch_enroll_runner(
    tx: &mut Transaction<'_, Postgres>,
    token_hash: &str,
) -> Result<Option<EnrollRow>, Response> {
    let rows = enroll_sql::enroll_locked_runners(&orm(tx), token_hash)
        .await
        .map_err(|_| server_error())?;
    if rows.len() > 1 {
        return Err(server_error());
    }
    Ok(rows.into_iter().next())
}

/// E2 (`:325-348`): mark enrolled + rotate to refresh generation 1.
/// `updated_at` untouched (not in the field list).
#[allow(clippy::too_many_arguments)]
pub async fn mark_runner_enrolled(
    tx: &mut Transaction<'_, Postgres>,
    runner_id: Uuid,
    dev_machine_id: Option<Uuid>,
    host_label: &str,
    refresh_hash: &str,
    refresh_fingerprint: &str,
    body_name: &str,
    enrolled_at: DateTime<Utc>,
) -> Result<(), Response> {
    enroll_sql::mark_runner_enrolled(
        &orm(tx),
        runner_id,
        dev_machine_id,
        (!body_name.is_empty()).then_some(body_name),
        host_label,
        refresh_hash,
        refresh_fingerprint,
        enrolled_at,
    )
    .await
    .map_err(|_| server_error())?;
    Ok(())
}

// ---------------------------------------------------------------------------
// D-path: `_get_or_create_dev_machine` (`:72-128`) + `_touch_dev_machine`
// ---------------------------------------------------------------------------

/// `_touch_dev_machine` write (`:57-69`) for a locked row.
async fn touch_dev_machine(
    tx: &mut Transaction<'_, Postgres>,
    machine: &LockedDevMachine,
    request_label: &str,
) -> Result<(), Response> {
    let selection = enroll_sql::touch_selection(request_label, &machine.host_label, &machine.label);
    let normalized = enroll_sql::normalize_host_label(request_label);
    let label = enroll_sql::dev_machine_label(&normalized);
    enroll_sql::touch_dev_machine(
        &orm(tx),
        machine.id,
        selection.update_host_label.then_some(normalized.as_str()),
        selection.update_label.then_some(label.as_str()),
        Utc::now(),
    )
    .await
    .map_err(|_| server_error())?;
    Ok(())
}

/// D2 insert binds (`:88-94,113-118`): id, owner, host, label,
/// visibility 0, provisioning manual, last_seen now, revoked NULL,
/// created/updated now.
async fn insert_dev_machine(
    conn: &mut sqlx::PgConnection,
    id: Uuid,
    owner_id: Uuid,
    host_label: &str,
) -> Result<(), DbErr> {
    pidash_services::runner_enroll::queries::catalog_reads::insert_dev_machine(
        &TxConn::new(conn),
        id,
        owner_id,
        host_label,
        enums::RUNNER_PROVISIONING_MANUAL,
        Utc::now(),
    )
    .await
}

/// D1 re-lock by id.
async fn lock_dev_machine_by_id(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
) -> Result<Option<LockedDevMachine>, Response> {
    enroll_sql::lock_dev_machine_by_id(&orm(tx), id)
        .await
        .map_err(|_| server_error())
}

/// How `_get_or_create_dev_machine` failed: an ownership 404 or a 500.
pub enum DevMachineFail {
    Ownership,
    Server,
}

/// The D-path result the callers need: row id + provisioning.
pub struct DevMachineTouch {
    pub id: Uuid,
    pub provisioning: String,
}

/// `_get_or_create_dev_machine` (`:72-128`): locked-by-id + ownership
/// error, create-with-id + race retry, locked-by-owner-host + legacy
/// race path, `_touch_dev_machine` field updates.
pub async fn get_or_create_dev_machine(
    tx: &mut Transaction<'_, Postgres>,
    user_id: Uuid,
    dev_machine_id: Option<Uuid>,
    request_label: &str,
) -> Result<Option<DevMachineTouch>, DevMachineFail> {
    let err = |_: Response| DevMachineFail::Server;
    let host_label = enroll_sql::normalize_host_label(request_label);
    if let Some(id) = dev_machine_id {
        if let Some(locked) = lock_dev_machine_by_id(tx, id).await.map_err(err)? {
            if locked.owner_id != user_id {
                return Err(DevMachineFail::Ownership);
            }
            touch_dev_machine(tx, &locked, &host_label)
                .await
                .map_err(err)?;
            return Ok(Some(DevMachineTouch {
                id: locked.id,
                provisioning: locked.provisioning,
            }));
        }
        // `transaction.atomic()` savepoint around the create (`:88-94`): an
        // IntegrityError (a concurrent create of this id) rolls back to it.
        if insert_in_savepoint(tx, id, user_id, &host_label).await? {
            return Ok(Some(DevMachineTouch {
                id,
                provisioning: enums::RUNNER_PROVISIONING_MANUAL.to_owned(),
            }));
        }
        let relocked = lock_dev_machine_by_id(tx, id).await.map_err(err)?;
        match relocked {
            Some(locked) if locked.owner_id == user_id => {
                touch_dev_machine(tx, &locked, &host_label)
                    .await
                    .map_err(err)?;
                return Ok(Some(DevMachineTouch {
                    id: locked.id,
                    provisioning: locked.provisioning,
                }));
            }
            _ => return Err(DevMachineFail::Ownership),
        }
    }
    if host_label.is_empty() {
        return Ok(None);
    }
    let found = enroll_sql::lock_dev_machine_by_owner_host(&orm(tx), &host_label, user_id)
        .await
        .map_err(|_| DevMachineFail::Server)?;
    if let Some(locked) = found {
        touch_dev_machine(tx, &locked, &host_label)
            .await
            .map_err(err)?;
        return Ok(Some(DevMachineTouch {
            id: locked.id,
            provisioning: locked.provisioning,
        }));
    }
    let fresh = Uuid::new_v4();
    if insert_in_savepoint(tx, fresh, user_id, &host_label).await? {
        return Ok(Some(DevMachineTouch {
            id: fresh,
            provisioning: enums::RUNNER_PROVISIONING_MANUAL.to_owned(),
        }));
    }
    // Legacy race path (`:119-127`): return whatever won, even `None`,
    // with NO touch.
    let winner = enroll_sql::lock_dev_machine_by_owner_host(&orm(tx), &host_label, user_id)
        .await
        .map_err(|_| DevMachineFail::Server)?;
    Ok(winner.map(|winner| DevMachineTouch {
        id: winner.id,
        provisioning: winner.provisioning,
    }))
}

/// The dev-machine create inside a savepoint (sqlx nested transaction):
/// `true` when inserted, `false` when an IntegrityError rolled it back.
async fn insert_in_savepoint(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
    owner_id: Uuid,
    host_label: &str,
) -> Result<bool, DevMachineFail> {
    let mut savepoint = (**tx).begin().await.map_err(|_| DevMachineFail::Server)?;
    match insert_dev_machine(&mut savepoint, id, owner_id, host_label).await {
        Ok(()) => {
            savepoint
                .commit()
                .await
                .map_err(|_| DevMachineFail::Server)?;
            Ok(true)
        }
        Err(error) if is_integrity_violation(&error) => {
            savepoint
                .rollback()
                .await
                .map_err(|_| DevMachineFail::Server)?;
            Ok(false)
        }
        Err(_) => Err(DevMachineFail::Server),
    }
}

// ---------------------------------------------------------------------------
// B-path: `_maybe_mint_machine_token` (`:130-171`) + `_rotate_machine_token`
// ---------------------------------------------------------------------------

/// B2/B3 insert binds (`:159-168,193-202`): id, user, dev machine,
/// workspace, host, hash, fingerprint, label, is_service TRUE, created
/// now, last_used/revoked NULL.
async fn insert_machine_token(
    conn: &mut sqlx::PgConnection,
    user_id: Uuid,
    dev_machine_id: Option<Uuid>,
    workspace_id: Uuid,
    host_label: &str,
    minted: &enroll_tokens::MintedToken,
) -> Result<(), sqlx::Error> {
    pidash_services::domain::tokens::insert_machine_token(
        &pidash_db::orm_tx::TxConn::new(conn),
        &pidash_services::domain::tokens::NewMachineToken {
            id: Uuid::new_v4(),
            user_id,
            dev_machine_id,
            workspace_id,
            host_label: host_label.to_owned(),
            token_hash: minted.hashed.clone(),
            token_fingerprint: minted.fingerprint.clone(),
            label: enroll_sql::machine_token_label(host_label),
            is_service: true,
            created_at: Utc::now(),
        },
    )
    .await
}

/// `_maybe_mint_machine_token` (`:130-171`): locked-exists probe, mint,
/// savepoint insert (`IntegrityError` → `None`).
pub async fn maybe_mint_machine_token(
    tx: &mut Transaction<'_, Postgres>,
    user_id: Uuid,
    workspace_id: Uuid,
    dev_machine_id: Option<Uuid>,
    host_label: &str,
    secret_key: &str,
) -> Result<Option<enroll_tokens::MintedToken>, Response> {
    let locked = enroll_sql::bootstrap_token_exists(
        &orm(tx),
        dev_machine_id,
        host_label,
        user_id,
        workspace_id,
    )
    .await
    .map_err(|_| server_error())?;
    if locked {
        return Ok(None);
    }
    let minted = enroll_tokens::mint_machine_token(secret_key);
    // `transaction.atomic()` savepoint (`:159-171`): IntegrityError → None.
    let mut savepoint = (**tx).begin().await.map_err(|_| server_error())?;
    match insert_machine_token(
        &mut savepoint,
        user_id,
        dev_machine_id,
        workspace_id,
        host_label,
        &minted,
    )
    .await
    {
        Ok(()) => {
            savepoint.commit().await.map_err(|_| server_error())?;
            Ok(Some(minted))
        }
        Err(error) if is_integrity_error(&error) => {
            savepoint.rollback().await.map_err(|_| server_error())?;
            Ok(None)
        }
        Err(_) => Err(server_error()),
    }
}

/// What `_rotate_machine_token` returned: the minted token, a unique
/// collision (the caller folds it into the create name-collision path),
/// or a 500.
pub enum RotateOutcome {
    Collision,
    Server,
}

/// `_rotate_machine_token` (`:174-203`): revoke-then-insert in the
/// caller tx (NOT savepoint-guarded). The machine branch drops `user`
/// from the filter — ported as-is (BUG-rotate-user-omission).
pub async fn rotate_machine_token(
    tx: &mut Transaction<'_, Postgres>,
    user_id: Uuid,
    workspace_id: Uuid,
    dev_machine_id: Option<Uuid>,
    host_label: &str,
    secret_key: &str,
) -> Result<enroll_tokens::MintedToken, RotateOutcome> {
    let with_machine = dev_machine_id.is_some();
    if with_machine {
        pidash_services::domain::tokens::revoke_tokens_for_machine_in_workspace(
            &pidash_db::orm_tx::TxConn::new(tx),
            dev_machine_id.expect("checked is_some"),
            workspace_id,
            Utc::now(),
        )
        .await
        .map_err(|_| RotateOutcome::Server)?;
    } else {
        pidash_services::domain::tokens::revoke_tokens_legacy_host(
            &pidash_db::orm_tx::TxConn::new(tx),
            host_label,
            user_id,
            workspace_id,
            Utc::now(),
        )
        .await
        .map_err(|_| RotateOutcome::Server)?;
    }
    let minted = enroll_tokens::mint_machine_token(secret_key);
    match insert_machine_token(
        tx,
        user_id,
        dev_machine_id,
        workspace_id,
        host_label,
        &minted,
    )
    .await
    {
        Ok(()) => Ok(minted),
        Err(error) if is_integrity_error(&error) => Err(RotateOutcome::Collision),
        Err(_) => Err(RotateOutcome::Server),
    }
}

// ---------------------------------------------------------------------------
// E6/E7: create-endpoint reads + insert
// ---------------------------------------------------------------------------

/// E6a (`:629-637`): explicit workspace slug.
pub async fn workspace_by_slug(
    pool: &sqlx::PgPool,
    slug: &str,
) -> Result<Option<WorkspaceHit>, Response> {
    let row = enroll_sql::workspace_by_slug(&pidash_db::pool::sea_orm_connection(pool), slug)
        .await
        .map_err(|_| server_error())?;
    Ok(row.map(WorkspaceHit::from))
}

/// E6b (`:639-643`): the caller's active memberships, oldest first,
/// probing 2 rows.
pub async fn memberships_for_inference(
    pool: &sqlx::PgPool,
    user_id: Uuid,
) -> Result<Vec<WorkspaceHit>, Response> {
    let rows =
        enroll_sql::memberships_for_inference(&pidash_db::pool::sea_orm_connection(pool), user_id)
            .await
            .map_err(|_| server_error())?;
    Ok(rows.into_iter().map(WorkspaceHit::from).collect())
}

/// E6c (`:664-669`): project by workspace + identifier.
pub async fn project_by_workspace_identifier(
    pool: &sqlx::PgPool,
    workspace_id: Uuid,
    identifier: &str,
) -> Result<Option<ProjectHit>, Response> {
    let row = enroll_sql::project_by_workspace_identifier(
        &pidash_db::pool::sea_orm_connection(pool),
        workspace_id,
        identifier,
    )
    .await
    .map_err(|_| server_error())?;
    Ok(row.map(|(id, identifier)| ProjectHit { id, identifier }))
}

/// E6d-explicit (`:672-673`): pod by name (miss falls through to the
/// default leg — QUIRK-pod-fallthrough).
pub async fn pod_by_name(
    pool: &sqlx::PgPool,
    project_id: Uuid,
    name: &str,
) -> Result<Option<PodHit>, Response> {
    let row = enroll_sql::pod_by_name(&pidash_db::pool::sea_orm_connection(pool), project_id, name)
        .await
        .map_err(|_| server_error())?;
    Ok(row.map(PodHit::from))
}

/// E6d-default (`Pod.default_for_project_id`, `models.py:173-176`).
pub async fn default_pod_for_project(
    pool: &sqlx::PgPool,
    project_id: Uuid,
) -> Result<Option<PodHit>, Response> {
    let row =
        enroll_sql::default_pod_for_project(&pidash_db::pool::sea_orm_connection(pool), project_id)
            .await
            .map_err(|_| server_error())?;
    Ok(row.map(PodHit::from))
}

/// `_next_auto_runner_name` count (`:846`): ALL runners on the dev
/// machine, revoked included. Django `.count()` rendering. The daemon
/// requires names unique per computer, so the pod-only count produced
/// duplicate `runner_001` across pods/workspaces (#221).
pub async fn count_pod_runners(pool: &sqlx::PgPool, pod_id: Uuid) -> Result<i64, Response> {
    let count = enroll_sql::count_pod_runners(&pidash_db::pool::sea_orm_connection(pool), pod_id)
        .await
        .map_err(|_| server_error())?;
    i64::try_from(count).map_err(|_| server_error())
}

/// `#221` fix counterpart: count every runner on this dev machine.
/// Used when a machine identity exists so the auto sequence is
/// machine-wide; otherwise the caller falls back to pod counting.
pub async fn count_machine_runners(
    pool: &sqlx::PgPool,
    dev_machine_id: Uuid,
) -> Result<i64, Response> {
    let count = enroll_sql::count_machine_runners(
        &pidash_db::pool::sea_orm_connection(pool),
        dev_machine_id,
    )
    .await
    .map_err(|_| server_error())?;
    i64::try_from(count).map_err(|_| server_error())
}

#[allow(dead_code)]
/// E7 reuse probe (`:709-720`): kept for back-compat; create now uses
/// `live_pidash_agent_runner_for` (#2910).
pub async fn desktop_reuse_probe(
    tx: &mut Transaction<'_, Postgres>,
    dev_machine_id: Uuid,
    owner_id: Uuid,
    pod_id: Uuid,
    workspace_id: Uuid,
) -> Result<Option<ReuseHit>, Response> {
    let row = enroll_sql::desktop_reuse_probe(
        &orm(tx),
        dev_machine_id,
        owner_id,
        pod_id,
        enums::RUNNER_PROVISIONING_DESKTOP_BUNDLED,
        workspace_id,
    )
    .await
    .map_err(|_| server_error())?;
    Ok(row.map(
        |(id, name, refresh_token_generation, pod_dispatch)| ReuseHit {
            id,
            name,
            refresh_token_generation,
            pod_dispatch,
        },
    ))
}

#[allow(dead_code)]
/// E7 cap count: removed with the cap (#2910); kept dead for back-compat.
pub async fn managed_cap_count(
    tx: &mut Transaction<'_, Postgres>,
    owner_id: Uuid,
    pod_id: Uuid,
    workspace_id: Uuid,
) -> Result<i64, Response> {
    let count = enroll_sql::managed_cap_count(
        &orm(tx),
        owner_id,
        pod_id,
        enums::RUNNER_PROVISIONING_DESKTOP_BUNDLED,
        workspace_id,
        enums::RUNNER_STATUS_REVOKED,
    )
    .await
    .map_err(|_| server_error())?;
    i64::try_from(count).map_err(|_| server_error())
}

/// What the E7 runner insert returned: the new row id, a unique
/// collision (explicit name → 409, auto name → retry), or a 500.
pub enum RunnerInsertOutcome {
    Collision,
    Server,
}

/// E7 runner insert (`:726-735`): the 32-column `INSERT` in
/// `COLUMNS` order (`Runner.save()`'s auto-resolve is a no-op — `pod`
/// is always set).
#[allow(clippy::too_many_arguments)]
pub async fn insert_runner(
    tx: &mut Transaction<'_, Postgres>,
    owner_id: Uuid,
    workspace_id: Uuid,
    dev_machine_id: Option<Uuid>,
    pod_id: Uuid,
    name: &str,
    host_label: &str,
    provisioning: &str,
) -> Result<Uuid, RunnerInsertOutcome> {
    let id = Uuid::new_v4();
    let inserted = enroll_sql::insert_runner(
        &orm(tx),
        &enroll_sql::NewRunner {
            id,
            owner_id,
            workspace_id,
            dev_machine_id,
            pod_id,
            name,
            host_label,
            provisioning,
            status: enums::RUNNER_STATUS_OFFLINE,
            now: Utc::now(),
        },
    )
    .await;
    match inserted {
        Ok(()) => Ok(id),
        Err(error) if is_integrity_violation(&error) => Err(RunnerInsertOutcome::Collision),
        Err(_) => Err(RunnerInsertOutcome::Server),
    }
}

// ---------------------------------------------------------------------------
// Response bodies (F7; key order is the wire order)
// ---------------------------------------------------------------------------

/// `GET /api/v1/runner/health/` 200 (`register.py:28`).
pub const HEALTH_BODY: &str = r#"{"ok":true,"protocol_version":3}"#;

/// `POST /api/runners/invites/` 410 (`:217-224`).
pub const INVITE_GONE_BODY: &str = r#"{"error":"legacy_enrollment_disabled","error_description":"Use `pidash auth login` and `pidash runner add` to register runners."}"#;

/// `POST /api/runners/<rid>/revive/` 410 (`:491-500`).
pub const REVIVE_GONE_BODY: &str = r#"{"error":"legacy_enrollment_disabled","error_description":"Delete this runner and run `pidash runner add` from the authenticated target machine."}"#;

/// Enroll/create 201 shared envelope fields (`:361-374,771-787`).
/// The create 201 adds `provisioning` / `pod_dispatch` / `created`
/// (NEWPIDASH-58 Drift from PIDESKAPP-206); enroll carries none of them.
pub struct EnrollmentBody<'a> {
    pub runner_id: &'a str,
    pub runner_name: &'a str,
    pub refresh_token: &'a str,
    pub access_token: &'a str,
    pub access_token_expires_at: String,
    pub refresh_token_generation: i32,
    pub workspace_slug: &'a str,
    pub pod_slug: &'a str,
    pub project_identifier: &'a str,
    pub machine_token: Option<&'a str>,
    pub provisioning: Option<&'a str>,
    pub pod_dispatch: Option<&'a str>,
    pub created: Option<bool>,
    pub dev_machine_id: Option<&'a str>,
}

/// The enroll 201 (`:361-377`) and create 201 (`:771-787`): shared key
/// order; the create 201 inserts `provisioning` / `pod_dispatch` /
/// `created` after `machine_token_minted`; `machine_token` is present
/// ONLY when minted (appended last).
pub fn enrollment_body(fields: &EnrollmentBody<'_>) -> String {
    let mut body = Map::with_capacity(16);
    body.insert(
        "runner_id".to_owned(),
        Value::String(fields.runner_id.to_owned()),
    );
    body.insert(
        "runner_name".to_owned(),
        Value::String(fields.runner_name.to_owned()),
    );
    body.insert(
        "refresh_token".to_owned(),
        Value::String(fields.refresh_token.to_owned()),
    );
    body.insert(
        "access_token".to_owned(),
        Value::String(fields.access_token.to_owned()),
    );
    body.insert(
        "access_token_expires_at".to_owned(),
        Value::String(fields.access_token_expires_at.clone()),
    );
    body.insert(
        "refresh_token_generation".to_owned(),
        Value::Number(fields.refresh_token_generation.into()),
    );
    body.insert(
        "workspace_slug".to_owned(),
        Value::String(fields.workspace_slug.to_owned()),
    );
    body.insert(
        "pod_slug".to_owned(),
        Value::String(fields.pod_slug.to_owned()),
    );
    body.insert(
        "project_identifier".to_owned(),
        Value::String(fields.project_identifier.to_owned()),
    );
    body.insert(
        "long_poll_interval_secs".to_owned(),
        Value::Number(LONG_POLL_INTERVAL_SECS.into()),
    );
    body.insert(
        "protocol_version".to_owned(),
        Value::Number(ENROLL_PROTOCOL_VERSION.into()),
    );
    body.insert(
        "machine_token_minted".to_owned(),
        Value::Bool(fields.machine_token.is_some()),
    );
    if let Some(provisioning) = fields.provisioning {
        body.insert(
            "provisioning".to_owned(),
            Value::String(provisioning.to_owned()),
        );
        body.insert(
            "pod_dispatch".to_owned(),
            Value::String(fields.pod_dispatch.unwrap_or("pod_member").to_owned()),
        );
        body.insert(
            "created".to_owned(),
            Value::Bool(fields.created.unwrap_or(true)),
        );
    }
    if let Some(token) = fields.machine_token {
        body.insert("machine_token".to_owned(), Value::String(token.to_owned()));
    }
    if let Some(dev_machine_id) = fields.dev_machine_id {
        body.insert(
            "dev_machine_id".to_owned(),
            Value::String(dev_machine_id.to_owned()),
        );
    }
    Value::Object(body).to_string()
}

/// The ticket 201 (`:847-850`): exactly `ticket` + `expires_in_secs`.
pub fn ticket_body(ticket: &str) -> String {
    serde_json::json!({ "ticket": ticket, "expires_in_secs": TICKET_TTL_SECS }).to_string()
}

/// The redeem 201 (`:925-931`).
pub fn redeem_body(machine_token: &str, host_label: &str, workspace_slug: &str) -> String {
    let mut body = Map::with_capacity(3);
    body.insert(
        "machine_token".to_owned(),
        Value::String(machine_token.to_owned()),
    );
    body.insert(
        "host_label".to_owned(),
        Value::String(host_label.to_owned()),
    );
    body.insert(
        "workspace_slug".to_owned(),
        Value::String(workspace_slug.to_owned()),
    );
    Value::Object(body).to_string()
}

/// `int(time.time())` for JWT `iat`/`exp` (`tokens.py:153`).
fn unix_now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs() as i64)
        .unwrap_or(0)
}

// ---------------------------------------------------------------------------
// `GET /api/v1/runner/health/`
// ---------------------------------------------------------------------------

/// `HealthEndpoint.get` (`register.py:23-28`): AllowAny + the inherited
/// anon throttle, no DB touch.
pub async fn health(State(state): State<AppState>, req: Request<axum::body::Body>) -> Response {
    view_response(health_inner(State(state), req).await, ALLOW_HEALTH)
}

async fn health_inner(State(state): State<AppState>, req: Request<axum::body::Body>) -> Response {
    let remote_addr = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|info| info.0);
    if let Err(denied) = check_anon_throttle(&state, req.headers(), remote_addr).await {
        return denied;
    }
    json_response(StatusCode::OK, HEALTH_BODY.to_owned())
}

// ---------------------------------------------------------------------------
// `POST /api/v1/runner/runners/enroll/`
// ---------------------------------------------------------------------------

/// `RunnerEnrollEndpoint.post` (`:274-377`): AllowAny + anon throttle,
/// serializer gate, one-time-token redeem tx, refresh+access mint,
/// dev-machine attach, optional rename, machine-token bootstrap.
pub async fn enroll_runner(
    State(state): State<AppState>,
    req: Request<axum::body::Body>,
) -> Response {
    view_response(
        enroll_runner_inner(State(state), req).await,
        enroll_auth::ALLOW_POST,
    )
}

async fn enroll_runner_inner(
    State(state): State<AppState>,
    req: Request<axum::body::Body>,
) -> Response {
    let remote_addr = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|info| info.0);
    if let Err(denied) = check_anon_throttle(&state, req.headers(), remote_addr).await {
        return denied;
    }
    let pool = match pool_of(&state) {
        Ok(pool) => pool,
        Err(response) => return response,
    };
    let secret = state.settings().secret_key.clone();
    let data = match read_request_data(&state, req).await {
        Ok(data) => data,
        Err(response) => return response,
    };
    let validated = match enroll_shapes::validate_enroll_request(&data) {
        Ok(validated) => validated,
        Err(errors) => return json_response(StatusCode::BAD_REQUEST, errors.to_string()),
    };
    let machine_fingerprint =
        match pidash_services::runner_enroll::machine_identity::parse_machine_fingerprint_json(
            data.as_object()
                .and_then(|obj| obj.get("machine_fingerprint")),
        ) {
            Ok(fp) => fp,
            Err(_) => {
                return json_response(
                    StatusCode::BAD_REQUEST,
                    error_body("invalid_machine_fingerprint"),
                );
            }
        };

    let token_hash = pidash_auth::token::hash_token(&validated.enrollment_token, secret.as_bytes());
    let dev_machine_id = match validated.dev_machine_id {
        Some(ref raw) => match raw.parse::<Uuid>() {
            Ok(id) => Some(id),
            Err(_) => return server_error(),
        },
        None => None,
    };
    // The request label is sliced WITHOUT stripping
    // (QUIRK-enroll-host-not-stripped); the D-path strips its own copy.
    let host_label = enroll_sql::slice_host_label(&validated.host_label);
    let body_name = enroll_sql::normalize_body_name(&validated.name);

    let system_actor = match pidash_services::domain::identity::agent_system_user_id(pool).await {
        Ok(actor) => actor,
        Err(_) => return server_error(),
    };

    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(_) => return server_error(),
    };
    let Some(runner) = (match fetch_enroll_runner(&mut tx, &token_hash).await {
        Ok(row) => row,
        Err(response) => return response,
    }) else {
        return json_response(
            StatusCode::UNAUTHORIZED,
            error_body("invalid_or_expired_enrollment_token"),
        );
    };
    if runner.revoked_at.is_some() {
        return json_response(StatusCode::CONFLICT, error_body("runner_revoked"));
    }
    if runner.enrolled_at.is_some() {
        return json_response(
            StatusCode::CONFLICT,
            error_body("enrollment_token_already_used"),
        );
    }

    let refresh = enroll_tokens::mint_refresh_token(&secret);
    let runner_id_str = runner.runner_id.to_string();
    let owner_id_str = runner.owner_id.to_string();
    let workspace_id_str = runner.workspace_id.to_string();
    let access = match enroll_tokens::mint_access_token_with_keys(
        &enroll_tokens::MintParams {
            runner_id: &runner_id_str,
            user_id: &owner_id_str,
            workspace_id: &workspace_id_str,
            rtg: 1,
            ttl_secs: None,
            default_ttl_secs: state.settings().runner.access_token_ttl_secs,
            now_unix: unix_now_secs(),
        },
        &[],
        &secret,
    ) {
        Ok(access) => access,
        Err(_) => return server_error(),
    };
    let (dev_machine_id_resolved, merge_outcomes) = {
        use pidash_services::runner_enroll::machine_identity::{
            resolve_dev_machine, ResolveError, ResolveMachineInput,
        };
        match resolve_dev_machine(
            &mut tx,
            &ResolveMachineInput {
                user_id: runner.owner_id,
                dev_machine_id,
                host_label: &host_label,
                fingerprint: &machine_fingerprint,
                provisioning: None,
                actor_id: system_actor,
                now: Utc::now(),
            },
        )
        .await
        {
            Ok(Some(resolved)) => (Some(resolved.machine.id), resolved.merge_outcomes),
            Ok(None) => (None, Vec::new()),
            Err(ResolveError::Ownership) => {
                return json_response(StatusCode::NOT_FOUND, error_body("dev_machine_not_found"));
            }
            Err(ResolveError::Db(_)) => return server_error(),
        }
    };
    let stored_host = runner.host_label.clone();
    let enrolled_host = enroll_sql::enroll_host_label(&host_label, &stored_host).to_owned();
    if let Err(response) = mark_runner_enrolled(
        &mut tx,
        runner.runner_id,
        dev_machine_id_resolved,
        &enrolled_host,
        &refresh.hashed,
        &refresh.fingerprint,
        &body_name,
        Utc::now(),
    )
    .await
    {
        return response;
    }
    let machine_minted = if host_label.is_empty() {
        None
    } else {
        match maybe_mint_machine_token(
            &mut tx,
            runner.owner_id,
            runner.workspace_id,
            dev_machine_id_resolved,
            &host_label,
            &secret,
        )
        .await
        {
            Ok(minted) => minted,
            Err(response) => return response,
        }
    };
    if tx.commit().await.is_err() {
        return server_error();
    }
    super::machine_identity::fire_merge_outcomes(pool, &state, runner.owner_id, &merge_outcomes)
        .await;

    let runner_name = if body_name.is_empty() {
        runner.name.clone()
    } else {
        body_name
    };
    json_response(
        StatusCode::CREATED,
        enrollment_body(&EnrollmentBody {
            runner_id: &runner_id_str,
            runner_name: &runner_name,
            refresh_token: &refresh.raw,
            access_token: &access.raw,
            access_token_expires_at: render_isoformat(access.expires_at),
            refresh_token_generation: 1,
            workspace_slug: &runner.workspace_slug,
            pod_slug: &runner.pod_name,
            project_identifier: &runner.project_identifier,
            // Enroll 201 (`enrollment.py:334-350`): no create trio.
            machine_token: machine_minted.as_ref().map(|minted| minted.raw.as_str()),
            provisioning: None,
            pod_dispatch: None,
            created: None,
            dev_machine_id: None,
        }),
    )
}

// ---------------------------------------------------------------------------
// `POST /api/v1/runner/runners/`
// ---------------------------------------------------------------------------

/// One create-attempt input (`:691-744`).
struct CreateAttempt<'a> {
    user_id: Uuid,
    workspace_id: Uuid,
    workspace_slug: &'a str,
    pod_id: Uuid,
    project_id: Uuid,
    project_identifier: &'a str,
    dev_machine_id: Option<Uuid>,
    host_label: &'a str,
    machine_fingerprint: &'a str,
    system_actor: Uuid,
    body_name: &'a str,
    agent_kind: &'a str,
    secret_key: &'a str,
    has_machine_token: bool,
    auth_token: &'a str,
}

/// One create-attempt result: done (commit), a name collision (roll
/// back + retry/`runner_name_taken`), a refusal (direct response, no
/// retry), an ownership 404, or a 500.
enum Attempt {
    Done(AttemptDone),
    Collision(bool),
    Refusal(
        Response,
        Vec<pidash_services::runner_enroll::machine_merge::MergeOutcome>,
    ),
    Ownership,
    Server,
}

/// A finished attempt: the row identity + an optional rotated token.
/// `provisioning` / `pod_dispatch` / `created` are the create-201
/// envelope additions (NEWPIDASH-58): `created` is false on the
/// desktop-reuse return.
struct AttemptDone {
    runner_id: Uuid,
    runner_name: String,
    generation: i32,
    minted: Option<enroll_tokens::MintedToken>,
    provisioning: String,
    pod_dispatch: String,
    created: bool,
    dev_machine_id: Option<Uuid>,
    merge_outcomes: Vec<pidash_services::runner_enroll::machine_merge::MergeOutcome>,
}

/// Refuse native-agent enrollment when the installed edition cannot serve
/// this account. A cloud profile must not be gated by the CE-only defaults.
/// The profile is resolved by the caller *before* the enrollment
/// transaction opens: the lookup takes its own pool connection and may call
/// the edition seam, neither of which may happen while `tx` holds one.
fn engine_refusal_for_profile(
    enabled: bool,
    profile: &pidash_services::extensions::PidashAgentProfile,
) -> Option<Response> {
    let (available, pause_reason) = engine_cred::pidash_agent_profile_for_user(enabled, profile);
    if available {
        return None;
    }
    Some(json_response(
        StatusCode::CONFLICT,
        serde_json::json!({
            "error": "engine_unavailable",
            "reason_code": pause_reason,
            "profile_reason_code": profile.reason_code,
            "error_description": "This Open Dash instance cannot serve the built-in engine for this account.",
        })
        .to_string(),
    ))
}

/// One attempt of the create retry loop (`:691-744`): dev-machine
/// attach, engine/manual branch, live-engine dedupe, runner insert,
/// APIToken-path rotate + `deactivate_api_token`.
async fn create_attempt(
    engine_profile: Option<&pidash_services::extensions::PidashAgentProfile>,
    tx: &mut Transaction<'_, Postgres>,
    params: &CreateAttempt<'_>,
    settings: &pidash_db::config::Settings,
) -> Attempt {
    use pidash_services::runner_enroll::machine_identity::{
        resolve_dev_machine, ResolveError, ResolveMachineInput,
    };
    let (dev_machine, merge_outcomes) = match resolve_dev_machine(
        tx,
        &ResolveMachineInput {
            user_id: params.user_id,
            dev_machine_id: params.dev_machine_id,
            host_label: params.host_label,
            fingerprint: params.machine_fingerprint,
            provisioning: None,
            actor_id: params.system_actor,
            now: Utc::now(),
        },
    )
    .await
    {
        Ok(Some(resolved)) => (Some(resolved.machine), resolved.merge_outcomes),
        Ok(None) => (None, Vec::new()),
        Err(ResolveError::Ownership) => return Attempt::Ownership,
        Err(ResolveError::Db(_)) => return Attempt::Server,
    };
    let dev_machine_id = dev_machine.as_ref().map(|dev| dev.id);
    let legacy_machine = dev_machine
        .as_ref()
        .is_some_and(|dev| dev.provisioning == enums::RUNNER_PROVISIONING_DESKTOP_BUNDLED);
    let wants_pidash_agent =
        params.agent_kind == "engine" || (params.agent_kind.is_empty() && legacy_machine);
    let (provisioning, name, pidash_agent_named) = if !wants_pidash_agent {
        (
            enums::RUNNER_PROVISIONING_MANUAL.to_owned(),
            None::<String>,
            false,
        )
    } else {
        if dev_machine_id.is_none() {
            return Attempt::Refusal(
                json_response(StatusCode::BAD_REQUEST, error_body("dev_machine_required")),
                merge_outcomes,
            );
        }
        let machine_id = dev_machine_id.unwrap();
        if !legacy_machine {
            // `agent_kind == "engine"` here (an empty kind only wants the
            // agent on a legacy machine), so the caller resolved a profile.
            let Some(profile) = engine_profile else {
                return Attempt::Server;
            };
            if let Some(refusal) =
                engine_refusal_for_profile(settings.pidash_agent.enabled, profile)
            {
                return Attempt::Refusal(refusal, merge_outcomes);
            }
            // Credential check (live now, not stored).
            if !has_live_credential(tx, machine_id, settings).await {
                let Some(stored) = fetch_dev_machine_full(tx, machine_id).await else {
                    return Attempt::Server;
                };
                let state = engine_cred::current_pidash_agent_sign_in_state(
                    &stored.engine_sign_in_state,
                    stored
                        .engine_credential_expires_at
                        .map(|t| t.with_timezone(&chrono::Utc)),
                    Utc::now(),
                );
                return Attempt::Refusal(
                    json_response(
                        StatusCode::CONFLICT,
                        serde_json::json!({
                            "error": "engine_unavailable",
                            "reason_code": "engine_sign_in_required",
                            "engine_sign_in_state": state,
                            "error_description": "Sign the built-in engine in on this computer first (`opendash login --engine`, or `pidash login --engine`).",
                        })
                        .to_string(),
                    ),
                    merge_outcomes,
                );
            }
        }
        // At most one live engine runner per (machine, project).
        match enroll_sql::live_pidash_agent_runner_for(
            &pidash_db::orm_tx::TxConn::new(&mut *tx),
            machine_id,
            params.project_id,
        )
        .await
        {
            Ok(Some(hit)) => {
                let mut runner_name = hit.name.clone();
                if !legacy_machine && !runner_name.starts_with("builtin-") {
                    use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
                    let Some(machine) = fetch_dev_machine_full(tx, machine_id).await else {
                        return Attempt::Server;
                    };
                    let taken = match enroll_sql::taken_names(
                        &pidash_db::orm_tx::TxConn::new(&mut *tx),
                        machine_id,
                        hit.pod_id,
                        Some(hit.id),
                    )
                    .await
                    {
                        Ok(taken) => taken,
                        Err(_) => return Attempt::Server,
                    };
                    let base = pidash_agent_naming::pidash_agent_runner_base_name(
                        machine_id,
                        &machine.host_label,
                        &machine.label,
                        params.workspace_slug,
                        params.project_id,
                        params.project_identifier,
                    );
                    runner_name = enroll_sql::engine_runner_name_from_base(&base, &taken);
                    if runner_name != hit.name
                        && pidash_db::entity::runner::Entity::update_many()
                            .col_expr(
                                pidash_db::entity::runner::Column::Name,
                                sea_orm::sea_query::Expr::value(runner_name.clone()),
                            )
                            .col_expr(
                                pidash_db::entity::runner::Column::UpdatedAt,
                                sea_orm::sea_query::Expr::value(Utc::now()),
                            )
                            .filter(pidash_db::entity::runner::Column::Id.eq(hit.id))
                            .exec(&pidash_db::orm_tx::TxConn::new(&mut *tx))
                            .await
                            .is_err()
                    {
                        return Attempt::Server;
                    }
                }
                // `runner.pod_dispatch` verbatim (`:797`): pre-#2910 rows
                // may carry `pod_member`; never force `pinned_only`.
                let pod_dispatch = match fetch_runner_pod_dispatch(tx, hit.id).await {
                    Some(d) => d,
                    None => return Attempt::Server,
                };
                return Attempt::Done(AttemptDone {
                    runner_id: hit.id,
                    runner_name,
                    generation: hit.generation,
                    minted: None,
                    provisioning: enums::RUNNER_PROVISIONING_DESKTOP_BUNDLED.to_owned(),
                    pod_dispatch,
                    created: false,
                    dev_machine_id,
                    merge_outcomes,
                });
            }
            Ok(None) => {}
            Err(_) => return Attempt::Server,
        }
        if legacy_machine {
            (
                enums::RUNNER_PROVISIONING_DESKTOP_BUNDLED.to_owned(),
                None::<String>,
                false,
            )
        } else {
            let Some(machine) = fetch_dev_machine_full(tx, machine_id).await else {
                return Attempt::Server;
            };
            let base = pidash_agent_naming::pidash_agent_runner_base_name(
                machine_id,
                &machine.host_label,
                &machine.label,
                params.workspace_slug,
                params.project_id,
                params.project_identifier,
            );
            let taken = match enroll_sql::taken_names(
                &pidash_db::orm_tx::TxConn::new(&mut *tx),
                machine_id,
                params.pod_id,
                None,
            )
            .await
            {
                Ok(taken) => taken,
                Err(_) => return Attempt::Server,
            };
            (
                enums::RUNNER_PROVISIONING_DESKTOP_BUNDLED.to_owned(),
                Some(enroll_sql::engine_runner_name_from_base(&base, &taken)),
                true,
            )
        }
    };
    let name = if let Some(engine_name) = name {
        engine_name
    } else if !params.body_name.is_empty() {
        params.body_name.to_owned()
    } else {
        // #221: auto names must be unique per dev machine (daemon
        // validates across the whole computer), not per pod. When a
        // machine identity exists, count across the machine; otherwise
        // fall back to the pod count for legacy callers with no
        // host_label/machine id.
        let conn = pidash_db::orm_tx::TxConn::new(&mut *tx);
        let count = match dev_machine_id {
            Some(mid) => enroll_sql::count_machine_runners(&conn, mid).await,
            None => enroll_sql::count_pod_runners(&conn, params.pod_id).await,
        };
        match count {
            Ok(count) => next_auto_runner_name(count as i64),
            Err(_) => return Attempt::Server,
        }
    };
    let runner_id = match insert_runner(
        tx,
        params.user_id,
        params.workspace_id,
        dev_machine_id,
        params.pod_id,
        &name,
        params.host_label,
        &provisioning,
    )
    .await
    {
        Ok(id) => id,
        Err(RunnerInsertOutcome::Collision) => return Attempt::Collision(pidash_agent_named),
        Err(RunnerInsertOutcome::Server) => return Attempt::Server,
    };
    let pod_dispatch = if provisioning == enums::RUNNER_PROVISIONING_DESKTOP_BUNDLED {
        "pinned_only".to_owned()
    } else {
        "pod_member".to_owned()
    };
    let mut minted = None;
    if !params.has_machine_token && !params.host_label.is_empty() {
        match rotate_machine_token(
            tx,
            params.user_id,
            params.workspace_id,
            dev_machine_id,
            params.host_label,
            params.secret_key,
        )
        .await
        {
            Ok(rotated) => minted = Some(rotated),
            Err(RotateOutcome::Collision) => return Attempt::Collision(pidash_agent_named),
            Err(RotateOutcome::Server) => return Attempt::Server,
        }
        if deactivate_api_token(
            &pidash_db::orm_tx::TxConn::new(tx),
            Some(params.auth_token),
            true,
            Utc::now(),
        )
        .await
        .is_err()
        {
            return Attempt::Server;
        }
    }
    Attempt::Done(AttemptDone {
        runner_id,
        runner_name: name,
        generation: 0,
        minted,
        provisioning,
        pod_dispatch,
        created: true,
        dev_machine_id,
        merge_outcomes,
    })
}

// Small helpers for create_attempt (keep the engine surface in one place).
async fn fetch_dev_machine_full(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
) -> Option<pidash_db::entity::dev_machine::Model> {
    use sea_orm::EntityTrait;
    let conn = pidash_db::orm_tx::TxConn::new(&mut *tx);
    pidash_db::entity::dev_machine::Entity::find_by_id(id)
        .one(&conn)
        .await
        .ok()
        .flatten()
}

async fn fetch_runner_pod_dispatch(tx: &mut Transaction<'_, Postgres>, id: Uuid) -> Option<String> {
    use sea_orm::{EntityTrait, QuerySelect};
    let conn = pidash_db::orm_tx::TxConn::new(&mut *tx);
    pidash_db::entity::runner::Entity::find_by_id(id)
        .select_only()
        .column(pidash_db::entity::runner::Column::PodDispatch)
        .into_tuple::<String>()
        .one(&conn)
        .await
        .ok()
        .flatten()
}

async fn has_live_credential(
    tx: &mut Transaction<'_, Postgres>,
    machine_id: Uuid,
    _settings: &pidash_db::config::Settings,
) -> bool {
    let Some(machine) = fetch_dev_machine_full(tx, machine_id).await else {
        return false;
    };
    engine_cred::has_live_pidash_agent_credential(
        &machine.engine_sign_in_state,
        machine
            .engine_credential_expires_at
            .map(|t| t.with_timezone(&chrono::Utc)),
        Utc::now(),
    )
}

/// `RunnerCreateEndpoint.post` (`:571-787`): `X-Api-Key` auth, workspace
/// resolve (explicit / single-membership infer / 400s), project + pod
/// resolve, name validate-or-autoname with the 5-retry loop,
/// desktop-bundled recover-or-cap, APIToken-path rotate.
pub async fn create_runner(
    State(state): State<AppState>,
    req: Request<axum::body::Body>,
) -> Response {
    view_response(
        create_runner_inner(State(state), req).await,
        enroll_auth::ALLOW_POST,
    )
}

async fn create_runner_inner(
    State(state): State<AppState>,
    req: Request<axum::body::Body>,
) -> Response {
    let pool = match pool_of(&state) {
        Ok(pool) => pool,
        Err(response) => return response,
    };
    let secret = state.settings().secret_key.clone();
    let auth = match enroll_auth::authenticate_api_key(pool, secret.as_bytes(), req.headers()).await
    {
        Err(response) => return response,
        Ok(enroll_auth::ApiKeyOutcome::Missing) => {
            return not_authenticated();
        }
        Ok(enroll_auth::ApiKeyOutcome::Invalid) => {
            return auth_denied(enroll_auth::CODE_GIVEN_API_TOKEN_NOT_VALID, None);
        }
        Ok(enroll_auth::ApiKeyOutcome::Authenticated(auth)) => auth,
    };
    let user_id = auth.user_id;
    let data = match read_request_data(&state, req).await {
        Ok(data) => data,
        Err(response) => return response,
    };
    let mut workspace_slug = match frame_stripped(&data, "workspace_slug") {
        Ok(value) => value,
        Err(response) => return response,
    };
    let project_identifier = match frame_stripped(&data, "project") {
        Ok(value) => value,
        Err(response) => return response,
    };
    let dev_machine_id_raw = match frame_stripped(&data, "dev_machine_id") {
        Ok(value) => value,
        Err(response) => return response,
    };
    let mut host_label = match frame_text(&data, "host_label", 255) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let body_name = match frame_text(&data, "name", 128) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let pod_name = match frame_stripped(&data, "pod") {
        Ok(value) => value,
        Err(response) => return response,
    };
    let machine_fingerprint =
        match pidash_services::runner_enroll::machine_identity::parse_machine_fingerprint_json(
            data.as_object()
                .and_then(|obj| obj.get("machine_fingerprint")),
        ) {
            Ok(fp) => fp,
            Err(_) => {
                return json_response(
                    StatusCode::BAD_REQUEST,
                    error_body("invalid_machine_fingerprint"),
                );
            }
        };
    // `agent_kind` (CLI field; `agent` alias): `engine` asks for the
    // Open Dash Agent runner. Never read from the body as provisioning.
    // Python `or` chain: the first *truthy* leg wins, then `str()`
    // coercion (`enrollment.py:575`): `agent_kind=""` falls through to
    // `agent`, while a truthy non-string renders via `py_str`.
    let agent_kind = {
        let picked = ["agent_kind", "agent"]
            .into_iter()
            .find_map(|key| data.get(key).filter(|v| py_truthy(v)));
        let rendered = picked.map(pidash_compat::py::py_str).unwrap_or_default();
        py_strip(&rendered).to_lowercase()
    };

    if project_identifier.is_empty() {
        return json_response(StatusCode::BAD_REQUEST, error_body("project is required"));
    }
    let mut dev_machine_id: Option<Uuid> = None;
    if !dev_machine_id_raw.is_empty() {
        match dev_machine_id_raw.parse::<Uuid>() {
            Ok(id) => dev_machine_id = Some(id),
            Err(_) => {
                return json_response(
                    StatusCode::BAD_REQUEST,
                    error_body("invalid_dev_machine_id"),
                );
            }
        }
    }
    if let Some(token) = auth.machine_token.as_ref() {
        let Some(token_slug) = token.workspace_slug.as_deref() else {
            return server_error();
        };
        if !workspace_slug.is_empty() && workspace_slug != token_slug {
            return json_response(StatusCode::NOT_FOUND, error_body("workspace_not_found"));
        }
        workspace_slug = token_slug.to_owned();
        if let Some(bound) = token.dev_machine_id {
            if let Some(id) = dev_machine_id.filter(|id| *id != bound) {
                let db = pidash_db::pool::sea_orm_connection(pool);
                let merged_into_bound =
                    pidash_services::runner_enroll::machine_identity::merged_survivor_id(&db, id)
                        .await
                        .ok()
                        .flatten()
                        == Some(bound);
                if !merged_into_bound {
                    return json_response(
                        StatusCode::FORBIDDEN,
                        error_body("dev_machine_token_mismatch"),
                    );
                }
            }
            dev_machine_id = Some(bound);
        }
        if host_label.is_empty() {
            host_label = token.host_label.clone();
        }
    }
    if !body_name.is_empty() && !enroll_shapes::runner_name_is_valid(&body_name) {
        return json_response(
            StatusCode::BAD_REQUEST,
            error_desc_body(
                "invalid_runner_name",
                enroll_shapes::RUNNER_NAME_VIEW_MESSAGE,
            ),
        );
    }

    let workspace = if !workspace_slug.is_empty() {
        let hit = match workspace_by_slug(pool, &workspace_slug).await {
            Ok(hit) => hit,
            Err(response) => return response,
        };
        let Some(hit) = hit else {
            return json_response(StatusCode::NOT_FOUND, error_body("workspace_not_found"));
        };
        match workspace_member_exists(pool, hit.id, user_id).await {
            Ok(true) => hit,
            Ok(false) => {
                return json_response(StatusCode::NOT_FOUND, error_body("workspace_not_found"));
            }
            Err(response) => return response,
        }
    } else {
        let memberships = match memberships_for_inference(pool, user_id).await {
            Ok(memberships) => memberships,
            Err(response) => return response,
        };
        if memberships.is_empty() {
            return json_response(
                StatusCode::BAD_REQUEST,
                error_desc_body(
                    "no_workspace_membership",
                    "Caller is not a member of any workspace.",
                ),
            );
        }
        if memberships.len() > 1 {
            return json_response(
                StatusCode::BAD_REQUEST,
                error_desc_body(
                    "workspace_slug_required",
                    "Caller belongs to multiple workspaces — pass workspace_slug to pick one.",
                ),
            );
        }
        memberships
            .into_iter()
            .next()
            .expect("exactly one membership")
    };

    let project =
        match project_by_workspace_identifier(pool, workspace.id, &project_identifier).await {
            Ok(Some(project)) => project,
            Ok(None) => {
                return json_response(StatusCode::NOT_FOUND, error_body("project_not_found"));
            }
            Err(response) => return response,
        };

    let mut pod = None;
    if !pod_name.is_empty() {
        match pod_by_name(pool, project.id, &pod_name).await {
            Ok(hit) => pod = hit,
            Err(response) => return response,
        }
    }
    if pod.is_none() {
        match default_pod_for_project(pool, project.id).await {
            Ok(hit) => pod = hit,
            Err(response) => return response,
        }
    }
    let Some(pod) = pod else {
        return json_response(
            StatusCode::CONFLICT,
            error_body("project_has_no_default_pod"),
        );
    };

    let settings = state.settings().clone();
    // Resolve the installed edition's agent profile before any enrollment
    // transaction: it needs its own pool connection (and may call the
    // edition seam), which must not be acquired while `tx` holds one.
    let engine_profile = if agent_kind == "engine" {
        match crate::pidash_agent::endpoints::account_agent_profile(&state, user_id).await {
            Ok(profile) => Some(profile),
            Err(response) => return response,
        }
    } else {
        None
    };
    let system_actor = match pidash_services::domain::identity::agent_system_user_id(pool).await {
        Ok(actor) => actor,
        Err(_) => return server_error(),
    };
    let mut attempts = 0u32;
    let mut finished: Option<AttemptDone> = None;
    while attempts < MAX_AUTO_NAME_RETRIES {
        attempts += 1;
        let mut tx = match pool.begin().await {
            Ok(tx) => tx,
            Err(_) => return server_error(),
        };
        let attempt = create_attempt(
            engine_profile.as_ref(),
            &mut tx,
            &CreateAttempt {
                user_id,
                workspace_id: workspace.id,
                workspace_slug: &workspace.slug,
                pod_id: pod.id,
                project_id: project.id,
                project_identifier: &project.identifier,
                dev_machine_id,
                host_label: &host_label,
                machine_fingerprint: &machine_fingerprint,
                system_actor,
                body_name: &body_name,
                agent_kind: &agent_kind,
                secret_key: &secret,
                has_machine_token: auth.machine_token.is_some(),
                auth_token: &auth.auth_token,
            },
            &settings,
        )
        .await;
        match attempt {
            Attempt::Done(done) => {
                if tx.commit().await.is_err() {
                    return server_error();
                }
                super::machine_identity::fire_merge_outcomes(
                    pool,
                    &state,
                    user_id,
                    &done.merge_outcomes,
                )
                .await;
                finished = Some(done);
                break;
            }
            Attempt::Collision(pidash_agent_named) => {
                let _ = tx.rollback().await;
                if !body_name.is_empty() && !pidash_agent_named {
                    return json_response(StatusCode::CONFLICT, error_body("runner_name_taken"));
                }
            }
            Attempt::Refusal(response, merge_outcomes) => {
                // Django returns from inside `atomic()` (`:713-715`), so the
                // dev-machine touch/create commits; only a commit failure
                // 500s here. Commit (not rollback) to keep the touch.
                if tx.commit().await.is_err() {
                    return server_error();
                }
                super::machine_identity::fire_merge_outcomes(
                    pool,
                    &state,
                    user_id,
                    &merge_outcomes,
                )
                .await;
                return response;
            }
            Attempt::Ownership => {
                return json_response(StatusCode::NOT_FOUND, error_body("dev_machine_not_found"));
            }
            Attempt::Server => return server_error(),
        }
    }
    let Some(done) = finished else {
        tracing::warn!(
            attempts = MAX_AUTO_NAME_RETRIES,
            "RunnerCreateEndpoint: gave up after auto-name attempts"
        );
        return json_response(
            StatusCode::CONFLICT,
            error_body("could_not_allocate_runner_name"),
        );
    };

    let runner_id_str = done.runner_id.to_string();
    let dev_machine_id_str = done.dev_machine_id.map(|id| id.to_string());
    json_response(
        StatusCode::CREATED,
        enrollment_body(&EnrollmentBody {
            runner_id: &runner_id_str,
            runner_name: &done.runner_name,
            refresh_token: "",
            access_token: "",
            access_token_expires_at: render_isoformat(Utc::now()),
            refresh_token_generation: done.generation,
            workspace_slug: &workspace.slug,
            pod_slug: &pod.name,
            project_identifier: &project.identifier,
            machine_token: done.minted.as_ref().map(|minted| minted.raw.as_str()),
            provisioning: Some(&done.provisioning),
            pod_dispatch: Some(&done.pod_dispatch),
            created: Some(done.created),
            dev_machine_id: dev_machine_id_str.as_deref(),
        }),
    )
}

// ---------------------------------------------------------------------------
// `POST /api/runners/machine-tokens/<ws>/tickets/`
// ---------------------------------------------------------------------------

/// Django's `<uuid:>` converter (`[0-9a-f]{8}-...`, lowercase-only):
/// the only segment form that reaches the view. `Uuid::parse_str`
/// alone also accepts uppercase/braced/simple forms, which Django
/// 404s before auth runs; comparing against the canonical lowercase
/// form reproduces the converter exactly (neither side checks
/// version bits).
fn strict_uuid(segment: &str) -> Option<Uuid> {
    match segment.parse::<Uuid>() {
        Ok(id) if id.hyphenated().to_string() == segment => Some(id),
        _ => None,
    }
}

/// `MachineTokenTicketEndpoint.post` (`:810-850`): workspace-uuid
/// gate, session auth, membership 404, host-label required, Redis
/// `SET EX 60`, 201 body. The `SET` is skipped when Redis is `None`
/// but the 201 still goes out (ported bug). A non-canonical segment
/// falls through to Django (which renders its own 404): the view's
/// defensive `invalid_workspace_id` 400 is unreachable in Django
/// (the converter 404s first), so Rust never emits it either.
pub async fn machine_token_ticket(
    State(state): State<AppState>,
    extension: Option<Extension<SessionHandle>>,
    Path(workspace_raw): Path<String>,
    req: Request<axum::body::Body>,
) -> Response {
    view_response(
        machine_token_ticket_inner(State(state), extension, Path(workspace_raw), req).await,
        enroll_auth::ALLOW_POST,
    )
}

async fn machine_token_ticket_inner(
    State(state): State<AppState>,
    extension: Option<Extension<SessionHandle>>,
    Path(workspace_raw): Path<String>,
    req: Request<axum::body::Body>,
) -> Response {
    let Some(ws_uuid) = strict_uuid(&workspace_raw) else {
        return crate::edge::proxy(State(state.clone()), req).await;
    };
    let pool = match pool_of(&state) {
        Ok(pool) => pool,
        Err(response) => return response,
    };
    let secret = state.settings().secret_key.clone();
    let user_id = match session_user_id(pool, secret.as_bytes(), extension).await {
        Ok(Some(user_id)) => user_id,
        Ok(None) => return not_authenticated(),
        Err(response) => return response,
    };
    match workspace_member_exists(pool, ws_uuid, user_id).await {
        Ok(true) => {}
        Ok(false) => {
            return json_response(StatusCode::NOT_FOUND, error_body("workspace not found"));
        }
        Err(response) => return response,
    }
    let data = match read_request_data(&state, req).await {
        Ok(data) => data,
        Err(response) => return response,
    };
    let host_label = match frame_text(&data, "host_label", 255) {
        Ok(host_label) => host_label,
        Err(response) => return response,
    };
    if host_label.is_empty() {
        return json_response(
            StatusCode::BAD_REQUEST,
            error_body("host_label is required"),
        );
    }
    let ticket = Uuid::new_v4().simple().to_string();
    if let Some(redis) = state.redis() {
        let payload = ticket_payload_bytes(&user_id, &ws_uuid, &host_label);
        if redis
            .set_ex(&ticket_key(&ticket), &payload, TICKET_TTL_SECS)
            .await
            .is_err()
        {
            return server_error();
        }
    }
    json_response(StatusCode::CREATED, ticket_body(&ticket))
}

// ---------------------------------------------------------------------------
// `POST /api/v1/runner/machine-tokens/`
// ---------------------------------------------------------------------------

/// A valid-JSON non-object ticket blob (`:903-905`): Django indexes
/// `payload["user_id"]`, so a list/string/number/`null` raises
/// `TypeError` (500) — `Value::get` would wrongly 410. Runs before
/// the per-key lookups; object payloads are untouched.
fn ensure_object_payload(payload: &Value) -> Result<(), Response> {
    if payload.is_object() {
        Ok(())
    } else {
        Err(server_error())
    }
}

/// One ticket-payload UUID (`:903-910`): absent/`null` is the 410
/// (`KeyError`/`DoesNotExist`); a present non-string or an unparseable
/// string is the 500 (Django's `ValidationError`).
fn payload_uuid(payload: &Value, key: &str) -> Result<Uuid, Response> {
    let stale = || json_response(StatusCode::GONE, error_body("stale_ticket"));
    match payload.get(key) {
        None => Err(stale()),
        Some(value) if value.is_null() => Err(stale()),
        Some(Value::String(raw)) => match raw.parse::<Uuid>() {
            Ok(id) => Ok(id),
            Err(_) => Err(server_error()),
        },
        Some(_) => Err(server_error()),
    }
}

/// `MachineTokenRedeemEndpoint.post` (`:861-932`): AllowAny + anon
/// throttle, ticket required, Redis-`None` 503, atomic `GETDEL` +
/// get+delete fallback, payload/user/workspace errors
/// (400/401/410), `_maybe_mint` or 409, 201 body.
pub async fn machine_token_redeem(
    State(state): State<AppState>,
    req: Request<axum::body::Body>,
) -> Response {
    view_response(
        machine_token_redeem_inner(State(state), req).await,
        enroll_auth::ALLOW_POST,
    )
}

async fn machine_token_redeem_inner(
    State(state): State<AppState>,
    req: Request<axum::body::Body>,
) -> Response {
    let remote_addr = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|info| info.0);
    if let Err(denied) = check_anon_throttle(&state, req.headers(), remote_addr).await {
        return denied;
    }
    let pool = match pool_of(&state) {
        Ok(pool) => pool,
        Err(response) => return response,
    };
    let secret = state.settings().secret_key.clone();
    let data = match read_request_data(&state, req).await {
        Ok(data) => data,
        Err(response) => return response,
    };
    let ticket = match frame_stripped(&data, "ticket") {
        Ok(ticket) => ticket,
        Err(response) => return response,
    };
    if ticket.is_empty() {
        return json_response(StatusCode::BAD_REQUEST, error_body("ticket is required"));
    }
    let Some(client) = ticket_redis_client(&state) else {
        return json_response(
            StatusCode::SERVICE_UNAVAILABLE,
            error_body("redis_unavailable"),
        );
    };
    let blob = match redeem_ticket_blob(&client, &ticket_key(&ticket)).await {
        Ok(blob) => blob,
        Err(response) => return response,
    };
    let Some(blob) = blob.filter(|blob| !blob.is_empty()) else {
        return json_response(
            StatusCode::UNAUTHORIZED,
            error_body("invalid_or_expired_ticket"),
        );
    };
    let text = match String::from_utf8(blob) {
        Ok(text) => text,
        Err(_) => return server_error(),
    };
    let payload: Value = match serde_json::from_str(&text) {
        Ok(payload) => payload,
        Err(_) => {
            return json_response(
                StatusCode::BAD_REQUEST,
                error_body("invalid_ticket_payload"),
            );
        }
    };
    if let Err(response) = ensure_object_payload(&payload) {
        return response;
    }
    let user_id = match payload_uuid(&payload, "user_id") {
        Ok(user_id) => user_id,
        Err(response) => return response,
    };
    let workspace_id = match payload_uuid(&payload, "workspace_id") {
        Ok(workspace_id) => workspace_id,
        Err(response) => return response,
    };
    let db = pidash_db::pool::sea_orm_connection(pool);
    let user_exists = match enroll_sql::user_exists(&db, user_id).await {
        Ok(found) => found,
        Err(_) => return server_error(),
    };
    let workspace_slug = match enroll_sql::live_workspace_slug(&db, workspace_id).await {
        Ok(slug) => slug,
        Err(_) => return server_error(),
    };
    let (true, Some(workspace_slug)) = (user_exists, workspace_slug) else {
        return json_response(StatusCode::GONE, error_body("stale_ticket"));
    };
    // `(payload.get("host_label") or "")[:255]` — no strip. A truthy
    // non-string is the source's `TypeError` (500).
    let host_value = payload.get("host_label").unwrap_or(&Value::Null);
    let host_label = if !py_truthy(host_value) {
        String::new()
    } else {
        match host_value.as_str() {
            Some(label) => truncate_chars(label, 255),
            None => return server_error(),
        }
    };

    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(_) => return server_error(),
    };
    let minted =
        match maybe_mint_machine_token(&mut tx, user_id, workspace_id, None, &host_label, &secret)
            .await
        {
            Ok(minted) => minted,
            Err(response) => return response,
        };
    if tx.commit().await.is_err() {
        return server_error();
    }
    let Some(minted) = minted else {
        return json_response(
            StatusCode::CONFLICT,
            error_body("machine_token_already_active"),
        );
    };
    json_response(
        StatusCode::CREATED,
        redeem_body(&minted.raw, &host_label, &workspace_slug),
    )
}

// ---------------------------------------------------------------------------
// 410s: `POST /api/runners/invites/`, `POST /api/runners/<rid>/revive/`
// ---------------------------------------------------------------------------

/// `RunnerInviteEndpoint.post` (`:217-224`): session-authed, always 410.
/// The view never touches the body, so no body is read.
pub async fn runner_invite(
    State(state): State<AppState>,
    extension: Option<Extension<SessionHandle>>,
) -> Response {
    view_response(
        runner_invite_inner(State(state), extension).await,
        enroll_auth::ALLOW_POST,
    )
}

async fn runner_invite_inner(
    State(state): State<AppState>,
    extension: Option<Extension<SessionHandle>>,
) -> Response {
    let pool = match pool_of(&state) {
        Ok(pool) => pool,
        Err(response) => return response,
    };
    let secret = state.settings().secret_key.clone();
    match session_user_id(pool, secret.as_bytes(), extension).await {
        Ok(Some(_)) => json_response(StatusCode::GONE, INVITE_GONE_BODY.to_owned()),
        Ok(None) => not_authenticated(),
        Err(response) => response,
    }
}

/// `RunnerReviveEndpoint.post` (`:491-500`): session-authed, always 410.
/// The view ignores `runner_id` entirely (never parsed), but the
/// `<uuid:runner_id>` converter 404s non-canonical segments before
/// auth runs — so the gate falls through to Django, which renders
/// its own 404.
pub async fn runner_revive(
    State(state): State<AppState>,
    extension: Option<Extension<SessionHandle>>,
    Path(runner_raw): Path<String>,
    req: Request<axum::body::Body>,
) -> Response {
    view_response(
        runner_revive_inner(State(state), extension, Path(runner_raw), req).await,
        enroll_auth::ALLOW_POST,
    )
}

async fn runner_revive_inner(
    State(state): State<AppState>,
    extension: Option<Extension<SessionHandle>>,
    Path(runner_raw): Path<String>,
    req: Request<axum::body::Body>,
) -> Response {
    if strict_uuid(&runner_raw).is_none() {
        return crate::edge::proxy(State(state.clone()), req).await;
    }
    let pool = match pool_of(&state) {
        Ok(pool) => pool,
        Err(response) => return response,
    };
    let secret = state.settings().secret_key.clone();
    match session_user_id(pool, secret.as_bytes(), extension).await {
        Ok(Some(_)) => json_response(StatusCode::GONE, REVIVE_GONE_BODY.to_owned()),
        Ok(None) => not_authenticated(),
        Err(response) => response,
    }
}

// ---------------------------------------------------------------------------
// Routes
// ---------------------------------------------------------------------------

/// An owned path: the listed methods serve from Rust, every other
/// method falls through to Django (the `runner_runs` precedent).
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

/// Register the daemon enrollment routes (`runner/urls.py`: `health/`,
/// `runners/enroll/`, `runners/`, `machine-tokens/`). Merged under
/// `RouteGroup::Runner` at the F-10 seam; sibling handler issues
/// extend the merge, keeping both sides.
pub fn daemon_routes() -> Router<AppState> {
    use axum::routing::{get, post};
    const POST_ONLY: &[&str] = &["GET", "PUT", "PATCH", "DELETE", "OPTIONS"];
    const GET_ONLY: &[&str] = &["POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"];
    const GET_PATCH_ONLY: &[&str] = &["POST", "PUT", "DELETE", "HEAD", "OPTIONS"];
    Router::new()
        .route("/api/v1/runner/health/", owned(get(health), GET_ONLY))
        .route(
            "/api/v1/runner/runners/enroll/",
            owned(post(enroll_runner), POST_ONLY),
        )
        .route(
            "/api/v1/runner/runners/",
            owned(post(create_runner), POST_ONLY),
        )
        .route(
            "/api/v1/runner/machine-tokens/",
            owned(post(machine_token_redeem), POST_ONLY),
        )
        .route(
            "/api/v1/runner/dev-machines/{dev_machine_id}/",
            owned(
                get(super::machine_identity::daemon_machine_get)
                    .patch(super::machine_identity::daemon_machine_patch),
                GET_PATCH_ONLY,
            ),
        )
        .route(
            "/api/v1/runner/dev-machines/{dev_machine_id}/replace-candidates/",
            owned(
                get(super::machine_identity::replace_candidates_get),
                GET_ONLY,
            ),
        )
        .route(
            "/api/v1/runner/dev-machines/{dev_machine_id}/merge-into/",
            owned(post(super::machine_identity::merge_into_post), POST_ONLY),
        )
}

/// Register the web enrollment routes (`runner/web_urls.py`: `invites/`,
/// `machine-tokens/<ws>/tickets/`, `<rid>/revive/`). Merged under
/// `RouteGroup::RunnerWeb` at the F-10 seam; sibling handler issues
/// extend the merge, keeping both sides.
pub fn web_routes() -> Router<AppState> {
    use axum::routing::post;
    const POST_ONLY: &[&str] = &["GET", "PUT", "PATCH", "DELETE", "OPTIONS"];
    Router::new()
        .route(
            "/api/runners/invites/",
            owned(post(runner_invite), POST_ONLY),
        )
        .route(
            "/api/runners/machine-tokens/{workspace_id}/tickets/",
            owned(post(machine_token_ticket), POST_ONLY),
        )
        .route(
            "/api/runners/{runner_id}/revive/",
            owned(post(runner_revive), POST_ONLY),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::to_bytes;
    use tower::ServiceExt;

    #[tokio::test]
    async fn agent_enrollment_uses_installed_profile_and_kill_switch() {
        let mut profile = pidash_services::extensions::PidashAgentProfile {
            available: true,
            lane: "openhub".into(),
            base_url: "https://gateway.example.test/v1".into(),
            model: "free-model".into(),
            reason_code: String::new(),
            top_up_url: String::new(),
            context_window: Some(128000),
        };
        assert!(engine_refusal_for_profile(true, &profile).is_none());
        for (enabled, available, expected) in [
            (false, true, "engine_disabled"),
            (true, false, "profile_unavailable"),
        ] {
            profile.available = available;
            profile.reason_code = "profile_reason".into();
            let response = engine_refusal_for_profile(enabled, &profile).expect("refusal");
            assert_eq!(response.status(), StatusCode::CONFLICT);
            let body: serde_json::Value =
                serde_json::from_slice(&body_bytes(response).await).unwrap();
            assert_eq!(body["reason_code"], expected);
            assert_eq!(body["profile_reason_code"], "profile_reason");
        }
    }

    /// Read a response body into bytes (1MB cap).
    async fn body_bytes(response: Response) -> Vec<u8> {
        to_bytes(response.into_body(), 1024 * 1024)
            .await
            .expect("body")
            .to_vec()
    }

    // -- F7: static bodies, byte for byte ------------------------------

    #[test]
    fn health_body_pins_f7() {
        assert_eq!(HEALTH_BODY, r#"{"ok":true,"protocol_version":3}"#);
        assert_eq!(HEALTH_PROTOCOL_VERSION, 3);
        assert_eq!(ENROLL_PROTOCOL_VERSION, 4);
        assert_eq!(LONG_POLL_INTERVAL_SECS, 25);
    }

    #[test]
    fn gone_bodies_pin_f7() {
        assert_eq!(
            INVITE_GONE_BODY,
            r#"{"error":"legacy_enrollment_disabled","error_description":"Use `pidash auth login` and `pidash runner add` to register runners."}"#
        );
        assert_eq!(
            REVIVE_GONE_BODY,
            r#"{"error":"legacy_enrollment_disabled","error_description":"Delete this runner and run `pidash runner add` from the authenticated target machine."}"#
        );
    }

    #[test]
    fn enrollment_body_key_order_pins_f7() {
        let base = EnrollmentBody {
            runner_id: "r",
            runner_name: "n",
            refresh_token: "rt_x",
            access_token: "jwt",
            access_token_expires_at: "2026-01-01T00:00:00+00:00".to_owned(),
            refresh_token_generation: 1,
            workspace_slug: "ws",
            pod_slug: "pod",
            project_identifier: "PRJ",
            machine_token: None,
            provisioning: Some("manual"),
            pod_dispatch: Some("pod_member"),
            created: Some(true),
            dev_machine_id: None,
        };
        let without_token = enrollment_body(&base);
        assert_eq!(
            without_token,
            r#"{"runner_id":"r","runner_name":"n","refresh_token":"rt_x","access_token":"jwt","access_token_expires_at":"2026-01-01T00:00:00+00:00","refresh_token_generation":1,"workspace_slug":"ws","pod_slug":"pod","project_identifier":"PRJ","long_poll_interval_secs":25,"protocol_version":4,"machine_token_minted":false,"provisioning":"manual","pod_dispatch":"pod_member","created":true}"#
        );
        let with_token = enrollment_body(&EnrollmentBody {
            runner_id: "r",
            runner_name: "n",
            refresh_token: "rt_x",
            access_token: "jwt",
            access_token_expires_at: "2026-01-01T00:00:00+00:00".to_owned(),
            refresh_token_generation: 1,
            workspace_slug: "ws",
            pod_slug: "pod",
            project_identifier: "PRJ",
            machine_token: Some("mt_x"),
            provisioning: Some("manual"),
            pod_dispatch: Some("pod_member"),
            created: Some(true),
            dev_machine_id: Some("m-1"),
        });
        assert!(with_token.contains(r#""machine_token":"mt_x""#));
        assert!(with_token.ends_with(r#","dev_machine_id":"m-1"}"#));
        assert!(with_token.contains(r#""machine_token_minted":true"#));
        // Legacy enroll (`:334-350`): no create trio at all.
        let enroll = enrollment_body(&EnrollmentBody {
            runner_id: "r",
            runner_name: "n",
            refresh_token: "rt_x",
            access_token: "jwt",
            access_token_expires_at: "2026-01-01T00:00:00+00:00".to_owned(),
            refresh_token_generation: 1,
            workspace_slug: "ws",
            pod_slug: "pod",
            project_identifier: "PRJ",
            machine_token: None,
            provisioning: None,
            pod_dispatch: None,
            created: None,
            dev_machine_id: None,
        });
        assert_eq!(
            enroll,
            r#"{"runner_id":"r","runner_name":"n","refresh_token":"rt_x","access_token":"jwt","access_token_expires_at":"2026-01-01T00:00:00+00:00","refresh_token_generation":1,"workspace_slug":"ws","pod_slug":"pod","project_identifier":"PRJ","long_poll_interval_secs":25,"protocol_version":4,"machine_token_minted":false}"#
        );
        assert!(!enroll.contains("provisioning"));
        assert!(!enroll.contains("pod_dispatch"));
        assert!(!enroll.contains(r#""created""#));
    }

    #[test]
    fn ticket_and_redeem_bodies_pin_f7() {
        assert_eq!(
            ticket_body("abc"),
            r#"{"ticket":"abc","expires_in_secs":60}"#
        );
        assert_eq!(TICKET_TTL_SECS, 60);
        assert_eq!(ticket_key("abc"), "machine_token_ticket:abc");
        assert_eq!(
            redeem_body("mt_x", "h", "ws"),
            r#"{"machine_token":"mt_x","host_label":"h","workspace_slug":"ws"}"#
        );
    }

    #[test]
    fn error_bodies_pin_f7() {
        let cases = [
            "invalid_or_expired_enrollment_token",
            "runner_revoked",
            "enrollment_token_already_used",
            "dev_machine_not_found",
            "project is required",
            "invalid_dev_machine_id",
            "workspace_not_found",
            "dev_machine_token_mismatch",
            "project_not_found",
            "project_has_no_default_pod",
            "runner_name_taken",
            "could_not_allocate_runner_name",
            "managed_runner_limit",
            "invalid_workspace_id",
            "workspace not found",
            "host_label is required",
            "ticket is required",
            "redis_unavailable",
            "invalid_or_expired_ticket",
            "invalid_ticket_payload",
            "stale_ticket",
            "machine_token_already_active",
        ];
        for name in cases {
            assert_eq!(
                error_body(name),
                format!(r#"{{"error":"{name}"}}"#),
                "{name}"
            );
        }
        assert_eq!(
            error_desc_body(
                "no_workspace_membership",
                "Caller is not a member of any workspace."
            ),
            r#"{"error":"no_workspace_membership","error_description":"Caller is not a member of any workspace."}"#
        );
        assert_eq!(
            error_desc_body(
                "workspace_slug_required",
                "Caller belongs to multiple workspaces — pass workspace_slug to pick one."
            ),
            r#"{"error":"workspace_slug_required","error_description":"Caller belongs to multiple workspaces — pass workspace_slug to pick one."}"#
        );
        assert_eq!(
            error_desc_body(
                "managed_runner_limit",
                "This project already has an Open Dash Agent registered for you on a machine."
            ),
            r#"{"error":"managed_runner_limit","error_description":"This project already has an Open Dash Agent registered for you on a machine."}"#
        );
        assert_eq!(
            error_desc_body(
                "invalid_runner_name",
                enroll_shapes::RUNNER_NAME_VIEW_MESSAGE
            ),
            r#"{"error":"invalid_runner_name","error_description":"name must start with a letter, digit, or underscore and contain only letters, digits, underscore, dot, or dash"}"#
        );
    }

    // -- F6: auto-name / cap / charset helpers --------------------------

    #[test]
    fn auto_names_pin_f6() {
        assert_eq!(next_auto_runner_name(0), "runner_001");
        assert_eq!(next_auto_runner_name(1), "runner_002");
        assert_eq!(next_auto_runner_name(9), "runner_010");
        assert_eq!(next_auto_runner_name(999), "runner_1000");
        assert_eq!(MAX_AUTO_NAME_RETRIES, 5);
    }

    #[test]
    fn name_charset_pins_f6() {
        let cases = [
            ("a", true),
            ("_x", true),
            ("runner_001", true),
            ("9lives", true),
            (".hidden", false),
            ("-dash", false),
            ("has space", false),
            ("UPPER.ok-dash_under", true),
            (&"x".repeat(128), true),
            (&"x".repeat(129), false),
            ("", false),
            ("semi;colon", false),
            ("dot.", true),
        ];
        for (name, valid) in cases {
            assert_eq!(enroll_shapes::runner_name_is_valid(name), valid, "{name:?}");
        }
    }

    // -- F2: serializer gate rendering ----------------------------------

    #[test]
    fn enroll_empty_body_errors_pin_f2() {
        let Err(errors) = enroll_shapes::validate_enroll_request(&serde_json::json!({})) else {
            panic!("empty body must fail");
        };
        assert_eq!(
            errors.to_string(),
            r#"{"enrollment_token":["This field is required."],"host_label":["This field is required."]}"#
        );
    }

    // -- F3: mint wiring -------------------------------------------------

    #[test]
    fn refresh_mint_pins_f3_prefix() {
        let minted = enroll_tokens::mint_refresh_token("d13-fixture-secret-key");
        assert!(minted.raw.starts_with("rt_"));
        assert_eq!(minted.raw.len(), 3 + 43);
        assert_eq!(minted.hashed.len(), 64);
        assert_eq!(minted.fingerprint.len(), 12);
        let machine = enroll_tokens::mint_machine_token("d13-fixture-secret-key");
        assert!(machine.raw.starts_with("mt_"));
    }

    #[test]
    fn access_mint_pins_f3_claim_order() {
        use base64::Engine as _;
        let access = enroll_tokens::mint_access_token_with_keys(
            &enroll_tokens::MintParams {
                runner_id: "11111111-1111-1111-1111-111111111111",
                user_id: "22222222-2222-2222-2222-222222222222",
                workspace_id: "33333333-3333-3333-3333-333333333333",
                rtg: 1,
                ttl_secs: None,
                default_ttl_secs: 3600,
                now_unix: 1_700_000_000,
            },
            &[],
            "d13-fixture-secret-key",
        )
        .expect("derived key always active");
        assert_eq!(access.kid, "default");
        let payload_b64 = access.raw.split('.').nth(1).expect("jwt payload");
        let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(payload_b64)
            .expect("payload decodes");
        assert_eq!(
            String::from_utf8(payload).expect("utf8"),
            r#"{"iss":"pi-dash-cloud","sub":"11111111-1111-1111-1111-111111111111","uid":"22222222-2222-2222-2222-222222222222","wid":"33333333-3333-3333-3333-333333333333","iat":1700000000,"exp":1700003600,"rtg":1}"#
        );
    }

    // -- Scalars: strip / frames / isoformat / ascii ---------------------

    #[test]
    fn py_strip_covers_python_whitespace() {
        assert_eq!(py_strip("  x  "), "x");
        let padded: String = [0x85, 0x1c, 0x78, 0x85]
            .into_iter()
            .map(|c| char::from_u32(c).expect("scalar"))
            .collect();
        assert_eq!(py_strip(&padded), "x");
        assert_eq!(py_strip(""), "");
    }

    #[test]
    fn frame_readers_mirror_request_data_get() {
        let body = serde_json::json!({"s": " x ", "n": 1, "z": 0, "t": true, "f": false, "l": [1]});
        assert_eq!(frame_raw(&body, "s").expect("str"), " x ");
        assert_eq!(frame_stripped(&body, "s").expect("str"), "x");
        assert_eq!(frame_text(&body, "s", 1).expect("str"), "x");
        assert_eq!(frame_raw(&body, "missing").expect("absent"), "");
        assert_eq!(frame_raw(&body, "z").expect("zero"), "");
        assert_eq!(frame_raw(&body, "f").expect("false"), "");
        for key in ["n", "t", "l"] {
            assert!(frame_raw(&body, key).is_err(), "{key} 500s");
        }
        for bad in [serde_json::json!([1]), serde_json::json!("s"), Value::Null] {
            assert!(frame_raw(&bad, "s").is_err(), "{bad} 500s");
        }
    }

    #[test]
    fn py_truthy_matches_python() {
        assert!(!py_truthy(&serde_json::json!(0)));
        assert!(!py_truthy(&serde_json::json!(0.0)));
        assert!(py_truthy(&serde_json::json!(0.5)));
        assert!(!py_truthy(&serde_json::json!("")));
        assert!(!py_truthy(&serde_json::json!([])));
        assert!(!py_truthy(&serde_json::json!({})));
        assert!(py_truthy(&serde_json::json!([0])));
    }

    #[test]
    fn ticket_payload_matches_python_dumps() {
        let user: Uuid = "22222222-2222-2222-2222-222222222222"
            .parse()
            .expect("uuid");
        let ws: Uuid = "33333333-3333-3333-3333-333333333333"
            .parse()
            .expect("uuid");
        assert_eq!(
            ticket_payload_bytes(&user, &ws, "mac-mini"),
            r#"{"user_id": "22222222-2222-2222-2222-222222222222", "workspace_id": "33333333-3333-3333-3333-333333333333", "host_label": "mac-mini"}"#
        );
        // Escaping vector verified against CPython `json.dumps`:
        // short `\"`/`\\`/`\n`, lowercase `\uXXXX`, DEL escaped, surrogate
        // pair. The payload must both parse back and carry the Python
        // byte escapes.
        let tricky = ticket_payload_bytes(&user, &ws, "q\"\\\u{e9}\u{7f}\u{1f600}\n");
        let parsed: Value = serde_json::from_str(&tricky).expect("valid json");
        assert_eq!(
            parsed["host_label"],
            Value::String("q\"\\\u{e9}\u{7f}\u{1f600}\n".to_owned())
        );
        assert!(tricky.contains("\\u00e9"));
        assert!(tricky.contains("\\u007f"));
        assert!(tricky.contains("\\ud83d\\ude00"));
        assert!(tricky.ends_with("\\n\"}"));
    }

    // -- Denial bodies (lowercase `detail`, live-Django verified) -------

    #[tokio::test]
    async fn denial_bodies_use_lowercase_detail() {
        let denied = not_authenticated();
        assert_eq!(denied.status(), StatusCode::UNAUTHORIZED);
        assert!(denied.headers().get(header::WWW_AUTHENTICATE).is_none());
        assert_eq!(
            body_bytes(denied).await,
            br#"{"detail":"Authentication credentials were not provided."}"#.as_slice()
        );
        let invalid = auth_denied(enroll_auth::CODE_GIVEN_API_TOKEN_NOT_VALID, None);
        assert_eq!(invalid.status(), StatusCode::FORBIDDEN);
        assert!(invalid.headers().get(header::WWW_AUTHENTICATE).is_none());
        assert_eq!(
            body_bytes(invalid).await,
            br#"{"detail":"Given API token is not valid"}"#.as_slice()
        );
        let challenged = auth_denied("session_expired", Some("Bearer"));
        assert_eq!(challenged.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(challenged.headers()[header::WWW_AUTHENTICATE], "Bearer");
        assert_eq!(
            body_bytes(challenged).await,
            br#"{"detail":"session_expired"}"#.as_slice()
        );
    }

    // -- Ticket payload UUIDs --------------------------------------------

    #[tokio::test]
    async fn payload_uuid_branches() {
        let id = payload_uuid(
            &serde_json::json!({"user_id": "22222222-2222-2222-2222-222222222222"}),
            "user_id",
        )
        .expect("uuid");
        assert_eq!(id.to_string(), "22222222-2222-2222-2222-222222222222");
        for missing in [serde_json::json!({}), serde_json::json!({"user_id": null})] {
            let err = payload_uuid(&missing, "user_id").expect_err("410");
            assert_eq!(err.status(), StatusCode::GONE);
            assert_eq!(
                body_bytes(err).await,
                br#"{"error":"stale_ticket"}"#.as_slice()
            );
        }
        for bad in [
            serde_json::json!({"user_id": "nope"}),
            serde_json::json!({"user_id": 7}),
        ] {
            let err = payload_uuid(&bad, "user_id").expect_err("500");
            assert_eq!(err.status(), StatusCode::INTERNAL_SERVER_ERROR);
        }
    }

    // -- Web-route UUID gating + non-object ticket blob (PIDASHCONV-791) --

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

    #[test]
    fn non_object_ticket_payload_is_500() {
        let object: Value = serde_json::from_str(r#"{"user_id":"x"}"#).expect("object");
        assert!(ensure_object_payload(&object).is_ok());
        for raw in ["[1,2]", "\"just-a-string\"", "42", "true", "null"] {
            let payload: Value = serde_json::from_str(raw).expect("valid json");
            let err = ensure_object_payload(&payload).expect_err("500");
            assert_eq!(err.status(), StatusCode::INTERNAL_SERVER_ERROR, "{raw}");
        }
    }

    // -- Routes ----------------------------------------------------------

    fn test_app() -> axum::Router {
        crate::routes::build_router(AppState::with_edge(
            "0.1.0",
            crate::edge::EdgeHandle::for_tests("http://127.0.0.1:1"),
        ))
    }

    #[tokio::test]
    async fn health_serves_without_credentials() {
        let response = test_app()
            .oneshot(
                Request::get("/api/v1/runner/health/")
                    .body(axum::body::Body::empty())
                    .expect("request"),
            )
            .await
            .expect("serve");
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(body_bytes(response).await, HEALTH_BODY.as_bytes());
    }

    #[tokio::test]
    async fn unowned_methods_proxy() {
        // GET on the enroll path is not Rust-owned: it proxies (502
        // fail-closed here), never a Rust 405 masking Django's own.
        let response = test_app()
            .oneshot(
                Request::get("/api/v1/runner/runners/enroll/")
                    .body(axum::body::Body::empty())
                    .expect("request"),
            )
            .await
            .expect("serve");
        assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
    }

    #[tokio::test]
    async fn enroll_rejects_empty_body_before_pool() {
        // The serializer gate runs past the pool check: pool-less states
        // 500 before validating (unreachable in `serve`).
        let response = test_app()
            .oneshot(
                Request::post("/api/v1/runner/runners/enroll/")
                    .header("content-type", "application/json")
                    .header("content-length", "2")
                    .body(axum::body::Body::from("{}"))
                    .expect("request"),
            )
            .await
            .expect("serve");
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    }

    /// A duplicate dev-machine create rolls back to its savepoint (sqlx
    /// nested transaction) and the enroll transaction stays usable.
    #[tokio::test]
    async fn live_dev_machine_create_race_uses_a_savepoint() {
        let Ok(url) = std::env::var("DATABASE_URL") else {
            eprintln!("skipping live-db test: DATABASE_URL is not set");
            return;
        };
        let pool = sqlx::PgPool::connect(&url).await.expect("connect");
        let mut tx = pool.begin().await.expect("begin");
        sqlx::query(
            "CREATE TEMP TABLE dev_machine ON COMMIT DROP AS \
             SELECT * FROM public.dev_machine WITH NO DATA",
        )
        .execute(&mut *tx)
        .await
        .expect("temp table");
        sqlx::query("ALTER TABLE dev_machine ADD PRIMARY KEY (id)")
            .execute(&mut *tx)
            .await
            .expect("pk");
        let (id, owner) = (Uuid::new_v4(), Uuid::new_v4());
        assert!(matches!(
            insert_in_savepoint(&mut tx, id, owner, "box").await,
            Ok(true)
        ));
        // The same id again: IntegrityError, rolled back to the savepoint.
        assert!(matches!(
            insert_in_savepoint(&mut tx, id, owner, "box").await,
            Ok(false)
        ));
        // The outer transaction still works, and the first row survived.
        let locked = lock_dev_machine_by_id(&mut tx, id)
            .await
            .ok()
            .flatten()
            .expect("first insert kept");
        assert_eq!(
            (locked.owner_id, locked.provisioning.as_str()),
            (owner, "manual")
        );
        tx.rollback().await.expect("rollback");
    }
}

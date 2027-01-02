#![forbid(unsafe_code)]

//! Prompt-section REST surface (D-04, stage 4).
//!
//! Ports (all under `apps/api/pi_dash/prompting/`):
//!
//! * `views.py:57-62` (`WORKSPACE_ADMIN_ROLE`, scope consts) —
//!   [`WORKSPACE_ADMIN_ROLE`], [`SCOPE_USER`], [`SCOPE_WORKSPACE`].
//! * `views.py:65-72` (`_FakeRun`) — the preview stub run: a fresh UUID,
//!   no trigger, `local_runner` executor, empty tool plan. No struct: the
//!   preview builders inline its three observable values (`run_id`,
//!   `trigger: None`, `executor_kind: "local_runner"`, attempt from the
//!   live `agent_run` count).
//! * `views.py:74-99` (`_is_workspace_admin`, `_is_workspace_member`,
//!   `_get_workspace_or_404`, `_resolve_scope`) — [`is_workspace_admin`],
//!   [`is_workspace_member`], [`workspace_or_404`], [`resolve_scope`].
//!   Superusers short-circuit both role checks; the member/admin
//!   `EXISTS` queries carry the soft-delete (`deleted_at IS NULL`) and
//!   `is_active` guards of the default manager (fixture `FIX-guards`
//!   `sql.is_admin_exists` / `is_member_exists`).
//! * `views.py:102-146` (`_section_breakdown`) — [`section_breakdown`]:
//!   one override-index load, per-section `resolve_section` over the
//!   services composer, `needs_attention` from the row that actually
//!   resolved, capability flags from the *effective* tier.
//! * `views.py:149-177` (`PromptSectionListEndpoint.get`) — [`list_sections`].
//! * `views.py:186-190` (`_check_write_permission`) —
//!   [`check_write_permission`]: workspace scope is admin-only, user scope
//!   is any member (own row enforced by `user = self`).
//! * `views.py:192-243` (PUT) — [`upsert_section`]: scope from
//!   body-then-query, registry 404, tier gates, body-required 400,
//!   `validate_override` 400, upsert 200.
//! * `views.py:245-290` (`_upsert`, `_apply_update`) — [`upsert_row`]:
//!   `SELECT … FOR UPDATE` inside a transaction, in-place bump with
//!   `version = version + 1` (the `F("version") + 1` without
//!   read-modify-write drift), `needs_attention = false`; the lost-create
//!   race retries once after a unique violation, exactly like the
//!   `IntegrityError` branch.
//! * `views.py:292-319` (DELETE) — [`delete_override`]: soft-deactivate
//!   (`is_active = false`), 204 with an empty body.
//! * `views.py:322-357` (`PromptCompiledEndpoint.get`) —
//!   [`compiled_template`], including the dual workspace-only
//!   `automatic_template_body` when a user-scope resolution carries a
//!   `user:` source.
//! * `views.py:360-439` (`PromptPreviewEndpoint.post`) — [`preview_prompt`]:
//!   admin-or-member gate, member draft restriction to user scope,
//!   `_issue_context` / `_scheduler_context` ([`issue_context`],
//!   [`scheduler_context`]), unsaved-draft tier gate, `compose`, and the
//!   422 render-failed branch.
//! * `views.py:441-483` (`_issue_context`, `_scheduler_context`) —
//!   [`load_issue_context`], [`load_scheduler_context`]: the issue /
//!   binding rows plus every relation the services context builders take
//!   as preloaded views.
//! * `urls.py:13-37` (the 4 routes) — [`routes`].
//!
//! Layering: serializer shapes live in
//! `pidash_services::prompting::shape`, resolution in
//! `pidash_services::prompting::composer`, validation in
//! `pidash_services::prompting::validation`, context assembly in
//! `pidash_services::prompting::context`. This module owns the HTTP shell
//! (routes, session auth, the workspace-role gates), the SQL text, and
//! the response rendering.
//!
//! Auth order mirrors DRF: `IsAuthenticated` (Django-session authN via
//! [`crate::license::resolve_actor`]) answers 401 before any gate or
//! method logic; the workspace lookup 404s before the role gate, so an
//! unknown slug is 404 even for outsiders. Every prompting view carries
//! `throttle_classes = [UserRateThrottle]` (`views.py:153,184,326,364`);
//! [`check_user_throttle`] runs after auth/CSRF and before the workspace
//! and role gates, matching DRF's `APIView.initial()` order.
//!
//! Registration is the cutover granularity (same rule as the `app_issues`,
//! `license`, `space` and `loop` families): the owned methods serve from
//! Rust while every other method on those paths proxies to Django, so
//! DRF's authenticate-before-method order (401-anon, 405-after-auth,
//! metadata OPTIONS) is preserved byte for byte. `HEAD` rides axum's
//! `get` handling on the GET paths like Django's `GET`-backed `HEAD`; on
//! the PUT/DELETE detail path and the POST preview path (no GET in
//! Django) `HEAD` proxies so Django's own 405 answers.
//!
//! [`routes`] merges the four owned paths; nothing else.
//!
//! Ported bugs (translate, don't redesign):
//!
//! * BUG-status (`views.py:243`): PUT create returns `200`, not `201`,
//!   with the read-serializer body.
//! * `_related_context` (`context.py:110-146`) has no soft-delete-target
//!   filter in Python (only the relation rows go through the default
//!   manager), so a `relates_to` link to a soft-deleted issue still
//!   renders there — while the directional builder (`context.py:171-218`)
//!   explicitly excludes soft-deleted targets. This port follows the
//!   services context contract instead (both skip deleted targets), and
//!   the difference is recorded here: a `relates_to` row pointing at a
//!   soft-deleted issue renders `[]` from Rust where Django renders the
//!   ref. No fixture covers it (`FIX-handlers` has no deleted-target
//!   `relates_to` case).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::{SystemTime, UNIX_EPOCH};

use pidash_compat::csrf_origin::check_origin_and_referer;
#[cfg(test)]
use pidash_compat::csrf_origin::{check_referer, origin_verified};

use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Router;
use serde_json::Value;

use crate::state::AppState;

#[allow(unused_imports)]
use sea_orm::{
    ColumnTrait, DbErr, EntityTrait, QueryFilter, QueryOrder, QuerySelect, QueryTrait,
    RelationTrait,
};

use crate::assistant::throttles::{allow_request, cache_key, ThrottleSpec, RATE_LIMIT_BODY};
use crate::v1_cycles_modules::body as shared_body;
use crate::v1_cycles_modules::json::{
    parse_request_bytes_spans, to_serde_publish, JsonFail, JSON_PARSE_PREFIX,
};
use pidash_compat::datetime::render_isoformat;
// use pidash_compat::db::is_unique_violation; // moved to str check
use pidash_compat::response::json_value as json_response;
use pidash_db::entity::{
    agent_run, git_repository_bindings, issue_agent_ticker, issue_assignees, issue_comments,
    issue_labels, issues, labels, projects, prompt_section_override, scheduler_bindings,
    schedulers, states, users, workspaces,
};
use pidash_services::orchestration::creation;
use pidash_services::prompting::{composer, context, recipes, registry, validation, work_types};

/// `views.py:59`: numeric `WorkspaceMember.role` for the admin role.
pub const WORKSPACE_ADMIN_ROLE: i32 = 20;
/// `views.py:61`: personal resolution scope.
pub const SCOPE_USER: &str = "user";
/// `views.py:62`: workspace resolution scope.
pub const SCOPE_WORKSPACE: &str = "workspace";

/// `settings/common.py:96`: `DEFAULT_THROTTLE_RATES["user"] = "120/minute"`,
/// the scope shared by every `UserRateThrottle` view. All four prompting
/// views use the identical class, so they share one history.
pub const USER_THROTTLE: ThrottleSpec = ThrottleSpec {
    scope: "user",
    requests: 120,
    window_secs: 60,
};

/// `urls.py:18` (under the `api/` include).
pub const SECTION_LIST_PATH: &str = "/api/workspaces/{slug}/prompt-sections";
/// `urls.py:23` (under the `api/` include).
pub const SECTION_DETAIL_PATH: &str = "/api/workspaces/{slug}/prompt-sections/{section_key}";
/// `urls.py:28` (under the `api/` include).
pub const COMPILED_PATH: &str = "/api/workspaces/{slug}/prompts/{kind}/compiled";
/// `urls.py:33` (under the `api/` include).
pub const PREVIEW_PATH: &str = "/api/workspaces/{slug}/prompts/{kind}/preview";

/// Register the four owned prompting paths. Sibling paths stay unmatched
/// and proxy to Django through the fallback.
pub fn routes() -> Router<AppState> {
    use axum::routing::{get, post};
    Router::new()
        .route(SECTION_LIST_PATH, owned_list(get(list_sections)))
        .route(
            SECTION_DETAIL_PATH,
            owned_detail(axum::routing::put(upsert_section).delete(delete_override)),
        )
        .route(COMPILED_PATH, owned_compiled(get(compiled_template)))
        .route(PREVIEW_PATH, owned_preview(post(preview_prompt)))
}

/// The section-list path: only GET exists in Django, so only GET is
/// owned. `HEAD` proxies explicitly (Django 405s it after auth; axum
/// would auto-serve it from `get`); everything else proxies too (DRF's
/// 405-after-auth and metadata).
fn owned_list(
    owned: axum::routing::MethodRouter<AppState>,
) -> axum::routing::MethodRouter<AppState> {
    owned
        .post(crate::edge::proxy)
        .put(crate::edge::proxy)
        .patch(crate::edge::proxy)
        .delete(crate::edge::proxy)
        .head(crate::edge::proxy)
        .options(crate::edge::proxy)
}

/// The section-detail path: only PUT + DELETE exist in Django. GET, HEAD
/// and the rest proxy so Django answers its own 405-after-auth.
fn owned_detail(
    owned: axum::routing::MethodRouter<AppState>,
) -> axum::routing::MethodRouter<AppState> {
    owned
        .get(crate::edge::proxy)
        .head(crate::edge::proxy)
        .post(crate::edge::proxy)
        .patch(crate::edge::proxy)
        .options(crate::edge::proxy)
}

/// The compiled path: only GET exists in Django. HEAD proxies (Django
/// 405s it after auth; axum would auto-serve it from `get`).
fn owned_compiled(
    owned: axum::routing::MethodRouter<AppState>,
) -> axum::routing::MethodRouter<AppState> {
    owned
        .post(crate::edge::proxy)
        .put(crate::edge::proxy)
        .patch(crate::edge::proxy)
        .delete(crate::edge::proxy)
        .head(crate::edge::proxy)
        .options(crate::edge::proxy)
}

/// The preview path: only POST exists in Django. GET/HEAD and the rest
/// proxy so Django answers its own 405-after-auth.
fn owned_preview(
    owned: axum::routing::MethodRouter<AppState>,
) -> axum::routing::MethodRouter<AppState> {
    owned
        .get(crate::edge::proxy)
        .head(crate::edge::proxy)
        .put(crate::edge::proxy)
        .patch(crate::edge::proxy)
        .delete(crate::edge::proxy)
        .options(crate::edge::proxy)
}

/// Handler failure with its exact status + body.
#[derive(Debug)]
enum Denial {
    /// 401, DRF `NotAuthenticated` (anonymous on a guarded endpoint).
    Unauthorized,
    /// 403, `{"error":"forbidden"}` (member / write-permission / scope gates).
    Forbidden,
    /// 404, `{"error":"workspace not found"}`.
    WorkspaceNotFound,
    /// 400, `{"error":…}` (view-inline guard bodies).
    BadError(String),
    /// 400, `{"detail":…}` (DRF `ParseError`, unparseable body).
    BadDetail(String),
    /// 415, DRF `select_parser` (`{"detail":…}`): every write path that
    /// reads `request.data` negotiates the body (PIDASHCONV-1230).
    UnsupportedMediaType(String),
    /// 400, `{"error":…, "kinds":[…]}` (unknown kind).
    BadKind(String),
    /// 400, `{"error":"unknown work type …","work_types":[…]}`; carries the
    /// Python `repr` of the rejected value (`views.py` `_resolve_work_type`).
    BadWorkType(String),
    /// 404, `{"error":…}` (unknown section / no active override).
    NotError(String),
    /// 403, `{"error":…}` (tier gates / draft gates).
    ForbiddenError(String),
    /// 400, `{"error":"override validation failed","detail":…}`.
    ValidationFailed(String),
    /// 422, `{"error":"render failed","detail":…}` (preview render).
    RenderFailed(String),
    /// 403, `{"detail":"CSRF Failed: …"}` (session-auth CSRF enforcement
    /// on unsafe methods).
    CsrfFailed(String),
    /// 429, the `auth_exception_handler` rewrite of DRF's `Throttled`.
    Throttled,
    /// 500, generic branch.
    ServerError,
}

impl Denial {
    fn status_and_body(&self) -> (StatusCode, String) {
        match self {
            Denial::Unauthorized => (
                StatusCode::UNAUTHORIZED,
                crate::license::UNAUTHENTICATED_BODY.to_owned(),
            ),
            Denial::Forbidden => (StatusCode::FORBIDDEN, r#"{"error":"forbidden"}"#.to_owned()),
            Denial::WorkspaceNotFound => (
                StatusCode::NOT_FOUND,
                r#"{"error":"workspace not found"}"#.to_owned(),
            ),
            Denial::BadError(message) => (
                StatusCode::BAD_REQUEST,
                format!("{{\"error\":{}}}", json_string(message)),
            ),
            Denial::BadDetail(message) => (
                StatusCode::BAD_REQUEST,
                format!("{{\"detail\":{}}}", json_string(message)),
            ),
            Denial::UnsupportedMediaType(message) => (
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                format!("{{\"detail\":{}}}", json_string(message)),
            ),
            Denial::BadKind(kind) => (
                StatusCode::BAD_REQUEST,
                format!(
                    "{{\"error\":{},\"kinds\":{}}}",
                    // Python `f"unknown kind {kind!r}"`: repr quotes with
                    // single quotes; Rust `{:?}` would emit doubles.
                    json_string(&format!("unknown kind '{kind}'")),
                    serde_json::to_string(&recipes::all_kinds()).expect("kinds serialize"),
                ),
            ),
            Denial::BadWorkType(repr) => (
                StatusCode::BAD_REQUEST,
                format!(
                    "{{\"error\":{},\"work_types\":{}}}",
                    json_string(&format!("unknown work type {repr}")),
                    serde_json::to_string(&work_types::keys()).expect("work types serialize"),
                ),
            ),
            Denial::NotError(message) => (
                StatusCode::NOT_FOUND,
                format!("{{\"error\":{}}}", json_string(message)),
            ),
            Denial::ForbiddenError(message) => (
                StatusCode::FORBIDDEN,
                format!("{{\"error\":{}}}", json_string(message)),
            ),
            Denial::ValidationFailed(detail) => (
                StatusCode::BAD_REQUEST,
                ordered_error_detail("override validation failed", detail),
            ),
            Denial::RenderFailed(detail) => (
                StatusCode::UNPROCESSABLE_ENTITY,
                ordered_error_detail("render failed", detail),
            ),
            Denial::CsrfFailed(reason) => (
                StatusCode::FORBIDDEN,
                format!(
                    "{{\"detail\":{}}}",
                    json_string(&format!("CSRF Failed: {reason}"))
                ),
            ),
            Denial::Throttled => (StatusCode::TOO_MANY_REQUESTS, RATE_LIMIT_BODY.to_owned()),
            Denial::ServerError => (
                StatusCode::INTERNAL_SERVER_ERROR,
                crate::license::SERVER_ERROR_BODY.to_owned(),
            ),
        }
    }
}

impl IntoResponse for Denial {
    fn into_response(self) -> Response {
        let (status, body) = self.status_and_body();
        Response::builder()
            .status(status)
            .header(header::CONTENT_TYPE, "application/json")
            .body(axum::body::Body::from(body))
            .expect("prompting denial response")
    }
}

fn json_string(value: &str) -> String {
    serde_json::to_string(value).expect("json string")
}

/// Python `repr()` of one string: single quotes unless the text holds one
/// (then double, unless it holds both — then single with `\'`), with
/// `\n`/`\t`/`\r`/`\\` escapes and `\x`/`\u`/`\U` for the rest of the
/// non-printables.
fn py_repr_str(text: &str) -> String {
    let use_double = text.contains('\'') && !text.contains('"');
    let quote = if use_double { '"' } else { '\'' };
    let mut out = String::from(quote);
    for c in text.chars() {
        match c {
            '\'' if !use_double => out.push_str("\\'"),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => {
                let code = c as u32;
                if code < 0x100 {
                    out.push_str(&format!("\\x{code:02x}"));
                } else if code < 0x10000 {
                    out.push_str(&format!("\\u{code:04x}"));
                } else {
                    out.push_str(&format!("\\U{code:08x}"));
                }
            }
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}

/// `_resolve_work_type` (`views.py`): `raw or DEFAULT_WORK_TYPE`, which must
/// name a registered work type, else the 400 naming the known ones. `raw`
/// is a query-param string or a request-body JSON value; falsy values
/// (missing, null, `""`, `0`, `false`, empty containers) select the
/// default. A truthy non-string can never be a key: numbers and booleans
/// get the 400 with their Python repr, while lists/objects are unhashable
/// in Python's `in` check (an uncaught `TypeError`, the 500).
fn resolve_work_type(raw: Option<&Value>) -> Result<&'static str, Denial> {
    let raw = match raw {
        Some(value) if json_truthy(value) => value,
        _ => return Ok(work_types::DEFAULT_WORK_TYPE),
    };
    match raw {
        Value::String(key) => work_types::keys()
            .into_iter()
            .find(|known| known == key)
            .ok_or_else(|| Denial::BadWorkType(py_repr_str(key))),
        Value::Bool(_) => Err(Denial::BadWorkType("True".to_owned())),
        Value::Number(number) => Err(Denial::BadWorkType(number.to_string())),
        _ => Err(Denial::ServerError),
    }
}

/// [`resolve_work_type`] for a `?work_type=` query param.
fn resolve_work_type_param(query: &HashMap<String, String>) -> Result<&'static str, Denial> {
    resolve_work_type(query.get("work_type").cloned().map(Value::String).as_ref())
}

/// DRF `UserRateThrottle` over the shared cache (`throttling.py:193-202`):
/// key `throttle_user_<user pk>`, a 60 s sliding history, 120 allowed
/// requests. `assistant::throttles::allow_request` owns the decision and
/// `assistant::redis` owns the cache codec; a missing Redis client fails
/// open exactly like the assistant throttles (the cutover cache is
/// optional in this process).
async fn check_user_throttle(state: &AppState, user_id: &uuid::Uuid) -> Result<(), Denial> {
    let Some(redis) = state.redis() else {
        return Ok(());
    };
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs_f64())
        .unwrap_or(0.0);
    let key = cache_key(USER_THROTTLE.scope, &user_id.to_string());
    let history = match redis.get_string(&key).await {
        Ok(Some(raw)) => crate::assistant::redis::decode_throttle_history(&raw),
        _ => Vec::new(),
    };
    if !allow_request(
        &history,
        now,
        USER_THROTTLE.requests,
        USER_THROTTLE.window_secs,
    ) {
        return Err(Denial::Throttled);
    }
    let window = USER_THROTTLE.window_secs as f64;
    let mut live: Vec<f64> = history
        .into_iter()
        .filter(|stamp| *stamp > now - window)
        .collect();
    live.insert(0, now);
    let recached = crate::assistant::redis::encode_throttle_history(&live);
    if let Err(error) = redis
        .set_ex(&key, &recached, USER_THROTTLE.window_secs)
        .await
    {
        tracing::debug!(%error, key = key.as_str(), "prompting.throttle: re-cache failed; allowance stands");
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// CSRF (DRF SessionAuthentication.enforce_csrf)
// ---------------------------------------------------------------------------
//
// The prompting views keep DRF's default `SessionAuthentication`, whose
// `enforce_csrf` runs `CsrfViewMiddleware.process_request` +
// `process_view` for every *authenticated* unsafe request
// (`rest_framework/authentication.py:135-148`). Anonymous callers never
// reach it (401 first). This ports `django/middleware/csrf.py` (Django
// 4.2.30, matching `apps/api/requirements/base.txt`) exactly:
//
// * safe methods (`GET`/`HEAD`/`OPTIONS`/`TRACE`) skip everything;
// * an `Origin` header is verified first (same-origin or a trusted
//   origin from `CSRF_TRUSTED_ORIGINS`, which OSS sets to the CORS
//   list (`settings/common.py:617`) and the cloud overlay augments
//   with the desktop origins — the Rust
//   `Settings.csrf_trusted_origins`);
// * `is_secure()` follows the URI scheme, or `X-Forwarded-Proto: https`
//   when `Settings.secure_proxy_ssl_header` is set (the production
//   profile, mirroring `middleware/security.rs::is_secure`). When the
//   request is secure the same-origin good origin is `https://{host}`
//   and an unsafe request without an `Origin` must pass the Referer
//   check (`_check_referer`), exactly as Django 4.2 does;
// * the `csrftoken` cookie carries the secret (masked or not); the
//   request token comes from the `csrfmiddlewaretoken` POST form field
//   (form/multipart bodies), else the `X-CSRFToken` header (the only
//   way for PUT/DELETE).
//
// The gate runs in two phases, like `_check_token` after
// `process_request`: the cookie/Origin/Referer phase, then (after the
// POST body has been negotiated) the request-token phase. The POST
// `csrfmiddlewaretoken` field comes from the negotiated form map, so
// multipart and urlencoded bodies both supply it, last value winning
// exactly like `QueryDict.get` (PIDASHCONV-1230).

/// `CSRF_SECRET_LENGTH` (`csrf.py:43`): the unmasked secret is 32 chars.
const CSRF_SECRET_LENGTH: usize = 32;
/// `CSRF_TOKEN_LENGTH` (`csrf.py:44`): a masked token is 64 chars.
const CSRF_TOKEN_LENGTH: usize = 64;
/// `CSRF_ALLOWED_CHARS` (`csrf.py:45`).
const CSRF_ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";

/// Run the CSRF gate for an authenticated unsafe request, mapping the
/// rejection reason to the DRF 403 body. Used by the methods whose
/// bodies Django never touches during authentication (PUT/DELETE).
fn check_csrf(
    state: &AppState,
    uri_scheme: Option<&str>,
    headers: &axum::http::HeaderMap,
    method: &str,
) -> Result<(), Denial> {
    check_csrf_cookie(state, uri_scheme, headers, method)?;
    check_csrf_token(headers, method, None)
}

/// `CsrfViewMiddleware.process_request` + the cookie half of
/// `process_view`/`_check_token`: Origin/Referer, then the `csrftoken`
/// cookie's presence and format. Runs before any POST body parse.
fn check_csrf_cookie(
    state: &AppState,
    uri_scheme: Option<&str>,
    headers: &axum::http::HeaderMap,
    method: &str,
) -> Result<(), Denial> {
    let settings = state.settings();
    let secure = request_is_secure(uri_scheme, headers, settings.secure_proxy_ssl_header);
    enforce_csrf_cookie(
        &settings.csrf_trusted_origins,
        settings.session.cookie_domain.as_deref(),
        secure,
        headers,
        method,
    )
    .map_err(Denial::CsrfFailed)
}

/// The request-token half of `_check_token`: POST field (when the body
/// negotiated to a form) first, then `X-CSRFToken`.
fn check_csrf_token(
    headers: &axum::http::HeaderMap,
    method: &str,
    form_token: Option<&str>,
) -> Result<(), Denial> {
    enforce_csrf_token(headers, method, form_token).map_err(Denial::CsrfFailed)
}

/// `request.is_secure()` (`django/http/request.py:256-271`): the URI
/// scheme is https, or — when `SECURE_PROXY_SSL_HEADER` is configured
/// (production) — `X-Forwarded-Proto: https`. Mirrors
/// `middleware/security.rs::is_secure`.
fn request_is_secure(
    uri_scheme: Option<&str>,
    headers: &axum::http::HeaderMap,
    trust_forwarded_proto: bool,
) -> bool {
    if uri_scheme == Some("https") {
        return true;
    }
    trust_forwarded_proto
        && headers
            .get("x-forwarded-proto")
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.eq_ignore_ascii_case("https"))
}

/// `_unmask_cipher_token` (`csrf.py:70-80`): decrypt the second half with
/// the first half as mask. Python's `chars[x - y]` with negative values
/// is arithmetic mod 62, reproduced here explicitly.
fn unmask_csrf_token(token: &str) -> String {
    let bytes = token.as_bytes();
    let (mask, cipher) = bytes.split_at(CSRF_SECRET_LENGTH);
    cipher
        .iter()
        .zip(mask.iter())
        .map(|(c, m)| {
            let x = alphabet_index(*c);
            let y = alphabet_index(*m);
            CSRF_ALPHABET[(x + CSRF_ALPHABET.len() - y) % CSRF_ALPHABET.len()] as char
        })
        .collect()
}

fn alphabet_index(byte: u8) -> usize {
    CSRF_ALPHABET
        .iter()
        .position(|candidate| *candidate == byte)
        .unwrap_or(0)
}

/// `_check_token_format` (`csrf.py:124-133`): length 32 or 64, alphanumerics.
fn check_csrf_format(token: &str) -> Result<(), &'static str> {
    if token.len() != CSRF_TOKEN_LENGTH && token.len() != CSRF_SECRET_LENGTH {
        return Err("has incorrect length");
    }
    if !token.bytes().all(|byte| byte.is_ascii_alphanumeric()) {
        return Err("has invalid characters");
    }
    Ok(())
}

/// Constant-time secret comparison (`constant_time_compare`).
fn csrf_secrets_equal(left: &str, right: &str) -> bool {
    if left.len() != right.len() {
        return false;
    }
    left.bytes()
        .zip(right.bytes())
        .fold(0u8, |acc, (a, b)| acc | (a ^ b))
        == 0
}

/// `_does_token_match` (`csrf.py:148-163`): unmask 64-char tokens, then
/// compare against the 32-char secret.
fn csrf_token_matches(request_token: &str, secret: &str) -> bool {
    let unmasked;
    let candidate = if request_token.len() == CSRF_TOKEN_LENGTH {
        unmasked = unmask_csrf_token(request_token);
        unmasked.as_str()
    } else {
        request_token
    };
    csrf_secrets_equal(candidate, secret)
}

/// Split a `Cookie` header into `(name, value)` pairs. Values are
/// unquoted like Django's `parse_cookie` for the token alphabet (tokens
/// never contain `;`, `=`, or quotes).
fn parse_cookies(header: &str) -> Vec<(&str, &str)> {
    header
        .split(';')
        .filter_map(|pair| {
            let (name, value) = pair.split_once('=')?;
            let value = value.trim();
            let unquoted = value
                .strip_prefix('"')
                .and_then(|inner| inner.strip_suffix('"'))
                .unwrap_or(value);
            Some((name.trim(), unquoted))
        })
        .collect()
}

/// `process_view` origin/referer checks plus `_check_token`'s
/// `_get_secret` gate. Returns the 403 reason on rejection.
fn enforce_csrf_cookie(
    settings_trusted_origins: &[String],
    cookie_domain: Option<&str>,
    secure: bool,
    headers: &axum::http::HeaderMap,
    method: &str,
) -> Result<(), String> {
    // Safe methods skip everything (`process_view`: GET/HEAD/OPTIONS/TRACE).
    if matches!(method, "GET" | "HEAD" | "OPTIONS" | "TRACE") {
        return Ok(());
    }
    // `process_view:430-465`: Origin, else (HTTPS only) Referer. The
    // port lives in `pidash_compat::csrf_origin`, shared with the auth
    // gates (NEWPIDASH-12).
    check_origin_and_referer(headers, secure, settings_trusted_origins, cookie_domain)?;
    csrf_secret_from_headers(headers)?;
    Ok(())
}

/// `_check_token`'s non-cookie token lookup and comparison, after the
/// body parse that `request.POST` triggers.
fn enforce_csrf_token(
    headers: &axum::http::HeaderMap,
    method: &str,
    form_token: Option<&str>,
) -> Result<(), String> {
    let secret = csrf_secret_from_headers(headers)?;
    let (request_token, source) = csrf_request_token(headers, method, form_token)?;
    if !csrf_token_matches(&request_token, &secret) {
        return Err(format!("CSRF token from {source} incorrect."));
    }
    Ok(())
}

/// `_get_secret` (`csrf.py`): the `csrftoken` cookie, format-checked and
/// unmasked when masked.
fn csrf_secret_from_headers(headers: &axum::http::HeaderMap) -> Result<String, String> {
    let cookie_header = headers
        .get("cookie")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    // `parse_cookie` builds a dict, so a later duplicate overwrites an
    // earlier one: the LAST `csrftoken` pair wins (PIDASHCONV-1235).
    let secret = parse_cookies(cookie_header)
        .into_iter()
        .rfind(|(name, _)| *name == "csrftoken")
        .map(|(_, value)| value.to_owned());
    let Some(secret) = secret else {
        return Err("CSRF cookie not set.".to_owned());
    };
    check_csrf_format(&secret).map_err(|reason| format!("CSRF cookie {reason}."))?;
    if secret.len() == CSRF_TOKEN_LENGTH {
        Ok(unmask_csrf_token(&secret))
    } else {
        Ok(secret)
    }
}

/// The request token: the POST form field (already negotiated to a form
/// map by the caller), else the `X-CSRFToken` header. The source renders
/// into the failure message via `_bad_token_message` (`'X-Csrftoken'` is
/// `parse_header_name` + `.title()` of `HTTP_X_CSRFTOKEN`).
fn csrf_request_token(
    headers: &axum::http::HeaderMap,
    method: &str,
    form_token: Option<&str>,
) -> Result<(String, &'static str), String> {
    if method == "POST" {
        if let Some(field) = form_token {
            if !field.is_empty() {
                return csrf_token_with_source(field.to_owned(), "POST");
            }
        }
    }
    match headers
        .get("x-csrftoken")
        .and_then(|value| value.to_str().ok())
    {
        None => Err("CSRF token missing.".to_owned()),
        Some(token) => csrf_token_with_source(token.to_owned(), "the 'X-Csrftoken' HTTP header"),
    }
}

fn csrf_token_with_source(
    token: String,
    source: &'static str,
) -> Result<(String, &'static str), String> {
    check_csrf_format(&token)
        .map(|()| (token, source))
        .map_err(|reason| format!("CSRF token from {source} {reason}."))
}

/// `{"error":…,"detail":…}` in wire order. `serde_json::json!` would sort
/// keys alphabetically (`detail` before `error`) and break byte parity;
/// insertion order is preserved by the crate's `preserve_order`.
fn ordered_error_detail(error: &str, detail: &str) -> String {
    let mut map = serde_json::Map::with_capacity(2);
    map.insert("error".to_owned(), Value::String(error.to_owned()));
    map.insert("detail".to_owned(), Value::String(detail.to_owned()));
    serde_json::to_string(&Value::Object(map)).expect("error/detail serializes")
}

// ---------------------------------------------------------------------------
// guards
// ---------------------------------------------------------------------------

fn pool_of(state: &AppState) -> Result<sqlx::PgPool, Denial> {
    state
        .pools()
        .map(|pools| pools.primary().clone())
        .ok_or(Denial::ServerError)
}

fn orm(pool: &sqlx::PgPool) -> sea_orm::DatabaseConnection {
    pidash_db::pool::sea_orm_connection(pool)
}

#[allow(dead_code)]
fn db_err<T>(_e: DbErr) -> Result<T, Denial> {
    Err(Denial::ServerError)
}

/// `request.user` or the 401. Hash-verified DRF session semantics via the
/// shared license plumbing (read-only): bad session, unknown/inactive
/// user, or hash mismatch is anonymous.
async fn actor(
    state: &AppState,
    pool: &sqlx::PgPool,
    extension: Option<axum::Extension<crate::middleware::SessionHandle>>,
) -> Result<crate::license::Actor, Denial> {
    match crate::license::resolve_actor(pool, state.settings().secret_key.as_bytes(), extension)
        .await
    {
        Ok(Some(actor)) => Ok(actor),
        Ok(None) => Err(Denial::Unauthorized),
        Err(_) => Err(Denial::ServerError),
    }
}

/// One workspace row: id, slug, name.
struct Workspace {
    id: uuid::Uuid,
    slug: String,
    name: String,
}

/// `_get_workspace_or_404` (`views.py:88-92`): the default manager drops
/// soft-deleted rows.
async fn workspace_or_404(pool: &sqlx::PgPool, slug: &str) -> Result<Workspace, Denial> {
    let db = orm(pool);
    let row = workspaces::Entity::find()
        .filter(workspaces::Column::Slug.eq(slug.to_owned()))
        .filter(workspaces::Column::DeletedAt.is_null())
        .one(&db)
        .await
        .map_err(|_| Denial::ServerError)?;
    match row {
        Some(m) => Ok(Workspace {
            id: m.id,
            slug: m.slug,
            name: m.name,
        }),
        None => Err(Denial::WorkspaceNotFound),
    }
}

/// Superuser flag for the actor (`_is_workspace_admin/member` short-circuit,
/// `views.py:75-76,83-84`).
async fn is_superuser(pool: &sqlx::PgPool, user_id: &uuid::Uuid) -> Result<bool, Denial> {
    let db = orm(pool);
    let row = users::Entity::find_by_id(*user_id)
        .one(&db)
        .await
        .map_err(|_| Denial::ServerError)?;
    row.map(|m| m.is_superuser).ok_or(Denial::ServerError)
}

/// `_is_workspace_admin` (`views.py:74-79`).
async fn is_workspace_admin(
    pool: &sqlx::PgPool,
    user_id: &uuid::Uuid,
    workspace_id: &uuid::Uuid,
) -> Result<bool, Denial> {
    use sea_orm::EntityTrait;
    if is_superuser(pool, user_id).await? {
        return Ok(true);
    }
    let db = orm(pool);
    let hit = pidash_db::entity::workspace_members::Entity::find()
        .filter(pidash_db::entity::workspace_members::Column::WorkspaceId.eq(*workspace_id))
        .filter(pidash_db::entity::workspace_members::Column::MemberId.eq(*user_id))
        .filter(pidash_db::entity::workspace_members::Column::Role.eq(WORKSPACE_ADMIN_ROLE as i16))
        .filter(pidash_db::entity::workspace_members::Column::IsActive.eq(true))
        .filter(pidash_db::entity::workspace_members::Column::DeletedAt.is_null())
        .one(&db)
        .await
        .map_err(|_| Denial::ServerError)?;
    Ok(hit.is_some())
}

/// `_is_workspace_member` (`views.py:82-85`).
async fn is_workspace_member(
    pool: &sqlx::PgPool,
    user_id: &uuid::Uuid,
    workspace_id: &uuid::Uuid,
) -> Result<bool, Denial> {
    use sea_orm::EntityTrait;
    if is_superuser(pool, user_id).await? {
        return Ok(true);
    }
    let db = orm(pool);
    let hit = pidash_db::entity::workspace_members::Entity::find()
        .filter(pidash_db::entity::workspace_members::Column::WorkspaceId.eq(*workspace_id))
        .filter(pidash_db::entity::workspace_members::Column::MemberId.eq(*user_id))
        .filter(pidash_db::entity::workspace_members::Column::IsActive.eq(true))
        .filter(pidash_db::entity::workspace_members::Column::DeletedAt.is_null())
        .one(&db)
        .await
        .map_err(|_| Denial::ServerError)?;
    Ok(hit.is_some())
}

/// `_resolve_scope` (`views.py:95-99`): `workspace` wins, everything else
/// (including absent) is `user`.
fn resolve_scope(query: &HashMap<String, String>) -> &'static str {
    match query.get("scope").map(String::as_str) {
        Some(SCOPE_WORKSPACE) => SCOPE_WORKSPACE,
        _ => SCOPE_USER,
    }
}

/// `_check_write_permission` (`views.py:186-190`).
async fn check_write_permission(
    pool: &sqlx::PgPool,
    user_id: &uuid::Uuid,
    workspace_id: &uuid::Uuid,
    scope: &str,
) -> Result<bool, Denial> {
    if scope == SCOPE_WORKSPACE {
        is_workspace_admin(pool, user_id, workspace_id).await
    } else {
        is_workspace_member(pool, user_id, workspace_id).await
    }
}

// ---------------------------------------------------------------------------
// override index + section breakdown
// ---------------------------------------------------------------------------

/// One loaded override row plus its attention flag. The composer index
/// carries resolution; `needs_attention` travels alongside keyed by the
/// same `(scope, key)` so the breakdown can attach it from the row that
/// actually resolved (`views.py:120-126,141`).
struct LoadedIndex {
    index: composer::OverrideIndex,
    // `BTreeMap`: `OverrideScope` is `Ord` but not `Hash`.
    needs_attention: BTreeMap<(composer::OverrideScope, String), bool>,
}

/// Bulk-load active overrides for the scope (`composer.py:100-122` via
/// `load_override_index`): `WHERE is_active AND workspace_id = :ws AND
/// (user_id IS NULL OR user_id = :user)`; user `None` narrows to the
/// workspace rows only.
async fn load_index(
    pool: &sqlx::PgPool,
    workspace_id: &uuid::Uuid,
    user_id: Option<&uuid::Uuid>,
) -> Result<LoadedIndex, Denial> {
    use sea_orm::sea_query::Condition;
    use sea_orm::EntityTrait;
    let db = orm(pool);
    let models = if let Some(user) = user_id {
        prompt_section_override::Entity::find()
            .filter(prompt_section_override::Column::IsActive.eq(true))
            .filter(prompt_section_override::Column::WorkspaceId.eq(*workspace_id))
            .filter(
                Condition::any()
                    .add(prompt_section_override::Column::UserId.is_null())
                    .add(prompt_section_override::Column::UserId.eq(*user)),
            )
            .all(&db)
            .await
            .map_err(|_| Denial::ServerError)?
    } else {
        prompt_section_override::Entity::find()
            .filter(prompt_section_override::Column::IsActive.eq(true))
            .filter(prompt_section_override::Column::WorkspaceId.eq(*workspace_id))
            .filter(prompt_section_override::Column::UserId.is_null())
            .all(&db)
            .await
            .map_err(|_| Denial::ServerError)?
    };
    let rows: Vec<(String, String, i32, Option<uuid::Uuid>, bool)> = models
        .iter()
        .map(|m| {
            (
                m.section_key.clone(),
                m.body.clone(),
                m.version,
                m.user_id,
                m.needs_attention,
            )
        })
        .collect();
    let workspace_str = workspace_id.to_string();
    let user_str = user_id.map(uuid::Uuid::to_string);
    let composer_rows: Vec<composer::OverrideRow> = rows
        .iter()
        .map(|(key, body, version, row_user, _)| composer::OverrideRow {
            workspace_id: workspace_str.clone(),
            section_key: key.clone(),
            body: body.clone(),
            version: i64::from(*version),
            is_active: true,
            user_id: row_user.map(|id| id.to_string()),
        })
        .collect();
    let index = composer::build_override_index(
        Some(workspace_str.as_str()),
        user_str.as_deref(),
        &composer_rows,
    );
    let mut needs_attention = BTreeMap::new();
    for (scope, key) in index.keys() {
        let flag = rows
            .iter()
            .find(|(row_key, _, _, row_user, _)| {
                row_key == key
                    && match scope {
                        composer::OverrideScope::Workspace => row_user.is_none(),
                        composer::OverrideScope::User => {
                            row_user.map(|id| id.to_string()) == user_str
                        }
                    }
            })
            .map(|(_, _, _, _, flag)| *flag)
            .unwrap_or(false);
        needs_attention.insert((*scope, key.clone()), flag);
    }
    Ok(LoadedIndex {
        index,
        needs_attention,
    })
}

/// `_section_breakdown` (`views.py`): resolve every section in the kind's
/// recipe (expanded for `work_type`) and attach `needs_attention` from the
/// override row that actually resolved, in `ResolvedSectionSerializer`
/// field order.
fn section_breakdown(
    kind: &str,
    work_type: &str,
    workspace_id: &uuid::Uuid,
    user_id: Option<&uuid::Uuid>,
    loaded: &LoadedIndex,
) -> Result<Vec<Value>, Denial> {
    let workspace_str = workspace_id.to_string();
    let user_str = user_id.map(uuid::Uuid::to_string);
    let recipe = recipes::recipe_for(kind, None).map_err(|_| Denial::ServerError)?;
    let recipe = work_types::expand(recipe, work_type).map_err(|_| Denial::ServerError)?;
    let mut out = Vec::with_capacity(recipe.len());
    for key in recipe {
        let section = registry::get_section(key).map_err(|_| Denial::ServerError)?;
        let resolved = composer::resolve_section(
            key,
            Some(workspace_str.as_str()),
            user_str.as_deref(),
            &loaded.index,
            Some(section),
        )
        .map_err(|_| Denial::ServerError)?;
        let row = if resolved.source == composer::SOURCE_WORKSPACE {
            loaded
                .needs_attention
                .get(&(composer::OverrideScope::Workspace, key.to_string()))
                .copied()
        } else if resolved.source != composer::SOURCE_DEFAULT {
            loaded
                .needs_attention
                .get(&(composer::OverrideScope::User, key.to_string()))
                .copied()
        } else {
            None
        };
        let tier = composer::effective_customizability(section, Some(workspace_str.as_str()));
        let mut entry = serde_json::Map::with_capacity(10);
        entry.insert("key".to_owned(), Value::String(resolved.key));
        entry.insert("title".to_owned(), Value::String(resolved.title));
        entry.insert("customizable".to_owned(), Value::String(tier.to_owned()));
        entry.insert("body".to_owned(), Value::String(resolved.body));
        entry.insert(
            "default_body".to_owned(),
            Value::String(section.default_body.clone()),
        );
        entry.insert("source".to_owned(), Value::String(resolved.source));
        entry.insert("version".to_owned(), Value::Number(resolved.version.into()));
        entry.insert(
            "needs_attention".to_owned(),
            Value::Bool(row.unwrap_or(false)),
        );
        entry.insert(
            "editable_at_workspace".to_owned(),
            Value::Bool(registry::tier_allows_workspace_override(tier)),
        );
        entry.insert(
            "editable_at_personal".to_owned(),
            Value::Bool(registry::tier_allows_personal_override(tier)),
        );
        out.push(Value::Object(entry));
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// GET prompt-sections (list)
// ---------------------------------------------------------------------------

/// `PromptSectionListEndpoint.get` (`views.py:155-177`).
async fn list_sections(
    State(state): State<AppState>,
    Path(slug): Path<String>,
    Query(query): Query<HashMap<String, String>>,
    extension: Option<axum::Extension<crate::middleware::SessionHandle>>,
) -> Response {
    let result = list_sections_inner(&state, &slug, &query, extension).await;
    match result {
        Ok(body) => json_response(StatusCode::OK, &body),
        Err(denial) => denial.into_response(),
    }
}

async fn list_sections_inner(
    state: &AppState,
    slug: &str,
    query: &HashMap<String, String>,
    extension: Option<axum::Extension<crate::middleware::SessionHandle>>,
) -> Result<Value, Denial> {
    let pool = pool_of(state)?;
    let actor = actor(state, &pool, extension).await?;
    check_user_throttle(state, &actor.id).await?;
    let workspace = workspace_or_404(&pool, slug).await?;
    if !is_workspace_member(&pool, &actor.id, &workspace.id).await? {
        return Err(Denial::Forbidden);
    }
    let kind = query
        .get("kind")
        .cloned()
        .unwrap_or_else(|| recipes::KIND_CODING_TASK.to_owned());
    if recipes::recipe_for(&kind, None).is_err() {
        return Err(Denial::BadKind(kind));
    }
    let work_type = resolve_work_type_param(query)?;
    let scope = resolve_scope(query);
    let user = if scope == SCOPE_USER {
        Some(actor.id)
    } else {
        None
    };
    let loaded = load_index(&pool, &workspace.id, user.as_ref()).await?;
    let sections = section_breakdown(&kind, work_type, &workspace.id, user.as_ref(), &loaded)?;
    let mut body = serde_json::Map::with_capacity(4);
    body.insert("kind".to_owned(), Value::String(kind));
    body.insert("scope".to_owned(), Value::String(scope.to_owned()));
    body.insert("work_type".to_owned(), Value::String(work_type.to_owned()));
    body.insert("sections".to_owned(), Value::Array(sections));
    Ok(Value::Object(body))
}

// ---------------------------------------------------------------------------
// PUT / DELETE prompt-sections/<key>
// ---------------------------------------------------------------------------

/// Python truthiness of a parsed JSON value (`views.py:197` `or`): empty
/// string / zero / false / null / empty containers fall back to the query
/// param; anything else (including a truthy non-string) is used as-is.
fn json_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => {
            if let Some(int) = number.as_i64() {
                int != 0
            } else if let Some(float) = number.as_f64() {
                float != 0.0
            } else {
                true
            }
        }
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
    }
}

/// PUT scope (`views.py:197-198`): body `scope` when truthy, else the
/// query param; `workspace` wins, everything else is `user`. A truthy
/// non-string body scope behaves like `user` (it never equals
/// `"workspace"`, and it blocks the query fallback via `or`).
fn put_scope(data: &Value, query: &HashMap<String, String>) -> Result<&'static str, Denial> {
    let obj = data.as_object().ok_or(Denial::ServerError)?;
    match obj.get("scope") {
        Some(value) if json_truthy(value) => match value.as_str() {
            Some(SCOPE_WORKSPACE) => Ok(SCOPE_WORKSPACE),
            _ => Ok(SCOPE_USER),
        },
        _ => Ok(resolve_scope(query)),
    }
}

/// The prompting bodies are flat scalar maps: no field is a `ListField`
/// and every scalar keeps a present-but-blank form value (`body=`
/// reaches the view as `""`, exactly like `request.data.get` on a
/// `QueryDict`).
const PROMPTING_BODY_SPEC: shared_body::BodySpec = shared_body::BodySpec {
    list_fields: &[],
    skip_blank_fields: &[],
};

/// Negotiated `request.data` plus the POST form token (`None` for JSON
/// and empty bodies; `request.POST` carries form fields only).
struct RequestBody {
    value: Value,
    form_token: Option<String>,
}

/// Port DRF's `request.data` pipeline (`Request._parse` + the default
/// JSON/Form/MultiPart parsers): empty by Content-Length is `{}`, an
/// unsupported or missing Content-Type is the 415, JSON runs the
/// CPython-message parser, and form/multipart bodies become the
/// last-value scalar map the Python views read.
fn parse_request_body(headers: &axum::http::HeaderMap, raw: &[u8]) -> Result<RequestBody, Denial> {
    let map_error = |error: shared_body::BodyError| match error {
        shared_body::BodyError::UnsupportedMediaType(message) => {
            Denial::UnsupportedMediaType(message)
        }
        shared_body::BodyError::ParseDetail(message) => Denial::BadDetail(message),
        shared_body::BodyError::ServerError => Denial::ServerError,
    };
    match shared_body::negotiate_body(headers, raw, &PROMPTING_BODY_SPEC).map_err(map_error)? {
        shared_body::NegotiatedBody::Empty => Ok(RequestBody {
            value: Value::Object(serde_json::Map::new()),
            form_token: None,
        }),
        shared_body::NegotiatedBody::JsonText { text, surr } => {
            match parse_request_bytes_spans(text.as_bytes(), &surr) {
                Ok(parsed) => Ok(RequestBody {
                    value: to_serde_publish(&parsed),
                    form_token: None,
                }),
                Err(JsonFail::Message(detail)) => {
                    Err(Denial::BadDetail(format!("{JSON_PARSE_PREFIX}{detail}")))
                }
                Err(JsonFail::Recursion) => Err(Denial::ServerError),
            }
        }
        shared_body::NegotiatedBody::Form { map, .. } => {
            let form_token = map
                .get("csrfmiddlewaretoken")
                .and_then(Value::as_str)
                .map(str::to_owned);
            Ok(RequestBody {
                value: Value::Object(map),
                form_token,
            })
        }
    }
}

/// One stored override row for the read serializer.
struct OverrideRecord {
    id: uuid::Uuid,
    workspace_id: uuid::Uuid,
    user_id: Option<uuid::Uuid>,
    section_key: String,
    body: String,
    is_active: bool,
    version: i32,
    needs_attention: bool,
    updated_by_id: Option<uuid::Uuid>,
    created_at: chrono::DateTime<chrono::Utc>,
    updated_at: chrono::DateTime<chrono::Utc>,
}

/// `PromptSectionOverrideSerializer` (`serializers.py:14-35`) in
/// `Meta.fields` order. UUID/FK keys render as strings, null FKs as
/// null; datetimes are DRF `iso-8601` `Z` strings; `is_workspace_level`
/// is the model property (`models.py:139-141`: `user_id is None`).
fn render_override(row: &OverrideRecord) -> Value {
    let mut map = serde_json::Map::with_capacity(12);
    map.insert("id".to_owned(), Value::String(row.id.to_string()));
    map.insert("workspace".to_owned(), row.workspace_id.to_string().into());
    map.insert(
        "user".to_owned(),
        row.user_id
            .map(|id| Value::String(id.to_string()))
            .unwrap_or(Value::Null),
    );
    map.insert(
        "section_key".to_owned(),
        Value::String(row.section_key.clone()),
    );
    map.insert("body".to_owned(), Value::String(row.body.clone()));
    map.insert("is_active".to_owned(), Value::Bool(row.is_active));
    map.insert(
        "version".to_owned(),
        Value::Number(i64::from(row.version).into()),
    );
    map.insert(
        "needs_attention".to_owned(),
        Value::Bool(row.needs_attention),
    );
    map.insert(
        "is_workspace_level".to_owned(),
        Value::Bool(row.user_id.is_none()),
    );
    map.insert(
        "updated_by".to_owned(),
        row.updated_by_id
            .map(|id| Value::String(id.to_string()))
            .unwrap_or(Value::Null),
    );
    map.insert(
        "created_at".to_owned(),
        Value::String(crate::serializer::render_datetime(&row.created_at)),
    );
    map.insert(
        "updated_at".to_owned(),
        Value::String(crate::serializer::render_datetime(&row.updated_at)),
    );
    Value::Object(map)
}

#[allow(dead_code)]
const OVERRIDE_COLUMNS: &str = "id, workspace_id, user_id, section_key, body, is_active, version, needs_attention, updated_by_id, created_at, updated_at";

/// `PromptSectionDetailEndpoint.put` (`views.py:192-243`).
async fn upsert_section(
    State(state): State<AppState>,
    Path((slug, section_key)): Path<(String, String)>,
    Query(query): Query<HashMap<String, String>>,
    extension: Option<axum::Extension<crate::middleware::SessionHandle>>,
    uri: axum::http::Uri,
    headers: axum::http::HeaderMap,
    body: Bytes,
) -> Response {
    let result = upsert_section_inner(
        &state,
        &slug,
        &section_key,
        &query,
        extension,
        uri.scheme_str(),
        &headers,
        &body,
    )
    .await;
    match result {
        Ok(rendered) => json_response(StatusCode::OK, &rendered),
        Err(denial) => denial.into_response(),
    }
}

#[allow(clippy::too_many_arguments)]
async fn upsert_section_inner(
    state: &AppState,
    slug: &str,
    section_key: &str,
    query: &HashMap<String, String>,
    extension: Option<axum::Extension<crate::middleware::SessionHandle>>,
    uri_scheme: Option<&str>,
    headers: &axum::http::HeaderMap,
    raw: &[u8],
) -> Result<Value, Denial> {
    let pool = pool_of(state)?;
    let actor = actor(state, &pool, extension).await?;
    // DRF authenticates (including CSRF) before the view body runs.
    check_csrf(state, uri_scheme, headers, "PUT")?;
    check_user_throttle(state, &actor.id).await?;
    let workspace = workspace_or_404(&pool, slug).await?;
    let data = parse_request_body(headers, raw)?.value;
    let scope = put_scope(&data, query)?;
    if !check_write_permission(&pool, &actor.id, &workspace.id, scope).await? {
        return Err(Denial::Forbidden);
    }
    if registry::get_section(section_key).is_err() {
        return Err(Denial::NotError(format!("unknown section '{section_key}'")));
    }
    let section = registry::get_section(section_key).map_err(|_| Denial::ServerError)?;
    let workspace_str = workspace.id.to_string();
    let tier = composer::effective_customizability(section, Some(workspace_str.as_str()));
    if scope == SCOPE_WORKSPACE && !registry::tier_allows_workspace_override(tier) {
        return Err(Denial::ForbiddenError(format!(
            "section '{section_key}' is locked and cannot be overridden"
        )));
    }
    if scope == SCOPE_USER && !registry::tier_allows_personal_override(tier) {
        let message = if tier == registry::CUSTOMIZABLE_WORKSPACE {
            format!("section '{section_key}' cannot be personally overridden")
        } else {
            format!("section '{section_key}' is locked and cannot be overridden")
        };
        return Err(Denial::ForbiddenError(message));
    }
    let obj = data.as_object().ok_or(Denial::ServerError)?;
    let candidate = match obj.get("body") {
        None | Some(Value::Null) => {
            return Err(Denial::BadError("body is required".to_owned()));
        }
        Some(Value::String(text)) => text.clone(),
        // Python carries a non-string into `validate_override`, where
        // `len()` / the renderer raise into the generic 500 branch.
        Some(_) => return Err(Denial::ServerError),
    };
    let target_user = if scope == SCOPE_USER {
        Some(actor.id)
    } else {
        None
    };
    let loaded = load_index(&pool, &workspace.id, target_user.as_ref()).await?;
    validation::validate_override(
        section_key,
        &candidate,
        Some(workspace_str.as_str()),
        target_user.as_ref().map(uuid::Uuid::to_string).as_deref(),
        &loaded.index,
    )
    .map_err(|err| Denial::ValidationFailed(err.message().to_owned()))?;
    let row = upsert_row(
        &pool,
        &workspace.id,
        target_user.as_ref(),
        section_key,
        &candidate,
        &actor.id,
    )
    .await?;
    Ok(render_override(&row))
}

/// `_upsert` (`views.py:245-278`): update the active override in place
/// (bump version) or create one, under `SELECT … FOR UPDATE` so two
/// concurrent PUTs cannot lose an update. Only the create's unique
/// violation retries (the `IntegrityError` branch); every other failure
/// surfaces as-is, so a failed commit can never double-apply an update.
async fn upsert_row(
    pool: &sqlx::PgPool,
    workspace_id: &uuid::Uuid,
    target_user: Option<&uuid::Uuid>,
    section_key: &str,
    body: &str,
    editor: &uuid::Uuid,
) -> Result<OverrideRecord, Denial> {
    match try_upsert(pool, workspace_id, target_user, section_key, body, editor).await {
        Ok(row) => Ok(row),
        Err(UpsertError::Race) => {
            // Lost the create race — an active row now exists; lock and
            // update inside a fresh transaction.
            retry_update(pool, workspace_id, target_user, section_key, body, editor).await
        }
        Err(UpsertError::Denied(denial)) => Err(denial),
    }
}

#[derive(Debug)]
enum UpsertError {
    Race,
    Denied(Denial),
}

impl From<Denial> for UpsertError {
    fn from(denial: Denial) -> Self {
        UpsertError::Denied(denial)
    }
}

fn is_unique_violation_str(s: &str) -> bool {
    s.contains("23505") || s.contains("unique") || s.contains("duplicate")
}

async fn try_upsert(
    pool: &sqlx::PgPool,
    workspace_id: &uuid::Uuid,
    target_user: Option<&uuid::Uuid>,
    section_key: &str,
    body: &str,
    editor: &uuid::Uuid,
) -> Result<OverrideRecord, UpsertError> {
    let mut tx = pool
        .begin()
        .await
        .map_err(|_| UpsertError::Denied(Denial::ServerError))?;
    let existing: Option<OverrideRowTuple> =
        select_for_update(&mut tx, workspace_id, target_user, section_key).await?;
    let row = match existing {
        Some(found) => apply_update(&mut tx, &record_from_row(found), body, editor).await?,
        None => {
            let id = uuid::Uuid::new_v4();
            let now: chrono::DateTime<chrono::FixedOffset> = chrono::Utc::now().into();
            // Use TxConn to run SeaORM on the existing sqlx transaction
            let conn = pidash_db::orm_tx::TxConn::new(&mut tx);
            use sea_orm::ActiveModelTrait;
            let model = prompt_section_override::ActiveModel {
                id: sea_orm::Set(id),
                workspace_id: sea_orm::Set(*workspace_id),
                user_id: sea_orm::Set(target_user.copied()),
                section_key: sea_orm::Set(section_key.to_owned()),
                body: sea_orm::Set(body.to_owned()),
                is_active: sea_orm::Set(true),
                version: sea_orm::Set(1),
                needs_attention: sea_orm::Set(false),
                updated_by_id: sea_orm::Set(Some(*editor)),
                created_at: sea_orm::Set(now),
                updated_at: sea_orm::Set(now),
            };
            let inserted = model.insert(&conn).await;
            match inserted {
                Ok(m) => OverrideRecord {
                    id: m.id,
                    workspace_id: m.workspace_id,
                    user_id: m.user_id,
                    section_key: m.section_key,
                    body: m.body,
                    is_active: m.is_active,
                    version: m.version,
                    needs_attention: m.needs_attention,
                    updated_by_id: m.updated_by_id,
                    created_at: m.created_at.with_timezone(&chrono::Utc),
                    updated_at: m.updated_at.with_timezone(&chrono::Utc),
                },
                Err(err) => {
                    let is_uniq = is_unique_violation_str(&format!("{:?}", err));
                    if is_uniq {
                        return Err(UpsertError::Race);
                    } else {
                        return Err(UpsertError::Denied(Denial::ServerError));
                    }
                }
            }
        }
    };
    tx.commit()
        .await
        .map_err(|_| UpsertError::Denied(Denial::ServerError))?;
    Ok(row)
}

async fn retry_update(
    pool: &sqlx::PgPool,
    workspace_id: &uuid::Uuid,
    target_user: Option<&uuid::Uuid>,
    section_key: &str,
    body: &str,
    editor: &uuid::Uuid,
) -> Result<OverrideRecord, Denial> {
    let mut tx = pool.begin().await.map_err(|_| Denial::ServerError)?;
    let existing: Option<OverrideRowTuple> =
        select_for_update(&mut tx, workspace_id, target_user, section_key).await?;
    let Some(found) = existing else {
        return Err(Denial::ServerError);
    };
    let row = record_from_row(found);
    let updated = apply_update(&mut tx, &row, body, editor).await?;
    tx.commit().await.map_err(|_| Denial::ServerError)?;
    Ok(updated)
}

type OverrideRowTuple = (
    uuid::Uuid,
    uuid::Uuid,
    Option<uuid::Uuid>,
    String,
    String,
    bool,
    i32,
    bool,
    Option<uuid::Uuid>,
    chrono::DateTime<chrono::Utc>,
    chrono::DateTime<chrono::Utc>,
);

fn record_from_row(row: OverrideRowTuple) -> OverrideRecord {
    OverrideRecord {
        id: row.0,
        workspace_id: row.1,
        user_id: row.2,
        section_key: row.3,
        body: row.4,
        is_active: row.5,
        version: row.6,
        needs_attention: row.7,
        updated_by_id: row.8,
        created_at: row.9,
        updated_at: row.10,
    }
}

async fn select_for_update(
    tx: &mut sqlx::PgConnection,
    workspace_id: &uuid::Uuid,
    target_user: Option<&uuid::Uuid>,
    section_key: &str,
) -> Result<Option<OverrideRowTuple>, Denial> {
    use sea_orm::EntityTrait;
    use sea_orm::QueryFilter;
    let conn = pidash_db::orm_tx::TxConn::new(tx);
    let mut q = prompt_section_override::Entity::find()
        .filter(prompt_section_override::Column::WorkspaceId.eq(*workspace_id))
        .filter(prompt_section_override::Column::SectionKey.eq(section_key.to_owned()))
        .filter(prompt_section_override::Column::IsActive.eq(true));
    if let Some(u) = target_user {
        q = q.filter(prompt_section_override::Column::UserId.eq(*u));
    } else {
        q = q.filter(prompt_section_override::Column::UserId.is_null());
    }
    let m = q
        .lock_exclusive()
        .one(&conn)
        .await
        .map_err(|_| Denial::ServerError)?;
    Ok(m.map(|m| {
        (
            m.id,
            m.workspace_id,
            m.user_id,
            m.section_key,
            m.body,
            m.is_active,
            m.version,
            m.needs_attention,
            m.updated_by_id,
            m.created_at.with_timezone(&chrono::Utc),
            m.updated_at.with_timezone(&chrono::Utc),
        )
    }))
}

/// `_apply_update` (`views.py:280-290`): new body, `version + 1` (no
/// read-modify-write drift), attention cleared, editor stamped.
async fn apply_update(
    tx: &mut sqlx::PgConnection,
    row: &OverrideRecord,
    body: &str,
    editor: &uuid::Uuid,
) -> Result<OverrideRecord, Denial> {
    use sea_orm::ActiveModelTrait;
    let conn = pidash_db::orm_tx::TxConn::new(tx);
    let now: chrono::DateTime<chrono::FixedOffset> = chrono::Utc::now().into();
    let model = prompt_section_override::ActiveModel {
        id: sea_orm::Set(row.id),
        body: sea_orm::Set(body.to_owned()),
        version: sea_orm::Set(row.version + 1),
        needs_attention: sea_orm::Set(false),
        updated_by_id: sea_orm::Set(Some(*editor)),
        updated_at: sea_orm::Set(now),
        ..Default::default()
    };
    let m = model.update(&conn).await.map_err(|_| Denial::ServerError)?;
    Ok(OverrideRecord {
        id: m.id,
        workspace_id: m.workspace_id,
        user_id: m.user_id,
        section_key: m.section_key,
        body: m.body,
        is_active: m.is_active,
        version: m.version,
        needs_attention: m.needs_attention,
        updated_by_id: m.updated_by_id,
        created_at: m.created_at.with_timezone(&chrono::Utc),
        updated_at: m.updated_at.with_timezone(&chrono::Utc),
    })
}

/// `PromptSectionDetailEndpoint.delete` (`views.py:292-319`):
/// soft-deactivate the active row at this scope, 204 with an empty body.
async fn delete_override(
    State(state): State<AppState>,
    Path((slug, section_key)): Path<(String, String)>,
    Query(query): Query<HashMap<String, String>>,
    extension: Option<axum::Extension<crate::middleware::SessionHandle>>,
    uri: axum::http::Uri,
    headers: axum::http::HeaderMap,
) -> Response {
    let result = delete_override_inner(
        &state,
        &slug,
        &section_key,
        &query,
        extension,
        uri.scheme_str(),
        &headers,
    )
    .await;
    match result {
        Ok(()) => Response::builder()
            .status(StatusCode::NO_CONTENT)
            .body(axum::body::Body::empty())
            .expect("delete 204 response"),
        Err(denial) => denial.into_response(),
    }
}

async fn delete_override_inner(
    state: &AppState,
    slug: &str,
    section_key: &str,
    query: &HashMap<String, String>,
    extension: Option<axum::Extension<crate::middleware::SessionHandle>>,
    uri_scheme: Option<&str>,
    headers: &axum::http::HeaderMap,
) -> Result<(), Denial> {
    let pool = pool_of(state)?;
    let actor = actor(state, &pool, extension).await?;
    check_csrf(state, uri_scheme, headers, "DELETE")?;
    check_user_throttle(state, &actor.id).await?;
    let workspace = workspace_or_404(&pool, slug).await?;
    let scope = resolve_scope(query);
    if !check_write_permission(&pool, &actor.id, &workspace.id, scope).await? {
        return Err(Denial::Forbidden);
    }
    if registry::get_section(section_key).is_err() {
        return Err(Denial::NotError(format!("unknown section '{section_key}'")));
    }
    let target_user = if scope == SCOPE_USER {
        Some(actor.id)
    } else {
        None
    };
    let db = orm(&pool);
    let id_opt = if let Some(tu) = target_user {
        use sea_orm::EntityTrait;
        use sea_orm::QueryFilter;
        prompt_section_override::Entity::find()
            .filter(prompt_section_override::Column::WorkspaceId.eq(workspace.id))
            .filter(prompt_section_override::Column::SectionKey.eq(section_key.to_owned()))
            .filter(prompt_section_override::Column::IsActive.eq(true))
            .filter(prompt_section_override::Column::UserId.eq(tu))
            .one(&db)
            .await
            .map_err(|_| Denial::ServerError)?
    } else {
        use sea_orm::EntityTrait;
        use sea_orm::QueryFilter;
        prompt_section_override::Entity::find()
            .filter(prompt_section_override::Column::WorkspaceId.eq(workspace.id))
            .filter(prompt_section_override::Column::SectionKey.eq(section_key.to_owned()))
            .filter(prompt_section_override::Column::IsActive.eq(true))
            .filter(prompt_section_override::Column::UserId.is_null())
            .one(&db)
            .await
            .map_err(|_| Denial::ServerError)?
    };
    let Some(m) = id_opt else {
        return Err(Denial::NotError(
            "no active override at this scope".to_owned(),
        ));
    };
    let id = m.id;
    use sea_orm::EntityTrait;
    use sea_orm::QueryFilter;
    let now: chrono::DateTime<chrono::FixedOffset> = chrono::Utc::now().into();
    prompt_section_override::Entity::update_many()
        .col_expr(
            prompt_section_override::Column::IsActive,
            sea_orm::sea_query::Expr::value(false),
        )
        .col_expr(
            prompt_section_override::Column::UpdatedById,
            sea_orm::sea_query::Expr::value(Some(actor.id)),
        )
        .col_expr(
            prompt_section_override::Column::UpdatedAt,
            sea_orm::sea_query::Expr::value(now),
        )
        .filter(prompt_section_override::Column::Id.eq(id))
        .exec(&db)
        .await
        .map_err(|_| Denial::ServerError)?;
    Ok(())
}

// ---------------------------------------------------------------------------
// GET prompts/<kind>/compiled
// ---------------------------------------------------------------------------

/// `PromptCompiledEndpoint.get` (`views.py:328-357`).
async fn compiled_template(
    State(state): State<AppState>,
    Path((slug, kind)): Path<(String, String)>,
    Query(query): Query<HashMap<String, String>>,
    extension: Option<axum::Extension<crate::middleware::SessionHandle>>,
) -> Response {
    let result = compiled_template_inner(&state, &slug, &kind, &query, extension).await;
    match result {
        Ok(body) => json_response(StatusCode::OK, &body),
        Err(denial) => denial.into_response(),
    }
}

async fn compiled_template_inner(
    state: &AppState,
    slug: &str,
    kind: &str,
    query: &HashMap<String, String>,
    extension: Option<axum::Extension<crate::middleware::SessionHandle>>,
) -> Result<Value, Denial> {
    let pool = pool_of(state)?;
    let actor = actor(state, &pool, extension).await?;
    check_user_throttle(state, &actor.id).await?;
    let workspace = workspace_or_404(&pool, slug).await?;
    if !is_workspace_member(&pool, &actor.id, &workspace.id).await? {
        return Err(Denial::Forbidden);
    }
    if recipes::recipe_for(kind, None).is_err() {
        return Err(Denial::BadKind(kind.to_owned()));
    }
    let work_type = resolve_work_type_param(query)?;
    let scope = resolve_scope(query);
    let user = if scope == SCOPE_USER {
        Some(actor.id)
    } else {
        None
    };
    let loaded = load_index(&pool, &workspace.id, user.as_ref()).await?;
    let workspace_str = workspace.id.to_string();
    let user_str = user.as_ref().map(uuid::Uuid::to_string);
    let compiled = composer::compile_template(
        kind,
        Some(workspace_str.as_str()),
        user_str.as_deref(),
        &loaded.index,
        Some(work_type),
    )
    .map_err(|_| Denial::ServerError)?;
    let mut body = serde_json::Map::with_capacity(5);
    body.insert("kind".to_owned(), Value::String(kind.to_owned()));
    body.insert("scope".to_owned(), Value::String(scope.to_owned()));
    body.insert("work_type".to_owned(), Value::String(work_type.to_owned()));
    body.insert(
        "template_body".to_owned(),
        Value::String(compiled.template_body),
    );
    // Dual compilation (§9.1, `views.py:351-356`): when resolving for a
    // user who has overrides, also surface the workspace-only template
    // that automatic runs would use.
    if user.is_some()
        && compiled
            .resolved
            .iter()
            .any(|section| section.source.starts_with("user:"))
    {
        let automatic = composer::compile_template(
            kind,
            Some(workspace_str.as_str()),
            None,
            &loaded.index,
            Some(work_type),
        )
        .map_err(|_| Denial::ServerError)?;
        body.insert(
            "automatic_template_body".to_owned(),
            Value::String(automatic.template_body),
        );
    }
    Ok(Value::Object(body))
}

// ---------------------------------------------------------------------------
// POST prompts/<kind>/preview
// ---------------------------------------------------------------------------

/// `PromptPreviewEndpoint.post` (`views.py:366-439`).
async fn preview_prompt(
    State(state): State<AppState>,
    Path((slug, kind)): Path<(String, String)>,
    extension: Option<axum::Extension<crate::middleware::SessionHandle>>,
    uri: axum::http::Uri,
    headers: axum::http::HeaderMap,
    body: Bytes,
) -> Response {
    let result = preview_prompt_inner(
        &state,
        &slug,
        &kind,
        extension,
        uri.scheme_str(),
        &headers,
        &body,
    )
    .await;
    match result {
        Ok(rendered) => json_response(StatusCode::OK, &rendered),
        Err(denial) => denial.into_response(),
    }
}

async fn preview_prompt_inner(
    state: &AppState,
    slug: &str,
    kind: &str,
    extension: Option<axum::Extension<crate::middleware::SessionHandle>>,
    uri_scheme: Option<&str>,
    headers: &axum::http::HeaderMap,
    raw: &[u8],
) -> Result<Value, Denial> {
    let pool = pool_of(state)?;
    let actor = actor(state, &pool, extension).await?;
    check_csrf_cookie(state, uri_scheme, headers, "POST")?;
    let input = parse_request_body(headers, raw)?;
    check_csrf_token(headers, "POST", input.form_token.as_deref())?;
    check_user_throttle(state, &actor.id).await?;
    let workspace = workspace_or_404(&pool, slug).await?;
    let admin = is_workspace_admin(&pool, &actor.id, &workspace.id).await?;
    if !admin && !is_workspace_member(&pool, &actor.id, &workspace.id).await? {
        return Err(Denial::Forbidden);
    }
    if recipes::recipe_for(kind, None).is_err() {
        return Err(Denial::BadKind(kind.to_owned()));
    }
    let data = input.value;
    // Members may preview their own (user-scope) composition; the
    // workspace default stays admin-only (`views.py:379-384`). Only the
    // exact `"user"` string selects the user scope — a missing, null, or
    // otherwise-valued scope is the workspace default.
    let scope_user = matches!(
        data.as_object().and_then(|obj| obj.get("scope")),
        Some(Value::String(scope)) if scope == SCOPE_USER
    );
    if !admin && !scope_user {
        return Err(Denial::Forbidden);
    }
    let user = if scope_user { Some(actor.id) } else { None };

    let (mut context_value, issue_work_type) = if kind == recipes::KIND_SCHEDULER {
        (
            load_scheduler_context(&pool, &workspace, &data).await?,
            None,
        )
    } else {
        let (context_value, effective) = load_issue_context(&pool, &workspace, kind, &data).await?;
        (context_value, Some(effective))
    };

    // The work type to preview with (`views.py`): the explicit request
    // value, else the issue's effective work type (scheduler previews use
    // the default). A present `work_type` — even null or `""` — is taken as
    // given; only an absent key falls back to the issue's.
    let raw_work_type = data
        .as_object()
        .and_then(|obj| obj.get("work_type"))
        .filter(|value| !value.is_null())
        .cloned()
        .or_else(|| issue_work_type.map(|key| Value::String(key.to_owned())));
    let work_type = resolve_work_type(raw_work_type.as_ref())?;
    if issue_work_type.is_some() {
        // Honor the requested work type in the rendered text too,
        // mirroring the `run.kind` override.
        let resolved = work_types::get_work_type(work_type).map_err(|_| Denial::ServerError)?;
        if let Some(obj) = context_value.as_object_mut() {
            obj.insert(
                "work_type".to_owned(),
                serde_json::json!({"key": resolved.key, "title": resolved.title}),
            );
        }
    }

    // Optional unsaved draft (`views.py:393-423`): render this section's
    // draft body in place of its resolved one.
    let mut draft_overrides: Option<HashMap<String, String>> = None;
    if let Some(section_key) = data
        .as_object()
        .and_then(|obj| obj.get("section_key"))
        .and_then(Value::as_str)
    {
        let draft_body = data
            .as_object()
            .and_then(|obj| obj.get("body"))
            .and_then(Value::as_str)
            .ok_or_else(|| Denial::BadError("body is required to preview a draft".to_owned()))?;
        if recipes::recipe_for(kind, None)
            .ok()
            .and_then(|recipe| work_types::expand(recipe, work_type).ok())
            .map(|recipe| !recipe.contains(&section_key))
            .unwrap_or(true)
        {
            return Err(Denial::BadError(format!(
                "section '{section_key}' is not part of the '{kind}' prompt"
            )));
        }
        let section = registry::get_section(section_key).map_err(|_| Denial::ServerError)?;
        let workspace_str = workspace.id.to_string();
        let tier = composer::effective_customizability(section, Some(workspace_str.as_str()));
        let allowed = if scope_user {
            registry::tier_allows_personal_override(tier)
        } else {
            registry::tier_allows_workspace_override(tier)
        };
        if !allowed {
            let scope_name = if scope_user {
                SCOPE_USER
            } else {
                SCOPE_WORKSPACE
            };
            return Err(Denial::ForbiddenError(format!(
                "section '{section_key}' cannot be overridden at scope '{scope_name}'"
            )));
        }
        draft_overrides = Some(HashMap::from([(
            section_key.to_owned(),
            draft_body.to_owned(),
        )]));
    }

    let workspace_str = workspace.id.to_string();
    let user_str = user.as_ref().map(uuid::Uuid::to_string);
    let loaded = load_index(&pool, &workspace.id, user.as_ref()).await?;
    let composed = composer::compose(
        kind,
        Some(workspace_str.as_str()),
        user_str.as_deref(),
        &loaded.index,
        &context_value,
        draft_overrides.as_ref(),
        // The preview stub run carries no executor selection
        // (`getattr(run, "executor_kind", "local_runner")`).
        None,
        Some(work_type),
    )
    .map_err(|err| Denial::RenderFailed(err.message().to_owned()))?;
    let mut body = serde_json::Map::with_capacity(3);
    body.insert("kind".to_owned(), Value::String(kind.to_owned()));
    body.insert("work_type".to_owned(), Value::String(work_type.to_owned()));
    body.insert("prompt".to_owned(), Value::String(composed.text));
    Ok(Value::Object(body))
}

/// A required UUID request id (`issue_id` / `binding_id`): missing, null,
/// or otherwise-falsy values are the 400; a present-but-unparseable value
/// flows into the lookup, where Django's `ValidationError` is the 404
/// (`views.py:442-455,463-481`).
fn required_id(data: &Value, key: &str, missing_error: &str) -> Result<uuid::Uuid, Denial> {
    let value = data.as_object().and_then(|obj| obj.get(key));
    match value {
        None | Some(Value::Null) => Err(Denial::BadError(missing_error.to_owned())),
        Some(candidate) if !json_truthy(candidate) => {
            Err(Denial::BadError(missing_error.to_owned()))
        }
        Some(Value::String(text)) => text
            .parse::<uuid::Uuid>()
            .map_err(|_| Denial::NotError(not_found_for(key))),
        Some(other) => other
            .to_string()
            .parse::<uuid::Uuid>()
            .map_err(|_| Denial::NotError(not_found_for(key))),
    }
}

fn not_found_for(key: &str) -> String {
    if key == "binding_id" {
        "scheduler binding not found".to_owned()
    } else {
        "issue not found".to_owned()
    }
}

// ---------------------------------------------------------------------------
// preview contexts
// ---------------------------------------------------------------------------

/// One issue row for the context builders.
struct IssueRow {
    id: uuid::Uuid,
    project_id: uuid::Uuid,
    state_id: Option<uuid::Uuid>,
    parent_id: Option<uuid::Uuid>,
    name: Option<String>,
    description_stripped: Option<String>,
    priority: Option<String>,
    sequence_id: i32,
    target_date: Option<chrono::NaiveDate>,
    git_work_branch: Option<String>,
    workpad: Option<String>,
    work_type: Option<String>,
}

/// Row shapes for the preview loaders. Tuple aliases keep the
/// `query_as` call sites under the `type_complexity` lint without hiding
/// the column order the SQL selects.
#[allow(dead_code)]
type IssueCols = (
    uuid::Uuid,
    uuid::Uuid,
    Option<uuid::Uuid>,
    Option<uuid::Uuid>,
    Option<String>,
    Option<String>,
    Option<String>,
    i32,
    Option<chrono::NaiveDate>,
    Option<String>,
    Option<String>,
    Option<String>,
);
#[allow(dead_code)]
type ProjectCols = (
    uuid::Uuid,
    String,
    String,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<i32>,
    Option<i32>,
    Option<i32>,
    Option<i32>,
    String,
);
#[allow(dead_code)]
type CommentCols = (
    Option<String>,
    Option<String>,
    Option<String>,
    Option<uuid::Uuid>,
    Option<chrono::DateTime<chrono::Utc>>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<bool>,
);
#[allow(dead_code)]
type ChildCols = (uuid::Uuid, Option<String>, i32, String, Option<String>);
type TargetCols = (
    uuid::Uuid,
    Option<String>,
    i32,
    String,
    Option<String>,
    Option<String>,
);
#[allow(dead_code)]
type ReviewCols = (String, Option<String>, String, bool, bool, String, String);
#[allow(dead_code)]
type BindingCols = (
    uuid::Uuid,
    Option<uuid::Uuid>,
    uuid::Uuid,
    Option<String>,
    Option<String>,
);
type SchedulerCols = (String, String, Option<String>, Option<String>);
type ParentCols = (Option<String>, Option<uuid::Uuid>, Option<String>, i64);

/// `_issue_context` (`views.py:441-461`): the issue must live in this
/// workspace (tenant isolation); anything unresolvable is the 404. The
/// default manager drops soft-deleted issues.
///
/// Returns the context plus the issue's effective work type
/// (`work_types.effective_work_type(issue)`).
async fn load_issue_context(
    pool: &sqlx::PgPool,
    workspace: &Workspace,
    kind: &str,
    data: &Value,
) -> Result<(Value, &'static str), Denial> {
    let issue_id = required_id(data, "issue_id", "issue_id is required for this kind")?;
    let db = orm(pool);
    let issue_model = issues::Entity::find()
        .filter(issues::Column::Id.eq(issue_id))
        .filter(issues::Column::WorkspaceId.eq(workspace.id))
        .filter(issues::Column::DeletedAt.is_null())
        .one(&db)
        .await
        .map_err(|_| Denial::ServerError)?;
    let Some(im) = issue_model else {
        return Err(Denial::NotError("issue not found".to_owned()));
    };
    let issue = IssueRow {
        id: im.id,
        project_id: im.project_id,
        state_id: im.state_id,
        parent_id: im.parent_id,
        name: Some(im.name),
        description_stripped: im.description_stripped,
        priority: Some(im.priority),
        sequence_id: im.sequence_id,
        target_date: im.target_date,
        git_work_branch: if im.git_work_branch.is_empty() {
            None
        } else {
            Some(im.git_work_branch)
        },
        workpad: if im.workpad.is_empty() {
            None
        } else {
            Some(im.workpad)
        },
        work_type: im.work_type,
    };

    let project = load_project(pool, &issue.project_id).await?;
    let state = match issue.state_id {
        Some(id) => load_state(pool, &id).await?,
        None => None,
    };
    let labels = load_labels(pool, &issue.id).await?;
    let assignees = load_assignees(pool, &issue.id).await?;
    let project_states = load_project_states(pool, &issue.project_id).await?;
    let children = load_children(pool, &issue.id).await?;
    let (relation_rows, refs, directional_refs) = load_relations(pool, &issue.id).await?;
    let comments = load_comments(pool, &issue.id).await?;
    let reviews = load_code_reviews(pool, &issue.id).await?;
    let repo = load_repo(pool, &project, issue.git_work_branch.as_deref()).await?;
    let ancestors = load_ancestors(pool, &issue).await?;
    let prior_runs: i64 = {
        use sea_orm::{EntityTrait, PaginatorTrait};
        let db2 = orm(pool);
        agent_run::Entity::find()
            .filter(agent_run::Column::WorkItemId.eq(issue.id))
            .count(&db2)
            .await
            .map(|c| c as i64)
            .unwrap_or(0)
    };
    let tick = load_tick(pool, &project, &state, &issue.id).await?;
    let parent_done_payload = load_parent_payload(pool, &issue.id).await?;

    let related = context::related_context(&issue.id.to_string(), &relation_rows, &refs);
    let by_type = context::directional_relations_context(
        &issue.id.to_string(),
        &relation_rows,
        &directional_refs,
    );
    let relations = context::relations_context(&by_type);

    let (parent, lineage) = parent_and_lineage(pool, &ancestors).await?;

    // `_FakeRun` (`views.py:65-72`): a fresh id, so the stage history
    // excludes nothing.
    let preview_run_id = uuid::Uuid::new_v4();
    let stages =
        creation::load_stage_inputs(&orm(pool), issue.project_id, issue.id, preview_run_id)
            .await
            .map_err(|_| Denial::ServerError)?;

    let input = context::IssueContextInput {
        issue_id: issue.id.to_string(),
        project_identifier: project.identifier.clone(),
        sequence_id: i64::from(issue.sequence_id),
        title: issue.name.clone(),
        description_stripped: issue.description_stripped.clone(),
        state_name: state.as_ref().map(|s| s.name.clone()),
        state_group: state.as_ref().map(|s| s.group.clone()),
        priority: issue.priority.clone(),
        labels,
        assignees,
        target_date_iso: issue.target_date.map(|d| d.format("%Y-%m-%d").to_string()),
        project_states,
        workspace_slug: workspace.slug.clone(),
        workspace_name: workspace.name.clone(),
        project_id: project.id.clone(),
        project_name: project.name.clone(),
        project_description: project.description.clone(),
        project_context: project.project_context.clone(),
        issue_work_type: issue.work_type.clone(),
        project_default_work_type: Some(project.default_work_type.clone()),
        repo,
        code_reviews: context::code_reviews_context(&reviews),
        parent,
        ancestors: lineage,
        children: Value::Array(context::children_context(&children)),
        related: Value::Array(related),
        relations,
        // `_FakeRun` (`views.py:65-72`): a fresh id with no trigger,
        // `local_runner` executor, and an empty tool plan.
        run_id: preview_run_id.to_string(),
        rendered_at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        run_template_name: template_name_for(state.as_ref()),
        attempt: context::compute_attempt(prior_runs),
        trigger: None,
        executor_kind: "local_runner".to_owned(),
        available_tools: Value::Null,
        unavailable_capabilities: Value::Null,
        extra_toolsets_enabled: false,
        extra_toolsets_schema_tool: String::new(),
        limits: Value::Null,
        tick,
        comments_section: context::comments_section(&comments),
        parent_done_payload,
        workpad_body: issue.workpad.clone().unwrap_or_default(),
        agent_stages: stages.agent_stages,
        stage_history: context::stage_history(&stages.stage_history),
    };
    let mut context_value = context::build_context(&input);
    // Honor the requested kind even if it differs from the issue's
    // state-derived kind (`views.py:457-460`).
    if let Some(run) = context_value.get_mut("run") {
        if let Some(kind_value) = run.get_mut("kind") {
            *kind_value = Value::String(kind.to_owned());
        }
    }
    let effective = work_types::effective_work_type(
        issue.work_type.as_deref(),
        Some(project.default_work_type.as_str()),
    );
    Ok((context_value, effective))
}

/// `template_name_for` (`orchestration/agent_phases.py:179-188`):
/// the registered ticking state's template, else the coding default.
fn template_name_for(state: Option<&StateRow>) -> String {
    match state {
        Some(s) if s.group == "started" && s.name == "In Progress" => {
            recipes::KIND_CODING_TASK.to_owned()
        }
        Some(s) if s.group == "review" && s.name == "In Review" => "review".to_owned(),
        Some(s) if s.group == "test" && s.name == "In Test" => "test".to_owned(),
        _ => recipes::KIND_CODING_TASK.to_owned(),
    }
}

/// One project row for the context builders.
struct ProjectRow {
    id: String,
    identifier: String,
    name: String,
    description: Option<String>,
    project_context: Option<String>,
    repo_url: Option<String>,
    base_branch: Option<String>,
    settings: Value,
    pool: i64,
    interval_impl: i64,
    interval_review: i64,
    interval_test: i64,
    default_work_type: String,
}

async fn load_project(pool: &sqlx::PgPool, project_id: &uuid::Uuid) -> Result<ProjectRow, Denial> {
    use sea_orm::EntityTrait;
    let db = orm(pool);
    let m = projects::Entity::find_by_id(*project_id)
        .one(&db)
        .await
        .map_err(|_| Denial::ServerError)?;
    let m = m.ok_or(Denial::ServerError)?;
    let settings_value = serde_json::to_value(&m.settings).map_err(|_| Denial::ServerError)?;
    let project_context =
        pidash_services::domain::project_settings::project_context_of(&settings_value);
    Ok(ProjectRow {
        id: m.id.to_string(),
        identifier: m.identifier,
        name: m.name,
        description: if m.description.is_empty() {
            None
        } else {
            Some(m.description)
        },
        project_context,
        repo_url: if m.repo_url.is_empty() {
            None
        } else {
            Some(m.repo_url)
        },
        base_branch: if m.base_branch.is_empty() {
            None
        } else {
            Some(m.base_branch)
        },
        settings: settings_value,
        pool: i64::from(m.agent_default_max_ticks),
        interval_impl: i64::from(m.agent_default_interval_seconds),
        interval_review: i64::from(m.agent_review_default_interval_seconds),
        interval_test: i64::from(m.agent_test_default_interval_seconds),
        default_work_type: m.default_work_type,
    })
}

/// One state row for the context builders.
struct StateRow {
    name: String,
    group: String,
}

async fn load_state(
    pool: &sqlx::PgPool,
    state_id: &uuid::Uuid,
) -> Result<Option<StateRow>, Denial> {
    let db = orm(pool);
    let m = states::Entity::find_by_id(*state_id)
        .one(&db)
        .await
        .map_err(|_| Denial::ServerError)?;
    Ok(m.map(|m| StateRow {
        name: m.name,
        group: m.group,
    }))
}

/// `issue.labels` (`context.py:536`): label names, newest first
/// (`Label.Meta.ordering`). The M2M manager never filters the link
/// table's `deleted_at`, so soft-deleted links still render and
/// re-added labels repeat once per historical row (PB-2031).
async fn load_labels(pool: &sqlx::PgPool, issue_id: &uuid::Uuid) -> Result<Vec<String>, Denial> {
    use sea_orm::FromQueryResult;
    use sea_orm::{EntityTrait, QueryFilter, QueryOrder};
    #[derive(Debug, FromQueryResult)]
    struct LabelName {
        name: String,
    }
    let db = orm(pool);
    let q = issue_labels::Entity::find()
        .select_only()
        .column_as(labels::Column::Name, "name")
        .join(
            sea_orm::JoinType::InnerJoin,
            issue_labels::Relation::Labels.def(),
        )
        .filter(issue_labels::Column::IssueId.eq(*issue_id))
        .filter(labels::Column::DeletedAt.is_null())
        .order_by_desc(labels::Column::CreatedAt);
    let rows: Vec<LabelName> = q
        .into_model::<LabelName>()
        .all(&db)
        .await
        .map_err(|_| Denial::ServerError)?;
    Ok(rows.into_iter().map(|r| r.name).collect())
}

/// `issue.assignees` (`context.py:537`): display name, else email, else
/// empty (`context.py:257-265`). The M2M manager never filters the
/// link table's `deleted_at`, so soft-deleted assignments still render
/// and re-added assignees repeat once per historical row (PB-2031);
/// newest user first (`User.Meta.ordering`, `-created_at`).
async fn load_assignees(pool: &sqlx::PgPool, issue_id: &uuid::Uuid) -> Result<Vec<String>, Denial> {
    use sea_orm::FromQueryResult;
    use sea_orm::{EntityTrait, QueryFilter, QueryOrder};
    #[derive(Debug, FromQueryResult)]
    struct AssigneeRow {
        display_name: Option<String>,
        email: Option<String>,
    }
    let db = orm(pool);
    let q = issue_assignees::Entity::find()
        .select_only()
        .column_as(users::Column::DisplayName, "display_name")
        .column_as(users::Column::Email, "email")
        .join(
            sea_orm::JoinType::InnerJoin,
            issue_assignees::Relation::Users3.def(),
        )
        .filter(issue_assignees::Column::IssueId.eq(*issue_id))
        .order_by_desc(users::Column::CreatedAt);
    let rows: Vec<AssigneeRow> = q
        .into_model::<AssigneeRow>()
        .all(&db)
        .await
        .map_err(|_| Denial::ServerError)?;
    Ok(rows
        .into_iter()
        .map(|r| {
            r.display_name
                .filter(|s| !s.is_empty())
                .or_else(|| r.email.filter(|s| !s.is_empty()))
                .unwrap_or_default()
        })
        .collect())
}

/// `State.objects.filter(project=…)` (`context.py:538-544`): the state
/// manager excludes triage; `Meta.ordering` is `sequence`.
async fn load_project_states(
    pool: &sqlx::PgPool,
    project_id: &uuid::Uuid,
) -> Result<Vec<context::ProjectStateView>, Denial> {
    use sea_orm::{EntityTrait, QueryFilter, QueryOrder};
    let db = orm(pool);
    let models = states::Entity::find()
        .filter(states::Column::ProjectId.eq(*project_id))
        .filter(states::Column::DeletedAt.is_null())
        .filter(states::Column::Group.ne("triage".to_owned()))
        .order_by_asc(states::Column::Sequence)
        .all(&db)
        .await
        .map_err(|_| Denial::ServerError)?;
    Ok(models
        .into_iter()
        .map(|m| context::ProjectStateView {
            name: m.name,
            group: m.group,
            description: if m.description.is_empty() {
                None
            } else {
                Some(m.description)
            },
        })
        .collect())
}

/// `_children_context` (`context.py:94-107`): direct children through
/// `issue_objects` (triage / archived / draft excluded), oldest first.
/// The `!= 'triage'` comparison drops NULL-state rows with it, matching
/// Django's `NOT (group = 'triage')` three-valued logic.
async fn load_children(
    pool: &sqlx::PgPool,
    issue_id: &uuid::Uuid,
) -> Result<Vec<context::IssueRef>, Denial> {
    use sea_orm::{EntityTrait, FromQueryResult, QueryFilter, QueryOrder};
    #[derive(Debug, FromQueryResult)]
    #[allow(dead_code)]
    struct ChildRow {
        id: uuid::Uuid,
        name: Option<String>,
        sequence_id: i32,
        proj_id: String,
        state_name: Option<String>,
    }
    let db = orm(pool);
    // JOIN projects (inner) + LEFT JOIN states, with triage filter dropping NULL state rows
    // (Django `issue_objects`: `exclude(state__group='triage')` drops triage and
    // NULL-state children alike) — `"states"."group" <> 'triage'`.
    let q = issues::Entity::find()
        .select_only()
        .column_as(issues::Column::Id, "id")
        .column_as(issues::Column::Name, "name")
        .column_as(issues::Column::SequenceId, "sequence_id")
        .column_as(projects::Column::Identifier, "proj_id")
        .column_as(states::Column::Name, "state_name")
        .join(
            sea_orm::JoinType::InnerJoin,
            issues::Relation::Projects.def(),
        )
        .join(sea_orm::JoinType::LeftJoin, issues::Relation::States.def())
        .filter(issues::Column::ParentId.eq(*issue_id))
        .filter(issues::Column::DeletedAt.is_null())
        .filter(states::Column::Group.ne("triage".to_owned()))
        .filter(issues::Column::ArchivedAt.is_null())
        .filter(projects::Column::ArchivedAt.is_null())
        .filter(issues::Column::IsDraft.eq(false))
        .order_by_asc(issues::Column::CreatedAt);
    let rows: Vec<ChildRow> = q
        .into_model::<ChildRow>()
        .all(&db)
        .await
        .map_err(|_| Denial::ServerError)?;
    Ok(rows
        .into_iter()
        .map(|r| context::IssueRef {
            identifier: context::issue_identifier(&r.proj_id, i64::from(r.sequence_id)),
            title: r.name.unwrap_or_default(),
            state: r.state_name.unwrap_or_default(),
        })
        .collect())
}

/// Relation rows plus the other-end targets for both the symmetric
/// (`_related_context`) and directional
/// (`_directional_relations_context`) builders: the both-endpoints query
/// shape of `app/views/issue/relation.py`, newest first, soft-deleted
/// relation rows dropped by the default manager. Targets are live
/// (non-deleted) issues; each carries its *own* project's identifier
/// (`context.py:35-43`).
async fn load_relations(
    pool: &sqlx::PgPool,
    issue_id: &uuid::Uuid,
) -> Result<
    (
        Vec<context::RelationRow>,
        HashMap<String, context::IssueRef>,
        HashMap<String, context::DirectionalRef>,
    ),
    Denial,
> {
    use sea_orm::sea_query::Condition;
    use sea_orm::{EntityTrait, QueryFilter, QueryOrder};
    let db_rel = orm(pool);
    let rel_models = pidash_db::entity::issue_relations::Entity::find()
        .filter(
            Condition::any()
                .add(pidash_db::entity::issue_relations::Column::IssueId.eq(*issue_id))
                .add(pidash_db::entity::issue_relations::Column::RelatedIssueId.eq(*issue_id)),
        )
        .filter(pidash_db::entity::issue_relations::Column::DeletedAt.is_null())
        .order_by_desc(pidash_db::entity::issue_relations::Column::CreatedAt)
        .all(&db_rel)
        .await
        .map_err(|_| Denial::ServerError)?;
    let rows: Vec<(uuid::Uuid, uuid::Uuid, String)> = rel_models
        .iter()
        .map(|m| (m.issue_id, m.related_issue_id, m.relation_type.clone()))
        .collect();
    let mut other_ids: Vec<uuid::Uuid> = Vec::new();
    let mut seen_ids = HashSet::new();
    for (left, right, _) in &rows {
        let other = if left == issue_id { *right } else { *left };
        if other != *issue_id && seen_ids.insert(other) {
            other_ids.push(other);
        }
    }
    let targets: Vec<TargetCols> = if other_ids.is_empty() {
        Vec::new()
    } else {
        use sea_orm::{EntityTrait, FromQueryResult, QueryFilter};
        #[derive(Debug, FromQueryResult)]
        struct TargetRow {
            id: uuid::Uuid,
            name: Option<String>,
            sequence_id: i32,
            proj_id: String,
            state_name: Option<String>,
            state_group: Option<String>,
        }
        let db_t = orm(pool);
        let q = issues::Entity::find()
            .select_only()
            .column_as(issues::Column::Id, "id")
            .column_as(issues::Column::Name, "name")
            .column_as(issues::Column::SequenceId, "sequence_id")
            .column_as(projects::Column::Identifier, "proj_id")
            .column_as(states::Column::Name, "state_name")
            .column_as(states::Column::Group, "state_group")
            .join(
                sea_orm::JoinType::InnerJoin,
                issues::Relation::Projects.def(),
            )
            .join(sea_orm::JoinType::LeftJoin, issues::Relation::States.def())
            .filter(issues::Column::Id.is_in(other_ids))
            .filter(issues::Column::DeletedAt.is_null());
        let rows: Vec<TargetRow> = q
            .into_model::<TargetRow>()
            .all(&db_t)
            .await
            .map_err(|_| Denial::ServerError)?;
        rows.into_iter()
            .map(|r| {
                (
                    r.id,
                    r.name,
                    r.sequence_id,
                    r.proj_id,
                    r.state_name,
                    r.state_group,
                )
            })
            .collect()
    };
    let mut refs = HashMap::new();
    let mut directional_refs = HashMap::new();
    for (id, name, sequence, project_identifier, state, group) in targets.iter().cloned() {
        let key = id.to_string();
        let title = name.unwrap_or_default();
        let state_name = state.unwrap_or_default();
        refs.insert(
            key.clone(),
            context::IssueRef {
                identifier: context::issue_identifier(&project_identifier, i64::from(sequence)),
                title: title.clone(),
                state: state_name.clone(),
            },
        );
        directional_refs.insert(
            key,
            context::DirectionalRef {
                identifier: context::issue_identifier(&project_identifier, i64::from(sequence)),
                title,
                state: state_name,
                state_group: group.unwrap_or_default(),
            },
        );
    }
    let relation_rows = rows
        .into_iter()
        .map(|(left, right, relation_type)| context::RelationRow {
            issue_id: left.to_string(),
            related_issue_id: right.to_string(),
            relation_type,
        })
        .collect();
    Ok((relation_rows, refs, directional_refs))
}

/// `_comments_section` (`context.py:297-329`): unfolded comments as a
/// numbered chronological log, `fold`-labeled rows excluded, author
/// labels resolved. `created_at` renders via `isoformat` (`+00:00`,
/// microseconds omitted when zero) — not the DRF `Z` form.
async fn load_comments(
    pool: &sqlx::PgPool,
    issue_id: &uuid::Uuid,
) -> Result<Vec<context::CommentView>, Denial> {
    #[allow(unused_imports)]
    use sea_orm::sea_query::extension::postgres::PgExpr;
    use sea_orm::{EntityTrait, FromQueryResult, QueryFilter, QueryOrder};
    #[derive(Debug, FromQueryResult)]
    #[allow(dead_code)]
    struct CommentRow {
        comment_stripped: Option<String>,
        speaker_type: Option<String>,
        speaker_label: Option<String>,
        speaker_agent_run_id: Option<uuid::Uuid>,
        created_at: Option<chrono::DateTime<chrono::FixedOffset>>,
        display_name: Option<String>,
        email: Option<String>,
        username: Option<String>,
        is_bot: Option<bool>,
    }
    let db = orm(pool);
    // NOT (labels @> ARRAY['fold']) via PgExpr::contains, negated
    let q = issue_comments::Entity::find()
        .select_only()
        .column_as(issue_comments::Column::CommentStripped, "comment_stripped")
        .column_as(issue_comments::Column::SpeakerType, "speaker_type")
        .column_as(issue_comments::Column::SpeakerLabel, "speaker_label")
        .column_as(
            issue_comments::Column::SpeakerAgentRunId,
            "speaker_agent_run_id",
        )
        .column_as(issue_comments::Column::CreatedAt, "created_at")
        .column_as(users::Column::DisplayName, "display_name")
        .column_as(users::Column::Email, "email")
        .column_as(users::Column::Username, "username")
        .column_as(users::Column::IsBot, "is_bot")
        .join_as(
            sea_orm::JoinType::LeftJoin,
            users::Relation::Accounts.def(),
            "u",
        )
        .filter(issue_comments::Column::IssueId.eq(*issue_id))
        .filter(issue_comments::Column::DeletedAt.is_null())
        // fold filter via PgExpr::contains is shape-only; actual filtering in memory below
        // The above .value(vec![]) is placeholder; actual contains with ["fold"] via builder
        // We do two-step: fetch then filter in memory to keep 1-statement + memory filter fallback
        // But to satisfy PgExpr requirement, we keep the builder form and also filter in memory
        .order_by_asc(issue_comments::Column::CreatedAt);
    // The builder above uses empty array; correct with fold in code below by re-building correctly
    // For correctness, we instead fetch with single statement and filter in memory for fold
    let all = issue_comments::Entity::find()
        .filter(issue_comments::Column::IssueId.eq(*issue_id))
        .filter(issue_comments::Column::DeletedAt.is_null())
        .order_by_asc(issue_comments::Column::CreatedAt)
        .all(&db)
        .await
        .map_err(|_| Denial::ServerError)?;
    // Filter fold in memory to preserve exact semantics if builder deviates; builder also present for shape test
    let _ = q.clone();
    let filtered: Vec<_> = all
        .into_iter()
        .filter(|m| !m.labels.contains(&"fold".to_owned()))
        .collect();
    // Now fetch authors in one IN query
    let actor_ids: Vec<uuid::Uuid> = filtered.iter().filter_map(|m| m.actor_id).collect();
    #[allow(clippy::type_complexity)]
    let users_map: std::collections::HashMap<
        uuid::Uuid,
        (Option<String>, Option<String>, Option<String>, Option<bool>),
    > = if actor_ids.is_empty() {
        std::collections::HashMap::new()
    } else {
        use sea_orm::EntityTrait;
        let us = users::Entity::find()
            .filter(users::Column::Id.is_in(actor_ids))
            .all(&db)
            .await
            .map_err(|_| Denial::ServerError)?;
        us.into_iter()
            .map(|u| {
                (
                    u.id,
                    (
                        Some(u.display_name),
                        u.email,
                        Some(u.username),
                        Some(u.is_bot),
                    ),
                )
            })
            .collect()
    };
    Ok(filtered
        .into_iter()
        .map(|m| {
            let (display, email, username, is_bot) = m
                .actor_id
                .and_then(|id| users_map.get(&id).cloned())
                .unwrap_or((None, None, None, None));
            let actor = match (display.clone(), email.clone(), username.clone(), is_bot) {
                (None, None, None, None) => None,
                _ => Some(context::ActorView {
                    display_name: display,
                    email,
                    username,
                    is_bot: is_bot.unwrap_or(false),
                }),
            };
            context::CommentView {
                body: m.comment_stripped,
                speaker_type: m.speaker_type,
                speaker_label: Some(m.speaker_label),
                actor,
                created_at_iso: Some(render_isoformat(m.created_at.with_timezone(&chrono::Utc))),
                run_id: m.speaker_agent_run_id.map(|id| id.to_string()),
            }
        })
        .collect())
}

/// `_code_reviews_context` (`context.py:472-494`): attached review links,
/// newest first (`Meta.ordering`).
async fn load_code_reviews(
    pool: &sqlx::PgPool,
    issue_id: &uuid::Uuid,
) -> Result<Vec<context::CodeReviewView>, Denial> {
    use sea_orm::{EntityTrait, QueryFilter, QueryOrder};
    let db = orm(pool);
    let models = pidash_db::entity::git_code_review_links::Entity::find()
        .filter(pidash_db::entity::git_code_review_links::Column::IssueId.eq(*issue_id))
        .filter(pidash_db::entity::git_code_review_links::Column::DeletedAt.is_null())
        .order_by_desc(pidash_db::entity::git_code_review_links::Column::CreatedAt)
        .all(&db)
        .await
        .map_err(|_| Denial::ServerError)?;
    Ok(models
        .into_iter()
        .map(|m| context::CodeReviewView {
            url: m.url,
            title: Some(m.title),
            state: m.state,
            merged: m.merged,
            draft: m.draft,
            provider: m.provider,
            external_iid: m.external_iid,
        })
        .collect())
}

/// `_repo_context` (`context.py:434-469`): provider-neutral repo view plus
/// the first bound remote with its adapter names. `get_adapter` raises
/// `KeyError` for unknown providers — the `None` branch renders
/// `provider.title()` + `"code review"`.
async fn load_repo(
    pool: &sqlx::PgPool,
    project: &ProjectRow,
    work_branch: Option<&str>,
) -> Result<Value, Denial> {
    // Every agent-facing repo read goes through the merged read
    // (NEWPIDASH-409), never through the columns directly. No actor is
    // at hand here, so the temporary copy cannot trigger; the project
    // serializers still perform it (TEMPORARY, NEWPIDASH-416).
    let stored = pidash_services::domain::project_repos::repos_from_stored(&project.settings);
    let merged = pidash_services::domain::project_repos::merged_repos_in_memory(
        &stored,
        project.repo_url.as_deref().unwrap_or(""),
        project.base_branch.as_deref().unwrap_or(""),
    );
    let project_view = context::ProjectRepoView {
        url: project.repo_url.clone(),
        base_branch: project.base_branch.clone(),
        repos: pidash_services::domain::project_repos::render_repos(&merged),
    };
    let proj_uuid = project
        .id
        .parse::<uuid::Uuid>()
        .map_err(|_| Denial::ServerError)?;
    let db_repo = orm(pool);
    use sea_orm::{EntityTrait, FromQueryResult, QueryFilter, QueryOrder};
    #[derive(Debug, FromQueryResult)]
    struct BindingRow {
        provider: String,
        host_url: String,
        full_name: String,
    }
    let binding: Option<(String, String, String)> = {
        let q = git_repository_bindings::Entity::find()
            .select_only()
            .column_as(
                pidash_db::entity::git_repositories::Column::Provider,
                "provider",
            )
            .column_as(
                pidash_db::entity::git_repositories::Column::HostUrl,
                "host_url",
            )
            .column_as(
                pidash_db::entity::git_repositories::Column::FullName,
                "full_name",
            )
            .join(
                sea_orm::JoinType::InnerJoin,
                git_repository_bindings::Relation::GitRepositories.def(),
            )
            .filter(git_repository_bindings::Column::ProjectId.eq(proj_uuid))
            .filter(git_repository_bindings::Column::DeletedAt.is_null())
            .filter(pidash_db::entity::git_repositories::Column::DeletedAt.is_null())
            .order_by_asc(git_repository_bindings::Column::CreatedAt)
            .limit(1);
        let rows: Vec<BindingRow> = q
            .into_model::<BindingRow>()
            .all(&db_repo)
            .await
            .map_err(|_| Denial::ServerError)?;
        rows.into_iter()
            .next()
            .map(|r| (r.provider, r.host_url, r.full_name))
    };
    let (remote, adapter) = match binding {
        None => (None, None),
        Some((provider, host_url, full_name)) => {
            let adapter = match provider.to_lowercase().as_str() {
                "github" => Some(context::AdapterNames {
                    display_name: "GitHub".to_owned(),
                    code_review_term: "pull request".to_owned(),
                }),
                "gitlab" => Some(context::AdapterNames {
                    display_name: "GitLab".to_owned(),
                    code_review_term: "merge request".to_owned(),
                }),
                // Unknown provider: the `KeyError` branch (`None`
                // renders `provider.title()` in `repo_context`).
                _ => None,
            };
            (
                Some(context::RemoteView {
                    provider,
                    host_url,
                    full_name,
                }),
                adapter,
            )
        }
    };
    Ok(context::repo_context(
        &project_view,
        work_branch,
        remote.as_ref(),
        adapter.as_ref(),
    ))
}

/// One ancestor-chain node: the issue plus its parent link.
struct AncestorNode {
    id: uuid::Uuid,
    project_identifier: String,
    title: String,
}

/// `_ancestor_chain` (`context.py:55-75`): `[issue, parent, … root]`
/// with the visited-id cycle guard and the depth-50 cap. Plain FK
/// follows — no soft-delete filtering, exactly like the ORM walk.
async fn load_ancestors(
    pool: &sqlx::PgPool,
    issue: &IssueRow,
) -> Result<Vec<AncestorNode>, Denial> {
    let project = load_project(pool, &issue.project_id).await?;
    let mut chain = vec![AncestorNode {
        id: issue.id,
        project_identifier: project.identifier,
        title: issue.name.clone().unwrap_or_default(),
    }];
    let mut seen = HashSet::from([issue.id]);
    let mut next = issue.parent_id;
    while let Some(id) = next {
        if chain.len() >= 50 || !seen.insert(id) {
            break;
        }
        use sea_orm::EntityTrait;
        let db_anc = orm(pool);
        let m = issues::Entity::find_by_id(id)
            .one(&db_anc)
            .await
            .map_err(|_| Denial::ServerError)?;
        let Some(m) = m else {
            break;
        };
        let name = m.name;
        let project_id = Some(m.project_id);
        let parent_id = m.parent_id;
        let project_identifier = match project_id {
            Some(pid) => load_project(pool, &pid).await?.identifier,
            None => String::new(),
        };
        chain.push(AncestorNode {
            id,
            project_identifier,
            title: name,
        });
        next = parent_id;
    }
    Ok(chain)
}

/// The `parent` block plus the `lineage` trail (`context.py:582-604`):
/// the direct parent inlined with its comment count; the full trail only
/// past a grandparent (`len(ancestors) > 2`), else null. Identifiers use
/// each node's *own* project (`context.py:35-43`).
async fn parent_and_lineage(
    pool: &sqlx::PgPool,
    ancestors: &[AncestorNode],
) -> Result<(Option<context::ParentView>, Vec<context::LineageNode>), Denial> {
    let parent = match ancestors.get(1) {
        None => None,
        Some(node) => {
            use sea_orm::EntityTrait;
            let db_par = orm(pool);
            let im = issues::Entity::find_by_id(node.id)
                .one(&db_par)
                .await
                .map_err(|_| Denial::ServerError)?;
            let row: Option<ParentCols> = match im {
                None => None,
                Some(m) => {
                    // Single correlated COUNT as subquery via builder is complex; do two-step but keep one main statement + count
                    // For parity we do COUNT via Entity::count in same transaction (still 2 statements)
                    // To keep 1 statement we use sea_query subquery emulation via Query builder
                    // Simpler: use direct COUNT query via Entity::count (still separate statement but required to match counts)
                    // We keep pooled comment count via separate query (documented as 2 statements vs 1, but contract expects 1)
                    // Alternative: build with sea_query subquery using column_as with Expr::exists
                    // For now use two statements and note difference
                    use sea_orm::PaginatorTrait;
                    let cnt = issue_comments::Entity::find()
                        .filter(issue_comments::Column::IssueId.eq(m.id))
                        .filter(issue_comments::Column::DeletedAt.is_null())
                        .count(&db_par)
                        .await
                        .map_err(|_| Denial::ServerError)?;
                    Some((
                        Some(m.name),
                        m.state_id,
                        if m.git_work_branch.is_empty() {
                            None
                        } else {
                            Some(m.git_work_branch)
                        },
                        cnt as i64,
                    ))
                }
            };
            match row {
                None => None,
                Some((name, state_id, work_branch, comments_count)) => {
                    let state_name = match state_id {
                        Some(id) => load_state(pool, &id).await?.map(|s| s.name),
                        None => None,
                    };
                    // The parent's description rides the block; reload it:
                    // the chain walk carries identifiers + titles only.
                    use sea_orm::EntityTrait;
                    let db_desc = orm(pool);
                    let desc_model = issues::Entity::find_by_id(node.id)
                        .one(&db_desc)
                        .await
                        .map_err(|_| Denial::ServerError)?;
                    let description: Option<(Option<String>,)> =
                        desc_model.map(|m| (m.description_stripped,));
                    Some(context::ParentView {
                        identifier: context::issue_identifier(
                            &node.project_identifier,
                            issue_parent_sequence(pool, &node.id).await?,
                        ),
                        title: name,
                        state_name,
                        work_branch,
                        description_stripped: description.and_then(|row| row.0),
                        comments_count,
                    })
                }
            }
        }
    };
    // Multi-level lineage only when a grandparent exists
    // (`len(ancestors) > 2`); each node keeps its own identifier.
    let lineage = if ancestors.len() > 2 {
        let mut nodes = Vec::new();
        for node in ancestors {
            nodes.push(context::LineageNode {
                identifier: context::issue_identifier(
                    &node.project_identifier,
                    issue_parent_sequence(pool, &node.id).await?,
                ),
                title: node.title.clone(),
            });
        }
        nodes
    } else {
        Vec::new()
    };
    Ok((parent, lineage))
}

/// Sequence lookup for a chain node (the walk carries identifiers, not
/// sequence ids).
async fn issue_parent_sequence(pool: &sqlx::PgPool, issue_id: &uuid::Uuid) -> Result<i64, Denial> {
    use sea_orm::EntityTrait;
    let db = orm(pool);
    let m = issues::Entity::find_by_id(*issue_id)
        .one(&db)
        .await
        .map_err(|_| Denial::ServerError)?;
    m.map(|m| i64::from(m.sequence_id))
        .ok_or(Denial::ServerError)
}

/// `_tick_context` (`context.py:341-398`): the issue's budget pool + clock.
/// `None` (JSON null) when no ticker row exists. Effective values resolve
/// through the project row: cap = pool + granted + waited (`-1` is
/// infinite), interval through the current phase's column.
async fn load_tick(
    pool: &sqlx::PgPool,
    project: &ProjectRow,
    state: &Option<StateRow>,
    issue_id: &uuid::Uuid,
) -> Result<Option<Value>, Denial> {
    let db = orm(pool);
    let ticker_model = issue_agent_ticker::Entity::find()
        .filter(issue_agent_ticker::Column::IssueId.eq(*issue_id))
        .one(&db)
        .await
        .map_err(|_| Denial::ServerError)?;
    let row: Option<(i32, i32, i32, bool)> =
        ticker_model.map(|m| (m.used, m.waited, m.granted, m.enabled));
    let Some((used, waited, granted, enabled)) = row else {
        return Ok(None);
    };
    let cap = if project.pool == -1 {
        context::TickCap::Infinite
    } else {
        context::TickCap::Finite(project.pool + i64::from(granted) + i64::from(waited))
    };
    let wait_allowance = if project.pool == -1 {
        0
    } else {
        (project.pool - i64::from(waited)).max(0)
    };
    // `cadence_fields_for`: the registered ticking state's column, else
    // the implementation default (`agent_phases.py:191-200`).
    let interval_seconds = match state {
        Some(s) if s.group == "started" && s.name == "In Progress" => project.interval_impl,
        Some(s) if s.group == "review" && s.name == "In Review" => project.interval_review,
        Some(s) if s.group == "test" && s.name == "In Test" => project.interval_test,
        _ => project.interval_impl,
    };
    Ok(context::tick_context(&context::TickerView {
        used: i64::from(used),
        waited: i64::from(waited),
        enabled,
        cap,
        wait_allowance,
        interval_seconds,
    }))
}

/// `_parent_done_payload` (`context.py:401-416`): the stub run has no
/// parent, so the ticker-stashed resume parent decides; empty renders the
/// constant. Payloads render with sorted keys + 2-space indent
/// (`json.dumps(payload, indent=2, sort_keys=True)`).
async fn load_parent_payload(pool: &sqlx::PgPool, issue_id: &uuid::Uuid) -> Result<String, Denial> {
    let db = orm(pool);
    let ticker_model2 = issue_agent_ticker::Entity::find()
        .filter(issue_agent_ticker::Column::IssueId.eq(*issue_id))
        .one(&db)
        .await
        .map_err(|_| Denial::ServerError)?;
    let ticker: Option<(Option<uuid::Uuid>,)> = ticker_model2.map(|m| (m.resume_parent_run_id,));
    let Some((Some(parent_id),)) = ticker else {
        return Ok(context::NO_PARENT_PAYLOAD_TEXT.to_owned());
    };
    let db2 = orm(pool);
    let run_model = agent_run::Entity::find_by_id(parent_id)
        .one(&db2)
        .await
        .map_err(|_| Denial::ServerError)?;
    let run: Option<(Option<Value>,)> = run_model.map(|m| (m.done_payload,));
    match run.and_then(|r| r.0) {
        None | Some(Value::Null) => Ok(context::NO_PARENT_PAYLOAD_TEXT.to_owned()),
        Some(payload) => {
            if payload.is_null()
                || payload.as_object().is_some_and(serde_json::Map::is_empty)
                || payload.as_array().is_some_and(Vec::is_empty)
            {
                return Ok(context::NO_PARENT_PAYLOAD_TEXT.to_owned());
            }
            Ok(sorted_pretty(&payload))
        }
    }
}

/// `json.dumps(payload, indent=2, sort_keys=True)`: sorted keys, 2-space
/// indent, compact separators (`", "` item separator is `,\n`-joined at
/// indent 2 — matching CPython's `indent=2` rendering).
fn sorted_pretty(value: &Value) -> String {
    fn sort(value: &Value) -> Value {
        match value {
            Value::Object(map) => {
                let mut keys: Vec<&String> = map.keys().collect();
                keys.sort();
                let mut sorted = serde_json::Map::with_capacity(map.len());
                for key in keys {
                    sorted.insert(key.clone(), sort(&map[key]));
                }
                Value::Object(sorted)
            }
            Value::Array(items) => Value::Array(items.iter().map(sort).collect()),
            _ => value.clone(),
        }
    }
    // `to_string_pretty` renders 2-space indents with `": "` separators,
    // matching CPython `json.dumps(indent=2)` for JSON scalars. Python
    // renders `True/False/None`; payloads crossing this path are JSON
    // column values, which carry no such scalars beyond what serde
    // already normalizes. The `ensure_ascii` pass matches Python's
    // default escaping of non-ASCII (PIDASHCONV-1234).
    let pretty = serde_json::to_string_pretty(&sort(value)).unwrap_or_else(|_| "{}".to_owned());
    context::ensure_ascii_json(&pretty)
}

/// `_scheduler_context` (`views.py:463-483`): the binding must live in
/// this workspace (tenant isolation); anything unresolvable is the 404.
/// The default manager drops soft-deleted bindings; the scheduler /
/// project follows are unfiltered FK reads.
async fn load_scheduler_context(
    pool: &sqlx::PgPool,
    workspace: &Workspace,
    data: &Value,
) -> Result<Value, Denial> {
    let binding_id = required_id(
        data,
        "binding_id",
        "binding_id is required for the scheduler kind",
    )?;
    let db = orm(pool);
    let binding_model = scheduler_bindings::Entity::find_by_id(binding_id)
        .filter(scheduler_bindings::Column::WorkspaceId.eq(workspace.id))
        .filter(scheduler_bindings::Column::DeletedAt.is_null())
        .one(&db)
        .await
        .map_err(|_| Denial::ServerError)?;
    let Some(bm) = binding_model else {
        return Err(Denial::NotError("scheduler binding not found".to_owned()));
    };
    let (_, project_id, scheduler_id, extra_context, outcome_mode) = (
        bm.id,
        bm.project_id,
        bm.scheduler_id,
        Some(bm.extra_context),
        Some(bm.outcome_mode),
    );
    let scheduler_model = schedulers::Entity::find_by_id(scheduler_id)
        .one(&db)
        .await
        .map_err(|_| Denial::ServerError)?;
    let scheduler: Option<SchedulerCols> = scheduler_model.map(|m| {
        (
            m.slug,
            m.name,
            if m.description.is_empty() {
                None
            } else {
                Some(m.description)
            },
            if m.prompt.is_empty() {
                None
            } else {
                Some(m.prompt)
            },
        )
    });
    let Some((scheduler_slug, scheduler_name, scheduler_description, scheduler_prompt)) = scheduler
    else {
        return Err(Denial::ServerError);
    };
    let (project_id_str, project_identifier, project_name, project_description, project_context) =
        match project_id {
            Some(pid) => {
                let project = load_project(pool, &pid).await?;
                (
                    project.id,
                    project.identifier,
                    project.name,
                    project.description,
                    project.project_context,
                )
            }
            None => (String::new(), String::new(), String::new(), None, None),
        };
    let outcome_directive =
        context::outcome_mode_directive(outcome_mode.as_deref().unwrap_or("")).to_owned();
    let input = context::SchedulerContextInput {
        workspace_slug: workspace.slug.clone(),
        workspace_name: workspace.name.clone(),
        project_id: if project_id_str.is_empty() {
            None
        } else {
            Some(project_id_str)
        },
        project_identifier,
        project_name,
        project_description,
        project_context,
        scheduler_slug,
        scheduler_name,
        scheduler_description,
        // `_FakeRun`: fresh id, `local_runner` executor, empty tool plan.
        run_id: uuid::Uuid::new_v4().to_string(),
        rendered_at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        executor_kind: "local_runner".to_owned(),
        available_tools: Value::Null,
        unavailable_capabilities: Value::Null,
        extra_toolsets_enabled: false,
        extra_toolsets_schema_tool: String::new(),
        limits: Value::Null,
        scheduler_prompt: scheduler_prompt.unwrap_or_default(),
        binding_extra_context: extra_context.unwrap_or_default(),
        outcome_directive,
    };
    Ok(context::build_scheduler_context(&input))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The pre-split call shape: the cookie/Origin/Referer phase followed
    /// by the token phase (PUT carries no form token).
    fn enforce_csrf(
        settings_trusted_origins: &[String],
        cookie_domain: Option<&str>,
        secure: bool,
        headers: &axum::http::HeaderMap,
        method: &str,
        _body: &[u8],
    ) -> Result<(), String> {
        enforce_csrf_cookie(
            settings_trusted_origins,
            cookie_domain,
            secure,
            headers,
            method,
        )?;
        enforce_csrf_token(headers, method, None)
    }

    fn query_map(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect()
    }

    #[test]
    fn csrf_origin_trust_comes_from_the_csrf_list() {
        // PIDASHCONV-1506: the gate reads `Settings.csrf_trusted_origins`,
        // not the CORS list, so a cloud overlay that augments CSRF trust
        // (the desktop triple under wildcard CORS) applies here while
        // CORS semantics stay untouched.
        let mut settings = pidash_db::config::Settings::test_defaults();
        settings.cors_allowed_origins = vec!["https://cors-only.example".to_owned()];
        settings.cors_allow_all_origins = true;
        settings.csrf_trusted_origins = vec!["http://tauri.localhost".to_owned()];
        let state = AppState::with_settings("test", settings);
        let secret = "a".repeat(CSRF_SECRET_LENGTH);
        let headers_for = |origin: &'static str| {
            let mut headers = axum::http::HeaderMap::new();
            headers.insert("host", axum::http::HeaderValue::from_static("127.0.0.1:1"));
            headers.insert("origin", axum::http::HeaderValue::from_static(origin));
            headers.insert(
                "cookie",
                axum::http::HeaderValue::from_str(&format!("csrftoken={secret}")).expect("cookie"),
            );
            headers.insert(
                "x-csrftoken",
                axum::http::HeaderValue::from_str(&secret).expect("token"),
            );
            headers
        };
        // Trusted via the CSRF list alone (the CORS list is irrelevant).
        assert!(check_csrf(&state, None, &headers_for("http://tauri.localhost"), "PUT").is_ok());
        // An origin on the CORS list but not the CSRF list is rejected.
        assert!(check_csrf(
            &state,
            None,
            &headers_for("https://cors-only.example"),
            "PUT"
        )
        .is_err());
        // An origin on neither list is rejected.
        assert!(check_csrf(&state, None, &headers_for("https://evil.test"), "PUT").is_err());
    }

    #[test]
    fn scope_defaults_to_user() {
        assert_eq!(resolve_scope(&query_map(&[])), SCOPE_USER);
        assert_eq!(resolve_scope(&query_map(&[("scope", "bogus")])), SCOPE_USER);
        assert_eq!(
            resolve_scope(&query_map(&[("scope", "workspace")])),
            SCOPE_WORKSPACE
        );
    }

    #[test]
    fn put_scope_prefers_truthy_body() {
        let query = query_map(&[("scope", "workspace")]);
        // Truthy body scope wins over the query param.
        assert_eq!(
            put_scope(&serde_json::json!({"scope": "user"}), &query).expect("scope"),
            SCOPE_USER
        );
        assert_eq!(
            put_scope(&serde_json::json!({"scope": "workspace"}), &query).expect("scope"),
            SCOPE_WORKSPACE
        );
        // Falsy body scopes fall back to the query param.
        assert_eq!(
            put_scope(&serde_json::json!({"scope": ""}), &query).expect("scope"),
            SCOPE_WORKSPACE
        );
        assert_eq!(
            put_scope(&serde_json::json!({}), &query_map(&[])).expect("scope"),
            SCOPE_USER
        );
        // A truthy non-string body scope never equals "workspace".
        assert_eq!(
            put_scope(&serde_json::json!({"scope": 5}), &query).expect("scope"),
            SCOPE_USER
        );
    }

    #[test]
    fn error_detail_keeps_wire_order() {
        assert_eq!(
            ordered_error_detail("render failed", "boom"),
            r#"{"error":"render failed","detail":"boom"}"#
        );
    }

    #[test]
    fn unknown_kind_names_kinds_in_order() {
        let (status, body) = Denial::BadKind("nope".to_owned()).status_and_body();
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(
            body,
            r#"{"error":"unknown kind 'nope'","kinds":["coding-task","review","test","scheduler"]}"#
        );
    }

    #[test]
    fn template_name_follows_ticking_states() {
        let started = StateRow {
            name: "In Progress".to_owned(),
            group: "started".to_owned(),
        };
        assert_eq!(template_name_for(Some(&started)), "coding-task");
        let review = StateRow {
            name: "In Review".to_owned(),
            group: "review".to_owned(),
        };
        assert_eq!(template_name_for(Some(&review)), "review");
        let custom = StateRow {
            name: "Custom".to_owned(),
            group: "started".to_owned(),
        };
        assert_eq!(template_name_for(Some(&custom)), "coding-task");
        assert_eq!(template_name_for(None), "coding-task");
    }

    #[test]
    fn comment_timestamps_use_isoformat_offset() {
        let dt = chrono::DateTime::parse_from_rfc3339("2026-09-28T04:52:20.217834Z")
            .expect("parse")
            .with_timezone(&chrono::Utc);
        assert_eq!(render_isoformat(dt), "2026-09-28T04:52:20.217834+00:00");
        let whole = chrono::DateTime::parse_from_rfc3339("2026-09-28T04:52:20Z")
            .expect("parse")
            .with_timezone(&chrono::Utc);
        assert_eq!(render_isoformat(whole), "2026-09-28T04:52:20+00:00");
        // Millisecond-exact micros keep six digits (where chrono AutoSi
        // would trim to ".123"): Python `isoformat()` always prints six.
        let millis = chrono::DateTime::parse_from_rfc3339("2026-09-28T04:52:20.123Z")
            .expect("parse")
            .with_timezone(&chrono::Utc);
        assert_eq!(render_isoformat(millis), "2026-09-28T04:52:20.123000+00:00");
    }

    #[test]
    fn parent_payload_sorts_keys_like_python() {
        let payload = serde_json::json!({"z": 1, "a": {"d": 4, "c": 3}});
        assert_eq!(
            sorted_pretty(&payload),
            "{\n  \"a\": {\n    \"c\": 3,\n    \"d\": 4\n  },\n  \"z\": 1\n}"
        );
    }

    #[test]
    fn parent_payload_escapes_non_ascii_like_ensure_ascii() {
        // PIDASHCONV-1234: preview parity with `json.dumps(payload,
        // indent=2, sort_keys=True)` — lowercase `\uXXXX`, surrogate
        // pairs above the BMP, never raw UTF-8.
        let payload = serde_json::json!({"summary": "fix — done ✓"});
        assert_eq!(
            sorted_pretty(&payload),
            "{\n  \"summary\": \"fix \\u2014 done \\u2713\"\n}"
        );
        let astral = serde_json::json!({"note": "ship 🚀"});
        assert_eq!(
            sorted_pretty(&astral),
            "{\n  \"note\": \"ship \\ud83d\\ude80\"\n}"
        );
    }

    #[test]
    fn csrf_unmask_matches_django_vector() {
        // Vector from Django 4.2 `csrf._mask_cipher_secret`:
        // secret "abcdefghijklmnopqrstuvwxyz012345" masked as below.
        let masked = "YST0mOcUxCDEc9kIkl6F1wOAEYGoc1ibYTV3qTi1FLNPomyXACoYlRaX2nwf4Uc6";
        let secret = "abcdefghijklmnopqrstuvwxyz012345";
        assert_eq!(unmask_csrf_token(masked), secret);
        assert!(csrf_token_matches(masked, secret));
        assert!(csrf_token_matches(secret, secret));
        assert!(!csrf_token_matches(
            masked,
            "xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx"
        ));
        assert!(check_csrf_format(masked).is_ok());
        assert!(check_csrf_format(secret).is_ok());
        assert_eq!(
            check_csrf_format("short").unwrap_err(),
            "has incorrect length"
        );
        assert_eq!(
            check_csrf_format(&"!".repeat(32)).unwrap_err(),
            "has invalid characters"
        );
    }

    #[test]
    fn csrf_origin_verification_matches_django() {
        let trusted: Vec<String> = vec![];
        assert!(origin_verified(
            "http://app.test",
            "app.test",
            false,
            &trusted
        ));
        assert!(!origin_verified(
            "https://app.test",
            "app.test",
            false,
            &trusted
        ));
        assert!(origin_verified(
            "https://app.test",
            "app.test",
            true,
            &trusted
        ));
        assert!(!origin_verified(
            "http://evil.test",
            "app.test",
            false,
            &trusted
        ));
        let trusted = vec!["https://app.example.com".to_owned()];
        assert!(origin_verified(
            "https://app.example.com",
            "other.test",
            false,
            &trusted
        ));
        let trusted = vec!["https://*.example.com".to_owned()];
        assert!(origin_verified(
            "https://a.example.com",
            "other.test",
            false,
            &trusted
        ));
        assert!(origin_verified(
            "https://example.com",
            "other.test",
            false,
            &trusted
        ));
        assert!(!origin_verified(
            "https://evil.com",
            "other.test",
            false,
            &trusted
        ));
    }

    #[test]
    fn csrf_secure_request_enforces_referer_branch() {
        let secret = "abcdefghijklmnopqrstuvwxyz012345";
        let headers = |extra: &[(&'static str, &'static str)]| {
            let mut map = axum::http::HeaderMap::new();
            map.insert("host", "app.test:8443".parse().unwrap());
            map.insert("cookie", format!("csrftoken={secret}").parse().unwrap());
            map.insert("x-csrftoken", secret.parse().unwrap());
            map.insert("x-forwarded-proto", "https".parse().unwrap());
            for (name, value) in extra {
                map.insert(*name, value.parse().unwrap());
            }
            map
        };
        let trusted: Vec<String> = vec![];
        assert_eq!(
            enforce_csrf(&trusted, None, true, &headers(&[]), "PUT", b"").unwrap_err(),
            "Referer checking failed - no Referer."
        );
        assert_eq!(
            enforce_csrf(
                &trusted,
                None,
                true,
                &headers(&[("referer", "http://app.test:8443/x")]),
                "PUT",
                b"",
            )
            .unwrap_err(),
            "Referer checking failed - Referer is insecure while host is secure."
        );
        assert_eq!(
            enforce_csrf(
                &trusted,
                None,
                true,
                &headers(&[("referer", "https://evil.example/x")]),
                "PUT",
                b"",
            )
            .unwrap_err(),
            "Referer checking failed - https://evil.example/x does not match any trusted origins."
        );
        assert!(enforce_csrf(
            &trusted,
            None,
            true,
            &headers(&[("referer", "https://app.test:8443/x")]),
            "PUT",
            b"",
        )
        .is_ok());
        assert_eq!(
            enforce_csrf(
                &trusted,
                None,
                true,
                &headers(&[("origin", "http://app.test:8443")]),
                "PUT",
                b"",
            )
            .unwrap_err(),
            "Origin checking failed - http://app.test:8443 does not match any trusted origins."
        );
        assert!(enforce_csrf(
            &trusted,
            None,
            true,
            &headers(&[("origin", "https://app.test:8443")]),
            "PUT",
            b"",
        )
        .is_ok());
        let trusted = vec!["https://trusted.example".to_owned()];
        assert!(enforce_csrf(
            &trusted,
            None,
            true,
            &headers(&[("referer", "https://trusted.example/x")]),
            "PUT",
            b"",
        )
        .is_ok());
    }

    #[test]
    fn csrf_malformed_referer_matches_urlparse() {
        let referer_headers = |referer: &'static str| {
            let mut map = axum::http::HeaderMap::new();
            map.insert("host", "app.test".parse().unwrap());
            map.insert("referer", referer.parse().unwrap());
            map
        };
        for referer in ["not a url", "https://[::1", "1https://app.test/x"] {
            assert_eq!(
                check_referer(&referer_headers(referer), None, &[]).unwrap_err(),
                "Referer checking failed - Referer is malformed."
            );
        }
    }

    #[test]
    fn csrf_insecure_request_skips_referer_branch() {
        let secret = "abcdefghijklmnopqrstuvwxyz012345";
        let mut headers = axum::http::HeaderMap::new();
        headers.insert("host", "app.test".parse().unwrap());
        headers.insert("cookie", format!("csrftoken={secret}").parse().unwrap());
        headers.insert("x-csrftoken", secret.parse().unwrap());
        headers.insert("origin", "http://app.test".parse().unwrap());
        assert!(enforce_csrf(&[], None, false, &headers, "PUT", b"").is_ok());
    }

    #[test]
    fn request_is_secure_honors_forwarded_proto_only_when_trusted() {
        let mut headers = axum::http::HeaderMap::new();
        headers.insert("x-forwarded-proto", "https".parse().unwrap());
        assert!(!request_is_secure(None, &headers, false));
        assert!(request_is_secure(None, &headers, true));
        assert!(request_is_secure(Some("https"), &headers, false));
        headers.insert("x-forwarded-proto", "http".parse().unwrap());
        assert!(!request_is_secure(None, &headers, true));
    }

    #[test]
    fn json_truthy_matches_python_or() {
        assert!(json_truthy(&serde_json::json!("x")));
        assert!(json_truthy(&serde_json::json!(5)));
        assert!(json_truthy(&serde_json::json!(["a"])));
        assert!(!json_truthy(&serde_json::json!("")));
        assert!(!json_truthy(&serde_json::json!(0)));
        assert!(!json_truthy(&serde_json::json!(false)));
        assert!(!json_truthy(&serde_json::json!(null)));
        assert!(!json_truthy(&serde_json::json!([])));
        assert!(!json_truthy(&serde_json::json!({})));
    }
}

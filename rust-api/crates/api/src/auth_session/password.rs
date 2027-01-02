#![forbid(unsafe_code)]

//! D-16 password-management + CSRF handlers (stage 5, PIDASHCONV-434).
//!
//! Ports the password/CSRF closure onto the D-16 kernels:
//!
//! * `GET /auth/get-csrf-token/` (`CSRFTokenEndpoint`,
//!   `authentication/views/common.py:28-35`): `AllowAny`, 200
//!   `{"csrf_token"}` with F-05 CSRF semantics (`opendash_auth::csrf`).
//! * `POST /auth/change-password/` (`ChangePasswordEndpoint`,
//!   `common.py:47-96`) and `POST /auth/set-password/`
//!   (`SetUserPasswordEndpoint`, `common.py:99-138`): session-authenticated
//!   DRF views (production default `IsAuthenticated`,
//!   `settings/common.py:116`) with DRF `SessionAuthentication` CSRF and
//!   default-Anon throttling.
//! * `POST /auth/forgot-password/` + `POST /auth/spaces/forgot-password/`
//!   (`ForgotPasswordEndpoint`, `views/app/password_management.py:45-96`,
//!   space twin `views/space/password_management.py:45-108`): `AllowAny`
//!   with `AuthenticationThrottle`, publishing `forgot_password.delay` on
//!   the user-exists branch.
//! * `POST /auth/reset-password/<uidb64>/<token>/` +
//!   `POST /auth/spaces/reset-password/<uidb64>/<token>/`
//!   (`ResetPasswordEndpoint`, `app/password_management.py:99-176`, space
//!   twin `space/...:111-160`): plain Django views answering 302s, with
//!   `CsrfViewMiddleware` semantics and the custom `csrf_failure` page.
//!
//! Only these seven paths with their owned methods are registered, so the
//! edge serves exactly this closure from Rust while every sibling path
//! (sign-in/up, magic, OAuth, CLI) keeps proxying to Django — route
//! registration is the cutover granularity, no flag needed.
//!
//! Layering: branch decisions, the Django 4.2 reset-token recipe, redirect
//! builders and the `UserSerializer` renderer live in
//! `opendash_services::auth_session::password`; error bodies/redirect
//! composition in `opendash_services::auth_session::{shapes, guards,
//! tasks}`; session-CSRF-password primitives in `opendash_auth`. This module
//! owns the HTTP shell (routes, session auth, CSRF/throttle gates), the
//! SQL text, and the AMQP publish.
//!
//! Ported bugs (also listed in the PR; translated, not fixed):
//! - reset-app EXPIRED branch is dead (bad-UTF-8 uids answer 5125, never
//!   5130); reset-space raises 500 for unknown ids and non-UUID uids.
//! - reset-app failure targets have no trailing slash, space targets keep
//!   a double slash; app success is `sign-in?success=True` (capital T),
//!   space success is the bare space base.
//! - set-password answers `INVALID_PASSWORD` (5020) for weak passwords
//!   where change-password answers `PASSWORD_TOO_WEAK` (5021).
//! - `invalidate_cache("/api/users/me/")` on set-password deletes a cache
//!   key no reader ever sets (`cache_response` never wraps a users/me
//!   view), so the observable port performs no cache I/O.
//! - `PasswordResetTokenGenerator` tokens are single-use (`set_password`
//!   invalidates outstanding tokens).
//! - multipart text fields parse on every view (DRF `MultiPartParser` on
//!   the DRF views, `request.POST` on the reset views); file parts are
//!   ignored (no file field exists on these forms) and malformed bodies
//!   answer 400 (DRF `ParseError` parity).

use std::time::{SystemTime, UNIX_EPOCH};

use axum::extract::{Path, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::Router;
use serde_json::Value;

use opendash_services::auth_session::{password as pw, tasks as t, MAX_URL_REDIRECT_LENGTH};
use opendash_services::domain::identity;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QueryOrder, QuerySelect};

use crate::auth_session::render::disallowed_redirect;
use crate::auth_session::throttle_ident;
use crate::state::AppState;
use opendash_compat::response::{empty_response_no_content_type, json_response};

/// Register the seven password/CSRF routes. Nothing else: sibling paths
/// stay unmatched and proxy to Django.
///
/// Non-owned methods proxy too. DRF authenticates before it checks the
/// method, and the plain views answer Django's own 405-after-CSRF —
///
/// answering 405 in Rust would break both, so every non-owned method
/// falls through to Django with no per-method logic.
pub fn password_routes() -> Router<AppState> {
    Router::new()
        .route("/auth/get-csrf-token/", owned_get(get(get_csrf_token)))
        .route("/auth/change-password/", owned_post(post(change_password)))
        .route("/auth/set-password/", owned_post(post(set_password)))
        .route(
            "/auth/forgot-password/",
            owned_post(post(forgot_password_app)),
        )
        .route(
            "/auth/spaces/forgot-password/",
            owned_post(post(forgot_password_space)),
        )
        .route(
            "/auth/reset-password/{uidb64}/{token}/",
            owned_post(post(reset_password_app)),
        )
        .route(
            "/auth/spaces/reset-password/{uidb64}/{token}/",
            owned_post(post(reset_password_space)),
        )
}

/// An owned GET path: reads serve from Rust, everything else falls
/// through to Django (its 405/401s live there). `HEAD` proxies
/// explicitly: axum would auto-serve it from `get`, but Django defines
/// no `head` and 405s after auth.
fn owned_get(
    get_handler: axum::routing::MethodRouter<AppState>,
) -> axum::routing::MethodRouter<AppState> {
    get_handler
        .post(crate::edge::proxy)
        .put(crate::edge::proxy)
        .patch(crate::edge::proxy)
        .delete(crate::edge::proxy)
        .head(crate::edge::proxy)
        .options(crate::edge::proxy)
}

/// An owned POST path: writes serve from Rust, everything else falls
/// through to Django. OPTIONS proxies too: DRF answers metadata (401
/// anon / 200 authed) where axum would 405.
fn owned_post(
    post_handler: axum::routing::MethodRouter<AppState>,
) -> axum::routing::MethodRouter<AppState> {
    post_handler
        .get(crate::edge::proxy)
        .put(crate::edge::proxy)
        .patch(crate::edge::proxy)
        .delete(crate::edge::proxy)
        .options(crate::edge::proxy)
}

// ---------------------------------------------------------------------------
// Responses (exact bytes)
// ---------------------------------------------------------------------------

fn json_400(pairs: &[(String, Value)]) -> Response {
    json_response(
        StatusCode::BAD_REQUEST,
        opendash_services::auth_session::error_dict_json(pairs),
    )
}

/// `HttpResponseRedirect(url)`: Django percent-encodes the URL first
/// (`iri_to_uri`, `django/http/response.py:620`). Past
/// `MAX_URL_REDIRECT_LENGTH` characters the final `Location` answers
/// 400 (`DisallowedRedirect`).
fn redirect_302(location: String) -> Response {
    let too_long = location.chars().count() > MAX_URL_REDIRECT_LENGTH;
    let encoded = opendash_compat::http::iri_to_uri(&location);
    let Some(location) = crate::response_headers::header_value(&encoded) else {
        return server_error();
    };
    if too_long {
        return disallowed_redirect();
    }
    Response::builder()
        .status(StatusCode::FOUND)
        .header(header::LOCATION, location)
        .body(axum::body::Body::empty())
        .expect("redirect response")
}

/// DRF `NotAuthenticated` default, passed through untouched by
/// `auth_exception_handler` (`adapter/exception.py:22-24`).
fn unauthorized() -> Response {
    json_response(
        StatusCode::UNAUTHORIZED,
        serde_json::to_string(&opendash_services::auth_session::unauthenticated_body())
            .expect("401 body serializes"),
    )
}

/// DRF `SessionAuthentication` CSRF denial: `PermissionDenied`
/// (`authentication.py:148`), passed through untouched (403).
fn csrf_denied(reason: &str) -> Response {
    json_response(
        StatusCode::FORBIDDEN,
        serde_json::to_string(&serde_json::json!({
            "detail": format!("CSRF Failed: {reason}")
        }))
        .expect("403 body serializes"),
    )
}

/// Live 429: `auth_exception_handler` rewrites DRF's default throttled
/// response to the 5900 error dict (`adapter/exception.py:26-31`); the
/// `Retry-After` header from `exception_handler` survives the rewrite
/// (`views.py:90-91`, `'%d' % wait`, ceiled — see
/// `guards::retry_after_secs`).
fn throttled(wait: Option<f64>) -> Response {
    let mut response = json_response(
        StatusCode::TOO_MANY_REQUESTS,
        opendash_services::auth_session::throttle_denied_json(),
    );
    if let Some(secs) = opendash_services::auth_session::retry_after_secs(wait) {
        if let Ok(value) = header::HeaderValue::from_str(&secs.to_string()) {
            response.headers_mut().insert(header::RETRY_AFTER, value);
        }
    }
    response
}

/// Empty 500. Django's production 500 page is deployment-specific HTML;
/// only the status is contractual here (the 500 vectors assert status).
fn server_error() -> Response {
    empty_response_no_content_type(StatusCode::INTERNAL_SERVER_ERROR)
}

/// Custom `csrf_failure` page (`common.py:38-44`): `render()` with the
/// default status, i.e. 200, carrying `{reason, root_url}` of which the
/// template only reads `root_url`.
fn csrf_failure_page(root_url: &str) -> Response {
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
        .body(axum::body::Body::from(
            crate::auth_session::render_csrf_failure(root_url),
        ))
        .expect("csrf failure response")
}

/// DRF `UnsupportedMediaType` (`{"detail": "Unsupported media type
/// \"<ct>\" in request."}`, 415).
fn unsupported_media_type(content_type: &str) -> Response {
    json_response(
        StatusCode::UNSUPPORTED_MEDIA_TYPE,
        serde_json::to_string(&serde_json::json!({
            "detail": format!("Unsupported media type \"{content_type}\" in request.")
        }))
        .expect("415 body serializes"),
    )
}

// ---------------------------------------------------------------------------
// Request parsing (`request.data` / `request.POST`)
// ---------------------------------------------------------------------------

/// A parsed request body: DRF `request.data` merges JSON and form;
/// plain views read `request.POST` (form only — a JSON body is ignored
/// there and reads as missing).
#[derive(Debug, Clone, Default)]
struct BodyData {
    json: Option<Value>,
    form: Vec<(String, String)>,
}

fn content_type_of(headers: &HeaderMap) -> Option<String> {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned)
}

/// `request.POST` as last-wins pairs: `+`-as-space, `%XX` decoded,
/// invalid escapes left literal (Django `QueryDict` parity — form
/// parsing never raises). Shared decoder with the sibling auth modules
/// (`email.rs`, `magic.rs`); never hand-roll this again (PIDASHCONV-1076:
/// byte-index slicing of `&str` panicked on `%` before multibyte chars).
fn parse_form(body: &[u8]) -> Vec<(String, String)> {
    serde_urlencoded::from_bytes::<Vec<(String, String)>>(body).unwrap_or_default()
}

/// Why a body could not be parsed (both answer before the view runs).
#[derive(Debug, Clone, PartialEq)]
enum BodyError {
    /// DRF `JSONParser` `ParseError` (400 `{"detail": ...}`).
    InvalidJson(String),
    /// No parser handles the media type (415).
    UnsupportedMediaType(String),
}

impl IntoResponse for BodyError {
    fn into_response(self) -> Response {
        match self {
            // `ParseError.detail` is parser-specific text; the status and
            // shape are contractual, the message echoes this parser.
            BodyError::InvalidJson(message) => json_response(
                StatusCode::BAD_REQUEST,
                serde_json::to_string(&serde_json::json!({
                    "detail": format!("JSON parse error - {message}")
                }))
                .expect("400 body serializes"),
            ),
            BodyError::UnsupportedMediaType(content_type) => unsupported_media_type(&content_type),
        }
    }
}

/// The request MIME type: the content-type before `;`, lowercased
/// (`select_parser` matches on the media type the same way).
fn request_mime(headers: &HeaderMap) -> String {
    content_type_of(headers)
        .unwrap_or_default()
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_lowercase()
}

/// Multipart boundary from the content-type
/// (`multipart/form-data; boundary=...`, optionally quoted).
fn multipart_boundary(headers: &HeaderMap) -> Option<String> {
    let content_type = content_type_of(headers).unwrap_or_default();
    let mut parts = content_type.split(';');
    parts.next()?;
    for param in parts {
        let param = param.trim();
        if let Some(boundary) = param
            .strip_prefix("boundary=")
            .or_else(|| param.strip_prefix("Boundary="))
            .or_else(|| param.strip_prefix("BOUNDARY="))
        {
            let boundary = boundary.trim();
            let boundary = boundary
                .strip_prefix('"')
                .and_then(|s| s.strip_suffix('"'))
                .unwrap_or(boundary);
            if !boundary.is_empty() && boundary.len() <= 70 {
                return Some(boundary.to_owned());
            }
            return None;
        }
    }
    None
}

/// Parse `multipart/form-data` text fields (DRF `MultiPartParser`, minus
/// files: no file field exists on these forms, so file parts are
/// ignored). Repeated names keep every value; `form_field` reads the
/// last, like `QueryDict.get`. Malformed bodies error (DRF `ParseError`
/// parity — a 400, never a 500).
fn parse_multipart(body: &[u8], boundary: &str) -> Result<Vec<(String, String)>, String> {
    let body = String::from_utf8_lossy(body);
    let delimiter = format!("--{boundary}");
    // The body must open with the delimiter (after an ignorable
    // preamble DRF never sends but tolerates).
    let mut fields = Vec::new();
    let mut chunks = body.split(&delimiter);
    chunks.next();
    let mut closed = false;
    for chunk in chunks {
        // The closing delimiter carries a `--` suffix (plus transport
        // padding); anything after it is the epilogue.
        if let Some(rest) = chunk.strip_prefix("--") {
            if rest.trim_start_matches(['\r', '\n', ' ', '\t']).is_empty()
                || rest.starts_with("\r\n")
                || rest.starts_with('\n')
            {
                closed = true;
                break;
            }
            return Err("malformed multipart body".to_owned());
        }
        let chunk = chunk
            .strip_prefix("\r\n")
            .or_else(|| chunk.strip_prefix('\n'))
            .ok_or_else(|| "malformed multipart body".to_owned())?;
        let (raw_headers, value) = chunk
            .split_once("\r\n\r\n")
            .or_else(|| chunk.split_once("\n\n"))
            .ok_or_else(|| "malformed multipart body".to_owned())?;
        let mut name: Option<String> = None;
        let mut is_file = false;
        for header_line in raw_headers.split("\r\n").flat_map(|l| l.split('\n')) {
            let header_line = header_line.trim();
            if header_line
                .to_lowercase()
                .starts_with("content-disposition:")
            {
                for param in header_line.split(';') {
                    let param = param.trim();
                    if let Some(value) = param.strip_prefix("name=") {
                        name = Some(value.trim().trim_matches('"').to_owned());
                    } else if param.to_lowercase().starts_with("filename=") {
                        is_file = true;
                    }
                }
            }
        }
        let Some(name) = name else {
            return Err("malformed multipart body".to_owned());
        };
        if is_file {
            continue;
        }
        // Each part's value ends at the CRLF before the next delimiter.
        let value = value
            .strip_suffix("\r\n")
            .or_else(|| value.strip_suffix('\n'))
            .unwrap_or(value);
        // Multipart values are charset-decoded, never url-decoded.
        fields.push((name, value.to_owned()));
    }
    if !closed {
        return Err("malformed multipart body".to_owned());
    }
    Ok(fields)
}

/// Parse the body per DRF content negotiation (`JSONParser`,
/// `FormParser`, `MultiPartParser` — this project sets no
/// `DEFAULT_PARSER_CLASSES` override). An empty body never reaches a
/// parser (`_parse` returns `{}` without parsing); a non-empty body
/// under a missing or unknown media type matches no parser (415).
fn read_body(headers: &HeaderMap, body: &[u8]) -> Result<BodyData, BodyError> {
    if body.is_empty() {
        return Ok(BodyData::default());
    }
    let content_type = content_type_of(headers).unwrap_or_default();
    let mime = request_mime(headers);
    match mime.as_str() {
        // DRF `JSONParser`.
        "application/json" => match serde_json::from_slice::<Value>(body) {
            Ok(json) => Ok(BodyData {
                json: Some(json),
                form: Vec::new(),
            }),
            Err(error) => Err(BodyError::InvalidJson(error.to_string())),
        },
        "application/x-www-form-urlencoded" => Ok(BodyData {
            json: None,
            form: parse_form(body),
        }),
        "multipart/form-data" => {
            let Some(boundary) = multipart_boundary(headers) else {
                return Err(BodyError::InvalidJson(
                    "missing multipart boundary".to_owned(),
                ));
            };
            match parse_multipart(body, &boundary) {
                Ok(form) => Ok(BodyData { json: None, form }),
                Err(message) => Err(BodyError::InvalidJson(message)),
            }
        }
        _ => Err(BodyError::UnsupportedMediaType(content_type)),
    }
}

/// One form/JSON field: absent (missing, null, `""`, `false`), text, or a
/// present non-string. Truthy non-strings split two ways because the
/// downstream Python differs per view: JSON `true` / non-zero numbers
/// crash `validate_email` (`"@" not in True` → `TypeError`, i.e. 500)
/// and `zxcvbn` (`TypeError`), while truthy lists/dicts survive the
/// `in` membership test (`INVALID_EMAIL`, no crash) but still crash
/// `zxcvbn` (`AttributeError`) and coerce harmlessly through
/// `force_bytes` in `check_password` (present-but-wrong).
#[derive(Debug, Clone, PartialEq)]
enum Field {
    Absent,
    Text(String),
    /// JSON `true` or a non-zero number.
    Scalar,
    /// A truthy JSON array or object.
    Opaque,
}

fn json_field(json: &Option<Value>, key: &str) -> Option<Field> {
    let value = json.as_ref()?.get(key)?;
    // Python truthiness of `request.data.get(key, False)`: every falsy
    // JSON value reads as missing.
    Some(match value {
        Value::Null => Field::Absent,
        Value::Bool(value) => {
            if *value {
                Field::Scalar
            } else {
                Field::Absent
            }
        }
        Value::Number(value) => {
            if value.as_f64() == Some(0.0) {
                Field::Absent
            } else {
                Field::Scalar
            }
        }
        Value::String(s) if s.is_empty() => Field::Absent,
        Value::String(s) => Field::Text(s.clone()),
        Value::Array(items) if items.is_empty() => Field::Absent,
        Value::Object(map) if map.is_empty() => Field::Absent,
        _ => Field::Opaque,
    })
}

/// Whether `request.data.get` itself would raise (`AttributeError` on a
/// non-object JSON body, i.e. 500 before any branch runs).
fn data_get_raises(data: &BodyData) -> bool {
    !matches!(&data.json, None | Some(Value::Object(_)))
}

fn form_field(form: &[(String, String)], key: &str) -> Option<Field> {
    // `QueryDict.get` returns the LAST value for repeated keys.
    let value = form.iter().rev().find(|(k, _)| k == key).map(|(_, v)| v)?;
    if value.is_empty() {
        return Some(Field::Absent);
    }
    Some(Field::Text(value.clone()))
}

/// DRF `request.data.get(key)`: JSON wins when the body parsed as JSON,
/// else the form field (last value wins, like `QueryDict`).
fn data_field(data: &BodyData, key: &str) -> Field {
    if data.json.is_some() {
        json_field(&data.json, key).unwrap_or(Field::Absent)
    } else {
        form_field(&data.form, key).unwrap_or(Field::Absent)
    }
}

/// Plain-view `request.POST.get(key, False)`: form only, never JSON.
fn post_field(data: &BodyData, key: &str) -> Field {
    form_field(&data.form, key).unwrap_or(Field::Absent)
}

// ---------------------------------------------------------------------------
// Shared request plumbing
// ---------------------------------------------------------------------------

fn pool_of(state: &AppState) -> Option<sqlx::PgPool> {
    state.pools().map(|pools| pools.primary().clone())
}

/// Peer address from the serve-installed `ConnectInfo` extension, when
/// present (`Option<ConnectInfo>` is not an extractor — only types
/// implementing `OptionalFromRequestParts` wrap in `Option`).
struct PeerAddr(Option<std::net::SocketAddr>);

impl<S> axum::extract::FromRequestParts<S> for PeerAddr
where
    S: Send + Sync,
{
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        _state: &S,
    ) -> Result<Self, Self::Rejection> {
        Ok(PeerAddr(
            parts
                .extensions
                .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
                .map(|info| info.0),
        ))
    }
}

/// `request.user`: the hash-verified session actor, or the 401
/// (`resolve_actor` mirrors `get_user` + DRF `SessionAuthentication`;
/// anonymous stays anonymous and the `IsAuthenticated` default answers).
/// Why session authentication failed: anonymous (401) or broken (500).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActorFail {
    Anonymous,
    Broken,
}

async fn authed_actor(
    state: &AppState,
    pool: &sqlx::PgPool,
    extension: Option<axum::Extension<crate::middleware::SessionHandle>>,
) -> Result<crate::license::Actor, ActorFail> {
    match crate::license::resolve_actor(pool, state.settings().secret_key.as_bytes(), extension)
        .await
    {
        Ok(Some(actor)) => Ok(actor),
        Ok(None) => Err(ActorFail::Anonymous),
        Err(_) => Err(ActorFail::Broken),
    }
}

fn actor_fail(fail: ActorFail) -> Response {
    match fail {
        ActorFail::Anonymous => unauthorized(),
        ActorFail::Broken => server_error(),
    }
}

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn now_float() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

/// `get_client_ip` (`utils/ip_address.py`): first `X-Forwarded-For`
/// token (no stripping), else the peer address.
fn client_ip(headers: &HeaderMap, peer: Option<std::net::SocketAddr>) -> Option<String> {
    let xff = headers.get("x-forwarded-for").and_then(|v| v.to_str().ok());
    let remote = peer.map(|p| p.ip().to_string());
    crate::license::handlers_auth_forms::client_ip(xff, remote.as_deref())
}

/// DRF throttle gate for the `AnonRateThrottle`-family guards
/// (`AuthenticationThrottle` on forgot-password, default `Anon` on
/// CSRF/change/set). Authenticated callers are never throttled
/// (`get_cache_key` returns `None`); anonymous callers share the
/// redis-backed history with Django, so the suite's counter flush
/// resets both. No redis handle (or an unreadable/unwritable cache)
/// degrades to allow, per the `AppState` convention.
async fn throttle_gate(
    state: &AppState,
    scope: &str,
    rate: &str,
    authenticated: bool,
    ident: &str,
) -> Result<(), Option<f64>> {
    if authenticated {
        return Ok(());
    }
    let (num_requests, duration) =
        opendash_services::auth_session::parse_rate(Some(rate)).ok_or(None)?;
    let key = opendash_services::auth_session::throttle_cache_key(scope, ident);
    let redis = match state.redis() {
        Some(redis) => redis,
        None => return Ok(()),
    };
    let history: Vec<f64> = match redis.get_string(&key).await {
        Ok(Some(raw)) => serde_json::from_str(&raw).unwrap_or_default(),
        _ => Vec::new(),
    };
    let now = now_float();
    let decision =
        opendash_services::auth_session::allow_request(&history, num_requests, duration, now);
    if !decision.allowed {
        return Err(opendash_services::auth_session::throttle_wait(
            &decision.history,
            num_requests,
            duration,
            now,
        ));
    }
    let raw = serde_json::to_string(&decision.history).unwrap_or_else(|_| "[]".to_owned());
    if redis.set_ex(&key, &raw, duration).await.is_err() {
        return Ok(());
    }
    Ok(())
}

/// CSRF secret from the `csrftoken` cookie (`_get_secret` with
/// `CSRF_USE_SESSIONS` off): missing is `None`, a 64-char masked value
/// is unmasked, anything else passes through for the format gate.
fn csrf_cookie_secret(
    headers: &HeaderMap,
) -> Option<Result<String, opendash_auth::csrf::CsrfError>> {
    let header = headers.get(header::COOKIE).and_then(|v| v.to_str().ok())?;
    let raw = opendash_auth::session::cookie_value(header, "csrftoken")?;
    if raw.len() == opendash_auth::csrf::CSRF_TOKEN_LENGTH {
        Some(opendash_auth::csrf::unmask_token(&raw))
    } else {
        Some(Ok(raw))
    }
}

/// Request token: the POST field first (POST only), then the
/// `X-CSRFToken` header (`_check_token`, Django 4.2: `request.POST.get`
/// or the header, with only a fully-absent token reporting "missing" —
/// a present-but-empty header value falls into the format gate and
/// reports "incorrect length").
fn csrf_request_token(
    data: &BodyData,
    headers: &HeaderMap,
    is_post: bool,
) -> (Option<String>, &'static str) {
    if is_post {
        if let Field::Text(value) = post_field(data, "csrfmiddlewaretoken") {
            if !value.is_empty() {
                return (Some(value), "POST");
            }
        }
    }
    // Duplicate header lines join with `", "` (WSGI `META` semantics),
    // so a valid token plus an empty twin still fails the format gate
    // instead of passing on the first line.
    let values: Vec<&str> = headers
        .get_all("x-csrftoken")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .collect();
    if values.is_empty() {
        (None, "header")
    } else {
        (Some(values.join(", ")), "header")
    }
}

fn header_source_name(source: &str) -> String {
    if source == "POST" {
        "POST".to_owned()
    } else {
        // `HttpHeaders.parse_header_name("HTTP_X_CSRFTOKEN")`.
        "the 'X-Csrftoken' HTTP header".to_owned()
    }
}

/// `CsrfViewMiddleware.process_view` + `_check_token` (Django 4.2):
/// `Ok(())` or the rejection reason. The Origin (or, on HTTPS without
/// one, Referer) check runs first (NEWPIDASH-12); the reason never
/// reaches the response body on the plain Views (the failure page only
/// reads `root_url`), but the DRF denial echoes it.
///
/// The check runs in two phases because DRF's `SessionAuthentication`
/// reads `request.POST` — and the DRF `request.POST` property parses
/// the body (`request.py:436 _load_data_and_files` → `_parse`), so a
/// body-parse failure (400/415) surfaces between the cookie check and
/// the token comparison: cookie-check → parse → token-check. Anonymous
/// callers skip both phases (no `enforce_csrf` without a user).
fn check_csrf_cookie(
    settings: &opendash_db::config::Settings,
    headers: &HeaderMap,
) -> Result<String, String> {
    super::csrf_origin_gate(settings, headers)?;
    let secret = match csrf_cookie_secret(headers) {
        None => return Err("CSRF cookie not set.".to_owned()),
        Some(Err(error)) => return Err(format!("CSRF cookie {}.", error.reason())),
        Some(Ok(secret)) => secret,
    };
    if let Err(error) = opendash_auth::csrf::check_token_format(&secret) {
        return Err(format!("CSRF cookie {}.", error.reason()));
    }
    Ok(secret)
}

/// Token comparison over the already-parsed body (runs after
/// [`read_body`], mirroring `request.POST`-after-`_parse`).
fn check_csrf_request_token(
    data: &BodyData,
    headers: &HeaderMap,
    is_post: bool,
) -> Result<(), String> {
    let secret = match csrf_cookie_secret(headers) {
        None => return Err("CSRF cookie not set.".to_owned()),
        Some(Err(error)) => return Err(format!("CSRF cookie {}.", error.reason())),
        Some(Ok(secret)) => secret,
    };
    if let Err(error) = opendash_auth::csrf::check_token_format(&secret) {
        return Err(format!("CSRF cookie {}.", error.reason()));
    }
    let (token, source) = csrf_request_token(data, headers, is_post);
    let Some(token) = token else {
        return Err("CSRF token missing.".to_owned());
    };
    // A present-but-empty header value is not "missing": it falls into
    // the format gate below (`_check_token` compares lengths first),
    // reporting "incorrect length" like Django.
    if let Err(error) = opendash_auth::csrf::check_token_format(&token) {
        return Err(format!(
            "CSRF token from {} {}.",
            header_source_name(source),
            error.reason()
        ));
    }
    if !opendash_auth::csrf::tokens_match(&token, &secret) {
        return Err(format!(
            "CSRF token from {} incorrect.",
            header_source_name(source)
        ));
    }
    Ok(())
}

/// `GET /auth/get-csrf-token/` (`CSRFTokenEndpoint`, `common.py:28-35`):
/// `AllowAny`, default-Anon throttle, 200 `{"csrf_token"}`. Reuses the
/// cookie secret when present (renewing the cookie, like `get_token`),
/// else mints a fresh one.
async fn get_csrf_token(
    State(state): State<AppState>,
    extension: Option<axum::Extension<crate::middleware::SessionHandle>>,
    headers: HeaderMap,
    peer: PeerAddr,
) -> Response {
    let Some(pool) = pool_of(&state) else {
        return server_error();
    };
    // DRF order: authentication (session user, if any), then throttles.
    // `AllowAny` passes regardless; the throttle only counts anonymous
    // callers (`AnonRateThrottle.get_cache_key` returns `None` for an
    // authenticated user, so the session must resolve first — passing
    // no session here would bill every authed call to the anon bucket).
    let actor = match crate::license::resolve_actor(
        &pool,
        state.settings().secret_key.as_bytes(),
        extension,
    )
    .await
    {
        Ok(actor) => actor,
        Err(_) => return server_error(),
    };
    let peer_addr = peer.0;
    if let Err(wait) = throttle_gate(
        &state,
        opendash_services::auth_session::DEFAULT_ANON_SCOPE,
        opendash_services::auth_session::DEFAULT_ANON_RATE,
        actor.is_some(),
        &throttle_ident(&headers, peer_addr.map(|p| p.ip().to_string())),
    )
    .await
    {
        return throttled(wait);
    }
    let secret = match csrf_cookie_secret(&headers) {
        // No cookie: mint a fresh secret (`get_token`).
        None => opendash_auth::csrf::new_secret(),
        // A masked (64-char) cookie value unmasks first (`_get_secret`);
        // anything else reuses verbatim and the mask step fails closed.
        Some(Ok(secret)) => secret,
        // Django `process_request` catches `InvalidTokenFormat` from
        // `_get_secret` and mints a fresh cookie (`_add_new_csrf_cookie`)
        // — a malformed cookie answers 200, never 500.
        Some(Err(_)) => opendash_auth::csrf::new_secret(),
    };
    let (secret, masked) = match opendash_auth::csrf::mask_secret(&secret) {
        Ok(masked) => (secret, masked),
        // A present-but-malformed cookie that survived unmask (a
        // non-32-char passthrough value) fails the mask the same way;
        // fall back to a fresh secret like Django.
        Err(_) => {
            let fresh = opendash_auth::csrf::new_secret();
            match opendash_auth::csrf::mask_secret(&fresh) {
                Ok(masked) => (fresh, masked),
                Err(_) => return server_error(),
            }
        }
    };
    let now = now_unix();
    let secure = state.settings().session.cookie_secure;
    let cookie = pw::csrf_set_cookie_value(
        &secret,
        &opendash_auth::session::http_date(now + pw::CSRF_COOKIE_AGE_SECS),
        secure,
        state.settings().session.cookie_domain.as_deref(),
    );
    let mut response = json_response(
        StatusCode::OK,
        serde_json::to_string(&opendash_auth::csrf::csrf_token_body(&masked))
            .expect("csrf body serializes"),
    );
    if let Ok(value) = header::HeaderValue::from_str(&cookie) {
        response.headers_mut().append(header::SET_COOKIE, value);
    }
    response
}

use opendash_compat::http::session_auth_hash;

/// `user_login(user, request, is_app=True)` (`utils/login.py:14-28`) over
/// the request session: Django `login()` re-keys the session, writes
/// `_auth_user_id`/`_auth_user_backend`/`_auth_user_hash` plus the
/// `device_info` dict, and rotates the CSRF secret. The middleware
/// persists the mutated session and re-sets the session cookie; the
/// fresh `csrftoken` cookie is appended here. Returns the new CSRF
/// secret for the `Set-Cookie` value, or `None` when the old-row delete
/// fails (the caller answers 500).
#[allow(clippy::too_many_arguments)]
async fn relogin(
    pool: &sqlx::PgPool,
    handle: &crate::middleware::SessionHandle,
    user_id: &str,
    password_field: &str,
    secret_key: &[u8],
    user_agent: &str,
    ip: Option<&str>,
    domain: &str,
) -> Option<String> {
    let hash = session_auth_hash(password_field, secret_key);
    // `login()` re-keys: drop the key so the save issues a fresh one,
    // and delete the abandoned row. After a password change the stored
    // hash always mismatches, so Django takes the `flush()` path — clear,
    // delete the row, save fresh. A missing key means no row exists, so
    // there is nothing to delete. The lock is statement-scoped — it never
    // crosses the `.await` below, per the session layer's contract.
    let old: Option<String> = {
        let mut session = handle.lock();
        session.set(
            "_auth_user_id".to_owned(),
            Value::String(user_id.to_owned()),
        );
        session.set(
            "_auth_user_backend".to_owned(),
            Value::String(crate::license::MODEL_BACKEND.to_owned()),
        );
        session.set("_auth_user_hash".to_owned(), Value::String(hash));
        session.set(
            "device_info".to_owned(),
            crate::license::handlers_auth_forms::device_info(user_agent, ip, domain),
        );
        session.key.take()
    };
    if let Some(old) = old {
        use opendash_db::entity::sessions;
        let db = opendash_db::pool::sea_orm_connection(pool);
        if sessions::Entity::delete_by_id(old).exec(&db).await.is_err() {
            return None;
        }
    }
    Some(opendash_auth::csrf::new_secret())
}

/// Append the rotated `csrftoken` cookie (`login()` calls
/// `rotate_token()`, so the browser's secret changes on every re-login).
fn push_csrf_cookie(
    response: &mut Response,
    secret: &str,
    secure: bool,
    now: i64,
    domain: Option<&str>,
) {
    let cookie = pw::csrf_set_cookie_value(
        secret,
        &opendash_auth::session::http_date(now + pw::CSRF_COOKIE_AGE_SECS),
        secure,
        domain,
    );
    if let Ok(value) = header::HeaderValue::from_str(&cookie) {
        response.headers_mut().append(header::SET_COOKIE, value);
    }
}

fn user_agent_of(headers: &HeaderMap) -> String {
    headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_owned()
}

// ---------------------------------------------------------------------------
// Change-password / set-password
// ---------------------------------------------------------------------------

/// The `users` row a password write needs: `(password, is_password_autoset)`.
async fn password_row(
    pool: &sqlx::PgPool,
    user_id: uuid::Uuid,
) -> Result<Option<(String, bool, bool)>, sea_orm::DbErr> {
    use opendash_db::entity::users;
    let db = opendash_db::pool::sea_orm_connection(pool);
    let user = users::Entity::find_by_id(user_id)
        .select_only()
        .columns([
            users::Column::Password,
            users::Column::IsPasswordAutoset,
            users::Column::TokenUpdatedAt,
        ])
        .into_tuple::<(String, bool, Option<chrono::DateTime<chrono::FixedOffset>>)>()
        .one(&db)
        .await?;
    Ok(user.map(|(password, autoset, token_at)| (password, autoset, token_at.is_some())))
}

/// Change/set/reset-password write: the encoded password plus the
/// `User.save()` column effects
/// (`domain::identity::write_password_with_save_effects`), with a
/// caller-generated rotation token. `stamp_last_login` selects the
/// change/set-password twin over reset-password.
async fn write_password(
    pool: &sqlx::PgPool,
    user_id: uuid::Uuid,
    encoded: &str,
    stamp_last_login: bool,
) -> Result<(), sqlx::Error> {
    let token = crate::auth_session::email::fresh_user_token();
    identity::write_password_with_save_effects(
        &opendash_db::pool::sea_orm_connection(pool),
        user_id,
        &identity::PasswordSave {
            encoded,
            fresh_token: &token,
            rotated_at: chrono::Utc::now(),
            stamp_last_login,
        },
    )
    .await
}

/// `POST /auth/change-password/` (`ChangePasswordEndpoint`,
/// `common.py:47-96`).
async fn change_password(
    State(state): State<AppState>,
    extension: Option<axum::Extension<crate::middleware::SessionHandle>>,
    headers: HeaderMap,
    peer: PeerAddr,
    body: axum::body::Bytes,
) -> Response {
    let Some(pool) = pool_of(&state) else {
        return server_error();
    };
    // DRF order with the CSRF interleave: `SessionAuthentication`
    // reads `request.POST`, which parses the body between the cookie
    // check and the token comparison — so cookie-check → parse →
    // token-check → throttle (skipped: authenticated callers).
    let actor = match authed_actor(&state, &pool, extension.clone()).await {
        Ok(actor) => actor,
        Err(fail) => return actor_fail(fail),
    };
    if let Err(reason) = check_csrf_cookie(state.settings(), &headers) {
        return csrf_denied(&reason);
    }
    let data = match read_body(&headers, &body) {
        Ok(data) => data,
        Err(error) => return error.into_response(),
    };
    if let Err(reason) = check_csrf_request_token(&data, &headers, true) {
        return csrf_denied(&reason);
    }
    let peer_addr = peer.0;
    if let Err(wait) = throttle_gate(
        &state,
        opendash_services::auth_session::DEFAULT_ANON_SCOPE,
        opendash_services::auth_session::DEFAULT_ANON_RATE,
        true,
        &throttle_ident(&headers, peer_addr.map(|p| p.ip().to_string())),
    )
    .await
    {
        return throttled(wait);
    }
    if data_get_raises(&data) {
        return server_error();
    }
    let old = data_field(&data, "old_password");
    let new = data_field(&data, "new_password");
    // Presence is Python truthiness (`bool(request.data.get(..., False))`):
    // `Scalar`/`Opaque` only exist for truthy values (falsy ones read as
    // `Absent` in `json_field`), so a non-string `new` counts as present
    // and only `zxcvbn(new)` raises on it (`TypeError`/`AttributeError`,
    // i.e. 500) — exactly where Python reaches it, after the 400 branches
    // (`common.py:52-80`). `check_password` coerces non-strings via
    // `force_bytes` without raising, so a present non-string old password
    // is simply wrong.
    let old_present = matches!(old, Field::Text(_) | Field::Scalar | Field::Opaque);
    let new_present = matches!(new, Field::Text(_) | Field::Scalar | Field::Opaque);
    let new_text = match &new {
        Field::Text(text) => Some(text.clone()),
        _ => None,
    };
    let row = match password_row(&pool, actor.id).await {
        Ok(Some(row)) => row,
        _ => return server_error(),
    };
    let (stored, is_autoset, _) = row;
    let old_matches = match &old {
        Field::Text(candidate) => {
            match opendash_auth::password::verify_password(candidate, &stored) {
                Ok(matches) => matches,
                Err(_) => return server_error(),
            }
        }
        _ => false,
    };
    // Django's `check_password` setter (`common.py:74`,
    // `base_user.py:111-123`): a correct old password on an outdated hash
    // re-encodes with the default hasher at once — after the
    // missing-field gates (`:52-71`) but before the zxcvbn gate
    // (`:82-89`), so a weak-new 400 still persists the upgrade.
    // `save(update_fields=["password"])` writes only that column (no
    // `updated_at` bump). Autoset accounts never reach `check_password`
    // (`:74` short-circuits), and on the success path the new-password
    // save below overwrites this either way.
    if !is_autoset && old_present && new_present && old_matches {
        if let Field::Text(candidate) = &old {
            if let Some(new_hash) = opendash_auth::password::rehash_if_outdated(candidate, &stored)
            {
                if identity::rehash_password(
                    &opendash_db::pool::sea_orm_connection(&pool),
                    actor.id,
                    &new_hash,
                )
                .await
                .is_err()
                {
                    return server_error();
                }
            }
        }
    }
    let new_weak = new_text
        .as_deref()
        .map(opendash_services::auth_session::password::password_is_weak)
        .unwrap_or(false);
    let outcome =
        pw::decide_change_password(is_autoset, old_present, new_present, old_matches, new_weak);
    if outcome != pw::ChangePasswordOutcome::Ok {
        return json_400(&pw::change_password_error_pairs(outcome));
    }
    // Python reaches `zxcvbn(new_password)` here, which raises on
    // non-strings — so a truthy non-string `new` that survived every 400
    // branch answers 500, never `MISSING_PASSWORD`.
    if matches!(new, Field::Scalar | Field::Opaque) {
        return server_error();
    }
    let new_password = new_text.expect("decided Ok");
    let salt = pw::generate_password_salt();
    let encoded = opendash_auth::password::hash_password(
        &new_password,
        &salt,
        opendash_auth::password::PBKDF2_DEFAULT_ITERATIONS,
    );
    // `set_password` + `is_password_autoset = False` + `save()`; the
    // `user_logged_in` signal bumps `last_login` (`update_last_login`).
    if write_password(&pool, actor.id, &encoded, true)
        .await
        .is_err()
    {
        return server_error();
    }
    // `user_login(user, request, is_app=True)`: re-login over the
    // request session plus a rotated CSRF secret.
    let now = now_unix();
    let secure = state.settings().session.cookie_secure;
    let mut response = json_response(StatusCode::OK, pw::CHANGE_PASSWORD_SUCCESS_BODY.to_owned());
    if let Some(axum::Extension(handle)) = extension {
        let domain = base_host_for(&state, true, false);
        let ip = client_ip(&headers, peer_addr);
        let Some(csrf_secret) = relogin(
            &pool,
            &handle,
            &actor.id.to_string(),
            &encoded,
            state.settings().secret_key.as_bytes(),
            &user_agent_of(&headers),
            ip.as_deref(),
            &domain,
        )
        .await
        else {
            return server_error();
        };
        push_csrf_cookie(
            &mut response,
            &csrf_secret,
            secure,
            now,
            state.settings().session.cookie_domain.as_deref(),
        );
    }
    response
}

/// `POST /auth/set-password/` (`SetUserPasswordEndpoint`,
/// `common.py:99-138`).
async fn set_password(
    State(state): State<AppState>,
    extension: Option<axum::Extension<crate::middleware::SessionHandle>>,
    headers: HeaderMap,
    peer: PeerAddr,
    body: axum::body::Bytes,
) -> Response {
    let Some(pool) = pool_of(&state) else {
        return server_error();
    };
    let actor = match authed_actor(&state, &pool, extension.clone()).await {
        Ok(actor) => actor,
        Err(fail) => return actor_fail(fail),
    };
    // Cookie-check → parse → token-check → throttle (skipped), mirroring
    // the `request.POST`-parsing CSRF check (see `check_csrf_cookie`).
    if let Err(reason) = check_csrf_cookie(state.settings(), &headers) {
        return csrf_denied(&reason);
    }
    let data = match read_body(&headers, &body) {
        Ok(data) => data,
        Err(error) => return error.into_response(),
    };
    if let Err(reason) = check_csrf_request_token(&data, &headers, true) {
        return csrf_denied(&reason);
    }
    let peer_addr = peer.0;
    if let Err(wait) = throttle_gate(
        &state,
        opendash_services::auth_session::DEFAULT_ANON_SCOPE,
        opendash_services::auth_session::DEFAULT_ANON_RATE,
        true,
        &throttle_ident(&headers, peer_addr.map(|p| p.ip().to_string())),
    )
    .await
    {
        return throttled(wait);
    }
    if data_get_raises(&data) {
        return server_error();
    }
    let password = data_field(&data, "password");
    let password_text = match &password {
        Field::Text(text) => Some(text.clone()),
        _ => None,
    };
    let row = match password_row(&pool, actor.id).await {
        Ok(Some(row)) => row,
        _ => return server_error(),
    };
    let (_, is_autoset, token_set) = row;
    let password_weak = password_text
        .as_deref()
        .map(opendash_services::auth_session::password::password_is_weak)
        .unwrap_or(false);
    // Presence is Python truthiness, like `change_password` above:
    // `common.py:105-112` returns `PASSWORD_ALREADY_SET` before ever
    // touching `password`, and `zxcvbn(password)` raises on non-strings
    // only on the autoset path — so decide first, 500 only when `Ok`.
    let outcome = pw::decide_set_password(
        is_autoset,
        matches!(password, Field::Text(_) | Field::Scalar | Field::Opaque),
        password_weak,
    );
    if outcome != pw::SetPasswordOutcome::Ok {
        return json_400(&pw::set_password_error_pairs(outcome));
    }
    // Python reaches `zxcvbn(password)` here, which raises on non-strings
    // (`TypeError` for scalars, `AttributeError` for lists/dicts).
    if matches!(password, Field::Scalar | Field::Opaque) {
        return server_error();
    }
    let password_value = password_text.expect("decided Ok");
    let salt = pw::generate_password_salt();
    let encoded = opendash_auth::password::hash_password(
        &password_value,
        &salt,
        opendash_auth::password::PBKDF2_DEFAULT_ITERATIONS,
    );
    // `set_password` + `is_password_autoset = False` + `save()`; the
    // `user_logged_in` signal bumps `last_login` (`update_last_login`).
    if write_password(&pool, actor.id, &encoded, true)
        .await
        .is_err()
    {
        return server_error();
    }
    // `invalidate_cache("/api/users/me/")` deletes a key no reader ever
    // sets (`cache_response` never wraps a users/me view), so there is no
    // cache I/O to port — the observable behavior is identical.
    let mut snapshot = match user_snapshot(&pool, actor.id).await {
        Ok(Some(snapshot)) => snapshot,
        _ => return server_error(),
    };
    // `user_login` fires `update_last_login`, whose
    // `save(update_fields=["last_login"])` runs the overridden `save()`
    // body in memory: a second token rotation that is never persisted,
    // but `UserSerializer(user)` reads the in-memory user — so the body
    // shows a phantom token/timestamp (`body.token != row.token` on
    // Django; phantom only when a token was already in use).
    if token_set {
        let now = chrono::Utc::now();
        snapshot.token = crate::auth_session::email::fresh_user_token();
        snapshot.token_updated_at = Some((now.timestamp(), now.timestamp_subsec_micros()));
    }
    let pairs = pw::user_serializer_pairs(&snapshot);
    let body = crate::auth_session::json_error_string(&pairs);
    let now = now_unix();
    let secure = state.settings().session.cookie_secure;
    let mut response = json_response(StatusCode::OK, body);
    if let Some(axum::Extension(handle)) = extension {
        let domain = base_host_for(&state, true, false);
        let ip = client_ip(&headers, peer_addr);
        let Some(csrf_secret) = relogin(
            &pool,
            &handle,
            &actor.id.to_string(),
            &encoded,
            state.settings().secret_key.as_bytes(),
            &user_agent_of(&headers),
            ip.as_deref(),
            &domain,
        )
        .await
        else {
            return server_error();
        };
        push_csrf_cookie(
            &mut response,
            &csrf_secret,
            secure,
            now,
            state.settings().session.cookie_domain.as_deref(),
        );
    }
    response
}

// ---------------------------------------------------------------------------
// Forgot-password (app + space)
// ---------------------------------------------------------------------------

/// The `users` row the forgot-password branch needs: `(id, first_name,
/// email, password, last_login)`.
struct ForgotUser {
    id: uuid::Uuid,
    first_name: String,
    email: String,
    password: String,
    last_login_unix: Option<i64>,
}

async fn forgot_user_by_email(
    pool: &sqlx::PgPool,
    email: &str,
) -> Result<Option<ForgotUser>, sea_orm::DbErr> {
    // `User.objects.filter(email=email).first()` (exact match, default
    // `-created_at` ordering).
    use opendash_db::entity::users;
    let db = opendash_db::pool::sea_orm_connection(pool);
    let user = users::Entity::find()
        .filter(users::Column::Email.eq(email))
        .order_by_desc(users::Column::CreatedAt)
        .select_only()
        .columns([
            users::Column::Id,
            users::Column::FirstName,
            users::Column::Email,
            users::Column::Password,
            users::Column::LastLogin,
        ])
        .into_tuple::<(
            uuid::Uuid,
            String,
            Option<String>,
            String,
            Option<chrono::DateTime<chrono::FixedOffset>>,
        )>()
        .one(&db)
        .await?;
    Ok(
        user.map(|(id, first_name, email, password, last_login)| ForgotUser {
            id,
            first_name,
            email: email.unwrap_or_default(),
            password,
            last_login_unix: last_login.map(|dt| dt.with_timezone(&chrono::Utc).timestamp()),
        }),
    )
}

/// `EMAIL_HOST` through the legacy resolver
/// (`get_configuration_value([{"key": "EMAIL_HOST", "default":
/// os.environ.get("EMAIL_HOST")}])`, source `db` per the registry).
async fn smtp_configured(pool: &sqlx::PgPool, secret_key: &str) -> Result<bool, ()> {
    use opendash_db::config::accessor::PgConfigStore;
    use opendash_db::config::legacy::{get_configuration_values, LegacyItem};
    use opendash_db::config::value::ConfigValue;
    let default = match std::env::var("EMAIL_HOST") {
        Ok(value) => ConfigValue::Str(value),
        Err(_) => ConfigValue::Null,
    };
    let store = PgConfigStore::new(pool.clone());
    let keyring = opendash_services::license::encryption::Keyring::from_secret(secret_key);
    let values = get_configuration_values(
        opendash_db::config::registry::global(),
        &store,
        &keyring,
        &[LegacyItem::new("EMAIL_HOST", default)],
    )
    .await
    .map_err(|_| ())?;
    Ok(match values.first() {
        Some(ConfigValue::Str(value)) => !value.is_empty(),
        _ => false,
    })
}

/// Enqueue `forgot_password.delay(first_name, email, uidb64, token,
/// current_site)` into the Postgres queue (PIDASHCONV-1103: the Rust
/// worker owns the task, so the job runs locally instead of forwarding
/// to Python over AMQP). A refused enqueue is the `.delay()` raising,
/// i.e. HTTP 500.
async fn publish_forgot_password(
    pool: &sqlx::PgPool,
    first_name: &str,
    email: &str,
    uidb64: &str,
    token: &str,
    current_site: &str,
) -> Result<(), ()> {
    let job = opendash_jobs::queue::NewJob::new(
        t::FORGOT_PASSWORD_TASK,
        Value::Array(vec![
            Value::String(first_name.to_owned()),
            Value::String(email.to_owned()),
            Value::String(uidb64.to_owned()),
            Value::String(token.to_owned()),
            Value::String(current_site.to_owned()),
        ]),
        Value::Object(serde_json::Map::new()),
    );
    opendash_jobs::queue::enqueue(pool, &job)
        .await
        .map(|_| ())
        .map_err(|_| ())
}

/// Shared forgot-password flow; `is_space` selects the view twin (the
/// space twin additionally reads `EMAIL_HOST_USER`/`EMAIL_HOST_PASSWORD`
/// but gates on `EMAIL_HOST` only — ported quirk).
async fn forgot_password(
    state: AppState,
    headers: HeaderMap,
    peer: Option<std::net::SocketAddr>,
    body: axum::body::Bytes,
    extension: Option<axum::Extension<crate::middleware::SessionHandle>>,
    is_space: bool,
) -> Response {
    let Some(pool) = pool_of(&state) else {
        return server_error();
    };
    // DRF order: authentication, permission (`AllowAny`), throttles,
    // then the handler body parse. `SessionAuthentication` enforces
    // CSRF for any active session user, even on `AllowAny` views
    // (`authentication.py:148`); authenticated callers skip
    // `AuthenticationThrottle`. Unresolvable sessions degrade to
    // anonymous (Django's `get_user` never raises on a bad cookie).
    let actor =
        crate::license::resolve_actor(&pool, state.settings().secret_key.as_bytes(), extension)
            .await
            .unwrap_or(None);
    // Authenticated callers run the parsing CSRF check (cookie-check →
    // parse → token-check) and skip the throttle; anonymous callers run
    // the throttle first and parse in the handler below.
    let authed = actor.is_some();
    if authed {
        if let Err(reason) = check_csrf_cookie(state.settings(), &headers) {
            return csrf_denied(&reason);
        }
    } else if let Err(wait) = throttle_gate(
        &state,
        opendash_services::auth_session::AUTHENTICATION_THROTTLE_SCOPE,
        opendash_services::auth_session::AUTHENTICATION_THROTTLE_RATE,
        false,
        &throttle_ident(&headers, peer.map(|p| p.ip().to_string())),
    )
    .await
    {
        return throttled(wait);
    }
    let data = match read_body(&headers, &body) {
        Ok(data) => data,
        Err(error) => return error.into_response(),
    };
    if authed {
        if let Err(reason) = check_csrf_request_token(&data, &headers, true) {
            return csrf_denied(&reason);
        }
    }
    if data_get_raises(&data) {
        return server_error();
    }
    // Django gate order (`app/password_management.py:54-81`, space
    // `:54-93`): instance, SMTP, `validate_email` — each short-circuits
    // before the user lookup. The lookup runs last: a NUL byte in the
    // email makes Postgres reject the bind param, which answered 500
    // instead of Django's 400 INVALID_EMAIL (PIDASHCONV-1353).
    let instance_row = match opendash_db::license::queries::fetch_instance_first(&pool).await {
        Ok(row) => row,
        Err(_) => return server_error(),
    };
    let instance_setup_done = instance_row.map(|row| row.is_setup_done).unwrap_or(false);
    if !instance_setup_done {
        return json_400(&pw::forgot_password_error_pairs(
            t::ForgotPasswordDecision::InstanceNotConfigured,
        ));
    }
    // SMTP gate (`EMAIL_HOST` truthiness).
    let Ok(smtp) = smtp_configured(&pool, &state.settings().secret_key).await else {
        return server_error();
    };
    if !smtp {
        return json_400(&pw::forgot_password_error_pairs(
            t::ForgotPasswordDecision::SmtpNotConfigured,
        ));
    }
    // `validate_email`: only `ValidationError` is caught
    // (`app/password_management.py:75-81`). Falsy values and truthy
    // lists/dicts take the `INVALID_EMAIL` branch (`"@" not in [...]`
    // is a plain membership test); truthy scalars (`true`, numbers)
    // raise `TypeError` out of the view, i.e. 500.
    let email = match data_field(&data, "email") {
        Field::Text(value) => value,
        Field::Absent | Field::Opaque => String::new(),
        Field::Scalar => return server_error(),
    };
    if !crate::license::handlers_auth_forms::email_is_valid(&email) {
        return json_400(&pw::forgot_password_error_pairs(
            t::ForgotPasswordDecision::InvalidEmail,
        ));
    }
    let user = match forgot_user_by_email(&pool, &email).await {
        Ok(user) => user,
        Err(_) => return server_error(),
    };
    let Some(user) = user else {
        return json_400(&pw::forgot_password_error_pairs(
            t::ForgotPasswordDecision::UserDoesNotExist,
        ));
    };
    let current_site = base_host_for(&state, !is_space, is_space);
    let now = now_unix();
    let (uidb64, token) = pw::make_password_token(
        &state.settings().secret_key,
        &user.id.to_string(),
        &user.password,
        user.last_login_unix,
        &user.email,
        now,
    );
    if publish_forgot_password(
        &pool,
        &user.first_name,
        &user.email,
        &uidb64,
        &token,
        &current_site,
    )
    .await
    .is_err()
    {
        // `.delay()` raising answers 500 in Django; same here.
        return server_error();
    }
    json_response(StatusCode::OK, pw::FORGOT_PASSWORD_SUCCESS_BODY.to_owned())
}

/// `POST /auth/forgot-password/` (`ForgotPasswordEndpoint`).
async fn forgot_password_app(
    State(state): State<AppState>,
    extension: Option<axum::Extension<crate::middleware::SessionHandle>>,
    headers: HeaderMap,
    peer: PeerAddr,
    body: axum::body::Bytes,
) -> Response {
    forgot_password(state, headers, peer.0, body, extension, false).await
}

/// `POST /auth/spaces/forgot-password/` (`ForgotPasswordSpaceEndpoint`).
async fn forgot_password_space(
    State(state): State<AppState>,
    extension: Option<axum::Extension<crate::middleware::SessionHandle>>,
    headers: HeaderMap,
    peer: PeerAddr,
    body: axum::body::Bytes,
) -> Response {
    forgot_password(state, headers, peer.0, body, extension, true).await
}

// ---------------------------------------------------------------------------
// Reset-password (app + space)
// ---------------------------------------------------------------------------

/// The `users` row the reset flow needs: `(password, last_login, email)`.
struct ResetUser {
    password: String,
    last_login_unix: Option<i64>,
    email: String,
}

async fn reset_user_by_id(
    pool: &sqlx::PgPool,
    user_id: uuid::Uuid,
) -> Result<Option<ResetUser>, sea_orm::DbErr> {
    // `User.objects.get(id=id)`.
    use opendash_db::entity::users;
    let db = opendash_db::pool::sea_orm_connection(pool);
    let user = users::Entity::find_by_id(user_id)
        .select_only()
        .columns([
            users::Column::Password,
            users::Column::LastLogin,
            users::Column::Email,
        ])
        .into_tuple::<(
            String,
            Option<chrono::DateTime<chrono::FixedOffset>>,
            Option<String>,
        )>()
        .one(&db)
        .await?;
    Ok(user.map(|(password, last_login, email)| ResetUser {
        password,
        last_login_unix: last_login.map(|dt| dt.with_timezone(&chrono::Utc).timestamp()),
        email: email.unwrap_or_default(),
    }))
}

/// Shared reset-password flow; `is_space` selects the view twin. Plain
/// Django views: no DRF layer, no throttle — but `CsrfViewMiddleware`
/// rejects unsafe requests with the custom `csrf_failure` page (200).
async fn reset_password(
    state: AppState,
    headers: HeaderMap,
    body: axum::body::Bytes,
    uidb64: String,
    token: String,
    is_space: bool,
) -> Response {
    let Some(pool) = pool_of(&state) else {
        return server_error();
    };
    // `CsrfViewMiddleware.process_view`: Origin/Referer first, before
    // `_check_token` reads `request.POST` (NEWPIDASH-12).
    if super::csrf_origin_gate(state.settings(), &headers).is_err() {
        return csrf_failure_page(&base_host_for(&state, false, false));
    }
    // Form only: `request.POST` fills only under a form media type —
    // a JSON body, a missing content-type, or any other media type
    // reads as a missing password below — while multipart text fields
    // parse like the DRF views (a malformed multipart body is a 400,
    // raised out of Django's own POST parsing).
    let form = match request_mime(&headers).as_str() {
        "application/x-www-form-urlencoded" => parse_form(&body),
        "multipart/form-data" => {
            let Some(boundary) = multipart_boundary(&headers) else {
                return BodyError::InvalidJson("missing multipart boundary".to_owned())
                    .into_response();
            };
            match parse_multipart(&body, &boundary) {
                Ok(form) => form,
                Err(message) => return BodyError::InvalidJson(message).into_response(),
            }
        }
        _ => Vec::new(),
    };
    let data = BodyData { json: None, form };
    if let Err(reason) = check_csrf_request_token(&data, &headers, true) {
        let _ = reason;
        return csrf_failure_page(&base_host_for(&state, false, false));
    }
    let secret = state.settings().secret_key.clone();
    // Decode (`smart_str(urlsafe_base64_decode(uidb64))`).
    let pk = match pw::uidb64_decode(&uidb64) {
        Ok(pk) => pk,
        Err(error) => {
            // App: the inner `except (ValueError, User.DoesNotExist)`
            // catches every decode error, including the
            // `DjangoUnicodeDecodeError` subclass — the outer EXPIRED
            // branch is dead (`:103-116` vs `:167-176`).
            // Space: only `DjangoUnicodeDecodeError` maps to a redirect
            // (EXPIRED, `:154-160`); a `binascii.Error` escapes (500 in
            // Django; DIFF-26 in Rust answers 5125 instead).
            if !is_space {
                let (code, message) =
                    pw::reset_app_failure_params(pw::ResetAppFailure::InvalidToken);
                let base = base_host_for(&state, true, false);
                return redirect_302(pw::reset_app_error_location(&base, code, message));
            }
            match error {
                pw::UidDecodeError::BadUtf8 => {
                    let (code, message) =
                        pw::reset_space_failure_params(pw::ResetSpaceFailure::ExpiredToken);
                    let base = base_host_for(&state, false, true);
                    return redirect_302(pw::reset_space_error_location(&base, code, message));
                }
                // DIFF-26 (NEWPIDASH-266; old bug fix for the
                // undecodable-uid half of PB-1055/PB-1071): Django lets
                // `binascii.Error` escape the space view (500). The new
                // system answers the same INVALID_PASSWORD_TOKEN
                // redirect the token-check failure produces.
                pw::UidDecodeError::BadEncoding => return reset_invalid_redirect(&state, is_space),
            }
        }
    };
    // Lookup (`User.objects.get(id=id)`): a non-UUID pk raises
    // `ValidationError` (500 on both twins in Django; DIFF-26: an old
    // bug, fixed here to the same INVALID redirect); an unknown id
    // raises `DoesNotExist` (INVALID on app; DIFF-4: the space 500 was
    // an old bug, fixed here to the same INVALID redirect).
    let user_id = match pk.parse::<uuid::Uuid>() {
        Ok(id) => id,
        Err(_) => return reset_invalid_redirect(&state, is_space),
    };
    let user = match reset_user_by_id(&pool, user_id).await {
        Ok(user) => user,
        Err(_) => return server_error(),
    };
    let Some(user) = user else {
        // DIFF-4 (NEWPIDASH-21; old bug fix for PB-1044 and the
        // unknown-id half of PB-1055): Django answers 500 here on the
        // space twin because `DoesNotExist` escapes
        // `ResetPasswordSpaceEndpoint.post`. The new system answers the
        // same INVALID_PASSWORD_TOKEN redirect the token-check failure
        // below produces on the calling twin.
        return reset_invalid_redirect(&state, is_space);
    };
    // Token check: false answers INVALID_PASSWORD_TOKEN on both twins.
    if !pw::check_password_token(
        &secret,
        &user_id.to_string(),
        &user.password,
        user.last_login_unix,
        &user.email,
        &token,
        now_unix(),
    ) {
        return reset_invalid_redirect(&state, is_space);
    }
    // Password gate: missing/empty answers INVALID_PASSWORD,
    // `zxcvbn < 3` answers PASSWORD_TOO_WEAK.
    let new_password = match post_field(&data, "password") {
        Field::Text(password) => password,
        _ => {
            return reset_failure_redirect(&state, is_space, GateFailure::Missing);
        }
    };
    if pw::password_is_weak(&new_password) {
        return reset_failure_redirect(&state, is_space, GateFailure::Weak);
    }
    // `set_password` + `is_password_autoset = False` + `save()` — no
    // `login()` call, so no session or CSRF rotation and no `last_login`
    // bump.
    let salt = pw::generate_password_salt();
    let encoded = opendash_auth::password::hash_password(
        &new_password,
        &salt,
        opendash_auth::password::PBKDF2_DEFAULT_ITERATIONS,
    );
    if write_password(&pool, user_id, &encoded, false)
        .await
        .is_err()
    {
        return server_error();
    }
    if !is_space {
        let base = base_host_for(&state, true, false);
        redirect_302(pw::reset_app_success_location(&base))
    } else {
        let base = base_host_for(&state, false, true);
        redirect_302(pw::reset_space_success_location(&base))
    }
}

/// INVALID_PASSWORD_TOKEN redirect on the calling twin.
fn reset_invalid_redirect(state: &AppState, is_space: bool) -> Response {
    if !is_space {
        let (code, message) = pw::reset_app_failure_params(pw::ResetAppFailure::InvalidToken);
        let base = base_host_for(state, true, false);
        redirect_302(pw::reset_app_error_location(&base, code, message))
    } else {
        let (code, message) = pw::reset_space_failure_params(pw::ResetSpaceFailure::InvalidToken);
        let base = base_host_for(state, false, true);
        redirect_302(pw::reset_space_error_location(&base, code, message))
    }
}

/// Which password-gate branch fired (INVALID_PASSWORD vs
/// PASSWORD_TOO_WEAK).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GateFailure {
    Missing,
    Weak,
}

fn reset_failure_redirect(state: &AppState, is_space: bool, failure: GateFailure) -> Response {
    if !is_space {
        let failure = match failure {
            GateFailure::Missing => pw::ResetAppFailure::MissingPassword,
            GateFailure::Weak => pw::ResetAppFailure::TooWeak,
        };
        let (code, message) = pw::reset_app_failure_params(failure);
        let base = base_host_for(state, true, false);
        redirect_302(pw::reset_app_error_location(&base, code, message))
    } else {
        let failure = match failure {
            GateFailure::Missing => pw::ResetSpaceFailure::MissingPassword,
            GateFailure::Weak => pw::ResetSpaceFailure::TooWeak,
        };
        let (code, message) = pw::reset_space_failure_params(failure);
        let base = base_host_for(state, false, true);
        redirect_302(pw::reset_space_error_location(&base, code, message))
    }
}

/// `POST /auth/reset-password/<uidb64>/<token>/`
/// (`ResetPasswordEndpoint`).
async fn reset_password_app(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((uidb64, token)): Path<(String, String)>,
    body: axum::body::Bytes,
) -> Response {
    reset_password(state, headers, body, uidb64, token, false).await
}

/// `POST /auth/spaces/reset-password/<uidb64>/<token>/`
/// (`ResetPasswordSpaceEndpoint`).
async fn reset_password_space(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((uidb64, token)): Path<(String, String)>,
    body: axum::body::Bytes,
) -> Response {
    reset_password(state, headers, body, uidb64, token, true).await
}

// ---------------------------------------------------------------------------
// Set-password `UserSerializer` row
// ---------------------------------------------------------------------------

/// Read the full `UserSerializer` row in `USER_SERIALIZER_FIELDS` order
/// (`User._meta` field order minus `password`). Column-by-column decode:
/// 39 columns exceed sqlx's tuple `FromRow` arity.
async fn user_snapshot(
    pool: &sqlx::PgPool,
    user_id: uuid::Uuid,
) -> Result<Option<pw::UserSnapshot>, sea_orm::DbErr> {
    use opendash_db::entity::users;
    let db = opendash_db::pool::sea_orm_connection(pool);
    let user = users::Entity::find_by_id(user_id).one(&db).await?;
    Ok(user.map(|model| {
        fn dt(value: &chrono::DateTime<chrono::FixedOffset>) -> (i64, u32) {
            let utc = value.with_timezone(&chrono::Utc);
            (utc.timestamp(), utc.timestamp_subsec_micros())
        }
        fn opt_dt(value: &Option<chrono::DateTime<chrono::FixedOffset>>) -> Option<(i64, u32)> {
            value.as_ref().map(dt)
        }
        pw::UserSnapshot {
            last_login: opt_dt(&model.last_login),
            id: model.id.to_string(),
            username: model.username,
            mobile_number: model.mobile_number,
            email: model.email,
            display_name: model.display_name,
            first_name: model.first_name,
            last_name: model.last_name,
            avatar: model.avatar,
            avatar_asset: model.avatar_asset_id.map(|id| id.to_string()),
            cover_image: model.cover_image,
            cover_image_asset: model.cover_image_asset_id.map(|id| id.to_string()),
            date_joined: dt(&model.date_joined),
            created_at: dt(&model.created_at),
            updated_at: dt(&model.updated_at),
            last_location: model.last_location,
            created_location: model.created_location,
            is_superuser: model.is_superuser,
            is_managed: model.is_managed,
            is_password_expired: model.is_password_expired,
            is_active: model.is_active,
            is_staff: model.is_staff,
            is_email_verified: model.is_email_verified,
            is_password_autoset: model.is_password_autoset,
            is_password_reset_required: model.is_password_reset_required,
            token: model.token,
            last_active: opt_dt(&model.last_active),
            last_login_time: opt_dt(&model.last_login_time),
            last_logout_time: opt_dt(&model.last_logout_time),
            last_login_ip: model.last_login_ip,
            last_logout_ip: model.last_logout_ip,
            last_login_medium: model.last_login_medium,
            last_login_uagent: model.last_login_uagent,
            token_updated_at: opt_dt(&model.token_updated_at),
            is_bot: model.is_bot,
            bot_type: model.bot_type,
            user_timezone: model.user_timezone,
            is_email_valid: model.is_email_valid,
            masked_at: opt_dt(&model.masked_at),
        }
    }))
}

/// `base_host(request, ...)` over the process settings.
fn base_host_for(state: &AppState, is_app: bool, is_space: bool) -> String {
    let urls = &state.settings().urls;
    let host = opendash_services::auth_session::HostSettings {
        web_url: urls.web_url.as_deref(),
        app_base_url: urls.app_base_url.as_deref(),
        admin_base_url: urls.admin_base_url.as_deref(),
        space_base_url: urls.space_base_url.as_deref(),
        admin_base_path: Some(urls.admin_base_path.as_str()),
        space_base_path: Some(urls.space_base_path.as_str()),
    };
    opendash_services::auth_session::base_host(&host, false, is_space, is_app)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use tower::ServiceExt;

    #[test]
    fn peerless_throttle_ident_is_drf_none() {
        // PIDASHCONV-1419: with no XFF and no peer, DRF's `cache_format
        // % {'ident': None}` renders "None", never "".
        let headers = axum::http::HeaderMap::new();
        assert_eq!(throttle_ident(&headers, None), "None");
    }

    #[test]
    fn overlong_redirect_location_answers_400() {
        let long = format!("http://app.test/?{}", "a".repeat(17_000));
        assert_eq!(redirect_302(long).status(), StatusCode::BAD_REQUEST);
        assert_eq!(
            redirect_302("http://app.test/?next_path=/x".to_owned()).status(),
            StatusCode::FOUND
        );
    }

    fn state() -> AppState {
        // No pools: every handler answers 500 through `pool_of`, which
        // proves the failure is closed, never a panic.
        AppState::new("0.1.0")
    }

    #[test]
    fn migrated_user_read_shapes() {
        // Pin the SeaORM statement shapes for the migrated reads (no DB,
        // per orm-migration.md §3.2): columns, filters and ordering must
        // stay byte-identical to the Django lookups they replaced.
        use opendash_db::entity::users;
        use sea_orm::{
            ColumnTrait, DbBackend, EntityTrait, QueryFilter, QueryOrder, QuerySelect, QueryTrait,
        };
        let id = uuid::Uuid::nil();
        let password_row = users::Entity::find_by_id(id)
            .select_only()
            .columns([
                users::Column::Password,
                users::Column::IsPasswordAutoset,
                users::Column::TokenUpdatedAt,
            ])
            .build(DbBackend::Postgres)
            .to_string();
        assert!(
            password_row.contains("\"users\".\"password\"")
                && password_row.contains("\"users\".\"is_password_autoset\"")
                && password_row.contains("\"users\".\"token_updated_at\"")
                && password_row.contains("\"users\".\"id\" = "),
            "password_row shape: {password_row}"
        );
        let forgot = users::Entity::find()
            .filter(users::Column::Email.eq("a@b.c"))
            .order_by_desc(users::Column::CreatedAt)
            .select_only()
            .columns([
                users::Column::Id,
                users::Column::FirstName,
                users::Column::Email,
                users::Column::Password,
                users::Column::LastLogin,
            ])
            .build(DbBackend::Postgres)
            .to_string();
        assert!(
            forgot.contains("\"users\".\"email\" = 'a@b.c'")
                && forgot.contains("ORDER BY \"users\".\"created_at\" DESC"),
            "forgot shape: {forgot}"
        );
        let reset = users::Entity::find_by_id(id)
            .select_only()
            .columns([
                users::Column::Password,
                users::Column::LastLogin,
                users::Column::Email,
            ])
            .build(DbBackend::Postgres)
            .to_string();
        assert!(
            reset.contains("\"users\".\"password\"")
                && reset.contains("\"users\".\"last_login\"")
                && reset.contains("\"users\".\"email\""),
            "reset shape: {reset}"
        );
    }

    #[test]
    fn migrated_session_delete_shape() {
        // `relogin` deletes the abandoned row by primary key
        // (`DELETE FROM sessions WHERE session_key = $1`).
        use opendash_db::entity::sessions;
        use sea_orm::sea_query::{DeleteStatement, Expr, PostgresQueryBuilder};
        let stmt = DeleteStatement::new()
            .from_table(sessions::Entity)
            .and_where(Expr::col((sessions::Entity, sessions::Column::SessionKey)).eq("k"))
            .to_string(PostgresQueryBuilder);
        assert!(
            stmt.contains("DELETE FROM \"sessions\"") && stmt.contains("\"session_key\""),
            "session delete shape: {stmt}"
        );
    }

    #[test]
    fn form_decoding_matches_querydict() {
        assert_eq!(
            parse_form(b"password=New-Pass-1!x&csrfmiddlewaretoken=abc"),
            vec![
                ("password".to_owned(), "New-Pass-1!x".to_owned()),
                ("csrfmiddlewaretoken".to_owned(), "abc".to_owned()),
            ]
        );
        // `+` is a space, `%XX` decodes, last value wins.
        assert_eq!(
            parse_form(b"a=x+y&a=z%20w&empty=&flag"),
            vec![
                ("a".to_owned(), "x y".to_owned()),
                ("a".to_owned(), "z w".to_owned()),
                ("empty".to_owned(), String::new()),
                ("flag".to_owned(), String::new()),
            ]
        );
        let data = BodyData {
            json: None,
            form: parse_form(b"a=x&a=y"),
        };
        assert_eq!(post_field(&data, "a"), Field::Text("y".to_owned()));
        assert_eq!(post_field(&data, "missing"), Field::Absent);
        assert_eq!(post_field(&data, "empty"), Field::Absent);
    }

    #[test]
    fn form_decode_never_panics_on_percent_edge_cases() {
        // PIDASHCONV-1076: `%` immediately followed by a multibyte char
        // used to slice `&str` at a non-boundary (`byte index 3 is not a
        // char boundary`). QueryDict parity: invalid escapes stay literal.
        assert_eq!(
            parse_form("email=%é".as_bytes()),
            vec![("email".to_owned(), "%é".to_owned())]
        );
        assert_eq!(
            parse_form("email=%☃".as_bytes()),
            vec![("email".to_owned(), "%☃".to_owned())]
        );
        assert_eq!(
            parse_form("email=%😀".as_bytes()),
            vec![("email".to_owned(), "%😀".to_owned())]
        );
        assert_eq!(
            parse_form(b"email=%"),
            vec![("email".to_owned(), "%".to_owned())]
        );
        assert_eq!(
            parse_form(b"email=%A"),
            vec![("email".to_owned(), "%A".to_owned())]
        );
        assert_eq!(
            parse_form(b"email=%zz"),
            vec![("email".to_owned(), "%zz".to_owned())]
        );
        // Valid escapes still decode.
        assert_eq!(
            parse_form(b"email=a%40b+c"),
            vec![("email".to_owned(), "a@b c".to_owned())]
        );
    }

    #[test]
    fn data_field_merges_json_and_form() {
        let json = BodyData {
            json: Some(serde_json::json!({
                "old_password": "x",
                "new_password": "",
                "n": 5,
                "f": false,
                "t": true,
                "nil": null,
                "list": [1],
                "dict": {"a": 1},
            })),
            form: Vec::new(),
        };
        assert_eq!(
            data_field(&json, "old_password"),
            Field::Text("x".to_owned())
        );
        assert_eq!(data_field(&json, "new_password"), Field::Absent);
        // Truthy scalars crash `validate_email`/`zxcvbn` (500);
        // truthy lists/dicts survive the `in` test (400-path).
        assert_eq!(data_field(&json, "n"), Field::Scalar);
        assert_eq!(data_field(&json, "f"), Field::Absent);
        assert_eq!(data_field(&json, "t"), Field::Scalar);
        assert_eq!(data_field(&json, "nil"), Field::Absent);
        assert_eq!(data_field(&json, "list"), Field::Opaque);
        assert_eq!(data_field(&json, "dict"), Field::Opaque);
        assert_eq!(data_field(&json, "missing"), Field::Absent);
        assert!(!data_get_raises(&json));
        // Python-falsy scalars and empties read as missing.
        let falsy = BodyData {
            json: Some(serde_json::json!({
                "zero": 0,
                "zero_float": 0.0,
                "empty_list": [],
                "empty_dict": {},
            })),
            form: Vec::new(),
        };
        assert_eq!(data_field(&falsy, "zero"), Field::Absent);
        assert_eq!(data_field(&falsy, "zero_float"), Field::Absent);
        assert_eq!(data_field(&falsy, "empty_list"), Field::Absent);
        assert_eq!(data_field(&falsy, "empty_dict"), Field::Absent);
        // A non-object JSON body has no `.get` (`AttributeError`, 500).
        for raw in ["[1]", "5", "\"x\"", "true", "null"] {
            let data = BodyData {
                json: Some(serde_json::from_str(raw).expect("json")),
                form: Vec::new(),
            };
            assert!(data_get_raises(&data), "{raw}");
        }
        assert!(!data_get_raises(&BodyData::default()));
    }

    #[test]
    fn multipart_text_fields_parse_last_wins() {
        let body = b"--BoUnDaRyStRiNg\r\nContent-Disposition: form-data; name=\"password\"\r\n\r\nsecret123\r\n--BoUnDaRyStRiNg\r\nContent-Disposition: form-data; name=\"a\"\r\n\r\n1\r\n--BoUnDaRyStRiNg\r\nContent-Disposition: form-data; name=\"a\"\r\n\r\n2\r\n--BoUnDaRyStRiNg--\r\n";
        let fields = parse_multipart(body, "BoUnDaRyStRiNg").expect("parses");
        let data = BodyData {
            json: None,
            form: fields,
        };
        assert_eq!(
            post_field(&data, "password"),
            Field::Text("secret123".to_owned())
        );
        // Repeated names read the last value, like `QueryDict.get`.
        assert_eq!(post_field(&data, "a"), Field::Text("2".to_owned()));
        // File parts are ignored: no file field exists on these forms.
        let file_body = b"--B\r\nContent-Disposition: form-data; name=\"f\"; filename=\"x.bin\"\r\nContent-Type: application/octet-stream\r\n\r\nBYTES\r\n--B--\r\n";
        assert_eq!(parse_multipart(file_body, "B").expect("parses"), Vec::new());
        // Malformed bodies error (DRF `ParseError` parity), never empty.
        assert!(parse_multipart(b"not multipart", "B").is_err());
        assert!(parse_multipart(
            b"--B\r\nContent-Disposition: form-data; name=\"a\"\r\n\r\nx\r\n",
            "B"
        )
        .is_err());
    }

    #[test]
    fn read_body_matches_drf_negotiation() {
        let json_headers = HeaderMap::from_iter([(
            header::CONTENT_TYPE,
            header::HeaderValue::from_static("application/json"),
        )]);
        let data = read_body(&json_headers, b"{\"a\": 1}").expect("json parses");
        assert_eq!(data_field(&data, "a"), Field::Scalar);
        assert!(read_body(&json_headers, b"{oops").is_err());
        // A missing or unknown media type matches no parser (415) when
        // the body is non-empty; an empty body never parses.
        let bare = HeaderMap::new();
        assert!(matches!(
            read_body(&bare, b"{\"a\": 1}"),
            Err(BodyError::UnsupportedMediaType(_))
        ));
        let weird = HeaderMap::from_iter([(
            header::CONTENT_TYPE,
            header::HeaderValue::from_static("text/plain"),
        )]);
        assert!(matches!(
            read_body(&weird, b"{\"a\": 1}"),
            Err(BodyError::UnsupportedMediaType(_))
        ));
        assert_eq!(read_body(&bare, b"").expect("empty").json, None);
        // Multipart without a boundary is a 400, never a 500.
        let no_boundary = HeaderMap::from_iter([(
            header::CONTENT_TYPE,
            header::HeaderValue::from_static("multipart/form-data"),
        )]);
        assert!(matches!(
            read_body(&no_boundary, b"--B\r\n--B--\r\n"),
            Err(BodyError::InvalidJson(_))
        ));
    }

    #[test]
    fn csrf_reasons_match_django_strings() {
        let empty = HeaderMap::new();
        let data = BodyData::default();
        assert_eq!(
            check_csrf_request_token(&data, &empty, true),
            Err("CSRF cookie not set.".to_owned())
        );
        // Malformed cookie secret fails closed at the format gate.
        let mut bad_cookie = HeaderMap::new();
        bad_cookie.insert(
            header::COOKIE,
            header::HeaderValue::from_static("csrftoken=short"),
        );
        assert_eq!(
            check_csrf_request_token(&data, &bad_cookie, true),
            Err("CSRF cookie has incorrect length.".to_owned())
        );
        // Valid secret round-trips through the masked token form.
        let secret = opendash_auth::csrf::new_secret();
        let masked = opendash_auth::csrf::mask_secret(&secret).expect("masks");
        let mut headers = HeaderMap::new();
        headers.insert(
            header::COOKIE,
            header::HeaderValue::from_str(&format!("csrftoken={secret}")).expect("cookie"),
        );
        headers.insert(
            "x-csrftoken",
            header::HeaderValue::from_str(&masked).expect("token"),
        );
        assert_eq!(check_csrf_request_token(&data, &headers, true), Ok(()));
        // A wrong token names the header source like Django.
        headers.insert(
            "x-csrftoken",
            header::HeaderValue::from_static(
                "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            ),
        );
        assert_eq!(
            check_csrf_request_token(&data, &headers, true),
            Err("CSRF token from the 'X-Csrftoken' HTTP header incorrect.".to_owned())
        );
        // A missing token (header absent and POST field empty) is reported.
        let mut bare = HeaderMap::new();
        bare.insert(
            header::COOKIE,
            header::HeaderValue::from_str(&format!("csrftoken={secret}")).expect("cookie"),
        );
        assert_eq!(
            check_csrf_request_token(&data, &bare, true),
            Err("CSRF token missing.".to_owned())
        );
        // A present-but-empty header value is not "missing": it falls
        // into the format gate (`incorrect length`, like Django).
        let mut empty_header = HeaderMap::new();
        empty_header.insert(
            header::COOKIE,
            header::HeaderValue::from_str(&format!("csrftoken={secret}")).expect("cookie"),
        );
        empty_header.insert("x-csrftoken", header::HeaderValue::from_static(""));
        assert_eq!(
            check_csrf_request_token(&data, &empty_header, true),
            Err("CSRF token from the 'X-Csrftoken' HTTP header has incorrect length.".to_owned())
        );
        // Duplicate header lines join (WSGI `META` semantics): a valid
        // token plus an empty twin still fails the format gate.
        let mut duplicated = HeaderMap::new();
        duplicated.insert(
            header::COOKIE,
            header::HeaderValue::from_str(&format!("csrftoken={secret}")).expect("cookie"),
        );
        duplicated.insert(
            "x-csrftoken",
            header::HeaderValue::from_str(&masked).expect("token"),
        );
        duplicated.append("x-csrftoken", header::HeaderValue::from_static(""));
        assert_eq!(
            check_csrf_request_token(&data, &duplicated, true),
            Err("CSRF token from the 'X-Csrftoken' HTTP header has incorrect length.".to_owned())
        );
    }

    #[tokio::test]
    async fn pool_less_handlers_fail_closed() {
        // Seven owned routes, all 500 without pools (never a panic, never
        // a Rust 404 that would mask Django's).
        let app = password_routes().with_state(state());
        for (method, path) in [
            ("GET", "/auth/get-csrf-token/"),
            ("POST", "/auth/change-password/"),
            ("POST", "/auth/set-password/"),
            ("POST", "/auth/forgot-password/"),
            ("POST", "/auth/spaces/forgot-password/"),
            ("POST", "/auth/reset-password/dWlk/bogus-token/"),
            ("POST", "/auth/spaces/reset-password/dWlk/bogus-token/"),
        ] {
            let request = axum::http::Request::builder()
                .method(method)
                .uri(path)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from("{}"))
                .expect("request");
            let response = app.clone().oneshot(request).await.expect("serve");
            assert_eq!(
                response.status(),
                StatusCode::INTERNAL_SERVER_ERROR,
                "{method} {path}"
            );
        }
        // Unowned methods proxy (502 without an upstream here, never a
        // Rust 405).
        let request = axum::http::Request::builder()
            .method("GET")
            .uri("/auth/change-password/")
            .body(Body::empty())
            .expect("request");
        let edge_state = AppState::with_edge(
            "0.1.0",
            crate::edge::EdgeHandle::for_tests("http://127.0.0.1:1"),
        );
        let app = password_routes().with_state(edge_state);
        let response = app.oneshot(request).await.expect("serve");
        assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
    }
}

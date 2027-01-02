//! Desktop-app machine enrollment (D-13 handlers-E, PIDASHCONV-595).
//!
//! Ports `runner/views/desktop.py:65-194` (`DesktopEnrollEndpoint`
//! post+delete, route `dev-machines/desktop-enroll/` under
//! `/api/v1/runner/`):
//!
//! * POST mints (or rotates, idempotently per user + workspace + host) a
//!   `MachineToken` on a `DESKTOP_BUNDLED` dev machine: the `IsDesktopSession`
//!   gate, required-field 400s, the `_version_is_allowed` dotted-tuple floor
//!   (409), the workspace 404 (same body for missing/forbidden), the
//!   bundled-machine find-or-create, the per-(machine, workspace) token
//!   rotate, and the 201 body.
//! * DELETE revokes the caller's bundled-machine tokens and parks the
//!   bundled runners offline (rows survive); 204, including with an empty
//!   machine selection.
//!
//! # Execution model
//!
//! * Preamble: session via [`crate::license::resolve_actor`] (401 when
//!   anonymous — DRF reports `NotAuthenticated`, and the project's
//!   `auth_exception_handler` forces it back to 401), then the desktop
//!   verdict via the [`crate::desktop_gate`] seam (CE default in the
//!   [`pidash_auth::permissions::desktop`] kernel; 403 with the exact
//!   `IsDesktopSession.message` body otherwise). The contract
//!   suite pins bothShapes byte for byte (`test_daemon_projects.py`).
//! * SQL text comes from the merged queries builders
//!   ([`catalog_reads`](pidash_services::runner_enroll::queries::catalog_reads)
//!   K-series); this module binds the documented `$N` params positionally
//!   and owns the `BEGIN`/`COMMIT` boundaries, plus the two unpinned
//!   statements the queries layer did not cover (workspace-by-slug, the
//!   `is_workspace_member` probe — same semantics as the fixtures' J2
//!   spellings).
//! * Token mints go through the merged services-A
//!   [`mint_machine_token`](pidash_services::runner_enroll::tokens::mint_machine_token);
//!   `now()` values are truncated to microseconds before bind (Django
//!   datetimes are microsecond-exact, while `chrono::Utc::now()` carries
//!   nanos that Postgres would *round* on store).
//! * Request bodies parse through this module's shared envelope
//!   ([`super::read_request_data`]); DRF parses DELETE bodies too
//!   (verified), so DELETE reads `request.data` exactly like POST.
//!
//! # Ported bugs and quirks (translate, don't redesign; also in the PR)
//!
//! * QUIRK-desktop-join-ignores-token-revoked (`desktop.py:115`): the
//!   bundled-machine lookup joins `machine_token` with NO `revoked_at`
//!   filter — even a fully-revoked token row makes the machine reusable.
//! * QUIRK-delete-body-or (`desktop.py:169`): the `or` applies to the RAW
//!   body value *before* stripping, so a whitespace-only body label selects
//!   the body (stripping to "all machines") rather than falling through to
//!   the query param ([`delete_host_label`]).
//! * QUIRK-version-500 (`desktop.py:49-56`): a version chunk whose digit
//!   filter keeps non-decimal numerics (e.g. `²`) raises `ValueError` in
//!   `int()` — an unhandled 500, ported as one ([`version_is_allowed`]).
//!
//! # Documented approximations
//!
//! * Unhandled failures answer the JSON 500 (`SERVER_ERROR_BODY`): Django
//!   renders its HTML error page there, so only the status is
//!   contract-pinned (the `runner_runs` precedent).
//! * CSRF replicates DRF's default `SessionAuthentication.enforce_csrf`
//!   (unlike the `BaseSessionAuthentication` siblings, which exempt it):
//!   an authenticated session POST/DELETE without a CSRF token answers the
//!   DRF 403 `{"detail": "CSRF Failed: ..."}` before the desktop gate,
//!   exactly like Django (PIDESKAPP-230). The port is `prompting`'s gate
//!   collapsed to one call: form bodies proxy to Django (which checks
//!   their token itself), so the request token only ever comes from the
//!   `X-CSRFToken` header. The rejection path is contract-pinned
//!   (`test_daemon_projects.py`).
//! * Non-decimal-numeric versions 500; non-ASCII *decimal* digits (e.g.
//!   Arabic-Indic `٢`, which Python compares numerically) also 500 here —
//!   `char::to_digit` is ASCII-only, so their values are unrecoverable in
//!   `std`. Real desktops send ASCII; no fixture covers the gap.
//! * `updated_at`/`created_at`/`last_seen_at`/`revoked_at` binds are this
//!   request's microsecond `now()`s, like Django's view-`now()` + `auto_now`
//!   calls (separate calls where the source makes separate calls).

// Every handler returns a fully-rendered `Response` by design (the
// intake `parse_body` precedent, which carries the same allow).
#![allow(clippy::result_large_err)]

use axum::extract::Extension;
use axum::extract::Query;
use axum::extract::Request;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::Response;
use axum::Router;
use serde::Serialize;
use uuid::Uuid;

use pidash_services::runner_enroll::queries::catalog_reads;
use pidash_services::runner_enroll::tokens;

use crate::desktop_gate::header_value;
use crate::desktop_gate::PidashAgentDesktopCredential;
use crate::middleware::SessionHandle;
use crate::runner_runs::json_response;
use crate::runner_runs::pool_of;
use crate::runner_runs::server_error;
use crate::state::AppState;
use pidash_compat::csrf_origin::check_origin_and_referer;

use super::data_get;
use super::j_truthy;
use super::now_micros;
use super::or_empty_clean;
use super::or_empty_lossy;
use super::py_strip;
use super::read_request_data;
use super::JVal;

/// `dev-machines/desktop-enroll/` under `/api/v1/runner/`
/// (`runner/urls.py:74-78`).
pub const DESKTOP_ENROLL_PATH: &str = "/api/v1/runner/dev-machines/desktop-enroll/";

// ---------------------------------------------------------------------------
// Error bodies (D13-F7 `handlers/endpoints.golden.json`, key order verbatim)
// ---------------------------------------------------------------------------

/// `{"error": "workspace_slug is required"}` — 400 (`desktop.py:88`).
pub const WORKSPACE_SLUG_REQUIRED_BODY: &str = r#"{"error":"workspace_slug is required"}"#;
/// `{"error": "host_label is required"}` — 400 (`desktop.py:90`).
pub const HOST_LABEL_REQUIRED_BODY: &str = r#"{"error":"host_label is required"}"#;
/// `{"error": "workspace_not_found"}` — 404, same body for a missing
/// workspace and a forbidden one (`desktop.py:102-105`).
pub const WORKSPACE_NOT_FOUND_BODY: &str = r#"{"error":"workspace_not_found"}"#;

/// Exact `IsDesktopSession.message` (`managed_runner/permissions.py:20`):
/// dict messages render as-is (DRF `permission_denied` raises with the dict
/// as `detail`, and the exception handler echoes it), so the wire body is
/// the dict itself. Byte-identical to the merged D-06 twin
/// (`crate::assistant::agent_profile::DESKTOP_DENIED_BODY`, asserted in
/// tests); restated here so this module has no cross-domain code edge.
pub const DESKTOP_DENIED_BODY: &str = "{\"error\":\"desktop_session_required\",\"detail\":\"This endpoint is available to the Open Dash desktop app.\"}";

/// `RunnerProvisioning.DESKTOP_BUNDLED` value (`models.py:204-206`).
/// `RunnerStatus.OFFLINE` value (the sign-out sweep target).
pub const STATUS_OFFLINE: &str = "offline";
/// `RunnerStatus.REVOKED` value (excluded from the sweep).
pub const STATUS_REVOKED: &str = "revoked";

/// An owned path: the listed methods serve from Rust, every other method
/// falls through to Django (the `app_scheduler` precedent). `HEAD` proxies
/// too: Django has no GET here, so Django's own 405 answers (the
/// `agent_profile` token-path precedent).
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
            "OPTIONS" => router.options(crate::edge::proxy),
            "HEAD" => router.head(crate::edge::proxy),
            _ => router.get(crate::edge::proxy),
        };
    }
    router
}

/// Register the desktop-enroll path (POST + DELETE owned). Merged under
/// `RouteGroup::Runner` at the F-10 seam; sibling handler issues extend
/// the merge, keeping both sides.
pub fn routes() -> Router<AppState> {
    use axum::routing::post;
    const OWNED: &[&str] = &["GET", "PUT", "PATCH", "OPTIONS", "HEAD"];
    Router::new().route(
        DESKTOP_ENROLL_PATH,
        owned(
            post(post_desktop_enroll).delete(delete_desktop_enroll),
            OWNED,
        ),
    )
}

// ---------------------------------------------------------------------------
// Version floor (`desktop.py:37-62`, D13-F6 `version_is_allowed`)
// ---------------------------------------------------------------------------

/// `ValueError` inside `_version_is_allowed` (`desktop.py:55`): the digit
/// filter kept a non-decimal numeric. Unhandled in the view → 500.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VersionError;

/// A dotted-version component as an unbounded integer: leading zeros
/// stripped (empty means zero), compared by length then lexically — Python
/// ints are unbounded, so no fixed width is faithful.
#[derive(Debug, Clone, PartialEq, Eq)]
struct NormInt(String);

impl NormInt {
    fn new(digits: &str) -> Self {
        let trimmed = digits.trim_start_matches('0');
        Self(if trimmed.is_empty() {
            "0".to_owned()
        } else {
            trimmed.to_owned()
        })
    }
}

impl PartialOrd for NormInt {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for NormInt {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.0
            .len()
            .cmp(&other.0.len())
            .then_with(|| self.0.cmp(&other.0))
    }
}

/// Whether Python's `int()` would accept the filtered digit run: ASCII
/// digits only. A non-ASCII numeric (`²`, `½`, but also `٢`) fails here —
/// `QUIRK-version-500` for the former (Python raises too), a documented
/// over-approximation for non-ASCII decimals (Python compares them).
fn all_ascii_digits(digits: &str) -> bool {
    digits.bytes().all(|b| b.is_ascii_digit())
}

/// `parse` (`desktop.py:49-56`): per-`.`-chunk digit filter + tuple, or
/// `None` when a chunk keeps no digits. `Err(VersionError)` is the source's
/// `ValueError` → 500.
fn parse_version(value: &str) -> Result<Option<Vec<NormInt>>, VersionError> {
    let mut parts = Vec::new();
    // `(value or "").strip().split(".")` — the caller passes `""` for a
    // missing value; `"".split('.')` yields one empty chunk in both
    // languages, which keeps no digits and returns `None`.
    for chunk in py_strip(value).split('.') {
        let mut digits = String::new();
        let mut non_ascii_numeric = false;
        for ch in chunk.chars() {
            if ch.is_ascii_digit() {
                digits.push(ch);
            } else if ch.is_numeric() && !ch.is_alphabetic() {
                // Python `str.isdigit()` (≈ `Nd` + `No`): kept by the
                // filter, then rejected by `int()` unless decimal. The
                // `!is_alphabetic` arm drops letter-numbers (`Ⅷ`):
                // Python filters those too (`isdigit()` is false).
                non_ascii_numeric = true;
            }
            // Anything else is not a digit in either language: skipped.
        }
        if non_ascii_numeric || !digits.is_empty() && !all_ascii_digits(&digits) {
            return Err(VersionError);
        }
        if digits.is_empty() {
            return Ok(None);
        }
        parts.push(NormInt::new(&digits));
    }
    if parts.is_empty() {
        return Ok(None);
    }
    Ok(Some(parts))
}

/// `_version_is_allowed` (`desktop.py:37-62`): blank floor allows;
/// unparseable floor *or* reported allows (fail-open); otherwise the
/// reported tuple must be `>=` the floor tuple (dotted integers, so
/// `0.10.0` sorts above `0.9.0`). `Err(VersionError)` is the source's `ValueError`
/// → 500 (`QUIRK-version-500`).
pub fn version_is_allowed(floor: &str, reported: &str) -> Result<bool, VersionError> {
    // `(settings.DESKTOP_MIN_VERSION_FOR_MANAGED_RUNNER or "").strip()` —
    // the settings layer already applies the `or ""` (empty default).
    if py_strip(floor).is_empty() {
        return Ok(true);
    }
    let wanted = parse_version(floor)?;
    let got = parse_version(reported)?;
    match (wanted, got) {
        (Some(wanted), Some(got)) => Ok(got >= wanted),
        _ => Ok(true),
    }
}

/// The 409 body (`desktop.py:92-100`): `error` before `error_description`,
/// the floor interpolated *raw* from settings (unstripped, `:96`).
#[derive(Serialize)]
struct UpdateRequiredBody<'a> {
    error: &'a str,
    error_description: String,
}

fn update_required_body(floor: &str) -> String {
    serde_json::to_string(&UpdateRequiredBody {
        error: "desktop_update_required",
        error_description: format!("Open Dash Desktop {floor} or newer is required."),
    })
    .expect("json body")
}

// ---------------------------------------------------------------------------
// Preamble (session → desktop marker; DRF runs auth before permissions)
// ---------------------------------------------------------------------------

/// Session → `(pool, user_id, desktop)`: anonymous answers the DRF
/// `NotAuthenticated` 401, pool failures the JSON 500. The desktop flag is
/// borrowed from the session snapshot before `extension` moves into auth.
async fn desktop_actor(
    state: &AppState,
    extension: Option<Extension<SessionHandle>>,
    headers: &axum::http::HeaderMap,
) -> Result<(sqlx::PgPool, Uuid, bool), Response> {
    let desktop = is_desktop_from_extension(&extension, headers, state);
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
    Ok((pool, actor.id, desktop))
}

/// Whether the request passes the installed desktop gate: the caller
/// extracts the session dict plus the raw auth headers into a
/// [`PidashAgentDesktopCredential`] and the state's gate decides
/// ([`AppState::is_desktop_request`]). The CE gate reads only the
/// session marker (a missing snapshot, a missing key, or a non-string
/// value is not a desktop — the broad `except` in `request_is_desktop`
/// fails closed); the overlay's gate reads only the headers, so it
/// answers even without a session.
fn is_desktop_from_extension(
    extension: &Option<Extension<SessionHandle>>,
    headers: &axum::http::HeaderMap,
    state: &AppState,
) -> bool {
    let session = extension.as_ref().map(|handle| handle.snapshot().to_json());
    let credential = PidashAgentDesktopCredential {
        session: session.as_ref(),
        authorization: header_value(headers, axum::http::header::AUTHORIZATION),
        cookie: header_value(headers, axum::http::header::COOKIE),
    };
    state.is_desktop_request(&credential)
}

/// The desktop-only denial: 403 with the exact `IsDesktopSession`
/// message body.
fn desktop_denied() -> Response {
    json_response(StatusCode::FORBIDDEN, DESKTOP_DENIED_BODY.to_owned())
}

// ---------------------------------------------------------------------------
// CSRF (DRF `SessionAuthentication.enforce_csrf`, PIDESKAPP-230)
// ---------------------------------------------------------------------------
//
// `DesktopEnrollEndpoint` keeps DRF's default `SessionAuthentication`
// (unlike the `BaseSessionAuthentication` siblings), so `authenticate`
// runs `enforce_csrf` for every *authenticated* unsafe request before the
// `IsDesktopSession` permission: anonymous callers answer 401 first and
// never reach this gate. This ports `django/middleware/csrf.py` (Django
// 4.2.30) exactly like `prompting`'s gate does — same phase order, same
// reason strings, same 403 `{"detail": "CSRF Failed: ..."}` body —
// collapsed to a single call because this endpoint never serves forms:
// non-JSON bodies proxy to Django (`read_request_data`), which checks
// their `csrfmiddlewaretoken` itself, so the request token here only ever
// comes from the `X-CSRFToken` header (the `prompting` PUT/DELETE shape).

/// `CSRF_SECRET_LENGTH` (`csrf.py:43`): the unmasked secret is 32 chars.
const CSRF_SECRET_LENGTH: usize = 32;
/// `CSRF_TOKEN_LENGTH` (`csrf.py:44`): a masked token is 64 chars.
const CSRF_TOKEN_LENGTH: usize = 64;
/// `CSRF_ALLOWED_CHARS` (`csrf.py:45`).
const CSRF_ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";

/// Run the CSRF gate for an authenticated unsafe request, returning the
/// DRF 403 rejection reason. `uri_scheme` is `uri.scheme_str()`.
fn check_csrf(
    state: &AppState,
    uri_scheme: Option<&str>,
    headers: &axum::http::HeaderMap,
    method: &str,
) -> Result<(), String> {
    check_csrf_cookie(state, uri_scheme, headers, method)?;
    check_csrf_token(headers)
}

/// `CsrfViewMiddleware.process_request` + the cookie half of
/// `process_view`/`_check_token`: Origin/Referer, then the `csrftoken`
/// cookie's presence and format. Runs before any body read.
fn check_csrf_cookie(
    state: &AppState,
    uri_scheme: Option<&str>,
    headers: &axum::http::HeaderMap,
    method: &str,
) -> Result<(), String> {
    let settings = state.settings();
    let secure = request_is_secure(uri_scheme, headers, settings.secure_proxy_ssl_header);
    enforce_csrf_cookie(
        &settings.csrf_trusted_origins,
        settings.session.cookie_domain.as_deref(),
        secure,
        headers,
        method,
    )
}

/// The request-token half of `_check_token`: the `X-CSRFToken` header
/// (form bodies proxy to Django, so there is no `csrfmiddlewaretoken`
/// field to consult here).
fn check_csrf_token(headers: &axum::http::HeaderMap) -> Result<(), String> {
    enforce_csrf_token(headers)
}

/// The DRF 403 `{"detail": "CSRF Failed: ..."}` shape
/// (`SessionAuthentication.enforce_csrf` via the exception handler).
fn csrf_failed(reason: String) -> Response {
    json_response(
        StatusCode::FORBIDDEN,
        format!(
            "{{\"detail\":{}}}",
            serde_json::to_string(&format!("CSRF Failed: {reason}")).expect("json string")
        ),
    )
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

/// `_check_token`'s non-cookie token lookup and comparison.
fn enforce_csrf_token(headers: &axum::http::HeaderMap) -> Result<(), String> {
    let secret = csrf_secret_from_headers(headers)?;
    let (request_token, source) = csrf_request_token(headers)?;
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

/// The request token: the `X-CSRFToken` header (form bodies proxy to
/// Django, so the POST `csrfmiddlewaretoken` field never applies here).
/// The source renders into the failure message via `_bad_token_message`
/// (`'X-Csrftoken'` is `parse_header_name` + `.title()` of
/// `HTTP_X_CSRFTOKEN`).
fn csrf_request_token(headers: &axum::http::HeaderMap) -> Result<(String, &'static str), String> {
    const SOURCE: &str = "the 'X-Csrftoken' HTTP header";
    match headers
        .get("x-csrftoken")
        .and_then(|value| value.to_str().ok())
    {
        None => Err("CSRF token missing.".to_owned()),
        Some(token) => check_csrf_format(token)
            .map(|()| (token.to_owned(), SOURCE))
            .map_err(|reason| format!("CSRF token from {SOURCE} {reason}.")),
    }
}

// ---------------------------------------------------------------------------
// Own SQL (statements the queries layer did not cover)
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// POST (`desktop.py:80-166`)
// ---------------------------------------------------------------------------

/// The 201 body (`desktop.py:157-166`), key order verbatim.
#[derive(Serialize)]
struct EnrollBody<'a> {
    dev_machine_id: String,
    machine_token: &'a str,
    workspace_slug: &'a str,
    managed_runner_enabled: bool,
    graceful_stop_seconds: i64,
}

async fn post_desktop_enroll(
    State(state): State<AppState>,
    extension: Option<Extension<SessionHandle>>,
    uri: axum::http::Uri,
    req: Request,
) -> Response {
    let floor = state.settings().pidash_agent.desktop_min_version.clone();
    let managed_enabled = state.settings().pidash_agent.enabled;
    let graceful_stop_secs = state.settings().pidash_agent.graceful_stop_secs;
    let secret_key = state.settings().secret_key.clone();
    // Cloned before `req` moves into the body read: the gate and the
    // preamble both inspect the headers.
    let headers = req.headers().clone();
    let scheme = uri.scheme_str().map(str::to_owned);

    let (pool, user_id, desktop) = match desktop_actor(&state, extension, &headers).await {
        Ok(preamble) => preamble,
        Err(denial) => return denial,
    };
    // DRF `SessionAuthentication.authenticate` runs `enforce_csrf` before
    // the `IsDesktopSession` permission, so a token-less request answers
    // the 403 `CSRF Failed` here instead of the desktop denial.
    if let Err(reason) = check_csrf(&state, scheme.as_deref(), &headers, "POST") {
        return csrf_failed(reason);
    }
    if !desktop {
        return desktop_denied();
    }
    let data = match read_request_data(&state, req).await {
        Ok(data) => data,
        Err(failure) => return failure,
    };
    // `:83-85`, in source order (the first bad `.strip()` wins its 500):
    // `(request.data.get(…) or "").strip()[:N]`.
    let workspace_raw = match data_get(&data, "workspace_slug") {
        Ok(raw) => raw,
        Err(failure) => return failure,
    };
    let host_raw = match data_get(&data, "host_label") {
        Ok(raw) => raw,
        Err(failure) => return failure,
    };
    let version_raw = match data_get(&data, "app_version") {
        Ok(raw) => raw,
        Err(failure) => return failure,
    };
    let fingerprint_raw = match data_get(&data, "machine_fingerprint") {
        Ok(raw) => raw,
        Err(failure) => return failure,
    };
    let dev_machine_id_raw = match data_get(&data, "dev_machine_id") {
        Ok(raw) => raw,
        Err(failure) => return failure,
    };
    let workspace_slug = match or_empty_lossy(workspace_raw) {
        Ok(slug) => slug,
        Err(failure) => return failure,
    };
    let host_label =
        match or_empty_lossy(host_raw).map(|host| catalog_reads::truncate_chars(&host, 255)) {
            Ok(host) => host,
            Err(failure) => return failure,
        };
    let app_version = match or_empty_lossy(version_raw)
        .map(|version| catalog_reads::truncate_chars(&version, 32))
    {
        Ok(version) => version,
        Err(failure) => return failure,
    };
    let machine_fingerprint = match fingerprint_raw {
        None | Some(JVal::Null) => String::new(),
        Some(JVal::Str(text)) => {
            match pidash_services::runner_enroll::machine_identity::parse_machine_fingerprint(Some(
                &text.to_lossy_string(),
            )) {
                Ok(fp) => fp,
                Err(_) => {
                    return json_response(
                        StatusCode::BAD_REQUEST,
                        r#"{"error":"invalid_machine_fingerprint"}"#.to_owned(),
                    );
                }
            }
        }
        Some(_) => {
            return json_response(
                StatusCode::BAD_REQUEST,
                r#"{"error":"invalid_machine_fingerprint"}"#.to_owned(),
            );
        }
    };
    let requested_dev_machine_id = match dev_machine_id_raw {
        None | Some(JVal::Null) => None,
        Some(JVal::Str(text)) => {
            let trimmed = py_strip(&text.to_lossy_string()).to_owned();
            if trimmed.is_empty() {
                None
            } else {
                match trimmed.parse::<Uuid>() {
                    Ok(id) => Some(id),
                    Err(_) => {
                        return json_response(
                            StatusCode::BAD_REQUEST,
                            r#"{"error":"invalid_dev_machine_id"}"#.to_owned(),
                        );
                    }
                }
            }
        }
        Some(_) => {
            return json_response(
                StatusCode::BAD_REQUEST,
                r#"{"error":"invalid_dev_machine_id"}"#.to_owned(),
            );
        }
    };

    if workspace_slug.is_empty() {
        return json_response(
            StatusCode::BAD_REQUEST,
            WORKSPACE_SLUG_REQUIRED_BODY.to_owned(),
        );
    }
    if host_label.is_empty() {
        return json_response(StatusCode::BAD_REQUEST, HOST_LABEL_REQUIRED_BODY.to_owned());
    }
    match version_is_allowed(&floor, &app_version) {
        Ok(true) => {}
        Ok(false) => {
            return json_response(StatusCode::CONFLICT, update_required_body(&floor));
        }
        Err(VersionError) => return server_error(),
    }

    // Same 404 for "no such workspace" and "not yours" (`:103`).
    // Surrogate-cleanliness is enforced at the bind, after the pure
    // guards above, so the 409 still wins over the 500.
    let workspace_slug = match or_empty_clean(workspace_raw) {
        Ok(slug) => slug,
        Err(failure) => return failure,
    };
    let db = pidash_db::pool::sea_orm_connection(&pool);
    let workspace = match catalog_reads::workspace_by_slug(&db, &workspace_slug).await {
        Ok(row) => row,
        Err(_) => return server_error(),
    };
    let Some((workspace_id, slug)) = workspace else {
        return json_response(StatusCode::NOT_FOUND, WORKSPACE_NOT_FOUND_BODY.to_owned());
    };
    let member = match catalog_reads::is_active_workspace_member(&db, user_id, workspace_id).await {
        Ok(member) => member,
        Err(_) => return server_error(),
    };
    if !member {
        return json_response(StatusCode::NOT_FOUND, WORKSPACE_NOT_FOUND_BODY.to_owned());
    }

    // K1 + K2 inside one transaction (`:107-149`). When `machine_fingerprint`
    // or `dev_machine_id` is supplied, route through the shared hardware
    // identity resolver (OPENDASH-516); legacy desktop builds without either
    // keep the historical K1 bundled-machine lookup.
    let host_label =
        match or_empty_clean(host_raw).map(|host| catalog_reads::truncate_chars(&host, 255)) {
            Ok(host) => host,
            Err(failure) => return failure,
        };
    let use_shared_resolver = !machine_fingerprint.is_empty() || requested_dev_machine_id.is_some();
    let system_actor = if use_shared_resolver {
        match pidash_services::domain::identity::agent_system_user_id(&pool).await {
            Ok(actor) => Some(actor),
            Err(_) => return server_error(),
        }
    } else {
        None
    };
    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(_) => return server_error(),
    };
    let mut merge_outcomes = Vec::new();
    // K1 lookup / shared resolver on the transaction.
    let dev_machine_id = if use_shared_resolver {
        use pidash_services::runner_enroll::machine_identity::{
            resolve_dev_machine, ResolveError, ResolveMachineInput,
        };
        match resolve_dev_machine(
            &mut tx,
            &ResolveMachineInput {
                user_id,
                dev_machine_id: requested_dev_machine_id,
                host_label: &host_label,
                fingerprint: &machine_fingerprint,
                provisioning: Some(
                    pidash_db::runner_enroll::columns::enums::RUNNER_PROVISIONING_DESKTOP_BUNDLED,
                ),
                actor_id: system_actor.expect("resolved above"),
                now: now_micros(),
            },
        )
        .await
        {
            Ok(Some(resolved)) => {
                merge_outcomes = resolved.merge_outcomes;
                resolved.machine.id
            }
            Ok(None) => return server_error(),
            Err(ResolveError::Ownership) => {
                return json_response(
                    StatusCode::NOT_FOUND,
                    r#"{"error":"dev_machine_not_found"}"#.to_owned(),
                );
            }
            Err(ResolveError::Db(_)) => return server_error(),
        }
    } else {
        let conn = pidash_db::orm_tx::TxConn::new(&mut tx);
        let found = match catalog_reads::bundled_machine_for_update(
            &conn,
            &host_label,
            workspace_id,
            user_id,
            pidash_db::runner_enroll::columns::enums::RUNNER_PROVISIONING_DESKTOP_BUNDLED,
        )
        .await
        {
            Ok(found) => found,
            Err(_) => return server_error(),
        };
        match found {
            Some(id) => {
                // Touch (`:128-130`).
                if catalog_reads::touch_dev_machine(&conn, id, now_micros())
                    .await
                    .is_err()
                {
                    return server_error();
                }
                id
            }
            None => {
                // Insert (`:121-127`).
                let id = Uuid::new_v4();
                if catalog_reads::insert_dev_machine(
                    &conn,
                    id,
                    user_id,
                    &host_label,
                    pidash_db::runner_enroll::columns::enums::RUNNER_PROVISIONING_DESKTOP_BUNDLED,
                    now_micros(),
                )
                .await
                .is_err()
                {
                    return server_error();
                }
                id
            }
        }
    };

    // K2 rotate (`:134-138`): `$1` revoked_at, `$2` machine, `$3` workspace.
    if pidash_services::domain::tokens::revoke_tokens_for_machine_in_workspace(
        &pidash_db::orm_tx::TxConn::new(&mut tx),
        dev_machine_id,
        workspace_id,
        now_micros(),
    )
    .await
    .is_err()
    {
        return server_error();
    }
    let minted = tokens::mint_machine_token(&secret_key);
    // K2 mint (`:139-149`): `$1..$12` in column order.
    let token_label = catalog_reads::desktop_token_label(&host_label);
    if pidash_services::domain::tokens::insert_machine_token(
        &pidash_db::orm_tx::TxConn::new(&mut tx),
        &pidash_services::domain::tokens::NewMachineToken {
            id: Uuid::new_v4(),
            user_id,
            dev_machine_id: Some(dev_machine_id),
            workspace_id,
            host_label: host_label.clone(),
            token_hash: minted.hashed.clone(),
            token_fingerprint: minted.fingerprint.clone(),
            label: token_label,
            is_service: true,
            created_at: now_micros(),
        },
    )
    .await
    .is_err()
    {
        return server_error();
    }
    if tx.commit().await.is_err() {
        return server_error();
    }
    super::machine_identity::fire_merge_outcomes(&pool, &state, user_id, &merge_outcomes).await;

    tracing::info!(
        user_id = %user_id,
        dev_machine = %dev_machine_id,
        workspace = %workspace_id,
        "managed_runner.enrolled"
    );
    let body = serde_json::to_string(&EnrollBody {
        dev_machine_id: dev_machine_id.to_string(),
        machine_token: &minted.raw,
        workspace_slug: &slug,
        managed_runner_enabled: managed_enabled,
        graceful_stop_seconds: graceful_stop_secs,
    })
    .expect("json body");
    json_response(StatusCode::CREATED, body)
}

// ---------------------------------------------------------------------------
// DELETE (`desktop.py:168-194`)
// ---------------------------------------------------------------------------

/// `host_label` for the sign-out select (`desktop.py:169`):
/// `(request.data.get("host_label") or request.query_params.get("host_label")
/// or "").strip()[:255]` — the `or` applies to the RAW body value, so a
/// whitespace-only body label selects the body (stripping to "all machines")
/// rather than falling through to the query
/// (`QUIRK-delete-body-or`). Non-dict bodies 500 on `.get` before the
/// query is ever read.
fn delete_host_label(data: &JVal, params: &crate::license::QueryMap) -> Result<String, Response> {
    let raw = data_get(data, "host_label")?;
    let selected = match raw {
        Some(value) if j_truthy(value) => match value {
            JVal::Str(text) => text.to_lossy_string(),
            JVal::Null | JVal::Bool(_) | JVal::Num(_) | JVal::Array(_) | JVal::Object(_) => {
                return Err(server_error());
            }
        },
        _ => crate::license::query_last(params, "host_label").unwrap_or_default(),
    };
    Ok(catalog_reads::truncate_chars(py_strip(&selected), 255))
}

async fn delete_desktop_enroll(
    State(state): State<AppState>,
    extension: Option<Extension<SessionHandle>>,
    Query(params): Query<crate::license::QueryMap>,
    uri: axum::http::Uri,
    req: Request,
) -> Response {
    // Cloned before `req` moves into the body read: the gate and the
    // preamble both inspect the headers.
    let headers = req.headers().clone();
    let scheme = uri.scheme_str().map(str::to_owned);
    let (pool, user_id, desktop) = match desktop_actor(&state, extension, &headers).await {
        Ok(preamble) => preamble,
        Err(denial) => return denial,
    };
    // Same `authenticate` → `enforce_csrf` order as POST: a token-less
    // request answers the 403 `CSRF Failed` before the desktop denial.
    if let Err(reason) = check_csrf(&state, scheme.as_deref(), &headers, "DELETE") {
        return csrf_failed(reason);
    }
    if !desktop {
        return desktop_denied();
    }
    let data = match read_request_data(&state, req).await {
        Ok(data) => data,
        Err(failure) => return failure,
    };
    let host_label = match delete_host_label(&data, &params) {
        Ok(host) => host,
        Err(failure) => return failure,
    };
    // The empty selection short-circuits to 204 with no transaction
    // (`:179-180`).
    let db = pidash_db::pool::sea_orm_connection(&pool);
    let machine_ids: Vec<Uuid> = if host_label.is_empty() {
        match catalog_reads::bundled_machine_ids(
            &db,
            user_id,
            pidash_db::runner_enroll::columns::enums::RUNNER_PROVISIONING_DESKTOP_BUNDLED,
            None,
        )
        .await
        {
            Ok(ids) => ids,
            Err(_) => return server_error(),
        }
    } else {
        // A surrogate-carrying body label 500s at the bind (Django's
        // `UnicodeEncodeError`); the query spelling is always clean.
        let body_raw = match data_get(&data, "host_label") {
            Ok(raw) => raw,
            Err(failure) => return failure,
        };
        if matches!(body_raw, Some(value) if j_truthy(value)) {
            match or_empty_clean(body_raw) {
                Ok(_) => {}
                Err(failure) => return failure,
            }
        }
        match catalog_reads::bundled_machine_ids(
            &db,
            user_id,
            pidash_db::runner_enroll::columns::enums::RUNNER_PROVISIONING_DESKTOP_BUNDLED,
            Some(&host_label),
        )
        .await
        {
            Ok(ids) => ids,
            Err(_) => return server_error(),
        }
    };
    if machine_ids.is_empty() {
        return json_response(StatusCode::NO_CONTENT, String::new());
    }

    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(_) => return server_error(),
    };
    // `$1` revoked_at, `$2..` machine ids in list order.
    if pidash_services::domain::tokens::revoke_tokens_for_dev_machines(
        &pidash_db::orm_tx::TxConn::new(&mut tx),
        &machine_ids,
        now_micros(),
    )
    .await
    .is_err()
    {
        return server_error();
    }
    if catalog_reads::signout_offline_runners(
        &pidash_db::orm_tx::TxConn::new(&mut tx),
        &machine_ids,
        pidash_db::runner_enroll::columns::enums::RUNNER_PROVISIONING_DESKTOP_BUNDLED,
        STATUS_OFFLINE,
        STATUS_REVOKED,
    )
    .await
    .is_err()
    {
        return server_error();
    }
    if tx.commit().await.is_err() {
        return server_error();
    }

    tracing::info!(
        user_id = %user_id,
        machines = machine_ids.len(),
        "managed_runner.removed"
    );
    json_response(StatusCode::NO_CONTENT, String::new())
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE_FLOWS: &str =
        include_str!("../../../../fixtures/runner_enroll/services/flows.golden.json");
    const FIXTURE_ENDPOINTS: &str =
        include_str!("../../../../fixtures/runner_enroll/handlers/endpoints.golden.json");

    /// An overlay-shaped gate: answers from the presented credential
    /// (like the cloud client-claim check) instead of the CE session
    /// dict — including with no session at all.
    struct TokenDesktopGate;

    impl crate::desktop_gate::PidashAgentDesktopRequestGate for TokenDesktopGate {
        fn is_desktop(
            &self,
            credential: &crate::desktop_gate::PidashAgentDesktopCredential,
        ) -> bool {
            matches!(
                credential.authorization,
                Some(header) if header == "Bearer desktop-token"
            )
        }
    }

    fn extension_with(value: &str) -> Option<Extension<SessionHandle>> {
        let mut session = crate::middleware::RequestSession::empty();
        session.set(
            pidash_auth::permissions::desktop::DESKTOP_SESSION_KEY.to_owned(),
            serde_json::json!(value),
        );
        Some(Extension(crate::middleware::SessionHandle::new(session)))
    }

    fn headers_with(authorization: Option<&str>) -> axum::http::HeaderMap {
        let mut headers = axum::http::HeaderMap::new();
        if let Some(value) = authorization {
            headers.insert(
                axum::http::header::AUTHORIZATION,
                axum::http::HeaderValue::from_str(value).expect("header value"),
            );
        }
        headers
    }

    /// The enroll preamble's desktop verdict comes from the state's
    /// gate: the default keeps the CE session-key check byte-identical.
    #[test]
    fn default_state_keeps_the_ce_session_check() {
        let state = AppState::new("test");
        let headers = headers_with(None);
        let desktop = extension_with("desktop");
        assert!(is_desktop_from_extension(&desktop, &headers, &state));
        let browser = extension_with("browser");
        assert!(!is_desktop_from_extension(&browser, &headers, &state));
        // A missing snapshot is not a desktop, and auth headers never
        // sway the CE verdict.
        assert!(!is_desktop_from_extension(&None, &headers, &state));
        let bearer = headers_with(Some("Bearer desktop-token"));
        assert!(!is_desktop_from_extension(&None, &bearer, &state));
        assert!(is_desktop_from_extension(&desktop, &bearer, &state));
    }

    /// An alternate gate implementation flows through to this
    /// endpoint: the overlay shape (a credential with no session)
    /// passes, and a CE desktop session without one does not.
    #[test]
    fn installed_token_gate_flows_through_enroll_guard() {
        let state = AppState::new("test").with_desktop_gate(TokenDesktopGate);
        let bearer = headers_with(Some("Bearer desktop-token"));
        assert!(is_desktop_from_extension(&None, &bearer, &state));
        let desktop = extension_with("desktop");
        assert!(!is_desktop_from_extension(
            &desktop,
            &headers_with(None),
            &state
        ));
        assert!(!is_desktop_from_extension(
            &None,
            &headers_with(Some("Bearer browser-token")),
            &state
        ));
        assert!(!is_desktop_from_extension(
            &None,
            &headers_with(None),
            &state
        ));
    }

    /// D13-F6 `version_is_allowed`: every golden case passes verbatim
    /// (the `reported` strings carry their `(…)` annotations inline —
    /// they parse the same way Python parses them).
    #[test]
    fn version_goldens_match_f6() {
        let fixture: serde_json::Value =
            serde_json::from_str(FIXTURE_FLOWS).expect("flows fixture parses");
        let cases = fixture["version_is_allowed"]["cases"]
            .as_array()
            .expect("cases array");
        assert_eq!(cases.len(), 13, "F6 pins 13 version cases");
        for case in cases {
            let floor = case["floor"].as_str().expect("floor str");
            let reported = case["reported"].as_str().expect("reported str");
            let allowed = case["allowed"].as_bool().expect("allowed bool");
            assert_eq!(
                version_is_allowed(floor, reported),
                Ok(allowed),
                "floor={floor:?} reported={reported:?}"
            );
        }
    }

    /// `_version_is_allowed` edges past the goldens (verified against the
    /// real `parse` semantics): empty chunks fail open, huge ints compare
    /// numerically, non-decimal numerics 500.
    #[test]
    fn version_edges() {
        // Empty/whitespace reports fail open.
        assert_eq!(version_is_allowed("1.2.0", ""), Ok(true));
        assert_eq!(version_is_allowed("1.2.0", "   "), Ok(true));
        // Empty chunks fail open (`1..2`, `.1`, `1.`).
        assert_eq!(version_is_allowed("1.2.0", "1..2"), Ok(true));
        assert_eq!(version_is_allowed("0.0.1", ".1"), Ok(true));
        assert_eq!(version_is_allowed("0.0.1", "1."), Ok(true));
        // Unbounded components compare numerically, not lexically.
        assert_eq!(
            version_is_allowed("9.9.9", "99999999999999999999999.0.0"),
            Ok(true)
        );
        assert_eq!(
            version_is_allowed("99999999999999999999999.0.0", "9.9.9"),
            Ok(false)
        );
        // Leading zeros are insignificant.
        assert_eq!(version_is_allowed("1.2.0", "01.02.00"), Ok(true));
        // `²` is `isdigit()` but not `int()` → `ValueError` → 500.
        assert_eq!(version_is_allowed("1.2.0", "².0"), Err(VersionError));
        assert_eq!(version_is_allowed("².0", "1.2.0"), Err(VersionError));
        // Letter-numbers (`Ⅷ`) are filtered like Python filters them.
        assert_eq!(version_is_allowed("1.2.0", "Ⅷ.0.0"), Ok(true));
        // Exact equality allows.
        assert_eq!(version_is_allowed("1.2.0", "1.2.0"), Ok(true));
        // Shorter floor tuple still compares (`(1,2,0) >= (1,2)`).
        assert_eq!(version_is_allowed("1.2", "1.2.0"), Ok(true));
        assert_eq!(version_is_allowed("1.2.1", "1.2"), Ok(false));
        // Floor whitespace is stripped for the gate but the 409
        // interpolates it raw (see below).
        assert_eq!(version_is_allowed("  1.2.0  ", "1.2.0"), Ok(true));
    }

    /// The 403 denial body is byte-identical to the merged D-06 twin and
    /// to the lowercase-`detail` source dict (the key case is asserted
    /// here precisely because it is easy to misread).
    #[test]
    fn denied_body_matches_source_and_precedent() {
        assert_eq!(
            DESKTOP_DENIED_BODY,
            crate::assistant::agent_profile::DESKTOP_DENIED_BODY
        );
        let parsed: serde_json::Value =
            serde_json::from_str(DESKTOP_DENIED_BODY).expect("denial parses");
        assert_eq!(parsed["error"], "desktop_session_required");
        assert_eq!(
            parsed["detail"],
            "This endpoint is available to the Open Dash desktop app."
        );
        assert!(parsed.get("Detail").is_none(), "lowercase key only");
        assert_eq!(
            DESKTOP_DENIED_BODY,
            "{\"error\":\"desktop_session_required\",\"detail\":\"This endpoint is available to the Open Dash desktop app.\"}"
        );
    }

    /// D13-F7 desktop errors: the 400s and the 404 match the golden
    /// bodies; the 409 matches with the floor interpolated.
    #[test]
    fn f7_desktop_errors_match_consts() {
        let fixture: serde_json::Value =
            serde_json::from_str(FIXTURE_ENDPOINTS).expect("endpoints fixture parses");
        let endpoint = &fixture["daemon"]["POST_desktop_enroll"];
        assert_eq!(
            endpoint["route"],
            "POST /api/v1/runner/dev-machines/desktop-enroll/"
        );
        let errors = endpoint["errors"].as_array().expect("errors array");
        assert_eq!(errors.len(), 4);
        assert_eq!(errors[0]["status"], 400);
        assert_eq!(
            serde_json::to_string(&errors[0]["body"]).expect("json"),
            WORKSPACE_SLUG_REQUIRED_BODY
        );
        assert_eq!(errors[1]["status"], 400);
        assert_eq!(
            serde_json::to_string(&errors[1]["body"]).expect("json"),
            HOST_LABEL_REQUIRED_BODY
        );
        assert_eq!(errors[2]["status"], 409);
        assert_eq!(errors[2]["body"]["error"], "desktop_update_required");
        // The golden spells the floor as `<floor>`; the port
        // interpolates the raw settings value in that position.
        let rendered: serde_json::Value =
            serde_json::from_str(&update_required_body("0.5.0")).expect("409 parses");
        assert_eq!(rendered["error"], errors[2]["body"]["error"]);
        assert_eq!(
            rendered["error_description"],
            "Open Dash Desktop 0.5.0 or newer is required."
        );
        assert_eq!(errors[3]["status"], 404);
        assert_eq!(
            serde_json::to_string(&errors[3]["body"]).expect("json"),
            WORKSPACE_NOT_FOUND_BODY
        );
        let delete = &fixture["daemon"]["DELETE_desktop_enroll"];
        assert_eq!(
            delete["route"],
            "DELETE /api/v1/runner/dev-machines/desktop-enroll/"
        );
        assert!(delete["ok"].as_str().expect("ok str").starts_with("204"));
    }

    /// The 409 interpolates the floor RAW (unstripped, `:96`) and stays
    /// valid compact JSON with `error` first.
    #[test]
    fn update_required_interpolates_raw_floor() {
        let body = update_required_body("  0.5.0\"quoted\"  ");
        assert_eq!(
            body,
            "{\"error\":\"desktop_update_required\",\"error_description\":\"Open Dash Desktop   0.5.0\\\"quoted\\\"   or newer is required.\"}"
        );
    }

    /// The 201 body keeps the source key order.
    #[test]
    fn enroll_body_key_order() {
        let body = serde_json::to_string(&EnrollBody {
            dev_machine_id: "00000000-0000-0000-0000-000000000000".to_owned(),
            machine_token: "mt_raw",
            workspace_slug: "ws",
            managed_runner_enabled: true,
            graceful_stop_seconds: 30,
        })
        .expect("json");
        assert_eq!(
            body,
            "{\"dev_machine_id\":\"00000000-0000-0000-0000-000000000000\",\"machine_token\":\"mt_raw\",\"workspace_slug\":\"ws\",\"managed_runner_enabled\":true,\"graceful_stop_seconds\":30}"
        );
    }

    fn query_map(pairs: &[(&str, &str)]) -> crate::license::QueryMap {
        use crate::license::OneOrMany;
        pairs
            .iter()
            .map(|(key, value)| ((*key).to_owned(), OneOrMany::One((*value).to_owned())))
            .collect()
    }

    fn parse_body(json: &str) -> JVal {
        crate::v1_cycles_modules::json::parse_request_bytes(json.as_bytes())
            .expect("test json parses")
    }

    /// `QUIRK-delete-body-or`: the raw body value wins over the query
    /// param even when it strips to empty; only a *falsy* body value
    /// falls through.
    #[test]
    fn delete_host_label_body_or_query() {
        let params = query_map(&[("host_label", "from-query")]);
        // Body label wins.
        assert_eq!(
            delete_host_label(&parse_body(r#"{"host_label": "from-body"}"#), &params)
                .expect("body wins"),
            "from-body"
        );
        // Whitespace-only body strips to "" — and does NOT fall through
        // to the query (the `or` ran before the strip).
        assert_eq!(
            delete_host_label(&parse_body(r#"{"host_label": "   "}"#), &params)
                .expect("body selected"),
            ""
        );
        // Falsy body values fall through to the query.
        assert_eq!(
            delete_host_label(&parse_body(r#"{"host_label": ""}"#), &params).expect("query"),
            "from-query"
        );
        assert_eq!(
            delete_host_label(&parse_body(r#"{}"#), &params).expect("query"),
            "from-query"
        );
        assert_eq!(
            delete_host_label(&parse_body(r#"{"host_label": null}"#), &params).expect("query"),
            "from-query"
        );
        // Neither → "" (all machines).
        assert_eq!(
            delete_host_label(&parse_body(r#"{}"#), &query_map(&[])).expect("empty"),
            ""
        );
        // Truncation applies after the strip.
        let long = "h".repeat(300);
        assert_eq!(
            delete_host_label(
                &parse_body(&format!(r#"{{"host_label": "  {long}  "}}"#)),
                &query_map(&[])
            )
            .expect("truncated")
            .len(),
            255
        );
    }

    /// Non-dict DELETE bodies 500 on `.get` before the query is read.
    #[test]
    fn delete_host_label_non_dict_500s() {
        let params = query_map(&[("host_label", "from-query")]);
        for raw in ["[1]", "\"s\"", "1", "true", "null"] {
            let response = delete_host_label(&parse_body(raw), &params).expect_err("500s");
            assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
        }
        // Truthy non-string labels 500 on `.strip()`.
        let response =
            delete_host_label(&parse_body(r#"{"host_label": 123}"#), &params).expect_err("500s");
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    }

    /// PIDESKAPP-230: the gate mirrors DRF `SessionAuthentication` — a
    /// token-less unsafe request fails with Django's reason, while a
    /// matching cookie/header pair passes (a 32-char unmasked secret
    /// compares directly, like `_does_token_match`).
    #[test]
    fn csrf_gate_matches_drf_reasons() {
        let state = AppState::new("test");
        let bare = axum::http::HeaderMap::new();
        assert_eq!(
            check_csrf(&state, None, &bare, "POST"),
            Err("CSRF cookie not set.".to_owned())
        );
        assert_eq!(
            check_csrf(&state, None, &bare, "DELETE"),
            Err("CSRF cookie not set.".to_owned())
        );
        // Cookie without a request token: Django's `REASON_CSRF_TOKEN_MISSING`.
        let secret = "abcdefghijklmnopqrstuvwxyz012345";
        assert_eq!(secret.len(), CSRF_SECRET_LENGTH);
        let mut cookie_only = axum::http::HeaderMap::new();
        cookie_only.insert(
            "cookie",
            format!("csrftoken={secret}").parse().expect("cookie value"),
        );
        assert_eq!(
            check_csrf(&state, None, &cookie_only, "POST"),
            Err("CSRF token missing.".to_owned())
        );
        // Matching pair passes for both owned methods.
        let mut paired = cookie_only.clone();
        paired.insert("x-csrftoken", secret.parse().expect("header value"));
        assert_eq!(check_csrf(&state, None, &paired, "POST"), Ok(()));
        assert_eq!(check_csrf(&state, None, &paired, "DELETE"), Ok(()));
        // A wrong request token fails the comparison.
        let mut wrong = cookie_only.clone();
        wrong.insert(
            "x-csrftoken",
            "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"
                .parse()
                .expect("header value"),
        );
        assert_eq!(
            check_csrf(&state, None, &wrong, "POST"),
            Err("CSRF token from the 'X-Csrftoken' HTTP header incorrect.".to_owned())
        );
    }
}

#![forbid(unsafe_code)]

//! Request and API-token logging, mirroring
//! `pi_dash.middleware.logger.RequestLoggerMiddleware` and
//! `APITokenLogMiddleware`.
//!
//! Python reference: `apps/api/pi_dash/middleware/logger.py` and
//! `apps/api/pi_dash/bgtasks/logger_task.py` (`safe_decode_body`,
//! `process_logs`).
//!
//! - `RequestLoggerMiddleware` skips only `GET /` (the health check); every
//!   other request emits `"{method} {full_path} {status}"` on the
//!   `pi_dash.api.request` logger with `path`, `method`, `status_code`,
//!   `duration_ms` (`int(duration * 1000)`, truncating), `remote_addr`,
//!   `user_agent` and `user_id` attached. `remote_addr` is the first
//!   `X-Forwarded-For` entry when present — the split takes index 0 with
//!   no stripping, verbatim — else the connection peer. `user_id` is the
//!   authenticated user's id, or `None` for anonymous requests.
//! - `APITokenLogMiddleware` runs only when the `X-Api-Key` header is
//!   present and non-empty. It records the `log_data` payload (token
//!   identifier, path, method, raw query string, headers rendered as
//!   Python's `str(request.headers)` dict repr, response code, client IP,
//!   user agent) plus the MongoDB extension (`created_at`, `updated_at`,
//!   `created_by`, `updated_by`).
//!
//! NEWPIDASH-231 (DIFF-20, old bug fixed): the Python middleware stored the
//! raw API key as `token_identifier`, the full header dict including
//! `X-Api-Key`, and the full request/response bodies. This port never
//! logs or stores them: `token_identifier` is a truncated SHA-256 hex
//! (see `hash_token_identifier`), sensitive header values render as
//! `[REDACTED]` (see `is_sensitive_header`), and `body`/`response_body`
//! are always `None` — size and content type remain available via the
//! `Content-Length`/`Content-Type` header entries. `safe_decode_body`
//! is retained for parity reference but no longer feeds log records.
//!
//! The Python middleware hands the payload to the `process_logs` Celery
//! task (`.delay()`), whose Mongo/Postgres writes belong to the bgtasks
//! domain port. This layer computes the exact payloads and delivers them to
//! a [`LogSink`]; the shipped [`QueueSink`] both emits them as structured
//! tracing events (via its inner [`TracingSink`]) and enqueues
//! `process_logs` into `rust_job_queue` with the same `(log_data,
//! mongo_log)` kwargs the middleware computed — no second record builder.
//! The enqueue is best-effort: Python swallows logging exceptions via
//! `log_exception`, so a failed enqueue warns and the response stands
//! (contract-test databases have no queue table; the worker creates it at
//! boot). Sinks are infallible by construction — `token` returns `()`,
//! and there is nothing to swallow.

use std::convert::Infallible;
use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Instant;

use axum::body::Body;
use axum::http::{header, Request, Response};
use sha2::{Digest, Sha256};
use tower::{Layer, Service};

/// Logger name for request lines, matching `api_logger`.
pub const REQUEST_LOGGER_TARGET: &str = "pi_dash.api.request";
/// The header gating token logging, verbatim (`request.headers.get` is
/// case-insensitive; so is `HeaderMap`).
pub const API_KEY_HEADER: &str = "x-api-key";
/// Replacement for sensitive header values in log output (NEWPIDASH-231).
pub const REDACTED_HEADER_VALUE: &str = "[REDACTED]";

/// Extension key carrying the authenticated user's id for the loggers.
/// Auth layers insert `Some(id)` once sessions land; absence means
/// anonymous, exactly like `request.user.is_authenticated == False`.
/// Handlers authenticate after the loggers snapshot the request, so the
/// API-key auth resolvers publish through [`publish_logger_user_id`]
/// instead, and the loggers read the published id after the inner
/// service answers — Django reads `request.user` post-view the same way.
#[derive(Debug, Clone)]
pub struct LoggerUserId(pub Option<String>);

tokio::task_local! {
    /// Per-request slot for the authenticated user id, scoped by
    /// [`TokenLogService`] around the inner service (the `replica_scope`
    /// precedent in `opendash_db::pool`: ambient per-task state with no
    /// signature threading). The `Arc` is shared so the read side needs
    /// no borrow of the scoped future.
    static LOGGER_USER_SLOT: std::sync::Arc<std::sync::Mutex<Option<String>>>;
}

/// Publish the authenticated user id for this request's log lines.
///
/// API-key auth resolvers call this with the token owner's id on success;
/// the logging layers stamp it on the `process_logs` payload (and the
/// request line) once the inner service answers. Django sets
/// `request.user` during view authentication and the middlewares read it
/// afterwards — including on denied and failed responses, and including
/// the revoke leg, where the token dies after auth but the stamp keeps
/// the auth-time user. Publishing only on success reproduces exactly
/// that: failed auth leaves the slot empty and the stamps null.
/// Outside a [`TokenLogService`] scope (unit tests driving handlers
/// directly) this is a silent no-op; a poisoned or contended lock degrades
/// to unstamped rather than failing the request.
pub fn publish_logger_user_id(user_id: &str) {
    let _ = LOGGER_USER_SLOT.try_with(|slot| {
        if let Ok(mut guard) = slot.lock() {
            *guard = Some(user_id.to_owned());
        }
    });
}

/// The user id published for this request, if any. `None` outside a
/// [`TokenLogService`] scope or when auth failed or never ran.
fn current_logger_user_id() -> Option<String> {
    LOGGER_USER_SLOT
        .try_with(|slot| slot.lock().ok().and_then(|guard| guard.clone()))
        .ok()
        .flatten()
}

/// One `RequestLoggerMiddleware` line, before rendering.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestLogRecord {
    pub method: String,
    pub path: String,
    pub full_path: String,
    pub status_code: u16,
    pub duration_ms: u64,
    pub remote_addr: Option<String>,
    pub user_agent: String,
    pub user_id: Option<String>,
}

impl RequestLogRecord {
    /// The log message, verbatim:
    /// `f"{method} {full_path} {status_code}"`.
    pub fn message(&self) -> String {
        format!("{} {} {}", self.method, self.full_path, self.status_code)
    }
}

/// One `APITokenLogMiddleware` payload: the Celery `log_data` dict plus the
/// MongoDB extension fields (`created_at`, `updated_at`, `created_by`,
/// `updated_by` as `Option<String>`s; timestamps render as UTC ISO-8601).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApiTokenLogRecord {
    pub token_identifier: String,
    pub path: String,
    pub method: String,
    pub query_params: String,
    pub headers: String,
    pub body: Option<String>,
    pub response_body: Option<String>,
    pub response_code: u16,
    pub ip_address: Option<String>,
    pub user_agent: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub created_by: Option<String>,
    pub updated_by: Option<String>,
}

/// Where log records go. Infallible by construction (see module docs).
/// `token` is async so queue-backed sinks can enqueue `process_logs`
/// before the response goes out — Django's `.delay()` likewise publishes
/// to the broker inside the request cycle, after the view commits.
pub trait LogSink: Clone + Send + Sync + 'static {
    fn request(&self, record: &RequestLogRecord);
    fn token(&self, record: &ApiTokenLogRecord) -> impl Future<Output = ()> + Send;
}

/// The shipped sink: structured tracing events. The request half targets
/// `pi_dash.api.request`, the Python logger name.
#[derive(Debug, Clone, Default)]
pub struct TracingSink;

impl LogSink for TracingSink {
    fn request(&self, record: &RequestLogRecord) {
        tracing::info!(
            target: REQUEST_LOGGER_TARGET,
            path = %record.path,
            method = %record.method,
            status_code = record.status_code,
            duration_ms = record.duration_ms,
            remote_addr = ?record.remote_addr,
            user_agent = %record.user_agent,
            user_id = ?record.user_id,
            "{}",
            record.message(),
        );
    }

    async fn token(&self, record: &ApiTokenLogRecord) {
        // NEWPIDASH-231: `token_identifier` is a hash (never the raw key),
        // `headers` is redacted, and bodies are never emitted to stdout —
        // size/content type remain in the `Content-Length`/`Content-Type`
        // header entries.
        tracing::info!(
            target: REQUEST_LOGGER_TARGET,
            token_identifier = %record.token_identifier,
            path = %record.path,
            method = %record.method,
            query_params = %record.query_params,
            headers = %record.headers,
            response_code = record.response_code,
            ip_address = ?record.ip_address,
            user_agent = ?record.user_agent,
            created_by = ?record.created_by,
            updated_by = ?record.updated_by,
            "api token {} {} {}",
            record.method,
            record.path,
            record.response_code,
        );
    }
}

impl ApiTokenLogRecord {
    /// The Postgres-shaped `log_data` dict (`logger.py:123-134`), keys in
    /// Python insertion order. `None`s stay present as null — Python always
    /// sends every key.
    pub fn log_data(&self) -> serde_json::Map<String, serde_json::Value> {
        let mut map = serde_json::Map::with_capacity(10);
        map.insert(
            "token_identifier".to_string(),
            serde_json::Value::String(self.token_identifier.clone()),
        );
        map.insert(
            "path".to_string(),
            serde_json::Value::String(self.path.clone()),
        );
        map.insert(
            "method".to_string(),
            serde_json::Value::String(self.method.clone()),
        );
        map.insert(
            "query_params".to_string(),
            serde_json::Value::String(self.query_params.clone()),
        );
        map.insert(
            "headers".to_string(),
            serde_json::Value::String(self.headers.clone()),
        );
        map.insert("body".to_string(), opt_str(&self.body));
        map.insert("response_body".to_string(), opt_str(&self.response_body));
        map.insert(
            "response_code".to_string(),
            serde_json::Value::from(self.response_code),
        );
        map.insert("ip_address".to_string(), opt_str(&self.ip_address));
        map.insert("user_agent".to_string(), opt_str(&self.user_agent));
        map
    }

    /// The mongo-shaped doc (`logger.py:141-146`): `log_data` plus the four
    /// extension fields, in Python insertion order.
    pub fn mongo_log(&self) -> serde_json::Map<String, serde_json::Value> {
        let mut map = self.log_data();
        map.insert(
            "created_at".to_string(),
            serde_json::Value::String(self.created_at.clone()),
        );
        map.insert(
            "updated_at".to_string(),
            serde_json::Value::String(self.updated_at.clone()),
        );
        map.insert("created_by".to_string(), opt_str(&self.created_by));
        map.insert("updated_by".to_string(), opt_str(&self.updated_by));
        map
    }

    /// The Celery `.delay(log_data=..., mongo_log=...)` call
    /// (`logger.py:149`) as a queue row: empty args, the two payloads as
    /// kwargs. The task name is the jobs crate's own const, not a copy.
    pub fn process_logs_job(&self) -> opendash_jobs::queue::NewJob {
        let kwargs = serde_json::Value::Object(serde_json::Map::from_iter([
            (
                "log_data".to_string(),
                serde_json::Value::Object(self.log_data()),
            ),
            (
                "mongo_log".to_string(),
                serde_json::Value::Object(self.mongo_log()),
            ),
        ]));
        opendash_jobs::queue::NewJob::new(
            opendash_jobs::tasks_webhooks::PROCESS_LOGS_TASK,
            serde_json::Value::Array(Vec::new()),
            kwargs,
        )
    }
}

fn opt_str(value: &Option<String>) -> serde_json::Value {
    value
        .clone()
        .map(serde_json::Value::String)
        .unwrap_or(serde_json::Value::Null)
}

/// The shipped sink: tracing events plus a best-effort `process_logs`
/// enqueue into `rust_job_queue`. `pool: None` (pool-less states, unit
/// tests) degrades to tracing only. A failed enqueue warns and the
/// response stands — Python's `log_exception` swallow, verbatim.
#[derive(Debug, Clone)]
pub struct QueueSink<S = TracingSink> {
    pool: Option<sqlx::PgPool>,
    inner: S,
}

impl QueueSink<TracingSink> {
    pub fn new(pool: Option<sqlx::PgPool>) -> Self {
        Self {
            pool,
            inner: TracingSink,
        }
    }
}

impl<S> QueueSink<S> {
    pub fn with_inner(pool: Option<sqlx::PgPool>, inner: S) -> Self {
        Self { pool, inner }
    }
}

impl<S: LogSink> LogSink for QueueSink<S> {
    fn request(&self, record: &RequestLogRecord) {
        self.inner.request(record);
    }

    async fn token(&self, record: &ApiTokenLogRecord) {
        self.inner.token(record).await;
        let Some(pool) = self.pool.clone() else {
            return;
        };
        let job = record.process_logs_job();
        if let Err(error) = opendash_jobs::queue::enqueue(&pool, &job).await {
            tracing::warn!(
                target: REQUEST_LOGGER_TARGET,
                %error,
                task = job.task.as_str(),
                "process_logs enqueue failed; response stands",
            );
        }
    }
}

/// Shared knobs for both logging layers.
#[derive(Debug, Clone)]
pub struct LoggingConfig {
    /// Emit request lines at all. Always true in Django; the flag exists
    /// so tests can disable one layer at a time.
    pub enabled: bool,
}

impl LoggingConfig {
    pub fn enabled() -> Self {
        Self { enabled: true }
    }
}

impl Default for LoggingConfig {
    /// Django always logs; the default matches.
    fn default() -> Self {
        Self::enabled()
    }
}

/// Non-reversible `token_identifier` for `APITokenLogRecord`: the first 32
/// hex chars (16 bytes) of `SHA-256(api_key)` (NEWPIDASH-231, DIFF-20).
/// Stable per token, so logs for the same token correlate, but the raw key
/// never appears in stdout or the activity store. The hex digest cannot
/// contain the `mt_` key prefix, so prod-log greps for `mt_` stay clean.
pub fn hash_token_identifier(api_key: &str) -> String {
    let digest = Sha256::digest(api_key.as_bytes());
    let hex = format!("{digest:x}");
    hex[..32].to_string()
}

/// Whether a header carries a credential/secret and its value must never
/// be rendered (NEWPIDASH-231). Fail-closed by meaning: any name whose
/// lowercase form contains a credential marker is sensitive, covering
/// aliases and long/short forms (`X-Api-Key`, `Authorization`,
/// `Proxy-Authorization`, `Cookie`, `Set-Cookie`, `X-CSRFToken`,
/// `X-Session-Id`, `X-Auth-Token`, `X-Access-Token`, `password`, ...).
/// Over-redaction is safe; under-redaction leaks issuable keys.
pub fn is_sensitive_header(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    const MARKERS: &[&str] = &[
        "authorization",
        "cookie",
        "api-key",
        "apikey",
        "token",
        "secret",
        "session",
        "csrf",
        "xsrf",
        "auth",
        "password",
    ];
    MARKERS.iter().any(|marker| lower.contains(marker))
}

/// Render headers as Python's `str(request.headers)` under runserver: a
/// `{Name: 'value'}` dict repr with `Content-Length` first (the wire value,
/// `''` when the wire carries none) and `Content-Type` second (the wire
/// value verbatim, `'text/plain'` when the wire carries none — wsgiref's
/// `Message.get_content_type()` default), then every other header in
/// first-seen order. That is Django's WSGI-environ order: wsgiref's
/// `get_environ` assigns `CONTENT_LENGTH`/`CONTENT_TYPE` before looping the
/// wire headers into `HTTP_*`, and `HttpHeaders` keeps environ order
/// (`UNPREFIXED_HEADERS`, `parse_header_name`). Content headers keep the
/// first wire value verbatim — duplicates take the first and the loop
/// skips them (`if k in env: continue`), so they are never stripped or
/// joined. Every other value is stripped (`v = v.strip()`) and repeats of
/// one name are `,`-joined (`env[k] += ',' + v`), the first occurrence
/// fixing the position. `_`-named headers never render: runserver drops
/// them before building the environ (`basehttp.get_environ`). Names go
/// through Django's title normalization (`HTTP_X_API_KEY` -> `X-Api-Key`,
/// i.e. Python `str.title()` on the hyphenated name); `http::HeaderName`
/// only keeps the lowercase form, so the title-casing is reapplied here
/// (see `django_title`). Values are single-quote-escaped like `repr`.
/// NEWPIDASH-231 (DIFF-20): sensitive header values (see
/// `is_sensitive_header`) render as `[REDACTED]` instead of the wire
/// value, so the repr never carries an issuable key.
pub fn render_headers(headers: &header::HeaderMap) -> String {
    let mut out = String::from("{");
    let mut first = true;
    // `HeaderMap::get` returns the first value, verbatim: wsgiref assigns
    // the content headers before its loop and the loop skips them, so a
    // duplicate takes the first value and no strip applies (the email
    // parser already ate leading OWS after the colon; trailing OWS stays
    // — oracle probe, PIDASHCONV-938). Hyper rejects a second
    // `Content-Length` outright, so there is never more than one.
    let content_length = headers
        .get(header::CONTENT_LENGTH)
        .map(|v| String::from_utf8_lossy(v.as_bytes()).into_owned())
        .unwrap_or_default();
    push_header_pair(&mut out, &mut first, "Content-Length", &content_length);
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .map(|v| String::from_utf8_lossy(v.as_bytes()).into_owned())
        .unwrap_or_else(|| "text/plain".to_string());
    push_header_pair(&mut out, &mut first, "Content-Type", &content_type);
    // First-seen name order; each value stripped, repeats `,`-joined.
    let mut rest: Vec<(String, String)> = Vec::new();
    for (name, value) in headers.iter() {
        if *name == header::CONTENT_LENGTH || *name == header::CONTENT_TYPE {
            continue;
        }
        let raw = name.as_str();
        if raw.contains('_') {
            continue;
        }
        // Values are latin-1 in WSGI, UTF-8-lossy here.
        let value = String::from_utf8_lossy(value.as_bytes());
        let value = value.trim();
        match rest.iter_mut().find(|(n, _)| n == raw) {
            Some((_, joined)) => {
                joined.push(',');
                joined.push_str(value);
            }
            None => rest.push((raw.to_string(), value.to_string())),
        }
    }
    for (name, joined) in &rest {
        // Sensitive values never reach the log: the `[REDACTED]` marker
        // replaces the joined wire values (NEWPIDASH-231, fail-closed).
        let value = if is_sensitive_header(name) {
            REDACTED_HEADER_VALUE
        } else {
            joined.as_str()
        };
        push_header_pair(&mut out, &mut first, &django_title(name), value);
    }
    out.push('}');
    out
}

/// One `'Name': 'value'` entry of the headers dict repr.
fn push_header_pair(out: &mut String, first: &mut bool, name: &str, value: &str) {
    if !*first {
        out.push_str(", ");
    }
    *first = false;
    out.push('\'');
    out.push_str(name);
    out.push_str("': '");
    out.push_str(&python_repr(value));
    out.push('\'');
}

/// Python `str.title()`, restricted to ASCII header names: a cased letter
/// following a non-cased character uppercases, a cased letter following a
/// cased character lowercases, everything else passes through and resets
/// the state. Digits and `-` are not cased, so `x-2fa-trace` becomes
/// `X-2Fa-Trace` exactly like Django's `parse_header_name`.
fn django_title(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut prev_cased = false;
    for c in name.chars() {
        let cased = c.is_ascii_alphabetic();
        if cased && !prev_cased {
            out.extend(c.to_uppercase());
        } else if cased && prev_cased {
            out.extend(c.to_lowercase());
        } else {
            out.push(c);
        }
        prev_cased = cased;
    }
    out
}

/// Python `repr` for a `str`, restricted to what header values need:
/// backslash, single-quote, and control escapes.
fn python_repr(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\'' => out.push_str("\\'"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out
}

/// `safe_decode_body`, verbatim: `None` for `None`/empty, `"[Binary
/// Content]"` for PNG/JPEG/PDF magic, UTF-8 or `"[Could not decode
/// content]"`. Retained for parity reference; log records no longer
/// carry decoded bodies (NEWPIDASH-231, DIFF-20).
pub fn safe_decode_body(content: Option<&[u8]>) -> Option<String> {
    let content = content?;
    if content.is_empty() {
        return None;
    }
    if content.starts_with(b"\x89PNG")
        || content.starts_with(b"\xff\xd8\xff")
        || content.starts_with(b"%PDF")
    {
        return Some("[Binary Content]".to_string());
    }
    match std::str::from_utf8(content) {
        Ok(text) => Some(text.to_string()),
        Err(_) => Some("[Could not decode content]".to_string()),
    }
}

/// `get_client_ip`, verbatim: first `X-Forwarded-For` entry (no strip),
/// else the connection peer.
pub fn client_ip(headers: &header::HeaderMap, peer: Option<String>) -> Option<String> {
    if let Some(forwarded) = headers.get("x-forwarded-for").and_then(|v| v.to_str().ok()) {
        return Some(forwarded.split(',').next().unwrap_or("").to_string());
    }
    peer
}

fn user_agent(headers: &header::HeaderMap, default: &str) -> String {
    headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or(default)
        .to_string()
}

fn logger_user_id(req: &Request<Body>) -> Option<String> {
    req.extensions()
        .get::<LoggerUserId>()
        .and_then(|u| u.0.clone())
}

fn should_log_request(method: &str, path: &str) -> bool {
    // `_should_log_route`: health checks (`GET /`) are not logged.
    !(method == "GET" && path == "/")
}

// ---------------------------------------------------------------------------
// RequestLogger
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct RequestLoggerLayer<K> {
    config: LoggingConfig,
    sink: K,
}

impl<K> RequestLoggerLayer<K> {
    pub fn new(config: LoggingConfig, sink: K) -> Self {
        Self { config, sink }
    }
}

impl<S, K> Layer<S> for RequestLoggerLayer<K>
where
    K: Clone,
{
    type Service = RequestLoggerService<S, K>;

    fn layer(&self, inner: S) -> Self::Service {
        RequestLoggerService {
            inner,
            config: self.config.clone(),
            sink: self.sink.clone(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct RequestLoggerService<S, K> {
    inner: S,
    config: LoggingConfig,
    sink: K,
}

impl<S, K> Service<Request<Body>> for RequestLoggerService<S, K>
where
    S: Service<Request<Body>, Response = Response<Body>, Error = Infallible>
        + Clone
        + Send
        + 'static,
    S::Future: Send + 'static,
    K: LogSink,
{
    type Response = Response<Body>;
    type Error = Infallible;
    type Future = Pin<Box<dyn Future<Output = Result<Response<Body>, Infallible>> + Send>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, req: Request<Body>) -> Self::Future {
        // Stash every log input before the request moves: the logger reads
        // the request, never the response, except for the status code — and
        // the user id, which handlers publish after authenticating (Django
        // reads `request.user` post-view), so the pre-inner extension read
        // is only the fallback.
        let method = req.method().to_string();
        let path = req.uri().path().to_string();
        let full_path = req
            .uri()
            .path_and_query()
            .map(|pq| pq.to_string())
            .unwrap_or_else(|| path.clone());
        let remote_addr = client_ip(req.headers(), peer_addr(&req));
        let agent = user_agent(req.headers(), "");
        let pre_user_id = logger_user_id(&req);
        let log = should_log_request(&method, &path);
        let config = self.config.clone();
        let sink = self.sink.clone();
        let start = Instant::now();
        let mut inner = self.inner.clone();
        std::mem::swap(&mut self.inner, &mut inner);
        Box::pin(async move {
            let response = inner.call(req).await?;
            if config.enabled && log {
                sink.request(&RequestLogRecord {
                    method,
                    path,
                    full_path,
                    status_code: response.status().as_u16(),
                    duration_ms: start.elapsed().as_millis() as u64,
                    remote_addr,
                    user_agent: agent,
                    user_id: current_logger_user_id().or(pre_user_id),
                });
            }
            Ok(response)
        })
    }
}

/// Connection peer from axum's `ConnectInfo`, when the server installs it
/// (`into_make_service_with_connect_info`). Absent under test oneshot,
/// which is the `REMOTE_ADDR`-missing case.
fn peer_addr(req: &Request<Body>) -> Option<String> {
    req.extensions()
        .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
        .map(|info| info.0.ip().to_string())
}

// ---------------------------------------------------------------------------
// APITokenLog
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct TokenLogLayer<K> {
    config: LoggingConfig,
    sink: K,
}

impl<K> TokenLogLayer<K> {
    pub fn new(config: LoggingConfig, sink: K) -> Self {
        Self { config, sink }
    }
}

impl<S, K> Layer<S> for TokenLogLayer<K>
where
    K: Clone,
{
    type Service = TokenLogService<S, K>;

    fn layer(&self, inner: S) -> Self::Service {
        TokenLogService {
            inner,
            config: self.config.clone(),
            sink: self.sink.clone(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct TokenLogService<S, K> {
    inner: S,
    config: LoggingConfig,
    sink: K,
}

/// Current UTC time as ISO-8601 (`timezone.now()` for the mongo
/// extension fields). libc-free civil-from-days arithmetic, no date
/// dependency for one timestamp.
fn utc_now_iso() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let days = secs.div_euclid(86_400);
    let tod = secs.rem_euclid(86_400);
    // civil-from-days (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { y + 1 } else { y };
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}+00:00",
        tod / 3_600,
        (tod % 3_600) / 60,
        tod % 60,
    )
}

impl<S, K> Service<Request<Body>> for TokenLogService<S, K>
where
    S: Service<Request<Body>, Response = Response<Body>, Error = Infallible>
        + Clone
        + Send
        + 'static,
    S::Future: Send + 'static,
    K: LogSink,
{
    type Response = Response<Body>;
    type Error = Infallible;
    type Future = Pin<Box<dyn Future<Output = Result<Response<Body>, Infallible>> + Send>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, req: Request<Body>) -> Self::Future {
        // `if not api_key: return` — absent or empty means no logging, and
        // the request passes through untouched (and unbuffered).
        let api_key = req
            .headers()
            .get(API_KEY_HEADER)
            .and_then(|v| v.to_str().ok())
            .map(|s| s.to_string())
            .filter(|s| !s.is_empty());
        let mut inner = self.inner.clone();
        std::mem::swap(&mut self.inner, &mut inner);
        let config = self.config.clone();
        let sink = self.sink.clone();
        // The user-id slot lives for the whole inner call so handlers can
        // publish the authenticated identity and both this layer and the
        // inner request logger can read it once the response is back —
        // Django's middlewares likewise read `request.user` post-view.
        // Scoped even without an API key so the inner logger reads one
        // way; an unpublished slot simply reads `None`.
        let slot = std::sync::Arc::new(std::sync::Mutex::new(None));
        Box::pin(async move {
            LOGGER_USER_SLOT
                .scope(slot, async move {
                    token_log_inner(inner, config, sink, api_key, req).await
                })
                .await
        })
    }
}

/// The [`TokenLogService`] request body, run inside the logger-user scope.
async fn token_log_inner<S, K>(
    mut inner: S,
    config: LoggingConfig,
    sink: K,
    api_key: Option<String>,
    req: Request<Body>,
) -> Result<Response<Body>, Infallible>
where
    S: Service<Request<Body>, Response = Response<Body>, Error = Infallible>
        + Clone
        + Send
        + 'static,
    S::Future: Send + 'static,
    K: LogSink,
{
    let Some(api_key) = api_key else {
        return inner.call(req).await;
    };
    // Buffer the request body so it can be forwarded — Django reads
    // `request.body` up front the same way. An unreadable body fails
    // closed (502), like the other layers. Bodies are never logged
    // (NEWPIDASH-231): the record carries `None` for both, and size /
    // content type survive in the rendered `Content-Length` /
    // `Content-Type` header entries.
    // The peer is snapshotted first: `get_client_ip` falls back to
    // `REMOTE_ADDR` (the connection peer) when `X-Forwarded-For` is
    // absent, so the token log carries it like the request log.
    let peer = peer_addr(&req);
    let (parts, body) = req.into_parts();
    let request_bytes = match http_body_util::BodyExt::collect(body).await {
        Ok(collected) => collected.to_bytes(),
        Err(_) => return Ok(crate::middleware::truncated_body()),
    };
    let method = parts.method.to_string();
    let path = parts.uri.path().to_string();
    let query_params = parts.uri.query().unwrap_or("").to_string();
    let headers_rendered = render_headers(&parts.headers);
    let ip_address = client_ip(&parts.headers, peer);
    let agent = parts
        .headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string());
    let req = Request::from_parts(parts, Body::from(request_bytes.clone()));
    // The extension read is only the fallback: handlers publish
    // the authenticated id during the inner call, and Django
    // likewise reads `request.user` after the view answered.
    let pre_user_id = logger_user_id(&req);
    let response = inner.call(req).await?;
    let user_id = current_logger_user_id().or(pre_user_id);
    let (resp_parts, resp_body) = response.into_parts();
    let response_bytes = match http_body_util::BodyExt::collect(resp_body).await {
        Ok(collected) => collected.to_bytes(),
        Err(_) => return Ok(crate::middleware::truncated_body()),
    };
    if config.enabled {
        let now = utc_now_iso();
        // NEWPIDASH-231: never the raw key, never the bodies — the hash
        // correlates logs per token without revealing an issuable key.
        let record = ApiTokenLogRecord {
            token_identifier: hash_token_identifier(&api_key),
            path,
            method,
            query_params,
            headers: headers_rendered,
            body: None,
            response_body: None,
            response_code: resp_parts.status.as_u16(),
            ip_address,
            user_agent: agent,
            created_at: now.clone(),
            updated_at: now,
            created_by: user_id.clone(),
            updated_by: user_id,
        };
        sink.token(&record).await;
    }
    Ok(Response::from_parts(resp_parts, Body::from(response_bytes)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::{HeaderValue, StatusCode};
    use tower::{Layer, ServiceExt};

    #[derive(Debug, Clone)]
    enum Record {
        Request(RequestLogRecord),
        Token(ApiTokenLogRecord),
    }

    #[derive(Debug, Clone, Default)]
    struct VecSink {
        records: std::sync::Arc<std::sync::Mutex<Vec<Record>>>,
    }

    impl VecSink {
        fn take(&self) -> Vec<Record> {
            std::mem::take(&mut *self.records.lock().expect("sink lock"))
        }
    }

    impl LogSink for VecSink {
        fn request(&self, record: &RequestLogRecord) {
            self.records
                .lock()
                .expect("sink lock")
                .push(Record::Request(record.clone()));
        }

        async fn token(&self, record: &ApiTokenLogRecord) {
            self.records
                .lock()
                .expect("sink lock")
                .push(Record::Token(record.clone()));
        }
    }

    /// Concrete inner service (see cors tests for why `Router`).
    fn ok_router() -> axum::Router {
        axum::Router::new()
            .route("/", axum::routing::any(|| async { "ok" }))
            .route("/api/x/", axum::routing::any(|| async { "done" }))
            .route("/upload/", axum::routing::any(|| async { "ok" }))
    }

    #[test]
    fn safe_decode_body_matches_python() {
        assert_eq!(safe_decode_body(None), None);
        assert_eq!(safe_decode_body(Some(b"")), None);
        assert_eq!(safe_decode_body(Some(b"hello")), Some("hello".to_string()));
        assert_eq!(
            safe_decode_body(Some(b"\x89PNG\r\n")),
            Some("[Binary Content]".to_string())
        );
        assert_eq!(
            safe_decode_body(Some(b"\xff\xd8\xff\xe0")),
            Some("[Binary Content]".to_string())
        );
        assert_eq!(
            safe_decode_body(Some(b"%PDF-1.4")),
            Some("[Binary Content]".to_string())
        );
        assert_eq!(
            safe_decode_body(Some(b"\xff\xfe\x00invalid")),
            Some("[Could not decode content]".to_string())
        );
    }

    #[test]
    fn client_ip_prefers_first_forwarded_entry_unstripped() {
        let mut headers = header::HeaderMap::new();
        headers.insert(
            "x-forwarded-for",
            HeaderValue::from_static("1.2.3.4, 5.6.7.8"),
        );
        // No strip, verbatim Python: index 0 of the split.
        assert_eq!(
            client_ip(&headers, Some("9.9.9.9".to_string())),
            Some("1.2.3.4".to_string())
        );
        assert_eq!(
            client_ip(&header::HeaderMap::new(), Some("9.9.9.9".to_string())),
            Some("9.9.9.9".to_string())
        );
        assert_eq!(client_ip(&header::HeaderMap::new(), None), None);
    }

    #[test]
    fn headers_render_like_python_str_of_headers() {
        let mut headers = header::HeaderMap::new();
        headers.insert("x-api-key", HeaderValue::from_static("sekret"));
        headers.insert(header::USER_AGENT, HeaderValue::from_static("UA/1"));
        // Python dict repr: Django title-cased names (`parse_header_name`,
        // verified against live Django), single quotes, and the runserver
        // phantoms — no wire content headers here, so `Content-Length`
        // renders `''` and `Content-Type` `'text/plain'`, both first.
        // NEWPIDASH-231 (DIFF-20): the key value redacts — the pre-fix pin
        // was `'X-Api-Key': 'sekret'` (len 97; new len 101; first diff
        // at byte offset 67, old 0x73 's' vs new 0x5b '[');
        // prod logs must never carry it.
        assert_eq!(
            render_headers(&headers),
            "{'Content-Length': '', 'Content-Type': 'text/plain', \
             'X-Api-Key': '[REDACTED]', 'User-Agent': 'UA/1'}"
        );
        assert!(!render_headers(&headers).contains("sekret"));
    }

    /// Replay `v1_projects_lifecycle` request 0, verbatim: httpx sends the
    /// content headers last on a JSON POST, Django renders them first.
    #[test]
    fn headers_render_content_headers_first_on_json_post() {
        let mut headers = header::HeaderMap::new();
        for (name, value) in [
            ("host", "127.0.0.1:1"),
            ("accept", "*/*"),
            ("accept-encoding", "gzip, deflate"),
            ("connection", "keep-alive"),
            ("user-agent", "python-httpx/0.28.1"),
            ("x-api-key", "tok"),
            ("content-length", "40"),
            ("content-type", "application/json"),
        ] {
            headers.insert(
                header::HeaderName::from_static(name),
                HeaderValue::from_static(value),
            );
        }
        // NEWPIDASH-231 (DIFF-20): `X-Api-Key` redacts.
        assert_eq!(
            render_headers(&headers),
            "{'Content-Length': '40', 'Content-Type': 'application/json', \
             'Host': '127.0.0.1:1', 'Accept': '*/*', \
             'Accept-Encoding': 'gzip, deflate', 'Connection': 'keep-alive', \
             'User-Agent': 'python-httpx/0.28.1', 'X-Api-Key': '[REDACTED]'}"
        );
        assert!(!render_headers(&headers).contains("'tok'"));
    }

    /// httpx sends `Content-Length: 0` (and no content type) on an empty
    /// POST: the zero renders, the type still phantoms.
    #[test]
    fn headers_render_zero_length_with_phantom_type_on_empty_post() {
        let mut headers = header::HeaderMap::new();
        for (name, value) in [
            ("host", "127.0.0.1:1"),
            ("content-length", "0"),
            ("accept", "*/*"),
            ("user-agent", "python-httpx/0.28.1"),
            ("x-api-key", "tok"),
        ] {
            headers.insert(
                header::HeaderName::from_static(name),
                HeaderValue::from_static(value),
            );
        }
        // NEWPIDASH-231 (DIFF-20): `X-Api-Key` redacts.
        assert_eq!(
            render_headers(&headers),
            "{'Content-Length': '0', 'Content-Type': 'text/plain', \
             'Host': '127.0.0.1:1', 'Accept': '*/*', \
             'User-Agent': 'python-httpx/0.28.1', 'X-Api-Key': '[REDACTED]'}"
        );
    }

    /// PIDASHCONV-938: wsgiref `,`-joins duplicate non-content headers
    /// (`env[k] += ',' + v`); the first occurrence fixes the position.
    /// Expected bytes from the oracle probe (repo Django 4.2.30 runserver,
    /// raw socket) — cookies join with `,` too, no `'; '` special case.
    #[test]
    fn headers_join_duplicate_values_with_comma() {
        // NEWPIDASH-231 (DIFF-20): `X-Foo` still joins duplicates with
        // `,`; `Cookie` used to render `'a=1,b=2'` and now redacts to
        // `'[REDACTED]'` (join shape preserved for non-sensitive names).
        let mut headers = header::HeaderMap::new();
        headers.insert("host", HeaderValue::from_static("127.0.0.1"));
        headers.append("x-foo", HeaderValue::from_static("a"));
        headers.append("x-foo", HeaderValue::from_static("b"));
        headers.append("cookie", HeaderValue::from_static("a=1"));
        headers.append("cookie", HeaderValue::from_static("b=2"));
        assert_eq!(
            render_headers(&headers),
            "{'Content-Length': '', 'Content-Type': 'text/plain', \
             'Host': '127.0.0.1', 'X-Foo': 'a,b', 'Cookie': '[REDACTED]'}"
        );
    }

    /// PIDASHCONV-938: wsgiref strips every non-content value
    /// (`v = v.strip()`) before joining; oracle bytes.
    #[test]
    fn headers_strip_values_before_joining() {
        let mut headers = header::HeaderMap::new();
        headers.insert("host", HeaderValue::from_static("127.0.0.1"));
        headers.insert("x-pad", HeaderValue::from_static("  spaced  "));
        headers.append("x-foo", HeaderValue::from_static("  a  "));
        headers.append("x-foo", HeaderValue::from_static("b  "));
        assert_eq!(
            render_headers(&headers),
            "{'Content-Length': '', 'Content-Type': 'text/plain', \
             'Host': '127.0.0.1', 'X-Pad': 'spaced', 'X-Foo': 'a,b'}"
        );
    }

    /// PIDASHCONV-938: runserver drops `_`-named headers before building
    /// the environ (`basehttp.get_environ`); oracle bytes.
    #[test]
    fn headers_skip_underscore_names() {
        let mut headers = header::HeaderMap::new();
        headers.insert("host", HeaderValue::from_static("127.0.0.1"));
        headers.append("x_underscore", HeaderValue::from_static("1"));
        headers.append("x_foo", HeaderValue::from_static("a"));
        headers.append("x_foo", HeaderValue::from_static("b"));
        headers.insert("x-keep", HeaderValue::from_static("yes"));
        assert_eq!(
            render_headers(&headers),
            "{'Content-Length': '', 'Content-Type': 'text/plain', \
             'Host': '127.0.0.1', 'X-Keep': 'yes'}"
        );
    }

    /// PIDASHCONV-938 control: content headers bypass wsgiref's loop
    /// (`if k in env: continue`), so duplicates take the first value and
    /// the value is NOT stripped — the oracle keeps trailing spaces (the
    /// email parser only eats leading OWS after the colon).
    #[test]
    fn headers_take_first_content_value_verbatim() {
        let mut headers = header::HeaderMap::new();
        headers.insert("host", HeaderValue::from_static("127.0.0.1"));
        headers.append("content-type", HeaderValue::from_static("text/one"));
        headers.append("content-type", HeaderValue::from_static("text/two"));
        headers.insert("content-length", HeaderValue::from_static("0"));
        assert_eq!(
            render_headers(&headers),
            "{'Content-Length': '0', 'Content-Type': 'text/one', \
             'Host': '127.0.0.1'}"
        );
        let mut padded = header::HeaderMap::new();
        padded.insert("host", HeaderValue::from_static("127.0.0.1"));
        padded.insert("content-type", HeaderValue::from_static("text/html  "));
        padded.insert("content-length", HeaderValue::from_static("0"));
        assert_eq!(
            render_headers(&padded),
            "{'Content-Length': '0', 'Content-Type': 'text/html  ', \
             'Host': '127.0.0.1'}"
        );
    }

    /// PIDASHCONV-938: all three shapes at once — byte-match against the
    /// oracle probe on real runserver (repo Django 4.2.30, raw socket).
    #[test]
    fn headers_match_runserver_on_issue_shapes() {
        let mut headers = header::HeaderMap::new();
        headers.insert("host", HeaderValue::from_static("127.0.0.1"));
        headers.append("x-foo", HeaderValue::from_static("a"));
        headers.append("x-foo", HeaderValue::from_static("b"));
        headers.insert("x-pad", HeaderValue::from_static("  spaced  "));
        headers.insert("x_underscore", HeaderValue::from_static("1"));
        headers.insert("x-keep", HeaderValue::from_static("yes"));
        assert_eq!(
            render_headers(&headers),
            "{'Content-Length': '', 'Content-Type': 'text/plain', \
             'Host': '127.0.0.1', 'X-Foo': 'a,b', 'X-Pad': 'spaced', \
             'X-Keep': 'yes'}"
        );
    }

    #[test]
    fn header_names_follow_django_title_casing() {
        // `str.title()` on the hyphenated name, including the digit-reset
        // rule (`2x` keeps its capitals). Vectors checked against CPython.
        assert_eq!(django_title("x-api-key"), "X-Api-Key");
        assert_eq!(django_title("content-type"), "Content-Type");
        assert_eq!(django_title("x-forwarded-for"), "X-Forwarded-For");
        assert_eq!(django_title("etag"), "Etag");
        assert_eq!(django_title("x-2fa-trace"), "X-2Fa-Trace");
        assert_eq!(django_title("x-rate-limit-2x"), "X-Rate-Limit-2X");
    }

    #[test]
    fn request_record_message_matches_python_format() {
        let record = RequestLogRecord {
            method: "POST".to_string(),
            path: "/api/x/".to_string(),
            full_path: "/api/x/?a=1".to_string(),
            status_code: 200,
            duration_ms: 12,
            remote_addr: Some("1.2.3.4".to_string()),
            user_agent: "UA".to_string(),
            user_id: None,
        };
        assert_eq!(record.message(), "POST /api/x/?a=1 200");
    }

    #[tokio::test]
    async fn request_logger_skips_health_check() {
        let sink = VecSink::default();
        let response = RequestLoggerLayer::new(LoggingConfig::enabled(), sink.clone())
            .layer(ok_router())
            .oneshot(Request::get("/").body(Body::empty()).expect("request"))
            .await
            .expect("serve");
        assert_eq!(response.status(), StatusCode::OK);
        assert!(sink.take().is_empty());
    }

    #[tokio::test]
    async fn request_logger_records_fields() {
        let sink = VecSink::default();
        // The auth layers (outside this innermost layer) set the user id
        // on the request before the logger snapshots it — mirroring
        // AuthenticationMiddleware running before the view-adjacent logger.
        let response = RequestLoggerLayer::new(LoggingConfig::enabled(), sink.clone())
            .layer(ok_router())
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/x/?a=1")
                    .header("x-forwarded-for", "1.2.3.4, 5.6.7.8")
                    .header(header::USER_AGENT, "UA/1")
                    .extension(LoggerUserId(Some("user-7".to_string())))
                    .body(Body::from("hi"))
                    .expect("request"),
            )
            .await
            .expect("serve");
        assert_eq!(response.status(), StatusCode::OK);
        let records = sink.take();
        assert_eq!(records.len(), 1);
        let Record::Request(record) = &records[0] else {
            panic!("expected a request record");
        };
        assert_eq!(record.method, "POST");
        assert_eq!(record.path, "/api/x/");
        assert_eq!(record.full_path, "/api/x/?a=1");
        assert_eq!(record.status_code, 200);
        assert_eq!(record.remote_addr.as_deref(), Some("1.2.3.4"));
        assert_eq!(record.user_agent, "UA/1");
        assert_eq!(record.user_id.as_deref(), Some("user-7"));
        assert_eq!(record.message(), "POST /api/x/?a=1 200".to_string());
    }

    #[tokio::test]
    async fn token_log_skips_requests_without_api_key() {
        let sink = VecSink::default();
        let response = TokenLogLayer::new(LoggingConfig::enabled(), sink.clone())
            .layer(ok_router())
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/x/?a=1")
                    .body(Body::from("hi"))
                    .expect("request"),
            )
            .await
            .expect("serve");
        assert_eq!(response.status(), StatusCode::OK);
        assert!(sink.take().is_empty());
    }

    #[tokio::test]
    async fn token_log_records_exact_payload() {
        let sink = VecSink::default();
        let response = TokenLogLayer::new(LoggingConfig::enabled(), sink.clone())
            .layer(ok_router())
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/x/?a=1")
                    .header("x-api-key", "sekret")
                    .header(header::USER_AGENT, "UA/1")
                    .header("x-forwarded-for", "1.2.3.4")
                    .extension(LoggerUserId(Some("user-9".to_string())))
                    .body(Body::from("{\"k\": 1}"))
                    .expect("request"),
            )
            .await
            .expect("serve");
        assert_eq!(response.status(), StatusCode::OK);
        // Bodies survive the layer byte-identical in both directions.
        let body = http_body_util::BodyExt::collect(response.into_body())
            .await
            .expect("body")
            .to_bytes();
        assert_eq!(&body[..], b"done");
        let records = sink.take();
        assert_eq!(records.len(), 1);
        let Record::Token(record) = &records[0] else {
            panic!("expected a token record");
        };
        // NEWPIDASH-231 (DIFF-20): hashed identifier, redacted headers,
        // dropped bodies — pre-fix this asserted token_identifier
        // `"sekret"`, headers containing `'X-Api-Key': 'sekret'`, and
        // bodies `Some("{\"k\": 1}")` / `Some("done")`.
        assert_ne!(record.token_identifier, "sekret");
        assert!(!record.token_identifier.contains("sekret"));
        assert!(!record.token_identifier.starts_with("mt_"));
        assert_eq!(record.token_identifier, hash_token_identifier("sekret"));
        assert_eq!(record.path, "/api/x/");
        assert_eq!(record.method, "POST");
        assert_eq!(record.query_params, "a=1");
        assert_eq!(
            record.headers,
            "{'Content-Length': '', 'Content-Type': 'text/plain', \
             'X-Api-Key': '[REDACTED]', 'User-Agent': 'UA/1', \
             'X-Forwarded-For': '1.2.3.4'}"
        );
        assert!(!record.headers.contains("sekret"));
        // Bodies survive the layer byte-identical in both directions
        // (asserted above) but never enter the log record.
        assert_eq!(record.body, None);
        assert_eq!(record.response_body, None);
        assert_eq!(record.response_code, 200);
        assert_eq!(record.ip_address.as_deref(), Some("1.2.3.4"));
        assert_eq!(record.user_agent.as_deref(), Some("UA/1"));
        assert_eq!(record.created_by.as_deref(), Some("user-9"));
        assert_eq!(record.updated_by.as_deref(), Some("user-9"));
        assert!(record.created_at.ends_with("+00:00"));
        assert_eq!(record.created_at, record.updated_at);
    }

    /// Inner service whose handler publishes the authenticated id, like
    /// the API-key auth resolvers do once the token validates.
    fn publishing_router(user_id: &'static str) -> axum::Router {
        axum::Router::new().route(
            "/api/x/",
            axum::routing::any(move || async move {
                publish_logger_user_id(user_id);
                "done"
            }),
        )
    }

    #[tokio::test]
    async fn token_log_stamps_published_user_id() {
        // PIDASHCONV-937: the stamp comes from the handler's auth outcome
        // (read post-inner, like Django reads `request.user` post-view),
        // not from a request extension nothing inserts.
        let sink = VecSink::default();
        let response = TokenLogLayer::new(LoggingConfig::enabled(), sink.clone())
            .layer(publishing_router("user-42"))
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/x/?a=1")
                    .header("x-api-key", "sekret")
                    .body(Body::from("{\"k\": 1}"))
                    .expect("request"),
            )
            .await
            .expect("serve");
        assert_eq!(response.status(), StatusCode::OK);
        let records = sink.take();
        assert_eq!(records.len(), 1);
        let Record::Token(record) = &records[0] else {
            panic!("expected a token record");
        };
        assert_eq!(record.created_by.as_deref(), Some("user-42"));
        assert_eq!(record.updated_by.as_deref(), Some("user-42"));
    }

    #[tokio::test]
    async fn token_log_prefers_published_id_over_extension() {
        // The post-inner auth outcome wins over the pre-inner extension
        // snapshot (Django likewise trusts post-view `request.user`).
        let sink = VecSink::default();
        let response = TokenLogLayer::new(LoggingConfig::enabled(), sink.clone())
            .layer(publishing_router("user-post"))
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/x/")
                    .header("x-api-key", "sekret")
                    .extension(LoggerUserId(Some("user-pre".to_string())))
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("serve");
        assert_eq!(response.status(), StatusCode::OK);
        let records = sink.take();
        assert_eq!(records.len(), 1);
        let Record::Token(record) = &records[0] else {
            panic!("expected a token record");
        };
        assert_eq!(record.created_by.as_deref(), Some("user-post"));
        assert_eq!(record.updated_by.as_deref(), Some("user-post"));
    }

    #[tokio::test]
    async fn request_logger_stamps_published_user_id() {
        // The inner request logger reads the same scope: layers stacked
        // as in `middleware::stack` (token log outside, request logger
        // inside), so one publish stamps both lines.
        let sink = VecSink::default();
        let inner = RequestLoggerLayer::new(LoggingConfig::enabled(), sink.clone())
            .layer(publishing_router("user-7"));
        let response = TokenLogLayer::new(LoggingConfig::enabled(), sink.clone())
            .layer(inner)
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/x/?a=1")
                    .header("x-api-key", "sekret")
                    .body(Body::from("hi"))
                    .expect("request"),
            )
            .await
            .expect("serve");
        assert_eq!(response.status(), StatusCode::OK);
        let records = sink.take();
        assert_eq!(records.len(), 2);
        let request = records.iter().find_map(|record| match record {
            Record::Request(record) => Some(record),
            Record::Token(_) => None,
        });
        let record = request.expect("a request record");
        assert_eq!(record.user_id.as_deref(), Some("user-7"));
    }

    #[tokio::test]
    async fn token_log_empty_key_is_gated_like_python_falsy() {
        let sink = VecSink::default();
        // `if not api_key: return` — an empty header value skips logging.
        let response = TokenLogLayer::new(LoggingConfig::enabled(), sink.clone())
            .layer(ok_router())
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/x/")
                    .header("x-api-key", "")
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("serve");
        assert_eq!(response.status(), StatusCode::OK);
        assert!(sink.take().is_empty());
    }

    #[test]
    fn process_logs_job_matches_celery_wire() {
        // `.delay(log_data=..., mongo_log=...)`: empty args, the two
        // payloads as kwargs, keys in Python insertion order, `None`s as
        // null (Python always sends every key).
        // NEWPIDASH-231 (DIFF-20): the stored record carries the hashed
        // identifier, redacted headers, and no bodies — pre-fix this
        // constructed `"sekret"` / `'X-Api-Key': 'sekret'` / body content.
        let hashed = hash_token_identifier("sekret");
        let record = ApiTokenLogRecord {
            token_identifier: hashed.clone(),
            path: "/api/x/".to_string(),
            method: "POST".to_string(),
            query_params: "a=1".to_string(),
            headers: "{'X-Api-Key': '[REDACTED]'}".to_string(),
            body: None,
            response_body: None,
            response_code: 201,
            ip_address: Some("1.2.3.4".to_string()),
            user_agent: None,
            created_at: "2026-10-10T12:00:00+00:00".to_string(),
            updated_at: "2026-10-10T12:00:00+00:00".to_string(),
            created_by: Some("user-9".to_string()),
            updated_by: Some("user-9".to_string()),
        };
        let job = record.process_logs_job();
        assert_eq!(job.task, "open_dash.bgtasks.logger_task.process_logs");
        assert_eq!(job.args, serde_json::Value::Array(Vec::new()));
        let kwargs = job.kwargs.as_object().expect("kwargs object");
        assert_eq!(kwargs.keys().collect::<Vec<_>>(), ["log_data", "mongo_log"]);
        let log_data = kwargs["log_data"].as_object().expect("log_data");
        assert_eq!(
            log_data.keys().collect::<Vec<_>>(),
            [
                "token_identifier",
                "path",
                "method",
                "query_params",
                "headers",
                "body",
                "response_body",
                "response_code",
                "ip_address",
                "user_agent",
            ]
        );
        assert_eq!(log_data["token_identifier"], hashed.as_str());
        assert_ne!(log_data["token_identifier"], "sekret");
        assert_eq!(log_data["headers"], "{'X-Api-Key': '[REDACTED]'}");
        assert_eq!(log_data["response_code"], 201);
        assert_eq!(log_data["body"], serde_json::Value::Null);
        assert_eq!(log_data["response_body"], serde_json::Value::Null);
        assert_eq!(log_data["user_agent"], serde_json::Value::Null);
        // The stored payload never carries the raw key or a body.
        let stored = serde_json::to_string(&job.kwargs).expect("kwargs json");
        assert!(!stored.contains("sekret"), "{stored}");
        let mongo_log = kwargs["mongo_log"].as_object().expect("mongo_log");
        assert_eq!(
            mongo_log.keys().collect::<Vec<_>>(),
            [
                "token_identifier",
                "path",
                "method",
                "query_params",
                "headers",
                "body",
                "response_body",
                "response_code",
                "ip_address",
                "user_agent",
                "created_at",
                "updated_at",
                "created_by",
                "updated_by",
            ]
        );
        assert_eq!(mongo_log["created_by"], "user-9");
        // The mongo half extends the postgres half, field for field.
        for (key, value) in log_data {
            assert_eq!(&mongo_log[key], value, "{key}");
        }
    }

    #[tokio::test]
    async fn token_log_uses_connect_info_peer_without_forwarded_header() {
        // `get_client_ip` falls back to `REMOTE_ADDR` (the connection
        // peer) when `X-Forwarded-For` is absent — the token log carries
        // it like the request log does.
        let sink = VecSink::default();
        let response = TokenLogLayer::new(LoggingConfig::enabled(), sink.clone())
            .layer(ok_router())
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/x/")
                    .header("x-api-key", "sekret")
                    .extension(axum::extract::ConnectInfo(
                        "127.0.0.1:4321"
                            .parse::<std::net::SocketAddr>()
                            .expect("addr"),
                    ))
                    .body(Body::from("hi"))
                    .expect("request"),
            )
            .await
            .expect("serve");
        assert_eq!(response.status(), StatusCode::OK);
        let records = sink.take();
        assert_eq!(records.len(), 1);
        let Record::Token(record) = &records[0] else {
            panic!("expected a token record");
        };
        assert_eq!(record.ip_address.as_deref(), Some("127.0.0.1"));
    }

    #[tokio::test]
    async fn queue_sink_without_pool_delegates_only() {
        // Pool-less states (and unit tests) degrade to tracing only: the
        // record still reaches the inner sink, and nothing is enqueued.
        let inner = VecSink::default();
        let sink = QueueSink::with_inner(None, inner.clone());
        let response = TokenLogLayer::new(LoggingConfig::enabled(), sink)
            .layer(ok_router())
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/x/")
                    .header("x-api-key", "sekret")
                    .body(Body::from("hi"))
                    .expect("request"),
            )
            .await
            .expect("serve");
        assert_eq!(response.status(), StatusCode::OK);
        let records = inner.take();
        assert_eq!(records.len(), 1);
        let Record::Token(record) = &records[0] else {
            panic!("expected a token record");
        };
        // NEWPIDASH-231 (DIFF-20): never the raw key.
        assert_ne!(record.token_identifier, "sekret");
        assert_eq!(record.token_identifier, hash_token_identifier("sekret"));
    }

    #[tokio::test]
    async fn token_log_drops_binary_bodies() {
        let sink = VecSink::default();
        let png = [b"\x89PNG\r\n".as_slice(), &[0u8; 64]].concat();
        let response = TokenLogLayer::new(LoggingConfig::enabled(), sink.clone())
            .layer(ok_router())
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/upload/")
                    .header("x-api-key", "sekret")
                    .body(Body::from(png.clone()))
                    .expect("request"),
            )
            .await
            .expect("serve");
        assert_eq!(response.status(), StatusCode::OK);
        let records = sink.take();
        assert_eq!(records.len(), 1);
        let Record::Token(record) = &records[0] else {
            panic!("expected a token record");
        };
        // NEWPIDASH-231 (DIFF-20): binary bodies never enter the record
        // either — pre-fix this asserted `Some("[Binary Content]")`.
        assert_eq!(record.body, None);
        assert_eq!(record.response_body, None);
    }

    // --- NEWPIDASH-231: redaction + hashed identifier ---

    #[test]
    fn hash_token_identifier_is_stable_hex_without_raw_key() {
        let hashed = hash_token_identifier("mt_live_secret!");
        assert_eq!(hashed.len(), 32);
        assert!(hashed.chars().all(|c| c.is_ascii_hexdigit()));
        assert!(!hashed.contains("mt_live_secret!"));
        assert!(!hashed.starts_with("mt_"));
        assert!(!hashed.contains("mt_"));
        // Stable per token, distinct across tokens.
        assert_eq!(hashed, hash_token_identifier("mt_live_secret!"));
        assert_ne!(hashed, hash_token_identifier("mt_other_secret!"));
        // Short keys still hash (never echoed).
        assert!(!hash_token_identifier("sekret").contains("sekret"));
    }

    #[test]
    fn sensitive_header_names_are_rejected_by_meaning() {
        for name in [
            "x-api-key",
            "X-Api-Key",
            "authorization",
            "Authorization",
            "proxy-authorization",
            "cookie",
            "Cookie",
            "set-cookie",
            "Set-Cookie",
            "x-csrftoken",
            "csrftoken",
            "x-session-id",
            "sessionid",
            "x-auth-token",
            "x-access-token",
            "x-password",
            "password",
        ] {
            assert!(is_sensitive_header(name), "{name}");
        }
        for name in [
            "host",
            "content-length",
            "content-type",
            "accept",
            "accept-encoding",
            "connection",
            "user-agent",
            "x-forwarded-for",
            "x-foo",
            "x-pad",
        ] {
            assert!(!is_sensitive_header(name), "{name}");
        }
    }

    #[test]
    fn sensitive_header_values_all_redact() {
        let mut headers = header::HeaderMap::new();
        headers.insert("host", HeaderValue::from_static("127.0.0.1"));
        headers.insert(
            "authorization",
            HeaderValue::from_static("Bearer live-secret"),
        );
        headers.append("cookie", HeaderValue::from_static("sessionid=live"));
        headers.insert("set-cookie", HeaderValue::from_static("django=live"));
        headers.insert("x-csrftoken", HeaderValue::from_static("csrf-live"));
        headers.insert(header::USER_AGENT, HeaderValue::from_static("UA/1"));
        headers.insert("x-foo", HeaderValue::from_static("visible"));
        let rendered = render_headers(&headers);
        assert_eq!(
            rendered,
            "{'Content-Length': '', 'Content-Type': 'text/plain', \
             'Host': '127.0.0.1', 'Authorization': '[REDACTED]', \
             'Cookie': '[REDACTED]', 'Set-Cookie': '[REDACTED]', \
             'X-Csrftoken': '[REDACTED]', 'User-Agent': 'UA/1', \
             'X-Foo': 'visible'}"
        );
        for secret in ["live-secret", "sessionid=live", "django=live", "csrf-live"] {
            assert!(!rendered.contains(secret), "{rendered}");
        }
        // Non-sensitive values still render verbatim.
        assert!(rendered.contains("'X-Foo': 'visible'"));
    }

    #[tokio::test]
    async fn token_log_record_and_store_carry_no_raw_key() {
        // End to end through the middleware: the record (stdout + stored
        // payload) holds neither the raw `mt_` key nor a sensitive header
        // value nor any body content.
        let raw = "mt_live_supersecret123";
        let sink = VecSink::default();
        let response = TokenLogLayer::new(LoggingConfig::enabled(), sink.clone())
            .layer(ok_router())
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/x/?a=1")
                    .header("x-api-key", raw)
                    .header("authorization", "Bearer live-secret")
                    .header("cookie", "sessionid=live")
                    .header(header::USER_AGENT, "UA/1")
                    .body(Body::from("{\"password\": \"body-secret\"}"))
                    .expect("request"),
            )
            .await
            .expect("serve");
        assert_eq!(response.status(), StatusCode::OK);
        let records = sink.take();
        assert_eq!(records.len(), 1);
        let Record::Token(record) = &records[0] else {
            panic!("expected a token record");
        };
        // Stdout-facing fields: hashed id, redacted headers, no bodies.
        assert_eq!(record.token_identifier, hash_token_identifier(raw));
        assert!(!record.token_identifier.contains(raw));
        assert!(!record.headers.contains(raw));
        assert!(!record.headers.contains("live-secret"));
        assert!(!record.headers.contains("sessionid=live"));
        assert_eq!(record.body, None);
        assert_eq!(record.response_body, None);
        // Stored payload (process_logs kwargs) is likewise clean.
        let stored = serde_json::to_string(&record.process_logs_job().kwargs).expect("kwargs json");
        for secret in [raw, "live-secret", "sessionid=live", "body-secret"] {
            assert!(!stored.contains(secret), "{stored}");
        }
        assert!(!stored.contains("mt_live"));
    }
}

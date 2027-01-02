//! D-17 GitHub OAuth handlers: app + space initiate/callback (stage 5, PIDASHCONV-336).
//!
//! Port of `apps/api/pi_dash/authentication/views/app/github.py` (full:
//! `GitHubOauthInitiateEndpoint` + `GitHubCallbackEndpoint`) and
//! `apps/api/pi_dash/authentication/views/space/github.py` (full: the space
//! twins). Routes from `apps/api/pi_dash/authentication/urls.py:88-103`:
//! `GET /auth/github/`, `GET /auth/github/callback/`,
//! `GET /auth/spaces/github/`, `GET /auth/spaces/github/callback/`.
//!
//! The dependency layers are owned by sibling issues and reused here,
//! never re-derived: the provider constructor/mapping half (PIDASHCONV-325,
//! `opendash_services::auth_oauth::{providers, error, exchange}`), the
//! account upsert (PIDASHCONV-327,
//! `opendash_services::domain::identity::account`), the redirect/host kernels
//! (D-16, `opendash_services::auth_session::shapes`), the view auth shape
//! (PIDASHCONV-331, `super::guards`, AUTHOAUTH-F9), and Django
//! `validate_email` (D-16, `crate::license::handlers_auth_forms`).
//!
//! Fixture ids: AUTHOAUTH-F10 (initiate goldens) + AUTHOAUTH-F11 (callback
//! goldens), github rows
//! (`rust-api/fixtures/auth_oauth/{F10_initiate,F11_callback}.golden.json`,
//! recorded by PIDASHCONV-324).
//!
//! # Ported bugs and quirks (translate, don't redesign)
//!
//! * QUIRK-space-callback-500 (`views/space/github.py:65,74,83,96,99`):
//!   `base_host = request.session.get("host")` at the top of `get`
//!   shadows the imported `base_host()` helper for the whole function
//!   body, so every later `base_host(request=..., is_space=True)` call
//!   raises `TypeError` (`'NoneType'`/`'str'` object is not callable),
//!   uncaught by `except AuthenticationException`. Every GET to
//!   `/auth/spaces/github/callback/` answers Django's 500 — mismatch,
//!   missing-code, and success branches alike (the `authenticate()` /
//!   `user_login()` side effects still run first on the valid path). The
//!   handler below returns 500 for every GET to that path, as-is.
//! * QUIRK-app-initiate-raw-next-path (`views/app/github.py:35-37`): the
//!   app initiate stores `str(next_path)` RAW (unvalidated); validation
//!   happens later inside `get_safe_redirect_url`.
//! * QUIRK-space-initiate-no-next-path (`views/space/github.py:31-33`):
//!   the space initiates read `next_path` from the query for the error
//!   redirect but never store it in the session. Ported as-is.
//! * QUIRK-is-signup-inverted (`adapter/base.py:complete_login_or_signup`):
//!   `is_signup = bool(user)` is True when the user already EXISTS, so
//!   the IDP-sync branch (`check_sync_enabled() and not is_signup`) runs
//!   for newly created users, against its own comment. Ported as-is.
//! * QUIRK-callback-final-validate (`views/app/github.py:97`): the success
//!   redirect passes `session_next_path or get_redirection_path(user)`
//!   through `get_safe_redirect_url`, whose `validate_next_path` drops
//!   the slash-less redirection targets (`onboarding`, `<slug>`,
//!   `invitations`, `create-workspace`) — those users land on the bare
//!   app base. Ported as-is via the shared kernel.
//!
//! # Cross-domain transport boundaries (documented, no stubs)
//!
//! The success chain below performs every Python statement with real
//! I/O. Avatar S3 upload failure falls back to the provider URL
//! (`base.py:download_and_upload_avatar` returns `None` on any
//! exception). The Celery publishes (`user_activation_email.delay` for
//! inactive users, `track_event.delay` per joined workspace) enqueue
//! into the Postgres job queue for the worker to forward, and the
//! per-invite `invalidate_cache_directly` deletes the member-list keys
//! through the shared Redis handle — like the google, gitlab and gitea
//! siblings. A publish or invalidation failure 500s, as Python with its
//! broker or cache backend down does.

use std::collections::HashMap;

use std::net::SocketAddr;

use axum::{
    extract::{ConnectInfo, Query, State},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
    Extension, Router,
};
use serde_json::Value;
use uuid::Uuid;

use opendash_db::entity::{
    accounts, instance_configurations, profiles, project_member_invites, users,
    workspace_member_invites, workspace_members, workspaces,
};
use opendash_db::redis::RedisHandle;
use opendash_services::auth_oauth::{error as oauth_error, exchange, providers};
use opendash_services::auth_session::shapes::{self, HostSettings, ParamValue};
use opendash_services::domain::identity::account as account_queries;
use opendash_services::domain::workspaces::members;

use crate::auth_session::render::disallowed_redirect;
use crate::middleware::SessionHandle;
use crate::state::AppState;
use opendash_compat::response::redirect_found_html;

/// `GITHUB_NOT_CONFIGURED` code (fixture F5 `OAUTH_ERROR_ROWS` order).
fn github_not_configured() -> oauth_error::AuthenticationException {
    oauth_error::AuthenticationException::new(
        oauth_error::error_code_by_name("GITHUB_NOT_CONFIGURED").unwrap_or(5110),
        "GITHUB_NOT_CONFIGURED".to_owned(),
        Vec::new(),
    )
}

/// `GITHUB_OAUTH_PROVIDER_ERROR` code (state-mismatch, missing-code, and
/// every exchange failure in these views).
fn github_provider_error() -> oauth_error::AuthenticationException {
    oauth_error::AuthenticationException::new(
        oauth_error::error_code_by_name("GITHUB_OAUTH_PROVIDER_ERROR").unwrap_or(5120),
        "GITHUB_OAUTH_PROVIDER_ERROR".to_owned(),
        Vec::new(),
    )
}

/// The four owned paths. Every other method on each path proxies to Django
/// (a plain `django.views.View` answers 405 there), following the
/// license-handler precedent: registration is the cutover granularity.
pub fn routes() -> Router<AppState> {
    Router::new()
        .route(
            "/auth/github/",
            get(app_initiate)
                .post(crate::edge::proxy)
                .put(crate::edge::proxy)
                .patch(crate::edge::proxy)
                .delete(crate::edge::proxy)
                .head(crate::edge::proxy)
                .options(crate::edge::proxy),
        )
        .route(
            "/auth/github/callback/",
            get(app_callback)
                .post(crate::edge::proxy)
                .put(crate::edge::proxy)
                .patch(crate::edge::proxy)
                .delete(crate::edge::proxy)
                .head(crate::edge::proxy)
                .options(crate::edge::proxy),
        )
        .route(
            "/auth/spaces/github/",
            get(space_initiate)
                .post(crate::edge::proxy)
                .put(crate::edge::proxy)
                .patch(crate::edge::proxy)
                .delete(crate::edge::proxy)
                .head(crate::edge::proxy)
                .options(crate::edge::proxy),
        )
        .route(
            "/auth/spaces/github/callback/",
            get(space_callback)
                .post(crate::edge::proxy)
                .put(crate::edge::proxy)
                .patch(crate::edge::proxy)
                .delete(crate::edge::proxy)
                .head(crate::edge::proxy)
                .options(crate::edge::proxy),
        )
}

/// `HttpResponseRedirect(url)`: 302 with a `Location` header. Django
/// percent-encodes the URL first (`iri_to_uri`,
/// `django/http/response.py:620`). Past `MAX_URL_REDIRECT_LENGTH`
/// characters the final `Location` answers 400 (`DisallowedRedirect`).
fn redirect_response(location: String) -> Response {
    let too_long = location.chars().count() > shapes::MAX_URL_REDIRECT_LENGTH;
    let encoded = opendash_compat::http::iri_to_uri(&location);
    let Some(location) = crate::response_headers::header_value(&encoded) else {
        return server_error();
    };
    if too_long {
        return disallowed_redirect();
    }
    redirect_found_html(location)
}

/// Uncaught-exception answer: Django's 500 page. The contract suite pins
/// only the status on the space-callback path.
fn server_error() -> Response {
    (StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error").into_response()
}

// ---------------------------------------------------------------------------
// Request plumbing (host settings, session, headers)
// ---------------------------------------------------------------------------

/// `HostSettings` view over the boot-resolved `Settings`
/// (`authentication/utils/host.py:19-67` over D-16's kernel).
fn host_settings(settings: &opendash_db::config::Settings) -> HostSettings<'_> {
    let urls = &settings.urls;
    HostSettings {
        web_url: urls.web_url.as_deref(),
        app_base_url: urls.app_base_url.as_deref(),
        admin_base_url: urls.admin_base_url.as_deref(),
        space_base_url: urls.space_base_url.as_deref(),
        admin_base_path: Some(urls.admin_base_path.as_str()),
        space_base_path: Some(urls.space_base_path.as_str()),
    }
}

/// `base_host(request, is_app=True)` (`host.py:59-64`).
fn app_base(settings: &opendash_db::config::Settings) -> String {
    shapes::base_host(&host_settings(settings), false, false, true)
}

/// `base_host(request, is_space=True)` (`host.py:42-57`).
fn space_base(settings: &opendash_db::config::Settings) -> String {
    shapes::base_host(&host_settings(settings), false, true, false)
}

/// `get_allowed_hosts()` (`path_validator.py:70-86`) over the settings.
fn allowed_hosts(settings: &opendash_db::config::Settings) -> Vec<String> {
    let hs = host_settings(settings);
    shapes::allowed_hosts_for(
        hs.web_url,
        hs.app_base_url,
        hs.admin_base_url,
        hs.space_base_url,
    )
    .into_iter()
    .map(str::to_owned)
    .collect()
}

/// 302 `Location` for an error redirect: `get_safe_redirect_url` over the
/// `get_error_dict()` pairs in order (`path_validator.py:129-145`).
fn error_location(
    base_url: &str,
    next_path: Option<&str>,
    exc: &oauth_error::AuthenticationException,
    allowed: &[String],
) -> String {
    let allowed_refs: Vec<&str> = allowed.iter().map(String::as_str).collect();
    let mut owned: Vec<(String, ParamValue)> = vec![
        (
            "error_code".to_owned(),
            ParamValue::Int(exc.error_code as i64),
        ),
        (
            "error_message".to_owned(),
            ParamValue::Str(exc.error_message.clone()),
        ),
    ];
    for (key, value) in &exc.payload {
        let rendered = match value {
            Value::Bool(b) => ParamValue::Bool(*b),
            Value::Number(n) => n
                .as_i64()
                .map(ParamValue::Int)
                .unwrap_or_else(|| ParamValue::Str(n.to_string())),
            Value::Null => ParamValue::Null,
            Value::String(s) => ParamValue::Str(s.clone()),
            other => ParamValue::Str(other.to_string()),
        };
        match owned.iter_mut().find(|(k, _)| k == key) {
            Some(slot) => slot.1 = rendered,
            None => owned.push((key.clone(), rendered)),
        }
    }
    let param_refs: Vec<(&str, ParamValue)> =
        owned.iter().map(|(k, v)| (k.as_str(), v.clone())).collect();
    shapes::get_safe_redirect_url(
        base_url,
        next_path.unwrap_or(""),
        &param_refs,
        &allowed_refs,
    )
}

/// Session string read (`request.session.get(key)`); missing or non-string
/// reads as `None`.
fn session_get(handle: &SessionHandle, key: &str) -> Option<String> {
    handle
        .lock()
        .get(key)
        .and_then(|v| v.as_str())
        .map(str::to_owned)
}

/// Session write (`request.session[key] = value`).
fn session_set(handle: &SessionHandle, key: &str, value: Value) {
    handle.lock().set(key.to_owned(), value);
}

/// Live session, or a throwaway when the layer is absent (unit tests): the
/// views only ever read/write the session dict.
fn session_handle(extension: Option<Extension<SessionHandle>>) -> SessionHandle {
    match extension {
        Some(Extension(handle)) => handle,
        None => SessionHandle::new(crate::middleware::RequestSession::empty()),
    }
}

/// `request.get_host()`: the `Host` header.
fn request_host(headers: &HeaderMap) -> String {
    headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_owned()
}

/// `request.is_secure()`: `production.py` honors `X-Forwarded-Proto` when
/// `secure_proxy_ssl_header` is set, else the (http) scheme.
fn is_secure_request(headers: &HeaderMap, settings: &opendash_db::config::Settings) -> bool {
    settings.secure_proxy_ssl_header
        && headers
            .get("x-forwarded-proto")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.split(',').next().unwrap_or("").trim() == "https")
}

/// `request.META.get("HTTP_USER_AGENT")` (`login.py:22`, `base.py`): absent
/// stays absent — the stamp columns are NOT NULL, so Python raises into a
/// 500 downstream, which the `None` bind below reproduces exactly.
fn user_agent(headers: &HeaderMap) -> Option<String> {
    headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned)
}

/// `get_client_ip` (`utils/ip_address.py`): first `X-Forwarded-For` entry,
/// unstripped, else `REMOTE_ADDR` (the axum peer, which serve installs).
/// Absent on both legs stays `None` (same NOT NULL → 500 parity as above).
fn client_ip(headers: &HeaderMap, remote_addr: Option<&str>) -> Option<String> {
    if let Some(forwarded) = headers.get("x-forwarded-for").and_then(|v| v.to_str().ok()) {
        if !forwarded.is_empty() {
            return Some(forwarded.split(',').next().unwrap_or("").to_owned());
        }
    }
    remote_addr.map(str::to_owned)
}

// ---------------------------------------------------------------------------
// Database reads (Instance gate + provider configuration)
// ---------------------------------------------------------------------------

/// `Instance.objects.first()` (`license/models/instance.py:50`,
/// `ordering = ("-created_at",)`): the latest non-deleted row decides
/// `is_setup_done`.
async fn instance_setup_done(pool: &sqlx::PgPool) -> Result<bool, sqlx::Error> {
    let row = opendash_db::license::queries::fetch_instance_first(pool).await?;
    Ok(row.is_some_and(|instance| instance.is_setup_done))
}

/// One `instance_configurations` read with the view's `os.environ` default
/// (`license/utils/instance_value.py:28-54`, the `handlers_external`
/// precedent): the stored row wins when present (decrypted when
/// `is_encrypted`), otherwise the environment default.
async fn config_value(
    pool: &sqlx::PgPool,
    secret_key: &str,
    key: &str,
    env_default: Option<String>,
) -> Result<Option<String>, sqlx::Error> {
    use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QuerySelect};
    let db = opendash_db::pool::sea_orm_connection(pool);
    let row: Option<(Option<String>, bool)> = instance_configurations::Entity::find()
        .filter(instance_configurations::Column::Key.eq(key))
        .filter(instance_configurations::Column::DeletedAt.is_null())
        .select_only()
        .columns([
            instance_configurations::Column::Value,
            instance_configurations::Column::IsEncrypted,
        ])
        .into_tuple()
        .one(&db)
        .await
        .map_err(opendash_db::orm_tx::into_sqlx)?;
    match row {
        Some((Some(value), true)) => {
            let keyring = opendash_db::config::encryption::Keyring::from_secret(secret_key);
            Ok(Some(keyring.decrypt(&value)))
        }
        Some((Some(value), false)) => Ok(Some(value)),
        Some((None, _)) => Ok(env_default),
        None => Ok(env_default),
    }
}

/// The three `get_configuration_value` items the github provider reads
/// (`provider/oauth/github.py:33-50`): client id/secret default to
/// `os.environ.get(...)`, the organization id likewise.
struct GithubConfig {
    client_id: Option<String>,
    client_secret: Option<String>,
    organization_id: Option<String>,
}

async fn github_config(pool: &sqlx::PgPool, secret_key: &str) -> Result<GithubConfig, sqlx::Error> {
    let env = |name: &str| std::env::var(name).ok();
    Ok(GithubConfig {
        client_id: config_value(
            pool,
            secret_key,
            "GITHUB_CLIENT_ID",
            env("GITHUB_CLIENT_ID"),
        )
        .await?,
        client_secret: config_value(
            pool,
            secret_key,
            "GITHUB_CLIENT_SECRET",
            env("GITHUB_CLIENT_SECRET"),
        )
        .await?,
        organization_id: config_value(
            pool,
            secret_key,
            "GITHUB_ORGANIZATION_ID",
            env("GITHUB_ORGANIZATION_ID"),
        )
        .await?,
    })
}

fn pool_of(state: &AppState) -> Option<sqlx::PgPool> {
    state.pools().map(|pools| pools.primary().clone())
}

// ---------------------------------------------------------------------------
// Initiate (F10)
// ---------------------------------------------------------------------------

/// `GitHubOauthInitiateEndpoint.get` (`views/app/github.py:30-64`) and its
/// space twin (`views/space/github.py:30-62`).
///
/// Both write `session["host"]` on every GET; only the app surface stores
/// `next_path` (RAW — QUIRK-app-initiate-raw-next-path), and the space
/// twins never do (QUIRK-space-initiate-no-next-path). `INSTANCE_NOT_CONFIGURED`
/// (5000) fires before the provider constructor; the constructor's
/// `GITHUB_NOT_CONFIGURED` (5110) is caught into the same error channel.
/// Success is a 302 to the provider `auth_url` with `session["state"]`
/// set to fresh hex (`uuid.uuid4().hex`).
async fn initiate(
    state: &AppState,
    handle: &SessionHandle,
    headers: &HeaderMap,
    query: &HashMap<String, String>,
    is_space: bool,
) -> Response {
    let settings = state.settings();
    let base = if is_space {
        space_base(settings)
    } else {
        app_base(settings)
    };
    let allowed = allowed_hosts(settings);
    session_set(handle, "host", Value::String(base.clone()));

    // `next_path = request.GET.get("next_path")` (last value wins, like
    // Django's `QueryDict.get`).
    let next_path = query.get("next_path").cloned();
    if !is_space {
        if let Some(path) = next_path.as_deref() {
            if !path.is_empty() {
                session_set(handle, "next_path", Value::String(path.to_owned()));
            }
        }
    }

    let Some(pool) = pool_of(state) else {
        return server_error();
    };
    // `instance = Instance.objects.first()`; `None or not is_setup_done`
    // answers 5000. A database failure is uncaught in Python (500).
    match instance_setup_done(&pool).await {
        Ok(true) => {}
        Ok(false) => {
            let exc = oauth_error::AuthenticationException::new(
                oauth_error::error_code_by_name("INSTANCE_NOT_CONFIGURED").unwrap_or(5000),
                "INSTANCE_NOT_CONFIGURED".to_owned(),
                Vec::new(),
            );
            return redirect_response(error_location(&base, next_path.as_deref(), &exc, &allowed));
        }
        Err(_) => return server_error(),
    }

    let secret = settings.secret_key.clone();
    let config = match github_config(&pool, &secret).await {
        Ok(config) => config,
        Err(_) => return server_error(),
    };
    // `GitHubOAuthProvider(request, state)` raises
    // `GITHUB_NOT_CONFIGURED` when the id/secret pair is falsy
    // (`github.py:52-57`); the org id only widens the scope.
    if !providers::github_configured(config.client_id.as_deref(), config.client_secret.as_deref()) {
        let exc = github_not_configured();
        return redirect_response(error_location(&base, next_path.as_deref(), &exc, &allowed));
    }
    let state_hex = Uuid::new_v4().simple().to_string();
    session_set(handle, "state", Value::String(state_hex.clone()));
    let auth_url = providers::github_auth_url(
        config.client_id.as_deref().unwrap_or(""),
        is_secure_request(headers, settings),
        &request_host(headers),
        &state_hex,
        config.organization_id.as_deref(),
    );
    redirect_response(auth_url)
}

/// `GET /auth/github/` (`authentication/urls.py:92`).
async fn app_initiate(
    State(state): State<AppState>,
    extension: Option<Extension<SessionHandle>>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    initiate(&state, &session_handle(extension), &headers, &query, false).await
}

/// `GET /auth/spaces/github/` (`authentication/urls.py:96`).
async fn space_initiate(
    State(state): State<AppState>,
    extension: Option<Extension<SessionHandle>>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    initiate(&state, &session_handle(extension), &headers, &query, true).await
}

// ---------------------------------------------------------------------------
// Callback error branches (F11): state-mismatch, then missing-code
// ---------------------------------------------------------------------------

/// The two pre-provider guards both app and space callbacks share in
/// order (`views/app/github.py:67-89`): a `state` that does not equal
/// `session.get("state", "")` answers 5120, then a missing `code` answers
/// 5120 — each redirecting through `get_safe_redirect_url` with the
/// session `next_path`.
fn callback_guard_error(
    base_url: &str,
    session_next_path: Option<&str>,
    allowed: &[String],
) -> Response {
    redirect_response(error_location(
        base_url,
        session_next_path,
        &github_provider_error(),
        allowed,
    ))
}

// ---------------------------------------------------------------------------
// Callback success path: exchange (F4 shapes, transport like `requests`)
// ---------------------------------------------------------------------------

/// Callback failure: a rendered `AuthenticationException` (→ 302 with its
/// code) or an uncaught failure (→ Django's 500).
enum CallbackFailure {
    Auth(oauth_error::AuthenticationException),
    Server,
}

impl From<oauth_error::AuthenticationException> for CallbackFailure {
    fn from(exc: oauth_error::AuthenticationException) -> Self {
        CallbackFailure::Auth(exc)
    }
}

/// Python `str(value)` for the `Bearer {token}` / `f"{...}"` interpolations
/// (`oauth.py:88`, `github.py:138`): `None` renders as `"None"`.
fn python_str(value: &Value) -> String {
    match value {
        Value::Null => "None".to_owned(),
        Value::Bool(true) => "True".to_owned(),
        Value::Bool(false) => "False".to_owned(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// The exchanged github credentials (`authenticate()` through
/// `set_user_data`, before `complete_login_or_signup`).
struct GithubAuth {
    tokens: providers::TokenData,
    user_data: providers::ProviderUserData,
}

/// Test-only base URL for the four github OAuth endpoints (contract +
/// unit stubs). Unset in production: both backends hardcode
/// `https://github.com` / `https://api.github.com`, so without this the
/// exchange legs are unstubbable (PIDASHCONV-1472 precedent:
/// `PIDASH_GITHUB_API_BASE` for the job transports). When set — e.g. to
/// `http://127.0.0.1:<stub-port>` — the token, userinfo, emails and
/// org-membership URLs are built under it instead of the production
/// hosts. Read per exchange, so contract servers pick it up from boot
/// env.
fn oauth_stub_base() -> Option<String> {
    std::env::var("PIDASH_GITHUB_OAUTH_BASE")
        .ok()
        .filter(|s| !s.is_empty())
}

/// The four endpoint URLs for one exchange: the production consts by
/// default, or stubbed under `oauth_base` when the test override is set
/// (one stub serves all four paths).
struct GithubUrls {
    token: String,
    userinfo: String,
    emails: String,
    org_membership_base: String,
}

fn github_urls(oauth_base: Option<&str>) -> GithubUrls {
    match oauth_base {
        Some(base) => {
            let base = base.trim_end_matches('/');
            GithubUrls {
                token: format!("{base}/login/oauth/access_token"),
                userinfo: format!("{base}/user"),
                emails: format!("{base}/user/emails"),
                org_membership_base: format!("{base}/orgs"),
            }
        }
        None => GithubUrls {
            token: providers::GITHUB_TOKEN_URL.to_owned(),
            userinfo: providers::GITHUB_USERINFO_URL.to_owned(),
            emails: providers::GITHUB_EMAILS_URL.to_owned(),
            org_membership_base: providers::GITHUB_ORG_MEMBERSHIP_URL.to_owned(),
        },
    }
}

/// `GitHubOAuthProvider.authenticate()` (`github.py:84-182` over
/// `adapter/oauth.py:66-100`).
///
/// Transport mirrors `requests` exactly: no timeout on the token/userinfo
/// calls; transport, status, body-read and decode failures all raise the
/// provider error (5120), because `response.json()` sits inside the
/// `try ... except requests.RequestException` and `JSONDecodeError` has
/// subclassed `RequestException` since requests 2.27. The org-membership
/// GET has no `try` at all (`github.py:137-143`), so its transport
/// failure is a 500 — only a non-200 *status* raises
/// `GITHUB_USER_NOT_IN_ORG` (5122).
async fn exchange_github(
    client_id: &str,
    client_secret: &str,
    organization_id: Option<&str>,
    code: &str,
    redirect_uri: &str,
) -> Result<GithubAuth, CallbackFailure> {
    let stub_base = oauth_stub_base();
    exchange_github_with_base(
        client_id,
        client_secret,
        organization_id,
        code,
        redirect_uri,
        stub_base.as_deref(),
    )
    .await
}

/// [`exchange_github`] with the endpoint base pinned: `None` is the
/// production-host call above; `Some(http://127.0.0.1:<port>)` drives a
/// local stub (unit tests call this directly, so no test mutates process
/// env).
async fn exchange_github_with_base(
    client_id: &str,
    client_secret: &str,
    organization_id: Option<&str>,
    code: &str,
    redirect_uri: &str,
    oauth_base: Option<&str>,
) -> Result<GithubAuth, CallbackFailure> {
    let provider_error = || CallbackFailure::Auth(exchange::map_exchange_error("github"));
    let http = reqwest::Client::new();
    let GithubUrls {
        token: token_url,
        userinfo: userinfo_url,
        emails: emails_url,
        org_membership_base,
    } = github_urls(oauth_base);

    // `set_token_data` (`github.py:84-89`): form POST with
    // `{"Accept": "application/json"}`.
    let post_pairs =
        providers::github_token_post_data(code, client_id, client_secret, redirect_uri);
    let post_refs: Vec<(&str, &str)> = post_pairs.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let token_response = http
        .post(token_url)
        .header("Accept", "application/json")
        .header("Content-Type", "application/x-www-form-urlencoded")
        .body(providers::urlencode(&post_refs))
        .send()
        .await
        .map_err(|_| provider_error())?;
    // `raise_for_status()` is inside the `try` (`oauth.py:75-84`).
    let token_response = token_response
        .error_for_status()
        .map_err(|_| provider_error())?;
    // `.json()` is inside the `try` too (`oauth.py:75-84`), and
    // `JSONDecodeError` subclasses `RequestException`, so a non-JSON
    // body is the provider error — like the google/gitlab/gitea ports.
    // (`reqwest` ships without its `json` feature here, so decode goes
    // through `bytes` + `serde_json`, with the same error mapping.)
    let token_bytes = token_response.bytes().await.map_err(|_| provider_error())?;
    let token_json: Value = serde_json::from_slice(&token_bytes).map_err(|_| provider_error())?;
    let tokens = providers::github_token_data(&token_json);

    // `get_user_response` (`oauth.py:86-100`).
    let userinfo_response = http
        .get(userinfo_url)
        .header(
            "Authorization",
            format!("Bearer {}", python_str(&tokens.access_token)),
        )
        .send()
        .await
        .map_err(|_| provider_error())?;
    let userinfo_response = userinfo_response
        .error_for_status()
        .map_err(|_| provider_error())?;
    let userinfo_bytes = userinfo_response
        .bytes()
        .await
        .map_err(|_| provider_error())?;
    let userinfo: Value = serde_json::from_slice(&userinfo_bytes).map_err(|_| provider_error())?;

    // Org gate (`github.py:145-160`): only when an organization id is set;
    // a non-200 membership status raises 5122, transport failure escapes.
    if organization_id.is_some_and(|org| !org.is_empty()) {
        let org = organization_id.unwrap_or("");
        let login = userinfo.get("login").and_then(|v| v.as_str()).unwrap_or("");
        let membership_url = providers::github_membership_url(&org_membership_base, org, login);
        let membership = http
            .get(membership_url)
            .header(
                "Authorization",
                format!("Bearer {}", python_str(&tokens.access_token)),
            )
            .send()
            .await
            .map_err(|_| CallbackFailure::Server)?;
        if !providers::is_org_member(membership.status().as_u16()) {
            return Err(CallbackFailure::Auth(
                oauth_error::AuthenticationException::new(
                    oauth_error::error_code_by_name("GITHUB_USER_NOT_IN_ORG").unwrap_or(5122),
                    "GITHUB_USER_NOT_IN_ORG".to_owned(),
                    Vec::new(),
                ),
            ));
        }
    }

    // `__get_email` (`github.py:108-135`): transport → 5120, non-list or
    // missing primary → 5120, and decode failure → 5120 as well
    // (`requests.get(...).json()` is inside the `try`). The status is
    // never checked (`raise_for_status` is absent there, unlike the token
    // and userinfo legs), so a non-2xx body decodes like any other.
    let emails_response = http
        .get(emails_url)
        .header(
            "Authorization",
            format!("Bearer {}", python_str(&tokens.access_token)),
        )
        .header("Accept", "application/json")
        .send()
        .await
        .map_err(|_| provider_error())?;
    let emails_bytes = emails_response
        .bytes()
        .await
        .map_err(|_| provider_error())?;
    let emails: Value = serde_json::from_slice(&emails_bytes).map_err(|_| provider_error())?;
    let email =
        providers::github_primary_email(&emails).map_err(|_| exchange::map_github_email_error())?;

    // `set_user_data` (`github.py:162-182`).
    let user_data = providers::github_user_data(&userinfo, email);
    Ok(GithubAuth { tokens, user_data })
}

/// `sanitize_email` (`adapter/base.py:sanitize_email`): falsy input fails
/// with 5005 `INVALID_EMAIL` carrying the RAW payload; otherwise
/// `str(email).lower().strip()` is validated and the reject payload
/// carries the NORMALIZED string. (`str()` rendering is exact for the
/// string/bool/number shapes the providers emit; exotic JSON shapes are
/// unreachable here.)
fn sanitize_email(email: &Value) -> Result<String, oauth_error::AuthenticationException> {
    let code = opendash_services::auth_session::shapes::error_code("INVALID_EMAIL").unwrap_or(5005);
    let invalid = |payload: Value| {
        oauth_error::AuthenticationException::new(
            code,
            "INVALID_EMAIL".to_owned(),
            vec![("email".to_owned(), payload)],
        )
    };
    if !providers::json_truthy(email) {
        return Err(invalid(email.clone()));
    }
    let normalized = python_str(email).to_lowercase();
    let normalized = normalized.trim().to_owned();
    if !crate::license::handlers_auth_forms::email_is_valid(&normalized) {
        return Err(invalid(Value::String(normalized.clone())));
    }
    Ok(normalized)
}

/// `User.get_display_name` (`db/models/user.py:190-197`): the local part
/// when the address splits into exactly two `@` parts, else six random
/// ASCII letters.
fn display_name_for_email(email: &str) -> String {
    let parts: Vec<&str> = email.split('@').collect();
    if parts.len() == 2 {
        return parts[0].to_owned();
    }
    random_letters(6)
}

/// Six random letters (`random.choice(string.ascii_letters)` × 6,
/// `user.py:192,196`): drawn from uuid4 hex here — still six random
/// ASCII alphanumerics, and the value is never observed (it only feeds
/// `display_name` when the email has no single `@`).
fn random_letters(n: usize) -> String {
    Uuid::new_v4()
        .simple()
        .to_string()
        .chars()
        .take(n)
        .collect()
}

/// `User.save()` display-name backfill (`db/models/user.py:177-182`): a
/// blank name becomes `email.split("@")[0]`. `len(split)` is never 0, so
/// the random-letters arm is dead here — unlike
/// [`display_name_for_email`], which keeps its `== 2` shape for the sync
/// path (`User.get_display_name`, `user.py:190-197`).
fn backfill_display_name(email: &str) -> String {
    email.split('@').next().unwrap_or_default().to_owned()
}

/// `User.save()` token rotation (`user.py:173-175`):
/// `uuid4().hex + uuid4().hex` — 64 lowercase hex chars.
fn rotated_token() -> String {
    format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())
}

// ---------------------------------------------------------------------------
// Callback success path: user resolution (`complete_login_or_signup`)
// ---------------------------------------------------------------------------

/// `make_password` salt (`BasePasswordHasher.salt()`, 128 bits): 22
/// alphanumerics drawn from uuid4 hex (the D-16 port documents the
/// alphabet as Django's).
fn password_salt() -> String {
    Uuid::new_v4()
        .simple()
        .to_string()
        .chars()
        .take(22)
        .collect()
}

/// `user.set_password(raw)` (`django/contrib/auth/hashers.py`,
/// PBKDF2-SHA256 at the project's iteration count — 600000 under the
/// pinned Django, per the D-16 port).
fn encode_password(password: &str) -> String {
    opendash_auth::password::hash_password(password, &password_salt(), 600_000)
}

/// Member `view_props`/`default_props` (`workspace.py:get_default_props`,
/// identical in `project.py:get_default_props` minus `display_properties`).
fn workspace_default_props() -> Value {
    serde_json::json!({
        "filters": {
            "priority": null, "state": null, "state_group": null,
            "assignees": null, "created_by": null, "labels": null,
            "start_date": null, "target_date": null, "subscriber": null,
        },
        "display_filters": {
            "group_by": null, "order_by": "-created_at", "type": null,
            "sub_issue": true, "show_empty_groups": true,
            "layout": "list", "calendar_date_range": "",
        },
        "display_properties": {
            "assignee": true, "attachment_count": true, "created_on": true,
            "due_date": true, "estimate": true, "key": true, "labels": true,
            "link": true, "priority": true, "start_date": true, "state": true,
            "sub_issue_count": true, "updated_on": true,
        },
    })
}

/// Project-member `view_props`/`default_props` (`project.py:get_default_props`).
fn project_default_props() -> Value {
    serde_json::json!({
        "filters": {
            "priority": null, "state": null, "state_group": null,
            "assignees": null, "created_by": null, "labels": null,
            "start_date": null, "target_date": null, "subscriber": null,
        },
        "display_filters": {
            "group_by": null, "order_by": "-created_at", "type": null,
            "sub_issue": true, "show_empty_groups": true,
            "layout": "list", "calendar_date_range": "",
        },
    })
}

/// What the callback needs back from user resolution: the row id plus the
/// password field the session hash is computed over.
struct ResolvedUser {
    id: Uuid,
    password_field: String,
}

/// Django `CharField.get_prep_value` str()s non-string values on save
/// (`Account.provider_account_id` is a `CharField`, `user.py`): github
/// userinfo ids are JSON numbers, so the stored — and looked-up — id is
/// their decimal form. The F6 kernel reads the id as `&str` only, so the
/// coercion happens here at the call site, before lookup and create.
fn coerce_provider_id(user_data: &mut Value) {
    let coerced = match user_data.get("user").and_then(|u| u.get("provider_id")) {
        None | Some(Value::String(_)) => None,
        Some(other) => Some(Value::String(python_str(other))),
    };
    if let Some(replacement) = coerced {
        if let Some(user) = user_data.get_mut("user").and_then(|u| u.as_object_mut()) {
            user.insert("provider_id".to_owned(), replacement);
        }
    }
}

// NOTE: the new-user INSERT, the `create_user_notification` post_save
// insert and the signup profile row moved to
// `domain::identity::create_user` (PIDASHCONV-1525).

/// `complete_login_or_signup` (`adapter/base.py`) for the github callback:
/// sanitize → find-or-create (signup gate, profile, avatar URL) → optional
/// IDP sync → login-stamp save → invite callback → account upsert.
///
/// * The `validate_password` arm of user creation is unreachable for this
///   provider: `is_password_autoset` is hardcoded `true` in
///   `github_user_data` (`github.py:179`), so creation always takes the
///   autoset arm (`set_password(uuid4hex)`, verified + autoset flags).
/// * Avatar upload (`download_and_upload_avatar`, `base.py`) runs through
///   the shared `auth_oauth` helper (SigV4 PUT + `FileAsset` row, exact
///   content-type match, `FILE_SIZE_LIMIT` cap): success sets
///   `avatar_asset_id`, any failure keeps the provider URL. The sync arm
///   deletes the old asset first (`delete_old_avatar`), like Python.
/// * `user_activation_email.delay` fires before the active flip for
///   pre-existing inactive users, and `track_event.delay` fires per
///   joined workspace next to its cache invalidation — real Postgres
///   queue publishes (`opendash_jobs::queue::enqueue`), like the google,
///   gitlab and gitea siblings. A publish failure 500s, as `.delay`
///   raising does in Python.
#[allow(clippy::too_many_arguments)]
async fn complete_login_or_signup(
    pool: &sqlx::PgPool,
    orm: &opendash_db::DatabaseConnection,
    secret_key: &str,
    headers: &HeaderMap,
    remote_addr: Option<&str>,
    auth: &GithubAuth,
    email: &str,
    site: &str,
    redis: Option<&RedisHandle>,
    client: &reqwest::Client,
    storage: &opendash_db::config::StorageSettings,
    scheme: &str,
    host: &str,
    max_bytes: u64,
) -> Result<ResolvedUser, CallbackFailure> {
    use opendash_services::domain::identity;
    let now = chrono::Utc::now();
    let user_data = &auth.user_data;
    let user_obj = &user_data.user;

    // `user = User.objects.filter(email=email).first()`;
    // `is_signup = bool(user)` — True when the user EXISTS
    // (QUIRK-is-signup-inverted, ported as-is).
    use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QuerySelect};
    let db = opendash_db::pool::sea_orm_connection(pool);
    let existing: Option<(Uuid, bool, String, String, bool, bool)> = users::Entity::find()
        .filter(users::Column::Email.eq(email))
        .one(&db)
        .await
        .map_err(opendash_db::orm_tx::into_sqlx)
        .map_err(|_| CallbackFailure::Server)?
        .map(|user| {
            (
                user.id,
                user.is_active,
                user.password,
                user.display_name,
                user.is_superuser,
                user.is_staff,
            )
        });
    let is_signup = existing.is_some();

    let (
        user_id,
        password_field,
        was_active,
        mut display_name,
        is_superuser,
        is_staff,
        signup_asset,
    ) = if let Some((id, active, password, display_name, is_superuser, is_staff)) = existing {
        (
            id,
            password,
            active,
            display_name,
            is_superuser,
            is_staff,
            None,
        )
    } else {
        // `__check_signup`: `ENABLE_SIGNUP == "0"` with no invite → 5030.
        let enable_signup = config_value(
            pool,
            secret_key,
            "ENABLE_SIGNUP",
            std::env::var("ENABLE_SIGNUP").ok(),
        )
        .await
        .map_err(|_| CallbackFailure::Server)?;
        if enable_signup.as_deref() == Some("0") {
            let invited: Option<Uuid> = workspace_member_invites::Entity::find()
                .filter(workspace_member_invites::Column::Email.eq(email))
                .filter(workspace_member_invites::Column::DeletedAt.is_null())
                .select_only()
                .column(workspace_member_invites::Column::Id)
                .limit(1)
                .into_tuple()
                .one(&db)
                .await
                .map_err(opendash_db::orm_tx::into_sqlx)
                .map_err(|_| CallbackFailure::Server)?;
            if invited.is_none() {
                return Err(CallbackFailure::Auth(
                    oauth_error::AuthenticationException::new(
                        opendash_services::auth_session::shapes::error_code("SIGNUP_DISABLED")
                            .unwrap_or(5035),
                        "SIGNUP_DISABLED".to_owned(),
                        vec![("email".to_owned(), Value::String(email.to_owned()))],
                    ),
                ));
            }
        }

        // Autoset arm (`base.py:complete_login_or_signup` new-user branch):
        // `username = uuid4().hex`, `set_password(uuid4().hex)`.
        let id = Uuid::new_v4();
        let username = Uuid::new_v4().simple().to_string();
        let password = encode_password(&Uuid::new_v4().simple().to_string());
        let first_name = user_obj
            .first_name
            .as_str()
            .map(str::to_owned)
            .unwrap_or_default();
        let last_name = user_obj
            .last_name
            .as_str()
            .map(str::to_owned)
            .unwrap_or_default();
        let avatar = user_obj.avatar.as_str().unwrap_or("").to_owned();
        // `User.save()` (`user.py:177-182`) backfills the blank
        // `display_name` from the email local part on the create save
        // (`base.py:328`); the row is inserted already backfilled.
        let display_name = backfill_display_name(email);
        // `User(...)` + first `save()` with the `post_save` preferences
        // row (`user.py:307`, before the avatar write below — same as the
        // email signup) and the adapter profile row, all inside
        // `domain::identity::create_user`.
        identity::create_user(
            orm,
            &identity::NewUser {
                id: Some(id),
                email,
                username,
                password_hash: password.clone(),
                first_name: &first_name,
                last_name: &last_name,
                display_name: display_name.clone(),
                // Django inserts `''` (the field default, `user.py:68`)
                // and persists the provider URL after the insert
                // (`base.py:330-340`; PIDASHCONV-1560).
                avatar: "",
                is_email_verified: true,
                is_password_autoset: true,
                last_active: Some(now),
                login_ip: Some(""),
                login_uagent: Some(""),
                is_bot: false,
                now,
                profile: Some(identity::NewProfile {
                    company_name: "",
                    background_color: format!(
                        "#{}",
                        Uuid::new_v4()
                            .simple()
                            .to_string()
                            .chars()
                            .take(6)
                            .collect::<String>()
                    ),
                }),
            },
        )
        .await
        .map_err(|_| CallbackFailure::Server)?;

        // `avatar_asset = download_and_upload_avatar(...)` (`base.py:330-339`):
        // the provider URL lands first (the INSERT stored `''`), then
        // success sets the FK too; failure keeps the stamped URL. No old
        // avatar exists to delete (same shape as the google signup).
        let mut created_asset = None;
        if !avatar.is_empty() {
            identity::stamp_avatar_url(&opendash_db::pool::sea_orm_connection(pool), id, &avatar)
                .await
                .map_err(|_| CallbackFailure::Server)?;
            if let Some(asset_id) = super::download_and_upload_avatar(
                client, pool, storage, scheme, host, "github", &avatar, id, max_bytes, now,
            )
            .await
            {
                identity::stamp_avatar_asset(
                    &opendash_db::pool::sea_orm_connection(pool),
                    id,
                    asset_id,
                )
                .await
                .map_err(|_| CallbackFailure::Server)?;
                created_asset = Some(asset_id);
            }
        }
        // Created active (`is_active` defaults True, `user.py`), so the
        // activation branch below never fires for new users — as in Python.
        (
            id,
            password,
            true,
            display_name,
            false,
            false,
            created_asset,
        )
    };

    // IDP sync (`base.py:sync_user_data`): `check_sync_enabled() and not
    // is_signup` — with the inverted flag this runs for NEW users.
    let sync_enabled = config_value(
        pool,
        secret_key,
        "ENABLE_GITHUB_SYNC",
        std::env::var("ENABLE_GITHUB_SYNC").ok(),
    )
    .await
    .map_err(|_| CallbackFailure::Server)?;
    if sync_enabled.as_deref() == Some("1") && !is_signup {
        let first_name = user_obj
            .first_name
            .as_str()
            .map(str::to_owned)
            .unwrap_or_default();
        let last_name = user_obj
            .last_name
            .as_str()
            .map(str::to_owned)
            .unwrap_or_default();
        let avatar = user_obj.avatar.as_str().unwrap_or("").to_owned();
        // The sync save (`base.py:286`) overwrites the name via
        // `get_display_name`; its `is_staff` arm no-ops (only new,
        // never-superuser rows reach this branch).
        display_name = display_name_for_email(email);
        // `delete_old_avatar` + `download_and_upload_avatar`
        // (`base.py:278-284`): the just-uploaded signup asset is the old
        // avatar here. On success only the FK moves — `avatar` keeps the
        // `''` the delete wrote; the provider URL lands only when the
        // upload fails.
        super::delete_old_avatar(
            client,
            pool,
            storage,
            scheme,
            host,
            user_id,
            signup_asset,
            now,
        )
        .await;
        match super::download_and_upload_avatar(
            client, pool, storage, scheme, host, "github", &avatar, user_id, max_bytes, now,
        )
        .await
        {
            Some(asset_id) => {
                identity::sync_user_data(
                    &opendash_db::pool::sea_orm_connection(pool),
                    user_id,
                    &identity::SyncUpdate {
                        first_name: &first_name,
                        last_name: &last_name,
                        display_name: &display_name,
                        avatar: None,
                        avatar_asset_id: Some(Some(asset_id)),
                        is_staff: None,
                        touch_updated_at: true,
                        now,
                    },
                )
                .await
                .map_err(|_| CallbackFailure::Server)?;
            }
            None => {
                identity::sync_user_data(
                    &opendash_db::pool::sea_orm_connection(pool),
                    user_id,
                    &identity::SyncUpdate {
                        first_name: &first_name,
                        last_name: &last_name,
                        display_name: &display_name,
                        avatar: Some(&avatar),
                        avatar_asset_id: None,
                        is_staff: None,
                        touch_updated_at: true,
                        now,
                    },
                )
                .await
                .map_err(|_| CallbackFailure::Server)?;
            }
        }
    }

    // `save_user_data` (`base.py:220-234`): login stamps; inactive users
    // are flipped active. The save (`base.py:233`) then runs `User.save()`
    // (`user.py:169-187`): `token_updated_at` is set, so the token rotates;
    // a blank `display_name` backfills from the email local part; `is_staff`
    // syncs from `is_superuser`.
    // The activation mail fires BEFORE the active flip while the row still
    // shows inactive (QUIRK-activation-order). A publish failure raises in
    // Python (`.delay` propagates), so it 500s here too.
    if !was_active {
        enqueue_activation_email(pool, site, user_id).await?;
    }

    // Login stamps + the active flip. `None` binds NULL into the NOT NULL
    // stamp columns, raising into the same 500 Python hits.
    let ip = client_ip(headers, remote_addr);
    let uagent = user_agent(headers);
    let token = rotated_token();
    let display_name = if display_name.is_empty() {
        backfill_display_name(email)
    } else {
        display_name
    };
    let is_staff = is_staff || is_superuser;
    identity::save_user_data(
        &opendash_db::pool::sea_orm_connection(pool),
        user_id,
        &identity::LoginStamps {
            medium: Some("github"),
            login_ip: ip.as_deref(),
            login_uagent: uagent.as_deref(),
            avatar: None,
            avatar_asset_id: None,
            display_name: Some(identity::DisplayNameUpdate::Bound(&display_name)),
            is_staff: Some(identity::StaffSync::Value(is_staff)),
            touch_updated_at: true,
            rotated_token: &token,
            now,
        },
    )
    .await
    .map_err(|_| CallbackFailure::Server)?;

    // `post_user_auth_workflow` → `process_workspace_project_invitations`
    // (`workspace_project_join.py`, full file): accepted workspace invites
    // become members (`bulk_create(ignore_conflicts=True)`), then each
    // joined workspace emits its cache invalidation + `track_event`,
    // then accepted project invites become workspace + project members
    // (role clamped to 5/15), then both invite sets soft-delete.
    process_invitations(pool, redis, email, user_id, now)
        .await
        .map_err(|_| CallbackFailure::Server)?;

    // `create_update_account` (F6 kernel, BUG-6 swallow preserved inside).
    let tokens = account_queries::TokenFields {
        access_token: auth.tokens.access_token.as_str().map(str::to_owned),
        refresh_token: auth.tokens.refresh_token.as_str().map(str::to_owned),
        access_token_expired_at: auth.tokens.access_token_expired_at,
        refresh_token_expired_at: auth.tokens.refresh_token_expired_at,
        id_token: auth.tokens.id_token.as_str().map(str::to_owned),
    };
    let mut user_data_value =
        serde_json::to_value(&auth.user_data).map_err(|_| CallbackFailure::Server)?;
    coerce_provider_id(&mut user_data_value);
    // The looked-up row's `created_at`/`metadata` ride into the update
    // side (Django's `.save()` rewrites them unchanged); absent, the
    // ported defaults apply (PIDASHCONV-1363, as `oauth_google.rs`).
    let provider_id = account_queries::lookup_provider_id(&user_data_value).unwrap_or("");
    let prior: Option<(chrono::DateTime<chrono::Utc>, Value)> = if provider_id.is_empty() {
        None
    } else {
        use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
        let db = opendash_db::pool::sea_orm_connection(pool);
        let model = accounts::Entity::find()
            .filter(accounts::Column::UserId.eq(user_id))
            .filter(accounts::Column::Provider.eq("github"))
            .filter(accounts::Column::ProviderAccountId.eq(provider_id))
            .limit(1)
            .one(&db)
            .await
            .map_err(opendash_db::orm_tx::into_sqlx);
        model
            .map_err(|_| CallbackFailure::Server)?
            .map(|m| (m.created_at.with_timezone(&chrono::Utc), m.metadata))
    };
    let mut conn = pool.acquire().await.map_err(|_| CallbackFailure::Server)?;
    let existing = prior.map(|(created_at, metadata)| account_queries::ExistingAccount {
        created_at,
        metadata,
    });
    account_queries::create_update_account(
        &opendash_db::orm_tx::TxConn::new(&mut conn),
        user_id,
        "github",
        &user_data_value,
        &tokens,
        now,
        Uuid::new_v4(),
        existing,
    )
    .await
    .map_err(|_| CallbackFailure::Server)?;

    Ok(ResolvedUser {
        id: user_id,
        password_field,
    })
}

/// `user_activation_email.delay(current_site, user.id)` (`base.py:230`):
/// positional args, empty kwargs, enqueued through the Postgres queue
/// for the worker to forward. A publish failure raises in Python, so
/// it surfaces as a 500 here too.
async fn enqueue_activation_email(
    pool: &sqlx::PgPool,
    site: &str,
    user_id: Uuid,
) -> Result<(), CallbackFailure> {
    let emit = opendash_services::auth_session::tasks::UserActivationEmailEmit {
        current_site: site.to_owned(),
        user_id: user_id.to_string(),
    };
    let message =
        opendash_jobs::TaskMessage::new(emit.task_name(), emit.args(), Default::default());
    let job = opendash_jobs::queue::NewJob::new(
        message.task.clone(),
        serde_json::Value::Array(message.args.clone()),
        serde_json::Value::Object(message.kwargs.clone()),
    );
    opendash_jobs::queue::enqueue(pool, &job)
        .await
        .map_err(|_| CallbackFailure::Server)?;
    Ok(())
}

/// `invalidate_cache_directly(path, url_params=False, user=False,
/// multiple=True)` (`utils/cache.py:54-69` +
/// `workspace_project_join.py:39-44`): `user=False` forces
/// `auth_header=None`, so the key is the bare
/// `/api/workspaces/{slug}/members/` path; `multiple=True` deletes every
/// key matching `*{key}*` (`KEYS` + `DEL`).
fn workspace_members_cache_pattern(workspace_slug: &str) -> String {
    format!("*/api/workspaces/{workspace_slug}/members/*")
}

/// `str(timezone.now().isoformat())` (`workspace_project_join.py:54`):
/// six fractional digits when the instant carries microseconds, none
/// when it lands exactly on a second — the magic-slice conditional.
fn format_joined_at(now: chrono::DateTime<chrono::Utc>) -> String {
    if now.timestamp_subsec_micros() == 0 {
        now.format("%Y-%m-%dT%H:%M:%S%:z").to_string()
    } else {
        now.format("%Y-%m-%dT%H:%M:%S%.6f%:z").to_string()
    }
}

/// `track_event.delay(user_id=..., event_name=...,
/// slug=..., event_properties=...)` (`workspace_project_join.py:45-56`,
/// keyword args) for one joined workspace, enqueued through the
/// Postgres queue. A publish failure raises in Python, so it surfaces
/// as a 500 here too.
async fn enqueue_join_event(
    pool: &sqlx::PgPool,
    user_id: Uuid,
    workspace_id: Uuid,
    workspace_slug: &str,
    role: i16,
    joined_at: &str,
) -> Result<(), sqlx::Error> {
    let call = opendash_services::auth_session::queries::workspace_join_track_event_call(
        &user_id.to_string(),
        &workspace_id.to_string(),
        workspace_slug,
        i32::from(role),
        joined_at,
    );
    let kwargs = call.as_object().cloned().unwrap_or_default();
    let message = opendash_jobs::TaskMessage::new(
        "open_dash.bgtasks.event_tracking_task.track_event",
        Vec::new(),
        kwargs,
    );
    let job = opendash_jobs::queue::NewJob::new(
        message.task.clone(),
        serde_json::Value::Array(message.args.clone()),
        serde_json::Value::Object(message.kwargs.clone()),
    );
    opendash_jobs::queue::enqueue(pool, &job).await?;
    Ok(())
}

/// `process_workspace_project_invitations`
/// (`authentication/utils/workspace_project_join.py`, full file).
async fn process_invitations(
    pool: &sqlx::PgPool,
    redis: Option<&RedisHandle>,
    email: &str,
    user_id: Uuid,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<(), sqlx::Error> {
    use sea_orm::{
        ColumnTrait, EntityTrait, JoinType, QueryFilter, QueryOrder, QuerySelect, RelationTrait,
    };
    let db = opendash_db::pool::sea_orm_connection(pool);
    // Accepted workspace invites → members, `ignore_conflicts=True`.
    // Newest first (`Meta.ordering = ("-created_at",)`); the slug rides
    // along for the per-invite cache invalidation + event below.
    let workspace_invites: Vec<(Uuid, i16, String)> = workspace_member_invites::Entity::find()
        .join(
            JoinType::InnerJoin,
            workspace_member_invites::Relation::Workspaces.def(),
        )
        .select_only()
        .columns([
            workspace_member_invites::Column::WorkspaceId,
            workspace_member_invites::Column::Role,
        ])
        .column_as(workspaces::Column::Slug, "slug")
        .filter(workspace_member_invites::Column::Email.eq(email))
        .filter(workspace_member_invites::Column::Accepted.eq(true))
        .filter(workspace_member_invites::Column::DeletedAt.is_null())
        .order_by_desc(workspace_member_invites::Column::CreatedAt)
        .into_tuple()
        .all(&db)
        .await
        .map_err(opendash_db::orm_tx::into_sqlx)?;
    for (workspace_id, role, _slug) in &workspace_invites {
        let view_props = workspace_default_props();
        let issue_props = serde_json::json!({"subscribed": true, "assigned": true, "created": true, "all_issues": true});
        members::add(
            &opendash_db::pool::sea_orm_connection(pool),
            &members::NewMember {
                workspace_id: *workspace_id,
                user_id: Some(user_id),
                role: *role,
                company_role: None,
                created_by: None,
                view_props: &view_props,
                default_props: &view_props,
                issue_props: &issue_props,
                now,
                ignore_conflicts: true,
                db_now: false,
            },
        )
        .await?;
    }
    // Per-invite cache invalidation + `track_event`, newest first (the
    // bulk above commits first, `workspace_project_join.py:26-56` order).
    // Any Redis or queue failure raises into the 500 Python hits (the
    // call site maps every error to `CallbackFailure::Server`, so the
    // `sqlx::Error` variant below is never observed).
    for (workspace_id, role, slug) in &workspace_invites {
        let handle = redis.ok_or(sqlx::Error::PoolTimedOut)?;
        handle
            .invalidate_matching(&workspace_members_cache_pattern(slug))
            .await
            .map_err(|_| sqlx::Error::PoolTimedOut)?;
        // `joined_at` is stamped per invite (`:54` calls
        // `timezone.now()` on every iteration).
        let joined_at = format_joined_at(chrono::Utc::now());
        enqueue_join_event(pool, user_id, *workspace_id, slug, *role, &joined_at).await?;
    }

    // Accepted project invites → workspace members (role clamped to 5/15)
    // + project members, `ignore_conflicts=True` on both. Two phases, not
    // one loop: Django commits every project-arm `workspace_members` row
    // before the `project_members` bulk below (PIDASHCONV-1359 — a
    // per-invite loop aborts on `?` after the first workspace, so a user
    // invited in several workspaces only ever joins the first).
    // `workspace_project_join.py:76-87` sets `project_id` on every
    // `ProjectMember` row (Django main; PB-1008 retired), so the join
    // succeeds and the invite is consumed.
    let project_invites: Vec<(Uuid, Uuid, i16, Option<Uuid>)> =
        project_member_invites::Entity::find()
            .select_only()
            .columns([
                project_member_invites::Column::WorkspaceId,
                project_member_invites::Column::ProjectId,
                project_member_invites::Column::Role,
                project_member_invites::Column::CreatedById,
            ])
            .filter(project_member_invites::Column::Email.eq(email))
            .filter(project_member_invites::Column::Accepted.eq(true))
            .filter(project_member_invites::Column::DeletedAt.is_null())
            .into_tuple()
            .all(&db)
            .await
            .map_err(opendash_db::orm_tx::into_sqlx)?;
    for (workspace_id, _project_id, role, created_by) in &project_invites {
        let clamped = if *role == 5 || *role == 15 { *role } else { 15 };
        let view_props = workspace_default_props();
        let issue_props = serde_json::json!({"subscribed": true, "assigned": true, "created": true, "all_issues": true});
        members::add(
            &opendash_db::pool::sea_orm_connection(pool),
            &members::NewMember {
                workspace_id: *workspace_id,
                user_id: Some(user_id),
                role: clamped,
                company_role: None,
                created_by: *created_by,
                view_props: &view_props,
                default_props: &view_props,
                issue_props: &issue_props,
                now,
                ignore_conflicts: true,
                db_now: false,
            },
        )
        .await?;
    }
    for (workspace_id, project_id, role, created_by) in &project_invites {
        let clamped = if *role == 5 || *role == 15 { *role } else { 15 };
        let prefs = serde_json::json!({"pages": {"block_display": true},
                    "navigation": {"default_tab": "work_items", "hide_in_more_menu": []}});
        opendash_services::domain::projects::members::add(
            &opendash_db::pool::sea_orm_connection(pool),
            &opendash_services::domain::projects::members::NewProjectMember {
                workspace_id: *workspace_id,
                project_id: Some(*project_id),
                user_id: Some(user_id),
                role: clamped,
                created_by: *created_by,
                view_props: &project_default_props(),
                default_props: &project_default_props(),
                preferences: &prefs,
                now,
                ignore_conflicts: true,
                db_now: false,
            },
        )
        .await?;
    }

    // Both invite sets soft-delete (queryset `.delete()` → `UPDATE
    // deleted_at`, `mixins.py:SoftDeletionQuerySet`).
    workspace_member_invites::Entity::update_many()
        .col_expr(
            workspace_member_invites::Column::DeletedAt,
            sea_orm::sea_query::Expr::value(now),
        )
        .filter(workspace_member_invites::Column::Email.eq(email))
        .filter(workspace_member_invites::Column::Accepted.eq(true))
        .filter(workspace_member_invites::Column::DeletedAt.is_null())
        .exec(&db)
        .await
        .map_err(opendash_db::orm_tx::into_sqlx)?;
    project_member_invites::Entity::update_many()
        .col_expr(
            project_member_invites::Column::DeletedAt,
            sea_orm::sea_query::Expr::value(now),
        )
        .filter(project_member_invites::Column::Email.eq(email))
        .filter(project_member_invites::Column::Accepted.eq(true))
        .filter(project_member_invites::Column::DeletedAt.is_null())
        .exec(&db)
        .await
        .map_err(opendash_db::orm_tx::into_sqlx)?;
    Ok(())
}

/// `get_redirection_path` (`authentication/utils/redirection_path.py:8-46`)
/// over the branch kernel: onboarding → last workspace → earliest active
/// membership → invitations → create-workspace. The slash-less targets
/// degrade to the bare base downstream (QUIRK-callback-final-validate).
async fn redirection_path(
    pool: &sqlx::PgPool,
    user_id: Uuid,
    email: &str,
) -> Result<String, sqlx::Error> {
    use sea_orm::{
        ColumnTrait, EntityTrait, JoinType, PaginatorTrait, QueryFilter, QueryOrder, QuerySelect,
        RelationTrait,
    };
    let db = opendash_db::pool::sea_orm_connection(pool);
    let profile: Option<(bool, Option<Uuid>)> = profiles::Entity::find()
        .filter(profiles::Column::UserId.eq(user_id))
        .select_only()
        .columns([
            profiles::Column::IsOnboarded,
            profiles::Column::LastWorkspaceId,
        ])
        .into_tuple()
        .one(&db)
        .await
        .map_err(opendash_db::orm_tx::into_sqlx)?;
    let (is_onboarded, last_workspace_id) = profile.unwrap_or((false, None));
    if !is_onboarded {
        return Ok("onboarding".to_owned());
    }
    if let Some(last_id) = last_workspace_id {
        let row: Option<String> = workspaces::Entity::find()
            .join(
                JoinType::InnerJoin,
                workspaces::Relation::WorkspaceMembers.def(),
            )
            .select_only()
            .column(workspaces::Column::Slug)
            .filter(workspace_members::Column::MemberId.eq(user_id))
            .filter(workspace_members::Column::IsActive.eq(true))
            .filter(workspace_members::Column::DeletedAt.is_null())
            .filter(workspaces::Column::Id.eq(last_id))
            .filter(workspaces::Column::DeletedAt.is_null())
            .limit(1)
            .into_tuple()
            .one(&db)
            .await
            .map_err(opendash_db::orm_tx::into_sqlx)?;
        if let Some(slug) = row {
            return Ok(slug);
        }
    }
    let fallback: Option<String> = workspaces::Entity::find()
        .join(
            JoinType::InnerJoin,
            workspaces::Relation::WorkspaceMembers.def(),
        )
        .select_only()
        .column(workspaces::Column::Slug)
        .filter(workspace_members::Column::MemberId.eq(user_id))
        .filter(workspace_members::Column::IsActive.eq(true))
        .filter(workspace_members::Column::DeletedAt.is_null())
        .filter(workspaces::Column::DeletedAt.is_null())
        .order_by_asc(workspaces::Column::CreatedAt)
        .limit(1)
        .into_tuple()
        .one(&db)
        .await
        .map_err(opendash_db::orm_tx::into_sqlx)?;
    if let Some(slug) = fallback {
        return Ok(slug);
    }
    let invites: u64 = workspace_member_invites::Entity::find()
        .filter(workspace_member_invites::Column::Email.eq(email))
        .filter(workspace_member_invites::Column::DeletedAt.is_null())
        .count(&db)
        .await
        .map_err(opendash_db::orm_tx::into_sqlx)?;
    if invites > 0 {
        return Ok("invitations".to_owned());
    }
    Ok("create-workspace".to_owned())
}

/// `device_info` half of `user_login`
/// (`authentication/utils/login.py:21-25`): the `login()` half (rotation,
/// the auth trio, `last_login`, the CSRF cookie) runs first via
/// [`super::login::login_session_keys`]; this writes only `device_info`,
/// then the session saves (the layer persists the mutated handle on
/// response).
fn login_session(
    handle: &SessionHandle,
    settings: &opendash_db::config::Settings,
    headers: &HeaderMap,
    remote_addr: Option<&str>,
    is_app: bool,
    is_space: bool,
) {
    let domain = if is_space {
        space_base(settings)
    } else if is_app {
        app_base(settings)
    } else {
        shapes::base_host(&host_settings(settings), false, false, false)
    };
    // `user_login` (`login.py:21-25`, D-16 `device_info` precedent): the
    // user-agent default is `""` when the header is absent (the login-stamp
    // `None` above stays NULL — different site, different parity).
    session_set(
        handle,
        "device_info",
        serde_json::json!({
            "user_agent": user_agent(headers).as_deref().unwrap_or(""),
            "ip_address": client_ip(headers, remote_addr),
            "domain": domain,
        }),
    );
}

// ---------------------------------------------------------------------------
// Callbacks (F11)
// ---------------------------------------------------------------------------

/// `GitHubCallbackEndpoint.get` (`views/app/github.py:67-106`): state
/// check, then missing-code check (both 5120), then the provider exchange
/// with `callback=post_user_auth_workflow`, `user_login(is_app=True)`,
/// and the safe redirect over `session_next_path or
/// get_redirection_path(user)`.
async fn app_callback(
    State(state): State<AppState>,
    extension: Option<Extension<SessionHandle>>,
    peer: ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let settings = state.settings();
    let base = app_base(settings);
    let allowed = allowed_hosts(settings);
    let handle = session_handle(extension);
    let session_next = session_get(&handle, "next_path");
    let stored_state = session_get(&handle, "state").unwrap_or_default();

    // State-check FIRST (`github.py:72-81`): `None != ""` fires it when
    // `?state` is absent, exactly like Python.
    if query.get("state").map(String::as_str) != Some(stored_state.as_str()) {
        return callback_guard_error(&base, session_next.as_deref(), &allowed);
    }
    if query
        .get("code")
        .map(String::as_str)
        .unwrap_or("")
        .is_empty()
    {
        return callback_guard_error(&base, session_next.as_deref(), &allowed);
    }
    let code = query.get("code").cloned().unwrap_or_default();

    let Some(pool) = pool_of(&state) else {
        return server_error();
    };
    let Some(orm) = state.orm().cloned() else {
        return server_error();
    };
    // `current_site` for the activation mail (`base_host(request)`,
    // `base.py:230`) and the cache handle for the per-invite member-list
    // invalidation (a missing handle 500s, like Python with its cache
    // backend down).
    let site = shapes::base_host(&host_settings(settings), false, false, false);
    let redis = state.redis();
    let secret = settings.secret_key.clone();
    // `REMOTE_ADDR` (`get_client_ip` fallback; serve installs the peer via
    // `into_make_service_with_connect_info`, so this is always present live).
    let remote = peer.0.ip().to_string();
    let remote_addr = Some(remote.as_str());
    let config = match github_config(&pool, &secret).await {
        Ok(config) => config,
        Err(_) => return server_error(),
    };
    // `GitHubOAuthProvider(request, code, callback)` raises
    // `GITHUB_NOT_CONFIGURED` inside the `try` (`github.py:52-57,92`),
    // caught into the error channel below.
    let redirect_uri = providers::redirect_uri(
        is_secure_request(&headers, settings),
        &request_host(&headers),
        "github",
    );
    let outcome: Result<(String, String), CallbackFailure> = async {
        if !providers::github_configured(
            config.client_id.as_deref(),
            config.client_secret.as_deref(),
        ) {
            return Err(github_not_configured().into());
        }
        let auth = exchange_github(
            config.client_id.as_deref().unwrap_or(""),
            config.client_secret.as_deref().unwrap_or(""),
            config.organization_id.as_deref(),
            &code,
            &redirect_uri,
        )
        .await?;
        let email = sanitize_email(&auth.user_data.email).map_err(CallbackFailure::Auth)?;
        // Avatar I/O inputs (`S3Storage(request, is_server=True)`,
        // `base.py:187`: MinIO's internal endpoint; the cap is
        // `DATA_UPLOAD_MAX_MEMORY_SIZE`, i.e. `FILE_SIZE_LIMIT`).
        // Bounded S3 client (60s/60s, PIDASHCONV-1728): the provider
        // download inherits a tighter 10s per-request timeout, while S3
        // PUT/HEAD/DELETE must not hang the callback indefinitely.
        let avatar_http = super::avatar_s3_client();
        let avatar_scheme = if is_secure_request(&headers, settings) {
            "https"
        } else {
            "http"
        };
        let avatar_host = request_host(&headers);
        let user = complete_login_or_signup(
            &pool,
            &orm,
            &secret,
            &headers,
            remote_addr,
            &auth,
            &email,
            &site,
            redis,
            &avatar_http,
            &settings.storage,
            avatar_scheme,
            &avatar_host,
            settings.file_size_limit.max(0) as u64,
        )
        .await?;
        // `user_login(is_app=True)`: the shared `login()` half first
        // (rotation, trio, `last_login`, CSRF cookie), then `device_info`.
        let csrf_cookie = super::login::login_session_keys(
            &handle,
            &pool,
            user.id,
            &user.password_field,
            secret.as_bytes(),
            settings,
            chrono::Utc::now(),
        )
        .await
        .map_err(|_| CallbackFailure::Server)?;
        login_session(&handle, settings, &headers, remote_addr, true, false);
        // `path = next_path or get_redirection_path(user)`
        // (`github.py:98-101`): the RAW session value (possibly "").
        let path = match session_next.as_deref() {
            Some(next) if !next.is_empty() => next.to_owned(),
            _ => redirection_path(&pool, user.id, &email)
                .await
                .map_err(|_| CallbackFailure::Server)?,
        };
        let allowed_refs: Vec<&str> = allowed.iter().map(String::as_str).collect();
        Ok((
            shapes::get_safe_redirect_url(&base, &path, &[], &allowed_refs),
            csrf_cookie,
        ))
    }
    .await;
    match outcome {
        Ok((url, csrf_cookie)) => {
            let mut response = redirect_response(url);
            super::login::push_cookie(&mut response, csrf_cookie);
            response
        }
        Err(CallbackFailure::Auth(exc)) => redirect_response(error_location(
            &base,
            session_next.as_deref(),
            &exc,
            &allowed,
        )),
        Err(CallbackFailure::Server) => server_error(),
    }
}

/// `GitHubCallbackSpaceEndpoint.get` (`views/space/github.py:65-104`):
/// QUIRK-space-callback-500 — the `base_host` local shadows the helper,
/// so every branch raises `TypeError` before responding. This handler
/// answers 500 for every GET, as-is. (Non-GET methods proxy to Django,
///
/// which owns the 405.)
async fn space_callback(
    State(_state): State<AppState>,
    extension: Option<Extension<SessionHandle>>,
    Query(_query): Query<HashMap<String, String>>,
) -> Response {
    // Touch the session/params shape for signature parity with the Python
    // view (`code`/`state` reads, `host`/`next_path` session reads), then
    // the shadowed `base_host(...)` call raises before any branch can
    // answer — Django's 500 on every input.
    let handle = session_handle(extension);
    let _ = session_get(&handle, "host");
    let _ = session_get(&handle, "next_path");
    let _ = session_get(&handle, "state");
    server_error()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The invite + redirection selects keep the raw-SQL shape: inner
    /// joins, live rows only, newest-first invites, the same filters
    /// and order (no database needed, orm-migration.md §3.2).
    #[test]
    fn invite_and_redirection_statement_shapes() {
        use opendash_db::entity::{
            project_member_invites, workspace_member_invites, workspace_members, workspaces,
        };
        use sea_orm::{
            ColumnTrait, DbBackend, EntityTrait, JoinType, QueryFilter, QueryOrder, QuerySelect,
            QueryTrait, RelationTrait,
        };
        let user_id = Uuid::nil();

        // Accepted workspace invites with slugs, newest first
        // (`Meta.ordering = ("-created_at",)`).
        let ws = workspace_member_invites::Entity::find()
            .join(
                JoinType::InnerJoin,
                workspace_member_invites::Relation::Workspaces.def(),
            )
            .select_only()
            .columns([
                workspace_member_invites::Column::WorkspaceId,
                workspace_member_invites::Column::Role,
            ])
            .column_as(workspaces::Column::Slug, "slug")
            .filter(workspace_member_invites::Column::Email.eq("a@b.test"))
            .filter(workspace_member_invites::Column::Accepted.eq(true))
            .filter(workspace_member_invites::Column::DeletedAt.is_null())
            .order_by_desc(workspace_member_invites::Column::CreatedAt)
            .build(DbBackend::Postgres)
            .to_string();
        assert!(ws.contains("INNER JOIN"), "ws join: {ws}");
        assert!(ws.contains("\"slug\""), "ws slug: {ws}");
        assert!(
            ws.contains("ORDER BY \"workspace_member_invites\".\"created_at\" DESC"),
            "ws newest-first order: {ws}"
        );

        // Accepted project invites, no order on this arm.
        let pr = project_member_invites::Entity::find()
            .select_only()
            .columns([
                project_member_invites::Column::WorkspaceId,
                project_member_invites::Column::ProjectId,
                project_member_invites::Column::Role,
                project_member_invites::Column::CreatedById,
            ])
            .filter(project_member_invites::Column::Email.eq("a@b.test"))
            .filter(project_member_invites::Column::Accepted.eq(true))
            .filter(project_member_invites::Column::DeletedAt.is_null())
            .build(DbBackend::Postgres)
            .to_string();
        assert!(!pr.contains("ORDER BY"), "pr unordered: {pr}");
        assert!(pr.contains("\"deleted_at\" IS NULL"), "pr live rows: {pr}");

        // Redirection last-workspace lookup: joined, both live,
        // LIMIT 1, no order.
        let last_id = Uuid::nil();
        let last = workspaces::Entity::find()
            .join(
                JoinType::InnerJoin,
                workspaces::Relation::WorkspaceMembers.def(),
            )
            .select_only()
            .column(workspaces::Column::Slug)
            .filter(workspace_members::Column::MemberId.eq(user_id))
            .filter(workspace_members::Column::IsActive.eq(true))
            .filter(workspace_members::Column::DeletedAt.is_null())
            .filter(workspaces::Column::Id.eq(last_id))
            .filter(workspaces::Column::DeletedAt.is_null())
            .limit(1)
            .build(DbBackend::Postgres)
            .to_string();
        assert!(last.contains("INNER JOIN"), "last join: {last}");
        assert!(last.contains("LIMIT 1"), "last limit: {last}");
        assert!(!last.contains("ORDER BY"), "last unordered: {last}");

        // Redirection fallback: earliest-created workspace first.
        let fallback = workspaces::Entity::find()
            .join(
                JoinType::InnerJoin,
                workspaces::Relation::WorkspaceMembers.def(),
            )
            .select_only()
            .column(workspaces::Column::Slug)
            .filter(workspace_members::Column::MemberId.eq(user_id))
            .filter(workspace_members::Column::IsActive.eq(true))
            .filter(workspace_members::Column::DeletedAt.is_null())
            .filter(workspaces::Column::DeletedAt.is_null())
            .order_by_asc(workspaces::Column::CreatedAt)
            .limit(1)
            .build(DbBackend::Postgres)
            .to_string();
        assert!(
            fallback.contains("ORDER BY \"workspaces\".\"created_at\" ASC"),
            "fallback order: {fallback}"
        );
        assert!(fallback.contains("LIMIT 1"), "fallback limit: {fallback}");
    }

    #[test]
    fn overlong_redirect_location_answers_400() {
        let long = format!("http://app.test/?{}", "a".repeat(17_000));
        assert_eq!(redirect_response(long).status(), StatusCode::BAD_REQUEST);
        assert_eq!(
            redirect_response("http://app.test/?next_path=/x".to_owned()).status(),
            StatusCode::FOUND
        );
    }

    fn test_settings() -> opendash_db::config::Settings {
        // No `WEB_URL`: `get_allowed_hosts` allows only
        // `WEB_URL or APP_BASE_URL` plus the space/admin bases
        // (`path_validator.py:70-86`), so setting both would push the app
        // base out of the allowlist — exactly like Python.
        let mut vars = HashMap::new();
        vars.insert("APP_BASE_URL".to_owned(), "http://app.test".to_owned());
        vars.insert("SPACE_BASE_URL".to_owned(), "http://space.test".to_owned());
        opendash_db::config::Settings::from_map_with(
            &vars,
            opendash_db::config::Profile::Common,
            &opendash_db::config::NoOverlay,
        )
        .expect("test settings")
    }

    fn test_state() -> AppState {
        AppState::with_settings("0.1.0", test_settings())
    }

    fn location_of(resp: &Response) -> String {
        resp.headers()
            .get(header::LOCATION)
            .expect("Location")
            .to_str()
            .expect("ascii")
            .to_owned()
    }

    // F10: the github initiate error codes.
    #[test]
    fn github_error_codes_match_fixture() {
        assert_eq!(github_not_configured().error_code, 5110);
        assert_eq!(
            github_not_configured().error_message,
            "GITHUB_NOT_CONFIGURED"
        );
        assert_eq!(github_provider_error().error_code, 5120);
        assert_eq!(
            github_provider_error().error_message,
            "GITHUB_OAUTH_PROVIDER_ERROR"
        );
    }

    // F10: error redirect wire shape — validated `next_path` first, then
    // the error dict in order (`path_validator.py:129-145`).
    #[test]
    fn error_location_byte_shape() {
        let settings = test_settings();
        let allowed = allowed_hosts(&settings);
        let url = error_location(
            "http://app.test",
            Some("/x"),
            &github_not_configured(),
            &allowed,
        );
        assert_eq!(
            url,
            "http://app.test/?next_path=/x&error_code=5110&error_message=GITHUB_NOT_CONFIGURED"
        );
        // Absolute next_path degrades to its path (`validate_next_path`
        // strips scheme/netloc); the hostile host never survives.
        let url = error_location(
            "http://app.test",
            Some("https://evil.example/x"),
            &github_not_configured(),
            &allowed,
        );
        assert_eq!(
            url,
            "http://app.test/?next_path=/x&error_code=5110&error_message=GITHUB_NOT_CONFIGURED"
        );
        assert!(!url.contains("evil.example"));
    }

    // F10: app vs space bases (`host.py`).
    #[test]
    fn base_hosts_match_python() {
        let settings = test_settings();
        assert_eq!(app_base(&settings), "http://app.test");
        assert_eq!(space_base(&settings), "http://space.test/spaces/");
    }

    // F10: provider auth_url shape (`github.py` url_params order).
    #[test]
    fn github_auth_url_shape() {
        let url = providers::github_auth_url("cid", false, "h.test", "ST", Some("org1"));
        assert!(
            url.starts_with("https://github.com/login/oauth/authorize?"),
            "{url}"
        );
        assert!(url.contains("client_id=cid"), "{url}");
        assert!(
            url.contains("redirect_uri=http%3A%2F%2Fh.test%2Fauth%2Fgithub%2Fcallback%2F"),
            "{url}"
        );
        assert!(
            url.contains("scope=read%3Auser+user%3Aemail+read%3Aorg"),
            "{url}"
        );
        assert!(url.contains("state=ST"), "{url}");
        // No org → base scope only.
        let plain = providers::github_auth_url("cid", false, "h.test", "ST", None);
        assert!(plain.contains("scope=read%3Auser+user%3Aemail"), "{plain}");
        assert!(!plain.contains("read%3Aorg"), "{plain}");
    }

    // F9/F10: session-key matrix — app initiates write the triple, space
    // github writes host+state only.
    #[test]
    fn initiate_session_keys_match_guards() {
        use crate::auth_oauth::guards::{initiate_session_keys, OauthProvider};
        assert_eq!(
            initiate_session_keys(false, OauthProvider::Github),
            &["host", "next_path", "state"]
        );
        assert_eq!(
            initiate_session_keys(true, OauthProvider::Github),
            &["host", "state"]
        );
    }

    // App callback with no session state: state-mismatch fires before any
    // pool access (no DB needed), 302 with 5120 and no session cookie
    // written by the handler itself.
    #[tokio::test]
    async fn app_callback_state_mismatch_needs_no_db() {
        let state = test_state();
        let resp = app_callback(
            State(state),
            None,
            ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 0))),
            HeaderMap::new(),
            Query(HashMap::from([("code".to_owned(), "c".to_owned())])),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::FOUND);
        let location = location_of(&resp);
        assert!(location.contains("error_code=5120"), "{location}");
        assert!(
            location.contains("GITHUB_OAUTH_PROVIDER_ERROR"),
            "{location}"
        );
    }

    // Missing code with matching state: same 5120 redirect. Seed the
    // session through the handle so the state check passes.
    #[tokio::test]
    async fn app_callback_missing_code_redirects() {
        let state = test_state();
        let handle = SessionHandle::new(crate::middleware::RequestSession::empty());
        session_set(&handle, "state", Value::String("S".to_owned()));
        session_set(&handle, "next_path", Value::String("/x".to_owned()));
        let resp = app_callback(
            State(state),
            Some(Extension(handle)),
            ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 0))),
            HeaderMap::new(),
            Query(HashMap::from([("state".to_owned(), "S".to_owned())])),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::FOUND);
        let location = location_of(&resp);
        assert!(location.contains("error_code=5120"), "{location}");
        // `get_safe_redirect_url` echoes the validated path RAW.
        assert!(location.contains("next_path=/x"), "{location}");
    }

    // F11 QUIRK-space-callback-500: every GET answers 500 without touching
    // the database (no pools on the state).
    #[tokio::test]
    async fn space_callback_always_500() {
        let state = test_state();
        for params in [
            HashMap::from([
                ("code".to_owned(), "c".to_owned()),
                ("state".to_owned(), "s".to_owned()),
            ]),
            HashMap::from([("code".to_owned(), "c".to_owned())]),
            HashMap::new(),
        ] {
            let resp = space_callback(State(state.clone()), None, Query(params)).await;
            assert_eq!(resp.status(), StatusCode::INTERNAL_SERVER_ERROR);
        }
    }

    // `user_login` device_info (`login.py:21-25`, D-16 precedent): an
    // absent User-Agent stores `""`, an absent IP stays null.
    #[test]
    fn login_device_info_absent_header_defaults() {
        let settings = test_settings();
        let handle = SessionHandle::new(crate::middleware::RequestSession::empty());
        login_session(&handle, &settings, &HeaderMap::new(), None, true, false);
        let info = handle
            .lock()
            .get("device_info")
            .expect("device_info")
            .clone();
        assert_eq!(info["user_agent"], Value::String(String::new()));
        assert!(info["ip_address"].is_null());
    }

    // `sanitize_email` goldens (`adapter/base.py`).
    #[test]
    fn sanitize_email_goldens() {
        assert_eq!(
            sanitize_email(&Value::String("A@Example.COM ".to_owned())).expect("valid"),
            "a@example.com"
        );
        assert!(sanitize_email(&Value::Null).is_err());
        assert!(sanitize_email(&Value::String(String::new())).is_err());
        assert!(sanitize_email(&Value::String("not-an-email".to_owned())).is_err());
        let err = sanitize_email(&Value::Null).expect_err("invalid");
        assert_eq!(err.error_code, 5005);
        assert_eq!(err.payload, vec![("email".to_owned(), Value::Null)]);
    }

    // `str(value)` interpolation goldens.
    #[test]
    fn python_str_goldens() {
        assert_eq!(python_str(&Value::Null), "None");
        assert_eq!(python_str(&Value::Bool(true)), "True");
        assert_eq!(python_str(&Value::String("t".to_owned())), "t");
    }

    // `get_display_name` goldens (`user.py:190-197`).
    #[test]
    fn display_name_goldens() {
        assert_eq!(display_name_for_email("octo@example.com"), "octo");
        assert_eq!(display_name_for_email("a@b@c").len(), 6);
    }

    // `User.save()` backfill goldens (`user.py:177-182`): the local part
    // wins for any `@` count — including the shapes where the sync-path
    // `get_display_name` falls back to random letters.
    #[test]
    fn save_backfill_goldens() {
        assert_eq!(backfill_display_name("octo@example.com"), "octo");
        assert_eq!(backfill_display_name("a@b@c"), "a");
        assert_eq!(backfill_display_name("no-at-sign"), "no-at-sign");
        assert_eq!(backfill_display_name(""), "");
    }

    // `User.save()` rotation shape (`user.py:173-175`): 64 hex chars.
    #[test]
    fn rotated_token_shape() {
        for _ in 0..8 {
            let token = rotated_token();
            assert_eq!(token.len(), 64, "two uuid4 hexes");
            assert!(
                token.bytes().all(|b| b.is_ascii_hexdigit()),
                "lowercase hex only: {token}"
            );
        }
    }

    // Numeric provider ids (github userinfo `id`) str-coerce like Django's
    // `CharField` prep, before the F6 lookup/create.
    #[test]
    fn provider_id_coercion_goldens() {
        let mut data = serde_json::json!({"user": {"provider_id": 12345}});
        coerce_provider_id(&mut data);
        assert_eq!(
            data["user"]["provider_id"],
            Value::String("12345".to_owned())
        );
        let mut already = serde_json::json!({"user": {"provider_id": "12345"}});
        coerce_provider_id(&mut already);
        assert_eq!(
            already["user"]["provider_id"],
            Value::String("12345".to_owned())
        );
    }

    // Per-invite invalidation pattern (`cache.keys("*<path>*")`,
    // `cache.py` + `workspace_project_join.py:39-44`).
    #[test]
    fn workspace_members_cache_pattern_shape() {
        assert_eq!(
            workspace_members_cache_pattern("acme"),
            "*/api/workspaces/acme/members/*"
        );
    }

    // `joined_at` renders like `str(datetime.isoformat())`: six digits
    // when microseconds are present, none on an exact second.
    #[test]
    fn format_joined_at_goldens() {
        use chrono::TimeZone;
        let with_micros = chrono::Utc
            .with_ymd_and_hms(2026, 10, 16, 22, 0, 0)
            .unwrap()
            + chrono::Duration::microseconds(123_456);
        assert_eq!(
            format_joined_at(with_micros),
            "2026-10-16T22:00:00.123456+00:00"
        );
        let exact_second = chrono::Utc
            .with_ymd_and_hms(2026, 10, 16, 22, 0, 0)
            .unwrap();
        assert_eq!(format_joined_at(exact_second), "2026-10-16T22:00:00+00:00");
    }

    // -- live kernel tests (env-gated, PIDASHCONV-1083) ------------------
    // Same convention as runner_runs: unset DATABASE_URL (plain
    // `cargo test`) skips these. REDIS_URL defaults to the shared local
    // server's db 6 scratch lane; keys are uniquely prefixed per run
    // and never flushed. The HTTP success path is sealed in tests (the
    // exchange posts to hardcoded https://github.com URLs on both
    // backends), so these drive `complete_login_or_signup` directly
    // with a fabricated `GithubAuth` — the kernel-level harness.

    /// Serializes the queue DDL: parallel tests racing
    /// `CREATE TABLE IF NOT EXISTS` can collide on the sequence.
    static SCHEMA_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    /// Serializes the live-kernel tests: the sync test seeds the global
    /// `ENABLE_GITHUB_SYNC` row, which a sibling kernel would otherwise
    /// read mid-flight under default parallel `cargo test`
    /// (PIDASHCONV-1323 F2). Each kernel holds it for the whole body,
    /// including teardown (which deletes the flag row again).
    static KERNEL_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    async fn kernel_pool() -> Option<sqlx::PgPool> {
        match std::env::var("DATABASE_URL") {
            Ok(url) => {
                let pool = sqlx::PgPool::connect(&url)
                    .await
                    .expect("connect to scratch DATABASE_URL");
                let _guard = SCHEMA_LOCK.lock().await;
                opendash_jobs::queue::ensure_schema(&opendash_db::sea_orm_connection(&pool))
                    .await
                    .expect("queue schema");
                Some(pool)
            }
            Err(_) => {
                eprintln!("skipping live-kernel test: DATABASE_URL is not set");
                None
            }
        }
    }

    fn kernel_redis() -> opendash_db::redis::RedisHandle {
        let url =
            std::env::var("REDIS_URL").unwrap_or_else(|_| "redis://127.0.0.1:6379/6".to_owned());
        opendash_db::redis::RedisHandle::from_url(&url).expect("redis url parses")
    }

    /// Storage with no backend: avatar uploads fall back to the provider
    /// URL, pinning the non-avatar behavior of the older kernels.
    fn kernel_storage() -> opendash_db::config::StorageSettings {
        opendash_db::config::StorageSettings {
            use_minio: false,
            minio_endpoint_ssl: false,
            access_key_id: String::new(),
            secret_access_key: String::new(),
            session_token: String::new(),
            bucket_name: String::new(),
            region: "us-east-1".to_owned(),
            endpoint_url: None,
            signed_url_expiration_secs: 3600,
        }
    }

    fn kernel_auth(email: &str) -> GithubAuth {
        GithubAuth {
            tokens: providers::TokenData {
                access_token: Value::String("kernel-access-token".to_owned()),
                refresh_token: Value::Null,
                access_token_expired_at: None,
                refresh_token_expired_at: None,
                id_token: Value::String(String::new()),
            },
            user_data: providers::ProviderUserData {
                email: Value::String(email.to_owned()),
                user: providers::ProviderUser {
                    provider_id: Value::String("kernel-provider-1".to_owned()),
                    email: Value::String(email.to_owned()),
                    avatar: Value::String("https://example.test/avatar.png".to_owned()),
                    first_name: Value::String("Kernel".to_owned()),
                    last_name: Value::String("User".to_owned()),
                    is_password_autoset: true,
                },
            },
        }
    }

    fn kernel_headers() -> HeaderMap {
        // Both stamp columns are NOT NULL: the uagent header and the peer
        // addr must be present or the save UPDATE 500s like Python.
        let mut headers = HeaderMap::new();
        headers.insert(
            header::USER_AGENT,
            "github-kernel-test".parse().expect("ascii"),
        );
        headers
    }

    /// Seed an inactive user + workspace + accepted invite (column lists
    /// mirror `_harness.db.Database.make_user/make_workspace/make_invite`).
    async fn seed_inactive_invited_user(
        pool: &sqlx::PgPool,
        email: &str,
        slug: &str,
    ) -> (Uuid, Uuid) {
        let user_id = Uuid::new_v4();
        let workspace_id = Uuid::new_v4();
        let now = chrono::Utc::now();
        sqlx::query(
            r#"INSERT INTO "users" ("password", "id", "username", "email", "first_name", "last_name",
                "avatar", "date_joined", "created_at", "updated_at", "last_location",
                "created_location", "is_superuser", "is_managed", "is_password_expired",
                "is_active", "is_staff", "is_email_verified", "is_password_autoset",
                "token", "user_timezone", "last_login_ip", "last_logout_ip",
                "last_login_medium", "last_login_uagent", "is_bot", "display_name",
                "is_email_valid", "is_password_reset_required")
               VALUES ('pbkdf2_sha256$600000$kernelseed$kernelhash', $1, $2, $3, 'Kernel', 'User',
                '', $4, $4, $4, '', '', FALSE, FALSE, FALSE, FALSE, FALSE, TRUE, FALSE,
                '0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef',
                'UTC', '', '', 'email', '', FALSE, 'Kernel User', TRUE, FALSE)"#,
        )
        .bind(user_id)
        .bind(format!("u-{}", &user_id.simple().to_string()[..8]))
        .bind(email)
        .bind(now)
        .execute(pool)
        .await
        .expect("seed user");
        sqlx::query(
            r#"INSERT INTO "workspaces" ("created_at", "updated_at", "id", "name", "slug",
                "owner_id", "timezone", "background_color")
               VALUES ($1, $1, $2, $3, $4, $5, 'UTC', '#ffffff')"#,
        )
        .bind(now)
        .bind(workspace_id)
        .bind(format!("kernel ws {slug}"))
        .bind(slug)
        .bind(user_id)
        .execute(pool)
        .await
        .expect("seed workspace");
        sqlx::query(
            r#"INSERT INTO "workspace_member_invites" ("created_at", "updated_at", "id", "email",
                "accepted", "token", "role", "workspace_id", "created_by_id", "responded_at")
               VALUES ($1, $1, $2, $3, TRUE, $4, 15, $5, NULL, NULL)"#,
        )
        .bind(now)
        .bind(Uuid::new_v4())
        .bind(email)
        .bind(format!("tok-{}", &Uuid::new_v4().simple().to_string()[..8]))
        .bind(workspace_id)
        .execute(pool)
        .await
        .expect("seed invite");
        (user_id, workspace_id)
    }

    async fn cleanup_kernel_world(pool: &sqlx::PgPool, email: &str, slug: &str) {
        let user_ids: Vec<Uuid> =
            sqlx::query_scalar(r#"SELECT "id" FROM "users" WHERE "email" = $1"#)
                .bind(email)
                .fetch_all(pool)
                .await
                .unwrap_or_default();
        let workspace_ids: Vec<Uuid> =
            sqlx::query_scalar(r#"SELECT "id" FROM "workspaces" WHERE "slug" = $1"#)
                .bind(slug)
                .fetch_all(pool)
                .await
                .unwrap_or_default();
        for user_id in &user_ids {
            sqlx::query(r#"DELETE FROM "user_notification_preferences" WHERE "user_id" = $1"#)
                .bind(user_id)
                .execute(pool)
                .await
                .ok();
            sqlx::query(r#"DELETE FROM "accounts" WHERE "user_id" = $1"#)
                .bind(user_id)
                .execute(pool)
                .await
                .ok();
            sqlx::query(r#"DELETE FROM "profiles" WHERE "user_id" = $1"#)
                .bind(user_id)
                .execute(pool)
                .await
                .ok();
            sqlx::query(r#"DELETE FROM "workspace_members" WHERE "member_id" = $1"#)
                .bind(user_id)
                .execute(pool)
                .await
                .ok();
        }
        sqlx::query(r#"DELETE FROM "workspace_member_invites" WHERE "email" = $1"#)
            .bind(email)
            .execute(pool)
            .await
            .ok();
        for workspace_id in &workspace_ids {
            sqlx::query(r#"DELETE FROM "workspaces" WHERE "id" = $1"#)
                .bind(workspace_id)
                .execute(pool)
                .await
                .ok();
        }
        for user_id in &user_ids {
            sqlx::query(r#"DELETE FROM "users" WHERE "id" = $1"#)
                .bind(user_id)
                .execute(pool)
                .await
                .ok();
            // Best-effort queue sweep for this run's emits (both tasks
            // carry the user id in args/kwargs).
            sqlx::query(
                r#"DELETE FROM "rust_job_queue"
                   WHERE "args"::text LIKE $1 OR "kwargs"::text LIKE $1"#,
            )
            .bind(format!("%{}%", user_id))
            .execute(pool)
            .await
            .ok();
        }
    }

    /// Inactive user + accepted workspace invite: the login flips the
    /// user active, lands the membership row, soft-deletes the invite,
    /// enqueues the activation mail + one `track_event` per joined
    /// workspace, and evicts the member-list cache keys.
    #[tokio::test]
    async fn github_kernel_inactive_invited_user_emits_mail_event_and_evicts() {
        let _kernel = KERNEL_LOCK.lock().await;
        let Some(pool) = kernel_pool().await else {
            return;
        };
        let redis = kernel_redis();
        let tag = Uuid::new_v4().simple().to_string()[..8].to_owned();
        let email = format!("gh1083-{tag}@example.test");
        let slug = format!("gh1083-{tag}");
        let (user_id, workspace_id) = seed_inactive_invited_user(&pool, &email, &slug).await;
        let cache_key = format!("gh1083:{tag}:/api/workspaces/{slug}/members/:1");
        redis
            .set_ex(&cache_key, "1", 600)
            .await
            .expect("seed cache key");

        let auth = kernel_auth(&email);
        let headers = kernel_headers();
        let orm = opendash_db::sea_orm_connection(&pool);
        let outcome = complete_login_or_signup(
            &pool,
            &orm,
            "kernel-test-secret",
            &headers,
            Some("127.0.0.1"),
            &auth,
            &email,
            "http://kernel.test",
            Some(&redis),
            &reqwest::Client::new(),
            &kernel_storage(),
            "http",
            "kernel.test",
            5_242_880,
        )
        .await;

        // Observe everything before cleanup so a failure still sweeps.
        let user_row: Option<(bool, String)> = sqlx::query_as(
            r#"SELECT "is_active", "last_login_medium" FROM "users" WHERE "id" = $1"#,
        )
        .bind(user_id)
        .fetch_optional(&pool)
        .await
        .expect("read user");
        let members: i64 = sqlx::query_scalar(
            r#"SELECT COUNT(*) FROM "workspace_members"
               WHERE "workspace_id" = $1 AND "member_id" = $2"#,
        )
        .bind(workspace_id)
        .bind(user_id)
        .fetch_one(&pool)
        .await
        .expect("count members");
        let invites_live: i64 = sqlx::query_scalar(
            r#"SELECT COUNT(*) FROM "workspace_member_invites"
               WHERE "email" = $1 AND "accepted" AND "deleted_at" IS NULL"#,
        )
        .bind(&email)
        .fetch_one(&pool)
        .await
        .expect("count invites");
        let activation_rows: Vec<(Value, Value)> = sqlx::query_as(
            r#"SELECT "args", "kwargs" FROM "rust_job_queue"
               WHERE "task" = 'open_dash.bgtasks.user_activation_email_task.user_activation_email'
                 AND ("args"::text LIKE $1 OR "kwargs"::text LIKE $1)"#,
        )
        .bind(format!("%{}%", user_id))
        .fetch_all(&pool)
        .await
        .expect("read activation rows");
        let event_rows: Vec<(Value, Value)> = sqlx::query_as(
            r#"SELECT "args", "kwargs" FROM "rust_job_queue"
               WHERE "task" = 'open_dash.bgtasks.event_tracking_task.track_event'
                 AND ("args"::text LIKE $1 OR "kwargs"::text LIKE $1)"#,
        )
        .bind(format!("%{}%", user_id))
        .fetch_all(&pool)
        .await
        .expect("read event rows");
        let cached = redis.get_string(&cache_key).await.expect("read cache");
        cleanup_kernel_world(&pool, &email, &slug).await;

        assert!(outcome.is_ok(), "kernel must succeed");
        let (is_active, medium) = user_row.expect("user row survives");
        assert!(is_active, "inactive user flips active");
        assert_eq!(medium, "github");
        assert_eq!(members, 1, "membership row lands");
        assert_eq!(invites_live, 0, "invite soft-deletes");
        assert_eq!(activation_rows.len(), 1, "one activation mail");
        assert_eq!(
            activation_rows[0].0,
            serde_json::json!(["http://kernel.test", user_id.to_string()]),
            "activation args are positional (site, user_id)"
        );
        assert_eq!(event_rows.len(), 1, "one track_event per joined workspace");
        let kwargs = event_rows[0].1.as_object().expect("kwargs object");
        assert_eq!(
            kwargs.get("event_name"),
            Some(&Value::String("user_joined_workspace".to_owned()))
        );
        assert_eq!(kwargs.get("slug"), Some(&Value::String(slug.clone())));
        let props = kwargs
            .get("event_properties")
            .and_then(Value::as_object)
            .expect("event_properties object");
        assert_eq!(
            props.get("workspace_id"),
            Some(&Value::String(workspace_id.to_string()))
        );
        assert!(props.get("joined_at").is_some(), "joined_at stamped");
        assert!(cached.is_none(), "member-list cache keys evicted");
    }

    /// New user, no invites: the login succeeds and emits nothing.
    #[tokio::test]
    async fn github_kernel_new_user_without_invites_emits_nothing() {
        let _kernel = KERNEL_LOCK.lock().await;
        let Some(pool) = kernel_pool().await else {
            return;
        };
        let tag = Uuid::new_v4().simple().to_string()[..8].to_owned();
        let email = format!("gh1083-new-{tag}@example.test");
        let auth = kernel_auth(&email);
        let headers = kernel_headers();
        // No invites: no cache handle is needed and none is touched.
        let orm = opendash_db::sea_orm_connection(&pool);
        let outcome = complete_login_or_signup(
            &pool,
            &orm,
            "kernel-test-secret",
            &headers,
            Some("127.0.0.1"),
            &auth,
            &email,
            "http://kernel.test",
            None,
            &reqwest::Client::new(),
            &kernel_storage(),
            "http",
            "kernel.test",
            5_242_880,
        )
        .await;

        let user_row: Option<(Uuid, bool)> =
            sqlx::query_as(r#"SELECT "id", "is_active" FROM "users" WHERE "email" = $1"#)
                .bind(&email)
                .fetch_optional(&pool)
                .await
                .expect("read user");
        let queue_rows: i64 = if let Some((user_id, _)) = user_row {
            sqlx::query_scalar(
                r#"SELECT COUNT(*) FROM "rust_job_queue"
                   WHERE "args"::text LIKE $1 OR "kwargs"::text LIKE $1"#,
            )
            .bind(format!("%{}%", user_id))
            .fetch_one(&pool)
            .await
            .expect("count queue")
        } else {
            -1
        };
        cleanup_kernel_world(&pool, &email, &format!("gh1083-new-{tag}")).await;

        assert!(outcome.is_ok(), "kernel must succeed");
        let (_, is_active) = user_row.expect("user row created");
        assert!(is_active, "new user is active");
        assert_eq!(queue_rows, 0, "no emits without invites or prior inactive");
    }

    /// New-user signup creates the notification-preferences row
    /// (`create_user_notification` post_save, `user.py:307-320`): one
    /// row, all five flags true, NULL audit/scope columns, live.
    /// PIDASHCONV-1528: the github signup skipped it.
    #[tokio::test]
    async fn github_kernel_signup_creates_notification_prefs() {
        let _kernel = KERNEL_LOCK.lock().await;
        let Some(pool) = kernel_pool().await else {
            return;
        };
        let tag = Uuid::new_v4().simple().to_string()[..8].to_owned();
        let email = format!("gh1528-{tag}@example.test");
        let auth = kernel_auth(&email);
        let headers = kernel_headers();
        // No invites: no cache handle is needed and none is touched.
        let orm = opendash_db::sea_orm_connection(&pool);
        let outcome = complete_login_or_signup(
            &pool,
            &orm,
            "kernel-test-secret",
            &headers,
            Some("127.0.0.1"),
            &auth,
            &email,
            "http://kernel.test",
            None,
            &reqwest::Client::new(),
            &kernel_storage(),
            "http",
            "kernel.test",
            5_242_880,
        )
        .await;

        // Observe everything before cleanup so a failure still sweeps.
        let user_id: Option<Uuid> =
            sqlx::query_scalar(r#"SELECT "id" FROM "users" WHERE "email" = $1"#)
                .bind(&email)
                .fetch_optional(&pool)
                .await
                .expect("read user");
        let flags: Vec<(bool, bool, bool, bool, bool)> = if let Some(id) = user_id {
            sqlx::query_as(
                r#"SELECT "property_change", "state_change", "comment", "mention", "issue_completed"
                   FROM "user_notification_preferences" WHERE "user_id" = $1"#,
            )
            .bind(id)
            .fetch_all(&pool)
            .await
            .expect("read prefs")
        } else {
            Vec::new()
        };
        let live_unscoped: i64 = if let Some(id) = user_id {
            sqlx::query_scalar(
                r#"SELECT COUNT(*) FROM "user_notification_preferences"
                   WHERE "user_id" = $1 AND "deleted_at" IS NULL AND "workspace_id" IS NULL
                     AND "project_id" IS NULL AND "created_by_id" IS NULL
                     AND "updated_by_id" IS NULL"#,
            )
            .bind(id)
            .fetch_one(&pool)
            .await
            .expect("read prefs scope")
        } else {
            0
        };
        cleanup_kernel_world(&pool, &email, &format!("gh1528-{tag}")).await;

        assert!(outcome.is_ok(), "kernel must succeed");
        user_id.expect("user row created");
        assert_eq!(flags.len(), 1, "exactly one prefs row");
        let (property_change, state_change, comment, mention, issue_completed) = flags[0];
        assert!(property_change, "property_change defaults true");
        assert!(state_change, "state_change defaults true");
        assert!(comment, "comment defaults true");
        assert!(mention, "mention defaults true");
        assert!(issue_completed, "issue_completed defaults true");
        assert_eq!(live_unscoped, 1, "prefs row is live with NULL audit/scope");
    }

    /// Seed an active user + two workspaces, each with a project and an
    /// accepted project invite for the email (roles 5 and 20 — the
    /// latter clamps to 15). Column lists mirror
    /// `_harness.db.Database.make_user/make_workspace/make_project` plus
    /// the `project_member_invites` seed in
    /// `test_github_project_invite_join.py`.
    async fn seed_active_user_two_project_invites(
        pool: &sqlx::PgPool,
        email: &str,
        slug: &str,
    ) -> (Uuid, Vec<Uuid>, Vec<Uuid>) {
        let user_id = Uuid::new_v4();
        let now = chrono::Utc::now();
        sqlx::query(
            r#"INSERT INTO "users" ("password", "id", "username", "email", "first_name", "last_name",
                "avatar", "date_joined", "created_at", "updated_at", "last_location",
                "created_location", "is_superuser", "is_managed", "is_password_expired",
                "is_active", "is_staff", "is_email_verified", "is_password_autoset",
                "token", "user_timezone", "last_login_ip", "last_logout_ip",
                "last_login_medium", "last_login_uagent", "is_bot", "display_name",
                "is_email_valid", "is_password_reset_required")
               VALUES ('pbkdf2_sha256$600000$kernelseed$kernelhash', $1, $2, $3, 'Kernel', 'User',
                '', $4, $4, $4, '', '', FALSE, FALSE, FALSE, TRUE, FALSE, TRUE, FALSE,
                '0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef',
                'UTC', '', '', 'email', '', FALSE, 'Kernel User', TRUE, FALSE)"#,
        )
        .bind(user_id)
        .bind(format!("u-{}", &user_id.simple().to_string()[..8]))
        .bind(email)
        .bind(now)
        .execute(pool)
        .await
        .expect("seed user");
        let mut workspace_ids = Vec::new();
        let mut project_ids = Vec::new();
        for (index, role) in [(1, 5), (2, 20)] {
            let workspace_id = Uuid::new_v4();
            let project_id = Uuid::new_v4();
            let ws_slug = format!("{slug}-w{index}");
            sqlx::query(
                r#"INSERT INTO "workspaces" ("created_at", "updated_at", "id", "name", "slug",
                    "owner_id", "timezone", "background_color")
                   VALUES ($1, $1, $2, $3, $4, $5, 'UTC', '#ffffff')"#,
            )
            .bind(now)
            .bind(workspace_id)
            .bind(format!("kernel ws {ws_slug}"))
            .bind(&ws_slug)
            .bind(user_id)
            .execute(pool)
            .await
            .expect("seed workspace");
            sqlx::query(
                r#"INSERT INTO "projects"
                   ("created_at", "updated_at", "id", "name", "description", "network",
                    "identifier", "workspace_id", "cycle_view", "module_view",
                    "issue_views_view", "page_view", "intake_view", "archive_in",
                    "close_in", "logo_props", "is_time_tracking_enabled",
                    "is_issue_type_enabled", "guest_view_all_features", "timezone",
                    "members_can_edit_states", "repo_url", "base_branch",
                    "agent_default_interval_seconds", "agent_default_max_ticks",
                    "agent_ticking_enabled", "is_default",
                    "agent_review_default_interval_seconds",
                    "default_agent_executor",
                    "agent_test_default_interval_seconds", "default_work_type")
                   VALUES ($1,$1,$2,$3,'',0,$4,$5,true,true,true,true,true,
                           365,365,'{}',true,false,false,'UTC',true,'','',
                           10800,10,true,false,10800,'local_runner',10800,'software')"#,
            )
            .bind(now)
            .bind(project_id)
            .bind(format!("kernel proj {ws_slug}"))
            .bind(format!("k9{index}{}", tag_suffix()))
            .bind(workspace_id)
            .execute(pool)
            .await
            .expect("seed project");
            sqlx::query(
                r#"INSERT INTO "project_member_invites" ("id", "created_at", "updated_at",
                    "project_id", "workspace_id", "email", "accepted", "token", "role")
                   VALUES ($1, $2, $2, $3, $4, $5, TRUE, $6, $7)"#,
            )
            .bind(Uuid::new_v4())
            .bind(now)
            .bind(project_id)
            .bind(workspace_id)
            .bind(email)
            .bind(format!(
                "tok-1359-{}",
                &Uuid::new_v4().simple().to_string()[..8]
            ))
            .bind(role)
            .execute(pool)
            .await
            .expect("seed project invite");
            workspace_ids.push(workspace_id);
            project_ids.push(project_id);
        }
        (user_id, workspace_ids, project_ids)
    }

    fn tag_suffix() -> String {
        Uuid::new_v4().simple().to_string()[..6].to_owned()
    }

    async fn cleanup_project_kernel_world(
        pool: &sqlx::PgPool,
        email: &str,
        workspace_ids: &[Uuid],
    ) {
        let user_ids: Vec<Uuid> =
            sqlx::query_scalar(r#"SELECT "id" FROM "users" WHERE "email" = $1"#)
                .bind(email)
                .fetch_all(pool)
                .await
                .unwrap_or_default();
        for user_id in &user_ids {
            for table in ["accounts", "profiles"] {
                sqlx::query(&format!(r#"DELETE FROM "{table}" WHERE "user_id" = $1"#))
                    .bind(user_id)
                    .execute(pool)
                    .await
                    .ok();
            }
            for (table, column) in [
                ("workspace_members", "member_id"),
                ("project_members", "member_id"),
            ] {
                sqlx::query(&format!(r#"DELETE FROM "{table}" WHERE "{column}" = $1"#))
                    .bind(user_id)
                    .execute(pool)
                    .await
                    .ok();
            }
        }
        sqlx::query(r#"DELETE FROM "project_member_invites" WHERE "email" = $1"#)
            .bind(email)
            .execute(pool)
            .await
            .ok();
        for workspace_id in workspace_ids {
            sqlx::query(r#"DELETE FROM "projects" WHERE "workspace_id" = $1"#)
                .bind(workspace_id)
                .execute(pool)
                .await
                .ok();
            sqlx::query(r#"DELETE FROM "workspaces" WHERE "id" = $1"#)
                .bind(workspace_id)
                .execute(pool)
                .await
                .ok();
        }
        for user_id in &user_ids {
            sqlx::query(r#"DELETE FROM "users" WHERE "id" = $1"#)
                .bind(user_id)
                .execute(pool)
                .await
                .ok();
        }
    }

    /// Two accepted project invites in two workspaces: the kernel joins
    /// both workspaces AND both projects (PIDASHCONV-1359 order — the
    /// pre-fix per-invite loop aborted on `?` after the first workspace,
    /// so the user never joined the second; PIDASHCONV-1686 binds each
    /// invite's `project_id`, retiring the ported PB-1008 500). Both
    /// invites soft-delete.
    #[tokio::test]
    async fn github_kernel_two_project_invites_join_both_workspaces() {
        let _kernel = KERNEL_LOCK.lock().await;
        let Some(pool) = kernel_pool().await else {
            return;
        };
        let tag = Uuid::new_v4().simple().to_string()[..8].to_owned();
        let email = format!("gh1359-{tag}@example.test");
        let slug = format!("gh1359-{tag}");
        let (user_id, workspace_ids, project_ids) =
            seed_active_user_two_project_invites(&pool, &email, &slug).await;

        let auth = kernel_auth(&email);
        let headers = kernel_headers();
        // No workspace invites: no cache handle is needed and none is touched.
        let orm = opendash_db::sea_orm_connection(&pool);
        let outcome = complete_login_or_signup(
            &pool,
            &orm,
            "kernel-test-secret",
            &headers,
            Some("127.0.0.1"),
            &auth,
            &email,
            "http://kernel.test",
            None,
            &reqwest::Client::new(),
            &kernel_storage(),
            "http",
            "kernel.test",
            5_242_880,
        )
        .await;

        // Observe everything before cleanup so a failure still sweeps.
        let members: Vec<(Uuid, i16)> = sqlx::query_as(
            r#"SELECT "workspace_id", "role" FROM "workspace_members"
               WHERE "member_id" = $1"#,
        )
        .bind(user_id)
        .fetch_all(&pool)
        .await
        .expect("read members");
        let project_rows: Vec<(Uuid, Uuid, i16)> = sqlx::query_as(
            r#"SELECT "project_id", "workspace_id", "role" FROM "project_members"
               WHERE "member_id" = $1"#,
        )
        .bind(user_id)
        .fetch_all(&pool)
        .await
        .expect("read project members");
        let invites: Vec<(bool, Option<chrono::DateTime<chrono::Utc>>)> = sqlx::query_as(
            r#"SELECT "accepted", "deleted_at" FROM "project_member_invites"
               WHERE "email" = $1"#,
        )
        .bind(&email)
        .fetch_all(&pool)
        .await
        .expect("read invites");
        cleanup_project_kernel_world(&pool, &email, &workspace_ids).await;

        assert!(outcome.is_ok(), "kernel succeeds (PB-1008 retired)");
        let mut got = members;
        got.sort();
        let mut want = vec![(workspace_ids[0], 5), (workspace_ids[1], 15)];
        want.sort();
        assert_eq!(
            got, want,
            "both invite workspaces joined (role 20 clamps to 15)"
        );
        let mut got_projects = project_rows;
        got_projects.sort();
        let mut want_projects = vec![
            (project_ids[0], workspace_ids[0], 5),
            (project_ids[1], workspace_ids[1], 15),
        ];
        want_projects.sort();
        assert_eq!(
            got_projects, want_projects,
            "both invite projects joined with their project_ids"
        );
        assert_eq!(invites.len(), 2, "both invites survive");
        assert!(
            invites.iter().all(|(accepted, _)| *accepted),
            "invites stay accepted"
        );
        assert!(
            invites.iter().all(|(_, deleted_at)| deleted_at.is_some()),
            "invites soft-delete"
        );
    }

    /// Returning user with an old linked account: the upsert keeps the
    /// row's `created_at`/`metadata` and only rewrites the token fields
    /// + `last_connected_at`/`updated_at` (PIDASHCONV-1363). Django's
    /// shared `OauthAdapter.create_update_account` loads the row and
    /// `.save()`s it back, so both columns survive every login; passing
    /// `existing: None` into the kernel resets them to now/`{}`.
    /// FAILS pre-fix (created_at reset to now, metadata to `{}`).
    #[tokio::test]
    async fn github_kernel_returning_login_preserves_account_history() {
        use chrono::TimeZone;
        let _kernel = KERNEL_LOCK.lock().await;
        let Some(pool) = kernel_pool().await else {
            return;
        };
        let tag = Uuid::new_v4().simple().to_string()[..8].to_owned();
        let email = format!("gh1363-{tag}@example.test");
        let provider_id = format!("gh1363-{tag}");
        let slug = format!("gh1363-{tag}");
        let old_created = chrono::Utc.with_ymd_and_hms(2020, 1, 1, 0, 0, 0).unwrap();
        let old_metadata = serde_json::json!({"k": 1});
        let user_id = Uuid::new_v4();
        sqlx::query(
            r#"INSERT INTO "users" ("password", "id", "username", "email", "first_name", "last_name",
                "avatar", "date_joined", "created_at", "updated_at", "last_location",
                "created_location", "is_superuser", "is_managed", "is_password_expired",
                "is_active", "is_staff", "is_email_verified", "is_password_autoset",
                "token", "user_timezone", "last_login_ip", "last_logout_ip",
                "last_login_medium", "last_login_uagent", "is_bot", "display_name",
                "is_email_valid", "is_password_reset_required")
               VALUES ('pbkdf2_sha256$600000$kernelseed$kernelhash', $1, $2, $3, 'Kernel', 'User',
                '', $4, $4, $4, '', '', FALSE, FALSE, FALSE, TRUE, FALSE, TRUE, TRUE,
                '0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef',
                'UTC', '', '', 'email', '', FALSE, 'Kernel User', TRUE, FALSE)"#,
        )
        .bind(user_id)
        .bind(format!("u-{tag}"))
        .bind(&email)
        .bind(chrono::Utc::now())
        .execute(&pool)
        .await
        .expect("seed user");
        sqlx::query(
            r#"INSERT INTO "accounts" ("id", "created_at", "updated_at", "user_id",
                "provider_account_id", "provider", "access_token",
                "access_token_expired_at", "refresh_token",
                "refresh_token_expired_at", "last_connected_at", "id_token", "metadata")
               VALUES ($1, $2, $2, $3, $4, 'github', 'old-access', NULL,
                       'old-refresh', NULL, $2, '', $5)"#,
        )
        .bind(Uuid::new_v4())
        .bind(old_created)
        .bind(user_id)
        .bind(&provider_id)
        .bind(&old_metadata)
        .execute(&pool)
        .await
        .expect("seed account");

        let mut auth = kernel_auth(&email);
        auth.user_data.user.provider_id = Value::String(provider_id.clone());
        let headers = kernel_headers();
        let orm = opendash_db::sea_orm_connection(&pool);
        let outcome = complete_login_or_signup(
            &pool,
            &orm,
            "kernel-test-secret",
            &headers,
            Some("127.0.0.1"),
            &auth,
            &email,
            "http://kernel.test",
            None,
            &reqwest::Client::new(),
            &kernel_storage(),
            "http",
            "kernel.test",
            5_242_880,
        )
        .await;

        let row: Option<(chrono::DateTime<chrono::Utc>, Value, String)> = sqlx::query_as(
            r#"SELECT "created_at", "metadata", "access_token" FROM "accounts"
               WHERE "user_id" = $1 AND "provider" = 'github'
                 AND "provider_account_id" = $2"#,
        )
        .bind(user_id)
        .bind(&provider_id)
        .fetch_optional(&pool)
        .await
        .expect("read account");
        cleanup_kernel_world(&pool, &email, &slug).await;

        assert!(outcome.is_ok(), "kernel must succeed");
        let (created_at, metadata, access_token) = row.expect("account row survives");
        assert_eq!(created_at, old_created, "created_at preserved");
        assert_eq!(metadata, old_metadata, "metadata preserved");
        assert_eq!(access_token, "kernel-access-token", "token fields update");
    }

    // -- live kernel tests: avatar upload (PIDASHCONV-1323) ---------------
    // GitHub's HTTP success path is sealed on both backends (hardcoded
    // `https` provider endpoints), so these drive
    // `complete_login_or_signup` directly with a fabricated `GithubAuth`
    // (the PIDASHCONV-1083 seam), a loopback avatar stub serving a tiny
    // PNG, and a loopback S3 stub answering 200 to PUT/HEAD/DELETE.

    /// Loopback avatar stub: serves `body` as `image/png` for every
    /// request. Returns the base URL plus a hit counter.
    fn avatar_stub_png() -> (String, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
        use std::io::{Read, Write};
        // 1x1 transparent PNG (accepted by Content-Type alone; never decoded).
        const PNG: &[u8] = &[
            137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1,
            8, 6, 0, 0, 0, 31, 21, 196, 137, 0, 0, 0, 13, 73, 68, 65, 84, 120, 156, 99, 100, 248,
            207, 208, 15, 0, 3, 134, 0, 128, 90, 55, 125, 108, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66,
            96, 130,
        ];
        let hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind avatar stub");
        let port = listener.local_addr().expect("stub addr").port();
        let counted = std::sync::Arc::clone(&hits);
        std::thread::spawn(move || {
            for stream in listener.incoming().take(8) {
                let Ok(mut socket) = stream else {
                    break;
                };
                counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let _ = socket.set_read_timeout(Some(std::time::Duration::from_secs(5)));
                let mut buf = [0u8; 4096];
                let _ = socket.read(&mut buf);
                let header = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    PNG.len()
                );
                let _ = socket.write_all(header.as_bytes());
                let _ = socket.write_all(PNG);
            }
        });
        (format!("http://127.0.0.1:{port}"), hits)
    }

    /// Loopback S3 stub: answers `200` with an empty body to every
    /// request (PUT/HEAD/DELETE). Returns the base URL plus a hit counter.
    fn s3_stub_200() -> (String, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
        use std::io::{Read, Write};
        let hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind s3 stub");
        let port = listener.local_addr().expect("stub addr").port();
        let counted = std::sync::Arc::clone(&hits);
        std::thread::spawn(move || {
            for stream in listener.incoming().take(16) {
                let Ok(mut socket) = stream else {
                    break;
                };
                counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let _ = socket.set_read_timeout(Some(std::time::Duration::from_secs(5)));
                let mut buf = [0u8; 4096];
                let _ = socket.read(&mut buf);
                let _ = socket.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                );
            }
        });
        (format!("http://127.0.0.1:{port}"), hits)
    }

    /// `kernel_auth` with the avatar URL pointed at the caller's stub.
    fn kernel_auth_with_avatar(email: &str, avatar_url: &str) -> GithubAuth {
        let mut auth = kernel_auth(email);
        auth.user_data.user.avatar = Value::String(avatar_url.to_owned());
        auth
    }

    /// World teardown for the avatar kernels: `file_assets` first (its
    /// user FK has no DB-level cascade), then the login rows, the user,
    /// and this run's queue emits.
    async fn cleanup_avatar_world(pool: &sqlx::PgPool, email: &str) {
        let user_ids: Vec<Uuid> =
            sqlx::query_scalar(r#"SELECT "id" FROM "users" WHERE "email" = $1"#)
                .bind(email)
                .fetch_all(pool)
                .await
                .unwrap_or_default();
        for user_id in &user_ids {
            for table in ["file_assets", "accounts", "profiles"] {
                sqlx::query(&format!(r#"DELETE FROM "{table}" WHERE "user_id" = $1"#))
                    .bind(user_id)
                    .execute(pool)
                    .await
                    .ok();
            }
            sqlx::query(r#"DELETE FROM "users" WHERE "id" = $1"#)
                .bind(user_id)
                .execute(pool)
                .await
                .ok();
            sqlx::query(
                r#"DELETE FROM "rust_job_queue"
                   WHERE "args"::text LIKE $1 OR "kwargs"::text LIKE $1"#,
            )
            .bind(format!("%{user_id}%"))
            .execute(pool)
            .await
            .ok();
        }
        sqlx::query(r#"DELETE FROM "instance_configurations" WHERE "key" = 'ENABLE_GITHUB_SYNC'"#)
            .execute(pool)
            .await
            .ok();
    }

    /// Signup uploads the provider avatar: one live `USER_AVATAR` row, the
    /// FK set, the S3 object stored. Pre-fix the callback keeps only the
    /// provider URL (no row, FK NULL).
    #[tokio::test]
    async fn github_kernel_signup_uploads_avatar() {
        let _kernel = KERNEL_LOCK.lock().await;
        let Some(pool) = kernel_pool().await else {
            return;
        };
        let (avatar_base, avatar_hits) = avatar_stub_png();
        let (s3_base, s3_hits) = s3_stub_200();
        let storage = opendash_db::config::StorageSettings {
            use_minio: false,
            minio_endpoint_ssl: false,
            access_key_id: "kernel-access".to_owned(),
            secret_access_key: "kernel-secret".to_owned(),
            session_token: String::new(),
            bucket_name: "uploads".to_owned(),
            region: "us-east-1".to_owned(),
            endpoint_url: Some(s3_base),
            signed_url_expiration_secs: 3600,
        };
        let client = reqwest::Client::new();
        let tag = Uuid::new_v4().simple().to_string()[..8].to_owned();
        let email = format!("gh1323-{tag}@example.test");
        let avatar_url = format!("{avatar_base}/avatar.png");
        let auth = kernel_auth_with_avatar(&email, &avatar_url);
        let headers = kernel_headers();
        let orm = opendash_db::sea_orm_connection(&pool);
        let outcome = complete_login_or_signup(
            &pool,
            &orm,
            "kernel-test-secret",
            &headers,
            Some("127.0.0.1"),
            &auth,
            &email,
            "http://kernel.test",
            None,
            &client,
            &storage,
            "http",
            "kernel.test",
            5_242_880,
        )
        .await;

        let user_row: Option<(Uuid, String, Option<Uuid>)> = sqlx::query_as(
            r#"SELECT "id", "avatar", "avatar_asset_id" FROM "users" WHERE "email" = $1"#,
        )
        .bind(&email)
        .fetch_optional(&pool)
        .await
        .expect("read user");
        let asset_rows: Vec<(Uuid, String, String, bool, Value)> = sqlx::query_as(
            r#"SELECT "id", "asset", "entity_type", "is_uploaded", "attributes"
               FROM "file_assets" WHERE "user_id" = (SELECT "id" FROM "users" WHERE "email" = $1)"#,
        )
        .bind(&email)
        .fetch_all(&pool)
        .await
        .expect("read assets");
        cleanup_avatar_world(&pool, &email).await;

        assert!(outcome.is_ok(), "kernel must succeed");
        assert_eq!(
            avatar_hits.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "avatar downloaded exactly once"
        );
        let (user_id, avatar, asset_id) = user_row.expect("user row created");
        assert_eq!(avatar, avatar_url, "avatar keeps the provider URL");
        assert_eq!(asset_rows.len(), 1, "one USER_AVATAR row lands");
        let (row_id, key, entity, uploaded, attributes) = &asset_rows[0];
        assert_eq!(entity, "USER_AVATAR");
        assert!(uploaded, "row is uploaded");
        assert_eq!(Some(*row_id), asset_id, "FK points at the row");
        assert_eq!(
            attributes.get("name"),
            Some(&Value::String("github-avatar.png".to_owned())),
            "attributes name carries the provider"
        );
        assert!(key.ends_with("-user-avatar.png"), "key shape: {key}");
        assert_eq!(
            s3_hits.load(std::sync::atomic::Ordering::SeqCst),
            2,
            "S3 PUT + HEAD"
        );
        let _ = user_id;
    }

    /// Signup with sync on: the signup asset is replaced — the old row
    /// soft-deletes, the user points at the live replacement with a blank
    /// avatar string. Pre-fix no row ever lands and the FK stays NULL.
    #[tokio::test]
    async fn github_kernel_signup_sync_replaces_avatar() {
        let _kernel = KERNEL_LOCK.lock().await;
        let Some(pool) = kernel_pool().await else {
            return;
        };
        let (avatar_base, avatar_hits) = avatar_stub_png();
        let (s3_base, s3_hits) = s3_stub_200();
        let storage = opendash_db::config::StorageSettings {
            use_minio: false,
            minio_endpoint_ssl: false,
            access_key_id: "kernel-access".to_owned(),
            secret_access_key: "kernel-secret".to_owned(),
            session_token: String::new(),
            bucket_name: "uploads".to_owned(),
            region: "us-east-1".to_owned(),
            endpoint_url: Some(s3_base),
            signed_url_expiration_secs: 3600,
        };
        let client = reqwest::Client::new();
        let tag = Uuid::new_v4().simple().to_string()[..8].to_owned();
        let email = format!("gh1323s-{tag}@example.test");
        sqlx::query(
            r#"INSERT INTO "instance_configurations"
               ("id", "key", "value", "category", "is_encrypted", "created_at", "updated_at")
               VALUES ($1, 'ENABLE_GITHUB_SYNC', '1', 'general', false, now(), now())
               ON CONFLICT ("key") DO UPDATE SET "value" = '1',
                 "is_encrypted" = false, "deleted_at" = NULL, "updated_at" = now()"#,
        )
        .bind(Uuid::new_v4())
        .execute(&pool)
        .await
        .expect("seed sync flag");
        let avatar_url = format!("{avatar_base}/avatar.png");
        let auth = kernel_auth_with_avatar(&email, &avatar_url);
        let headers = kernel_headers();
        let orm = opendash_db::sea_orm_connection(&pool);
        let outcome = complete_login_or_signup(
            &pool,
            &orm,
            "kernel-test-secret",
            &headers,
            Some("127.0.0.1"),
            &auth,
            &email,
            "http://kernel.test",
            None,
            &client,
            &storage,
            "http",
            "kernel.test",
            5_242_880,
        )
        .await;

        let user_row: Option<(String, Option<Uuid>)> =
            sqlx::query_as(r#"SELECT "avatar", "avatar_asset_id" FROM "users" WHERE "email" = $1"#)
                .bind(&email)
                .fetch_optional(&pool)
                .await
                .expect("read user");
        // Both assets share one `now`, so `created_at` ties; the
        // soft-deleted signup asset sorts first deterministically instead.
        let asset_rows: Vec<(Uuid, Option<chrono::DateTime<chrono::Utc>>)> = sqlx::query_as(
            r#"SELECT "id", "deleted_at" FROM "file_assets"
               WHERE "user_id" = (SELECT "id" FROM "users" WHERE "email" = $1)
               ORDER BY "deleted_at" NULLS LAST"#,
        )
        .bind(&email)
        .fetch_all(&pool)
        .await
        .expect("read assets");
        cleanup_avatar_world(&pool, &email).await;

        assert!(outcome.is_ok(), "kernel must succeed");
        assert_eq!(
            avatar_hits.load(std::sync::atomic::Ordering::SeqCst),
            2,
            "signup + sync each download the avatar"
        );
        let (avatar, asset_id) = user_row.expect("user row created");
        assert_eq!(asset_rows.len(), 2, "signup asset + sync replacement");
        assert!(
            asset_rows[0].1.is_some(),
            "replaced avatar asset soft-deletes"
        );
        assert!(asset_rows[1].1.is_none(), "replacement asset stays live");
        assert_eq!(
            Some(asset_rows[1].0),
            asset_id,
            "user points at the replacement"
        );
        assert_eq!(avatar, "", "avatar string blank after sync upload");
        // Signup PUT + HEAD, sync DELETE + PUT + HEAD.
        assert_eq!(
            s3_hits.load(std::sync::atomic::Ordering::SeqCst),
            5,
            "S3 traffic shape"
        );
        let _ = avatar_url;
    }

    // -- exchange decode mapping (NEWPIDASH-18) -------------------------
    // A 200 with a non-JSON body on any of the three exchange legs is the
    // provider error (5120), because `response.json()` sits inside the
    // `try ... except requests.RequestException` and `JSONDecodeError`
    // subclasses `RequestException`. These drive
    // `exchange_github_with_base` against a loopback stub serving the
    // four endpoint paths.

    /// Loopback OAuth-provider stub: answers each request from `routes`
    /// (`(method, path, status line, body)`; first match wins, else 404)
    /// and records the request lines seen. Bodies starting with `<`
    /// are served as `text/html`, the rest as `application/json`.
    fn exchange_stub(
        routes: Vec<(&'static str, &'static str, &'static str, &'static str)>,
    ) -> (String, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
        use std::io::{Read, Write};
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind exchange stub");
        let port = listener.local_addr().expect("stub addr").port();
        let recorded = std::sync::Arc::clone(&seen);
        std::thread::spawn(move || {
            for stream in listener.incoming().take(8) {
                let Ok(mut socket) = stream else {
                    break;
                };
                let _ = socket.set_read_timeout(Some(std::time::Duration::from_secs(5)));
                let mut buf = [0u8; 8192];
                let Ok(n) = socket.read(&mut buf) else {
                    continue;
                };
                let head = String::from_utf8_lossy(&buf[..n]).into_owned();
                let request_line = head.lines().next().unwrap_or("").to_owned();
                recorded.lock().expect("locks").push(request_line.clone());
                let (_, _, status, body) = routes
                    .iter()
                    .find(|(method, path, _, _)| {
                        request_line.starts_with(&format!("{method} {path}"))
                    })
                    .copied()
                    .unwrap_or(("GET", "/", "404 Not Found", "not found"));
                let content_type = if body.starts_with('<') {
                    "text/html"
                } else {
                    "application/json"
                };
                let header = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = socket.write_all(header.as_bytes());
                let _ = socket.write_all(body.as_bytes());
            }
        });
        (format!("http://127.0.0.1:{port}"), seen)
    }

    fn assert_provider_error(err: CallbackFailure) {
        match err {
            CallbackFailure::Auth(exc) => {
                assert_eq!(exc.error_code, 5120);
                assert_eq!(exc.error_message, "GITHUB_OAUTH_PROVIDER_ERROR");
            }
            CallbackFailure::Server => panic!("non-JSON provider body mapped to 500, want 5120"),
        }
    }

    #[test]
    fn github_urls_default_to_production_consts() {
        let urls = github_urls(None);
        assert_eq!(urls.token, providers::GITHUB_TOKEN_URL);
        assert_eq!(urls.userinfo, providers::GITHUB_USERINFO_URL);
        assert_eq!(urls.emails, providers::GITHUB_EMAILS_URL);
        assert_eq!(
            urls.org_membership_base,
            providers::GITHUB_ORG_MEMBERSHIP_URL
        );
    }

    #[test]
    fn github_urls_override_serves_all_four_paths() {
        let urls = github_urls(Some("http://127.0.0.1:9999/"));
        assert_eq!(urls.token, "http://127.0.0.1:9999/login/oauth/access_token");
        assert_eq!(urls.userinfo, "http://127.0.0.1:9999/user");
        assert_eq!(urls.emails, "http://127.0.0.1:9999/user/emails");
        assert_eq!(urls.org_membership_base, "http://127.0.0.1:9999/orgs");
    }

    #[tokio::test]
    async fn github_exchange_nonjson_token_body_is_provider_error() {
        let (base, seen) = exchange_stub(vec![(
            "POST",
            "/login/oauth/access_token",
            "200 OK",
            "<html><body>Bad Gateway</body></html>",
        )]);
        let err = exchange_github_with_base(
            "id",
            "secret",
            None,
            "code",
            "http://app.test/auth/github/callback/",
            Some(&base),
        )
        .await
        .err()
        .expect("non-JSON token body must fail the exchange");
        assert_provider_error(err);
        let seen = seen.lock().expect("locks");
        assert!(
            seen.iter()
                .any(|line| line.starts_with("POST /login/oauth/access_token")),
            "stub saw no token POST: {seen:?}"
        );
    }

    #[tokio::test]
    async fn github_exchange_nonjson_userinfo_body_is_provider_error() {
        let (base, seen) = exchange_stub(vec![
            (
                "POST",
                "/login/oauth/access_token",
                "200 OK",
                r#"{"access_token":"t"}"#,
            ),
            ("GET", "/user", "200 OK", "<html>proxy error</html>"),
        ]);
        let err = exchange_github_with_base(
            "id",
            "secret",
            None,
            "code",
            "http://app.test/auth/github/callback/",
            Some(&base),
        )
        .await
        .err()
        .expect("non-JSON userinfo body must fail the exchange");
        assert_provider_error(err);
        let seen = seen.lock().expect("locks");
        assert!(
            seen.iter().any(|line| line.starts_with("GET /user ")),
            "stub saw no userinfo GET: {seen:?}"
        );
    }

    #[tokio::test]
    async fn github_exchange_empty_emails_body_is_provider_error() {
        let (base, seen) = exchange_stub(vec![
            (
                "POST",
                "/login/oauth/access_token",
                "200 OK",
                r#"{"access_token":"t"}"#,
            ),
            // Prefix match: the emails route sorts before `/user`.
            ("GET", "/user/emails", "200 OK", ""),
            ("GET", "/user", "200 OK", r#"{"login":"octocat"}"#),
        ]);
        let err = exchange_github_with_base(
            "id",
            "secret",
            None,
            "code",
            "http://app.test/auth/github/callback/",
            Some(&base),
        )
        .await
        .err()
        .expect("empty emails body must fail the exchange");
        assert_provider_error(err);
        let seen = seen.lock().expect("locks");
        assert!(
            seen.iter().any(|line| line.starts_with("GET /user/emails")),
            "stub saw no emails GET: {seen:?}"
        );
    }
}

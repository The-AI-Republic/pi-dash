//! The public GitHub integration client (OVL-06, PIDASHCONV-1544).
//!
//! One live [`GithubClient`] transport plus the pool-backed
//! [`PrLinksStore`]: the two API surfaces (`app_issues` relations and
//! `v1_work_items` pr-links) carried byte-identical private twins of
//! both, and the overlay copied them a third time. This module is the
//! single canonical copy; the handlers are thin callers that keep only
//! their sentinel consts (for error mapping) and their call sites.
//!
//! Re-exported through `pidash-sdk::ops`.
//!
//! # The sync seam
//!
//! [`GithubClient`] is sync because Python's `requests` is blocking.
//! Async work (HTTP, Redis, app-config reads) runs through the private
//! [`run_sync`] helper: a fresh current-thread runtime on a spawned
//! thread, so the async executor stays unblocked. The ambient
//! [`TransportContext`] rides a thread-local installed by
//! [`TransportGuard`], because the seam has no parameter for it.
//!
//! # Sentinels
//!
//! [`PoolPrStore`] emits per-surface sentinel bytes (see
//! [`PrLinksSurface`]): each REST handler maps only its own prefix to
//! 404/400, so unifying on one string would flip the other surface to
//! 500. MCP surfaces every store failure as untagged `TOOL_ERROR`
//! text, so its surface carries no prefix and no payload marker.
//!
//! Fixture ids: the `pr_links` SQL consts and golden files next to
//! [`crate::app_issues::pr_links`]; the transport pins are the
//! `github_client.py` line refs on each method.

use std::collections::HashMap;

use serde_json::Value;
use uuid::Uuid;

use crate::app_issues::pr_links::{
    CreatePrLinkOutcome, InstallationRow, NewPrLink, NewReviewLink, PrLinkRow, PrLinksStore,
    ReviewLinkRow, ReviewMirrorFields, StoreError,
};
use crate::integrations::adapters_github::{ClientAuth, GithubClient, GithubError};
use opendash_db::app_integrations::queries_github::{
    build_app_jwt_claims, next_url, normalize_private_key,
};

/// Run an async future to completion from the sync `GithubClient` seam:
/// a fresh current-thread runtime on a spawned thread. The seam is sync
/// because Python's `requests` is blocking; this keeps the async
/// executor unblocked without new Cargo features.
fn run_sync<F>(future: F) -> F::Output
where
    F: std::future::Future + Send + 'static,
    F::Output: Send + 'static,
{
    std::thread::spawn(move || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("github transport runtime")
            .block_on(future)
    })
    .join()
    .expect("github transport thread")
}

/// True when the failure is an integrity violation (SQLSTATE class 23).
///
/// Private copy of the api helpers (OVL-04 canonicalizes these; this
/// module duplicates the three lines to avoid conflicting with that
/// concurrently open unit).
fn is_integrity_error(error: &sqlx::Error) -> bool {
    matches!(error, sqlx::Error::Database(db) if db.code().is_some_and(|code| code.starts_with("23")))
}

/// True when the failure is a unique violation (SQLSTATE 23505): the
/// `ignore_conflicts` / create-race arm. (Same OVL-04 note as
/// [`is_integrity_error`].)
fn is_unique_violation(error: &sqlx::Error) -> bool {
    matches!(error, sqlx::Error::Database(db) if db.code().is_some_and(|code| code == "23505"))
}

/// What the GitHub transport needs beyond the request: pool
/// (app-config reads), cache (installation-token cache), instance
/// secret (config decrypt + PAT keyring source).
#[derive(Clone)]
pub struct TransportContext {
    /// Pool for the `get_configuration_value` app-config reads.
    pub pool: sqlx::PgPool,
    /// Installation-token cache; `None` mints through (see
    /// [`installation_token`]).
    pub redis: Option<opendash_db::redis::RedisHandle>,
    /// Instance secret: the config-decrypt + PAT keyring source.
    pub secret: String,
}

/// Read app-config values through the instance-configurations
/// registry (`get_configuration_value`), like the GitHub App handler.
async fn app_config_values(
    ctx: &TransportContext,
    keys: &[&str],
) -> Option<HashMap<String, opendash_db::config::ConfigValue>> {
    let store = opendash_db::config::PgConfigStore::new(ctx.pool.clone());
    let registry = opendash_db::config::registry::global();
    let keyring = crate::license::encryption::Keyring::from_secret(&ctx.secret);
    opendash_db::config::accessor::get_many_in(registry, &store, &keyring, keys)
        .await
        .ok()
}

/// `require_github_app_config()` (`github_app_auth.py:63-74`): app id +
/// slug + private key, each stripped, missing → the config error.
async fn github_app_config(
    ctx: &TransportContext,
) -> Result<(String, String, String), GithubError> {
    let values = app_config_values(
        ctx,
        &["GITHUB_APP_ID", "GITHUB_APP_SLUG", "GITHUB_APP_PRIVATE_KEY"],
    )
    .await
    .unwrap_or_default();
    let string = |key: &str| match values.get(key) {
        Some(opendash_db::config::ConfigValue::Str(value)) => value.clone(),
        Some(opendash_db::config::ConfigValue::Int(value)) => value.to_string(),
        Some(opendash_db::config::ConfigValue::Float(value)) => value.to_string(),
        Some(opendash_db::config::ConfigValue::Bool(true)) => "True".to_owned(),
        Some(opendash_db::config::ConfigValue::Bool(false)) => "False".to_owned(),
        _ => String::new(),
    };
    let app_id = string("GITHUB_APP_ID");
    let app_slug = string("GITHUB_APP_SLUG");
    let private_key = string("GITHUB_APP_PRIVATE_KEY");
    let config = (
        app_id.trim().to_owned(),
        app_slug.trim().to_owned(),
        normalize_private_key(Some(&private_key)),
    );
    let mut missing: Vec<&str> = Vec::new();
    if config.0.is_empty() {
        missing.push("app_id");
    }
    if config.1.is_empty() {
        missing.push("app_slug");
    }
    if config.2.is_empty() {
        missing.push("private_key");
    }
    if !missing.is_empty() {
        return Err(GithubError::Transport(format!(
            "GitHub App config missing: {}",
            missing.join(", ")
        )));
    }
    Ok(config)
}

/// `build_app_jwt` (`github_app_auth.py:77-89`): RS256 over
/// `iat=now-60, exp=now+540, iss=app_id`.
fn build_app_jwt_token(app_id: &str, private_key: &str) -> Result<String, GithubError> {
    let now = chrono::Utc::now().timestamp();
    let claims = build_app_jwt_claims(now, app_id);
    let key = jsonwebtoken::EncodingKey::from_rsa_pem(private_key.as_bytes())
        .map_err(|error| GithubError::Transport(format!("GitHub App JWT: {error}")))?;
    let mut header = jsonwebtoken::Header::new(jsonwebtoken::Algorithm::RS256);
    header.typ = Some("JWT".to_owned());
    #[derive(serde::Serialize)]
    struct Claims {
        iat: i64,
        exp: i64,
        iss: String,
    }
    jsonwebtoken::encode(
        &header,
        &Claims {
            iat: claims.iat,
            exp: claims.exp,
            iss: claims.iss,
        },
        &key,
    )
    .map_err(|error| GithubError::Transport(format!("GitHub App JWT: {error}")))
}

/// `installation_token` (`github_app_auth.py:174-193`): cached token or
/// a fresh mint. Without a Redis handle the mint runs through (the cache
/// only saves the POST; a mint failure still fails the connect either
/// way).
async fn installation_token(
    ctx: &TransportContext,
    installation_id: i64,
) -> Result<String, GithubError> {
    let cache_key = format!("github_app_installation_token:{installation_id}");
    if let Some(redis) = ctx.redis.as_ref() {
        match redis.get_string(&cache_key).await {
            Ok(Some(token)) if !token.is_empty() => return Ok(token),
            Ok(_) => {}
            Err(error) => {
                return Err(GithubError::Transport(format!(
                    "installation token cache: {error}"
                )))
            }
        }
    }
    let (app_id, _slug, private_key) = github_app_config(ctx).await?;
    let jwt = build_app_jwt_token(&app_id, &private_key)?;
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(30))
        .build()
        .map_err(|error| GithubError::Transport(error.to_string()))?;
    let response = client
        .post(format!(
            "https://api.github.com/app/installations/{installation_id}/access_tokens"
        ))
        .header("Authorization", format!("Bearer {jwt}"))
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28")
        .header("User-Agent", "pi-dash-github-app")
        .send()
        .await
        .map_err(|error| GithubError::Transport(error.to_string()))?;
    let status = response.status();
    let text = response.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(GithubError::Transport(format!(
            "installation token mint: HTTP {}: {text}",
            status.as_u16()
        )));
    }
    let payload: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    let token = payload
        .get("token")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    if token.is_empty() {
        return Err(GithubError::Transport(
            "GitHub did not return an installation token".to_owned(),
        ));
    }
    if let Some(redis) = ctx.redis.as_ref() {
        // `ttl = max(60, expires-now-60)`, default 55 minutes
        // (`github_app_auth.py:184-188`).
        let mut ttl: u64 = 55 * 60;
        if let Some(expires) = payload.get("expires_at").and_then(Value::as_str) {
            let normalized = expires.replace('Z', "+00:00");
            if let Ok(when) = chrono::DateTime::parse_from_rfc3339(&normalized) {
                let seconds =
                    (when.with_timezone(&chrono::Utc) - chrono::Utc::now()).num_seconds() - 60;
                ttl = u64::try_from(seconds.max(60)).unwrap_or(60);
            }
        }
        if let Err(error) = redis.set_ex(&cache_key, &token, ttl).await {
            return Err(GithubError::Transport(format!(
                "installation token cache: {error}"
            )));
        }
    }
    Ok(token)
}

/// The production `GithubClient` (`github_client.py:38-220`): a bearer
/// token plus the shared context for installation mints.
pub struct LiveGithubClient {
    token: String,
    ctx: TransportContext,
}

impl LiveGithubClient {
    fn headers(&self) -> Vec<(&'static str, String)> {
        vec![
            ("Authorization", format!("Bearer {}", self.token)),
            ("Accept", "application/vnd.github+json".to_owned()),
            ("X-GitHub-Api-Version", "2022-11-28".to_owned()),
            ("User-Agent", "pi-dash-github-sync".to_owned()),
        ]
    }

    async fn request_json(
        &self,
        method: reqwest::Method,
        url: &str,
        json: Option<&Value>,
    ) -> Result<(Value, Option<String>), GithubError> {
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(30))
            .build()
            .map_err(|error| GithubError::Transport(error.to_string()))?;
        let mut request = client.request(method, url);
        for (name, value) in self.headers() {
            request = request.header(name, value);
        }
        if let Some(body) = json {
            let text = serde_json::to_string(body).unwrap_or_default();
            request = request
                .header("Content-Type", "application/json")
                .body(text);
        }
        let response = request
            .send()
            .await
            .map_err(|error| GithubError::Transport(error.to_string()))?;
        let status = response.status().as_u16();
        let link = response
            .headers()
            .get("link")
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        let text = response.text().await.unwrap_or_default();
        // `_request` (`github_client.py:59-71`): 401/403/404 map by
        // status with the response text; anything else failing raises.
        if status == 401 {
            return Err(GithubError::Auth(text));
        }
        if status == 403 {
            return Err(GithubError::Permission(text));
        }
        if status == 404 {
            return Err(GithubError::NotFound(text));
        }
        if !(200..300).contains(&status) {
            return Err(GithubError::Transport(format!("HTTP {status}: {text}")));
        }
        let payload: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
        Ok((payload, link))
    }

    /// `_next_url`: the `rel="next"` link, if any, via the
    /// [`next_url`][opendash_db::app_integrations::queries_github::next_url]
    /// canonical (PIDASHCONV-1625).
    fn next_url(link: Option<&str>) -> Option<String> {
        link.and_then(next_url)
    }

    async fn paginate(&self, url: String) -> Result<Vec<Value>, GithubError> {
        paginate_with(url, |next: String| async move {
            self.request_json(reqwest::Method::GET, &next, None).await
        })
        .await
    }
}

/// `GithubClient._paginate` (`github_client.py:87-95`) decoupled from the
/// request layer: `fetch` returns each page's decoded payload plus its
/// raw `Link` header. A mapping payload iterates its keys, like Python's
/// `for item in response.json()`; `Null` contributes nothing.
///
/// The canonical copy (PIDASHCONV-1625): the services twin delegates
/// here, and OVL-10 passes the overlay's strict `request_json`. The
/// jobs twins keep their array-only contract (a deliberate documented
/// approximation, not this loop).
pub async fn paginate_with<F, Fut, E>(mut url: String, mut fetch: F) -> Result<Vec<Value>, E>
where
    F: FnMut(String) -> Fut,
    Fut: std::future::Future<Output = Result<(Value, Option<String>), E>>,
{
    let mut items = Vec::new();
    loop {
        let (payload, link) = fetch(url).await?;
        match payload {
            Value::Array(page) => items.extend(page),
            Value::Null => {}
            // A mapping payload iterates its keys, like Python's
            // `for item in response.json()` (the API never sends
            // one here, but the iteration is the ported behavior).
            Value::Object(map) => {
                items.extend(map.keys().map(|key| Value::String(key.clone())));
            }
            _ => {}
        }
        match link.as_deref().and_then(next_url) {
            Some(next) => url = next,
            None => return Ok(items),
        }
    }
}

impl GithubClient for LiveGithubClient {
    fn connect(auth: &ClientAuth) -> Result<Self, GithubError> {
        // The context rides a thread-local: the sync seam has no
        // parameter for it, and `attach` always runs on the request
        // task that installed it just before calling into the port.
        let ctx = TRANSPORT_CONTEXT.with(|slot| slot.borrow().clone());
        let ctx =
            ctx.ok_or_else(|| GithubError::Transport("github transport context".to_owned()))?;
        match auth {
            ClientAuth::Token(token) => {
                if token.is_empty() {
                    return Err(GithubError::Auth("empty token".to_owned()));
                }
                Ok(Self {
                    token: token.clone(),
                    ctx,
                })
            }
            ClientAuth::Installation(id) => {
                let id = *id;
                let minted = ctx.clone();
                let token = run_sync(async move { installation_token(&minted, id).await })?;
                Ok(Self { token, ctx })
            }
        }
    }

    fn get_authenticated_user(&self) -> Result<Value, GithubError> {
        let this = Self {
            token: self.token.clone(),
            ctx: self.ctx.clone(),
        };
        run_sync(async move {
            this.request_json(reqwest::Method::GET, "https://api.github.com/user", None)
                .await
                .map(|(payload, _)| payload)
        })
    }

    fn list_user_repos(&self, page: i64) -> Result<(Vec<Value>, bool), GithubError> {
        let this = Self {
            token: self.token.clone(),
            ctx: self.ctx.clone(),
        };
        run_sync(async move {
            let url = format!(
                "https://api.github.com/user/repos?affiliation=owner%2Ccollaborator%2Corganization_member&per_page=100&sort=updated&page={page}"
            );
            let (payload, link) = this.request_json(reqwest::Method::GET, &url, None).await?;
            let repos = match payload {
                Value::Array(repos) => repos,
                _ => Vec::new(),
            };
            Ok((repos, Self::next_url(link.as_deref()).is_some()))
        })
    }

    fn get_repo(&self, owner: &str, name: &str) -> Result<Value, GithubError> {
        let this = Self {
            token: self.token.clone(),
            ctx: self.ctx.clone(),
        };
        let url = format!("https://api.github.com/repos/{owner}/{name}");
        run_sync(async move {
            this.request_json(reqwest::Method::GET, &url, None)
                .await
                .map(|(payload, _)| payload)
        })
    }

    fn list_all_open_issues(&self, owner: &str, name: &str) -> Result<Vec<Value>, GithubError> {
        let this = Self {
            token: self.token.clone(),
            ctx: self.ctx.clone(),
        };
        // `{"state": "open", "per_page": 100, "sort": "updated",
        // "direction": "desc"}` in insertion order (`:136-140`).
        let url = format!(
            "https://api.github.com/repos/{owner}/{name}/issues?state=open&per_page=100&sort=updated&direction=desc"
        );
        run_sync(async move { this.paginate(url).await })
    }

    fn list_issue_comments(
        &self,
        owner: &str,
        name: &str,
        number: i64,
    ) -> Result<Vec<Value>, GithubError> {
        let this = Self {
            token: self.token.clone(),
            ctx: self.ctx.clone(),
        };
        // `{"per_page": 100, "sort": "created", "direction": "asc"}`
        // (`:149-153`).
        let url = format!(
            "https://api.github.com/repos/{owner}/{name}/issues/{number}/comments?per_page=100&sort=created&direction=asc"
        );
        run_sync(async move { this.paginate(url).await })
    }

    fn post_issue_comment(
        &self,
        owner: &str,
        name: &str,
        number: i64,
        body: &str,
    ) -> Result<Value, GithubError> {
        let this = Self {
            token: self.token.clone(),
            ctx: self.ctx.clone(),
        };
        let url = format!("https://api.github.com/repos/{owner}/{name}/issues/{number}/comments");
        let payload = serde_json::json!({"body": body});
        run_sync(async move {
            this.request_json(reqwest::Method::POST, &url, Some(&payload))
                .await
                .map(|(payload, _)| payload)
        })
    }

    fn get_pull_request(&self, owner: &str, name: &str, number: i64) -> Result<Value, GithubError> {
        let this = Self {
            token: self.token.clone(),
            ctx: self.ctx.clone(),
        };
        let url = format!("https://api.github.com/repos/{owner}/{name}/pulls/{number}");
        run_sync(async move {
            this.request_json(reqwest::Method::GET, &url, None)
                .await
                .map(|(payload, _)| payload)
        })
    }
}

std::thread_local! {
    /// The ambient transport context for the sync `GithubClient` seam.
    static TRANSPORT_CONTEXT: std::cell::RefCell<Option<TransportContext>> =
        const { std::cell::RefCell::new(None) };
}

/// Install the ambient transport context around one sync-seam call.
/// The guard restores the previous value on drop.
pub struct TransportGuard {
    previous: Option<TransportContext>,
}

impl TransportGuard {
    /// Install `ctx` as the ambient context; the guard restores
    /// the previous value on drop.
    pub fn install(ctx: TransportContext) -> Self {
        let previous = TRANSPORT_CONTEXT.with(|slot| slot.borrow_mut().replace(ctx));
        Self { previous }
    }
}

impl Drop for TransportGuard {
    fn drop(&mut self) {
        TRANSPORT_CONTEXT.with(|slot| *slot.borrow_mut() = self.previous.take());
    }
}

/// Unwrap the driver error a SeaORM failure carries, so store-error bytes
/// stay what sqlx rendered (`{context}: {driver}`), not SeaORM's
/// `Execution Error: …` wrapper. Non-driver failures stay a protocol
/// error text (the `read::DbError::from_orm` precedent).
fn sqlx_err(error: sea_orm::DbErr) -> sqlx::Error {
    use sea_orm::{DbErr, RuntimeErr};
    match error {
        DbErr::Exec(RuntimeErr::SqlxError(inner))
        | DbErr::Query(RuntimeErr::SqlxError(inner))
        | DbErr::Conn(RuntimeErr::SqlxError(inner)) => inner,
        other => sqlx::Error::Protocol(other.to_string()),
    }
}

/// Borrow the driver error, if any (classification guards).
fn as_sqlx(error: &sea_orm::DbErr) -> Option<&sqlx::Error> {
    use sea_orm::{DbErr, RuntimeErr};
    match error {
        DbErr::Exec(RuntimeErr::SqlxError(inner))
        | DbErr::Query(RuntimeErr::SqlxError(inner))
        | DbErr::Conn(RuntimeErr::SqlxError(inner)) => Some(inner),
        _ => None,
    }
}

/// Map a database failure into the `pr_links` store error.
fn pr_store_error(context: &str, error: sea_orm::DbErr) -> StoreError {
    let _ = context;
    StoreError(format!("{context}: {}", sqlx_err(error)))
}

/// Map a row-decode failure into the `pr_links` store error (same bytes
/// as the query path: `{context}: {driver}`).
fn pr_map_error(context: &str, error: sqlx::Error) -> StoreError {
    StoreError(format!("{context}: {error}"))
}

/// Which API surface a [`PoolPrStore`] speaks for.
///
/// The two REST surfaces chose different sentinel prefixes for the same
/// two store failures (`relations: …` on the app surface, `pr-links: …`
/// on the v1 surface); each handler maps only its own prefix to 404/400,
/// so the store must emit the caller's bytes exactly. MCP instead
/// surfaces every store failure as untagged `TOOL_ERROR` text (no
/// prefix, no payload marker). There is no default: every construction
/// site names its surface explicitly.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrLinksSurface {
    /// `app_issues/handlers_relations.rs` (`relations: …` sentinels).
    Relations,
    /// `v1_work_items/handlers_pr_links.rs` (`pr-links: …` sentinels).
    PrLinks,
    /// The overlay MCP workpad/PR tools (`tools_workpad_prs.rs`):
    /// untagged sentinels (PIDASHCONV-1606). The overlay's local
    /// `McpPrStore` executes the same SQL text with the same binds;
    /// this surface lets it call the OSS store without changing a
    /// Tier-2 byte.
    Mcp,
}

impl PrLinksSurface {
    /// The sentinel prefix for this surface (`relations` / `pr-links`);
    /// `None` on MCP, whose failures are untagged.
    fn tag(self) -> Option<&'static str> {
        match self {
            PrLinksSurface::Relations => Some("relations"),
            PrLinksSurface::PrLinks => Some("pr-links"),
            PrLinksSurface::Mcp => None,
        }
    }

    /// The deleted-project lookup miss: the REST handlers map it to the
    /// 404 `DoesNotExist` body (Python's `self.project` fetch on
    /// `save()`); MCP surfaces the untagged string as `TOOL_ERROR`
    /// text.
    fn workspace_miss(self) -> String {
        match self.tag() {
            Some(tag) => format!("{tag}: project workspace not found"),
            None => "project workspace not found".to_owned(),
        }
    }

    /// The mid-attach integrity-failure marker prefix (Python's uncaught
    /// `IntegrityError` → the payload 400); `None` on MCP, where
    /// integrity failures keep the generic `{context}: {error}` shape.
    fn payload_invalid(self) -> Option<String> {
        self.tag().map(|tag| format!("{tag}: payload not valid"))
    }
}

/// Map a mid-attach write failure: on the REST surfaces, integrity
/// violations carry the payload marker (Python's `IntegrityError` 400);
/// on MCP every failure keeps the generic store error (surfaced as
/// `TOOL_ERROR` text).
fn pr_write_error(surface: PrLinksSurface, context: &str, error: sea_orm::DbErr) -> StoreError {
    let error = sqlx_err(error);
    match surface.payload_invalid() {
        Some(marker) if is_integrity_error(&error) => {
            StoreError(format!("{marker}: {context}: {error}"))
        }
        _ => StoreError(format!("{context}: {error}")),
    }
}

/// The live `PrLinksStore`: pool + request actor, shared by the API
/// surfaces and MCP. Audit columns follow
/// CRUM (`BaseModel.save`): creates stamp `created_by`, updates stamp
/// `updated_by`, deletes stamp `updated_by`. The project workspace
/// resolves at write time (mirroring `save()`'s lazy project fetch),
/// deleted projects miss → the 404 sentinel.
pub struct PoolPrStore {
    pool: sqlx::PgPool,
    surface: PrLinksSurface,
}

impl PoolPrStore {
    /// Build for `surface`: the store emits that surface's sentinel
    /// bytes (see [`PrLinksSurface`]).
    pub fn new(pool: sqlx::PgPool, surface: PrLinksSurface) -> Self {
        Self { pool, surface }
    }

    async fn workspace_of(&self, project_id: &uuid::Uuid) -> Result<uuid::Uuid, StoreError> {
        // The public read service (OVL-05); deleted projects miss →
        // the 404 sentinel (Python's `self.project` traversal on
        // `save()`).
        crate::read::workspace_of(&self.pool, project_id)
            .await
            .map_err(|error| match error {
                crate::read::Error::NotFound => StoreError(self.surface.workspace_miss()),
                crate::read::Error::Db(err) => {
                    let source = err.into_source();
                    StoreError(format!("project workspace: {source}"))
                }
                // Unreachable: the lookup never fails mid-row.
                crate::read::Error::Failed(site) => {
                    StoreError(format!("project workspace: {site}"))
                }
            })
    }
}

/// Map an entity row: the store's shape after the SeaORM conversion.
/// PDASHOSS01-355: PR links live in `git_code_review_links`
/// (provider='github'); `namespace` maps to `repo_owner`,
/// `external_iid` to `pr_number`, `remote_updated_at` to
/// `pr_updated_at`, and state `merged` collapses to `closed` for the
/// GitHub shape.
fn pr_link_model_row(model: opendash_db::entity::git_code_review_links::Model) -> PrLinkRow {
    let state = if model.state == "merged" {
        "closed".to_owned()
    } else {
        model.state.clone()
    };
    PrLinkRow {
        id: model.id,
        project_id: model.project_id,
        issue_id: model.issue_id,
        repo_owner: model.namespace.clone(),
        repo_name: model.repo_name.clone(),
        pr_number: model.external_iid.parse::<i64>().unwrap_or(0),
        url: model.url.clone(),
        title: model.title.clone(),
        state,
        merged: model.merged,
        draft: model.draft,
        pr_updated_at: model
            .remote_updated_at
            .map(|stamp| stamp.to_rfc3339_opts(chrono::SecondsFormat::Micros, true)),
    }
}

/// Map a PR-link row: the v1 detach path reuses the store's mapper
/// for its pre-delete read.
pub fn pr_link_row_from(row: &sqlx::postgres::PgRow) -> Result<PrLinkRow, StoreError> {
    use sqlx::Row as _;
    Ok(PrLinkRow {
        id: row
            .try_get("id")
            .map_err(|error| pr_map_error("pr link map", error))?,
        project_id: row
            .try_get("project_id")
            .map_err(|error| pr_map_error("pr link map", error))?,
        issue_id: row
            .try_get("issue_id")
            .map_err(|error| pr_map_error("pr link map", error))?,
        repo_owner: row
            .try_get("repo_owner")
            .map_err(|error| pr_map_error("pr link map", error))?,
        repo_name: row
            .try_get("repo_name")
            .map_err(|error| pr_map_error("pr link map", error))?,
        pr_number: row
            .try_get::<i32, _>("pr_number")
            .map(i64::from)
            .map_err(|error| pr_map_error("pr link map", error))?,
        url: row
            .try_get("url")
            .map_err(|error| pr_map_error("pr link map", error))?,
        title: row
            .try_get("title")
            .map_err(|error| pr_map_error("pr link map", error))?,
        state: row
            .try_get("state")
            .map_err(|error| pr_map_error("pr link map", error))?,
        merged: row
            .try_get("merged")
            .map_err(|error| pr_map_error("pr link map", error))?,
        draft: row
            .try_get("draft")
            .map_err(|error| pr_map_error("pr link map", error))?,
        pr_updated_at: row
            .try_get::<Option<chrono::DateTime<chrono::Utc>>, _>("pr_updated_at")
            .map(|stamp| {
                stamp.map(|stamp| stamp.to_rfc3339_opts(chrono::SecondsFormat::Micros, true))
            })
            .map_err(|error| pr_map_error("pr link map", error))?,
    })
}

impl PrLinksStore for PoolPrStore {
    async fn installation_for_account(
        &self,
        workspace_slug: &str,
        owner: &str,
    ) -> Result<Option<InstallationRow>, StoreError> {
        // `INSTALLATION_LOOKUP_SQL`: live github_app account on the
        // workspace, case-folded login, newest first (NEWPIDASH-210:
        // reads git_provider_accounts since the sunset, not the legacy
        // github_app_installations table).
        use opendash_db::entity::{git_provider_accounts, workspaces};
        use sea_orm::sea_query::{Expr, Func};
        use sea_orm::{
            ColumnTrait as _, EntityTrait as _, JoinType, QueryFilter as _, QueryOrder as _,
            QuerySelect as _, RelationTrait as _,
        };
        let db = opendash_db::pool::sea_orm_connection(&self.pool);
        let row: Option<(Uuid, String)> = git_provider_accounts::Entity::find()
            .select_only()
            .column(git_provider_accounts::Column::Id)
            .column(git_provider_accounts::Column::ExternalAccountId)
            .join(
                JoinType::InnerJoin,
                git_provider_accounts::Relation::Workspaces.def(),
            )
            .filter(git_provider_accounts::Column::DeletedAt.is_null())
            .filter(git_provider_accounts::Column::Provider.eq("github"))
            .filter(git_provider_accounts::Column::HostUrl.eq("https://github.com"))
            .filter(git_provider_accounts::Column::AuthType.eq("github_app"))
            .filter(workspaces::Column::Slug.eq(workspace_slug))
            .filter(
                Expr::expr(Func::lower(Expr::col((
                    git_provider_accounts::Entity,
                    git_provider_accounts::Column::ExternalAccountLogin,
                ))))
                .eq(Func::lower(Expr::value(owner))),
            )
            .order_by_desc(git_provider_accounts::Column::CreatedAt)
            .limit(1)
            .into_tuple::<(Uuid, String)>()
            .one(&db)
            .await
            .map_err(|error| pr_store_error("installation lookup", error))?;
        row.map(|(id, external_account_id)| {
            let installation_id = external_account_id.parse::<i64>().map_err(|_| {
                StoreError(format!(
                    "installation lookup: invalid external_account_id {external_account_id:?}"
                ))
            })?;
            Ok(InstallationRow {
                id,
                installation_id,
            })
        })
        .transpose()
    }

    async fn issue_exists(
        &self,
        issue_id: Uuid,
        project_id: Uuid,
        workspace_slug: &str,
    ) -> Result<bool, StoreError> {
        // `ISSUE_EXISTS_SQL`: live issue in the workspace.
        use opendash_db::entity::{issues, workspaces};
        use sea_orm::{
            ColumnTrait as _, EntityTrait as _, JoinType, QueryFilter as _, QuerySelect as _,
            RelationTrait as _,
        };
        let db = opendash_db::pool::sea_orm_connection(&self.pool);
        let row: Option<Uuid> = issues::Entity::find()
            .select_only()
            .column(issues::Column::Id)
            .join(JoinType::InnerJoin, issues::Relation::Workspaces.def())
            .filter(issues::Column::DeletedAt.is_null())
            .filter(issues::Column::Id.eq(issue_id))
            .filter(issues::Column::ProjectId.eq(project_id))
            .filter(workspaces::Column::Slug.eq(workspace_slug))
            .limit(1)
            .into_tuple::<Uuid>()
            .one(&db)
            .await
            .map_err(|error| pr_store_error("issue exists", error))?;
        Ok(row.is_some())
    }

    async fn pr_link_by_pr(
        &self,
        owner: &str,
        name: &str,
        number: i64,
    ) -> Result<Option<PrLinkRow>, StoreError> {
        // PDASHOSS01-355: generic `git_code_review_links` (provider
        // 'github') is the source of truth; `external_iid` is the
        // string form of the PR number.
        use opendash_db::entity::git_code_review_links;
        use sea_orm::{
            ColumnTrait as _, EntityTrait as _, QueryFilter as _, QueryOrder as _, QuerySelect as _,
        };
        let db = opendash_db::pool::sea_orm_connection(&self.pool);
        let model = git_code_review_links::Entity::find()
            .filter(git_code_review_links::Column::DeletedAt.is_null())
            .filter(git_code_review_links::Column::Provider.eq("github"))
            .filter(git_code_review_links::Column::HostUrl.eq("https://github.com"))
            .filter(git_code_review_links::Column::Namespace.eq(owner))
            .filter(git_code_review_links::Column::RepoName.eq(name))
            .filter(git_code_review_links::Column::ExternalIid.eq(number.to_string()))
            .order_by_desc(git_code_review_links::Column::CreatedAt)
            .limit(1)
            .one(&db)
            .await
            .map_err(|error| pr_store_error("pr link lookup", error))?;
        Ok(model.map(pr_link_model_row))
    }

    async fn review_link_by_pr(
        &self,
        owner: &str,
        name: &str,
        number: &str,
    ) -> Result<Option<ReviewLinkRow>, StoreError> {
        use opendash_db::entity::git_code_review_links;
        use sea_orm::{
            ColumnTrait as _, EntityTrait as _, QueryFilter as _, QueryOrder as _, QuerySelect as _,
        };
        let db = opendash_db::pool::sea_orm_connection(&self.pool);
        let model = git_code_review_links::Entity::find()
            .filter(git_code_review_links::Column::DeletedAt.is_null())
            .filter(git_code_review_links::Column::Provider.eq("github"))
            .filter(git_code_review_links::Column::HostUrl.eq("https://github.com"))
            .filter(git_code_review_links::Column::Namespace.eq(owner))
            .filter(git_code_review_links::Column::RepoName.eq(name))
            .filter(git_code_review_links::Column::ExternalIid.eq(number))
            .order_by_desc(git_code_review_links::Column::CreatedAt)
            .limit(1)
            .one(&db)
            .await
            .map_err(|error| pr_store_error("review link lookup", error))?;
        Ok(model.map(|model| ReviewLinkRow {
            id: model.id,
            issue_id: model.issue_id,
            metadata: model.metadata,
        }))
    }

    async fn create_pr_link(
        &self,
        new: &NewPrLink,
        now: &chrono::DateTime<chrono::Utc>,
        actor_id: Option<Uuid>,
    ) -> Result<CreatePrLinkOutcome, StoreError> {
        let workspace_id = self.workspace_of(&new.project_id).await?;
        // PDASHOSS01-355: insert into generic `git_code_review_links`
        // (provider='github', namespace, external_iid string).
        // `repo_external_id` is '' so the namespace conditional unique
        // applies, matching the raw-SQL `PR_LINK_INSERT_SQL`.
        use opendash_db::entity::git_code_review_links;
        use sea_orm::ActiveModelTrait as _;
        let db = opendash_db::pool::sea_orm_connection(&self.pool);
        // `PR_LINK_INSERT_SQL` (generic).
        let model = git_code_review_links::ActiveModel {
            id: sea_orm::Set(new.id),
            created_at: sea_orm::Set((*now).fixed_offset()),
            updated_at: sea_orm::Set((*now).fixed_offset()),
            created_by_id: sea_orm::Set(actor_id),
            updated_by_id: sea_orm::Set(None),
            deleted_at: sea_orm::Set(None),
            project_id: sea_orm::Set(new.project_id),
            workspace_id: sea_orm::Set(workspace_id),
            issue_id: sea_orm::Set(new.issue_id),
            provider: sea_orm::Set("github".to_owned()),
            host_url: sea_orm::Set("https://github.com".to_owned()),
            namespace: sea_orm::Set(new.repo_owner.clone()),
            repo_name: sea_orm::Set(new.repo_name.clone()),
            repo_external_id: sea_orm::Set(String::new()),
            external_id: sea_orm::Set(String::new()),
            external_iid: sea_orm::Set(new.pr_number.to_string()),
            url: sea_orm::Set(new.url.clone()),
            title: sea_orm::Set(new.title.clone()),
            state: sea_orm::Set(new.state.clone()),
            merged: sea_orm::Set(new.merged),
            draft: sea_orm::Set(new.draft),
            remote_updated_at: sea_orm::Set(
                new.pr_updated_at
                    .as_deref()
                    .and_then(parse_snapshot_dt)
                    .map(|stamp| stamp.fixed_offset()),
            ),
            metadata: sea_orm::Set(serde_json::json!({})),
        };
        match model.insert(&db).await {
            Ok(_) => Ok(CreatePrLinkOutcome::Created(Box::new(PrLinkRow {
                id: new.id,
                project_id: new.project_id,
                issue_id: new.issue_id,
                repo_owner: new.repo_owner.clone(),
                repo_name: new.repo_name.clone(),
                pr_number: new.pr_number,
                url: new.url.clone(),
                title: new.title.clone(),
                state: new.state.clone(),
                merged: new.merged,
                draft: new.draft,
                pr_updated_at: new.pr_updated_at.clone(),
            }))),
            Err(error) if as_sqlx(&error).is_some_and(is_unique_violation) => {
                Ok(CreatePrLinkOutcome::Conflict)
            }
            // MCP has no payload marker: every non-race failure keeps
            // the generic shape (surfaced as `TOOL_ERROR` text).
            Err(error) => Err(pr_write_error(self.surface, "pr link insert", error)),
        }
    }

    async fn create_review_link(
        &self,
        new: &NewReviewLink,
        now: &chrono::DateTime<chrono::Utc>,
        actor_id: Option<Uuid>,
    ) -> Result<ReviewLinkRow, StoreError> {
        let workspace_id = self.workspace_of(&new.project_id).await?;
        use opendash_db::entity::git_code_review_links;
        use sea_orm::ActiveModelTrait as _;
        let db = opendash_db::pool::sea_orm_connection(&self.pool);
        // `REVIEW_LINK_INSERT_SQL`.
        let model = git_code_review_links::ActiveModel {
            id: sea_orm::Set(new.id),
            created_at: sea_orm::Set((*now).fixed_offset()),
            updated_at: sea_orm::Set((*now).fixed_offset()),
            created_by_id: sea_orm::Set(actor_id),
            updated_by_id: sea_orm::Set(None),
            deleted_at: sea_orm::Set(None),
            project_id: sea_orm::Set(new.project_id),
            workspace_id: sea_orm::Set(workspace_id),
            issue_id: sea_orm::Set(new.issue_id),
            provider: sea_orm::Set("github".to_owned()),
            host_url: sea_orm::Set("https://github.com".to_owned()),
            namespace: sea_orm::Set(new.namespace.clone()),
            repo_name: sea_orm::Set(new.repo_name.clone()),
            repo_external_id: sea_orm::Set(String::new()),
            external_id: sea_orm::Set(String::new()),
            external_iid: sea_orm::Set(new.external_iid.clone()),
            url: sea_orm::Set(new.url.clone()),
            title: sea_orm::Set(new.title.clone()),
            state: sea_orm::Set(new.state.clone()),
            merged: sea_orm::Set(new.merged),
            draft: sea_orm::Set(new.draft),
            remote_updated_at: sea_orm::Set(
                new.remote_updated_at
                    .as_deref()
                    .and_then(parse_snapshot_dt)
                    .map(|stamp| stamp.fixed_offset()),
            ),
            metadata: sea_orm::Set(new.metadata.clone()),
        };
        model
            .insert(&db)
            .await
            .map_err(|error| pr_write_error(self.surface, "review link insert", error))?;
        Ok(ReviewLinkRow {
            id: new.id,
            issue_id: new.issue_id,
            metadata: new.metadata.clone(),
        })
    }

    async fn update_review_link(
        &self,
        id: Uuid,
        fields: &ReviewMirrorFields,
        now: &chrono::DateTime<chrono::Utc>,
        actor_id: Option<Uuid>,
    ) -> Result<(), StoreError> {
        let workspace_id = self.workspace_of(&fields.project_id).await?;
        use opendash_db::entity::git_code_review_links;
        use sea_orm::sea_query::Expr;
        use sea_orm::{ColumnTrait as _, EntityTrait as _, QueryFilter as _};
        let db = opendash_db::pool::sea_orm_connection(&self.pool);
        // `REVIEW_LINK_UPDATE_SQL`.
        git_code_review_links::Entity::update_many()
            .col_expr(
                git_code_review_links::Column::UpdatedAt,
                Expr::value((*now).fixed_offset()),
            )
            .col_expr(
                git_code_review_links::Column::UpdatedById,
                Expr::value(actor_id),
            )
            .col_expr(
                git_code_review_links::Column::ProjectId,
                Expr::value(fields.project_id),
            )
            .col_expr(
                git_code_review_links::Column::WorkspaceId,
                Expr::value(workspace_id),
            )
            .col_expr(
                git_code_review_links::Column::IssueId,
                Expr::value(fields.issue_id),
            )
            .col_expr(
                git_code_review_links::Column::Url,
                Expr::value(fields.url.clone()),
            )
            .col_expr(
                git_code_review_links::Column::Title,
                Expr::value(fields.title.clone()),
            )
            .col_expr(
                git_code_review_links::Column::State,
                Expr::value(fields.state.clone()),
            )
            .col_expr(
                git_code_review_links::Column::Merged,
                Expr::value(fields.merged),
            )
            .col_expr(
                git_code_review_links::Column::Draft,
                Expr::value(fields.draft),
            )
            .col_expr(
                git_code_review_links::Column::RemoteUpdatedAt,
                Expr::value(
                    fields
                        .remote_updated_at
                        .as_deref()
                        .and_then(parse_snapshot_dt)
                        .map(|stamp| stamp.fixed_offset()),
                ),
            )
            .col_expr(
                git_code_review_links::Column::Metadata,
                Expr::value(fields.metadata.clone()),
            )
            .filter(git_code_review_links::Column::Id.eq(id))
            .exec(&db)
            .await
            .map_err(|error| pr_write_error(self.surface, "review link update", error))?;
        Ok(())
    }

    async fn delete_pr_link(
        &self,
        id: Uuid,
        now: &chrono::DateTime<chrono::Utc>,
        actor_id: Option<Uuid>,
    ) -> Result<(), StoreError> {
        // PDASHOSS01-355: soft-delete the generic row (provider
        // 'github'), matching `PR_LINK_SOFT_DELETE_SQL`.
        use opendash_db::entity::git_code_review_links;
        use sea_orm::sea_query::Expr;
        use sea_orm::{ColumnTrait as _, EntityTrait as _, QueryFilter as _};
        let db = opendash_db::pool::sea_orm_connection(&self.pool);
        // `PR_LINK_SOFT_DELETE_SQL` (generic).
        git_code_review_links::Entity::update_many()
            .col_expr(
                git_code_review_links::Column::DeletedAt,
                Expr::value((*now).fixed_offset()),
            )
            .col_expr(
                git_code_review_links::Column::UpdatedAt,
                Expr::value((*now).fixed_offset()),
            )
            .col_expr(
                git_code_review_links::Column::UpdatedById,
                Expr::value(actor_id),
            )
            .filter(git_code_review_links::Column::Id.eq(id))
            .filter(git_code_review_links::Column::Provider.eq("github"))
            .filter(git_code_review_links::Column::HostUrl.eq("https://github.com"))
            .exec(&db)
            .await
            .map_err(|error| pr_store_error("pr link delete", error))?;
        Ok(())
    }

    async fn delete_review_link(
        &self,
        id: Uuid,
        now: &chrono::DateTime<chrono::Utc>,
        actor_id: Option<Uuid>,
    ) -> Result<(), StoreError> {
        use opendash_db::entity::git_code_review_links;
        use sea_orm::sea_query::Expr;
        use sea_orm::{ColumnTrait as _, EntityTrait as _, QueryFilter as _};
        let db = opendash_db::pool::sea_orm_connection(&self.pool);
        // `REVIEW_LINK_SOFT_DELETE_SQL`.
        git_code_review_links::Entity::update_many()
            .col_expr(
                git_code_review_links::Column::DeletedAt,
                Expr::value((*now).fixed_offset()),
            )
            .col_expr(
                git_code_review_links::Column::UpdatedAt,
                Expr::value((*now).fixed_offset()),
            )
            .col_expr(
                git_code_review_links::Column::UpdatedById,
                Expr::value(actor_id),
            )
            .filter(git_code_review_links::Column::Id.eq(id))
            .exec(&db)
            .await
            .map_err(|error| pr_store_error("review link delete", error))?;
        Ok(())
    }
}

/// Parse a snapshot ISO datetime (`GithubAdapter.parse_dt` format) for a
/// timestamptz bind.
fn parse_snapshot_dt(raw: &str) -> Option<chrono::DateTime<chrono::Utc>> {
    chrono::DateTime::parse_from_rfc3339(raw)
        .ok()
        .map(|aware| aware.with_timezone(&chrono::Utc))
}

#[cfg(test)]
mod tests {
    use super::*;

    // -- statement shapes (TAIL-1 conversion) ---------------------------------

    #[test]
    fn installation_lookup_join_shape() {
        // `INSTALLATION_LOOKUP_SQL`: live github_app account on the
        // workspace, case-folded login, newest first (NEWPIDASH-210:
        // generic table, never the legacy github_app_installations).
        use opendash_db::entity::{git_provider_accounts, workspaces};
        use sea_orm::sea_query::{Expr, Func};
        use sea_orm::{
            ColumnTrait, DbBackend, EntityTrait, JoinType, QueryFilter, QueryOrder, QuerySelect,
            QueryTrait, RelationTrait,
        };
        let sql = git_provider_accounts::Entity::find()
            .select_only()
            .column(git_provider_accounts::Column::Id)
            .column(git_provider_accounts::Column::ExternalAccountId)
            .join(
                JoinType::InnerJoin,
                git_provider_accounts::Relation::Workspaces.def(),
            )
            .filter(git_provider_accounts::Column::DeletedAt.is_null())
            .filter(git_provider_accounts::Column::Provider.eq("github"))
            .filter(git_provider_accounts::Column::HostUrl.eq("https://github.com"))
            .filter(git_provider_accounts::Column::AuthType.eq("github_app"))
            .filter(workspaces::Column::Slug.eq("ws"))
            .filter(
                Expr::expr(Func::lower(Expr::col((
                    git_provider_accounts::Entity,
                    git_provider_accounts::Column::ExternalAccountLogin,
                ))))
                .eq(Func::lower(Expr::val("owner"))),
            )
            .order_by_desc(git_provider_accounts::Column::CreatedAt)
            .limit(1)
            .build(DbBackend::Postgres)
            .to_string();
        assert!(
            sql.contains(
                "INNER JOIN \"workspaces\" ON \"git_provider_accounts\".\"workspace_id\" = \"workspaces\".\"id\""
            ) && sql.contains(
                "LOWER(\"git_provider_accounts\".\"external_account_login\") = LOWER('owner')"
            ) && sql.contains("ORDER BY \"git_provider_accounts\".\"created_at\" DESC")
                && sql.contains("LIMIT 1")
                && !sql.contains("github_app_installations"),
            "installation lookup shape: {sql}"
        );
    }

    #[test]
    fn issue_exists_join_shape() {
        // `ISSUE_EXISTS_SQL`: live issue in the workspace.
        use opendash_db::entity::{issues, workspaces};
        use sea_orm::{
            ColumnTrait, DbBackend, EntityTrait, JoinType, QueryFilter, QuerySelect, QueryTrait,
            RelationTrait,
        };
        let sql = issues::Entity::find()
            .select_only()
            .column(issues::Column::Id)
            .join(JoinType::InnerJoin, issues::Relation::Workspaces.def())
            .filter(issues::Column::DeletedAt.is_null())
            .filter(issues::Column::Id.eq(Uuid::nil()))
            .filter(issues::Column::ProjectId.eq(Uuid::nil()))
            .filter(workspaces::Column::Slug.eq("ws"))
            .limit(1)
            .build(DbBackend::Postgres)
            .to_string();
        assert!(
            sql.contains(
                "INNER JOIN \"workspaces\" ON \"issues\".\"workspace_id\" = \"workspaces\".\"id\""
            ) && sql.contains("\"slug\" = 'ws'")
                && sql.contains("\"deleted_at\" IS NULL")
                && sql.ends_with("LIMIT 1"),
            "issue exists shape: {sql}"
        );
    }

    #[test]
    fn pr_link_lookup_shape() {
        // PDASHOSS01-355: `pr_link_by_pr` queries the generic table
        // (provider 'github', namespace, external_iid string).
        use opendash_db::entity::git_code_review_links;
        use sea_orm::{
            ColumnTrait, DbBackend, EntityTrait, QueryFilter, QueryOrder, QuerySelect, QueryTrait,
        };
        let sql = git_code_review_links::Entity::find()
            .filter(git_code_review_links::Column::DeletedAt.is_null())
            .filter(git_code_review_links::Column::Provider.eq("github"))
            .filter(git_code_review_links::Column::HostUrl.eq("https://github.com"))
            .filter(git_code_review_links::Column::Namespace.eq("owner"))
            .filter(git_code_review_links::Column::RepoName.eq("repo"))
            .filter(git_code_review_links::Column::ExternalIid.eq("7"))
            .order_by_desc(git_code_review_links::Column::CreatedAt)
            .limit(1)
            .build(DbBackend::Postgres)
            .to_string();
        assert!(
            sql.contains("\"provider\" = 'github'")
                && sql.contains("\"host_url\" = 'https://github.com'")
                && sql.contains("\"namespace\" = 'owner'")
                && sql.contains("\"external_iid\" = '7'")
                && !sql.contains("github_pull_request_links"),
            "pr link lookup shape: {sql}"
        );
    }

    #[test]
    fn pr_link_model_row_maps_github_shape() {
        // PDASHOSS01-355: namespace -> repo_owner, external_iid ->
        // pr_number, merged collapses to closed.
        use opendash_db::entity::git_code_review_links;
        let now = chrono::DateTime::parse_from_rfc3339("2026-01-02T03:04:05+00:00")
            .unwrap()
            .fixed_offset();
        let model = git_code_review_links::Model {
            created_at: now,
            updated_at: now,
            deleted_at: None,
            id: Uuid::nil(),
            provider: "github".to_owned(),
            host_url: "https://github.com".to_owned(),
            namespace: "acme".to_owned(),
            repo_name: "repo".to_owned(),
            repo_external_id: String::new(),
            external_id: String::new(),
            external_iid: "42".to_owned(),
            url: "https://github.com/acme/repo/pull/42".to_owned(),
            title: "T".to_owned(),
            state: "merged".to_owned(),
            merged: true,
            draft: false,
            remote_updated_at: Some(now),
            metadata: serde_json::json!({}),
            created_by_id: None,
            issue_id: Uuid::nil(),
            project_id: Uuid::nil(),
            updated_by_id: None,
            workspace_id: Uuid::nil(),
        };
        let row = pr_link_model_row(model);
        assert_eq!(row.repo_owner, "acme");
        assert_eq!(row.repo_name, "repo");
        assert_eq!(row.pr_number, 42);
        assert_eq!(row.state, "closed");
        assert!(row.merged);
        assert!(row.pr_updated_at.is_some());
    }

    #[test]
    fn review_link_lookup_shape() {
        // `REVIEW_LINK_LOOKUP_SQL`: github mirror, newest first.
        use opendash_db::entity::git_code_review_links;
        use sea_orm::{
            ColumnTrait, DbBackend, EntityTrait, QueryFilter, QueryOrder, QuerySelect, QueryTrait,
        };
        let sql = git_code_review_links::Entity::find()
            .filter(git_code_review_links::Column::DeletedAt.is_null())
            .filter(git_code_review_links::Column::Provider.eq("github"))
            .filter(git_code_review_links::Column::HostUrl.eq("https://github.com"))
            .filter(git_code_review_links::Column::Namespace.eq("owner"))
            .filter(git_code_review_links::Column::RepoName.eq("repo"))
            .filter(git_code_review_links::Column::ExternalIid.eq("7"))
            .order_by_desc(git_code_review_links::Column::CreatedAt)
            .limit(1)
            .build(DbBackend::Postgres)
            .to_string();
        assert!(
            sql.contains("\"provider\" = 'github'")
                && sql.contains("\"host_url\" = 'https://github.com'")
                && sql.contains("ORDER BY \"git_code_review_links\".\"created_at\" DESC"),
            "review link lookup shape: {sql}"
        );
    }

    #[tokio::test]
    async fn pr_links_store_round_trip_live_db() {
        // Gated like the other live tests: needs a Django-migrated
        // scratch database (DATABASE_URL).
        use crate::read::test_support::{pool, seed_world};
        let Some(pool) = pool().await else { return };
        let world = seed_world(&pool).await;
        let store = PoolPrStore::new(pool.clone(), PrLinksSurface::Relations);

        // Chain for `installation_for_account`: integration + api token
        // + workspace integration + github_app account (mixed-case login,
        // NEWPIDASH-210: generic git_provider_accounts).
        let integration_id = Uuid::new_v4();
        let token_id = Uuid::new_v4();
        let workspace_integration_id = Uuid::new_v4();
        let installation_id = Uuid::new_v4();
        // The Django migrate seeds a `github` integration (unique on
        // provider); reuse it when present, seed otherwise.
        let existing: Option<Uuid> =
            sqlx::query_scalar("SELECT id FROM integrations WHERE provider = 'github'")
                .fetch_optional(&pool)
                .await
                .expect("existing integration");
        let integration_id = match existing {
            Some(id) => id,
            None => {
                sqlx::query(
                    "INSERT INTO integrations (id, created_at, updated_at, title, provider, \
                     network, description, author, webhook_url, webhook_secret, redirect_url, \
                     metadata, verified) VALUES ($1, now(), now(), 'gh', 'github', 0, '{}', '', \
                     '', '', '', '{}', false)",
                )
                .bind(integration_id)
                .execute(&pool)
                .await
                .expect("seed integration");
                integration_id
            }
        };
        sqlx::query(
            "INSERT INTO api_tokens (id, created_at, updated_at, token, label, user_type, \
             user_id, description, is_active, is_service, allowed_rate_limit) \
             VALUES ($1, now(), now(), $3, 'l', 1, $2, '', true, false, '1000/day')",
        )
        .bind(token_id)
        .bind(world.user_id)
        .bind(format!("tok-{}", token_id.simple()))
        .execute(&pool)
        .await
        .expect("seed api token");
        sqlx::query(
            "INSERT INTO workspace_integrations (id, created_at, updated_at, metadata, config, \
             actor_id, api_token_id, integration_id, workspace_id) \
             VALUES ($1, now(), now(), '{}', '{}', $2, $3, $4, $5)",
        )
        .bind(workspace_integration_id)
        .bind(world.user_id)
        .bind(token_id)
        .bind(integration_id)
        .bind(world.workspace_id)
        .execute(&pool)
        .await
        .expect("seed workspace integration");
        // `installation_id` carries a global unique key; mint fresh.
        let installation_number: i64 = {
            use std::collections::hash_map::DefaultHasher;
            use std::hash::{Hash, Hasher};
            let mut hasher = DefaultHasher::new();
            installation_id.as_bytes().hash(&mut hasher);
            (hasher.finish() % 1_000_000 + 1).try_into().unwrap()
        };
        sqlx::query(
            "INSERT INTO git_provider_accounts (id, created_at, updated_at, \
             workspace_id, provider, host_url, auth_type, external_account_id, \
             external_account_login, display_name, capabilities, credential_config, \
             workspace_integration_id, status, verified_at, last_check_error, metadata) \
             VALUES ($1, now(), now(), $2, 'github', 'https://github.com', 'github_app', \
             $3, 'AcMe', 'AcMe', '{}', '{}', $4, 'connected', now(), '', '{}')",
        )
        .bind(installation_id)
        .bind(world.workspace_id)
        .bind(installation_number.to_string())
        .bind(workspace_integration_id)
        .execute(&pool)
        .await
        .expect("seed installation account");

        let hit = store
            .installation_for_account(&world.workspace_slug, "acme")
            .await
            .expect("lookup");
        assert_eq!(
            hit.map(|row| (row.id, row.installation_id)),
            Some((installation_id, installation_number)),
            "case-folded login matches"
        );
        assert!(store
            .installation_for_account(&world.workspace_slug, "other")
            .await
            .expect("miss lookup")
            .is_none());
        assert!(store
            .installation_for_account("no-such-slug", "acme")
            .await
            .expect("miss lookup")
            .is_none());

        assert!(store
            .issue_exists(world.issue_id, world.project_id, &world.workspace_slug)
            .await
            .expect("exists"));
        assert!(!store
            .issue_exists(Uuid::new_v4(), world.project_id, &world.workspace_slug)
            .await
            .expect("not exists"));

        let now = chrono::Utc::now();
        let new = NewPrLink {
            id: Uuid::new_v4(),
            project_id: world.project_id,
            issue_id: world.issue_id,
            repo_owner: "acme".to_owned(),
            repo_name: "repo".to_owned(),
            pr_number: 7,
            url: "https://github.com/acme/repo/pull/7".to_owned(),
            title: "Add the thing".to_owned(),
            state: "open".to_owned(),
            merged: false,
            draft: true,
            pr_updated_at: Some("2026-01-02T03:04:05+00:00".to_owned()),
        };
        match store.create_pr_link(&new, &now, Some(world.user_id)).await {
            Ok(CreatePrLinkOutcome::Created(row)) => assert_eq!(row.id, new.id),
            other => panic!("expected Created, got {other:?}"),
        }
        let row = store
            .pr_link_by_pr("acme", "repo", 7)
            .await
            .expect("pr lookup")
            .expect("pr row");
        assert_eq!(row.pr_number, 7);
        assert_eq!(row.title, "Add the thing");
        assert!(row.draft);
        assert_eq!(
            row.pr_updated_at.as_deref(),
            Some("2026-01-02T03:04:05.000000Z")
        );
        match store.create_pr_link(&new, &now, Some(world.user_id)).await {
            Ok(CreatePrLinkOutcome::Conflict) => {}
            other => panic!("expected Conflict, got {other:?}"),
        }

        // PDASHOSS01-355: one row in the generic table. The review
        // lookup finds the PR row itself (same id), not a second
        // mirror row.
        let row = store
            .review_link_by_pr("acme", "repo", "7")
            .await
            .expect("review lookup")
            .expect("review row");
        assert_eq!(row.id, new.id);
        assert_eq!(row.issue_id, world.issue_id);
        let update = ReviewMirrorFields {
            project_id: world.project_id,
            issue_id: world.issue_id,
            url: "https://github.com/acme/repo/pull/7".to_owned(),
            title: "Add the thing (2)".to_owned(),
            state: "closed".to_owned(),
            merged: true,
            draft: false,
            remote_updated_at: None,
            metadata: serde_json::json!({"iid": "7", "done": true}),
        };
        store
            .update_review_link(new.id, &update, &now, Some(world.user_id))
            .await
            .expect("review update");
        store
            .delete_review_link(new.id, &now, Some(world.user_id))
            .await
            .expect("review delete");
        assert!(store
            .review_link_by_pr("acme", "repo", "7")
            .await
            .expect("review lookup")
            .is_none());
        store
            .delete_pr_link(new.id, &now, Some(world.user_id))
            .await
            .expect("pr delete");
        assert!(store
            .pr_link_by_pr("acme", "repo", 7)
            .await
            .expect("pr lookup")
            .is_none());
    }

    // -- github pagination ----------------------------------------------------

    #[test]
    fn next_url_parses_link_headers() {
        assert_eq!(
            LiveGithubClient::next_url(Some(
                r#"<https://api.github.com/x?page=2>; rel="next", <https://api.github.com/x?page=5>; rel="last""#
            ))
            .as_deref(),
            Some("https://api.github.com/x?page=2")
        );
        assert_eq!(
            LiveGithubClient::next_url(Some(r#"<https://x>; rel="last""#)),
            None
        );
        assert_eq!(LiveGithubClient::next_url(None), None);
    }

    #[tokio::test]
    async fn paginate_with_follows_next_and_iterates_mappings() {
        // Stub fetcher: page 1 (array + next), page 2 (mapping +
        // next), page 3 (null, no link). No network.
        let pages: std::collections::HashMap<String, (Value, Option<String>)> = [
            (
                "p1".to_owned(),
                (
                    serde_json::json!([1, 2]),
                    Some("<p2>; rel=\"next\"".to_owned()),
                ),
            ),
            (
                "p2".to_owned(),
                (
                    serde_json::json!({"b": 1, "a": 2}),
                    Some("<p3>; rel=\"next\"".to_owned()),
                ),
            ),
            ("p3".to_owned(), (Value::Null, None)),
        ]
        .into_iter()
        .collect();
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen_fetch = seen.clone();
        let items = paginate_with("p1".to_owned(), |url: String| {
            let pages = pages.clone();
            let seen_fetch = seen_fetch.clone();
            async move {
                seen_fetch.lock().expect("seen").push(url.clone());
                pages
                    .get(&url)
                    .cloned()
                    .ok_or_else(|| GithubError::Transport("stub miss".to_owned()))
            }
        })
        .await
        .expect("paginate");
        // Arrays extend, mappings iterate keys in order, Null adds nothing.
        assert_eq!(
            items,
            vec![
                serde_json::json!(1),
                serde_json::json!(2),
                Value::String("b".to_owned()),
                Value::String("a".to_owned()),
            ]
        );
        assert_eq!(
            *seen.lock().expect("seen"),
            vec!["p1".to_owned(), "p2".to_owned(), "p3".to_owned()]
        );
    }

    #[test]
    fn surfaces_emit_their_own_sentinel_bytes() {
        assert_eq!(
            PrLinksSurface::Relations.workspace_miss(),
            "relations: project workspace not found"
        );
        assert_eq!(
            PrLinksSurface::PrLinks.workspace_miss(),
            "pr-links: project workspace not found"
        );
        assert_eq!(
            PrLinksSurface::Relations.payload_invalid().as_deref(),
            Some("relations: payload not valid")
        );
        assert_eq!(
            PrLinksSurface::PrLinks.payload_invalid().as_deref(),
            Some("pr-links: payload not valid")
        );
    }

    /// Fake [`sqlx::error::DatabaseError`] to pin store-error mapping
    /// without a live database.
    #[derive(Debug)]
    struct FakeDbError {
        code: &'static str,
    }

    impl std::fmt::Display for FakeDbError {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "fake db error {}", self.code)
        }
    }

    impl std::error::Error for FakeDbError {}

    impl sqlx::error::DatabaseError for FakeDbError {
        fn message(&self) -> &str {
            "fake db error"
        }

        fn code(&self) -> Option<std::borrow::Cow<'_, str>> {
            Some(self.code.into())
        }

        fn kind(&self) -> sqlx::error::ErrorKind {
            sqlx::error::ErrorKind::Other
        }

        fn as_error(&self) -> &(dyn std::error::Error + Send + Sync + 'static) {
            self
        }

        fn as_error_mut(&mut self) -> &mut (dyn std::error::Error + Send + Sync + 'static) {
            self
        }

        fn into_error(self: Box<Self>) -> Box<dyn std::error::Error + Send + Sync + 'static> {
            self
        }
    }

    fn db_error(code: &'static str) -> sea_orm::DbErr {
        sea_orm::DbErr::Exec(sea_orm::RuntimeErr::SqlxError(sqlx::Error::Database(
            Box::new(FakeDbError { code }),
        )))
    }

    #[test]
    fn mcp_surface_failures_are_untagged() {
        // The overlay's `McpPrStore` strings (`tools_workpad_prs.rs`):
        // untagged miss, generic `{context}: {error}` for every other
        // failure (surfaced as TOOL_ERROR text).
        assert_eq!(
            PrLinksSurface::Mcp.workspace_miss(),
            "project workspace not found"
        );
        assert_eq!(PrLinksSurface::Mcp.payload_invalid(), None);
        // Integrity failures (other than the 23505 Conflict race) keep
        // the generic shape on MCP — no payload marker.
        let error = pr_write_error(PrLinksSurface::Mcp, "review link insert", db_error("23503"));
        assert!(
            error.0.starts_with("review link insert: "),
            "MCP write error is untagged: {error:?}"
        );
        assert!(!error.0.contains("payload not valid"));
        // The REST surfaces keep their markers (unchanged behavior).
        let error = pr_write_error(
            PrLinksSurface::Relations,
            "review link insert",
            db_error("23503"),
        );
        assert!(
            error
                .0
                .starts_with("relations: payload not valid: review link insert: "),
            "Relations marker kept: {error:?}"
        );
        let error = pr_write_error(
            PrLinksSurface::PrLinks,
            "review link insert",
            db_error("23503"),
        );
        assert!(
            error
                .0
                .starts_with("pr-links: payload not valid: review link insert: "),
            "PrLinks marker kept: {error:?}"
        );
    }
}

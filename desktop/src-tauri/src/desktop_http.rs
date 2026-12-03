// Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
// SPDX-License-Identifier: AGPL-3.0-only

//! The bundled UI is cross-site to its API. WKWebView/WebView2 can store the
//! login cookies but omit them on XHR (including refresh) and EventSource.
//! Make API requests natively, sharing the webview's persistent cookie store
//! with the login navigation and sign-out. Cookie values never cross the IPC
//! boundary.
//!
//! Request and response bodies travel as raw IPC bytes, framed as a 4-byte
//! big-endian length, a JSON head and then the body, so API traffic is not
//! re-encoded as JSON number arrays.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use reqwest::{
    Client, Method,
    cookie::{CookieStore, Jar},
    header,
};
use serde::{Deserialize, Serialize};
use tauri::ipc::{Channel, InvokeBody};
use tauri::{Manager, Url, webview::Cookie};
use tokio::sync::{Mutex, Notify};

/// What `send` / `fetch_once` / `refresh_session` need from the page's
/// window: its identity (for the app-UI check) and its cookie jar. The
/// production impl reads the live webview; tests inject an in-memory fake,
/// so the refresh/replay core is testable without a running app. The cookie
/// values themselves never cross this boundary as anything but opaque
/// webview cookies.
pub(crate) trait RequestView: Clone + Send + Sync + 'static {
    fn source(&self) -> Result<Url, String>;
    /// Whether this page may make native API requests (the app-UI check).
    fn is_app_ui(&self, source: &Url) -> bool;
    fn cookies(&self) -> Result<Vec<Cookie<'static>>, String>;
    fn set_cookie(&self, cookie: Cookie<'static>) -> Result<(), String>;
    fn delete_cookie(&self, cookie: Cookie<'static>) -> Result<(), String>;
}

/// The production [`RequestView`]: the live main webview.
#[derive(Clone)]
pub(crate) struct NativeView {
    window: tauri::WebviewWindow,
}

impl NativeView {
    pub(crate) fn new(window: &tauri::WebviewWindow) -> Self {
        Self {
            window: window.clone(),
        }
    }
}

impl RequestView for NativeView {
    fn source(&self) -> Result<Url, String> {
        self.window
            .url()
            .map_err(|_| "cannot determine request source".into())
    }

    fn is_app_ui(&self, source: &Url) -> bool {
        let config = self.window.state::<crate::AppConfig>();
        from_app_ui(self.window.label(), source, &config)
    }

    fn cookies(&self) -> Result<Vec<Cookie<'static>>, String> {
        self.window
            .cookies()
            .map_err(|_| "cannot read session cookies".into())
    }

    fn set_cookie(&self, cookie: Cookie<'static>) -> Result<(), String> {
        self.window
            .set_cookie(cookie)
            .map_err(|_| "cannot update session cookies".into())
    }

    fn delete_cookie(&self, cookie: Cookie<'static>) -> Result<(), String> {
        self.window
            .delete_cookie(cookie)
            .map_err(|_| "cannot update session cookies".into())
    }
}

pub struct DesktopHttp {
    inner: Arc<Inner>,
    // The edition's session-refresh endpoint. `None` for a server whose
    // session cannot be refreshed (OSS): there a 401 is final. Lives outside
    // the shared inner because it is fixed at build time, before the state
    // is ever cloned into a refresh task.
    refresh_url: Option<Url>,
}

// The shareable core: everything a refresh task needs after the caller has
// moved on. `DesktopHttp` clones share it, so a refresh detached onto its
// own task still sees the live session generation, cookie writes and
// single-flight epoch — exactly as if it had re-read the managed state.
pub struct Inner {
    pub api_url: Url,
    refresh_timeout: Duration,
    client: Client,
    // Serialize cookie writes with logout, and discard responses from the old
    // session so an in-flight refresh cannot sign the user back in.
    pub generation: Mutex<u64>,
    // Held for the whole of a refresh, so there is one in flight at most and
    // everything that started before it finished shares its outcome.
    refresh: Arc<Mutex<RefreshState>>,
    // Abort signals for in-flight requests and streams, keyed by the page's
    // request id, so a canceled request stops instead of completing unseen.
    inflight: std::sync::Mutex<HashMap<String, Arc<Notify>>>,
    // Cancels that arrived before the request registered. The request and
    // stream commands are async (spawned, so track runs on a later poll)
    // while cancel is sync (runs inline), so a fast page-side abort can be
    // handled first. Each entry holds a pre-notified Notify that track
    // adopts instead of inserting a fresh one. Stale entries are pruned,
    // so cancels for ids that never track cannot accumulate.
    // Lock order: always pre_cancel before inflight.
    pre_cancel: std::sync::Mutex<HashMap<String, (Arc<Notify>, Instant)>>,
}

impl Clone for DesktopHttp {
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
            refresh_url: self.refresh_url.clone(),
        }
    }
}

impl std::ops::Deref for DesktopHttp {
    type Target = Inner;

    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Refresh {
    /// The server rotated the session cookies; replay the request.
    Rotated,
    /// The refresh endpoint answered 401/403: the session is over.
    Rejected,
    /// Network error, timeout, 5xx or anything else. Says nothing about the
    /// session, so it must never be reported to the page as a 401.
    Failed,
}

struct RefreshState {
    // Counts finished refresh attempts. A request records it before it is
    // sent; if it has moved by the time that request sees a 401, the attempt
    // that moved it already covers this request.
    epoch: u64,
    last: Refresh,
}

impl DesktopHttp {
    pub fn new(api_url: Url) -> Result<Self, reqwest::Error> {
        // The updater installs this provider only when it checks for updates;
        // our client is constructed earlier, including in non-updater builds.
        let _ = rustls::crypto::ring::default_provider().install_default();
        Ok(Self {
            inner: Arc::new(Inner {
                api_url,
                refresh_timeout: Duration::from_secs(30),
                client: crate::system_proxy::configure(
                    Client::builder().redirect(reqwest::redirect::Policy::none()),
                )
                .build()?,
                generation: Mutex::new(0),
                refresh: Arc::new(Mutex::new(RefreshState {
                    epoch: 0,
                    last: Refresh::Failed,
                })),
                inflight: Default::default(),
                pre_cancel: Default::default(),
            }),
            refresh_url: None,
        })
    }

    /// Swap the HTTP client (tests point it at a mock server; production
    /// keeps the one `new` builds).
    #[cfg(test)]
    fn with_client(mut self, client: Client) -> Self {
        Arc::get_mut(&mut self.inner)
            .expect("client is set before sharing")
            .client = client;
        self
    }

    /// How long a refresh may take before it counts as a transient failure.
    #[cfg(test)]
    fn with_refresh_timeout(mut self, timeout: Duration) -> Self {
        Arc::get_mut(&mut self.inner)
            .expect("timeout is set before sharing")
            .refresh_timeout = timeout;
        self
    }

    /// Refresh the session at `path` when a request gets a 401, then replay
    /// it. For editions with a short-lived access cookie and a refresh
    /// endpoint; `path` is on the API origin.
    pub fn with_session_refresh(mut self, path: &str) -> Result<Self, String> {
        let url = self
            .api_url
            .join(path)
            .ok()
            .filter(|url| path.starts_with('/') && allowed_api_url(url, &self.api_url))
            .ok_or_else(|| format!("session refresh path is not an API path: {path}"))?;
        self.refresh_url = Some(url);
        Ok(self)
    }

    pub fn refreshes_session(&self) -> bool {
        self.refresh_url.is_some()
    }

    fn track(&self, id: &str) -> Inflight<'_> {
        let now = Instant::now();
        let mut pre = self.pre_cancel.lock().unwrap();
        pre.retain(|_, (_, at)| now.duration_since(*at) < PRE_CANCEL_TTL);
        // Adopt a cancel that landed before this request registered; it is
        // already notified, so the caller's select fires at once.
        let cancel = pre
            .remove(id)
            .map(|(cancel, _)| cancel)
            .unwrap_or_else(|| Arc::new(Notify::new()));
        let mut inflight = self.inflight.lock().unwrap();
        inflight.insert(id.to_owned(), cancel.clone());
        Inflight {
            http: self,
            id: id.to_owned(),
            cancel,
        }
    }

    fn cancel(&self, id: &str) {
        let now = Instant::now();
        let mut pre = self.pre_cancel.lock().unwrap();
        pre.retain(|_, (_, at)| now.duration_since(*at) < PRE_CANCEL_TTL);
        let mut inflight = self.inflight.lock().unwrap();
        if let Some(cancel) = inflight.remove(id) {
            // notify_one stores a permit, so a cancel that arrives before the
            // request starts waiting is not lost.
            cancel.notify_one();
        } else {
            // No entry yet: the async request task may not have run track yet.
            // Leave a pre-notified tombstone for track to adopt.
            let cancel = Arc::new(Notify::new());
            cancel.notify_one();
            pre.insert(id.to_owned(), (cancel, now));
        }
    }

    /// Abort every in-flight request and stream. The page that asked for
    /// them is gone (reload, redirect, crash) and can no longer cancel
    /// them itself: without this, each reload orphans one Rust task per
    /// open stream until sign-out bumps the session generation.
    pub(crate) fn cancel_all(&self) {
        let pending: Vec<Arc<Notify>> = {
            let mut inflight = self.inflight.lock().unwrap();
            std::mem::take(&mut *inflight).into_values().collect()
        };
        for cancel in pending {
            cancel.notify_one();
        }
    }
}

struct Inflight<'a> {
    http: &'a DesktopHttp,
    id: String,
    cancel: Arc<Notify>,
}

impl Drop for Inflight<'_> {
    fn drop(&mut self) {
        let mut inflight = self.http.inflight.lock().unwrap();
        if inflight
            .get(&self.id)
            .is_some_and(|c| Arc::ptr_eq(c, &self.cancel))
        {
            inflight.remove(&self.id);
        }
    }
}

const CANCELED: &str = "API request canceled";
const TIMED_OUT: &str = "API request timed out";
const REFRESH_FAILED: &str = "session refresh failed";
const SESSION_CHANGED: &str = "session changed during request";
// How long a cancel that landed before its request stays outstanding. The
// gap between the request and cancel IPCs is milliseconds; this just has to
// outlive spawn scheduling under load.
const PRE_CANCEL_TTL: Duration = Duration::from_secs(10);

async fn within<T>(
    deadline: Option<Instant>,
    work: impl std::future::Future<Output = T>,
) -> Result<T, String> {
    match deadline {
        Some(deadline) => tokio::time::timeout_at(deadline.into(), work)
            .await
            .map_err(|_| TIMED_OUT.into()),
        None => Ok(work.await),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApiRequest {
    id: String,
    url: Url,
    method: String,
    #[serde(default)]
    headers: Vec<(String, String)>,
    #[serde(default)]
    has_body: bool,
    // None or 0 means no deadline, matching Axios' default.
    timeout_ms: Option<u64>,
}

impl ApiRequest {
    /// Build a request natively (the handoff redeem, which the webview must
    /// never see the code or verifier of).
    pub(crate) fn new(
        id: &str,
        url: Url,
        method: &str,
        headers: Vec<(String, String)>,
        has_body: bool,
    ) -> Self {
        Self {
            id: id.to_owned(),
            url,
            method: method.to_owned(),
            headers,
            has_body,
            timeout_ms: Some(15_000),
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResponseHead {
    status: u16,
    status_text: String,
    headers: Vec<(String, String)>,
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum StreamEvent {
    Head(ResponseHead),
    Data { text: String },
    // Sent on the channel rather than implied by the command resolving:
    // channel messages can arrive after the invoke promise settles.
    End,
}

fn frame(head: &[u8], body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(4 + head.len() + body.len());
    out.extend_from_slice(&(head.len() as u32).to_be_bytes());
    out.extend_from_slice(head);
    out.extend_from_slice(body);
    out
}

fn unframe(bytes: &[u8]) -> Result<(&[u8], &[u8]), String> {
    let len: [u8; 4] = bytes
        .get(..4)
        .and_then(|b| b.try_into().ok())
        .ok_or("invalid API request frame")?;
    let len = u32::from_be_bytes(len) as usize;
    let head = bytes.get(4..4 + len).ok_or("invalid API request frame")?;
    Ok((head, &bytes[4 + len..]))
}

fn same_origin(a: &Url, b: &Url) -> bool {
    a.scheme() == b.scheme()
        && a.host_str() == b.host_str()
        && a.port_or_known_default() == b.port_or_known_default()
}

/// Only the main window showing the app UI may make native API requests.
fn from_app_ui(label: &str, source: &Url, config: &crate::AppConfig) -> bool {
    let trusted = config.bundle_root.as_ref().unwrap_or(&config.target_url);
    label == "main" && same_origin(source, trusted)
}

fn allowed_api_url(url: &Url, api: &Url) -> bool {
    matches!(url.scheme(), "http" | "https")
        && same_origin(url, api)
        && url.username().is_empty()
        && url.password().is_none()
        && (url.path().starts_with("/api/") || url.path().starts_with("/auth/"))
}

fn cookie_header(mut cookies: Vec<Cookie<'static>>, url: &Url) -> Option<header::HeaderValue> {
    let jar = Jar::default();
    // cookies_for_url in Wry on macOS only compares exact domains and loses
    // .example.com cookies for api.example.com. Use the full native jar and
    // let the HTTP cookie store enforce domain, path, Secure and expiry.
    //
    // The native store can hold two cookies of one name that differ only in
    // host-only-ness, and for a deployment that sets a cookie domain it always
    // does: the sign-in navigation lets the webview store the server's
    // ``Domain=.example.com`` pair itself, while every rotation afterwards is
    // written back through a domain accessor that strips the leading dot, so it
    // lands on a *separate* host-only cookie and the navigation's copy keeps its
    // original value forever. Both serialize to the same jar key here, so the
    // one added last decides what we send -- and an expired duplicate does not
    // merely lose, it *evicts* the live cookie and we send no cookie at all.
    // Either way the API 401s, the page's refresh succeeds, its replay reads
    // this same jar and 401s again, and the user is bounced to sign-in one
    // access-token lifetime after every sign-in.
    //
    // So drop the dead ones first, then add the rest oldest-expiry-first: when
    // duplicates collapse, the longest-lived -- the most recently rotated --
    // value wins. Session cookies sort first and never displace a dated one.
    let now = unix_now();
    cookies.retain(|cookie| !cookie_expired(cookie));
    cookies.sort_by_key(|cookie| cookie_expiry(cookie, now));
    for cookie in cookies {
        jar.add_cookie_str(&cookie.to_string(), url);
    }
    jar.cookies(url)
}

fn response_cookie(raw: &str, url: &Url) -> Option<Cookie<'static>> {
    let mut cookie = Cookie::parse(raw.to_owned()).ok()?.into_owned();
    let host = url.host_str()?;
    if let Some(domain) = cookie.domain() {
        let domain = domain.to_ascii_lowercase();
        if host != domain && !host.ends_with(&format!(".{domain}")) {
            return None;
        }
    } else {
        // The webview's cookie API needs a domain. Some webviews store this
        // as a domain cookie rather than host-only, widening it to the API
        // host's subdomains; acceptable because only the API sets cookies.
        cookie.set_domain(host.to_owned());
    }
    if !cookie.path().is_some_and(|p| p.starts_with('/')) {
        let path = url
            .path()
            .rsplit_once('/')
            .map(|(parent, _)| parent)
            .unwrap_or("");
        cookie.set_path(if path.is_empty() { "/" } else { path }.to_owned());
    }
    Some(cookie)
}

fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

/// When the cookie stops being valid, or `None` for a session cookie. `Max-Age`
/// takes precedence over `Expires`, per RFC 6265 section 5.2.2.
fn cookie_expiry(cookie: &Cookie<'_>, now: i64) -> Option<i64> {
    if let Some(age) = cookie.max_age() {
        return Some(now.saturating_add(age.whole_seconds()));
    }
    cookie.expires_datetime().map(|at| at.unix_timestamp())
}

fn cookie_expired(cookie: &Cookie<'_>) -> bool {
    let now = unix_now();
    cookie_expiry(cookie, now).is_some_and(|expiry| expiry <= now)
}

fn safe_request_header(name: &header::HeaderName) -> bool {
    !matches!(
        name.as_str(),
        "cookie"
            | "host"
            | "origin"
            | "referer"
            | "content-length"
            | "connection"
            | "transfer-encoding"
    ) && !name.as_str().starts_with("sec-")
        && !name.as_str().starts_with("proxy-")
}

fn response_head(response: &reqwest::Response) -> ResponseHead {
    let status = response.status();
    ResponseHead {
        status: status.as_u16(),
        status_text: status.canonical_reason().unwrap_or("").into(),
        headers: response
            .headers()
            .iter()
            .filter(|(name, _)| *name != header::SET_COOKIE)
            .filter_map(|(name, value)| {
                value
                    .to_str()
                    .ok()
                    .map(|v| (name.to_string(), v.to_owned()))
            })
            .collect(),
    }
}

async fn check_session(state: &DesktopHttp, generation: u64) -> Result<(), String> {
    if *state.generation.lock().await != generation {
        return Err("session changed during request".into());
    }
    Ok(())
}

/// A request ready to send. `fetch_once` rewrites it while following
/// redirects; it already carries its Origin header.
#[derive(Clone)]
struct Outgoing {
    method: Method,
    url: Url,
    headers: header::HeaderMap,
    body: Option<Vec<u8>>,
}

/// One fetch with redirect following and cookie persistence. Cookies are read
/// and written only while `generation` is still current, so a response from a
/// session that has since been signed out is discarded.
async fn fetch_once<V: RequestView>(
    view: &V,
    state: &DesktopHttp,
    generation: u64,
    request: Outgoing,
    deadline: Option<Instant>,
) -> Result<reqwest::Response, String> {
    let Outgoing {
        mut method,
        mut url,
        mut headers,
        mut body,
    } = request;
    for _ in 0..10 {
        let mut request = state
            .client
            .request(method.clone(), url.clone())
            .headers(headers.clone());
        if let Some(deadline) = deadline {
            let remaining = deadline
                .checked_duration_since(Instant::now())
                .ok_or(TIMED_OUT)?;
            request = request.timeout(remaining);
        }
        {
            let guard = state.generation.lock().await;
            if *guard != generation {
                return Err(SESSION_CHANGED.into());
            }
            if let Some(cookies) = cookie_header(view.cookies()?, &url) {
                request = request.header(header::COOKIE, cookies);
            }
        }
        if let Some(data) = &body {
            request = request.body(data.clone());
        }
        let response = request.send().await.map_err(|e| {
            if e.is_timeout() {
                TIMED_OUT
            } else {
                "API request failed"
            }
        })?;
        let status = response.status();
        {
            let guard = state.generation.lock().await;
            if *guard != generation {
                return Err(SESSION_CHANGED.into());
            }
            for header in response.headers().get_all(header::SET_COOKIE) {
                if let Some(cookie) = header
                    .to_str()
                    .ok()
                    .and_then(|raw| response_cookie(raw, &url))
                {
                    if cookie_expired(&cookie) {
                        view.delete_cookie(cookie)
                    } else {
                        view.set_cookie(cookie)
                    }?;
                }
            }
        }
        if matches!(status.as_u16(), 301 | 302 | 303 | 307 | 308)
            && let Some(location) = response.headers().get(header::LOCATION)
        {
            let target = location
                .to_str()
                .ok()
                .and_then(|v| url.join(v).ok())
                .ok_or("invalid API redirect")?;
            if !allowed_api_url(&target, &state.api_url) {
                return Err("API redirect is not allowed".into());
            }
            if (status.as_u16() == 303 && method != Method::HEAD)
                || (matches!(status.as_u16(), 301 | 302) && method == Method::POST)
            {
                method = Method::GET;
                body = None;
                headers.remove(header::CONTENT_TYPE);
            }
            url = target;
            continue;
        }
        return Ok(response);
    }
    Err("too many API redirects".into())
}

/// Refresh the session once for every request that saw a 401 since refresh
/// epoch `seen`; a request whose epoch has already moved shares the outcome
/// of the refresh that moved it.
async fn refresh_session<V: RequestView>(
    view: V,
    state: DesktopHttp,
    generation: u64,
    request: Outgoing,
    seen: u64,
) -> Refresh {
    let mut guard = state.refresh.clone().lock_owned().await;
    if guard.epoch != seen {
        return guard.last;
    }
    let deadline = Instant::now() + state.refresh_timeout;
    // Run on its own task, holding the guard, so a caller that gives up
    // (deadline or cancel) cannot abandon the refresh half done: whoever is
    // waiting on the guard still gets its outcome. The state travels as an
    // owned clone sharing the same core, so the task sees the live session
    // generation and cookie jar exactly as a managed-state re-read would.
    tauri::async_runtime::spawn(async move {
        // fetch_once checks the session generation before sending and before
        // writing cookies, so a refresh that races sign-out cannot sign the
        // user back in; it reports Failed and the caller sees the session
        // change.
        let outcome = match fetch_once(&view, &state, generation, request, Some(deadline)).await {
            Ok(response) if response.status().is_success() => Refresh::Rotated,
            Ok(response) if matches!(response.status().as_u16(), 401 | 403) => Refresh::Rejected,
            _ => Refresh::Failed,
        };
        guard.epoch += 1;
        guard.last = outcome;
        outcome
    })
    .await
    .unwrap_or(Refresh::Failed)
}

/// Send `request`, with one session refresh and replay on a 401. The page
/// sees a 401 only when the session is really over (`Rejected`); a transient
/// refresh failure is `REFRESH_FAILED` with no status, so the page does not
/// treat it as signed out (PIDESKAPP-1 rule).
pub(crate) async fn send<V: RequestView>(
    view: &V,
    state: &DesktopHttp,
    request: ApiRequest,
    body: Option<Vec<u8>>,
    deadline: Option<Instant>,
) -> Result<(reqwest::Response, u64), String> {
    let source = view.source()?;
    if !view.is_app_ui(&source) {
        return Err("native API requests require the app UI".into());
    }
    let url = request.url;
    if !allowed_api_url(&url, &state.api_url) {
        return Err("API URL is not allowed".into());
    }
    let method =
        Method::from_bytes(request.method.as_bytes()).map_err(|_| "invalid HTTP method")?;
    if !matches!(
        method,
        Method::GET
            | Method::HEAD
            | Method::POST
            | Method::PUT
            | Method::PATCH
            | Method::DELETE
            | Method::OPTIONS
    ) {
        return Err("HTTP method is not allowed".into());
    }
    let mut headers = header::HeaderMap::new();
    for (name, value) in request.headers {
        let name =
            header::HeaderName::from_bytes(name.as_bytes()).map_err(|_| "invalid header name")?;
        if safe_request_header(&name) {
            headers.append(name, value.parse().map_err(|_| "invalid header value")?);
        }
    }
    let origin = if source.scheme() == "tauri" {
        crate::BUNDLE_ORIGIN.to_owned()
    } else {
        source.origin().ascii_serialization()
    };
    headers.insert(
        header::ORIGIN,
        origin.parse().map_err(|_| "invalid origin")?,
    );
    let generation = *state.generation.lock().await;
    // Capture the refresh epoch before sending so concurrent 401s share one
    // refresh. Waits out any refresh already in flight rather than racing it.
    let seen = within(deadline, state.refresh.lock()).await?.epoch;
    let outgoing = Outgoing {
        method,
        url,
        headers,
        body,
    };
    let response = fetch_once(view, state, generation, outgoing.clone(), deadline).await?;
    let Some(refresh_url) = state.refresh_url.as_ref().filter(|refresh| {
        response.status() == reqwest::StatusCode::UNAUTHORIZED
            && refresh.path() != outgoing.url.path()
    }) else {
        return Ok((response, generation));
    };
    let mut refresh_headers = header::HeaderMap::new();
    refresh_headers.insert(
        header::ORIGIN,
        origin.parse().map_err(|_| "invalid origin")?,
    );
    let refresh_request = Outgoing {
        method: Method::POST,
        url: refresh_url.clone(),
        headers: refresh_headers,
        body: None,
    };
    let refresh = refresh_session(
        view.clone(),
        state.clone(),
        generation,
        refresh_request,
        seen,
    );
    match within(deadline, refresh).await? {
        Refresh::Rotated => {
            let response = fetch_once(view, state, generation, outgoing, deadline).await?;
            Ok((response, generation))
        }
        Refresh::Rejected => Ok((response, generation)),
        Refresh::Failed => {
            check_session(state, generation).await?;
            Err(REFRESH_FAILED.into())
        }
    }
}

fn read_request(
    request: &tauri::ipc::Request<'_>,
) -> Result<(ApiRequest, Option<Vec<u8>>), String> {
    // The postMessage IPC fallback delivers bytes as a JSON array.
    let fallback;
    let bytes = match request.body() {
        InvokeBody::Raw(bytes) => bytes,
        InvokeBody::Json(value) => {
            fallback = serde_json::from_value::<Vec<u8>>(value.clone())
                .map_err(|_| "invalid API request frame")?;
            &fallback
        }
    };
    let (head, body) = unframe(bytes)?;
    let request: ApiRequest =
        serde_json::from_slice(head).map_err(|_| "invalid API request frame")?;
    let body = request.has_body.then(|| body.to_vec());
    Ok((request, body))
}

#[tauri::command]
pub async fn desktop_api_request(
    window: tauri::WebviewWindow,
    state: tauri::State<'_, DesktopHttp>,
    request: tauri::ipc::Request<'_>,
) -> Result<tauri::ipc::Response, String> {
    let (request, body) = read_request(&request)?;
    let inflight = state.track(&request.id);
    let deadline = request
        .timeout_ms
        .filter(|n| *n > 0)
        .map(|n| Instant::now() + Duration::from_millis(n));
    let work = async {
        let (response, _) =
            send(&NativeView::new(&window), &state, request, body, deadline).await?;
        let head = serde_json::to_vec(&response_head(&response)).map_err(|e| e.to_string())?;
        let body = response.bytes().await.map_err(|e| {
            if e.is_timeout() {
                TIMED_OUT
            } else {
                "cannot read API response"
            }
        })?;
        Ok(tauri::ipc::Response::new(frame(&head, &body)))
    };
    tokio::select! {
        result = work => result,
        _ = inflight.cancel.notified() => Err(CANCELED.into()),
    }
}

/// Stream a response body (Server-Sent Events) to the page as UTF-8 text.
/// Resolves when the body ends; the page cancels it with
/// `desktop_api_cancel`.
#[tauri::command]
pub async fn desktop_api_stream(
    window: tauri::WebviewWindow,
    state: tauri::State<'_, DesktopHttp>,
    request: ApiRequest,
    channel: Channel<StreamEvent>,
) -> Result<(), String> {
    let inflight = state.track(&request.id);
    let work = async {
        let (mut response, generation) =
            send(&NativeView::new(&window), &state, request, None, None).await?;
        channel
            .send(StreamEvent::Head(response_head(&response)))
            .map_err(|_| "stream closed")?;
        let mut pending = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| "API stream failed")? {
            check_session(&state, generation).await?;
            pending.extend_from_slice(&chunk);
            // Emit only whole UTF-8 characters; keep a split one for the next chunk.
            let valid = match std::str::from_utf8(&pending) {
                Ok(_) => pending.len(),
                Err(e) if e.error_len().is_none() => e.valid_up_to(),
                Err(_) => return Err("API stream is not UTF-8".into()),
            };
            if valid > 0 {
                let rest = pending.split_off(valid);
                let text = String::from_utf8(std::mem::replace(&mut pending, rest))
                    .map_err(|_| "API stream is not UTF-8")?;
                channel
                    .send(StreamEvent::Data { text })
                    .map_err(|_| "stream closed")?;
            }
        }
        channel
            .send(StreamEvent::End)
            .map_err(|_| "stream closed")?;
        Ok(())
    };
    tokio::select! {
        result = work => result,
        _ = inflight.cancel.notified() => Err(CANCELED.into()),
    }
}

#[tauri::command]
pub fn desktop_api_cancel(state: tauri::State<'_, DesktopHttp>, id: String) {
    state.cancel(&id);
}

#[cfg(test)]
mod tests {
    use super::*;
    fn api() -> Url {
        Url::parse("https://api.example.com").unwrap()
    }

    #[tokio::test]
    async fn client_initializes_before_the_updater() {
        assert!(DesktopHttp::new(api()).is_ok());
    }
    fn cookie(raw: &str) -> Cookie<'static> {
        Cookie::parse(raw.to_owned()).unwrap().into_owned()
    }
    fn header(cookies: Vec<Cookie<'static>>, path: &str) -> String {
        cookie_header(cookies, &api().join(path).unwrap())
            .map(|v| v.to_str().unwrap().to_owned())
            .unwrap_or_default()
    }

    #[test]
    fn frames_round_trip_and_reject_truncation() {
        let framed = frame(br#"{"a":1}"#, &[0, 255]);
        assert_eq!(
            unframe(&framed).unwrap(),
            (&br#"{"a":1}"#[..], &[0u8, 255][..])
        );
        assert!(unframe(&framed[..3]).is_err());
        assert!(unframe(&framed[..8]).is_err());
    }

    #[tokio::test]
    async fn cancel_is_delivered_even_before_the_request_waits() {
        let http = DesktopHttp::new(api()).unwrap();
        let inflight = http.track("r1");
        http.cancel("r1");
        tokio::time::timeout(Duration::from_secs(1), inflight.cancel.notified())
            .await
            .expect("cancel permit was lost");
        drop(inflight);
        assert!(http.inflight.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn cancel_arriving_before_track_still_cancels_the_request() {
        let http = DesktopHttp::new(api()).unwrap();
        http.cancel("r1");
        let inflight = http.track("r1");
        tokio::time::timeout(Duration::from_secs(1), inflight.cancel.notified())
            .await
            .expect("cancel that arrived before track was lost");
        drop(inflight);
        assert!(http.inflight.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn stale_pre_cancel_does_not_poison_a_later_request() {
        let http = DesktopHttp::new(api()).unwrap();
        http.cancel("r1");
        {
            let mut pre = http.pre_cancel.lock().unwrap();
            let (_, at) = pre.get_mut("r1").expect("tombstone missing");
            *at = Instant::now() - PRE_CANCEL_TTL - Duration::from_secs(1);
        }
        let inflight = http.track("r1");
        assert!(
            tokio::time::timeout(Duration::from_millis(10), inflight.cancel.notified())
                .await
                .is_err(),
            "stale tombstone must not cancel a later request"
        );
        drop(inflight);
    }

    // A page reload destroys the JS world without running its cleanup, so
    // the page never sends desktop_api_cancel. cancel_all is the Rust-side
    // safety net the page-load hook calls: every tracked entry must be
    // aborted, while entries tracked afterwards (the new page's requests)
    // must be untouched.
    #[tokio::test]
    async fn cancel_all_aborts_every_inflight_entry_but_not_later_ones() {
        let http = DesktopHttp::new(api()).unwrap();
        let first = http.track("r1");
        let second = http.track("r2");
        http.cancel_all();
        tokio::time::timeout(Duration::from_secs(1), first.cancel.notified())
            .await
            .expect("cancel_all missed r1");
        tokio::time::timeout(Duration::from_secs(1), second.cancel.notified())
            .await
            .expect("cancel_all missed r2");
        drop(first);
        drop(second);
        assert!(http.inflight.lock().unwrap().is_empty());
        let later = http.track("r3");
        assert!(
            tokio::time::timeout(Duration::from_millis(10), later.cancel.notified())
                .await
                .is_err(),
            "cancel_all must not poison entries tracked after it"
        );
        drop(later);
    }

    #[test]
    fn finished_requests_do_not_leak_or_evict_a_reused_id() {
        let http = DesktopHttp::new(api()).unwrap();
        let first = http.track("r1");
        let second = http.track("r1");
        drop(first);
        assert!(http.inflight.lock().unwrap().contains_key("r1"));
        drop(second);
        assert!(http.inflight.lock().unwrap().is_empty());
    }

    #[test]
    fn native_requests_send_lax_domain_cookies_but_respect_path_and_expiry() {
        let cookies = vec![
            cookie("access=valid; Domain=.example.com; Path=/; Secure; HttpOnly; SameSite=Lax"),
            cookie(
                "refresh=secret; Domain=.example.com; Path=/api/auth/refresh/; Secure; HttpOnly; SameSite=Lax",
            ),
            cookie("unrelated=secret; Domain=other.test; Path=/"),
            cookie(
                "expired=secret; Domain=.example.com; Path=/; Expires=Thu, 01 Jan 1970 00:00:00 GMT",
            ),
        ];
        assert_eq!(header(cookies.clone(), "/api/users/me/"), "access=valid");
        let refresh = header(cookies, "/api/auth/refresh/");
        assert!(refresh.contains("access=valid"));
        assert!(refresh.contains("refresh=secret"));
        assert!(!refresh.contains("unrelated"));
        assert!(!refresh.contains("expired"));
    }

    #[test]
    fn secure_and_path_scopes_are_preserved() {
        let c = cookie("session=s; Domain=api.example.com; Path=/api/auth; Secure");
        assert!(
            cookie_header(
                vec![c.clone()],
                &Url::parse("http://api.example.com/api/auth").unwrap()
            )
            .is_none()
        );
        assert_eq!(header(vec![c.clone()], "/api/auth/refresh/"), "session=s");
        assert_eq!(header(vec![c], "/api/authentication/"), "");
    }

    #[test]
    fn response_cookies_keep_refresh_scope_and_expiration() {
        let url = api().join("/api/auth/refresh/").unwrap();
        let refresh = response_cookie(
            "refresh=new; Path=/api/auth/refresh/; HttpOnly; Secure; SameSite=Lax; Max-Age=3600",
            &url,
        )
        .unwrap();
        assert_eq!(refresh.domain(), Some("api.example.com"));
        assert_eq!(refresh.path(), Some("/api/auth/refresh/"));
        assert_eq!(refresh.http_only(), Some(true));
        assert!(!cookie_expired(&refresh));
        let deleted =
            response_cookie("refresh=; Path=/api/auth/refresh/; Max-Age=0", &url).unwrap();
        assert!(cookie_expired(&deleted));
        assert!(response_cookie("bad=s; Domain=evil.example", &url).is_none());
        assert_eq!(
            response_cookie("session=s", &url).unwrap().path(),
            Some("/api/auth/refresh")
        );
    }

    #[test]
    fn only_configured_api_and_auth_paths_are_allowed_including_redirects() {
        for allowed in [
            "https://api.example.com/api/users/me/",
            "https://api.example.com/auth/get-csrf-token/",
        ] {
            assert!(allowed_api_url(&Url::parse(allowed).unwrap(), &api()));
        }
        for forbidden in [
            "https://evil.test/api/users/me/",
            "https://api.example.com.evil.test/api/users/me/",
            "http://api.example.com/api/users/me/",
            "https://api.example.com:444/api/users/me/",
            "https://user@api.example.com/api/users/me/",
            "https://api.example.com/sign-in",
            "file:///api/secrets",
            "https://api.example.com/api/../../secrets",
        ] {
            assert!(
                !allowed_api_url(&Url::parse(forbidden).unwrap(), &api()),
                "{forbidden}"
            );
        }
    }

    #[test]
    fn caller_cannot_override_cookie_or_origin_headers() {
        for name in [
            "Cookie",
            "Origin",
            "Host",
            "Sec-Fetch-Site",
            "Content-Length",
        ] {
            assert!(!safe_request_header(&name.parse().unwrap()));
        }
        for name in ["Content-Type", "X-CSRFToken", "Accept"] {
            assert!(safe_request_header(&name.parse().unwrap()));
        }
    }

    #[test]
    fn bundle_origin_validation_does_not_treat_all_custom_urls_as_same_origin() {
        let bundle = Url::parse("tauri://localhost/").unwrap();
        assert!(same_origin(
            &bundle,
            &Url::parse("tauri://localhost/acme/").unwrap()
        ));
        assert!(!same_origin(
            &bundle,
            &Url::parse("tauri://evil.test/").unwrap()
        ));
        assert!(!same_origin(&bundle, &api()));
    }

    // `cargo tauri dev` serves the bundled SPA from the CLI's dev server, not
    // the `tauri://` protocol, so that is the app UI's origin in bundled-dev.
    #[test]
    fn bundled_dev_app_ui_served_by_the_cli_dev_server_is_trusted() {
        let dev_url = Url::parse("http://127.0.0.1:1430/").unwrap();
        let config = crate::AppConfig {
            target_url: Url::parse("http://localhost:8000").unwrap(),
            bundle_root: Some(crate::bundle_root_for(Some(&dev_url))),
            web_base: Url::parse("http://localhost:8000").unwrap(),
        };
        let page = Url::parse("http://127.0.0.1:1430/acme/projects/").unwrap();
        assert!(from_app_ui("main", &page, &config));
        assert!(!from_app_ui("other", &page, &config));
        for foreign in [
            "http://127.0.0.1:1431/",
            "http://localhost:8000/",
            "https://evil.test/",
        ] {
            let source = Url::parse(foreign).unwrap();
            assert!(!from_app_ui("main", &source, &config), "{foreign}");
        }
    }

    #[test]
    fn release_app_ui_is_trusted_only_on_the_bundle_origin() {
        let config = crate::AppConfig {
            target_url: Url::parse("https://pidash.example.com").unwrap(),
            bundle_root: Some(crate::bundle_root_for(None)),
            web_base: Url::parse("https://pidash.example.com").unwrap(),
        };
        let page = Url::parse(crate::BUNDLE_ORIGIN)
            .unwrap()
            .join("/acme/")
            .unwrap();
        assert!(from_app_ui("main", &page, &config));
        let dev = Url::parse("http://127.0.0.1:1430/").unwrap();
        assert!(!from_app_ui("main", &dev, &config));
    }

    // A deployment with AIREPUBLIC_COOKIE_DOMAIN set (production does: see
    // deployments/ec2/SETUP-PROD.md) leaves the native store holding *two*
    // cookies per name. The sign-in navigation stores the server's
    // ``Domain=.airepublic.com`` copy through the webview; every rotation after
    // that is written from Rust, where the cookie crate's ``domain()`` strips
    // the leading dot, so it lands on a separate host-only cookie and the
    // navigation's copy is never updated again. Both collapse to one jar key,
    // so the request must carry the freshest value regardless of the order the
    // native store reports them in -- and must never carry none at all.
    #[test]
    fn rotated_cookie_wins_over_a_stale_duplicate_in_any_order() {
        let url = Url::parse("https://pidash.airepublic.com/api/users/me/").unwrap();
        let fresh = cookie(
            "pidash_access=rotated; Domain=airepublic.com; Path=/; Secure; HttpOnly; Max-Age=600",
        );
        let stale = cookie(
            "pidash_access=from_sign_in; Domain=.airepublic.com; Path=/; Secure; HttpOnly; Max-Age=60",
        );
        for order in [
            vec![fresh.clone(), stale.clone()],
            vec![stale, fresh.clone()],
        ] {
            let sent = cookie_header(order, &url)
                .map(|v| v.to_str().unwrap().to_owned())
                .unwrap_or_default();
            assert_eq!(sent, "pidash_access=rotated");
        }

        // Once the sign-in copy passes the access TTL it must be ignored, not
        // allowed to evict the rotated cookie and sign the user out.
        let expired = cookie(
            "pidash_access=from_sign_in; Domain=.airepublic.com; Path=/; Secure; HttpOnly; Expires=Thu, 01 Jan 1970 00:00:00 GMT",
        );
        for order in [vec![fresh.clone(), expired.clone()], vec![expired, fresh]] {
            let sent = cookie_header(order, &url)
                .map(|v| v.to_str().unwrap().to_owned())
                .unwrap_or_default();
            assert_eq!(sent, "pidash_access=rotated");
        }
    }

    #[test]
    fn a_session_cookie_never_displaces_a_dated_duplicate() {
        let url = Url::parse("https://pidash.airepublic.com/api/users/me/").unwrap();
        let dated = cookie(
            "pidash_access=rotated; Domain=airepublic.com; Path=/; Secure; HttpOnly; Max-Age=600",
        );
        let session =
            cookie("pidash_access=from_sign_in; Domain=.airepublic.com; Path=/; Secure; HttpOnly");
        for order in [vec![dated.clone(), session.clone()], vec![session, dated]] {
            let sent = cookie_header(order, &url)
                .map(|v| v.to_str().unwrap().to_owned())
                .unwrap_or_default();
            assert_eq!(sent, "pidash_access=rotated");
        }
    }

    // The duplicate ranking has to work on the shape the native store actually
    // hands back, which is never the one the server sent: Wry rebuilds every
    // cookie from ``expiresDate``, so ``window.cookies()`` yields an absolute
    // ``Expires`` and never a ``Max-Age``. Measured on macOS 26: a cookie that
    // expires while sitting in the store is still reported, and reported *after*
    // the live one -- so the dead sign-in copy is exactly the last insert that
    // would evict the rotated cookie.
    #[test]
    fn duplicates_are_ranked_by_the_absolute_expiry_the_native_store_returns() {
        let url = Url::parse("https://pidash.airepublic.com/api/users/me/").unwrap();
        let rotated = cookie(
            "pidash_access=rotated; Domain=airepublic.com; Path=/; Secure; HttpOnly; Expires=Wed, 01 Jan 2031 00:00:00 GMT",
        );
        assert_eq!(
            rotated.max_age(),
            None,
            "the native store reports no Max-Age"
        );
        let sign_in_live = cookie(
            "pidash_access=from_sign_in; Domain=.airepublic.com; Path=/; Secure; HttpOnly; Expires=Tue, 01 Jan 2030 00:00:00 GMT",
        );
        let sign_in_dead = cookie(
            "pidash_access=from_sign_in; Domain=.airepublic.com; Path=/; Secure; HttpOnly; Expires=Thu, 01 Jan 1970 00:00:00 GMT",
        );
        for order in [
            vec![rotated.clone(), sign_in_live.clone()],
            vec![sign_in_live, rotated.clone()],
            // The order the native store was measured to report: dead copy last.
            vec![rotated.clone(), sign_in_dead.clone()],
            vec![sign_in_dead, rotated],
        ] {
            assert_eq!(
                cookie_header(order, &url)
                    .map(|v| v.to_str().unwrap().to_owned())
                    .unwrap_or_default(),
                "pidash_access=rotated"
            );
        }
    }

    #[test]
    fn max_age_takes_precedence_over_expires_when_ranking_duplicates() {
        let now = 1_700_000_000;
        // Max-Age wins even when Expires disagrees (RFC 6265 section 5.2.2).
        let c = cookie("a=b; Max-Age=600; Expires=Thu, 01 Jan 1970 00:00:00 GMT");
        assert_eq!(cookie_expiry(&c, now), Some(now + 600));
        assert!(!cookie_expired(&c));
        // A session cookie has no expiry and so sorts before any dated cookie.
        assert_eq!(cookie_expiry(&cookie("a=b"), now), None);
    }

    #[test]
    fn session_refresh_is_opt_in_and_validates_its_path() {
        let http = DesktopHttp::new(api()).unwrap();
        assert!(!http.refreshes_session());
        let http = http.with_session_refresh("/api/auth/refresh/").unwrap();
        assert!(http.refreshes_session());
        assert!(http.refresh_url.as_ref().unwrap().path() == "/api/auth/refresh/");
        assert!(
            DesktopHttp::new(api())
                .unwrap()
                .with_session_refresh("/bad")
                .is_err()
        );
        assert!(
            DesktopHttp::new(api())
                .unwrap()
                .with_session_refresh("api/auth/refresh/")
                .is_err()
        );
        assert!(
            DesktopHttp::new(api())
                .unwrap()
                .with_session_refresh("/auth/refresh/")
                .is_ok()
        );
    }

    #[test]
    fn shipped_policy_gives_the_page_no_direct_route_to_the_api() {
        // Read the shipped file directly: it must be a directive map with the
        // API origin absent from connect-src and the Tauri IPC schemes present.
        let raw = include_str!("../tauri.conf.json");
        let value: serde_json::Value = serde_json::from_str(raw).expect("tauri.conf.json parses");
        let csp = &value["app"]["security"]["csp"];
        assert!(csp.is_object(), "csp must be a directive map, got {csp}");
        let connect_val = csp.get("connect-src").expect("connect-src exists");
        let connect_str = if let Some(s) = connect_val.as_str() {
            s.to_owned()
        } else if let Some(arr) = connect_val.as_array() {
            arr.iter()
                .filter_map(|v| v.as_str())
                .collect::<Vec<_>>()
                .join(" ")
        } else {
            panic!("connect-src must be string or array, got {connect_val}");
        };
        // No production API host in the shipped policy.
        assert!(
            !connect_str.contains("apipidash"),
            "csp lets page reach API: {connect_str}"
        );
        assert!(
            connect_str.contains("ipc:"),
            "IPC scheme missing: {connect_str}"
        );
        assert!(
            connect_str.contains("'self'"),
            "'self' missing: {connect_str}"
        );
        // Storage upload path is allowlisted via the runtime; the file itself
        // only names the static defaults. The important invariant is the API
        // origin is absent.
        let csp_str = serde_json::to_string(csp).unwrap();
        assert!(
            !csp_str.contains("apipidash.airepublic.com"),
            "csp leaks API: {csp_str}"
        );
    }

    // ---- Session-refresh round-trip tests ----
    //
    // `send` / `fetch_once` / `refresh_session` no longer take the webview:
    // they take a `RequestView`. `TestView` below is the in-memory fake
    // (cookie jar + app-UI flag), and `MockApi` is a hand-rolled HTTP/1.1
    // server on localhost, so the whole expired-cookie → refresh → replay
    // core is exercised without a running app. Every behavior the issue
    // requires has a test here: replay, SSE after refresh, single flight,
    // transient failure (5xx and timeout), rejected refresh, the no-refresh
    // community build, and sign-out racing a refresh.
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// What the mock refresh endpoint does.
    #[derive(Clone, Copy, PartialEq, Debug)]
    enum RefreshBehavior {
        /// Valid refresh cookie → 200 + a fresh access cookie.
        Rotate,
        /// Like `Rotate`, but answers after 500 ms, so a test can sign out
        /// while the refresh is in flight.
        SlowRotate,
        /// 500: a transient failure. Says nothing about the session.
        Fail500,
        /// Never answers: the refresh times out.
        Hang,
        /// 401: the session is dead.
        Reject,
    }

    struct MockApi {
        addr: std::net::SocketAddr,
        behavior: Arc<std::sync::Mutex<RefreshBehavior>>,
        /// Every request in arrival order, as `METHOD path`.
        log: Arc<std::sync::Mutex<Vec<String>>>,
        api_hits: Arc<AtomicUsize>,
        refresh_hits: Arc<AtomicUsize>,
    }

    impl MockApi {
        async fn start(behavior: RefreshBehavior) -> (Self, tokio::task::JoinHandle<()>) {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let mock = Self {
                addr,
                behavior: Arc::new(std::sync::Mutex::new(behavior)),
                log: Default::default(),
                api_hits: Arc::new(AtomicUsize::new(0)),
                refresh_hits: Arc::new(AtomicUsize::new(0)),
            };
            let task = tokio::spawn(serve(
                listener,
                mock.behavior.clone(),
                mock.log.clone(),
                mock.api_hits.clone(),
                mock.refresh_hits.clone(),
            ));
            (mock, task)
        }

        fn url(&self) -> Url {
            Url::parse(&format!("http://{}/", self.addr)).unwrap()
        }
    }

    fn reason(status: u16) -> &'static str {
        match status {
            200 => "OK",
            401 => "Unauthorized",
            500 => "Internal Server Error",
            _ => "Error",
        }
    }

    async fn serve(
        listener: tokio::net::TcpListener,
        behavior: Arc<std::sync::Mutex<RefreshBehavior>>,
        log: Arc<std::sync::Mutex<Vec<String>>>,
        api_hits: Arc<AtomicUsize>,
        refresh_hits: Arc<AtomicUsize>,
    ) {
        loop {
            let Ok((socket, _)) = listener.accept().await else {
                return;
            };
            tokio::spawn(handle(
                socket,
                behavior.clone(),
                log.clone(),
                api_hits.clone(),
                refresh_hits.clone(),
            ));
        }
    }

    async fn handle(
        mut socket: tokio::net::TcpStream,
        behavior: Arc<std::sync::Mutex<RefreshBehavior>>,
        log: Arc<std::sync::Mutex<Vec<String>>>,
        api_hits: Arc<AtomicUsize>,
        refresh_hits: Arc<AtomicUsize>,
    ) {
        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        let head_end = loop {
            let Ok(n) = socket.read(&mut chunk).await else {
                return;
            };
            if n == 0 {
                return;
            }
            buf.extend_from_slice(&chunk[..n]);
            if let Some(at) = buf
                .windows(4)
                .position(|w| w == b"\r\n\r\n")
                .map(|at| at + 4)
            {
                break at;
            }
            if buf.len() > 65536 {
                return;
            }
        };
        let head = String::from_utf8_lossy(&buf[..head_end]).into_owned();
        let mut lines = head.lines();
        let request_line = lines.next().unwrap_or("").to_owned();
        let mut parts = request_line.split_whitespace();
        let method = parts.next().unwrap_or("").to_owned();
        let target = parts.next().unwrap_or("/").to_owned();
        let path = target.split('?').next().unwrap_or("/").to_owned();
        let mut content_length = 0usize;
        let mut cookies = String::new();
        for line in lines {
            if let Some(value) = line.strip_prefix("Content-Length: ") {
                content_length = value.trim().parse().unwrap_or(0);
            } else if line.to_ascii_lowercase().starts_with("cookie:") {
                cookies = line["cookie:".len()..].trim().to_owned();
            }
        }
        // Drain the body (the refresh POST sends none, but a replayed POST
        // might) so a keep-alive client never reads our response as its own
        // request tail. We always close anyway.
        let mut remaining = content_length.saturating_sub(buf.len() - head_end);
        while remaining > 0 {
            let Ok(n) = socket.read(&mut chunk).await else {
                return;
            };
            if n == 0 {
                return;
            }
            remaining = remaining.saturating_sub(n);
        }
        log.lock()
            .unwrap()
            .push(format!("{method} {path} | cookie: {cookies}"));
        let has = |pair: &str| cookies.split(';').any(|c| c.trim() == pair);
        let behavior = *behavior.lock().unwrap();
        let (status, headers, body) = if path == "/api/auth/refresh/" {
            refresh_hits.fetch_add(1, Ordering::SeqCst);
            match behavior {
                RefreshBehavior::Fail500 => (500, vec![], "refresh failed".to_owned()),
                RefreshBehavior::Hang => {
                    tokio::time::sleep(Duration::from_secs(60)).await;
                    return;
                }
                RefreshBehavior::Reject => (401, vec![], "session is dead".to_owned()),
                RefreshBehavior::Rotate | RefreshBehavior::SlowRotate => {
                    if behavior == RefreshBehavior::SlowRotate {
                        tokio::time::sleep(Duration::from_millis(500)).await;
                    }
                    if method == "POST" && has("refresh=valid") {
                        (
                            200,
                            vec!["Set-Cookie: access=valid; Path=/; HttpOnly".to_owned()],
                            "rotated".to_owned(),
                        )
                    } else {
                        (401, vec![], "session is dead".to_owned())
                    }
                }
            }
        } else {
            api_hits.fetch_add(1, Ordering::SeqCst);
            if has("access=valid") {
                let body = if path == "/api/events/" {
                    "data: hello\n\n".to_owned()
                } else {
                    r#"{"ok":true}"#.to_owned()
                };
                (200, vec![], body)
            } else {
                (401, vec![], "signed out".to_owned())
            }
        };
        let content_type = if path == "/api/events/" {
            "text/event-stream"
        } else {
            "application/json"
        };
        let mut response = format!(
            "HTTP/1.1 {status} {}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\n",
            reason(status),
            body.len()
        );
        for header in headers {
            response.push_str(&header);
            response.push_str("\r\n");
        }
        response.push_str("Connection: close\r\n\r\n");
        response.push_str(&body);
        let _ = socket.write_all(response.as_bytes()).await;
    }

    /// In-memory [`RequestView`]: a cookie jar plus the app-UI flag the
    /// native transport checks before sending.
    #[derive(Clone)]
    struct TestView {
        jar: Arc<std::sync::Mutex<Vec<Cookie<'static>>>>,
        app_ui: bool,
        source: Url,
    }

    impl TestView {
        fn new(api: &Url, cookies: Vec<Cookie<'static>>) -> Self {
            Self {
                jar: Arc::new(std::sync::Mutex::new(cookies)),
                app_ui: true,
                source: api.join("/acme/projects/").unwrap(),
            }
        }

        fn cookie_key(cookie: &Cookie<'_>) -> (String, String, String) {
            (
                cookie.name().to_owned(),
                cookie.domain().unwrap_or("").to_ascii_lowercase(),
                cookie.path().unwrap_or("").to_owned(),
            )
        }

        /// Whether the jar holds `name` with `value` anywhere. A rotated
        /// cookie lands next to the dead copy it replaces (different
        /// domain keys, like the real webview store), so this is an
        /// existence check, not a read of the effective value — the
        /// effective value is whatever `cookie_header` sends, which the
        /// mock's request log records.
        fn has_cookie(&self, name: &str, value: &str) -> bool {
            self.jar
                .lock()
                .unwrap()
                .iter()
                .any(|c| c.name() == name && c.value() == value)
        }
    }

    impl RequestView for TestView {
        fn source(&self) -> Result<Url, String> {
            Ok(self.source.clone())
        }

        fn is_app_ui(&self, _source: &Url) -> bool {
            self.app_ui
        }

        fn cookies(&self) -> Result<Vec<Cookie<'static>>, String> {
            Ok(self.jar.lock().unwrap().clone())
        }

        fn set_cookie(&self, cookie: Cookie<'static>) -> Result<(), String> {
            let mut jar = self.jar.lock().unwrap();
            let key = Self::cookie_key(&cookie);
            if let Some(slot) = jar.iter_mut().find(|c| Self::cookie_key(c) == key) {
                *slot = cookie;
            } else {
                jar.push(cookie);
            }
            Ok(())
        }

        fn delete_cookie(&self, cookie: Cookie<'static>) -> Result<(), String> {
            let mut jar = self.jar.lock().unwrap();
            let key = Self::cookie_key(&cookie);
            jar.retain(|c| Self::cookie_key(c) != key);
            Ok(())
        }
    }

    /// A plain reqwest client for tests: the proxy layer is orthogonal
    /// (covered by `system_proxy`'s own tests) and must not depend on the
    /// test runner's proxy env. Installs the process-wide TLS provider
    /// first, exactly as `DesktopHttp::new` does for the production client.
    fn plain_client() -> Client {
        let _ = rustls::crypto::ring::default_provider().install_default();
        Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap()
    }

    /// A transport pointed at the mock, with the session refresh switched on.
    fn mock_http(mock: &MockApi) -> DesktopHttp {
        DesktopHttp::new(mock.url())
            .unwrap()
            .with_client(plain_client())
            .with_session_refresh("/api/auth/refresh/")
            .unwrap()
    }

    fn get(api: &Url, path: &str) -> ApiRequest {
        ApiRequest::new(
            "test-request",
            api.join(path).unwrap(),
            "GET",
            vec![],
            false,
        )
    }

    fn expired_access() -> Cookie<'static> {
        Cookie::parse("access=expired; Path=/; HttpOnly; Expires=Thu, 01 Jan 1970 00:00:00 GMT")
            .unwrap()
            .into_owned()
    }

    fn valid_refresh() -> Cookie<'static> {
        Cookie::parse("refresh=valid; Path=/api/auth/refresh/; HttpOnly; Max-Age=3600")
            .unwrap()
            .into_owned()
    }

    #[tokio::test]
    async fn an_expired_access_cookie_is_refreshed_and_the_request_replayed() {
        let (mock, task) = MockApi::start(RefreshBehavior::Rotate).await;
        let http = mock_http(&mock);
        let view = TestView::new(&mock.url(), vec![expired_access(), valid_refresh()]);
        let (response, _) = send(&view, &http, get(&mock.url(), "/api/users/me/"), None, None)
            .await
            .expect("refresh and replay succeed");
        // The caller never sees the 401: the first response is internal.
        assert_eq!(response.status(), reqwest::StatusCode::OK);
        let log = mock.log.lock().unwrap().clone();
        assert_eq!(log.len(), 3, "one 401, one refresh, one replay: {log:?}");
        assert!(log[0].starts_with("GET /api/users/me/"), "{}", log[0]);
        assert!(
            !log[0].contains("access=valid"),
            "the first request carries the dead cookie: {}",
            log[0]
        );
        assert!(log[1].starts_with("POST /api/auth/refresh/"), "{}", log[1]);
        assert!(log[1].contains("refresh=valid"), "{}", log[1]);
        assert!(log[2].starts_with("GET /api/users/me/"), "{}", log[2]);
        assert!(
            log[2].contains("access=valid"),
            "the replay carries the rotated cookie: {}",
            log[2]
        );
        assert_eq!(mock.refresh_hits.load(Ordering::SeqCst), 1);
        assert!(
            view.has_cookie("access", "valid"),
            "the rotated cookie reached the jar"
        );
        task.abort();
    }

    #[tokio::test]
    async fn an_event_stream_opens_after_a_refresh_instead_of_showing_its_401_head() {
        let (mock, task) = MockApi::start(RefreshBehavior::Rotate).await;
        let http = mock_http(&mock);
        let view = TestView::new(&mock.url(), vec![expired_access(), valid_refresh()]);
        // `desktop_api_stream` resolves its head through this same `send`,
        // so a 200 here is the stream opening instead of a 401 head.
        let (response, _) = send(&view, &http, get(&mock.url(), "/api/events/"), None, None)
            .await
            .expect("stream opens after the refresh");
        assert_eq!(response.status(), reqwest::StatusCode::OK);
        let body = response.bytes().await.expect("stream body reads");
        assert!(
            body.windows(12).any(|w| w == b"data: hello\n"),
            "the stream delivers events, got {body:?}"
        );
        assert_eq!(mock.refresh_hits.load(Ordering::SeqCst), 1);
        task.abort();
    }

    #[tokio::test]
    async fn concurrent_401s_share_one_refresh() {
        let (mock, task) = MockApi::start(RefreshBehavior::Rotate).await;
        let http = mock_http(&mock);
        let view = TestView::new(&mock.url(), vec![expired_access(), valid_refresh()]);
        let mut sends = Vec::new();
        for n in 0..8 {
            let (view, http, url) = (view.clone(), http.clone(), mock.url());
            sends.push(tokio::spawn(async move {
                let mut request = get(&url, "/api/users/me/");
                request.id = format!("test-request-{n}");
                send(&view, &http, request, None, None).await
            }));
        }
        for send in sends {
            let (response, _) = send.await.unwrap().expect("replay succeeds");
            assert_eq!(response.status(), reqwest::StatusCode::OK);
        }
        assert_eq!(
            mock.refresh_hits.load(Ordering::SeqCst),
            1,
            "eight concurrent 401s cause exactly one refresh"
        );
        task.abort();
    }

    #[tokio::test]
    async fn a_transient_refresh_failure_is_an_error_never_a_401() {
        let (mock, task) = MockApi::start(RefreshBehavior::Fail500).await;
        let http = mock_http(&mock);
        let view = TestView::new(&mock.url(), vec![expired_access(), valid_refresh()]);
        let error = send(&view, &http, get(&mock.url(), "/api/users/me/"), None, None)
            .await
            .expect_err("a 500 refresh must fail the request");
        // PIDESKAPP-1 rule: a transient failure carries no status, so the
        // page never mistakes it for a signed-out session.
        assert_eq!(error, REFRESH_FAILED);
        assert_eq!(*http.generation.lock().await, 0, "no sign-out happened");
        assert!(
            !view.has_cookie("access", "valid"),
            "no rotated cookie was written"
        );
        assert!(
            view.has_cookie("access", "expired"),
            "the dead access cookie is left alone"
        );
        task.abort();
    }

    #[tokio::test]
    async fn a_refresh_that_never_answers_times_out_as_a_failure() {
        let (mock, task) = MockApi::start(RefreshBehavior::Hang).await;
        let http = mock_http(&mock).with_refresh_timeout(Duration::from_millis(200));
        let view = TestView::new(&mock.url(), vec![expired_access(), valid_refresh()]);
        let error = send(&view, &http, get(&mock.url(), "/api/users/me/"), None, None)
            .await
            .expect_err("a hanging refresh must fail the request");
        assert_eq!(error, REFRESH_FAILED);
        assert_eq!(*http.generation.lock().await, 0, "no sign-out happened");
        task.abort();
    }

    #[tokio::test]
    async fn a_rejected_refresh_hands_the_page_the_original_401() {
        let (mock, task) = MockApi::start(RefreshBehavior::Reject).await;
        let http = mock_http(&mock);
        let view = TestView::new(&mock.url(), vec![expired_access(), valid_refresh()]);
        let (response, _) = send(&view, &http, get(&mock.url(), "/api/users/me/"), None, None)
            .await
            .expect("a dead session resolves, it does not error");
        assert_eq!(response.status(), reqwest::StatusCode::UNAUTHORIZED);
        assert_eq!(
            mock.refresh_hits.load(Ordering::SeqCst),
            1,
            "the refresh was attempted once, then the 401 was handed over"
        );
        task.abort();
    }

    #[tokio::test]
    async fn without_a_refresh_endpoint_a_401_is_final() {
        let (mock, task) = MockApi::start(RefreshBehavior::Rotate).await;
        // The community build names no refresh path: `refresh_url` is None.
        let http = DesktopHttp::new(mock.url())
            .unwrap()
            .with_client(plain_client());
        assert!(!http.refreshes_session());
        let view = TestView::new(&mock.url(), vec![expired_access(), valid_refresh()]);
        let (response, _) = send(&view, &http, get(&mock.url(), "/api/users/me/"), None, None)
            .await
            .expect("a final 401 still resolves");
        assert_eq!(response.status(), reqwest::StatusCode::UNAUTHORIZED);
        assert_eq!(
            mock.refresh_hits.load(Ordering::SeqCst),
            0,
            "no refresh without a refresh endpoint"
        );
        task.abort();
    }

    #[tokio::test]
    async fn a_sign_out_during_a_refresh_keeps_the_session_signed_out() {
        let (mock, task) = MockApi::start(RefreshBehavior::SlowRotate).await;
        let http = mock_http(&mock);
        let view = TestView::new(&mock.url(), vec![expired_access(), valid_refresh()]);
        let sending = tokio::spawn({
            let (view, http, url) = (view.clone(), http.clone(), mock.url());
            async move { send(&view, &http, get(&url, "/api/users/me/"), None, None).await }
        });
        // Let the initial 401 land and the refresh get in flight, then sign
        // out exactly the way `desktop_clear_web_data` does: bump the
        // session generation so late responses are discarded.
        tokio::time::sleep(Duration::from_millis(100)).await;
        *http.generation.lock().await += 1;
        let error = sending
            .await
            .unwrap()
            .expect_err("a refresh racing sign-out must not resolve");
        assert_eq!(error, SESSION_CHANGED);
        // The refresh completed afterwards, but its fresh cookie must not
        // have resurrected the signed-out session.
        tokio::time::sleep(Duration::from_millis(600)).await;
        assert!(
            !view.has_cookie("access", "valid"),
            "the late Set-Cookie was discarded"
        );
        task.abort();
    }
}

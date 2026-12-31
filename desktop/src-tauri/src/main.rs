// Copyright (c) 2023-present AI Republic, Inc. and contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod about;
mod account_settings;
mod app_paths;
mod bundle_rename;
mod chat;
mod chat_history;
mod daemon;
mod desktop_http;
mod handoff;
// build.rs owns this module; it is compiled here only so its tests run.
#[cfg(test)]
#[path = "../dist_guard.rs"]
mod dist_guard;
mod migration;
mod pidash_cli;
mod setup;
mod system_proxy;
mod updates;

use std::sync::{
    Mutex,
    atomic::{AtomicU64, Ordering},
};

use tauri::{
    Manager, Url, WebviewUrl, WebviewWindowBuilder, WindowEvent,
    menu::{MenuBuilder, MenuItemBuilder, SubmenuBuilder},
    tray::{MouseButton, TrayIconBuilder, TrayIconEvent},
    webview::NewWindowResponse,
};
use tauri_plugin_deep_link::DeepLinkExt;
use tauri_plugin_dialog::{DialogExt, MessageDialogKind};
use tauri_plugin_opener::OpenerExt;

const ZOOM_STEP: f64 = 0.1;
const ZOOM_MIN: f64 = 0.3;
const ZOOM_MAX: f64 = 3.0;

/// Linux (WebKitGTK) undo/redo for plain text fields (PIDESKAPP-52).
/// WebKitGTK leaves undo/redo to the embedder — Ctrl+Z / Ctrl+Shift+Z /
/// Ctrl+Y reach the page but do nothing in an `<input>`/`<textarea>`,
/// while cut/copy/paste/select-all, which WebKit implements itself, work.
/// Tauri neither supplies the editing commands nor an Edit menu on any
/// platform, so the script drives the browser's own edit commands for
/// those fields. A `keydown` handler (never native menu accelerators) so
/// Tiptap editors — which keep their own ProseMirror history and Mod+Z
/// keymap — are never intercepted; Windows/macOS handle undo natively in
/// their webviews and never load it.
///
/// Present in test builds on every platform so its tests below run on any
/// CI leg; the binary only loads it on Linux.
#[cfg(any(test, target_os = "linux"))]
const LINUX_EDIT_FIX: &str = include_str!("linux_edit_fix.js");

struct ZoomState(Mutex<f64>);

/// Ctrl+NumpadPlus zoom-in on Linux and Windows (PIDESKAPP-51). The
/// `CmdOrCtrl+NumpadPlus` menu accelerator can never fire: muda parses it
/// to `Code::NumpadAdd` and then immediately collapses that to
/// `Key::Character("+")`, which the GTK backend turns into the main-row
/// `+` keyval (0x2B) and the Windows backend into `VK_OEM_PLUS`. The
/// physical numpad key matches neither, so the stroke falls through to
/// the page as a plain `+` keydown and nothing zooms. The script catches
/// the stroke in the page (`NumpadAdd` is exactly that physical key) and
/// routes it to the `zoom_in` command below, which steps the same
/// `ZoomState` as the View menu — one zoom level, two triggers. Loaded
/// on Linux and Windows only (see the setup block); macOS keeps `Cmd+=`.
///
/// Present in test builds on every platform so its tests below run on any
/// CI leg; the binary only loads it on Linux/Windows.
#[cfg(any(test, target_os = "linux", target_os = "windows"))]
const ZOOM_FIX: &str = include_str!("zoom_fix.js");

/// Step the shared zoom level up and apply it to the main window. The
/// View-menu handler and the `zoom_in` command (the numpad fix) both go
/// through here so they can never desync.
fn step_zoom_up(app: &tauri::AppHandle) -> tauri::Result<()> {
    let Some(window) = app.get_webview_window("main") else {
        return Ok(());
    };
    let state = app.state::<ZoomState>();
    // Recover from a poisoned mutex rather than crashing every future
    // menu click — the inner f64 is independently valid.
    let mut zoom = state.0.lock().unwrap_or_else(|e| e.into_inner());
    *zoom = (*zoom + ZOOM_STEP).min(ZOOM_MAX);
    window.set_zoom(*zoom)
}

/// Zoom in one step; invoked by `zoom_fix.js` when Ctrl+NumpadPlus
/// reaches the page (the menu accelerator cannot express the numpad key).
#[tauri::command]
fn zoom_in(app: tauri::AppHandle) -> Result<(), String> {
    step_zoom_up(&app).map_err(|e| e.to_string())
}

/// Compile-time target URL. Lives in app state so the deep-link handler
/// can derive the `/api/auth/desktop-exchange/` URL on the same origin.
struct AppConfig {
    target_url: Url,
    /// Origin the bundled SPA is served from (`WebviewUrl::App`). `None` in
    /// hot-reload mode, where the webview *is* the server host and there is
    /// no bundle to bounce back to.
    bundle_root: Option<Url>,
    /// Public origin of the hosted web app — what an in-app path becomes
    /// when it has to leave the window (see `browser_url_for_new_window`).
    web_base: Url,
    /// Sign-in callback schemes this build registers (see
    /// [`deep_link_schemes`]).
    schemes: Vec<String>,
}

/// Where Tauri serves `WebviewUrl::App` from. Windows is plain `http`
/// because `app.windows[].useHttpsScheme` defaults to false and nothing
/// here opts in — the API server's CORS/CSRF allowlist must list this
/// exact origin (scheme included) or every credentialed XHR is refused.
#[cfg(windows)]
const BUNDLE_ORIGIN: &str = "http://tauri.localhost";
#[cfg(not(windows))]
const BUNDLE_ORIGIN: &str = "tauri://localhost";

/// Build-time default for [`storage_connect_sources`]: the bucket path the
/// self-hosted proxy serves on the API origin (`AWS_S3_BUCKET_NAME`'s default).
const DEFAULT_STORAGE_PATH: &str = "/uploads";

/// Where the page may send presigned storage uploads, as CSP sources.
///
/// `tauri.conf.json`'s policy keeps the API origin out of `connect-src`, so
/// the page cannot reach the server except through the native transport.
/// Uploads are the exception that must stay on the webview's own networking;
/// their origin depends on the deployment, so it is named at build time in
/// `PIDASH_DESKTOP_CSP_CONNECT_SRC` (space-separated). A source that would
/// re-open the API itself is an error, not something to drop quietly.
fn storage_connect_sources(api: &Url, configured: Option<&str>) -> Result<Vec<String>, String> {
    let api_origin = api.origin().ascii_serialization();
    let Some(configured) = configured.filter(|v| !v.trim().is_empty()) else {
        return Ok(vec![
            format!("{api_origin}{DEFAULT_STORAGE_PATH}"),
            format!("{api_origin}{DEFAULT_STORAGE_PATH}/"),
        ]);
    };
    let mut sources = Vec::new();
    for source in configured.split_whitespace() {
        let reject = |why: &str| {
            Err(format!(
                "PIDASH_DESKTOP_CSP_CONNECT_SRC: {source:?} {why} (API origin {api_origin})"
            ))
        };
        let Ok(url) = Url::parse(source) else {
            return reject("is not an absolute URL source");
        };
        let Some(host) = url.host_str() else {
            return reject("has no host");
        };
        if !matches!(url.scheme(), "http" | "https" | "ws" | "wss") {
            return reject("is not an http(s) or ws(s) source");
        }
        let api_host = api.host_str().unwrap_or_default();
        let covers_api_host = match host.strip_prefix("*.") {
            Some(suffix) => api_host.ends_with(&format!(".{suffix}")),
            None => host == api_host && url.port_or_known_default() == api.port_or_known_default(),
        };
        let path = url.path();
        let covers_api_paths = ["/api/", "/auth/"]
            .iter()
            .any(|api_path| api_path.starts_with(path) || path.starts_with(api_path));
        if covers_api_host && covers_api_paths {
            return reject("would let the page reach the API directly");
        }
        sources.push(source.to_owned());
    }
    Ok(sources)
}

/// Add `sources` to the `connect-src` of the policy in `tauri.conf.json`.
fn allow_connect_sources(config: &mut tauri::Config, sources: Vec<String>) -> Result<(), String> {
    match &mut config.app.security.csp {
        Some(tauri::utils::config::Csp::DirectiveMap(policy)) => {
            policy
                .entry("connect-src".into())
                .or_default()
                .extend(sources);
            Ok(())
        }
        // The bundle's inline scripts are only hashed into the policy when
        // one is configured at build time, so it cannot be created here.
        _ => Err("app.security.csp must be a directive map in the Tauri config".into()),
    }
}

/// API base `dev-prep.sh` bakes into the SPA when `VITE_API_BASE_URL` is
/// unset. Must stay equal to the script's `API_BASE` default.
const DEV_API_BASE: &str = "http://localhost:8000";

/// API origin the native transport allowlists and advertises to the SPA as
/// `__PIDASH_NATIVE_HTTP__`. It has to be the origin the SPA was built
/// against: a request to any other origin leaves the native transport for
/// the webview's own, which sends no API cookies.
///
/// `vite_api_base` is the build-time `VITE_API_BASE_URL`. Unset, a
/// bundled-dev build follows `dev-prep.sh` and assumes a local API whatever
/// `PI_DASH_URL` (the sign-in target) says; hot-reload has no baked SPA and
/// keeps following the target. Release builds always have it set (build.rs
/// refuses otherwise).
fn api_base_for<'a>(vite_api_base: Option<&'a str>, target: &'a str, bundled_dev: bool) -> &'a str {
    match vite_api_base {
        Some(v) if !v.is_empty() => v,
        _ if bundled_dev => DEV_API_BASE,
        _ => target,
    }
}

/// The API base recorded in `dist/bake-info.txt`, when the binary resolved a
/// different origin than the bundled SPA was built against.
fn baked_api_base_mismatch<'a>(baked: Option<&'a str>, api_url: &Url) -> Option<&'a str> {
    let baked = baked?;
    let baked_url = Url::parse(baked).ok()?;
    (baked_url.origin() != api_url.origin()).then_some(baked)
}

/// Origin the bundled SPA is actually served from. `cargo tauri dev` has no
/// `tauri://` bundle: the CLI serves `dist/` from its own dev server and
/// bakes that address in as `build.devUrl`, which Tauri then resolves
/// `WebviewUrl::App` against. Everywhere else it is `BUNDLE_ORIGIN`.
fn bundle_root_for(dev_url: Option<&Url>) -> Url {
    dev_url
        .cloned()
        .unwrap_or_else(|| Url::parse(BUNDLE_ORIGIN).expect("BUNDLE_ORIGIN is a valid URL"))
}

/// Bundle URL for an in-app path: same path and query, bundle origin.
/// Tauri's asset resolver falls back to `index.html` for any path that
/// isn't a file in `dist/`, so React Router boots the right route from a
/// hard load of e.g. `/acme/projects/` — no `/`-funnel needed.
fn bundle_url(bundle_root: &Url, path_and_query: &str) -> Url {
    bundle_root
        .join(path_and_query)
        .unwrap_or_else(|_| bundle_root.clone())
}

/// The desktop window never shows the server's hosted web app — only the
/// bundled SPA. The one legitimate trip to the server host is the sign-in
/// hand-off (`/api/auth/desktop-exchange/`, navigated by `handle_deep_link`
/// so the session cookies land in the webview's jar). That view answers
/// with a relative redirect to an app route (or `/sign-in?error=…` when
/// the exchange fails), which would otherwise load `https://<server>/…` —
/// whatever web UI the server hosts — inside the app. Map any non-API
/// navigation on the server host to the same path on the bundle.
fn bundle_redirect_for(url: &Url, server: &Url, bundle_root: &Url) -> Option<Url> {
    let same_host = url.scheme() == server.scheme()
        && url.host_str() == server.host_str()
        && url.port_or_known_default() == server.port_or_known_default();
    if !same_host || url.path().starts_with("/api/") {
        return None;
    }
    let path_and_query = match url.query() {
        Some(q) => format!("{}?{}", url.path(), q),
        None => url.path().to_string(),
    };
    Some(bundle_url(bundle_root, &path_and_query))
}

/// Where a new-window request (`window.open(…, "_blank")`, a
/// `target="_blank"` link) goes in the user's default browser.
///
/// The desktop app is a single window: the webview has no tab or popup
/// surface, and without a handler wry drops these requests on every
/// platform, so "Open in new tab" silently did nothing. An in-app path
/// resolves against the bundle origin, which nothing outside the app can
/// load — map it to the same path on the hosted web app, as
/// `desktop-overlay`'s `desktopWebUrl` does for copied links. Any other
/// http(s) URL opens unchanged. `None` means refuse: the same http/https
/// restriction as `open_in_browser`.
fn browser_url_for_new_window(url: &Url, bundle_root: Option<&Url>, web_base: &Url) -> Option<Url> {
    // Checked first: on Windows the bundle origin is itself an http URL.
    let on_bundle = bundle_root.is_some_and(|root| {
        url.scheme() == root.scheme()
            && url.host_str() == root.host_str()
            && url.port_or_known_default() == root.port_or_known_default()
    });
    let target = if on_bundle {
        let mut target = web_base.join(url.path()).ok()?;
        target.set_query(url.query());
        target.set_fragment(url.fragment());
        target
    } else {
        url.clone()
    };
    matches!(target.scheme(), "http" | "https").then_some(target)
}

/// Whether this executable runs from an installed MSIX package; Windows
/// installs package files under `...\WindowsApps\<package>\`.
#[cfg(any(test, target_os = "linux", target_os = "windows"))]
fn is_msix_install(exe: &std::path::Path) -> bool {
    exe.components()
        .any(|c| c.as_os_str().eq_ignore_ascii_case("WindowsApps"))
}

fn show_main_window(app: &tauri::AppHandle) {
    let Some(window) = app.get_webview_window("main") else {
        eprintln!("window: main window not found");
        return;
    };
    if let Err(e) = window.show() {
        eprintln!("window: show failed: {e}");
    }
    if let Err(e) = window.unminimize() {
        eprintln!("window: unminimize failed: {e}");
    }
    if let Err(e) = window.set_focus() {
        eprintln!("window: focus failed: {e}");
    }
}

/// Schemes `open_in_browser` hands to the OS: web pages open in the default
/// browser, while `mailto:`/`tel:` go to the OS mail/phone handler instead
/// of embedded navigation. Every other scheme stays refused.
fn open_in_browser_scheme_allowed(scheme: &str) -> bool {
    matches!(scheme, "http" | "https" | "mailto" | "tel")
}

/// Open a URL in the user's default browser. Invoked from the web UI when a
/// sign-in provider must run in the real browser rather than the embedded
/// webview (an OIDC flow, for instance), and for contact links (Help contact,
/// What's new support) the OS routes to the mail/phone handler.
///
/// `withGlobalTauri` exposes this command to any JS running in the webview.
/// We trust the loaded origin, but a future XSS there would otherwise be
/// able to coerce the OS into opening `file://` or `javascript:` URLs.
/// Restrict to http/https plus the contact schemes.
#[tauri::command]
async fn open_in_browser(app: tauri::AppHandle, url: String) -> Result<(), String> {
    let parsed = Url::parse(&url).map_err(|e| format!("invalid URL: {e}"))?;
    if !open_in_browser_scheme_allowed(parsed.scheme()) {
        return Err(format!("scheme not allowed: {}", parsed.scheme()));
    }
    app.opener()
        .open_url(url, None::<&str>)
        .map_err(|e| e.to_string())
}

/// URL schemes this build registers with the OS, read from
/// `plugins.deep-link.desktop.schemes`, the same list the bundler writes
/// into the installed app. The last one is the scheme the sign-in asks the
/// server for (`desktop_scheme`).
///
/// The default is `pidash` and `opendash`. `pidash` stays registered for
/// good, because the server keeps sending it to builds that never asked for
/// `opendash`. The OS routes a scheme to one of the installs that registered
/// it, so a build installed next to the released app must replace the list
/// with a scheme of its own through a `--config` overlay. Otherwise the
/// callback of one app can open the other.
fn deep_link_schemes(config: &tauri::Config) -> Result<Vec<String>, String> {
    let desktop = config
        .plugins
        .0
        .get("deep-link")
        .map(|plugin| &plugin["desktop"]);
    // The plugin takes one protocol entry or a list of them.
    let entries = match desktop {
        Some(serde_json::Value::Array(entries)) => entries.as_slice(),
        Some(entry) => std::slice::from_ref(entry),
        None => &[],
    };
    let schemes: Vec<String> = entries
        .iter()
        .filter_map(|entry| entry["schemes"].as_array())
        .flatten()
        .filter_map(|scheme| scheme.as_str().map(str::to_owned))
        .collect();
    if schemes.is_empty() {
        return Err("plugins.deep-link.desktop.schemes must list the callback schemes".into());
    }
    Ok(schemes)
}

/// Whether `parsed` is the sign-in callback, `<scheme>://auth/callback`,
/// for one of this build's `schemes`.
fn is_auth_callback(parsed: &Url, schemes: &[String]) -> bool {
    schemes.iter().any(|scheme| scheme == parsed.scheme())
        && parsed.host_str() == Some("auth")
        && parsed.path() == "/callback"
}

/// Process an incoming `opendash://auth/callback?code=<>&state=<>` (or
/// `pidash://…`) deep link.
///
/// The identity provider redirected the system browser directly to this
/// custom scheme — RFC 8252 native-app flow. The desktop is registered with
/// it as a separate client with `redirect_uri=pidash://auth/callback`, so we
/// receive the standard authorization `code` + `state`. We forward both to
/// the server's `/api/auth/desktop-exchange/` by navigating the webview
/// there; the server looks up the PKCE verifier by `state`, completes the
/// token exchange, establishes the desktop session, and sets cookies on the
/// webview's response. The cookie jar inside the app gets populated without
/// ever putting a session token in a URL.
fn handle_deep_link(app: &tauri::AppHandle, url: &str) {
    let Ok(parsed) = Url::parse(url) else {
        eprintln!("deep-link: invalid URL: {url}");
        return;
    };
    let config = app.state::<AppConfig>();
    if !is_auth_callback(&parsed, &config.schemes) {
        eprintln!("deep-link: ignoring unrecognized URL: {url}");
        return;
    }
    let mut code: Option<String> = None;
    let mut state_token: Option<String> = None;
    let mut oidc_error: Option<String> = None;
    let mut oidc_error_description: Option<String> = None;
    for (k, v) in parsed.query_pairs() {
        match k.as_ref() {
            "code" => code = Some(v.into_owned()),
            "state" => state_token = Some(v.into_owned()),
            "error" => oidc_error = Some(v.into_owned()),
            "error_description" => oidc_error_description = Some(v.into_owned()),
            _ => {}
        }
    }
    let Some(window) = app.get_webview_window("main") else {
        eprintln!("deep-link: main window not found");
        return;
    };
    show_main_window(app);
    let attempt = app.state::<SignInAttempts>().begin();

    // The provider returns `?error=...&error_description=...` on user-aborted
    // or denied auth flows. Surface that in the webview's sign-in page
    // rather than navigating to /desktop-exchange/ with empty code/state
    // (which would just produce a generic missing_params redirect).
    if let Some(err) = oidc_error {
        let mut error_url = match &config.bundle_root {
            Some(root) => bundle_url(root, "/sign-in"),
            None => {
                let mut url = config.target_url.clone();
                url.set_path("/sign-in");
                url
            }
        };
        {
            let mut pairs = error_url.query_pairs_mut();
            pairs.clear().append_pair("error", &err);
            if let Some(desc) = oidc_error_description {
                pairs.append_pair("error_description", &desc);
            }
        }
        if let Err(e) = window.navigate(error_url) {
            eprintln!("deep-link: navigate failed: {e}");
        }
        return;
    }

    let (Some(code), Some(state_token)) = (code, state_token) else {
        eprintln!("deep-link: missing code or state param");
        return;
    };
    let mut session_url = config.target_url.clone();
    session_url.set_path("/api/auth/desktop-exchange/");
    session_url
        .query_pairs_mut()
        .clear()
        .append_pair("code", &code)
        .append_pair("state", &state_token);
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let config = app.state::<AppConfig>();
        // The webview shows nothing while a top-level navigation waits, so
        // an unreachable server would leave the window loading with no way
        // back. Ask first, without the single-use code.
        let answers = app
            .state::<desktop_http::DesktopHttp>()
            .answers(&config.target_url, SIGN_IN_PROBE_TIMEOUT)
            .await;
        if !app.state::<SignInAttempts>().is_latest(attempt) {
            eprintln!("deep-link: a newer sign-in replaced this one");
            return;
        }
        if !answers {
            eprintln!("deep-link: {} did not answer", config.target_url);
            // A native dialog over the page already on screen: any page
            // loaded now would wait for the same server before it rendered.
            app.dialog()
                .message(
                    "The server could not be reached. Check your connection, then sign in again.",
                )
                .title("Could not finish signing in")
                .kind(MessageDialogKind::Error)
                .show(|_| {});
            return;
        }
        // Unified sign-in (desktop_unified_signin §6.2): this is the app's
        // own browser sign-in, so mark it fresh before the exchange lands.
        // The sync supervisor stamps the app's sign-in event from the marker
        // once the session loads (and drops it, unused, if no session ever
        // appears within its window), so the CLI follows. Best-effort: the
        // sign-in stands without it.
        if let Err(e) = handoff::mark_fresh_sign_in(&app) {
            eprintln!("deep-link: marking the fresh sign-in failed: {e}");
        }
        if let Err(e) = window.navigate(session_url) {
            eprintln!("deep-link: navigate failed: {e}");
        }
    });
}

/// How long the sign-in callback waits for the server before it gives up.
const SIGN_IN_PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// Counts sign-in callbacks, so one still waiting on the server when a newer
/// one arrives cannot take the window away from it.
#[derive(Default)]
struct SignInAttempts(AtomicU64);

impl SignInAttempts {
    fn begin(&self) -> u64 {
        self.0.fetch_add(1, Ordering::SeqCst) + 1
    }

    fn is_latest(&self, attempt: u64) -> bool {
        self.0.load(Ordering::SeqCst) == attempt
    }
}

/// Wipe the webview's own session state — cookies first of all.
///
/// Sign-out posts to the server and relies on its `Set-Cookie` deletions
/// reaching this webview. They do not: the page origin is `tauri://localhost`
/// while the API is a different origin, so the deletion is dropped and the
/// session survives a "sign out" — the app lands on the sign-in page, the
/// route guard sees a live session, and bounces straight back in. The app owns
/// this cookie jar, so it clears it itself rather than trusting a cross-origin
/// response to do it.
///
/// Called by the web layer *after* the sign-out request (which needs the CSRF
/// cookie) and before it navigates.
#[tauri::command]
async fn desktop_clear_web_data<R: tauri::Runtime>(app: tauri::AppHandle<R>) -> Result<(), String> {
    let http = app.state::<desktop_http::DesktopHttp>();
    let mut generation = http.generation.lock().await;
    *generation += 1;
    let window = app
        .get_webview_window("main")
        .ok_or_else(|| "no main webview window".to_string())?;
    window
        .clear_all_browsing_data()
        .map_err(|e| format!("clearing webview data: {e}"))
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // A Mac that updated from Pi Dash still has `Pi Dash.app`: rename it
    // and start again from `Open Dash.app` before anything else runs.
    #[cfg(target_os = "macos")]
    if bundle_rename::rename_legacy_bundle_and_relaunch() {
        return Ok(());
    }

    // `target_url` is the server origin that the deep-link sign-in handler
    // navigates the webview to during sign-in (see handle_deep_link). It is
    // *not* always the URL the main webview opens at startup — see HOT_RELOAD
    // below.
    //
    // In debug builds, PIDASH_DESKTOP_HOT_RELOAD=1 (build-time) selects the
    // URL-pointing dev mode: the main webview opens at PI_DASH_URL directly,
    // so a running apps/web dev server with HMR is reflected without
    // rebuilding dist/.
    // Default (unset) uses the bundled SPA from dist/ via WebviewUrl::App —
    // the same code path as release. This gives dev/prod parity by default
    // and reserves the URL-pointing mode for explicit opt-in.
    //
    // Release builds ignore PIDASH_DESKTOP_HOT_RELOAD and still require
    // PI_DASH_URL via env! — silently baking a localhost default into a
    // shipping binary would route the /api/auth/desktop-exchange call to a
    // developer's machine.
    let hot_reload: bool =
        cfg!(debug_assertions) && matches!(option_env!("PIDASH_DESKTOP_HOT_RELOAD"), Some("1"));

    #[cfg(debug_assertions)]
    let target_url_str: &str = if let Some(v) = option_env!("PI_DASH_URL") {
        v
    } else if hot_reload {
        "http://localhost:3000"
    } else {
        // Bundled-dev default: a local API server (apps/api on :8000), so
        // the bundled SPA has a backend without forcing every dev to export
        // PI_DASH_URL. Override via PI_DASH_URL at build time for any other
        // server.
        "http://localhost:8000"
    };
    #[cfg(not(debug_assertions))]
    let target_url_str: &str = env!(
        "PI_DASH_URL",
        "PI_DASH_URL must be set when building in release mode \
         (the workflow sets it; for local release builds, export it manually)"
    );

    // OSS_SHA is the OSS pi-dash commit the bundled frontend was built
    // against, embedded for audit-trail mapping (workflow run logs fall
    // out of retention). Not load-bearing for runtime behavior; surfaced
    // in the startup eprintln below for support-debugging.
    let oss_sha = option_env!("PI_DASH_OSS_SHA").unwrap_or("<unset>");
    let mode = if hot_reload { "hot-reload" } else { "bundled" };
    eprintln!("Open Dash: mode={mode} server target {target_url_str} (oss-sha {oss_sha})");
    let target_url = Url::parse(target_url_str)?;
    let api_url = Url::parse(api_base_for(
        option_env!("VITE_API_BASE_URL"),
        target_url_str,
        cfg!(debug_assertions) && !hot_reload,
    ))?;
    // PIDASH_BAKED_API_BASE is emitted by build.rs from dist/bake-info.txt.
    // A mismatch (a reused dist/, or VITE_API_BASE_URL changed after the SPA
    // was built) otherwise shows up only as unexplained 401s.
    if !hot_reload
        && let Some(baked) = baked_api_base_mismatch(option_env!("PIDASH_BAKED_API_BASE"), &api_url)
    {
        eprintln!(
            "Open Dash: WARNING the bundled SPA was built against API base {baked} but this \
             binary's native transport serves {} — API requests will bypass it and go out \
             without session cookies (401s). Rebuild both with the same VITE_API_BASE_URL \
             (PI_DASH_URL only sets the sign-in target).",
            api_url.origin().ascii_serialization()
        );
    }
    let mut desktop_http = desktop_http::DesktopHttp::new(api_url.clone())?;
    // Editions whose session is a short-lived access cookie plus a refresh
    // endpoint name that endpoint at build time; the native transport then
    // refreshes on a 401 itself. Unset (OSS), a 401 means signed out.
    if let Some(path) = option_env!("PIDASH_DESKTOP_SESSION_REFRESH_PATH").filter(|p| !p.is_empty())
    {
        desktop_http = desktop_http.with_session_refresh(path)?;
    }
    let initial_webview = if hot_reload {
        WebviewUrl::External(target_url.clone())
    } else {
        WebviewUrl::App("index.html".into())
    };
    // Same fallback as `dev-prep.sh` and build.rs's `validate_baked_web_base`:
    // the web app lives on the sign-in origin unless the build says otherwise.
    let web_base = option_env!("VITE_WEB_BASE_URL")
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .and_then(|v| Url::parse(v).ok())
        .unwrap_or_else(|| target_url.clone());

    // Loud-warning safety net for the cargo-not-tauri-cli debug path. A
    // dev who runs `cargo build` / `cargo run` / IDE Run-binary on a fresh
    // clone bypasses tauri.conf's beforeDevCommand entirely; build.rs only
    // panics in release profile (rust-analyzer would crash otherwise);
    // without this warning, the window would just hang on the 118-byte
    // placeholder with no signal. PIDASH_DIST_VALID is emitted by build.rs
    // from dist_guard::check_dist_bundle, the check the release guard uses.
    if !hot_reload && option_env!("PIDASH_DIST_VALID") == Some("0") {
        eprintln!(
            "Open Dash: WARNING dist/ looks like the 118-byte placeholder — the window will \
             render blank/Loading forever. Run `cargo tauri dev` (which invokes \
             desktop/scripts/dev-prep.sh) instead of plain `cargo build`/`cargo run`, \
             or set PIDASH_DESKTOP_HOT_RELOAD=1 to load from a dev server."
        );
    }

    let mut context = tauri::generate_context!();
    allow_connect_sources(
        context.config_mut(),
        storage_connect_sources(&api_url, option_env!("PIDASH_DESKTOP_CSP_CONNECT_SRC"))?,
    )?;
    let bundle_root: Option<Url> = if hot_reload {
        None
    } else {
        // Same condition Tauri uses to pick the dev server over `tauri://`.
        let dev_url = context
            .config()
            .build
            .dev_url
            .as_ref()
            .filter(|_| tauri::is_dev());
        Some(bundle_root_for(dev_url))
    };
    // Auto-update is opt-in per build: a distributor that publishes signed
    // updates supplies `plugins.updater` (pubkey + endpoints) through a
    // `--config` overlay. Without that section the plugin cannot initialise
    // (it has no key to verify against), so it is neither registered nor
    // polled and the app simply stays on the installed version.
    let updater_enabled = context.config().plugins.0.contains_key("updater");
    let schemes = deep_link_schemes(context.config())?;
    // "Open Dash", unless a `--config` overlay names the build otherwise.
    let app_name = context
        .config()
        .product_name
        .clone()
        .unwrap_or_else(|| "Open Dash".to_string());

    let mut builder = tauri::Builder::default()
        // Must be the first plugin: a second app launch (carrying a deep
        // link on its argv on Linux/Windows) hands its URLs to the running
        // instance and exits — `single_instance` + the `deep-link` feature
        // forward those URLs into `tauri_plugin_deep_link::on_open_url`.
        .plugin(tauri_plugin_single_instance::init(|app, _argv, _cwd| {
            show_main_window(app);
        }))
        .plugin(tauri_plugin_deep_link::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init());
    if updater_enabled {
        builder = builder.plugin(tauri_plugin_updater::Builder::new().build());
    }

    builder
        .on_window_event(|window, event| {
            if window.label() != "main" {
                return;
            }
            if let WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                if let Err(e) = window.hide() {
                    eprintln!("window: hide-to-tray failed: {e}");
                }
            }
        })
        .manage(ZoomState(Mutex::new(1.0)))
        .manage(SignInAttempts::default())
        .manage(desktop_http)
        .manage(AppConfig {
            target_url,
            bundle_root,
            web_base,
            schemes,
        })
        .manage(chat::ChatState::default())
        .manage(<updates::UpdateState>::default())
        .invoke_handler(tauri::generate_handler![
            open_in_browser,
            zoom_in,
            desktop_http::desktop_api_request,
            desktop_http::desktop_api_stream,
            desktop_http::desktop_api_cancel,
            pidash_cli::detect_pidash_cli,
            pidash_cli::install_pidash_cli,
            pidash_cli::pidash_cli_login,
            // Direct local chat with the Open Dash Agent (PDASHOSS01-159):
            // these reach the daemon over its IPC socket and stream Chat*
            // frames back to the webview as `chat://frame` events — never via
            // the Open Dash cloud chat relay.
            chat::chat_warm,
            chat::chat_send,
            chat::chat_cancel,
            chat::chat_close,
            chat::chat_decide,
            // The computer's Open Dash daemon (design §4.4–§4.8, §10, §12):
            // the app is a client over its standard control socket and never
            // starts, stops or re-roots it.
            daemon::daemon_discover,
            daemon::daemon_hello,
            daemon::daemon_status,
            daemon::daemon_active_runs,
            daemon::daemon_engine_status,
            daemon::daemon_engine_set_paused,
            daemon::daemon_engine_settings_get,
            daemon::daemon_engine_settings_set,
            daemon::daemon_engine_runner_add,
            daemon::daemon_engine_runner_remove,
            daemon::daemon_engine_runner_rebind,
            daemon::daemon_runners,
            daemon::daemon_credentials_reload,
            daemon::daemon_reconnect,
            // Desktop session handoff + the sign-in reconciliation record
            // (desktop_unified_signin §5, §6.2).
            handoff::desktop_session_handoff,
            handoff::auth_sync_get,
            handoff::auth_sync_set,
            handoff::auth_sync_mark_sign_in,
            // Set-up, update and sign-in, each through the installed CLI and
            // only on the user's say-so.
            setup::daemon_bound_cloud,
            setup::daemon_install_service,
            setup::daemon_ensure_engine,
            setup::daemon_update_cli,
            setup::pidash_cli_engine_login,
            setup::pidash_cli_logout,
            // Moving older builds' private daemon trees to the shared daemon.
            migration::legacy_scan,
            migration::legacy_finish,
            migration::legacy_restore_folder,
            desktop_clear_web_data,
            updates::desktop_pending_update,
            updates::desktop_install_update,
            about::desktop_about,
            // Direct local chat history: stored on this machine only, per
            // account, never relayed to or stored by the Open Dash server.
            chat_history::chat_create_session,
            chat_history::chat_list_sessions,
            chat_history::chat_get_session,
            chat_history::chat_list_events,
            chat_history::chat_append_event,
            chat_history::chat_set_thread_id,
            chat_history::chat_rename_session,
            chat_history::chat_delete_session,
            chat_history::chat_clear_history,
            chat_history::chat_working_dir,
            // Per-account settings kept outside the webview's storage, which
            // sign-out wipes.
            account_settings::chat_approval_modes_save,
            account_settings::chat_approval_modes_load,
            // One-time notices (migration, PO-11) and declined "Replace it"
            // prompts, kept with the per-account settings.
            account_settings::desktop_notices_load,
            account_settings::desktop_notices_record,
            account_settings::desktop_notices_dismiss,
        ])
        // Fallback for the navigation policy below: if a server-host page
        // does get through (e.g. a redirect the policy hook didn't see),
        // bounce as soon as it finishes loading.
        .on_page_load(move |webview, payload| {
            if payload.event() == tauri::webview::PageLoadEvent::Started {
                // A new page is loading (reload, 401 bounce, theme-switch
                // reload, sign-in exchange, …): the page that asked for
                // the in-flight native requests is going away and cannot
                // receive their responses, and its JS never gets to run
                // its cleanup (e.g. NativeEventSource::close). Cancel
                // them all here, so a reloaded stream is not orphaned
                // until sign-out. SPA route changes load no new page and
                // never reach this branch.
                if webview.label() == "main" {
                    webview.state::<desktop_http::DesktopHttp>().cancel_all();
                }
                return;
            }
            if payload.event() != tauri::webview::PageLoadEvent::Finished {
                return;
            }
            let config = webview.state::<AppConfig>();
            let Some(root) = &config.bundle_root else {
                return;
            };
            if let Some(target) = bundle_redirect_for(payload.url(), &config.target_url, root) {
                eprintln!(
                    "nav: server host page loaded ({}), bouncing to bundle",
                    payload.url()
                );
                if let Err(e) = webview.navigate(target) {
                    eprintln!("nav: bounce failed: {e}");
                }
            }
        })
        .setup(move |app| {
            let http = app.state::<desktop_http::DesktopHttp>();
            let api_origin = http.api_url.origin().ascii_serialization();
            // What the page may assume about the native transport. `refresh`:
            // a 401 has already been through a session refresh, so the page
            // must not run its own. `strict`: the page is the bundle, which
            // is cross-site to the API, so a server request that cannot take
            // the native route must fail rather than go out without cookies.
            // Hot-reload pages are served by the server host itself and keep
            // the webview's own networking as a fallback.
            let native_session = serde_json::json!({
                "refresh": http.refreshes_session(),
                "strict": !hot_reload,
            });
            // The scheme the sign-in asks the server to come back on.
            let sign_in_scheme = app.state::<AppConfig>().schemes.last().cloned();
            let mut window = WebviewWindowBuilder::new(app, "main", initial_webview)
                .initialization_script(format!(
                    "Object.defineProperty(window, '__PIDASH_NATIVE_HTTP__', {{ value: {} }});\
                     Object.defineProperty(window, '__PIDASH_NATIVE_SESSION__', {{ value: Object.freeze({}) }});\
                     Object.defineProperty(window, '__PIDASH_SIGN_IN_SCHEME__', {{ value: {} }});",
                    serde_json::to_string(&api_origin)?,
                    native_session,
                    serde_json::to_string(&sign_in_scheme)?
                ))
                .title(&app_name)
                .inner_size(1400.0, 900.0)
                .min_inner_size(800.0, 600.0)
                .resizable(true)
                // PIDESKAPP-87: Tauri's native handler replaces the webview
                // drop target on Windows, so the shared UI's HTML5 drag and
                // drop (board cards, reorder, file drops) never reaches the
                // page. Nothing consumes Tauri's own drag events.
                .disable_drag_drop_handler();
            #[cfg(any(target_os = "linux", target_os = "windows"))]
            {
                // PIDESKAPP-51: the numpad-plus accelerator can never fire
                // (muda collapses NumpadAdd onto the main-row `+`), so the
                // script asks Rust to zoom in when the physical numpad
                // key arrives. See the const.
                window = window.initialization_script(ZOOM_FIX);
            }
            #[cfg(target_os = "linux")]
            {
                // PIDESKAPP-52: WebKitGTK leaves undo/redo to the embedder;
                // the script drives them for plain fields. See the const.
                window = window.initialization_script(LINUX_EDIT_FIX);
            }
            let open_app = app.handle().clone();
            window = window.on_new_window(move |url, _features| {
                let config = open_app.state::<AppConfig>();
                match browser_url_for_new_window(
                    &url,
                    config.bundle_root.as_ref(),
                    &config.web_base,
                ) {
                    Some(target) => {
                        if let Err(e) = open_app.opener().open_url(target.as_str(), None::<&str>) {
                            eprintln!("new-window: opening {target} in the browser failed: {e}");
                        }
                    }
                    None => eprintln!("new-window: refused {url}"),
                }
                // Never a second in-app window: the request is either handed
                // to the browser or dropped.
                NewWindowResponse::Deny
            });
            if !hot_reload {
                let bounce_app = app.handle().clone();
                window = window.on_navigation(move |url| {
                    let config = bounce_app.state::<AppConfig>();
                    let Some(root) = &config.bundle_root else {
                        return true;
                    };
                    let Some(target) = bundle_redirect_for(url, &config.target_url, root) else {
                        return true;
                    };
                    eprintln!("nav: blocked server host navigation to {url}, bouncing to bundle");
                    let app = bounce_app.clone();
                    // Deferred: navigating from inside the policy callback
                    // would re-enter the webview mid-decision.
                    tauri::async_runtime::spawn(async move {
                        if let Some(w) = app.get_webview_window("main")
                            && let Err(e) = w.navigate(target)
                        {
                            eprintln!("nav: bounce failed: {e}");
                        }
                    });
                    false
                });
            }
            window.build()?;

            // View menu: browser-style zoom shortcuts. The Tauri webview
            // doesn't bind these by default, so we register them as menu
            // accelerators. muda's accelerator parser has no `Plus` token
            // (it would silently bind the `P` key); the numpad `+` would
            // be spelled `NumpadPlus` — but no accelerator can express it:
            // muda collapses `NumpadAdd` onto the main-row `+` key, so the
            // physical numpad stroke never matches (PIDESKAPP-51).
            // Numpad-plus zoom is handled by the `zoom_fix.js`
            // initialization script (see ZOOM_FIX) instead. The
            // main-row alternates are Linux/Windows only — on macOS,
            // `Cmd+=` is the conventional shortcut and the duplicate
            // would visibly clutter the menubar.
            let zoom_in = MenuItemBuilder::with_id("zoom_in", "Zoom In")
                .accelerator("CmdOrCtrl+=")
                .build(app)?;
            let zoom_out = MenuItemBuilder::with_id("zoom_out", "Zoom Out")
                .accelerator("CmdOrCtrl+-")
                .build(app)?;
            let zoom_reset = MenuItemBuilder::with_id("zoom_reset", "Actual Size")
                .accelerator("CmdOrCtrl+0")
                .build(app)?;
            #[cfg(not(target_os = "macos"))]
            let zoom_in_shift = MenuItemBuilder::with_id("zoom_in", "Zoom In")
                .accelerator("CmdOrCtrl+Shift+=")
                .build(app)?;

            let view = {
                let b = SubmenuBuilder::new(app, "View").items(&[&zoom_in, &zoom_out, &zoom_reset]);
                #[cfg(not(target_os = "macos"))]
                let b = b.items(&[&zoom_in_shift]);
                b.build()?
            };
            let menu = MenuBuilder::new(app).items(&[&view]).build()?;
            app.set_menu(menu)?;

            let tray_show = MenuItemBuilder::with_id("tray_show", format!("Show {app_name}")).build(app)?;
            let tray_quit = MenuItemBuilder::with_id("tray_quit", format!("Quit {app_name}")).build(app)?;
            let tray_menu = MenuBuilder::new(app)
                .items(&[&tray_show])
                .separator()
                .items(&[&tray_quit])
                .build()?;
            let mut tray_builder = TrayIconBuilder::with_id("main")
                .tooltip(&app_name)
                .menu(&tray_menu)
                .show_menu_on_left_click(false)
                .on_menu_event(|app, event| match event.id().as_ref() {
                    "tray_show" => show_main_window(app),
                    "tray_quit" => app.exit(0),
                    _ => {}
                })
                .on_tray_icon_event(|tray, event| {
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        ..
                    } = event
                    {
                        show_main_window(tray.app_handle());
                    }
                });
            if let Some(icon) = app.default_window_icon().cloned() {
                tray_builder = tray_builder.icon(icon);
            }
            tray_builder.build(app)?;

            app.on_menu_event(|app, event| {
                // Zoom-in goes through step_zoom_up (shared with the zoom_in
                // command) so the menu and the numpad fix can't desync.
                if event.id().as_ref() == "zoom_in" {
                    if let Err(e) = step_zoom_up(app) {
                        eprintln!("set_zoom failed: {e}");
                    }
                    return;
                }
                let Some(window) = app.get_webview_window("main") else {
                    return;
                };
                let state = app.state::<ZoomState>();
                // Recover from a poisoned mutex rather than crashing every
                // future menu click — the inner f64 is independently valid.
                let mut zoom = state.0.lock().unwrap_or_else(|e| e.into_inner());
                *zoom = match event.id().as_ref() {
                    "zoom_out" => (*zoom - ZOOM_STEP).max(ZOOM_MIN),
                    "zoom_reset" => 1.0,
                    _ => return,
                };
                if let Err(e) = window.set_zoom(*zoom) {
                    eprintln!("set_zoom failed: {e}");
                }
            });

            // On Linux/Windows the OS routes `opendash://` and `pidash://` by launching a
            // new app instance; the bundler registers the scheme at install
            // time, but for dev builds and re-installs we also register at
            // runtime. macOS reads the scheme from `Info.plist` and routes
            // without a re-launch.
            //
            // A Microsoft Store (MSIX) install declares the scheme in its
            // package manifest instead. Registering at runtime there would
            // write this version's WindowsApps path into HKCU, which goes
            // stale on the next Store update and outlives an uninstall.
            #[cfg(any(target_os = "linux", target_os = "windows"))]
            if !std::env::current_exe().is_ok_and(|exe| is_msix_install(&exe)) {
                for scheme in &app.state::<AppConfig>().schemes {
                    if let Err(e) = app.deep_link().register(scheme.as_str()) {
                        eprintln!("deep-link: register {scheme} failed: {e}");
                    }
                }
            }
            let handle = app.handle().clone();
            app.deep_link().on_open_url(move |event| {
                for url in event.urls() {
                    handle_deep_link(&handle, url.as_str());
                }
            });
            // On Linux/Windows a first-launch URL arrives on argv and is
            // stored by the deep-link plugin during plugin init, before the
            // `on_open_url` listener above is registered, so the emitted
            // event is missed. Read the stored launch URL here; the main
            // window exists by this point. macOS delivers via
            // `RunEvent::Opened` after setup, so skip there to avoid
            // handling the same link twice.
            #[cfg(any(target_os = "linux", target_os = "windows"))]
            match app.deep_link().get_current() {
                Ok(Some(urls)) => {
                    let launch_handle = app.handle().clone();
                    for url in urls {
                        handle_deep_link(&launch_handle, url.as_str());
                    }
                }
                Ok(None) => {}
                Err(e) => eprintln!("deep-link: get_current failed: {e}"),
            }

            // Background updater checks. Spawned (not awaited) so launch isn't
            // blocked by network — if a new version is available the dialog
            // appears moments after the window opens. The daily check only
            // surfaces the sidebar update button (see `updates`).
            if updater_enabled {
                tauri::async_runtime::spawn(updates::prompt_at_launch(app.handle().clone()));
                tauri::async_runtime::spawn(updates::run_daily_checks(app.handle().clone()));
            }

            // Launching the app installs and starts nothing: the CLI and its
            // service are set up only from the consent screen (design §4.7).

            Ok(())
        })
        // The daemon is the computer's, not the app's: closing the app
        // leaves it and its runners running (design §4.1).
        .build(context)?
        .run(|_app, _event| {});

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn default_config() -> serde_json::Value {
        serde_json::from_str(include_str!("../tauri.conf.json")).unwrap()
    }

    fn schemes_of(config: serde_json::Value) -> Result<Vec<String>, String> {
        deep_link_schemes(&serde_json::from_value(config).unwrap())
    }

    #[test]
    fn sign_in_callback_is_accepted_on_both_schemes() {
        let schemes = schemes_of(default_config()).unwrap();
        for url in [
            "opendash://auth/callback?code=a&state=b",
            "pidash://auth/callback?code=a&state=b",
        ] {
            assert!(
                is_auth_callback(&Url::parse(url).unwrap(), &schemes),
                "{url}"
            );
        }
        for url in [
            "other://auth/callback?code=a",
            "opendash://callback?code=a",
            "opendash://auth/other",
            "opendash-test://auth/callback?code=a",
            "https://auth/callback",
        ] {
            assert!(
                !is_auth_callback(&Url::parse(url).unwrap(), &schemes),
                "{url}"
            );
        }
    }

    #[test]
    fn default_build_registers_both_schemes_and_asks_for_opendash() {
        let schemes = schemes_of(default_config()).unwrap();
        assert_eq!(schemes, ["pidash", "opendash"]);
        assert_eq!(schemes.last().unwrap(), "opendash");
    }

    #[test]
    fn a_build_with_its_own_scheme_ignores_the_released_apps_callback() {
        let mut config = default_config();
        config["plugins"]["deep-link"]["desktop"]["schemes"] = serde_json::json!(["opendash-test"]);
        let schemes = schemes_of(config).unwrap();
        assert_eq!(schemes, ["opendash-test"]);
        let accepts = |url: &str| is_auth_callback(&Url::parse(url).unwrap(), &schemes);
        assert!(accepts("opendash-test://auth/callback?code=a&state=b"));
        assert!(!accepts("opendash://auth/callback?code=a&state=b"));
        assert!(!accepts("pidash://auth/callback?code=a&state=b"));
    }

    #[test]
    fn schemes_are_read_from_a_list_of_protocols_too() {
        let mut config = default_config();
        config["plugins"]["deep-link"]["desktop"] =
            serde_json::json!([{ "schemes": ["one"] }, { "schemes": ["two"] }]);
        assert_eq!(schemes_of(config).unwrap(), ["one", "two"]);
    }

    #[test]
    fn only_the_latest_sign_in_attempt_may_use_the_window() {
        let attempts = SignInAttempts::default();
        let first = attempts.begin();
        assert!(attempts.is_latest(first));
        let second = attempts.begin();
        assert!(!attempts.is_latest(first));
        assert!(attempts.is_latest(second));
    }

    #[test]
    fn a_build_without_callback_schemes_is_refused() {
        let mut config = default_config();
        config["plugins"]["deep-link"]["desktop"]["schemes"] = serde_json::json!([]);
        assert!(schemes_of(config).is_err());
    }

    #[test]
    fn msix_installs_are_detected_by_their_package_directory() {
        use std::path::Path;
        // Windows paths split on `\` only on Windows; `/` is a separator on
        // every platform, so these cases run in CI on any host.
        assert!(is_msix_install(Path::new(
            "C:/Program Files/WindowsApps/AIRepublic.PiDash_0.3.1.0_x64__acjt9zndhe44g/pi-dash-desktop.exe"
        )));
        assert!(is_msix_install(Path::new(
            "C:/Program Files/windowsapps/AIRepublic.PiDash_0.3.1.0_x64__acjt9zndhe44g/pi-dash-desktop.exe"
        )));
        assert!(!is_msix_install(Path::new(
            "C:/Users/me/AppData/Local/Pi Dash/pi-dash-desktop.exe"
        )));
        assert!(!is_msix_install(Path::new(
            "/opt/WindowsAppsBackup/pi-dash-desktop"
        )));
    }

    #[test]
    fn bundled_dev_api_base_matches_the_origin_dev_prep_bakes() {
        // dev-prep.sh bakes this default into the SPA when VITE_API_BASE_URL
        // is unset, whatever PI_DASH_URL says; the two must not drift apart.
        assert!(
            include_str!("../../scripts/dev-prep.sh").contains(&format!(
                "API_BASE=\"${{VITE_API_BASE_URL:-{DEV_API_BASE}}}\""
            )),
            "dev-prep.sh no longer defaults API_BASE to {DEV_API_BASE}"
        );
        let target = "https://pidash.example.com";
        assert_eq!(api_base_for(None, target, true), DEV_API_BASE);
        assert_eq!(api_base_for(Some(""), target, true), DEV_API_BASE);
        assert_eq!(
            api_base_for(Some("https://api.example.com"), target, true),
            "https://api.example.com"
        );
        // Hot-reload and release keep following the server target.
        assert_eq!(api_base_for(None, target, false), target);
    }

    #[test]
    fn main_window_disables_tauri_drag_drop_handler() {
        // PIDESKAPP-87: Tauri's native handler replaces the WebView2 drop
        // target on Windows, so HTML5 drag and drop never reaches the page.
        // The window is built only in `setup`, so the builder call is the
        // fix. The needle is concatenated so this test's own source does
        // not satisfy the assertion.
        let needle = concat!(".disable_drag_drop", "_handler()");
        let source = include_str!("main.rs");
        assert!(
            source.contains(needle),
            "main window builder must call {needle}: the shared web UI drags \
             board cards and drops files through HTML5 drag and drop"
        );
    }

    #[test]
    fn baked_api_base_mismatch_compares_origins() {
        let api = Url::parse("http://localhost:8000").unwrap();
        assert_eq!(baked_api_base_mismatch(None, &api), None);
        assert_eq!(
            baked_api_base_mismatch(Some("http://localhost:8000/"), &api),
            None
        );
        assert_eq!(
            baked_api_base_mismatch(Some("https://pidash.example.com"), &api),
            Some("https://pidash.example.com")
        );
    }

    fn server() -> Url {
        Url::parse("https://pidash.example.com").unwrap()
    }
    fn root() -> Url {
        Url::parse("tauri://localhost").unwrap()
    }

    fn web() -> Url {
        Url::parse("https://pidash.airepublic.com").unwrap()
    }
    fn new_window(url: &str, bundle_root: &str) -> Option<String> {
        let root = Url::parse(bundle_root).unwrap();
        browser_url_for_new_window(&Url::parse(url).unwrap(), Some(&root), &web()).map(String::from)
    }

    #[test]
    fn open_in_new_tab_on_an_in_app_path_goes_to_the_hosted_web_app() {
        // `window.open("/acme/browse/PROJ-12/", "_blank")` as the webview
        // resolves it on macOS/Linux and on Windows.
        for (url, bundle_root) in [
            (
                "tauri://localhost/acme/browse/PROJ-12/",
                "tauri://localhost",
            ),
            (
                "http://tauri.localhost/acme/browse/PROJ-12/",
                "http://tauri.localhost",
            ),
        ] {
            assert_eq!(
                new_window(url, bundle_root).as_deref(),
                Some("https://pidash.airepublic.com/acme/browse/PROJ-12/"),
                "{url}"
            );
        }
    }

    #[test]
    fn new_window_in_app_path_keeps_query_and_fragment() {
        assert_eq!(
            new_window(
                "tauri://localhost/acme/projects/p1/cycles/c1?peek=1#comment",
                "tauri://localhost"
            )
            .as_deref(),
            Some("https://pidash.airepublic.com/acme/projects/p1/cycles/c1?peek=1#comment")
        );
    }

    #[test]
    fn new_window_external_links_open_unchanged() {
        for u in [
            "https://example.com/docs?a=1#b",
            "http://intranet.example/wiki",
        ] {
            assert_eq!(
                new_window(u, "tauri://localhost").as_deref(),
                Some(u),
                "{u}"
            );
            assert_eq!(
                new_window(u, "http://tauri.localhost").as_deref(),
                Some(u),
                "{u}"
            );
        }
    }

    #[test]
    fn new_window_refuses_non_web_schemes() {
        for u in [
            "file:///etc/passwd",
            "javascript:alert(1)",
            "mailto:sales@example.com",
            "tauri://elsewhere/x",
            // The web flows reserve `about:blank` / "" synchronously, then
            // steer the tab after an await. The shell never creates a second
            // window, so a blank reservation is always refused (PIDESKAPP-186).
            "about:blank",
        ] {
            assert_eq!(new_window(u, "tauri://localhost"), None, "{u}");
        }
    }

    #[test]
    fn open_in_browser_allows_web_and_contact_schemes() {
        for scheme in ["http", "https", "mailto", "tel"] {
            assert!(open_in_browser_scheme_allowed(scheme), "{scheme}");
        }
    }

    #[test]
    fn open_in_browser_refuses_everything_else() {
        for scheme in [
            "file",
            "javascript",
            "data",
            "pidash",
            "tauri",
            "about",
            "blob",
            "",
        ] {
            assert!(!open_in_browser_scheme_allowed(scheme), "{scheme}");
        }
    }

    #[test]
    fn new_window_in_hot_reload_mode_opens_the_server_url_as_is() {
        // No bundle: the webview is already on the server host.
        let url = Url::parse("http://localhost:3000/acme/browse/PROJ-12/").unwrap();
        assert_eq!(browser_url_for_new_window(&url, None, &web()), Some(url));
    }

    #[test]
    fn new_window_in_app_path_is_refused_when_the_web_base_is_not_http() {
        let root = Url::parse("tauri://localhost").unwrap();
        let url = Url::parse("tauri://localhost/acme/").unwrap();
        assert_eq!(browser_url_for_new_window(&url, Some(&root), &root), None);
    }

    #[test]
    fn api_paths_on_server_host_pass_through() {
        let url =
            Url::parse("https://pidash.example.com/api/auth/desktop-exchange/?code=x&state=y")
                .unwrap();
        assert_eq!(bundle_redirect_for(&url, &server(), &root()), None);
    }

    // The session sign-out view lives outside `/api/`, so a form POST to it
    // is bounced like any other server-host page and never reaches the
    // server. The web layer signs out over the native API transport instead.
    #[test]
    fn sign_out_form_navigation_bounces_to_bundle() {
        let url = Url::parse("https://pidash.example.com/auth/sign-out/").unwrap();
        let target = bundle_redirect_for(&url, &server(), &root()).unwrap();
        assert_eq!(target.as_str(), "tauri://localhost/auth/sign-out/");
    }

    #[test]
    fn bundle_and_foreign_origins_pass_through() {
        for u in [
            "tauri://localhost/",
            "https://login.example.com/x",
            "http://pidash.example.com/",
        ] {
            let url = Url::parse(u).unwrap();
            assert_eq!(bundle_redirect_for(&url, &server(), &root()), None, "{u}");
        }
    }

    #[test]
    fn bundle_root_is_the_dev_server_only_when_tauri_serves_from_one() {
        let dev_url = Url::parse("http://127.0.0.1:1430/").unwrap();
        assert_eq!(bundle_root_for(Some(&dev_url)), dev_url);
        assert_eq!(
            bundle_root_for(None).as_str().trim_end_matches('/'),
            BUNDLE_ORIGIN
        );
    }

    #[test]
    fn server_root_bounces_to_bundle_root() {
        let url = Url::parse("https://pidash.example.com/").unwrap();
        let target = bundle_redirect_for(&url, &server(), &root()).unwrap();
        assert_eq!(target.as_str(), "tauri://localhost/");
    }

    #[test]
    fn server_app_route_keeps_path_and_query() {
        let url = Url::parse("https://pidash.example.com/acme/projects/?x=1").unwrap();
        let target = bundle_redirect_for(&url, &server(), &root()).unwrap();
        assert_eq!(target.as_str(), "tauri://localhost/acme/projects/?x=1");
    }

    #[test]
    fn exchange_failure_redirect_lands_on_bundle_sign_in() {
        let url =
            Url::parse("https://pidash.example.com/sign-in?error=state_flow_mismatch").unwrap();
        let target = bundle_redirect_for(&url, &server(), &root()).unwrap();
        assert_eq!(
            target.as_str(),
            "tauri://localhost/sign-in?error=state_flow_mismatch"
        );
    }

    #[test]
    fn next_path_from_session_expiry_passes_through_unchanged() {
        let url = Url::parse("https://pidash.example.com/?next_path=%2Facme%2F").unwrap();
        let target = bundle_redirect_for(&url, &server(), &root()).unwrap();
        assert_eq!(target.as_str(), "tauri://localhost/?next_path=%2Facme%2F");
    }

    #[test]
    fn deep_link_error_url_is_bundle_sign_in() {
        assert_eq!(
            bundle_url(&root(), "/sign-in").as_str(),
            "tauri://localhost/sign-in"
        );
    }

    #[test]
    fn zoom_fix_catches_numpad_plus_and_routes_to_the_command() {
        // PIDESKAPP-51: the CmdOrCtrl+NumpadPlus menu accelerator can never
        // fire (muda collapses NumpadAdd onto the main-row `+`), so the
        // script catches the physical numpad key in the page and routes it
        // to the zoom_in command, which steps the shared ZoomState. The
        // script content is behaviorally covered by
        // desktop/tests/test_zoom_numpad_fix.py; these assert the
        // invariants it is built on.
        let script = ZOOM_FIX;
        assert!(!script.trim().is_empty(), "empty script");
        assert!(
            script.contains("\"keydown\"") && script.contains("addEventListener"),
            "capture-phase key handler"
        );
        assert!(
            script.contains("NumpadAdd"),
            "physical numpad key, not the main-row plus"
        );
        assert!(
            script.contains("zoom_in") && script.contains("__TAURI__"),
            "routes to the Rust command"
        );
        assert!(
            script.contains("preventDefault") && script.contains("stopPropagation"),
            "page must not apply the key again"
        );
        assert!(
            script.contains("__PIDASH_ZOOM_FIX__"),
            "idempotency guard against double registration"
        );
        assert!(
            !script.contains("NumpadSubtract"),
            "zoom-out stays out of scope"
        );
    }

    #[test]
    fn linux_edit_fix_drives_undo_redo_for_plain_fields_only() {
        // PIDESKAPP-52: the script runs on every UI navigation, drives
        // the browser's own edit commands for plain fields, and must
        // never touch other elements — Tiptap editors keep their own
        // ProseMirror history (and their own Mod+Z keymap), so anything
        // not INPUT/TEXTAREA must be ignored. The script content is
        // behaviorally covered by desktop/tests/test_linux_undo_fix.py;
        // these assert the invariants it is built on.
        let script = LINUX_EDIT_FIX;
        assert!(!script.trim().is_empty(), "empty script");
        assert!(
            script.contains("\"keydown\"") && script.contains("addEventListener"),
            "capture-phase key handler"
        );
        assert!(
            script.contains("TEXTAREA") && script.contains("INPUT"),
            "plain-field targets"
        );
        assert!(
            script.contains("\"undo\"") && script.contains("\"redo\""),
            "both directions"
        );
        assert!(
            script.contains("KeyZ") && script.contains("KeyY"),
            "Ctrl+Z / Ctrl+Shift+Z / Ctrl+Y"
        );
        assert!(
            script.contains("preventDefault") && script.contains("stopPropagation"),
            "page must not apply the key again"
        );
        assert!(
            script.contains("__PIDASH_LINUX_EDIT_FIX__"),
            "idempotency guard against double registration"
        );
    }

    #[test]
    fn marketing_routes_bounce_too() {
        for p in ["/home", "/docs", "/pricing"] {
            let url = Url::parse(&format!("https://pidash.example.com{p}")).unwrap();
            assert!(
                bundle_redirect_for(&url, &server(), &root()).is_some(),
                "{p}"
            );
        }
    }

    #[test]
    fn launch_deep_link_is_read_via_get_current_on_setup() {
        let src = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/main.rs"))
            .expect("read main.rs");
        let production = src.split("\nmod tests {").next().unwrap_or(&src);
        assert!(
            production.contains("get_current"),
            "setup never reads the launch URL via get_current"
        );
        let on_open = production
            .find("on_open_url")
            .expect("on_open_url registration missing");
        let get_cur = production
            .find("get_current")
            .expect("get_current read missing");
        assert!(
            get_cur > on_open,
            "launch URL must be read after on_open_url is registered"
        );
        let build = production
            .find("window.build()")
            .expect("main window build missing");
        assert!(
            build < get_cur,
            "launch URL must be handled after the main window exists"
        );
        let window = get_cur.saturating_sub(600);
        let gate = &production[window..get_cur];
        assert!(
            gate.contains("target_os") && gate.contains("linux") && gate.contains("windows"),
            "launch URL read must be gated to Linux/Windows, got: {gate:?}"
        );
        let tail = &production[get_cur..(get_cur + 800).min(production.len())];
        assert!(
            tail.contains("handle_deep_link"),
            "launch URLs must be passed to handle_deep_link"
        );
    }

    #[test]
    fn storage_connect_sources_defaults_to_the_api_upload_path() {
        let api = Url::parse("https://api.example.com").unwrap();
        assert_eq!(
            storage_connect_sources(&api, None).unwrap(),
            vec![
                "https://api.example.com/uploads".to_string(),
                "https://api.example.com/uploads/".to_string(),
            ]
        );
        assert_eq!(
            storage_connect_sources(&api, Some("")).unwrap(),
            vec![
                "https://api.example.com/uploads".to_string(),
                "https://api.example.com/uploads/".to_string(),
            ]
        );
    }

    #[test]
    fn storage_connect_sources_uses_the_configured_upload_hosts() {
        let api = Url::parse("https://apipidash.airepublic.com").unwrap();
        assert_eq!(
            storage_connect_sources(&api, Some("https://*.amazonaws.com")).unwrap(),
            vec!["https://*.amazonaws.com".to_string()]
        );
        assert_eq!(
            storage_connect_sources(
                &api,
                Some("https://storage.example.com https://cdn.example.com")
            )
            .unwrap(),
            vec![
                "https://storage.example.com".to_string(),
                "https://cdn.example.com".to_string(),
            ]
        );
    }

    #[test]
    fn storage_connect_sources_rejects_anything_that_re_opens_the_api() {
        let api = Url::parse("https://api.example.com").unwrap();
        for bad in [
            "https://api.example.com/api/users/me/",
            "https://api.example.com/auth/login/",
            "https://api.example.com",
            "https://*.example.com",
            "not-a-url",
            "file:///etc/passwd",
        ] {
            assert!(storage_connect_sources(&api, Some(bad)).is_err(), "{bad}");
        }
    }

    #[test]
    fn storage_connect_sources_allows_path_limited_api_like_hosts() {
        let api = Url::parse("https://apipidash.airepublic.com").unwrap();
        // The API host itself is allowed when it does not cover /api/ or /auth/.
        // /uploads is the default storage proxy on the API origin.
        assert!(
            storage_connect_sources(&api, Some("https://apipidash.airepublic.com/uploads")).is_ok()
        );
    }
}

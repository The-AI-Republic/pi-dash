//! `pidash auth login` — RFC 8628 device-code flow client.
//!
//! Walks the user through the standard device-code dance:
//!
//! 1. `POST /api/v1/auth/device/start/` — get `user_code` + `device_code`.
//! 2. Show `user_code` + verification URI; try to open the URL in a
//!    browser as a convenience. The URI must be on the cloud's own origin
//!    (the sign-in stops otherwise), and the browser gets the bare page:
//!    the user types the code, which never travels in a launched URL.
//! 3. Poll `POST /api/v1/auth/device/token/` at the cloud-specified
//!    interval until the user approves in the browser, hits a terminal
//!    error, or the grant expires.
//! 4. Exchange the returned `APIToken` for the workspace's dev-machine
//!    token and store it in `config.toml`: as the default workspace
//!    (`[cli].token`), or, with `--workspace`, next to the workspaces
//!    already signed in (`[[cli.workspaces]]`).
//!
//! The cloud to talk to comes from `--url`, else this host's existing
//! `[daemon].cloud_url`, else [`crate::DEFAULT_CLOUD_URL`] — never from a
//! prompt, so the release installer can run straight into step 1.
//!
//! After a successful login we simply confirm the account/workspace and
//! point the user at the cloud URL. Registering a runner is a separate,
//! explicit step (`pidash runner add`).

use anyhow::{Context, Result};
use clap::Args as ClapArgs;
use serde::Deserialize;
use std::io::{IsTerminal, Write};
use std::time::Duration;

use crate::cli::runner_ops;
use crate::config::file;
use crate::opendash_agent::api::{
    EngineSignInState, IssuedOpenDashAgentCredential, OpenDashAgentApi,
};
use crate::util::paths::Paths;

#[derive(Debug, ClapArgs)]
pub struct Args {
    /// Open Dash cloud base URL (e.g. `https://pidash.example.com`).
    /// Only needed for a self-hosted instance. Omitted, we reuse this
    /// host's existing `[daemon].cloud_url` if it has one, and otherwise
    /// fall back to the hosted cloud (`DEFAULT_CLOUD_URL`).
    #[arg(long)]
    pub url: Option<String>,

    /// Don't try to open the verification URL in a browser.
    #[arg(long)]
    pub no_browser: bool,

    /// Re-enroll this host against a different cloud, overwriting the
    /// existing `[daemon].cloud_url`. Without this, login refuses to
    /// rebind a host that's already enrolled with another cloud.
    #[arg(long)]
    pub force: bool,

    /// Sign in this workspace, next to the ones this computer already
    /// serves. One daemon hosts runners of several workspaces, each with
    /// its own token; without this flag, login refreshes the default
    /// workspace.
    #[arg(long)]
    pub workspace: Option<String>,

    /// Internal: finish a device-code grant that has *already* been approved,
    /// rather than starting one and asking the user to type a code.
    ///
    /// The Open Dash desktop app uses this. It is signed in already, so it can
    /// start the grant and approve it with its own session
    /// (`POST /api/v1/auth/device/approve/`), then hand the device code here.
    /// Everything after the exchange — the machine token, the workspace
    /// binding, the config file — stays here rather than being reimplemented
    /// in the app.
    ///
    /// The code is read from **stdin**, never taken as an argument: once
    /// approved it is a bearer credential (the token endpoint asks for nothing
    /// else), and argv is visible to other local processes.
    #[arg(long, hide = true)]
    pub device_code_stdin: bool,

    /// Sign in only the Open Dash Agent (design §4.3): renew its 14-day
    /// credential without touching the daemon's, or add the engine to an
    /// install that signed in before it existed. Needs this computer to be
    /// signed in already (the credential is bound to its machine token).
    /// With `--device-code-stdin`, redeems an engine grant the desktop app
    /// approved.
    #[arg(long)]
    pub engine: bool,
}

#[derive(Debug, Deserialize)]
struct StartResponse {
    device_code: String,
    user_code: String,
    verification_uri: String,
    expires_in: u64,
    interval: u64,
}

#[derive(Debug, Deserialize)]
struct TokenSuccess {
    access_token: String,
    #[serde(default)]
    user_email: Option<String>,
    /// Issued with the daemon credential when the instance can serve the
    /// Open Dash Agent (design §4.3).
    #[serde(default)]
    engine_credential: Option<IssuedOpenDashAgentCredential>,
    #[serde(
        default,
        deserialize_with = "crate::opendash_agent::api::lenient_sign_in_state"
    )]
    engine_sign_in_state: Option<EngineSignInState>,
    // The server also returns `workspace_slug` here (the workspace the
    // approve step auto-picked), but the CLI deliberately ignores it
    // and re-resolves via `GET /api/v1/auth/workspaces/` so multi-
    // workspace users can pick rather than silently inheriting the
    // server's auto-pick.
}

#[derive(Debug, Deserialize)]
struct MachineTokenResponse {
    machine_token: String,
    workspace_slug: String,
    /// The surviving dev-machine id resolved by the server (may differ from
    /// the freshly minted local id when hardware-ID matching reused an
    /// existing record).
    #[serde(default)]
    dev_machine_id: Option<uuid::Uuid>,
    /// The engine credential, when the server issues it with the machine
    /// token rather than with the device token.
    #[serde(default)]
    engine_credential: Option<IssuedOpenDashAgentCredential>,
    #[serde(
        default,
        deserialize_with = "crate::opendash_agent::api::lenient_sign_in_state"
    )]
    engine_sign_in_state: Option<EngineSignInState>,
}

#[derive(Debug, Deserialize)]
struct TokenError {
    error: String,
}

pub async fn run(args: Args, paths: &Paths) -> Result<()> {
    // Signing in replaces keychain items the keychain can never return:
    // the ones this sign-in stores a new value for. Other credentials'
    // broken items are kept as they are.
    use crate::config::secrets::{ForgetScope, ITEM_ENGINE_CREDENTIAL, forget_unreadable};
    let scope = if args.engine {
        vec![ITEM_ENGINE_CREDENTIAL.to_string()]
    } else {
        Vec::new()
    };
    let _forget = forget_unreadable(paths, ForgetScope::Items(scope));
    if args.engine {
        return engine_login(&args, paths).await;
    }
    let outcome = login_and_bind_workspace(&args, paths).await?;

    println!();
    println!("Start using Open Dash at {}", outcome.cloud_url);
    Ok(())
}

pub async fn run_auth_only(args: Args, paths: &Paths) -> Result<()> {
    let _forget = crate::config::secrets::forget_unreadable(
        paths,
        crate::config::secrets::ForgetScope::Items(Vec::new()),
    );
    login_and_bind_workspace(&args, paths).await.map(|_| ())
}

struct LoginOutcome {
    cloud_url: String,
}

async fn login_and_bind_workspace(args: &Args, paths: &Paths) -> Result<LoginOutcome> {
    let (cloud_url, source) = resolve_cloud_url(args, paths)?;
    crate::cli::connect::validate_cloud_url(&cloud_url)?;
    // Refuse another cloud (without `--force`) before anything else, so a
    // refused sign-in never signs the current account out (§6.4).
    runner_ops::check_cloud_binding(paths, &cloud_url, args.force)?;

    // Only worth saying when we chose for them. If they passed `--url` or
    // this host is already enrolled, repeating the URL back is noise.
    if source == CloudUrlSource::Default {
        println!();
        println!("Connecting to Open Dash at {cloud_url}");
        println!("(Self-hosted? Cancel and run `opendash auth login --url <YOUR-URL>` instead.)");
    }

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()
        .context("building HTTP client")?;

    let device_code = if args.device_code_stdin {
        Some(read_device_code(std::io::stdin().lock())?)
    } else {
        None
    };
    let start = match device_code {
        // Pre-approved by the desktop app: nothing to show and nobody to ask,
        // just the exchange. `expires_in` bounds the polling; the server is
        // authoritative and ends the poll with a terminal error if the grant
        // is already gone.
        Some(code) => StartResponse {
            device_code: code,
            user_code: String::new(),
            verification_uri: format!("{cloud_url}/auth/device/"),
            expires_in: 300,
            interval: 1,
        },
        None => {
            let start = start_device_code(&client, &cloud_url).await?;
            hand_off_to_browser(&cloud_url, &start, args.no_browser)?;
            start
        }
    };

    let token = poll_for_token(&client, &cloud_url, &start).await?;

    println!();
    if let Some(email) = token.user_email.as_deref() {
        println!("✓ Logged in as {email}.");
    } else {
        println!("✓ Logged in.");
    }

    // Account switch (desktop_unified_signin §6.4): this computer is signed
    // in (or was) as another account. The old account is signed out first
    // (on its own cloud), its machine identity parked, and the new
    // account's own identity restored (or the machine id cleared so a new
    // one is minted). Runs before the cloud bind, so the old account's
    // revokes reach its own cloud; the restore runs after the bind, so the
    // new identity is keyed by the sign-in's cloud.
    let incoming_user_id = fetch_user_id(&client, &cloud_url, &token.access_token).await;
    let mut switched = false;
    let mut switch_restore_account: Option<super::switch::SwitchAccount> = None;
    if let Ok(cfg) = file::load_config(paths) {
        let stored_cloud = cfg.daemon.cloud_url.clone();
        match super::switch::plan_switch(
            &cfg,
            &cloud_url,
            token.user_email.as_deref(),
            incoming_user_id.as_deref(),
        ) {
            super::switch::SwitchPlan::None => {}
            super::switch::SwitchPlan::Switch {
                previous,
                incoming,
                signed_in,
            } => {
                let active = super::switch::count_active_runs(paths).await;
                if !super::switch::confirm_switch(
                    previous.email.as_deref(),
                    incoming.email.as_deref(),
                    active,
                ) {
                    anyhow::bail!(
                        "sign-in cancelled; this computer is still signed in as the previous account"
                    );
                }
                // Park: sign the old account out first when it holds live
                // credentials (revokes them on its own cloud; its
                // `signed_out` event is recorded), then move its machine
                // identity to the parked store, keyed by that cloud.
                if signed_in {
                    sign_out_previous(paths).await?;
                }
                if active > 0 {
                    println!(
                        "  {active} in-flight task(s) end as failed; the account can retry them by hand."
                    );
                }
                super::switch::park_identity(paths, &stored_cloud, &previous)
                    .context("parking the previous account's machine identity")?;
                switched = true;
                switch_restore_account = Some(incoming);
            }
        }
    }

    // Make sure `config.toml` exists and is bound to this cloud (the
    // mismatch was refused up front; `--force` rebinds here, after the
    // old cloud's account was signed out above) so the dev-machine id can
    // be persisted. Only after approval, so an aborted
    // login on a fresh host leaves no config behind (bare `pidash` then
    // still drops into login).
    runner_ops::bind_cloud(paths, &cloud_url, args.force)
        .context("binding config.toml to the cloud")?;

    if let Some(incoming) = switch_restore_account.take() {
        super::switch::restore_or_clear_identity(paths, &cloud_url, &incoming)
            .context("restoring the new account's machine identity")?;
    }

    // One daemon serves several workspaces (design §4.9). `--workspace`
    // adds that workspace next to the ones already signed in; without it
    // the login refreshes the default workspace (auto-picked when the
    // account has one membership, the stored one when still valid, else
    // a prompt). The short-lived bridge APIToken is never persisted: it is
    // exchanged for the workspace's dev-machine token below.
    let explicit_workspace = args
        .workspace
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let workspace_slug =
        choose_workspace(paths, &cloud_url, &token.access_token, explicit_workspace).await?;
    // A login that mints the machine id creates a new machine on the
    // server: the case where it may replace an old one (design §4.10).
    let minted_machine_id = file::load_config(paths)
        .map(|c| c.daemon.dev_machine_id.is_none())
        .unwrap_or(true);
    let dev_machine_id =
        runner_ops::ensure_dev_machine_id(paths).context("ensuring local dev-machine identity")?;
    let host_label = crate::util::hostname::default_hostname();
    let machine_token = exchange_for_machine_token(
        &client,
        &cloud_url,
        &token.access_token,
        &workspace_slug,
        &dev_machine_id,
        &host_label,
    )
    .await?;
    // Save the surviving dev-machine id the server returned (may differ from
    // the local id when hardware-ID resolution reused or merged records).
    let effective_dev_machine_id = machine_token.dev_machine_id.unwrap_or(dev_machine_id);
    if effective_dev_machine_id != dev_machine_id {
        runner_ops::set_dev_machine_id(paths, effective_dev_machine_id)
            .context("persisting surviving dev-machine identity")?;
    }
    // This workspace's own item is replaced (or, when it becomes the
    // default, superseded) by this write, so a broken copy of it may go.
    let _forget_own = crate::config::secrets::forget_unreadable(
        paths,
        crate::config::secrets::ForgetScope::Items(crate::config::secrets::ForgetScope::workspace(
            &machine_token.workspace_slug,
            false,
        )),
    );
    // The engine credential arrives with this sign-in when the instance
    // can serve the engine (design §4.3): on the device token or the
    // machine-token exchange.
    let engine_credential = machine_token
        .engine_credential
        .clone()
        .or(token.engine_credential.clone());
    let engine_state = machine_token
        .engine_sign_in_state
        .or(token.engine_sign_in_state)
        .unwrap_or(EngineSignInState::Active);
    let user_id = fetch_user_id(&client, &cloud_url, &machine_token.machine_token)
        .await
        .or(incoming_user_id);
    // The credentials, the account and the `signed_in` event in one write
    // (design §6.1).
    let cfg = runner_ops::store_sign_in(
        paths,
        &runner_ops::SignIn {
            cloud_url: &cloud_url,
            slug: &machine_token.workspace_slug,
            token: &machine_token.machine_token,
            as_default: explicit_workspace.is_none(),
            force: args.force,
            engine: engine_credential.as_ref().map(|c| (c, engine_state)),
            email: token.user_email.as_deref(),
            user_id: user_id.as_deref(),
        },
    )
    .context("writing dev-machine token to config.toml")?;
    match &engine_credential {
        Some(credential) => println!(
            "  Built-in engine: signed in{}",
            until(credential.expires_at)
        ),
        None => println!(
            "  Built-in engine: not signed in by this server (`opendash login --engine` later)"
        ),
    }
    println!("  Workspace: {}", machine_token.workspace_slug);
    let signed_in = cfg
        .cli
        .as_ref()
        .map(|c| c.workspace_slugs())
        .unwrap_or_default();
    if signed_in.len() > 1 {
        println!("  Workspaces on this computer: {}", signed_in.join(", "));
    }
    report_credentials_store(paths);

    // A running daemon picks the new or refreshed token up without a
    // restart. Best-effort: no daemon, or an older one, just means the
    // token is used from the next start. An account switch changed the
    // daemon's identity, which needs a restart (design §6.4 step 4).
    if switched {
        let outcome = crate::service::reload::restart_and_verify(paths).await;
        if outcome.ok {
            println!("  Daemon restarted as this account.");
        } else {
            println!(
                "  The daemon needs a restart to serve this account: {}",
                outcome.detail.unwrap_or_else(|| outcome.summary.clone())
            );
        }
    } else {
        crate::service::reload::notify_credentials_changed(paths).await;
    }

    // "Is this <label>, last seen <date>? Replace it" (design §4.10). Only
    // for a new machine and only with someone at the terminal: the desktop
    // app's pre-approved sign-in (`--device-code-stdin`) asks in its own
    // window.
    if minted_machine_id && !args.device_code_stdin && std::io::stdin().is_terminal() {
        super::replace::offer_replace_after_login(
            &client,
            &cloud_url,
            &machine_token.machine_token,
            &effective_dev_machine_id,
        )
        .await;
    }

    // Best-effort: write the machine-level ~/.opendash/context.md now that the
    // dev-machine token and workspace binding are persisted. A failure here is
    // a note, not a login failure — the file can be refreshed later with
    // `pidash context refresh`.
    match crate::cli::context::write_machine_context_for_paths(paths).await {
        Ok(path) => println!("  Machine context: {}", path.display()),
        Err(err) => println!("  (Machine context was not written: {err})"),
    }

    Ok(LoginOutcome { cloud_url })
}

/// Sign the previous account out before a switch (§6.4). Its credentials
/// are revoked on its own cloud when that cloud answers; when it cannot be
/// reached they are forgotten locally instead (with a warning), so the
/// switch does not stop half-way with the engine already signed out.
async fn sign_out_previous(paths: &Paths) -> Result<()> {
    let remote = super::logout::run(
        super::logout::Args {
            local_only: false,
            workspace: None,
        },
        paths,
    )
    .await;
    match remote {
        Ok(()) => Ok(()),
        Err(e) if is_transport_error(&e) => {
            eprintln!(
                "warning: the previous account's cloud did not answer ({e:#}); signing it out on this computer only"
            );
            super::logout::run(
                super::logout::Args {
                    local_only: true,
                    workspace: None,
                },
                paths,
            )
            .await
            .context("signing out the previous account before the switch")
        }
        Err(e) => Err(e).context("signing out the previous account before the switch"),
    }
}

/// A network failure (no answer, timeout, TLS), as opposed to a local error.
fn is_transport_error(e: &anyhow::Error) -> bool {
    e.chain()
        .any(|c| c.downcast_ref::<reqwest::Error>().is_some())
}

/// ` (until <date>)`, or nothing when the expiry is unknown.
fn until(expires_at: Option<chrono::DateTime<chrono::Utc>>) -> String {
    expires_at
        .map(|e| format!(" (until {})", e.format("%Y-%m-%d")))
        .unwrap_or_default()
}

/// A sign-in moves plaintext credentials into the OS keychain under
/// `credentials_store = "auto"` (design §4.3), and says where they are.
fn report_credentials_store(paths: &Paths) {
    match file::migrate_credentials_store(paths) {
        Ok((_, "keychain")) => println!("  Credentials: stored in the OS keychain"),
        Ok(_) => println!(
            "  Credentials: stored in {} (0600)",
            paths.config_path().display()
        ),
        Err(e) => println!("  (Credentials stay where they were: {e:#})"),
    }
}

/// `opendash login --engine`: an engine-only device grant, redeemed with this
/// computer's machine token so the credential is bound to this machine.
async fn engine_login(args: &Args, paths: &Paths) -> Result<()> {
    let cfg = file::load_config_opt(paths)?.ok_or_else(|| {
        anyhow::anyhow!("this computer is not signed in; run `opendash auth login` first")
    })?;
    let cloud_url = match args.url.as_deref() {
        Some(u) if !crate::util::hosted_cloud::same_cloud(u, &cfg.daemon.cloud_url) => {
            anyhow::bail!(
                "this computer is signed in to {}; `--url {u}` does not match",
                cfg.daemon.cloud_url
            )
        }
        _ => cfg.daemon.cloud_url.clone(),
    };
    let machine_token = cfg
        .cli
        .as_ref()
        .and_then(|c| {
            c.workspace_tokens()
                .into_iter()
                .map(|(_, t)| t)
                .find(|t| t.starts_with("mt_"))
        })
        .ok_or_else(|| {
            anyhow::anyhow!(
                "this computer holds no daemon credential; run `opendash auth login` first (it signs in the engine too)"
            )
        })?;
    let api = OpenDashAgentApi::new(&cloud_url)?;
    let (device_code, interval, expires_in) = if args.device_code_stdin {
        (read_device_code(std::io::stdin().lock())?, 1, 300)
    } else {
        let raw = api
            .start_engine_grant()
            .await
            .map_err(|e| anyhow::anyhow!("starting the engine sign-in failed: {e}"))?;
        let start: StartResponse =
            serde_json::from_value(raw).context("parsing the device-code start response")?;
        hand_off_to_browser(&cloud_url, &start, args.no_browser)?;
        (start.device_code, start.interval, start.expires_in)
    };
    let granted = poll_engine_grant(
        &api,
        &device_code,
        &machine_token,
        Duration::from_secs(interval.max(1)),
        Duration::from_secs(expires_in + 5),
    )
    .await?;
    let credential = granted.engine_credential;
    runner_ops::store_engine_credential(
        paths,
        Some(&credential),
        granted
            .engine_sign_in_state
            .unwrap_or(EngineSignInState::Active),
    )
    .context("storing the engine credential")?;
    println!();
    println!(
        "✓ Built-in engine signed in{}.",
        until(credential.expires_at)
    );
    report_credentials_store(paths);
    crate::service::reload::notify_credentials_changed(paths).await;
    Ok(())
}

/// Redeem an engine-only grant until the user approves it, with the
/// machine token that binds the credential to this computer.
pub(crate) async fn poll_engine_grant(
    api: &OpenDashAgentApi,
    device_code: &str,
    machine_token: &str,
    interval: Duration,
    within: Duration,
) -> Result<crate::opendash_agent::api::OpenDashAgentGrantResponse> {
    use crate::opendash_agent::api::GrantPoll;
    let deadline = std::time::Instant::now() + within;
    let mut interval = interval;
    loop {
        match api.redeem_engine_grant(device_code, machine_token).await {
            Ok(GrantPoll::Granted(granted)) => return Ok(granted),
            Ok(GrantPoll::Pending) => {}
            // RFC 8628 §3.5: add 5 seconds to the interval.
            Ok(GrantPoll::SlowDown) => {
                interval = (interval + Duration::from_secs(5)).min(Duration::from_secs(30));
            }
            Err(e) => match e.reason_code() {
                Some("expired_token") => {
                    anyhow::bail!(
                        "the engine sign-in code expired — run `opendash login --engine` again"
                    )
                }
                Some("access_denied") => {
                    anyhow::bail!("the engine sign-in was denied in the browser")
                }
                _ => anyhow::bail!("the engine sign-in failed: {e}"),
            },
        }
        if std::time::Instant::now() >= deadline {
            anyhow::bail!(
                "the engine sign-in code expired before approval — run `opendash login --engine` again"
            );
        }
        print!(".");
        let _ = std::io::stdout().flush();
        tokio::time::sleep(interval).await;
    }
}

/// Where the cloud URL we're about to authenticate against came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CloudUrlSource {
    /// Explicit `--url` on this invocation.
    Flag,
    /// `[daemon].cloud_url` persisted by an earlier login or enrollment.
    Config,
    /// Nothing configured — the hosted cloud.
    Default,
}

fn resolve_cloud_url(args: &Args, paths: &Paths) -> Result<(String, CloudUrlSource)> {
    if let Some(u) = &args.url {
        return Ok((u.trim_end_matches('/').to_string(), CloudUrlSource::Flag));
    }
    if paths.config_path().exists() {
        let cfg = file::load_config(paths)?;
        if !cfg.daemon.cloud_url.is_empty() {
            return Ok((
                cfg.daemon.cloud_url.trim_end_matches('/').to_string(),
                CloudUrlSource::Config,
            ));
        }
    }
    // Fresh host, no `--url`: this is the released install one-liner's path
    // into `auth login`, and the overwhelmingly common answer is our hosted
    // cloud. Asking for it here made every hosted user type our own URL by
    // hand — and gave headless installs nothing but an error. Default, and
    // let self-hosters redirect with `--url`.
    Ok((
        crate::DEFAULT_CLOUD_URL.trim_end_matches('/').to_string(),
        CloudUrlSource::Default,
    ))
}

/// Read the pre-approved device code the desktop app pipes in for
/// `--device-code-stdin`.
fn read_device_code(mut input: impl std::io::Read) -> Result<String> {
    let mut buf = String::new();
    input
        .read_to_string(&mut buf)
        .context("reading device code from stdin")?;
    let code = buf.trim();
    if code.is_empty() {
        anyhow::bail!("--device-code-stdin was given but no device code arrived on stdin");
    }
    Ok(code.to_string())
}

async fn start_device_code(client: &reqwest::Client, cloud_url: &str) -> Result<StartResponse> {
    let url = format!("{cloud_url}/api/v1/auth/device/start/");
    let resp = client
        .post(&url)
        .json(&serde_json::json!({}))
        .send()
        .await
        .with_context(|| format!("POST {url}"))?;
    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        anyhow::bail!("device-code start failed: HTTP {status}: {body}");
    }
    resp.json::<StartResponse>()
        .await
        .context("parsing device-code start response")
}

/// Show the one-time code and the approval page, then (unless
/// `no_browser`) open that page. Both browser launch sites of a sign-in go
/// through here.
///
/// The page must be on the origin being signed in to
/// ([`bound_verification_page`]); otherwise the sign-in stops before
/// anything is shown, opened or polled. The browser gets the bare page,
/// never the code: the user types the code they see here, so a code never
/// lands in browser history, a URL handler's argv or a referrer.
fn hand_off_to_browser(cloud_url: &str, start: &StartResponse, no_browser: bool) -> Result<()> {
    let page = bound_verification_page(cloud_url, &start.verification_uri)?;
    print_user_code_block(start, &page);
    if !no_browser {
        let _ = crate::util::browser::open_url(&page);
    }
    Ok(())
}

/// The server's approval page, checked against the cloud this sign-in
/// talks to, with any query or fragment dropped.
///
/// The page must have the cloud URL's scheme, host and port, and no user
/// info. One exception: on a loopback cloud (local development, where the
/// API and the web app listen on different ports) the port may differ. A
/// page anywhere else is refused, so a misconfigured or hostile server
/// cannot send the user to approve a sign-in on another site.
fn bound_verification_page(cloud_url: &str, page: &str) -> Result<String> {
    let refuse = || {
        anyhow::anyhow!(
            "the server's sign-in page ({page}) is not on {cloud_url}; refusing to continue. \
             Check the server's public web address setting, or pass the right `--url`."
        )
    };
    let cloud = reqwest::Url::parse(cloud_url).map_err(|_| refuse())?;
    let mut page_url = reqwest::Url::parse(page).map_err(|_| refuse())?;
    let same_host = matches!(
        (cloud.host(), page_url.host()),
        (Some(a), Some(b)) if a == b
    );
    let loopback = cloud.host_str().is_some_and(is_loopback_host);
    let same_port = page_url.port_or_known_default() == cloud.port_or_known_default();
    let bound = page_url.scheme() == cloud.scheme()
        && same_host
        && (same_port || loopback)
        && page_url.username().is_empty()
        && page_url.password().is_none();
    if !bound {
        return Err(refuse());
    }
    page_url.set_query(None);
    page_url.set_fragment(None);
    Ok(page_url.into())
}

fn is_loopback_host(host: &str) -> bool {
    matches!(host, "localhost" | "127.0.0.1" | "[::1]" | "::1")
}

fn print_user_code_block(start: &StartResponse, page: &str) {
    let minutes = start.expires_in / 60;
    println!();
    println!("First, copy your one-time code:");
    println!();
    println!("    {}", start.user_code);
    println!();
    println!("Then open this URL in your browser, enter the code and approve the login:");
    println!();
    println!("    {page}");
    println!();
    println!("(Code expires in {minutes} minutes.)");
    println!();
    print!("Waiting for browser approval...");
    let _ = std::io::stdout().flush();
}

async fn poll_for_token(
    client: &reqwest::Client,
    cloud_url: &str,
    start: &StartResponse,
) -> Result<TokenSuccess> {
    let url = format!("{cloud_url}/api/v1/auth/device/token/");
    let mut interval_secs = start.interval.max(1);
    // Hard ceiling at the cloud's stated expiry, plus a small grace.
    let deadline = std::time::Instant::now() + Duration::from_secs(start.expires_in + 5);

    loop {
        if std::time::Instant::now() >= deadline {
            println!();
            anyhow::bail!("device code expired before approval — run `opendash auth login` again");
        }

        tokio::time::sleep(Duration::from_secs(interval_secs)).await;
        print!(".");
        let _ = std::io::stdout().flush();

        let resp = client
            .post(&url)
            .json(&serde_json::json!({ "device_code": start.device_code }))
            .send()
            .await
            .with_context(|| format!("POST {url}"))?;
        let status = resp.status();
        let body_text = resp.text().await.unwrap_or_default();

        if status.is_success() {
            // Not quoting the body: it holds the access token.
            return serde_json::from_str::<TokenSuccess>(&body_text).map_err(|e| {
                anyhow::anyhow!(
                    "parsing device-code token response: {}",
                    crate::opendash_agent::api::unparsable(&e)
                )
            });
        }

        // Parse the RFC 8628 error code. Anything we don't recognise is
        // surfaced as-is so the operator can decide what to do.
        let err: TokenError = serde_json::from_str(&body_text).unwrap_or(TokenError {
            error: format!("http_{}", status.as_u16()),
        });
        match err.error.as_str() {
            "authorization_pending" => {}
            "slow_down" => {
                interval_secs = (interval_secs + 5).min(30);
            }
            "expired_token" => {
                println!();
                anyhow::bail!("device code expired — run `opendash auth login` again");
            }
            "access_denied" => {
                println!();
                anyhow::bail!("login was denied in the browser");
            }
            other => {
                println!();
                anyhow::bail!("device-code poll returned {other} (HTTP {status}): {body_text}");
            }
        }
    }
}

/// Best-effort read of the signed-in user's id, for the IPC `Hello`.
async fn fetch_user_id(client: &reqwest::Client, cloud_url: &str, token: &str) -> Option<String> {
    #[derive(Deserialize)]
    struct Me {
        #[serde(default)]
        id: Option<serde_json::Value>,
    }
    let url = format!("{cloud_url}/api/v1/users/me/");
    let resp = client
        .get(&url)
        .header("X-Api-Key", token)
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let me: Me = resp.json().await.ok()?;
    match me.id? {
        serde_json::Value::String(s) => Some(s),
        other => Some(other.to_string()),
    }
}

/// Pick which workspace this login signs in. Always reaches out to the
/// cloud (even if a stored binding exists) so a stale slug from a
/// removed membership gets corrected. Writes nothing: the caller stores
/// the workspace together with its token.
///
/// Rules:
/// - 0 memberships → bail; the user must be invited first.
/// - 1 membership → silently use it (no prompt).
/// - explicit slug → validate membership and use it without prompting.
/// - ≥2 memberships without explicit slug → if the stored default is
///   still valid, keep it; else prompt the user to pick.
async fn choose_workspace(
    paths: &Paths,
    cloud_url: &str,
    api_token: &str,
    explicit_workspace: Option<&str>,
) -> Result<String> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .build()
        .context("building HTTP client for workspace list")?;
    let workspaces = fetch_workspaces(&client, cloud_url, api_token).await?;

    if workspaces.is_empty() {
        anyhow::bail!(
            "your account isn't a member of any workspace — ask an admin to invite you, then re-run `opendash auth login`"
        );
    }

    let explicit_workspace = explicit_workspace.map(str::trim).filter(|s| !s.is_empty());
    let stored = runner_ops::load_cli_workspace(paths)?;

    let chosen_slug = if let Some(slug) = explicit_workspace {
        if workspaces.iter().any(|w| w.slug == slug) {
            slug.to_string()
        } else {
            anyhow::bail!(
                "workspace {slug:?} is not available for this account — check --workspace or ask an admin to invite you"
            );
        }
    } else if workspaces.len() == 1 {
        workspaces[0].slug.clone()
    } else if let Some(slug) = stored.as_deref()
        && workspaces.iter().any(|w| w.slug == slug)
    {
        // Stable across re-logins: keep the existing binding.
        slug.to_string()
    } else {
        if stored.is_some() {
            println!();
            println!("(Previous workspace binding is no longer valid — pick a new one.)");
        }
        let picked = pick_workspace(&workspaces)?;
        picked.slug.clone()
    };
    Ok(chosen_slug)
}

#[derive(Debug, Deserialize)]
struct WorkspaceRow {
    slug: String,
    name: String,
}

#[derive(Debug, Deserialize)]
struct WorkspaceListResponse {
    workspaces: Vec<WorkspaceRow>,
}

async fn fetch_workspaces(
    client: &reqwest::Client,
    cloud_url: &str,
    api_token: &str,
) -> Result<Vec<WorkspaceRow>> {
    let url = format!("{cloud_url}/api/v1/auth/workspaces/");
    let resp = client
        .get(&url)
        .header("X-Api-Key", api_token)
        .send()
        .await
        .with_context(|| format!("GET {url}"))?;
    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        anyhow::bail!("workspace list failed: HTTP {status}: {body}");
    }
    let parsed: WorkspaceListResponse = resp.json().await.context("parsing workspace list")?;
    Ok(parsed.workspaces)
}

async fn exchange_for_machine_token(
    client: &reqwest::Client,
    cloud_url: &str,
    api_token: &str,
    workspace_slug: &str,
    dev_machine_id: &uuid::Uuid,
    host_label: &str,
) -> Result<MachineTokenResponse> {
    let url = format!("{cloud_url}/api/v1/auth/machine-token/");
    let mut body = serde_json::json!({
        "workspace_slug": workspace_slug,
        "dev_machine_id": dev_machine_id,
        "host_label": host_label,
    });
    if let Some(fp) = crate::util::machine_fingerprint::machine_fingerprint() {
        body["machine_fingerprint"] = serde_json::Value::String(fp);
    }
    let resp = client
        .post(&url)
        .header("X-Api-Key", api_token)
        .json(&body)
        .send()
        .await
        .with_context(|| format!("POST {url}"))?;
    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        anyhow::bail!("machine-token exchange failed: HTTP {status}: {body}");
    }
    // Read as text and parse here: serde's own message can quote a value,
    // and this response carries the `mt_` and `ec_` credentials.
    let body = resp
        .text()
        .await
        .context("reading machine-token exchange response")?;
    parse_machine_token_response(&body)
}

fn parse_machine_token_response(body: &str) -> Result<MachineTokenResponse> {
    serde_json::from_str::<MachineTokenResponse>(body).map_err(|e| {
        anyhow::anyhow!(
            "parsing machine-token exchange response: {}",
            crate::opendash_agent::api::unparsable(&e)
        )
    })
}

fn pick_workspace(workspaces: &[WorkspaceRow]) -> Result<&WorkspaceRow> {
    use std::io::BufRead;
    println!();
    println!("Your account belongs to multiple workspaces.");
    println!("Pick the one this host should be bound to:");
    println!();
    for (i, w) in workspaces.iter().enumerate() {
        println!("  {}) {:<20} {}", i + 1, w.slug, w.name);
    }
    print!("Pick a workspace [1-{}]: ", workspaces.len());
    std::io::stdout().flush().ok();
    let stdin = std::io::stdin();
    let mut line = String::new();
    stdin.lock().read_line(&mut line).ok();
    let ans = line.trim();
    let idx: usize = ans.parse().context("expected a number")?;
    if idx == 0 || idx > workspaces.len() {
        anyhow::bail!("selection {idx} out of range");
    }
    Ok(&workspaces[idx - 1])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_switch_signs_the_previous_account_out_locally_when_its_cloud_is_down() {
        use crate::config::schema::{AuthEventReason, CliSection, Config, DaemonConfig};
        let tmp = tempfile::tempdir().unwrap();
        let paths = Paths {
            config_dir: tmp.path().join("config"),
            data_dir: tmp.path().join("data"),
            runtime_dir: tmp.path().join("runtime"),
            machine_context_dir: tmp.path().join("config"),
        };
        let cfg = Config {
            version: 2,
            // Nothing listens on port 1: every request fails to connect.
            daemon: DaemonConfig {
                cloud_url: "http://127.0.0.1:1".into(),
                ..DaemonConfig::default()
            },
            runners: vec![],
            cli: Some(CliSection {
                token: Some("mt_old".into()),
                workspace_slug: Some("acme".into()),
                account_email: Some("old@example.com".into()),
                ..Default::default()
            }),
            engine: Default::default(),
            auth: Default::default(),
            auth_event: None,
        };
        file::write_config(&paths, &cfg).unwrap();

        sign_out_previous(&paths).await.unwrap();

        let after = file::load_config(&paths).unwrap();
        assert!(after.cli.unwrap().workspace_tokens().is_empty());
        let event = after.auth_event.unwrap();
        assert_eq!(event.reason, Some(AuthEventReason::Logout));
    }

    #[test]
    fn a_machine_token_parse_error_never_prints_the_credentials() {
        let body = r#"{"machine_token":"mt_secret","workspace_slug":"acme","engine_credential":"ec_secret"}"#;
        let err = parse_machine_token_response(body).unwrap_err();
        let msg = format!("{err:#}");
        assert!(!msg.contains("ec_secret"), "{msg}");
        assert!(!msg.contains("mt_secret"), "{msg}");
        assert!(
            msg.contains("parsing machine-token exchange response"),
            "{msg}"
        );
    }
    use tempfile::tempdir;

    fn paths_for(root: &std::path::Path) -> Paths {
        Paths {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
            runtime_dir: root.join("runtime"),
            machine_context_dir: root.join("config"),
        }
    }

    fn args_with_url(url: Option<&str>) -> Args {
        Args {
            url: url.map(str::to_string),
            no_browser: true,
            workspace: None,
            force: false,
            device_code_stdin: false,
            engine: false,
        }
    }

    #[test]
    fn defaults_to_hosted_cloud_when_nothing_is_configured() {
        // The install one-liner's path: no flag, no config.toml. The user
        // must not be asked to type our own production URL.
        let tmp = tempdir().unwrap();
        let paths = paths_for(tmp.path());
        let (url, source) = resolve_cloud_url(&args_with_url(None), &paths).unwrap();
        assert_eq!(url, crate::DEFAULT_CLOUD_URL);
        assert_eq!(source, CloudUrlSource::Default);
    }

    #[test]
    fn default_cloud_url_passes_transport_validation() {
        // A default nobody types by hand still has to clear the same
        // https-only bar as a URL the user supplies.
        crate::cli::connect::validate_cloud_url(crate::DEFAULT_CLOUD_URL).unwrap();
    }

    #[test]
    fn explicit_url_flag_wins_and_trailing_slash_is_trimmed() {
        let tmp = tempdir().unwrap();
        let paths = paths_for(tmp.path());
        let args = args_with_url(Some("https://self.example.com/"));
        let (url, source) = resolve_cloud_url(&args, &paths).unwrap();
        assert_eq!(url, "https://self.example.com");
        assert_eq!(source, CloudUrlSource::Flag);
    }

    #[test]
    fn existing_config_url_is_reused_over_the_default() {
        // Re-login on an enrolled self-hosted box must stay on that cloud.
        let tmp = tempdir().unwrap();
        let paths = paths_for(tmp.path());
        runner_ops::write_cli_token(&paths, "https://self.example.com", "tok", false).unwrap();
        let (url, source) = resolve_cloud_url(&args_with_url(None), &paths).unwrap();
        assert_eq!(url, "https://self.example.com");
        assert_eq!(source, CloudUrlSource::Config);
    }

    #[test]
    fn device_code_is_read_from_stdin_and_trimmed() {
        assert_eq!(read_device_code(&b"DEV-123\n"[..]).unwrap(), "DEV-123");
        assert_eq!(read_device_code(&b"DEV-123"[..]).unwrap(), "DEV-123");
    }

    #[test]
    fn empty_stdin_is_an_error_rather_than_an_empty_code() {
        assert!(read_device_code(&b""[..]).is_err());
        assert!(read_device_code(&b" \n"[..]).is_err());
    }

    #[test]
    fn explicit_url_flag_wins_over_existing_config() {
        let tmp = tempdir().unwrap();
        let paths = paths_for(tmp.path());
        runner_ops::write_cli_token(&paths, "https://self.example.com", "tok", false).unwrap();
        let args = args_with_url(Some("https://other.example.com"));
        let (url, source) = resolve_cloud_url(&args, &paths).unwrap();
        assert_eq!(url, "https://other.example.com");
        assert_eq!(source, CloudUrlSource::Flag);
    }

    #[test]
    fn sign_in_responses_may_carry_the_engine_credential() {
        let t: TokenSuccess = serde_json::from_str(
            r#"{"access_token":"a","user_email":"d@x","engine_credential":
                {"token":"ec_1","expires_at":"2026-11-18T00:00:00Z"},"engine_sign_in_state":"active"}"#,
        )
        .unwrap();
        assert_eq!(t.engine_credential.unwrap().token, "ec_1");
        assert_eq!(t.engine_sign_in_state, Some(EngineSignInState::Active));
        // Older servers: no engine fields.
        let m: MachineTokenResponse =
            serde_json::from_str(r#"{"machine_token":"mt_1","workspace_slug":"acme"}"#).unwrap();
        assert!(m.engine_credential.is_none());
    }

    #[tokio::test]
    async fn engine_login_redeems_the_grant_with_the_machine_token() {
        use crate::opendash_agent::test_server::{self, Handler};
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};
        let polls = Arc::new(AtomicUsize::new(0));
        let p = polls.clone();
        let handler: Handler = Arc::new(move |req| {
            assert_eq!(req.path, crate::opendash_agent::api::DEVICE_TOKEN_PATH);
            // The machine token binds the credential to this machine.
            if req.bearer() != Some("mt_acme") {
                return (401, r#"{"error":"machine_token_required"}"#.into());
            }
            assert_eq!(req.json()["device_code"], "DEV-1");
            if p.fetch_add(1, Ordering::SeqCst) == 0 {
                return (400, r#"{"error":"authorization_pending"}"#.into());
            }
            (
                200,
                r#"{"engine_credential":{"token":"ec_new","expires_at":"2026-11-18T00:00:00Z"},
                    "engine_sign_in_state":"active"}"#
                    .into(),
            )
        });
        let server = test_server::start(handler).await;
        let api = OpenDashAgentApi::new(&server.url).unwrap();
        let granted = poll_engine_grant(
            &api,
            "DEV-1",
            "mt_acme",
            Duration::from_millis(10),
            Duration::from_secs(5),
        )
        .await
        .unwrap();
        assert_eq!(granted.engine_credential.token, "ec_new");
        assert_eq!(polls.load(Ordering::SeqCst), 2, "pending, then approved");

        // Stored next to the daemon credentials, sign-in state recorded.
        let tmp = tempdir().unwrap();
        let paths = paths_for(tmp.path());
        runner_ops::write_cli_token(&paths, &server.url, "mt_acme", false).unwrap();
        runner_ops::store_engine_credential(
            &paths,
            Some(&granted.engine_credential),
            granted.engine_sign_in_state.unwrap(),
        )
        .unwrap();
        let cfg = file::load_config(&paths).unwrap();
        let cli = cfg.cli.unwrap();
        assert_eq!(cli.engine_credential.unwrap().token, "ec_new");
        assert_eq!(cli.engine_sign_in_state, Some(EngineSignInState::Active));
        assert_eq!(
            cli.token.as_deref(),
            Some("mt_acme"),
            "daemon credential untouched"
        );

        // A denied grant is an error, not a credential.
        let denied: Handler = Arc::new(|_| (400, r#"{"error":"access_denied"}"#.into()));
        let server = test_server::start(denied).await;
        let api = OpenDashAgentApi::new(&server.url).unwrap();
        let err = poll_engine_grant(
            &api,
            "DEV-1",
            "mt_acme",
            Duration::from_millis(10),
            Duration::from_secs(5),
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("denied"), "{err}");
    }

    // ---- Browser hand-off: the page is the cloud's own, and the URL carries
    // no code (the user types the code they see in the terminal).

    const USER_CODE: &str = "WXYZ-1234";

    /// A fake Open Dash whose device-code start answers with `page(server
    /// url)` as the verification page, and whose token endpoint denies the
    /// grant, so a sign-in stops right after the browser hand-off.
    async fn device_server(
        page: fn(&str) -> String,
    ) -> crate::opendash_agent::test_server::MockServer {
        use crate::opendash_agent::test_server::{self, Handler};
        use std::sync::{Arc, OnceLock};
        let base: Arc<OnceLock<String>> = Arc::default();
        let b = base.clone();
        let handler: Handler = Arc::new(move |req| {
            if req.path == crate::opendash_agent::api::DEVICE_START_PATH {
                let uri = page(b.get().map(String::as_str).unwrap_or_default());
                let body = serde_json::json!({
                    "device_code": "DEV-1",
                    "user_code": USER_CODE,
                    "verification_uri": uri,
                    "expires_in": 60,
                    "interval": 1,
                });
                return (200, body.to_string());
            }
            (400, r#"{"error":"access_denied"}"#.into())
        });
        let server = test_server::start(handler).await;
        base.set(server.url.clone()).unwrap();
        server
    }

    fn own_page(base: &str) -> String {
        format!("{base}/auth/device/")
    }

    fn foreign_page(_base: &str) -> String {
        "https://elsewhere.example/auth/device/".into()
    }

    fn browser_args(url: Option<&str>, engine: bool) -> Args {
        Args {
            no_browser: false,
            engine,
            ..args_with_url(url)
        }
    }

    fn assert_code_free(launched: &[String]) {
        for url in launched {
            assert!(!url.contains(USER_CODE), "code in launched URL: {url}");
            assert!(!url.contains("code="), "code in launched URL: {url}");
        }
    }

    fn engine_ready_host(paths: &Paths, cloud_url: &str) {
        runner_ops::write_cli_token(paths, cloud_url, "mt_acme", false).unwrap();
    }

    #[tokio::test]
    async fn sign_in_opens_the_cloud_page_without_the_code() {
        let server = device_server(own_page).await;
        let tmp = tempdir().unwrap();
        let paths = paths_for(tmp.path());
        crate::util::browser::test_launches::start();
        let err = login_and_bind_workspace(&browser_args(Some(&server.url), false), &paths)
            .await
            .err()
            .expect("the fake server denies the grant");
        let launched = crate::util::browser::test_launches::take();
        assert!(err.to_string().contains("denied"), "{err:#}");
        assert_eq!(launched, vec![own_page(&server.url)]);
        assert_code_free(&launched);
    }

    #[tokio::test]
    async fn engine_sign_in_opens_the_cloud_page_without_the_code() {
        let server = device_server(own_page).await;
        let tmp = tempdir().unwrap();
        let paths = paths_for(tmp.path());
        engine_ready_host(&paths, &server.url);
        crate::util::browser::test_launches::start();
        let err = engine_login(&browser_args(None, true), &paths)
            .await
            .expect_err("the fake server denies the grant");
        let launched = crate::util::browser::test_launches::take();
        assert!(err.to_string().contains("denied"), "{err:#}");
        assert_eq!(launched, vec![own_page(&server.url)]);
        assert_code_free(&launched);
    }

    #[tokio::test]
    async fn sign_in_refuses_a_page_on_another_origin() {
        let server = device_server(foreign_page).await;
        let tmp = tempdir().unwrap();
        let paths = paths_for(tmp.path());
        crate::util::browser::test_launches::start();
        let err = login_and_bind_workspace(&browser_args(Some(&server.url), false), &paths)
            .await
            .err()
            .expect("a page on another origin must fail the sign-in");
        let launched = crate::util::browser::test_launches::take();
        assert!(launched.is_empty(), "opened {launched:?}");
        assert!(err.to_string().contains("not on"), "{err:#}");
        assert!(
            server
                .requests_to(crate::opendash_agent::api::DEVICE_TOKEN_PATH)
                .is_empty(),
            "a refused sign-in must not poll for a token"
        );
        assert!(
            !paths.config_path().exists(),
            "a refused sign-in leaves no config behind"
        );
    }

    #[tokio::test]
    async fn engine_sign_in_refuses_a_page_on_another_origin() {
        let server = device_server(foreign_page).await;
        let tmp = tempdir().unwrap();
        let paths = paths_for(tmp.path());
        engine_ready_host(&paths, &server.url);
        crate::util::browser::test_launches::start();
        let err = engine_login(&browser_args(None, true), &paths)
            .await
            .expect_err("a page on another origin must fail the sign-in");
        let launched = crate::util::browser::test_launches::take();
        assert!(launched.is_empty(), "opened {launched:?}");
        assert!(err.to_string().contains("not on"), "{err:#}");
        assert!(
            server
                .requests_to(crate::opendash_agent::api::DEVICE_TOKEN_PATH)
                .is_empty(),
            "a refused sign-in must not poll for a token"
        );
    }

    #[tokio::test]
    async fn no_browser_opens_nothing() {
        let server = device_server(own_page).await;
        let tmp = tempdir().unwrap();
        let paths = paths_for(tmp.path());
        crate::util::browser::test_launches::start();
        let _ = login_and_bind_workspace(&args_with_url(Some(&server.url)), &paths).await;
        assert!(crate::util::browser::test_launches::take().is_empty());
    }

    #[tokio::test]
    async fn a_url_for_another_cloud_fails_before_any_request() {
        // A host bound to one cloud is never moved by a `--url` (the install
        // wrappers pass one) unless `--force` says so.
        let server = device_server(own_page).await;
        let tmp = tempdir().unwrap();
        let paths = paths_for(tmp.path());
        runner_ops::write_cli_token(&paths, "https://self.example.com", "mt_acme", false).unwrap();
        crate::util::browser::test_launches::start();
        let err = login_and_bind_workspace(&browser_args(Some(&server.url), false), &paths)
            .await
            .err()
            .expect("another cloud is refused without --force");
        assert!(crate::util::browser::test_launches::take().is_empty());
        assert!(server.requests.lock().unwrap().is_empty(), "{err:#}");
        let cfg = file::load_config(&paths).unwrap();
        assert_eq!(cfg.daemon.cloud_url, "https://self.example.com");
    }

    #[test]
    fn the_page_must_be_on_the_cloud_origin() {
        let ok = |cloud: &str, page: &str| bound_verification_page(cloud, page);
        assert_eq!(
            ok(
                "https://pd.example.com",
                "https://pd.example.com/auth/device/"
            )
            .unwrap(),
            "https://pd.example.com/auth/device/"
        );
        // Host names compare case-insensitively; an explicit default port
        // is the same origin.
        assert!(
            ok(
                "https://pd.example.com",
                "https://PD.example.com:443/auth/device/"
            )
            .is_ok()
        );
        // Local development serves the API and the web app on different
        // loopback ports.
        assert!(
            ok(
                "http://localhost:8000",
                "http://localhost:3000/auth/device/"
            )
            .is_ok()
        );
        assert!(
            ok(
                "http://127.0.0.1:8000",
                "http://127.0.0.1:3000/auth/device/"
            )
            .is_ok()
        );

        for page in [
            "https://elsewhere.example/auth/device/",
            "https://pd.example.com.elsewhere.example/auth/device/",
            "https://sub.pd.example.com/auth/device/",
            "http://pd.example.com/auth/device/",
            "https://pd.example.com:8443/auth/device/",
            "https://someone@pd.example.com/auth/device/",
            "/auth/device/",
            "javascript:alert(1)",
            "",
        ] {
            let err = ok("https://pd.example.com", page).unwrap_err();
            assert!(err.to_string().contains("not on"), "{page}: {err:#}");
        }
        // Loopback leniency covers ports only, never another host.
        assert!(
            ok(
                "http://localhost:8000",
                "http://127.0.0.2:3000/auth/device/"
            )
            .is_err()
        );
        assert!(
            ok(
                "http://localhost:8000",
                "https://localhost:3000/auth/device/"
            )
            .is_err()
        );
    }

    #[test]
    fn the_launched_page_drops_anything_the_server_appended() {
        // Even a server that puts the code in the page address itself never
        // gets it into the browser launch.
        let page = bound_verification_page(
            "https://pd.example.com",
            "https://pd.example.com/auth/device/?code=WXYZ-1234#WXYZ-1234",
        )
        .unwrap();
        assert_eq!(page, "https://pd.example.com/auth/device/");
    }
}

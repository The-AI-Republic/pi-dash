// Per-runner HTTPS transport.
//
// See `.ai_design/move_to_https/design.md` and
// `.ai_design/move_to_https/daemon_module.md`.
//
// Three top-level types:
//
// * [`SharedHttpTransport`] — daemon-shared `reqwest::Client` pool.
// * [`RunnerCloudClient`] — one per `RunnerInstance`. Presents the shared
//   dev-machine token on new installs, while still understanding legacy
//   per-runner refresh credentials. All POSTs flow through it.
// * [`HttpLoop`] — one per `RunnerInstance`. Opens a session, polls
//   forever, and dispatches `ForceRefresh` / `Revoke` inline; everything
//   else lands in the runner's mailbox.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use chrono::{DateTime, Utc};
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderMap, RETRY_AFTER};
use reqwest::{Client, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;
use tokio::sync::{Mutex, mpsc, watch};
use tokio::time::sleep;
use uuid::Uuid;

use crate::cloud::protocol::{
    ClientMsg, Envelope, RunnerStatus as WireStatus, ServerMsg, WIRE_VERSION,
};
use crate::cloud::reconnect::{Backoff, ReconnectPolicy, RetryDecision, failure_reason, jittered};
use crate::config::schema::AgentKind;

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum TransportError {
    #[error("network: {0}")]
    Network(String),
    /// The request deadline elapsed before the server responded. Usually a
    /// server that accepted the request but never replied (e.g. a hung
    /// handler that the reverse proxy eventually cuts to a 504) — NOT a
    /// local-network outage. Kept distinct from `Network` so a server-side
    /// hang doesn't read as "your connection is down" in logs / status.
    #[error("timeout: {0}")]
    Timeout(String),
    /// Failed to establish the TCP/TLS connection at all (DNS failure,
    /// connection refused, no route). This is the variant that genuinely
    /// points at local connectivity / the cloud being unreachable.
    #[error("connect: {0}")]
    Connect(String),
    #[error("auth: access_token_expired")]
    AccessTokenExpired,
    #[error("auth: refresh_token_replayed")]
    RefreshTokenReplayed,
    #[error("auth: membership_revoked")]
    MembershipRevoked,
    #[error("auth: machine_token_revoked")]
    MachineTokenRevoked,
    #[error("auth: machine_token_expired")]
    MachineTokenExpired,
    #[error("auth: dev_machine_revoked")]
    DevMachineRevoked,
    /// HTTP 409 `{"error": "dev_machine_merged", "dev_machine_id": "..."}`:
    /// this record was merged into another record of the same computer; the
    /// daemon must switch to `dev_machine_id`, persist it, and reconnect.
    #[error("dev_machine_merged: {dev_machine_id}")]
    DevMachineMerged { dev_machine_id: Uuid },
    #[error("auth: runner_revoked")]
    RunnerRevoked,
    /// The server verified this machine's token and says the runner id no
    /// longer exists: it was deleted in the cloud. One answer is not enough
    /// to act on — `HttpLoop` counts consecutive answers (see
    /// `cloud::reconnect`) and only then purges. Neither recoverable nor
    /// fatal on its own.
    #[error("auth: runner_gone")]
    RunnerGone,
    /// Enough consecutive `runner_gone` answers arrived: the runner must be
    /// removed locally. Fatal; the supervisor turns it into a local purge.
    #[error("runner deleted in cloud (confirmed {confirmations} times)")]
    RunnerDeletedInCloud { confirmations: u32 },
    #[error("auth: runner_id_mismatch")]
    RunnerIdMismatch,
    #[error("auth: invalid_refresh_token")]
    InvalidRefreshToken,
    /// Server answered `409 {"error":"project_mismatch","expected":"..."}`:
    /// this runner's saved project identifier does not match its project's
    /// current identifier or rename history (`OPENDASH-510`). Non-retrying.
    #[error("{}", crate::daemon::readiness::project_mismatch_message(.expected.as_deref()))]
    ProjectMismatch { expected: Option<String> },
    #[error("session_evicted: {reason}")]
    SessionEvicted { reason: String },
    #[error("concurrent_poll")]
    ConcurrentPoll,
    /// HTTP 429. `retry_after` carries the server's `Retry-After` when the
    /// response had one.
    #[error("rate_limited")]
    RateLimited { retry_after: Option<Duration> },
    #[error("server: HTTP {status}: {body}")]
    Server { status: u16, body: String },
    #[error("protocol: {0}")]
    Protocol(String),
    #[error("local: {0}")]
    Local(String),
    #[error("local teardown: {0}")]
    LocalTeardown(String),
}

impl TransportError {
    /// True for transport errors that should not unwind a `RunnerInstance`.
    pub fn is_recoverable(&self) -> bool {
        matches!(
            self,
            TransportError::Network(_)
                | TransportError::Timeout(_)
                | TransportError::Connect(_)
                | TransportError::Server { .. }
                | TransportError::AccessTokenExpired
                | TransportError::RateLimited { .. }
        )
    }

    /// True when the server's reply means this runner must shut down.
    /// `SessionEvicted` is intentionally NOT here — eviction just means
    /// "another session opened for this runner_id, yours got closed."
    /// The right response is to reopen and continue, not to give up. The
    /// run loop has a dedicated arm for it.
    pub fn is_fatal_for_runner(&self) -> bool {
        matches!(
            self,
            TransportError::RefreshTokenReplayed
                | TransportError::MembershipRevoked
                | TransportError::MachineTokenRevoked
                | TransportError::MachineTokenExpired
                | TransportError::DevMachineRevoked
                | TransportError::RunnerRevoked
                | TransportError::RunnerIdMismatch
                | TransportError::InvalidRefreshToken
                | TransportError::ProjectMismatch { .. }
                | TransportError::RunnerDeletedInCloud { .. }
                | TransportError::Local(_)
                | TransportError::LocalTeardown(_)
        )
    }

    /// True when a local daemon invariant broke and a process restart is
    /// the right self-healing action.
    pub fn requires_daemon_restart(&self) -> bool {
        matches!(self, TransportError::Local(_))
    }

    /// True when a local runner teardown intentionally closed the mailbox.
    pub fn is_expected_teardown(&self) -> bool {
        matches!(self, TransportError::LocalTeardown(_))
    }
}

// ---------------------------------------------------------------------------
// Shared transport
// ---------------------------------------------------------------------------

/// One per daemon. Cheaply cloned — the inner `Client` keeps its own
/// connection pool internally, so all runners on the daemon share a
/// single HTTP/2 keep-alive arena.
#[derive(Clone)]
pub struct SharedHttpTransport {
    http: Client,
    cloud_url: String,
}

impl SharedHttpTransport {
    pub fn new(cloud_url: String) -> Result<Self> {
        Self::new_with_timeout(cloud_url, Duration::from_secs(60))
    }

    pub fn new_with_timeout(cloud_url: String, timeout: Duration) -> Result<Self> {
        let http = Client::builder()
            .pool_idle_timeout(Duration::from_secs(60))
            .timeout(timeout)
            .user_agent(format!("pidash/{}", crate::RUNNER_VERSION))
            .build()
            .context("building shared reqwest::Client")?;
        Ok(Self {
            http,
            cloud_url: cloud_url.trim_end_matches('/').to_string(),
        })
    }

    pub fn cloud_url(&self) -> &str {
        &self.cloud_url
    }

    pub fn http(&self) -> &Client {
        &self.http
    }
}

// ---------------------------------------------------------------------------
// Runtime credential handle
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunnerCredentials {
    pub runner_id: Uuid,
    pub name: String,
    pub refresh_token: String,
    pub refresh_token_generation: u64,
}

#[derive(Debug, Clone)]
pub struct CredentialsHandle {
    path: PathBuf,
    state: Arc<Mutex<RunnerCredentials>>,
}

impl CredentialsHandle {
    pub fn new(path: PathBuf, creds: RunnerCredentials) -> Self {
        Self {
            path,
            state: Arc::new(Mutex::new(creds)),
        }
    }

    pub async fn snapshot(&self) -> RunnerCredentials {
        self.state.lock().await.clone()
    }

    /// Persist the new refresh token to disk via temp+rename; only
    /// updates the in-memory copy after a successful fsync. Caller is
    /// expected to hold the runner-cloud-client lock so two refreshes
    /// don't race the same file.
    pub async fn rotate(&self, new_token: String, new_generation: u64) -> Result<()> {
        let snapshot = {
            let guard = self.state.lock().await;
            RunnerCredentials {
                runner_id: guard.runner_id,
                name: guard.name.clone(),
                refresh_token: new_token.clone(),
                refresh_token_generation: new_generation,
            }
        };
        let body = toml::to_string_pretty(&CredentialsFile::from(&snapshot))
            .context("serializing credentials")?;
        let parent = self
            .path
            .parent()
            .ok_or_else(|| anyhow!("credentials path has no parent"))?;
        tokio::fs::create_dir_all(parent)
            .await
            .context("creating credentials parent dir")?;
        let tmp = self.path.with_extension("toml.tmp");
        tokio::fs::write(&tmp, body.as_bytes())
            .await
            .context("writing credentials tmp file")?;
        // 0600 perms on unix.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = tokio::fs::metadata(&tmp).await?.permissions();
            perms.set_mode(0o600);
            tokio::fs::set_permissions(&tmp, perms).await?;
        }
        tokio::fs::rename(&tmp, &self.path)
            .await
            .context("renaming credentials tmp file")?;
        let mut guard = self.state.lock().await;
        guard.refresh_token = new_token;
        guard.refresh_token_generation = new_generation;
        Ok(())
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct CredentialsFile {
    runner: CredentialsRunnerSection,
    refresh: CredentialsRefreshSection,
}

#[derive(Debug, Serialize, Deserialize)]
struct CredentialsRunnerSection {
    id: Uuid,
    name: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct CredentialsRefreshSection {
    token: String,
    generation: u64,
}

impl From<&RunnerCredentials> for CredentialsFile {
    fn from(c: &RunnerCredentials) -> Self {
        Self {
            runner: CredentialsRunnerSection {
                id: c.runner_id,
                name: c.name.clone(),
            },
            refresh: CredentialsRefreshSection {
                token: c.refresh_token.clone(),
                generation: c.refresh_token_generation,
            },
        }
    }
}

// ---------------------------------------------------------------------------
// Token + session state
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct AccessToken {
    pub raw: String,
    pub expires_at: DateTime<Utc>,
}

impl AccessToken {
    pub fn is_expired(&self, skew_secs: i64) -> bool {
        let now = Utc::now();
        let cushion = chrono::Duration::seconds(skew_secs);
        self.expires_at <= (now + cushion)
    }
}

#[derive(Debug, Clone)]
pub struct SessionState {
    pub session_id: Uuid,
    pub server_time: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize)]
pub struct AttachBody {
    pub version: String,
    pub os: String,
    pub arch: String,
    pub status: String,
    pub in_flight_run: Option<Uuid>,
    pub project_slug: Option<String>,
    pub host_label: String,
    /// Absolute path of this runner's local dev-machine working directory —
    /// the pooled runner's `[[workdir]]` canonical clone, or the legacy
    /// runner's `workspace.working_dir`. Stable per session; the cloud
    /// persists it on the Runner row and surfaces it in runner detail.
    pub working_dir: String,
    pub agent_versions: HashMap<String, String>,
    /// The `AgentKind` this runner is configured to drive, so the cloud can
    /// identify the agent exactly instead of guessing from the model slug /
    /// runner name / host label (`session_service.apply_hello` persists it as an
    /// `agent:<kind>` capability). Serialised snake_case (`"claude_code"`,
    /// `"muse_code"`) — the same spelling the diagnostics matcher expects. A
    /// cloud that predates this field simply ignores it.
    pub agent_kind: AgentKind,
    /// The default model configured for the agent; `""` is the agent's
    /// own default. The cloud keeps it on the runner row so the web edit
    /// form shows what the daemon runs with. Older clouds ignore it.
    pub model: String,
    /// The configured reasoning effort (Codex / Claude Code / Muse Code);
    /// `""` is the agent's default.
    pub reasoning_effort: String,
    /// The sample launch policy version this runner applies
    /// ([`crate::sample::SAMPLE_POLICY_VERSION`]). The cloud starts a
    /// sample only on a runner that reports it. Older clouds ignore it.
    pub sample_policy: u32,
}

// ---------------------------------------------------------------------------
// RunnerCloudClient — per-runner auth state machine
// ---------------------------------------------------------------------------

#[derive(Clone)]
pub struct RunnerCloudClient {
    inner: Arc<RunnerCloudClientInner>,
}

struct RunnerCloudClientInner {
    runner_id: Uuid,
    creds: CredentialsHandle,
    transport: SharedHttpTransport,
    state: Mutex<RunnerCloudClientState>,
    /// Set once a `queued` lifecycle POST 404s — the cloud predates worktree
    /// pooling (design §15). When set, `RunQueued` frames are dropped silently
    /// and the runner falls back to legacy accept-on-enqueue. Avoids hammering
    /// an old cloud with a route it doesn't have.
    queued_unsupported: std::sync::atomic::AtomicBool,
}

#[derive(Default)]
struct RunnerCloudClientState {
    access_token: Option<AccessToken>,
    session: Option<SessionState>,
    refresh_in_flight: Option<watch::Receiver<RefreshOutcome>>,
}

#[derive(Clone, Debug, Default)]
enum RefreshOutcome {
    #[default]
    Pending,
    Done(Result<(), TransportErrorCode>),
}

#[derive(Clone, Debug)]
struct TransportErrorCode(String);

impl TransportErrorCode {
    fn from(err: &TransportError) -> Self {
        Self(format!("{err}"))
    }
    fn into_err(self) -> TransportError {
        // We round-trip the error tag; specific variants matter for
        // routing, so reconstruct the auth-class ones precisely. For
        // anything else fall back to Network.
        match self.0.as_str() {
            "auth: access_token_expired" => TransportError::AccessTokenExpired,
            "auth: refresh_token_replayed" => TransportError::RefreshTokenReplayed,
            "auth: membership_revoked" => TransportError::MembershipRevoked,
            "auth: machine_token_revoked" => TransportError::MachineTokenRevoked,
            "auth: machine_token_expired" => TransportError::MachineTokenExpired,
            "auth: dev_machine_revoked" => TransportError::DevMachineRevoked,
            "auth: runner_revoked" => TransportError::RunnerRevoked,
            "auth: runner_gone" => TransportError::RunnerGone,
            "auth: runner_id_mismatch" => TransportError::RunnerIdMismatch,
            "auth: invalid_refresh_token" => TransportError::InvalidRefreshToken,
            other => TransportError::Network(other.to_string()),
        }
    }
}

impl RunnerCloudClient {
    pub fn new(runner_id: Uuid, creds: CredentialsHandle, transport: SharedHttpTransport) -> Self {
        Self {
            inner: Arc::new(RunnerCloudClientInner {
                runner_id,
                creds,
                transport,
                state: Mutex::new(RunnerCloudClientState::default()),
                queued_unsupported: std::sync::atomic::AtomicBool::new(false),
            }),
        }
    }

    pub fn runner_id(&self) -> Uuid {
        self.inner.runner_id
    }

    pub fn transport(&self) -> &SharedHttpTransport {
        &self.inner.transport
    }

    pub async fn access_token_exp(&self) -> Option<DateTime<Utc>> {
        self.inner
            .state
            .lock()
            .await
            .access_token
            .as_ref()
            .map(|t| t.expires_at)
    }

    /// Ensure we have a bearer token. New installs use the shared
    /// dev-machine token directly; legacy installs refresh per-runner
    /// credentials into short-lived access tokens.
    pub async fn ensure_access_token(&self) -> Result<AccessToken, TransportError> {
        {
            let guard = self.inner.state.lock().await;
            if let Some(token) = &guard.access_token
                && !token.is_expired(60)
            {
                return Ok(token.clone());
            }
        }
        self.refresh().await?;
        let guard = self.inner.state.lock().await;
        guard.access_token.clone().ok_or(TransportError::Protocol(
            "no bearer token after refresh".into(),
        ))
    }

    /// Single-flight refresh per `RunnerCloudClient`. Concurrent
    /// callers piggy-back on the in-flight call.
    pub async fn refresh(&self) -> Result<(), TransportError> {
        let mut rx = {
            let mut guard = self.inner.state.lock().await;
            if let Some(rx) = &guard.refresh_in_flight {
                rx.clone()
            } else {
                let (tx, rx) = watch::channel(RefreshOutcome::Pending);
                guard.refresh_in_flight = Some(rx.clone());
                let client = self.clone();
                tokio::spawn(async move {
                    let result = client.do_refresh().await;
                    let outcome = match &result {
                        Ok(()) => RefreshOutcome::Done(Ok(())),
                        Err(err) => RefreshOutcome::Done(Err(TransportErrorCode::from(err))),
                    };
                    let _ = tx.send(outcome);
                    let mut guard = client.inner.state.lock().await;
                    guard.refresh_in_flight = None;
                });
                rx
            }
        };

        // Wait until the channel transitions to Done.
        loop {
            if rx.changed().await.is_err() {
                return Err(TransportError::Network("refresh waiter dropped".into()));
            }
            match rx.borrow_and_update().clone() {
                RefreshOutcome::Pending => continue,
                RefreshOutcome::Done(Ok(())) => return Ok(()),
                RefreshOutcome::Done(Err(code)) => return Err(code.into_err()),
            }
        }
    }

    async fn do_refresh(&self) -> Result<(), TransportError> {
        let creds = self.inner.creds.snapshot().await;
        if creds.refresh_token.starts_with("mt_") {
            let mut state = self.inner.state.lock().await;
            state.access_token = Some(AccessToken {
                raw: creds.refresh_token,
                expires_at: Utc::now() + chrono::Duration::days(3650),
            });
            return Ok(());
        }
        let url = format!(
            "{}/api/v1/runner/runners/{}/refresh/",
            self.inner.transport.cloud_url(),
            self.inner.runner_id
        );
        let resp = self
            .inner
            .transport
            .http()
            .post(&url)
            .header(AUTHORIZATION, format!("Bearer {}", creds.refresh_token))
            .header(CONTENT_TYPE, "application/json")
            .json(&serde_json::json!({}))
            .send()
            .await
            .map_err(classify_send_error)?;
        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(map_auth_error(status, &body));
        }
        #[derive(Deserialize)]
        struct RefreshResponse {
            refresh_token: String,
            access_token: String,
            access_token_expires_at: String,
            refresh_token_generation: u64,
        }
        let body: RefreshResponse = resp
            .json()
            .await
            .map_err(|e| TransportError::Protocol(format!("refresh body: {e}")))?;
        let exp = parse_iso(&body.access_token_expires_at)?;
        // Persist the new refresh token before we overwrite the access
        // token, so a crash mid-rotation falls back to the new refresh
        // token (which the cloud rotated to "current").
        self.inner
            .creds
            .rotate(body.refresh_token, body.refresh_token_generation)
            .await
            .map_err(|e| TransportError::Network(e.to_string()))?;
        let mut state = self.inner.state.lock().await;
        state.access_token = Some(AccessToken {
            raw: body.access_token,
            expires_at: exp,
        });
        Ok(())
    }

    /// Force-refresh path called from `HttpLoop` when a `ForceRefresh`
    /// server message arrives. Same as `refresh()` for now.
    pub async fn force_refresh_inline(&self) -> Result<(), TransportError> {
        self.refresh().await
    }

    /// Open a session for this runner. Sets the session state on
    /// success; returns the welcome payload + optional resume_ack.
    pub async fn open_session(
        &self,
        body: AttachBody,
    ) -> Result<OpenSessionResponse, TransportError> {
        let token = self.ensure_access_token().await?;
        let url = format!(
            "{}/api/v1/runner/runners/{}/sessions/",
            self.inner.transport.cloud_url(),
            self.inner.runner_id
        );
        let resp = self
            .inner
            .transport
            .http()
            .post(&url)
            .header(AUTHORIZATION, format!("Bearer {}", token.raw))
            .header("X-Runner-Id", self.inner.runner_id.to_string())
            .header("X-Runner-Protocol-Version", WIRE_VERSION.to_string())
            .json(&body)
            .send()
            .await
            .map_err(classify_send_error)?;
        let status = resp.status();
        if !status.is_success() {
            let headers = resp.headers().clone();
            let body = resp.text().await.unwrap_or_default();
            return Err(with_retry_after(map_session_error(status, &body), &headers));
        }
        let parsed: OpenSessionResponse = resp
            .json()
            .await
            .map_err(|e| TransportError::Protocol(format!("session body: {e}")))?;
        let mut state = self.inner.state.lock().await;
        state.session = Some(SessionState {
            session_id: parsed.session_id,
            server_time: parsed.welcome.server_time.unwrap_or_else(Utc::now),
        });
        drop(state);
        // Re-probe `queued` support each session: the latch may have been set
        // by a transient proxy 404 (e.g. mid-deploy), and a cloud upgrade
        // behind the same URL should be picked up without a daemon restart.
        self.inner
            .queued_unsupported
            .store(false, std::sync::atomic::Ordering::Relaxed);
        Ok(parsed)
    }

    pub async fn close_session(&self) -> Result<(), TransportError> {
        let session = {
            let guard = self.inner.state.lock().await;
            match &guard.session {
                Some(s) => s.session_id,
                None => return Ok(()),
            }
        };
        let token = match self.ensure_access_token().await {
            Ok(t) => t,
            Err(_) => return Ok(()),
        };
        let url = format!(
            "{}/api/v1/runner/runners/{}/sessions/{}/",
            self.inner.transport.cloud_url(),
            self.inner.runner_id,
            session
        );
        let _ = self
            .inner
            .transport
            .http()
            .delete(&url)
            .header(AUTHORIZATION, format!("Bearer {}", token.raw))
            .header("X-Runner-Id", self.inner.runner_id.to_string())
            .send()
            .await;
        let mut state = self.inner.state.lock().await;
        state.session = None;
        Ok(())
    }

    pub async fn poll(
        &self,
        ack: Vec<String>,
        status: PollStatus,
        long_poll_interval_secs: u64,
    ) -> Result<PollResponse, TransportError> {
        let (session_id, token_raw) = {
            let token = self.ensure_access_token().await?;
            let guard = self.inner.state.lock().await;
            let session = guard
                .session
                .as_ref()
                .ok_or(TransportError::Protocol("no active session".into()))?
                .session_id;
            (session, token.raw)
        };
        let url = format!(
            "{}/api/v1/runner/runners/{}/sessions/{}/poll",
            self.inner.transport.cloud_url(),
            self.inner.runner_id,
            session_id
        );
        let body = serde_json::json!({ "ack": ack, "status": status });
        // Per-request timeout = server's long-poll block + 5s buffer.
        // Without this, the shared `Client::timeout` (60s) fires before
        // the server's block_ms when an operator bumps
        // `LONG_POLL_INTERVAL_SECS` over 55, dropping in-flight assigns
        // and spinning the backoff loop. Override per-request so the
        // shared client default still protects every other RPC.
        let request_timeout = Duration::from_secs(long_poll_interval_secs.saturating_add(5));
        let resp = self
            .inner
            .transport
            .http()
            .post(&url)
            .header(AUTHORIZATION, format!("Bearer {token_raw}"))
            .header("X-Runner-Id", self.inner.runner_id.to_string())
            .json(&body)
            .timeout(request_timeout)
            .send()
            .await
            .map_err(classify_send_error)?;
        let status = resp.status();
        if status == StatusCode::CONFLICT {
            let body = resp.text().await.unwrap_or_default();
            return Err(map_conflict_error(&body));
        }
        if !status.is_success() {
            let headers = resp.headers().clone();
            let body = resp.text().await.unwrap_or_default();
            return Err(with_retry_after(map_auth_error(status, &body), &headers));
        }
        resp.json::<PollResponse>()
            .await
            .map_err(|e| TransportError::Protocol(format!("poll body: {e}")))
    }

    pub async fn dispatch_client_msg(
        &self,
        env: Envelope<ClientMsg>,
    ) -> Result<(), TransportError> {
        let idempotency_key = env.message_id.to_string();
        let msg = env.body;
        // Helper to serialize once and propagate errors instead of
        // silently sending null. A failed serialization indicates a
        // ClientMsg variant the cloud can't decode — not something to
        // bury.
        let to_value = |m: &ClientMsg| -> Result<Json, TransportError> {
            serde_json::to_value(m)
                .map_err(|e| TransportError::Protocol(format!("serialize ClientMsg: {e}")))
        };
        match msg {
            ClientMsg::Hello { .. } | ClientMsg::Heartbeat { .. } | ClientMsg::Bye { .. } => {
                Err(TransportError::Protocol(
                    "Hello/Heartbeat/Bye are not first-class messages on HTTP; \
                     they are folded into session-open/poll/close"
                        .into(),
                ))
            }
            msg @ ClientMsg::Accept { run_id, .. } => {
                let body = to_value(&msg)?;
                self.post_run_lifecycle(run_id, "accept", body, &idempotency_key)
                    .await
            }
            msg @ ClientMsg::RunQueued { run_id, .. } => {
                let body = to_value(&msg)?;
                self.post_run_queued(run_id, body, &idempotency_key).await
            }
            msg @ ClientMsg::RunStarted { run_id, .. } => {
                let body = to_value(&msg)?;
                self.post_run_lifecycle(run_id, "started", body, &idempotency_key)
                    .await
            }
            msg @ ClientMsg::RunEvent { run_id, .. } => {
                let body = to_value(&msg)?;
                self.post_run_event(run_id, body, &idempotency_key).await
            }
            msg @ ClientMsg::RunEvents { run_id, .. } => {
                let body = to_value(&msg)?;
                self.post_run_event(run_id, body, &idempotency_key).await
            }
            msg @ ClientMsg::ApprovalRequest { run_id, .. } => {
                let body = to_value(&msg)?;
                self.post_run_lifecycle(run_id, "approvals", body, &idempotency_key)
                    .await
            }
            msg @ ClientMsg::RunAwaitingReauth { run_id, .. } => {
                let body = to_value(&msg)?;
                self.post_run_lifecycle(run_id, "awaiting-reauth", body, &idempotency_key)
                    .await
            }
            msg @ ClientMsg::RunCompleted { run_id, .. } => {
                let body = to_value(&msg)?;
                self.post_run_lifecycle(run_id, "complete", body, &idempotency_key)
                    .await
            }
            msg @ ClientMsg::RunPaused { run_id, .. } => {
                let body = to_value(&msg)?;
                self.post_run_lifecycle(run_id, "pause", body, &idempotency_key)
                    .await
            }
            msg @ ClientMsg::RunFailed { run_id, .. } => {
                let body = to_value(&msg)?;
                self.post_run_lifecycle(run_id, "fail", body, &idempotency_key)
                    .await
            }
            msg @ ClientMsg::RunCancelled { run_id, .. } => {
                let body = to_value(&msg)?;
                self.post_run_lifecycle(run_id, "cancelled", body, &idempotency_key)
                    .await
            }
            msg @ ClientMsg::RunResumed { run_id, .. } => {
                let body = to_value(&msg)?;
                self.post_run_lifecycle(run_id, "resumed", body, &idempotency_key)
                    .await
            }
            msg @ ClientMsg::TranscriptReply { run_id, .. } => {
                let body = to_value(&msg)?;
                self.post_transcript_reply(run_id, body, &idempotency_key)
                    .await
            }
            msg @ ClientMsg::ChatStarted {
                chat_session_id, ..
            } => {
                let body = to_value(&msg)?;
                self.post_chat_lifecycle(chat_session_id, "started", body, &idempotency_key)
                    .await
            }
            msg @ ClientMsg::ChatMessageStarted {
                chat_session_id,
                message_id,
                ..
            } => {
                let body = to_value(&msg)?;
                self.post_chat_message_lifecycle(
                    chat_session_id,
                    message_id,
                    "started",
                    body,
                    &idempotency_key,
                )
                .await
            }
            msg @ ClientMsg::ChatEvent {
                chat_session_id, ..
            } => {
                let body = to_value(&msg)?;
                self.post_chat_lifecycle(chat_session_id, "events", body, &idempotency_key)
                    .await
            }
            msg @ ClientMsg::ChatApprovalRequest {
                chat_session_id, ..
            } => {
                let body = to_value(&msg)?;
                self.post_chat_lifecycle(chat_session_id, "approvals", body, &idempotency_key)
                    .await
            }
            msg @ ClientMsg::ChatMessageCompleted {
                chat_session_id,
                message_id,
                ..
            } => {
                let body = to_value(&msg)?;
                self.post_chat_message_lifecycle(
                    chat_session_id,
                    message_id,
                    "complete",
                    body,
                    &idempotency_key,
                )
                .await
            }
            msg @ ClientMsg::ChatFailed {
                chat_session_id, ..
            } => {
                let body = to_value(&msg)?;
                self.post_chat_lifecycle(chat_session_id, "failed", body, &idempotency_key)
                    .await
            }
            msg @ ClientMsg::ChatClosed {
                chat_session_id, ..
            } => {
                let body = to_value(&msg)?;
                self.post_chat_lifecycle(chat_session_id, "closed", body, &idempotency_key)
                    .await
            }
        }
    }

    async fn post_run_lifecycle(
        &self,
        run_id: Uuid,
        verb: &str,
        body: Json,
        idempotency_key: &str,
    ) -> Result<(), TransportError> {
        let url = format!(
            "{}/api/v1/runner/runs/{}/{}/",
            self.inner.transport.cloud_url(),
            run_id,
            verb,
        );
        self.post_authed_with_retry(&url, body, idempotency_key, |_| true)
            .await?;
        Ok(())
    }

    /// Post a `RunQueued` to `.../runs/<id>/queued/`, feature-detecting a
    /// cloud that predates worktree pooling (design §6.1, §15).
    ///
    /// A *route* 404 latches `queued_unsupported` (logged once, reset at the
    /// next session open) and falls back to legacy accept-on-enqueue, so an
    /// old cloud shows the parked run as `RUNNING` instead of an idle-looking
    /// `ASSIGNED` (design §15: degraded visibility, no stuck states). The
    /// endpoint's own run-level 404 (`run_not_found` body — the run row is
    /// gone) must NOT latch: that says nothing about the route existing.
    /// Transient failures retry via the normal lifecycle machinery; anything
    /// that survives the retries is swallowed — `queued` is a visibility
    /// signal and must never fail the run.
    async fn post_run_queued(
        &self,
        run_id: Uuid,
        body: Json,
        idempotency_key: &str,
    ) -> Result<(), TransportError> {
        use std::sync::atomic::Ordering;
        if self.inner.queued_unsupported.load(Ordering::Relaxed) {
            return self.post_accept_on_enqueue(run_id, idempotency_key).await;
        }
        let url = format!(
            "{}/api/v1/runner/runs/{}/queued/",
            self.inner.transport.cloud_url(),
            run_id,
        );
        match self
            .post_authed_with_retry(&url, body, idempotency_key, |_| true)
            .await
        {
            Ok(_) => Ok(()),
            Err(TransportError::Server { status: 404, body }) => {
                if body.contains("run_not_found") {
                    // The endpoint exists; this specific run is gone cloud-side
                    // (cleaned up / deleted). Nothing to report.
                    tracing::debug!(%run_id, "queued post: run not found cloud-side; ignoring");
                    return Ok(());
                }
                if !self.inner.queued_unsupported.swap(true, Ordering::Relaxed) {
                    tracing::info!(
                        "cloud has no runs/<id>/queued/ endpoint; disabling worktree-queue \
                         reporting for this session (falling back to accept-on-enqueue)"
                    );
                }
                self.post_accept_on_enqueue(run_id, idempotency_key).await
            }
            Err(err) => {
                // Retries exhausted (or fatal auth error). Non-fatal for a
                // visibility signal; the next position change re-posts.
                tracing::warn!(%run_id, error = %err, "queued post failed; ignoring");
                Ok(())
            }
        }
    }

    /// Legacy fallback for clouds without the `queued` endpoint (design §15):
    /// post `accept` at enqueue time so the parked run is at least visibly
    /// claimed (`RUNNING`) instead of sitting in `ASSIGNED` for its whole
    /// queue wait. The real lease-time `Accept` that follows is an idempotent
    /// repeat from the old cloud's perspective. Best-effort.
    async fn post_accept_on_enqueue(
        &self,
        run_id: Uuid,
        idempotency_key: &str,
    ) -> Result<(), TransportError> {
        let body = serde_json::json!({
            "type": "accept",
            "run_id": run_id,
            "workspace_state": { "branch": null, "head": null, "dirty": false },
        });
        // A distinct idempotency key: the lease-time Accept must not be
        // deduped away against this early one.
        let key = format!("{idempotency_key}-accept-on-enqueue");
        if let Err(err) = self.post_run_lifecycle(run_id, "accept", body, &key).await {
            tracing::warn!(%run_id, error = %err, "accept-on-enqueue fallback failed; ignoring");
        }
        Ok(())
    }

    async fn post_run_event(
        &self,
        run_id: Uuid,
        body: Json,
        idempotency_key: &str,
    ) -> Result<(), TransportError> {
        let url = format!(
            "{}/api/v1/runner/runs/{}/events/",
            self.inner.transport.cloud_url(),
            run_id,
        );
        self.post_authed_with_retry(&url, body, idempotency_key, |_| true)
            .await?;
        Ok(())
    }

    /// Upload a transcript reply for `run_id` (PDASHOSS01-178). The body is
    /// the serialized `ClientMsg::TranscriptReply`; the cloud relays it to
    /// the waiting browser request over an ephemeral pub/sub channel.
    async fn post_transcript_reply(
        &self,
        run_id: Uuid,
        body: Json,
        idempotency_key: &str,
    ) -> Result<(), TransportError> {
        let url = format!(
            "{}/api/v1/runner/runs/{}/transcript/",
            self.inner.transport.cloud_url(),
            run_id,
        );
        self.post_authed_with_retry(&url, body, idempotency_key, |_| true)
            .await?;
        Ok(())
    }

    async fn post_chat_lifecycle(
        &self,
        chat_session_id: Uuid,
        verb: &str,
        body: Json,
        idempotency_key: &str,
    ) -> Result<(), TransportError> {
        let url = format!(
            "{}/api/v1/runner/chat/sessions/{}/{}/",
            self.inner.transport.cloud_url(),
            chat_session_id,
            verb,
        );
        self.post_authed_with_retry(&url, body, idempotency_key, |_| true)
            .await?;
        Ok(())
    }

    async fn post_chat_message_lifecycle(
        &self,
        chat_session_id: Uuid,
        message_id: Uuid,
        verb: &str,
        body: Json,
        idempotency_key: &str,
    ) -> Result<(), TransportError> {
        let url = format!(
            "{}/api/v1/runner/chat/sessions/{}/messages/{}/{}/",
            self.inner.transport.cloud_url(),
            chat_session_id,
            message_id,
            verb,
        );
        self.post_authed_with_retry(&url, body, idempotency_key, |_| true)
            .await?;
        Ok(())
    }

    /// POST with bounded retry/backoff and one access-token refresh on
    /// `401 access_token_expired`.
    async fn post_authed_with_retry<F: Fn(&Json) -> bool>(
        &self,
        url: &str,
        body: Json,
        idempotency_key: &str,
        _accept: F,
    ) -> Result<Json, TransportError> {
        let mut attempt: u8 = 0;
        let mut refreshed_access_token = false;
        let mut delay = POST_RETRY_INITIAL_DELAY;
        loop {
            let token = match self.ensure_access_token().await {
                Ok(token) => token,
                Err(err) if should_retry_post_error(&err, attempt) => {
                    tracing::warn!(
                        attempt = attempt + 1,
                        max_attempts = POST_RETRY_ATTEMPTS,
                        error = %err,
                        "runner POST auth setup failed; retrying"
                    );
                    sleep(delay).await;
                    attempt = attempt.saturating_add(1);
                    delay = (delay * 2).min(POST_RETRY_MAX_DELAY);
                    continue;
                }
                Err(err) => return Err(err),
            };
            let req = self
                .inner
                .transport
                .http()
                .post(url)
                .header(AUTHORIZATION, format!("Bearer {}", token.raw))
                .header("X-Runner-Id", self.inner.runner_id.to_string())
                .header("Idempotency-Key", idempotency_key);
            let resp = match req.json(&body).send().await {
                Ok(resp) => resp,
                Err(err) => {
                    let err = TransportError::Network(err.to_string());
                    if should_retry_post_error(&err, attempt) {
                        tracing::warn!(
                            attempt = attempt + 1,
                            max_attempts = POST_RETRY_ATTEMPTS,
                            error = %err,
                            "runner POST failed; retrying"
                        );
                        sleep(delay).await;
                        attempt = attempt.saturating_add(1);
                        delay = (delay * 2).min(POST_RETRY_MAX_DELAY);
                        continue;
                    }
                    return Err(err);
                }
            };
            let status = resp.status();
            if status.is_success() {
                let v: Json = resp.json().await.unwrap_or(Json::Null);
                return Ok(v);
            }
            if status == StatusCode::UNAUTHORIZED && !refreshed_access_token {
                let txt = resp.text().await.unwrap_or_default();
                if txt.contains("access_token_expired") {
                    if let Err(err) = self.refresh().await {
                        if should_retry_post_error(&err, attempt) {
                            tracing::warn!(
                                attempt = attempt + 1,
                                max_attempts = POST_RETRY_ATTEMPTS,
                                error = %err,
                                "runner POST token refresh failed; retrying"
                            );
                            sleep(delay).await;
                            attempt = attempt.saturating_add(1);
                            delay = (delay * 2).min(POST_RETRY_MAX_DELAY);
                            continue;
                        }
                        return Err(err);
                    }
                    refreshed_access_token = true;
                    continue;
                }
                return Err(map_auth_error(status, &txt));
            }
            let retry_after = retry_after_delay(resp.headers());
            let txt = resp.text().await.unwrap_or_default();
            let err = map_auth_error(status, &txt);
            if should_retry_post_error(&err, attempt) {
                let sleep_for = retry_after.unwrap_or(delay);
                tracing::warn!(
                    attempt = attempt + 1,
                    max_attempts = POST_RETRY_ATTEMPTS,
                    delay_ms = sleep_for.as_millis(),
                    error = %err,
                    "runner POST returned retryable status; retrying"
                );
                sleep(sleep_for).await;
                attempt = attempt.saturating_add(1);
                delay = (delay * 2).min(POST_RETRY_MAX_DELAY);
                continue;
            }
            return Err(err);
        }
    }
}

fn should_retry_post_error(err: &TransportError, attempt: u8) -> bool {
    if attempt >= POST_RETRY_ATTEMPTS {
        return false;
    }
    match err {
        // Timeout/Connect are the send-level failures `classify_send_error`
        // now splits out of `Network`; they're transient and must stay
        // retryable here, otherwise classifying them lost the POST retry they
        // had when they were all `Network`.
        TransportError::Network(_)
        | TransportError::Timeout(_)
        | TransportError::Connect(_)
        | TransportError::RateLimited { .. } => true,
        TransportError::Server { status, .. } => *status >= 500,
        _ => false,
    }
}

fn retry_after_delay(headers: &HeaderMap) -> Option<Duration> {
    retry_after_capped(headers, POST_RETRY_MAX_DELAY)
}

/// Parse `Retry-After` (delta-seconds or HTTP date), capped at `cap`.
fn retry_after_capped(headers: &HeaderMap, cap: Duration) -> Option<Duration> {
    let raw = headers.get(RETRY_AFTER)?.to_str().ok()?.trim();
    if let Ok(seconds) = raw.parse::<u64>() {
        return Some(Duration::from_secs(seconds).min(cap));
    }
    let retry_at = DateTime::parse_from_rfc2822(raw).ok()?.with_timezone(&Utc);
    let delay = retry_at
        .signed_duration_since(Utc::now())
        .to_std()
        .unwrap_or_default();
    Some(delay.min(cap))
}

/// Attach the response's `Retry-After` to a `RateLimited` error so the
/// reconnect policy can honor it.
fn with_retry_after(err: TransportError, headers: &HeaderMap) -> TransportError {
    match err {
        TransportError::RateLimited { retry_after: None } => TransportError::RateLimited {
            retry_after: retry_after_capped(headers, crate::cloud::reconnect::MAX_BACKOFF),
        },
        other => other,
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct OpenSessionResponse {
    pub session_id: Uuid,
    pub welcome: WelcomePayload,
    #[serde(default)]
    pub resume_ack: Option<Json>,
    /// An `Assign`-shaped payload for an outstanding ASSIGNED /
    /// WAITING_FOR_WORKTREE run this runner did not report as in-flight
    /// (design §6.3). After a daemon restart the local worktree queue is
    /// gone; the cloud's assignment record is the durable truth and this is
    /// how it flows back. Treated exactly like a fresh `Assign`.
    #[serde(default)]
    pub redeliver: Option<Json>,
    /// Current project identifier reported by the server (`OPENDASH-510`).
    /// Present on newer servers; `None` on older servers (no-op).
    #[serde(default)]
    pub project_identifier: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct WelcomePayload {
    #[serde(default)]
    pub server_time: Option<DateTime<Utc>>,
    #[serde(default)]
    pub long_poll_interval_secs: Option<u64>,
    #[serde(default)]
    pub protocol_version: Option<u32>,
    /// Optional version advisories pushed from the cloud. See
    /// ``ServerMsg::Welcome`` for semantics.
    #[serde(default)]
    pub latest_runner_version: Option<String>,
    #[serde(default)]
    pub min_runner_version: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PollStatus {
    pub status: String,
    pub in_flight_run: Option<Uuid>,
    pub ts: DateTime<Utc>,
    // ----- per-active-run observability snapshot -----
    // Optional; only serialised when `agent_observability_v1` is enabled.
    // `observed_run_id` is the only field that may serialise as `null` on
    // the wire — that explicit null tells the cloud "this runner is idle,
    // clear my live-state row's run binding." All other fields are skipped
    // when None so a stale poll never NULLs out a known-good cloud value.
    // See `.ai_design/runner_agent_bridge/design.md` §4.2.
    /// Always serialised when feature is enabled (including null).
    #[serde(
        rename = "observed_run_id",
        default,
        skip_serializing_if = "PollStatusObservabilityFlag::skip"
    )]
    pub observed_run_id_envelope: PollStatusObservabilityFlag,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_event_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_event_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_event_summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_pid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_subprocess_alive: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approvals_pending: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens: Option<TokenUsage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_count: Option<u32>,
    // ----- activity-watchdog health -----
    // Serialised whenever a run is in flight, independent of
    // `agent_observability_v1`: health is lifecycle, not opt-in telemetry.
    // Rides with the `observed_run_id` envelope so the cloud binds it to the
    // right run and wipes it on run change. See `daemon::activity_watchdog`.
    /// `"healthy"` or `"unhealthy"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_health: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_last_activity_at: Option<DateTime<Utc>>,
    // ----- machine capacity (NEWPIDASH-241 T2) -----
    // Held attempt token + capacity snapshot for the in-flight run, so the
    // cloud can persist `capacity_wait` through every poll and exempt fresh
    // waits from the 180s reaper. Both absent for legacy polls.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub held_assignment_token: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capacity: Option<PollCapacity>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PollCapacity {
    pub phase: String,
    pub revision: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queued_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queue_position: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u64>,
}

/// Wire-side wrapper used to express the three states of `observed_run_id`:
/// absent (feature off), present-and-null (feature on, runner idle), and
/// present-with-value (feature on, runner busy). Default is `Absent`,
/// which `skip_serializing_if` drops from the JSON entirely.
#[derive(Debug, Clone, Default)]
pub enum PollStatusObservabilityFlag {
    #[default]
    Absent,
    Present(Option<Uuid>),
}

impl PollStatusObservabilityFlag {
    pub fn skip(&self) -> bool {
        matches!(self, Self::Absent)
    }
}

impl Serialize for PollStatusObservabilityFlag {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        match self {
            // The struct field carries `skip_serializing_if = "skip"`,
            // which intercepts `Absent` before serde reaches this impl.
            // If a future refactor drops that attribute, this branch
            // would silently start emitting `null` — a wire change that
            // looks like "feature on, idle" to the cloud, with no
            // compile-time warning. Treat reaching it as a bug rather
            // than papering over it.
            Self::Absent => Err(serde::ser::Error::custom(
                "PollStatusObservabilityFlag::Absent reached Serialize; \
                 skip_serializing_if was bypassed",
            )),
            Self::Present(v) => match v {
                Some(uuid) => serializer.serialize_some(uuid),
                None => serializer.serialize_none(),
            },
        }
    }
}

pub use crate::daemon::observability::TokenUsage;

impl PollStatus {
    pub fn idle() -> Self {
        Self {
            status: "idle".to_string(),
            in_flight_run: None,
            ts: Utc::now(),
            observed_run_id_envelope: PollStatusObservabilityFlag::Absent,
            last_event_at: None,
            last_event_kind: None,
            last_event_summary: None,
            agent_pid: None,
            agent_subprocess_alive: None,
            approvals_pending: None,
            tokens: None,
            model: None,
            turn_count: None,
            agent_health: None,
            agent_last_activity_at: None,
            held_assignment_token: None,
            capacity: None,
        }
    }

    pub fn from_wire(status: WireStatus, in_flight_run: Option<Uuid>) -> Self {
        let s = match status {
            WireStatus::Idle => "idle",
            WireStatus::Busy => "busy",
            WireStatus::Reconnecting => "reconnecting",
            WireStatus::AwaitingReauth => "awaiting_reauth",
        };
        Self {
            status: s.to_string(),
            in_flight_run,
            ts: Utc::now(),
            observed_run_id_envelope: PollStatusObservabilityFlag::Absent,
            last_event_at: None,
            last_event_kind: None,
            last_event_summary: None,
            agent_pid: None,
            agent_subprocess_alive: None,
            approvals_pending: None,
            tokens: None,
            model: None,
            turn_count: None,
            agent_health: None,
            agent_last_activity_at: None,
            held_assignment_token: None,
            capacity: None,
        }
    }

    /// Build a poll status that includes the per-active-run observability
    /// snapshot when the `agent_observability_v1` flag is enabled. When
    /// disabled, this is identical to `from_wire`.
    pub fn from_state(
        status: WireStatus,
        in_flight_run: Option<Uuid>,
        feature_enabled: bool,
        snapshot: crate::daemon::state::ObservabilitySnapshot,
        approvals_pending: usize,
    ) -> Self {
        let mut me = Self::from_wire(status, in_flight_run);
        if !feature_enabled {
            return me;
        }
        // observed_run_id is *always* serialised when the feature is on,
        // including as null when idle. The cloud uses an explicit null to
        // clear the live-state row's run binding (design §4.5.2).
        me.observed_run_id_envelope = PollStatusObservabilityFlag::Present(in_flight_run);
        me.last_event_at = snapshot.last_event_at;
        me.last_event_kind = snapshot.last_event_kind;
        me.last_event_summary = snapshot.last_event_summary;
        me.agent_pid = snapshot.agent_pid;
        me.agent_subprocess_alive = snapshot.agent_subprocess_alive;
        me.approvals_pending = Some(u32::try_from(approvals_pending).unwrap_or(u32::MAX));
        me.tokens = snapshot.tokens;
        me.model = snapshot.model;
        me.turn_count = snapshot.turn_count;
        me
    }

    /// Attach the in-flight run's activity-watchdog health. Always binds the
    /// `observed_run_id` envelope (an explicit null when idle) so the cloud
    /// can scope the health to the run it describes.
    pub fn with_agent_health(
        mut self,
        in_flight_run: Option<Uuid>,
        report: crate::daemon::state::AgentHealthReport,
    ) -> Self {
        self.observed_run_id_envelope = PollStatusObservabilityFlag::Present(in_flight_run);
        if in_flight_run.is_some() {
            self.agent_health = Some(report.wire_label().to_string());
            self.agent_last_activity_at = report.last_activity_at;
        }
        self
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct PollResponse {
    pub messages: Vec<PollMessage>,
    #[serde(default)]
    pub server_time: Option<DateTime<Utc>>,
    #[serde(default)]
    pub long_poll_interval_secs: Option<u64>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PollMessage {
    pub stream_id: String,
    #[serde(default)]
    pub mid: String,
    #[serde(default, rename = "type")]
    pub kind: String,
    pub body: Json,
}

// ---------------------------------------------------------------------------
// HttpLoop — per-runner long-poll task
// ---------------------------------------------------------------------------

/// Callback invoked with the new project identifier when the server
/// announces a project rename on session open (`OPENDASH-510`).
type ProjectRenamedCallback = Arc<dyn Fn(&str) + Send + Sync>;

pub struct HttpLoop {
    pub client: RunnerCloudClient,
    pub mailbox: mpsc::Sender<InboundEnvelope>,
    pub ack_rx: mpsc::UnboundedReceiver<AckEntry>,
    pub status_rx: watch::Receiver<WireStatus>,
    pub in_flight_rx: watch::Receiver<Option<Uuid>>,
    pub shutdown: Arc<tokio::sync::Notify>,
    pub attach_body: AttachBody,
    /// Optional durable receipt store (NEWPIDASH-241 T4). When present,
    /// every inbound frame commits check+insert+sequence before any HTTP
    /// ACK leaves; pending dedupe stays in-memory.
    pub receipt_store: Option<Arc<crate::daemon::receipt::ReceiptStore>>,
    /// Optional machine FIFO coordinator (NEWPIDASH-241 T2): poll reports
    /// the held attempt token + capacity snapshot so the cloud persists
    /// `capacity_wait` through every poll.
    pub coordinator: Option<Arc<crate::daemon::run_queue::Coordinator>>,
    /// Optional handle to the daemon's state. When `Some`, `poll_once`
    /// builds a `PollStatus::from_state` (carrying the per-active-run
    /// observability snapshot). When `None`, falls back to `from_wire`,
    /// which is identical to the v3 wire shape — used by tests and any
    /// caller that doesn't want to thread state through.
    pub state: Option<crate::daemon::state::StateHandle>,
    /// Host paths used to persist `project_slug` updates to `config.toml`
    /// when the server reports a renamed `project_identifier` (`OPENDASH-510`).
    paths: Option<crate::util::paths::Paths>,
    /// Optional callback invoked after in-memory `project_slug` is updated so
    /// the supervisor can keep its live `RunnerInstance` config in sync.
    on_project_renamed: Option<ProjectRenamedCallback>,
    teardown_rx: Option<watch::Receiver<bool>>,
    /// Wake, network change and `pidash reconnect` notify this to cut a
    /// backoff wait short (PDASHOSS01-306). `notify_one` semantics, so a
    /// kick that lands mid-request still shortens the next wait.
    reconnect_kick: Option<Arc<tokio::sync::Notify>>,
    /// Session-open backoff + `runner_gone` confirmation.
    policy: ReconnectPolicy,
    inline_acks: VecDeque<String>,
    /// Bounded mid-dedupe (design.md §8 / Decision 21). At-least-once
    /// delivery + the PEL-replay path (`use_zero=True` on the first
    /// poll after session-open) means an `assign` / `cancel` / `decide`
    /// frame can legitimately arrive twice. Without dedupe the runner
    /// would re-execute side-effects each time, converting at-least-
    /// once delivery into at-least-once execution.
    mid_dedupe: MidDedupe,
    /// Per-poll request timeout (server's long-poll block + buffer),
    /// captured from the welcome envelope. Used to override the shared
    /// reqwest client's 60s default so an operator-bumped
    /// `LONG_POLL_INTERVAL_SECS` doesn't cause the client timeout to
    /// fire before the server's block_ms.
    long_poll_interval_secs: u64,
}

/// Maximum number of recently-seen `mid` values retained for daemon-side
/// inbound-frame dedupe. Sized so a multi-hour PEL replay storm fits
/// without churning the ring; ~36-byte UUID strings × 4096 ≈ 150 KiB
/// per running runner instance.
const MID_DEDUPE_CAPACITY: usize = 4096;

/// Hard upper bound on `long_poll_interval_secs` the daemon honors.
/// Server-side `LONG_POLL_INTERVAL_SECS` should also clamp to this; if
/// a misconfigured cloud sends a larger value the daemon caps it
/// locally so a single welcome can't lock us into a multi-minute
/// per-poll wait that masks real failures.
const MAX_LONG_POLL_INTERVAL_SECS: u64 = 55;
/// Fallback when welcome carries no value or the cloud cannot be
/// trusted. Matches the server's documented default.
const DEFAULT_LONG_POLL_INTERVAL_SECS: u64 = 25;
const POST_RETRY_ATTEMPTS: u8 = 8;
const POST_RETRY_INITIAL_DELAY: Duration = Duration::from_millis(500);
const POST_RETRY_MAX_DELAY: Duration = Duration::from_secs(30);

/// Bounded "have we seen this mid before?" set. Cap-bounded ring of
/// recent mids; when the ring is full, the oldest entry is evicted
/// from both the ring and the lookup set so memory stays predictable.
#[derive(Debug)]
struct MidDedupe {
    ring: VecDeque<String>,
    lookup: std::collections::HashSet<String>,
    capacity: usize,
}

impl MidDedupe {
    fn with_capacity(capacity: usize) -> Self {
        Self {
            ring: VecDeque::with_capacity(capacity),
            lookup: std::collections::HashSet::with_capacity(capacity),
            capacity,
        }
    }

    /// Returns `true` if `mid` was already in the ring (caller should
    /// drop the duplicate). Records `mid` if not. Empty mids are not
    /// recorded — we cannot dedupe what we cannot key on.
    fn record(&mut self, mid: &str) -> bool {
        if mid.is_empty() {
            return false;
        }
        if self.lookup.contains(mid) {
            return true;
        }
        if self.ring.len() >= self.capacity
            && let Some(evicted) = self.ring.pop_front()
        {
            self.lookup.remove(&evicted);
        }
        self.ring.push_back(mid.to_string());
        self.lookup.insert(mid.to_string());
        false
    }
}

#[derive(Debug, Clone)]
pub struct AckEntry {
    pub stream_id: String,
}

#[derive(Debug, Clone)]
pub struct InboundEnvelope {
    pub stream_id: Option<String>,
    pub env: Envelope<ServerMsg>,
}

/// How a [`HttpLoop::wait_retry`] wait ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RetryWait {
    /// The full delay elapsed.
    Elapsed,
    /// A reconnect kick arrived: retry now with a fresh backoff.
    Kicked,
    /// The runner was removed locally.
    Teardown,
    /// The daemon is shutting down.
    Shutdown,
}

/// Resolve once the teardown latch reads `true`. Never resolves without a
/// latch, or when its sender is dropped while still `false`.
async fn teardown_signalled(rx: Option<watch::Receiver<bool>>) {
    if let Some(mut rx) = rx
        && rx.wait_for(|removed| *removed).await.is_ok()
    {
        return;
    }
    std::future::pending::<()>().await
}

const SHUTDOWN_DURING_BOOTSTRAP: &str = "shutdown during bootstrap";

/// Bootstrap reports a daemon shutdown as an error; inside the poll loop
/// that is a clean exit, not a failure.
fn is_bootstrap_shutdown(err: &TransportError) -> bool {
    matches!(err, TransportError::Network(msg) if msg == SHUTDOWN_DURING_BOOTSTRAP)
}

/// Pure helper used by `HttpLoop::current_attach_body` so the refresh
/// logic is testable without standing up a full `RunnerCloudClient`.
fn refresh_attach_body(
    base: &AttachBody,
    status: WireStatus,
    in_flight: Option<Uuid>,
) -> AttachBody {
    let mut body = base.clone();
    body.status = PollStatus::from_wire(status, in_flight).status;
    body.in_flight_run = in_flight;
    body
}

impl HttpLoop {
    pub fn new(
        client: RunnerCloudClient,
        mailbox: mpsc::Sender<InboundEnvelope>,
        ack_rx: mpsc::UnboundedReceiver<AckEntry>,
        status_rx: watch::Receiver<WireStatus>,
        in_flight_rx: watch::Receiver<Option<Uuid>>,
        shutdown: Arc<tokio::sync::Notify>,
        attach_body: AttachBody,
    ) -> Self {
        Self::new_with_receipt(
            client,
            mailbox,
            ack_rx,
            status_rx,
            in_flight_rx,
            shutdown,
            attach_body,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn new_with_receipt(
        client: RunnerCloudClient,
        mailbox: mpsc::Sender<InboundEnvelope>,
        ack_rx: mpsc::UnboundedReceiver<AckEntry>,
        status_rx: watch::Receiver<WireStatus>,
        in_flight_rx: watch::Receiver<Option<Uuid>>,
        shutdown: Arc<tokio::sync::Notify>,
        attach_body: AttachBody,
        receipt_store: Option<Arc<crate::daemon::receipt::ReceiptStore>>,
    ) -> Self {
        Self {
            client,
            mailbox,
            ack_rx,
            status_rx,
            in_flight_rx,
            shutdown,
            attach_body,
            receipt_store,
            coordinator: None,
            state: None,
            paths: None,
            on_project_renamed: None,
            teardown_rx: None,
            reconnect_kick: None,
            policy: ReconnectPolicy::bootstrap(),
            inline_acks: VecDeque::new(),
            mid_dedupe: MidDedupe::with_capacity(MID_DEDUPE_CAPACITY),
            long_poll_interval_secs: DEFAULT_LONG_POLL_INTERVAL_SECS,
        }
    }

    /// Attach the daemon's state so `poll_once` can include the
    /// per-active-run observability snapshot when the
    /// `agent_observability_v1` flag is enabled.
    pub fn with_state(mut self, state: crate::daemon::state::StateHandle) -> Self {
        self.state = Some(state);
        self
    }

    /// Attach host paths so a server-announced project rename can rewrite
    /// this runner's `project_slug` in `config.toml` via `mutate_config`.
    pub fn with_paths(mut self, paths: crate::util::paths::Paths) -> Self {
        self.paths = Some(paths);
        self
    }

    /// Attach an optional hook notified with the new identifier whenever
    /// session open updates `project_slug` in memory.
    pub fn with_on_project_renamed<F>(mut self, f: F) -> Self
    where
        F: Fn(&str) + Send + Sync + 'static,
    {
        self.on_project_renamed = Some(Arc::new(f));
        self
    }

    /// Attach the per-runner teardown latch. When the runner is deliberately
    /// removed, its mailbox closes; treat that as expected teardown rather
    /// than a daemon-level invariant failure.
    pub fn with_teardown_rx(mut self, teardown_rx: watch::Receiver<bool>) -> Self {
        self.teardown_rx = Some(teardown_rx);
        self
    }

    /// Replace the reconnect policy (tests shrink its timings).
    pub fn with_policy(mut self, policy: ReconnectPolicy) -> Self {
        self.policy = policy;
        self
    }

    /// Attach the reconnect kick (see the `reconnect_kick` field).
    pub fn with_reconnect_kick(mut self, kick: Arc<tokio::sync::Notify>) -> Self {
        self.reconnect_kick = Some(kick);
        self
    }

    /// Attach the durable receipt store (NEWPIDASH-241 T4): every frame
    /// is committed to SQLite before any HTTP ACK leaves.
    pub fn with_receipt_store(
        mut self,
        receipt_store: Option<Arc<crate::daemon::receipt::ReceiptStore>>,
    ) -> Self {
        self.receipt_store = receipt_store;
        self
    }

    /// Attach the machine FIFO coordinator (NEWPIDASH-241 T2) so poll
    /// reports the held attempt token + capacity snapshot.
    pub fn with_coordinator(
        mut self,
        coordinator: Option<Arc<crate::daemon::run_queue::Coordinator>>,
    ) -> Self {
        self.coordinator = coordinator;
        self
    }

    fn teardown_error() -> TransportError {
        TransportError::LocalTeardown("runner removed locally".into())
    }

    /// Wait `delay` unless something more important happens first.
    async fn wait_retry(&self, delay: Duration) -> RetryWait {
        let shutdown = self.shutdown.clone();
        let kick = self.reconnect_kick.clone();
        tokio::select! {
            biased;
            _ = teardown_signalled(self.teardown_rx.clone()) => RetryWait::Teardown,
            _ = shutdown.notified() => RetryWait::Shutdown,
            _ = async {
                match &kick {
                    Some(kick) => kick.notified().await,
                    None => std::future::pending().await,
                }
            } => RetryWait::Kicked,
            _ = sleep(delay) => RetryWait::Elapsed,
        }
    }

    fn mailbox_closed_error(&self, err: impl std::fmt::Display) -> TransportError {
        if self.teardown_rx.as_ref().is_some_and(|rx| *rx.borrow()) {
            TransportError::LocalTeardown(format!("runner mailbox closed after teardown: {err}"))
        } else {
            TransportError::Local(format!("runner mailbox closed: {err}"))
        }
    }

    /// Build a fresh `AttachBody` snapshotting the current status and
    /// in-flight run from the watch receivers. The base body (version,
    /// os/arch, project_slug, host_label, agent_versions) is cloned from
    /// `self.attach_body`; the volatile `status` + `in_flight_run`
    /// fields are refreshed on every call.
    ///
    /// Without this refresh, session reconnects re-send the snapshot
    /// captured at daemon startup — when `in_flight_run` was None — and
    /// the cloud's heartbeat reaper kills any run that was assigned
    /// after startup but before the reconnect (`session_service.py`
    /// `reap_stale_busy_runs`).
    fn current_attach_body(&self) -> AttachBody {
        refresh_attach_body(
            &self.attach_body,
            *self.status_rx.borrow(),
            *self.in_flight_rx.borrow(),
        )
    }

    /// Run `ensure_access_token` then `open_session` until a session is
    /// open. Fatal-for-runner errors propagate. Everything else retries on
    /// [`ReconnectPolicy`]: transient failures back off 30 s → 5 m with
    /// jitter, and `runner_gone` answers retry every ~30 s until enough of
    /// them confirm the deletion, which returns
    /// [`TransportError::RunnerDeletedInCloud`]. A local teardown
    /// (`pidash runner remove`) stops the loop at once — mid-request or
    /// mid-wait — so a removed runner makes no further requests.
    /// Record a `409 project_mismatch` refusal on `state` (readiness +
    /// fatal disconnect reason) before exiting the loop.
    async fn note_project_mismatch(&self, expected: Option<&str>) {
        if let Some(state) = &self.state {
            let msg = crate::daemon::readiness::project_mismatch_message(expected);
            state.mark_readiness_project_mismatch(expected);
            state.note_fatal_disconnect(msg).await;
        }
    }

    /// If the server's open-session reply carries a non-empty
    /// `project_identifier` that differs from our current `project_slug`,
    /// update `attach_body`, in-memory state, and `config.toml` (`OPENDASH-510`).
    ///
    /// - Missing (`None`) or empty identifier: no-op (old server).
    /// - Same identifier: no-op (writes nothing).
    /// - Different identifier: updates `attach_body` + in-memory state, then
    ///   atomically rewrites only this runner's `[[runner]]` block via
    ///   `config::file::mutate_config`. A disk-write error logs a warning and
    ///   keeps running since the session is already open.
    async fn sync_project_identifier(&mut self, incoming: Option<&str>) {
        let Some(new_id) = incoming.map(str::trim).filter(|s| !s.is_empty()) else {
            return;
        };
        if self.attach_body.project_slug.as_deref() == Some(new_id) {
            return;
        }
        let old_id = self
            .attach_body
            .project_slug
            .clone()
            .unwrap_or_else(|| "(none)".to_string());
        let new_id_owned = new_id.to_string();
        self.attach_body.project_slug = Some(new_id_owned.clone());
        if let Some(state) = &self.state {
            state.set_project_slug(new_id_owned.clone()).await;
        }
        if let Some(cb) = &self.on_project_renamed {
            cb(&new_id_owned);
        }
        let runner_id = self.client.runner_id();
        if let Some(paths) = self.paths.clone() {
            let updated_slug = new_id_owned.clone();
            let write_res = tokio::task::spawn_blocking(move || {
                crate::config::file::mutate_config(&paths, |cfg| {
                    if let Some(r) = cfg.runners.iter_mut().find(|r| r.runner_id == runner_id) {
                        r.project_slug = Some(updated_slug);
                    }
                    Ok(())
                })
            })
            .await;
            match write_res {
                Ok(Ok(_)) => {
                    tracing::info!(
                        runner = %runner_id,
                        "project renamed {old_id} → {new_id_owned}; config updated",
                    );
                }
                Ok(Err(err)) => {
                    tracing::warn!(
                        runner = %runner_id,
                        error = %err,
                        "project renamed {old_id} → {new_id_owned}; failed to update config.toml, keeping session open",
                    );
                }
                Err(err) => {
                    tracing::warn!(
                        runner = %runner_id,
                        error = %err,
                        "project renamed {old_id} → {new_id_owned}; config update task failed, keeping session open",
                    );
                }
            }
        } else {
            tracing::info!(
                runner = %runner_id,
                "project renamed {old_id} → {new_id_owned}; config updated",
            );
        }
    }

    async fn bootstrap_with_retry(&mut self) -> Result<OpenSessionResponse, TransportError> {
        loop {
            let shutdown = self.shutdown.clone();
            let teardown = self.teardown_rx.clone();
            let attempt = async {
                self.client.ensure_access_token().await?;
                self.client.open_session(self.current_attach_body()).await
            };
            let result = tokio::select! {
                biased;
                _ = teardown_signalled(teardown) => return Err(Self::teardown_error()),
                _ = shutdown.notified() => {
                    return Err(TransportError::Network(SHUTDOWN_DURING_BOOTSTRAP.into()));
                }
                result = attempt => result,
            };
            let err = match result {
                Ok(session) => {
                    self.policy.on_success();
                    self.sync_project_identifier(session.project_identifier.as_deref())
                        .await;
                    if let Some(state) = &self.state {
                        state.note_session_open().await;
                    }
                    return Ok(session);
                }
                Err(err) if err.is_fatal_for_runner() => {
                    if let TransportError::ProjectMismatch { expected } = &err {
                        self.note_project_mismatch(expected.as_deref()).await;
                    }
                    tracing::warn!(
                        runner = %self.client.runner_id(),
                        "fatal error during bootstrap: {err}",
                    );
                    return Err(err);
                }
                Err(err) => err,
            };
            // Record the failure on the runner's state so a wedged runner
            // surfaces in `pidash status` / `doctor` as DISCONNECTED-with-a-
            // count instead of looking Idle.
            let consecutive = match &self.state {
                Some(state) => state.note_bootstrap_failure().await,
                None => 0,
            };
            self.wait_after_failure(&err, consecutive).await?;
        }
    }

    /// Feed one failed attempt to the policy and wait out its delay.
    /// `Ok(())` means "try again now"; `Err` ends the loop (purge,
    /// teardown, shutdown).
    async fn wait_after_failure(
        &mut self,
        err: &TransportError,
        consecutive: u32,
    ) -> Result<(), TransportError> {
        let runner = self.client.runner_id();
        let (delay, reason) = match self.policy.on_failure(err, std::time::Instant::now()) {
            RetryDecision::Purge { confirmations } => {
                return Err(TransportError::RunnerDeletedInCloud { confirmations });
            }
            RetryDecision::Retry { delay, reason } => (delay, reason),
        };
        let gone = self.policy.gone_count();
        if let Some(state) = &self.state {
            let next_retry_at = Utc::now()
                + chrono::Duration::from_std(delay).unwrap_or_else(|_| chrono::Duration::zero());
            state
                .note_retry_scheduled(next_retry_at, reason.clone(), gone)
                .await;
        }
        tracing::warn!(
            runner = %runner,
            backoff_secs = delay.as_secs(),
            consecutive_failures = consecutive,
            cloud_deleted_confirmations = gone,
            "bootstrap failed ({reason}); retrying: {err}",
        );
        match self.wait_retry(delay).await {
            RetryWait::Elapsed => Ok(()),
            RetryWait::Kicked => {
                tracing::info!(runner = %runner, "reconnect requested; retrying now");
                self.policy.on_kick();
                Ok(())
            }
            RetryWait::Teardown => Err(Self::teardown_error()),
            RetryWait::Shutdown => Err(TransportError::Network(SHUTDOWN_DURING_BOOTSTRAP.into())),
        }
    }

    pub async fn run(mut self) -> Result<(), TransportError> {
        // 1. Bootstrap: ensure bearer token, open session. Both calls
        // can hit transient network blips (request timeout, connection
        // reset, brief 5xx during cloud restart) — retry with backoff
        // so a single startup glitch doesn't kill the loop forever. Only
        // genuinely fatal errors (revoked creds, runner_id mismatch)
        // unwind here.
        let session = self.bootstrap_with_retry().await?;
        // Capture the server's long-poll interval (clamped) so the per-
        // request timeout in `RunnerCloudClient::poll` matches the
        // server's actual block deadline.
        self.long_poll_interval_secs = session
            .welcome
            .long_poll_interval_secs
            .unwrap_or(DEFAULT_LONG_POLL_INTERVAL_SECS)
            .min(MAX_LONG_POLL_INTERVAL_SECS);
        // 2. Hand welcome (and optional resume_ack) to the mailbox so
        //    the existing per-runner handlers ingest them as today.
        let welcome_body = ServerMsg::Welcome {
            server_time: session.welcome.server_time.unwrap_or_else(Utc::now),
            heartbeat_interval_secs: self.long_poll_interval_secs,
            protocol_version: session.welcome.protocol_version.unwrap_or(WIRE_VERSION),
            latest_runner_version: session.welcome.latest_runner_version.clone(),
            min_runner_version: session.welcome.min_runner_version.clone(),
        };
        self.mailbox
            .send(InboundEnvelope {
                stream_id: None,
                env: Envelope::for_runner(self.client.runner_id(), welcome_body),
            })
            .await
            .map_err(|e| self.mailbox_closed_error(e))?;
        if let Some(resume_body) = session.resume_ack
            && let Ok(parsed) = serde_json::from_value::<ServerMsg>(resume_body.clone())
        {
            self.mailbox
                .send(InboundEnvelope {
                    stream_id: None,
                    env: Envelope::for_runner(self.client.runner_id(), parsed),
                })
                .await
                .map_err(|e| self.mailbox_closed_error(e))?;
        }
        // Redelivery (design §6.3): an outstanding run the cloud still holds in
        // ASSIGNED/WAITING_FOR_WORKTREE that we did not report as in-flight —
        // i.e. the daemon restarted and lost its local queue. Inject it into
        // the mailbox as if it were a fresh `Assign`; the instance will lease
        // or enqueue it like any other assignment.
        if let Some(redeliver_body) = session.redeliver {
            match serde_json::from_value::<ServerMsg>(redeliver_body) {
                Ok(parsed) => {
                    tracing::info!(
                        runner = %self.client.runner_id(),
                        "session open redelivered an outstanding run"
                    );
                    self.mailbox
                        .send(InboundEnvelope {
                            stream_id: None,
                            env: Envelope::for_runner(self.client.runner_id(), parsed),
                        })
                        .await
                        .map_err(|e| self.mailbox_closed_error(e))?;
                }
                Err(err) => {
                    tracing::warn!(
                        runner = %self.client.runner_id(),
                        error = %err,
                        "ignoring unparseable redeliver payload from session open"
                    );
                }
            }
        }

        let mut poll_backoff = Backoff::poll();
        let mut consecutive_evictions = 0u32;
        // Consecutive transient poll failures on the established session;
        // non-zero means status currently shows the runner DISCONNECTED.
        let mut consecutive_poll_failures = 0u32;
        loop {
            let shutdown = self.shutdown.clone();
            let teardown = self.teardown_rx.clone();
            let result = tokio::select! {
                biased;
                _ = teardown_signalled(teardown) => return Err(Self::teardown_error()),
                _ = shutdown.notified() => break,
                result = self.poll_once() => result,
            };
            let wait = match result {
                Ok(()) => {
                    poll_backoff.reset();
                    consecutive_evictions = 0;
                    if consecutive_poll_failures > 0 {
                        tracing::info!(
                            runner = %self.client.runner_id(),
                            failures = consecutive_poll_failures,
                            "cloud reachable again; poll recovered",
                        );
                        consecutive_poll_failures = 0;
                        if let Some(state) = &self.state {
                            state.note_poll_recovered().await;
                        }
                    }
                    continue;
                }
                Err(err) if err.is_fatal_for_runner() => {
                    if let TransportError::ProjectMismatch { expected } = &err {
                        self.note_project_mismatch(expected.as_deref()).await;
                    }
                    tracing::warn!(runner = %self.client.runner_id(), "fatal transport error: {err}");
                    return Err(err);
                }
                Err(TransportError::SessionEvicted { reason }) => {
                    // Another session opened for this runner_id and the
                    // cloud closed ours. Reopen and continue. Back off
                    // exponentially on repeats so a competing daemon
                    // doesn't pin us in a thrash loop.
                    consecutive_evictions = consecutive_evictions.saturating_add(1);
                    let backoff =
                        Duration::from_secs((1u64 << consecutive_evictions.min(5)).min(30));
                    tracing::warn!(
                        runner = %self.client.runner_id(),
                        consecutive = consecutive_evictions,
                        backoff_secs = backoff.as_secs(),
                        "session evicted ({reason}); reopening",
                    );
                    match self.wait_retry(backoff).await {
                        RetryWait::Teardown => return Err(Self::teardown_error()),
                        RetryWait::Shutdown => break,
                        RetryWait::Elapsed | RetryWait::Kicked => {}
                    }
                    match self.client.open_session(self.current_attach_body()).await {
                        Ok(reopened) => {
                            self.sync_project_identifier(reopened.project_identifier.as_deref())
                                .await;
                        }
                        Err(e) if e.is_fatal_for_runner() => {
                            if let TransportError::ProjectMismatch { expected } = &e {
                                self.note_project_mismatch(expected.as_deref()).await;
                            }
                            tracing::warn!(
                                runner = %self.client.runner_id(),
                                "fatal error reopening after eviction: {e}",
                            );
                            return Err(e);
                        }
                        Err(e) => {
                            tracing::warn!(
                                runner = %self.client.runner_id(),
                                "reopen after eviction failed: {e}",
                            );
                        }
                    }
                    continue;
                }
                Err(TransportError::RunnerGone) => {
                    // Deleted in the cloud while our session was live and
                    // the RemoveRunner frame never reached us. Confirm it
                    // the same way bootstrap does: count this answer, then
                    // keep re-opening until the policy purges or a session
                    // opens again.
                    tracing::warn!(
                        runner = %self.client.runner_id(),
                        "cloud says this runner is gone; confirming before removing it locally",
                    );
                    // Not connected while confirming, so status shows
                    // `DELETED in cloud (removing: n/10)`.
                    consecutive_poll_failures = 0;
                    if let Some(state) = &self.state {
                        state.set_connected(false).await;
                    }
                    match self
                        .wait_after_failure(&TransportError::RunnerGone, 0)
                        .await
                    {
                        Ok(()) => {}
                        Err(err) if is_bootstrap_shutdown(&err) => break,
                        Err(err) => return Err(err),
                    }
                    match self.bootstrap_with_retry().await {
                        Ok(_) => {
                            if let Some(state) = &self.state {
                                state.set_connected(true).await;
                            }
                        }
                        Err(err) if is_bootstrap_shutdown(&err) => break,
                        Err(err) => return Err(err),
                    }
                    poll_backoff.reset();
                    continue;
                }
                Err(err) => {
                    // Transient: long-poll timeout, transient 5xx, token
                    // refresh window, etc. Back off and retry on the
                    // EXISTING session — do NOT reopen, because each
                    // reopen evicts our own prior session and a long-poll
                    // already in flight against it would surface as
                    // SessionEvicted on the next loop iteration.
                    let delay = match &err {
                        TransportError::RateLimited {
                            retry_after: Some(after),
                        } => (*after).max(jittered(poll_backoff.next_base())),
                        _ => jittered(poll_backoff.next_base()),
                    };
                    consecutive_poll_failures = consecutive_poll_failures.saturating_add(1);
                    if let Some(state) = &self.state {
                        let next_retry_at = Utc::now()
                            + chrono::Duration::from_std(delay)
                                .unwrap_or_else(|_| chrono::Duration::zero());
                        state
                            .note_poll_failure(next_retry_at, failure_reason(&err))
                            .await;
                    }
                    if consecutive_poll_failures == 1 {
                        tracing::warn!(
                            runner = %self.client.runner_id(),
                            backoff_secs = delay.as_secs(),
                            "poll failed; runner disconnected until the cloud answers: {err}",
                        );
                    } else if err.is_recoverable() {
                        tracing::debug!(
                            runner = %self.client.runner_id(),
                            backoff_secs = delay.as_secs(),
                            "recoverable transport error: {err}",
                        );
                    } else {
                        tracing::error!(
                            runner = %self.client.runner_id(),
                            backoff_secs = delay.as_secs(),
                            "transport error: {err}",
                        );
                    }
                    self.wait_retry(delay).await
                }
            };
            match wait {
                RetryWait::Elapsed => {}
                RetryWait::Kicked => poll_backoff.reset(),
                RetryWait::Teardown => return Err(Self::teardown_error()),
                RetryWait::Shutdown => break,
            }
        }
        let _ = self.client.close_session().await;
        Ok(())
    }

    async fn poll_once(&mut self) -> Result<(), TransportError> {
        let mut acks = Vec::new();
        while let Some(stream_id) = self.inline_acks.pop_front() {
            acks.push(stream_id);
        }
        while let Ok(entry) = self.ack_rx.try_recv() {
            acks.push(entry.stream_id);
        }
        let wire_status = *self.status_rx.borrow();
        let in_flight = *self.in_flight_rx.borrow();
        let status = match self.state.as_ref() {
            Some(state) => {
                let status = if state.agent_observability_v1() {
                    let snapshot = state.observability_snapshot().await;
                    let approvals = state.approvals_pending_value().await;
                    PollStatus::from_state(wire_status, in_flight, true, snapshot, approvals)
                } else {
                    PollStatus::from_wire(wire_status, in_flight)
                };
                status.with_agent_health(in_flight, state.agent_health().await)
            }
            None => PollStatus::from_wire(wire_status, in_flight),
        };
        // Machine capacity (NEWPIDASH-241 T2): report the held attempt
        // token + snapshot when the coordinator holds this run.
        let status = match (self.coordinator.as_ref(), in_flight) {
            (Some(coord), Some(run_id)) => {
                let mut s = status;
                if let Some(token) = coord.held_token(run_id) {
                    s.held_assignment_token = Some(token);
                }
                if let Some(phase) = coord.held_phase(run_id) {
                    let counts = coord.counts();
                    let phase = if phase == "waiting" {
                        "waiting_for_capacity".to_string()
                    } else {
                        "preparing".to_string()
                    };
                    s.capacity = Some(PollCapacity {
                        phase,
                        revision: counts.revision,
                        queued_at: coord.queued_at_rfc3339(run_id),
                        queue_position: coord.position(run_id).map(|p| p as u64),
                        active: Some(counts.active as u64),
                        limit: Some(counts.limit as u64),
                    });
                }
                s
            }
            _ => status,
        };
        let resp = self
            .client
            .poll(acks, status, self.long_poll_interval_secs)
            .await?;
        for msg in resp.messages {
            self.dispatch(msg).await?;
        }
        Ok(())
    }

    async fn dispatch(&mut self, msg: PollMessage) -> Result<(), TransportError> {
        let stream_id = msg.stream_id.clone();
        let runner_id = self.client.runner_id();
        // NEWPIDASH-241 T4: durable receipt-before-ACK. Committed = SQLite
        // commit precedes any HTTP ACK; pending dedupe stays in-memory.
        if let Some(store) = self.receipt_store.as_ref() {
            match store.record_before_ack(&msg.mid, std::slice::from_ref(&stream_id), None, false) {
                Ok(crate::daemon::receipt::ReceiptResult::AlreadyCommitted { .. })
                | Ok(crate::daemon::receipt::ReceiptResult::Tombstone) => {
                    tracing::debug!(runner = %runner_id, mid = %msg.mid, kind = ?msg.kind, "durable duplicate acked");
                    self.inline_acks.push_back(stream_id);
                    return Ok(());
                }
                Ok(crate::daemon::receipt::ReceiptResult::Pending) => {
                    // Join stream list without ACK (in-memory pending on HttpLoop owner)
                    tracing::debug!(runner = %runner_id, mid = %msg.mid, "pending duplicate joins stream list");
                    return Ok(());
                }
                Ok(crate::daemon::receipt::ReceiptResult::Committed { .. }) => {
                    // Committed before ACK; fall through to dispatch
                }
                Err(e) => {
                    tracing::warn!(runner = %runner_id, "receipt store error: {e}; storage_blocked");
                    // Fail closed when enabled: do not ACK, retry
                    return Err(TransportError::Local(format!("storage_blocked: {e}")));
                }
            }
        }
        // At-least-once delivery (design.md §8): a frame the daemon
        // already executed can reappear via PEL replay or stream
        // retries. Drop duplicates by `mid` before they reach the
        // mailbox, but still inline-ack the stream entry so the
        // cloud's outbox doesn't grow unbounded.
        if self.mid_dedupe.record(&msg.mid) {
            tracing::debug!(
                runner = %runner_id,
                mid = %msg.mid,
                kind = ?msg.kind,
                "dropping duplicate inbound frame"
            );
            self.inline_acks.push_back(stream_id);
            return Ok(());
        }
        // Decode the body's "type" field via the ServerMsg enum.
        let parsed: Result<ServerMsg, _> = serde_json::from_value(msg.body.clone());
        match parsed {
            Ok(ServerMsg::ForceRefresh { .. }) => {
                if let Err(e) = self.client.force_refresh_inline().await {
                    tracing::error!(runner = %runner_id, "force_refresh failed: {e}");
                }
                self.inline_acks.push_back(stream_id);
            }
            Ok(parsed_body) => {
                let env = Envelope::<ServerMsg> {
                    version: WIRE_VERSION,
                    message_id: parse_uuid(&msg.mid).unwrap_or_else(Uuid::new_v4),
                    runner_id: Some(runner_id),
                    body: parsed_body,
                };
                if let Err(e) = self
                    .mailbox
                    .send(InboundEnvelope {
                        stream_id: Some(stream_id),
                        env,
                    })
                    .await
                {
                    tracing::warn!(runner = %runner_id, "mailbox send failed: {e}");
                    return Err(self.mailbox_closed_error(e));
                }
            }
            Err(err) => {
                tracing::warn!(
                    runner = %runner_id,
                    "failed to parse server message {kind:?}: {err}",
                    kind = msg.kind,
                );
            }
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn parse_iso(raw: &str) -> Result<DateTime<Utc>, TransportError> {
    DateTime::parse_from_rfc3339(raw)
        .map(|dt| dt.with_timezone(&Utc))
        .map_err(|e| TransportError::Protocol(format!("parse iso8601 {raw:?}: {e}")))
}

fn parse_uuid(raw: &str) -> Option<Uuid> {
    Uuid::parse_str(raw).ok()
}

/// Classify a failed reqwest send into the most specific `TransportError`.
/// `is_timeout()` (request deadline elapsed — a server that never answered)
/// and `is_connect()` (couldn't open the connection at all) are separated
/// from the generic `Network` bucket so operators can tell a server-side
/// hang apart from a local connectivity failure. reqwest reports BOTH as the
/// same opaque "error sending request for url …" `Display`, which is exactly
/// what made a 60s server hang look like a dropped network link.
fn classify_send_error(e: reqwest::Error) -> TransportError {
    if e.is_timeout() {
        TransportError::Timeout(e.to_string())
    } else if e.is_connect() {
        TransportError::Connect(e.to_string())
    } else {
        TransportError::Network(e.to_string())
    }
}

/// The machine-readable code in a DRF-style JSON error body
/// (`{"detail": "..."}`, or `error` / `code`). `None` for non-JSON bodies
/// such as a proxy's HTML error page.
fn json_error_code(body: &str) -> Option<String> {
    let value: Json = serde_json::from_str(body.trim()).ok()?;
    let obj = value.as_object()?;
    ["detail", "error", "code"]
        .iter()
        .find_map(|key| obj.get(*key).and_then(Json::as_str))
        .map(str::to_string)
}

fn map_auth_error(status: StatusCode, body: &str) -> TransportError {
    // `runner_gone` counts toward deleting the runner locally, so only an
    // exact 401 whose JSON body carries that code qualifies — never a
    // substring match, a proxy page, or any other status.
    if status == StatusCode::UNAUTHORIZED && json_error_code(body).as_deref() == Some("runner_gone")
    {
        return TransportError::RunnerGone;
    }
    if status == StatusCode::UNAUTHORIZED {
        if body.contains("access_token_expired") {
            return TransportError::AccessTokenExpired;
        }
        if body.contains("refresh_token_replayed") {
            return TransportError::RefreshTokenReplayed;
        }
        if body.contains("membership_revoked") {
            return TransportError::MembershipRevoked;
        }
        if body.contains("machine_token_revoked") {
            return TransportError::MachineTokenRevoked;
        }
        if json_error_code(body).as_deref() == Some("machine_token_expired") {
            return TransportError::MachineTokenExpired;
        }
        if body.contains("dev_machine_revoked") {
            return TransportError::DevMachineRevoked;
        }
        if body.contains("runner_revoked") {
            return TransportError::RunnerRevoked;
        }
        if body.contains("invalid_refresh_token") {
            return TransportError::InvalidRefreshToken;
        }
    }
    if status == StatusCode::FORBIDDEN && body.contains("runner_id_mismatch") {
        return TransportError::RunnerIdMismatch;
    }
    if status == StatusCode::TOO_MANY_REQUESTS {
        return TransportError::RateLimited { retry_after: None };
    }
    TransportError::Server {
        status: status.as_u16(),
        body: body.chars().take(256).collect(),
    }
}

fn parse_dev_machine_merged(body: &str) -> Option<Uuid> {
    let parsed: Json = serde_json::from_str(body).ok()?;
    if parsed.get("error").and_then(Json::as_str) != Some("dev_machine_merged") {
        return None;
    }
    let id = parsed.get("dev_machine_id").and_then(Json::as_str)?;
    Uuid::parse_str(id).ok()
}

/// Map an HTTP 409 Conflict body:
/// - `{"error":"dev_machine_merged","dev_machine_id":"..."}` becomes
///   [`TransportError::DevMachineMerged`] (`OPENDASH-516`);
/// - `{"error":"project_mismatch","expected":"..."}` becomes the non-retrying
///   [`TransportError::ProjectMismatch`] (`OPENDASH-510`);
/// - any other 409 remains [`TransportError::SessionEvicted`] so real evictions
///   keep their backoff-and-reopen loop.
fn map_conflict_error(body: &str) -> TransportError {
    if let Some(dev_machine_id) = parse_dev_machine_merged(body) {
        return TransportError::DevMachineMerged { dev_machine_id };
    }
    if let Ok(parsed) = serde_json::from_str::<Json>(body)
        && parsed.get("error").and_then(Json::as_str) == Some("project_mismatch")
    {
        let expected = parsed
            .get("expected")
            .and_then(Json::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        return TransportError::ProjectMismatch { expected };
    }
    TransportError::SessionEvicted {
        reason: body.chars().take(256).collect(),
    }
}

fn map_session_error(status: StatusCode, body: &str) -> TransportError {
    if status == StatusCode::CONFLICT {
        return map_conflict_error(body);
    }
    map_auth_error(status, body)
}

/// Inputs for CLI-initiated runner creation.
pub struct CreateRunnerRequest<'a> {
    pub api_token: &'a str,
    pub dev_machine_id: &'a Uuid,
    pub workspace_slug: Option<&'a str>,
    pub project: &'a str,
    pub host_label: &'a str,
    pub name: Option<&'a str>,
    pub pod: Option<&'a str>,
    /// `Some("engine")` creates an Open Dash Agent runner (design §5); the
    /// server then assigns the name and requires a live engine credential.
    /// `None` keeps the request byte-identical to before.
    pub agent_kind: Option<&'a str>,
}

/// Public helper to create a runner with the user-scoped CLI `APIToken`.
///
/// `pidash auth login` populates `[cli].token`. Once that token exists,
/// `pidash runner add` can mint a runner directly without the one-time
/// enrollment-token paste. `workspace_slug` is optional: the cloud falls back
/// to the caller's single workspace membership when omitted.
pub async fn create_runner(
    transport: &SharedHttpTransport,
    req: CreateRunnerRequest<'_>,
) -> Result<EnrollResponse, TransportError> {
    let url = format!("{}/api/v1/runner/runners/", transport.cloud_url());
    let mut body = serde_json::json!({
        "project": req.project,
        "dev_machine_id": req.dev_machine_id,
        "host_label": req.host_label,
    });
    if let Some(ws) = req.workspace_slug {
        body["workspace_slug"] = Json::String(ws.to_string());
    }
    if let Some(n) = req.name {
        body["name"] = Json::String(n.to_string());
    }
    if let Some(p) = req.pod {
        body["pod"] = Json::String(p.to_string());
    }
    if let Some(kind) = req.agent_kind {
        body["agent_kind"] = Json::String(kind.to_string());
    }
    if let Some(fp) = crate::util::machine_fingerprint::machine_fingerprint() {
        body["machine_fingerprint"] = Json::String(fp);
    }
    let resp = transport
        .http()
        .post(&url)
        .header("X-Api-Key", req.api_token)
        .json(&body)
        .send()
        .await
        .map_err(classify_send_error)?;
    let status = resp.status();
    if !status.is_success() {
        let body = resp.text().await.unwrap_or_default();
        return Err(map_auth_error(status, &body));
    }
    resp.json::<EnrollResponse>()
        .await
        .map_err(|e| TransportError::Protocol(format!("create_runner body: {e}")))
}

pub async fn enroll_runner(
    transport: &SharedHttpTransport,
    enrollment_token: &str,
    host_label: &str,
    name: Option<&str>,
) -> Result<EnrollResponse, TransportError> {
    let url = format!("{}/api/v1/runner/runners/enroll/", transport.cloud_url());
    let mut body = serde_json::json!({
        "enrollment_token": enrollment_token,
        "host_label": host_label,
    });
    if let Some(n) = name {
        body["name"] = Json::String(n.to_string());
    }
    if let Some(fp) = crate::util::machine_fingerprint::machine_fingerprint() {
        body["machine_fingerprint"] = Json::String(fp);
    }
    let resp = transport
        .http()
        .post(&url)
        .json(&body)
        .send()
        .await
        .map_err(classify_send_error)?;
    let status = resp.status();
    if !status.is_success() {
        let body = resp.text().await.unwrap_or_default();
        return Err(map_auth_error(status, &body));
    }
    resp.json::<EnrollResponse>()
        .await
        .map_err(|e| TransportError::Protocol(format!("enroll body: {e}")))
}

// ---------------------------------------------------------------------------
// Machine control session (dev-machine scoped)
// ---------------------------------------------------------------------------

/// Response of `POST /api/v1/runner/dev-machines/<mid>/sessions/`.
#[derive(Debug, Clone, Deserialize)]
pub struct MachineOpenResponse {
    pub session_id: Uuid,
    #[serde(default)]
    pub welcome: Json,
}

/// HTTP client for the per-dev-machine control session.
///
/// The machine-scoped twin of the per-runner session methods on
/// `RunnerCloudClient`, but far simpler: the shared `mt_` MachineToken
/// is a long-lived bearer (no access-token refresh dance) and there is
/// no per-runner state to attach. Exists even when the machine hosts
/// zero runners — that's the whole point (cloud-driven first-runner
/// creation).
#[derive(Clone)]
pub struct MachineClient {
    transport: SharedHttpTransport,
    dev_machine_id: Uuid,
    machine_token: String,
}

impl MachineClient {
    pub fn new(
        transport: SharedHttpTransport,
        dev_machine_id: Uuid,
        machine_token: String,
    ) -> Self {
        Self {
            transport,
            dev_machine_id,
            machine_token,
        }
    }

    pub fn dev_machine_id(&self) -> Uuid {
        self.dev_machine_id
    }

    pub fn transport(&self) -> &SharedHttpTransport {
        &self.transport
    }

    pub fn machine_token(&self) -> &str {
        &self.machine_token
    }

    fn base(&self) -> String {
        format!(
            "{}/api/v1/runner/dev-machines/{}",
            self.transport.cloud_url(),
            self.dev_machine_id
        )
    }

    /// `POST …/sessions/` — open (or take over) the machine session.
    pub async fn open_session(&self) -> Result<MachineOpenResponse, TransportError> {
        let url = format!("{}/sessions/", self.base());
        let mut body = serde_json::json!({});
        if let Some(fp) = crate::util::machine_fingerprint::machine_fingerprint() {
            body["machine_fingerprint"] = Json::String(fp);
        }
        let resp = self
            .transport
            .http()
            .post(&url)
            .header(AUTHORIZATION, format!("Bearer {}", self.machine_token))
            .json(&body)
            .send()
            .await
            .map_err(classify_send_error)?;
        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(map_session_error(status, &body));
        }
        resp.json::<MachineOpenResponse>()
            .await
            .map_err(|e| TransportError::Protocol(format!("machine session body: {e}")))
    }

    /// `POST …/sessions/<sid>/poll` — long-poll for control messages.
    /// Mirrors the per-runner poll's 409→SessionEvicted mapping and
    /// per-request timeout override.
    pub async fn poll(
        &self,
        session_id: &Uuid,
        ack: Vec<String>,
        long_poll_interval_secs: u64,
    ) -> Result<PollResponse, TransportError> {
        self.poll_with(
            session_id,
            crate::cloud::protocol::MachinePollBody {
                ack,
                engine_state: None,
            },
            long_poll_interval_secs,
        )
        .await
    }

    /// [`Self::poll`] with the whole heartbeat body, including the
    /// machine's `engine_state`.
    pub async fn poll_with(
        &self,
        session_id: &Uuid,
        body: crate::cloud::protocol::MachinePollBody,
        long_poll_interval_secs: u64,
    ) -> Result<PollResponse, TransportError> {
        let url = format!("{}/sessions/{}/poll", self.base(), session_id);
        let request_timeout = Duration::from_secs(long_poll_interval_secs.saturating_add(5));
        let resp = self
            .transport
            .http()
            .post(&url)
            .header(AUTHORIZATION, format!("Bearer {}", self.machine_token))
            .json(&body)
            .timeout(request_timeout)
            .send()
            .await
            .map_err(classify_send_error)?;
        let status = resp.status();
        if status == StatusCode::CONFLICT {
            let body = resp.text().await.unwrap_or_default();
            return Err(map_conflict_error(&body));
        }
        if !status.is_success() {
            let headers = resp.headers().clone();
            let body = resp.text().await.unwrap_or_default();
            return Err(with_retry_after(map_auth_error(status, &body), &headers));
        }
        resp.json::<PollResponse>()
            .await
            .map_err(|e| TransportError::Protocol(format!("machine poll body: {e}")))
    }

    /// `DELETE …/sessions/<sid>/` — best-effort clean shutdown.
    pub async fn close_session(&self, session_id: &Uuid) {
        let url = format!("{}/sessions/{}/", self.base(), session_id);
        let _ = self
            .transport
            .http()
            .delete(&url)
            .header(AUTHORIZATION, format!("Bearer {}", self.machine_token))
            .send()
            .await;
    }

    /// `POST …/commands/<request_id>/result/` — report a machine
    /// command's outcome so the web UI's status poll can complete.
    pub async fn post_command_result(
        &self,
        request_id: &str,
        body: &Json,
    ) -> Result<(), TransportError> {
        let url = format!("{}/commands/{}/result/", self.base(), request_id);
        let resp = self
            .transport
            .http()
            .post(&url)
            .header(AUTHORIZATION, format!("Bearer {}", self.machine_token))
            .json(body)
            .send()
            .await
            .map_err(classify_send_error)?;
        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(map_auth_error(status, &body));
        }
        Ok(())
    }
}

/// Read a per-runner `credentials.toml` from disk and return a
/// `CredentialsHandle` ready for use with `RunnerCloudClient`. Centralised
/// here so the supervisor and the CLI/TUI remove flow share one parser.
pub async fn load_runner_credentials_from(
    path: PathBuf,
    runner_name: &str,
) -> Result<CredentialsHandle, TransportError> {
    let raw = tokio::fs::read_to_string(&path)
        .await
        .map_err(|e| TransportError::Network(format!("reading {path:?}: {e}")))?;
    let parsed: toml::Value = toml::from_str(&raw)
        .map_err(|e| TransportError::Protocol(format!("parsing {path:?}: {e}")))?;
    let runner_id = parsed
        .get("runner")
        .and_then(|v| v.get("id"))
        .and_then(toml::Value::as_str)
        .ok_or_else(|| TransportError::Protocol(format!("{path:?} missing runner.id")))?;
    let refresh_token = parsed
        .get("refresh")
        .and_then(|v| v.get("token"))
        .and_then(toml::Value::as_str)
        .ok_or_else(|| TransportError::Protocol(format!("{path:?} missing refresh.token")))?;
    let generation = parsed
        .get("refresh")
        .and_then(|v| v.get("generation"))
        .and_then(toml::Value::as_integer)
        .ok_or_else(|| TransportError::Protocol(format!("{path:?} missing refresh.generation")))?;
    let runner_id = Uuid::parse_str(runner_id)
        .map_err(|e| TransportError::Protocol(format!("invalid runner.id in {path:?}: {e}")))?;
    Ok(CredentialsHandle::new(
        path,
        RunnerCredentials {
            runner_id,
            name: runner_name.to_string(),
            refresh_token: refresh_token.to_string(),
            refresh_token_generation: generation as u64,
        },
    ))
}

pub async fn write_runner_credentials(
    path: PathBuf,
    creds: RunnerCredentials,
) -> Result<(), TransportError> {
    let handle = CredentialsHandle::new(path, creds.clone());
    handle
        .rotate(creds.refresh_token.clone(), creds.refresh_token_generation)
        .await
        .map_err(|e| TransportError::Network(e.to_string()))
}

/// Self-revoke a runner cloud-side via the machine-token auth surface.
/// `DELETE /api/v1/runner/runners/<rid>/`. Idempotent on the server:
/// re-issuing against an already-deleted runner returns 401 (the bearer
/// no longer resolves), which we map back to `Ok(())` so callers don't
/// need to special-case the second invocation. Caller is responsible
/// for cleaning up local state afterwards.
pub async fn revoke_runner_self(client: &RunnerCloudClient) -> Result<(), TransportError> {
    let token = client.ensure_access_token().await?;
    let url = format!(
        "{}/api/v1/runner/runners/{}/",
        client.transport().cloud_url(),
        client.runner_id(),
    );
    let resp = client
        .transport()
        .http()
        .delete(&url)
        .header("Authorization", format!("Bearer {}", token.raw))
        .header("X-Runner-Id", client.runner_id().to_string())
        .send()
        .await
        .map_err(classify_send_error)?;
    let status = resp.status();
    if status.is_success() || status == StatusCode::NOT_FOUND || status == StatusCode::UNAUTHORIZED
    {
        return Ok(());
    }
    let body = resp.text().await.unwrap_or_default();
    Err(map_auth_error(status, &body))
}

#[derive(Debug, Clone, Deserialize)]
pub struct EnrollResponse {
    pub runner_id: Uuid,
    pub runner_name: String,
    pub refresh_token: String,
    pub access_token: String,
    pub access_token_expires_at: String,
    pub refresh_token_generation: u64,
    pub workspace_slug: String,
    #[serde(default)]
    pub pod_slug: String,
    #[serde(default)]
    pub project_identifier: String,
    pub long_poll_interval_secs: u64,
    pub protocol_version: u32,
    #[serde(default)]
    pub machine_token: Option<String>,
    #[serde(default)]
    pub machine_token_minted: bool,
    /// Whether the server created this runner in this call. `Some(false)`
    /// when it answered with a runner it already had (a repeated engine
    /// add for the same machine and project). Servers that predate the
    /// field leave it out; they never return an existing runner.
    #[serde(default)]
    pub created: Option<bool>,
    /// The surviving dev machine id the server resolved for this computer,
    /// when returned (OPENDASH-516).
    #[serde(default)]
    pub dev_machine_id: Option<Uuid>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn access_token_expiry_logic() {
        let token = AccessToken {
            raw: "x".into(),
            expires_at: Utc::now() + chrono::Duration::seconds(120),
        };
        assert!(!token.is_expired(60));
        assert!(token.is_expired(121));
    }

    #[test]
    fn map_session_error_parses_dev_machine_merged() {
        let survivor = Uuid::new_v4();
        let body = serde_json::json!({
            "error": "dev_machine_merged",
            "dev_machine_id": survivor,
        })
        .to_string();
        match map_session_error(StatusCode::CONFLICT, &body) {
            TransportError::DevMachineMerged { dev_machine_id } => {
                assert_eq!(dev_machine_id, survivor);
            }
            other => panic!("expected DevMachineMerged, got {other:?}"),
        }
        match map_session_error(
            StatusCode::CONFLICT,
            r#"{"error":"session_evicted","reason":"evicted_by_new_session"}"#,
        ) {
            TransportError::SessionEvicted { .. } => {}
            other => panic!("expected SessionEvicted, got {other:?}"),
        }
    }

    /// The session-open response's `redeliver` payload (design §6.3) must
    /// parse and decode as a `ServerMsg::Assign` — this is the exact shape the
    /// cloud's `_build_assign_msg` emits.
    #[test]
    fn open_session_response_redeliver_decodes_as_assign() {
        let run_id = Uuid::new_v4();
        let raw = serde_json::json!({
            "session_id": Uuid::new_v4(),
            "welcome": { "server_time": Utc::now() },
            "resume_ack": null,
            "redeliver": {
                "v": 1,
                "type": "assign",
                "run_id": run_id,
                "work_item_id": null,
                "prompt": "do the thing",
                "repo_url": null,
                "repo_ref": null,
                "git_work_branch": "feat/x",
                "expected_codex_model": null,
                "approval_policy_overrides": null,
                "deadline": null,
            },
        });
        let parsed: OpenSessionResponse = serde_json::from_value(raw).expect("parse response");
        let redeliver = parsed.redeliver.expect("redeliver present");
        let msg: ServerMsg = serde_json::from_value(redeliver).expect("decode as ServerMsg");
        match msg {
            ServerMsg::Assign {
                run_id: rid,
                git_work_branch,
                ..
            } => {
                assert_eq!(rid, run_id);
                assert_eq!(git_work_branch.as_deref(), Some("feat/x"));
            }
            other => panic!("expected Assign, got {other:?}"),
        }
    }

    /// Old runners must keep decoding session-open responses that lack the
    /// `redeliver` key (and vice versa — the field is additive).
    #[test]
    fn open_session_response_without_redeliver_still_decodes() {
        let raw = serde_json::json!({
            "session_id": Uuid::new_v4(),
            "welcome": { "server_time": Utc::now() },
        });
        let parsed: OpenSessionResponse = serde_json::from_value(raw).expect("parse response");
        assert!(parsed.redeliver.is_none());
        assert!(parsed.resume_ack.is_none());
    }

    #[test]
    fn timeout_and_connect_are_recoverable_not_fatal() {
        for err in [
            TransportError::Timeout("deadline".into()),
            TransportError::Connect("refused".into()),
        ] {
            assert!(err.is_recoverable(), "{err} should be retried, not unwound");
            assert!(!err.is_fatal_for_runner(), "{err} must not kill the runner");
        }
    }

    /// `classify_send_error` is the whole point of the timeout/connect split:
    /// a server that accepts the request but never answers (→ request timeout)
    /// must NOT be reported as the same thing as a connection that can't be
    /// established. Both surface from reqwest as the identical opaque
    /// "error sending request for url …" string, so we lean on reqwest's
    /// `is_timeout()` / `is_connect()` predicates instead.
    #[tokio::test]
    async fn classify_send_error_separates_timeout_from_connect() {
        use std::time::Duration;

        // --- Timeout: accept the connection but never respond. ---
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let mut held = Vec::new();
            loop {
                if let Ok((stream, _)) = listener.accept().await {
                    held.push(stream); // keep the socket open, send nothing
                }
            }
        });
        let client = reqwest::Client::builder()
            .timeout(Duration::from_millis(200))
            .build()
            .unwrap();
        let err = client
            .get(format!("http://{addr}/"))
            .send()
            .await
            .expect_err("request should time out");
        assert!(
            matches!(classify_send_error(err), TransportError::Timeout(_)),
            "a hung server must classify as Timeout",
        );

        // --- Connect: bind then free the port so the connection is refused. ---
        let dead = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let dead_addr = dead.local_addr().unwrap();
        drop(dead);
        let err = client
            .get(format!("http://{dead_addr}/"))
            .send()
            .await
            .expect_err("connection should be refused");
        assert!(
            matches!(classify_send_error(err), TransportError::Connect(_)),
            "a refused connection must classify as Connect",
        );
    }

    #[tokio::test]
    async fn cancelling_refresh_waiter_does_not_poison_future_refreshes() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((stream, _)) = listener.accept().await {
                held.push(stream);
            }
        });

        let runner_id = Uuid::new_v4();
        let tmp = tempfile::tempdir().unwrap();
        let creds = CredentialsHandle::new(
            tmp.path().join("credentials.toml"),
            RunnerCredentials {
                runner_id,
                name: "runner".into(),
                refresh_token: "rt_slow".into(),
                refresh_token_generation: 1,
            },
        );
        let transport = SharedHttpTransport::new_with_timeout(
            format!("http://{addr}"),
            Duration::from_millis(100),
        )
        .unwrap();
        let client = RunnerCloudClient::new(runner_id, creds, transport);

        tokio::time::timeout(Duration::from_millis(20), client.ensure_access_token())
            .await
            .expect_err("slow refresh should be cancelled by the caller timeout");

        let err = tokio::time::timeout(Duration::from_secs(1), client.ensure_access_token())
            .await
            .expect("refresh waiter should complete")
            .expect_err("held connection should still fail refresh");
        let rendered = err.to_string();
        assert!(
            !rendered.contains("refresh waiter dropped"),
            "unexpected error after cancelled waiter: {err}"
        );
        assert!(rendered.contains("timeout"), "unexpected error: {err}");
        let guard = client.inner.state.lock().await;
        assert!(guard.refresh_in_flight.is_none());
    }

    #[test]
    fn auth_error_mapping() {
        let err = map_auth_error(StatusCode::UNAUTHORIZED, "{\"error\":\"runner_revoked\"}");
        assert!(matches!(err, TransportError::RunnerRevoked));
        let err = map_auth_error(
            StatusCode::UNAUTHORIZED,
            "{\"error\":\"machine_token_revoked\"}",
        );
        assert!(matches!(err, TransportError::MachineTokenRevoked));
        let err = map_auth_error(
            StatusCode::UNAUTHORIZED,
            "{\"error\":\"dev_machine_revoked\"}",
        );
        assert!(matches!(err, TransportError::DevMachineRevoked));
        let err = map_auth_error(StatusCode::FORBIDDEN, "{\"error\":\"runner_id_mismatch\"}");
        assert!(matches!(err, TransportError::RunnerIdMismatch));
    }

    #[test]
    fn expired_machine_token_is_fatal_and_keeps_its_code() {
        for body in [
            r#"{"detail":"machine_token_expired"}"#,
            r#"{"error":"machine_token_expired"}"#,
        ] {
            let err = map_auth_error(StatusCode::UNAUTHORIZED, body);
            assert!(matches!(err, TransportError::MachineTokenExpired));
            assert!(err.is_fatal_for_runner());
            assert!(matches!(
                TransportErrorCode::from(&err).into_err(),
                TransportError::MachineTokenExpired
            ));
        }
    }

    #[test]
    fn runner_gone_requires_exact_401_with_json_code() {
        let err = map_auth_error(StatusCode::UNAUTHORIZED, "{\"detail\":\"runner_gone\"}");
        assert!(matches!(err, TransportError::RunnerGone));
        let err = map_auth_error(StatusCode::UNAUTHORIZED, "{\"error\":\"runner_gone\"}");
        assert!(matches!(err, TransportError::RunnerGone));
        let err = map_session_error(StatusCode::UNAUTHORIZED, " {\"detail\": \"runner_gone\"}\n");
        assert!(matches!(err, TransportError::RunnerGone));

        // Anything else is not a deletion confirmation.
        let not_gone = [
            (StatusCode::FORBIDDEN, "{\"detail\":\"runner_gone\"}"),
            (StatusCode::NOT_FOUND, "{\"detail\":\"runner_gone\"}"),
            (StatusCode::BAD_GATEWAY, "{\"detail\":\"runner_gone\"}"),
            (StatusCode::UNAUTHORIZED, "<html>runner_gone</html>"),
            (StatusCode::UNAUTHORIZED, "runner_gone"),
            (
                StatusCode::UNAUTHORIZED,
                "{\"detail\":\"runner_gone_soon\"}",
            ),
            (
                StatusCode::UNAUTHORIZED,
                "{\"detail\":\"runner_not_found\"}",
            ),
            (
                StatusCode::UNAUTHORIZED,
                "{\"detail\":\"machine_token_invalid\"}",
            ),
            (StatusCode::UNAUTHORIZED, ""),
        ];
        for (status, body) in not_gone {
            let err = map_auth_error(status, body);
            assert!(
                !matches!(err, TransportError::RunnerGone),
                "{status} {body:?} must not map to RunnerGone"
            );
        }

        // Existing codes keep their mapping.
        let err = map_auth_error(StatusCode::UNAUTHORIZED, "{\"detail\":\"runner_revoked\"}");
        assert!(matches!(err, TransportError::RunnerRevoked));
        let err = map_auth_error(
            StatusCode::UNAUTHORIZED,
            "{\"detail\":\"membership_revoked\"}",
        );
        assert!(matches!(err, TransportError::MembershipRevoked));
    }

    #[test]
    fn runner_gone_is_neither_fatal_nor_recoverable_until_confirmed() {
        assert!(!TransportError::RunnerGone.is_fatal_for_runner());
        assert!(!TransportError::RunnerGone.is_recoverable());
        assert!(TransportError::RunnerDeletedInCloud { confirmations: 10 }.is_fatal_for_runner());
        let code = TransportErrorCode::from(&TransportError::RunnerGone);
        assert!(matches!(code.into_err(), TransportError::RunnerGone));
    }

    #[test]
    fn transient_server_failures_map_to_non_gone_errors() {
        let err = map_session_error(StatusCode::SERVICE_UNAVAILABLE, "");
        assert!(matches!(err, TransportError::Server { status: 503, .. }));
        let err = map_session_error(
            StatusCode::BAD_GATEWAY,
            "<html><body><h1>502 Bad Gateway</h1></body></html>",
        );
        assert!(matches!(err, TransportError::Server { status: 502, .. }));
        let err = map_session_error(StatusCode::TOO_MANY_REQUESTS, "{}");
        assert!(matches!(
            err,
            TransportError::RateLimited { retry_after: None }
        ));
        let mut headers = HeaderMap::new();
        headers.insert(RETRY_AFTER, "120".parse().unwrap());
        let err = with_retry_after(err, &headers);
        assert!(matches!(
            err,
            TransportError::RateLimited { retry_after: Some(d) } if d == Duration::from_secs(120)
        ));
    }

    #[test]
    fn fatal_classification() {
        assert!(TransportError::RunnerRevoked.is_fatal_for_runner());
        assert!(TransportError::RefreshTokenReplayed.is_fatal_for_runner());
        assert!(TransportError::MachineTokenRevoked.is_fatal_for_runner());
        assert!(TransportError::DevMachineRevoked.is_fatal_for_runner());
        let teardown = TransportError::LocalTeardown("runner removed".into());
        assert!(teardown.is_fatal_for_runner());
        assert!(teardown.is_expected_teardown());
        assert!(!teardown.requires_daemon_restart());
        // SessionEvicted is recoverable — the run loop has a dedicated
        // arm that reopens the session. See `HttpLoop::run`.
        assert!(!TransportError::SessionEvicted { reason: "x".into() }.is_fatal_for_runner());
        assert!(!TransportError::Network("net".into()).is_fatal_for_runner());
    }

    #[test]
    fn retry_after_delay_parses_and_caps_delta_seconds() {
        let mut headers = HeaderMap::new();
        headers.insert(RETRY_AFTER, "7".parse().unwrap());
        assert_eq!(retry_after_delay(&headers), Some(Duration::from_secs(7)));

        headers.insert(RETRY_AFTER, "9999".parse().unwrap());
        assert_eq!(retry_after_delay(&headers), Some(POST_RETRY_MAX_DELAY));
    }

    #[test]
    fn post_retry_classification_is_limited_to_transient_failures() {
        assert!(should_retry_post_error(
            &TransportError::Network("timeout".into()),
            0
        ));
        assert!(should_retry_post_error(
            &TransportError::RateLimited { retry_after: None },
            0
        ));
        // Timeout/Connect are transient send failures (split out of Network by
        // classify_send_error) and must remain retryable.
        assert!(should_retry_post_error(
            &TransportError::Timeout("deadline".into()),
            0
        ));
        assert!(should_retry_post_error(
            &TransportError::Connect("refused".into()),
            0
        ));
        assert!(should_retry_post_error(
            &TransportError::Server {
                status: 503,
                body: "unavailable".into()
            },
            0
        ));
        assert!(!should_retry_post_error(
            &TransportError::Server {
                status: 400,
                body: "bad request".into()
            },
            0
        ));
        assert!(!should_retry_post_error(&TransportError::RunnerRevoked, 0));
        assert!(!should_retry_post_error(
            &TransportError::Network("timeout".into()),
            POST_RETRY_ATTEMPTS
        ));
    }

    fn sample_attach_body() -> AttachBody {
        AttachBody {
            version: "0.0.0".into(),
            os: "linux".into(),
            arch: "x86_64".into(),
            status: PollStatus::idle().status,
            in_flight_run: None,
            project_slug: Some("p".into()),
            host_label: "h".into(),
            working_dir: "/tmp/wd".into(),
            agent_versions: std::collections::HashMap::new(),
            agent_kind: AgentKind::default(),
            model: String::new(),
            reasoning_effort: String::new(),
            sample_policy: crate::sample::SAMPLE_POLICY_VERSION,
        }
    }

    #[test]
    fn refresh_attach_body_picks_up_live_in_flight_run() {
        // The bug we're guarding: at startup `attach_body.in_flight_run`
        // is None; after a run is assigned, the watch channel carries
        // Some(rid). A reconnect must reflect the live value or the
        // cloud reaper kills the active run.
        let base = sample_attach_body();
        let rid = Uuid::new_v4();
        let refreshed = refresh_attach_body(&base, WireStatus::Busy, Some(rid));
        assert_eq!(refreshed.in_flight_run, Some(rid));
        // Status follows in_flight: non-idle when a run is in progress.
        assert_ne!(refreshed.status, PollStatus::idle().status);
        // Non-volatile fields are preserved from the base.
        assert_eq!(refreshed.version, "0.0.0");
        assert_eq!(refreshed.host_label, "h");
        assert_eq!(refreshed.project_slug.as_deref(), Some("p"));
    }

    #[test]
    fn refresh_attach_body_clears_in_flight_when_idle() {
        // After a run completes, in_flight returns to None and the next
        // reconnect should report Idle to the cloud.
        let mut base = sample_attach_body();
        base.in_flight_run = Some(Uuid::new_v4());
        base.status = PollStatus::from_wire(WireStatus::Busy, base.in_flight_run).status;
        let refreshed = refresh_attach_body(&base, WireStatus::Idle, None);
        assert_eq!(refreshed.in_flight_run, None);
        assert_eq!(refreshed.status, PollStatus::idle().status);
    }

    #[test]
    fn attach_body_serialization_unchanged_by_observability_design() {
        // Regression: AttachBody must NOT carry any observability fields.
        // The poll path is the single ingestion site for the
        // per-active-run snapshot; session-open stays a thin
        // identity/resume body. `agent_kind` is identity, not observability —
        // which agent this runner drives, persisted once on session-open;
        // `model` / `reasoning_effort` are its configured settings, shown
        // by the web runner edit form.
        let body = sample_attach_body();
        let v = serde_json::to_value(&body).unwrap();
        let keys: std::collections::BTreeSet<_> = v.as_object().unwrap().keys().cloned().collect();
        let expected: std::collections::BTreeSet<_> = [
            "version",
            "os",
            "arch",
            "status",
            "in_flight_run",
            "project_slug",
            "host_label",
            "working_dir",
            "agent_versions",
            "agent_kind",
            "model",
            "reasoning_effort",
            "sample_policy",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        assert_eq!(
            keys, expected,
            "AttachBody serialised key set drifted: {keys:?}"
        );
    }

    #[test]
    fn attach_body_reports_the_sample_policy() {
        // Contract with `session_service._merge_dev_metadata`: the cloud
        // keeps `sample_policy` only while every session open sends it, and
        // refuses to start a sample on a runner without it.
        let v = serde_json::to_value(sample_attach_body()).unwrap();
        assert_eq!(v["sample_policy"], serde_json::json!(1));
    }

    #[test]
    fn attach_body_reports_agent_kind_snake_case() {
        // Contract with `session_service.apply_hello`, which persists the
        // value as an `agent:<kind>` capability the diagnostics matcher reads.
        // The spelling must stay snake_case (`muse_code`, not `musecode` /
        // `muse-code`) so `infer_agent_label` matches it.
        let mut body = sample_attach_body();
        body.agent_kind = AgentKind::MuseCode;
        let v = serde_json::to_value(&body).unwrap();
        assert_eq!(v["agent_kind"], serde_json::json!("muse_code"));
    }

    #[test]
    fn poll_status_from_wire_omits_observability_fields() {
        // Pre-observability shape: only status / in_flight_run / ts.
        let s = PollStatus::from_wire(WireStatus::Idle, None);
        let v = serde_json::to_value(&s).unwrap();
        let obj = v.as_object().unwrap();
        let keys: std::collections::BTreeSet<_> = obj.keys().cloned().collect();
        let expected: std::collections::BTreeSet<_> = ["status", "in_flight_run", "ts"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(
            keys, expected,
            "PollStatus::from_wire wire shape drifted: {keys:?}"
        );
    }

    #[test]
    fn poll_status_feature_off_matches_legacy_shape() {
        let snap = crate::daemon::state::ObservabilitySnapshot::default();
        let s = PollStatus::from_state(WireStatus::Busy, Some(Uuid::nil()), false, snap, 0);
        let v = serde_json::to_value(&s).unwrap();
        let obj = v.as_object().unwrap();
        // No new fields when feature is off — this is the strict back-compat
        // guarantee.
        assert!(!obj.contains_key("observed_run_id"));
        assert!(!obj.contains_key("last_event_at"));
        assert!(!obj.contains_key("agent_pid"));
        assert!(!obj.contains_key("approvals_pending"));
        assert!(!obj.contains_key("tokens"));
        // Machine capacity is absent for legacy polls.
        assert!(!obj.contains_key("held_assignment_token"));
        assert!(!obj.contains_key("capacity"));
    }

    #[test]
    fn poll_status_carries_capacity_snapshot_when_set() {
        // NEWPIDASH-241 T2: held token + capacity snapshot ride the poll
        // so the cloud persists capacity_wait every poll.
        let tok = Uuid::new_v4();
        let mut s = PollStatus::from_wire(WireStatus::Busy, Some(Uuid::nil()));
        s.held_assignment_token = Some(tok);
        s.capacity = Some(PollCapacity {
            phase: "waiting_for_capacity".to_string(),
            revision: 7,
            queued_at: Some("2026-11-16T04:00:00+00:00".to_string()),
            queue_position: Some(3),
            active: Some(2),
            limit: Some(3),
        });
        let v = serde_json::to_value(&s).unwrap();
        let obj = v.as_object().unwrap();
        assert_eq!(
            obj.get("held_assignment_token"),
            Some(&serde_json::json!(tok.to_string()))
        );
        let cap = obj.get("capacity").unwrap().as_object().unwrap();
        assert_eq!(
            cap.get("phase"),
            Some(&serde_json::json!("waiting_for_capacity"))
        );
        assert_eq!(cap.get("revision"), Some(&serde_json::json!(7)));
        assert_eq!(cap.get("queue_position"), Some(&serde_json::json!(3)));
        assert_eq!(cap.get("active"), Some(&serde_json::json!(2)));
        assert_eq!(cap.get("limit"), Some(&serde_json::json!(3)));
    }

    #[test]
    fn poll_status_feature_on_idle_serialises_observed_run_id_null() {
        let snap = crate::daemon::state::ObservabilitySnapshot::default();
        let s = PollStatus::from_state(WireStatus::Idle, None, true, snap, 0);
        let v = serde_json::to_value(&s).unwrap();
        let obj = v.as_object().unwrap();
        assert!(obj.contains_key("observed_run_id"));
        assert_eq!(obj.get("observed_run_id"), Some(&serde_json::Value::Null));
        // approvals_pending is always populated when feature is on.
        assert_eq!(obj.get("approvals_pending"), Some(&serde_json::json!(0)));
        // No event has fired yet — descriptive scalars stay absent.
        assert!(!obj.contains_key("last_event_at"));
        assert!(!obj.contains_key("agent_pid"));
    }

    #[test]
    fn poll_status_feature_on_busy_serialises_populated_fields() {
        use crate::daemon::observability::TokenUsage as InnerTokenUsage;
        let rid = Uuid::new_v4();
        let snap = crate::daemon::state::ObservabilitySnapshot {
            last_event_at: Some(Utc::now()),
            last_event_kind: Some("codex/event/token_count".into()),
            last_event_summary: Some("running".into()),
            agent_pid: Some(4242),
            agent_subprocess_alive: Some(true),
            tokens: Some(InnerTokenUsage {
                input: 100,
                output: 200,
                total: 300,
                cache_read: Some(60),
                reasoning: Some(20),
                raw: Some(serde_json::json!({"futureCounter": 7})),
                ..Default::default()
            }),
            model: Some("gpt-5.1-codex".into()),
            turn_count: Some(2),
            last_exec_command: None,
        };
        let s = PollStatus::from_state(WireStatus::Busy, Some(rid), true, snap, 1);
        let v = serde_json::to_value(&s).unwrap();
        let obj = v.as_object().unwrap();
        assert_eq!(obj.get("observed_run_id"), Some(&serde_json::json!(rid)));
        assert_eq!(obj.get("agent_pid"), Some(&serde_json::json!(4242)));
        assert_eq!(
            obj.get("agent_subprocess_alive"),
            Some(&serde_json::json!(true))
        );
        assert_eq!(obj.get("approvals_pending"), Some(&serde_json::json!(1)));
        assert_eq!(obj.get("turn_count"), Some(&serde_json::json!(2)));
        assert_eq!(obj.get("model"), Some(&serde_json::json!("gpt-5.1-codex")));
        let tokens = obj.get("tokens").unwrap().as_object().unwrap();
        assert_eq!(tokens.get("input"), Some(&serde_json::json!(100)));
        assert_eq!(tokens.get("output"), Some(&serde_json::json!(200)));
        assert_eq!(tokens.get("total"), Some(&serde_json::json!(300)));
        assert_eq!(tokens.get("cache_read"), Some(&serde_json::json!(60)));
        assert_eq!(tokens.get("reasoning"), Some(&serde_json::json!(20)));
        assert_eq!(
            tokens.get("raw"),
            Some(&serde_json::json!({"futureCounter": 7}))
        );
        // Unreported breakdowns stay off the wire rather than as nulls.
        assert!(!tokens.contains_key("cache_write"));
    }

    #[test]
    fn poll_status_reports_agent_health_with_observability_off() {
        use crate::daemon::state::AgentHealthReport;
        let rid = Uuid::new_v4();
        let last = Utc::now();
        let s = PollStatus::from_wire(WireStatus::Busy, Some(rid)).with_agent_health(
            Some(rid),
            AgentHealthReport {
                last_activity_at: Some(last),
                unhealthy: true,
            },
        );
        let v = serde_json::to_value(&s).unwrap();
        let obj = v.as_object().unwrap();
        assert_eq!(obj.get("observed_run_id"), Some(&serde_json::json!(rid)));
        assert_eq!(
            obj.get("agent_health"),
            Some(&serde_json::json!("unhealthy"))
        );
        assert_eq!(
            obj.get("agent_last_activity_at"),
            Some(&serde_json::json!(last))
        );
        // Health does not drag the opt-in observability scalars along.
        assert!(!obj.contains_key("last_event_at"));
        assert!(!obj.contains_key("approvals_pending"));
    }

    #[test]
    fn poll_status_idle_health_binds_null_run_and_omits_health() {
        let s = PollStatus::from_wire(WireStatus::Idle, None)
            .with_agent_health(None, crate::daemon::state::AgentHealthReport::default());
        let v = serde_json::to_value(&s).unwrap();
        let obj = v.as_object().unwrap();
        // Explicit null tells the cloud to drop the previous run's health.
        assert_eq!(obj.get("observed_run_id"), Some(&serde_json::Value::Null));
        assert!(!obj.contains_key("agent_health"));
        assert!(!obj.contains_key("agent_last_activity_at"));
    }
}

/// End-to-end tests for `HttpLoop`'s reconnect behaviour (PDASHOSS01-306)
/// against a tiny raw-TCP HTTP stub.
#[cfg(test)]
mod reconnect_loop_tests {
    use super::*;
    use crate::cloud::reconnect::{Backoff, GoneTiming, ReconnectPolicy};
    use crate::daemon::state::StateHandle;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    /// What the stub answers to the n-th request (0-based); `None` holds
    /// the connection open without answering.
    type Script = Arc<dyn Fn(usize, &str) -> Option<(u16, &'static str, String)> + Send + Sync>;

    async fn stub_server(script: Script) -> (String, Arc<AtomicUsize>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let counter = hits.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    return;
                };
                let script = script.clone();
                let counter = counter.clone();
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut chunk = [0u8; 4096];
                    // Read headers, then the body by Content-Length.
                    let request = loop {
                        let Ok(n) = sock.read(&mut chunk).await else {
                            return;
                        };
                        if n == 0 {
                            return;
                        }
                        buf.extend_from_slice(&chunk[..n]);
                        let text = String::from_utf8_lossy(&buf).to_string();
                        if let Some(end) = text.find("\r\n\r\n") {
                            let len = text[..end]
                                .lines()
                                .find_map(|l| {
                                    let (k, v) = l.split_once(':')?;
                                    k.eq_ignore_ascii_case("content-length")
                                        .then(|| v.trim().parse::<usize>().ok())?
                                })
                                .unwrap_or(0);
                            if buf.len() >= end + 4 + len {
                                break text;
                            }
                        }
                    };
                    let n = counter.fetch_add(1, Ordering::SeqCst);
                    let first_line = request.lines().next().unwrap_or_default().to_string();
                    match script(n, &first_line) {
                        Some((status, content_type, body)) => {
                            let resp = format!(
                                "HTTP/1.1 {status} X\r\nContent-Type: {content_type}\r\n\
                                 Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                body.len()
                            );
                            let _ = sock.write_all(resp.as_bytes()).await;
                            let _ = sock.shutdown().await;
                        }
                        None => {
                            tokio::time::sleep(Duration::from_secs(3600)).await;
                        }
                    }
                });
            }
        });
        (format!("http://{addr}"), hits)
    }

    fn fixed(status: u16, content_type: &'static str, body: &'static str) -> Script {
        Arc::new(move |_, _| Some((status, content_type, body.to_string())))
    }

    fn gone() -> Script {
        fixed(401, "application/json", "{\"detail\":\"runner_gone\"}")
    }

    fn empty_state() -> StateHandle {
        StateHandle::new(crate::config::schema::Config {
            engine: Default::default(),
            auth: Default::default(),
            auth_event: None,
            version: 2,
            daemon: Default::default(),
            runners: vec![],
            cli: None,
        })
    }

    struct Harness {
        http_loop: HttpLoop,
        state: StateHandle,
        remove_tx: watch::Sender<bool>,
        kick: Arc<tokio::sync::Notify>,
        _mailbox_rx: mpsc::Receiver<InboundEnvelope>,
        _status_tx: watch::Sender<WireStatus>,
        _in_flight_tx: watch::Sender<Option<Uuid>>,
        _ack_tx: mpsc::UnboundedSender<AckEntry>,
        _tmp: tempfile::TempDir,
    }

    fn harness(cloud_url: String, request_timeout: Duration, policy: ReconnectPolicy) -> Harness {
        let runner_id = Uuid::new_v4();
        let tmp = tempfile::tempdir().unwrap();
        // A machine token never hits the network for "refresh".
        let creds = CredentialsHandle::new(
            tmp.path().join("credentials.toml"),
            RunnerCredentials {
                runner_id,
                name: "runner".into(),
                refresh_token: "mt_test".into(),
                refresh_token_generation: 1,
            },
        );
        let transport = SharedHttpTransport::new_with_timeout(cloud_url, request_timeout).unwrap();
        let client = RunnerCloudClient::new(runner_id, creds, transport);
        let (mailbox_tx, mailbox_rx) = mpsc::channel(64);
        let (ack_tx, ack_rx) = mpsc::unbounded_channel();
        let (status_tx, status_rx) = watch::channel(WireStatus::Idle);
        let (in_flight_tx, in_flight_rx) = watch::channel(None);
        let (remove_tx, remove_rx) = watch::channel(false);
        let kick = Arc::new(tokio::sync::Notify::new());
        let state = empty_state();
        let http_loop = HttpLoop::new(
            client,
            mailbox_tx,
            ack_rx,
            status_rx,
            in_flight_rx,
            Arc::new(tokio::sync::Notify::new()),
            AttachBody {
                version: "0.0.0".into(),
                os: "linux".into(),
                arch: "x86_64".into(),
                status: PollStatus::idle().status,
                in_flight_run: None,
                project_slug: Some("p".into()),
                host_label: "h".into(),
                working_dir: "/tmp/wd".into(),
                agent_versions: HashMap::new(),
                agent_kind: AgentKind::default(),
                model: String::new(),
                reasoning_effort: String::new(),
                sample_policy: crate::sample::SAMPLE_POLICY_VERSION,
            },
        )
        .with_state(state.clone())
        .with_teardown_rx(remove_rx)
        .with_reconnect_kick(kick.clone())
        .with_policy(policy);
        Harness {
            http_loop,
            state,
            remove_tx,
            kick,
            _mailbox_rx: mailbox_rx,
            _status_tx: status_tx,
            _in_flight_tx: in_flight_tx,
            _ack_tx: ack_tx,
            _tmp: tmp,
        }
    }

    fn fast_policy() -> ReconnectPolicy {
        ReconnectPolicy::new(Backoff::new(
            Duration::from_millis(1),
            Duration::from_millis(2),
        ))
        .with_gone_timing(GoneTiming {
            confirmations: 10,
            min_span: Duration::from_millis(100),
            retry_interval: Duration::from_millis(2),
        })
    }

    async fn wait_until(what: &str, mut cond: impl FnMut() -> bool) {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while !cond() {
            assert!(
                std::time::Instant::now() < deadline,
                "timed out waiting for {what}"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    #[tokio::test]
    async fn bootstrap_purges_after_confirmed_runner_gone() {
        let (url, hits) = stub_server(gone()).await;
        let h = harness(url, Duration::from_secs(5), fast_policy());
        let state = h.state.clone();
        let err = tokio::time::timeout(Duration::from_secs(10), h.http_loop.run())
            .await
            .expect("loop should purge")
            .expect_err("loop must not succeed");
        match err {
            TransportError::RunnerDeletedInCloud { confirmations } => {
                assert!(confirmations >= 10, "{confirmations}");
            }
            other => panic!("expected RunnerDeletedInCloud, got {other}"),
        }
        assert!(hits.load(Ordering::SeqCst) >= 10);
        // While confirming, status reported the count.
        assert!(state.runner_snapshot().await.cloud_deleted_confirmations >= 9);
        drop(h.remove_tx);
    }

    #[tokio::test]
    async fn fifty_transient_failures_of_each_kind_never_purge() {
        // Connection refused: bind, note the port, close it.
        let refused_url = {
            let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
            format!("http://{}", l.local_addr().unwrap())
        };
        let (timeout_url, _) = stub_server(Arc::new(|_, _| None)).await;
        let (unavailable_url, _) = stub_server(fixed(
            503,
            "application/json",
            "{\"detail\":\"unavailable\"}",
        ))
        .await;
        let (proxy_url, _) = stub_server(fixed(
            502,
            "text/html",
            "<html><body><h1>502 Bad Gateway</h1>runner_gone</body></html>",
        ))
        .await;
        let (limited_url, _) = stub_server(fixed(429, "application/json", "{}")).await;
        for (kind, url) in [
            ("connection refused", refused_url),
            ("timeout", timeout_url),
            ("503", unavailable_url),
            ("html 502", proxy_url),
            ("429", limited_url),
        ] {
            let h = harness(url, Duration::from_millis(20), fast_policy());
            let state = h.state.clone();
            let task = tokio::spawn(h.http_loop.run());
            let deadline = std::time::Instant::now() + Duration::from_secs(20);
            loop {
                let snap = state.runner_snapshot().await;
                assert_eq!(snap.cloud_deleted_confirmations, 0, "{kind}");
                if snap.consecutive_bootstrap_failures >= 50 {
                    break;
                }
                assert!(!task.is_finished(), "{kind}: loop exited early");
                assert!(std::time::Instant::now() < deadline, "{kind}: too slow");
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            h.remove_tx.send(true).unwrap();
            let err = task.await.unwrap().expect_err("teardown ends the loop");
            assert!(err.is_expected_teardown(), "{kind}: {err}");
        }
    }

    #[tokio::test]
    async fn removal_stops_bootstrap_during_backoff_wait() {
        let (url, hits) =
            stub_server(fixed(503, "application/json", "{\"detail\":\"down\"}")).await;
        // Real schedule: the first wait is ~30 s.
        let h = harness(url, Duration::from_secs(5), ReconnectPolicy::bootstrap());
        let task = tokio::spawn(h.http_loop.run());
        wait_until("first attempt", || hits.load(Ordering::SeqCst) == 1).await;
        let snap = h.state.runner_snapshot().await;
        assert_eq!(
            snap.disconnect_reason.as_deref(),
            Some("server unreachable: HTTP 503")
        );
        let wait = snap.next_retry_at.expect("next retry recorded") - Utc::now();
        assert!(
            wait.num_seconds() >= 20 && wait.num_seconds() <= 36,
            "{wait}"
        );

        h.remove_tx.send(true).unwrap();
        let err = tokio::time::timeout(Duration::from_secs(1), task)
            .await
            .expect("teardown must stop the loop at once")
            .unwrap()
            .expect_err("teardown ends the loop");
        assert!(err.is_expected_teardown(), "{err}");
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(hits.load(Ordering::SeqCst), 1, "no requests after removal");
    }

    #[tokio::test]
    async fn removal_stops_bootstrap_mid_request() {
        let (url, hits) = stub_server(Arc::new(|_, _| None)).await;
        let h = harness(url, Duration::from_secs(60), ReconnectPolicy::bootstrap());
        let task = tokio::spawn(h.http_loop.run());
        wait_until("request in flight", || hits.load(Ordering::SeqCst) == 1).await;
        h.remove_tx.send(true).unwrap();
        let err = tokio::time::timeout(Duration::from_secs(1), task)
            .await
            .expect("teardown must abort the in-flight request")
            .unwrap()
            .expect_err("teardown ends the loop");
        assert!(err.is_expected_teardown(), "{err}");
    }

    #[tokio::test]
    async fn reconnect_kick_retries_immediately_with_fresh_backoff() {
        let (url, hits) =
            stub_server(fixed(503, "application/json", "{\"detail\":\"down\"}")).await;
        let h = harness(url, Duration::from_secs(5), ReconnectPolicy::bootstrap());
        let task = tokio::spawn(h.http_loop.run());
        wait_until("first attempt", || hits.load(Ordering::SeqCst) == 1).await;
        // Without the kick the next attempt is ~30 s away.
        h.kick.notify_one();
        wait_until("kicked retry", || hits.load(Ordering::SeqCst) == 2).await;
        // The backoff started over: the next wait is the first step again.
        tokio::time::sleep(Duration::from_millis(50)).await;
        let wait = h.state.runner_snapshot().await.next_retry_at.unwrap() - Utc::now();
        assert!(wait.num_seconds() <= 36, "{wait}");
        h.remove_tx.send(true).unwrap();
        let _ = task.await;
    }

    #[tokio::test]
    async fn runner_gone_mid_session_is_confirmed_then_purged() {
        let session = serde_json::json!({
            "session_id": Uuid::new_v4(),
            "welcome": {"long_poll_interval_secs": 1},
        })
        .to_string();
        let (url, hits) = stub_server(Arc::new(move |n, _| {
            if n == 0 {
                Some((201, "application/json", session.clone()))
            } else {
                Some((
                    401,
                    "application/json",
                    "{\"detail\":\"runner_gone\"}".into(),
                ))
            }
        }))
        .await;
        let h = harness(url, Duration::from_secs(5), fast_policy());
        let err = tokio::time::timeout(Duration::from_secs(10), h.http_loop.run())
            .await
            .expect("loop should purge")
            .expect_err("loop must not succeed");
        assert!(
            matches!(err, TransportError::RunnerDeletedInCloud { .. }),
            "{err}"
        );
        assert!(hits.load(Ordering::SeqCst) >= 11);
    }

    #[tokio::test]
    async fn outage_on_established_session_shows_disconnected_then_recovers() {
        // Session opens, the next poll hits a proxy 503, then polls succeed.
        let session = serde_json::json!({
            "session_id": Uuid::new_v4(),
            "welcome": {"long_poll_interval_secs": 1},
        })
        .to_string();
        let (url, hits) = stub_server(Arc::new(move |n, _| match n {
            0 => Some((201, "application/json", session.clone())),
            1 => Some((
                503,
                "text/html",
                "<html>503 Service Unavailable</html>".into(),
            )),
            _ => Some((200, "application/json", "{\"messages\":[]}".into())),
        }))
        .await;
        let h = harness(url, Duration::from_secs(5), fast_policy());
        h.state.set_connected(true).await;
        let state = h.state.clone();
        let task = tokio::spawn(h.http_loop.run());
        wait_until("failed poll", || hits.load(Ordering::SeqCst) == 2).await;
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        let snap = loop {
            let snap = state.runner_snapshot().await;
            if !snap.connected || std::time::Instant::now() > deadline {
                break snap;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        };
        assert!(
            !snap.connected,
            "a failed poll must mark the runner disconnected"
        );
        assert_eq!(
            snap.disconnect_reason.as_deref(),
            Some("server unreachable: HTTP 503")
        );
        assert!(snap.next_retry_at.is_some(), "next retry recorded");
        assert_eq!(snap.cloud_deleted_confirmations, 0);

        wait_until("recovered poll", || hits.load(Ordering::SeqCst) >= 3).await;
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        let snap = loop {
            let snap = state.runner_snapshot().await;
            if snap.connected || std::time::Instant::now() > deadline {
                break snap;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        };
        assert!(snap.connected, "a successful poll reconnects the runner");
        assert_eq!(snap.disconnect_reason, None);
        assert_eq!(snap.next_retry_at, None);
        h.remove_tx.send(true).unwrap();
        let _ = task.await;
    }

    #[tokio::test]
    async fn interrupted_confirmation_starts_over() {
        // 9 gone answers, one 503, then gone forever: needs 10 more.
        let (url, hits) = stub_server(Arc::new(|n, _| {
            if n == 9 {
                Some((503, "text/html", "<html>down</html>".into()))
            } else {
                Some((
                    401,
                    "application/json",
                    "{\"detail\":\"runner_gone\"}".into(),
                ))
            }
        }))
        .await;
        let h = harness(url, Duration::from_secs(5), fast_policy());
        let err = tokio::time::timeout(Duration::from_secs(10), h.http_loop.run())
            .await
            .expect("loop should purge")
            .expect_err("loop must not succeed");
        assert!(
            matches!(err, TransportError::RunnerDeletedInCloud { confirmations } if confirmations >= 10),
            "{err}"
        );
        assert!(hits.load(Ordering::SeqCst) >= 20, "the streak restarted");
    }

    #[test]
    fn map_conflict_error_distinguishes_project_mismatch_from_eviction() {
        let mismatch = map_session_error(
            StatusCode::CONFLICT,
            r#"{"error":"project_mismatch","expected":"CC"}"#,
        );
        assert!(
            matches!(mismatch, TransportError::ProjectMismatch { ref expected } if expected.as_deref() == Some("CC")),
            "{mismatch:?}"
        );
        assert!(mismatch.is_fatal_for_runner());
        assert!(!mismatch.is_recoverable());
        assert_eq!(
            mismatch.to_string(),
            "this runner now belongs to a different project (expected CC); run opendash runner add again"
        );

        let evicted = map_session_error(
            StatusCode::CONFLICT,
            r#"{"error":"session_evicted","reason":"evicted_by_new_session"}"#,
        );
        assert!(matches!(evicted, TransportError::SessionEvicted { .. }));
        assert!(!evicted.is_fatal_for_runner());

        let non_json = map_session_error(StatusCode::CONFLICT, "conflict");
        assert!(matches!(non_json, TransportError::SessionEvicted { .. }));
        assert!(!non_json.is_fatal_for_runner());
    }

    fn two_runner_config(
        runner_a: Uuid,
        slug_a: &str,
        wd_a: &std::path::Path,
        runner_b: Uuid,
        slug_b: &str,
        wd_b: &std::path::Path,
    ) -> crate::config::schema::Config {
        let text = format!(
            r#"
version = 2
[daemon]
cloud_url = "http://127.0.0.1:1"

[[runner]]
name = "alpha"
runner_id = "{runner_a}"
workspace_slug = "ai-republic"
project_slug = "{slug_a}"
[runner.workspace]
working_dir = "{}"

[[runner]]
name = "beta"
runner_id = "{runner_b}"
workspace_slug = "ai-republic"
project_slug = "{slug_b}"
[runner.workspace]
working_dir = "{}"
"#,
            wd_a.display(),
            wd_b.display(),
        );
        toml::from_str(&text).expect("parse two-runner config")
    }

    fn test_paths(dir: &std::path::Path) -> crate::util::paths::Paths {
        crate::util::paths::Paths {
            config_dir: dir.join("config"),
            data_dir: dir.join("data"),
            runtime_dir: dir.join("runtime"),
            machine_context_dir: dir.join("config"),
        }
    }

    async fn stub_server_full(script: Script) -> (String, Arc<AtomicUsize>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let counter = hits.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let script = script.clone();
                let counter = counter.clone();
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut chunk = [0u8; 4096];
                    let request = loop {
                        let Ok(n) = sock.read(&mut chunk).await else {
                            return;
                        };
                        if n == 0 {
                            return;
                        }
                        buf.extend_from_slice(&chunk[..n]);
                        let text = String::from_utf8_lossy(&buf).to_string();
                        if let Some(end) = text.find("\r\n\r\n") {
                            let len = text[..end]
                                .lines()
                                .find_map(|l| {
                                    let (k, v) = l.split_once(':')?;
                                    k.eq_ignore_ascii_case("content-length")
                                        .then(|| v.trim().parse::<usize>().ok())?
                                })
                                .unwrap_or(0);
                            if buf.len() >= end + 4 + len {
                                break text;
                            }
                        }
                    };
                    let n = counter.fetch_add(1, Ordering::SeqCst);
                    match script(n, &request) {
                        Some((status, content_type, body)) => {
                            let resp = format!(
                                "HTTP/1.1 {status} X\r\nContent-Type: {content_type}\r\n\
                                 Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                body.len()
                            );
                            let _ = sock.write_all(resp.as_bytes()).await;
                            let _ = sock.shutdown().await;
                        }
                        None => {
                            tokio::time::sleep(Duration::from_secs(3600)).await;
                        }
                    }
                });
            }
        });
        (format!("http://{addr}"), hits)
    }

    #[tokio::test]
    async fn session_open_renamed_project_updates_only_this_runner_config_and_attach_body() {
        let dir = tempfile::tempdir().unwrap();
        let paths = test_paths(dir.path());
        let runner_a = Uuid::new_v4();
        let runner_b = Uuid::new_v4();
        let wd_a = dir.path().join("work-a");
        let wd_b = dir.path().join("work-b");
        let cfg = two_runner_config(runner_a, "NEWPIDASH", &wd_a, runner_b, "OTHER", &wd_b);
        crate::config::file::write_config(&paths, &cfg).unwrap();

        // Capture every open-session request body so we can prove a later
        // reconnect sends the updated `project_slug`.
        let open_bodies: Arc<std::sync::Mutex<Vec<String>>> =
            Arc::new(std::sync::Mutex::new(Vec::new()));
        let open_bodies_srv = open_bodies.clone();
        let session = serde_json::json!({
            "session_id": Uuid::new_v4(),
            "welcome": {"long_poll_interval_secs": 1},
            "project_identifier": "OPENDASH",
        })
        .to_string();
        let (url, hits) = stub_server_full(Arc::new(move |n, req| {
            let first_line = req.lines().next().unwrap_or_default();
            if !first_line.contains("/poll") {
                if let Some((_, body)) = req.split_once("\r\n\r\n") {
                    open_bodies_srv.lock().unwrap().push(body.to_string());
                }
                return Some((201, "application/json", session.clone()));
            }
            if n == 1 {
                // Force one real eviction so the loop reopens with its
                // updated `attach_body.project_slug`.
                return Some((
                    409,
                    "application/json",
                    r#"{"error":"session_evicted"}"#.into(),
                ));
            }
            Some((200, "application/json", r#"{"messages":[]}"#.into()))
        }))
        .await;

        let tmp = tempfile::tempdir().unwrap();
        let creds = CredentialsHandle::new(
            tmp.path().join("credentials.toml"),
            RunnerCredentials {
                runner_id: runner_a,
                name: "alpha".into(),
                refresh_token: "mt_test".into(),
                refresh_token_generation: 1,
            },
        );
        let transport = SharedHttpTransport::new_with_timeout(url, Duration::from_secs(5)).unwrap();
        let client = RunnerCloudClient::new(runner_a, creds, transport);
        let (mailbox_tx, _mailbox_rx) = mpsc::channel(64);
        let (_ack_tx, ack_rx) = mpsc::unbounded_channel();
        let (_status_tx, status_rx) = watch::channel(WireStatus::Idle);
        let (_in_flight_tx, in_flight_rx) = watch::channel(None);
        let (remove_tx, remove_rx) = watch::channel(false);
        let state = crate::daemon::state::StateHandle::new(cfg.clone());
        state.set_runner_id(runner_a).await;
        let renamed_hook: Arc<std::sync::Mutex<Vec<String>>> =
            Arc::new(std::sync::Mutex::new(Vec::new()));
        let renamed_hook_cb = renamed_hook.clone();

        let http_loop = HttpLoop::new(
            client,
            mailbox_tx,
            ack_rx,
            status_rx,
            in_flight_rx,
            Arc::new(tokio::sync::Notify::new()),
            AttachBody {
                version: "0.0.0".into(),
                os: "linux".into(),
                arch: "x86_64".into(),
                status: PollStatus::idle().status,
                in_flight_run: None,
                project_slug: Some("NEWPIDASH".into()),
                host_label: "h".into(),
                working_dir: wd_a.display().to_string(),
                agent_versions: HashMap::new(),
                agent_kind: AgentKind::default(),
                model: String::new(),
                reasoning_effort: String::new(),
                sample_policy: crate::sample::SAMPLE_POLICY_VERSION,
            },
        )
        .with_state(state.clone())
        .with_paths(paths.clone())
        .with_on_project_renamed(move |s| renamed_hook_cb.lock().unwrap().push(s.to_string()))
        .with_teardown_rx(remove_rx)
        .with_policy(fast_policy());

        let task = tokio::spawn(http_loop.run());
        wait_until("reopen after eviction", || hits.load(Ordering::SeqCst) >= 3).await;
        remove_tx.send(true).unwrap();
        let _ = task.await;

        // 1. config.toml updated ONLY for runner_a; runner_b and working_dirs untouched.
        let on_disk = crate::config::file::load_config(&paths).unwrap();
        let ra = on_disk
            .runners
            .iter()
            .find(|r| r.runner_id == runner_a)
            .unwrap();
        let rb = on_disk
            .runners
            .iter()
            .find(|r| r.runner_id == runner_b)
            .unwrap();
        assert_eq!(ra.project_slug.as_deref(), Some("OPENDASH"));
        assert_eq!(ra.workspace.working_dir, wd_a);
        assert_eq!(rb.project_slug.as_deref(), Some("OTHER"));
        assert_eq!(rb.workspace.working_dir, wd_b);

        // 2. In-memory state & hook updated.
        assert_eq!(state.project_slug().await.as_deref(), Some("OPENDASH"));
        assert_eq!(
            state.runner_snapshot().await.project_slug.as_deref(),
            Some("OPENDASH")
        );
        assert_eq!(*renamed_hook.lock().unwrap(), vec!["OPENDASH".to_string()]);

        // 3. First open sent NEWPIDASH; second open (after eviction) sent OPENDASH.
        let bodies = open_bodies.lock().unwrap().clone();
        assert!(bodies.len() >= 2, "expected 2 open calls, got {bodies:?}");
        let first: Json = serde_json::from_str(&bodies[0]).unwrap();
        let second: Json = serde_json::from_str(&bodies[1]).unwrap();
        assert_eq!(first["project_slug"], "NEWPIDASH");
        assert_eq!(second["project_slug"], "OPENDASH");
    }

    #[tokio::test]
    async fn session_open_same_or_missing_project_identifier_writes_nothing() {
        for (case, reply_field) in [
            ("same identifier", Some("OPENDASH")),
            ("missing field (old server)", None),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let paths = test_paths(dir.path());
            let runner_a = Uuid::new_v4();
            let runner_b = Uuid::new_v4();
            let wd_a = dir.path().join("work-a");
            let wd_b = dir.path().join("work-b");
            let cfg = two_runner_config(runner_a, "OPENDASH", &wd_a, runner_b, "OTHER", &wd_b);
            crate::config::file::write_config(&paths, &cfg).unwrap();
            // Remove write permission on config_dir? Better: record a marker
            // comment in config.toml so any rewrite by `mutate_config` would
            // strip the comment and be immediately detected!
            let config_path = paths.config_path();
            let mut raw = std::fs::read_to_string(&config_path).unwrap();
            raw.push_str("\n# untouched-marker\n");
            std::fs::write(&config_path, &raw).unwrap();

            let mut reply = serde_json::json!({
                "session_id": Uuid::new_v4(),
                "welcome": {"long_poll_interval_secs": 1},
            });
            if let Some(ident) = reply_field {
                reply["project_identifier"] = serde_json::json!(ident);
            }
            let session = reply.to_string();
            let (url, hits) = stub_server(Arc::new(move |n, _| {
                if n == 0 {
                    Some((201, "application/json", session.clone()))
                } else {
                    Some((200, "application/json", r#"{"messages":[]}"#.into()))
                }
            }))
            .await;

            let tmp = tempfile::tempdir().unwrap();
            let creds = CredentialsHandle::new(
                tmp.path().join("credentials.toml"),
                RunnerCredentials {
                    runner_id: runner_a,
                    name: "alpha".into(),
                    refresh_token: "mt_test".into(),
                    refresh_token_generation: 1,
                },
            );
            let transport =
                SharedHttpTransport::new_with_timeout(url, Duration::from_secs(5)).unwrap();
            let client = RunnerCloudClient::new(runner_a, creds, transport);
            let (mailbox_tx, _mailbox_rx) = mpsc::channel(64);
            let (_ack_tx, ack_rx) = mpsc::unbounded_channel();
            let (_status_tx, status_rx) = watch::channel(WireStatus::Idle);
            let (_in_flight_tx, in_flight_rx) = watch::channel(None);
            let (remove_tx, remove_rx) = watch::channel(false);
            let state = crate::daemon::state::StateHandle::new(cfg);

            let http_loop = HttpLoop::new(
                client,
                mailbox_tx,
                ack_rx,
                status_rx,
                in_flight_rx,
                Arc::new(tokio::sync::Notify::new()),
                AttachBody {
                    version: "0.0.0".into(),
                    os: "linux".into(),
                    arch: "x86_64".into(),
                    status: PollStatus::idle().status,
                    in_flight_run: None,
                    project_slug: Some("OPENDASH".into()),
                    host_label: "h".into(),
                    working_dir: wd_a.display().to_string(),
                    agent_versions: HashMap::new(),
                    agent_kind: AgentKind::default(),
                    model: String::new(),
                    reasoning_effort: String::new(),
                    sample_policy: crate::sample::SAMPLE_POLICY_VERSION,
                },
            )
            .with_state(state.clone())
            .with_paths(paths)
            .with_teardown_rx(remove_rx)
            .with_policy(fast_policy());

            let task = tokio::spawn(http_loop.run());
            wait_until("poll started", || hits.load(Ordering::SeqCst) >= 2).await;
            remove_tx.send(true).unwrap();
            let _ = task.await;

            let after = std::fs::read_to_string(&config_path).unwrap();
            assert_eq!(after, raw, "{case}: config.toml must not be rewritten");
            assert_eq!(state.project_slug().await.as_deref(), Some("OPENDASH"));
        }
    }

    #[tokio::test]
    async fn project_mismatch_409_stops_retry_loop_with_readiness_while_other_409_retries() {
        // 1. 409 project_mismatch ends immediately after 1 attempt with readiness message.
        let (url, hits) = stub_server(fixed(
            409,
            "application/json",
            r#"{"error":"project_mismatch","expected":"CC"}"#,
        ))
        .await;
        let h = harness(url, Duration::from_secs(5), fast_policy());
        let state = h.state.clone();
        let err = tokio::time::timeout(Duration::from_secs(5), h.http_loop.run())
            .await
            .expect("project_mismatch must not spin")
            .expect_err("must return ProjectMismatch");
        assert!(
            matches!(err, TransportError::ProjectMismatch { ref expected } if expected.as_deref() == Some("CC")),
            "{err:?}"
        );
        assert_eq!(
            hits.load(Ordering::SeqCst),
            1,
            "must not retry on project_mismatch"
        );
        let expected_msg = "this runner now belongs to a different project (expected CC); run opendash runner add again";
        let readiness = state.readiness_report(None).await;
        assert_eq!(readiness.state, opendash_ipc::dto::ReadinessState::Unready);
        assert_eq!(readiness.reason.as_deref(), Some(expected_msg));
        let snap = state.runner_snapshot().await;
        assert!(!snap.connected);
        assert_eq!(snap.disconnect_reason.as_deref(), Some(expected_msg));
        assert_eq!(snap.next_retry_at, None);

        // 2. Other 409 (session_evicted) still retries and recovers.
        let session = serde_json::json!({
            "session_id": Uuid::new_v4(),
            "welcome": {"long_poll_interval_secs": 1},
        })
        .to_string();
        let (evict_url, evict_hits) = stub_server(Arc::new(move |n, _| match n {
            0 => Some((
                409,
                "application/json",
                r#"{"error":"session_evicted","reason":"evicted_by_new_session"}"#.into(),
            )),
            1 => Some((201, "application/json", session.clone())),
            _ => Some((200, "application/json", r#"{"messages":[]}"#.into())),
        }))
        .await;
        let h2 = harness(evict_url, Duration::from_secs(5), fast_policy());
        let task = tokio::spawn(h2.http_loop.run());
        wait_until("retried after eviction 409 and polled", || {
            evict_hits.load(Ordering::SeqCst) >= 3
        })
        .await;
        h2.remove_tx.send(true).unwrap();
        let _ = task.await;
    }
}

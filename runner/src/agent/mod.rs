//! Agent abstraction layer. Both the Codex and Claude Code bridges expose
//! the same behavioural surface (`spawn`, `run`, `next_events`, `send_approval`,
//! `interrupt`, `shutdown`) through [`AgentBridge`], so the supervisor does
//! not have to know which underlying CLI is driving a run.

pub mod auth;
pub mod keychain;
pub mod package;

use anyhow::Result;
use chrono::{DateTime, Utc};
use std::collections::VecDeque;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{Mutex, watch};
use uuid::Uuid;

use crate::cloud::protocol::{ApprovalDecision, ApprovalKind, FailureReason};
use crate::config::schema::{AgentKind, RunnerConfig};

/// Per-line cap, **in bytes**, for stderr lines retained in the ring.
/// Compared against `str::len()` which is byte length, not char count —
/// 512 bytes accommodates most error lines (and a 200-char line of CJK
/// would be ~600 bytes and get truncated). Without a per-line cap a
/// single 1 MB line could defeat the line-count cap.
pub const STDERR_LINE_CAP_BYTES: usize = 512;

/// How many stderr lines to retain in the per-process ring. 30 lines ×
/// 512 bytes ≈ 15 KB upper bound; comfortably fits in a `RunFailed.detail`
/// payload after truncation while still surfacing enough recent context
/// to diagnose most failures (auth errors, panics, segfaults).
pub const STDERR_RING_LINES: usize = 30;

/// Startup budget for an engine: how long `run` / `run_one_shot` / `warm` may
/// take to finish the handshake (Claude's `system/init`, Codex's
/// `initialize` and `thread/start`, the ACP `initialize` and `session/new`,
/// ...) before run setup fails. Callers apply it to the whole call via
/// [`within_startup_deadline`], so multi-step handshakes get the same total
/// budget as single-step ones; each bridge also bounds every individual step
/// by it. Generous on purpose: a cold engine may install itself via `npx`,
/// authenticate against its provider, and boot MCP servers before it emits
/// anything. Only covers startup; once a run is live the activity watchdog
/// takes over.
pub const ENGINE_STARTUP_TIMEOUT: Duration = Duration::from_secs(120);

/// Bound a whole engine startup call by [`ENGINE_STARTUP_TIMEOUT`].
///
/// Dropping a startup call part-way leaves the bridge mid-handshake, so a
/// caller that times out or abandons one must discard the bridge rather than
/// reuse it.
///
/// A deadline expiry surfaces as the typed [`EngineStartTimeout`] below so
/// the supervisor can tell "the engine never came up" (a free retry) apart
/// from "the engine came up and then failed" (a crash that spends a tick).
pub async fn within_startup_deadline<T>(
    start: impl std::future::Future<Output = Result<T>>,
) -> Result<T> {
    match tokio::time::timeout(ENGINE_STARTUP_TIMEOUT, start).await {
        Ok(result) => result,
        Err(_) => Err(EngineStartTimeout::new().into()),
    }
}

/// Marker for an engine-startup deadline expiry: the run never reached the
/// agent, so failing it must not spend a tick.
///
/// The `Display` keeps the historic `"engine startup timed out after {n}s"`
/// detail text byte-identical to the pre-typed error.
#[derive(Debug)]
pub struct EngineStartTimeout {
    budget: Duration,
}

impl EngineStartTimeout {
    /// A startup expiry for the standard [`ENGINE_STARTUP_TIMEOUT`] budget.
    pub fn new() -> Self {
        Self {
            budget: ENGINE_STARTUP_TIMEOUT,
        }
    }
}

impl Default for EngineStartTimeout {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Display for EngineStartTimeout {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "engine startup timed out after {}s",
            self.budget.as_secs()
        )
    }
}

impl std::error::Error for EngineStartTimeout {}

/// True when a failed engine startup never reached the agent because a
/// startup deadline expired.
///
/// Matches two shapes: the typed [`EngineStartTimeout`] from
/// [`within_startup_deadline`], and a bare `tokio::time::error::Elapsed`
/// anywhere in the chain — every bridge bounds its own startup wait with
/// the same budget via `tokio::time::timeout(..).await.context(..)?`, which
/// preserves the `Elapsed` as the chain source. Only startup failures reach
/// this check (the supervisor calls it solely on the `run_one_shot` error
/// path, before any cursor exists), so any timeout there means the engine
/// never came up.
pub fn is_engine_start_timeout(err: &anyhow::Error) -> bool {
    err.chain().any(|cause| {
        cause.downcast_ref::<EngineStartTimeout>().is_some()
            || cause
                .downcast_ref::<tokio::time::error::Elapsed>()
                .is_some()
    })
}

/// Bounded ring buffer of recent stderr lines from an agent subprocess.
/// Each agent's `drain_stderr` task pushes here; the supervisor reads
/// when it needs to enrich a `RunFailed` detail.
///
/// The buffer also counts lines rejected by `sanitize_stderr_line`
/// (codex tracing noise, blank lines, etc.) so the failure-detail
/// builder can be honest with the user about how much was filtered out.
#[derive(Debug)]
pub struct StderrBuffer {
    cap: usize,
    lines: VecDeque<String>,
    dropped: u64,
}

/// Result of `StderrBuffer::snapshot`. Carries both the kept lines and
/// the running tally of rejected lines so the consumer can render a
/// "(plus N noise lines filtered)" footer instead of silently lying
/// about completeness.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StderrSnapshot {
    pub lines: Vec<String>,
    pub dropped: u64,
}

impl StderrBuffer {
    /// Construct a buffer with capacity `cap`. A `cap` of zero is
    /// silently clamped to 1 — the eviction logic in `push` only fires
    /// on `len() == cap`, which would never hold for `cap == 0` after
    /// the first push, leaving the buffer to grow unboundedly.
    pub fn new(cap: usize) -> Self {
        let cap = cap.max(1);
        Self {
            cap,
            lines: VecDeque::with_capacity(cap),
            dropped: 0,
        }
    }

    pub fn push(&mut self, line: &str) {
        let Some(sanitized) = sanitize_stderr_line(line) else {
            self.dropped = self.dropped.saturating_add(1);
            return;
        };
        let truncated = if sanitized.len() > STDERR_LINE_CAP_BYTES {
            // Truncate on a char boundary so we never split a multi-byte
            // sequence; append a single `…` so consumers can tell the
            // line was clipped.
            let mut end = STDERR_LINE_CAP_BYTES;
            while !sanitized.is_char_boundary(end) && end > 0 {
                end -= 1;
            }
            format!("{}…", &sanitized[..end])
        } else {
            sanitized
        };
        if self.lines.len() == self.cap {
            self.lines.pop_front();
        }
        self.lines.push_back(truncated);
    }

    pub fn snapshot(&self) -> StderrSnapshot {
        StderrSnapshot {
            lines: self.lines.iter().cloned().collect(),
            dropped: self.dropped,
        }
    }
}

pub type StderrRing = Arc<Mutex<StderrBuffer>>;

/// Clean an incoming stderr line for inclusion in the failure-detail
/// payload that ends up in an issue activity comment. Two responsibilities:
///
/// 1. Strip ANSI escape sequences. Codex / claude colorize their tracing
///    output via `tracing-subscriber`'s default formatter; the escape
///    bytes (e.g. `\x1b[2m`) render as literal glyphs (`␛[2m`) in the
///    issue comment HTML, making the detail unreadable.
/// 2. Drop codex's own tracing log lines at INFO/DEBUG/TRACE/WARN
///    levels. These are codex's internal observability stream — every
///    turn emits dozens of `session_loop{...}: codex.sse_event` INFO
///    lines and several `codex_core_plugins::manifest: ignoring …` WARN
///    lines. None are actionable for a human reading the issue thread.
///    Only `ERROR` tracing lines are kept (real codex failures). Any
///    unstructured stderr — panics, child-process output, raw error
///    messages from gh / curl / git / npm — passes through unchanged.
///
/// Returns `None` to mean "drop this line entirely."
pub fn sanitize_stderr_line(line: &str) -> Option<String> {
    let stripped = strip_ansi_codes(line);
    let without_telemetry = strip_codex_telemetry_suffix(&stripped);
    let trimmed = without_telemetry.trim_end();
    if trimmed.is_empty() {
        return None;
    }
    if is_codex_transcript_wrapper(trimmed) {
        return None;
    }
    if is_noisy_tracing(trimmed) {
        return None;
    }
    Some(trimmed.to_string())
}

/// Remove ANSI CSI escape sequences (`\x1b[…<letter>`) from `s`. Other
/// escape forms (OSC, charset selection, etc.) are left alone — they're
/// vanishingly rare in dev-tool stderr and CSI is what tracing-subscriber
/// emits.
fn strip_ansi_codes(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' && chars.peek() == Some(&'[') {
            chars.next(); // consume '['
            // Skip parameters / intermediate bytes, then the final
            // alphabetic byte that terminates the CSI sequence.
            while let Some(&p) = chars.peek() {
                chars.next();
                if p.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Codex sometimes mirrors app telemetry key/value fields onto stderr
/// after a tool output snippet, e.g. `mcp_server=... event.timestamp=...`.
/// That suffix buries the useful line in failure details. Strip it when it
/// trails real content, or let the caller drop the now-empty line.
fn strip_codex_telemetry_suffix(s: &str) -> &str {
    if let Some(idx) = s.find("mcp_server=") {
        let before = &s[..idx];
        if idx == 0 || before.chars().last().is_some_and(char::is_whitespace) {
            return before;
        }
    }
    s
}

/// Drop Codex transcript wrapper lines that describe token accounting or
/// output framing rather than the underlying failure.
fn is_codex_transcript_wrapper(line: &str) -> bool {
    line.starts_with("Original token count:") || line == "Output:" || line.starts_with("Wall time:")
}

/// True for lines that match `tracing-subscriber`'s default text
/// formatter at any level **except `ERROR`**. Format is roughly
/// `<RFC3339 timestamp ending in 'Z'>  <LEVEL>  <rest>`. The
/// two-space-padded LEVEL field (`" INFO"`, `"DEBUG"`, `"TRACE"`,
/// `" WARN"`, `"ERROR"`) is what we match against.
///
/// `WARN` is treated as noise even though it's not strictly
/// "low-level": codex's biggest WARN sources (`codex_core_plugins::
/// manifest` plugin-config warnings, deprecation warnings, etc.) fire
/// every turn and have nothing to do with run failure. Real run-killing
/// errors come through either at `ERROR` or as unstructured stderr
/// (gh CLI errors, curl failures, panic messages) — both pass through.
///
/// Lines without the trailing-`Z` timestamp prefix are considered real
/// stderr and pass through.
fn is_noisy_tracing(line: &str) -> bool {
    let Some((_ts, rest)) = line.split_once("Z ") else {
        return false;
    };
    let rest = rest.trim_start();
    rest.starts_with("INFO ")
        || rest.starts_with("DEBUG ")
        || rest.starts_with("TRACE ")
        || rest.starts_with("WARN ")
}

/// Volatile process-handle the bridge surfaces to the supervisor for
/// observability. PID is captured at spawn time, `exit_rx` fires once the
/// child wait task observes termination. See `.ai_design/runner_agent_bridge`
/// §4.4. The handle carries no ownership of the child — the process wrapper
/// retains exclusive ownership inside its wait task.
#[derive(Debug, Clone)]
pub struct AgentProcessHandle {
    pub pid: Option<u32>,
    pub exit_rx: watch::Receiver<Option<ExitSnapshot>>,
}

#[derive(Debug, Clone)]
pub struct ExitSnapshot {
    pub status_code: Option<i32>,
    pub signal: Option<i32>,
    pub observed_at: DateTime<Utc>,
}

/// A one-shot engine's stable exit channel, fed only by its current turn's
/// process.
///
/// Cursor, MuseCode and OpenClaw spawn one subprocess per turn but expose one
/// exit watch for the bridge's lifetime (the supervisor subscribes before the
/// first `run`). A turn's process can still be alive when the next turn
/// replaces it, and its exit then lands after the next turn has started.
/// Each process gets its own channel from [`ExitRelay::prepare`]; a relay task
/// copies its exit into the shared channel only while that process is still
/// the current one, so an old process's exit never marks the current turn as
/// exited.
#[derive(Clone)]
pub struct ExitRelay {
    tx: watch::Sender<Option<ExitSnapshot>>,
    /// Generation of the current process. Held while publishing, so a bump in
    /// [`PendingExit::activate`] and an old relay's send cannot interleave.
    current: Arc<std::sync::Mutex<u64>>,
}

impl ExitRelay {
    pub fn new() -> (Self, watch::Receiver<Option<ExitSnapshot>>) {
        let (tx, rx) = watch::channel(None);
        let relay = Self {
            tx,
            current: Arc::new(std::sync::Mutex::new(0)),
        };
        (relay, rx)
    }

    /// A fresh exit channel for a process about to be spawned. The process
    /// becomes the current one only at [`PendingExit::activate`], called once
    /// it has spawned: if the spawn fails, the previous process stays current
    /// and its exit is still relayed.
    pub fn prepare(&self) -> (watch::Sender<Option<ExitSnapshot>>, PendingExit) {
        let (proc_tx, proc_rx) = watch::channel::<Option<ExitSnapshot>>(None);
        let pending = PendingExit {
            relay: self.clone(),
            proc_rx,
        };
        (proc_tx, pending)
    }
}

/// A spawned process's exit channel, not yet the relay's current one (see
/// [`ExitRelay::prepare`]). Dropping it leaves the current process in place.
pub struct PendingExit {
    relay: ExitRelay,
    proc_rx: watch::Receiver<Option<ExitSnapshot>>,
}

impl PendingExit {
    /// Make this process the current one. Clears the shared value; a no-op
    /// clear (already `None`) sends no notification, so a subscriber that
    /// subscribed before `run` does not misread it as an exit. Earlier
    /// processes stop relaying. An exit this process published before the
    /// call is still relayed.
    pub fn activate(self) {
        let PendingExit { relay, mut proc_rx } = self;
        let generation = {
            let mut g = relay
                .current
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *g += 1;
            relay.tx.send_if_modified(|v| v.take().is_some());
            *g
        };
        tokio::spawn(async move {
            // `changed` still yields a value sent just before the sender drops.
            while proc_rx.changed().await.is_ok() {
                let snap = proc_rx.borrow_and_update().clone();
                let g = relay
                    .current
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if *g != generation {
                    return;
                }
                relay.tx.send_replace(snap);
            }
        });
    }
}

/// Events the bridge surfaces to the daemon's state machine. Agent-agnostic:
/// Codex and Claude both translate their native protocols into this shape.
#[derive(Debug, Clone)]
pub enum BridgeEvent {
    RunStarted {
        run_id: Uuid,
        thread_id: String,
    },
    Raw {
        run_id: Uuid,
        method: String,
        params: serde_json::Value,
    },
    ApprovalRequest {
        run_id: Uuid,
        approval_id: String,
        kind: ApprovalKind,
        payload: serde_json::Value,
        reason: Option<String>,
    },
    AwaitingReauth {
        run_id: Uuid,
        detail: Option<String>,
    },
    Completed {
        run_id: Uuid,
        done_payload: serde_json::Value,
    },
    Failed {
        run_id: Uuid,
        reason: FailureReason,
        detail: Option<String>,
    },
}

/// Why [`AgentBridge::spawn_sample`] did not produce a bridge.
#[derive(Debug)]
pub enum SampleLaunchError {
    /// The sample cannot run safely here; nothing was launched.
    Rejected(crate::sample::SampleError),
    /// The policy was accepted but the agent process failed to start.
    Spawn(anyhow::Error),
}

#[derive(Debug, Clone)]
pub struct RunPayload {
    pub run_id: Uuid,
    pub prompt: String,
    pub model: Option<String>,
}

/// Build the Open Dash-controlled environment for this runner's agent.
///
/// Empty for a user-enrolled runner, so its agent inherits the operator's
/// environment exactly as it always has. A managed runner instead gets its own
/// `CODEX_HOME`, the bundled CLI on `PATH`, `OPENDASH_CONFIG_DIR` /
/// `OPENDASH_DATA_DIR` pointing at the app's own tree (so the agent's `pidash
/// issue|comment|workpad` calls authenticate with the managed `[cli].token`
/// rather than a raw token in the environment), and a credential file read
/// once per spawn.
pub fn agent_env_for_config(runner: &RunnerConfig) -> crate::util::shell::AgentEnv {
    let managed = runner.codex.codex_home.is_some();
    crate::util::shell::AgentEnv {
        codex_home: runner.codex.codex_home.clone(),
        path_prepend: runner.codex.path_prepend.clone(),
        // The daemon's own config/data dirs, forwarded so the agent's `pidash`
        // calls land on the same tree the daemon is using. Read from this
        // process's environment rather than the runner config because they are
        // a property of the daemon (the desktop sets them when it spawns
        // `pidash __run`), not of any one runner. Only set here for a managed
        // runner: a user-enrolled runner receives them from the per-run
        // `RUN_ENV` scope instead (NEWPIDASH-363), so its `AgentEnv` stays
        // empty. When the daemon itself does not set them, neither path
        // forwards anything and the agent keeps resolving config the way it
        // always has, including from the default XDG location.
        config_dir: managed
            .then(|| std::env::var_os("OPENDASH_CONFIG_DIR").map(std::path::PathBuf::from))
            .flatten(),
        data_dir: managed
            .then(|| std::env::var_os("OPENDASH_DATA_DIR").map(std::path::PathBuf::from))
            .flatten(),
        model_token_file: runner.codex.model_token_file.clone(),
    }
}

/// Enum dispatch over the concrete bridges. Each variant owns the agent's
/// subprocess; the supervisor treats them uniformly. Grok and Antigravity
/// share the native-ACP driver (`crate::acp`); they stay separate variants
/// so each keeps its own profile (argv, model, interrupt and resume posture)
/// and reports its own wire `agent_kind`.
pub enum AgentBridge {
    Codex(crate::codex::bridge::Bridge),
    ClaudeCode(crate::claude_code::bridge::Bridge),
    CursorAgent(crate::cursor_agent::bridge::Bridge),
    OpenClaw(crate::openclaw::bridge::Bridge),
    Grok(crate::acp::Bridge),
    Antigravity(crate::acp::Bridge),
    MuseCode(crate::muse_code::bridge::Bridge),
}

/// Per-run cursor, paired with an `AgentBridge`. Holds agent-specific frame
/// translation state (sequence numbers, session ids).
pub enum AgentCursor {
    Codex(crate::codex::bridge::BridgeCursor),
    ClaudeCode(crate::claude_code::bridge::BridgeCursor),
    CursorAgent(crate::cursor_agent::bridge::BridgeCursor),
    OpenClaw(crate::openclaw::bridge::BridgeCursor),
    Grok(crate::acp::BridgeCursor),
    Antigravity(crate::acp::BridgeCursor),
    MuseCode(crate::muse_code::bridge::BridgeCursor),
}

impl AgentCursor {
    pub fn run_id(&self) -> Uuid {
        match self {
            AgentCursor::Codex(c) => c.run_id,
            AgentCursor::ClaudeCode(c) => c.run_id,
            AgentCursor::CursorAgent(c) => c.run_id,
            AgentCursor::OpenClaw(c) => c.run_id,
            AgentCursor::Grok(c) => c.run_id,
            AgentCursor::Antigravity(c) => c.run_id,
            AgentCursor::MuseCode(c) => c.run_id,
        }
    }

    pub fn thread_id(&self) -> &str {
        match self {
            AgentCursor::Codex(c) => &c.thread_id,
            AgentCursor::ClaudeCode(c) => &c.thread_id,
            AgentCursor::CursorAgent(c) => &c.thread_id,
            AgentCursor::OpenClaw(c) => &c.thread_id,
            AgentCursor::Grok(c) => &c.thread_id,
            AgentCursor::Antigravity(c) => &c.thread_id,
            AgentCursor::MuseCode(c) => &c.thread_id,
        }
    }

    /// Which agent CLI produced this run, as the stable wire string the cloud
    /// stores in ``AgentRun.agent_metadata["agent_kind"]`` (mirrors
    /// ``AgentChatSession.agent_kind``). Reported on the run-started call so a
    /// consumer can interpret ``local_session_id`` / ``thread_id``, whose
    /// meaning is agent-kind dependent (for Claude Code the runner aliases the
    /// session id as the thread id; for Codex the thread id is a distinct
    /// concept).
    pub fn agent_kind(&self) -> &'static str {
        match self {
            AgentCursor::Codex(_) => "codex",
            AgentCursor::ClaudeCode(_) => "claude_code",
            AgentCursor::CursorAgent(_) => "cursor_agent",
            AgentCursor::OpenClaw(_) => "openclaw",
            AgentCursor::Grok(_) => "grok",
            AgentCursor::Antigravity(_) => "antigravity",
            AgentCursor::MuseCode(_) => "muse_code",
        }
    }

    pub fn model(&self) -> Option<&str> {
        match self {
            AgentCursor::Codex(c) => c.model.as_deref(),
            AgentCursor::ClaudeCode(c) => c.model.as_deref(),
            AgentCursor::CursorAgent(c) => c.model.as_deref(),
            AgentCursor::OpenClaw(c) => c.model.as_deref(),
            AgentCursor::Grok(c) => c.model.as_deref(),
            AgentCursor::Antigravity(c) => c.model.as_deref(),
            AgentCursor::MuseCode(c) => c.model.as_deref(),
        }
    }
}

impl AgentBridge {
    /// Spawn the agent subprocess selected by the runner's config. Always
    /// starts a fresh agent session — see
    /// `.ai_design/ticking_optimization/design.md`.
    pub async fn spawn_from_config(
        runner: &RunnerConfig,
        cwd: &Path,
        model_override: Option<String>,
        log_dir: Option<&Path>,
    ) -> Result<Self> {
        Self::spawn_from_config_with_resume(runner, cwd, model_override, None, None, log_dir).await
    }

    /// Spawn a fresh agent process and session for a sample run, under the
    /// bridge's sample launch policy (`crate::sample::policy`). Only Claude
    /// Code and Codex support the sample; any other agent, or an installed
    /// version too old (or unreadable) to enforce the policy, is rejected
    /// before anything is launched.
    pub async fn spawn_sample(
        runner: &RunnerConfig,
        cwd: &Path,
        model_override: Option<String>,
        spec: &crate::sample::SampleSpec,
        run_id: Uuid,
        scratch_dir: &Path,
    ) -> std::result::Result<Self, SampleLaunchError> {
        use crate::sample::version::{SampleProvider, check_provider_version};
        let (provider, binary) = match runner.agent.kind {
            AgentKind::ClaudeCode => (SampleProvider::ClaudeCode, &runner.claude_code.binary),
            AgentKind::Codex => (SampleProvider::Codex, &runner.codex.binary),
            other => {
                return Err(SampleLaunchError::Rejected(
                    crate::sample::SampleError::Rejected(format!(
                        "the sample supports Claude Code and Codex; this runner uses {}",
                        other.display_name()
                    )),
                ));
            }
        };
        spec.validate().map_err(SampleLaunchError::Rejected)?;
        // The version is probed with exactly the environment the launch
        // below uses, so it is the same binary: Claude Code launches with no
        // Open Dash environment, Codex with the runner's environment under the
        // sample-only `CODEX_HOME`.
        let codex_policy = crate::sample::policy::CodexSamplePolicy::new();
        let (env, codex_home) = match provider {
            SampleProvider::ClaudeCode => (crate::util::shell::AgentEnv::default(), None),
            SampleProvider::Codex => {
                let operator = crate::sample::codex_home::operator_codex_home(
                    runner.codex.codex_home.as_deref(),
                );
                let home = crate::sample::codex_home::SampleCodexHome::create(
                    scratch_dir,
                    run_id,
                    operator.as_deref(),
                    &codex_policy,
                )
                .map_err(|e| {
                    SampleLaunchError::Spawn(
                        anyhow::Error::new(e).context("create the sample CODEX_HOME"),
                    )
                })?;
                let mut env = agent_env_for_config(runner);
                env.codex_home = Some(home.path().to_path_buf());
                (env, Some(home))
            }
        };
        let version = crate::sample::version::probe_version(binary, &env).await;
        check_provider_version(provider, version.as_deref())
            .map_err(SampleLaunchError::Rejected)?;
        let bridge = match provider {
            SampleProvider::ClaudeCode => {
                let policy = crate::sample::policy::ClaudeSamplePolicy::for_spec(spec);
                crate::claude_code::bridge::Bridge::spawn_sample(
                    binary,
                    cwd,
                    selected_model(
                        model_override.clone(),
                        runner.claude_code.model_default.clone(),
                    ),
                    selected_effort(
                        model_override.as_deref(),
                        runner.claude_code.model_default.as_deref(),
                        runner.claude_code.effort_default.clone(),
                    ),
                    &policy,
                )
                .await
                .map(AgentBridge::ClaudeCode)
            }
            SampleProvider::Codex => crate::codex::bridge::Bridge::spawn_sample(
                binary,
                cwd,
                selected_model(model_override.clone(), runner.codex.model_default.clone()),
                selected_effort(
                    model_override.as_deref(),
                    runner.codex.model_default.as_deref(),
                    runner.codex.effort_default.clone(),
                ),
                &env,
                codex_policy,
                codex_home.expect("codex sample home"),
            )
            .await
            .map(AgentBridge::Codex),
        };
        bridge.map_err(SampleLaunchError::Spawn)
    }

    /// Spawn the configured agent, optionally resuming a session and, for the
    /// built-in codex engine, pinning the per-thread approval `mode`. A `None`
    /// mode keeps the codex bridge's default (historical full-access) posture,
    /// which is what the cloud path passes so its behaviour is unchanged; only
    /// the local chat lane supplies an explicit mode.
    ///
    /// `log_dir` is the runner's log directory; the Antigravity bridge points
    /// its ACP server log (`--log-file`) there. Ignored by every other agent.
    pub async fn spawn_from_config_with_resume(
        runner: &RunnerConfig,
        cwd: &Path,
        model_override: Option<String>,
        resume_session_id: Option<&str>,
        mode: Option<crate::cloud::protocol::ApprovalMode>,
        log_dir: Option<&Path>,
    ) -> Result<Self> {
        match runner.agent.kind {
            AgentKind::Codex => {
                let engine_settings = mode
                    .map(crate::approval::engine_thread_settings)
                    .unwrap_or_default();
                let b = crate::codex::bridge::Bridge::spawn_with_env_and_resume(
                    &runner.codex.binary,
                    cwd,
                    selected_model(model_override.clone(), runner.codex.model_default.clone()),
                    selected_effort(
                        model_override.as_deref(),
                        runner.codex.model_default.as_deref(),
                        runner.codex.effort_default.clone(),
                    ),
                    engine_settings,
                    &agent_env_for_config(runner),
                    resume_session_id,
                )
                .await?;
                Ok(AgentBridge::Codex(b))
            }
            AgentKind::OpenDashAgent => {
                // The Open Dash Agent is Codex: the daemon supplies its
                // binary, CODEX_HOME and auth helper (`engine::agent`).
                let prepared = crate::opendash_agent::agent::prepare(runner)?;
                let engine_settings = mode
                    .map(crate::approval::engine_thread_settings)
                    .unwrap_or_default();
                let b = crate::codex::bridge::Bridge::spawn_with_env_and_resume(
                    &prepared.codex.binary,
                    cwd,
                    // The model is the profile's (CODEX_HOME/config.toml); a
                    // per-run override could name one the gateway lacks.
                    None,
                    None,
                    engine_settings,
                    &agent_env_for_config(&prepared),
                    resume_session_id,
                )
                .await?;
                Ok(AgentBridge::Codex(b))
            }
            AgentKind::ClaudeCode => {
                let b = crate::claude_code::bridge::Bridge::spawn_with_resume(
                    &runner.claude_code.binary,
                    cwd,
                    selected_model(
                        model_override.clone(),
                        runner.claude_code.model_default.clone(),
                    ),
                    selected_effort(
                        model_override.as_deref(),
                        runner.claude_code.model_default.as_deref(),
                        runner.claude_code.effort_default.clone(),
                    ),
                    resume_session_id,
                )
                .await?;
                Ok(AgentBridge::ClaudeCode(b))
            }
            AgentKind::CursorAgent => {
                let b = crate::cursor_agent::bridge::Bridge::spawn_with_resume(
                    &runner.cursor_agent.binary,
                    cwd,
                    selected_model(model_override, runner.cursor_agent.model_default.clone()),
                    resume_session_id,
                )
                .await?;
                Ok(AgentBridge::CursorAgent(b))
            }
            AgentKind::OpenClaw => {
                let b = crate::openclaw::bridge::Bridge::spawn_with_resume(
                    &runner.openclaw.binary,
                    cwd,
                    selected_model(model_override, runner.openclaw.model_default.clone()),
                    resume_session_id,
                )
                .await?;
                Ok(AgentBridge::OpenClaw(b))
            }
            AgentKind::Grok => {
                let b = crate::acp::Bridge::spawn_with_resume(
                    crate::grok::PROFILE,
                    &runner.grok.binary,
                    &crate::grok::argv(),
                    cwd,
                    selected_model(model_override, runner.grok.model_default.clone()),
                    resume_session_id,
                )
                .await?;
                Ok(AgentBridge::Grok(b))
            }
            AgentKind::Antigravity => {
                let b = crate::acp::Bridge::spawn_with_resume(
                    crate::antigravity::PROFILE,
                    &runner.antigravity.binary,
                    &crate::antigravity::argv(log_dir),
                    cwd,
                    selected_model(model_override, runner.antigravity.model_default.clone()),
                    resume_session_id,
                )
                .await?;
                Ok(AgentBridge::Antigravity(b))
            }
            AgentKind::MuseCode => {
                let b = crate::muse_code::bridge::Bridge::spawn_with_resume(
                    &runner.muse_code.binary,
                    cwd,
                    selected_model(
                        model_override.clone(),
                        runner.muse_code.model_default.clone(),
                    ),
                    selected_effort(
                        model_override.as_deref(),
                        runner.muse_code.model_default.as_deref(),
                        runner.muse_code.effort_default.clone(),
                    ),
                    resume_session_id,
                )
                .await?;
                Ok(AgentBridge::MuseCode(b))
            }
        }
    }

    pub async fn run(&mut self, payload: &RunPayload, cwd: &Path) -> Result<AgentCursor> {
        match self {
            AgentBridge::Codex(b) => Ok(AgentCursor::Codex(b.run(payload, cwd).await?)),
            AgentBridge::ClaudeCode(b) => Ok(AgentCursor::ClaudeCode(b.run(payload, cwd).await?)),
            AgentBridge::CursorAgent(b) => Ok(AgentCursor::CursorAgent(b.run(payload, cwd).await?)),
            AgentBridge::OpenClaw(b) => Ok(AgentCursor::OpenClaw(b.run(payload, cwd).await?)),
            AgentBridge::Grok(b) => Ok(AgentCursor::Grok(b.run(payload, cwd).await?)),
            AgentBridge::Antigravity(b) => Ok(AgentCursor::Antigravity(b.run(payload, cwd).await?)),
            AgentBridge::MuseCode(b) => Ok(AgentCursor::MuseCode(b.run(payload, cwd).await?)),
        }
    }

    pub async fn run_one_shot(&mut self, payload: &RunPayload, cwd: &Path) -> Result<AgentCursor> {
        match self {
            AgentBridge::Codex(b) => Ok(AgentCursor::Codex(b.run(payload, cwd).await?)),
            AgentBridge::ClaudeCode(b) => {
                Ok(AgentCursor::ClaudeCode(b.run_one_shot(payload, cwd).await?))
            }
            AgentBridge::CursorAgent(b) => Ok(AgentCursor::CursorAgent(
                b.run_one_shot(payload, cwd).await?,
            )),
            AgentBridge::OpenClaw(b) => {
                Ok(AgentCursor::OpenClaw(b.run_one_shot(payload, cwd).await?))
            }
            AgentBridge::Grok(b) => Ok(AgentCursor::Grok(b.run_one_shot(payload, cwd).await?)),
            AgentBridge::Antigravity(b) => Ok(AgentCursor::Antigravity(
                b.run_one_shot(payload, cwd).await?,
            )),
            AgentBridge::MuseCode(b) => {
                Ok(AgentCursor::MuseCode(b.run_one_shot(payload, cwd).await?))
            }
        }
    }

    /// Prepare a long-lived bridge for a chat session before the first user
    /// turn. Codex returns the reusable thread id created during warmup.
    /// Claude Code starts the stream-json subprocess and returns a session id
    /// only when one is already known from `--resume`; a fresh Claude session
    /// does not emit `system/init` until the first user message.
    pub async fn warm(&mut self, cwd: &Path) -> Result<Option<String>> {
        match self {
            AgentBridge::Codex(b) => Ok(Some(b.warm(cwd).await?)),
            AgentBridge::ClaudeCode(b) => b.warm(cwd).await,
            AgentBridge::CursorAgent(b) => b.warm(cwd).await,
            AgentBridge::OpenClaw(b) => b.warm(cwd).await,
            AgentBridge::Grok(b) => b.warm(cwd).await,
            AgentBridge::Antigravity(b) => b.warm(cwd).await,
            AgentBridge::MuseCode(b) => b.warm(cwd).await,
        }
    }

    /// Wait for the next batch of events from the agent. Returns `None` when
    /// the subprocess has closed its output stream (no more events will ever
    /// arrive); callers should surface that as a run failure.
    pub async fn next_events(&mut self, cursor: &mut AgentCursor) -> Option<Vec<BridgeEvent>> {
        match (self, cursor) {
            (AgentBridge::Codex(b), AgentCursor::Codex(c)) => {
                let frame = b.next_frame().await?;
                Some(c.translate(frame))
            }
            (AgentBridge::ClaudeCode(b), AgentCursor::ClaudeCode(c)) => b.next_events(c).await,
            (AgentBridge::CursorAgent(b), AgentCursor::CursorAgent(c)) => b.next_events(c).await,
            (AgentBridge::OpenClaw(b), AgentCursor::OpenClaw(c)) => b.next_events(c).await,
            (AgentBridge::Grok(b), AgentCursor::Grok(c)) => b.next_events(c).await,
            (AgentBridge::Antigravity(b), AgentCursor::Antigravity(c)) => b.next_events(c).await,
            (AgentBridge::MuseCode(b), AgentCursor::MuseCode(c)) => b.next_events(c).await,
            // These pairings are constructed together by `run`, so a mismatch
            // is a programmer error — fail loudly.
            _ => panic!("agent bridge and cursor variants mismatched"),
        }
    }

    pub async fn send_approval(
        &mut self,
        approval_id: &str,
        decision: ApprovalDecision,
    ) -> Result<()> {
        match self {
            AgentBridge::Codex(b) => b.send_approval(approval_id, decision).await,
            AgentBridge::ClaudeCode(b) => b.send_approval(approval_id, decision).await,
            AgentBridge::CursorAgent(b) => b.send_approval(approval_id, decision).await,
            AgentBridge::OpenClaw(b) => b.send_approval(approval_id, decision).await,
            AgentBridge::Grok(b) => b.send_approval(approval_id, decision).await,
            AgentBridge::Antigravity(b) => b.send_approval(approval_id, decision).await,
            AgentBridge::MuseCode(b) => b.send_approval(approval_id, decision).await,
        }
    }

    pub async fn interrupt(&mut self) -> Result<()> {
        match self {
            AgentBridge::Codex(b) => b.interrupt().await,
            AgentBridge::ClaudeCode(b) => b.interrupt().await,
            AgentBridge::CursorAgent(b) => b.interrupt().await,
            AgentBridge::OpenClaw(b) => b.interrupt().await,
            AgentBridge::Grok(b) => b.interrupt().await,
            AgentBridge::Antigravity(b) => b.interrupt().await,
            AgentBridge::MuseCode(b) => b.interrupt().await,
        }
    }

    pub async fn shutdown(self, grace: Duration) -> Result<()> {
        match self {
            AgentBridge::Codex(b) => b.server.shutdown(grace).await,
            AgentBridge::ClaudeCode(b) => b.shutdown(grace).await,
            AgentBridge::CursorAgent(b) => b.shutdown(grace).await,
            AgentBridge::OpenClaw(b) => b.shutdown(grace).await,
            AgentBridge::Grok(b) => b.shutdown(grace).await,
            AgentBridge::Antigravity(b) => b.shutdown(grace).await,
            AgentBridge::MuseCode(b) => b.shutdown(grace).await,
        }
    }

    /// Bridge-owned observability handle: the agent subprocess's PID and a
    /// watch receiver that yields `Some(ExitSnapshot)` once the wait task
    /// observes termination. Supervisor uses this to drive
    /// `state.set_agent_pid` / `set_agent_alive`.
    pub fn process_handle(&self) -> AgentProcessHandle {
        match self {
            AgentBridge::Codex(b) => b.server.process_handle(),
            AgentBridge::ClaudeCode(b) => b.process_handle(),
            AgentBridge::CursorAgent(b) => b.process_handle(),
            AgentBridge::OpenClaw(b) => b.process_handle(),
            AgentBridge::Grok(b) => b.process_handle(),
            AgentBridge::Antigravity(b) => b.process_handle(),
            AgentBridge::MuseCode(b) => b.process_handle(),
        }
    }

    /// Snapshot the last N lines of agent stderr **plus** the running
    /// tally of rejected lines (codex tracing noise, blank lines, etc.).
    /// Used by the supervisor to enrich `RunFailed` details so the
    /// cloud / UI can tell the user *why* the agent died beyond just
    /// "agent stdout closed" or "no agent frames for 5 minutes".
    pub async fn recent_stderr(&self) -> StderrSnapshot {
        match self {
            AgentBridge::Codex(b) => b.server.recent_stderr().await,
            AgentBridge::ClaudeCode(b) => b.recent_stderr().await,
            AgentBridge::CursorAgent(b) => b.recent_stderr().await,
            AgentBridge::OpenClaw(b) => b.recent_stderr().await,
            AgentBridge::Grok(b) => b.recent_stderr().await,
            AgentBridge::Antigravity(b) => b.recent_stderr().await,
            AgentBridge::MuseCode(b) => b.recent_stderr().await,
        }
    }
}

fn selected_model(
    model_override: Option<String>,
    configured_default: Option<String>,
) -> Option<String> {
    model_override.or(configured_default)
}

/// The configured effort, unless a per-run override swaps in a different
/// model: the effort was chosen (and validated) for the configured model, so
/// it is dropped rather than paired with a model that may not take it. The
/// overriding run then gets the agent's default effort.
fn selected_effort(
    model_override: Option<&str>,
    configured_model: Option<&str>,
    configured_effort: Option<String>,
) -> Option<String> {
    match model_override {
        Some(model) if Some(model) != configured_model => None,
        _ => configured_effort,
    }
}

#[cfg(test)]
mod tests {
    use super::{
        EngineStartTimeout, STDERR_LINE_CAP_BYTES, StderrBuffer, is_engine_start_timeout,
        sanitize_stderr_line, selected_effort, selected_model, strip_ansi_codes,
    };
    use super::{ExitRelay, ExitSnapshot};
    use chrono::Utc;
    use std::time::Duration;

    /// Prepare and activate at once: a process that spawned.
    fn spawned(relay: &ExitRelay) -> tokio::sync::watch::Sender<Option<ExitSnapshot>> {
        let (tx, pending) = relay.prepare();
        pending.activate();
        tx
    }

    fn snap(code: i32) -> ExitSnapshot {
        ExitSnapshot {
            status_code: Some(code),
            signal: None,
            observed_at: Utc::now(),
        }
    }

    #[tokio::test]
    async fn exit_relay_ignores_a_replaced_process_and_relays_the_current_one() {
        let (relay, rx) = ExitRelay::new();
        let old = spawned(&relay);
        let current = spawned(&relay);
        // The replaced process exits after the next one became current.
        let _ = old.send(Some(snap(1)));
        drop(old);
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(rx.borrow().is_none(), "a replaced process must not publish");

        let _ = current.send(Some(snap(0)));
        drop(current);
        let mut rx2 = rx.clone();
        let got = tokio::time::timeout(Duration::from_secs(2), rx2.wait_for(|v| v.is_some()))
            .await
            .expect("the current process's exit is relayed")
            .expect("channel open")
            .as_ref()
            .and_then(|s| s.status_code);
        assert_eq!(got, Some(0));
    }

    /// Review of #3503 at 4402e95: a turn whose process fails to spawn must
    /// leave the previous process current, so its exit is still seen.
    #[tokio::test]
    async fn a_failed_spawn_keeps_the_previous_process_current() {
        let (relay, mut rx) = ExitRelay::new();
        let previous = spawned(&relay);
        // The next turn prepares a channel, then its spawn fails.
        let (failed_tx, failed) = relay.prepare();
        drop(failed);
        drop(failed_tx);
        let _ = previous.send(Some(snap(3)));
        let got = tokio::time::timeout(Duration::from_secs(2), rx.wait_for(|v| v.is_some()))
            .await
            .expect("the previous process's exit was not relayed")
            .expect("open")
            .as_ref()
            .and_then(|s| s.status_code);
        assert_eq!(got, Some(3));
    }

    /// An exit published between the spawn and `activate` is not lost.
    #[tokio::test]
    async fn an_exit_before_activation_is_relayed() {
        let (relay, mut rx) = ExitRelay::new();
        let (tx, pending) = relay.prepare();
        let _ = tx.send(Some(snap(0)));
        drop(tx);
        pending.activate();
        tokio::time::timeout(Duration::from_secs(2), rx.wait_for(|v| v.is_some()))
            .await
            .expect("an early exit was lost")
            .expect("open");
    }

    #[tokio::test]
    async fn exit_relay_next_clears_without_a_spurious_notification() {
        let (relay, mut rx) = ExitRelay::new();
        let _first = spawned(&relay);
        assert!(
            !rx.has_changed().unwrap(),
            "clearing an already-empty value must not notify"
        );
        let second = spawned(&relay);
        let _ = second.send(Some(snap(0)));
        tokio::time::timeout(Duration::from_secs(2), rx.wait_for(|v| v.is_some()))
            .await
            .expect("relayed")
            .expect("open");
        let _third = spawned(&relay);
        assert!(rx.borrow_and_update().is_none(), "next clears a prior exit");
    }

    #[test]
    fn stderr_buffer_evicts_oldest_when_full() {
        let mut buf = StderrBuffer::new(3);
        buf.push("a");
        buf.push("b");
        buf.push("c");
        buf.push("d");
        let snap = buf.snapshot();
        assert_eq!(snap.lines, vec!["b", "c", "d"]);
        assert_eq!(snap.dropped, 0);
    }

    #[test]
    fn stderr_buffer_counts_dropped_noise_lines() {
        // The footer in the failure detail relies on this counter to
        // tell the user how many lines were filtered. Push a mix of
        // noise + real content and assert the count matches.
        let mut buf = StderrBuffer::new(5);
        buf.push("real error: ENOENT /tmp/missing");
        buf.push("2026-05-03T07:27:06.636239Z  INFO codex.sse_event"); // dropped
        buf.push(""); // dropped (empty)
        buf.push("2026-05-03T15:35:11.448580Z  WARN plugin warning"); // dropped
        buf.push("another real error");
        let snap = buf.snapshot();
        assert_eq!(
            snap.lines,
            vec!["real error: ENOENT /tmp/missing", "another real error"]
        );
        assert_eq!(snap.dropped, 3, "should count all 3 rejected lines");
    }

    #[test]
    fn strip_ansi_codes_removes_csi_escapes() {
        // Real codex tracing output: timestamp + level wrapped in
        // color CSI sequences. Strip should leave plain text intact.
        let input = "\x1b[2m2026-05-03T07:27:06.636239Z\x1b[0m \x1b[32m INFO\x1b[0m hello";
        assert_eq!(
            strip_ansi_codes(input),
            "2026-05-03T07:27:06.636239Z  INFO hello"
        );
    }

    #[test]
    fn strip_ansi_codes_passes_plain_text_unchanged() {
        let input = "permission denied (publickey)";
        assert_eq!(strip_ansi_codes(input), input);
    }

    #[test]
    fn sanitize_drops_codex_info_tracing_lines() {
        // The exact pattern that flooded the failure-comment field —
        // codex's per-event INFO log, ANSI-colored. Should be dropped.
        let input = "\x1b[2m2026-05-03T07:27:06.636239Z\x1b[0m \x1b[32m INFO\x1b[0m \
             session_loop{thread_id=abc}: codex.sse_event";
        assert_eq!(sanitize_stderr_line(input), None);
    }

    #[test]
    fn sanitize_drops_info_debug_trace_warn() {
        // INFO/DEBUG/TRACE are noise by definition. WARN is also dropped:
        // codex's biggest WARN sources (codex_core_plugins::manifest,
        // deprecation warnings) fire every turn and have nothing to do
        // with run failure. Observed in real failure comments after the
        // initial sanitization shipped — WARN noise still buried the
        // useful diagnostic content.
        for level in ["INFO", "DEBUG", "TRACE", "WARN"] {
            let input = format!("2026-05-03T07:27:06.636239Z {level} something");
            assert_eq!(sanitize_stderr_line(&input), None, "should drop {level}",);
        }
    }

    #[test]
    fn sanitize_drops_real_codex_plugin_warn() {
        // Verbatim shape from a production failure comment.
        let input = "2026-05-03T15:35:11.448580Z  WARN session_loop\
                     {thread_id=019dee78-85e7-7742-afd8-1fdb9725379f}:\
                     submission_dispatch{...}:turn{...}: \
                     codex_core_plugins::manifest: ignoring \
                     interface.defaultPrompt: prompt must be at most \
                     128 characters path=/home/rich/.codex/...";
        assert_eq!(sanitize_stderr_line(input), None);
    }

    #[test]
    fn sanitize_keeps_error_tracing_lines() {
        // ERROR is the one tracing level we keep — codex emits these
        // on real failures (e.g. session-state corruption). Filter
        // priority: keep signal, even if it costs a bit of noise.
        let err = "2026-05-03T07:27:06.636239Z ERROR network: timed out";
        assert!(sanitize_stderr_line(err).is_some());
    }

    #[test]
    fn sanitize_keeps_unstructured_stderr() {
        // Panics, raw error messages, gh CLI output — anything that
        // doesn't match the tracing format passes through.
        let panic = "thread 'main' panicked at 'oh no', src/main.rs:42";
        let gh = "gh: error: HTTP 401: Bad credentials";
        assert!(sanitize_stderr_line(panic).is_some());
        assert!(sanitize_stderr_line(gh).is_some());
    }

    #[test]
    fn sanitize_drops_codex_transcript_wrappers() {
        for line in [
            "Original token count: 85",
            "Output:",
            "Wall time: 0.0000 seconds",
        ] {
            assert_eq!(sanitize_stderr_line(line), None, "should drop {line}");
        }
        assert_eq!(
            sanitize_stderr_line("Process exited with code 1"),
            Some("Process exited with code 1".into())
        );
    }

    #[test]
    fn sanitize_strips_codex_telemetry_suffix() {
        let noisy = "gh: error: HTTP 401 mcp_server= mcp_server_origin= event.timestamp=2026-05-29T05:25:42.074Z conversation.id=abc";
        assert_eq!(
            sanitize_stderr_line(noisy),
            Some("gh: error: HTTP 401".into())
        );
        assert_eq!(
            sanitize_stderr_line(
                " mcp_server= mcp_server_origin= event.timestamp=2026-05-29T05:25:42.074Z"
            ),
            None
        );
        assert_eq!(
            sanitize_stderr_line(
                "mcp_server= mcp_server_origin= event.timestamp=2026-05-29T05:25:42.074Z"
            ),
            None
        );
    }

    #[test]
    fn sanitize_drops_empty_lines() {
        assert_eq!(sanitize_stderr_line(""), None);
        assert_eq!(sanitize_stderr_line("   "), None);
        assert_eq!(sanitize_stderr_line("\x1b[0m\x1b[2m"), None);
    }

    #[test]
    fn buffer_skips_filtered_lines() {
        // Integration: if the drain task pushes a noise line, the buffer
        // shouldn't grow.
        let mut buf = StderrBuffer::new(5);
        buf.push("\x1b[2m2026-05-03T00:00:00Z\x1b[0m  INFO noise");
        buf.push("real error: ENOENT /tmp/missing");
        buf.push("\x1b[2m2026-05-03T00:00:01Z\x1b[0m DEBUG noise");
        assert_eq!(
            buf.snapshot().lines,
            vec!["real error: ENOENT /tmp/missing"]
        );
    }

    #[test]
    fn stderr_buffer_truncates_long_lines() {
        let mut buf = StderrBuffer::new(2);
        let long = "x".repeat(STDERR_LINE_CAP_BYTES * 2);
        buf.push(&long);
        let snap = buf.snapshot();
        assert_eq!(snap.lines.len(), 1);
        // Truncated line ends with a one-char ellipsis sentinel.
        assert!(
            snap.lines[0].ends_with('…'),
            "expected ellipsis sentinel: {snap:?}"
        );
        // Truncation respects char-boundary semantics: result fits within cap +
        // the multi-byte ellipsis.
        assert!(snap.lines[0].len() <= STDERR_LINE_CAP_BYTES + 4);
    }

    #[test]
    fn stderr_buffer_handles_multibyte_input() {
        let mut buf = StderrBuffer::new(1);
        // "ä" is 2 bytes; build a string that crosses the cap mid-character.
        let line: String = "ä".repeat(STDERR_LINE_CAP_BYTES);
        buf.push(&line);
        // Should not panic on truncation (regression: naive byte slicing
        // would split a multi-byte sequence).
        assert_eq!(buf.snapshot().lines.len(), 1);
    }

    #[test]
    fn selected_model_prefers_run_override() {
        assert_eq!(
            selected_model(
                Some("claude-override".into()),
                Some("claude-default".into())
            ),
            Some("claude-override".into())
        );
    }

    #[test]
    fn selected_model_falls_back_to_config_default() {
        assert_eq!(
            selected_model(None, Some("claude-default".into())),
            Some("claude-default".into())
        );
    }

    #[test]
    fn selected_effort_is_dropped_when_an_override_changes_the_model() {
        let effort = || Some("max".to_string());
        assert_eq!(selected_effort(None, Some("opus"), effort()), effort());
        assert_eq!(
            selected_effort(Some("opus"), Some("opus"), effort()),
            effort()
        );
        assert_eq!(selected_effort(Some("haiku"), Some("opus"), effort()), None);
        assert_eq!(selected_effort(Some("haiku"), None, effort()), None);
    }

    #[test]
    fn selected_model_returns_none_when_unset() {
        assert_eq!(selected_model(None, None), None);
    }

    /// The outer startup wrapper surfaces a typed expiry whose detail text
    /// keeps the historic message (failure comments name it).
    #[test]
    fn startup_deadline_expiry_is_typed_and_message_stable() {
        let err = EngineStartTimeout::new();
        assert_eq!(format!("{err}"), "engine startup timed out after 120s");
        let err: anyhow::Error = err.into();
        assert!(is_engine_start_timeout(&err));
    }

    /// Every bridge bounds its own startup wait the same way
    /// (`tokio::time::timeout(..).await.context(..)?`), which preserves the
    /// `Elapsed` as the chain source — that shape must also read as a start
    /// timeout. A plain agent-side failure must not.
    #[tokio::test]
    async fn bridge_style_startup_wait_expiry_reads_as_start_timeout() {
        let elapsed = tokio::time::timeout(Duration::from_millis(1), std::future::pending::<()>())
            .await
            .expect_err("pending never resolves");
        let err =
            anyhow::Error::new(elapsed).context("timed out waiting for run.lifecycle.started");
        assert!(is_engine_start_timeout(&err));
        // The pre-context shape (bare `Elapsed`) counts too.
        let bare: anyhow::Error =
            tokio::time::timeout(Duration::from_millis(1), std::future::pending::<()>())
                .await
                .expect_err("pending never resolves")
                .into();
        assert!(is_engine_start_timeout(&bare));
        // A genuine agent-side failure is not a start timeout.
        let crash: anyhow::Error = anyhow::anyhow!("codex rpc error -1: something broke");
        assert!(!is_engine_start_timeout(&crash));
        let wrapped = crash.context("engine failed during startup handshake");
        assert!(!is_engine_start_timeout(&wrapped));
    }
}

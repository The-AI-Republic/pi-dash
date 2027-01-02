use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::dto::{
    ApprovalDecision, ApprovalKind, ApprovalMode, ApprovalRecord, ObservabilitySnapshot,
    ReadinessReport, RunSummary, RunnerReadiness, RunnerStatus,
};

/// IPC wire version. Bumped on incompatible shape changes between
/// `pidash` (CLI/TUI) and the in-process daemon. Client and daemon
/// ship in the same binary, so this is mostly a guard against running
/// a stale `pidash` binary against a freshly-restarted daemon during
/// dev (out-of-tree mismatch surfaces as a clean error rather than a
/// confusing serde failure).
///
/// v2 reshaped `StatusSnapshot` from a single-runner record into
/// `{ daemon, runners: Vec<RunnerStatusSnapshot> }` and added the
/// `runner` selector to every per-runner request variant.
///
/// v3 added the optional `observability` field to
/// `RunnerStatusSnapshot` so the TUI can surface per-active-run
/// telemetry (turn count, tokens, agent pid, last event) that the
/// daemon already collects under `agent_observability_v1`. The same
/// bump also added `RunnerRemoveLocal`, the CLI's "tell the daemon to
/// clean up this runner without going through the cloud" verb. Older
/// daemons reject the variant with an `unknown method` error; the CLI
/// catches that and falls back to direct config mutation, so mixed
/// daemon/CLI pairs during dev stay safe.
///
/// v4 added the local-chat message types for PDASHOSS01-159 (the
/// desktop's direct chat with the built-in agent engine, no cloud
/// relay): the `Chat{Warm,Send,Cancel,Close,Decide}` requests and the
/// `Chat{Started,MessageStarted,Event,ApprovalRequest,MessageCompleted,
/// Failed,Closed}` streamed responses. They deliberately mirror the
/// cloud `ServerMsg::Chat*` / `ClientMsg::Chat*` frames
/// (`runner/src/cloud/protocol.rs`) so the daemon can drive the same
/// chat runtime and translate its events onto this local IPC socket
/// instead of the cloud session. Older daemons reject the new methods
/// with an `unknown method` error, and a daemon that carries the wire
/// types but not the handler yet answers with a `501` error — either
/// way a version mismatch surfaces cleanly rather than as a confusing
/// serde failure.
///
/// v5 (PIDESKAPP-122, the daemon foundation of
/// `.ai_design/built_engine_as_runner/design.md` §4.4, §4.9 and §5) added
/// `Hello` (the discovery handshake that reports this version), the
/// per-runner `RunnerReconfigure`, `CredentialsReload`, and the
/// `workspace_signed_out` flag on `RunnerStatusSnapshot`. A client that
/// gets no `Hello` answer is talking to a daemon older than v5.
///
/// v6 (PIDESKAPP-121, the built-in engine in the CLI, design §4.3 and §5)
/// added `EngineModelToken` (the engine's auth helper asks the daemon for
/// the current model token), `EngineStatus`, `EngineRunnerAdd` /
/// `EngineRunnerRemove`, `EngineSettingsGet` / `EngineSettingsSet`, and the
/// `engine_detail` field on `HelloInfo`. `Hello.engine` keeps its v5 shape.
/// v7 (NEWPIDASH-241) added `MachineRunLimitSet` (live limit 1-65535) and
/// `RunQueueSnapshot` (mode/limit/active/waiting/held/revision/blocked_reason)
/// for the dev-machine AgentRun queue. `DaemonInfo.run_queue` carries the
/// snapshot; Configuration RunQueueRecover shows supported/unsupported +
/// underlying storage state + diagnostics + Retry. Older daemons reject the
/// new verbs as unknown; the CLI falls back gracefully.
/// Still within v6 (no release shipped v6 without them, and every addition
/// is optional on the wire): `EngineSetPaused`, the pause fields of
/// `EngineStatusInfo` (`paused_by_owner`, `auto_pause_reason`,
/// `pause_checked_at`), and local chat on the daemon's own engine profile —
/// a `Chat*` request with no `runner` selector and an absolute `cwd` runs on
/// the machine-level built-in engine, not on a project runner.
/// Still v7 (no bump): desktop_unified_signin §5, §6.1 added
/// `SessionHandoff` and the `auth_state` / `auth_event` fields on
/// `HelloInfo`. The new fields are optional on the wire, so older apps keep
/// working against a new daemon; the new verb is answered with an error by
/// older daemons, which clients treat as "cannot hand off" (§8).
/// Still v7 (no bump): `ReadinessRecheck` and the optional `readiness`
/// field on `RunnerStatusSnapshot` (service-context readiness). An older
/// daemon answers the verb with an unknown-method error and omits the field.
pub const IPC_VERSION: u32 = 7;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "method", content = "params", rename_all = "snake_case")]
pub enum Request {
    /// Discovery handshake (v5): the daemon answers with
    /// [`Response::Hello`] — its version, [`IPC_VERSION`], the signed-in
    /// account, the workspaces it holds credentials for, the machine id
    /// and the built-in engine's state. A daemon older than v5 answers an
    /// error, which a client treats as "too old".
    Hello,
    /// Activate an already-persisted runner without restarting other
    /// runners. Since v5 a runner that is already running is restarted
    /// in-process when its block on disk changed, and the daemon re-reads
    /// the workspace tokens first, so a runner of a workspace signed in
    /// after the daemon started comes up without a restart.
    RunnerActivateLocal { runner: String },
    /// Change one runner's settings without restarting the daemon (v5):
    /// the daemon stops that runner, rewrites its `[[runner]]` block under
    /// the config lock, validates the result and starts it again. Every
    /// other runner keeps running. Refused while the runner has a run or a
    /// local chat turn in flight.
    RunnerReconfigure {
        runner: String,
        changes: RunnerChanges,
    },
    /// Re-read the workspace tokens from `config.toml` (v5), after
    /// `pidash auth login` / `logout`. Runners whose workspace's token
    /// changed are restarted in-process; nothing else is touched.
    CredentialsReload,

    // ---- Built-in engine (v6, PIDESKAPP-121) ------------------------
    /// The engine's command-backed auth helper (`pidash __engine
    /// model-token`) asks for the current model token. The daemon holds it
    /// in memory only and refreshes it when under 60 s remain. Answered
    /// with [`Response::EngineModelToken`], or an error carrying the
    /// server's `reason_code` (e.g. `engine_sign_in_required`).
    EngineModelToken,
    /// Machine-level engine state: [`Response::EngineStatus`].
    EngineStatus,
    /// Set the owner's "Pause the built-in engine" switch for this machine
    /// (`pidash engine pause` / `resume`, the app). The daemon asks the
    /// server, caches the machine's pause state from the answer and replies
    /// with [`Response::EngineStatus`].
    EngineSetPaused { paused: bool },
    /// Turn the built-in engine on for a project (design §5): the daemon
    /// checks the local runner cap and the engine's availability, enrols
    /// an engine runner with the workspace's daemon credential, allocates
    /// its folder under `[engine] task_root` (or uses `working_dir`),
    /// writes the block under the config lock and starts it in-process.
    /// Answered with [`Response::EngineRunnerAdded`].
    EngineRunnerAdd {
        workspace: String,
        project: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        working_dir: Option<std::path::PathBuf>,
    },
    /// Turn the engine off for one project: revoke the runner in the cloud
    /// and remove it locally (its folder is kept on disk).
    EngineRunnerRemove { runner: String },
    /// The daemon's engine settings: [`Response::EngineSettings`].
    EngineSettingsGet,
    /// Change the engine settings. `task_root = None` returns to the
    /// default root. The daemon validates the root (design §10) and keeps
    /// the old value when a rule fails. Answered with
    /// [`Response::EngineSettings`].
    EngineSettingsSet {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        task_root: Option<std::path::PathBuf>,
    },
    /// One-shot current-state snapshot.
    StatusGet,
    /// Subscribe to status deltas (stream until the connection closes).
    StatusSubscribe,
    /// Fetch the configuration (redacted of credentials).
    ConfigGet,
    /// Push a new config. The current daemon deep-merges `patch` into
    /// the on-disk config and reloads the whole thing, so `runner` is
    /// **reserved / informational** — it has no effect today. The TUI's
    /// only caller writes the full `config_working`, which is fine
    /// against this implementation. The field is kept on the wire so
    /// the future per-runner live-patch flow can opt-in without a
    /// breaking IPC bump.
    ConfigUpdate {
        patch: serde_json::Value,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        runner: Option<String>,
    },
    /// Paginated runs list from the local index. ``runner`` filters to
    /// one runner's history. When omitted on a multi-runner daemon,
    /// returns the union (callers can disambiguate by `runner_id` on
    /// each `RunSummary`).
    RunsList {
        limit: Option<usize>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        runner: Option<String>,
    },
    /// Single run + events (bounded). Run IDs are globally unique so
    /// ``runner`` is optional; when omitted the daemon scans every
    /// instance's history.
    RunsGet {
        run_id: Uuid,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        runner: Option<String>,
    },
    /// Pending approvals snapshot. ``runner`` filters to one
    /// instance's approvals; omitted = union across all runners.
    ApprovalsList {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        runner: Option<String>,
    },
    /// Decide an approval from the local surface. ``runner`` is
    /// required when N>1 because approval IDs are minted per-runner
    /// and the daemon needs to know which mailbox to dispatch the
    /// decision to.
    ApprovalsDecide {
        approval_id: String,
        decision: ApprovalDecision,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        runner: Option<String>,
    },
    /// Doctor suite. ``runner`` runs the per-runner checks against one
    /// configured runner; omitted = walk every runner.
    DoctorRun {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        runner: Option<String>,
        /// The config dir the client asked about. A daemon using another
        /// one answers with an error instead of reporting on its own
        /// config. Omitted by older clients.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        config_dir: Option<std::path::PathBuf>,
    },
    /// Re-run the readiness checks inside the daemon (the service context)
    /// for one runner, or every runner when ``runner`` is omitted, and
    /// answer with [`Response::Readiness`]. Uses the existing enrollment:
    /// nothing is re-registered and no credential changes.
    ReadinessRecheck {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        runner: Option<String>,
    },
    /// Legacy reconnect verb: kicks every runner's reconnect, like
    /// [`Request::Reconnect`] with no selector.
    RunnerReconnect,
    /// Retry the cloud connection now (`pidash reconnect [<runner>]`):
    /// cuts the current backoff wait short and starts the backoff schedule
    /// over. ``runner`` limits it to one runner; omitted = every runner.
    /// An older daemon rejects this verb as unknown.
    Reconnect {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        runner: Option<String>,
    },
    /// Deregister + stop.
    RunnerDisconnect,
    /// Local-only runner removal (cloud is **not** contacted).
    ///
    /// Used by ``pidash runner remove`` when the user passed
    /// ``--local-only`` or when the cloud is unreachable. The daemon
    /// runs the same teardown the cloud's ``remove_runner`` wire frame
    /// would trigger: cancel any in-flight run, drop the per-runner
    /// data dir, strip the matching ``[[runner]]`` block from
    /// ``config.toml`` under the host-wide config lock, and exit just
    /// this runner's RunnerLoop. The shared ``pidash.service`` systemd
    /// unit is deliberately not touched.
    ///
    /// Without this verb, the CLI's offline / local-only paths edited
    /// ``config.toml`` directly while the daemon kept polling against
    /// its in-memory copy and re-creating the data dir, until the
    /// operator manually restarted the service.
    RunnerRemoveLocal { runner: String },
    /// Set the machine-level concurrent issue-run limit (NEWPIDASH-241 T7).
    /// Applied live without restarting active work; decreases drain, increases admit.
    MachineRunLimitSet { limit: u16 },
    /// Snapshot of the durable FIFO queue (NEWPIDASH-241 T7).
    RunQueueSnapshot,
    /// Desktop session handoff (desktop_unified_signin §5): the app's
    /// `challenge` = base64url(SHA-256(verifier)) for the verifier held only
    /// in the app's memory. The daemon trades it for a single-use code with
    /// one of its workspace credentials and answers with
    /// [`Response::SessionHandoff`]. Older daemons reject this verb as
    /// unknown; the app then falls back to a browser sign-in (§8).
    SessionHandoff { challenge: String },

    // ---- Local chat (PDASHOSS01-159, IPC v4) ------------------------
    //
    // These drive the built-in agent engine directly from the desktop
    // host, with events streamed back over this same IPC connection
    // rather than relayed through the Pi Dash cloud. Each mirrors the
    // cloud `ServerMsg::Chat*` frame it is named after so the daemon
    // handler can reuse the existing chat runtime. They carry an optional
    // `runner` selector. Without one, a request with an absolute `cwd`
    // runs on the daemon's own engine profile (design §12.1: the machine's
    // built-in engine, no project runner, not blocked by runs; a `cwd`
    // inside any runner's working dir is refused), and cancel / close /
    // decide follow the session to whichever host holds it.
    /// Warm a local chat session's engine without submitting a turn.
    /// Streams `ChatEvent` frames (`kind: "chat_warmed"` /
    /// `"chat_warm_failed"`) then a terminal `Ack`. Mirrors `ChatWarm`.
    ChatWarm {
        chat_session_id: Uuid,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        runner: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cwd: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        /// Approval mode for this session's engine thread. Absent = the
        /// engine's historical full-access posture (no prompts). Captured when
        /// the session's bridge is first spawned; changing it later takes
        /// effect on the next thread, not a turn already in flight.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mode: Option<ApprovalMode>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        local_thread_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        local_session_id: Option<String>,
    },
    /// Submit a user turn to a local chat session. The connection then
    /// streams that turn's `ChatStarted` / `ChatMessageStarted` /
    /// `ChatEvent` / `ChatApprovalRequest` frames until a terminal
    /// `ChatMessageCompleted` or `ChatFailed`, then `Ack`. Approvals are
    /// answered out-of-band on a second connection via `ChatDecide`,
    /// because this connection is busy streaming the turn. Mirrors
    /// `ChatUserMessage`.
    ChatSend {
        chat_session_id: Uuid,
        message_id: Uuid,
        content: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        runner: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cwd: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        /// See [`Request::ChatWarm::mode`]. Only consulted when this send is
        /// what first spawns the session bridge; otherwise the mode the
        /// session was warmed with is kept for the whole thread.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mode: Option<ApprovalMode>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        local_thread_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        local_session_id: Option<String>,
    },
    /// Interrupt the in-flight turn of a local chat session (the
    /// engine's `turn/interrupt`). Mirrors `ChatCancel`.
    ChatCancel {
        chat_session_id: Uuid,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        runner: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    /// Close a local chat session, releasing its engine runtime. Mirrors
    /// `ChatClose`.
    ChatClose {
        chat_session_id: Uuid,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        runner: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    /// Answer a pending chat approval. `local_approval_id` is the id
    /// surfaced in a `ChatApprovalRequest`; the decision routes into the
    /// runner's shared approval router as `DecisionSource::Local`,
    /// unblocking the turn. Mirrors `ChatDecide` (minus the cloud-only
    /// `approval_id`/`decided_by` bookkeeping — the local surface keys
    /// approvals on `local_approval_id`).
    ChatDecide {
        chat_session_id: Uuid,
        local_approval_id: String,
        decision: ApprovalDecision,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        runner: Option<String>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "result", content = "data", rename_all = "snake_case")]
pub enum Response {
    /// Answer to [`Request::Hello`].
    Hello(HelloInfo),
    /// Answer to [`Request::EngineModelToken`].
    EngineModelToken {
        token: String,
        expires_at: DateTime<Utc>,
    },
    /// Answer to [`Request::EngineStatus`].
    EngineStatus(EngineStatusInfo),
    /// Answer to [`Request::EngineRunnerAdd`].
    EngineRunnerAdded(EngineRunnerInfo),
    /// Answer to [`Request::EngineSettingsGet`] / [`Request::EngineSettingsSet`].
    EngineSettings(EngineSettings),
    Status(StatusSnapshot),
    Config(serde_json::Value),
    Runs(Vec<RunSummary>),
    Run {
        summary: RunSummary,
        events: Vec<serde_json::Value>,
    },
    Approvals(Vec<ApprovalRecord>),
    Doctor(crate::dto::Report),
    /// Answer to [`Request::ReadinessRecheck`].
    Readiness(Vec<RunnerReadiness>),
    Ack,
    /// Answer to MachineRunLimitSet: applied live limit.
    MachineRunLimitResult {
        limit: u16,
        revision: u64,
    },
    /// Answer to RunQueueSnapshot.
    RunQueueSnapshot(RunQueueSnapshot),
    /// Answer to [`Request::SessionHandoff`]: the single-use code and the
    /// account it belongs to. The code is the daemon's only secret in this
    /// frame: it is useless without the app's verifier.
    SessionHandoff {
        code: String,
        user_id: Option<String>,
        email: Option<String>,
    },
    Error(RpcError),
    StatusDelta(StatusSnapshot),

    // ---- Local chat stream frames (PDASHOSS01-159, IPC v4) ----------
    //
    // Streamed one-per-line on the `ChatWarm` / `ChatSend` connection,
    // ahead of the terminal `Ack`. Each mirrors the cloud
    // `ClientMsg::Chat*` frame of the same name so the daemon handler is
    // a straight translation of the existing chat runtime's output onto
    // this local socket.
    ChatStarted {
        chat_session_id: Uuid,
        local_thread_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        local_session_id: Option<String>,
        started_at: DateTime<Utc>,
    },
    ChatMessageStarted {
        chat_session_id: Uuid,
        message_id: Uuid,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        turn_id: Option<String>,
        started_at: DateTime<Utc>,
    },
    ChatEvent {
        chat_session_id: Uuid,
        bridge_seq: u64,
        kind: String,
        payload: serde_json::Value,
    },
    ChatApprovalRequest {
        chat_session_id: Uuid,
        local_approval_id: String,
        kind: ApprovalKind,
        payload: serde_json::Value,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expires_at: Option<DateTime<Utc>>,
    },
    ChatMessageCompleted {
        chat_session_id: Uuid,
        message_id: Uuid,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        turn_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        assistant_message: Option<String>,
        status: String,
        completed_at: DateTime<Utc>,
    },
    ChatFailed {
        chat_session_id: Uuid,
        code: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
        failed_at: DateTime<Utc>,
    },
    ChatClosed {
        chat_session_id: Uuid,
        closed_at: DateTime<Utc>,
    },
}

/// Settings [`Request::RunnerReconfigure`] changes. Every field is
/// optional; `None` leaves the setting as it is.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunnerChanges {
    /// New exclusive working directory. Must be absolute; the daemon
    /// creates it when missing and refuses one that collides with, or
    /// nests inside, another runner's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub working_dir: Option<std::path::PathBuf>,
    /// New local name (the cloud's name after a rename). Must stay unique
    /// on this machine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// New agent kind, in the CLI spelling (`codex`, `claude-code`, …).
    /// The Pi Dash Agent can be neither the source nor the target.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// New default model for the runner's agent; `""` falls back to the
    /// agent's own default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// New Codex reasoning effort; `""` falls back to the model default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
}

impl RunnerChanges {
    pub fn is_empty(&self) -> bool {
        self.working_dir.is_none()
            && self.name.is_none()
            && self.agent.is_none()
            && self.model.is_none()
            && self.reasoning_effort.is_none()
    }
}

/// Answer to [`Request::Hello`] (design §4.4).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct HelloInfo {
    /// The daemon's own version (`CARGO_PKG_VERSION` of `pidash`).
    pub daemon_version: String,
    /// The daemon's [`IPC_VERSION`]. A client compares it with the
    /// minimum it needs.
    pub ipc_version: u32,
    /// Cloud the daemon is bound to (`[daemon].cloud_url`).
    pub cloud_url: String,
    /// The signed-in account; `None` when no workspace is signed in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<HelloAccount>,
    /// Whether the daemon is signed in (computed from the live tokens). The
    /// state now; `auth_event` says how it got there (design §6.1).
    /// `None` from a daemon that predates this field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_state: Option<AuthState>,
    /// The persisted record of the last sign-in event (`[auth_event]`),
    /// reported whether or not an account is live, so a signed-out daemon
    /// still says when and why it was signed out. `None` from a daemon that
    /// predates this field, or from one that never signed in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_event: Option<AuthEventInfo>,
    /// Workspaces the daemon holds a credential for, plus workspaces that
    /// have runners but whose credential is missing or revoked
    /// (`signed_in = false`). Sorted by slug.
    #[serde(default)]
    pub workspaces: Vec<HelloWorkspace>,
    /// The dev machine id (`[daemon].dev_machine_id`); `None` until the
    /// first sign-in mints it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine_id: Option<Uuid>,
    /// State of the built-in engine.
    pub engine: EngineState,
    /// Why, and until when (v6). `None` from a v5 daemon.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine_detail: Option<EngineStatusInfo>,
}

/// The daemon's sign-in state now (desktop_unified_signin §6.1).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AuthState {
    SignedIn,
    SignedOut,
}

/// One persisted sign-in event (`[auth_event]`), as `Hello` reports it
/// (desktop_unified_signin §6.1).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AuthEventInfo {
    /// A counter that only increases on this computer.
    pub seq: u64,
    pub kind: String,
    /// For `signed_out`: why this computer was signed out
    /// (`logout` / `last_workspace_logout` / `removed` / `revoked` /
    /// `expired`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Whose sign-in (or sign-out) this was, also for `signed_out`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<AuthEventAccountInfo>,
    /// Wall-clock time, for display and the newest-wins tie-break.
    pub at: DateTime<Utc>,
}

/// The account an [`AuthEventInfo`] names.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AuthEventAccountInfo {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    pub cloud_url: String,
}

/// The account `pidash auth login` signed in. Fields the login could not
/// learn are `None`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HelloAccount {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    pub cloud_url: String,
}

/// One workspace in [`HelloInfo::workspaces`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HelloWorkspace {
    pub slug: String,
    /// Whether the daemon holds a live credential for it. `false` means
    /// its runners are `workspace_signed_out`.
    pub signed_in: bool,
    /// How many runners of this workspace the daemon hosts.
    #[serde(default)]
    pub runners: usize,
}

/// The built-in engine's state as `Hello` reports it (design §4.4).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum EngineState {
    Available,
    SignedOut,
    Expiring,
    /// The daemon has no engine binary, or the instance cannot serve it
    /// (see [`EngineStatusInfo::reason_code`]).
    Unavailable,
}

/// The machine's engine sign-in state (design §4.3), kept by the server
/// per machine (`DevMachine.engine_sign_in_state`) and mirrored by the
/// daemon.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum EngineSignInState {
    /// The machine never had an engine credential.
    #[default]
    Never,
    /// A live credential.
    Active,
    /// A live credential that expires within three days.
    Expiring,
    /// The credential reached its 14 days.
    Expired,
    /// The user signed the engine out; only an explicit engine sign-in
    /// clears it (the app must not renew silently).
    SignedOut,
    /// An admin or "Remove this computer" revoked it.
    Revoked,
}

impl EngineSignInState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Never => "never",
            Self::Active => "active",
            Self::Expiring => "expiring",
            Self::Expired => "expired",
            Self::SignedOut => "signed_out",
            Self::Revoked => "revoked",
        }
    }

    /// States in which the app may renew the credential silently.
    pub fn allows_silent_renewal(self) -> bool {
        matches!(self, Self::Expiring | Self::Expired)
    }
}

/// Machine-level engine state with its reason (design §4.3, §8):
/// `Hello.engine_detail`, `EngineStatus`, `pidash status`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EngineStatusInfo {
    pub state: EngineState,
    /// Why the engine is not available: one of the server's reason codes
    /// (`engine_sign_in_required`, `gateway_session_revoked`,
    /// `wallet_empty`, `profile_unavailable`, `engine_disabled`) or a
    /// local one (`engine_not_installed`, `profile_pending`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason_code: Option<String>,
    pub sign_in_state: EngineSignInState,
    /// Expiry of the engine credential, when one is held.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_expires_at: Option<DateTime<Utc>>,
    /// Model the profile names, when it was fetched and is available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Engine executable the daemon resolved at start.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binary: Option<String>,
    /// When the profile was last fetched.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_fetched_at: Option<DateTime<Utc>>,
    /// Whether the owner paused the built-in engine on this machine
    /// (`DevMachine.engine_paused_by_owner`, design §8). `None` until the
    /// daemon has read the machine's pause state from the server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paused_by_owner: Option<bool>,
    /// The server's automatic pause reason
    /// (`DevMachine.engine_auto_pause_reason`: `engine_sign_in_required`,
    /// `gateway_session_revoked`, `wallet_empty`, `profile_unavailable`,
    /// `engine_disabled`). `None` when not paused automatically, or not
    /// known yet (see `pause_checked_at`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_pause_reason: Option<String>,
    /// When the daemon last read the pause state from the server; `None`
    /// means `paused_by_owner` and `auto_pause_reason` are unknown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pause_checked_at: Option<DateTime<Utc>>,
}

impl EngineStatusInfo {
    /// Whether the engine is paused, by the owner or automatically. `None`
    /// while the pause state is unknown.
    pub fn paused(&self) -> Option<bool> {
        self.pause_checked_at?;
        Some(self.paused_by_owner == Some(true) || self.auto_pause_reason.is_some())
    }
}

/// Answer to [`Request::EngineRunnerAdd`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EngineRunnerInfo {
    pub runner: String,
    pub runner_id: Uuid,
    pub workspace: String,
    pub project: String,
    pub working_dir: std::path::PathBuf,
}

/// The daemon's engine settings.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EngineSettings {
    /// Root new engine runners' folders are allocated under.
    pub task_root: std::path::PathBuf,
    /// Whether `task_root` is the default (`[engine] task_root` unset).
    pub task_root_is_default: bool,
    /// Warnings from the last validation (a network or removable drive).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

/// Snapshot of the durable FIFO queue (NEWPIDASH-241 T7).
/// Carried in DaemonInfo.run_queue and RunQueueSnapshot response.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct RunQueueSnapshot {
    pub mode: String, // "enabled" or "unsupported"
    pub limit: u16,
    pub active: usize,
    pub waiting: usize,
    pub held: usize,
    pub revision: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked_reason: Option<String>,
}

/// Connection-level state shared across every runner the daemon hosts.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DaemonInfo {
    pub cloud_url: String,
    pub connected: bool,
    pub uptime_secs: u64,
    /// Update advisory. Populated once a runner's welcome frame carries
    /// a `latest_runner_version` and/or `min_runner_version` from the
    /// cloud. `None` means either the daemon hasn't completed its first
    /// session bootstrap, or the cloud isn't announcing any advisory.
    /// `#[serde(default)]` keeps old `pidash status` clients parsing a
    /// newer daemon's Status without serde failures during dev.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update: Option<UpdateAdvisory>,
    /// Durable FIFO queue snapshot (NEWPIDASH-241). None from old daemons.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_queue: Option<RunQueueSnapshot>,
}

/// Version advisory surfaced via `pidash status` and the TUI. Pure data
/// — the daemon's update orchestration (auto-swap on disk, restart-to-
/// apply hints) consumes the same fields but is implemented separately.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateAdvisory {
    /// Version this daemon process is running (compile-time
    /// `CARGO_PKG_VERSION`). After an auto-swap the on-disk binary may
    /// be ahead — that's what `on_disk_version` is for.
    pub running_version: String,
    /// Version of `~/.local/bin/pidash` on disk. `None` until the
    /// daemon has reason to believe it differs from `running_version`
    /// (e.g. a successful auto-swap completed). Equal to
    /// `running_version` for fresh processes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_disk_version: Option<String>,
    /// Latest version the cloud has announced in the welcome frame.
    /// `None` if the cloud isn't announcing one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_announced: Option<String>,
    /// Minimum acceptable version the cloud is advertising. Advisory
    /// only today — the daemon does not refuse work below this floor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_required: Option<String>,
    /// Whether the user has the auto-update toggle enabled. Surfaced
    /// here so the TUI's banner can phrase itself appropriately
    /// ("restart to apply" vs. "update available — run pidash update --restart").
    /// `#[serde(default)]` defaults to `false` for older daemons that
    /// didn't populate it.
    #[serde(default)]
    pub auto_update_enabled: bool,
}

/// Per-runner snapshot. The daemon emits one of these per configured
/// `[[runner]]` block.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunnerStatusSnapshot {
    pub runner_id: Uuid,
    pub name: String,
    /// Project identifier this runner serves. `Option` purely for
    /// back-compat with configs written before the project refactor;
    /// new registrations always populate it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_slug: Option<String>,
    /// Pod the cloud assigned at registration. Informational; useful
    /// in `pidash status` to show the routing target.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pod_id: Option<Uuid>,
    pub status: RunnerStatus,
    /// Whether this runner currently holds a live cloud session (welcome
    /// received). A runner can have `status: Idle` while `connected: false`
    /// — it's configured and the daemon is up, but its own session-open is
    /// failing. That combination is exactly the silent-outage case this
    /// field exists to make visible. `#[serde(default)]` → `false` when an
    /// older daemon that predates this field is queried.
    #[serde(default)]
    pub connected: bool,
    pub current_run: Option<CurrentRunSummary>,
    pub approvals_pending: usize,
    pub last_heartbeat: Option<DateTime<Utc>>,
    /// When this runner last opened a cloud session. `None` means it has
    /// never connected since the daemon started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_session_open: Option<DateTime<Utc>>,
    /// Consecutive session-open failures since the last success. Non-zero
    /// means the runner is actively failing to reach the cloud right now.
    #[serde(default)]
    pub consecutive_bootstrap_failures: u32,
    /// While disconnected: when the daemon will next try to open a session.
    /// `None` while connected, or from a daemon that predates the field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_retry_at: Option<DateTime<Utc>>,
    /// While disconnected: short reason the last session-open failed
    /// (e.g. "server unreachable").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disconnect_reason: Option<String>,
    /// Consecutive `runner_gone` answers counted toward removing this
    /// runner locally (it was deleted in the cloud). 0 when not confirming.
    #[serde(default)]
    pub cloud_deleted_confirmations: u32,
    /// The daemon holds no live credential for this runner's workspace
    /// (never signed in, signed out, or its token was revoked), so the
    /// runner cannot reach the cloud until `pidash auth login --workspace
    /// <slug>`. Other workspaces' runners are unaffected. `false` from an
    /// older daemon.
    #[serde(default)]
    pub workspace_signed_out: bool,
    /// Whether this runner can take work, as the service itself last
    /// checked it. `None` from an older daemon.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub readiness: Option<ReadinessReport>,
    /// Per-active-run telemetry. `None` when the daemon isn't running
    /// with `agent_observability_v1` enabled, or when the runner has
    /// never seen a run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observability: Option<ObservabilitySnapshot>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StatusSnapshot {
    pub daemon: DaemonInfo,
    pub runners: Vec<RunnerStatusSnapshot>,
}

impl StatusSnapshot {
    /// Compact human-readable summary used by `pidash status`.
    pub fn print_compact(&self) {
        println!(
            "daemon — {} {}",
            if self.daemon.connected {
                "connected"
            } else {
                "disconnected"
            },
            self.daemon.cloud_url
        );
        if let Some(advisory) = &self.daemon.update {
            advisory.print_compact();
        }
        if self.runners.is_empty() {
            println!("  no runners configured");
            return;
        }
        for r in &self.runners {
            r.print_compact();
        }
    }

    /// Locate a runner snapshot by name. Returns `None` if no runner
    /// with that name is configured.
    pub fn runner_by_name(&self, name: &str) -> Option<&RunnerStatusSnapshot> {
        self.runners.iter().find(|r| r.name == name)
    }
}

impl UpdateAdvisory {
    /// One-line print used by `pidash status`. Mirrors the four-state
    /// matrix the TUI's Connection card renders (see `runner/README.md`
    /// → Auto-update). Stays a single line per state so callers like
    /// `pidash status` keep their compact two-line summary.
    pub fn print_compact(&self) {
        let running = self.running_version.as_str();
        if let Some(min) = self.min_required.as_deref()
            && version_lt(running, min)
        {
            let on_disk = self.on_disk_version.as_deref().unwrap_or(running);
            if !version_lt(on_disk, min) {
                println!("  update: REQUIRED — cloud floor v{min}; restart to apply");
            } else if self.auto_update_enabled {
                println!("  update: REQUIRED — cloud floor v{min}; swap pending");
            } else {
                println!("  update: REQUIRED — cloud floor v{min}; run `pidash update --restart`");
            }
            return;
        }
        if let Some(latest) = self.latest_announced.as_deref()
            && version_lt(running, latest)
        {
            let on_disk = self.on_disk_version.as_deref().unwrap_or(running);
            if on_disk == latest {
                println!("  update: restart to apply v{latest} (running v{running})");
            } else if self.auto_update_enabled {
                println!("  update: v{latest} pending swap (running v{running})");
            } else {
                println!("  update: v{latest} available — run `pidash update --restart`");
            }
        }
    }
}

/// Numeric-triple semver compare with one bit of prerelease handling:
/// when the `(major, minor, patch)` triples are equal, a version with
/// a prerelease suffix ranks *below* one without (SemVer §11.4.1). So
/// `0.1.2-rc.1 < 0.1.2` is `true`, matching the SemVer spec.
///
/// We deliberately do *not* compare two prerelease identifiers against
/// each other (`rc.1` vs `beta.2`) — both render as "less than the GA"
/// for the same triple, which is enough to surface "you should upgrade
/// to the GA" but not enough to differentiate prerelease channels. If
/// the cloud announces a prerelease as `LATEST_RUNNER_VERSION`, stable
/// users will still see it as newer (numeric triple `0.1.3 > 0.1.2`);
/// guard that policy on the Django side rather than here.
///
/// Any non-numeric segment or parse error returns `false` so the caller
/// doesn't surface an unhelpful "update required" banner from a version
/// string we don't understand. Pub because the daemon's auto-swap gate
/// uses the same compare to decide whether to swap.
pub fn version_lt(a: &str, b: &str) -> bool {
    fn parts(v: &str) -> Option<((u32, u32, u32), bool)> {
        let (core, has_pre) = match v.split_once('-') {
            Some((c, _)) => (c, true),
            None => (v, false),
        };
        let mut it = core.split('.');
        let major = it.next()?.parse().ok()?;
        let minor = it.next()?.parse().ok()?;
        let patch = it.next()?.parse().ok()?;
        Some(((major, minor, patch), has_pre))
    }
    match (parts(a), parts(b)) {
        (Some((ta, pa)), Some((tb, pb))) => {
            if ta != tb {
                return ta < tb;
            }
            // Equal triple: prerelease is "less than" no-prerelease.
            matches!((pa, pb), (true, false))
        }
        _ => false,
    }
}

impl RunnerStatusSnapshot {
    pub fn print_compact(&self) {
        println!("{}", self.compact_line(Utc::now()));
        if let Some(run) = &self.current_run {
            println!(
                "    current run: {} ({}); events={}",
                run.run_id, run.status, run.events
            );
        } else if self.connected {
            println!("    idle");
        }
        if self.approvals_pending > 0 {
            println!("    approvals pending: {}", self.approvals_pending);
        }
        if let Some(readiness) = &self.readiness {
            println!("    readiness: {}", readiness.summary());
            for p in &readiness.problems {
                println!("      ✗ {}: {}", p.name, p.detail);
            }
        }
    }

    /// The runner's headline line in `pidash status`.
    pub fn compact_line(&self, now: DateTime<Utc>) -> String {
        let project = self.project_slug.as_deref().unwrap_or("(no project)");
        if self.connected {
            return format!("  {} — {:?} project={}", self.name, self.status, project);
        }
        if self.workspace_signed_out {
            return format!(
                "  {} — workspace_signed_out project={} (sign the workspace in with `pidash auth login --workspace <slug>`)",
                self.name, project
            );
        }
        if self.cloud_deleted_confirmations > 0 {
            // The cloud keeps answering `runner_gone`; the daemon removes
            // the runner locally once enough answers confirm it.
            return format!(
                "  {} — DELETED in cloud (removing: {}/{})",
                self.name, self.cloud_deleted_confirmations, CLOUD_DELETED_CONFIRMATIONS
            );
        }
        // A configured runner with no live session is the silent-outage
        // case: the daemon is up and the runner reads `Idle` internally,
        // but it can't reach the cloud. Print DISCONNECTED loudly with why,
        // when the next retry is due, the failure count and last-connected
        // time so operators see it.
        let mut parts = Vec::new();
        if let Some(reason) = &self.disconnect_reason {
            parts.push(reason.clone());
        }
        if let Some(at) = self.next_retry_at {
            parts.push(format!("next retry in {}", humanize_until(at, now)));
        }
        parts.push(match self.last_session_open {
            Some(ts) => format!("last connected {}", humanize_ago(ts)),
            None => "never connected".to_string(),
        });
        if self.consecutive_bootstrap_failures > 0 {
            parts.push(format!(
                "{} failed attempts",
                self.consecutive_bootstrap_failures
            ));
        }
        format!(
            "  {} — DISCONNECTED project={} ({})",
            self.name,
            project,
            parts.join("; ")
        )
    }
}

/// Confirmations the daemon needs before removing a cloud-deleted runner
/// locally. Mirrors `runner::cloud::reconnect::GONE_CONFIRMATIONS`.
pub const CLOUD_DELETED_CONFIRMATIONS: u32 = 10;

/// "1h 52m" / "4m 10s" / "now" until `at`. Display-only.
fn humanize_until(at: DateTime<Utc>, now: DateTime<Utc>) -> String {
    let secs = (at - now).num_seconds();
    if secs <= 0 {
        "now".to_string()
    } else if secs < 60 {
        format!("{secs}s")
    } else if secs < 3600 {
        format!("{}m {}s", secs / 60, secs % 60)
    } else {
        format!("{}h {}m", secs / 3600, (secs % 3600) / 60)
    }
}

/// Best-effort "2m ago" / "3h ago" formatting for status output. Display-only;
/// not used in any comparison or serialized form.
fn humanize_ago(ts: DateTime<Utc>) -> String {
    let secs = (Utc::now() - ts).num_seconds();
    if secs < 0 {
        "just now".to_string()
    } else if secs < 60 {
        format!("{secs}s ago")
    } else if secs < 3600 {
        format!("{}m ago", secs / 60)
    } else if secs < 86_400 {
        format!("{}h ago", secs / 3600)
    } else {
        format!("{}d ago", secs / 86_400)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CurrentRunSummary {
    pub run_id: Uuid,
    pub thread_id: Option<String>,
    pub status: String,
    pub started_at: DateTime<Utc>,
    pub events: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RpcError {
    pub code: i64,
    pub message: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_lt_handles_numeric_triples() {
        assert!(version_lt("0.1.2", "0.1.3"));
        assert!(version_lt("0.1.2", "0.2.0"));
        assert!(version_lt("0.1.2", "1.0.0"));
        assert!(!version_lt("0.1.2", "0.1.2"));
        assert!(!version_lt("0.1.3", "0.1.2"));
    }

    #[test]
    fn version_lt_prerelease_ranks_below_ga_at_same_triple() {
        // SemVer §11.4.1: a version with a prerelease suffix ranks
        // below the same triple without one.
        assert!(version_lt("0.1.2-rc.1", "0.1.2"));
        assert!(!version_lt("0.1.2", "0.1.2-rc.1"));
        // Two prereleases on the same triple compare equal in our
        // crude model — neither is "less than" the other. Good enough
        // until we wire in the `semver` crate.
        assert!(!version_lt("0.1.2-rc.1", "0.1.2-rc.2"));
        // Cross-triple comparison still uses the numeric ordering,
        // so a stable user sees a newer-triple prerelease as newer.
        // This is policy: the Django side controls what gets
        // announced as `LATEST_RUNNER_VERSION`.
        assert!(version_lt("0.1.2", "0.1.3-rc.1"));
    }

    #[test]
    fn version_lt_returns_false_on_unparseable_input() {
        assert!(!version_lt("nope", "0.1.2"));
        assert!(!version_lt("0.1.2", "nope"));
        assert!(!version_lt("0.1", "0.1.2"));
    }

    #[test]
    fn status_snapshot_roundtrips() {
        let snap = StatusSnapshot {
            daemon: DaemonInfo {
                cloud_url: "https://x".into(),
                connected: true,
                uptime_secs: 42,
                update: None,
                run_queue: None,
            },
            runners: vec![RunnerStatusSnapshot {
                runner_id: Uuid::new_v4(),
                name: "laptop-main".into(),
                project_slug: Some("WEB".into()),
                pod_id: Some(Uuid::new_v4()),
                status: RunnerStatus::Idle,
                connected: true,
                current_run: None,
                approvals_pending: 0,
                last_heartbeat: Some(Utc::now()),
                last_session_open: Some(Utc::now()),
                consecutive_bootstrap_failures: 0,
                next_retry_at: None,
                disconnect_reason: None,
                cloud_deleted_confirmations: 0,
                workspace_signed_out: false,
                readiness: None,
                observability: None,
            }],
        };
        let s = serde_json::to_string(&snap).unwrap();
        let back: StatusSnapshot = serde_json::from_str(&s).unwrap();
        assert_eq!(back.runners.len(), 1);
        assert_eq!(back.runners[0].name, "laptop-main");
        assert_eq!(back.runners[0].project_slug.as_deref(), Some("WEB"));
        assert!(back.daemon.connected);
        // Connection-health fields survive the round trip.
        assert!(back.runners[0].connected);
        assert!(back.runners[0].last_session_open.is_some());
        assert_eq!(back.runners[0].consecutive_bootstrap_failures, 0);
    }

    /// A snapshot emitted by an older daemon (before the connection-health
    /// fields existed) must still decode — the new fields default rather than
    /// failing the whole `pidash status` call.
    #[test]
    fn runner_snapshot_decodes_without_connection_fields() {
        let raw = serde_json::json!({
            "runner_id": Uuid::new_v4(),
            "name": "legacy",
            "status": "idle",
            "current_run": null,
            "approvals_pending": 0,
            "last_heartbeat": null,
        });
        let snap: RunnerStatusSnapshot =
            serde_json::from_value(raw).expect("legacy snapshot should decode");
        assert!(!snap.connected, "missing field defaults to disconnected");
        assert!(snap.last_session_open.is_none());
        assert_eq!(snap.consecutive_bootstrap_failures, 0);
    }

    fn disconnected(name: &str) -> RunnerStatusSnapshot {
        RunnerStatusSnapshot {
            runner_id: Uuid::new_v4(),
            name: name.into(),
            project_slug: Some("WEB".into()),
            pod_id: None,
            status: RunnerStatus::Idle,
            connected: false,
            current_run: None,
            approvals_pending: 0,
            last_heartbeat: None,
            last_session_open: None,
            consecutive_bootstrap_failures: 0,
            next_retry_at: None,
            disconnect_reason: None,
            cloud_deleted_confirmations: 0,
            workspace_signed_out: false,
            readiness: None,
            observability: None,
        }
    }

    #[test]
    fn status_line_shows_reason_and_next_retry_for_disconnected_runner() {
        let now = Utc::now();
        let mut snap = disconnected("laptop");
        snap.disconnect_reason = Some("server unreachable".into());
        snap.next_retry_at = Some(now + chrono::Duration::seconds(6720 + 5));
        snap.consecutive_bootstrap_failures = 9;
        assert_eq!(
            snap.compact_line(now),
            "  laptop — DISCONNECTED project=WEB (server unreachable; next retry in 1h 52m; \
             never connected; 9 failed attempts)"
        );
    }

    #[test]
    fn status_line_shows_deleted_in_cloud_while_confirming() {
        let mut snap = disconnected("gone");
        snap.cloud_deleted_confirmations = 3;
        snap.disconnect_reason = Some("deleted in cloud; confirming 3/10".into());
        assert_eq!(
            snap.compact_line(Utc::now()),
            "  gone — DELETED in cloud (removing: 3/10)"
        );
    }

    #[test]
    fn status_line_for_legacy_snapshot_is_unchanged() {
        let snap = disconnected("legacy");
        assert_eq!(
            snap.compact_line(Utc::now()),
            "  legacy — DISCONNECTED project=WEB (never connected)"
        );
    }

    #[test]
    fn humanize_until_formats() {
        let now = Utc::now();
        let at = |s: i64| now + chrono::Duration::seconds(s);
        assert_eq!(humanize_until(at(-5), now), "now");
        assert_eq!(humanize_until(at(42), now), "42s");
        assert_eq!(humanize_until(at(250), now), "4m 10s");
        assert_eq!(humanize_until(at(21_600), now), "6h 0m");
    }

    #[test]
    fn reconnect_request_wire_shape() {
        let all = serde_json::to_value(Request::Reconnect { runner: None }).unwrap();
        assert_eq!(
            all,
            serde_json::json!({"method": "reconnect", "params": {}})
        );
        let one = serde_json::to_value(Request::Reconnect {
            runner: Some("r1".into()),
        })
        .unwrap();
        assert_eq!(
            one,
            serde_json::json!({"method": "reconnect", "params": {"runner": "r1"}})
        );
        let back: Request = serde_json::from_value(one).unwrap();
        assert!(matches!(back, Request::Reconnect { runner: Some(r) } if r == "r1"));
    }

    #[test]
    fn observability_field_roundtrips() {
        use crate::dto::{ObservabilitySnapshot, TokenUsage};
        let snap = StatusSnapshot {
            daemon: DaemonInfo {
                cloud_url: "https://x".into(),
                connected: true,
                uptime_secs: 1,
                update: None,
                run_queue: None,
            },
            runners: vec![RunnerStatusSnapshot {
                runner_id: Uuid::new_v4(),
                name: "obs".into(),
                project_slug: None,
                pod_id: None,
                status: RunnerStatus::Busy,
                connected: true,
                current_run: None,
                approvals_pending: 0,
                last_heartbeat: None,
                last_session_open: Some(Utc::now()),
                consecutive_bootstrap_failures: 0,
                next_retry_at: None,
                disconnect_reason: None,
                cloud_deleted_confirmations: 0,
                workspace_signed_out: false,
                readiness: None,
                observability: Some(ObservabilitySnapshot {
                    last_event_at: Some(Utc::now()),
                    last_event_kind: Some("raw".into()),
                    last_event_summary: Some("turn started".into()),
                    agent_pid: Some(12345),
                    agent_subprocess_alive: Some(true),
                    tokens: Some(TokenUsage {
                        input: 10,
                        output: 20,
                        total: 30,
                        cache_read: Some(4),
                        ..Default::default()
                    }),
                    model: Some("gpt-5.1-codex".into()),
                    turn_count: Some(2),
                    last_exec_command: None,
                }),
            }],
        };
        let s = serde_json::to_string(&snap).unwrap();
        let back: StatusSnapshot = serde_json::from_str(&s).unwrap();
        let obs = back.runners[0]
            .observability
            .as_ref()
            .expect("observability field lost on roundtrip");
        assert_eq!(obs.turn_count, Some(2));
        assert_eq!(obs.agent_pid, Some(12345));
        assert_eq!(obs.tokens.as_ref().map(|t| t.total), Some(30));
        assert_eq!(obs.tokens.as_ref().and_then(|t| t.cache_read), Some(4));
    }

    #[test]
    fn runs_list_request_with_runner_selector_roundtrips() {
        let req = Request::RunsList {
            limit: Some(50),
            runner: Some("laptop-side".into()),
        };
        let s = serde_json::to_string(&req).unwrap();
        let back: Request = serde_json::from_str(&s).unwrap();
        match back {
            Request::RunsList { limit, runner } => {
                assert_eq!(limit, Some(50));
                assert_eq!(runner.as_deref(), Some("laptop-side"));
            }
            other => panic!("expected RunsList, got {other:?}"),
        }
    }

    #[test]
    fn runs_list_request_without_runner_serializes_without_field() {
        let req = Request::RunsList {
            limit: None,
            runner: None,
        };
        let s = serde_json::to_string(&req).unwrap();
        // Field is `skip_serializing_if = Option::is_none`, so absent
        // selectors don't bloat the wire (also forward-compatible with
        // older daemons that didn't know about it).
        assert!(!s.contains("\"runner\""), "unexpected runner field: {s}");
    }

    #[test]
    fn runner_by_name_finds_match() {
        let snap = StatusSnapshot {
            daemon: DaemonInfo {
                cloud_url: "https://x".into(),
                connected: false,
                uptime_secs: 0,
                update: None,
                run_queue: None,
            },
            runners: vec![
                RunnerStatusSnapshot {
                    runner_id: Uuid::new_v4(),
                    name: "a".into(),
                    project_slug: None,
                    pod_id: None,
                    status: RunnerStatus::Idle,
                    connected: true,
                    current_run: None,
                    approvals_pending: 0,
                    last_heartbeat: None,
                    last_session_open: None,
                    consecutive_bootstrap_failures: 0,
                    next_retry_at: None,
                    disconnect_reason: None,
                    cloud_deleted_confirmations: 0,
                    workspace_signed_out: false,
                    readiness: None,
                    observability: None,
                },
                RunnerStatusSnapshot {
                    runner_id: Uuid::new_v4(),
                    name: "b".into(),
                    project_slug: None,
                    pod_id: None,
                    status: RunnerStatus::Idle,
                    connected: true,
                    current_run: None,
                    approvals_pending: 0,
                    last_heartbeat: None,
                    last_session_open: None,
                    consecutive_bootstrap_failures: 0,
                    next_retry_at: None,
                    disconnect_reason: None,
                    cloud_deleted_confirmations: 0,
                    workspace_signed_out: false,
                    readiness: None,
                    observability: None,
                },
            ],
        };
        assert!(snap.runner_by_name("a").is_some());
        assert!(snap.runner_by_name("b").is_some());
        assert!(snap.runner_by_name("c").is_none());
    }

    // ---- Local chat (IPC v4, PDASHOSS01-159) ------------------------

    #[test]
    fn ipc_version_covers_local_chat() {
        // The local-chat message types are the first real wire change
        // since the shared-crate extraction (v4). Guard the bump so a stray
        // edit that reverts it is caught here; v5 (Hello) builds on it.
        const { assert!(IPC_VERSION >= 4) };
    }

    #[test]
    fn chat_send_request_roundtrips_with_all_fields() {
        let session = Uuid::new_v4();
        let msg = Uuid::new_v4();
        let req = Request::ChatSend {
            chat_session_id: session,
            message_id: msg,
            content: "hello engine".into(),
            runner: Some("laptop-main".into()),
            cwd: Some("/work/repo".into()),
            model: Some("gpt-5.1-codex".into()),
            mode: Some(ApprovalMode::Ask),
            local_thread_id: Some("thread-abc".into()),
            local_session_id: Some("session-xyz".into()),
        };
        let s = serde_json::to_string(&req).unwrap();
        let back: Request = serde_json::from_str(&s).unwrap();
        match back {
            Request::ChatSend {
                chat_session_id,
                message_id,
                content,
                runner,
                cwd,
                model,
                mode,
                local_thread_id,
                local_session_id,
            } => {
                assert_eq!(chat_session_id, session);
                assert_eq!(message_id, msg);
                assert_eq!(content, "hello engine");
                assert_eq!(runner.as_deref(), Some("laptop-main"));
                assert_eq!(cwd.as_deref(), Some("/work/repo"));
                assert_eq!(model.as_deref(), Some("gpt-5.1-codex"));
                assert_eq!(mode, Some(ApprovalMode::Ask));
                assert_eq!(local_thread_id.as_deref(), Some("thread-abc"));
                assert_eq!(local_session_id.as_deref(), Some("session-xyz"));
            }
            other => panic!("expected ChatSend, got {other:?}"),
        }
    }

    #[test]
    fn chat_send_request_omits_absent_optionals_on_the_wire() {
        let req = Request::ChatSend {
            chat_session_id: Uuid::new_v4(),
            message_id: Uuid::new_v4(),
            content: "hi".into(),
            runner: None,
            cwd: None,
            model: None,
            mode: None,
            local_thread_id: None,
            local_session_id: None,
        };
        let s = serde_json::to_string(&req).unwrap();
        // `skip_serializing_if = Option::is_none` keeps absent selectors
        // off the wire (and keeps older daemons from tripping on them).
        for field in [
            "runner",
            "cwd",
            "model",
            "mode",
            "local_thread_id",
            "local_session_id",
        ] {
            assert!(!s.contains(field), "unexpected {field} in {s}");
        }
        // Required fields are still present.
        assert!(s.contains("chat_session_id"));
        assert!(s.contains("\"content\":\"hi\""));
    }

    #[test]
    fn chat_decide_request_roundtrips() {
        let req = Request::ChatDecide {
            chat_session_id: Uuid::new_v4(),
            local_approval_id: "appr-1".into(),
            decision: ApprovalDecision::AcceptForSession,
            runner: None,
        };
        let s = serde_json::to_string(&req).unwrap();
        let back: Request = serde_json::from_str(&s).unwrap();
        match back {
            Request::ChatDecide {
                local_approval_id,
                decision,
                runner,
                ..
            } => {
                assert_eq!(local_approval_id, "appr-1");
                assert_eq!(decision, ApprovalDecision::AcceptForSession);
                assert!(runner.is_none());
            }
            other => panic!("expected ChatDecide, got {other:?}"),
        }
    }

    #[test]
    fn chat_stream_responses_roundtrip() {
        let session = Uuid::new_v4();
        let frames = vec![
            Response::ChatStarted {
                chat_session_id: session,
                local_thread_id: "thread-1".into(),
                local_session_id: Some("sess-1".into()),
                started_at: Utc::now(),
            },
            Response::ChatMessageStarted {
                chat_session_id: session,
                message_id: Uuid::new_v4(),
                turn_id: Some("turn-1".into()),
                started_at: Utc::now(),
            },
            Response::ChatEvent {
                chat_session_id: session,
                bridge_seq: 7,
                kind: "assistant_delta".into(),
                payload: serde_json::json!({ "text": "partial" }),
            },
            Response::ChatApprovalRequest {
                chat_session_id: session,
                local_approval_id: "appr-2".into(),
                kind: ApprovalKind::CommandExecution,
                payload: serde_json::json!({ "command": "rm -rf build" }),
                reason: Some("destructive".into()),
                expires_at: Some(Utc::now()),
            },
            Response::ChatMessageCompleted {
                chat_session_id: session,
                message_id: Uuid::new_v4(),
                turn_id: Some("turn-1".into()),
                assistant_message: Some("done".into()),
                status: "completed".into(),
                completed_at: Utc::now(),
            },
            Response::ChatFailed {
                chat_session_id: session,
                code: "engine_crash".into(),
                detail: Some("exited 1".into()),
                failed_at: Utc::now(),
            },
            Response::ChatClosed {
                chat_session_id: session,
                closed_at: Utc::now(),
            },
        ];
        // Every frame survives a newline-delimited JSON round trip, and
        // its discriminant is preserved (the `result` tag matches).
        for frame in frames {
            let s = serde_json::to_string(&frame).unwrap();
            let back: Response = serde_json::from_str(&s).unwrap();
            assert_eq!(
                std::mem::discriminant(&frame),
                std::mem::discriminant(&back),
                "frame changed variant on round trip: {s}"
            );
        }
    }

    #[test]
    fn chat_event_frame_carries_kind_and_payload() {
        let frame = Response::ChatEvent {
            chat_session_id: Uuid::new_v4(),
            bridge_seq: 3,
            kind: "raw".into(),
            payload: serde_json::json!({ "method": "item/started" }),
        };
        let s = serde_json::to_string(&frame).unwrap();
        let back: Response = serde_json::from_str(&s).unwrap();
        match back {
            Response::ChatEvent {
                bridge_seq,
                kind,
                payload,
                ..
            } => {
                assert_eq!(bridge_seq, 3);
                assert_eq!(kind, "raw");
                assert_eq!(payload["method"], "item/started");
            }
            other => panic!("expected ChatEvent, got {other:?}"),
        }
    }

    // ---- v5: Hello, RunnerReconfigure, CredentialsReload ---------------

    #[test]
    fn v5_requests_have_the_documented_wire_shape() {
        assert_eq!(
            serde_json::to_value(Request::Hello).unwrap(),
            serde_json::json!({"method": "hello"})
        );
        assert_eq!(
            serde_json::to_value(Request::CredentialsReload).unwrap(),
            serde_json::json!({"method": "credentials_reload"})
        );
        let reconfigure = Request::RunnerReconfigure {
            runner: "main".into(),
            changes: RunnerChanges {
                working_dir: Some("/work/main".into()),
                ..Default::default()
            },
        };
        assert_eq!(
            serde_json::to_value(&reconfigure).unwrap(),
            serde_json::json!({
                "method": "runner_reconfigure",
                "params": {"runner": "main", "changes": {"working_dir": "/work/main"}}
            })
        );
        let back: Request = serde_json::from_value(serde_json::json!({
            "method": "runner_reconfigure",
            "params": {"runner": "main", "changes": {}}
        }))
        .unwrap();
        assert!(matches!(
            back,
            Request::RunnerReconfigure { changes, .. } if changes.is_empty()
        ));
    }

    #[test]
    fn hello_response_shape_round_trips() {
        let hello = HelloInfo {
            daemon_version: "0.1.29".into(),
            ipc_version: IPC_VERSION,
            cloud_url: "https://cloud.example".into(),
            account: Some(HelloAccount {
                user_id: None,
                email: Some("dev@example.com".into()),
                cloud_url: "https://cloud.example".into(),
            }),
            auth_state: Some(AuthState::SignedIn),
            auth_event: Some(AuthEventInfo {
                seq: 3,
                kind: "signed_in".into(),
                reason: None,
                account: Some(AuthEventAccountInfo {
                    user_id: Some("u-1".into()),
                    email: Some("dev@example.com".into()),
                    cloud_url: "https://cloud.example".into(),
                }),
                at: Utc::now(),
            }),
            workspaces: vec![HelloWorkspace {
                slug: "acme".into(),
                signed_in: true,
                runners: 2,
            }],
            machine_id: Some(Uuid::nil()),
            engine: EngineState::Unavailable,
            engine_detail: None,
        };
        let wire = serde_json::to_value(Response::Hello(hello.clone())).unwrap();
        let at = wire["data"]["auth_event"]["at"]
            .as_str()
            .unwrap()
            .to_string();
        assert_eq!(
            wire,
            serde_json::json!({
                "result": "hello",
                "data": {
                    "daemon_version": "0.1.29",
                    "ipc_version": IPC_VERSION,
                    "cloud_url": "https://cloud.example",
                    "account": {"email": "dev@example.com", "cloud_url": "https://cloud.example"},
                    "auth_state": "signed_in",
                    "auth_event": {
                        "seq": 3,
                        "kind": "signed_in",
                        "account": {"user_id": "u-1", "email": "dev@example.com", "cloud_url": "https://cloud.example"},
                        "at": at,
                    },
                    "workspaces": [{"slug": "acme", "signed_in": true, "runners": 2}],
                    "machine_id": "00000000-0000-0000-0000-000000000000",
                    "engine": "unavailable",
                }
            })
        );
        let Response::Hello(back) = serde_json::from_value(wire).unwrap() else {
            panic!("hello expected")
        };
        assert_eq!(back, hello);
        const { assert!(IPC_VERSION >= 5) };
    }

    #[test]
    fn workspace_signed_out_defaults_off_and_shows_in_status() {
        let mut snap: RunnerStatusSnapshot = serde_json::from_value(serde_json::json!({
            "runner_id": Uuid::nil(), "name": "main", "status": "idle",
            "current_run": null, "approvals_pending": 0, "last_heartbeat": null,
        }))
        .unwrap();
        assert!(!snap.workspace_signed_out, "older daemons omit the field");
        snap.workspace_signed_out = true;
        assert!(
            snap.compact_line(Utc::now())
                .contains("workspace_signed_out")
        );
    }

    // ---- v6: the built-in engine -----------------------------------

    #[test]
    fn v6_engine_requests_have_the_documented_wire_shape() {
        assert_eq!(IPC_VERSION, 7);
        assert_eq!(
            serde_json::to_value(Request::EngineModelToken).unwrap(),
            serde_json::json!({"method": "engine_model_token"})
        );
        assert_eq!(
            serde_json::to_value(Request::EngineRunnerAdd {
                workspace: "acme".into(),
                project: "WEB".into(),
                working_dir: None,
            })
            .unwrap(),
            serde_json::json!({
                "method": "engine_runner_add",
                "params": {"workspace": "acme", "project": "WEB"}
            })
        );
        assert_eq!(
            serde_json::to_value(Request::EngineRunnerRemove { runner: "r".into() }).unwrap(),
            serde_json::json!({"method": "engine_runner_remove", "params": {"runner": "r"}})
        );
        assert_eq!(
            serde_json::to_value(Request::EngineSettingsSet { task_root: None }).unwrap(),
            serde_json::json!({"method": "engine_settings_set", "params": {}})
        );
        let token = Response::EngineModelToken {
            token: "gw".into(),
            expires_at: DateTime::parse_from_rfc3339("2026-11-04T10:00:00Z")
                .unwrap()
                .with_timezone(&Utc),
        };
        assert_eq!(
            serde_json::to_value(&token).unwrap(),
            serde_json::json!({
                "result": "engine_model_token",
                "data": {"token": "gw", "expires_at": "2026-11-04T10:00:00Z"}
            })
        );
    }

    #[test]
    fn hello_from_a_v5_daemon_has_no_engine_detail() {
        let back: HelloInfo = serde_json::from_value(serde_json::json!({
            "daemon_version": "0.1.29", "ipc_version": 5, "cloud_url": "https://c",
            "workspaces": [], "engine": "unavailable"
        }))
        .unwrap();
        assert!(back.engine_detail.is_none());
        assert!(
            back.auth_state.is_none() && back.auth_event.is_none(),
            "older daemons omit the unified-signin fields"
        );
        let status = EngineStatusInfo {
            state: EngineState::SignedOut,
            reason_code: Some("engine_sign_in_required".into()),
            sign_in_state: EngineSignInState::SignedOut,
            credential_expires_at: None,
            model: None,
            binary: None,
            profile_fetched_at: None,
            paused_by_owner: None,
            auto_pause_reason: None,
            pause_checked_at: None,
        };
        assert_eq!(status.paused(), None, "unknown until read from the server");
        assert_eq!(
            serde_json::to_value(&status).unwrap(),
            serde_json::json!({
                "state": "signed_out",
                "reason_code": "engine_sign_in_required",
                "sign_in_state": "signed_out"
            })
        );
        assert!(EngineSignInState::Expired.allows_silent_renewal());
        assert!(!EngineSignInState::SignedOut.allows_silent_renewal());
    }

    #[test]
    fn engine_pause_state_round_trips() {
        let back: EngineStatusInfo = serde_json::from_value(serde_json::json!({
            "state": "available", "sign_in_state": "active",
            "paused_by_owner": true, "pause_checked_at": "2026-11-04T10:00:00Z"
        }))
        .unwrap();
        assert_eq!(back.paused_by_owner, Some(true));
        assert_eq!(back.paused(), Some(true));
        let auto: EngineStatusInfo = serde_json::from_value(serde_json::json!({
            "state": "available", "sign_in_state": "active", "paused_by_owner": false,
            "auto_pause_reason": "wallet_empty", "pause_checked_at": "2026-11-04T10:00:00Z"
        }))
        .unwrap();
        assert_eq!(auto.paused(), Some(true));
        let req: Request = serde_json::from_value(
            serde_json::json!({"method": "engine_set_paused", "params": {"paused": true}}),
        )
        .unwrap();
        assert!(matches!(req, Request::EngineSetPaused { paused: true }));
    }

    #[test]
    fn doctor_wire_shapes_interoperate_across_versions() {
        // An older CLI sends DoctorRun without `config_dir`; an older daemon
        // answers without `daemon_probe_version`. Both must still parse.
        let req: Request =
            serde_json::from_str(r#"{"method":"doctor_run","params":{"runner":"main"}}"#).unwrap();
        assert!(matches!(
            req,
            Request::DoctorRun { runner: Some(ref r), config_dir: None } if r == "main"
        ));
        let resp: Response =
            serde_json::from_str(r#"{"result":"doctor","data":{"checks":[]}}"#).unwrap();
        assert!(matches!(
            resp,
            Response::Doctor(ref r) if r.daemon_probe_version.is_none()
        ));
        // A current CLI's request carries the new field; a daemon that
        // ignores unknown fields still reads the runner.
        let sent = serde_json::to_value(Request::DoctorRun {
            runner: None,
            config_dir: Some("/cfg".into()),
        })
        .unwrap();
        assert_eq!(sent["params"]["config_dir"], "/cfg");
        // Unset fields are omitted, so older peers see the old shape.
        let sent = serde_json::to_value(Response::Doctor(crate::dto::Report {
            checks: vec![],
            daemon_probe_version: None,
        }))
        .unwrap();
        assert!(sent["data"].get("daemon_probe_version").is_none(), "{sent}");
    }
}

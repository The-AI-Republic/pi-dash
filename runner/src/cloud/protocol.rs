use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use uuid::Uuid;

// These wire enums moved to the shared `opendash-ipc` crate (PDASHOSS01-158);
// re-exported here so every `cloud::protocol::{RunnerStatus, ApprovalKind,
// ApprovalDecision}` call site is unchanged.
pub use opendash_ipc::dto::{ApprovalDecision, ApprovalKind, ApprovalMode, RunnerStatus};

/// Wire version — bump on incompatible shape changes.
///
/// v4 (current): per-runner HTTPS long-poll transport. The daemon presents
/// the shared dev-machine token and identifies the speaking runner by URL
/// or ``X-Runner-Id``. It opens one session per runner via
/// ``POST /runners/<rid>/sessions/`` and polls
/// ``POST /runners/<rid>/sessions/<sid>/poll`` for control-plane messages.
/// ``Hello``/``Heartbeat``/``Bye``/``Ping`` are folded into HTTP
/// request/response bodies; ``ForceRefresh`` is retained for legacy
/// refresh-token clients.
///
/// v3 (retired): always-on WebSocket per Connection.
///
/// v2 (retired): multi-runner Hello fan-out over WS.
pub const WIRE_VERSION: u32 = 4;

/// All frames carry `v`, `type`, `mid` (message id for dedupe). Multi-runner
/// frames also carry `runner_id` so the cloud's demux can route to the right
/// runner record on a connection that authenticates as a token owning N
/// runners. The field is `Option` (with `skip_serializing_if`) so legacy
/// single-runner traffic stays byte-identical on the wire — only frames that
/// explicitly set a runner_id include the field.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Envelope<T> {
    #[serde(rename = "v")]
    pub version: u32,
    #[serde(rename = "mid")]
    pub message_id: Uuid,
    /// Routing discriminator for multi-runner traffic. See `design.md` §4.2:
    /// connection-scoped frames (`Ping`, `Bye`, connection-wide `Revoke`)
    /// leave it `None`; everything else carries `Some(runner_id)` once
    /// multi-runner ships. Today's single-runner daemon may set it from the
    /// only configured runner's id (still backward-compatible — the cloud's
    /// connection-bound auth context resolves identity either way).
    ///
    /// Serialised as `rid` on the wire so it doesn't collide with the
    /// `runner_id` field that `Hello` carries in its body (the body's
    /// `runner_id` is part of the auth handshake; the envelope's is for
    /// routing once the connection is up).
    #[serde(rename = "rid", default, skip_serializing_if = "Option::is_none")]
    pub runner_id: Option<Uuid>,
    #[serde(flatten)]
    pub body: T,
}

impl<T> Envelope<T> {
    pub fn new(body: T) -> Self {
        Self {
            version: WIRE_VERSION,
            message_id: Uuid::new_v4(),
            runner_id: None,
            body,
        }
    }

    /// Build an envelope with the per-runner routing discriminator set.
    /// Use this for any frame that targets one runner: `Hello`, `Welcome`,
    /// `Heartbeat`, `Assign`, `RunStarted`, etc.
    pub fn for_runner(runner_id: Uuid, body: T) -> Self {
        Self {
            version: WIRE_VERSION,
            message_id: Uuid::new_v4(),
            runner_id: Some(runner_id),
            body,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunEventRecord {
    pub seq: u32,
    pub kind: String,
    pub payload: serde_json::Value,
}

// Same shape as the daemon's observability snapshot — including the
// cache / reasoning breakdown and the verbatim `raw` usage object — so the
// terminal run frames carry everything the agent reported (PDASHOSS01-188).
pub use opendash_ipc::dto::TokenUsage;

/// Messages the runner sends to the cloud.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientMsg {
    Hello {
        runner_id: Uuid,
        version: String,
        os: String,
        arch: String,
        status: RunnerStatus,
        in_flight_run: Option<Uuid>,
        protocol_version: u32,
        /// Project identifier this runner serves. Optional purely for
        /// back-compat with daemons enrolled before the project refactor;
        /// when present, the cloud cross-checks it against
        /// `runner.pod.project.identifier` and emits `RemoveRunner` on a
        /// mismatch. See
        /// `.ai_design/n_runners_in_same_machine/new_pod_project_relationship/design.md` §7.4.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project_slug: Option<String>,
    },
    Heartbeat {
        ts: DateTime<Utc>,
        status: RunnerStatus,
        in_flight_run: Option<Uuid>,
    },
    Accept {
        run_id: Uuid,
        workspace_state: WorkspaceState,
    },
    /// The run was accepted by a runner but is waiting in the local worktree
    /// queue for a free desk. Reported so the cloud can show
    /// `WAITING_FOR_WORKTREE` with a queue position instead of a run that
    /// looks idle. Posted on enqueue and on each position change; positions
    /// only decrease. A cloud that predates worktree pooling returns 404 for
    /// this lifecycle verb, which the runner feature-detects (design §6.1,
    /// §15). `Envelope.runner_id` routes it like every other run frame.
    RunQueued {
        run_id: Uuid,
        queue_position: u32,
    },
    RunStarted {
        run_id: Uuid,
        thread_id: String,
        // Durably recorded into ``AgentRun.agent_metadata`` at run start
        // (unlike ``thread_id``, which is a resume handle cleared on retry).
        // ``local_session_id`` mirrors the chat bridge's warm-path alias of
        // the thread id; ``agent_kind`` labels which CLI produced the run so a
        // consumer can interpret the session/thread ids. Older cloud builds
        // simply ignore the extra keys.
        #[serde(default)]
        local_session_id: String,
        #[serde(default)]
        agent_kind: String,
        started_at: DateTime<Utc>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
    },
    RunEvent {
        run_id: Uuid,
        seq: u64,
        kind: String,
        payload: serde_json::Value,
    },
    RunEvents {
        run_id: Uuid,
        events: Vec<RunEventRecord>,
    },
    ApprovalRequest {
        run_id: Uuid,
        approval_id: Uuid,
        kind: ApprovalKind,
        payload: serde_json::Value,
        reason: Option<String>,
        expires_at: Option<DateTime<Utc>>,
    },
    RunAwaitingReauth {
        run_id: Uuid,
        detail: Option<String>,
    },
    RunCompleted {
        run_id: Uuid,
        done_payload: serde_json::Value,
        ended_at: DateTime<Utc>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tokens: Option<TokenUsage>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
    },
    /// Agent yielded with a question for the human (Codex tool-call path).
    /// Cloud transitions the run to PAUSED_AWAITING_INPUT and waits for a
    /// continuation trigger (typically a non-bot comment on the issue).
    /// Claude's yield uses the `pi-dash-done` fenced block instead and
    /// arrives via `RunCompleted` → cloud's done-signal parser.
    RunPaused {
        run_id: Uuid,
        payload: serde_json::Value,
        paused_at: DateTime<Utc>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tokens: Option<TokenUsage>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
    },
    RunFailed {
        run_id: Uuid,
        reason: FailureReason,
        detail: Option<String>,
        ended_at: DateTime<Utc>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tokens: Option<TokenUsage>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
    },
    RunCancelled {
        run_id: Uuid,
        cancelled_at: DateTime<Utc>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tokens: Option<TokenUsage>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
    },
    RunResumed {
        run_id: Uuid,
        thread_id: String,
        elapsed_ms: u64,
    },
    ChatStarted {
        chat_session_id: Uuid,
        local_thread_id: String,
        local_session_id: Option<String>,
        started_at: DateTime<Utc>,
    },
    ChatMessageStarted {
        chat_session_id: Uuid,
        message_id: Uuid,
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
        reason: Option<String>,
        expires_at: Option<DateTime<Utc>>,
    },
    ChatMessageCompleted {
        chat_session_id: Uuid,
        message_id: Uuid,
        turn_id: Option<String>,
        assistant_message: Option<String>,
        status: String,
        completed_at: DateTime<Utc>,
    },
    ChatFailed {
        chat_session_id: Uuid,
        code: String,
        detail: Option<String>,
        failed_at: DateTime<Utc>,
    },
    ChatClosed {
        chat_session_id: Uuid,
        closed_at: DateTime<Utc>,
    },
    /// Reply to `ServerMsg::TranscriptRequest` (PDASHOSS01-178). Posted as
    /// JSON to `/api/v1/runner/runs/<run_id>/transcript/`; the cloud relays
    /// it over an ephemeral pub/sub channel to the waiting browser request
    /// and never stores it. `data` is base64 of the gzip-compressed,
    /// delta-filtered history JSONL and is present only for `Available`.
    TranscriptReply {
        request_id: Uuid,
        run_id: Uuid,
        status: TranscriptStatus,
        #[serde(default)]
        truncated: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        data: Option<String>,
    },
    Bye {
        reason: String,
    },
}

/// Outcome of a runner-side transcript read (`ClientMsg::TranscriptReply`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TranscriptStatus {
    /// The history file was read; `data` carries the filtered gzip payload.
    Available,
    /// No history file exists for this run on this machine.
    NotFound,
    /// The runner's config turns transcript sharing off.
    Disabled,
}

/// One repository entry of an assign's merged repository list
/// (NEWPIDASH-414). `base_branch` is `None` when the repo uses its own
/// default branch. Both optionals default so a hand-written payload
/// with only a URL still parses.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AssignRepo {
    pub url: String,
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub base_branch: Option<String>,
}

/// The clone list for an assign: `repos` when the server sent a
/// non-empty list, else `repo_url` as a one-entry list, else empty.
/// Old servers (no `repos` key) and old run configs (empty list) both
/// land on the legacy single-repo behaviour.
pub fn effective_repos(repos: &[AssignRepo], repo_url: Option<&str>) -> Vec<AssignRepo> {
    if repos.is_empty() {
        return repo_url
            .filter(|url| !url.trim().is_empty())
            .map(|url| AssignRepo {
                url: url.to_owned(),
                provider: None,
                base_branch: None,
            })
            .into_iter()
            .collect();
    }
    repos.to_vec()
}

/// Messages the cloud sends to the runner.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerMsg {
    Welcome {
        server_time: DateTime<Utc>,
        heartbeat_interval_secs: u64,
        protocol_version: u32,
        /// Latest available runner version the cloud is announcing.
        /// Daemons compare against their own `CARGO_PKG_VERSION` and
        /// either swap the on-disk binary (when `auto_update` is on) or
        /// surface a "restart to apply" / "update available" advisory.
        /// Optional + `skip_serializing_if = None` for forward-compat:
        /// older clouds that don't set this look the same on the wire.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        latest_runner_version: Option<String>,
        /// Minimum acceptable runner version. Advisory today; surfaced
        /// in TUI/status as a red banner so operators can act before
        /// the cloud bumps the wire-protocol floor.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        min_runner_version: Option<String>,
    },
    Assign {
        run_id: Uuid,
        work_item_id: Option<Uuid>,
        /// Run context (NEWPIDASH-320 §6.3, §6.1): the issue and project
        /// identifiers plus, for issue runs, the workpad snapshot.
        /// Additive optional fields — old servers never send them and old
        /// daemons ignore them, both via `#[serde(default)]`.
        #[serde(default)]
        issue_identifier: Option<String>,
        #[serde(default)]
        project_identifier: Option<String>,
        #[serde(default)]
        workpad_body: Option<String>,
        #[serde(default)]
        workpad_sha256: Option<String>,
        prompt: String,
        repo_url: Option<String>,
        repo_ref: Option<String>,
        /// The project's merged repository list (NEWPIDASH-414): every
        /// repo with its URL, provider and base branch. Old servers send
        /// no `repos` key — it defaults to empty and the runner falls
        /// back to `repo_url` as a one-entry list; old daemons ignore the
        /// key and keep using `repo_url` alone.
        #[serde(default)]
        repos: Vec<AssignRepo>,
        /// Existing branch for this issue, forwarded to the agent via the
        /// prompt context. The agent checks it out itself; when `None`, the
        /// agent creates a fresh feature branch off the base branch. The
        /// runner no longer acts on this field — it performs no branch
        /// checkout of its own (PDASHOSS01-136).
        #[serde(default)]
        git_work_branch: Option<String>,
        expected_codex_model: Option<String>,
        approval_policy_overrides: Option<BTreeMap<String, serde_json::Value>>,
        deadline: Option<DateTime<Utc>>,
        /// Attempt identity minted by the Rust matcher (NEWPIDASH-241):
        /// the daemon echoes it on capacity/lifecycle/poll calls.
        /// `None` from old servers; old daemons ignore the additive fields.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        assignment_token: Option<Uuid>,
        /// `0` legacy, `1` machine queue.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        assignment_protocol: Option<u16>,
        /// Present only for the first-run sample ticket: the file the run
        /// must produce in the working directory. The daemon launches the
        /// agent under the sample policy and checks the output itself
        /// (`crate::sample`). Additive: old servers never send it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sample: Option<Box<crate::sample::SampleSpec>>,
    },
    Cancel {
        run_id: Uuid,
        reason: Option<String>,
    },
    Decide {
        run_id: Uuid,
        approval_id: Uuid,
        decision: ApprovalDecision,
        decided_by: Option<String>,
    },
    ConfigPush {
        approval_policy: Option<serde_json::Value>,
    },
    Ping {
        ts: DateTime<Utc>,
    },
    Revoke {
        reason: String,
    },
    /// Cloud-initiated per-runner removal (UI's "Remove" action on a
    /// runner row, or `pidash token remove-runner` on a different
    /// machine). The daemon cancels that runner's in-flight run, drops
    /// it from `instances`, and deletes its data directory. Connection
    /// and other runners stay up. See `design.md` §11.4.
    ///
    /// Envelope's `runner_id` carries the target — the body's
    /// `runner_id` is included as a self-contained sanity check so a
    /// view fed only the body still has the id.
    RemoveRunner {
        runner_id: Uuid,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    ResumeAck {
        run_id: Uuid,
        last_seq: Option<u64>,
        status: String,
        thread_id: Option<String>,
    },
    /// Force the runner to perform an inline refresh before its next
    /// scheduled refresh window. ``min_rtg`` is the lowest acceptable
    /// refresh-token generation; the runner must have rotated past
    /// this value before any access token issued before the rotation
    /// is accepted server-side. See ``design.md`` §5.2 / §7.8.
    ForceRefresh {
        #[serde(default)]
        reason: Option<String>,
        #[serde(default)]
        min_rtg: Option<u64>,
    },
    ChatUserMessage {
        chat_session_id: Uuid,
        message_id: Uuid,
        content: String,
        #[serde(default)]
        content_parts: Vec<serde_json::Value>,
        #[serde(default)]
        local_thread_id: Option<String>,
        #[serde(default)]
        local_session_id: Option<String>,
        #[serde(default)]
        cwd: Option<String>,
        #[serde(default)]
        model: Option<String>,
    },
    ChatWarm {
        chat_session_id: Uuid,
        #[serde(default)]
        local_thread_id: Option<String>,
        #[serde(default)]
        local_session_id: Option<String>,
        #[serde(default)]
        cwd: Option<String>,
        #[serde(default)]
        model: Option<String>,
    },
    ChatCancel {
        chat_session_id: Uuid,
        reason: Option<String>,
    },
    ChatClose {
        chat_session_id: Uuid,
        reason: Option<String>,
    },
    ChatDecide {
        chat_session_id: Uuid,
        approval_id: Uuid,
        local_approval_id: String,
        decision: ApprovalDecision,
        decided_by: Option<String>,
    },
    /// Cloud asks this runner to return a run's local transcript
    /// (PDASHOSS01-178). The runner reads
    /// `<runner data dir>/history/runs/<run_id>.jsonl`, drops token-delta
    /// frames, gzips and caps it, and answers with
    /// `ClientMsg::TranscriptReply`. The cloud relays the reply to the
    /// waiting browser request and never stores it.
    TranscriptRequest {
        request_id: Uuid,
        run_id: Uuid,
    },
}

/// Machine-scoped control messages delivered over the per-dev-machine
/// control session (``/api/v1/runner/dev-machines/<mid>/sessions/…``).
///
/// Wire-compatible with the per-runner stream framing (same
/// mid/type/payload envelope + stream-id acks) but a deliberately
/// separate enum: the machine channel accepts only machine-level
/// commands (cloud-side allowlist in ``services/machine_outbox.py``).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum MachineMsg {
    /// Session-open greeting; also present as the open response's
    /// ``welcome`` field. Ack-only when seen on the stream.
    Welcome {
        #[serde(default)]
        dev_machine_id: Option<Uuid>,
    },
    /// Liveness probe; ack-only.
    Ping {},
    /// Cloud-driven runner creation (the web "Add runner" modal's
    /// "Generate Runner" against a connected machine).
    CreateRunner(CreateRunnerCmd),
    /// Reserved for config distribution; ack + ignore for now.
    ConfigPush {},
    /// Cloud-driven edit of one runner's local settings (the web runner
    /// edit form). Answered on the command-result endpoint like
    /// [`MachineMsg::CreateRunner`].
    ReconfigureRunner(ReconfigureRunnerCmd),
}

/// Payload of [`MachineMsg::ReconfigureRunner`]. `name` is the cloud's
/// current name (so a rename made in the web follows to the local block);
/// every other field is present only when it changes. `model` /
/// `reasoning_effort` `""` mean the agent's own default.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ReconfigureRunnerCmd {
    #[serde(default)]
    pub request_id: String,
    pub runner_id: Uuid,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub working_dir: Option<String>,
    #[serde(default)]
    pub agent: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub reasoning_effort: Option<String>,
}

/// Payload of [`MachineMsg::CreateRunner`]. Mirrors the fields the web
/// modal collects; empty strings mean "unset" (cloud-side default pod /
/// auto-assigned name / sandbox working dir / agent default model).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateRunnerCmd {
    #[serde(default)]
    pub request_id: String,
    #[serde(default)]
    pub workspace_slug: String,
    #[serde(default)]
    pub project: String,
    #[serde(default)]
    pub pod: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub working_dir: String,
    /// Agent CLI kind in kebab-case (``claude-code`` / ``codex`` / …),
    /// matching `AgentKind`'s clap ValueEnum spelling.
    #[serde(default)]
    pub agent: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub reasoning_effort: String,
}

/// Body of the machine session's poll, `POST /api/v1/runner/dev-machines/
/// <mid>/sessions/<sid>/poll` — the machine session's heartbeat.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MachinePollBody {
    /// Stream ids of the messages handled since the last poll.
    pub ack: Vec<String>,
    /// The machine's Open Dash Agent state (PIDESKAPP-121, design §8): the
    /// server sets `DevMachine.engine_auto_pause_reason` from it. Absent
    /// from daemons before the engine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine_state: Option<OpenDashAgentStateReport>,
}

/// `engine_state` in [`MachinePollBody`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenDashAgentStateReport {
    /// `available` / `signed_out` / `expiring` / `unavailable`.
    pub state: opendash_ipc::protocol::EngineState,
    /// Why it is not available (`engine_sign_in_required`,
    /// `gateway_session_revoked`, `wallet_empty`, `profile_unavailable`,
    /// `engine_disabled`, or a local `engine_not_installed` /
    /// `profile_pending`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason_code: Option<String>,
    pub sign_in_state: opendash_ipc::protocol::EngineSignInState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_expires_at: Option<DateTime<Utc>>,
}

impl From<&opendash_ipc::protocol::EngineStatusInfo> for OpenDashAgentStateReport {
    fn from(s: &opendash_ipc::protocol::EngineStatusInfo) -> Self {
        Self {
            state: s.state,
            reason_code: s.reason_code.clone(),
            sign_in_state: s.sign_in_state,
            credential_expires_at: s.credential_expires_at,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceState {
    pub branch: Option<String>,
    pub dirty: bool,
    pub head: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureReason {
    WorkspaceSetup,
    GitAuth,
    Network,
    /// Codex subprocess crashed or exited abnormally. Kept agent-specific so
    /// pre-existing dashboards filtering on `"codex_crash"` keep matching.
    CodexCrash,
    /// Non-Codex agent subprocess crashed or exited abnormally. Introduced
    /// with the Claude Code agent so its failures don't conflate with Codex
    /// failures in telemetry.
    AgentCrash,
    /// Agent hit its turn/step budget (e.g. Claude `error_max_turns`). Not
    /// the same as an internal bug: the run was deliberately bounded and
    /// ran out of room to complete.
    MaxTurns,
    Timeout,
    Internal,
    Cancelled,
    /// Legacy: native session resume failed. No longer emitted by current
    /// runners (resume support was removed; see
    /// `.ai_design/ticking_optimization/design.md`). Variant is kept so older
    /// runners can still serialize this reason to a current cloud without
    /// deserialization errors.
    ResumeUnavailable,
    /// The daemon process is shutting down (SIGTERM, e.g. `pidash restart`,
    /// systemd stop, host reboot). The run cannot continue past this point.
    /// Sent eagerly during the daemon's drain step so the cloud transitions
    /// the run to FAILED via a deliberate signal instead of inferring it
    /// from the heartbeat reaper after the next reconnect.
    DaemonRestart,
    /// The model declined the task (e.g. an ACP `stopReason: "refusal"`).
    /// The wire string `"refusal"` is a cross-language contract: current
    /// clouds route it to a terminal REFUSED status with a queryable
    /// `refusal_category` instead of a generic FAILED; older clouds fall
    /// back to FAILED, which is the same place these landed before this
    /// variant existed (as `AgentCrash`). See PDASHOSS01-183.
    Refusal,
    /// The runner rejected an `Assign` because it already has a run in
    /// flight (or an active chat turn). The cloud considers a runner free
    /// the moment its previous run goes terminal in the database — which
    /// can precede the local agent actually stopping (most commonly after
    /// a user cancel) — and may dispatch the next run to it immediately.
    /// Without this NACK the rejected run sits ASSIGNED forever and the
    /// runner shows "busy" in the UI with nothing running. Current clouds
    /// re-queue the run for a fresh dispatch; older clouds fail it — either
    /// way it is not silently stuck.
    AssignRejectedBusy,
    /// The runner rejected an `Assign` before sending `Accept` because the
    /// agent's credentials are missing (for example Muse's `META_API_KEY` or
    /// `~/.config/muse/auth.json`, Claude's `ANTHROPIC_API_KEY`, etc.)
    /// and starting the agent would fail at `run.lifecycle.started` and burn
    /// a tick. The cloud re-queues the run for another runner without
    /// charging the issue's tick budget, matching `AssignRejectedBusy`'s
    /// requeue semantics but with a distinct wire name (`agent_auth_missing`)
    /// so the case is distinguishable in telemetry.
    AgentAuthMissing,
    /// A sample run could not be started safely: the agent is not one the
    /// sample supports, its installed version cannot enforce the sample's
    /// permission policy, or the sample spec is invalid. Nothing ran.
    SampleRejected,
    /// A sample run finished, but the runner's own check of the output
    /// failed: the file is missing, not a regular file inside the working
    /// directory, or holds the wrong content.
    SampleVerificationFailed,
    /// The engine never came up: the startup handshake (e.g. Muse's
    /// `run.lifecycle.started`, Claude's `system/init`) did not arrive
    /// within `ENGINE_STARTUP_TIMEOUT`. The run produced nothing, so the
    /// cloud stores it under a free-retry policy instead of spending a tick
    /// (see `RunFailureReason::AgentStartTimeout` on the API side).
    AgentStartTimeout,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The cloud's RunFailed endpoint branches on the literal string
    /// `"assign_rejected_busy"` to re-queue instead of fail-stop — the wire
    /// name is a cross-language contract, not an implementation detail.
    #[test]
    fn assign_rejected_busy_wire_name_is_stable() {
        let json = serde_json::to_value(FailureReason::AssignRejectedBusy).unwrap();
        assert_eq!(json, serde_json::json!("assign_rejected_busy"));
        let back: FailureReason =
            serde_json::from_value(serde_json::json!("assign_rejected_busy")).unwrap();
        assert_eq!(back, FailureReason::AssignRejectedBusy);
    }

    /// The `agent_auth_missing` NACK reuses the same requeue path as
    /// `assign_rejected_busy` on both clouds; its wire name must stay stable
    /// so the cloud can branch on it without failing the run.
    #[test]
    fn agent_auth_missing_wire_name_is_stable() {
        let json = serde_json::to_value(FailureReason::AgentAuthMissing).unwrap();
        assert_eq!(json, serde_json::json!("agent_auth_missing"));
        let back: FailureReason =
            serde_json::from_value(serde_json::json!("agent_auth_missing")).unwrap();
        assert_eq!(back, FailureReason::AgentAuthMissing);
    }

    /// The cloud's `classify` branches on the literal string
    /// `"agent_start_timeout"` to store the free-retry reason instead of
    /// the generic crash bucket — the wire name is a cross-language
    /// contract, not an implementation detail.
    #[test]
    fn agent_start_timeout_wire_name_is_stable() {
        let json = serde_json::to_value(FailureReason::AgentStartTimeout).unwrap();
        assert_eq!(json, serde_json::json!("agent_start_timeout"));
        let back: FailureReason =
            serde_json::from_value(serde_json::json!("agent_start_timeout")).unwrap();
        assert_eq!(back, FailureReason::AgentStartTimeout);
    }

    /// The cloud's RunFailed endpoint branches on the literal string
    /// `"refusal"` to record a REFUSED run instead of a FAILED one — the
    /// wire name is a cross-language contract, not an implementation detail.
    #[test]
    fn refusal_wire_name_is_stable() {
        let json = serde_json::to_value(FailureReason::Refusal).unwrap();
        assert_eq!(json, serde_json::json!("refusal"));
        let back: FailureReason = serde_json::from_value(serde_json::json!("refusal")).unwrap();
        assert_eq!(back, FailureReason::Refusal);
    }

    #[test]
    fn roundtrips_client_hello() {
        let msg = ClientMsg::Hello {
            runner_id: Uuid::new_v4(),
            version: "0.1.0".into(),
            os: "linux".into(),
            arch: "x86_64".into(),
            status: RunnerStatus::Idle,
            in_flight_run: None,
            protocol_version: WIRE_VERSION,
            project_slug: None,
        };
        let env = Envelope::new(msg);
        let s = serde_json::to_string(&env).unwrap();
        let back: Envelope<ClientMsg> = serde_json::from_str(&s).unwrap();
        assert_eq!(back.version, WIRE_VERSION);
    }

    #[test]
    fn run_queued_serialises_with_run_id_and_position() {
        // The cloud's `queued` endpoint reads `run_id` + `queue_position` from
        // the lifecycle body; assert the wire shape the Django side expects.
        let run_id = Uuid::new_v4();
        let msg = ClientMsg::RunQueued {
            run_id,
            queue_position: 3,
        };
        let v = serde_json::to_value(&msg).unwrap();
        assert_eq!(v.get("type").and_then(|t| t.as_str()), Some("run_queued"));
        assert_eq!(
            v.get("run_id").and_then(|r| r.as_str()),
            Some(run_id.to_string().as_str())
        );
        assert_eq!(v.get("queue_position").and_then(|q| q.as_u64()), Some(3));
        // And it round-trips back to the same variant.
        let back: ClientMsg = serde_json::from_value(v).unwrap();
        assert!(matches!(
            back,
            ClientMsg::RunQueued {
                queue_position: 3,
                ..
            }
        ));
    }

    #[test]
    fn roundtrips_server_welcome_with_version_advisory() {
        let msg = ServerMsg::Welcome {
            server_time: Utc::now(),
            heartbeat_interval_secs: 25,
            protocol_version: WIRE_VERSION,
            latest_runner_version: Some("0.1.3".into()),
            min_runner_version: Some("0.1.2".into()),
        };
        let env = Envelope::new(msg);
        let s = serde_json::to_string(&env).unwrap();
        let back: Envelope<ServerMsg> = serde_json::from_str(&s).unwrap();
        match back.body {
            ServerMsg::Welcome {
                latest_runner_version,
                min_runner_version,
                ..
            } => {
                assert_eq!(latest_runner_version.as_deref(), Some("0.1.3"));
                assert_eq!(min_runner_version.as_deref(), Some("0.1.2"));
            }
            other => panic!("expected Welcome, got {other:?}"),
        }
    }

    #[test]
    fn server_welcome_omits_version_advisory_when_absent() {
        // Older clouds that don't announce a version must produce the
        // exact same wire bytes they always have. `skip_serializing_if`
        // drops the optional fields entirely; no `null` on the wire.
        let msg = ServerMsg::Welcome {
            server_time: Utc::now(),
            heartbeat_interval_secs: 25,
            protocol_version: WIRE_VERSION,
            latest_runner_version: None,
            min_runner_version: None,
        };
        let env = Envelope::new(msg);
        let s = serde_json::to_string(&env).unwrap();
        assert!(
            !s.contains("latest_runner_version"),
            "expected latest_runner_version omitted: {s}",
        );
        assert!(
            !s.contains("min_runner_version"),
            "expected min_runner_version omitted: {s}",
        );
    }

    #[test]
    fn roundtrips_server_assign() {
        let msg = ServerMsg::Assign {
            run_id: Uuid::new_v4(),
            work_item_id: Some(Uuid::new_v4()),
            issue_identifier: Some("FX-7".into()),
            project_identifier: Some("FX".into()),
            workpad_body: Some("# plan".into()),
            workpad_sha256: Some("abc123".into()),
            prompt: "do the thing".into(),
            repo_url: Some("https://example.invalid/x.git".into()),
            repo_ref: Some("main".into()),
            repos: vec![AssignRepo {
                url: "https://example.invalid/x.git".into(),
                provider: Some("other".into()),
                base_branch: Some("main".into()),
            }],
            git_work_branch: Some("feat/existing-branch".into()),
            expected_codex_model: None,
            approval_policy_overrides: None,
            deadline: None,
            assignment_token: None,
            assignment_protocol: None,
            sample: None,
        };
        let env = Envelope::new(msg);
        let s = serde_json::to_string(&env).unwrap();
        let back: Envelope<ServerMsg> = serde_json::from_str(&s).unwrap();
        assert_eq!(back.version, WIRE_VERSION);
    }

    /// The sample field is additive: an assign without it parses to `None`,
    /// and one with it carries the spec through.
    #[test]
    fn assign_sample_field_is_additive() {
        let mut body = serde_json::json!({
            "type": "assign",
            "run_id": "11111111-1111-1111-1111-111111111111",
            "work_item_id": null,
            "prompt": "do the thing",
            "repo_url": null,
            "repo_ref": null,
        });
        let ServerMsg::Assign { sample, .. } = serde_json::from_value(body.clone()).unwrap() else {
            panic!("expected assign")
        };
        assert!(sample.is_none());
        body["sample"] =
            serde_json::json!({"file_name": "hello-pidash.txt", "expected_content": "hi"});
        let ServerMsg::Assign { sample, .. } = serde_json::from_value(body).unwrap() else {
            panic!("expected assign")
        };
        assert_eq!(sample.unwrap().file_name, "hello-pidash.txt");
    }

    #[test]
    fn sample_failure_reasons_have_stable_wire_names() {
        assert_eq!(
            serde_json::to_value(FailureReason::SampleRejected).unwrap(),
            "sample_rejected"
        );
        assert_eq!(
            serde_json::to_value(FailureReason::SampleVerificationFailed).unwrap(),
            "sample_verification_failed"
        );
    }

    /// NEWPIDASH-320 §6.1, §6.3: run-context fields are additive — an old
    /// server's `assign` (without them) still parses, with everything `None`.
    #[test]
    fn assign_without_run_context_parses_to_none() {
        let body = serde_json::json!({
            "type": "assign",
            "run_id": "11111111-1111-1111-1111-111111111111",
            "work_item_id": null,
            "prompt": "do the thing",
            "repo_url": null,
            "repo_ref": null,
        });
        let msg: ServerMsg = serde_json::from_value(body).expect("old assign shape parses");
        match msg {
            ServerMsg::Assign {
                issue_identifier,
                project_identifier,
                workpad_body,
                workpad_sha256,
                repos,
                ..
            } => {
                assert!(issue_identifier.is_none());
                assert!(project_identifier.is_none());
                assert!(workpad_body.is_none());
                assert!(workpad_sha256.is_none());
                // No `repos` key: an old server — the list is empty and
                // the runner falls back to `repo_url`.
                assert!(repos.is_empty());
            }
            other => panic!("expected assign, got {other:?}"),
        }
    }

    /// NEWPIDASH-414: the merged list rides along, and a new runner
    /// works against an old server (no `repos` key → `repo_url`
    /// fallback), while an old runner works against a new server
    /// (unknown `repos` key ignored).
    #[test]
    fn effective_repos_prefers_list_over_legacy_url() {
        // New server: the list wins, even when `repo_url` is also set.
        let list = vec![
            AssignRepo {
                url: "https://github.com/acme/web".into(),
                provider: Some("github".into()),
                base_branch: Some("main".into()),
            },
            AssignRepo {
                url: "https://gitlab.com/acme/api".into(),
                provider: Some("gitlab".into()),
                base_branch: None,
            },
        ];
        let effective = effective_repos(&list, Some("https://example.invalid/legacy.git"));
        assert_eq!(effective.len(), 2);
        assert_eq!(effective[0].url, "https://github.com/acme/web");
        assert_eq!(effective[1].base_branch, None);
        // Old server: no list — the legacy URL becomes a one-entry list.
        let fallback = effective_repos(&[], Some("https://example.invalid/x.git"));
        assert_eq!(fallback.len(), 1);
        assert_eq!(fallback[0].url, "https://example.invalid/x.git");
        // Neither: no clones.
        assert!(effective_repos(&[], None).is_empty());
        assert!(effective_repos(&[], Some("  ")).is_empty());
    }

    #[test]
    fn new_server_assign_parses_on_old_shape() {
        // An old runner's `ServerMsg` has no `repos` field: unknown keys
        // are ignored, so a new server's assign still parses there.
        #[derive(serde::Deserialize)]
        struct OldAssign {
            repo_url: Option<String>,
        }
        #[derive(serde::Deserialize)]
        #[serde(tag = "type", rename_all = "snake_case")]
        enum OldServerMsg {
            Assign(OldAssign),
        }
        let body = serde_json::json!({
            "type": "assign",
            "run_id": "11111111-1111-1111-1111-111111111111",
            "prompt": "do the thing",
            "repo_url": "https://example.invalid/x.git",
            "repo_ref": "main",
            "repos": [{"url": "https://example.invalid/x.git", "provider": "other", "base_branch": "main"}],
        });
        let msg: OldServerMsg =
            serde_json::from_value(body).expect("new assign parses on old shape");
        match msg {
            OldServerMsg::Assign(assign) => {
                assert_eq!(
                    assign.repo_url.as_deref(),
                    Some("https://example.invalid/x.git")
                );
            }
        }
    }

    #[test]
    fn envelope_runner_id_roundtrips_when_set() {
        let id = Uuid::new_v4();
        let msg = ClientMsg::Heartbeat {
            ts: Utc::now(),
            status: RunnerStatus::Idle,
            in_flight_run: None,
        };
        let env = Envelope::for_runner(id, msg);
        let s = serde_json::to_string(&env).unwrap();
        // Wire field is `rid`, not `runner_id`, so it doesn't collide with
        // body fields named `runner_id` (e.g. on `Hello`).
        assert!(s.contains("\"rid\""), "expected rid on the wire: {s}");
        let back: Envelope<ClientMsg> = serde_json::from_str(&s).unwrap();
        assert_eq!(back.runner_id, Some(id));
    }

    #[test]
    fn envelope_omits_runner_id_when_none() {
        // Connection-scoped frames (Ping/Bye/connection-Revoke equivalent)
        // leave `runner_id = None`. The wire bytes must not include the
        // `rid` field at all so legacy v1 cloud sees identical traffic.
        let msg = ClientMsg::Bye {
            reason: "shutdown".into(),
        };
        let env = Envelope::new(msg);
        let s = serde_json::to_string(&env).unwrap();
        assert!(!s.contains("\"rid\""), "expected no rid: {s}");
    }

    #[test]
    fn envelope_with_hello_body_does_not_collide_with_envelope_runner_id() {
        // Hello's body carries a `runner_id` (auth handshake); the envelope
        // carries its own routing discriminator under the `rid` wire name.
        // Both must round-trip independently.
        let body_id = Uuid::new_v4();
        let env_id = Uuid::new_v4();
        let msg = ClientMsg::Hello {
            runner_id: body_id,
            version: "0.1.0".into(),
            os: "linux".into(),
            arch: "x86_64".into(),
            status: RunnerStatus::Idle,
            in_flight_run: None,
            protocol_version: WIRE_VERSION,
            project_slug: None,
        };
        let env = Envelope::for_runner(env_id, msg);
        let s = serde_json::to_string(&env).unwrap();
        let back: Envelope<ClientMsg> = serde_json::from_str(&s).unwrap();
        assert_eq!(back.runner_id, Some(env_id));
        match back.body {
            ClientMsg::Hello { runner_id, .. } => assert_eq!(runner_id, body_id),
            other => panic!("expected Hello, got {other:?}"),
        }
    }

    #[test]
    fn transcript_request_and_reply_wire_shapes() {
        let request_id = Uuid::new_v4();
        let run_id = Uuid::new_v4();
        let request = ServerMsg::TranscriptRequest { request_id, run_id };
        let value = serde_json::to_value(&request).unwrap();
        assert_eq!(
            value,
            serde_json::json!({
                "type": "transcript_request",
                "request_id": request_id,
                "run_id": run_id,
            })
        );
        let back: ServerMsg = serde_json::from_value(value).unwrap();
        match back {
            ServerMsg::TranscriptRequest {
                request_id: got_request,
                run_id: got_run,
            } => {
                assert_eq!(got_request, request_id);
                assert_eq!(got_run, run_id);
            }
            other => panic!("expected TranscriptRequest, got {other:?}"),
        }

        let reply = ClientMsg::TranscriptReply {
            request_id,
            run_id,
            status: TranscriptStatus::Available,
            truncated: true,
            data: Some("H4sI".into()),
        };
        let value = serde_json::to_value(&reply).unwrap();
        assert_eq!(
            value,
            serde_json::json!({
                "type": "transcript_reply",
                "request_id": request_id,
                "run_id": run_id,
                "status": "available",
                "truncated": true,
                "data": "H4sI",
            })
        );
        let back: ClientMsg = serde_json::from_value(value).unwrap();
        match back {
            ClientMsg::TranscriptReply { status, data, .. } => {
                assert_eq!(status, TranscriptStatus::Available);
                assert_eq!(data.as_deref(), Some("H4sI"));
            }
            other => panic!("expected TranscriptReply, got {other:?}"),
        }
        let not_found = ClientMsg::TranscriptReply {
            request_id,
            run_id,
            status: TranscriptStatus::NotFound,
            truncated: false,
            data: None,
        };
        let value = serde_json::to_value(&not_found).unwrap();
        assert_eq!(value["status"], serde_json::json!("not_found"));
        assert!(value.get("data").is_none());
    }

    #[test]
    fn machine_poll_body_carries_the_engine_state() {
        let body = MachinePollBody {
            ack: vec!["1-0".into()],
            engine_state: Some(OpenDashAgentStateReport {
                state: opendash_ipc::protocol::EngineState::SignedOut,
                reason_code: Some("engine_sign_in_required".into()),
                sign_in_state: opendash_ipc::protocol::EngineSignInState::Expired,
                credential_expires_at: None,
            }),
        };
        assert_eq!(
            serde_json::to_value(&body).unwrap(),
            serde_json::json!({
                "ack": ["1-0"],
                "engine_state": {
                    "state": "signed_out",
                    "reason_code": "engine_sign_in_required",
                    "sign_in_state": "expired"
                }
            })
        );
        let legacy = MachinePollBody {
            ack: vec![],
            engine_state: None,
        };
        assert_eq!(
            serde_json::to_value(&legacy).unwrap(),
            serde_json::json!({"ack": []})
        );
    }
}

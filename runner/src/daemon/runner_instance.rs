//! Per-runner state container.
//!
//! `RunnerInstance` bundles everything one logical runner needs while
//! the daemon hosts N of them: paths, config slice, approval router,
//! state handle, mailbox, and a `RunnerOut` for outbound frames. The
//! supervisor builds one per `config.runners` entry and the demux task
//! routes inbound frames to each instance's mailbox by `runner_id`.
//!
//! See `.ai_design/n_runners_in_same_machine/design.md` §6.2.

use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use tokio::sync::{mpsc, oneshot, watch};
use uuid::Uuid;

use crate::approval::router::ApprovalRouter;
use crate::cloud::http::{AckEntry, InboundEnvelope, RunnerCloudClient};
use crate::cloud::protocol::Envelope;
use crate::config::schema::{DaemonConfig, RunnerConfig};
use crate::daemon::runner_out::RunnerOut;
use crate::daemon::state::StateHandle;
use crate::util::paths::{Paths, RunnerPaths};

/// Inbound mailbox depth per instance. Sized big enough to absorb a
/// short burst of frames during a busy run without blocking the demux,
/// which is single-threaded and would otherwise stall every other
/// instance behind a slow consumer.
const INSTANCE_MAILBOX_DEPTH: usize = 64;

#[derive(Clone)]
pub struct RunnerInstance {
    pub runner_id: Uuid,
    pub name: String,
    pub config: RunnerConfig,
    pub paths: RunnerPaths,
    pub state: StateHandle,
    pub approvals: ApprovalRouter,
    pub client: Option<RunnerCloudClient>,
    pub out: RunnerOut,
    pub mailbox_tx: mpsc::Sender<InboundEnvelope>,
    pub mailbox_rx: Arc<tokio::sync::Mutex<Option<mpsc::Receiver<InboundEnvelope>>>>,
    pub ack_tx: mpsc::UnboundedSender<AckEntry>,
    pub ack_rx: Arc<tokio::sync::Mutex<Option<mpsc::UnboundedReceiver<AckEntry>>>>,
    /// Latched when this instance is being torn down (today: only on
    /// `ServerMsg::RemoveRunner`). Background tasks subscribe and exit
    /// even if they weren't parked at the exact moment the signal was
    /// sent, preventing zombie heartbeats after per-runner teardown.
    pub remove_tx: watch::Sender<bool>,
    /// Version string reported by this runner's agent binary, probed once at
    /// startup. `None` when the binary is missing or did not answer — the
    /// cloud then simply has no version to show, which is the honest answer.
    pub engine_version: Arc<tokio::sync::RwLock<Option<String>>>,
    /// Live local-chat sessions for this runner (PDASHOSS01-159), keyed by
    /// `chat_session_id`. Shared by-Arc across every clone so all IPC
    /// connections for the runner see the same sessions.
    pub chat_sessions: crate::ipc::chat::ChatRegistry,
    /// AC6 working-copy guard: `true` while a local chat turn holds this
    /// runner's working copy. Observed by the assign lane (supervisor.rs) so a
    /// managed run and a local chat never modify the same working copy at once.
    pub chat_active: Arc<AtomicBool>,
    /// The workspace dev-machine token this instance authenticates with
    /// (`None` for an offline instance or one that uses legacy per-runner
    /// refresh credentials). Compared with the workspace's current token
    /// to tell when the runner must restart, or is signed out.
    pub machine_token: Option<String>,
    /// Built with no credential at all: its workspace has no token on this
    /// machine and the runner has no legacy per-runner credentials. The
    /// instance runs no cloud loops and reports `workspace_signed_out`.
    pub workspace_signed_out: bool,
    /// Asks the runner loop to hand its cloud chat runtime's working copy
    /// over before the runner is replaced (see `quiesce_for_replacement`
    /// in the supervisor). The loop answers whether the copy is free.
    pub quiesce_tx: mpsc::Sender<oneshot::Sender<bool>>,
    pub quiesce_rx: Arc<tokio::sync::Mutex<Option<mpsc::Receiver<oneshot::Sender<bool>>>>>,
    /// Set while the runner is being replaced: its loop starts no new
    /// cloud chat runtime in the working copy.
    pub replacing: Arc<AtomicBool>,
}

impl RunnerInstance {
    /// Build a `RunnerInstance` from its config slice and the daemon's
    /// shared out_tx. `state` is fresh (one StateHandle per instance);
    /// the daemon's old single-StateHandle gets replaced by N of them.
    pub fn new(
        config: RunnerConfig,
        paths: &Paths,
        out_tx: mpsc::Sender<Envelope<crate::cloud::protocol::ClientMsg>>,
    ) -> Self {
        let runner_id = config.runner_id;
        Self::new_with_out(
            config,
            paths,
            RunnerOut::new(runner_id, out_tx),
            None,
            DaemonConfig::default(),
        )
    }

    pub fn new_http(
        config: RunnerConfig,
        paths: &Paths,
        client: RunnerCloudClient,
        daemon: DaemonConfig,
    ) -> Self {
        Self::new_with_out(
            config,
            paths,
            RunnerOut::new_http(client.clone()),
            Some(client),
            daemon,
        )
    }

    pub fn new_offline(config: RunnerConfig, paths: &Paths, daemon: DaemonConfig) -> Self {
        let runner_id = config.runner_id;
        Self::new_with_out(config, paths, RunnerOut::offline(runner_id), None, daemon)
    }

    fn new_with_out(
        config: RunnerConfig,
        paths: &Paths,
        out: RunnerOut,
        client: Option<RunnerCloudClient>,
        daemon: DaemonConfig,
    ) -> Self {
        let runner_id = config.runner_id;
        let name = config.name.clone();
        let runner_paths = paths.for_runner(runner_id);
        // Each instance gets its own StateHandle so per-runner status
        // (current_run, approvals_pending, etc.) doesn't bleed across
        // instances. The daemon section is still the real host-wide
        // config so auto-update, observability, and IPC status reflect
        // operator settings instead of schema defaults.
        let state = StateHandle::new(crate::config::schema::Config {
            engine: Default::default(),
            auth: Default::default(),
            auth_event: None,
            version: 2,
            daemon,
            runners: vec![config.clone()],
            cli: None,
        });
        let approvals = ApprovalRouter::new();
        // Let the state read the live approvals-pending count from this shared
        // router (B3) instead of a separately-stamped scalar.
        state.set_approval_router(approvals.clone());
        let (mailbox_tx, mailbox_rx) = mpsc::channel(INSTANCE_MAILBOX_DEPTH);
        let (ack_tx, ack_rx) = mpsc::unbounded_channel();
        let (remove_tx, _remove_rx) = watch::channel(false);
        let (quiesce_tx, quiesce_rx) = mpsc::channel(1);
        Self {
            runner_id,
            name,
            config,
            paths: runner_paths,
            state,
            approvals,
            client,
            out,
            mailbox_tx,
            mailbox_rx: Arc::new(tokio::sync::Mutex::new(Some(mailbox_rx))),
            ack_tx,
            ack_rx: Arc::new(tokio::sync::Mutex::new(Some(ack_rx))),
            remove_tx,
            engine_version: Arc::new(tokio::sync::RwLock::new(None)),
            chat_sessions: crate::ipc::chat::ChatRegistry::new(),
            chat_active: Arc::new(AtomicBool::new(false)),
            machine_token: None,
            workspace_signed_out: false,
            quiesce_tx,
            quiesce_rx: Arc::new(tokio::sync::Mutex::new(Some(quiesce_rx))),
            replacing: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Take the mailbox receiver. Called once by the supervisor when it
    /// spawns this instance's `RunnerLoop`. Subsequent calls return None
    /// — the receiver is single-consumer.
    pub async fn take_mailbox_rx(&self) -> Option<mpsc::Receiver<InboundEnvelope>> {
        self.mailbox_rx.lock().await.take()
    }

    pub async fn take_ack_rx(&self) -> Option<mpsc::UnboundedReceiver<AckEntry>> {
        self.ack_rx.lock().await.take()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::schema::{
        AgentSection, ApprovalPolicySection, ClaudeCodeSection, CodexSection, CursorAgentSection,
        WorkspaceSection,
    };

    fn runner_config() -> RunnerConfig {
        RunnerConfig {
            name: "test-runner".into(),
            runner_id: Uuid::new_v4(),
            workspace_slug: Some("workspace".into()),
            project_slug: Some("PROJECT".into()),
            pod_id: None,
            workspace: WorkspaceSection {
                working_dir: std::env::temp_dir().join("pidash-runner-instance-test"),
            },
            agent: AgentSection::default(),
            codex: CodexSection::default(),
            claude_code: ClaudeCodeSection::default(),
            cursor_agent: CursorAgentSection::default(),
            openclaw: Default::default(),
            grok: Default::default(),
            antigravity: Default::default(),
            muse_code: Default::default(),
            approval_policy: ApprovalPolicySection::default(),
        }
    }

    fn paths_at(base: &std::path::Path) -> Paths {
        Paths {
            config_dir: base.join("config"),
            data_dir: base.join("data"),
            runtime_dir: base.join("runtime"),
            machine_context_dir: base.join("config"),
        }
    }

    #[tokio::test]
    async fn instance_state_uses_real_daemon_config() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = paths_at(tmp.path());
        let daemon = DaemonConfig {
            cloud_url: "https://cloud.example".into(),
            auto_update: false,
            max_concurrent_agent_runs: 3,
            ..Default::default()
        };

        let inst = RunnerInstance::new_offline(runner_config(), &paths, daemon);
        inst.state
            .set_update_advisory(Some("9.9.9".into()), None)
            .await;
        let info = inst.state.daemon_info().await;

        assert_eq!(info.cloud_url, "https://cloud.example");
        assert!(
            !info.update.unwrap().auto_update_enabled,
            "runner instance must honor daemon.auto_update=false"
        );
    }
}

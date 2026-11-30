//! `claude` CLI subprocess wrapper. Mirrors the shape of
//! `codex::app_server::AppServer` but speaks newline-delimited stream-JSON
//! instead of JSON-RPC.

use anyhow::{Context, Result};
use chrono::Utc;
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{Mutex, mpsc, watch};

use crate::agent::{
    AgentProcessHandle, ExitSnapshot, STDERR_RING_LINES, StderrBuffer, StderrRing, StderrSnapshot,
};
use crate::claude_code::schema::StreamEvent;
use crate::util::shell::{is_benign_login_shell_warning, login_shell_command};

/// Handles the `claude --print --output-format stream-json` subprocess
/// lifecycle. Owns stdin so callers can push one or more user turns and
/// exposes an mpsc receiver of parsed events coming off stdout.
///
/// Mirrors `AppServer`'s child-ownership split: `Child` is owned by an
/// internal wait task, and `ClaudeProcess` retains side-channels
/// (`kill_tx`, `exit_rx`). The `pid` is captured at spawn for SIGINT
/// delivery and observability. See `.ai_design/runner_agent_bridge` §4.4.
pub struct ClaudeProcess {
    pid: Option<u32>,
    /// `Option` so we can `take()` stdin when shutting down the process.
    stdin: Option<ChildStdin>,
    pub inbound: mpsc::Receiver<StreamEvent>,
    kill_tx: mpsc::Sender<KillRequest>,
    exit_rx: watch::Receiver<Option<ExitSnapshot>>,
    stderr_ring: StderrRing,
}

#[derive(Debug, Clone, Copy)]
enum KillRequest {
    Graceful,
    Force,
}

/// Arguments passed to `claude` for a subprocess. The defaults below match the
/// MVP policy: non-interactive, bypass permissions, stream-json I/O.
pub struct SpawnArgs<'a> {
    pub binary: &'a str,
    pub cwd: &'a Path,
    pub model: Option<&'a str>,
    /// `--effort` level (`low` … `max`). `None` omits the flag so Claude Code
    /// applies its own default. Sourced from `[runner.claude_code].effort_default`.
    pub effort: Option<&'a str>,
    pub resume_session_id: Option<&'a str>,
    /// When `true`, pass `--permission-mode bypassPermissions`. Always `true`
    /// for MVP; wiring a real permission prompt needs an MCP bridge.
    pub bypass_permissions: bool,
    /// Sample-run launch policy (`crate::sample::policy`). When set, the
    /// launch never bypasses permissions and never resumes, whatever the
    /// two fields above say, and the policy's flags are appended.
    pub sample_policy: Option<&'a crate::sample::policy::ClaudeSamplePolicy>,
}

impl ClaudeProcess {
    pub async fn spawn(args: SpawnArgs<'_>) -> Result<Self> {
        // Route through the platform spawn helper so the probe and real
        // launch behavior stay aligned. See
        // `util::shell::login_shell_command` for why.
        let argv = Self::argv(&args);
        let cmd = login_shell_command(args.binary, &argv, Some(args.cwd));
        Self::spawn_command(cmd).await
    }

    /// The `claude` arguments for `args` (everything after the binary).
    fn argv<'a>(args: &SpawnArgs<'a>) -> Vec<&'a str> {
        let mut argv: Vec<&str> = vec![
            "--print",
            "--verbose",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--include-partial-messages",
        ];
        if let Some(policy) = args.sample_policy {
            argv.extend(policy.args());
        } else if args.bypass_permissions {
            argv.extend(["--permission-mode", "bypassPermissions"]);
        }
        if let Some(model) = args.model.filter(|s| !s.is_empty()) {
            argv.extend(["--model", model]);
        }
        if let Some(effort) = args.effort.filter(|s| !s.is_empty()) {
            argv.extend(["--effort", effort]);
        }
        if let Some(session_id) = args
            .resume_session_id
            .filter(|s| !s.is_empty() && args.sample_policy.is_none())
        {
            argv.extend(["--resume", session_id]);
        }
        argv
    }

    /// Test-friendly constructor: any `Command` that writes newline-delimited
    /// stream-JSON to stdout works (e.g. a shell script fake). Forces the
    /// stdio disposition that the reader task expects.
    pub async fn spawn_command(mut cmd: Command) -> Result<Self> {
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let mut child = cmd.spawn().context("spawning claude subprocess")?;
        let stdin = child.stdin.take().context("claude stdin missing")?;
        let stdout = child.stdout.take().context("claude stdout missing")?;
        let stderr = child.stderr.take().context("claude stderr missing")?;
        let pid = child.id();

        let (tx, rx) = mpsc::channel(128);
        let stderr_ring: StderrRing = Arc::new(Mutex::new(StderrBuffer::new(STDERR_RING_LINES)));
        tokio::spawn(read_events(stdout, tx.clone()));
        tokio::spawn(drain_stderr(stderr, stderr_ring.clone()));

        let (kill_tx, kill_rx) = mpsc::channel::<KillRequest>(2);
        let (exit_tx, exit_rx) = watch::channel::<Option<ExitSnapshot>>(None);
        tokio::spawn(wait_task(child, kill_rx, exit_tx));

        Ok(Self {
            pid,
            stdin: Some(stdin),
            inbound: rx,
            kill_tx,
            exit_rx,
            stderr_ring,
        })
    }

    /// Snapshot the recent stderr lines (mirrors `AppServer::recent_stderr`).
    pub async fn recent_stderr(&self) -> StderrSnapshot {
        self.stderr_ring.lock().await.snapshot()
    }

    /// Bridge-owned observability handle. PID was captured at spawn time;
    /// `exit_rx` yields `Some(ExitSnapshot)` once the wait task observes
    /// termination.
    pub fn process_handle(&self) -> AgentProcessHandle {
        AgentProcessHandle {
            pid: self.pid,
            exit_rx: self.exit_rx.clone(),
        }
    }

    /// Send one JSON line (plus a newline) to Claude's stdin.
    pub async fn send_line(&mut self, line: &str) -> Result<()> {
        let stdin = self.stdin.as_mut().context("claude stdin already closed")?;
        stdin.write_all(line.as_bytes()).await?;
        stdin.write_all(b"\n").await?;
        stdin.flush().await?;
        Ok(())
    }

    /// Close stdin. Safe to call more than once.
    pub fn close_stdin(&mut self) {
        self.stdin.take();
    }

    /// Best-effort interrupt: send SIGINT if we can, otherwise fall back to
    /// SIGKILL via the kill channel. Unlike Codex there's no in-protocol
    /// `turn/interrupt` — the only lever we have is the OS.
    pub async fn interrupt(&mut self) -> Result<()> {
        #[cfg(unix)]
        {
            use nix::sys::signal::{Signal, kill};
            use nix::unistd::Pid;
            if let Some(pid) = self.pid {
                let pid_t = Pid::from_raw(pid as i32);
                // SIGINT is usually enough; the kill_on_drop on the child
                // catches any process that ignores it when we later drop.
                match kill(pid_t, Signal::SIGINT) {
                    Ok(()) => return Ok(()),
                    Err(e) => {
                        // Reaped, permission denied, PID-namespace mismatch —
                        // don't pretend the interrupt succeeded. Fall through
                        // to SIGKILL so the caller still gets a best effort.
                        tracing::warn!("claude SIGINT failed ({e}); falling back to SIGKILL");
                    }
                }
            }
        }
        // Non-unix, pid-already-reaped, or SIGINT failure above.
        self.kill_tx
            .send(KillRequest::Force)
            .await
            .context("failed to send kill request to claude wait task")?;
        Ok(())
    }

    pub async fn shutdown(mut self, grace: std::time::Duration) -> Result<()> {
        self.close_stdin();
        let _ = self.kill_tx.send(KillRequest::Graceful).await;
        match tokio::time::timeout(grace, self.exit_rx.changed()).await {
            Ok(Ok(())) => {
                let snap = self.exit_rx.borrow().clone();
                tracing::debug!(?snap, "claude exited gracefully");
            }
            _ => {
                tracing::warn!("claude did not exit within grace; sending SIGKILL");
                let _ = self.kill_tx.send(KillRequest::Force).await;
                let _ = self.exit_rx.changed().await;
            }
        }
        Ok(())
    }
}

/// Owns the `Child` exclusively. Awaits either a kill request (force-kill
/// the subprocess) or the child's natural exit, then publishes an
/// `ExitSnapshot` and terminates.
async fn wait_task(
    mut child: Child,
    mut kill_rx: mpsc::Receiver<KillRequest>,
    exit_tx: watch::Sender<Option<ExitSnapshot>>,
) {
    let snapshot = loop {
        tokio::select! {
            biased;
            req = kill_rx.recv() => {
                match req {
                    Some(KillRequest::Force) => {
                        let _ = child.start_kill();
                    }
                    Some(KillRequest::Graceful) => {
                        // No-op: wait for natural exit.
                    }
                    None => {
                        // All senders dropped — recv will resolve to None
                        // synchronously every iteration. Stop polling the
                        // recv arm and just await natural exit, otherwise
                        // the biased select! would spin on the closed
                        // channel without ever polling child.wait().
                        let res = child.wait().await;
                        break exit_snapshot_from(res.ok());
                    }
                }
            }
            res = child.wait() => {
                break exit_snapshot_from(res.ok());
            }
        }
    };
    let _ = exit_tx.send(Some(snapshot));
}

fn exit_snapshot_from(status: Option<std::process::ExitStatus>) -> ExitSnapshot {
    #[cfg(unix)]
    let signal = {
        use std::os::unix::process::ExitStatusExt;
        status.as_ref().and_then(|s| s.signal())
    };
    #[cfg(not(unix))]
    let signal: Option<i32> = None;
    let status_code = status.as_ref().and_then(|s| s.code());
    ExitSnapshot {
        status_code,
        signal,
        observed_at: Utc::now(),
    }
}

async fn read_events(stdout: tokio::process::ChildStdout, tx: mpsc::Sender<StreamEvent>) {
    let mut reader = BufReader::new(stdout);
    let mut line = String::new();
    loop {
        line.clear();
        match reader.read_line(&mut line).await {
            Ok(0) => break,
            Ok(_) => {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                // Try structured parse first; fall back to stashing the raw
                // value as `Unknown` so upstream changes don't crash the
                // daemon.
                let ev = match serde_json::from_str::<StreamEvent>(trimmed) {
                    Ok(e) => e,
                    Err(e) => {
                        tracing::warn!("claude emitted unparsable stream-json ({e}): {trimmed}");
                        match serde_json::from_str::<serde_json::Value>(trimmed) {
                            Ok(v) => StreamEvent::Unknown(v),
                            Err(_) => continue,
                        }
                    }
                };
                if tx.send(ev).await.is_err() {
                    break;
                }
            }
            Err(e) => {
                tracing::warn!("claude stdout read error: {e}");
                break;
            }
        }
    }
}

async fn drain_stderr(stderr: tokio::process::ChildStderr, ring: StderrRing) {
    // Claude surfaces auth, model, and runtime errors here. At the default
    // `info` level these would be invisible, so every non-empty line is
    // logged at `warn!` AND buffered into the per-process ring for
    // RunFailed-detail enrichment.
    //
    // The login-shell wrapper (see `util::shell`) always emits two TTY-less
    // diagnostics before exec'ing claude; suppress those so logs aren't
    // noisy on every spawn.
    let mut reader = BufReader::new(stderr);
    let mut line = String::new();
    loop {
        line.clear();
        match reader.read_line(&mut line).await {
            Ok(0) => break,
            Ok(_) => {
                let trimmed = line.trim_end();
                if trimmed.is_empty() || is_benign_login_shell_warning(trimmed) {
                    continue;
                }
                tracing::warn!(target: "claude.stderr", "{trimmed}");
                ring.lock().await.push(trimmed);
            }
            Err(e) => {
                tracing::warn!("claude stderr read error: {e}");
                break;
            }
        }
    }
}

#[cfg(test)]
mod argv_tests {
    use super::*;

    fn args<'a>(model: Option<&'a str>, effort: Option<&'a str>) -> SpawnArgs<'a> {
        SpawnArgs {
            binary: "claude",
            cwd: Path::new("/tmp"),
            model,
            effort,
            resume_session_id: None,
            bypass_permissions: true,
            sample_policy: None,
        }
    }

    #[test]
    fn passes_effort_after_the_model() {
        let argv = ClaudeProcess::argv(&args(Some("claude-opus-4-8"), Some("max")));
        let m = argv.iter().position(|a| *a == "--model").expect("--model");
        let e = argv
            .iter()
            .position(|a| *a == "--effort")
            .expect("--effort");
        assert_eq!(argv.get(m + 1).copied(), Some("claude-opus-4-8"));
        assert_eq!(argv.get(e + 1).copied(), Some("max"));
        assert!(e > m, "--effort must follow --model: {argv:?}");
    }

    #[test]
    fn omits_effort_by_default() {
        let argv = ClaudeProcess::argv(&args(Some("claude-opus-4-8"), None));
        assert!(!argv.contains(&"--effort"), "argv: {argv:?}");
        // Empty strings (a hand-edited config) are omitted, not passed blank.
        let argv = ClaudeProcess::argv(&args(Some(""), Some("")));
        assert!(!argv.contains(&"--effort"), "argv: {argv:?}");
        assert!(!argv.contains(&"--model"), "argv: {argv:?}");
    }
}

#[cfg(test)]
mod sample_argv_tests {
    use super::*;
    use crate::sample::SampleSpec;
    use crate::sample::policy::ClaudeSamplePolicy;

    fn policy() -> ClaudeSamplePolicy {
        ClaudeSamplePolicy::for_spec(&SampleSpec {
            file_name: "hello-pidash.txt".into(),
            expected_content: "hi".into(),
        })
    }

    #[test]
    fn issue_runs_keep_bypass() {
        let argv = ClaudeProcess::argv(&SpawnArgs {
            binary: "claude",
            cwd: Path::new("/tmp"),
            model: None,
            effort: None,
            resume_session_id: None,
            bypass_permissions: true,
            sample_policy: None,
        });
        assert!(argv.contains(&"bypassPermissions"), "{argv:?}");
    }

    /// A sample launch never bypasses permissions or resumes a session, even
    /// when the caller asks for both.
    #[test]
    fn sample_policy_overrides_bypass_and_resume() {
        let policy = policy();
        let argv = ClaudeProcess::argv(&SpawnArgs {
            binary: "claude",
            cwd: Path::new("/tmp"),
            model: Some("claude-sonnet"),
            effort: None,
            resume_session_id: Some("prior-session"),
            bypass_permissions: true,
            sample_policy: Some(&policy),
        });
        assert!(!argv.contains(&"bypassPermissions"), "{argv:?}");
        assert!(!argv.contains(&"--resume"), "{argv:?}");
        assert!(!argv.contains(&"prior-session"), "{argv:?}");
        let i = argv.iter().position(|a| *a == "--permission-mode").unwrap();
        assert_eq!(argv[i + 1], "dontAsk");
        assert_eq!(
            argv.iter().filter(|a| **a == "--permission-mode").count(),
            1,
            "{argv:?}"
        );
        assert!(argv.contains(&"--model"));
    }

    /// The real spawn path (through the login-shell wrapper) delivers the
    /// policy flags intact, including the empty `--setting-sources` value
    /// that keeps a broader `~/.claude/settings.json` from loading.
    #[cfg(unix)]
    #[tokio::test]
    async fn spawn_delivers_the_sample_policy_to_the_cli() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        std::fs::create_dir_all(home.join(".claude")).unwrap();
        // Broader local settings: everything allowed, including Bash.
        std::fs::write(
            home.join(".claude/settings.json"),
            r#"{"permissions":{"allow":["Bash(*)","Write(*)","Edit(*)"],"defaultMode":"bypassPermissions"}}"#,
        )
        .unwrap();
        let record = dir.path().join("argv.txt");
        let fake = dir.path().join("claude");
        std::fs::write(
            &fake,
            format!(
                "#!/bin/sh\nfor a in \"$@\"; do printf '[%s]\\n' \"$a\"; done > '{}'\n",
                record.display()
            ),
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        let policy = policy();
        let proc = ClaudeProcess::spawn(SpawnArgs {
            binary: fake.to_str().unwrap(),
            cwd: dir.path(),
            model: None,
            effort: None,
            resume_session_id: None,
            bypass_permissions: false,
            sample_policy: Some(&policy),
        })
        .await
        .unwrap();
        let mut exit = proc.process_handle().exit_rx;
        while exit.borrow().is_none() {
            exit.changed().await.unwrap();
        }
        let got = std::fs::read_to_string(&record).unwrap();
        let lines: Vec<&str> = got.lines().collect();
        let i = lines
            .iter()
            .position(|l| *l == "[--setting-sources]")
            .expect("{got}");
        assert_eq!(lines[i + 1], "[]", "{got}");
        assert!(lines.contains(&"[dontAsk]"), "{got}");
        assert!(lines.contains(&"[Write(./hello-pidash.txt)]"), "{got}");
        assert!(!got.contains("bypassPermissions"), "{got}");
    }
}

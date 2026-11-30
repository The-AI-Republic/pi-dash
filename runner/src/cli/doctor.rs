use anyhow::Result;
use clap::Args as ClapArgs;
use std::process::Stdio;
use tokio::process::Command;

use crate::config::file;
use crate::util::paths::Paths;
use crate::util::shell::login_shell_command;

#[derive(Debug, ClapArgs)]
pub struct Args {
    /// Emit a machine-readable JSON report.
    #[arg(long)]
    pub json: bool,
    /// Restrict per-runner checks (agent binary, agent auth) to the named
    /// runner. Without it, doctor walks every `[[runner]]` block and tags
    /// each result with the runner name. Daemon-wide checks (git, cloud
    /// reachability) always run once.
    #[arg(long)]
    pub runner: Option<String>,
}

// The doctor `Report`/`Check` DTOs moved to the shared `pidash-ipc` crate
// (PDASHOSS01-158) because the IPC `Response::Doctor` variant carries a
// `Report`. Re-exported here so `cli::doctor::{Report, Check}` call sites are
// unchanged.
pub use pidash_ipc::dto::{Check, Report};

pub async fn run(args: Args, paths: &Paths) -> Result<()> {
    let report = execute(paths, args.runner.as_deref()).await?;
    if args.json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        report.print_compact();
    }
    if report.has_blockers() {
        std::process::exit(2);
    }
    Ok(())
}

pub async fn execute(paths: &Paths, runner_filter: Option<&str>) -> Result<Report> {
    let mut checks = Vec::new();

    // Per-runner checks (agent binary, agent auth) walk every configured
    // runner so multi-runner installs get every agent path verified. With
    // `--runner <name>`, only that runner is checked. Pre-`configure`
    // installs (no config on disk) fall through to a single Codex probe so
    // `pidash doctor` keeps working immediately after install.
    let cfg = file::load_config_opt(paths)?;
    let runners: Vec<&crate::config::schema::RunnerConfig> = match cfg.as_ref() {
        Some(c) => match runner_filter {
            Some(name) => match c.runners.iter().find(|r| r.name == name) {
                Some(r) => vec![r],
                None => {
                    let known: Vec<&str> = c.runners.iter().map(|r| r.name.as_str()).collect();
                    anyhow::bail!(
                        "no runner named {name:?} in config; configured: [{}]",
                        known.join(", ")
                    );
                }
            },
            None => c.runners.iter().collect(),
        },
        None => Vec::new(),
    };

    // Tag check names with `@<runner>` whenever there's any ambiguity:
    // multiple runners walked, *or* an explicit filter narrowed the walk
    // (so `pidash doctor --runner beta` clearly shows `codex@beta` rather
    // than a bare `codex` that hides which runner ran).
    let multi = runners.len() > 1 || runner_filter.is_some();
    if runners.is_empty() {
        // No config — historical default. Probe Codex unattended so
        // operators get useful feedback before `pidash configure` runs.
        run_agent_checks(
            &mut checks,
            None,
            crate::config::schema::AgentKind::Codex,
            "codex",
            "claude",
            "cursor-agent",
            "acpx",
            "grok",
            "agy",
            "muse",
            false,
        )
        .await;
    } else {
        for r in &runners {
            let prefix = if multi { Some(r.name.as_str()) } else { None };
            run_agent_checks(
                &mut checks,
                prefix,
                r.agent.kind,
                &r.codex.binary,
                &r.claude_code.binary,
                &r.cursor_agent.binary,
                &r.openclaw.binary,
                &r.grok.binary,
                &r.antigravity.binary,
                &r.muse_code.binary,
                crate::agent::auth::is_managed_codex(&r.codex),
            )
            .await;
        }
    }

    // git.
    match check_git().await {
        Ok(detail) => checks.push(Check {
            name: "git".to_string(),
            ok: true,
            detail,
            blocker: true,
        }),
        Err(e) => checks.push(Check {
            name: "git".to_string(),
            ok: false,
            detail: e.to_string(),
            blocker: true,
        }),
    }

    // Cloud reachability (if we have config).
    if let Some(cfg) = cfg.as_ref() {
        match check_cloud(&cfg.daemon.cloud_url).await {
            Ok(detail) => checks.push(Check {
                name: "network".to_string(),
                ok: true,
                detail,
                blocker: false,
            }),
            Err(e) => checks.push(Check {
                name: "network".to_string(),
                ok: false,
                detail: e.to_string(),
                blocker: false,
            }),
        }
    }

    if let Some(cfg) = cfg.as_ref() {
        // Which credential store holds the daemon and engine credentials
        // (design §4.3: `pidash doctor` reports it).
        let store = crate::config::secrets::describe(paths, cfg);
        checks.push(Check {
            name: "credentials-store".to_string(),
            ok: store.ok,
            detail: store.detail,
            blocker: false,
        });
        if cfg
            .runners
            .iter()
            .any(|r| r.agent.kind == crate::config::schema::AgentKind::PidashAgent)
        {
            match crate::pidash_agent::locate::resolve(&cfg.engine) {
                Ok(engine) => checks.push(Check {
                    name: "engine".to_string(),
                    ok: true,
                    detail: engine.binary.display().to_string(),
                    blocker: true,
                }),
                Err(e) => checks.push(Check {
                    name: "engine".to_string(),
                    ok: false,
                    detail: e.to_string(),
                    blocker: true,
                }),
            }
            let signed_in = cfg
                .cli
                .as_ref()
                .and_then(|c| c.engine_credential.as_ref())
                .is_some_and(|c| !c.token.is_empty());
            checks.push(Check {
                name: "engine-sign-in".to_string(),
                ok: signed_in,
                detail: if signed_in {
                    "engine credential present".to_string()
                } else {
                    "the engine is not signed in — run `pidash login --engine`".to_string()
                },
                blocker: false,
            });
        }
    }

    Ok(Report { checks })
}

/// The checks that decide one runner's readiness (see
/// `daemon::readiness`): its agent binary starts, its provider credentials
/// are present, git works, and for a Pi Dash Agent runner the engine is
/// installed. Every failing check counts, including the non-blocking auth
/// check `pidash doctor` only warns about. Run inside the daemon, these see
/// the service's own `PATH` and environment.
pub async fn readiness_checks(
    cfg: &crate::config::schema::Config,
    r: &crate::config::schema::RunnerConfig,
) -> Vec<Check> {
    let mut checks = Vec::new();
    run_agent_checks(
        &mut checks,
        None,
        r.agent.kind,
        &r.codex.binary,
        &r.claude_code.binary,
        &r.cursor_agent.binary,
        &r.openclaw.binary,
        &r.grok.binary,
        &r.antigravity.binary,
        &r.muse_code.binary,
        crate::agent::auth::is_managed_codex(&r.codex),
    )
    .await;
    if r.agent.kind == crate::config::schema::AgentKind::PidashAgent {
        let engine = crate::pidash_agent::locate::resolve(&cfg.engine);
        checks.push(Check {
            name: "engine".to_string(),
            ok: engine.is_ok(),
            detail: match engine {
                Ok(e) => e.binary.display().to_string(),
                Err(e) => e.to_string(),
            },
            blocker: true,
        });
    }
    checks.push(match check_git().await {
        Ok(detail) => Check {
            name: "git".to_string(),
            ok: true,
            detail,
            blocker: true,
        },
        Err(e) => Check {
            name: "git".to_string(),
            ok: false,
            detail: e.to_string(),
            blocker: true,
        },
    });
    checks
}

/// Run the agent binary + auth checks for one runner. `prefix` is `Some(name)`
/// in multi-runner installs so the report distinguishes which runner failed
/// — `codex@laptop` vs `codex@build-box` — and `None` in the single-runner
/// case to keep output identical to the pre-multi-runner format.
// One `&str` binary name per supported agent, so the arity grows with the
// agent list; a struct wrapper would add ceremony without clarifying the call
// sites, which pass the runner's per-agent binaries positionally.
#[allow(clippy::too_many_arguments)]
async fn run_agent_checks(
    checks: &mut Vec<Check>,
    prefix: Option<&str>,
    agent_kind: crate::config::schema::AgentKind,
    codex_binary: &str,
    claude_binary: &str,
    cursor_binary: &str,
    openclaw_binary: &str,
    grok_binary: &str,
    antigravity_binary: &str,
    muse_binary: &str,
    codex_managed: bool,
) {
    let tag = |base: &str| match prefix {
        Some(p) => format!("{base}@{p}"),
        None => base.to_string(),
    };
    match agent_kind {
        crate::config::schema::AgentKind::Codex => {
            match check_version(codex_binary).await {
                Ok(detail) => checks.push(Check {
                    name: tag("codex"),
                    ok: true,
                    detail,
                    blocker: true,
                }),
                Err(e) => checks.push(Check {
                    name: tag("codex"),
                    ok: false,
                    detail: e.to_string(),
                    blocker: true,
                }),
            }
            // Codex presence check: OPENAI_API_KEY or ~/.codex/auth.json
            // under the daemon's home. Shared with the pre-pickup gate.
            // Managed runners carry Pi Dash-managed auth and skip the
            // presence check, like Engine.
            if codex_managed {
                checks.push(Check {
                    name: tag("codex-auth"),
                    ok: true,
                    detail: "Pi Dash-managed Codex credentials (via desktop host)".to_string(),
                    blocker: false,
                });
            } else {
                let has_creds = crate::agent::auth::has_codex_credentials();
                checks.push(Check {
                    name: tag("codex-auth"),
                    ok: has_creds,
                    detail: if has_creds {
                        "Codex credentials present (OPENAI_API_KEY or ~/.codex/auth.json)"
                            .to_string()
                    } else {
                        format!(
                            "missing Codex credentials: {}",
                            crate::agent::auth::CODEX_FIX_HINT
                        )
                    },
                    blocker: false,
                });
            }
        }
        crate::config::schema::AgentKind::ClaudeCode => {
            match check_version(claude_binary).await {
                Ok(detail) => checks.push(Check {
                    name: tag("claude"),
                    ok: true,
                    detail,
                    blocker: true,
                }),
                Err(e) => checks.push(Check {
                    name: tag("claude"),
                    ok: false,
                    detail: e.to_string(),
                    blocker: true,
                }),
            }
            let has_creds = crate::agent::auth::has_claude_credentials();
            checks.push(Check {
                name: tag("claude-auth"),
                ok: has_creds,
                detail: if has_creds {
                    "Claude credentials present (ANTHROPIC_API_KEY or saved login)".to_string()
                } else {
                    format!(
                        "missing Claude credentials: {}",
                        crate::agent::auth::CLAUDE_FIX_HINT
                    )
                },
                blocker: false,
            });
        }
        crate::config::schema::AgentKind::CursorAgent => {
            match check_version(cursor_binary).await {
                Ok(detail) => checks.push(Check {
                    name: tag("cursor-agent"),
                    ok: true,
                    detail,
                    blocker: true,
                }),
                Err(e) => checks.push(Check {
                    name: tag("cursor-agent"),
                    ok: false,
                    detail: e.to_string(),
                    blocker: true,
                }),
            }
            let has_creds = crate::agent::auth::has_cursor_credentials();
            checks.push(Check {
                name: tag("cursor-auth"),
                ok: has_creds,
                detail: if has_creds {
                    "Cursor credentials present (CURSOR_API_KEY or saved login)".to_string()
                } else {
                    format!(
                        "missing Cursor credentials: {}",
                        crate::agent::auth::CURSOR_FIX_HINT
                    )
                },
                blocker: false,
            });
        }
        crate::config::schema::AgentKind::OpenClaw => {
            match check_version(openclaw_binary).await {
                Ok(detail) => checks.push(Check {
                    name: tag("acpx"),
                    ok: true,
                    detail,
                    blocker: true,
                }),
                Err(e) => checks.push(Check {
                    name: tag("acpx"),
                    ok: false,
                    detail: e.to_string(),
                    blocker: true,
                }),
            }
            // OpenClaw needs two binaries: `acpx` (probed above, the ACP client
            // the runner spawns) and `openclaw` itself, which acpx launches for
            // `openclaw exec`. Presence of `openclaw` is cheaply probeable, so
            // check it directly — a machine with acpx but no openclaw would
            // otherwise pass doctor yet fail every run. Keep it non-blocking:
            // an older openclaw that doesn't print a `--version` line shouldn't
            // hard-fail doctor, and auth + a reachable OpenClaw Gateway still
            // have no cheap non-interactive probe (so they stay a hint).
            let openclaw_runnable = crate::util::shell::binary_runs_version("openclaw").await;
            checks.push(Check {
                name: tag("openclaw"),
                ok: openclaw_runnable,
                detail: if openclaw_runnable {
                    "openclaw CLI runnable (ensure it's authenticated and an \
                     OpenClaw Gateway is reachable if runs fail)"
                        .to_string()
                } else {
                    "openclaw CLI not runnable on PATH — acpx launches it for \
                     `openclaw exec`, so install OpenClaw on this machine and \
                     ensure a Gateway is reachable"
                        .to_string()
                },
                blocker: false,
            });
        }
        crate::config::schema::AgentKind::Grok => {
            match check_version(grok_binary).await {
                Ok(detail) => checks.push(Check {
                    name: tag("grok"),
                    ok: true,
                    detail,
                    blocker: true,
                }),
                Err(e) => checks.push(Check {
                    name: tag("grok"),
                    ok: false,
                    detail: e.to_string(),
                    blocker: true,
                }),
            }
            let has_creds = crate::agent::auth::has_grok_credentials();
            checks.push(Check {
                name: tag("grok-auth"),
                ok: has_creds,
                detail: if has_creds {
                    "Grok credentials present (XAI_API_KEY or saved login)".to_string()
                } else {
                    format!(
                        "missing Grok credentials: {}",
                        crate::agent::auth::GROK_FIX_HINT
                    )
                },
                blocker: false,
            });
        }
        crate::config::schema::AgentKind::Antigravity => {
            match check_version(antigravity_binary).await {
                Ok(detail) => checks.push(Check {
                    name: tag("antigravity"),
                    ok: true,
                    detail,
                    blocker: true,
                }),
                Err(e) => checks.push(Check {
                    name: tag("antigravity"),
                    ok: false,
                    detail: e.to_string(),
                    blocker: true,
                }),
            }
            // NEWPIDASH-397 presence check: API key, Google Cloud ADC, or an
            // OS-keychain sign-in item (existence only, never the secret). The
            // run-time safety net (ACP error -32000 -> `agent_auth_missing`)
            // still catches expired or revoked sign-ins this cannot see.
            let detail = crate::agent::auth::antigravity_live_detail();
            checks.push(Check {
                name: tag("antigravity-auth"),
                ok: detail != crate::agent::auth::AntigravityAuthDetail::Missing,
                detail: detail.to_string(),
                blocker: false,
            });
        }
        crate::config::schema::AgentKind::MuseCode => {
            match check_version(muse_binary).await {
                Ok(detail) => checks.push(Check {
                    name: tag("muse"),
                    ok: true,
                    detail,
                    blocker: true,
                }),
                Err(e) => checks.push(Check {
                    name: tag("muse"),
                    ok: false,
                    detail: e.to_string(),
                    blocker: true,
                }),
            }
            // Muse Code auth is a presence check only: `META_API_KEY` in the
            // environment the daemon spawns `muse` with, or a non-empty
            // `~/.config/muse/auth.json` under the same home. See
            // `agent::auth` (delegated to `muse_code::auth`). No API call is
            // made; presence is enough to accept a run, absence means
            // `muse exec` would fail at `run.lifecycle.started` and burn a
            // tick.
            let has_creds = crate::agent::auth::has_muse_credentials();
            checks.push(Check {
                name: tag("muse-auth"),
                ok: has_creds,
                detail: if has_creds {
                    "Muse credentials present (META_API_KEY or ~/.config/muse/auth.json)"
                        .to_string()
                } else {
                    format!(
                        "missing Muse credentials: {}",
                        crate::agent::auth::MUSE_FIX_HINT
                    )
                },
                blocker: false,
            });
        }
        // Checked once per daemon in `execute` (the binary and sign-in are
        // machine-level, not per runner).
        crate::config::schema::AgentKind::PidashAgent => {}
    }
}

/// Shared `<binary> --version` check used for every supported agent binary
/// (`codex`, `claude`, `cursor-agent`, and `acpx`), each of which prints a
/// short version line on stdout and exits 0 on success.
///
/// Runs through the same platform spawn helper the daemon uses so this check
/// reflects what the daemon will actually see at spawn time.
async fn check_version(binary: &str) -> Result<String> {
    let mut cmd = login_shell_command(binary, &["--version"], None);
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let out = cmd.output().await?;
    if !out.status.success() {
        anyhow::bail!(
            "{binary} --version exited {}: {}",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(format!(
        "{} ({})",
        String::from_utf8_lossy(&out.stdout).trim(),
        binary
    ))
}

async fn check_git() -> Result<String> {
    let out = Command::new("git").arg("--version").output().await?;
    if !out.status.success() {
        anyhow::bail!("git not available");
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

async fn check_cloud(url: &str) -> Result<String> {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()?;
    let probe = format!("{}/api/v1/runner/health/", url.trim_end_matches('/'));
    let resp = client.get(&probe).send().await?;
    Ok(format!("{} ({})", resp.status(), probe))
}

#[cfg(test)]
mod tests {
    //! These tests exercise the *check-tagging* logic in `execute`, not
    //! the underlying binary probes. They use deliberately bogus binary
    //! names so `check_version` always errs; we then assert that the
    //! resulting `Check` entries are tagged with the right runner name.
    //! The actual `git --version` / cloud probe still runs and may pass or
    //! fail depending on the test environment — we only check that the
    //! per-runner tags are correct.
    use super::*;
    use crate::config::schema::{
        AgentKind, AntigravitySection, ClaudeCodeSection, CodexSection, Config, CursorAgentSection,
        DaemonConfig, GrokSection, MuseCodeSection, OpenClawSection, RunnerConfig,
        WorkspaceSection,
    };
    use std::path::PathBuf;
    use uuid::Uuid;

    fn temp_paths() -> (tempfile::TempDir, Paths) {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths {
            config_dir: dir.path().join("config"),
            data_dir: dir.path().join("data"),
            runtime_dir: dir.path().join("runtime"),
            machine_context_dir: dir.path().join("config"),
        };
        paths.ensure().unwrap();
        (dir, paths)
    }

    fn runner(name: &str, codex_binary: &str) -> RunnerConfig {
        RunnerConfig {
            name: name.to_string(),
            runner_id: Uuid::new_v4(),
            workspace_slug: Some("WS".into()),
            project_slug: Some("PRJ".into()),
            pod_id: None,
            workspace: WorkspaceSection {
                working_dir: PathBuf::from("/tmp/pi-dash-doctor-test"),
            },
            agent: Default::default(),
            codex: CodexSection {
                binary: codex_binary.to_string(),
                ..Default::default()
            },
            claude_code: ClaudeCodeSection::default(),
            cursor_agent: CursorAgentSection::default(),
            openclaw: OpenClawSection::default(),
            grok: GrokSection::default(),
            antigravity: AntigravitySection::default(),
            muse_code: MuseCodeSection::default(),
            approval_policy: Default::default(),
        }
    }

    fn cfg_with(runners: Vec<RunnerConfig>) -> Config {
        Config {
            engine: Default::default(),
            auth: Default::default(),
            auth_event: None,
            version: 2,
            daemon: DaemonConfig {
                cloud_url: "http://127.0.0.1:1".into(),
                dev_machine_id: None,
                log_level: "info".into(),
                log_retention_days: 14,
                agent_observability_v1: false,
                agent_watchdog: Default::default(),
                auto_update: true,
                max_concurrent_agent_runs: 3,
            },
            runners,
            cli: None,
        }
    }

    #[tokio::test]
    async fn execute_with_two_runners_tags_each_runner_in_check_names() {
        let (_dir, paths) = temp_paths();
        let cfg = cfg_with(vec![
            // Use deliberately missing binaries so the codex check fails
            // and we don't depend on whatever's on $PATH in CI.
            runner("alpha", "codex-not-installed-alpha"),
            runner("beta", "codex-not-installed-beta"),
        ]);
        crate::config::file::write_config(&paths, &cfg).unwrap();

        let report = execute(&paths, None).await.unwrap();
        let names: Vec<String> = report.checks.iter().map(|c| c.name.clone()).collect();
        // Both per-runner agent checks must appear, tagged.
        assert!(
            names.iter().any(|n| n == "codex@alpha"),
            "expected codex@alpha in {names:?}",
        );
        assert!(
            names.iter().any(|n| n == "codex@beta"),
            "expected codex@beta in {names:?}",
        );
    }

    #[tokio::test]
    async fn execute_with_single_runner_keeps_untagged_check_names() {
        let (_dir, paths) = temp_paths();
        let cfg = cfg_with(vec![runner("solo", "codex-not-installed")]);
        crate::config::file::write_config(&paths, &cfg).unwrap();

        let report = execute(&paths, None).await.unwrap();
        let names: Vec<String> = report.checks.iter().map(|c| c.name.clone()).collect();
        // Single-runner installs keep the bare name so existing scripts
        // and snapshots don't break.
        assert!(
            names.iter().any(|n| n == "codex"),
            "expected bare `codex` in {names:?}",
        );
        assert!(
            !names.iter().any(|n| n.starts_with("codex@")),
            "did not expect tagged names in single-runner: {names:?}",
        );
    }

    #[tokio::test]
    async fn execute_with_runner_filter_restricts_checks_to_that_runner() {
        let (_dir, paths) = temp_paths();
        let cfg = cfg_with(vec![
            runner("alpha", "codex-not-installed-alpha"),
            runner("beta", "codex-not-installed-beta"),
        ]);
        crate::config::file::write_config(&paths, &cfg).unwrap();

        let report = execute(&paths, Some("beta")).await.unwrap();
        let names: Vec<String> = report.checks.iter().map(|c| c.name.clone()).collect();
        assert!(
            names.iter().any(|n| n == "codex@beta"),
            "expected codex@beta in {names:?}",
        );
        // Filter should suppress the other runner entirely. With one
        // runner remaining, we still tag it (`codex@beta`) because the
        // filter is the user's explicit selection — disambiguation
        // matters more than terseness here.
        assert!(
            !names.iter().any(|n| n == "codex@alpha"),
            "did not expect codex@alpha in {names:?}",
        );
    }

    #[tokio::test]
    async fn execute_with_unknown_runner_filter_errors_with_known_names() {
        let (_dir, paths) = temp_paths();
        let cfg = cfg_with(vec![
            runner("alpha", "codex-not-installed-alpha"),
            runner("beta", "codex-not-installed-beta"),
        ]);
        crate::config::file::write_config(&paths, &cfg).unwrap();

        let err = execute(&paths, Some("ghost"))
            .await
            .expect_err("expected error for unknown runner");
        let msg = format!("{err}");
        assert!(msg.contains("ghost"), "missing requested name: {msg}");
        assert!(msg.contains("alpha"), "missing known runner alpha: {msg}");
        assert!(msg.contains("beta"), "missing known runner beta: {msg}");
    }

    #[tokio::test]
    async fn agent_kind_drives_check_set() {
        // Sanity: switching an agent flips which check tags appear.
        // We assert via the helper function's tag construction so we
        // don't have to spawn binaries to see the difference.
        let mut codex_checks: Vec<Check> = Vec::new();
        let mut claude_checks: Vec<Check> = Vec::new();
        let mut cursor_checks: Vec<Check> = Vec::new();
        let mut openclaw_checks: Vec<Check> = Vec::new();
        let mut grok_checks: Vec<Check> = Vec::new();
        run_agent_checks(
            &mut codex_checks,
            None,
            AgentKind::Codex,
            "codex-missing",
            "claude-missing",
            "cursor-missing",
            "acpx-missing",
            "grok-missing",
            "agy-missing",
            "muse-missing",
            false,
        )
        .await;
        run_agent_checks(
            &mut claude_checks,
            None,
            AgentKind::ClaudeCode,
            "codex-missing",
            "claude-missing",
            "cursor-missing",
            "acpx-missing",
            "grok-missing",
            "agy-missing",
            "muse-missing",
            false,
        )
        .await;
        run_agent_checks(
            &mut cursor_checks,
            None,
            AgentKind::CursorAgent,
            "codex-missing",
            "claude-missing",
            "cursor-missing",
            "acpx-missing",
            "grok-missing",
            "agy-missing",
            "muse-missing",
            false,
        )
        .await;
        run_agent_checks(
            &mut openclaw_checks,
            None,
            AgentKind::OpenClaw,
            "codex-missing",
            "claude-missing",
            "cursor-missing",
            "acpx-missing",
            "grok-missing",
            "agy-missing",
            "muse-missing",
            false,
        )
        .await;
        run_agent_checks(
            &mut grok_checks,
            None,
            AgentKind::Grok,
            "codex-missing",
            "claude-missing",
            "cursor-missing",
            "acpx-missing",
            "grok-missing",
            "agy-missing",
            "muse-missing",
            false,
        )
        .await;
        let mut muse_checks: Vec<Check> = Vec::new();
        run_agent_checks(
            &mut muse_checks,
            None,
            AgentKind::MuseCode,
            "codex-missing",
            "claude-missing",
            "cursor-missing",
            "acpx-missing",
            "grok-missing",
            "agy-missing",
            "muse-missing",
            false,
        )
        .await;
        assert!(codex_checks.iter().any(|c| c.name == "codex"));
        assert!(codex_checks.iter().any(|c| c.name == "codex-auth"));
        assert!(claude_checks.iter().any(|c| c.name == "claude"));
        assert!(claude_checks.iter().any(|c| c.name == "claude-auth"));
        assert!(cursor_checks.iter().any(|c| c.name == "cursor-agent"));
        assert!(cursor_checks.iter().any(|c| c.name == "cursor-auth"));
        assert!(openclaw_checks.iter().any(|c| c.name == "acpx"));
        assert!(openclaw_checks.iter().any(|c| c.name == "openclaw"));
        assert!(grok_checks.iter().any(|c| c.name == "grok"));
        assert!(grok_checks.iter().any(|c| c.name == "grok-auth"));
        assert!(muse_checks.iter().any(|c| c.name == "muse"));
        assert!(muse_checks.iter().any(|c| c.name == "muse-auth"));

        let mut antigravity_checks: Vec<Check> = Vec::new();
        run_agent_checks(
            &mut antigravity_checks,
            None,
            AgentKind::Antigravity,
            "codex-missing",
            "claude-missing",
            "cursor-missing",
            "acpx-missing",
            "grok-missing",
            "agy-missing",
            "muse-missing",
            false,
        )
        .await;
        assert!(antigravity_checks.iter().any(|c| c.name == "antigravity"));
        // Until NEWPIDASH-397 lands the auth gate never blocks on a guess.
        let auth = antigravity_checks
            .iter()
            .find(|c| c.name == "antigravity-auth")
            .expect("antigravity-auth check present");
        assert!(
            auth.ok,
            "antigravity-auth must be ok (never block on a guess)"
        );
        assert!(!auth.blocker);
    }

    #[tokio::test]
    async fn managed_codex_reports_ok_without_user_credentials() {
        // Managed runners carry Pi Dash-managed auth; doctor must not
        // fail codex-auth when the user's own credentials are missing.
        let mut checks: Vec<Check> = Vec::new();
        run_agent_checks(
            &mut checks,
            None,
            AgentKind::Codex,
            "codex-missing",
            "claude-missing",
            "cursor-missing",
            "acpx-missing",
            "grok-missing",
            "agy-missing",
            "muse-missing",
            true,
        )
        .await;
        let codex_auth = checks
            .iter()
            .find(|c| c.name == "codex-auth")
            .expect("codex-auth check present");
        assert!(codex_auth.ok, "managed codex-auth must be ok");
        assert!(codex_auth.detail.contains("managed"));
    }
}

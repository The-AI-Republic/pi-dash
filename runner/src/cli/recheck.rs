//! `pidash recheck [<runner>]` — check readiness again, inside the service.
//!
//! The daemon runs the checks itself, so they see the installed service's
//! `PATH`, home directory and environment, not this shell's. Use it after
//! fixing `PATH` or a provider sign-in: the runner keeps its enrollment and
//! becomes ready as soon as the checks pass. Exits 2 when a runner is not
//! ready.

use anyhow::{Context, Result};
use clap::Args as ClapArgs;

use crate::ipc::client::Client;
use crate::ipc::protocol::{Request, Response};
use crate::util::paths::Paths;
use opendash_ipc::dto::RunnerReadiness;

#[derive(Debug, ClapArgs)]
pub struct Args {
    /// Runner to recheck. Omit to recheck every runner.
    pub runner: Option<String>,
    /// Emit a machine-readable JSON report.
    #[arg(long)]
    pub json: bool,
}

pub async fn run(args: Args, paths: &Paths) -> Result<()> {
    let socket = paths.ipc_socket_path();
    let mut client = Client::connect(&socket).await.with_context(|| {
        format!(
            "connecting to the daemon at {socket:?}; is it running? Readiness is checked by the \
             service, so start it with `opendash start` first."
        )
    })?;
    let req = Request::ReadinessRecheck {
        runner: args.runner.clone(),
    };
    let entries = match client.call(req).await? {
        Response::Readiness(entries) => entries,
        Response::Error(err) if err.code == 400 => anyhow::bail!(
            "the running daemon is too old for `opendash recheck`; `opendash restart` loads the \
             new version."
        ),
        Response::Error(err) => anyhow::bail!("daemon rejected recheck: {}", err.message),
        other => anyhow::bail!("unexpected daemon response: {other:?}"),
    };
    if args.json {
        println!("{}", serde_json::to_string_pretty(&entries)?);
    } else {
        print!("{}", render(&entries));
    }
    if entries.iter().any(|e| !e.readiness.is_ready()) {
        std::process::exit(2);
    }
    Ok(())
}

fn render(entries: &[RunnerReadiness]) -> String {
    let mut out = String::new();
    if entries.is_empty() {
        out.push_str("no runners configured.\n");
    }
    for e in entries {
        out.push_str(&format!("  {} — {}\n", e.name, e.readiness.summary()));
        for p in &e.readiness.problems {
            out.push_str(&format!("    ✗ {}: {}\n", p.name, p.detail));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use opendash_ipc::dto::{Check, ReadinessReport, ReadinessState};

    #[test]
    fn render_lists_each_problem_with_its_fix() {
        let entries = vec![
            RunnerReadiness {
                name: "laptop".into(),
                readiness: ReadinessReport {
                    state: ReadinessState::Unready,
                    checked_at: None,
                    reason: None,
                    problems: vec![Check {
                        name: "claude".into(),
                        ok: false,
                        detail: "claude: command not found".into(),
                        blocker: true,
                    }],
                },
            },
            RunnerReadiness {
                name: "box".into(),
                readiness: ReadinessReport {
                    state: ReadinessState::Ready,
                    checked_at: None,
                    reason: None,
                    problems: vec![],
                },
            },
        ];
        let text = render(&entries);
        assert!(text.contains("laptop — NOT READY"));
        assert!(text.contains("✗ claude: claude: command not found"));
        assert!(text.contains("box — ready"));
    }
}

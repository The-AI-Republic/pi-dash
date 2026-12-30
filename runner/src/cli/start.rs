//! `opendash start` — start the installed service.
//!
//! Delegates to systemd (`systemctl --user start opendash.service`) on Linux
//! and launchd (`launchctl kickstart -k gui/<uid>/so.opendash.daemon`) on
//! macOS. The foreground daemon entry point moved to the hidden `pidash __run`
//! subcommand (`cli/run.rs`), which is what the generated unit files exec.

use anyhow::Result;
use clap::Args as ClapArgs;

use crate::util::paths::Paths;

#[derive(Debug, ClapArgs)]
pub struct Args {}

pub async fn run(_args: Args, paths: &Paths) -> Result<()> {
    let svc = crate::service::detect();
    // If only a legacy Pi Dash service exists (for example after `pidash update`
    // without `--restart`), migrate it to the Open Dash service before starting
    // so `start` never fails with a missing unit or leaves two services behind.
    if let Err(e) = svc.migrate_legacy(paths, false).await {
        tracing::warn!("pre-start legacy service migration failed: {e:#}");
    }
    svc.start().await
}

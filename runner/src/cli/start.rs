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
    // If a legacy Pi Dash service exists (for example after `pidash update`
    // without `--restart` or an interrupted install), migrate it to the Open
    // Dash service and enable/start it in one step so `start` never drops boot
    // enablement, fails with a missing unit, or double-starts the new daemon.
    match svc.migrate_legacy(paths, true).await {
        Ok(
            crate::service::ServiceMigration::Migrated { started: true }
            | crate::service::ServiceMigration::CleanedUpLegacy { started: true },
        ) => return Ok(()),
        Ok(_) => {}
        Err(e) => {
            tracing::warn!("pre-start legacy service migration failed: {e:#}");
        }
    }
    svc.start().await
}

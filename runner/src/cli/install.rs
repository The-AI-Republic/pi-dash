//! `pidash install` — write or refresh the OS service unit.
//!
//! Runner enrollment now lives in `pidash auth login` and
//! `pidash runner add`. `install` writes the systemd / launchd unit so
//! the daemon survives reboots. Safe to run repeatedly (e.g. after
//! upgrading the binary).

use anyhow::Result;
use clap::Args as ClapArgs;

use crate::util::paths::Paths;

#[derive(Debug, ClapArgs)]
pub struct Args {
    /// Skip the `sudo loginctl enable-linger` step (Linux only). Without
    /// linger the daemon only starts at login, not at boot. Set this in
    /// CI / unattended installs where a sudo password prompt would hang.
    #[arg(long)]
    pub skip_linger: bool,

    /// Internal: if a legacy Pi Dash service exists on this machine, replace it
    /// with the Open Dash service (or remove the legacy leftover when both
    /// exist). No-op on a fresh machine or when only the Open Dash service
    /// exists. Used by install wrappers and upgrades.
    #[arg(long, hide = true)]
    pub migrate_legacy: bool,
}

pub async fn run(args: Args, paths: &Paths) -> Result<()> {
    let svc = crate::service::detect();
    let enrolled = machine_is_configured(paths);

    if args.migrate_legacy {
        match svc.migrate_legacy(paths, enrolled).await? {
            crate::service::ServiceMigration::NotInstalled
            | crate::service::ServiceMigration::AlreadyMigrated => {}
            crate::service::ServiceMigration::Migrated { started: true } => {
                println!("Replaced the legacy Pi Dash service with the Open Dash service.");
            }
            crate::service::ServiceMigration::Migrated { started: false } => {
                println!(
                    "Replaced the legacy Pi Dash service unit with the Open Dash service unit."
                );
            }
            crate::service::ServiceMigration::CleanedUpLegacy { started: true } => {
                println!(
                    "Removed leftover legacy Pi Dash service and started the Open Dash service."
                );
            }
            crate::service::ServiceMigration::CleanedUpLegacy { started: false } => {
                println!("Removed leftover legacy Pi Dash service.");
            }
        }
        return Ok(());
    }

    svc.write_unit(paths).await?;
    if !enrolled {
        println!("Service unit written.");
        println!();
        println!("This machine is not configured yet. Next:");
        println!("  opendash auth login --url <URL>");
        println!("  pidash runner add --project <PROJECT>");
        println!();
        return Ok(());
    }

    svc.enable_and_start().await?;
    if !args.skip_linger {
        let _ = svc.ensure_boot_start().await;
    }
    println!();
    println!("Service unit refreshed and daemon restarted.");
    println!();
    Ok(())
}

fn machine_is_configured(paths: &Paths) -> bool {
    let Ok(cfg) = crate::config::file::load_config(paths) else {
        return false;
    };
    let has_shared_machine_token = cfg
        .cli
        .as_ref()
        .and_then(|cli| cli.token.as_deref())
        .map(|token| token.starts_with("mt_"))
        .unwrap_or(false);
    if cfg.runners.is_empty() {
        return has_shared_machine_token && cfg.daemon.dev_machine_id.is_some();
    }
    has_shared_machine_token || paths.credentials_path().exists()
}

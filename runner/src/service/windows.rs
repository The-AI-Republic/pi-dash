#![cfg_attr(not(windows), allow(dead_code))]

use anyhow::{Context, Result};
use std::future::Future;
use std::io::IsTerminal;
use std::path::Path;
use tokio::process::Command;

use super::{HandoffOutcome, MigrationAction, ServiceMigration, ServicePresence, plan_migration};
use crate::util::paths::Paths;

const TASK_NAME: &str = "OpenDash";
/// Legacy Windows scheduled task name from before the Open Dash rename
/// (frozen-identifiers.md C7). Kept only in this seam so install, update,
/// restart, uninstall and daemon handoff end and delete the old task cleanly
/// without ever running two daemons.
pub(crate) const LEGACY_TASK_NAME: &str = "PiDash";
/// Internal value passed via `--service-unit` by the Open Dash scheduled task
/// so `__run` can distinguish a task started under `OpenDash` from one started
/// under the legacy `PiDash` task (which carries no `--service-unit` flag).
pub(crate) const SERVICE_UNIT_MARKER: &str = "opendash";

fn render_task_run(exe: &str) -> String {
    format!("\"{exe}\" __run --service-unit {SERVICE_UNIT_MARKER}")
}

/// Register a per-user scheduled task under the Open Dash name and remove any
/// legacy Pi Dash scheduled task so two daemons never run concurrently.
///
/// This mirrors the user-level systemd/launchd setup used on Unix-like hosts:
/// it does not require administrator privileges and keeps the daemon scoped to
/// the interactive user who installed Open Dash.
pub async fn write_unit(paths: &Paths) -> Result<()> {
    write_unit_only(paths).await?;
    remove_legacy().await?;
    Ok(())
}

async fn write_unit_only(paths: &Paths) -> Result<()> {
    paths.ensure()?;
    // The alias resolves to its `pidash` sibling, so `opendash install` on a
    // `pidash`-line install writes the pidash path (design §5 P2, rev 5).
    let exe = crate::util::self_exe::self_exe();
    let exe = validate_exe_path(&exe)?;
    let task_run = render_task_run(exe);
    run_schtasks(&[
        "/Create", "/TN", TASK_NAME, "/SC", "ONLOGON", "/TR", &task_run, "/F",
    ])
    .await?;
    println!("installed Windows scheduled task {TASK_NAME}");
    Ok(())
}

async fn task_exists(name: &str) -> bool {
    run_schtasks(&["/Query", "/TN", name]).await.is_ok()
}

async fn stop_task(name: &str) -> Result<()> {
    match run_schtasks(&["/End", "/TN", name]).await {
        Ok(_) => Ok(()),
        Err(e) if looks_not_running(&e) => Ok(()),
        Err(e) => Err(e),
    }
}

async fn delete_task(name: &str) -> Result<()> {
    match run_schtasks(&["/Delete", "/TN", name, "/F"]).await {
        Ok(_) => Ok(()),
        Err(e) if looks_task_missing(&e) => Ok(()),
        Err(e) => Err(e),
    }
}

/// Stop and delete the legacy `PiDash` scheduled task if it exists. No-op
/// (returns `Ok(false)`) when absent.
async fn remove_legacy() -> Result<bool> {
    if !task_exists(LEGACY_TASK_NAME).await {
        return Ok(false);
    }
    stop_task(LEGACY_TASK_NAME).await.ok();
    delete_task(LEGACY_TASK_NAME).await?;
    println!("removed legacy Windows scheduled task {LEGACY_TASK_NAME}");
    Ok(true)
}

pub async fn enable_and_start() -> Result<()> {
    start().await
}

pub async fn uninstall(_paths: &Paths) -> Result<()> {
    uninstall_with(
        |name| async move { task_exists(name).await },
        |name| async move {
            let _ = stop_task(name).await;
            delete_task(name).await
        },
    )
    .await
}

async fn uninstall_with<FE, FutE, FD, FutD>(mut exists: FE, mut remove: FD) -> Result<()>
where
    FE: FnMut(&'static str) -> FutE,
    FutE: Future<Output = bool>,
    FD: FnMut(&'static str) -> FutD,
    FutD: Future<Output = Result<()>>,
{
    for name in [TASK_NAME, LEGACY_TASK_NAME] {
        if exists(name).await {
            remove(name).await?;
            println!("uninstalled Windows scheduled task {name}");
        }
    }
    Ok(())
}

/// Self-heal for `opendash restart`: re-register the task when it's gone, and
/// clean up any leftover legacy task even when the Open Dash task already
/// exists (an interrupted install).
///
/// Unlike systemd/launchd there is no file to stat, so existence is decided
/// by `schtasks /Query` succeeding. Deliberately *not* by classifying its
/// error text: schtasks.exe localizes its messages, so matching the English
/// "cannot find" (as `looks_task_missing` does, acceptably, for the tolerant
/// `uninstall` path) would leave this self-heal a silent no-op on a German or
/// Japanese host — precisely the machines it exists to repair.
///
/// So a clean exit means "present, leave it alone" and anything else means
/// "try the repair". That errs toward rewriting when the query fails for some
/// other reason (access denied, schtasks.exe missing), which is the safe
/// direction: `/Create /F` either restores a working task or fails with the
/// real reason, which the caller logs before the start attempt reports it.
pub(crate) async fn rewrite_unit_if_missing(paths: &Paths) -> Result<bool> {
    if task_exists(TASK_NAME).await {
        remove_legacy().await.ok();
        return Ok(false);
    }
    write_unit(paths).await?;
    Ok(true)
}

pub async fn start() -> Result<()> {
    remove_legacy().await.ok();
    run_schtasks(&["/Run", "/TN", TASK_NAME]).await?;
    Ok(())
}

pub async fn stop() -> Result<()> {
    if task_exists(TASK_NAME).await {
        stop_task(TASK_NAME).await?;
    }
    if task_exists(LEGACY_TASK_NAME).await {
        stop_task(LEGACY_TASK_NAME).await?;
    }
    Ok(())
}

pub async fn status() -> Result<String> {
    match run_schtasks(&["/Query", "/TN", TASK_NAME, "/FO", "LIST", "/V"]).await {
        Ok(out) => Ok(out),
        Err(err) => {
            match run_schtasks(&["/Query", "/TN", LEGACY_TASK_NAME, "/FO", "LIST", "/V"]).await {
                Ok(legacy) => Ok(legacy),
                Err(_) => Err(err),
            }
        }
    }
}

/// Migrate a legacy `PiDash` scheduled task to `OpenDash` if present. No-op
/// when neither exists or when only `OpenDash` exists.
pub async fn migrate_legacy(
    paths: &Paths,
    should_start_if_stopped: bool,
) -> Result<ServiceMigration> {
    let presence = ServicePresence {
        current: task_exists(TASK_NAME).await,
        legacy: task_exists(LEGACY_TASK_NAME).await,
    };
    let daemon_up = if presence.legacy {
        crate::ipc::probe::status_at(&paths.ipc_socket_path())
            .await
            .is_ok()
    } else {
        false
    };
    migrate_legacy_with(
        presence,
        daemon_up,
        should_start_if_stopped,
        || write_unit_only(paths),
        || async {
            remove_legacy().await?;
            Ok(())
        },
        || async {
            // Re-probe IPC after stopping the legacy task: if the Open Dash
            // daemon is still answering, do not restart it.
            crate::ipc::probe::status_at(&paths.ipc_socket_path())
                .await
                .is_ok()
        },
        start,
    )
    .await
}

async fn migrate_legacy_with<FW, FutW, FR, FutR, FP, FutP, FS, FutS>(
    presence: ServicePresence,
    daemon_up_before: bool,
    should_start_if_stopped: bool,
    write_new: FW,
    remove_old: FR,
    still_up_after_remove: FP,
    start_new: FS,
) -> Result<ServiceMigration>
where
    FW: FnOnce() -> FutW,
    FutW: Future<Output = Result<()>>,
    FR: FnOnce() -> FutR,
    FutR: Future<Output = Result<()>>,
    FP: FnOnce() -> FutP,
    FutP: Future<Output = bool>,
    FS: FnOnce() -> FutS,
    FutS: Future<Output = Result<()>>,
{
    match plan_migration(presence) {
        MigrationAction::NoOpNotInstalled => Ok(ServiceMigration::NotInstalled),
        MigrationAction::NoOpAlreadyMigrated => Ok(ServiceMigration::AlreadyMigrated),
        MigrationAction::ReplaceLegacy => {
            write_new().await?;
            remove_old().await?;
            let should_start = daemon_up_before || should_start_if_stopped;
            if should_start {
                start_new().await?;
            }
            Ok(ServiceMigration::Migrated {
                started: should_start,
            })
        }
        MigrationAction::KeepNewRemoveLegacy => {
            remove_old().await?;
            let still_up = daemon_up_before && still_up_after_remove().await;
            let should_start = !still_up && (daemon_up_before || should_start_if_stopped);
            if should_start {
                start_new().await?;
            }
            Ok(ServiceMigration::CleanedUpLegacy {
                started: should_start,
            })
        }
    }
}

/// If this daemon was launched by the legacy `PiDash` scheduled task (no
/// `--service-unit opendash` flag, non-interactive stdin, and `PiDash` task
/// exists), create `OpenDash` if missing, delete `PiDash`, start `OpenDash`,
/// and return [`HandoffOutcome::HandedOff`] so this process exits cleanly.
///
/// When launched by `OpenDash` (`--service-unit opendash`), stop and delete
/// any leftover `PiDash` task from an interrupted install.
pub async fn handoff_if_launched_under_legacy(
    paths: &Paths,
    service_unit_arg: Option<&str>,
) -> HandoffOutcome {
    if service_unit_arg == Some(SERVICE_UNIT_MARKER) {
        if task_exists(LEGACY_TASK_NAME).await
            && let Err(e) = remove_legacy().await
        {
            tracing::warn!(error = %e, "could not remove leftover legacy {LEGACY_TASK_NAME} task");
        }
        return HandoffOutcome::ContinueRunning;
    }
    if std::io::stdin().is_terminal() {
        return HandoffOutcome::ContinueRunning;
    }
    if !task_exists(LEGACY_TASK_NAME).await {
        return HandoffOutcome::ContinueRunning;
    }
    tracing::info!(
        "daemon started under legacy {LEGACY_TASK_NAME} task; handing off to {TASK_NAME}"
    );
    if !task_exists(TASK_NAME).await
        && let Err(e) = write_unit_only(paths).await
    {
        tracing::warn!(
            error = %e,
            "failed to create {TASK_NAME} task during legacy handoff; continuing"
        );
        return HandoffOutcome::ContinueRunning;
    }
    // Deleting the legacy task does not kill this running process.
    let _ = delete_task(LEGACY_TASK_NAME).await;
    if let Err(e) = run_schtasks(&["/Run", "/TN", TASK_NAME]).await {
        tracing::warn!(
            error = %e,
            "failed to start {TASK_NAME} task during legacy handoff; continuing"
        );
        return HandoffOutcome::ContinueRunning;
    }
    tracing::info!("handed off to {TASK_NAME} task; exiting legacy process");
    HandoffOutcome::HandedOff
}

/// Stub on Windows — `schtasks /Query` doesn't surface a comparable
/// "LastExitStatus" field, and we don't have a Windows-specific
/// diagnostic library shipped yet. Returns `None` so the caller falls
/// back to its generic message.
pub async fn diagnose_recent_exit() -> Option<String> {
    None
}

fn validate_exe_path(path: &Path) -> Result<&str> {
    let s = path
        .to_str()
        .ok_or_else(|| anyhow::anyhow!("path is not valid UTF-8: {path:?}"))?;
    if s.contains(['\n', '\r', '\0']) || s.chars().any(|c| c.is_control()) {
        anyhow::bail!("path contains a control character; refusing to write task: {s:?}");
    }
    Ok(s)
}

async fn run_schtasks(args: &[&str]) -> Result<String> {
    let out = Command::new("schtasks")
        .args(args)
        .output()
        .await
        .context("running schtasks.exe")?;
    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
    if out.status.success() {
        return Ok(if stdout.is_empty() { stderr } else { stdout });
    }
    let detail = if stderr.is_empty() { stdout } else { stderr };
    anyhow::bail!("schtasks.exe failed: {detail}");
}

fn looks_task_missing(e: &anyhow::Error) -> bool {
    let s = e.to_string();
    s.contains("cannot find") || s.contains("The system cannot find")
}

fn looks_not_running(e: &anyhow::Error) -> bool {
    let s = e.to_string();
    s.contains("not currently running") || s.contains("cannot find")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[test]
    fn task_run_command_marks_open_dash_service_unit() {
        assert_eq!(
            render_task_run(r"C:\Users\dev\.local\bin\opendash.exe"),
            r#""C:\Users\dev\.local\bin\opendash.exe" __run --service-unit opendash"#
        );
    }

    #[tokio::test]
    async fn migrate_legacy_replaces_old_task_and_handles_all_states() {
        let log = Arc::new(Mutex::new(Vec::<&'static str>::new()));
        let (l1, l2, l3) = (log.clone(), log.clone(), log.clone());
        let outcome = migrate_legacy_with(
            ServicePresence {
                current: false,
                legacy: true,
            },
            true,
            false,
            move || async move {
                l1.lock().unwrap().push("create_new");
                Ok(())
            },
            move || async move {
                l2.lock().unwrap().push("remove_old");
                Ok(())
            },
            || async { false },
            move || async move {
                l3.lock().unwrap().push("run_new");
                Ok(())
            },
        )
        .await
        .unwrap();
        assert_eq!(outcome, ServiceMigration::Migrated { started: true });
        assert_eq!(
            *log.lock().unwrap(),
            vec!["create_new", "remove_old", "run_new"]
        );

        // Only new exists: no-op.
        let noop = migrate_legacy_with(
            ServicePresence {
                current: true,
                legacy: false,
            },
            true,
            true,
            || async { panic!("no-op") },
            || async { panic!("no-op") },
            || async { true },
            || async { panic!("no-op") },
        )
        .await
        .unwrap();
        assert_eq!(noop, ServiceMigration::AlreadyMigrated);

        // Both exist (interrupted install), legacy was running so IPC dropped
        // after removing legacy -> start the kept new task.
        let log2 = Arc::new(Mutex::new(Vec::<&'static str>::new()));
        let (r2, s2) = (log2.clone(), log2.clone());
        let both = migrate_legacy_with(
            ServicePresence {
                current: true,
                legacy: true,
            },
            true,
            false,
            || async { panic!("must keep existing new task") },
            move || async move {
                r2.lock().unwrap().push("remove_old");
                Ok(())
            },
            || async { false },
            move || async move {
                s2.lock().unwrap().push("run_new");
                Ok(())
            },
        )
        .await
        .unwrap();
        assert_eq!(both, ServiceMigration::CleanedUpLegacy { started: true });
        assert_eq!(*log2.lock().unwrap(), vec!["remove_old", "run_new"]);
    }

    #[tokio::test]
    async fn uninstall_removes_both_new_and_legacy_tasks() {
        let mut removed = Vec::new();
        uninstall_with(
            |_name| async { true },
            |name| {
                removed.push(name);
                async { Ok(()) }
            },
        )
        .await
        .unwrap();
        assert_eq!(removed, vec![TASK_NAME, LEGACY_TASK_NAME]);
    }
}

use anyhow::{Context, Result};
use std::future::Future;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use tokio::process::Command;

use super::{
    BootStartOutcome, HandoffOutcome, MigrationAction, ServiceIdentity, ServiceMigration,
    ServicePresence, plan_migration,
};
use crate::util::paths::Paths;

const UNIT_NAME: &str = "opendash.service";
/// Legacy systemd unit name from before the Open Dash rename (frozen-identifiers.md C7).
/// Kept only in this seam so install, update, restart, uninstall and daemon handoff
/// stop and remove the old service cleanly without ever running two daemons.
pub(crate) const LEGACY_UNIT_NAME: &str = "pidash.service";

/// Write the unit file, remove any legacy Pi Dash service, and reload the
/// systemd user manager. Does NOT enable or start the new unit — that's a
/// separate step so `opendash install` can gate it on configuration completing
/// first.
pub async fn write_unit(paths: &Paths) -> Result<()> {
    write_unit_file(paths).await?;
    remove_legacy().await?;
    Ok(())
}

/// Write only the Open Dash unit file and reload systemd, without touching the
/// legacy unit. Used when writing the new unit before stopping/removing the
/// legacy one (so a write failure never tears down a working legacy daemon).
async fn write_unit_file(paths: &Paths) -> Result<()> {
    let unit_path = unit_path()?;
    if let Some(parent) = unit_path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    // The alias resolves to its `pidash` sibling, so `opendash install` on a
    // `pidash`-line install writes the pidash path (design §5 P2, rev 5).
    let exe = crate::util::self_exe::self_exe();
    let exe_str = super::validate_path_for_unit(&exe)?;
    let unit_config = paths.unit_config_dir();
    let config_dir = super::validate_path_for_unit(&unit_config)?;
    // Only bake OPENDASH_DATA_DIR into the unit for a genuine override.
    // Exporting the *default* data dir made `Paths::resolve` inside the
    // daemon treat the install as isolated and move the IPC socket under
    // `<data_dir>/runtime/`, where no override-less CLI could find it
    // (PDASHOSS01-230).
    let data_dir = if paths.data_dir_is_default() {
        None
    } else {
        Some(super::validate_path_for_unit(&paths.data_dir)?)
    };
    // See `service::capture_install_time_path` for why we bake $PATH in.
    let path_env = super::capture_install_time_path();
    let body = render_unit(exe_str, config_dir, data_dir, path_env.as_deref());
    tokio::fs::write(&unit_path, body).await?;
    run_systemctl(&["daemon-reload"]).await?;
    println!("installed systemd unit at {}", unit_path.display());
    Ok(())
}

/// Render the user-unit body. Deliberately does NOT set `XDG_RUNTIME_DIR`:
/// systemd's user manager already exports it as `/run/user/$UID`, and the
/// daemon + CLI client both derive the socket path from that via
/// `ProjectDirs`. Overriding it here once caused a double `pidash/` path
/// component and left the client unable to reach the daemon.
///
/// `path_env`, when `Some`, is rendered as an `Environment=PATH=...` line
/// so the daemon (and every subprocess it forks) inherits the operator's
/// interactive PATH instead of `systemd --user`'s minimal default. See
/// `service::capture_install_time_path` for the full rationale.
fn render_unit(
    exe: &str,
    config_dir: &str,
    data_dir: Option<&str>,
    path_env: Option<&str>,
) -> String {
    // `data_dir` is None for a default-location install: the daemon
    // resolves the same directory on its own, and exporting it would
    // flip `Paths::resolve` into isolated mode and move the IPC socket
    // (PDASHOSS01-230).
    let data_line = match data_dir {
        Some(d) => format!("\nEnvironment=OPENDASH_DATA_DIR={d}"),
        None => String::new(),
    };
    let path_line = match path_env {
        Some(p) => format!("\nEnvironment=\"PATH={}\"", systemd_double_quoted_escape(p)),
        None => String::new(),
    };
    format!(
        r#"[Unit]
Description=Open Dash Runner
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
ExecStart={exe} __run
Environment=OPENDASH_CONFIG_DIR={config_dir}{data_line}{path_line}
# NEWPIDASH-255: per-run containment cgroups are children of this
# service's cgroup; control-group kill (the default, pinned here so it
# can't drift) reaps every run's processes when the daemon stops.
KillMode=control-group
Restart=on-failure
RestartSec=5

[Install]
WantedBy=default.target
"#
    )
}

/// Escape a value to be safe inside a systemd `Environment="KEY=VALUE"`
/// directive. Per `man systemd.syntax(7)`, the only valid C-style escapes
/// inside a double-quoted string are `\a \b \f \n \r \t \v \\ \" \' \s
/// \xXX \NNN`. `\$` and `` \` `` are *not* recognized: systemd-analyze
/// rejects them as `Invalid syntax, ignoring`, silently dropping the
/// entire directive. systemd does no `$VAR` or backtick expansion in
/// `Environment=` values either, so `$` and backtick pass through
/// verbatim and need no escaping.
///
/// We therefore only escape `\` and `"`, the two characters that are
/// genuinely special inside the double quotes. A pathological PATH entry
/// containing either still produces a valid unit; everything else is left
/// untouched.
fn systemd_double_quoted_escape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            other => out.push(other),
        }
    }
    out
}

/// Stop, disable and delete the legacy `pidash.service` unit if it exists or
/// is active. No-op (returns `Ok(false)`) when no legacy unit is present.
async fn remove_legacy() -> Result<bool> {
    let legacy_path = legacy_unit_path()?;
    let file_exists = path_present(&legacy_path);
    let active = is_unit_active(LEGACY_UNIT_NAME).await;
    if !file_exists && !active {
        return Ok(false);
    }
    run_systemctl(&["stop", LEGACY_UNIT_NAME]).await.ok();
    run_systemctl(&["disable", LEGACY_UNIT_NAME]).await.ok();
    if file_exists {
        tokio::fs::remove_file(&legacy_path).await?;
    }
    run_systemctl(&["daemon-reload"]).await.ok();
    println!("removed legacy systemd unit {LEGACY_UNIT_NAME}");
    Ok(true)
}

/// Enable the unit at boot/login and bring it up. Stops and removes any legacy
/// `pidash.service` first so two daemons can never run at once. `restart` (not
/// `start`) so a re-configure against an already-running daemon forces it to
/// reload freshly-written credentials.
pub async fn enable_and_start() -> Result<()> {
    remove_legacy().await.ok();
    run_systemctl(&["enable", UNIT_NAME]).await?;
    run_systemctl(&["restart", UNIT_NAME]).await?;
    Ok(())
}

pub async fn uninstall(_: &Paths) -> Result<()> {
    uninstall_at(&unit_dir()?, |args| async move {
        let owned: Vec<String> = args.into_iter().map(str::to_string).collect();
        let refs: Vec<&str> = owned.iter().map(String::as_str).collect();
        run_systemctl(&refs).await
    })
    .await?;
    println!("uninstalled systemd unit");
    Ok(())
}

async fn uninstall_at<F, Fut>(dir: &Path, mut run_sc: F) -> Result<()>
where
    F: FnMut(Vec<&'static str>) -> Fut,
    Fut: Future<Output = Result<()>>,
{
    for name in [UNIT_NAME, LEGACY_UNIT_NAME] {
        let p = dir.join(name);
        let present = path_present(&p);
        let _ = run_sc(vec!["stop", name]).await;
        let _ = run_sc(vec!["disable", name]).await;
        if present {
            tokio::fs::remove_file(&p).await?;
        }
    }
    let _ = run_sc(vec!["daemon-reload"]).await;
    Ok(())
}

/// Self-heal for `opendash restart`: rewrite the Open Dash unit when it's
/// gone, and remove any legacy unit even when the new one is already present
/// (an interrupted install leaves both).
///
/// `write_unit` already runs `daemon-reload`, so a unit rewritten here is
/// visible to the manager by the time the caller reaches `enable_and_start`
/// — which matters, because that step runs `systemctl --user enable`, and
/// enable is what fails with "Unit file opendash.service does not exist."
pub(crate) async fn rewrite_unit_if_missing(paths: &Paths) -> Result<bool> {
    let rewrote = super::rewrite_unit_if_absent(&unit_path()?, || write_unit(paths)).await?;
    if !rewrote {
        // Keep the existing Open Dash unit untouched, but still clean up any
        // leftover legacy unit from an interrupted install.
        remove_legacy().await.ok();
    }
    Ok(rewrote)
}

pub async fn start() -> Result<()> {
    remove_legacy().await.ok();
    run_systemctl(&["start", UNIT_NAME]).await
}

pub async fn stop() -> Result<()> {
    let current_present = path_present(&unit_path()?) || is_unit_active(UNIT_NAME).await;
    let legacy_present =
        path_present(&legacy_unit_path()?) || is_unit_active(LEGACY_UNIT_NAME).await;
    if current_present {
        run_systemctl(&["stop", UNIT_NAME]).await?;
    }
    if legacy_present {
        run_systemctl(&["stop", LEGACY_UNIT_NAME]).await?;
    }
    Ok(())
}

/// Migrate a legacy `pidash.service` to `opendash.service` if present.
/// No-op when neither exists or when only `opendash.service` exists.
pub async fn migrate_legacy(
    paths: &Paths,
    should_start_if_stopped: bool,
) -> Result<ServiceMigration> {
    let current_path = unit_path()?;
    let legacy_path = legacy_unit_path()?;
    let current_exists = path_present(&current_path);
    let legacy_exists = path_present(&legacy_path);
    let legacy_active = is_unit_active(LEGACY_UNIT_NAME).await;
    let legacy_enabled = if legacy_exists || legacy_active {
        is_unit_enabled(LEGACY_UNIT_NAME).await
    } else {
        false
    };
    let current_active = if current_exists {
        is_unit_active(UNIT_NAME).await
    } else {
        false
    };
    migrate_legacy_with(
        ServicePresence {
            current: current_exists,
            legacy: legacy_exists || legacy_active,
        },
        current_active,
        legacy_active,
        legacy_enabled,
        should_start_if_stopped,
        || write_unit_file(paths),
        || async {
            remove_legacy().await?;
            Ok(())
        },
        || async { run_systemctl(&["enable", UNIT_NAME]).await },
        enable_and_start,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn migrate_legacy_with<FW, FutW, FR, FutR, FE, FutE, FS, FutS>(
    presence: ServicePresence,
    current_active: bool,
    legacy_active: bool,
    legacy_enabled: bool,
    should_start_if_stopped: bool,
    write_new: FW,
    remove_old: FR,
    enable_new: FE,
    start_new: FS,
) -> Result<ServiceMigration>
where
    FW: FnOnce() -> FutW,
    FutW: Future<Output = Result<()>>,
    FR: FnOnce() -> FutR,
    FutR: Future<Output = Result<()>>,
    FE: FnOnce() -> FutE,
    FutE: Future<Output = Result<()>>,
    FS: FnOnce() -> FutS,
    FutS: Future<Output = Result<()>>,
{
    match plan_migration(presence) {
        MigrationAction::NoOpNotInstalled => Ok(ServiceMigration::NotInstalled),
        MigrationAction::NoOpAlreadyMigrated => Ok(ServiceMigration::AlreadyMigrated),
        MigrationAction::ReplaceLegacy => {
            // Write the new unit first (inert until enabled/started) so a write
            // failure never tears down a working legacy service.
            write_new().await?;
            remove_old().await?;
            let should_start = legacy_active || should_start_if_stopped;
            if should_start {
                start_new().await?;
            } else if legacy_enabled {
                enable_new().await?;
            }
            Ok(ServiceMigration::Migrated {
                started: should_start,
            })
        }
        MigrationAction::KeepNewRemoveLegacy => {
            // Interrupted install: keep the existing Open Dash unit untouched
            // and remove the legacy one.
            remove_old().await?;
            let should_start = !current_active && (legacy_active || should_start_if_stopped);
            if should_start {
                start_new().await?;
            } else if legacy_enabled {
                enable_new().await?;
            }
            Ok(ServiceMigration::CleanedUpLegacy {
                started: should_start,
            })
        }
    }
}

/// Detect whether the current process was started inside `pidash.service` or
/// `opendash.service` by reading `/proc/self/cgroup`.
pub(crate) fn parse_cgroup_service(cgroup: &str) -> Option<ServiceIdentity> {
    let legacy_suffix = format!("/{LEGACY_UNIT_NAME}");
    let current_suffix = format!("/{UNIT_NAME}");
    for line in cgroup.lines() {
        let trimmed = line.trim();
        if trimmed.ends_with(&current_suffix) {
            return Some(ServiceIdentity::Current);
        }
        if trimmed.ends_with(&legacy_suffix) {
            return Some(ServiceIdentity::Legacy);
        }
    }
    None
}

/// If this daemon was launched by the legacy `pidash.service` (for example
/// after 0.1.39 ran `pidash update --restart` or auto-updated before a reboot),
/// hand off to `opendash.service` before opening IPC or cloud connections.
pub async fn handoff_if_launched_under_legacy(paths: &Paths) -> HandoffOutcome {
    let Ok(cgroup) = std::fs::read_to_string("/proc/self/cgroup") else {
        return HandoffOutcome::ContinueRunning;
    };
    match parse_cgroup_service(&cgroup) {
        Some(ServiceIdentity::Current) => {
            if (legacy_unit_path().is_ok_and(|p| path_present(&p))
                || is_unit_active(LEGACY_UNIT_NAME).await)
                && let Err(e) = remove_legacy().await
            {
                tracing::warn!(error = %e, "could not remove leftover legacy {LEGACY_UNIT_NAME}");
            }
            HandoffOutcome::ContinueRunning
        }
        Some(ServiceIdentity::Legacy) => {
            tracing::info!(
                "daemon started under legacy {LEGACY_UNIT_NAME}; handing off to {UNIT_NAME}"
            );
            // Keep an existing Open Dash unit if one is already present
            // (interrupted install); otherwise write a fresh one.
            let need_write = unit_path().map(|p| !path_present(&p)).unwrap_or(true);
            if need_write && let Err(e) = write_unit_file(paths).await {
                tracing::warn!(
                    error = %e,
                    "failed to write {UNIT_NAME} during legacy handoff; continuing under {LEGACY_UNIT_NAME}"
                );
                return HandoffOutcome::ContinueRunning;
            }
            // Enable the new unit before touching the legacy one so an enable
            // failure leaves the legacy service intact.
            if let Err(e) = run_systemctl(&["enable", UNIT_NAME]).await {
                tracing::warn!(
                    error = %e,
                    "failed to enable {UNIT_NAME} during legacy handoff; continuing"
                );
                return HandoffOutcome::ContinueRunning;
            }
            // Disable and delete the legacy unit file (does NOT kill this
            // process; `Restart=on-failure` ensures exit 0 does not respawn).
            run_systemctl(&["disable", LEGACY_UNIT_NAME]).await.ok();
            if let Ok(legacy_path) = legacy_unit_path()
                && path_present(&legacy_path)
            {
                let _ = tokio::fs::remove_file(&legacy_path).await;
            }
            run_systemctl(&["daemon-reload"]).await.ok();
            if let Err(e) = run_systemctl(&["start", "--no-block", UNIT_NAME]).await {
                tracing::warn!(
                    error = %e,
                    "failed to start {UNIT_NAME} during legacy handoff; continuing"
                );
                return HandoffOutcome::ContinueRunning;
            }
            tracing::info!("handed off to {UNIT_NAME}; exiting legacy process");
            HandoffOutcome::HandedOff
        }
        None => HandoffOutcome::ContinueRunning,
    }
}

/// Detect whether `loginctl enable-linger` has already been applied to the
/// current user. Linger is what makes the user-level systemd manager (and
/// therefore our user unit) start at boot rather than at first login.
pub async fn is_linger_enabled() -> Result<bool> {
    let user = std::env::var("USER").context("USER env not set")?;
    let out = Command::new("loginctl")
        .args(["show-user", &user, "--property=Linger"])
        .output()
        .await
        .context("invoking loginctl show-user")?;
    if !out.status.success() {
        anyhow::bail!(
            "loginctl show-user {user} failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim() == "Linger=yes")
}

/// Shell out to `sudo loginctl enable-linger <user>`. sudo runs inline on
/// the caller's TTY, so any password prompt is surfaced to the user directly
/// — we don't feed stdin or try to cache credentials ourselves.
pub async fn enable_linger() -> Result<()> {
    let user = std::env::var("USER").context("USER env not set")?;
    let status = Command::new("sudo")
        .args(["loginctl", "enable-linger", &user])
        .status()
        .await
        .context("invoking sudo loginctl enable-linger")?;
    if !status.success() {
        anyhow::bail!("sudo loginctl enable-linger {user} exited with {status}");
    }
    Ok(())
}

/// Best-effort: enable linger so `opendash.service` survives reboot without a
/// login. Never fails the caller — every branch that can't apply linger maps
/// to an outcome the caller prints as a hint. Skips the sudo call entirely
/// when there's no TTY (sudo would hang or fail on non-interactive runs).
pub async fn ensure_linger() -> BootStartOutcome {
    match is_linger_enabled().await {
        Ok(true) => return BootStartOutcome::AlreadyEnabled,
        Ok(false) => {}
        Err(e) => return BootStartOutcome::CheckFailed(e.to_string()),
    }
    if !std::io::stdin().is_terminal() {
        return BootStartOutcome::NonInteractive;
    }
    match enable_linger().await {
        Ok(()) => BootStartOutcome::Enabled,
        Err(e) => BootStartOutcome::EnableFailed(e.to_string()),
    }
}

async fn unit_is_active_output(name: &str) -> Result<String> {
    let out = Command::new("systemctl")
        .args(["--user", "is-active", name])
        .output()
        .await
        .context("invoking systemctl")?;
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

async fn is_unit_active(name: &str) -> bool {
    matches!(
        unit_is_active_output(name).await.as_deref(),
        Ok("active" | "activating" | "reloading")
    )
}

async fn is_unit_enabled(name: &str) -> bool {
    Command::new("systemctl")
        .args(["--user", "is-enabled", name])
        .output()
        .await
        .is_ok_and(|out| out.status.success())
}

pub async fn status() -> Result<String> {
    let current = unit_is_active_output(UNIT_NAME).await?;
    if current == "active" || unit_path().is_ok_and(|p| path_present(&p)) {
        return Ok(current);
    }
    if legacy_unit_path().is_ok_and(|p| path_present(&p)) || is_unit_active(LEGACY_UNIT_NAME).await
    {
        return unit_is_active_output(LEGACY_UNIT_NAME).await;
    }
    Ok(current)
}

/// Best-effort diagnosis of a recently-dead daemon. On systemd we lean
/// on `systemctl status` (rich exit-code/signal reporting + the last
/// few journal lines) since that's already what operators reach for
/// here; reload.rs's existing journal capture covers the common cases
/// well enough that a hand-rolled translator would mostly duplicate it.
/// Returns `None` so the caller falls back to its generic IPC-timeout
/// message — we deliberately don't compete with systemd's own diagnostic
/// output on Linux.
pub async fn diagnose_recent_exit() -> Option<String> {
    None
}

/// Parse `systemctl --user show opendash.service` output for the previous
/// exit result (NEWPIDASH-253). Only `oom-kill` is reported; anything
/// else (success, other failures, unparseable output) is `None`. Pure so
/// it unit-tests without systemd.
pub fn parse_previous_exit(show_output: &str) -> Option<String> {
    for line in show_output.lines() {
        if line.trim() == "Result=oom-kill" {
            return Some("oom-kill".to_string());
        }
    }
    None
}

/// The previous `opendash.service` exit result, best-effort (NEWPIDASH-253).
/// `Some("oom-kill")` when systemd reports the last invocation died to the
/// OOM killer; `None` on any other platform, without systemd, or on
/// failure. Bounded so a wedged systemctl never hangs startup.
///
/// Note (review question 2026-11-16): systemd resets `Result` on service
/// start, so a read after startup may report `success` even when the
/// previous invocation was oom-killed. This is best-effort by design —
/// when it returns `None` the daemon detail still carries the shutdown
/// trigger (e.g. SIGTERM), which meets the Done-when; the oom-kill suffix
/// is an additive hint when `Result` survives the restart.
pub async fn previous_exit_result() -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        let out = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            Command::new("systemctl")
                .args(["--user", "show", UNIT_NAME])
                .output(),
        )
        .await;
        match out {
            Ok(Ok(output)) if output.status.success() => {
                parse_previous_exit(&String::from_utf8_lossy(&output.stdout))
            }
            _ => None,
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

fn unit_dir() -> Result<PathBuf> {
    let home = dirs_home()?;
    Ok(home.join(".config/systemd/user"))
}

fn unit_path() -> Result<PathBuf> {
    Ok(unit_dir()?.join(UNIT_NAME))
}

fn legacy_unit_path() -> Result<PathBuf> {
    Ok(unit_dir()?.join(LEGACY_UNIT_NAME))
}

fn path_present(path: &Path) -> bool {
    path.exists() || path.symlink_metadata().is_ok()
}

async fn run_systemctl(args: &[&str]) -> Result<()> {
    let mut full = vec!["--user"];
    full.extend_from_slice(args);
    let status = Command::new("systemctl")
        .args(&full)
        .status()
        .await
        .context("invoking systemctl")?;
    if !status.success() {
        anyhow::bail!("systemctl {full:?} failed: {status}");
    }
    Ok(())
}

fn dirs_home() -> Result<PathBuf> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .context("HOME not set")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unit_body_does_not_set_xdg_runtime_dir() {
        // Regression: setting XDG_RUNTIME_DIR to the project-scoped runtime
        // dir caused `ProjectDirs::runtime_dir()` inside the daemon to append
        // `pidash/` a second time, producing a socket path the CLI client
        // couldn't reach.
        let body = render_unit(
            "/home/user/.cargo/bin/pidash",
            "/home/user/.config/pidash",
            Some("/home/user/.local/share/pidash"),
            None,
        );
        assert!(
            !body.contains("XDG_RUNTIME_DIR"),
            "unit body must not set XDG_RUNTIME_DIR; got:\n{body}"
        );
    }

    #[test]
    fn unit_body_includes_exec_start_and_dirs() {
        let body = render_unit("/bin/pidash", "/etc/pidash", Some("/var/lib/pidash"), None);
        assert!(body.contains("ExecStart=/bin/pidash __run"));
        assert!(body.contains("Environment=OPENDASH_CONFIG_DIR=/etc/pidash"));
        assert!(body.contains("Environment=OPENDASH_DATA_DIR=/var/lib/pidash"));
    }

    #[test]
    fn unit_body_omits_data_dir_for_default_install() {
        // Regression: exporting the *default* data dir flipped
        // `Paths::resolve` in the daemon into isolated mode, moving the
        // IPC socket to <data>/runtime/ where the override-less CLI
        // never looks (PDASHOSS01-230).
        let body = render_unit("/bin/pidash", "/etc/pidash", None, None);
        assert!(
            !body.contains("OPENDASH_DATA_DIR"),
            "unit body must not export OPENDASH_DATA_DIR for a default-location install; got:\n{body}"
        );
        // The config line must survive the omission without a dangling blank line.
        assert!(body.contains("Environment=OPENDASH_CONFIG_DIR=/etc/pidash"));
        assert!(body.contains("Restart=on-failure"));
        assert!(body.contains("KillMode=control-group"));
    }

    /// The value a unit body exports for `key` via `Environment=KEY=VALUE`,
    /// i.e. what the daemon's clap `env = "..."` args will see.
    fn unit_env(body: &str, key: &str) -> Option<PathBuf> {
        let prefix = format!("Environment={key}=");
        body.lines()
            .find_map(|l| l.strip_prefix(&prefix))
            .map(PathBuf::from)
    }

    /// Resolve paths the way `pidash __run` does under this unit.
    fn daemon_paths_under(body: &str) -> Paths {
        Paths::resolve(
            unit_env(body, "OPENDASH_CONFIG_DIR"),
            unit_env(body, "OPENDASH_DATA_DIR"),
        )
        .unwrap()
    }

    fn default_data_dir() -> PathBuf {
        Paths::resolve(None, None).unwrap().data_dir
    }

    #[test]
    fn existing_unit_exporting_default_data_dir_shares_the_shell_socket() {
        // Regression for PDASHOSS01-311: units written by 0.1.29 and
        // earlier export the default data dir. After upgrading only the
        // binary (unit untouched), the daemon must listen where a plain
        // shell CLI — no OPENDASH_DATA_DIR — connects.
        let data = default_data_dir();
        let legacy_unit = format!(
            "[Service]\nType=simple\nExecStart=/home/u/.local/bin/pidash __run\n\
             Environment=OPENDASH_CONFIG_DIR=/home/u/.config/pidash\n\
             Environment=OPENDASH_DATA_DIR={}\nRestart=on-failure\n",
            data.display()
        );
        let daemon = daemon_paths_under(&legacy_unit);
        let shell = Paths::resolve(None, None).unwrap();
        assert_eq!(daemon.data_dir, data);
        assert_eq!(daemon.ipc_socket_path(), shell.ipc_socket_path());
        assert_eq!(daemon.pid_path(), shell.pid_path());
    }

    #[test]
    fn fresh_default_unit_shares_the_shell_socket() {
        let body = render_unit("/bin/pidash", "/home/u/.config/pidash", None, None);
        let daemon = daemon_paths_under(&body);
        let shell = Paths::resolve(None, None).unwrap();
        assert_eq!(daemon.ipc_socket_path(), shell.ipc_socket_path());
    }

    #[test]
    fn custom_data_dir_unit_keeps_its_own_socket() {
        let tmp = tempfile::tempdir().unwrap();
        let custom = tmp.path().join("app-data");
        let body = render_unit(
            "/bin/pidash",
            "/home/u/.config/pidash",
            Some(custom.to_str().unwrap()),
            None,
        );
        let daemon = daemon_paths_under(&body);
        assert_eq!(
            daemon.ipc_socket_path(),
            opendash_ipc::socket_path(&custom.join("runtime"))
        );
        assert_ne!(
            daemon.ipc_socket_path(),
            Paths::resolve(None, None).unwrap().ipc_socket_path()
        );
        // Only a shell passing the same override reaches it.
        let shell = Paths::resolve(None, Some(custom)).unwrap();
        assert_eq!(daemon.ipc_socket_path(), shell.ipc_socket_path());
    }

    #[test]
    fn unit_body_leaves_the_umask_alone() {
        // The daemon's own folders are made owner-only where it creates them
        // (`util::fs::create_dir_all_private`). A unit-wide `Umask=` would
        // also be inherited by git and the agent, changing the mode of every
        // file they create inside a user's existing repo.
        let body = render_unit("/bin/pidash", "/etc/pidash", Some("/var/lib/pidash"), None);
        assert!(
            !body.contains("Umask="),
            "unit must not set Umask; got:\n{body}"
        );
    }

    #[test]
    fn unit_body_omits_path_when_not_captured() {
        let body = render_unit("/bin/pidash", "/etc/pidash", Some("/var/lib/pidash"), None);
        assert!(
            !body.contains("Environment=\"PATH=") && !body.contains("Environment=PATH="),
            "unit body must not declare PATH when path_env is None; got:\n{body}"
        );
    }

    #[test]
    fn unit_body_bakes_in_path_when_provided() {
        let body = render_unit(
            "/bin/pidash",
            "/etc/pidash",
            Some("/var/lib/pidash"),
            Some("/home/user/.local/bin:/usr/local/bin:/usr/bin"),
        );
        assert!(
            body.contains("Environment=\"PATH=/home/user/.local/bin:/usr/local/bin:/usr/bin\""),
            "unit body must include captured PATH; got:\n{body}"
        );
    }

    #[test]
    fn systemd_escape_handles_specials() {
        // Inside `Environment="..."`, only `"` and `\` are valid C-style
        // escapes per `man systemd.syntax(7)`. `$` and backtick have no
        // special meaning in `Environment=` values (no expansion happens),
        // so they must pass through verbatim — escaping them as `\$` /
        // `` \` `` produces an unrecognized C-escape that systemd-analyze
        // rejects as "Invalid syntax, ignoring", silently dropping the
        // entire PATH assignment.
        assert_eq!(systemd_double_quoted_escape("a/b/c"), "a/b/c");
        assert_eq!(systemd_double_quoted_escape("/foo$bar"), "/foo$bar");
        assert_eq!(systemd_double_quoted_escape("/back`tick"), "/back`tick");
        assert_eq!(systemd_double_quoted_escape("/quo\"ted"), "/quo\\\"ted");
        assert_eq!(systemd_double_quoted_escape("a\\b"), "a\\\\b");
    }

    #[test]
    fn previous_exit_parser_finds_oom_kill_only() {
        let show = "Id=opendash.service\nActiveState=failed\nResult=oom-kill\nExecMainCode=1\n";
        assert_eq!(parse_previous_exit(show).as_deref(), Some("oom-kill"));
        assert_eq!(parse_previous_exit("Result=success\n"), None);
        assert_eq!(parse_previous_exit("Result=timeout\n"), None);
        assert_eq!(parse_previous_exit(""), None);
        assert_eq!(parse_previous_exit("Result=oom-kill-something\n"), None);
    }

    #[test]
    fn cgroup_parser_distinguishes_legacy_current_and_shell() {
        assert_eq!(
            parse_cgroup_service(
                "0::/user.slice/user-1000.slice/user@1000.service/app.slice/pidash.service\n"
            ),
            Some(ServiceIdentity::Legacy)
        );
        assert_eq!(
            parse_cgroup_service(
                "0::/user.slice/user-1000.slice/user@1000.service/app.slice/opendash.service\n"
            ),
            Some(ServiceIdentity::Current)
        );
        assert_eq!(
            parse_cgroup_service(
                "1:name=systemd:/user.slice/user-1000.slice/user@1000.service/pidash.service\n"
            ),
            Some(ServiceIdentity::Legacy)
        );
        assert_eq!(
            parse_cgroup_service("0::/user.slice/user-1000.slice/session-2.scope\n"),
            None
        );
        assert_eq!(parse_cgroup_service(""), None);
    }

    #[tokio::test]
    async fn migrate_legacy_replaces_old_with_new_in_order() {
        use std::sync::{Arc, Mutex};
        let log = Arc::new(Mutex::new(Vec::<&'static str>::new()));
        let l1 = log.clone();
        let l2 = log.clone();
        let l3 = log.clone();
        let outcome = migrate_legacy_with(
            ServicePresence {
                current: false,
                legacy: true,
            },
            false,
            true,
            true,
            false,
            move || async move {
                l1.lock().unwrap().push("write_new");
                Ok(())
            },
            move || async move {
                l2.lock().unwrap().push("remove_old");
                Ok(())
            },
            || async { panic!("start_new already enables the unit") },
            move || async move {
                l3.lock().unwrap().push("start_new");
                Ok(())
            },
        )
        .await
        .unwrap();
        assert_eq!(outcome, ServiceMigration::Migrated { started: true });
        assert_eq!(
            *log.lock().unwrap(),
            vec!["write_new", "remove_old", "start_new"]
        );
    }

    #[tokio::test]
    async fn migrate_legacy_preserves_boot_enablement_when_stopped() {
        use std::sync::{Arc, Mutex};
        let log = Arc::new(Mutex::new(Vec::<&'static str>::new()));
        let (l1, l2, l3) = (log.clone(), log.clone(), log.clone());
        let outcome = migrate_legacy_with(
            ServicePresence {
                current: false,
                legacy: true,
            },
            false,
            false,
            true,
            false,
            move || async move {
                l1.lock().unwrap().push("write_new");
                Ok(())
            },
            move || async move {
                l2.lock().unwrap().push("remove_old");
                Ok(())
            },
            move || async move {
                l3.lock().unwrap().push("enable_new");
                Ok(())
            },
            || async { panic!("stopped unit with should_start_if_stopped=false must not start") },
        )
        .await
        .unwrap();
        assert_eq!(outcome, ServiceMigration::Migrated { started: false });
        assert_eq!(
            *log.lock().unwrap(),
            vec!["write_new", "remove_old", "enable_new"]
        );
    }

    #[tokio::test]
    async fn migrate_legacy_is_noop_when_only_new_exists() {
        let outcome = migrate_legacy_with(
            ServicePresence {
                current: true,
                legacy: false,
            },
            true,
            false,
            false,
            true,
            || async { panic!("must not rewrite existing new unit") },
            || async { panic!("must not touch legacy when absent") },
            || async { panic!("must not enable when already migrated") },
            || async { panic!("must not restart when already migrated") },
        )
        .await
        .unwrap();
        assert_eq!(outcome, ServiceMigration::AlreadyMigrated);
    }

    #[tokio::test]
    async fn migrate_legacy_keeps_new_and_removes_old_when_both_exist() {
        use std::sync::{Arc, Mutex};
        let log = Arc::new(Mutex::new(Vec::<&'static str>::new()));
        let l2 = log.clone();
        let l3 = log.clone();
        let outcome = migrate_legacy_with(
            ServicePresence {
                current: true,
                legacy: true,
            },
            false,
            true,
            true,
            false,
            || async { panic!("must keep existing new unit on interrupted install") },
            move || async move {
                l2.lock().unwrap().push("remove_old");
                Ok(())
            },
            || async { panic!("start_new already enables the unit") },
            move || async move {
                l3.lock().unwrap().push("start_new");
                Ok(())
            },
        )
        .await
        .unwrap();
        assert_eq!(outcome, ServiceMigration::CleanedUpLegacy { started: true });
        assert_eq!(*log.lock().unwrap(), vec!["remove_old", "start_new"]);
    }

    #[tokio::test]
    async fn migrate_legacy_keeps_running_new_without_restarting_when_both_exist() {
        use std::sync::{Arc, Mutex};
        let log = Arc::new(Mutex::new(Vec::<&'static str>::new()));
        let l2 = log.clone();
        let outcome = migrate_legacy_with(
            ServicePresence {
                current: true,
                legacy: true,
            },
            true,
            false,
            false,
            true,
            || async { panic!("must keep existing new unit") },
            move || async move {
                l2.lock().unwrap().push("remove_old");
                Ok(())
            },
            || async { panic!("legacy was not enabled") },
            || async { panic!("new unit is already active") },
        )
        .await
        .unwrap();
        assert_eq!(
            outcome,
            ServiceMigration::CleanedUpLegacy { started: false }
        );
        assert_eq!(*log.lock().unwrap(), vec!["remove_old"]);
    }

    #[tokio::test]
    async fn uninstall_removes_either_or_both_unit_files() {
        let dir = tempfile::tempdir().unwrap();
        let new_unit = dir.path().join(UNIT_NAME);
        let old_unit = dir.path().join(LEGACY_UNIT_NAME);
        std::fs::write(&new_unit, "[Unit]\n").unwrap();
        std::fs::write(&old_unit, "[Unit]\n").unwrap();

        let mut calls = Vec::new();
        uninstall_at(dir.path(), |args| {
            calls.push(args.join(" "));
            async { Ok(()) }
        })
        .await
        .unwrap();

        assert!(!new_unit.exists(), "new unit must be removed");
        assert!(!old_unit.exists(), "legacy unit must be removed");
        assert!(calls.iter().any(|c| c == "disable opendash.service"));
        assert!(calls.iter().any(|c| c == "disable pidash.service"));
        assert_eq!(calls.last().map(String::as_str), Some("daemon-reload"));
    }
}

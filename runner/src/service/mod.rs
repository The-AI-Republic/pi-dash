use anyhow::Result;
use std::path::Path;

use crate::util::paths::Paths;

#[cfg(any(target_os = "macos", test))]
pub mod launchd;
pub mod reload;
#[cfg(target_os = "linux")]
pub mod systemd;
/// Non-Linux stub so `supervisor`'s startup read compiles everywhere:
/// there is no systemd previous-exit to report off Linux (mirrors the
/// `not(linux)` arm of the Linux implementation).
#[cfg(not(target_os = "linux"))]
pub mod systemd {
    pub async fn previous_exit_result() -> Option<String> {
        None
    }
}
#[cfg(any(windows, test))]
pub mod windows;

/// Reject paths containing characters that would break the systemd unit /
/// launchd plist we generate. Newlines could inject extra directives; control
/// chars and characters with XML meaning would corrupt the plist.
pub(crate) fn validate_path_for_unit(path: &Path) -> Result<&str> {
    let s = path
        .to_str()
        .ok_or_else(|| anyhow::anyhow!("path is not valid UTF-8: {path:?}"))?;
    if s.contains(['\n', '\r', '\0']) {
        anyhow::bail!("path contains a control character — refusing to write unit: {s:?}");
    }
    if s.chars().any(|c| c.is_control()) {
        anyhow::bail!("path contains a control character — refusing to write unit: {s:?}");
    }
    Ok(s)
}

/// Snapshot the caller's `$PATH` so the unit/plist we write can hand it to
/// the daemon at startup. launchd (macOS) and `systemd --user` (Linux) both
/// give services a minimal default PATH (`/usr/bin:/bin:/usr/sbin:/sbin`)
/// that excludes nearly every PATH entry the operator added in their shell
/// rc — `/opt/homebrew/bin`, `~/.local/bin`, `~/.cargo/bin`, anything nvm /
/// pyenv / asdf injected, etc. The agent dispatch layer wraps subprocesses
/// in `bash -ilc` to recover that PATH (see `util::shell`), but `bash -i`
/// only sources `~/.bash_profile`/`~/.profile`/`~/.bashrc` — not the zsh /
/// fish files where most macOS users actually keep their PATH (zsh is the
/// default shell since 10.15). The wrapper therefore silently fails on a
/// stock macOS install: the daemon spawns `claude` and gets `not found`.
///
/// `pidash install` runs in the operator's interactive shell, so `$PATH`
/// here is the one we want. Capture it and bake it into the unit so the
/// daemon — and every subprocess it forks — inherits it deterministically,
/// without depending on which shell the operator uses.
///
/// Returns `None` (skip writing the env var) when:
/// - `$PATH` is unset or empty in the install-time environment, or
/// - the value contains a control char that would corrupt the unit / plist.
///
/// Each skip path emits a `tracing::warn!` so the operator can correlate a
/// later "claude: not found" failure with a known-bad install-time env.
pub(crate) fn capture_install_time_path() -> Option<String> {
    let value = match std::env::var("PATH") {
        Ok(v) if !v.is_empty() => v,
        Ok(_) => {
            tracing::warn!(
                "$PATH is empty at install time; service unit will fall back to the manager's stripped PATH"
            );
            return None;
        }
        Err(e) => {
            tracing::warn!(
                "$PATH could not be read at install time ({e}); service unit will fall back to the manager's stripped PATH"
            );
            return None;
        }
    };
    if value.chars().any(|c| c.is_control()) {
        tracing::warn!(
            "$PATH contains a control character at install time; not baking into service unit"
        );
        return None;
    }
    Some(value)
}

/// Shared self-heal rule: rewrite the unit only when it is absent.
///
/// Stated once here rather than three times because the invariant is the
/// interesting part, not the per-backend plumbing — we rewrite a *missing*
/// unit, never an existing one, so an operator hand-editing their unit for
/// debugging doesn't get clobbered on the next `pidash restart`.
///
/// Backends whose "unit" is a file (systemd, launchd) pass its path.
/// `windows` can't — a scheduled task has no file to stat — so it applies the
/// same rule against `schtasks /Query` directly.
///
/// Both resolve an *unreadable* unit the same way, toward rewriting:
/// `Path::exists()` reports `false` when a permission or IO error hides the
/// file, and Windows treats only a clean `/Query` exit as proof of existence.
/// Guessing "absent" there is the safe guess — the write that follows either
/// repairs the install or fails with the real reason.
pub(crate) async fn rewrite_unit_if_absent<F, Fut>(unit: &Path, write: F) -> Result<bool>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Result<()>>,
{
    if unit.exists() {
        return Ok(false);
    }
    write().await?;
    Ok(true)
}

/// Which of the two service names (Open Dash vs legacy Pi Dash) exist on this
/// machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ServicePresence {
    pub(crate) current: bool,
    pub(crate) legacy: bool,
}

/// Decision for migrating a background service from the legacy Pi Dash name to
/// the Open Dash name (OPENDASH-500). Shared across systemd, launchd and
/// Windows so all three backends obey the exact same state machine:
///
/// - neither exists -> no-op (fresh machine)
/// - only new exists -> no-op (already migrated; re-running the installer is safe)
/// - only legacy exists -> write the new unit, stop & remove legacy, start new
/// - both exist (interrupted install) -> keep the new unit, stop & remove legacy
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MigrationAction {
    NoOpNotInstalled,
    NoOpAlreadyMigrated,
    ReplaceLegacy,
    KeepNewRemoveLegacy,
}

pub(crate) fn plan_migration(presence: ServicePresence) -> MigrationAction {
    match (presence.current, presence.legacy) {
        (false, false) => MigrationAction::NoOpNotInstalled,
        (true, false) => MigrationAction::NoOpAlreadyMigrated,
        (false, true) => MigrationAction::ReplaceLegacy,
        (true, true) => MigrationAction::KeepNewRemoveLegacy,
    }
}

/// Outcome of [`Service::migrate_legacy`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceMigration {
    /// Neither service was installed; nothing changed.
    NotInstalled,
    /// Only the Open Dash service existed; nothing changed.
    AlreadyMigrated,
    /// The legacy Pi Dash service was replaced with the Open Dash service.
    Migrated { started: bool },
    /// Both services existed (an interrupted install); kept the Open Dash
    /// service and removed the legacy Pi Dash service.
    CleanedUpLegacy { started: bool },
}

/// Outcome of [`Service::handoff_if_launched_under_legacy`], run early in
/// `pidash __run` for standard non-isolated daemons so an in-place upgrade
/// from 0.1.39 (`pidash update --restart` or auto-update + reboot) moves off
/// the legacy service onto the Open Dash service without running two daemons.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HandoffOutcome {
    /// Proceed into `daemon::run()` as normal.
    ContinueRunning,
    /// This process was launched under the legacy Pi Dash service and has
    /// handed off to the Open Dash service; exit 0 cleanly without entering
    /// `daemon::run()`.
    HandedOff,
}

/// Identity of the service unit that launched the current daemon process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ServiceIdentity {
    Current,
    Legacy,
}

pub enum Service {
    #[cfg(target_os = "linux")]
    Systemd,
    #[cfg(target_os = "macos")]
    Launchd,
    #[cfg(windows)]
    WindowsTask,
}

/// Outcome of `Service::ensure_boot_start`. Only two variants represent a
/// hard failure mode (`CheckFailed` / `EnableFailed`); the others are normal
/// and the caller just reports them in post-install hints.
#[derive(Debug)]
pub enum BootStartOutcome {
    /// Linger was already on — nothing to do.
    AlreadyEnabled,
    /// We just ran `sudo loginctl enable-linger` successfully.
    Enabled,
    /// Platform doesn't need / support a linger-style opt-in (macOS launchd).
    NotApplicable,
    /// No TTY available — sudo would hang, so we didn't try.
    NonInteractive,
    /// The user explicitly passed `--skip-linger`.
    Skipped,
    /// `loginctl show-user` failed; we can't tell whether linger is on.
    CheckFailed(String),
    /// The sudo/loginctl call itself exited non-zero (bad password, Ctrl+C, …).
    EnableFailed(String),
}

#[cfg(target_os = "linux")]
pub fn detect() -> Service {
    Service::Systemd
}

#[cfg(target_os = "macos")]
pub fn detect() -> Service {
    Service::Launchd
}

#[cfg(windows)]
pub fn detect() -> Service {
    Service::WindowsTask
}

impl Service {
    /// Write the unit file (systemd) or plist (launchd). Does not enable or
    /// start. Allows `pidash install` to gate activation on configuration.
    pub async fn write_unit(&self, paths: &Paths) -> Result<()> {
        match self {
            #[cfg(target_os = "linux")]
            Service::Systemd => systemd::write_unit(paths).await,
            #[cfg(target_os = "macos")]
            Service::Launchd => launchd::write_unit(paths).await,
            #[cfg(windows)]
            Service::WindowsTask => windows::write_unit(paths).await,
        }
    }

    /// Rewrite the unit if the service manager no longer has one, returning
    /// whether it was rewritten. Every backend implements this: a unit can go
    /// missing on any OS (`pidash uninstall`/`remove`, manual cleanup, or a
    /// `pidash update` that swapped the binary without ever writing one), and
    /// on every OS the result is a `restart` that can't recover on its own.
    ///
    /// Callers treat a failure here as non-fatal — it's a best-effort repair
    /// before the real start attempt, which produces the actionable error.
    pub async fn rewrite_unit_if_missing(&self, paths: &Paths) -> Result<bool> {
        match self {
            #[cfg(target_os = "linux")]
            Service::Systemd => systemd::rewrite_unit_if_missing(paths).await,
            #[cfg(target_os = "macos")]
            Service::Launchd => launchd::rewrite_unit_if_missing(paths).await,
            #[cfg(windows)]
            Service::WindowsTask => windows::rewrite_unit_if_missing(paths).await,
        }
    }

    /// Enable at boot/login and start now. Must run after `write_unit`.
    pub async fn enable_and_start(&self) -> Result<()> {
        match self {
            #[cfg(target_os = "linux")]
            Service::Systemd => systemd::enable_and_start().await,
            #[cfg(target_os = "macos")]
            Service::Launchd => launchd::enable_and_start().await,
            #[cfg(windows)]
            Service::WindowsTask => windows::enable_and_start().await,
        }
    }

    /// Ensure the daemon keeps running across reboots without a user login.
    /// On systemd this means `loginctl enable-linger`; on launchd user agents
    /// the equivalent is just "log in," which we can't automate. Never fails
    /// — the returned outcome drives post-install messaging.
    pub async fn ensure_boot_start(&self) -> BootStartOutcome {
        match self {
            #[cfg(target_os = "linux")]
            Service::Systemd => systemd::ensure_linger().await,
            #[cfg(target_os = "macos")]
            Service::Launchd => BootStartOutcome::NotApplicable,
            #[cfg(windows)]
            Service::WindowsTask => BootStartOutcome::NotApplicable,
        }
    }

    /// Migrate an existing legacy Pi Dash service to the Open Dash service, if
    /// present. No-op when neither service exists or when only the Open Dash
    /// service exists. When both exist (an interrupted install), keeps the
    /// Open Dash service and removes the legacy one.
    pub async fn migrate_legacy(
        &self,
        paths: &Paths,
        should_start_if_stopped: bool,
    ) -> Result<ServiceMigration> {
        match self {
            #[cfg(target_os = "linux")]
            Service::Systemd => systemd::migrate_legacy(paths, should_start_if_stopped).await,
            #[cfg(target_os = "macos")]
            Service::Launchd => launchd::migrate_legacy(paths, should_start_if_stopped).await,
            #[cfg(windows)]
            Service::WindowsTask => windows::migrate_legacy(paths, should_start_if_stopped).await,
        }
    }

    /// Called early in `pidash __run` (standard non-isolated installs only,
    /// before opening IPC or cloud connections): if the OS started this binary
    /// under the legacy Pi Dash service (for example after 0.1.39 ran
    /// `pidash update --restart` or auto-updated before a reboot), replace the
    /// legacy service with the Open Dash service, start the Open Dash service,
    /// and return [`HandoffOutcome::HandedOff`] so this process exits cleanly
    /// and only one daemon runs.
    pub async fn handoff_if_launched_under_legacy(
        &self,
        paths: &Paths,
        service_unit_arg: Option<&str>,
    ) -> HandoffOutcome {
        let _ = service_unit_arg;
        match self {
            #[cfg(target_os = "linux")]
            Service::Systemd => systemd::handoff_if_launched_under_legacy(paths).await,
            #[cfg(target_os = "macos")]
            Service::Launchd => launchd::handoff_if_launched_under_legacy(paths).await,
            #[cfg(windows)]
            Service::WindowsTask => {
                windows::handoff_if_launched_under_legacy(paths, service_unit_arg).await
            }
        }
    }

    pub async fn uninstall(&self, paths: &Paths) -> Result<()> {
        match self {
            #[cfg(target_os = "linux")]
            Service::Systemd => systemd::uninstall(paths).await,
            #[cfg(target_os = "macos")]
            Service::Launchd => launchd::uninstall(paths).await,
            #[cfg(windows)]
            Service::WindowsTask => windows::uninstall(paths).await,
        }
    }

    pub async fn start(&self) -> Result<()> {
        match self {
            #[cfg(target_os = "linux")]
            Service::Systemd => systemd::start().await,
            #[cfg(target_os = "macos")]
            Service::Launchd => launchd::start().await,
            #[cfg(windows)]
            Service::WindowsTask => windows::start().await,
        }
    }

    pub async fn stop(&self) -> Result<()> {
        match self {
            #[cfg(target_os = "linux")]
            Service::Systemd => systemd::stop().await,
            #[cfg(target_os = "macos")]
            Service::Launchd => launchd::stop().await,
            #[cfg(windows)]
            Service::WindowsTask => windows::stop().await,
        }
    }

    pub async fn status(&self) -> Result<String> {
        match self {
            #[cfg(target_os = "linux")]
            Service::Systemd => systemd::status().await,
            #[cfg(target_os = "macos")]
            Service::Launchd => launchd::status().await,
            #[cfg(windows)]
            Service::WindowsTask => windows::status().await,
        }
    }

    /// Inspect service-manager state and, when the daemon recently
    /// died with a problematic exit, return a human-readable diagnosis.
    /// Returns `None` when the daemon is up, the service backend has
    /// nothing useful to add, or the previous exit looked clean.
    /// Called by `restart_and_verify` when IPC verification times out
    /// so users see the actual cause (signal, exit code, missing
    /// dependency) instead of just "Daemon did not answer IPC."
    pub async fn diagnose_recent_exit(&self) -> Option<String> {
        match self {
            #[cfg(target_os = "linux")]
            Service::Systemd => systemd::diagnose_recent_exit().await,
            #[cfg(target_os = "macos")]
            Service::Launchd => launchd::diagnose_recent_exit().await,
            #[cfg(windows)]
            Service::WindowsTask => windows::diagnose_recent_exit().await,
        }
    }

    /// After `restart_and_verify`'s IPC wait times out, report whether the
    /// daemon's most recent exit is the kind a bounded restart retry is
    /// likely to clear. Today that's exactly the macOS AMFI
    /// SIGKILL-on-first-exec race after a binary swap (PDASHOSS01-164):
    /// launchd exec's the freshly-written binary, AMFI kills it before it
    /// serves IPC, but the very next exec succeeds. systemd and Windows have
    /// no analogous transient-startup-kill mode, so they never ask for a
    /// retry and their restart behavior is unchanged.
    pub async fn recent_exit_is_retryable(&self) -> bool {
        match self {
            #[cfg(target_os = "linux")]
            Service::Systemd => false,
            #[cfg(target_os = "macos")]
            Service::Launchd => launchd::recent_exit_is_retryable().await,
            #[cfg(windows)]
            Service::WindowsTask => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// An existing unit is left alone — the rule that keeps `pidash restart`
    /// from clobbering a plist/unit an operator edited by hand.
    #[tokio::test]
    async fn absent_helper_does_not_rewrite_existing_unit() {
        let dir = tempfile::tempdir().unwrap();
        let unit = dir.path().join("opendash.service");
        std::fs::write(&unit, "[Unit]\n").unwrap();
        let writes = AtomicUsize::new(0);

        let rewrote = rewrite_unit_if_absent(&unit, || async {
            writes.fetch_add(1, Ordering::SeqCst);
            Ok(())
        })
        .await
        .unwrap();

        assert!(!rewrote);
        assert_eq!(writes.load(Ordering::SeqCst), 0, "must not rewrite");
        assert_eq!(std::fs::read_to_string(&unit).unwrap(), "[Unit]\n");
    }

    /// The regression this exists for: a missing unit is rewritten rather
    /// than left for `enable`/`bootstrap` to fail on.
    #[tokio::test]
    async fn absent_helper_rewrites_missing_unit() {
        let dir = tempfile::tempdir().unwrap();
        let unit = dir.path().join("opendash.service");
        let writes = AtomicUsize::new(0);

        let rewrote = rewrite_unit_if_absent(&unit, || async {
            writes.fetch_add(1, Ordering::SeqCst);
            Ok(())
        })
        .await
        .unwrap();

        assert!(rewrote);
        assert_eq!(writes.load(Ordering::SeqCst), 1);
    }

    /// A failing write propagates instead of reporting a repair that didn't
    /// happen — the caller logs it and lets the start attempt produce the
    /// actionable error.
    #[tokio::test]
    async fn absent_helper_propagates_write_failure() {
        let dir = tempfile::tempdir().unwrap();
        let unit = dir.path().join("opendash.service");

        let err = rewrite_unit_if_absent(&unit, || async {
            anyhow::bail!("permission denied");
        })
        .await
        .unwrap_err();

        assert!(err.to_string().contains("permission denied"));
    }

    #[test]
    fn migration_plan_covers_all_four_states() {
        assert_eq!(
            plan_migration(ServicePresence {
                current: false,
                legacy: false,
            }),
            MigrationAction::NoOpNotInstalled
        );
        assert_eq!(
            plan_migration(ServicePresence {
                current: true,
                legacy: false,
            }),
            MigrationAction::NoOpAlreadyMigrated
        );
        assert_eq!(
            plan_migration(ServicePresence {
                current: false,
                legacy: true,
            }),
            MigrationAction::ReplaceLegacy
        );
        assert_eq!(
            plan_migration(ServicePresence {
                current: true,
                legacy: true,
            }),
            MigrationAction::KeepNewRemoveLegacy
        );
    }
}

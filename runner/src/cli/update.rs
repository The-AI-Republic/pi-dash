//! `pidash update` — swap the on-disk `pidash` binary for the latest
//! release published to GitHub Releases.
//!
//! By design, this command **only swaps the file**. The currently-running
//! daemon keeps its loaded copy and is not disturbed. The new code only
//! takes effect on the next natural restart (`pidash restart`, host reboot,
//! systemd respawn after a crash). Pass `--restart` to also trigger a
//! service restart at the end.
//!
//! `--check` reports whether an update is available without performing one.
//!
//! An install updates on its own release line (design §5 "P2, rev 5";
//! [`crate::util::self_exe::Line`]): a `pidash` install from `pidash-v*`
//! (via `opendash-v`, which from rev 5 on sends it there), replacing both its
//! `pidash` and `opendash`; an `opendash` install from `opendash-v*`,
//! replacing `opendash`. Typing either command on a `pidash` install updates
//! that same install. The release is fetched at its immutable tag and
//! verified before anything is replaced (`crate::release`): its Sigstore
//! signed manifest, this target's archive against its signed digest, and the
//! archive's Open Dash Agent payload. Then, from those same verified bytes, the
//! release's Open Dash Agent is installed as a new `engine/<version>/`
//! directory beside the current one and each command is replaced with one
//! rename.
//! Nothing is downloaded a second time (the cargo-dist installer is no longer
//! run), and a release that fails any check leaves the active install as it
//! was. The running daemon keeps the engine path it resolved at start, and
//! older engine versions are left for the daemon to delete once no run uses
//! them.
//!
//! The daemon's auto-update path calls [`check_or_swap`] so the manual
//! CLI and the daemon-driven swap share one code path.
//!
//! ## Receipt requirement
//!
//! This command only works for binaries installed via `pidash-installer.sh`
//! or `opendash-installer.sh` (which write an install receipt for their
//! app). Source builds and
//! `cargo install`'d binaries lack a receipt and will get a clear error
//! suggesting they reinstall via the installer if they want self-update.

use anyhow::{Context, Result};
use axoupdater::AxoUpdater;
use clap::Args as ClapArgs;
use fs2::FileExt;
use std::fs::{self, File, OpenOptions};

use crate::RUNNER_VERSION;
use crate::util::paths::Paths;

#[derive(Debug, ClapArgs)]
pub struct Args {
    /// Only report whether an update is available; do not download or
    /// swap the binary.
    #[arg(long)]
    pub check: bool,

    /// After a successful swap, also restart the daemon so the new
    /// binary takes effect immediately. Default is to swap only and
    /// print a "run `opendash restart` to apply" hint.
    #[arg(long)]
    pub restart: bool,
}
pub async fn run(args: Args, paths: &Paths) -> Result<()> {
    let command = crate::util::self_exe::install_line().command();
    match check_or_swap(args.check, paths).await? {
        SwapOutcome::AlreadyLatest => {
            if !args.check {
                migrate_service_unit_env_best_effort().await;
            }
            println!("{command} is already on the latest version (v{RUNNER_VERSION}).");
        }
        SwapOutcome::Repaired { commands } => {
            migrate_service_unit_env_best_effort().await;
            println!(
                "{command} is already on the latest version (v{RUNNER_VERSION}); reinstalled {} from it.",
                commands.join(", ")
            );
        }
        SwapOutcome::UpdateAvailable { new_version } => {
            // --check path: print and exit without touching disk.
            println!(
                "update available: v{new_version} (running v{RUNNER_VERSION}). run `opendash update --restart` to install and apply now, or `opendash update` to install without restarting."
            );
        }
        SwapOutcome::Swapped {
            new_version,
            old_version,
        } => {
            let old = old_version.unwrap_or_else(|| RUNNER_VERSION.to_string());
            println!("installed v{new_version} (was v{old}).");
            let migrated = migrate_service_unit_env_best_effort().await;
            if args.restart {
                // On macOS, `launchd::start` falls back to `launchctl kickstart -k`
                // when the label is already loaded, which reuses launchd's cached
                // plist instead of re-reading it from disk. Bootout first when we
                // just rewrote the plist so the restarted daemon gets `OPENDASH_*`.
                #[cfg(target_os = "macos")]
                if migrated {
                    let _ = crate::service::detect().stop().await;
                }
                #[cfg(not(target_os = "macos"))]
                let _ = migrated;
                println!("restarting daemon to apply...");
                let outcome =
                    crate::service::reload::restart_and_verify_with_progress(paths, |msg| {
                        eprintln!("{msg}")
                    })
                    .await;
                if !outcome.ok {
                    anyhow::bail!(
                        "daemon restart after update did not complete cleanly: {}\n{}",
                        outcome.summary,
                        outcome.detail.unwrap_or_default()
                    );
                }
                println!("daemon restarted on the new binary ({}).", outcome.summary);
            } else {
                println!(
                    "run `opendash restart` to apply now, or let the next reboot/service restart pick it up (the running daemon is still on v{old})."
                );
            }
        }
    }
    Ok(())
}

/// Rewrite any legacy `PIDASH_*` variables in the installed service unit to
/// `OPENDASH_*` (OPENDASH-522). Best-effort: an absent or unreadable unit
/// never fails `update`. Returns `true` when the unit file was rewritten.
async fn migrate_service_unit_env_best_effort() -> bool {
    match crate::service::detect().migrate_legacy_unit().await {
        Ok(true) => {
            println!("updated service unit environment variables to OPENDASH_*.");
            true
        }
        Ok(false) => false,
        Err(e) => {
            tracing::warn!(error = %e, "could not migrate legacy service unit env vars");
            false
        }
    }
}

/// What the update flow did. `check=true` short-circuits to either
/// `AlreadyLatest` or `UpdateAvailable` without touching the binary;
/// `check=false` either confirms latest or returns `Swapped`.
#[derive(Debug)]
pub enum SwapOutcome {
    AlreadyLatest,
    /// Already on the latest version, but another command of the install
    /// (`opendash` beside `pidash`) was missing, an alias, or another
    /// version: the current release was installed again to put it right.
    Repaired {
        commands: Vec<String>,
    },
    UpdateAvailable {
        new_version: String,
    },
    Swapped {
        new_version: String,
        old_version: Option<String>,
    },
}

/// The cargo-dist updater for this install's receipt: app `pidash` or
/// `opendash`, by the install's line. For `opendash`, GitHub's "Latest"
/// release is a `pidash-v` one, which has no `opendash-installer`; the
/// updater then lists the releases and takes the newest `opendash-v` one.
fn receipt_updater(line: crate::util::self_exe::Line) -> AxoUpdater {
    AxoUpdater::new_for(line.app_name())
}

/// Shared swap entry point used by both the manual CLI and the daemon's
/// auto-update orchestration. Loads the cargo-dist install receipt, asks
/// GitHub Releases for the newest `pidash` version, and (when `check` is
/// false) installs that exact tag through [`swap_to`].
///
/// Returns an error if no install receipt exists — i.e. the user did not
/// install via `pidash-installer.sh`. That's a hard failure for the CLI
/// but the daemon's auto-update path should treat it as "skip silently"
/// since auto-swap doesn't apply to source builds.
pub async fn check_or_swap(check: bool, paths: &Paths) -> Result<SwapOutcome> {
    let _update_lock = if check {
        None
    } else {
        Some(UpdateLock::acquire(paths)?)
    };
    let mut updater = receipt_updater(crate::util::self_exe::install_line());
    updater
        .load_receipt()
        .context(
            "no install receipt found — `pidash update` only works for binaries installed via `pidash-installer.sh`. Reinstall with the installer or update manually.",
        )?;
    if !updater
        .check_receipt_is_for_this_executable()
        .context("validating cargo-dist install receipt")?
    {
        anyhow::bail!(
            "install receipt does not match this executable — refusing to self-update a binary we don't own"
        );
    }
    // Compare against the running binary, not the receipt: `pidash update`
    // installs from the verified archive itself, so the cargo-dist receipt
    // keeps the version the installer first wrote.
    updater
        .set_current_version(
            RUNNER_VERSION
                .parse()
                .context("this build's version is not a semantic version")?,
        )
        .context("setting the current pidash version")?;

    let needed = updater
        .is_update_needed()
        .await
        .context("checking GitHub releases for a newer pidash")?;
    if !needed {
        if check {
            return Ok(SwapOutcome::AlreadyLatest);
        }
        return Ok(repair_other_commands().await);
    }

    let new_version = updater
        .query_new_version()
        .await
        .context("querying latest pidash version")?
        .map(|v| v.to_string());

    if check {
        let v = new_version.unwrap_or_else(|| "(unknown)".to_string());
        return Ok(SwapOutcome::UpdateAvailable { new_version: v });
    }

    let new_version =
        new_version.context("the release service reported an update but no version for it")?;
    swap_to(&new_version).await?;
    Ok(SwapOutcome::Swapped {
        new_version,
        old_version: Some(RUNNER_VERSION.to_string()),
    })
}

/// The install's other commands (`opendash` beside `pidash`) that are not
/// this version's: missing, a symlink alias from 0.1.38–0.1.40, or a binary
/// whose `--version` names another version. `exe` is the line's own command;
/// `probe` runs `<path> --version`.
pub(crate) fn stale_commands_of(
    exe: &std::path::Path,
    version: &str,
    probe: impl Fn(&std::path::Path) -> Option<String>,
) -> Vec<std::path::PathBuf> {
    let line = crate::util::self_exe::line_of(exe);
    line.bin_names()
        .iter()
        .skip(1)
        .map(|name| exe.with_file_name(name))
        .filter(|path| {
            let Ok(meta) = path.symlink_metadata() else {
                return true;
            };
            if meta.file_type().is_symlink() {
                return true;
            }
            !probe(path).is_some_and(|line| line.split_whitespace().any(|w| w == version))
        })
        .collect()
}

/// [`stale_commands_of`] for this install.
pub fn stale_commands() -> Vec<std::path::PathBuf> {
    stale_commands_of(&crate::util::self_exe::self_exe(), RUNNER_VERSION, |path| {
        let out = std::process::Command::new(path)
            .arg("--version")
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output()
            .ok()?;
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
    })
}

/// On the latest version: put the install's other commands right when they
/// are stale (a replacement that failed during an update, or an update by
/// a runner from before rev 5 that installed `pidash` only), by installing
/// this version's release again. Best effort: a failure is reported and the
/// install stays as it is.
async fn repair_other_commands() -> SwapOutcome {
    let stale = tokio::task::spawn_blocking(stale_commands)
        .await
        .unwrap_or_default();
    if stale.is_empty() {
        return SwapOutcome::AlreadyLatest;
    }
    let commands: Vec<String> = stale
        .iter()
        .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        .collect();
    let command = crate::util::self_exe::install_line().command();
    if let Err(e) = swap_to_with(RUNNER_VERSION, Some(stale)).await {
        eprintln!(
            "{command} warning: could not reinstall {}: {e:#}",
            commands.join(", ")
        );
        return SwapOutcome::AlreadyLatest;
    }
    // Report only what is now right: a file that could not be replaced, or a
    // release without it, is still stale.
    let still = tokio::task::spawn_blocking(stale_commands)
        .await
        .unwrap_or_default();
    let fixed: Vec<String> = commands
        .into_iter()
        .filter(|name| {
            !still
                .iter()
                .any(|p| p.file_name().is_some_and(|n| n.to_string_lossy() == *name))
        })
        .collect();
    if !still.is_empty() {
        eprintln!(
            "{command} warning: could not reinstall {}",
            still
                .iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
    if fixed.is_empty() {
        SwapOutcome::AlreadyLatest
    } else {
        SwapOutcome::Repaired { commands: fixed }
    }
}

/// Download the signed release `new_version` at its immutable tag, verify
/// it, and install its Open Dash Agent and `pidash` from those exact bytes
/// (no second download by the cargo-dist installer). Any failure before the
/// final rename leaves the running install as it was.
async fn swap_to(new_version: &str) -> Result<()> {
    swap_to_with(new_version, None).await
}

/// [`swap_to`], or with `only`, a repair at the running version: from the
/// same verified release, replace just those other commands of the install
/// and leave the running binary (and the engine, already there) alone — the
/// daemon's own executable must not be swapped under it for nothing.
async fn swap_to_with(new_version: &str, only: Option<Vec<std::path::PathBuf>>) -> Result<()> {
    use crate::pidash_agent::install;
    let root = install::install_root_for_current_exe()?;
    // `opendash` on a `pidash` install resolves to its `pidash` sibling, so
    // either command updates that install, on its line.
    let exe = crate::util::self_exe::self_exe();
    let line = crate::util::self_exe::line_of(&exe);
    let base = std::env::var(install::RELEASE_DOWNLOAD_URL_ENV)
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| install::DEFAULT_RELEASE_DOWNLOAD_URL.to_string());
    let staging = install::create_staging(&root).await?;
    let result = async {
        let staged = crate::release::fetch_and_stage(
            &base,
            new_version,
            install::BUILD_TARGET,
            staging.path(),
            &crate::release::Signatures::Sigstore,
            line,
        )
        .await
        .with_context(|| format!("{} v{new_version} was not installed", line.command()))?;
        if let Some(only) = only {
            return tokio::task::spawn_blocking(move || repair_commands(&staged, &exe, &only))
                .await
                .context("the repair task panicked")?;
        }
        let root = root.clone();
        let windows = cfg!(windows);
        let linux = install::BUILD_TARGET.contains("linux");
        let outcome =
            tokio::task::spawn_blocking(move || apply_update(&staged, &root, &exe, windows, linux))
                .await
                .context("the update task panicked")??;
        for v in &outcome.installed {
            tracing::info!(version = %v, "installed Open Dash Agent for update");
        }
        for v in &outcome.already_present {
            tracing::info!(version = %v, "Open Dash Agent for update already installed");
        }
        Ok(())
    }
    .await;
    let _ = tokio::task::spawn_blocking(move || drop(staging)).await;
    result
}

/// Replace the commands in `only` (paths beside `exe`) with the staged
/// release's copies; `exe` itself is not touched.
pub(crate) fn repair_commands(
    staged: &crate::release::StagedRelease,
    exe: &std::path::Path,
    only: &[std::path::PathBuf],
) -> Result<()> {
    for (name, new) in staged.commands.iter().skip(1) {
        let target = exe.with_file_name(name);
        if only.contains(&target) {
            replace_binary(new, &target)
                .with_context(|| format!("replacing {}", target.display()))?;
        }
    }
    Ok(())
}

/// Install a staged, verified release: its Open Dash Agent first, beside the
/// one in use, then the line's command at `exe` and every other command the
/// archive carries beside it (`opendash` next to `pidash`), from the same
/// verified bytes. The engine install only adds a version directory, so if
/// replacing `exe` fails the old binary still finds its own engine.
pub(crate) fn apply_update(
    staged: &crate::release::StagedRelease,
    root: &std::path::Path,
    exe: &std::path::Path,
    windows: bool,
    linux: bool,
) -> Result<crate::pidash_agent::install::InstallOutcome> {
    remove_leftovers(exe);
    let outcome = crate::pidash_agent::install::install_from_extracted(
        &staged.extracted,
        root,
        windows,
        linux,
    )
    .with_context(|| {
        format!(
            "installing the Open Dash Agent of {} into {} (pidash was not updated)",
            staged.tag,
            root.display()
        )
    })?;
    replace_binary(&staged.binary, exe).with_context(|| {
        format!(
            "replacing {} with {} {}",
            exe.display(),
            staged.line.command(),
            staged.tag
        )
    })?;
    // The other commands of the install. A real file replaces whatever is
    // there, including the `opendash → pidash` alias 0.1.38–0.1.40 left (the
    // rename replaces the link itself, never writing through it). An
    // archive without them (a `pidash-v` release before rev 5) leaves them
    // as they are. The line's own command is already in place, so a failure
    // here is reported and the next update retries it.
    for (name, new) in staged.commands.iter().skip(1) {
        let target = exe.with_file_name(name);
        if let Err(e) = replace_binary(new, &target) {
            eprintln!(
                "{} warning: could not install {}: {e:#}",
                staged.line.command(),
                target.display()
            );
        }
    }
    Ok(outcome)
}

/// Remove what earlier updates beside `exe` could not delete while it ran:
/// `.<name>.old-<uuid>` from [`replace_binary`] on Windows, and the
/// `opendash.old` that 0.1.38–0.1.40's alias refresh left. A copy still
/// running stays locked and is left for the next update.
fn remove_leftovers(exe: &std::path::Path) {
    let Some(dir) = exe.parent() else {
        return;
    };
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let line = crate::util::self_exe::line_of(exe);
    let names: Vec<&str> = crate::util::self_exe::Line::Pidash
        .bin_names()
        .iter()
        .chain(line.bin_names())
        .copied()
        .collect();
    for entry in entries.flatten() {
        let file = entry.file_name();
        let file = file.to_string_lossy();
        // `.<name>.old-*` from replace_binary; `opendash.old` only from
        // 0.1.40's alias refresh (a user's own `pidash.old` stays).
        let ours = names
            .iter()
            .any(|n| file.starts_with(&format!(".{n}.old-")))
            || file == "opendash.old";
        if ours {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// Put a copy of `new` at `exe` with one rename, so `exe` is always either
/// the old binary or the complete new one. The copy is made beside `exe`
/// (same filesystem). On Windows a running executable cannot be overwritten
/// but can be renamed, so the old one is moved aside first and put back if
/// the new one cannot be moved in.
fn replace_binary(new: &std::path::Path, exe: &std::path::Path) -> Result<()> {
    let dir = exe
        .parent()
        .context("the pidash executable has no parent directory")?;
    let file_name = exe
        .file_name()
        .and_then(|n| n.to_str())
        .context("the pidash executable has no file name")?;
    let tmp = dir.join(format!(".{file_name}.new-{}", uuid::Uuid::new_v4()));
    let result = (|| -> Result<()> {
        fs::copy(new, &tmp)
            .with_context(|| format!("copying the new pidash to {}", tmp.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&tmp, fs::Permissions::from_mode(0o755))?;
        }
        File::open(&tmp)?.sync_all()?;
        if cfg!(windows) && exe.symlink_metadata().is_ok() {
            let old = dir.join(format!(".{file_name}.old-{}", uuid::Uuid::new_v4()));
            fs::rename(exe, &old)
                .with_context(|| format!("moving the running {} aside", exe.display()))?;
            if let Err(err) = fs::rename(&tmp, exe) {
                let _ = fs::rename(&old, exe);
                return Err(err)
                    .with_context(|| format!("moving the new pidash to {}", exe.display()));
            }
            // Still running; Windows lets it be deleted only after it exits.
            let _ = fs::remove_file(&old);
        } else {
            fs::rename(&tmp, exe)
                .with_context(|| format!("moving the new pidash to {}", exe.display()))?;
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

/// Verify the release staged in `staging` (see
/// [`crate::release::stage_from_dir`]) and, only if every check passes,
/// apply it: the same two steps [`swap_to`] runs after downloading, without
/// the network. A release that fails any check changes nothing under `root`
/// and leaves `exe` as it was.
#[cfg(test)]
pub(crate) async fn update_from_dir(
    staging: &std::path::Path,
    version: &str,
    target: &str,
    root: &std::path::Path,
    exe: &std::path::Path,
    signatures: &crate::release::Signatures,
) -> Result<crate::pidash_agent::install::InstallOutcome> {
    let line = crate::util::self_exe::line_of(exe);
    let staged = crate::release::stage_from_dir(staging, version, target, signatures, line).await?;
    let (root, exe) = (root.to_path_buf(), exe.to_path_buf());
    let (windows, linux) = (target.contains("windows"), target.contains("linux"));
    tokio::task::spawn_blocking(move || apply_update(&staged, &root, &exe, windows, linux))
        .await
        .context("the update task panicked")?
}

struct UpdateLock {
    file: File,
}

impl UpdateLock {
    fn acquire(paths: &Paths) -> Result<Self> {
        fs::create_dir_all(&paths.data_dir)
            .with_context(|| format!("creating update lock dir {:?}", paths.data_dir))?;
        let lock_path = paths.data_dir.join(".update.lock");
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&lock_path)
            .with_context(|| format!("opening update lock {lock_path:?}"))?;
        file.lock_exclusive()
            .with_context(|| format!("locking update lock {lock_path:?}"))?;
        Ok(Self { file })
    }
}

impl Drop for UpdateLock {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::release::Signatures;
    use crate::release::tests::{
        AGENT, NEW_PIDASH, Payload, TARGET, VERSION, good_release, write_archive, write_manifest,
    };
    use std::path::Path;

    const OLD_PIDASH: &[u8] = b"old pidash binary";
    const OLD_AGENT: &str = "0.150.0";

    /// An active install: `bin/pidash` and a complete engine `OLD_AGENT`.
    fn active_install(top: &Path) -> (std::path::PathBuf, std::path::PathBuf) {
        let exe = top.join("bin/pidash");
        fs::create_dir_all(exe.parent().unwrap()).unwrap();
        fs::write(&exe, OLD_PIDASH).unwrap();
        let root = top.join("lib/pidash/engine");
        let old = root.join(OLD_AGENT);
        fs::create_dir_all(&old).unwrap();
        fs::write(old.join("pidash-agent-engine"), b"old engine").unwrap();
        fs::write(old.join("bwrap"), b"old helper").unwrap();
        (exe, root)
    }

    /// The other command beside `pidash` is stale when missing, an alias,
    /// or another version; `opendash` alone has no other command.
    #[test]
    fn stale_commands_are_missing_aliases_or_other_versions() {
        use crate::util::self_exe::{opendash_bin_name, pidash_bin_name};
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join(pidash_bin_name());
        let other = dir.path().join(opendash_bin_name());
        fs::write(&exe, b"p").unwrap();
        let probe = |v: &'static str| move |_: &Path| Some(format!("opendash {v}"));
        assert_eq!(
            stale_commands_of(&exe, "0.1.41", probe("0.1.41")),
            vec![other.clone()]
        );
        fs::write(&other, b"o").unwrap();
        assert!(stale_commands_of(&exe, "0.1.41", probe("0.1.41")).is_empty());
        assert_eq!(
            stale_commands_of(&exe, "0.1.41", probe("0.1.40")),
            vec![other.clone()]
        );
        assert_eq!(
            stale_commands_of(&exe, "0.1.41", |_: &Path| None),
            vec![other.clone()]
        );
        #[cfg(unix)]
        {
            fs::remove_file(&other).unwrap();
            std::os::unix::fs::symlink(&exe, &other).unwrap();
            assert_eq!(
                stale_commands_of(&exe, "0.1.41", probe("0.1.41")),
                vec![other.clone()]
            );
            fs::remove_file(&other).unwrap();
            fs::write(&other, b"o").unwrap();
        }
        fs::remove_file(&exe).unwrap();
        assert!(stale_commands_of(&other, "0.1.41", probe("0.1.40")).is_empty());
    }

    /// A repair replaces only the stale other command, never the running
    /// binary (on Linux, swapping the daemon's own exe would leave its
    /// agent pins dangling).
    #[test]
    fn a_repair_leaves_the_running_binary_alone() {
        use crate::util::self_exe::{Line, opendash_bin_name, pidash_bin_name};
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("bin");
        let new = dir.path().join("new");
        fs::create_dir_all(&bin).unwrap();
        fs::create_dir_all(&new).unwrap();
        let exe = bin.join(pidash_bin_name());
        fs::write(&exe, b"running pidash").unwrap();
        fs::write(new.join(pidash_bin_name()), b"new pidash").unwrap();
        fs::write(new.join(opendash_bin_name()), b"new opendash").unwrap();
        let staged = crate::release::StagedRelease {
            version: "0.1.41".into(),
            tag: "pidash-v0.1.41".into(),
            extracted: new.clone(),
            line: Line::Pidash,
            binary: new.join(pidash_bin_name()),
            commands: vec![
                (pidash_bin_name().into(), new.join(pidash_bin_name())),
                (opendash_bin_name().into(), new.join(opendash_bin_name())),
            ],
            agent_versions: vec![],
        };
        let other = bin.join(opendash_bin_name());
        repair_commands(&staged, &exe, std::slice::from_ref(&other)).unwrap();
        assert_eq!(fs::read(&exe).unwrap(), b"running pidash");
        assert_eq!(fs::read(&other).unwrap(), b"new opendash");
    }

    #[test]
    fn leftovers_of_earlier_updates_are_removed() {
        use crate::util::self_exe::pidash_bin_name;
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join(pidash_bin_name());
        fs::write(&exe, b"p").unwrap();
        for name in [
            ".pidash.old-1",
            ".opendash.old-2",
            ".pidash.exe.old-3",
            "opendash.old",
            "keep.old",
            ".other.old-4",
            "pidash.old",
        ] {
            fs::write(dir.path().join(name), b"x").unwrap();
        }
        remove_leftovers(&exe);
        let mut left: Vec<String> = fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        left.sort();
        let mut expected = vec![".other.old-4", "keep.old", "pidash.old", pidash_bin_name()];
        if !cfg!(windows) {
            // `.pidash.exe.old-*` is a Windows leftover only.
            expected.insert(0, ".pidash.exe.old-3");
        }
        expected.sort();
        assert_eq!(left, expected);
    }

    fn staging_in(root: &Path) -> std::path::PathBuf {
        let staging = root.join(".staging-test");
        fs::create_dir_all(&staging).unwrap();
        staging
    }

    /// Everything under `root` except the test's staging directory.
    fn engine_versions(root: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(root)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .filter(|n| !n.starts_with(".staging"))
            .collect();
        names.sort();
        names
    }

    fn assert_untouched(exe: &Path, root: &Path) {
        assert_eq!(fs::read(exe).unwrap(), OLD_PIDASH, "pidash was replaced");
        assert_eq!(engine_versions(root), vec![OLD_AGENT.to_string()]);
        assert!(crate::pidash_agent::install::is_installed(
            root, OLD_AGENT, false, true
        ));
    }

    #[tokio::test]
    async fn a_good_release_installs_the_agent_then_swaps_pidash_from_the_verified_bytes() {
        let tmp = tempfile::tempdir().unwrap();
        let (exe, root) = active_install(tmp.path());
        let staging = staging_in(&root);
        good_release(&staging);

        let outcome = update_from_dir(
            &staging,
            VERSION,
            TARGET,
            &root,
            &exe,
            &Signatures::AcceptAll,
        )
        .await
        .unwrap();
        assert_eq!(outcome.installed, vec![AGENT.to_string()]);
        assert_eq!(fs::read(&exe).unwrap(), NEW_PIDASH);
        assert!(crate::pidash_agent::install::is_installed(
            &root, AGENT, false, true
        ));
        // The old agent stays for a daemon still running it.
        assert!(crate::pidash_agent::install::is_installed(
            &root, OLD_AGENT, false, true
        ));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&exe).unwrap().permissions().mode() & 0o111,
                0o111
            );
        }
    }

    #[tokio::test]
    async fn runner_assets_pass_but_the_agent_payload_fails_and_nothing_is_replaced() {
        let tmp = tempfile::tempdir().unwrap();
        let (exe, root) = active_install(tmp.path());
        let staging = staging_in(&root);
        // The archive is signed and matches its digest; its agent payload
        // lacks the sandbox helper.
        write_archive(
            &staging,
            Payload {
                agent_helpers: false,
                ..Payload::GOOD
            },
        );
        write_manifest(
            &staging,
            crate::release::FAMILY,
            crate::release::repository(),
            &crate::release::tag_for(VERSION),
        );

        let err = update_from_dir(
            &staging,
            VERSION,
            TARGET,
            &root,
            &exe,
            &Signatures::AcceptAll,
        )
        .await
        .expect_err("the update must fail");
        assert!(format!("{err:#}").contains("Open Dash Agent"), "{err:#}");
        assert_untouched(&exe, &root);
    }

    #[tokio::test]
    async fn an_unsigned_release_replaces_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let (exe, root) = active_install(tmp.path());
        let staging = staging_in(&root);
        good_release(&staging);
        update_from_dir(
            &staging,
            VERSION,
            TARGET,
            &root,
            &exe,
            &Signatures::RejectAll,
        )
        .await
        .expect_err("the update must fail");
        assert_untouched(&exe, &root);
    }

    #[tokio::test]
    async fn a_mixed_release_replaces_nothing() {
        // A genuine older manifest beside a newer archive.
        let tmp = tempfile::tempdir().unwrap();
        let (exe, root) = active_install(tmp.path());
        let staging = staging_in(&root);
        write_archive(&staging, Payload::GOOD);
        write_manifest(
            &staging,
            crate::release::FAMILY,
            crate::release::repository(),
            &crate::release::tag_for("0.1.30"),
        );
        update_from_dir(
            &staging,
            VERSION,
            TARGET,
            &root,
            &exe,
            &Signatures::AcceptAll,
        )
        .await
        .expect_err("the update must fail");
        assert_untouched(&exe, &root);
    }

    #[tokio::test]
    async fn a_pidash_install_gets_both_commands_and_its_old_alias_is_replaced() {
        use crate::release::tests::{NEW_OPENDASH, write_line_archive};
        use crate::util::self_exe::Line;
        let tmp = tempfile::tempdir().unwrap();
        let (exe, root) = active_install(tmp.path());
        let opendash = exe.with_file_name("opendash");
        // What 0.1.38–0.1.40 left: an opendash -> pidash alias.
        #[cfg(unix)]
        std::os::unix::fs::symlink("pidash", &opendash).unwrap();
        #[cfg(not(unix))]
        fs::write(&opendash, OLD_PIDASH).unwrap();
        let staging = staging_in(&root);
        write_line_archive(
            &staging,
            Line::Pidash,
            &["pidash", "opendash"],
            Payload::GOOD,
        );
        write_manifest(
            &staging,
            crate::release::FAMILY,
            crate::release::repository(),
            &crate::release::tag_for(VERSION),
        );
        update_from_dir(
            &staging,
            VERSION,
            TARGET,
            &root,
            &exe,
            &Signatures::AcceptAll,
        )
        .await
        .unwrap();
        assert_eq!(fs::read(&exe).unwrap(), NEW_PIDASH);
        let meta = fs::symlink_metadata(&opendash).unwrap();
        assert!(
            meta.file_type().is_file(),
            "opendash must now be a real file"
        );
        assert_eq!(fs::read(&opendash).unwrap(), NEW_OPENDASH);
    }

    #[tokio::test]
    async fn an_old_pidash_archive_leaves_an_existing_alias_alone() {
        let tmp = tempfile::tempdir().unwrap();
        let (exe, root) = active_install(tmp.path());
        let opendash = exe.with_file_name("opendash");
        fs::write(&opendash, b"kept").unwrap();
        let staging = staging_in(&root);
        good_release(&staging);
        update_from_dir(
            &staging,
            VERSION,
            TARGET,
            &root,
            &exe,
            &Signatures::AcceptAll,
        )
        .await
        .unwrap();
        assert_eq!(fs::read(&exe).unwrap(), NEW_PIDASH);
        assert_eq!(fs::read(&opendash).unwrap(), b"kept");
    }

    #[tokio::test]
    async fn an_opendash_install_updates_from_its_own_release() {
        use crate::release::tests::{NEW_OPENDASH, write_line_archive, write_line_manifest};
        use crate::util::self_exe::Line;
        let tmp = tempfile::tempdir().unwrap();
        let (pidash, root) = active_install(tmp.path());
        // An opendash install: no pidash beside it.
        let exe = pidash.with_file_name("opendash");
        fs::rename(&pidash, &exe).unwrap();
        let staging = staging_in(&root);
        write_line_archive(&staging, Line::Opendash, &["opendash"], Payload::GOOD);
        write_line_manifest(
            &staging,
            Line::Opendash,
            crate::release::FAMILY,
            crate::release::repository(),
            &Line::Opendash.tag_for(VERSION),
        );
        update_from_dir(
            &staging,
            VERSION,
            TARGET,
            &root,
            &exe,
            &Signatures::AcceptAll,
        )
        .await
        .unwrap();
        assert_eq!(fs::read(&exe).unwrap(), NEW_OPENDASH);
        assert!(
            !exe.with_file_name("pidash").exists(),
            "an opendash update must not add pidash"
        );
    }
}

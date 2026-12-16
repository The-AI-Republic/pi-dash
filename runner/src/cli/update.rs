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
//! The new release is fetched at its immutable tag (`opendash-v<version>`,
//! or the legacy `pidash-v<version>` when that has no release)
//! and verified before anything is replaced (`crate::release`): its Sigstore
//! signed manifest, this target's archive against its signed digest, and the
//! archive's Open Dash Agent payload. Then, from those same verified bytes, the
//! release's Open Dash Agent is installed as a new `engine/<version>/`
//! directory beside the current one and `pidash` is replaced with one rename.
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
//! (which cargo-dist writes an install receipt for). Source builds and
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
    match check_or_swap(args.check, paths).await? {
        SwapOutcome::AlreadyLatest => {
            // `--check` never touches disk.
            if !args.check {
                ensure_installer_alias();
            }
            println!("pidash is already on the latest version (v{RUNNER_VERSION}).");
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
            if args.restart {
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

/// What the update flow did. `check=true` short-circuits to either
/// `AlreadyLatest` or `UpdateAvailable` without touching the binary;
/// `check=false` either confirms latest or returns `Swapped`.
#[derive(Debug)]
pub enum SwapOutcome {
    AlreadyLatest,
    UpdateAvailable {
        new_version: String,
    },
    Swapped {
        new_version: String,
        old_version: Option<String>,
    },
}

/// The cargo-dist updater for this install's receipt (app name `pidash`).
fn receipt_updater() -> AxoUpdater {
    AxoUpdater::new_for("pidash")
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
    let mut updater = receipt_updater();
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
        return Ok(SwapOutcome::AlreadyLatest);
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

/// Download the signed release `new_version` at its immutable tag, verify
/// it, and install its Open Dash Agent and `pidash` from those exact bytes
/// (no second download by the cargo-dist installer). Any failure before the
/// final rename leaves the running install as it was.
async fn swap_to(new_version: &str) -> Result<()> {
    use crate::pidash_agent::install;
    let root = install::install_root_for_current_exe()?;
    // The alias resolves to its `pidash` sibling, so `opendash update`
    // swaps the real binary (design §5 P2).
    let exe = crate::util::self_exe::self_exe();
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
        )
        .await
        .with_context(|| format!("pidash v{new_version} was not installed"))?;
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

/// Install a staged, verified release: its Open Dash Agent first, beside the
/// one in use, then the `pidash` binary at `exe`, from the same verified
/// bytes. The engine install only adds a version directory, so if replacing
/// `exe` fails the old `pidash` still finds its own engine.
pub(crate) fn apply_update(
    staged: &crate::release::StagedRelease,
    root: &std::path::Path,
    exe: &std::path::Path,
    windows: bool,
    linux: bool,
) -> Result<crate::pidash_agent::install::InstallOutcome> {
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
    replace_binary(&staged.binary, exe)
        .with_context(|| format!("replacing {} with pidash {}", exe.display(), staged.tag))?;
    refresh_alias(&staged.binary, exe);
    Ok(outcome)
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
        if cfg!(windows) {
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

/// Create the `opendash` alias beside this `pidash` when it is missing, for
/// installs the cargo-dist installer owns. The update that first brings a
/// version with the alias is run by the previous `pidash`, which knows
/// nothing about it, so without this an install updated in place would
/// only get `opendash` one update later. Called at daemon start and by
/// `pidash update`. Desktop-bundled, package-manager and source builds have
/// no receipt and are never touched (writing into a signed app bundle would
/// break its signature). Best-effort: never fails the caller.
pub fn ensure_installer_alias() {
    use crate::util::self_exe::{alias_bin_name, self_exe};
    let exe = self_exe();
    if exe
        .with_file_name(alias_bin_name())
        .symlink_metadata()
        .is_ok()
    {
        return;
    }
    let mut updater = receipt_updater();
    if updater.load_receipt().is_err() {
        return;
    }
    if !matches!(updater.check_receipt_is_for_this_executable(), Ok(true)) {
        return;
    }
    refresh_alias(&exe, &exe);
}

/// Refresh the `opendash` alias beside `exe` from the same verified bytes.
/// Unix: an `opendash → pidash` symlink. Windows: a real `opendash.exe`
/// copy (a running `opendash.exe` cannot be overwritten, so it is moved
/// aside first like the main binary). Best-effort with a warning: the alias
/// is a convenience, and the next update retries it.
fn refresh_alias(new: &std::path::Path, exe: &std::path::Path) {
    use crate::util::self_exe::alias_bin_name;
    let sibling = exe.with_file_name(alias_bin_name());
    if cfg!(windows) {
        if let Err(e) = refresh_alias_copy(new, &sibling) {
            eprintln!(
                "pidash warning: could not refresh {}: {e:#}",
                sibling.display()
            );
        }
        return;
    }
    let target = exe.file_name().unwrap_or_default();
    // Drop a stale entry first; removing a non-symlink that somehow landed
    // here is deliberate, like the runtime-bin pin.
    let _ = fs::remove_file(&sibling);
    #[cfg(unix)]
    let made = std::os::unix::fs::symlink(target, &sibling);
    #[cfg(not(unix))]
    let made: std::io::Result<()> = Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "no symlink support",
    ));
    if let Err(e) = made {
        eprintln!(
            "pidash warning: could not refresh {}: {e}",
            sibling.display()
        );
    }
}

/// Windows half of [`refresh_alias`]: copy `new` over `sibling`, moving a
/// running `opendash.exe` aside first. A leftover aside copy is removed when
/// it is no longer locked.
fn refresh_alias_copy(new: &std::path::Path, sibling: &std::path::Path) -> Result<()> {
    let tmp = sibling.with_extension(format!("new-{}", uuid::Uuid::new_v4()));
    fs::copy(new, &tmp)
        .with_context(|| format!("copying the new opendash to {}", tmp.display()))?;
    let result = (|| -> Result<()> {
        let aside = sibling.with_extension("old");
        let _ = fs::remove_file(&aside);
        if sibling.exists() {
            fs::rename(sibling, &aside)
                .with_context(|| format!("moving the running {} aside", sibling.display()))?;
        }
        if let Err(err) = fs::rename(&tmp, sibling) {
            let _ = fs::rename(&aside, sibling);
            return Err(err)
                .with_context(|| format!("moving the new opendash to {}", sibling.display()));
        }
        let _ = fs::remove_file(&aside);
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
    let staged = crate::release::stage_from_dir(staging, version, target, signatures).await?;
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

    #[test]
    fn refresh_alias_installs_opendash_beside_pidash() {
        use crate::util::self_exe::alias_bin_name;
        let tmp = tempfile::tempdir().unwrap();
        let exe = tmp.path().join("pidash");
        std::fs::write(&exe, b"new").unwrap();
        let new = tmp.path().join("new-pidash");
        std::fs::write(&new, b"new").unwrap();
        refresh_alias(&new, &exe);
        let sibling = tmp.path().join(alias_bin_name());
        #[cfg(unix)]
        assert_eq!(
            std::fs::read_link(&sibling).expect("alias link exists"),
            Path::new("pidash"),
            "unix alias must be an opendash -> pidash symlink"
        );
        assert_eq!(
            std::fs::read(&sibling).expect("alias readable"),
            b"new",
            "alias must resolve to the new bytes"
        );
        // Re-running over its own output changes nothing.
        refresh_alias(&new, &exe);
        assert_eq!(std::fs::read(&sibling).unwrap(), b"new");
    }
}

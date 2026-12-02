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
//! Before the swap, the new release's Pi Dash Agent is installed as a new
//! `engine/<version>/` directory beside the current one
//! (`crate::pidash_agent::install`); the running daemon keeps the engine path it
//! resolved at start, and older engine versions are left for the daemon to
//! delete once no run uses them.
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
    /// print a "run `pidash restart` to apply" hint.
    #[arg(long)]
    pub restart: bool,
}
pub async fn run(args: Args, paths: &Paths) -> Result<()> {
    match check_or_swap(args.check, paths).await? {
        SwapOutcome::AlreadyLatest => {
            println!("pidash is already on the latest version (v{RUNNER_VERSION}).");
        }
        SwapOutcome::UpdateAvailable { new_version } => {
            // --check path: print and exit without touching disk.
            println!(
                "update available: v{new_version} (running v{RUNNER_VERSION}). run `pidash update --restart` to install and apply now, or `pidash update` to install without restarting."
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
                    "run `pidash restart` to apply now, or let the next reboot/service restart pick it up (the running daemon is still on v{old})."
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

/// Shared swap entry point used by both the manual CLI and the daemon's
/// auto-update orchestration. Loads the cargo-dist install receipt,
/// queries the GitHub Releases for `pidash`, and (when `check` is false)
/// runs the platform installer in-place over the existing binary.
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
    let mut updater = AxoUpdater::new_for("pidash");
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

    // Install the new release's engine version directory beside the one in
    // use *before* replacing `pidash`: the new binary looks only for its
    // own engine version, and a running daemon keeps the path it resolved
    // at start. Older versions are left for the daemon to clean up
    // (`crate::pidash_agent::cleanup`). Without the engine the new `pidash` would
    // start without an agent, so a failure here aborts the update.
    let new_version =
        new_version.context("the release service reported an update but no version for it")?;
    install_engine_for(&new_version).await?;

    // Install exactly the release whose engine was just placed. `run` reuses
    // the release `query_new_version` fetched, but pinning the version keeps
    // that true if axoupdater ever re-queries "latest" (a release published
    // in between would otherwise get a `pidash` without its engine).
    updater.configure_version_specifier(axoupdater::UpdateRequest::SpecificVersion(
        new_version.clone(),
    ));

    let result = updater
        .run()
        .await
        .context("running cargo-dist installer to swap binary")?;
    match result {
        Some(r) => Ok(SwapOutcome::Swapped {
            new_version: r.new_version.to_string(),
            old_version: r.old_version.map(|v| v.to_string()),
        }),
        // `run` returned `Ok(None)` means it raced and another process
        // brought us up to date. Treat as already-latest.
        None => Ok(SwapOutcome::AlreadyLatest),
    }
}

async fn install_engine_for(new_version: &str) -> Result<()> {
    let root = crate::pidash_agent::install::install_root_for_current_exe()?;
    let outcome = crate::pidash_agent::install::install_release(new_version, &root)
        .await
        .with_context(|| {
            format!(
                "installing the Pi Dash Agent of v{new_version} into {} (pidash was not updated)",
                root.display()
            )
        })?;
    for v in &outcome.installed {
        tracing::info!(version = %v, root = %root.display(), "installed Pi Dash Agent for update");
    }
    for v in &outcome.already_present {
        tracing::info!(version = %v, root = %root.display(), "Pi Dash Agent for update already installed");
    }
    Ok(())
}

/// Install a staged, verified release: its Pi Dash Agent first, beside the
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
    let _ = (staged, root, exe, windows, linux);
    anyhow::bail!("not implemented")
}

/// Verify the release staged in `staging` (see
/// [`crate::release::stage_from_dir`]) and, only if every check passes,
/// apply it. A release that fails any check changes nothing under `root`
/// and leaves `exe` as it was.
pub(crate) async fn update_from_dir(
    staging: &std::path::Path,
    version: &str,
    target: &str,
    root: &std::path::Path,
    exe: &std::path::Path,
    signatures: &crate::release::Signatures,
) -> Result<crate::pidash_agent::install::InstallOutcome> {
    let _ = (staging, version, target, root, exe, signatures);
    anyhow::bail!("not implemented")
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
        assert!(crate::pidash_agent::install::is_installed(root, OLD_AGENT, false, true));
    }

    #[tokio::test]
    async fn a_good_release_installs_the_agent_then_swaps_pidash_from_the_verified_bytes() {
        let tmp = tempfile::tempdir().unwrap();
        let (exe, root) = active_install(tmp.path());
        let staging = staging_in(&root);
        good_release(&staging);

        let outcome = update_from_dir(&staging, VERSION, TARGET, &root, &exe, &Signatures::AcceptAll)
            .await
            .unwrap();
        assert_eq!(outcome.installed, vec![AGENT.to_string()]);
        assert_eq!(fs::read(&exe).unwrap(), NEW_PIDASH);
        assert!(crate::pidash_agent::install::is_installed(&root, AGENT, false, true));
        // The old agent stays for a daemon still running it.
        assert!(crate::pidash_agent::install::is_installed(&root, OLD_AGENT, false, true));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&exe).unwrap().permissions().mode() & 0o111, 0o111);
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

        let err = update_from_dir(&staging, VERSION, TARGET, &root, &exe, &Signatures::AcceptAll)
            .await
            .expect_err("the update must fail");
        assert!(format!("{err:#}").contains("Pi Dash Agent"), "{err:#}");
        assert_untouched(&exe, &root);
    }

    #[tokio::test]
    async fn an_unsigned_release_replaces_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let (exe, root) = active_install(tmp.path());
        let staging = staging_in(&root);
        good_release(&staging);
        update_from_dir(&staging, VERSION, TARGET, &root, &exe, &Signatures::RejectAll)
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
        update_from_dir(&staging, VERSION, TARGET, &root, &exe, &Signatures::AcceptAll)
            .await
            .expect_err("the update must fail");
        assert_untouched(&exe, &root);
    }
}

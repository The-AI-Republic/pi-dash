//! Install a CLI release's engine version directory.
//!
//! Every CLI release archive (`pidash-<target>.tar.xz`, `.zip` on Windows)
//! carries `engine/<version>/pidash-agent-engine[.exe]` with Codex's
//! `LICENSE`, `NOTICE` and the sandbox helpers the engine looks for beside
//! itself (`bwrap` on Linux, the two sandbox exes on Windows). The
//! cargo-dist 0.22 shell and PowerShell
//! installers only copy the package's executables into the install directory
//! and drop everything else in the archive, so the engine directory is placed
//! by `pidash` itself:
//!
//! - `pidash engine install` — run by the `install.sh` / `install.ps1`
//!   wrappers right after the cargo-dist installer, and by hand after a bare
//!   `pidash-installer.sh` / `.ps1` install;
//! - `pidash update` — for the *new* release, before the cargo-dist installer
//!   replaces `pidash`, so the new binary finds its engine on first start.
//!
//! The MSI installs the engine directory itself (`runner/wix/main.wxs`).
//!
//! The archive is fetched from the same GitHub release as `pidash`, at its
//! immutable tag, and only after the release's signed manifest verified; the
//! archive must match its signed digest and its Open Dash Agent payload must be
//! complete before anything is installed (`crate::release`). Only the
//! archive's `engine/` tree is used here; `pidash update` also installs the
//! archive's `pidash` from the same verified bytes.
//! A version directory that already holds a complete engine is never
//! touched, so a daemon running it is never given a swapped binary; a
//! binary-only directory (staged before the sandbox helpers shipped,
//! PIDESKAPP-148/109) is topped up in place instead; a new version is moved
//! into place with a single rename from a staging directory inside the
//! engine root.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

/// Base of the release download URLs: `<base>/<tag>/<asset>`, where the tag
/// is `opendash-v<version>` or the legacy `pidash-v<version>`
/// (`crate::release::tags_for`).
pub const DEFAULT_RELEASE_DOWNLOAD_URL: &str =
    concat!(env!("CARGO_PKG_REPOSITORY"), "/releases/download");

/// Overrides [`DEFAULT_RELEASE_DOWNLOAD_URL`] (a mirror). A mirror changes
/// only where the bytes come from: the signed manifest must still verify
/// against this repository's release workflow.
pub const RELEASE_DOWNLOAD_URL_ENV: &str = "OPENDASH_RELEASE_DOWNLOAD_URL";

/// Target triple this binary was built for (`build.rs`).
pub const BUILD_TARGET: &str = env!("OPENDASH_BUILD_TARGET");

/// cargo-dist's `pidash-v` archive name for a target. An install's own
/// archive depends on its line: [`crate::util::self_exe::Line::archive_name`].
pub fn archive_name(target: &str) -> String {
    crate::util::self_exe::Line::Pidash.archive_name(target)
}

/// `std::fs::canonicalize` returns `\\?\C:\...` verbatim paths on Windows,
/// which some programs (notably `tar.exe -C`) do not accept. Turn a verbatim
/// drive path back into an ordinary one; leave anything else (UNC verbatim
/// paths, non-Windows paths) as it is.
pub fn strip_verbatim_prefix(path: &Path) -> PathBuf {
    let Some(s) = path.to_str() else {
        return path.to_path_buf();
    };
    if let Some(rest) = s.strip_prefix(r"\\?\") {
        let b = rest.as_bytes();
        if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
            return PathBuf::from(rest);
        }
    }
    path.to_path_buf()
}

/// The engine root for the running executable: where a fresh install goes.
pub fn install_root_for_current_exe() -> Result<PathBuf> {
    let exe = std::env::current_exe().context("locating the pidash executable")?;
    // Follow a symlinked `pidash` to the install it belongs to.
    let exe = std::fs::canonicalize(&exe)
        .map(|p| strip_verbatim_prefix(&p))
        .unwrap_or(exe);
    let dir = exe
        .parent()
        .context("pidash executable has no parent directory")?;
    Ok(super::locate::install_root(dir, cfg!(windows)))
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct InstallOutcome {
    /// Versions completed by this call: moved into place, or topped up
    /// with missing sandbox helpers.
    pub installed: Vec<String>,
    /// Versions that were already installed and left untouched.
    pub already_present: Vec<String>,
}

fn env_or(var: &str, default: &str) -> String {
    std::env::var(var)
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| default.to_string())
}

/// Sandbox helper file names that ship beside the engine binary, per OS.
/// Tests pass the flags explicitly so every host covers every layout.
/// macOS needs none (system seatbelt).
pub(crate) fn helper_names(windows: bool, linux: bool) -> &'static [&'static str] {
    if windows {
        &[
            "codex-command-runner.exe",
            "codex-windows-sandbox-setup.exe",
        ]
    } else if linux {
        &["bwrap"]
    } else {
        &[]
    }
}

/// Whether `dir` holds a complete engine install: the binary plus every
/// sandbox helper for the platform. A binary-only directory is a leftover
/// from a release that staged only the engine (PIDESKAPP-148, PIDESKAPP-109);
/// it is topped up on the next install, never reported as installed.
pub(crate) fn version_dir_complete(dir: &Path, windows: bool, linux: bool) -> bool {
    dir.join(super::binary_name(windows)).is_file()
        && helper_names(windows, linux)
            .iter()
            .all(|helper| dir.join(helper).is_file())
}

/// Whether `root/<version>/` already holds a complete engine install.
pub fn is_installed(root: &Path, version: &str, windows: bool, linux: bool) -> bool {
    version_dir_complete(&root.join(version), windows, linux)
}

/// Download the signed release `cli_version` for this build's target, verify
/// it (`crate::release`), and install its Open Dash Agent version directories
/// under `root`. A release that fails verification installs nothing.
pub async fn install_release(cli_version: &str, root: &Path) -> Result<InstallOutcome> {
    let downloads = env_or(RELEASE_DOWNLOAD_URL_ENV, DEFAULT_RELEASE_DOWNLOAD_URL);
    install_release_from(
        &downloads,
        cli_version,
        BUILD_TARGET,
        root,
        &crate::release::Signatures::Sigstore,
        crate::util::self_exe::install_line(),
    )
    .await
}

async fn install_release_from(
    base: &str,
    cli_version: &str,
    target: &str,
    root: &Path,
    signatures: &crate::release::Signatures,
    line: crate::util::self_exe::Line,
) -> Result<InstallOutcome> {
    let windows = target.contains("windows");
    let linux = target.contains("linux");
    let staging = create_staging(root).await?;
    let result = async {
        let staged = crate::release::fetch_and_stage(
            base,
            cli_version,
            target,
            staging.path(),
            signatures,
            line,
        )
        .await?;
        let root = root.to_path_buf();
        let tag = staged.tag.clone();
        blocking(move || install_from_extracted(&staged.extracted, &root, windows, linux))
            .await
            .with_context(|| format!("installing the Open Dash Agent from {tag}"))
    }
    .await;
    // Dropping the staging directory removes it; do that off the runtime too.
    let _ = tokio::task::spawn_blocking(move || drop(staging)).await;
    result
}

/// Verify a release the caller already downloaded into `dir` (its signed
/// manifest, the manifest's Sigstore bundle and this target's archive, by
/// their asset names) exactly as [`install_release`] verifies a download, and
/// install its Open Dash Agent under `root`. `install.sh` and `install.ps1` run
/// this from the new `pidash` before they install it, so a release that fails
/// any check changes nothing. `dir` is only read.
pub async fn install_release_dir(
    dir: &Path,
    cli_version: &str,
    root: &Path,
) -> Result<InstallOutcome> {
    install_from_release_dir(
        dir,
        cli_version,
        BUILD_TARGET,
        root,
        &crate::release::Signatures::Sigstore,
        crate::util::self_exe::install_line(),
    )
    .await
}

async fn install_from_release_dir(
    dir: &Path,
    cli_version: &str,
    target: &str,
    root: &Path,
    signatures: &crate::release::Signatures,
    line: crate::util::self_exe::Line,
) -> Result<InstallOutcome> {
    let windows = target.contains("windows");
    let linux = target.contains("linux");
    // On a fresh machine the engine root and some of its parents do not
    // exist yet. The staging directory has to live inside the root (the
    // engine is moved into place with a rename), so they are created here
    // and removed again if the release is refused.
    let created_from = first_missing_ancestor(root);
    let staging = create_staging(root).await?;
    let result = async {
        // Copy into the staging directory inside `root`: the engine is moved
        // into place with a rename, and `dir` (a temp directory) may be on
        // another filesystem. A file missing here is reported by the
        // verification below, which names it.
        let (manifest_name, bundle_name) = crate::release::manifest_files(line);
        let names = [
            manifest_name.to_string(),
            bundle_name.to_string(),
            line.archive_name(target),
        ];
        {
            let (dir, staging) = (dir.to_path_buf(), staging.path().to_path_buf());
            blocking(move || {
                for name in names {
                    let src = dir.join(&name);
                    if src.is_file() {
                        std::fs::copy(&src, staging.join(&name))
                            .with_context(|| format!("copying {}", src.display()))?;
                    }
                }
                Ok(())
            })
            .await?;
        }
        let staged =
            crate::release::stage_from_dir(staging.path(), cli_version, target, signatures, line)
                .await?;
        let root = root.to_path_buf();
        let tag = staged.tag.clone();
        blocking(move || install_from_extracted(&staged.extracted, &root, windows, linux))
            .await
            .with_context(|| format!("installing the Open Dash Agent from {tag}"))
    }
    .await;
    let _ = tokio::task::spawn_blocking(move || drop(staging)).await;
    if result.is_err()
        && let Some(top) = created_from
    {
        remove_empty_dirs(root, &top);
    }
    result
}

/// The highest ancestor of `path` (or `path` itself) that does not exist,
/// or `None` when `path` already exists.
fn first_missing_ancestor(path: &Path) -> Option<PathBuf> {
    path.ancestors()
        .take_while(|p| !p.as_os_str().is_empty() && !p.exists())
        .last()
        .map(Path::to_path_buf)
}

/// Remove `path` and its parents up to and including `top`, stopping at the
/// first one that is not empty (another installer may have written there).
fn remove_empty_dirs(path: &Path, top: &Path) {
    for dir in path.ancestors() {
        if std::fs::remove_dir(dir).is_err() || dir == top {
            break;
        }
    }
}

/// A staging directory inside `root` (created if needed), removed on drop.
/// The filesystem work runs off the async runtime: the daemon calls this
/// from a tokio worker, and removing a ~95 MB staging tree or moving the
/// engine into place can block for a while on a slow disk.
pub(crate) async fn create_staging(root: &Path) -> Result<Staging> {
    let root = root.to_path_buf();
    blocking(move || {
        std::fs::create_dir_all(&root)
            .with_context(|| format!("creating engine directory {}", root.display()))?;
        Staging::create(&root)
    })
    .await
}

async fn blocking<T, F>(f: F) -> Result<T>
where
    F: FnOnce() -> Result<T> + Send + 'static,
    T: Send + 'static,
{
    tokio::task::spawn_blocking(f)
        .await
        .context("engine install task panicked")?
}

/// Every `engine/<version>/` in an extracted release archive, each checked
/// to hold a regular engine binary and every sandbox helper for the
/// platform. An archive with no engine version, or with an incomplete one,
/// is refused: this is the Open Dash Agent payload check that runs before
/// anything is installed.
pub(crate) fn payload_versions(
    extracted: &Path,
    windows: bool,
    linux: bool,
) -> Result<Vec<(String, PathBuf)>> {
    let engine_dir = find_engine_dir(extracted)
        .context("the Open Dash Agent payload is missing from the release archive")?;
    let binary_name = super::binary_name(windows);

    let mut versions: Vec<(String, PathBuf)> = Vec::new();
    for entry in std::fs::read_dir(&engine_dir)? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if super::parse_version(&name).is_none() {
            continue;
        }
        let binary = entry.path().join(binary_name);
        let is_file = std::fs::symlink_metadata(&binary)
            .map(|m| m.file_type().is_file())
            .unwrap_or(false);
        if !is_file {
            bail!(
                "release archive's engine/{name}/ has no regular {binary_name}; refusing to install it"
            );
        }
        for helper in helper_names(windows, linux) {
            let helper_path = entry.path().join(helper);
            let helper_is_file = std::fs::symlink_metadata(&helper_path)
                .map(|m| m.file_type().is_file())
                .unwrap_or(false);
            if !helper_is_file {
                bail!(
                    "release archive's engine/{name}/ has no regular {helper}; refusing to install it"
                );
            }
        }
        versions.push((name, entry.path()));
    }
    if versions.is_empty() {
        bail!("release archive's engine/ directory holds no engine version");
    }
    versions.sort();
    Ok(versions)
}

/// Move every `engine/<version>/` found in an extracted release archive into
/// `root/<version>/`. `extracted` may hold `engine/` directly (the Windows
/// zip) or inside one top-level directory (the `pidash-<target>/` of the
/// tarballs). `extracted` must be on the same filesystem as `root`.
pub fn install_from_extracted(
    extracted: &Path,
    root: &Path,
    windows: bool,
    linux: bool,
) -> Result<InstallOutcome> {
    let versions = payload_versions(extracted, windows, linux)?;
    let binary_name = super::binary_name(windows);
    let mut outcome = InstallOutcome::default();

    std::fs::create_dir_all(root)?;
    // Serialize the check-remove-rename below across installers. Without it,
    // one installer can see `dest` without its binary, another completes the
    // install, and the first then removes that complete install (or, on
    // Windows, leaves a directory with no binary). Staging and download stay
    // outside the lock; only this short move step is serialized.
    let _lock = lock_install_root(root)?;
    for (name, src) in versions {
        let dest = root.join(&name);
        if dest.join(binary_name).is_file() {
            if version_dir_complete(&dest, windows, linux) {
                outcome.already_present.push(name);
                continue;
            }
            // A binary without its helpers is a leftover from a release
            // that staged only the engine: copy the missing helpers in
            // rather than replacing a binary a daemon may be running.
            top_up_helpers(&src, &dest, windows, linux)
                .with_context(|| format!("topping up engine {name} at {}", dest.display()))?;
            outcome.installed.push(name);
            continue;
        }
        if dest.exists() {
            // A version directory without its binary is a leftover from an
            // interrupted manual copy; nothing can be running from it.
            std::fs::remove_dir_all(&dest)
                .with_context(|| format!("removing incomplete {}", dest.display()))?;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for executable in
                std::iter::once(binary_name).chain(helper_names(windows, linux).iter().copied())
            {
                std::fs::set_permissions(
                    src.join(executable),
                    std::fs::Permissions::from_mode(0o755),
                )?;
            }
        }
        if move_into_place(&src, &dest, binary_name)
            .with_context(|| format!("moving engine {name} into {}", dest.display()))?
        {
            outcome.installed.push(name);
        } else {
            outcome.already_present.push(name);
        }
    }
    Ok(outcome)
}

/// Copy any sandbox helpers missing from `dest` out of the archive's `src`,
/// with the license files that ship beside them (Codex `LICENSE`/`NOTICE`,
/// and bwrap's `bwrap.COPYING` and written source offer `bwrap.SOURCE.txt`,
/// since bwrap is LGPL-2.0-or-later). Files already in `dest` are left
/// alone, the engine binary above all: the daemon may be running it.
fn top_up_helpers(src: &Path, dest: &Path, windows: bool, linux: bool) -> Result<()> {
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let name = entry.file_name();
        let is_helper = name
            .to_str()
            .is_some_and(|n| helper_names(windows, linux).contains(&n));
        if is_helper || !entry.file_type()?.is_file() || dest.join(&name).exists() {
            continue;
        }
        std::fs::copy(entry.path(), dest.join(&name)).with_context(|| {
            format!("copying {} into {}", name.to_string_lossy(), dest.display())
        })?;
    }
    for helper in helper_names(windows, linux) {
        let helper_path = dest.join(helper);
        if helper_path.is_file() {
            continue;
        }
        std::fs::copy(src.join(helper), &helper_path)
            .with_context(|| format!("copying {helper} into {}", dest.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&helper_path, std::fs::Permissions::from_mode(0o755))?;
        }
    }
    Ok(())
}

/// Name of the lock file in the engine root. A file, and not a version name,
/// so the locator and the old-version cleanup never treat it as an engine.
pub const INSTALL_LOCK_FILE: &str = ".install.lock";

/// Hold an exclusive lock on `root/.install.lock` until the returned file is
/// dropped. Blocking: call from a blocking context.
fn lock_install_root(root: &Path) -> Result<std::fs::File> {
    use fs2::FileExt;
    let path = root.join(INSTALL_LOCK_FILE);
    let file = std::fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&path)
        .with_context(|| format!("opening engine install lock {}", path.display()))?;
    file.lock_exclusive()
        .with_context(|| format!("locking engine install lock {}", path.display()))?;
    Ok(file)
}

/// Rename a staged version directory to `dest`. `Ok(true)` when this call
/// installed it, `Ok(false)` when a concurrent installer got there first.
///
/// Nothing serializes `pidash engine install`, `pidash update` and the
/// daemon's own install, and each stages in its own directory. When two race,
/// the second rename fails (ENOTEMPTY / EEXIST, or access denied on Windows)
/// because the first already put the same version in place. A complete
/// install at `dest` is exactly what the caller wanted, so that is success.
fn move_into_place(src: &Path, dest: &Path, binary_name: &str) -> std::io::Result<bool> {
    match std::fs::rename(src, dest) {
        Ok(()) => Ok(true),
        Err(_) if dest.join(binary_name).is_file() => Ok(false),
        Err(err) => Err(err),
    }
}

fn find_engine_dir(extracted: &Path) -> Result<PathBuf> {
    let direct = extracted.join("engine");
    if direct.is_dir() {
        return Ok(direct);
    }
    let mut found = Vec::new();
    for entry in std::fs::read_dir(extracted)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            let candidate = entry.path().join("engine");
            if candidate.is_dir() {
                found.push(candidate);
            }
        }
    }
    match found.len() {
        1 => Ok(found.remove(0)),
        0 => bail!(
            "this release archive carries no engine/ directory (releases before the engine shipped with the CLI do not)"
        ),
        _ => bail!("release archive holds more than one engine/ directory"),
    }
}

/// A `.staging-<uuid>` directory inside the engine root, removed on drop.
/// Inside the root so the final move is a same-filesystem rename; the
/// leading dot and non-version name keep the locator and cleanup off it.
pub(crate) struct Staging(PathBuf);

impl Staging {
    fn create(root: &Path) -> Result<Self> {
        let path = root.join(format!(".staging-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&path)
            .with_context(|| format!("creating staging directory {}", path.display()))?;
        Ok(Self(path))
    }

    pub(crate) fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Staging {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// `tar` reads both the `.tar.xz` archives and the Windows `.zip` (bsdtar).
/// The cargo-dist installers depend on the same tool. On Windows, prefer the
/// system bsdtar: a Git-for-Windows GNU tar earlier on PATH cannot read zips.
fn tar_program() -> PathBuf {
    #[cfg(windows)]
    if let Some(root) = std::env::var_os("SystemRoot") {
        let system_tar = PathBuf::from(root).join("System32").join("tar.exe");
        if system_tar.is_file() {
            return system_tar;
        }
    }
    PathBuf::from("tar")
}

pub(crate) async fn extract(archive: &Path, into: &Path) -> Result<()> {
    let output = tokio::process::Command::new(tar_program())
        .arg("-xf")
        .arg(archive)
        .arg("-C")
        .arg(into)
        .output()
        .await
        .context("running tar to unpack the release archive")?;
    if !output.status.success() {
        bail!(
            "tar could not unpack {}: {}",
            archive.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};
    use std::fs;

    fn stage_archive_tree(top: &Path, version: &str, windows: bool, linux: bool) -> PathBuf {
        let dir = top.join("engine").join(version);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join(crate::opendash_agent::binary_name(windows)),
            b"new engine",
        )
        .unwrap();
        for helper in super::helper_names(windows, linux) {
            fs::write(dir.join(helper), b"helper").unwrap();
        }
        fs::write(dir.join("LICENSE"), b"Apache-2.0").unwrap();
        fs::write(dir.join("NOTICE"), b"notice").unwrap();
        dir
    }

    #[test]
    fn archive_names_follow_cargo_dist() {
        assert_eq!(
            archive_name("x86_64-unknown-linux-musl"),
            "pidash-x86_64-unknown-linux-musl.tar.xz"
        );
        assert_eq!(
            archive_name("x86_64-pc-windows-msvc"),
            "pidash-x86_64-pc-windows-msvc.zip"
        );
        assert!(DEFAULT_RELEASE_DOWNLOAD_URL.ends_with("/pi-dash/releases/download"));
    }

    #[test]
    fn helper_names_cover_each_os() {
        assert_eq!(
            helper_names(true, false),
            &[
                "codex-command-runner.exe",
                "codex-windows-sandbox-setup.exe"
            ]
        );
        assert_eq!(helper_names(false, true), &["bwrap"]);
        assert!(helper_names(false, false).is_empty());
        // Windows wins when both flags are set: the engine shipped for a
        // Windows CLI target is a Windows binary.
        assert_eq!(
            helper_names(true, true),
            &[
                "codex-command-runner.exe",
                "codex-windows-sandbox-setup.exe"
            ]
        );
    }

    #[test]
    fn a_binary_only_install_is_not_installed_until_helpers_arrive() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("engine");
        let dir = root.join("0.153.4");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("pidash-agent-engine"), b"engine").unwrap();
        // Linux and Windows both require helpers; macOS does not.
        assert!(!is_installed(&root, "0.153.4", false, true));
        assert!(is_installed(&root, "0.153.4", false, false));
        fs::write(dir.join("bwrap"), b"helper").unwrap();
        assert!(is_installed(&root, "0.153.4", false, true));

        let windows_root = tmp.path().join("engine-windows");
        let windows_dir = windows_root.join("0.153.4");
        fs::create_dir_all(&windows_dir).unwrap();
        fs::write(windows_dir.join("pidash-agent-engine.exe"), b"engine").unwrap();
        assert!(!is_installed(&windows_root, "0.153.4", true, false));
        fs::write(windows_dir.join("codex-command-runner.exe"), b"helper").unwrap();
        assert!(!is_installed(&windows_root, "0.153.4", true, false));
        fs::write(
            windows_dir.join("codex-windows-sandbox-setup.exe"),
            b"helper",
        )
        .unwrap();
        assert!(is_installed(&windows_root, "0.153.4", true, false));
    }

    #[test]
    fn an_archive_without_helpers_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let extracted = tmp.path().join("x");
        let dir = extracted.join("engine").join("0.153.4");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("pidash-agent-engine"), b"engine").unwrap();
        let root = tmp.path().join("engine-root");
        let err = install_from_extracted(&extracted, &root, false, true).unwrap_err();
        assert!(err.to_string().contains("no regular bwrap"), "{err}");
    }

    #[test]
    fn a_binary_only_install_is_topped_up_without_replacing_the_binary() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("engine");
        let current = root.join("0.153.4");
        fs::create_dir_all(&current).unwrap();
        fs::write(current.join("pidash-agent-engine"), b"running engine").unwrap();
        let extracted = tmp.path().join("x");
        stage_archive_tree(&extracted, "0.153.4", false, true);

        let outcome = install_from_extracted(&extracted, &root, false, true).unwrap();
        assert_eq!(outcome.installed, vec!["0.153.4".to_string()]);
        assert_eq!(
            fs::read(current.join("pidash-agent-engine")).unwrap(),
            b"running engine"
        );
        assert_eq!(fs::read(current.join("bwrap")).unwrap(), b"helper");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(current.join("bwrap"))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o111, 0o111);
        }
    }

    #[test]
    fn a_top_up_brings_the_license_files_that_ship_with_the_helpers() {
        // bwrap is LGPL-2.0-or-later: wherever it lands, its license text and
        // written source offer land beside it. Files already present stay.
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("engine");
        let current = root.join("0.153.4");
        fs::create_dir_all(&current).unwrap();
        fs::write(current.join("pidash-agent-engine"), b"running engine").unwrap();
        fs::write(current.join("NOTICE"), b"kept notice").unwrap();
        let extracted = tmp.path().join("x");
        let src = stage_archive_tree(&extracted, "0.153.4", false, true);
        fs::write(src.join("bwrap.COPYING"), b"LGPL").unwrap();
        fs::write(src.join("bwrap.SOURCE.txt"), b"source offer").unwrap();

        install_from_extracted(&extracted, &root, false, true).unwrap();
        assert_eq!(fs::read(current.join("bwrap.COPYING")).unwrap(), b"LGPL");
        assert_eq!(
            fs::read(current.join("bwrap.SOURCE.txt")).unwrap(),
            b"source offer"
        );
        assert_eq!(fs::read(current.join("LICENSE")).unwrap(), b"Apache-2.0");
        assert_eq!(fs::read(current.join("NOTICE")).unwrap(), b"kept notice");
        assert_eq!(
            fs::read(current.join("pidash-agent-engine")).unwrap(),
            b"running engine"
        );
    }

    #[test]
    fn installs_from_a_tarball_layout_beside_the_old_version() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("lib/pidash/engine");
        let old = root.join("0.150.0");
        fs::create_dir_all(&old).unwrap();
        fs::write(old.join("pidash-agent-engine"), b"old engine").unwrap();

        let extracted = root.join(".staging-test/x");
        stage_archive_tree(
            &extracted.join("pidash-x86_64-unknown-linux-gnu"),
            "0.153.4",
            false,
            false,
        );

        let outcome = install_from_extracted(&extracted, &root, false, false).unwrap();
        assert_eq!(outcome.installed, vec!["0.153.4".to_string()]);
        let new = root.join("0.153.4");
        assert_eq!(
            fs::read(new.join("pidash-agent-engine")).unwrap(),
            b"new engine"
        );
        assert!(new.join("LICENSE").is_file() && new.join("NOTICE").is_file());
        // The old version is left for the daemon's cleanup.
        assert_eq!(
            fs::read(old.join("pidash-agent-engine")).unwrap(),
            b"old engine"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(new.join("pidash-agent-engine"))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o111, 0o111);
        }
    }

    #[test]
    fn installs_from_a_zip_layout() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("bin/engine");
        let extracted = root.join(".staging-test/x");
        stage_archive_tree(&extracted, "0.153.4", true, false);

        let outcome = install_from_extracted(&extracted, &root, true, false).unwrap();
        assert_eq!(outcome.installed, vec!["0.153.4".to_string()]);
        assert!(root.join("0.153.4/pidash-agent-engine.exe").is_file());
    }

    #[test]
    fn an_installed_version_is_never_replaced() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("engine");
        let current = root.join("0.153.4");
        fs::create_dir_all(&current).unwrap();
        fs::write(current.join("pidash-agent-engine"), b"running engine").unwrap();
        let extracted = tmp.path().join("x");
        stage_archive_tree(&extracted, "0.153.4", false, false);

        let outcome = install_from_extracted(&extracted, &root, false, false).unwrap();
        assert_eq!(outcome.already_present, vec!["0.153.4".to_string()]);
        assert!(outcome.installed.is_empty());
        assert_eq!(
            fs::read(current.join("pidash-agent-engine")).unwrap(),
            b"running engine"
        );
    }

    #[test]
    fn losing_a_rename_race_to_a_complete_install_is_success() {
        let tmp = tempfile::tempdir().unwrap();
        let binary = crate::opendash_agent::binary_name(false);
        let src = stage_archive_tree(&tmp.path().join("x"), "0.153.4", false, false);
        // Another installer's rename landed after our pre-check.
        let dest = tmp.path().join("root").join("0.153.4");
        fs::create_dir_all(&dest).unwrap();
        fs::write(dest.join(binary), b"winner").unwrap();

        assert!(!move_into_place(&src, &dest, binary).unwrap());
        assert_eq!(fs::read(dest.join(binary)).unwrap(), b"winner");
    }

    #[test]
    fn a_failed_rename_onto_an_incomplete_dir_is_still_an_error() {
        let tmp = tempfile::tempdir().unwrap();
        let binary = crate::opendash_agent::binary_name(false);
        let src = stage_archive_tree(&tmp.path().join("x"), "0.153.4", false, false);
        let dest = tmp.path().join("root").join("0.153.4");
        fs::create_dir_all(&dest).unwrap();
        fs::write(dest.join("partial"), b"x").unwrap();

        assert!(move_into_place(&src, &dest, binary).is_err());
    }

    #[test]
    fn a_rename_into_an_empty_slot_installs() {
        let tmp = tempfile::tempdir().unwrap();
        let binary = crate::opendash_agent::binary_name(false);
        let src = stage_archive_tree(&tmp.path().join("x"), "0.153.4", false, false);
        let root = tmp.path().join("root");
        fs::create_dir_all(&root).unwrap();
        assert!(move_into_place(&src, &root.join("0.153.4"), binary).unwrap());
        assert!(root.join("0.153.4").join(binary).is_file());
    }

    #[test]
    fn an_incomplete_version_dir_is_replaced() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("engine");
        fs::create_dir_all(root.join("0.153.4")).unwrap();
        fs::write(root.join("0.153.4/LICENSE"), b"partial").unwrap();
        let extracted = root.join(".staging-test/x");
        stage_archive_tree(&extracted, "0.153.4", false, false);

        let outcome = install_from_extracted(&extracted, &root, false, false).unwrap();
        assert_eq!(outcome.installed, vec!["0.153.4".to_string()]);
        assert!(root.join("0.153.4/pidash-agent-engine").is_file());
    }

    #[test]
    fn the_move_step_waits_for_another_installer_holding_the_lock() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("engine");
        fs::create_dir_all(root.join("0.153.4")).unwrap();
        fs::write(root.join("0.153.4/LICENSE"), b"partial").unwrap();
        let extracted = root.join(".staging-a/x");
        stage_archive_tree(&extracted, "0.153.4", false, false);

        // Another installer is mid-move: it holds the lock and is about to
        // complete 0.153.4.
        let held = lock_install_root(&root).unwrap();
        let (r, e) = (root.clone(), extracted.clone());
        let waiter = std::thread::spawn(move || install_from_extracted(&e, &r, false, false));
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert_eq!(
            fs::read(root.join("0.153.4/LICENSE")).unwrap(),
            b"partial",
            "the waiting installer must not touch the version dir while the lock is held"
        );
        fs::write(root.join("0.153.4/pidash-agent-engine"), b"winner").unwrap();
        drop(held);

        let outcome = waiter.join().unwrap().unwrap();
        assert_eq!(outcome.already_present, vec!["0.153.4".to_string()]);
        assert_eq!(
            fs::read(root.join("0.153.4/pidash-agent-engine")).unwrap(),
            b"winner"
        );
    }

    #[test]
    fn racing_installers_over_an_incomplete_dir_all_succeed() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("engine");
        fs::create_dir_all(root.join("0.153.4")).unwrap();
        fs::write(root.join("0.153.4/LICENSE"), b"partial").unwrap();
        let handles: Vec<_> = (0..8)
            .map(|i| {
                let extracted = root.join(format!(".staging-{i}/x"));
                stage_archive_tree(&extracted, "0.153.4", false, false);
                let root = root.clone();
                std::thread::spawn(move || install_from_extracted(&extracted, &root, false, false))
            })
            .collect();
        let mut installed = 0;
        for h in handles {
            installed += h.join().unwrap().unwrap().installed.len();
        }
        assert_eq!(installed, 1, "exactly one installer moves the version in");
        assert!(root.join("0.153.4/pidash-agent-engine").is_file());
    }

    #[test]
    fn an_archive_without_an_engine_is_an_error() {
        let tmp = tempfile::tempdir().unwrap();
        let extracted = tmp.path().join("x/pidash-x86_64-unknown-linux-gnu");
        fs::create_dir_all(&extracted).unwrap();
        fs::write(extracted.join("pidash"), b"cli").unwrap();
        let err = install_from_extracted(
            &tmp.path().join("x"),
            &tmp.path().join("engine"),
            false,
            false,
        )
        .unwrap_err();
        assert!(format!("{err:#}").contains("no engine/"), "{err:#}");
    }

    #[test]
    fn a_version_dir_without_the_binary_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let extracted = tmp.path().join("x");
        fs::create_dir_all(extracted.join("engine/0.153.4")).unwrap();
        fs::write(extracted.join("engine/0.153.4/LICENSE"), b"x").unwrap();
        let root = tmp.path().join("engine-root");
        assert!(install_from_extracted(&extracted, &root, false, false).is_err());
        assert!(!root.join("0.153.4").exists());
    }

    #[test]
    fn non_version_entries_in_the_archive_are_skipped() {
        let tmp = tempfile::tempdir().unwrap();
        let extracted = tmp.path().join("x");
        stage_archive_tree(&extracted, "0.153.4", false, false);
        fs::create_dir_all(extracted.join("engine/not-a-version")).unwrap();
        let root = tmp.path().join("engine-root");
        let outcome = install_from_extracted(&extracted, &root, false, false).unwrap();
        assert_eq!(outcome.installed, vec!["0.153.4".to_string()]);
        assert!(!root.join("not-a-version").exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn extract_unpacks_a_tarball_with_the_system_tar() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("src");
        stage_archive_tree(
            &src.join("pidash-x86_64-unknown-linux-gnu"),
            "0.153.4",
            false,
            true,
        );
        let archive = tmp.path().join("a.tar.gz");
        let status = std::process::Command::new("tar")
            .arg("-czf")
            .arg(&archive)
            .arg("-C")
            .arg(&src)
            .arg("pidash-x86_64-unknown-linux-gnu")
            .status()
            .unwrap();
        assert!(status.success());

        let into = tmp.path().join("x");
        fs::create_dir_all(&into).unwrap();
        extract(&archive, &into).await.unwrap();
        let outcome =
            install_from_extracted(&into, &tmp.path().join("engine"), false, true).unwrap();
        assert_eq!(outcome.installed, vec!["0.153.4".to_string()]);
    }

    /// Serve `files` (path -> body) over plain HTTP/1.1 on localhost; returns
    /// the base URL. Enough of a server for reqwest's GETs.
    #[cfg(unix)]
    async fn serve(files: Vec<(String, Vec<u8>)>) -> String {
        serve_with_status(files, Vec::new()).await
    }

    /// [`serve`], but every path in `statuses` answers with that status line
    /// and an empty body.
    #[cfg(unix)]
    async fn serve_with_status(
        files: Vec<(String, Vec<u8>)>,
        statuses: Vec<(String, &'static str)>,
    ) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    return;
                };
                let files = files.clone();
                let statuses = statuses.clone();
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 8192];
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]).to_string();
                    let path = req.split_whitespace().nth(1).unwrap_or("").to_string();
                    let (status, body) =
                        if let Some((_, s)) = statuses.iter().find(|(p, _)| *p == path) {
                            (*s, Vec::new())
                        } else {
                            match files.iter().find(|(p, _)| *p == path) {
                                Some((_, b)) => ("200 OK", b.clone()),
                                None => ("404 Not Found", Vec::new()),
                            }
                        };
                    let head = format!(
                        "HTTP/1.1 {status}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = sock.write_all(head.as_bytes()).await;
                    let _ = sock.write_all(&body).await;
                    let _ = sock.shutdown().await;
                });
            }
        });
        format!("http://{addr}")
    }

    /// The files of a runner release `opendash-v<cli_version>` carrying
    /// `body` as this target's archive, served at `/<tag>/<name>`, with a
    /// manifest over `signed` (the archive's bytes as the release signed
    /// them).
    #[cfg(unix)]
    fn release_files(
        cli_version: &str,
        target: &str,
        body: Vec<u8>,
        signed: &[u8],
    ) -> Vec<(String, Vec<u8>)> {
        let tag = crate::release::tag_for(cli_version);
        release_files_at(&tag, &tag, target, body, signed)
    }

    /// [`release_files`] served at `/<tag>/<name>`, with a manifest that
    /// names `manifest_tag`.
    #[cfg(unix)]
    fn release_files_at(
        tag: &str,
        manifest_tag: &str,
        target: &str,
        body: Vec<u8>,
        signed: &[u8],
    ) -> Vec<(String, Vec<u8>)> {
        let manifest = serde_json::json!({
            "schema": 1,
            "family": "runner",
            "repository": crate::release::repository(),
            "tag": manifest_tag,
            "commit": "0123456789abcdef0123456789abcdef01234567",
            "assets": {
                archive_name(target): {
                    "sha256": format!("{:x}", Sha256::digest(signed)),
                    "size": signed.len(),
                }
            },
        });
        vec![
            (
                format!("/{tag}/{}", crate::release::MANIFEST_NAME),
                serde_json::to_vec(&manifest).unwrap(),
            ),
            (
                format!("/{tag}/{}", crate::release::BUNDLE_NAME),
                b"{}".to_vec(),
            ),
            (format!("/{tag}/{}", archive_name(target)), body),
        ]
    }

    #[cfg(unix)]
    fn tarball_with_pidash(target: &str, version: &str) -> Vec<u8> {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("src");
        let top = src.join(format!("pidash-{target}"));
        stage_archive_tree(&top, version, false, true);
        fs::write(top.join("pidash"), b"pidash").unwrap();
        let archive = tmp.path().join("a.tar.gz");
        let status = std::process::Command::new("tar")
            .arg("-czf")
            .arg(&archive)
            .arg("-C")
            .arg(&src)
            .arg(format!("pidash-{target}"))
            .status()
            .unwrap();
        assert!(status.success());
        fs::read(archive).unwrap()
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn install_release_verifies_the_signed_release_and_installs() {
        let target = "x86_64-unknown-linux-gnu";
        let body = tarball_with_pidash(target, "0.153.4");
        let base = serve(release_files("0.1.30", target, body.clone(), &body)).await;

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("lib/pidash/engine");
        let outcome = install_release_from(
            &base,
            "0.1.30",
            target,
            &root,
            &crate::release::Signatures::AcceptAll,
            crate::util::self_exe::Line::Pidash,
        )
        .await
        .unwrap();
        assert_eq!(outcome.installed, vec!["0.153.4".to_string()]);
        assert!(root.join("0.153.4/pidash-agent-engine").is_file());
        assert!(root.join("0.153.4/bwrap").is_file());
        // Staging is cleaned up; only the version directory (and the
        // install lock file) remain.
        let mut names: Vec<_> = fs::read_dir(&root)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        assert_eq!(
            names,
            vec![INSTALL_LOCK_FILE.to_string(), "0.153.4".to_string()]
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn install_release_refuses_an_archive_that_is_not_the_signed_one() {
        let target = "x86_64-unknown-linux-gnu";
        let body = tarball_with_pidash(target, "0.153.4");
        let base = serve(release_files("0.1.30", target, body, b"other bytes")).await;

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("engine");
        let err = install_release_from(
            &base,
            "0.1.30",
            target,
            &root,
            &crate::release::Signatures::AcceptAll,
            crate::util::self_exe::Line::Pidash,
        )
        .await
        .unwrap_err();
        assert!(format!("{err:#}").contains("digest mismatch"), "{err:#}");
        assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn install_release_refuses_an_unsigned_release_before_downloading_the_archive() {
        let target = "x86_64-unknown-linux-gnu";
        // Only the manifest and bundle are served: an archive download
        // would 404, so the error proves the signature check came first.
        let mut files = release_files("0.1.30", target, Vec::new(), b"x");
        files.pop();
        let base = serve(files).await;

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("engine");
        let err = install_release_from(
            &base,
            "0.1.30",
            target,
            &root,
            &crate::release::Signatures::RejectAll,
            crate::util::self_exe::Line::Pidash,
        )
        .await
        .unwrap_err();
        assert!(format!("{err:#}").contains("does not verify"), "{err:#}");
        assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn install_release_has_no_unsigned_fallback() {
        // A release with only the old `.sha256` sidecar and no signed
        // manifest is refused.
        let target = "x86_64-unknown-linux-gnu";
        let body = tarball_with_pidash(target, "0.153.4");
        let digest = format!("{:x}", Sha256::digest(&body));
        let asset = format!("/pidash-v0.1.30/{}", archive_name(target));
        let base = serve(vec![
            (asset.clone(), body),
            (
                format!("{asset}.sha256"),
                format!("{digest} *x\n").into_bytes(),
            ),
        ])
        .await;

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("engine");
        let err = install_release_from(
            &base,
            "0.1.30",
            target,
            &root,
            &crate::release::Signatures::AcceptAll,
            crate::util::self_exe::Line::Pidash,
        )
        .await
        .unwrap_err();
        assert!(
            format!("{err:#}").contains(crate::release::MANIFEST_NAME),
            "{err:#}"
        );
        assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn install_release_fetches_the_opendash_tag_first() {
        // Both tags are published; the Open Dash one is used. The legacy
        // release here would fail its digest check, so using it would fail.
        let target = "x86_64-unknown-linux-gnu";
        let body = tarball_with_pidash(target, "0.153.4");
        let mut files = release_files("0.1.40", target, body.clone(), &body);
        let legacy = crate::release::legacy_tag_for("0.1.40");
        files.extend(release_files_at(&legacy, &legacy, target, body, b"other"));
        let base = serve(files).await;

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("engine");
        let outcome = install_release_from(
            &base,
            "0.1.40",
            target,
            &root,
            &crate::release::Signatures::AcceptAll,
            crate::util::self_exe::Line::Pidash,
        )
        .await
        .unwrap();
        assert_eq!(outcome.installed, vec!["0.153.4".to_string()]);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn install_release_falls_back_to_the_legacy_tag_on_404() {
        // A release published only under `pidash-v<version>`.
        let target = "x86_64-unknown-linux-gnu";
        let body = tarball_with_pidash(target, "0.153.4");
        let legacy = crate::release::legacy_tag_for("0.1.40");
        let base = serve(release_files_at(
            &legacy,
            &legacy,
            target,
            body.clone(),
            &body,
        ))
        .await;

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("engine");
        let outcome = install_release_from(
            &base,
            "0.1.40",
            target,
            &root,
            &crate::release::Signatures::AcceptAll,
            crate::util::self_exe::Line::Pidash,
        )
        .await
        .unwrap();
        assert_eq!(outcome.installed, vec!["0.153.4".to_string()]);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn install_release_does_not_fall_back_on_other_errors() {
        // Only a 404 means "no release at this tag". A server error at the
        // Open Dash tag stops the install, though the legacy tag is good.
        let target = "x86_64-unknown-linux-gnu";
        let body = tarball_with_pidash(target, "0.153.4");
        let legacy = crate::release::legacy_tag_for("0.1.40");
        let manifest_path = format!(
            "/{}/{}",
            crate::release::tag_for("0.1.40"),
            crate::release::MANIFEST_NAME
        );
        let base = serve_with_status(
            release_files_at(&legacy, &legacy, target, body.clone(), &body),
            vec![(manifest_path, "500 Internal Server Error")],
        )
        .await;

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("engine");
        let err = install_release_from(
            &base,
            "0.1.40",
            target,
            &root,
            &crate::release::Signatures::AcceptAll,
            crate::util::self_exe::Line::Pidash,
        )
        .await
        .unwrap_err();
        assert!(format!("{err:#}").contains("500"), "{err:#}");
        assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn install_release_wants_the_manifest_of_the_tag_it_fetched() {
        // The legacy release's manifest served under the Open Dash tag: the
        // signed tag must be the one the files were downloaded from.
        let target = "x86_64-unknown-linux-gnu";
        let body = tarball_with_pidash(target, "0.153.4");
        let base = serve(release_files_at(
            &crate::release::tag_for("0.1.40"),
            &crate::release::legacy_tag_for("0.1.40"),
            target,
            body.clone(),
            &body,
        ))
        .await;

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("engine");
        let err = install_release_from(
            &base,
            "0.1.40",
            target,
            &root,
            &crate::release::Signatures::AcceptAll,
            crate::util::self_exe::Line::Pidash,
        )
        .await
        .unwrap_err();
        assert!(format!("{err:#}").contains("wrong tag"), "{err:#}");
        assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn install_release_reports_both_tags_when_neither_has_a_release() {
        let base = serve(Vec::new()).await;
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("engine");
        let err = install_release_from(
            &base,
            "0.1.40",
            "x86_64-unknown-linux-gnu",
            &root,
            &crate::release::Signatures::AcceptAll,
            crate::util::self_exe::Line::Pidash,
        )
        .await
        .unwrap_err();
        let err = format!("{err:#}");
        for tag in crate::release::tags_for("0.1.40") {
            assert!(err.contains(&tag), "{err}");
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn install_release_tops_up_a_binary_only_install() {
        // A binary without its helpers (staged before PIDESKAPP-148/109) is
        // not a complete install: the helpers are copied in from the
        // verified archive, without replacing the binary.
        let target = "x86_64-unknown-linux-gnu";
        let body = tarball_with_pidash(target, "0.153.4");
        let base = serve(release_files("0.1.31", target, body.clone(), &body)).await;
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("engine");
        fs::create_dir_all(root.join("0.153.4")).unwrap();
        fs::write(root.join("0.153.4/pidash-agent-engine"), b"running engine").unwrap();

        let outcome = install_release_from(
            &base,
            "0.1.31",
            target,
            &root,
            &crate::release::Signatures::AcceptAll,
            crate::util::self_exe::Line::Pidash,
        )
        .await
        .unwrap();
        assert_eq!(outcome.installed, vec!["0.153.4".to_string()]);
        assert_eq!(
            fs::read(root.join("0.153.4/pidash-agent-engine")).unwrap(),
            b"running engine"
        );
        assert_eq!(fs::read(root.join("0.153.4/bwrap")).unwrap(), b"helper");
    }

    /// Write a release's files into `dir` by asset name, the way install.sh
    /// and install.ps1 leave them before `pidash engine install --from`.
    #[cfg(unix)]
    fn write_release_dir(dir: &Path, files: Vec<(String, Vec<u8>)>) {
        fs::create_dir_all(dir).unwrap();
        for (url_path, bytes) in files {
            let name = url_path.rsplit('/').next().unwrap();
            fs::write(dir.join(name), bytes).unwrap();
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_downloaded_release_is_verified_and_its_agent_installed() {
        let target = "x86_64-unknown-linux-gnu";
        let body = tarball_with_pidash(target, "0.153.4");
        let tmp = tempfile::tempdir().unwrap();
        let downloaded = tmp.path().join("download");
        write_release_dir(
            &downloaded,
            release_files("0.1.40", target, body.clone(), &body),
        );
        // The engine root is on another path than the download (install.sh
        // downloads into a temp dir and installs under ~/.local).
        let root = tmp.path().join("home/.local/lib/pidash/engine");

        let outcome = install_from_release_dir(
            &downloaded,
            "0.1.40",
            target,
            &root,
            &crate::release::Signatures::AcceptAll,
            crate::util::self_exe::Line::Pidash,
        )
        .await
        .unwrap();
        assert_eq!(outcome.installed, vec!["0.153.4".to_string()]);
        assert!(root.join("0.153.4/pidash-agent-engine").is_file());
        // The download is left for the caller, unchanged.
        assert!(downloaded.join(archive_name(target)).is_file());
        assert!(!downloaded.join("x").exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_downloaded_release_with_a_mixed_archive_installs_nothing() {
        let target = "x86_64-unknown-linux-gnu";
        let body = tarball_with_pidash(target, "0.153.4");
        let tmp = tempfile::tempdir().unwrap();
        let downloaded = tmp.path().join("download");
        write_release_dir(
            &downloaded,
            release_files("0.1.40", target, body, b"other build"),
        );
        // As on a fresh machine: none of the engine root's parents exist.
        let root = tmp.path().join("lib/pidash/engine");

        let err = install_from_release_dir(
            &downloaded,
            "0.1.40",
            target,
            &root,
            &crate::release::Signatures::AcceptAll,
            crate::util::self_exe::Line::Pidash,
        )
        .await
        .unwrap_err();
        assert!(format!("{err:#}").contains("digest mismatch"), "{err:#}");
        // A rejected release leaves no directory behind, parents included.
        assert!(!tmp.path().join("lib").exists(), "lib/ was left behind");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn an_unsigned_downloaded_release_installs_nothing() {
        let target = "x86_64-unknown-linux-gnu";
        let body = tarball_with_pidash(target, "0.153.4");
        let tmp = tempfile::tempdir().unwrap();
        let downloaded = tmp.path().join("download");
        write_release_dir(
            &downloaded,
            release_files("0.1.40", target, body.clone(), &body),
        );
        let root = tmp.path().join("engine");

        let err = install_from_release_dir(
            &downloaded,
            "0.1.40",
            target,
            &root,
            &crate::release::Signatures::RejectAll,
            crate::util::self_exe::Line::Pidash,
        )
        .await
        .unwrap_err();
        assert!(format!("{err:#}").contains("does not verify"), "{err:#}");
        // A rejected release on a fresh machine leaves no engine directory.
        assert!(!root.exists(), "{} was left behind", root.display());

        // And with no bundle at all.
        fs::remove_file(downloaded.join(crate::release::BUNDLE_NAME)).unwrap();
        let err = install_from_release_dir(
            &downloaded,
            "0.1.40",
            target,
            &root,
            &crate::release::Signatures::AcceptAll,
            crate::util::self_exe::Line::Pidash,
        )
        .await
        .unwrap_err();
        assert!(
            format!("{err:#}").contains(crate::release::BUNDLE_NAME),
            "{err:#}"
        );
        // A rejected release on a fresh machine leaves no engine directory.
        assert!(!root.exists(), "{} was left behind", root.display());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn runner_assets_pass_but_the_agent_payload_fails_and_the_active_engine_stays() {
        let target = "x86_64-unknown-linux-gnu";
        // A signed archive whose pidash is fine but whose engine directory
        // lacks the sandbox helpers.
        let src_tmp = tempfile::tempdir().unwrap();
        let top = src_tmp.path().join("src").join(format!("pidash-{target}"));
        let engine = top.join("engine/0.160.0");
        fs::create_dir_all(&engine).unwrap();
        fs::write(engine.join("pidash-agent-engine"), b"new engine").unwrap();
        fs::write(top.join("pidash"), b"pidash").unwrap();
        let archive = src_tmp.path().join("a.tar.gz");
        assert!(
            std::process::Command::new("tar")
                .arg("-czf")
                .arg(&archive)
                .arg("-C")
                .arg(src_tmp.path().join("src"))
                .arg(format!("pidash-{target}"))
                .status()
                .unwrap()
                .success()
        );
        let body = fs::read(&archive).unwrap();

        let tmp = tempfile::tempdir().unwrap();
        let downloaded = tmp.path().join("download");
        write_release_dir(
            &downloaded,
            release_files("0.1.40", target, body.clone(), &body),
        );
        let root = tmp.path().join("engine");
        let active = stage_archive_tree(&tmp.path().join("active"), "0.153.4", false, true);
        fs::create_dir_all(&root).unwrap();
        fs::rename(&active, root.join("0.153.4")).unwrap();

        let err = install_from_release_dir(
            &downloaded,
            "0.1.40",
            target,
            &root,
            &crate::release::Signatures::AcceptAll,
            crate::util::self_exe::Line::Pidash,
        )
        .await
        .unwrap_err();
        assert!(
            format!("{err:#}").contains("Open Dash Agent payload"),
            "{err:#}"
        );
        let names: Vec<_> = fs::read_dir(&root)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        assert_eq!(names, vec!["0.153.4".to_string()]);
        assert!(version_dir_complete(&root.join("0.153.4"), false, true));
    }

    #[test]
    fn verbatim_drive_paths_are_made_ordinary() {
        assert_eq!(
            strip_verbatim_prefix(Path::new(r"\\?\C:\Users\me\.local\bin\engine")),
            PathBuf::from(r"C:\Users\me\.local\bin\engine")
        );
        // UNC verbatim paths have no ordinary drive form; keep them.
        assert_eq!(
            strip_verbatim_prefix(Path::new(r"\\?\UNC\server\share")),
            PathBuf::from(r"\\?\UNC\server\share")
        );
        assert_eq!(
            strip_verbatim_prefix(Path::new("/home/me/.local/lib")),
            PathBuf::from("/home/me/.local/lib")
        );
    }
}

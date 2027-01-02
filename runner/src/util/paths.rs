use anyhow::{Context, Result};
use directories::{BaseDirs, ProjectDirs};
use std::path::{Path, PathBuf};
use uuid::Uuid;

use crate::util::fs::create_dir_all_private;
use crate::util::work_folder;

const QUALIFIER: &str = "so";
const ORG: &str = "opendash";
const APP: &str = "opendash";
/// Organisation and application names from before the Open Dash rename.
/// The folders they name are moved to the new names when the daemon starts
/// ([`migrate_legacy_default_dirs`]); until then, and on Windows, they are
/// still where an existing install lives.
const LEGACY_ORG: &str = "pidash";
const LEGACY_APP: &str = "pidash";

fn project_dirs() -> Option<ProjectDirs> {
    ProjectDirs::from(QUALIFIER, ORG, APP)
}

fn legacy_project_dirs() -> Option<ProjectDirs> {
    ProjectDirs::from(QUALIFIER, LEGACY_ORG, LEGACY_APP)
}

/// The default location to use. A legacy folder that still holds an
/// install ([`holds_an_install`]) is that install until the daemon moves
/// it, whatever else exists: two populated folders are
/// never merged, so the legacy one stays the one in use. Otherwise the Open
/// Dash folder: after the move (the legacy path is then a link to it), and
/// on a fresh machine. A legacy path that is the user's own link is never
/// moved, so it stays the install.
fn prefer_existing(new: &Path, legacy: &Path) -> PathBuf {
    if holds_an_install(legacy, new) {
        legacy.to_path_buf()
    } else {
        new.to_path_buf()
    }
}

/// True for a directory with at least one entry that is not the link the
/// move leaves behind. A link the user made (a data folder on another disk,
/// a dotfiles-managed config) is followed: it still holds the install.
fn holds_an_install(dir: &Path, new: &Path) -> bool {
    std::fs::metadata(dir).is_ok_and(|meta| meta.is_dir())
        && std::fs::read_dir(dir).is_ok_and(|mut entries| entries.next().is_some())
        && !same_path(dir, new)
}

/// The default config directory under the Open Dash name and under the
/// legacy name, whichever of them is in use. The keychain scopes items by
/// config directory and treats these two as one install.
pub fn default_config_dirs() -> Option<(PathBuf, PathBuf)> {
    Some((
        project_dirs()?.config_dir().to_path_buf(),
        legacy_project_dirs()?.config_dir().to_path_buf(),
    ))
}

/// What [`migrate_legacy_default_dirs`] did.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct LegacyDirMigration {
    /// One line per folder moved.
    pub moved: Vec<String>,
    /// One line per folder that should have moved and did not.
    pub failed: Vec<String>,
}

/// True when `config_override` and `data_override` name the platform default
/// directories (either Open Dash or legacy Pi Dash) rather than an isolated
/// install (such as a test or desktop-bundled runner).
pub fn is_standard_install(config_override: Option<&Path>, data_override: Option<&Path>) -> bool {
    let (Some(new), Some(legacy)) = (project_dirs(), legacy_project_dirs()) else {
        return false;
    };
    let names_a_default = |dir: Option<&Path>, new: &Path, legacy: &Path| {
        dir.is_none_or(|dir| same_path(dir, new) || same_path(dir, legacy))
    };
    names_a_default(config_override, new.config_dir(), legacy.config_dir())
        && names_a_default(data_override, new.data_dir(), legacy.data_dir())
}

/// Move the legacy default config and data folders to their Open Dash
/// names, leaving a link at each old path.
///
/// Called once when the daemon starts, before it opens anything: no other
/// moment is safe, because a running daemon reopens its files by path. The
/// link stays because paths into these folders are stored outside them:
/// the launchd and systemd units, runner working directories in
/// `config.toml`, git worktrees agents created.
///
/// Only the standard daemon moves them. A daemon given a `--config-dir` or
/// `--data-dir` of its own (the desktop's bundled runner, a test) is not
/// using the default folders, and another daemon may be. A populated Open
/// Dash folder is never merged into: the legacy one is then left alone, and
/// stays the one in use ([`prefer_existing`]).
///
/// Unix only. On Windows existing installs stay in the legacy folders.
pub fn migrate_legacy_default_dirs(
    config_override: Option<&Path>,
    data_override: Option<&Path>,
) -> LegacyDirMigration {
    let mut outcome = LegacyDirMigration::default();
    if !is_standard_install(config_override, data_override) {
        return outcome;
    }
    let (Some(new), Some(legacy)) = (project_dirs(), legacy_project_dirs()) else {
        return outcome;
    };
    let mut pairs = vec![(
        legacy.config_dir().to_path_buf(),
        new.config_dir().to_path_buf(),
    )];
    let data = (
        legacy.data_dir().to_path_buf(),
        new.data_dir().to_path_buf(),
    );
    // macOS keeps config and data in one folder.
    if !pairs.contains(&data) {
        pairs.push(data);
    }
    for (from, to) in pairs {
        match move_and_link(&from, &to) {
            Ok(true) => outcome
                .moved
                .push(format!("moved {} to {}", from.display(), to.display())),
            Ok(false) => {}
            Err(err) => outcome.failed.push(format!(
                "could not move {} to {}: {err}; still using {}",
                from.display(),
                to.display(),
                from.display()
            )),
        }
    }
    outcome
}

/// Rename `from` to `to` and leave a link at `from`. `Ok(false)` when there
/// is nothing to move: `from` is missing or already a link. All or nothing:
/// if the link cannot be made, the folder is renamed back, so an install is
/// never left at a path its service unit does not name.
#[cfg(unix)]
fn move_and_link(from: &Path, to: &Path) -> std::io::Result<bool> {
    let Ok(meta) = std::fs::symlink_metadata(from) else {
        return Ok(false);
    };
    if !meta.is_dir() {
        return Ok(false);
    }
    if let Ok(mut entries) = std::fs::read_dir(to) {
        if entries.next().is_some() {
            return Err(std::io::Error::other("both folders hold data"));
        }
        std::fs::remove_dir(to)?;
    }
    if let Some(parent) = to.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::rename(from, to)?;
    if let Err(link_err) = std::os::unix::fs::symlink(to, from) {
        return match std::fs::rename(to, from) {
            Ok(()) => Err(link_err),
            Err(undo_err) => Err(std::io::Error::other(format!(
                "moved, but could not link the old path ({link_err}) or move back ({undo_err})"
            ))),
        };
    }
    Ok(true)
}

#[cfg(not(unix))]
fn move_and_link(_from: &Path, _to: &Path) -> std::io::Result<bool> {
    Ok(false)
}

/// Files the macOS service supervisor (launchd) writes daemon stdout/stderr
/// into, under [`Paths::logs_dir`]. Pre-created by [`Paths::ensure`] so
/// they are never world-readable.
pub(crate) const SERVICE_OUT_LOG: &str = "runner.out.log";
pub(crate) const SERVICE_ERR_LOG: &str = "runner.err.log";

#[derive(Debug, Clone)]
pub struct Paths {
    pub config_dir: PathBuf,
    pub data_dir: PathBuf,
    pub runtime_dir: PathBuf,
    /// Directory holding the machine-level `context.md` (all projects in every
    /// bound workspace). Follows `OPENDASH_CONFIG_DIR` / `--config-dir` when an
    /// override is set, otherwise `~/.opendash`. A hardcoded `~/.opendash`
    /// would be a second, non-overridable location; the desktop app and CI
    /// both run isolated installs that pass an override and must not write
    /// into the real home directory.
    pub machine_context_dir: PathBuf,
}

/// Per-instance filesystem paths under `data_dir/runners/<runner_id>/`. Each
/// runner instance owns its own history, logs, and identity file; this newtype
/// keeps a runner_id baked in so call sites can't accidentally write to
/// another runner's tree.
#[derive(Debug, Clone)]
pub struct RunnerPaths {
    pub runner_id: Uuid,
    base_dir: PathBuf,
}

/// Compare two paths for identity, resolving symlinks where possible.
/// `canonicalize` fails on paths that don't exist yet (a fresh install's
/// data dir, most test paths), so fall back to the raw path — `Path`
/// equality still normalises `.` components and repeated separators.
fn same_path(a: &Path, b: &Path) -> bool {
    let canon = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
    canon(a) == canon(b)
}

fn prefer_moved_default(current: &Path, new_default: Option<&Path>) -> PathBuf {
    if let Some(new_default) = new_default
        && new_default.exists()
        && same_path(current, new_default)
    {
        return new_default.to_path_buf();
    }
    current.to_path_buf()
}

/// Decide whether a data-dir override marks this daemon as an isolated
/// install (own PID file + IPC socket under `<data_dir>/runtime/`).
/// Only an override that names a *different* directory than the platform
/// default counts: service units used to export the default as
/// `OPENDASH_DATA_DIR`, which moved the daemon's socket away from where an
/// override-less CLI resolves it (PDASHOSS01-230).
fn is_isolated(data_override: Option<&Path>, default_data_dir: &Path) -> bool {
    data_override.is_some_and(|dir| !same_path(dir, default_data_dir))
}

impl Paths {
    pub fn resolve(
        config_override: Option<PathBuf>,
        data_override: Option<PathBuf>,
    ) -> Result<Self> {
        let dirs = project_dirs().context("unable to resolve XDG project directories")?;
        let legacy = legacy_project_dirs().context("unable to resolve XDG project directories")?;
        let config_dir = config_override
            .clone()
            .unwrap_or_else(|| prefer_existing(dirs.config_dir(), legacy.config_dir()));
        // Machine-context location (D1): an explicit override wins so isolated
        // installs (desktop, CI) stay self-contained; otherwise the real home
        // directory's `.opendash` (copied from `~/.pidash` on first write via
        // `ensure_machine_context_dir`); and if the home directory can't be
        // resolved, fall back to the config directory rather than an
        // unwritable path.
        let machine_context_dir = match config_override {
            Some(dir) => dir,
            None => BaseDirs::new()
                .map(|base| work_folder::work_folder(base.home_dir()))
                .unwrap_or_else(|| config_dir.clone()),
        };
        // An isolated daemon must also get an isolated PID and IPC socket.
        // Otherwise the desktop and a personal installation claim the same
        // XDG runtime path even though their configuration and data differ.
        // See `is_isolated` for why an override naming the default data dir
        // does NOT count as isolated.
        // Either default name counts as "the default": units written before
        // the folder move export the legacy path, which is a link to the
        // Open Dash one afterwards.
        let isolated = is_isolated(data_override.as_deref(), dirs.data_dir())
            && is_isolated(data_override.as_deref(), legacy.data_dir());
        let data_dir =
            data_override.unwrap_or_else(|| prefer_existing(dirs.data_dir(), legacy.data_dir()));
        let runtime_dir = if isolated {
            data_dir.join("runtime")
        } else {
            // The runtime directory keeps its legacy name: the IPC socket in
            // it is how a CLI finds a daemon of another version.
            legacy
                .runtime_dir()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| data_dir.join("runtime"))
        };
        Ok(Self {
            config_dir,
            data_dir,
            runtime_dir,
            machine_context_dir,
        })
    }

    /// True when this instance's data dir is the platform-default
    /// (`ProjectDirs`) data directory rather than a genuine override.
    /// Service installers use this to leave `OPENDASH_DATA_DIR` out of the
    /// unit they write: baking the default into the unit made the daemon
    /// look like an isolated install and moved its IPC socket away from
    /// where an override-less CLI expects it (PDASHOSS01-230).
    pub fn data_dir_is_default(&self) -> bool {
        [project_dirs(), legacy_project_dirs()]
            .into_iter()
            .flatten()
            .any(|dirs| same_path(&self.data_dir, dirs.data_dir()))
    }

    /// Config directory path to embed in a generated service unit.
    ///
    /// After `#3732` moves the legacy config folder to the Open Dash name and
    /// leaves a symlink at the old path, a daemon started by an older unit
    /// still carries the legacy symlink in its config-dir env var. When the two
    /// resolve to the same existing Open Dash directory, prefer the Open Dash
    /// path in newly written units; before the move (or for a custom/user-linked
    /// folder) keep `self.config_dir`, which stays valid through the link.
    pub fn unit_config_dir(&self) -> PathBuf {
        prefer_moved_default(
            &self.config_dir,
            project_dirs()
                .map(|d| d.config_dir().to_path_buf())
                .as_deref(),
        )
    }

    /// Daemon logs directory path to embed in a generated service unit
    /// (launchd stdout/stderr). Follows the same post-move preference as
    /// [`Self::unit_config_dir`].
    pub fn unit_logs_dir(&self) -> PathBuf {
        prefer_moved_default(
            &self.data_dir,
            project_dirs()
                .map(|d| d.data_dir().to_path_buf())
                .as_deref(),
        )
        .join("logs")
    }

    pub fn config_path(&self) -> PathBuf {
        self.config_dir.join("config.toml")
    }

    /// Machine-level `context.md`: the workspace-wide lookup table listing every
    /// project in every bound workspace. See `machine_context_dir` for the
    /// location rule.
    pub fn machine_context_path(&self) -> PathBuf {
        self.machine_context_dir.join("context.md")
    }

    /// Ensure the directory holding the machine-level `context.md` exists.
    ///
    /// When using the default home-folder location (`~/.opendash`), applies
    /// the shared copy-on-first-use rule from `~/.pidash` so existing
    /// machine-level files carry over without touching `~/.pidash`. When a
    /// config-dir override is set, keeps that location as-is.
    pub fn ensure_machine_context_dir(&self) -> std::io::Result<PathBuf> {
        if self.machine_context_dir != self.config_dir
            && self.machine_context_dir.file_name()
                == Some(std::ffi::OsStr::new(work_folder::WORK_FOLDER_NAME))
            && let Some(home) = self.machine_context_dir.parent()
        {
            return work_folder::ensure_work_folder(home);
        }
        std::fs::create_dir_all(&self.machine_context_dir)?;
        Ok(self.machine_context_dir.clone())
    }

    pub fn credentials_path(&self) -> PathBuf {
        self.config_dir.join("credentials.toml")
    }

    /// Daemon-level logs directory. Used only for service-supervisor
    /// stdout/stderr (launchd / systemd unit redirection); per-runner
    /// logs live under `RunnerPaths::logs_dir()`.
    pub fn logs_dir(&self) -> PathBuf {
        self.data_dir.join("logs")
    }

    pub fn pid_path(&self) -> PathBuf {
        self.runtime_dir.join("pid")
    }

    /// Crash-safe journal of `RunFailed` signals the daemon could not
    /// deliver on shutdown (see `daemon::drain_journal`).
    pub fn drain_journal_path(&self) -> PathBuf {
        self.data_dir.join("pending_run_failures.json")
    }

    pub fn ipc_socket_path(&self) -> PathBuf {
        opendash_ipc::socket_path(&self.runtime_dir)
    }

    /// The `<data_dir>/runtime` socket a pre-PDASHOSS01-230 daemon used when
    /// its service unit exported the default data dir, or `None` when that
    /// is already `runtime_dir` (isolated installs, hosts without an
    /// XDG runtime dir). Only for diagnosing a daemon not yet restarted onto
    /// the current binary.
    pub fn legacy_ipc_socket_path(&self) -> Option<PathBuf> {
        let legacy_runtime = self.data_dir.join("runtime");
        (legacy_runtime != self.runtime_dir)
            .then(|| opendash_ipc::legacy_socket_path(&opendash_ipc::socket_path(&legacy_runtime)))
            .flatten()
    }

    pub fn default_working_dir(&self) -> PathBuf {
        let base = std::env::var("TMPDIR")
            .map(PathBuf::from)
            .unwrap_or_else(|_| std::env::temp_dir());
        work_folder::work_folder(&base)
    }

    /// Per-runner data directory: `data_dir/runners/<runner_id>/`.
    pub fn runner_dir(&self, runner_id: Uuid) -> PathBuf {
        self.data_dir.join("runners").join(runner_id.to_string())
    }

    /// Build a `RunnerPaths` rooted at this runner's data directory.
    pub fn for_runner(&self, runner_id: Uuid) -> RunnerPaths {
        RunnerPaths {
            runner_id,
            base_dir: self.runner_dir(runner_id),
        }
    }

    pub fn ensure(&self) -> Result<()> {
        // Owner-only when the daemon creates them: the data dir holds engine
        // homes, runner histories and service logs. Existing directories
        // keep their mode.
        for dir in [
            &self.config_dir,
            &self.data_dir,
            &self.runtime_dir,
            &self.logs_dir(),
        ] {
            create_dir_all_private(dir).with_context(|| format!("creating {dir:?}"))?;
        }
        // An install made before the daemon created its home owner-only
        // still has a 0755 data dir, and every engine task folder and runner
        // history under it stays readable. The data dir is the daemon's own
        // (never a user-chosen working dir), so tighten it here; that covers
        // the whole tree beneath it without touching anything the user owns.
        tighten_daemon_dir(&self.data_dir);
        for name in [SERVICE_OUT_LOG, SERVICE_ERR_LOG] {
            ensure_service_log(&self.logs_dir().join(name))?;
        }
        Ok(())
    }
}

/// Drop group/other access from a daemon-owned directory that predates
/// owner-only creation. Best effort: a directory owned by another user, or
/// a chmod the filesystem refuses, is logged and left alone so the daemon
/// still starts.
fn tighten_daemon_dir(dir: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let Ok(meta) = std::fs::metadata(dir) else {
            return;
        };
        if meta.mode() & 0o077 == 0 || meta.uid() != nix::unistd::getuid().as_raw() {
            return;
        }
        let mut perm = meta.permissions();
        perm.set_mode(meta.mode() & 0o700);
        if let Err(e) = std::fs::set_permissions(dir, perm) {
            tracing::warn!(dir = ?dir, error = %e, "could not make daemon dir owner-only");
        }
    }
    #[cfg(not(unix))]
    let _ = dir;
}

/// Ensure a service log file exists and is owner-only (0600 on Unix).
///
/// launchd opens these files at exec time with the default umask, before
/// the daemon's first line runs, so the mode of a file that already exists
/// is enforced here rather than only applied at creation.
fn ensure_service_log(path: &Path) -> Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.create(true).write(true).truncate(false);
    set_private_open_mode(&mut options);
    options
        .open(path)
        .with_context(|| format!("creating service log {path:?}"))?;
    set_service_log_permissions(path)?;
    Ok(())
}

fn set_service_log_permissions(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        // Enforced on every `ensure`, not only at creation: same precedent
        // as `config::file`'s credential files.
        let mut perm = std::fs::metadata(path)?.permissions();
        use std::os::unix::fs::PermissionsExt;
        perm.set_mode(0o600);
        std::fs::set_permissions(path, perm)?;
    }
    Ok(())
}

fn set_private_open_mode(options: &mut std::fs::OpenOptions) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
}

impl RunnerPaths {
    /// Root of this runner's per-instance tree.
    pub fn base_dir(&self) -> &Path {
        &self.base_dir
    }

    /// `<base>/history/`.
    pub fn history_dir(&self) -> PathBuf {
        self.base_dir.join("history")
    }

    /// `<base>/history/runs/` — one file per run.
    pub fn runs_dir(&self) -> PathBuf {
        self.history_dir().join("runs")
    }

    /// `<base>/history/runs_index.json`.
    pub fn runs_index_path(&self) -> PathBuf {
        self.history_dir().join("runs_index.json")
    }

    /// `<base>/logs/`.
    pub fn logs_dir(&self) -> PathBuf {
        self.base_dir.join("logs")
    }

    /// `<base>/identity.toml` — runner_id, name, registered_at, workspace_slug.
    pub fn identity_path(&self) -> PathBuf {
        self.base_dir.join("identity.toml")
    }

    /// `<base>/credentials.toml` — legacy per-runner refresh-token state.
    pub fn credentials_path(&self) -> PathBuf {
        self.base_dir.join("credentials.toml")
    }

    /// Create the runner's directory tree on disk (owner-only when created;
    /// existing directories keep their mode).
    pub fn ensure(&self) -> Result<()> {
        for dir in [&self.base_dir, &self.runs_dir(), &self.logs_dir()] {
            create_dir_all_private(dir).with_context(|| format!("creating {dir:?}"))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_data_override_keeps_the_shared_socket_path() {
        // Regression for PDASHOSS01-230: service units written by
        // `pidash install` exported OPENDASH_DATA_DIR=<default>, which made
        // the daemon resolve an "isolated" socket under <data>/runtime/
        // while the CLI (no override) looked in the XDG runtime dir.
        // An override that *is* the default must resolve identically to
        // no override at all.
        let default_data_dir = project_dirs().unwrap().data_dir().to_path_buf();
        let plain = Paths::resolve(None, None).unwrap();
        let defaulted = Paths::resolve(None, Some(default_data_dir)).unwrap();
        assert_eq!(defaulted.ipc_socket_path(), plain.ipc_socket_path());
        assert_eq!(defaulted.pid_path(), plain.pid_path());
        assert_eq!(defaulted.runtime_dir, plain.runtime_dir);
    }

    #[test]
    fn is_isolated_only_for_a_genuinely_different_override() {
        // Deterministic core of the PDASHOSS01-230 regression: the
        // resolve-level test above can't tell old from new behavior on a
        // host without XDG_RUNTIME_DIR (both branches fall back to
        // <data>/runtime there), so pin the decision itself.
        let tmp = tempfile::tempdir().unwrap();
        let default = tmp.path().join("default-data");
        assert!(!is_isolated(None, &default));
        assert!(
            !is_isolated(Some(&default), &default),
            "an override naming the default data dir must not isolate the socket"
        );
        assert!(is_isolated(Some(&tmp.path().join("app-data")), &default));
        // A symlinked spelling of the default is still the default.
        std::fs::create_dir(&default).unwrap();
        let link = tmp.path().join("default-link");
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&default, &link).unwrap();
            assert!(!is_isolated(Some(&link), &default));
        }
    }

    #[test]
    fn same_path_sees_through_symlinks() {
        let tmp = tempfile::tempdir().unwrap();
        let real = tmp.path().join("real");
        std::fs::create_dir(&real).unwrap();
        let link = tmp.path().join("link");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&real, &link).unwrap();
        #[cfg(unix)]
        assert!(same_path(&link, &real));
        // Non-existent paths fall back to lexical comparison.
        let ghost = tmp.path().join("ghost");
        assert!(same_path(&ghost, &ghost.clone()));
        assert!(!same_path(&ghost, &real));
    }

    #[test]
    fn data_dir_is_default_distinguishes_override_from_default() {
        let plain = Paths::resolve(None, None).unwrap();
        assert!(plain.data_dir_is_default());
        let tmp = tempfile::tempdir().unwrap();
        let isolated = Paths::resolve(None, Some(tmp.path().join("app-data"))).unwrap();
        assert!(!isolated.data_dir_is_default());
    }

    #[test]
    fn legacy_socket_is_only_reported_when_it_differs() {
        let tmp = tempfile::tempdir().unwrap();
        // Isolated install: the legacy location *is* the live socket.
        let isolated = Paths::resolve(None, Some(tmp.path().join("app-data"))).unwrap();
        assert_eq!(isolated.legacy_ipc_socket_path(), None);
        // Shared install with an XDG runtime dir: point at <data>/runtime.
        let shared = paths_at(tmp.path());
        assert_eq!(
            shared.legacy_ipc_socket_path(),
            Some(
                tmp.path()
                    .join("data/runtime")
                    .join(opendash_ipc::LEGACY_IPC_SOCKET_NAME)
            )
        );
    }

    #[test]
    fn data_override_isolates_daemon_socket_and_pid() {
        let tmp = tempfile::tempdir().unwrap();
        let first = Paths::resolve(None, Some(tmp.path().join("first"))).unwrap();
        let second = Paths::resolve(None, Some(tmp.path().join("second"))).unwrap();
        assert_eq!(first.runtime_dir, tmp.path().join("first/runtime"));
        assert_ne!(first.ipc_socket_path(), second.ipc_socket_path());
        assert_ne!(first.pid_path(), second.pid_path());
    }

    fn fixed_id() -> Uuid {
        Uuid::parse_str("12345678-1234-5678-1234-567812345678").unwrap()
    }

    fn paths_at(base: &Path) -> Paths {
        Paths {
            config_dir: base.join("config"),
            data_dir: base.join("data"),
            runtime_dir: base.join("runtime"),
            machine_context_dir: base.join("config"),
        }
    }

    #[test]
    fn machine_context_dir_follows_config_override() {
        let tmp = tempfile::tempdir().unwrap();
        let override_dir = tmp.path().join("isolated-config");
        let paths = Paths::resolve(Some(override_dir.clone()), None).unwrap();
        assert_eq!(paths.machine_context_dir, override_dir);
        assert_eq!(
            paths.machine_context_path(),
            override_dir.join("context.md")
        );
    }

    #[test]
    fn machine_context_dir_defaults_to_home_opendash() {
        // No override: the machine file lives in the real home directory's
        // `.opendash`, not the XDG config dir.
        let paths = Paths::resolve(None, None).unwrap();
        let expected = BaseDirs::new()
            .map(|base| base.home_dir().join(".opendash"))
            .unwrap_or_else(|| paths.config_dir.clone());
        assert_eq!(paths.machine_context_dir, expected);
        assert_eq!(paths.machine_context_path(), expected.join("context.md"));
    }

    #[test]
    fn ensure_machine_context_dir_copies_home_legacy_folder_only_without_override() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        std::fs::create_dir_all(home.join(".pidash")).unwrap();
        std::fs::write(home.join(".pidash/context.md"), "legacy-machine-ctx").unwrap();

        let home_paths = Paths {
            config_dir: tmp.path().join("xdg-config"),
            data_dir: tmp.path().join("xdg-data"),
            runtime_dir: tmp.path().join("xdg-runtime"),
            machine_context_dir: home.join(".opendash"),
        };
        let dir = home_paths.ensure_machine_context_dir().unwrap();
        assert_eq!(dir, home.join(".opendash"));
        assert_eq!(
            std::fs::read_to_string(home_paths.machine_context_path()).unwrap(),
            "legacy-machine-ctx"
        );
        // Legacy home folder is left unchanged.
        assert_eq!(
            std::fs::read_to_string(home.join(".pidash/context.md")).unwrap(),
            "legacy-machine-ctx"
        );

        // With an explicit config override, machine_context_dir equals
        // config_dir and stays as-is (no .pidash copy).
        let override_dir = tmp.path().join("override");
        let override_paths = Paths::resolve(Some(override_dir.clone()), None).unwrap();
        let ensured = override_paths.ensure_machine_context_dir().unwrap();
        assert_eq!(ensured, override_dir);
        assert!(!override_dir.join(".opendash").exists());
    }

    #[test]
    fn default_working_dir_uses_opendash_folder() {
        let paths = Paths::resolve(None, None).unwrap();
        assert_eq!(
            paths.default_working_dir().file_name(),
            Some(std::ffi::OsStr::new(".opendash"))
        );
    }

    #[test]
    fn runner_dir_is_under_data_runners_runner_id() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = paths_at(tmp.path());
        let id = fixed_id();
        let dir = paths.runner_dir(id);
        assert_eq!(
            dir,
            tmp.path().join("data").join("runners").join(id.to_string())
        );
    }

    #[test]
    fn for_runner_bakes_in_runner_id_and_base_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = paths_at(tmp.path());
        let id = fixed_id();
        let rp = paths.for_runner(id);
        assert_eq!(rp.runner_id, id);
        assert_eq!(rp.base_dir(), paths.runner_dir(id));
    }

    #[test]
    fn runner_paths_compose_history_runs_logs_identity() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = paths_at(tmp.path());
        let rp = paths.for_runner(fixed_id());
        let base = rp.base_dir().to_path_buf();
        assert_eq!(rp.history_dir(), base.join("history"));
        assert_eq!(rp.runs_dir(), base.join("history").join("runs"));
        assert_eq!(
            rp.runs_index_path(),
            base.join("history").join("runs_index.json")
        );
        assert_eq!(rp.logs_dir(), base.join("logs"));
        assert_eq!(rp.identity_path(), base.join("identity.toml"));
    }

    #[test]
    fn runner_paths_ensure_creates_history_runs_and_logs() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = paths_at(tmp.path());
        let rp = paths.for_runner(fixed_id());
        rp.ensure().unwrap();
        assert!(rp.runs_dir().is_dir(), "runs dir should be created");
        assert!(rp.logs_dir().is_dir(), "logs dir should be created");
        assert!(rp.base_dir().is_dir(), "base dir should be created");
    }

    /// The daemon's home tree is owner-only: the data dir holds engine
    /// homes, runner histories and service logs, all of which outlive the
    /// config's 0600 files.
    #[cfg(unix)]
    #[test]
    fn ensure_creates_owner_only_dirs_and_service_logs() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let p = paths_at(tmp.path());
        p.ensure().unwrap();
        for dir in [&p.config_dir, &p.data_dir, &p.runtime_dir, &p.logs_dir()] {
            let mode = std::fs::metadata(dir).unwrap().permissions().mode() & 0o777;
            assert_eq!(
                mode,
                0o700,
                "created dir {} must be owner-only",
                dir.display()
            );
        }
        for name in [SERVICE_OUT_LOG, SERVICE_ERR_LOG] {
            let file = p.logs_dir().join(name);
            let mode = std::fs::metadata(&file).unwrap().permissions().mode() & 0o777;
            assert_eq!(
                mode,
                0o600,
                "service log {} must be owner-only",
                file.display()
            );
        }
    }

    /// launchd opens the service log files at exec time with the default
    /// umask, before the daemon's first line runs, so `ensure` must tighten
    /// the files it finds rather than only ones it creates.
    #[cfg(unix)]
    #[test]
    fn ensure_tightens_an_existing_service_log() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let p = paths_at(tmp.path());
        std::fs::create_dir_all(p.logs_dir()).unwrap();
        let file = p.logs_dir().join(SERVICE_OUT_LOG);
        std::fs::write(&file, b"x").unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
        p.ensure().unwrap();
        let mode = std::fs::metadata(&file).unwrap().permissions().mode() & 0o777;
        assert_eq!(
            mode, 0o600,
            "existing service log must be tightened to 0600"
        );
    }

    /// An upgraded install's data dir was created 0755 by an older daemon;
    /// `ensure` tightens it (the daemon owns it) so the engine task folders
    /// and histories already under it stop being readable by other users.
    /// What lies beneath keeps its mode: the data dir alone gates access.
    #[cfg(unix)]
    #[test]
    fn ensure_tightens_an_existing_data_dir() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let p = paths_at(tmp.path());
        let task = p.data_dir.join("engine/workdirs/acme/WEB");
        std::fs::create_dir_all(&task).unwrap();
        for dir in [&p.data_dir, &task] {
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        p.ensure().unwrap();
        let mode = |d: &Path| std::fs::metadata(d).unwrap().permissions().mode() & 0o777;
        assert_eq!(
            mode(&p.data_dir),
            0o700,
            "existing data dir must be tightened"
        );
        assert_eq!(mode(&task), 0o755, "contents are not chmodded");
    }

    #[test]
    fn two_runners_get_disjoint_trees() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = paths_at(tmp.path());
        let a = paths.for_runner(Uuid::new_v4());
        let b = paths.for_runner(Uuid::new_v4());
        assert_ne!(a.base_dir(), b.base_dir());
        assert_ne!(a.runs_dir(), b.runs_dir());
        assert_ne!(a.logs_dir(), b.logs_dir());
    }

    #[test]
    fn a_populated_legacy_folder_is_the_install_until_it_is_moved() {
        let tmp = tempfile::tempdir().unwrap();
        let new = tmp.path().join("opendash");
        let legacy = tmp.path().join("pidash");
        // Fresh machine: the Open Dash name.
        assert_eq!(prefer_existing(&new, &legacy), new);
        // An empty legacy folder is not an install.
        std::fs::create_dir(&legacy).unwrap();
        assert_eq!(prefer_existing(&new, &legacy), new);
        // Existing install, not yet moved: stay where the data is.
        std::fs::write(legacy.join("config.toml"), "x = 1").unwrap();
        assert_eq!(prefer_existing(&new, &legacy), legacy);
        // A stray Open Dash folder beside it does not take over, populated
        // or not: the two are never merged.
        std::fs::create_dir(&new).unwrap();
        assert_eq!(prefer_existing(&new, &legacy), legacy);
        std::fs::write(new.join("stray"), "").unwrap();
        assert_eq!(prefer_existing(&new, &legacy), legacy);
    }

    #[cfg(unix)]
    #[test]
    fn after_the_move_the_open_dash_folder_is_used() {
        let tmp = tempfile::tempdir().unwrap();
        let new = tmp.path().join("opendash");
        let legacy = tmp.path().join("pidash");
        std::fs::create_dir(&legacy).unwrap();
        std::fs::write(legacy.join("config.toml"), "x = 1").unwrap();
        assert!(move_and_link(&legacy, &new).unwrap());
        assert_eq!(prefer_existing(&new, &legacy), new);
    }

    /// A legacy folder that is the user's own link (to another disk, say)
    /// is not moved, and stays the install: never an empty new folder.
    #[cfg(unix)]
    #[test]
    fn a_user_made_legacy_link_stays_the_install() {
        let tmp = tempfile::tempdir().unwrap();
        let new = tmp.path().join("opendash");
        let legacy = tmp.path().join("pidash");
        let elsewhere = tmp.path().join("bigdisk");
        std::fs::create_dir(&elsewhere).unwrap();
        std::fs::write(elsewhere.join("config.toml"), "x = 1").unwrap();
        std::os::unix::fs::symlink(&elsewhere, &legacy).unwrap();
        assert!(!move_and_link(&legacy, &new).unwrap());
        assert_eq!(prefer_existing(&new, &legacy), legacy);
    }

    #[test]
    fn a_daemon_with_its_own_folders_moves_nothing() {
        // Must return before touching the real default folders: this test
        // runs on machines that have an install.
        let tmp = tempfile::tempdir().unwrap();
        let own = tmp.path().join("own");
        assert_eq!(
            migrate_legacy_default_dirs(Some(&own), None),
            LegacyDirMigration::default()
        );
        assert_eq!(
            migrate_legacy_default_dirs(None, Some(&own)),
            LegacyDirMigration::default()
        );
    }

    #[cfg(unix)]
    #[test]
    fn legacy_folder_is_moved_and_linked() {
        let tmp = tempfile::tempdir().unwrap();
        let new = tmp.path().join("opendash");
        let legacy = tmp.path().join("pidash");

        // Nothing to move.
        assert!(!move_and_link(&legacy, &new).unwrap());

        std::fs::create_dir(&legacy).unwrap();
        std::fs::write(legacy.join("config.toml"), "x = 1").unwrap();
        // An empty Open Dash folder does not block the move.
        std::fs::create_dir(&new).unwrap();
        assert!(move_and_link(&legacy, &new).unwrap());
        assert_eq!(
            std::fs::read_to_string(new.join("config.toml")).unwrap(),
            "x = 1"
        );
        // The old path still resolves, through the link.
        assert!(std::fs::symlink_metadata(&legacy).unwrap().is_symlink());
        assert_eq!(
            std::fs::read_to_string(legacy.join("config.toml")).unwrap(),
            "x = 1"
        );
        assert!(same_path(&legacy, &new));
        // A second start finds a link and does nothing.
        assert!(!move_and_link(&legacy, &new).unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn two_populated_folders_are_never_merged() {
        let tmp = tempfile::tempdir().unwrap();
        let new = tmp.path().join("opendash");
        let legacy = tmp.path().join("pidash");
        for dir in [&new, &legacy] {
            std::fs::create_dir(dir).unwrap();
            std::fs::write(dir.join("config.toml"), dir.display().to_string()).unwrap();
        }
        assert!(move_and_link(&legacy, &new).is_err());
        assert!(std::fs::symlink_metadata(&legacy).unwrap().is_dir());
        assert_eq!(
            std::fs::read_to_string(legacy.join("config.toml")).unwrap(),
            legacy.display().to_string()
        );
    }

    #[cfg(unix)]
    #[test]
    fn unit_paths_resolve_before_and_after_folder_move() {
        let tmp = tempfile::tempdir().unwrap();
        let new = tmp.path().join("opendash");
        let legacy = tmp.path().join("pidash");
        std::fs::create_dir(&legacy).unwrap();
        std::fs::write(legacy.join("config.toml"), "version = 2\n").unwrap();

        // Before the folder move: unit embeds the legacy path because the Open
        // Dash folder does not exist yet.
        assert_eq!(prefer_moved_default(&legacy, Some(&new)), legacy);

        // #3732 moves legacy -> new and leaves a symlink at legacy.
        assert!(move_and_link(&legacy, &new).unwrap());

        // An already-written unit pointing at `legacy` still resolves config.toml.
        assert_eq!(
            std::fs::read_to_string(legacy.join("config.toml")).unwrap(),
            "version = 2\n"
        );
        // A newly written unit written after the move prefers the Open Dash path,
        // even if the caller's `config_dir` came in through the legacy symlink.
        assert_eq!(prefer_moved_default(&legacy, Some(&new)), new);
        assert_eq!(prefer_moved_default(&new, Some(&new)), new);

        // A user-made custom symlink to another disk is preserved untouched.
        let elsewhere = tmp.path().join("bigdisk");
        let user_link = tmp.path().join("user-pidash");
        std::fs::create_dir(&elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &user_link).unwrap();
        assert_eq!(prefer_moved_default(&user_link, Some(&new)), user_link);
    }
}

// Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.

//! Detection + installation of the `pidash` CLI (the OSS local runner).
//!
//! The OSS team ships `pidash` via cargo-dist; every `pidash-v*.*.*` tag in
//! github.com/The-AI-Republic/pi-dash is a signed runner release. The
//! desktop release bundles `pidash` from one such tag, staged only after the
//! release's signed manifest verifies (`desktop/scripts/bundle_agents.py`).
//!
//! The desktop wrapper consumes the runner over IPC for the local-runner
//! feature (desktop+runner on the same machine talk directly, bypassing the
//! cloud's WebSocket reroute). This module exposes two Tauri commands:
//!
//!   * [`detect_pidash_cli`] — non-destructive probe; returns whether and
//!     where the binary is installed plus its reported version.
//!   * [`install_pidash_cli`] — gated behind UI confirmation; copies the
//!     app's bundled `pidash` into `$HOME/.local/bin`
//!     (`%USERPROFILE%\.local\bin` on Windows, where the runner's own
//!     installer puts it) and streams progress back to the webview as
//!     ``pidash-install-log`` events.
//!
//! Security posture: the app installs only the `pidash` it shipped with.
//! It never downloads an installer: a build with no bundled copy refuses
//! and points at the runner's verified install wrappers. JS in the webview
//! can only `invoke('install_pidash_cli')`; the command decides the rest.
//! This is the explicit reason we did NOT add `tauri-plugin-shell` and
//! surface raw shell execution.
//!
//! UI rendering contract: the install log lines emitted on
//! `pidash-install-log` events MUST be rendered as **plain text only** by
//! the UI — never via ``innerHTML`` / ``dangerouslySetInnerHTML`` / a
//! markdown component / any path that interprets HTML. The Rust side
//! does not sanitize. If the CLI's output is ever compromised, a
//! plain-text-only renderer is what stops a second-stage DOM injection
//! attack against the Tauri webview (which holds elevated invoke()
//! privileges). Strip ANSI escapes client-side if you want pretty output.
//!
//! Known gaps tracked for follow-ups:
//!   - No cancellation command. A spawned `pidash` command (sign-in, set-up)
//!     cannot be aborted from the UI; closing the window orphans the
//!     process. Wire a cancel command that holds the Child in shared state
//!     when this becomes user-visible.
//!   - stdout / stderr are read on two threads, so their events can arrive
//!     at the webview interleaved differently per render. Each `pidash-
//!     install-log` event now carries a monotonic `seq` (shared counter
//!     across both threads); the UI should order by it for a stable log.
//!     `seq` gives a deterministic total order, not true wall-clock
//!     chronology across the two pipes — that would need a single combined
//!     stream upstream.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use serde::Serialize;
use tauri::{AppHandle, Emitter, Runtime};

/// Build a `Command` that never opens a console window on Windows.
///
/// The desktop app is a `windows_subsystem = "windows"` process (no console
/// of its own), but every child it starts — `pidash.exe`, `where.exe`,
/// `powershell.exe`, the login shell — is a console-subsystem program. A GUI
/// parent spawning a console child without `CREATE_NO_WINDOW` allocates a
/// new console and flashes it, even when the child's stdio is piped.
///
/// This is the only place `Command::new` may appear in `desktop/src-tauri/src`;
/// the regression test in this file enforces it so a new spawn site cannot
/// forget the flag. Piped stdout/stderr keep working with the flag set.
pub(crate) fn hidden_command<P: AsRef<std::ffi::OsStr>>(program: P) -> Command {
    #[allow(unused_mut)]
    let mut cmd = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// Result of [`detect_pidash_cli`].
#[derive(Debug, Serialize, Clone)]
pub struct PidashStatus {
    /// `true` if a usable `pidash` binary was found.
    pub installed: bool,
    /// Absolute path to the discovered binary, if any.
    pub path: Option<PathBuf>,
    /// Version string the binary reported via `--version`. Best-effort —
    /// some failure modes leave this empty even when `installed=true`.
    pub version: Option<String>,
}

impl PidashStatus {
    /// The "nothing found" result — shared by every detection fallback path so
    /// a new field can't be defaulted inconsistently across copy-pasted literals.
    fn not_installed() -> Self {
        Self {
            installed: false,
            path: None,
            version: None,
        }
    }
}

/// Return plausible install paths for this OS, in priority order — the caller
/// probes them before falling back to `which`/`where`.
///
/// The order matters: prefer the path the OSS installer writes to so we always
/// find a self-installed binary before any user-managed one (brew, cargo, …).
///
/// We probe common package-manager locations *directly* rather than relying
/// only on the `which` fallback because a GUI app launched from Finder/Dock (or
/// the Windows shell) inherits a minimal PATH that omits `/opt/homebrew/bin`,
/// `~/.cargo/bin`, etc. Without this, detection returns a false negative on
/// those installs and the startup auto-install drops a *duplicate* copy over an
/// existing one.
fn known_install_paths() -> Vec<PathBuf> {
    known_install_paths_with(
        cfg!(windows),
        dirs_home(),
        std::env::var_os("LOCALAPPDATA").map(PathBuf::from),
        std::env::var_os("ProgramFiles").map(PathBuf::from),
    )
}

/// The install paths for one OS, in priority order. `windows`, `home`,
/// `local_app_data` and `program_files` are parameters rather than `cfg!` /
/// `std::env` so the Windows layout is covered by tests on every host.
pub(crate) fn known_install_paths_with(
    windows: bool,
    home: Option<PathBuf>,
    local_app_data: Option<PathBuf>,
    program_files: Option<PathBuf>,
) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let exe = if windows { "pidash.exe" } else { "pidash" };
    if let Some(home) = home {
        // OSS installer drops here on every platform: cargo-dist's
        // `install-path` from dist-workspace.toml in OSS pi-dash
        // (`~/.local/bin`, i.e. `%USERPROFILE%\.local\bin` on Windows).
        out.push(home.join(".local").join("bin").join(exe));
        // `cargo install pidash` — likely for a Rust CLI, and not on a
        // Finder-launched app's PATH.
        out.push(home.join(".cargo").join("bin").join(exe));
    }
    // Homebrew / manual locations, absent from a GUI app's inherited PATH.
    #[cfg(target_os = "macos")]
    if !windows {
        out.push(PathBuf::from("/opt/homebrew/bin/pidash")); // Apple Silicon brew
        out.push(PathBuf::from("/usr/local/bin/pidash")); // Intel brew / manual
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    if !windows {
        out.push(PathBuf::from("/usr/local/bin/pidash")); // manual install
        out.push(PathBuf::from("/home/linuxbrew/.linuxbrew/bin/pidash")); // linuxbrew
    }
    if windows {
        // Legacy bundled installs — kept as a fallback so an existing copy
        // is still found after the move to `.local\bin`.
        if let Some(base) = local_app_data {
            out.push(base.join("Programs").join("pidash").join("pidash.exe"));
        }
        // The per-machine MSI (runner/wix/main.wxs) installs here and adds
        // it to the system PATH; probe it directly for GUI apps whose
        // inherited PATH may lag.
        if let Some(base) = program_files {
            out.push(base.join("pidash").join("bin").join("pidash.exe"));
        }
    }
    out
}

/// Tiny inline `dirs::home_dir` so we don't add the `dirs` crate just for
/// this. `USERPROFILE` on Windows (where `HOME` is normally unset), `HOME`
/// elsewhere — the same rule the official installers end up using.
fn dirs_home() -> Option<PathBuf> {
    home_from_env(cfg!(windows), |key| std::env::var_os(key))
}

/// The user's home dir for install destinations (wrapper for setup.rs).
pub(crate) fn home_for_install() -> Option<PathBuf> {
    home_from_env(cfg!(windows), |key| std::env::var_os(key))
}

/// Convenience for `cli_install_dir` with no LOCALAPPDATA override.
pub(crate) fn cli_install_dir_for_home(home: &Path) -> PathBuf {
    cli_install_dir(home, None)
}

/// The home directory an environment names: `USERPROFILE` on Windows
/// (falling back to `HOME` for Git Bash / MSYS2 sessions that set it),
/// `HOME` elsewhere. Pure so the Windows layout is testable anywhere.
pub(crate) fn home_from_env(
    windows: bool,
    env: impl Fn(&str) -> Option<OsString>,
) -> Option<PathBuf> {
    if windows {
        env("USERPROFILE")
            .or_else(|| env("HOME"))
            .map(PathBuf::from)
    } else {
        env("HOME").map(PathBuf::from)
    }
}

/// On Unix, verify the executable bit is set. On Windows, file extension
/// is what determines executability; we already only probe `.exe` paths.
/// Returns true if the file at `path` is plausibly runnable.
fn is_executable(path: &Path) -> bool {
    if !path.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path)
            .map(|m| m.permissions().mode() & 0o111 != 0)
            .unwrap_or(false)
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// Probe duration cap. A misbehaving or hung binary at the discovered
/// path must not stall the IPC thread indefinitely.
const PROBE_VERSION_TIMEOUT: Duration = Duration::from_secs(2);

/// Run the discovered binary with `--version` and return its trimmed
/// first line. None on any failure — including a > PROBE_VERSION_TIMEOUT
/// hang, which we kill the child on. Callers treat "version unknown" as
/// detected-but-version-unknown rather than failing the whole detection.
fn probe_version(path: &PathBuf) -> Option<String> {
    let mut child = match hidden_command(path)
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(c) => c,
        Err(_) => return None,
    };

    let started = Instant::now();
    let output = loop {
        match child.try_wait() {
            Ok(Some(_status)) => {
                // Process exited; collect output below. wait_with_output
                // takes ownership of the child handle which is what we
                // want anyway.
                break child.wait_with_output().ok()?;
            }
            Ok(None) => {
                if started.elapsed() >= PROBE_VERSION_TIMEOUT {
                    let _ = kill_child(&mut child);
                    let _ = child.wait();
                    return None;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(_) => return None,
        }
    };

    if !output.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let first_line = stdout.lines().next()?.trim();
    if first_line.is_empty() {
        None
    } else {
        Some(first_line.to_string())
    }
}

/// Convenience wrapper for `Child::kill` that swallows errors. We call
/// this when a child has exceeded its deadline; the only thing to do on
/// kill-failure is move on, since we no longer trust the process.
fn kill_child(child: &mut Child) -> std::io::Result<()> {
    child.kill()
}

// ---------------------------------------------------------------------------
// Installing from the bundle
// ---------------------------------------------------------------------------

/// Where the standalone CLI goes, matching the official installer's
/// destination so the two never fight over different copies: `<home>/.local/bin`
/// on every platform (`%USERPROFILE%\.local\bin` on Windows). The network
/// installer uses the same directory since pidash-v0.1.29 (`install-path =
/// "~/.local/bin"`); earlier releases also targeted the user profile, just
/// spelled `$HOME` (PowerShell builtin) or `$env:HOME` (broken on Windows).
/// The `local_app_data` parameter is kept for call-site compatibility and
/// ignored: cargo-dist never installs to `%LOCALAPPDATA%`, only the MSI
/// (under `%ProgramFiles%\pidash\bin`) writes there.
pub(crate) fn cli_install_dir(home: &Path, _local_app_data: Option<&Path>) -> PathBuf {
    home.join(".local").join("bin")
}

/// The line appended to a shell profile so `~/.local/bin` is on PATH.
///
/// Guarded by its own `case` test so re-running is a no-op even if the user
/// already has the directory on PATH by other means, and idempotent on the
/// file because [`ensure_on_path`] refuses to append it twice.
#[cfg(any(unix, test))]
pub(crate) fn path_snippet(dir: &Path) -> String {
    format!(
        "\n# Added by Pi Dash Desktop — makes the bundled `pidash` CLI available.\ncase \":$PATH:\" in\n  *\":{dir}:\"*) ;;\n  *) export PATH=\"{dir}:$PATH\" ;;\nesac\n",
        dir = dir.display()
    )
}

/// True when `dir` is already listed in `path_var`.
#[cfg(any(unix, test))]
pub(crate) fn already_on_path(path_var: &str, dir: &Path) -> bool {
    let target = dir.to_string_lossy();
    path_var.split(':').any(|entry| entry == target)
}

/// The `pidash` the app ships, inside its own bundle: the same program the
/// standalone installer downloads, carried so the app can set Pi Dash up on
/// this computer offline (design §4.5, §4.7). The app never runs it from the
/// bundle; set-up installs it into the official location first.
pub(crate) fn bundled_cli<R: Runtime>(app: &AppHandle<R>) -> Option<PathBuf> {
    let name = if cfg!(windows) {
        "pidash.exe"
    } else {
        "pidash"
    };
    let path = tauri::Manager::path(app)
        .resource_dir()
        .ok()?
        .join("bin")
        .join(name);
    path.is_file().then_some(path)
}

// ---------------------------------------------------------------------------
// Bundled version + semver comparison (PIDESKAPP-137)
// ---------------------------------------------------------------------------

/// A parsed semver `major.minor.patch[-prerelease]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SemVer {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
    pub pre: Option<String>,
}

impl std::fmt::Display for SemVer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.pre {
            Some(pre) => write!(f, "{}.{}.{}-{pre}", self.major, self.minor, self.patch),
            None => write!(f, "{}.{}.{}", self.major, self.minor, self.patch),
        }
    }
}

/// Parse a bare `X.Y.Z[-pre][+build]` token. Build metadata is ignored for
/// ordering (SemVer §11). `None` on any non-numeric segment or wrong arity.
pub(crate) fn parse_semver(s: &str) -> Option<SemVer> {
    let s = s.trim();
    // Strip build metadata
    let core = s.split('+').next().unwrap_or(s);
    // Split pre-release at the first hyphen after the triple
    let (triple, pre) = match core.split_once('-') {
        Some((t, p)) if !p.is_empty() => (t, Some(p.to_string())),
        Some((t, _)) => (t, None),
        None => (core, None),
    };
    let mut parts = triple.split('.');
    let major = parts.next()?.trim().parse().ok()?;
    let minor = parts.next()?.trim().parse().ok()?;
    let patch = parts.next()?.trim().parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some(SemVer { major, minor, patch, pre })
}

/// Extract a version from `pidash --version` output.
///
/// The CLI reports `pidash X.Y.Z` (clap default), but be tolerant: also accept
/// `pidash-vX.Y.Z`, bare `X.Y.Z`, and a leading `v`. Any unrecognised output is
/// `None` (unknown → never overwrite).
pub(crate) fn extract_version_from_output(output: &str) -> Option<SemVer> {
    for token in output.split_whitespace() {
        let tok = token.trim().trim_matches('"').trim_matches('\'');
        // Handle `pidash-v0.1.30` as a single token
        let candidate = tok
            .strip_prefix("pidash-v")
            .or_else(|| tok.strip_prefix("pidash-"))
            .unwrap_or(tok);
        let candidate = candidate.strip_prefix('v').unwrap_or(candidate);
        if let Some(v) = parse_semver(candidate) {
            return Some(v);
        }
        // Token may be `0.1.30` with trailing punctuation (rare)
        let trimmed = candidate.trim_matches(|c: char| c == ',' || c == ';');
        if let Some(v) = parse_semver(trimmed) {
            return Some(v);
        }
    }
    // No version token found (e.g. "pidash version 0.1.30 (nightly)" is
    // covered above; plain "unknown" returns None)
    None
}

/// Parse a raw `PidashStatus::version` string (already a single line).
pub(crate) fn parse_version_string(s: &str) -> Option<SemVer> {
    extract_version_from_output(s)
}

/// Semver ordering: numeric triple first, then pre-release.
pub(crate) fn cmp_semver(a: &SemVer, b: &SemVer) -> std::cmp::Ordering {
    match (a.major, a.minor, a.patch).cmp(&(b.major, b.minor, b.patch)) {
        std::cmp::Ordering::Equal => {}
        other => return other,
    }
    match (&a.pre, &b.pre) {
        (None, None) => std::cmp::Ordering::Equal,
        // Pre-release < release for the same triple (SemVer §11.4)
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (Some(pa), Some(pb)) => cmp_pre_release(pa, pb),
    }
}

fn cmp_pre_release(a: &str, b: &str) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    let mut ai = a.split('.');
    let mut bi = b.split('.');
    loop {
        match (ai.next(), bi.next()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less, // shorter < longer when prefix equal
            (Some(_), None) => return Ordering::Greater,
            (Some(x), Some(y)) => {
                let xn = x.parse::<u64>().is_ok();
                let yn = y.parse::<u64>().is_ok();
                let ord = match (xn, yn) {
                    (true, true) => x.parse::<u64>().unwrap().cmp(&y.parse::<u64>().unwrap()),
                    (true, false) => Ordering::Less, // numeric < alphanumeric (SemVer §11.4.3)
                    (false, true) => Ordering::Greater,
                    (false, false) => x.cmp(y),
                };
                if ord != Ordering::Equal {
                    return ord;
                }
            }
        }
    }
}

/// What the app should do with the installed CLI given the bundled one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdateDecision {
    /// No CLI installed → install the bundled one.
    Install,
    /// Installed is older than bundled → auto-update (caller checks `cli_update_offer`).
    Update,
    /// Installed is same or newer → keep as-is (never downgrade).
    Keep,
    /// Either version is missing/unparseable → keep, never overwrite.
    Unknown,
}

/// Pure decision table (no I/O, fully tested):
/// - not installed → Install
/// - installed but either version unknown → Unknown
/// - installed < bundled → Update
/// - otherwise → Keep
pub(crate) fn decide_update(
    installed: bool,
    installed_ver: Option<SemVer>,
    bundled_ver: Option<SemVer>,
) -> UpdateDecision {
    if !installed {
        return UpdateDecision::Install;
    }
    let (iv, bv) = match (installed_ver, bundled_ver) {
        (Some(i), Some(b)) => (i, b),
        _ => return UpdateDecision::Unknown,
    };
    if cmp_semver(&iv, &bv) == std::cmp::Ordering::Less {
        UpdateDecision::Update
    } else {
        UpdateDecision::Keep
    }
}

/// Read the bundled version string from `bin/pidash.version` (no binary run).
pub(crate) fn bundled_version_path<R: Runtime>(app: &AppHandle<R>) -> Option<PathBuf> {
    let p = tauri::Manager::path(app)
        .resource_dir()
        .ok()?
        .join("bin")
        .join("pidash.version");
    p.is_file().then_some(p)
}

/// The bundled version as a bare string (`0.1.30`), if recorded.
pub(crate) fn bundled_version<R: Runtime>(app: &AppHandle<R>) -> Option<String> {
    let path = bundled_version_path(app)?;
    let text = std::fs::read_to_string(path).ok()?;
    let trimmed = text.trim().to_string();
    (!trimmed.is_empty()).then_some(trimmed)
}

/// The bundled version parsed as semver.
pub(crate) fn bundled_version_parsed<R: Runtime>(app: &AppHandle<R>) -> Option<SemVer> {
    let path = bundled_version_path(app)?;
    bundled_version_from_path(&path)
}

/// Testable helper: parse a version file's contents without an `AppHandle`.
pub(crate) fn bundled_version_from_path(path: &Path) -> Option<SemVer> {
    let text = std::fs::read_to_string(path).ok()?;
    parse_semver(text.trim())
}

// ---------------------------------------------------------------------------
// Deferred-restart marker (PIDESKAPP-137)
// ---------------------------------------------------------------------------

/// Name of the file recording a deferred post-update `pidash restart`.
///
/// When an auto-update copies a newer CLI while runners are busy, the restart
/// cannot run yet — but the next launch sees matching on-disk versions and
/// would conclude nothing is owed, so the running service would keep the old
/// binary. The marker (written beside the installed CLI, holding the version
/// just copied) makes the owed restart visible to later launches.
pub(crate) const PENDING_RESTART_FILE: &str = ".pidash-restart-pending";

/// Path of the pending-restart marker for the CLI installed in `cli_dir`.
pub(crate) fn pending_restart_path(cli_dir: &Path) -> PathBuf {
    cli_dir.join(PENDING_RESTART_FILE)
}

/// Record that the CLI in `cli_dir` was replaced with `new_version` but its
/// service was left running the old binary because runners were busy. A later
/// launch (or the manual update action) restarts when idle and clears this.
pub(crate) fn mark_restart_pending(cli_dir: &Path, new_version: &SemVer) -> Result<(), String> {
    std::fs::write(pending_restart_path(cli_dir), format!("{new_version}\n")).map_err(|e| {
        format!(
            "recording the deferred restart in {}: {e}",
            cli_dir.display()
        )
    })
}

/// The version a deferred restart is owed for, if a marker is present and
/// parses. A missing or corrupt marker reads as `None` (nothing provably
/// owed); callers drop a corrupt marker and fall through to the normal
/// version compare.
pub(crate) fn pending_restart_version(cli_dir: &Path) -> Option<SemVer> {
    let text = std::fs::read_to_string(pending_restart_path(cli_dir)).ok()?;
    parse_semver(text.trim())
}

/// Drop a pending-restart marker: after the restart ran, when the binary
/// changed again since the deferral (stale), or on a fresh install (no
/// restart can be owed when nothing was running before).
pub(crate) fn clear_restart_pending(cli_dir: &Path) {
    let _ = std::fs::remove_file(pending_restart_path(cli_dir));
}

/// Copy the bundled CLI to `dest_dir`, atomically, and make it executable.
pub(crate) fn copy_bundled_cli(bundled: &Path, dest_dir: &Path) -> Result<PathBuf, String> {
    std::fs::create_dir_all(dest_dir)
        .map_err(|e| format!("creating {}: {e}", dest_dir.display()))?;
    let name = bundled.file_name().ok_or("bundled CLI has no file name")?;
    let dest = dest_dir.join(name);
    // Write beside the target then rename: replacing a running binary in place
    // fails with ETXTBSY, and a half-copied `pidash` on PATH is worse than none.
    let staging = dest_dir.join(format!(".{}.pidash-install", name.to_string_lossy()));
    std::fs::copy(bundled, &staging)
        .map_err(|e| format!("copying {} → {}: {e}", bundled.display(), staging.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&staging, std::fs::Permissions::from_mode(0o755))
            .map_err(|e| format!("making {} executable: {e}", staging.display()))?;
    }
    // Windows refuses to replace an exe that is running (the service's
    // `pidash.exe`), but lets it be renamed: move it aside first, and put it
    // back if the new copy cannot take its place. The old copy is removed
    // on the next update, once nothing runs it.
    let aside = set_running_binary_aside(&dest)?;
    std::fs::rename(&staging, &dest).map_err(|e| {
        let _ = std::fs::remove_file(&staging);
        if let Some(aside) = &aside {
            let _ = std::fs::rename(aside, &dest);
        }
        format!("installing {}: {e}", dest.display())
    })?;
    Ok(dest)
}

/// Where a replaced binary is moved aside: `pidash.exe` → `pidash.exe.old`.
fn aside_path(dest: &Path) -> PathBuf {
    let mut name = dest.file_name().unwrap_or_default().to_os_string();
    name.push(".old");
    dest.with_file_name(name)
}

/// On Windows, rename an existing `dest` to [`aside_path`] so the new copy
/// can be renamed into place while the old one is still running. Returns
/// the aside path when something was moved. A no-op elsewhere: a rename
/// over a running binary works on Unix.
fn set_running_binary_aside(dest: &Path) -> Result<Option<PathBuf>, String> {
    if !cfg!(windows) || !dest.exists() {
        return Ok(None);
    }
    let aside = aside_path(dest);
    // Left by an earlier update; still locked if that copy is still running.
    let _ = std::fs::remove_file(&aside);
    std::fs::rename(dest, &aside)
        .map_err(|e| format!("moving the running {} aside: {e}", dest.display()))?;
    Ok(Some(aside))
}

/// Put `dir` on the user's PATH for future shells, if it isn't already.
///
/// Unix only, and deliberately conservative: it appends one guarded block to
/// the profiles that exist, and never rewrites what is already there. Windows
/// PATH lives in the registry, which this leaves alone: the app finds the
/// copy through [`known_install_paths`], and the user is told where it is.
#[cfg(unix)]
fn ensure_on_path(dir: &Path, home: &Path) -> Vec<String> {
    let mut notes = Vec::new();
    if already_on_path(&std::env::var("PATH").unwrap_or_default(), dir) {
        return notes;
    }
    let snippet = path_snippet(dir);
    let marker = "Added by Pi Dash Desktop";
    for profile in [".profile", ".zshrc", ".bashrc"] {
        let path = home.join(profile);
        if !path.exists() {
            continue;
        }
        match std::fs::read_to_string(&path) {
            Ok(existing) if existing.contains(marker) => continue,
            Ok(_) => {}
            Err(e) => {
                notes.push(format!("could not read {}: {e}", path.display()));
                continue;
            }
        }
        match std::fs::OpenOptions::new().append(true).open(&path) {
            Ok(mut file) => {
                use std::io::Write as _;
                if let Err(e) = file.write_all(snippet.as_bytes()) {
                    notes.push(format!("could not update {}: {e}", path.display()));
                } else {
                    notes.push(format!(
                        "added {} to PATH in {}",
                        dir.display(),
                        path.display()
                    ));
                }
            }
            Err(e) => notes.push(format!("could not open {}: {e}", path.display())),
        }
    }
    if notes.is_empty() {
        notes.push(format!(
            "{} is not on PATH; add it to your shell profile to use `pidash` in a terminal",
            dir.display()
        ));
    }
    notes
}

#[cfg(not(unix))]
fn ensure_on_path(dir: &Path, _home: &Path) -> Vec<String> {
    vec![format!(
        "{} is not on PATH; add it to your PATH to use `pidash` in a terminal",
        dir.display()
    )]
}

/// What a build with no bundled CLI says instead of downloading one.
pub(crate) const NO_BUNDLE_MESSAGE: &str = "This build of Pi Dash has no bundled pidash CLI to install. \
Install pidash with the verified installer attached to a pidash-v<version> release \
(install.sh, or install.ps1 on Windows) at https://github.com/The-AI-Republic/pi-dash/releases, \
then try again.";

/// Install the CLI from the app's own bundle. This is the only way the app
/// installs `pidash`: with no bundled copy it refuses ([`NO_BUNDLE_MESSAGE`])
/// rather than downloading one, and a failed copy leaves the installed
/// `pidash` as it was.
fn install_from_bundle<R: Runtime>(app: &AppHandle<R>) -> Result<PathBuf, String> {
    let bundled = bundled_cli(app);
    let home = dirs_home();
    let local_app_data = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    install_bundled(
        bundled.as_deref(),
        home.as_deref(),
        local_app_data.as_deref(),
        |line| {
            let _ = app.emit("pidash-install-log", serde_json::json!({ "line": line }));
        },
    )
}

pub(crate) fn install_bundled(
    bundled: Option<&Path>,
    home: Option<&Path>,
    local_app_data: Option<&Path>,
    mut log: impl FnMut(String),
) -> Result<PathBuf, String> {
    let Some(bundled) = bundled else {
        return Err(NO_BUNDLE_MESSAGE.to_string());
    };
    let home = home.ok_or("cannot find your home directory to install the pidash CLI into")?;
    let dest_dir = cli_install_dir(home, local_app_data);
    log(format!(
        "Installing the bundled pidash CLI into {}",
        dest_dir.display()
    ));
    let installed = copy_bundled_cli(bundled, &dest_dir)?;
    // A fresh install means no service was running this copy before, so no
    // restart can be owed: drop any stale deferral marker left by a removed CLI.
    clear_restart_pending(&dest_dir);
    log(format!("Installed {}", installed.display()));
    for note in ensure_on_path(&dest_dir, home) {
        log(note);
    }
    Ok(installed)
}

/// Sign the installed CLI in, using the grant the app already approved.
///
/// The app is signed in, so it can start a device-code grant and approve it
/// with its own session — the two calls the web UI's `/auth/device/` page
/// makes. What it must not do is write the CLI's credential file: the machine
/// token, the workspace binding and the config format all belong to the
/// runner. So it hands the approved device code to the installed CLI
/// (`pidash auth login --device-code-stdin`), which finishes exactly as an
/// interactive login would.
///
/// Output is streamed to the webview as `pidash-install-log`, the same channel
/// the installer uses.
#[tauri::command]
pub async fn pidash_cli_login<R: Runtime>(
    app: AppHandle<R>,
    device_code: String,
    cloud_url: String,
    workspace: Option<String>,
    force: Option<bool>,
) -> Result<(), String> {
    let status = detect_pidash_cli().await;
    let Some(cli) = status.path else {
        return Err("The pidash CLI is not installed yet.".to_string());
    };
    // A daemon signed in as another account is switched, not refused
    // (desktop_unified_signin U-2): the CLI signs the old account out,
    // parks its identity and restores the new account's own.
    let (args, stdin) = login_invocation(device_code, cloud_url, workspace, force.unwrap_or(false));
    let app_clone = app.clone();
    match tauri::async_runtime::spawn_blocking(move || {
        run_streaming(&app_clone, &cli, &args, stdin.as_deref(), None)
    })
    .await
    {
        Ok(result) => result,
        Err(e) => Err(format!("login task panicked: {e}")),
    }
}

/// The argv and stdin for the `pidash auth login` child of [`pidash_cli_login`].
///
/// The approved device code goes on **stdin** rather than argv, so it never
/// appears in the process table: the token endpoint asks for nothing but the
/// code, so anyone who can read it can redeem it.
fn login_invocation(
    device_code: String,
    cloud_url: String,
    workspace: Option<String>,
    force: bool,
) -> (Vec<String>, Option<String>) {
    let mut args = vec![
        "auth".to_string(),
        "login".to_string(),
        "--no-browser".to_string(),
        "--url".to_string(),
        cloud_url,
        "--device-code-stdin".to_string(),
    ];
    if let Some(slug) = workspace.filter(|s| !s.is_empty()) {
        args.push("--workspace".to_string());
        args.push(slug);
    }
    // Only for "Sign Pi Dash on this computer in as me" (design §4.6), after
    // the user chose to rebind a daemon bound to another cloud.
    if force {
        args.push("--force".to_string());
    }
    (args, Some(device_code))
}

/// Find `pidash` by name on PATH. Returns the absolute path resolved by
/// the OS's resolver. Used as a fallback after [`known_install_paths`]
/// to cover users who installed via brew / winget / a custom path.
fn which_pidash() -> Option<PathBuf> {
    let (cmd, arg) = if cfg!(windows) {
        ("where", "pidash")
    } else {
        ("which", "pidash")
    };
    let output = hidden_command(cmd)
        .arg(arg)
        .stdin(Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    // `which` and `where` both print one path per line; take the first.
    let stdout = String::from_utf8_lossy(&output.stdout);
    let first = stdout.lines().next()?.trim();
    if first.is_empty() {
        None
    } else {
        Some(PathBuf::from(first))
    }
}

/// Synchronous implementation of detection. Wrapped by the async Tauri
/// command so blocking subprocess calls don't stall the IPC dispatch
/// thread.
pub(crate) fn detect_pidash_cli_sync() -> PidashStatus {
    for candidate in known_install_paths() {
        if is_executable(&candidate) {
            let version = probe_version(&candidate);
            return PidashStatus {
                installed: true,
                path: Some(candidate),
                version,
            };
        }
    }
    if let Some(path) = which_pidash() {
        // `which` / `where` already resolved against an executable PATH
        // entry, so an exec-bit re-check is redundant; trust the OS
        // resolver. The probe handles any further "actually broken"
        // cases by reporting version=None.
        let version = probe_version(&path);
        return PidashStatus {
            installed: true,
            path: Some(path),
            version,
        };
    }
    PidashStatus::not_installed()
}

#[tauri::command]
pub async fn detect_pidash_cli() -> PidashStatus {
    // The sync helper makes blocking subprocess calls. Hand it to the
    // blocking pool rather than running it on the Tauri async runtime
    // thread (which is shared with all other IPC dispatch). A misbehaving
    // CLI binary that survives the per-probe timeout in probe_version
    // would still stall the blocking pool slot but not the IPC channel.
    tauri::async_runtime::spawn_blocking(detect_pidash_cli_sync)
        .await
        .unwrap_or_else(|_| PidashStatus::not_installed())
}

/// Module-level lock preventing concurrent install runs. Two rapid invokes
/// (double-click, accidental retry), or a manual install colliding with the
/// startup auto-install, would otherwise spawn parallel installer processes
/// racing on the same destination — corrupted binary, duplicated shell-rc
/// PATH entries, etc. Shared by both the manual command and the background
/// auto-install; released when the guard below drops.
static INSTALL_IN_PROGRESS: AtomicBool = AtomicBool::new(false);

/// User-facing message when an install can't start because one is already
/// running. Phrased to be accurate whether the in-flight install is a
/// double-click or the silent startup auto-install (which the user never
/// explicitly triggered), so it doesn't read as "you did something wrong".
const INSTALL_BUSY_MESSAGE: &str =
    "Pi Dash is already setting up the pidash CLI — please wait for it to finish, then try again.";

/// RAII guard over [`INSTALL_IN_PROGRESS`]. [`acquire`](Self::acquire) returns
/// `None` when an install is already in flight (the `compare_exchange` failed);
/// the returned guard clears the flag on drop, so any early return from the
/// install path releases the lock rather than leaking a stuck one. Single
/// definition shared by both install entry points (was duplicated per-fn).
struct InstallInProgressGuard;

impl InstallInProgressGuard {
    fn acquire() -> Option<Self> {
        INSTALL_IN_PROGRESS
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
            .then_some(InstallInProgressGuard)
    }
}

impl Drop for InstallInProgressGuard {
    fn drop(&mut self) {
        INSTALL_IN_PROGRESS.store(false, Ordering::Release);
    }
}

/// Event payload streamed during install. Stream chunks rather than a
/// single final blob so the UI can show progress for installers that
/// take 10-30s (download + extract).
///
/// `line` is raw bytes from the installer process decoded as UTF-8
/// (lossily on invalid bytes — common on Windows PowerShell which pipes
/// in the OEM codepage). The UI MUST render this as plain text only —
/// see the module-level "UI rendering contract" doc note.
///
/// `seq` is a monotonic counter shared by both reader threads, assigned as
/// each line is consumed. stdout and stderr are read on separate threads, so
/// events can otherwise arrive at the webview interleaved differently on each
/// render; the UI should order by `seq` for a stable log. (This gives a
/// deterministic total order, not true wall-clock chronology across the two
/// pipes — that would require a single combined stream upstream.)
#[derive(Debug, Serialize, Clone)]
struct InstallLogLine {
    stream: &'static str, // "stdout" | "stderr"
    line: String,
    seq: u64,
}

/// Install the app's bundled `pidash` and stream progress to the webview.
///
/// Returns Ok(()) once the bundled copy is in place. Returns Err(message) on
/// any failure mode the UI should surface (no bundled copy in this build, a
/// failed copy, install already in progress). The UI is expected to follow
/// up with a fresh [`detect_pidash_cli`] regardless.
#[tauri::command]
pub async fn install_pidash_cli<R: Runtime>(app: AppHandle<R>) -> Result<(), String> {
    // Concurrency guard — rejects re-entry (double-click, or a collision with
    // the background startup auto-install) rather than spawning a second
    // installer against the same destination. The guard clears the flag on
    // drop, covering every early return below.
    let Some(_guard) = InstallInProgressGuard::acquire() else {
        return Err(INSTALL_BUSY_MESSAGE.to_string());
    };

    // The app already ships this exact program (staged from a verified
    // runner release), so it installs that copy and nothing else: no network
    // installer, no fallback (design §4.5, PDASHOSS01-386).
    let bundle_app = app.clone();
    match tauri::async_runtime::spawn_blocking(move || install_from_bundle(&bundle_app)).await {
        Ok(result) => result.map(|_| ()),
        Err(e) => Err(format!("install task panicked: {e}")),
    }
}

/// Spawn `program` with stdout/stderr piped. `stdin`, when given, is written
/// to the child followed by EOF; otherwise the child gets a null stdin.
///
/// The child always targets the computer's standard Pi Dash install: any
/// `PIDASH_CONFIG_DIR` / `PIDASH_DATA_DIR` the app itself inherited is
/// removed, so no command the app runs can reach a re-rooted tree. `path`,
/// when given, replaces the child's `PATH` (the user's login-shell `PATH` for
/// `pidash install`, design §4.7).
pub(crate) fn spawn_piped(
    program: &Path,
    args: &[String],
    stdin: Option<&str>,
    path: Option<&str>,
) -> Result<Child, String> {
    use std::io::Write;

    let mut command = hidden_command(program);
    command
        .env_remove("PIDASH_CONFIG_DIR")
        .env_remove("PIDASH_DATA_DIR");
    if let Some(path) = path {
        command.env("PATH", path);
    }
    let mut child = command
        .args(args)
        .stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("failed to spawn {}: {e}", program.display()))?;

    if let Some(input) = stdin {
        // A child that exits without reading (e.g. an older CLI rejecting the
        // flag) breaks the pipe; ignore that so its own error output is still
        // streamed and its exit status reported.
        if let Some(mut pipe) = child.stdin.take() {
            let _ = pipe.write_all(input.as_bytes());
        }
        // `pipe` dropped here: the child sees EOF instead of blocking forever.
    }
    Ok(child)
}

/// Run `program` and stream its output to the webview as
/// `pidash-install-log` events. Used for the installer and for every `pidash`
/// command the set-up runs.
pub(crate) fn run_streaming<R: Runtime>(
    app: &AppHandle<R>,
    program: &Path,
    args: &[String],
    stdin: Option<&str>,
    path: Option<&str>,
) -> Result<(), String> {
    use std::io::{BufRead, BufReader};

    let mut child = spawn_piped(program, args, stdin, path)?;

    // Take stdout/stderr before wait() so we can stream them in parallel.
    let stdout = child.stdout.take().ok_or("missing stdout pipe")?;
    let stderr = child.stderr.take().ok_or("missing stderr pipe")?;

    // Monotonic sequence shared by both reader threads: each emitted line gets
    // the next value, giving the UI a stable total order to sort by despite the
    // two threads racing to emit (see InstallLogLine::seq).
    let seq = Arc::new(AtomicU64::new(0));

    let app_stdout = app.clone();
    let seq_stdout = Arc::clone(&seq);
    let stdout_thread = std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            let _ = app_stdout.emit(
                "pidash-install-log",
                InstallLogLine {
                    stream: "stdout",
                    line,
                    seq: seq_stdout.fetch_add(1, Ordering::Relaxed),
                },
            );
        }
    });
    let app_stderr = app.clone();
    let seq_stderr = Arc::clone(&seq);
    let stderr_thread = std::thread::spawn(move || {
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            let _ = app_stderr.emit(
                "pidash-install-log",
                InstallLogLine {
                    stream: "stderr",
                    line,
                    seq: seq_stderr.fetch_add(1, Ordering::Relaxed),
                },
            );
        }
    });

    let status = child
        .wait()
        .map_err(|e| format!("installer wait failed: {e}"))?;
    // Join readers so all output has flushed before we report exit. If a
    // reader panics we log the panic at stderr (the desktop's stderr, not
    // the webview log stream) — useful in debug builds; harmless in
    // release because the panic doesn't surface to the user.
    if let Err(e) = stdout_thread.join() {
        eprintln!("pidash install: stdout reader panicked: {e:?}");
    }
    if let Err(e) = stderr_thread.join() {
        eprintln!("pidash install: stderr reader panicked: {e:?}");
    }

    if !status.success() {
        return Err(format!(
            "{} exited with status {} — see the log for details",
            program
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
            status
                .code()
                .map(|c| c.to_string())
                .unwrap_or_else(|| "<signal>".to_string())
        ));
    }
    Ok(())
}

#[cfg(test)]
mod login_tests {
    use super::*;

    const CODE: &str = "dev-code-SECRET-123";

    fn invocation() -> (Vec<String>, Option<String>) {
        login_invocation(
            CODE.to_string(),
            "https://pidash.example.com".to_string(),
            Some("acme".to_string()),
            false,
        )
    }

    #[test]
    fn device_code_is_not_on_argv() {
        // argv is readable by other local processes (`ps`, /proc/<pid>/cmdline)
        // and the approved code is a bearer credential.
        let (args, stdin) = invocation();
        assert!(
            !args.iter().any(|a| a.contains(CODE)),
            "device code leaked into argv: {args:?}"
        );
        assert_eq!(stdin.as_deref(), Some(CODE));
        assert_eq!(
            args,
            [
                "auth",
                "login",
                "--no-browser",
                "--url",
                "https://pidash.example.com",
                "--device-code-stdin",
                "--workspace",
                "acme"
            ]
        );
        let (forced, _) = login_invocation(CODE.into(), "https://x".into(), None, true);
        assert_eq!(forced.last().map(String::as_str), Some("--force"));
    }

    /// End to end against a stand-in `pidash` that records what it was given.
    #[cfg(unix)]
    #[test]
    fn login_child_receives_the_code_on_stdin_only() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::tempdir().unwrap();
        let fake = tmp.path().join("pidash");
        std::fs::write(
            &fake,
            "#!/bin/sh\ndir=$(dirname \"$0\")\n\
             tr '\\0' ' ' < /proc/$$/cmdline > \"$dir/cmdline\" 2>/dev/null || echo \"$*\" > \"$dir/cmdline\"\n\
             cat > \"$dir/stdin\"\n",
        )
        .unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();

        let (args, stdin) = invocation();
        let mut child = spawn_piped(&fake, &args, stdin.as_deref(), None).unwrap();
        assert!(child.wait().unwrap().success());

        let cmdline = std::fs::read_to_string(tmp.path().join("cmdline")).unwrap();
        assert!(
            cmdline.contains("--url"),
            "cmdline not captured: {cmdline:?}"
        );
        assert!(
            !cmdline.contains(CODE),
            "device code visible in the process table: {cmdline:?}"
        );
        assert_eq!(
            std::fs::read_to_string(tmp.path().join("stdin")).unwrap(),
            CODE
        );
    }
}

#[cfg(test)]
mod bundle_install_tests {
    use super::*;

    #[test]
    fn install_dir_matches_the_official_installer() {
        let home = PathBuf::from("/home/dev");
        assert_eq!(
            cli_install_dir(&home, None),
            home.join(".local").join("bin")
        );
        // LOCALAPPDATA must not divert the copy — cargo-dist never
        // installs there, so the bundled copy and the runner installer's
        // copy stay the same file on every platform.
        let lad = PathBuf::from("C:\\Users\\dev\\AppData\\Local");
        assert_eq!(
            cli_install_dir(&home, Some(&lad)),
            home.join(".local").join("bin")
        );
        let win_home = PathBuf::from("C:\\Users\\dev");
        assert_eq!(
            cli_install_dir(&win_home, Some(&lad)),
            win_home.join(".local").join("bin")
        );
    }

    #[test]
    fn already_on_path_matches_whole_entries_only() {
        let dir = PathBuf::from("/home/dev/.local/bin");
        assert!(already_on_path("/usr/bin:/home/dev/.local/bin:/bin", &dir));
        assert!(!already_on_path("/usr/bin:/bin", &dir));
        // A prefix of another entry is not a match.
        assert!(!already_on_path("/home/dev/.local/bin2:/bin", &dir));
    }

    #[test]
    fn path_snippet_is_self_guarding() {
        let snippet = path_snippet(Path::new("/home/dev/.local/bin"));
        // Sourcing it twice must not duplicate the entry, so it tests PATH
        // before exporting.
        assert!(snippet.contains("case \":$PATH:\""));
        assert!(snippet.contains("/home/dev/.local/bin"));
        assert!(snippet.contains("Added by Pi Dash Desktop"));
    }

    #[test]
    fn copy_is_atomic_and_executable() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("pidash");
        std::fs::write(&src, b"#!/bin/sh\necho hi\n").unwrap();
        let dest_dir = tmp.path().join("bin");
        let installed = copy_bundled_cli(&src, &dest_dir).unwrap();
        assert_eq!(installed, dest_dir.join("pidash"));
        assert_eq!(std::fs::read(&installed).unwrap(), b"#!/bin/sh\necho hi\n");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&installed).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o755, "installed CLI must be executable");
        }
        // No staging file left behind.
        let leftovers: Vec<_> = std::fs::read_dir(&dest_dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with('.'))
            .collect();
        assert!(
            leftovers.is_empty(),
            "staging file left behind: {leftovers:?}"
        );
    }

    #[test]
    fn copy_replaces_an_existing_install() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("pidash");
        std::fs::write(&src, b"new").unwrap();
        let dest_dir = tmp.path().join("bin");
        std::fs::create_dir_all(&dest_dir).unwrap();
        std::fs::write(dest_dir.join("pidash"), b"old").unwrap();
        let installed = copy_bundled_cli(&src, &dest_dir).unwrap();
        assert_eq!(std::fs::read(&installed).unwrap(), b"new");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_replaced_binary_is_moved_aside_next_to_it() {
        assert_eq!(
            aside_path(Path::new("/x/bin/pidash.exe")),
            PathBuf::from("/x/bin/pidash.exe.old")
        );
    }

    #[test]
    fn shared_seq_counter_is_unique_and_contiguous_across_threads() {
        // Mirrors run_installer's two-reader-thread pattern: both threads pull
        // seq values from one shared AtomicU64. The UI sorts log lines by seq,
        // so the load-bearing property is that no two lines ever get the same
        // seq (and none is skipped) regardless of thread interleaving.
        let seq = Arc::new(AtomicU64::new(0));
        let per_thread = 1000u64;
        let handles: Vec<_> = (0..2)
            .map(|_| {
                let s = Arc::clone(&seq);
                std::thread::spawn(move || {
                    (0..per_thread)
                        .map(|_| s.fetch_add(1, Ordering::Relaxed))
                        .collect::<Vec<u64>>()
                })
            })
            .collect();
        let mut all: Vec<u64> = handles
            .into_iter()
            .flat_map(|h| h.join().expect("thread joins"))
            .collect();
        all.sort_unstable();
        // Exactly 0..2000, each exactly once — unique and contiguous.
        assert_eq!(all, (0..2 * per_thread).collect::<Vec<u64>>());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn known_install_paths_probe_homebrew_on_macos() {
        // A Finder/Dock-launched app inherits a minimal PATH without Homebrew
        // dirs, so detection must probe them directly (else auto-install drops
        // a duplicate over an existing brew install).
        let paths = known_install_paths();
        assert!(paths.contains(&PathBuf::from("/opt/homebrew/bin/pidash")));
        assert!(paths.contains(&PathBuf::from("/usr/local/bin/pidash")));
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    #[test]
    fn known_install_paths_probe_common_dirs_on_linux() {
        let paths = known_install_paths();
        // ~/.local/bin (OSS installer) is probed first for priority.
        assert!(paths.first().is_some_and(|p| p.ends_with("pidash")));
        assert!(paths.contains(&PathBuf::from("/usr/local/bin/pidash")));
        assert!(paths.contains(&PathBuf::from("/home/linuxbrew/.linuxbrew/bin/pidash")));
    }

    fn env_of(vars: &'static [(&'static str, &'static str)]) -> impl Fn(&str) -> Option<OsString> {
        move |key| {
            vars.iter()
                .find(|(k, _)| *k == key)
                .map(|(_, v)| OsString::from(v))
        }
    }

    /// A GUI process started from Explorer or the Start menu has
    /// USERPROFILE and LOCALAPPDATA but no HOME; home resolution must
    /// still find the profile directory (PIDESKAPP-28/44).
    #[test]
    fn home_resolution_on_windows_without_home() {
        let env = env_of(&[
            ("USERPROFILE", "C:\\Users\\dev"),
            ("LOCALAPPDATA", "C:\\Users\\dev\\AppData\\Local"),
        ]);
        assert_eq!(
            home_from_env(true, env),
            Some(PathBuf::from("C:\\Users\\dev"))
        );
        // Git Bash / MSYS2 sessions set HOME instead of USERPROFILE.
        assert_eq!(
            home_from_env(true, env_of(&[("HOME", "C:\\Users\\dev")])),
            Some(PathBuf::from("C:\\Users\\dev"))
        );
        // Unix ignores USERPROFILE.
        assert_eq!(
            home_from_env(false, env_of(&[("USERPROFILE", "/home/dev")])),
            None
        );
        assert_eq!(
            home_from_env(false, env_of(&[("HOME", "/home/dev")])),
            Some(PathBuf::from("/home/dev"))
        );
    }

    /// On Windows the official installer writes `%USERPROFILE%\.local\bin`
    /// (PIDESKAPP-178); detection must probe it first so a network install
    /// is found immediately, with legacy/MSI locations as fallbacks.
    #[test]
    fn known_install_paths_probe_windows_profile_first() {
        let home = PathBuf::from("C:\\Users\\dev");
        let lad = PathBuf::from("C:\\Users\\dev\\AppData\\Local");
        let pf = PathBuf::from("C:\\Program Files");
        let paths = known_install_paths_with(
            true,
            Some(home.clone()),
            Some(lad.clone()),
            Some(pf.clone()),
        );
        // Installer destination is probed first for priority.
        assert_eq!(
            paths.first(),
            Some(&home.join(".local").join("bin").join("pidash.exe"))
        );
        assert!(paths.contains(&home.join(".cargo").join("bin").join("pidash.exe")));
        // Legacy bundled location and per-machine MSI are fallbacks, not
        // the primary — they must not precede the installer copy.
        let legacy = lad.join("Programs").join("pidash").join("pidash.exe");
        let msi = pf.join("pidash").join("bin").join("pidash.exe");
        assert!(paths.contains(&legacy));
        assert!(paths.contains(&msi));
        assert!(
            paths.iter().position(|p| p == &legacy).unwrap()
                > paths
                    .iter()
                    .position(|p| p == &home.join(".local").join("bin").join("pidash.exe"))
                    .unwrap(),
            "installer copy must be probed before the legacy copy"
        );
    }

    /// The app installs only the `pidash` it shipped with. A build with no
    /// bundled copy refuses and says how to install a verified release. It
    /// never falls back to downloading an installer that does not check
    /// what it fetches (PDASHOSS01-386).
    #[test]
    fn a_build_without_a_bundled_cli_refuses_instead_of_downloading() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let mut lines = Vec::new();
        let err = install_bundled(None, Some(&home), None, |l| lines.push(l)).unwrap_err();
        assert_eq!(err, NO_BUNDLE_MESSAGE);
        assert!(
            err.contains("install.sh") && err.contains("install.ps1"),
            "{err}"
        );
        assert!(!err.contains("releases/latest"), "{err}");
        // Points at the releases, to pick a tagged runner release, not at a
        // document that may show a mutable-latest one-liner.
        assert!(
            err.contains("https://github.com/The-AI-Republic/pi-dash/releases")
                && err.contains("pidash-v"),
            "{err}"
        );
        assert!(!err.contains("README"), "{err}");
        assert!(
            !cli_install_dir(&home, None).exists(),
            "nothing may be installed"
        );
        assert!(lines.is_empty(), "{lines:?}");
    }

    /// A bundled copy that cannot be installed is an error, and the copy
    /// already installed is left exactly as it was.
    #[test]
    fn a_failed_bundled_install_leaves_the_active_install_alone() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let dest_dir = cli_install_dir(&home, None);
        std::fs::create_dir_all(&dest_dir).unwrap();
        let name = if cfg!(windows) {
            "pidash.exe"
        } else {
            "pidash"
        };
        std::fs::write(dest_dir.join(name), b"active").unwrap();
        let missing = tmp.path().join("bundle").join(name);
        let err = install_bundled(Some(&missing), Some(&home), None, |_| {}).unwrap_err();
        assert!(err.contains("copying"), "{err}");
        assert_eq!(std::fs::read(dest_dir.join(name)).unwrap(), b"active");
    }

    /// The copy into the staging file succeeds but moving it into place
    /// fails: what is at the destination stays, and no staging file is left.
    /// (A non-empty directory at the destination makes the rename fail on
    /// Unix; on Windows it would be set aside like a running binary.)
    #[cfg(unix)]
    #[test]
    fn a_failed_move_into_place_leaves_the_destination_alone() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let dest_dir = cli_install_dir(&home, None);
        let blocker = dest_dir.join("pidash");
        std::fs::create_dir_all(&blocker).unwrap();
        std::fs::write(blocker.join("keep"), b"active").unwrap();
        let bundled = tmp.path().join("pidash");
        std::fs::write(&bundled, b"bundled").unwrap();

        let err = install_bundled(Some(&bundled), Some(&home), None, |_| {}).unwrap_err();
        assert!(err.contains("installing"), "{err}");
        assert_eq!(std::fs::read(blocker.join("keep")).unwrap(), b"active");
        let mut left: Vec<_> = std::fs::read_dir(&dest_dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        left.sort();
        assert_eq!(left, vec!["pidash".to_string()], "staging file left behind");
    }

    #[test]
    fn the_bundled_cli_is_installed_into_the_official_location() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let name = if cfg!(windows) {
            "pidash.exe"
        } else {
            "pidash"
        };
        let bundled = tmp.path().join(name);
        std::fs::write(&bundled, b"bundled").unwrap();
        let mut lines = Vec::new();
        let installed =
            install_bundled(Some(&bundled), Some(&home), None, |l| lines.push(l)).unwrap();
        assert_eq!(installed, cli_install_dir(&home, None).join(name));
        assert_eq!(std::fs::read(&installed).unwrap(), b"bundled");
        assert!(
            lines.iter().any(|l| l.starts_with("Installed ")),
            "{lines:?}"
        );
    }

    /// No network installer is left in the app: no release URL, no
    /// cargo-dist installer, no "downloading instead" fallback.
    #[test]
    fn the_app_carries_no_network_installer() {
        // Every line outside the `#[cfg(test)] mod` blocks, wherever they
        // sit in the file.
        let source = include_str!("pidash_cli.rs");
        let mut code = String::new();
        let mut lines = source.lines().peekable();
        while let Some(line) = lines.next() {
            if line == "#[cfg(test)]" && lines.peek().is_some_and(|l| l.starts_with("mod ")) {
                for inner in lines.by_ref() {
                    if inner == "}" {
                        break;
                    }
                }
                continue;
            }
            code.push_str(line);
            code.push('\n');
        }
        assert!(
            code.contains("fn install_from_bundle"),
            "the scan lost the app code"
        );
        for needle in [
            "releases/download",
            "releases/latest",
            "pidash-installer.sh",
            "pidash-installer.ps1",
            "downloading instead",
            "Invoke-WebRequest",
            "curl ",
        ] {
            assert!(
                !code.contains(needle),
                "pidash_cli.rs still contains {needle:?}"
            );
        }
    }
}

#[cfg(test)]
mod hidden_command_regression {
    use std::path::PathBuf;

    fn slice_fn<'a>(src: &'a str, needle: &str) -> &'a str {
        let start = src
            .find(needle)
            .unwrap_or_else(|| panic!("function {needle:?} not found"));
        let open = src[start..]
            .find('{')
            .unwrap_or_else(|| panic!("no opening brace for {needle:?}"));
        let mut depth = 0usize;
        for (i, c) in src[start + open..].char_indices() {
            match c {
                '{' => depth += 1,
                '}' => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        return &src[start..start + open + i + 1];
                    }
                }
                _ => {}
            }
        }
        &src[start..]
    }

    /// PIDESKAPP-115: a GUI-subsystem parent spawning a console child without
    /// CREATE_NO_WINDOW flashes a console window. Every spawn in
    /// `desktop/src-tauri/src` must go through `hidden_command` so a new site
    /// cannot forget the flag. This test scans the source so it runs on Linux
    /// CI too.
    #[test]
    fn all_child_spawns_go_through_hidden_command() {
        let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let src = std::fs::read_to_string(manifest.join("src").join("pidash_cli.rs"))
            .expect("reading pidash_cli.rs");
        // Helper must exist.
        assert!(
            src.contains("fn hidden_command"),
            "missing shared hidden_command helper — add it in pidash_cli.rs"
        );
        // The helper itself must construct the Command.
        let helper = slice_fn(&src, "fn hidden_command");
        assert!(
            helper.contains("Command::new"),
            "hidden_command must be the only place that calls Command::new"
        );
        // Each spawn site must call the helper and must not contain a bare
        // construction. Check the function bodies only, so this test's own
        // search string cannot self-match.
        for fname in ["fn probe_version", "fn which_pidash", "fn spawn_piped"] {
            let body = slice_fn(&src, fname);
            assert!(
                body.contains("hidden_command("),
                "{fname} must spawn via hidden_command, got:\n{body}"
            );
            assert!(
                !body.contains("Command::new"),
                "{fname} still contains a bare Command::new — use hidden_command"
            );
        }
        // setup.rs login-shell spawn (Unix-only today) must also go through it.
        let setup_src = std::fs::read_to_string(manifest.join("src").join("setup.rs"))
            .expect("reading setup.rs");
        let body = slice_fn(&setup_src, "fn login_shell_path_with");
        assert!(
            body.contains("hidden_command("),
            "login_shell_path_with must spawn via hidden_command, got:\n{body}"
        );
        assert!(
            !body.contains("Command::new"),
            "login_shell_path_with still contains a bare Command::new"
        );
    }
}

#[cfg(test)]
mod version_tests {
    use super::*;

    fn v(s: &str) -> SemVer {
        parse_semver(s).unwrap_or_else(|| panic!("bad semver {s}"))
    }

    #[test]
    fn parse_semver_accepts_release_and_prerelease() {
        assert_eq!(v("0.1.30"), SemVer { major: 0, minor: 1, patch: 30, pre: None });
        assert_eq!(v("0.1.23-rc.7"), SemVer { major: 0, minor: 1, patch: 23, pre: Some("rc.7".into()) });
        // build metadata ignored
        assert_eq!(v("1.2.3+build.5"), v("1.2.3"));
        assert_eq!(v("1.2.3-rc.1+exp.sha.5114f85"), SemVer { major: 1, minor: 2, patch: 3, pre: Some("rc.1".into()) });
        // invalid
        assert!(parse_semver("1.2").is_none());
        assert!(parse_semver("a.b.c").is_none());
        assert!(parse_semver("1.2.3.4").is_none());
        assert!(parse_semver("").is_none());
    }

    #[test]
    fn extract_version_from_output_is_tolerant() {
        for (input, expected) in [
            ("pidash 0.1.30", "0.1.30"),
            ("pidash 0.1.23-rc.7", "0.1.23-rc.7"),
            ("pidash-v0.1.30", "0.1.30"),
            ("pidash 0.1.30 (2026-11-12)", "0.1.30"),
            ("0.1.30", "0.1.30"),
            ("v0.1.30", "0.1.30"),
        ] {
            let out = extract_version_from_output(input).unwrap();
            assert_eq!(out, v(expected), "{input}");
        }
        assert!(extract_version_from_output("unknown").is_none());
        assert!(extract_version_from_output("").is_none());
        assert!(extract_version_from_output("pidash").is_none());
        // parse_version_string is the wrapper used for `PidashStatus::version`
        assert_eq!(parse_version_string("pidash 0.1.30"), Some(v("0.1.30")));
        assert_eq!(parse_version_string("garbage"), None);
    }

    #[test]
    fn cmp_semver_orders_triples_then_prerelease() {
        use std::cmp::Ordering::*;
        assert_eq!(cmp_semver(&v("0.1.30"), &v("0.1.29")), Greater);
        assert_eq!(cmp_semver(&v("0.2.0"), &v("0.1.99")), Greater);
        assert_eq!(cmp_semver(&v("1.0.0"), &v("0.99.99")), Greater);
        assert_eq!(cmp_semver(&v("0.1.30"), &v("0.1.30")), Equal);
        // Pre-release < release for the same triple (SemVer §11.4)
        assert_eq!(cmp_semver(&v("0.1.30-rc.7"), &v("0.1.30")), Less);
        assert_eq!(cmp_semver(&v("0.1.30"), &v("0.1.30-rc.7")), Greater);
        // Two pre-releases order lexically/numerically per spec
        assert_eq!(cmp_semver(&v("0.1.30-rc.1"), &v("0.1.30-rc.2")), Less);
        assert_eq!(cmp_semver(&v("0.1.30-rc.10"), &v("0.1.30-rc.2")), Greater);
        // Numeric pre < alphanumeric pre
        assert_eq!(cmp_semver(&v("0.1.30-1"), &v("0.1.30-a")), Less);
        // Shorter pre < longer when prefix equal
        assert_eq!(cmp_semver(&v("0.1.30-rc"), &v("0.1.30-rc.1")), Less);
    }

    #[test]
    fn decide_update_covers_all_cases() {
        // Missing → Install
        assert_eq!(decide_update(false, None, Some(v("0.1.30"))), UpdateDecision::Install);
        assert_eq!(decide_update(false, Some(v("0.1.29")), Some(v("0.1.30"))), UpdateDecision::Install);
        // Older → Update
        assert_eq!(decide_update(true, Some(v("0.1.29")), Some(v("0.1.30"))), UpdateDecision::Update);
        assert_eq!(decide_update(true, Some(v("0.1.30-rc.7")), Some(v("0.1.30"))), UpdateDecision::Update);
        assert_eq!(decide_update(true, Some(v("0.1.23-rc.7")), Some(v("0.1.30"))), UpdateDecision::Update);
        // Same → Keep, never downgrade
        assert_eq!(decide_update(true, Some(v("0.1.30")), Some(v("0.1.30"))), UpdateDecision::Keep);
        // Newer installed → Keep (no downgrade)
        assert_eq!(decide_update(true, Some(v("0.1.31")), Some(v("0.1.30"))), UpdateDecision::Keep);
        assert_eq!(decide_update(true, Some(v("0.1.30")), Some(v("0.1.29"))), UpdateDecision::Keep);
        // Unparseable / missing version → Unknown (never overwrite)
        assert_eq!(decide_update(true, None, Some(v("0.1.29"))), UpdateDecision::Unknown);
        assert_eq!(decide_update(true, Some(v("0.1.29")), None), UpdateDecision::Unknown);
        assert_eq!(decide_update(true, None, None), UpdateDecision::Unknown);
    }

    #[test]
    fn bundled_version_file_roundtrip() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("pidash.version");
        std::fs::write(&path, "0.1.30\n").unwrap();
        assert_eq!(bundled_version_from_path(&path), Some(v("0.1.30")));
        assert_eq!(bundled_version_from_path(&tmp.path().join("missing")), None);
        std::fs::write(&path, "garbage\n").unwrap();
        assert_eq!(bundled_version_from_path(&path), None);
    }

    #[test]
    fn older_pre_release_install_is_updated_to_stable() {
        // The exact drift the issue cites: pinned pre-release 0.1.23-rc.7 vs stable 0.1.30
        let installed = parse_version_string("pidash 0.1.23-rc.7").unwrap();
        let bundled = parse_semver("0.1.30").unwrap();
        assert_eq!(decide_update(true, Some(installed), Some(bundled)), UpdateDecision::Update);
    }

    #[test]
    fn semver_display_round_trips() {
        assert_eq!(v("0.1.30").to_string(), "0.1.30");
        assert_eq!(v("0.1.23-rc.7").to_string(), "0.1.23-rc.7");
        assert_eq!(v("1.2.3+build.5").to_string(), "1.2.3");
    }

    #[test]
    fn restart_marker_round_trips_the_copied_version() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        assert_eq!(pending_restart_version(dir), None);
        mark_restart_pending(dir, &v("0.1.30")).unwrap();
        assert_eq!(pending_restart_version(dir), Some(v("0.1.30")));
        // Pre-release versions survive the round trip too.
        mark_restart_pending(dir, &v("0.1.23-rc.7")).unwrap();
        assert_eq!(pending_restart_version(dir), Some(v("0.1.23-rc.7")));
        clear_restart_pending(dir);
        assert_eq!(pending_restart_version(dir), None);
        // Clearing an absent marker is a no-op.
        clear_restart_pending(dir);
    }

    #[test]
    fn restart_marker_lives_beside_the_installed_cli() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("bin");
        std::fs::create_dir(&dir).unwrap();
        mark_restart_pending(&dir, &v("0.1.30")).unwrap();
        assert_eq!(pending_restart_path(&dir).file_name().unwrap(), PENDING_RESTART_FILE);
        assert!(pending_restart_path(&dir).is_file());
        // A corrupt marker reads as nothing owed (callers drop it).
        std::fs::write(pending_restart_path(&dir), "not-a-version\n").unwrap();
        assert_eq!(pending_restart_version(&dir), None);
    }
}

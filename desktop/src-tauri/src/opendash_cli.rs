// Copyright (c) 2023-present AI Republic, Inc. and contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.

//! Detection + installation of the Open Dash CLI (the OSS local runner).
//!
//! The OSS team ships the CLI via cargo-dist on two release lines (rename
//! design §5 "P2, rev 5"): `opendash-v*.*.*` releases carry the `opendash`
//! command only, `pidash-v*.*.*` releases carry `pidash` and `opendash`
//! (installed runners update from them). The desktop release bundles
//! `opendash` from an `opendash-v` tag (a build from an older release bundles
//! `pidash`), staged only after the release's signed manifest verifies
//! (`desktop/scripts/bundle_agents.py`).
//!
//! An install is on the `opendash` line when its directory holds `opendash`
//! and no `pidash`, and on the `pidash` line otherwise — the rule the runner
//! itself uses (`runner/src/util/self_exe.rs`). Detection finds either, and
//! the app uses the daemon it finds as is. "Update Open Dash on this
//! computer" keeps an install on its line, with one exception: a `pidash`
//! install this app put there (no cargo-dist receipt) is replaced by the
//! `opendash` the app carries, the same takeover `install.sh` does.
//!
//! The desktop wrapper consumes the runner over IPC for the local-runner
//! feature (desktop+runner on the same machine talk directly, bypassing the
//! cloud's WebSocket reroute). This module exposes two Tauri commands:
//!
//!   * [`detect_opendash_cli`] — non-destructive probe; returns whether and
//!     where the binary is installed plus its reported version.
//!   * [`install_opendash_cli`] — gated behind UI confirmation; copies the
//!     app's bundled `pidash` into `$HOME/.local/bin`
//!     (`%USERPROFILE%\.local\bin` on Windows, where the runner's own
//!     installer puts it) and streams progress back to the webview as
//!     ``opendash-install-log`` events.
//!
//! Security posture: the app installs only the `pidash` it shipped with.
//! It never downloads an installer: a build with no bundled copy refuses
//! and points at the runner's verified install wrappers. JS in the webview
//! can only `invoke('install_opendash_cli')`; the command decides the rest.
//! This is the explicit reason we did NOT add `tauri-plugin-shell` and
//! surface raw shell execution.
//!
//! UI rendering contract: the install log lines emitted on
//! `opendash-install-log` events MUST be rendered as **plain text only** by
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

/// Native event name for CLI install and setup log lines streamed to the webview.
pub(crate) const CLI_INSTALL_LOG_EVENT: &str = "opendash-install-log";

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

/// The CLI's command names, in the order detection prefers them.
pub(crate) const COMMANDS: [&str; 2] = ["opendash", "pidash"];

/// `command` as an executable file name on this OS (`opendash.exe`).
fn exe_name(command: &str, windows: bool) -> String {
    if windows {
        format!("{command}.exe")
    } else {
        command.to_string()
    }
}

/// The release line of an install (rename design §5 "P2, rev 5").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Line {
    /// Installed from an `opendash-v` release: `opendash` alone.
    Opendash,
    /// Installed from a `pidash-v` release (both commands), or by an older
    /// app or installer (`pidash`, perhaps with an `opendash` alias).
    Pidash,
}

impl Line {
    pub(crate) fn command(self) -> &'static str {
        match self {
            Line::Opendash => "opendash",
            Line::Pidash => "pidash",
        }
    }
}

/// The command a CLI path names (`/x/opendash.exe` -> `opendash`).
pub(crate) fn command_of(cli: &Path) -> String {
    cli.file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "pidash".into())
}

/// The line of the install `cli` belongs to: `opendash` with no `pidash`
/// beside it is the opendash line; anything else is the pidash line.
pub(crate) fn line_of(cli: &Path) -> Line {
    let windows = cli
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("exe"));
    let pidash_beside = cli
        .parent()
        .is_some_and(|dir| dir.join(exe_name("pidash", windows)).is_file());
    if command_of(cli) == "opendash" && !pidash_beside {
        Line::Opendash
    } else {
        Line::Pidash
    }
}

/// The path of `line`'s own command in the directory of `cli`
/// (`<dir>/pidash` for the pidash line), keeping `cli`'s `.exe` spelling.
pub(crate) fn line_command(cli: &Path, line: Line) -> PathBuf {
    let windows = cli
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("exe"));
    cli.with_file_name(exe_name(line.command(), windows))
}

/// The cargo-dist install receipts `line`'s installer may have written, in
/// the places axoupdater reads them: `$XDG_CONFIG_HOME/<app>` or
/// `~/.config/<app>` on Unix, `%LOCALAPPDATA%\<app>` on Windows.
pub(crate) fn receipt_paths(
    line: Line,
    windows: bool,
    env: impl Fn(&str) -> Option<OsString>,
) -> Vec<PathBuf> {
    let app = line.command();
    let file = format!("{app}-receipt.json");
    let mut out = Vec::new();
    if windows {
        if let Some(base) = env("LOCALAPPDATA") {
            out.push(PathBuf::from(base).join(app).join(&file));
        }
    } else {
        if let Some(base) = env("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
            out.push(PathBuf::from(base).join(app).join(&file));
        }
        if let Some(home) = env("HOME") {
            let p = PathBuf::from(home).join(".config").join(app).join(&file);
            if !out.contains(&p) {
                out.push(p);
            }
        }
    }
    out
}

/// Whether one of `receipts` says the installer put `cli` where it is: its
/// `install_prefix` is the CLI's directory (or that directory's parent, for
/// a `<prefix>/bin` layout). A receipt that cannot be read counts: the app
/// then leaves the install to its installer.
pub(crate) fn installed_by_installer(cli: &Path, receipts: &[PathBuf]) -> bool {
    let canon = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
    let Some(dir) = cli.parent().map(canon) else {
        return false;
    };
    receipts.iter().filter(|r| r.is_file()).any(|receipt| {
        let prefix = std::fs::read_to_string(receipt)
            .ok()
            .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
            .and_then(|v| v.get("install_prefix")?.as_str().map(PathBuf::from));
        match prefix {
            Some(prefix) => {
                let prefix = canon(&prefix);
                dir == prefix || dir == prefix.join("bin")
            }
            None => true,
        }
    })
}

/// Whether `cli` (an install on `line`) was put there by its line's
/// installer, which then owns its updates.
pub(crate) fn has_receipt(cli: &Path, line: Line) -> bool {
    installed_by_installer(
        cli,
        &receipt_paths(line, cfg!(windows), |k| std::env::var_os(k)),
    )
}

/// What "Update Open Dash on this computer" does with an install.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum UpdatePlan {
    /// Copy the carried CLI over the installed one and restart the daemon.
    SameLine,
    /// Replace a `pidash` install with the carried `opendash` (option A).
    Takeover,
}

/// Decide how the carried CLI (`carried`, a command name) updates an
/// install on `line`. `receipt`: the install's own installer put it there.
pub(crate) fn update_plan(line: Line, receipt: bool, carried: &str) -> Result<UpdatePlan, String> {
    match (line, carried) {
        (Line::Pidash, "opendash") if receipt => Err(
            "Open Dash was installed on this computer with the pidash installer, so it updates that way: \
             run `pidash update` in a terminal. To move it to the new `opendash` command, run the \
             installer from an opendash-v release."
                .into(),
        ),
        (Line::Pidash, "opendash") => Ok(UpdatePlan::Takeover),
        (Line::Opendash, "pidash") => Err(
            "This build of the app carries the older pidash CLI and cannot update an opendash install. \
             Update the app, or run `opendash update` in a terminal."
                .into(),
        ),
        _ => Ok(UpdatePlan::SameLine),
    }
}

/// Whether and how the carried CLI updates the install (see
/// `setup::daemon_update_cli`), from its line, whether its installer owns
/// it, its version line, and the carried CLI's command and version line.
/// The one decision both the update offer and the update itself make.
pub(crate) fn decide_update(
    line: Line,
    receipt: bool,
    installed: Option<&str>,
    carried: Option<(&str, Option<&str>)>,
) -> Result<UpdatePlan, Blocked> {
    let Some((command, carried_version)) = carried else {
        return Err(Blocked::quiet(format!(
            "This build of the app carries no Open Dash CLI. Run `{} update` in a terminal.",
            line.command()
        )));
    };
    let plan = update_plan(line, receipt, command).map_err(Blocked::hint)?;
    if let (Some(installed), Some(carried)) = (installed, carried_version) {
        match plan {
            // PIDESKAPP-137: never downgrade, and nothing to do when equal.
            UpdatePlan::SameLine if is_older(installed, carried) == Some(false) => {
                return Err(Blocked::quiet(format!(
                    "The installed CLI ({installed}) is already as new as the one this app carries ({carried}). Nothing to update."
                )));
            }
            // Moving to `opendash` is worth doing at the same version; only a
            // downgrade is refused.
            UpdatePlan::Takeover if is_older(carried, installed) == Some(true) => {
                return Err(Blocked::hint(format!(
                    "The installed CLI ({installed}) is newer than the opendash this app carries ({carried}). Update the app first."
                )));
            }
            _ => {}
        }
    }
    Ok(plan)
}

/// Why the app does not update an install: the message for the click, and
/// whether it is worth showing as the offer's hint (a reason the user can
/// act on), or only means there is nothing to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Blocked {
    pub message: String,
    pub show_as_hint: bool,
}

impl Blocked {
    fn hint(message: String) -> Self {
        Self {
            message,
            show_as_hint: true,
        }
    }
    fn quiet(message: String) -> Self {
        Self {
            message,
            show_as_hint: false,
        }
    }
}

/// [`decide_update`] for a detected install and the app's bundled CLI.
/// Blocking: it may ask the bundled CLI its version (cached per path).
pub(crate) fn check_update(
    status: &OpenDashStatus,
    bundled: Option<&Path>,
) -> Result<UpdatePlan, Blocked> {
    let (Some(cli), Some(line)) = (status.path.as_deref(), status.line) else {
        return Err(Blocked::quiet(
            "The Open Dash CLI is not installed yet.".into(),
        ));
    };
    let carried = bundled.map(|b| (command_of(b), bundled_version(b)));
    decide_update(
        line,
        has_receipt(cli, line),
        status.version.as_deref(),
        carried.as_ref().map(|(c, v)| (c.as_str(), v.as_deref())),
    )
}

/// Result of [`detect_opendash_cli`].
#[derive(Debug, Serialize, Clone)]
pub struct OpenDashStatus {
    /// `true` if a usable `opendash` or `pidash` binary was found.
    pub installed: bool,
    /// Absolute path to the discovered binary, if any.
    pub path: Option<PathBuf>,
    /// Version string the binary reported via `--version`. Best-effort —
    /// some failure modes leave this empty even when `installed=true`.
    pub version: Option<String>,
    /// The install's release line, when one was found.
    pub line: Option<Line>,
}

impl OpenDashStatus {
    /// The "nothing found" result — shared by every detection fallback path so
    /// a new field can't be defaulted inconsistently across copy-pasted literals.
    fn not_installed() -> Self {
        Self {
            installed: false,
            path: None,
            version: None,
            line: None,
        }
    }

    /// The install `path` belongs to. A `pidash`-line install is reported
    /// by its `pidash`, the command the line's updates replace, even when
    /// detection found the `opendash` beside it.
    fn found(path: PathBuf) -> Self {
        let line = line_of(&path);
        let path = line_command(&path, line);
        let version = probe_version(&path);
        Self {
            installed: true,
            line: Some(line),
            path: Some(path),
            version,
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
    let mut dirs = Vec::new();
    if let Some(home) = home {
        // OSS installer drops here on every platform: cargo-dist's
        // `install-path` from dist-workspace.toml in OSS pi-dash
        // (`~/.local/bin`, i.e. `%USERPROFILE%\.local\bin` on Windows).
        dirs.push(home.join(".local").join("bin"));
        // `cargo install pidash` — likely for a Rust CLI, and not on a
        // Finder-launched app's PATH.
        dirs.push(home.join(".cargo").join("bin"));
    }
    // Homebrew / manual locations, absent from a GUI app's inherited PATH.
    #[cfg(target_os = "macos")]
    if !windows {
        dirs.push(PathBuf::from("/opt/homebrew/bin")); // Apple Silicon brew
        dirs.push(PathBuf::from("/usr/local/bin")); // Intel brew / manual
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    if !windows {
        dirs.push(PathBuf::from("/usr/local/bin")); // manual install
        dirs.push(PathBuf::from("/home/linuxbrew/.linuxbrew/bin")); // linuxbrew
    }
    if windows {
        // Legacy bundled installs — kept as a fallback so an existing copy
        // is still found after the move to `.local\bin`.
        if let Some(base) = local_app_data {
            dirs.push(base.join("Programs").join("pidash"));
        }
        // The per-machine MSI (runner/wix/main.wxs) installs here and adds
        // it to the system PATH; probe it directly for GUI apps whose
        // inherited PATH may lag.
        if let Some(base) = program_files {
            dirs.push(base.join("pidash").join("bin"));
        }
    }
    // In each place, `opendash` before `pidash` (rename design rev 5).
    dirs.iter()
        .flat_map(|dir| COMMANDS.iter().map(move |c| dir.join(exe_name(c, windows))))
        .collect()
}

/// Tiny inline `dirs::home_dir` so we don't add the `dirs` crate just for
/// this. `USERPROFILE` on Windows (where `HOME` is normally unset), `HOME`
/// elsewhere — the same rule the official installers end up using.
fn dirs_home() -> Option<PathBuf> {
    home_from_env(cfg!(windows), |key| std::env::var_os(key))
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

/// Comment that opens the block this app appends to a shell profile. It is
/// how the app recognises its own block, so it is a parse marker, not copy.
#[cfg(any(unix, test))]
const PATH_BLOCK_MARKER: &str = "Added by Open Dash Desktop";
/// The marker written by versions from before the Open Dash rename. Still
/// recognised, so a profile that has the old block does not get a second.
#[cfg(any(unix, test))]
const LEGACY_PATH_BLOCK_MARKER: &str = "Added by Pi Dash Desktop";

/// True when a profile already holds this app's PATH block, under either
/// marker.
#[cfg(any(unix, test))]
fn has_path_block(profile: &str) -> bool {
    profile.contains(PATH_BLOCK_MARKER) || profile.contains(LEGACY_PATH_BLOCK_MARKER)
}

/// The line appended to a shell profile so `~/.local/bin` is on PATH.
///
/// Guarded by its own `case` test so re-running is a no-op even if the user
/// already has the directory on PATH by other means, and idempotent on the
/// file because [`ensure_on_path`] refuses to append it twice.
#[cfg(any(unix, test))]
pub(crate) fn path_snippet(dir: &Path) -> String {
    format!(
        "\n# Added by Open Dash Desktop — makes the bundled Open Dash CLI available.\ncase \":$PATH:\" in\n  *\":{dir}:\"*) ;;\n  *) export PATH=\"{dir}:$PATH\" ;;\nesac\n",
        dir = dir.display()
    )
}

/// True when `dir` is already listed in `path_var`.
#[cfg(any(unix, test))]
pub(crate) fn already_on_path(path_var: &str, dir: &Path) -> bool {
    let target = dir.to_string_lossy();
    path_var.split(':').any(|entry| entry == target)
}

/// The CLI the app ships, inside its own bundle: the same program the
/// standalone installer downloads, carried so the app can set Open Dash up on
/// this computer offline (design §4.5, §4.7). `opendash` from an
/// `opendash-v` release, or `pidash` in a build from an older release. The
/// app never runs it from the bundle, except to ask its version; set-up
/// installs it into the official location first.
pub(crate) fn bundled_cli<R: Runtime>(app: &AppHandle<R>) -> Option<PathBuf> {
    let dir = tauri::Manager::path(app).resource_dir().ok()?.join("bin");
    bundled_in(&dir, cfg!(windows))
}

/// The CLI a bundle's `bin/` holds, `opendash` first.
pub(crate) fn bundled_in(dir: &Path, windows: bool) -> Option<PathBuf> {
    COMMANDS
        .iter()
        .map(|c| dir.join(exe_name(c, windows)))
        .find(|p| p.is_file())
}

/// The version a `pidash --version` line names (`pidash 0.1.39` ->
/// `0.1.39`), as numbers plus an optional pre-release tag. `None` when the
/// line holds no `X.Y.Z`.
pub(crate) fn cli_version(line: &str) -> Option<(u64, u64, u64, Option<String>)> {
    line.split_whitespace().find_map(|word| {
        let word = word.strip_prefix('v').unwrap_or(word);
        let word = word.split('+').next()?;
        let (numbers, pre) = match word.split_once('-') {
            Some((numbers, pre)) => (numbers, Some(pre.to_owned())),
            None => (word, None),
        };
        let mut parts = numbers.split('.').map(|n| n.parse::<u64>().ok());
        let version = (parts.next()??, parts.next()??, parts.next()??, pre);
        parts.next().is_none().then_some(version)
    })
}

/// Whether `installed` is older than `bundled`, both `pidash --version`
/// lines. A pre-release is older than its release. `None` when either
/// version cannot be read.
pub(crate) fn is_older(installed: &str, bundled: &str) -> Option<bool> {
    let (a, b) = (cli_version(installed)?, cli_version(bundled)?);
    let pre_key = |pre: &Option<String>| -> (bool, Vec<(bool, u64, String)>) {
        match pre {
            None => (true, Vec::new()),
            Some(pre) => (
                false,
                pre.split('.')
                    .map(|part| match part.parse::<u64>() {
                        Ok(n) => (false, n, String::new()),
                        Err(_) => (true, 0, part.to_owned()),
                    })
                    .collect(),
            ),
        }
    };
    Some((a.0, a.1, a.2, pre_key(&a.3)) < (b.0, b.1, b.2, pre_key(&b.3)))
}

/// The version line of the CLI the app carries (`pidash --version`).
pub(crate) fn bundled_version(bundled: &Path) -> Option<String> {
    // The bundle never changes while the app runs: ask once per path.
    static CACHE: std::sync::Mutex<Vec<(PathBuf, Option<String>)>> =
        std::sync::Mutex::new(Vec::new());
    if let Some((_, v)) = CACHE.lock().ok()?.iter().find(|(p, _)| p == bundled) {
        return v.clone();
    }
    let version = probe_version(&bundled.to_path_buf());
    // A failed probe (a slow first run past its timeout) is asked again.
    if version.is_some()
        && let Ok(mut cache) = CACHE.lock()
    {
        cache.push((bundled.to_path_buf(), version.clone()));
    }
    version
}

/// Copy the bundled CLI to `dest_dir`, atomically, and make it executable.
pub(crate) fn copy_bundled_cli(bundled: &Path, dest_dir: &Path) -> Result<PathBuf, String> {
    std::fs::create_dir_all(dest_dir)
        .map_err(|e| format!("creating {}: {e}", dest_dir.display()))?;
    let name = bundled.file_name().ok_or("bundled CLI has no file name")?;
    let dest = dest_dir.join(name);
    // Write beside the target then rename: replacing a running binary in place
    // fails with ETXTBSY, and a half-copied CLI on PATH is worse than none.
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

/// Remove the `pidash` an `opendash` takeover replaced, and the
/// `pidash.exe.old` an earlier update left beside it. On Windows a copy
/// still running cannot be deleted, but can be moved aside; it is removed
/// on a later update.
pub(crate) fn remove_replaced_cli(old: &Path) -> Result<(), String> {
    let _ = std::fs::remove_file(aside_path(old));
    // A takeover passes its `.pidash.takeover` copy: the `pidash.exe.old`
    // an earlier update left beside the real name goes too.
    if let Some(real) = old
        .file_name()
        .and_then(|n| n.to_str())
        .and_then(|n| n.strip_prefix('.'))
        .and_then(|n| n.strip_suffix(".takeover"))
    {
        let _ = std::fs::remove_file(aside_path(&old.with_file_name(real)));
    }
    match std::fs::remove_file(old) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) if cfg!(windows) => std::fs::rename(old, aside_path(old))
            .map_err(|e2| format!("removing {}: {e}; moving it aside: {e2}", old.display())),
        Err(e) => Err(format!("removing {}: {e}", old.display())),
    }
}

/// Where a takeover parks `pidash` while `opendash install` runs:
/// `<dir>/.pidash.takeover` (`.pidash.exe.takeover`), a name no detection
/// or line rule looks at.
pub(crate) fn takeover_aside(old: &Path) -> PathBuf {
    let mut name = std::ffi::OsString::from(".");
    name.push(old.file_name().unwrap_or_default());
    name.push(".takeover");
    old.with_file_name(name)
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
    for profile in [".profile", ".zshrc", ".bashrc"] {
        let path = home.join(profile);
        if !path.exists() {
            continue;
        }
        match std::fs::read_to_string(&path) {
            Ok(existing) if has_path_block(&existing) => continue,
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
            "{} is not on PATH; add it to your shell profile to use the Open Dash CLI in a terminal",
            dir.display()
        ));
    }
    notes
}

#[cfg(not(unix))]
fn ensure_on_path(dir: &Path, _home: &Path) -> Vec<String> {
    vec![format!(
        "{} is not on PATH; add it to your PATH to use the Open Dash CLI in a terminal",
        dir.display()
    )]
}

/// What a build with no bundled CLI says instead of downloading one.
pub(crate) const NO_BUNDLE_MESSAGE: &str = "This build of Open Dash has no bundled CLI to install. \
Install opendash with the verified installer attached to an opendash-v<version> release \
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
            let _ = app.emit(CLI_INSTALL_LOG_EVENT, serde_json::json!({ "line": line }));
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
    let home = home.ok_or("cannot find your home directory to install the Open Dash CLI into")?;
    let dest_dir = cli_install_dir(home, local_app_data);
    log(format!(
        "Installing the bundled {} CLI into {}",
        command_of(bundled),
        dest_dir.display()
    ));
    let installed = copy_bundled_cli(bundled, &dest_dir)?;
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
/// Output is streamed to the webview as `opendash-install-log`, the same channel
/// the installer uses.
#[tauri::command]
pub async fn opendash_cli_login<R: Runtime>(
    app: AppHandle<R>,
    device_code: String,
    cloud_url: String,
    workspace: Option<String>,
    force: Option<bool>,
) -> Result<(), String> {
    let status = detect_opendash_cli().await;
    let Some(cli) = status.path else {
        return Err("The Open Dash CLI is not installed yet.".to_string());
    };
    // A daemon signed in as another account is switched, not refused
    // (desktop_unified_signin U-2): the CLI signs the old account out,
    // parks its identity and restores the new account's own.
    let bound = crate::daemon::DaemonPaths::standard()
        .ok()
        .and_then(|paths| paths.bound_cloud());
    let cloud_url = cli_cloud_url(bound, cloud_url);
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

/// The server address to give the CLI: the one it saved when that is the
/// app's own server under its other address. A CLI from before both were
/// known as one server refuses any address but the one it saved.
fn cli_cloud_url(bound: Option<String>, app: String) -> String {
    bound
        .filter(|bound| crate::daemon::same_cloud(bound, &app))
        .map(|bound| bound.trim_end_matches('/').to_string())
        .unwrap_or(app)
}

/// The argv and stdin for the `pidash auth login` child of [`opendash_cli_login`].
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
    // Only for "Sign Open Dash on this computer in as me" (design §4.6), after
    // the user chose to rebind a daemon bound to another cloud.
    if force {
        args.push("--force".to_string());
    }
    (args, Some(device_code))
}

/// Find the CLI by name on PATH, `opendash` first. Returns the absolute path
/// resolved by the OS's resolver. Used as a fallback after
/// [`known_install_paths`] to cover users who installed via brew / winget /
/// a custom path.
fn which_opendash() -> Option<PathBuf> {
    COMMANDS.iter().find_map(|c| which(c))
}

fn which(arg: &str) -> Option<PathBuf> {
    let cmd = if cfg!(windows) { "where" } else { "which" };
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
pub(crate) fn detect_opendash_cli_sync() -> OpenDashStatus {
    for candidate in known_install_paths() {
        if is_executable(&candidate) {
            return OpenDashStatus::found(candidate);
        }
    }
    if let Some(path) = which_opendash() {
        // `which` / `where` already resolved against an executable PATH
        // entry, so an exec-bit re-check is redundant; trust the OS
        // resolver. The probe handles any further "actually broken"
        // cases by reporting version=None.
        return OpenDashStatus::found(path);
    }
    OpenDashStatus::not_installed()
}

#[tauri::command]
pub async fn detect_opendash_cli() -> OpenDashStatus {
    // The sync helper makes blocking subprocess calls. Hand it to the
    // blocking pool rather than running it on the Tauri async runtime
    // thread (which is shared with all other IPC dispatch). A misbehaving
    // CLI binary that survives the per-probe timeout in probe_version
    // would still stall the blocking pool slot but not the IPC channel.
    tauri::async_runtime::spawn_blocking(detect_opendash_cli_sync)
        .await
        .unwrap_or_else(|_| OpenDashStatus::not_installed())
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
    "Open Dash is already setting up its CLI — please wait for it to finish, then try again.";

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

/// Install the app's bundled CLI and stream progress to the webview.
///
/// Returns Ok(()) once the bundled copy is in place. Returns Err(message) on
/// any failure mode the UI should surface (no bundled copy in this build, a
/// failed copy, install already in progress). The UI is expected to follow
/// up with a fresh [`detect_opendash_cli`] regardless.
#[tauri::command]
pub async fn install_opendash_cli<R: Runtime>(app: AppHandle<R>) -> Result<(), String> {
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
/// The child always targets the computer's standard Open Dash install: any
/// `PIDASH_CONFIG_DIR` / `PIDASH_DATA_DIR` the app itself inherited is
/// removed, under both spellings (`OPENDASH_*` too: the CLI copies one
/// spelling into the other at start), so no command the app runs can reach
/// a re-rooted tree. `path`,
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
        .env_remove("PIDASH_DATA_DIR")
        .env_remove("OPENDASH_CONFIG_DIR")
        .env_remove("OPENDASH_DATA_DIR");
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
/// `opendash-install-log` events. Used for the installer and for every `pidash`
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
                CLI_INSTALL_LOG_EVENT,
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
        let mut reason = None;
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            if let Some(text) = failure_reason(&line) {
                reason = Some(text);
            }
            let _ = app_stderr.emit(
                CLI_INSTALL_LOG_EVENT,
                InstallLogLine {
                    stream: "stderr",
                    line,
                    seq: seq_stderr.fetch_add(1, Ordering::Relaxed),
                },
            );
        }
        reason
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
    let reason = stderr_thread.join().unwrap_or_else(|e| {
        eprintln!("pidash install: stderr reader panicked: {e:?}");
        None
    });

    if !status.success() {
        return Err(reason.unwrap_or_else(|| {
            format!(
                "The Open Dash command-line tool stopped unexpectedly (status {}).",
                status
                    .code()
                    .map(|c| c.to_string())
                    .unwrap_or_else(|| "<signal>".to_string())
            )
        }));
    }
    Ok(())
}

/// Why the CLI failed, from its `Error: …` line. The full output reaches only
/// the set-up log, which not every screen shows.
fn failure_reason(line: &str) -> Option<String> {
    let reason = line.strip_prefix("Error: ")?.trim();
    (!reason.is_empty()).then(|| reason.to_string())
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
    fn the_cli_is_given_the_address_it_saved_for_the_same_server() {
        let app = "https://opendash.airepublic.com";
        let url = |bound: Option<&str>| cli_cloud_url(bound.map(str::to_string), app.into());
        assert_eq!(
            url(Some("https://pidash.airepublic.com/")),
            "https://pidash.airepublic.com"
        );
        assert_eq!(url(Some("https://testpidash.airepublic.com")), app);
        assert_eq!(url(None), app);
    }

    #[test]
    fn a_failure_is_reported_with_the_clis_own_reason() {
        assert_eq!(
            failure_reason("Error: this host is already enrolled").as_deref(),
            Some("this host is already enrolled")
        );
        assert_eq!(failure_reason("warning: Error: x"), None);
        assert_eq!(failure_reason("Error: "), None);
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
        assert!(snippet.contains(PATH_BLOCK_MARKER));
        assert!(has_path_block(&snippet));
    }

    /// A block written before the rename still counts, so no profile gets
    /// a second one.
    #[test]
    fn legacy_path_block_is_recognised() {
        let old = "export FOO=1\n# Added by Pi Dash Desktop — makes the bundled Open Dash CLI available.\n";
        assert!(has_path_block(old));
        assert!(!has_path_block("export FOO=1\n# Added by someone else\n"));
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
        // ~/.local/bin (OSS installer) is probed first for priority, and in
        // each directory opendash comes before pidash.
        assert!(
            paths
                .first()
                .is_some_and(|p| p.ends_with(".local/bin/opendash"))
        );
        assert!(
            paths
                .get(1)
                .is_some_and(|p| p.ends_with(".local/bin/pidash"))
        );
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
        // Installer destination is probed first for priority, `opendash`
        // before `pidash` (rename design rev 5).
        assert_eq!(
            paths.first(),
            Some(&home.join(".local").join("bin").join("opendash.exe"))
        );
        assert_eq!(
            paths.get(1),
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
                && err.contains("opendash-v"),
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
        let source = include_str!("opendash_cli.rs");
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
                "opendash_cli.rs still contains {needle:?}"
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
        let src = std::fs::read_to_string(manifest.join("src").join("opendash_cli.rs"))
            .expect("reading opendash_cli.rs");
        // Helper must exist.
        assert!(
            src.contains("fn hidden_command"),
            "missing shared hidden_command helper — add it in opendash_cli.rs"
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
        for fname in ["fn probe_version", "fn which(", "fn spawn_piped"] {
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

    #[test]
    fn reads_the_version_from_the_version_line() {
        assert_eq!(cli_version("pidash 0.1.39"), Some((0, 1, 39, None)));
        assert_eq!(
            cli_version("pidash 0.1.23-rc.7"),
            Some((0, 1, 23, Some("rc.7".into())))
        );
        assert_eq!(cli_version("v1.2.3+build.5"), Some((1, 2, 3, None)));
        assert_eq!(cli_version("pidash"), None);
        assert_eq!(cli_version("pidash 1.2"), None);
        assert_eq!(cli_version("pidash 1.2.3.4"), None);
    }

    #[test]
    fn compares_versions_and_never_calls_newer_older() {
        assert_eq!(is_older("pidash 0.1.29", "pidash 0.1.30"), Some(true));
        assert_eq!(is_older("pidash 0.1.9", "pidash 0.1.10"), Some(true));
        assert_eq!(is_older("pidash 0.1.30", "pidash 0.1.30"), Some(false));
        assert_eq!(is_older("pidash 0.2.0", "pidash 0.1.99"), Some(false));
        // A pre-release is older than its release, and pre-releases order by
        // their numeric parts.
        assert_eq!(is_older("pidash 0.1.23-rc.7", "pidash 0.1.30"), Some(true));
        assert_eq!(is_older("pidash 0.1.30-rc.7", "pidash 0.1.30"), Some(true));
        assert_eq!(is_older("pidash 0.1.30", "pidash 0.1.30-rc.7"), Some(false));
        assert_eq!(
            is_older("pidash 0.1.30-rc.2", "pidash 0.1.30-rc.10"),
            Some(true)
        );
        assert_eq!(is_older("garbage", "pidash 0.1.30"), None);
    }
}

#[cfg(test)]
mod line_tests {
    use super::*;

    fn touch(path: &Path) {
        std::fs::write(path, b"x").unwrap();
    }

    #[test]
    fn opendash_alone_is_the_opendash_line_and_anything_with_pidash_is_not() {
        let tmp = tempfile::tempdir().unwrap();
        let opendash = tmp.path().join("opendash");
        touch(&opendash);
        assert_eq!(line_of(&opendash), Line::Opendash);
        // A pidash-v install (both commands), or 0.1.38–0.1.40's alias.
        let pidash = tmp.path().join("pidash");
        touch(&pidash);
        assert_eq!(line_of(&opendash), Line::Pidash);
        assert_eq!(line_of(&pidash), Line::Pidash);
        assert_eq!(command_of(&opendash), "opendash");
        assert_eq!(command_of(Path::new("C:/x/opendash.exe")), "opendash");
    }

    #[test]
    fn windows_names_count_too() {
        let tmp = tempfile::tempdir().unwrap();
        let opendash = tmp.path().join("opendash.exe");
        touch(&opendash);
        assert_eq!(line_of(&opendash), Line::Opendash);
        touch(&tmp.path().join("pidash.exe"));
        assert_eq!(line_of(&opendash), Line::Pidash);
    }

    #[test]
    fn the_bundle_offers_opendash_before_pidash() {
        let tmp = tempfile::tempdir().unwrap();
        assert_eq!(bundled_in(tmp.path(), false), None);
        touch(&tmp.path().join("pidash"));
        assert_eq!(
            bundled_in(tmp.path(), false),
            Some(tmp.path().join("pidash"))
        );
        touch(&tmp.path().join("opendash"));
        assert_eq!(
            bundled_in(tmp.path(), false),
            Some(tmp.path().join("opendash"))
        );
        touch(&tmp.path().join("pidash.exe"));
        assert_eq!(
            bundled_in(tmp.path(), true),
            Some(tmp.path().join("pidash.exe"))
        );
    }

    #[test]
    fn receipts_are_where_axoupdater_reads_them() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |k: &str| {
                pairs
                    .iter()
                    .find(|(key, _)| *key == k)
                    .map(|(_, v)| OsString::from(v))
            }
        };
        assert_eq!(
            receipt_paths(Line::Pidash, false, env(&[("HOME", "/home/dev")])),
            vec![PathBuf::from(
                "/home/dev/.config/pidash/pidash-receipt.json"
            )]
        );
        assert_eq!(
            receipt_paths(
                Line::Opendash,
                false,
                env(&[("HOME", "/home/dev"), ("XDG_CONFIG_HOME", "/cfg")])
            ),
            vec![
                PathBuf::from("/cfg/opendash/opendash-receipt.json"),
                PathBuf::from("/home/dev/.config/opendash/opendash-receipt.json"),
            ]
        );
        assert_eq!(
            receipt_paths(Line::Pidash, true, env(&[("LOCALAPPDATA", "C:/L")])),
            vec![
                PathBuf::from("C:/L")
                    .join("pidash")
                    .join("pidash-receipt.json")
            ]
        );
    }

    #[test]
    fn a_receipt_counts_only_for_the_directory_it_names() {
        let tmp = tempfile::tempdir().unwrap();
        let bin = tmp.path().join(".local").join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let cli = bin.join("pidash");
        touch(&cli);
        let receipt = tmp.path().join("pidash-receipt.json");
        let write = |prefix: &Path| {
            std::fs::write(
                &receipt,
                serde_json::json!({ "install_prefix": prefix, "version": "0.1.40" }).to_string(),
            )
            .unwrap()
        };
        let receipts = [receipt.clone()];
        assert!(!installed_by_installer(&cli, &receipts), "no receipt");
        write(&bin);
        assert!(installed_by_installer(&cli, &receipts));
        write(&tmp.path().join(".local"));
        assert!(installed_by_installer(&cli, &receipts), "<prefix>/bin");
        write(&tmp.path().join("elsewhere"));
        assert!(
            !installed_by_installer(&cli, &receipts),
            "another install's receipt"
        );
        std::fs::write(&receipt, b"not json").unwrap();
        assert!(
            installed_by_installer(&cli, &receipts),
            "unreadable: leave it to the installer"
        );
    }

    /// Option A: the app replaces a `pidash` it installed itself with the
    /// `opendash` it carries, and leaves an installer's `pidash` alone.
    #[test]
    fn the_update_stays_on_its_line_except_for_the_apps_own_pidash() {
        assert_eq!(
            update_plan(Line::Opendash, false, "opendash"),
            Ok(UpdatePlan::SameLine)
        );
        assert_eq!(
            update_plan(Line::Opendash, true, "opendash"),
            Ok(UpdatePlan::SameLine)
        );
        assert_eq!(
            update_plan(Line::Pidash, false, "pidash"),
            Ok(UpdatePlan::SameLine)
        );
        assert_eq!(
            update_plan(Line::Pidash, true, "pidash"),
            Ok(UpdatePlan::SameLine)
        );
        assert_eq!(
            update_plan(Line::Pidash, false, "opendash"),
            Ok(UpdatePlan::Takeover)
        );
        let refused = update_plan(Line::Pidash, true, "opendash").unwrap_err();
        assert!(refused.contains("pidash update"), "{refused}");
        let refused = update_plan(Line::Opendash, false, "pidash").unwrap_err();
        assert!(refused.contains("opendash update"), "{refused}");
    }

    /// The offer and the click make one decision: a same-line update needs a
    /// newer carried CLI; a takeover goes ahead at the same version and is
    /// refused only as a downgrade; no bundle names the install's command.
    #[test]
    fn the_update_decision_follows_versions_per_plan() {
        let od = |v| Some(("opendash", Some(v)));
        let pd = |v| Some(("pidash", Some(v)));
        assert_eq!(
            decide_update(
                Line::Opendash,
                false,
                Some("opendash 0.1.41"),
                od("opendash 0.1.42")
            ),
            Ok(UpdatePlan::SameLine)
        );
        assert!(
            decide_update(
                Line::Opendash,
                false,
                Some("opendash 0.1.41"),
                od("opendash 0.1.41")
            )
            .unwrap_err()
            .message
            .contains("Nothing to update")
        );
        assert_eq!(
            decide_update(
                Line::Pidash,
                false,
                Some("pidash 0.1.41"),
                od("opendash 0.1.41")
            ),
            Ok(UpdatePlan::Takeover),
            "same version: still move to opendash"
        );
        assert!(
            decide_update(
                Line::Pidash,
                false,
                Some("pidash 0.1.42"),
                od("opendash 0.1.41")
            )
            .unwrap_err()
            .message
            .contains("newer")
        );
        assert!(
            decide_update(
                Line::Pidash,
                true,
                Some("pidash 0.1.40"),
                od("opendash 0.1.41")
            )
            .unwrap_err()
            .message
            .contains("pidash update")
        );
        assert_eq!(
            decide_update(
                Line::Pidash,
                false,
                Some("pidash 0.1.40"),
                pd("pidash 0.1.41")
            ),
            Ok(UpdatePlan::SameLine)
        );
        // Unknown versions: go ahead, as before.
        assert_eq!(
            decide_update(Line::Pidash, false, None, Some(("opendash", None))),
            Ok(UpdatePlan::Takeover)
        );
        let none = decide_update(Line::Opendash, false, None, None).unwrap_err();
        assert!(none.message.contains("opendash update"), "{none:?}");
        assert!(!none.show_as_hint, "no bundle is not a hint for the offer");
    }

    /// A pidash-line install is reported by its `pidash`, even when the
    /// `opendash` beside it was found first.
    #[test]
    fn a_pidash_line_install_is_reported_by_its_pidash() {
        let tmp = tempfile::tempdir().unwrap();
        let opendash = tmp.path().join("opendash");
        let pidash = tmp.path().join("pidash");
        touch(&opendash);
        touch(&pidash);
        let status = OpenDashStatus::found(opendash.clone());
        assert_eq!(status.path.as_deref(), Some(pidash.as_path()));
        assert_eq!(status.line, Some(Line::Pidash));
        std::fs::remove_file(&pidash).unwrap();
        let status = OpenDashStatus::found(opendash.clone());
        assert_eq!(status.path.as_deref(), Some(opendash.as_path()));
        assert_eq!(status.line, Some(Line::Opendash));
        assert_eq!(
            line_command(Path::new("C:/b/opendash.exe"), Line::Pidash),
            PathBuf::from("C:/b/pidash.exe")
        );
    }

    #[test]
    fn the_replaced_pidash_is_removed_with_its_old_copy() {
        let tmp = tempfile::tempdir().unwrap();
        let old = tmp.path().join("pidash");
        touch(&old);
        touch(&aside_path(&old));
        remove_replaced_cli(&old).unwrap();
        assert!(!old.exists());
        assert!(!aside_path(&old).exists());
        // Already gone is fine.
        remove_replaced_cli(&old).unwrap();
    }

    /// The takeover's copy replaces 0.1.38–0.1.40's `opendash` alias
    /// symlink itself, not the `pidash` it points at.
    #[cfg(unix)]
    #[test]
    fn installing_opendash_replaces_an_alias_symlink() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("bin");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("pidash"), b"old pidash").unwrap();
        std::os::unix::fs::symlink(dir.join("pidash"), dir.join("opendash")).unwrap();
        let carried = tmp.path().join("opendash");
        std::fs::write(&carried, b"new opendash").unwrap();
        let new = copy_bundled_cli(&carried, &dir).unwrap();
        assert!(!new.symlink_metadata().unwrap().file_type().is_symlink());
        assert_eq!(std::fs::read(&new).unwrap(), b"new opendash");
        assert_eq!(std::fs::read(dir.join("pidash")).unwrap(), b"old pidash");
        remove_replaced_cli(&dir.join("pidash")).unwrap();
        assert_eq!(line_of(&new), Line::Opendash);
    }

    #[test]
    fn opendash_status_serializes_unchanged_json_keys() {
        let status = OpenDashStatus {
            installed: true,
            path: Some(PathBuf::from("/usr/local/bin/opendash")),
            version: Some("0.1.43".into()),
            line: Some(Line::Opendash),
        };
        assert_eq!(
            serde_json::to_value(&status).unwrap(),
            serde_json::json!({
                "installed": true,
                "path": "/usr/local/bin/opendash",
                "version": "0.1.43",
                "line": "opendash",
            })
        );
    }
}

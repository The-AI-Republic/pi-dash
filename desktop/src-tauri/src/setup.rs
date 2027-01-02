// Copyright (c) 2023-present AI Republic, Inc. and contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.

//! Setting up, updating and signing in the computer's Open Dash daemon from the
//! app (`.ai_design/built_engine_as_runner/design.md` §4.4, §4.6, §4.7).
//!
//! Every step goes through the installed CLI (`opendash`, or `pidash` on an
//! older install) rather than a second implementation, so the result is
//! identical to a terminal install:
//!
//! 1. install the CLI the app carries into the official installer's location
//!    (`opendash_cli::install_opendash_cli`);
//! 2. sign it in with a device grant the app approved
//!    (`opendash_cli::opendash_cli_login`);
//! 3. `pidash install` with the user's **login-shell** `PATH` — the service
//!    unit records the caller's `PATH`, and own-agent runners resolve their
//!    agents through it, while a GUI app's own `PATH` lacks the user's shell
//!    set-up — then `pidash start`;
//! 4. `pidash engine install` when the engine is not there yet.
//!
//! Each step runs only because the user accepted the consent screen (the
//! service is required, PO-12). Nothing here runs on its own.

use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::process::Stdio;
use std::time::{Duration, Instant};

use tauri::{AppHandle, Emitter, Runtime};

use crate::daemon::{DaemonPaths, HelloProbe};
use crate::opendash_cli;

/// How long `pidash start` may take before the daemon answers `Hello`.
const START_WAIT: Duration = Duration::from_secs(30);
#[cfg(unix)]
/// Cap on the login shell printing its `PATH` (a slow rc file must not hang
/// the set-up).
const SHELL_PATH_TIMEOUT: Duration = Duration::from_secs(5);

#[cfg(unix)]
/// Brackets around the `PATH` the login shell prints, so rc-file banners
/// (with or without a trailing newline) are never taken for it.
const PATH_BEGIN: &str = "__PIDASH_PATH_BEGIN__";
#[cfg(unix)]
const PATH_END: &str = "__PIDASH_PATH_END__";

#[cfg(unix)]
/// The `PATH` a login shell of `shell` sets up: `$SHELL -lc 'printf … "$PATH"'`,
/// read between [`PATH_BEGIN`] and [`PATH_END`]. `None` when the shell cannot
/// be run, takes no `-lc` (tcsh/csh, nushell), or prints nothing in time.
pub fn login_shell_path_with(shell: &Path) -> Option<String> {
    let script = format!("printf '{PATH_BEGIN}%s{PATH_END}' \"$PATH\"");
    let mut child = crate::opendash_cli::hidden_command(shell)
        .args(["-lc", &script])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if started.elapsed() < SHELL_PATH_TIMEOUT => {
                std::thread::sleep(Duration::from_millis(25))
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    let out = child.wait_with_output().ok()?;
    parse_marked_path(&String::from_utf8_lossy(&out.stdout))
}

#[cfg(unix)]
/// The `PATH` between the last [`PATH_BEGIN`] and the [`PATH_END`] after it.
fn parse_marked_path(text: &str) -> Option<String> {
    let start = text.rfind(PATH_BEGIN)? + PATH_BEGIN.len();
    let len = text[start..].find(PATH_END)?;
    let path = text[start..start + len].trim().to_string();
    (!path.is_empty()).then_some(path)
}

/// Shells to ask for the login `PATH`, in order: the user's `$SHELL`, then
/// the platform's default login shell, so an unset `$SHELL` or one that
/// takes no `-lc` (tcsh/csh, nushell) still gets the user's profile.
#[cfg(unix)]
fn login_shell_candidates(shell_env: Option<PathBuf>) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = shell_env.into_iter().collect();
    let defaults: &[&str] = if cfg!(target_os = "macos") {
        &["/bin/zsh", "/bin/bash"]
    } else {
        &["/bin/bash", "/bin/sh"]
    };
    for d in defaults {
        let d = PathBuf::from(d);
        if !out.contains(&d) {
            out.push(d);
        }
    }
    out
}

/// The `PATH` to install the service with: the login shell's, with the CLI's
/// own directory in front when it is missing, else the app's own `PATH`.
pub fn service_path(login_shell: Option<String>, app_path: &str, cli_dir: Option<&Path>) -> String {
    let mut path = login_shell.unwrap_or_else(|| app_path.to_string());
    if let Some(dir) = cli_dir {
        let dir = dir.to_string_lossy();
        let sep = if cfg!(windows) { ';' } else { ':' };
        if !path.split(sep).any(|entry| entry == dir) {
            path = if path.is_empty() {
                dir.into_owned()
            } else {
                format!("{dir}{sep}{path}")
            };
        }
    }
    path
}

/// The login-shell `PATH`, plus a warning for the set-up log when it came
/// from a fallback shell or could not be read at all (the service then gets
/// the app's own, shorter `PATH`, and own-agent runners may not find their
/// agents).
#[cfg(unix)]
fn login_shell_path() -> (Option<String>, Option<String>) {
    let shell_env = std::env::var_os("SHELL")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    for (i, shell) in login_shell_candidates(shell_env.clone()).iter().enumerate() {
        if let Some(path) = login_shell_path_with(shell) {
            let warning = (i > 0 || shell_env.is_none()).then(|| {
                format!(
                    "Could not read PATH from your login shell ({}); used {} instead.",
                    shell_env
                        .as_deref()
                        .map(|s| s.display().to_string())
                        .unwrap_or_else(|| "$SHELL is not set".into()),
                    shell.display()
                )
            });
            return (Some(path), warning);
        }
    }
    (
        None,
        Some(
            "Could not read PATH from your login shell; the service uses the app's PATH. \
             If a runner cannot find its agent, run `pidash install` from a terminal."
                .into(),
        ),
    )
}

#[cfg(not(unix))]
fn login_shell_path() -> (Option<String>, Option<String>) {
    // Windows services inherit the user's environment from the registry; the
    // app's own PATH is already the user's.
    (None, None)
}

/// The steps of the service set-up, as `pidash` argv lists (design §4.7
/// step 3). Separate so the order and arguments are tested.
pub fn service_steps() -> Vec<Vec<String>> {
    vec![vec!["install".into()], vec!["start".into()]]
}

fn installed_cli() -> Result<PathBuf, String> {
    opendash_cli::detect_opendash_cli_sync()
        .path
        .ok_or_else(|| "The Open Dash CLI is not installed yet.".to_string())
}

fn log<R: Runtime>(app: &AppHandle<R>, line: impl Into<String>) {
    let _ = app.emit(
        opendash_cli::CLI_INSTALL_LOG_EVENT,
        serde_json::json!({ "line": line.into() }),
    );
}

/// Run `<cli> <args>` with its output streamed to the set-up log.
fn run_cli<R: Runtime>(
    app: &AppHandle<R>,
    cli: &Path,
    args: &[String],
    stdin: Option<&str>,
    path: Option<&str>,
) -> Result<(), String> {
    log(
        app,
        format!("$ {} {}", opendash_cli::command_of(cli), args.join(" ")),
    );
    opendash_cli::run_streaming(app, cli, args, stdin, path)
}

async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(f)
        .await
        .map_err(|e| format!("task failed: {e}"))?
}

/// Wait until the standard daemon answers `Hello`.
async fn wait_for_hello(socket: &Path, deadline: Duration) -> bool {
    let started = Instant::now();
    while started.elapsed() < deadline {
        if matches!(
            crate::daemon::probe_hello(socket).await,
            HelloProbe::Answered(_)
        ) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    false
}

/// The server the installed CLI is bound to, whether or not the daemon runs.
/// The set-up asks before moving a computer to another server; the CLI would
/// refuse without `--force`.
#[tauri::command]
pub async fn daemon_bound_cloud() -> Result<Option<String>, String> {
    blocking(|| Ok(DaemonPaths::standard()?.bound_cloud())).await
}

/// Step 3: install the user service with the login-shell `PATH`, start it,
/// and wait for the daemon to answer. Run only after the user accepted the
/// consent screen; the CLI must be installed and signed in already.
#[tauri::command]
pub async fn daemon_install_service<R: Runtime>(app: AppHandle<R>) -> Result<(), String> {
    let cli = blocking(installed_cli).await?;
    let path = blocking({
        let app = app.clone();
        let cli = cli.clone();
        move || Ok(service_path_for(&app, &cli))
    })
    .await?;
    let run_app = app.clone();
    let run_cli_path = cli.clone();
    blocking(move || {
        for step in service_steps() {
            run_cli(&run_app, &run_cli_path, &step, None, Some(&path))?;
        }
        Ok(())
    })
    .await?;
    wait_until_running(&app, &cli).await
}

/// The `PATH` the service is installed with (see [`service_path`]), logging
/// a warning when the login shell's could not be read. Blocking.
fn service_path_for<R: Runtime>(app: &AppHandle<R>, cli: &Path) -> String {
    let app_path = std::env::var("PATH").unwrap_or_default();
    let (login, warning) = login_shell_path();
    if let Some(warning) = warning {
        eprintln!("set-up: {warning}");
        log(app, format!("Warning: {warning}"));
    }
    service_path(login, &app_path, cli.parent())
}

/// Wait for the daemon `cli` started to answer.
async fn wait_until_running<R: Runtime>(app: &AppHandle<R>, cli: &Path) -> Result<(), String> {
    let socket = DaemonPaths::standard()?.socket();
    if !wait_for_hello(&socket, START_WAIT).await {
        return Err(format!(
            "Open Dash was installed as a service but did not start. Run `{} status` in a terminal to see why.",
            opendash_cli::command_of(cli)
        ));
    }
    log(app, "Open Dash is running on this computer.");
    Ok(())
}

/// Step 4: `<cli> engine install` unless `<cli> engine path` finds one.
#[tauri::command]
pub async fn daemon_ensure_engine<R: Runtime>(app: AppHandle<R>) -> Result<(), String> {
    blocking(move || {
        let cli = installed_cli()?;
        ensure_engine(&app, &cli)
    })
    .await
}

/// "Update Open Dash on this computer" (design §4.4): install the CLI the app
/// carries over the installed one, atomically, then restart the service with
/// the CLI's reload helper (`<cli> restart`). Only on the user's click, and
/// refused for an install the app cannot write, or one that is not older
/// than the CLI the app carries (PIDESKAPP-137: never downgrade). When
/// either version cannot be read, the update goes ahead as before.
///
/// The install stays on its release line (rename design rev 5), except that
/// a `pidash` install this app put there (no installer receipt) is replaced
/// by the `opendash` the app carries: stop the daemon, install `opendash`,
/// remove `pidash`, and `opendash install` moves the service over — the
/// takeover `install.sh` does. Sign-in, settings and runners are kept: both
/// commands share the config and data directories. A `pidash` install its
/// installer put there is left to `pidash update`.
#[tauri::command]
pub async fn daemon_update_cli<R: Runtime>(app: AppHandle<R>) -> Result<(), String> {
    let bundled = opendash_cli::bundled_cli(&app);
    let cli = blocking({
        let app = app.clone();
        move || update_cli_blocking(&app, bundled)
    })
    .await?;
    if let Some(cli) = cli {
        wait_until_running(&app, &cli).await?;
    }
    Ok(())
}

/// The blocking part of [`daemon_update_cli`]. Returns the new CLI after a
/// takeover, whose daemon the caller waits for.
fn update_cli_blocking<R: Runtime>(
    app: &AppHandle<R>,
    bundled: Option<PathBuf>,
) -> Result<Option<PathBuf>, String> {
    let status = opendash_cli::detect_opendash_cli_sync();
    let cli = status
        .path
        .clone()
        .ok_or_else(|| "The Open Dash CLI is not installed yet.".to_string())?;
    let (updatable, hint) = crate::daemon::cli_update_offer(Some(&cli));
    if !updatable {
        return Err(hint.unwrap_or_else(|| "This app cannot update Open Dash here.".into()));
    }
    let plan = opendash_cli::check_update(&status, bundled.as_deref()).map_err(|b| b.message)?;
    let bundled = bundled.ok_or("This build of the app carries no Open Dash CLI.")?;
    let dir = cli.parent().ok_or("the installed CLI has no directory")?;
    match plan {
        opendash_cli::UpdatePlan::SameLine => {
            log(app, format!("Updating {}", cli.display()));
            opendash_cli::copy_bundled_cli(&bundled, dir)?;
            // Pass the user's login-shell PATH so if `restart` migrates a
            // legacy Pi Dash service unit to the Open Dash service unit, the
            // newly written unit keeps the user's PATH instead of the GUI
            // app's stripped PATH.
            let path = service_path_for(app, &cli);
            run_cli(app, &cli, &["restart".into()], None, Some(&path))?;
            ensure_engine(app, &cli)?;
            Ok(None)
        }
        opendash_cli::UpdatePlan::Takeover => {
            let new = take_over(app, &cli, &bundled)?;
            ensure_engine(app, &new)?;
            Ok(Some(new))
        }
    }
}

/// Replace the `pidash` install of `cli`'s directory with the carried
/// `opendash`, in the order the installers use: `opendash` goes in while
/// `pidash` still runs; `pidash` is stopped only to move the service
/// (`opendash install`), and removed only once that worked. If the move
/// fails, `pidash`'s service is put back and started, and the error is
/// returned with `pidash` in place.
fn take_over<R: Runtime>(
    app: &AppHandle<R>,
    cli: &Path,
    bundled: &Path,
) -> Result<PathBuf, String> {
    take_over_with(
        cli,
        bundled,
        |new| service_path_for(app, new),
        |program, args, path| run_cli(app, program, args, None, path),
        |line| log(app, line),
    )
}

/// [`take_over`] with its effects passed in: `service_path` (the PATH for
/// the service, given the new CLI), `run` (run a CLI with args and an
/// optional PATH) and `log`.
pub(crate) fn take_over_with(
    cli: &Path,
    bundled: &Path,
    service_path: impl FnOnce(&Path) -> String,
    mut run: impl FnMut(&Path, &[String], Option<&str>) -> Result<(), String>,
    mut log: impl FnMut(String),
) -> Result<PathBuf, String> {
    let old = opendash_cli::line_command(cli, opendash_cli::Line::Pidash);
    let dir = old.parent().ok_or("the installed CLI has no directory")?;
    log(
        "Open Dash's command is now `opendash`: replacing `pidash` on this computer. \
         Your sign-in, settings and runners are kept."
            .into(),
    );
    // Beside the running pidash (it replaces only an `opendash` file or
    // alias link there, never `pidash`).
    let new = opendash_cli::copy_bundled_cli(bundled, dir)?;
    log(format!("Installed {}", new.display()));
    let path = service_path(&new);
    // One daemon per computer: pidash stops before opendash's starts.
    if let Err(e) = run(&old, &["stop".into()], None) {
        log(format!("Warning: stopping the pidash daemon: {e}"));
    }
    // Moved aside first: with `pidash` beside it, `opendash install` would
    // count the install as the pidash line and write the service for
    // `pidash`, the file removed below.
    let aside = opendash_cli::takeover_aside(&old);
    if let Err(e) = std::fs::rename(&old, &aside) {
        let _ = run(&old, &["start".into()], None);
        return Err(format!(
            "could not move {} aside to hand the service to opendash: {e}; pidash was started again",
            old.display()
        ));
    }
    if let Err(e) = run(&new, &["install".into()], Some(&path)) {
        if let Err(back) = std::fs::rename(&aside, &old) {
            return Err(format!(
                "{e}. The service could not be moved to opendash, and pidash could not be put back ({back}): move {} back to {}, then run `pidash install`.",
                aside.display(),
                old.display()
            ));
        }
        let _ = run(&old, &["install".into()], Some(&path));
        let _ = run(&old, &["start".into()], None);
        return Err(format!(
            "{e}. The service could not be moved to opendash, so pidash was started again; nothing else changed."
        ));
    }
    match opendash_cli::remove_replaced_cli(&aside) {
        Ok(()) => log(format!("Removed {}", old.display())),
        Err(e) => log(format!(
            "Warning: opendash now runs the service, but {e}; delete it by hand."
        )),
    }
    log("pidash has been replaced by opendash. Scripts that call `pidash` must now call `opendash`."
        .into());
    Ok(new)
}

/// `<cli> engine install` unless `<cli> engine path` finds one.
fn ensure_engine<R: Runtime>(app: &AppHandle<R>, cli: &Path) -> Result<(), String> {
    let has_engine = opendash_cli::spawn_piped(cli, &["engine".into(), "path".into()], None, None)
        .and_then(|c| c.wait_with_output().map_err(|e| e.to_string()))
        .is_ok_and(|out| out.status.success());
    if !has_engine {
        run_cli(app, cli, &["engine".into(), "install".into()], None, None)?;
    }
    Ok(())
}

/// Hand an engine-only device grant the app approved to the daemon's CLI
/// (`pidash login --engine --device-code-stdin`, design §4.3). The code goes
/// on stdin, never argv.
#[tauri::command]
pub async fn opendash_cli_engine_login<R: Runtime>(
    app: AppHandle<R>,
    device_code: String,
) -> Result<(), String> {
    blocking(move || {
        let cli = installed_cli()?;
        let (args, stdin) = engine_login_invocation(device_code);
        run_cli(&app, &cli, &args, stdin.as_deref(), None)
    })
    .await
}

pub fn engine_login_invocation(device_code: String) -> (Vec<String>, Option<String>) {
    (
        vec![
            "login".into(),
            "--engine".into(),
            "--device-code-stdin".into(),
        ],
        Some(device_code),
    )
}

/// `pidash auth logout`. The app's sign-out always runs this (desktop
/// unified sign-in, design §4); `local_only = true` clears the computer
/// locally when the server cannot be reached, so the computer is signed
/// out regardless.
#[tauri::command]
pub async fn opendash_cli_logout<R: Runtime>(
    app: AppHandle<R>,
    local_only: Option<bool>,
) -> Result<(), String> {
    blocking(move || {
        let cli = installed_cli()?;
        run_cli(
            &app,
            &cli,
            &logout_invocation(local_only.unwrap_or(false)),
            None,
            None,
        )
    })
    .await
}

pub fn logout_invocation(local_only: bool) -> Vec<String> {
    let mut args = vec!["auth".to_string(), "logout".to_string()];
    if local_only {
        args.push("--local-only".into());
    }
    args
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    /// A stand-in login shell: it must be asked for a login shell (`-l`) and
    /// its PATH taken from the last line, after any rc-file banner.
    #[cfg(unix)]
    #[test]
    fn login_shell_path_comes_from_a_login_shell() {
        let tmp = tempfile::tempdir().unwrap();
        let shell = script(
            tmp.path(),
            "fake-shell",
            "[ \"$1\" = \"-lc\" ] || exit 3\nprintf 'Welcome banner, no newline'\nPATH=/opt/homebrew/bin:/usr/bin\neval \"$2\"",
        );
        // ETXTBSY can hit a freshly written script while another test forks.
        let mut path = None;
        for _ in 0..20 {
            path = login_shell_path_with(&shell);
            if path.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(path.as_deref(), Some("/opt/homebrew/bin:/usr/bin"));
        let silent = script(tmp.path(), "silent-shell", "exit 0");
        assert_eq!(login_shell_path_with(&silent), None);
        assert_eq!(login_shell_path_with(&tmp.path().join("missing")), None);
    }

    #[cfg(unix)]
    #[test]
    fn the_path_is_read_between_the_markers() {
        assert_eq!(
            parse_marked_path("banner__PIDASH_PATH_BEGIN__/a:/b__PIDASH_PATH_END__trailer")
                .as_deref(),
            Some("/a:/b")
        );
        assert_eq!(parse_marked_path("just a banner\n/usr/bin"), None);
        assert_eq!(
            parse_marked_path("__PIDASH_PATH_BEGIN____PIDASH_PATH_END__"),
            None
        );
    }

    #[cfg(unix)]
    #[test]
    fn an_unset_shell_falls_back_to_the_platform_login_shell() {
        let c = login_shell_candidates(None);
        assert!(!c.is_empty());
        let c = login_shell_candidates(Some(PathBuf::from("/bin/tcsh")));
        assert_eq!(c[0], PathBuf::from("/bin/tcsh"));
        assert!(c.len() >= 2);
    }

    #[cfg(unix)]
    #[test]
    fn service_path_prefers_the_login_shell_and_adds_the_cli_dir() {
        let cli_dir = Path::new("/home/dev/.local/bin");
        assert_eq!(
            service_path(
                Some("/opt/homebrew/bin:/usr/bin".into()),
                "/usr/bin",
                Some(cli_dir)
            ),
            "/home/dev/.local/bin:/opt/homebrew/bin:/usr/bin"
        );
        // Already there: unchanged.
        assert_eq!(
            service_path(
                Some("/usr/bin:/home/dev/.local/bin".into()),
                "/x",
                Some(cli_dir)
            ),
            "/usr/bin:/home/dev/.local/bin"
        );
        // No login shell: the app's PATH.
        assert_eq!(service_path(None, "/usr/bin", None), "/usr/bin");
    }

    /// The takeover found through `opendash` (the pidash line's alias, as
    /// detection may see it): the carried opendash replaces the alias,
    /// pidash is stopped, the service moves, then pidash goes.
    #[cfg(unix)]
    #[test]
    fn a_takeover_replaces_pidash_not_the_new_opendash() {
        let tmp = tempfile::tempdir().unwrap();
        let bin = tmp.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join("pidash"), b"old pidash").unwrap();
        std::os::unix::fs::symlink(bin.join("pidash"), bin.join("opendash")).unwrap();
        let carried = tmp.path().join("opendash");
        std::fs::write(&carried, b"new opendash").unwrap();
        let mut calls = Vec::new();
        let new = take_over_with(
            &bin.join("opendash"),
            &carried,
            |_| "/login/path".into(),
            |program, args, path| {
                // What `opendash install` sees decides the service it writes.
                let beside = program.with_file_name("pidash").exists();
                calls.push(format!(
                    "{} {} {}{}",
                    program.file_name().unwrap().to_string_lossy(),
                    args.join(" "),
                    path.unwrap_or("-"),
                    if beside { " (pidash beside)" } else { "" }
                ));
                Ok(())
            },
            |_| {},
        )
        .unwrap();
        assert_eq!(new, bin.join("opendash"));
        assert_eq!(std::fs::read(&new).unwrap(), b"new opendash");
        assert!(!bin.join("pidash").exists(), "pidash was not removed");
        assert_eq!(
            calls,
            [
                "pidash stop - (pidash beside)",
                "opendash install /login/path"
            ],
            "opendash install must not see pidash beside it"
        );
        assert!(!bin.join(".pidash.takeover").exists());
    }

    /// If `opendash install` fails, pidash is kept, its service put back and
    /// started.
    #[cfg(unix)]
    #[test]
    fn a_failed_takeover_starts_pidash_again() {
        let tmp = tempfile::tempdir().unwrap();
        let bin = tmp.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join("pidash"), b"old pidash").unwrap();
        let carried = tmp.path().join("opendash");
        std::fs::write(&carried, b"new opendash").unwrap();
        let mut calls = Vec::new();
        let err = take_over_with(
            &bin.join("pidash"),
            &carried,
            |_| "/p".into(),
            |program, args, _| {
                let call = format!(
                    "{} {}",
                    program.file_name().unwrap().to_string_lossy(),
                    args.join(" ")
                );
                calls.push(call.clone());
                if call == "opendash install" {
                    Err("boom".into())
                } else {
                    Ok(())
                }
            },
            |_| {},
        )
        .unwrap_err();
        assert!(err.contains("pidash was started again"), "{err}");
        assert_eq!(std::fs::read(bin.join("pidash")).unwrap(), b"old pidash");
        assert_eq!(
            calls,
            [
                "pidash stop",
                "opendash install",
                "pidash install",
                "pidash start"
            ]
        );
    }

    #[test]
    fn service_is_installed_then_started() {
        assert_eq!(
            service_steps(),
            vec![vec!["install".to_string()], vec!["start".to_string()]]
        );
    }

    #[test]
    fn engine_login_puts_the_code_on_stdin_only() {
        let (args, stdin) = engine_login_invocation("dc-SECRET".into());
        assert_eq!(args, ["login", "--engine", "--device-code-stdin"]);
        assert!(!args.iter().any(|a| a.contains("dc-SECRET")));
        assert_eq!(stdin.as_deref(), Some("dc-SECRET"));
    }

    #[test]
    fn logout_is_local_only_when_asked() {
        assert_eq!(logout_invocation(false), ["auth", "logout"]);
        assert_eq!(logout_invocation(true), ["auth", "logout", "--local-only"]);
    }

    /// A fake `pidash` records the argv and PATH each set-up step runs with:
    /// the service is installed with the login-shell PATH, and nothing the
    /// app inherited re-roots the CLI.
    #[cfg(unix)]
    #[test]
    fn set_up_steps_run_with_the_given_path_and_no_overrides() {
        let tmp = tempfile::tempdir().unwrap();
        let log = tmp.path().join("calls");
        let fake = script(
            tmp.path(),
            "pidash",
            &format!(
                "echo \"$* PATH=$PATH CFG=${{PIDASH_CONFIG_DIR:-unset}} DATA=${{PIDASH_DATA_DIR:-unset}} OCFG=${{OPENDASH_CONFIG_DIR:-unset}}\" >> '{}'",
                log.display()
            ),
        );
        // SAFETY: test-only; no other test reads these variables.
        unsafe {
            std::env::set_var("PIDASH_CONFIG_DIR", "/should/not/leak");
            std::env::set_var("OPENDASH_CONFIG_DIR", "/should/not/leak");
        }
        for step in service_steps() {
            let mut child = loop {
                match opendash_cli::spawn_piped(
                    &fake,
                    &step,
                    None,
                    Some("/login/shell/bin:/usr/bin"),
                ) {
                    Err(e) if e.contains("Text file busy") => {
                        std::thread::sleep(Duration::from_millis(20))
                    }
                    other => break other.unwrap(),
                }
            };
            assert!(child.wait().unwrap().success());
        }
        unsafe {
            std::env::remove_var("PIDASH_CONFIG_DIR");
            std::env::remove_var("OPENDASH_CONFIG_DIR");
        }
        let calls = std::fs::read_to_string(&log).unwrap();
        let lines: Vec<&str> = calls.lines().collect();
        assert_eq!(lines.len(), 2, "{calls}");
        assert!(
            lines[0].starts_with("install PATH=/login/shell/bin:/usr/bin"),
            "{calls}"
        );
        assert!(lines[1].starts_with("start "), "{calls}");
        assert!(calls.contains("CFG=unset DATA=unset OCFG=unset"), "{calls}");
    }
}

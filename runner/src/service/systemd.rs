use anyhow::{Context, Result};
use std::io::IsTerminal;
use std::path::PathBuf;
use tokio::process::Command;

use super::BootStartOutcome;
use crate::util::paths::Paths;

const UNIT_NAME: &str = "pidash.service";

/// Write the unit file and reload the systemd user manager. Does NOT enable
/// or start the unit — that's a separate step so `pidash install` can gate
/// it on `pidash configure` completing first.
pub async fn write_unit(paths: &Paths) -> Result<()> {
    let unit_path = unit_path()?;
    if let Some(parent) = unit_path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    // The alias resolves to its `pidash` sibling, so `opendash install`
    // writes the pidash path (design §5 P2).
    let exe = crate::util::self_exe::self_exe();
    let exe_str = super::validate_path_for_unit(&exe)?;
    let config_dir = super::validate_path_for_unit(&paths.config_dir)?;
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

/// Enable the unit at boot/login and bring it up. `restart` (not `start`) so
/// a re-configure against an already-running daemon forces it to reload the
/// freshly-written `credentials.toml`. On a stopped unit `restart` just
/// starts it — same net effect as before for the first-install path.
pub async fn enable_and_start() -> Result<()> {
    run_systemctl(&["enable", UNIT_NAME]).await?;
    run_systemctl(&["restart", UNIT_NAME]).await?;
    Ok(())
}

pub async fn uninstall(_: &Paths) -> Result<()> {
    run_systemctl(&["disable", UNIT_NAME]).await.ok();
    let p = unit_path()?;
    if p.exists() {
        tokio::fs::remove_file(&p).await?;
    }
    run_systemctl(&["daemon-reload"]).await.ok();
    println!("uninstalled systemd unit");
    Ok(())
}

/// Self-heal for `pidash restart`: rewrite the unit when it's gone.
///
/// `write_unit` already runs `daemon-reload`, so a unit rewritten here is
/// visible to the manager by the time the caller reaches `enable_and_start`
/// — which matters, because that step runs `systemctl --user enable`, and
/// enable is what fails with "Unit file pidash.service does not exist."
pub(crate) async fn rewrite_unit_if_missing(paths: &Paths) -> Result<bool> {
    super::rewrite_unit_if_absent(&unit_path()?, || write_unit(paths)).await
}

/// Rewrite legacy `PIDASH_CONFIG_DIR` / `PIDASH_DATA_DIR` `Environment=` lines
/// in a systemd unit body to `OPENDASH_*` while preserving every other line.
/// Returns `Some(updated)` only when at least one line changed.
pub fn migrate_legacy_unit_env(contents: &str) -> Option<String> {
    let mut changed = false;
    let mut out = String::with_capacity(contents.len() + 16);
    for segment in contents.split_inclusive('\n') {
        let updated = if let Some(rest) = segment.strip_prefix("Environment=PIDASH_CONFIG_DIR=") {
            changed = true;
            format!("Environment=OPENDASH_CONFIG_DIR={rest}")
        } else if let Some(rest) = segment.strip_prefix("Environment=PIDASH_DATA_DIR=") {
            changed = true;
            format!("Environment=OPENDASH_DATA_DIR={rest}")
        } else if let Some(rest) = segment.strip_prefix("Environment=\"PIDASH_CONFIG_DIR=") {
            changed = true;
            format!("Environment=\"OPENDASH_CONFIG_DIR={rest}")
        } else if let Some(rest) = segment.strip_prefix("Environment=\"PIDASH_DATA_DIR=") {
            changed = true;
            format!("Environment=\"OPENDASH_DATA_DIR={rest}")
        } else {
            segment.to_owned()
        };
        out.push_str(&updated);
    }
    changed.then_some(out)
}

/// Rewrite legacy env vars in the systemd unit at `path` if present.
/// Returns `Ok(true)` when the file was updated, `Ok(false)` when absent or
/// already using `OPENDASH_*`.
pub async fn migrate_unit_file(path: &std::path::Path) -> Result<bool> {
    let body = match tokio::fs::read_to_string(path).await {
        Ok(body) => body,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e.into()),
    };
    let Some(updated) = migrate_legacy_unit_env(&body) else {
        return Ok(false);
    };
    tokio::fs::write(path, updated).await?;
    Ok(true)
}

/// Migrate legacy `PIDASH_*` env vars in the installed `pidash.service` unit
/// (if present) and reload systemd's user manager.
pub async fn migrate_legacy_unit() -> Result<bool> {
    let path = unit_path()?;
    if !migrate_unit_file(&path).await? {
        return Ok(false);
    }
    run_systemctl(&["daemon-reload"]).await.ok();
    Ok(true)
}

pub async fn start() -> Result<()> {
    run_systemctl(&["start", UNIT_NAME]).await
}

pub async fn stop() -> Result<()> {
    run_systemctl(&["stop", UNIT_NAME]).await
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

/// Best-effort: enable linger so `pidash.service` survives reboot without a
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

pub async fn status() -> Result<String> {
    let out = Command::new("systemctl")
        .args(["--user", "is-active", UNIT_NAME])
        .output()
        .await
        .context("invoking systemctl")?;
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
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

/// Parse `systemctl --user show pidash.service` output for the previous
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

/// The previous `pidash.service` exit result, best-effort (NEWPIDASH-253).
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

fn unit_path() -> Result<PathBuf> {
    let home = dirs_home()?;
    Ok(home.join(".config/systemd/user").join(UNIT_NAME))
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
            pidash_ipc::socket_path(&custom.join("runtime"))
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
        let show = "Id=pidash.service\nActiveState=failed\nResult=oom-kill\nExecMainCode=1\n";
        assert_eq!(parse_previous_exit(show).as_deref(), Some("oom-kill"));
        assert_eq!(parse_previous_exit("Result=success\n"), None);
        assert_eq!(parse_previous_exit("Result=timeout\n"), None);
        assert_eq!(parse_previous_exit(""), None);
        assert_eq!(parse_previous_exit("Result=oom-kill-something\n"), None);
    }

    #[test]
    fn migrate_legacy_unit_env_rewrites_only_owned_vars() {
        let legacy = "[Unit]\n\
            Description=Pi Dash Runner\n\
            [Service]\n\
            ExecStart=/home/u/.local/bin/pidash __run\n\
            Environment=PIDASH_CONFIG_DIR=/home/u/.config/pidash\n\
            Environment=PIDASH_DATA_DIR=/home/u/.local/share/pidash\n\
            Environment=\"PATH=/home/u/.local/bin:/usr/bin\"\n\
            # Operator custom comment\n";
        let migrated = migrate_legacy_unit_env(legacy).expect("should migrate");
        assert!(migrated.contains("Environment=OPENDASH_CONFIG_DIR=/home/u/.config/pidash\n"));
        assert!(migrated.contains("Environment=OPENDASH_DATA_DIR=/home/u/.local/share/pidash\n"));
        assert!(migrated.contains("Environment=\"PATH=/home/u/.local/bin:/usr/bin\"\n"));
        assert!(migrated.contains("# Operator custom comment\n"));
        assert!(!migrated.contains("PIDASH_CONFIG_DIR"));
        assert!(!migrated.contains("PIDASH_DATA_DIR"));
        assert_eq!(migrate_legacy_unit_env(&migrated), None);
    }

    #[tokio::test]
    async fn migrate_unit_file_rewrites_once_and_ignores_missing() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("pidash.service");
        assert!(!migrate_unit_file(&path).await.unwrap());
        tokio::fs::write(
            &path,
            "[Service]\nEnvironment=PIDASH_CONFIG_DIR=/cfg\nEnvironment=\"PIDASH_DATA_DIR=/data\"\n",
        )
        .await
        .unwrap();
        assert!(migrate_unit_file(&path).await.unwrap());
        let after = tokio::fs::read_to_string(&path).await.unwrap();
        assert_eq!(
            after,
            "[Service]\nEnvironment=OPENDASH_CONFIG_DIR=/cfg\nEnvironment=\"OPENDASH_DATA_DIR=/data\"\n"
        );
        assert!(!migrate_unit_file(&path).await.unwrap());
    }
}

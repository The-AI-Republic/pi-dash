//! End-to-end tests of the Open Dash background service rename and migration
//! (OPENDASH-500, design §5 P6, frozen-identifiers.md C7).
//!
//! Runs the real `pidash` binary against a tempdir `HOME` and a fake
//! `systemctl` on `PATH` so the host's live systemd manager is never touched.

#![cfg(target_os = "linux")]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

struct Harness {
    _tmp: tempfile::TempDir,
    home: PathBuf,
    bin_dir: PathBuf,
    systemctl_log: PathBuf,
    active_file: PathBuf,
}

impl Harness {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let bin_dir = tmp.path().join("bin");
        let systemctl_log = tmp.path().join("systemctl.log");
        let active_file = tmp.path().join("active-units");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&bin_dir).unwrap();
        std::fs::write(&systemctl_log, "").unwrap();
        std::fs::write(&active_file, "").unwrap();

        let fake_systemctl = bin_dir.join("systemctl");
        let script = format!(
            r#"#!/bin/sh
set -eu
echo "$*" >> "{log}"
active="{active}"
# Strip leading --user
if [ "${{1:-}}" = "--user" ]; then shift; fi
cmd="${{1:-}}"
unit="${{2:-}}"
case "$cmd" in
  is-active)
    if grep -qxF "$unit" "$active" 2>/dev/null; then
      echo "active"
      exit 0
    else
      echo "inactive"
      exit 3
    fi
    ;;
  start|restart)
    if ! grep -qxF "$unit" "$active" 2>/dev/null; then
      echo "$unit" >> "$active"
    fi
    ;;
  stop)
    if [ -f "$active" ]; then
      grep -vxF "$unit" "$active" > "$active.tmp" || true
      mv "$active.tmp" "$active"
    fi
    ;;
esac
exit 0
"#,
            log = systemctl_log.display(),
            active = active_file.display(),
        );
        std::fs::write(&fake_systemctl, script).unwrap();
        std::fs::set_permissions(&fake_systemctl, std::fs::Permissions::from_mode(0o755)).unwrap();

        Self {
            _tmp: tmp,
            home,
            bin_dir,
            systemctl_log,
            active_file,
        }
    }

    fn unit_dir(&self) -> PathBuf {
        self.home.join(".config/systemd/user")
    }

    fn write_legacy_unit(&self, body: &str) {
        std::fs::create_dir_all(self.unit_dir()).unwrap();
        std::fs::write(self.unit_dir().join("pidash.service"), body).unwrap();
    }

    fn write_new_unit(&self, body: &str) {
        std::fs::create_dir_all(self.unit_dir()).unwrap();
        std::fs::write(self.unit_dir().join("opendash.service"), body).unwrap();
    }

    fn mark_active(&self, unit: &str) {
        let mut cur = std::fs::read_to_string(&self.active_file).unwrap_or_default();
        cur.push_str(unit);
        cur.push('\n');
        std::fs::write(&self.active_file, cur).unwrap();
    }

    fn active_units(&self) -> Vec<String> {
        std::fs::read_to_string(&self.active_file)
            .unwrap_or_default()
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(str::to_string)
            .collect()
    }

    fn log_lines(&self) -> Vec<String> {
        std::fs::read_to_string(&self.systemctl_log)
            .unwrap_or_default()
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(str::to_string)
            .collect()
    }

    fn clear_log(&self) {
        std::fs::write(&self.systemctl_log, "").unwrap();
    }

    fn run_cli(&self, args: &[&str], config_dir: Option<&Path>) -> std::process::Output {
        let mut path_env = self.bin_dir.display().to_string();
        if let Ok(existing) = std::env::var("PATH") {
            path_env.push(':');
            path_env.push_str(&existing);
        }
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_pidash"));
        for (key, _) in std::env::vars() {
            if key.starts_with("PIDASH_") || key.starts_with("OPENDASH_") {
                cmd.env_remove(key);
            }
        }
        cmd.env("HOME", &self.home)
            .env("XDG_CONFIG_HOME", self.home.join(".config"))
            .env("XDG_DATA_HOME", self.home.join(".local/share"))
            .env("PATH", path_env)
            .env("OPENDASH_ALLOW_OPERATOR", "1");
        if let Some(cfg) = config_dir {
            cmd.arg("--config-dir").arg(cfg);
        }
        cmd.args(args);
        cmd.output().expect("spawning pidash binary")
    }
}

#[test]
fn migrating_from_legacy_leaves_exactly_one_new_service_running() {
    let h = Harness::new();
    // Simulate a 0.1.39 install: populated legacy config dir + active pidash.service.
    let legacy_cfg = h.home.join(".config/pidash");
    std::fs::create_dir_all(&legacy_cfg).unwrap();
    std::fs::write(
        legacy_cfg.join("config.toml"),
        "version = 2\n[daemon]\ncloud_url = \"https://example.test\"\n[cli]\ntoken = \"mt_test\"\n",
    )
    .unwrap();
    h.write_legacy_unit("[Unit]\nDescription=Legacy\n");
    h.mark_active("pidash.service");

    let out = h.run_cli(&["install", "--migrate-legacy"], None);
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    assert!(
        !h.unit_dir().join("pidash.service").exists(),
        "legacy unit file must be removed"
    );
    assert!(
        h.unit_dir().join("opendash.service").exists(),
        "new Open Dash unit file must be written"
    );
    assert_eq!(
        h.active_units(),
        vec!["opendash.service"],
        "exactly one service must be running, under the new name"
    );

    // Order check: legacy is stopped/disabled before new is started.
    let log = h.log_lines();
    let stop_old = log
        .iter()
        .position(|l| l == "--user stop pidash.service")
        .expect("legacy unit was stopped");
    let start_new = log
        .iter()
        .position(|l| l == "--user restart opendash.service")
        .expect("new unit was started");
    assert!(
        stop_old < start_new,
        "legacy service must stop before new service starts; log={log:?}"
    );

    // Re-running when only the new service exists is a complete no-op.
    let before_body = std::fs::read_to_string(h.unit_dir().join("opendash.service")).unwrap();
    h.clear_log();
    let out2 = h.run_cli(&["install", "--migrate-legacy"], None);
    assert!(out2.status.success());
    assert_eq!(
        std::fs::read_to_string(h.unit_dir().join("opendash.service")).unwrap(),
        before_body
    );
    assert!(
        h.log_lines()
            .iter()
            .all(|l| l.starts_with("--user is-active ")),
        "re-run when already migrated must not mutate systemd; log={:?}",
        h.log_lines()
    );
}

#[test]
fn interrupted_install_with_both_units_keeps_new_and_removes_legacy() {
    let h = Harness::new();
    let custom_new = "[Unit]\nDescription=Custom Open Dash\n";
    h.write_new_unit(custom_new);
    h.write_legacy_unit("[Unit]\nDescription=Legacy\n");
    h.mark_active("pidash.service");

    let out = h.run_cli(&["install", "--migrate-legacy"], None);
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    assert!(!h.unit_dir().join("pidash.service").exists());
    assert_eq!(
        std::fs::read_to_string(h.unit_dir().join("opendash.service")).unwrap(),
        custom_new,
        "existing Open Dash unit must be kept untouched"
    );
    assert_eq!(h.active_units(), vec!["opendash.service"]);
}

#[test]
fn migrate_legacy_is_a_noop_on_a_fresh_machine() {
    let h = Harness::new();
    let out = h.run_cli(&["install", "--migrate-legacy"], None);
    assert!(out.status.success());
    assert!(!h.unit_dir().join("opendash.service").exists());
    assert!(!h.unit_dir().join("pidash.service").exists());
    assert!(h.active_units().is_empty());
}

#[test]
fn uninstall_removes_legacy_only_new_only_or_both() {
    // Legacy only
    let h = Harness::new();
    h.write_legacy_unit("[Unit]\n");
    h.mark_active("pidash.service");
    let out = h.run_cli(&["uninstall"], None);
    assert!(out.status.success());
    assert!(!h.unit_dir().join("pidash.service").exists());
    assert!(h.active_units().is_empty());

    // New only
    let h2 = Harness::new();
    h2.write_new_unit("[Unit]\n");
    h2.mark_active("opendash.service");
    let out2 = h2.run_cli(&["uninstall"], None);
    assert!(out2.status.success());
    assert!(!h2.unit_dir().join("opendash.service").exists());
    assert!(h2.active_units().is_empty());

    // Both
    let h3 = Harness::new();
    h3.write_legacy_unit("[Unit]\n");
    h3.write_new_unit("[Unit]\n");
    h3.mark_active("pidash.service");
    h3.mark_active("opendash.service");
    let out3 = h3.run_cli(&["uninstall"], None);
    assert!(out3.status.success());
    assert!(!h3.unit_dir().join("pidash.service").exists());
    assert!(!h3.unit_dir().join("opendash.service").exists());
    assert!(h3.active_units().is_empty());
}

#[test]
fn unit_config_dir_resolves_after_3732_folder_move() {
    let h = Harness::new();
    let new_cfg = h.home.join(".config/opendash");
    let legacy_cfg = h.home.join(".config/pidash");
    std::fs::create_dir_all(&new_cfg).unwrap();
    std::fs::write(new_cfg.join("config.toml"), "version = 2\n").unwrap();
    // Simulate #3732: symlink at legacy path pointing to the moved Open Dash dir.
    std::os::unix::fs::symlink(&new_cfg, &legacy_cfg).unwrap();

    // Even if invoked with the legacy symlink in --config-dir (like a unit
    // written before #3732), the newly written opendash.service points cleanly
    // at the Open Dash config dir and resolves config.toml.
    let out = h.run_cli(&["install", "--skip-linger"], Some(&legacy_cfg));
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let body = std::fs::read_to_string(h.unit_dir().join("opendash.service")).unwrap();
    let expected_suffix = format!("_CONFIG_DIR={}", new_cfg.display());
    assert!(
        body.lines()
            .any(|line| line.starts_with("Environment=") && line.ends_with(&expected_suffix)),
        "expected Open Dash config dir in unit; got:\n{body}"
    );
}

#[test]
fn start_migrates_stopped_legacy_unit_and_enables_new_without_double_start() {
    let h = Harness::new();
    h.write_legacy_unit("[Unit]\nDescription=Legacy\n");

    let out = h.run_cli(&["start"], None);
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    assert!(!h.unit_dir().join("pidash.service").exists());
    assert!(h.unit_dir().join("opendash.service").exists());
    assert_eq!(h.active_units(), vec!["opendash.service"]);

    let log = h.log_lines();
    assert!(
        log.iter().any(|l| l == "--user enable opendash.service"),
        "start migrating a stopped legacy unit must enable opendash.service; log={log:?}"
    );
    assert!(
        !log.iter().any(|l| l == "--user start opendash.service"),
        "start must not issue a redundant start after migrate_legacy already started it; log={log:?}"
    );
}

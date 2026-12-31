//! OPENDASH-522: a process started with only `PIDASH_*` warns once on stderr
//! (naming the old and new variable names without leaking the value) and
//! completely ignores the legacy value.

use std::process::Command;

fn clean_command_for(bin: &str) -> Command {
    let mut cmd = Command::new(bin);
    for (name, _) in std::env::vars_os() {
        let s = name.to_string_lossy();
        if s.starts_with("OPENDASH_") || s.starts_with("PIDASH_") {
            cmd.env_remove(name);
        }
    }
    cmd
}

fn clean_command() -> Command {
    clean_command_for(env!("CARGO_BIN_EXE_pidash"))
}

#[test]
fn lone_legacy_run_id_warns_once_and_is_ignored() {
    for bin in [env!("CARGO_BIN_EXE_pidash"), env!("CARGO_BIN_EXE_opendash")] {
        let tmp = tempfile::tempdir().unwrap();
        let out = clean_command_for(bin)
            .env("OPENDASH_CONFIG_DIR", tmp.path().join("cfg"))
            .env("OPENDASH_DATA_DIR", tmp.path().join("data"))
            .env("PIDASH_RUN_ID", "secret-legacy-run-value")
            .arg("--help")
            .output()
            .expect("spawn runner binary");

        assert!(out.status.success(), "bin={bin}");
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);

        // Operator commands appear in full help; if `PIDASH_RUN_ID` had been
        // honoured, `wants_filtered_help` would have hidden `runner`.
        assert!(
            stdout.contains("runner"),
            "bin={bin}: expected full help (legacy PIDASH_RUN_ID ignored), got:\n{stdout}"
        );

        let warnings: Vec<&str> = stderr
            .lines()
            .filter(|line| line.starts_with("warning:"))
            .collect();
        assert_eq!(
            warnings.len(),
            1,
            "bin={bin}: expected exactly one warning line: {stderr:?}"
        );
        assert!(warnings[0].contains("PIDASH_RUN_ID"), "{stderr:?}");
        assert!(warnings[0].contains("OPENDASH_RUN_ID"), "{stderr:?}");
        assert!(
            !stderr.contains("secret-legacy-run-value"),
            "warning must never print the variable value: {stderr:?}"
        );
    }
}

#[test]
fn lone_legacy_api_credentials_warn_once_and_are_ignored() {
    let tmp = tempfile::tempdir().unwrap();
    let out = clean_command()
        .env("OPENDASH_CONFIG_DIR", tmp.path().join("cfg"))
        .env("OPENDASH_DATA_DIR", tmp.path().join("data"))
        .env("PIDASH_API_URL", "http://127.0.0.1:9")
        .env("PIDASH_WORKSPACE_SLUG", "legacy-ws")
        .env("PIDASH_TOKEN", "secret-legacy-token")
        .args(["workspace", "me"])
        .output()
        .expect("spawn pidash");

    assert!(
        !out.status.success(),
        "command must fail because legacy PIDASH_* credentials are ignored"
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    let warnings: Vec<&str> = stderr
        .lines()
        .filter(|line| line.starts_with("warning:"))
        .collect();
    assert_eq!(
        warnings.len(),
        1,
        "expected exactly one warning line: {stderr:?}"
    );
    assert!(warnings[0].contains("PIDASH_API_URL"), "{stderr:?}");
    assert!(warnings[0].contains("OPENDASH_API_URL"), "{stderr:?}");
    assert!(warnings[0].contains("PIDASH_TOKEN"), "{stderr:?}");
    assert!(warnings[0].contains("OPENDASH_TOKEN"), "{stderr:?}");
    assert!(warnings[0].contains("PIDASH_WORKSPACE_SLUG"), "{stderr:?}");
    assert!(
        warnings[0].contains("OPENDASH_WORKSPACE_SLUG"),
        "{stderr:?}"
    );
    assert!(
        !stderr.contains("secret-legacy-token"),
        "warning must never print the token value: {stderr:?}"
    );
    // Error should report missing OPENDASH_API_URL (not a connection error to 127.0.0.1:9).
    assert!(
        stderr.contains("OPENDASH_API_URL"),
        "expected missing OPENDASH_API_URL error: {stderr:?}"
    );
}

#[test]
fn paired_legacy_and_opendash_vars_do_not_warn() {
    let tmp = tempfile::tempdir().unwrap();
    let out = clean_command()
        .env("OPENDASH_CONFIG_DIR", tmp.path().join("cfg"))
        .env("OPENDASH_DATA_DIR", tmp.path().join("data"))
        .env("PIDASH_RUN_ID", "old-run")
        .env("OPENDASH_RUN_ID", "new-run")
        .arg("--help")
        .output()
        .expect("spawn pidash");

    assert!(out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        !stderr.contains("PIDASH_RUN_ID"),
        "paired variable must not warn: {stderr:?}"
    );
}

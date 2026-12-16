//! Both spellings of the runner's environment variables.
//!
//! Every variable the runner reads or sets exists as `OPENDASH_X` and as
//! the older `PIDASH_X` (rename design P6). Rather than teach each reader
//! both names, the process makes the two spellings agree once, at start
//! ([`normalize_process_env`]), and every child it launches gets both
//! ([`mirror_command_env`]). Readers may then use either spelling.
//!
//! When the two spellings disagree, one of them was set later than the
//! other: `PIDASH_PROJECT=x opendash …` typed inside an agent run that
//! already carries both. [`SYNC_ENV`] records a hash of each value at the
//! moment the spellings last agreed, so the one that moved is the one that
//! wins. With no record, the Open Dash spelling wins.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};

/// Prefix of the Open Dash spelling.
pub const PREFIX: &str = "OPENDASH_";
/// Prefix of the older spelling, still read and still set.
pub const LEGACY_PREFIX: &str = "PIDASH_";
/// Hashes of the values both spellings last agreed on:
/// `SUFFIX:hash,SUFFIX:hash`. Hashes, not values, because some are secrets.
pub const SYNC_ENV: &str = "OPENDASH_ENV_SYNC";
const SYNC_SUFFIX: &str = "ENV_SYNC";

/// The part after either prefix: `PIDASH_RUN_ID` -> `RUN_ID`. `None` for a
/// name with neither prefix, and for the sync record itself.
pub fn suffix(name: &str) -> Option<&str> {
    let rest = name
        .strip_prefix(PREFIX)
        .or_else(|| name.strip_prefix(LEGACY_PREFIX))?;
    (!rest.is_empty() && rest != SYNC_SUFFIX).then_some(rest)
}

/// FNV-1a, written out so the value is the same in every build of every
/// version: the record crosses process and version boundaries.
fn hash(value: &OsStr) -> u64 {
    let mut state: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in value.as_encoded_bytes() {
        state ^= u64::from(*byte);
        state = state.wrapping_mul(0x0000_0100_0000_01b3);
    }
    state
}

fn parse_sync(raw: &str) -> BTreeMap<String, u64> {
    raw.split(',')
        .filter_map(|entry| {
            let (name, digest) = entry.split_once(':')?;
            Some((name.to_owned(), u64::from_str_radix(digest, 16).ok()?))
        })
        .collect()
}

fn render_sync(record: &BTreeMap<String, u64>) -> String {
    record
        .iter()
        .map(|(name, digest)| format!("{name}:{digest:016x}"))
        .collect::<Vec<_>>()
        .join(",")
}

/// The value one variable takes, given both spellings and the hash recorded
/// when they last agreed.
fn resolve(new: Option<&OsStr>, legacy: Option<&OsStr>, recorded: Option<u64>) -> Option<OsString> {
    match (new, legacy) {
        (None, None) => None,
        (Some(only), None) | (None, Some(only)) => Some(only.to_owned()),
        (Some(new), Some(legacy)) if new == legacy => Some(new.to_owned()),
        (Some(new), Some(legacy)) => {
            // The spelling still at the recorded value is the stale one.
            let legacy_moved = recorded == Some(hash(new)) && recorded != Some(hash(legacy));
            Some(if legacy_moved { legacy } else { new }.to_owned())
        }
    }
}

/// The agreed value of every paired variable in `vars`, by suffix, plus the
/// sync record that describes them.
fn agreed(vars: &[(String, OsString)]) -> (BTreeMap<String, OsString>, String) {
    let lookup = |name: &str| {
        vars.iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_os_str())
    };
    let recorded = lookup(SYNC_ENV)
        .and_then(OsStr::to_str)
        .map(parse_sync)
        .unwrap_or_default();
    let suffixes: BTreeSet<&str> = vars.iter().filter_map(|(name, _)| suffix(name)).collect();
    let mut values = BTreeMap::new();
    let mut record = BTreeMap::new();
    for rest in suffixes {
        let new = lookup(&format!("{PREFIX}{rest}"));
        let legacy = lookup(&format!("{LEGACY_PREFIX}{rest}"));
        if let Some(value) = resolve(new, legacy, recorded.get(rest).copied()) {
            record.insert(rest.to_owned(), hash(&value));
            values.insert(rest.to_owned(), value);
        }
    }
    (values, render_sync(&record))
}

/// Make both spellings of every runner variable agree in this process.
///
/// Call once, first thing in `main`, before any thread exists: it writes
/// the process environment. Names that are not valid Unicode are skipped.
#[allow(unsafe_code)]
pub fn normalize_process_env() {
    let vars: Vec<(String, OsString)> = std::env::vars_os()
        .filter_map(|(name, value)| Some((name.into_string().ok()?, value)))
        .collect();
    let (values, record) = agreed(&vars);
    if values.is_empty() {
        return;
    }
    for (rest, value) in &values {
        // SAFETY: called from `main` before the async runtime or any other
        // thread is started, so nothing reads the environment concurrently.
        unsafe {
            std::env::set_var(format!("{PREFIX}{rest}"), value);
            std::env::set_var(format!("{LEGACY_PREFIX}{rest}"), value);
        }
    }
    // SAFETY: as above.
    unsafe { std::env::set_var(SYNC_ENV, record) };
}

/// Give a child both spellings of every runner variable set on `cmd`, and a
/// sync record that covers them and what it inherits.
///
/// Call after the last `cmd.env(…)`. A variable removed on `cmd` is removed
/// under both spellings.
pub fn mirror_command_env(cmd: &mut tokio::process::Command) {
    let explicit: Vec<(String, Option<OsString>)> = cmd
        .as_std()
        .get_envs()
        .filter_map(|(name, value)| {
            let name = name.to_str()?;
            suffix(name).map(|rest| (rest.to_owned(), value.map(OsStr::to_owned)))
        })
        .collect();
    if explicit.is_empty() {
        return;
    }
    let mut record = std::env::var(SYNC_ENV)
        .map(|raw| parse_sync(&raw))
        .unwrap_or_default();
    for (rest, value) in explicit {
        let names = [format!("{PREFIX}{rest}"), format!("{LEGACY_PREFIX}{rest}")];
        match value {
            Some(value) => {
                record.insert(rest, hash(&value));
                for name in names {
                    cmd.env(name, &value);
                }
            }
            None => {
                record.remove(&rest);
                for name in names {
                    cmd.env_remove(name);
                }
            }
        }
    }
    cmd.env(SYNC_ENV, render_sync(&record));
}

/// The value `cmd` sets for `name` explicitly, if any.
fn explicit_value(cmd: &tokio::process::Command, name: &str) -> Option<OsString> {
    cmd.as_std()
        .get_envs()
        .find(|(key, _)| *key == OsStr::new(name))
        .and_then(|(_, value)| value.map(OsStr::to_owned))
}

/// Correct the sync record for variables that a wrapper script sets in the
/// child *after* the record was written (the Unix login-shell script).
///
/// Without this the record keeps the value inherited from the runner, so
/// inside the agent neither spelling matches it, and an override of only the
/// `PIDASH_` spelling would lose to the `OPENDASH_` one.
///
/// `copies` are `(target, source)` suffix pairs: the script sets `target` to
/// the value of `source` when that is non-empty. `files` are `(target,
/// path_source)` pairs: the script sets `target` to the contents of the file
/// named by `path_source`, as `$(cat …)` reads it (trailing newlines
/// dropped). Call after [`mirror_command_env`].
pub fn record_reexports(
    cmd: &mut tokio::process::Command,
    copies: &[(&str, &str)],
    files: &[(&str, &str)],
) {
    let mut record = explicit_value(cmd, SYNC_ENV)
        .and_then(|raw| raw.into_string().ok())
        .or_else(|| std::env::var(SYNC_ENV).ok())
        .map(|raw| parse_sync(&raw))
        .unwrap_or_default();
    let mut changed = false;
    for (target, source) in copies {
        if let Some(value) = explicit_value(cmd, &format!("{LEGACY_PREFIX}{source}"))
            && !value.is_empty()
        {
            record.insert((*target).to_owned(), hash(&value));
            changed = true;
        }
    }
    for (target, path_source) in files {
        let Some(path) = explicit_value(cmd, &format!("{LEGACY_PREFIX}{path_source}")) else {
            continue;
        };
        if path.is_empty() {
            continue;
        }
        let Ok(mut bytes) = std::fs::read(&path) else {
            continue;
        };
        while bytes.last() == Some(&b'\n') {
            bytes.pop();
        }
        let value = os_string_from_bytes(bytes);
        if value.is_empty() {
            // The script then leaves the other spelling alone; drop the
            // entry rather than describe a value the child will not hold.
            changed |= record.remove(*target).is_some();
        } else {
            record.insert((*target).to_owned(), hash(&value));
            changed = true;
        }
    }
    if changed {
        cmd.env(SYNC_ENV, render_sync(&record));
    }
}

#[cfg(unix)]
fn os_string_from_bytes(bytes: Vec<u8>) -> OsString {
    use std::os::unix::ffi::OsStringExt;
    OsString::from_vec(bytes)
}

#[cfg(not(unix))]
fn os_string_from_bytes(bytes: Vec<u8>) -> OsString {
    OsString::from(String::from_utf8_lossy(&bytes).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vars(pairs: &[(&str, &str)]) -> Vec<(String, OsString)> {
        pairs
            .iter()
            .map(|(name, value)| ((*name).to_owned(), OsString::from(value)))
            .collect()
    }

    fn value(values: &BTreeMap<String, OsString>, rest: &str) -> Option<String> {
        values.get(rest).map(|v| v.to_string_lossy().into_owned())
    }

    #[test]
    fn suffix_covers_both_prefixes_only() {
        assert_eq!(suffix("PIDASH_RUN_ID"), Some("RUN_ID"));
        assert_eq!(suffix("OPENDASH_RUN_ID"), Some("RUN_ID"));
        assert_eq!(suffix("OPENDASH_ENV_SYNC"), None);
        assert_eq!(suffix("PIDASH_"), None);
        assert_eq!(suffix("PATH"), None);
        assert_eq!(suffix("MY_PIDASH_RUN_ID"), None);
    }

    #[test]
    fn one_spelling_fills_the_other() {
        let (values, record) = agreed(&vars(&[
            ("PIDASH_API_URL", "https://old"),
            ("OPENDASH_TOKEN", "t"),
            ("PATH", "/bin"),
        ]));
        assert_eq!(value(&values, "API_URL").as_deref(), Some("https://old"));
        assert_eq!(value(&values, "TOKEN").as_deref(), Some("t"));
        assert_eq!(values.len(), 2);
        assert_eq!(parse_sync(&record).len(), 2);
    }

    #[test]
    fn without_a_record_the_open_dash_spelling_wins() {
        let (values, _) = agreed(&vars(&[
            ("PIDASH_PROJECT", "old"),
            ("OPENDASH_PROJECT", "new"),
        ]));
        assert_eq!(value(&values, "PROJECT").as_deref(), Some("new"));
    }

    /// The case the record exists for: a run carries both spellings, and a
    /// script overrides just one of them.
    #[test]
    fn the_spelling_that_moved_wins() {
        let (_, record) = agreed(&vars(&[
            ("PIDASH_PROJECT", "run"),
            ("OPENDASH_PROJECT", "run"),
        ]));

        let (values, _) = agreed(&vars(&[
            ("PIDASH_PROJECT", "override"),
            ("OPENDASH_PROJECT", "run"),
            (SYNC_ENV, &record),
        ]));
        assert_eq!(value(&values, "PROJECT").as_deref(), Some("override"));

        let (values, _) = agreed(&vars(&[
            ("PIDASH_PROJECT", "run"),
            ("OPENDASH_PROJECT", "override"),
            (SYNC_ENV, &record),
        ]));
        assert_eq!(value(&values, "PROJECT").as_deref(), Some("override"));

        // Both moved: the Open Dash spelling wins.
        let (values, _) = agreed(&vars(&[
            ("PIDASH_PROJECT", "a"),
            ("OPENDASH_PROJECT", "b"),
            (SYNC_ENV, &record),
        ]));
        assert_eq!(value(&values, "PROJECT").as_deref(), Some("b"));
    }

    #[test]
    fn a_broken_record_is_ignored() {
        let (values, _) = agreed(&vars(&[
            ("PIDASH_PROJECT", "old"),
            ("OPENDASH_PROJECT", "new"),
            (SYNC_ENV, "garbage,PROJECT:zz,:"),
        ]));
        assert_eq!(value(&values, "PROJECT").as_deref(), Some("new"));
    }

    #[test]
    fn the_hash_is_fixed() {
        // Pinned: the record is read by other versions of the runner.
        assert_eq!(hash(OsStr::new("")), 0xcbf2_9ce4_8422_2325);
        assert_eq!(hash(OsStr::new("a")), 0xaf63_dc4c_8601_ec8c);
    }

    /// The wrapper script sets CONFIG_DIR and GATEWAY_TOKEN after the
    /// record is written. The record must describe the values the agent
    /// holds, or an override of the old spelling inside the agent is lost.
    #[test]
    fn reexported_values_are_recorded() {
        let dir = tempfile::tempdir().expect("tempdir");
        let token = dir.path().join("model.token");
        std::fs::write(&token, "tok\n\n").expect("write token");
        let stale = render_sync(&BTreeMap::from([
            ("CONFIG_DIR".to_owned(), hash(OsStr::new("/runner/cfg"))),
            ("GATEWAY_TOKEN".to_owned(), hash(OsStr::new("runner-token"))),
        ]));
        let mut cmd = tokio::process::Command::new("true");
        cmd.env("PIDASH_AGENT_CONFIG_DIR", "/agent/cfg")
            .env("PIDASH_MODEL_TOKEN_FILE", &token)
            .env(SYNC_ENV, &stale);
        record_reexports(
            &mut cmd,
            &[
                ("CONFIG_DIR", "AGENT_CONFIG_DIR"),
                ("DATA_DIR", "AGENT_DATA_DIR"),
            ],
            &[("GATEWAY_TOKEN", "MODEL_TOKEN_FILE")],
        );
        let record = explicit_value(&cmd, SYNC_ENV)
            .and_then(|raw| raw.into_string().ok())
            .expect("record");
        let parsed = parse_sync(&record);
        assert_eq!(
            parsed.get("CONFIG_DIR"),
            Some(&hash(OsStr::new("/agent/cfg")))
        );
        assert_eq!(parsed.get("GATEWAY_TOKEN"), Some(&hash(OsStr::new("tok"))));
        assert!(!parsed.contains_key("DATA_DIR"));

        // Inside the agent, overriding only the old spelling now wins.
        let (values, _) = agreed(&vars(&[
            ("PIDASH_CONFIG_DIR", "/override"),
            ("OPENDASH_CONFIG_DIR", "/agent/cfg"),
            (SYNC_ENV, &record),
        ]));
        assert_eq!(value(&values, "CONFIG_DIR").as_deref(), Some("/override"));
    }

    /// Nothing the script sets: the record is left as it was.
    #[test]
    fn no_reexport_leaves_the_record_alone() {
        let mut cmd = tokio::process::Command::new("true");
        cmd.env(SYNC_ENV, "RUN_ID:0000000000000001");
        record_reexports(&mut cmd, &[("CONFIG_DIR", "AGENT_CONFIG_DIR")], &[]);
        assert_eq!(
            explicit_value(&cmd, SYNC_ENV).as_deref(),
            Some(OsStr::new("RUN_ID:0000000000000001"))
        );
    }

    #[test]
    fn a_child_gets_both_spellings_and_a_record() {
        let mut cmd = tokio::process::Command::new("true");
        cmd.env("PIDASH_RUN_ID", "r1")
            .env("OPENDASH_AGENT_NAME", "n")
            .env("HOME", "/h")
            .env_remove("PIDASH_TOKEN");
        mirror_command_env(&mut cmd);
        let envs: BTreeMap<String, Option<String>> = cmd
            .as_std()
            .get_envs()
            .map(|(name, value)| {
                (
                    name.to_string_lossy().into_owned(),
                    value.map(|v| v.to_string_lossy().into_owned()),
                )
            })
            .collect();
        for name in ["PIDASH_RUN_ID", "OPENDASH_RUN_ID"] {
            assert_eq!(envs[name].as_deref(), Some("r1"), "{name}");
        }
        for name in ["PIDASH_AGENT_NAME", "OPENDASH_AGENT_NAME"] {
            assert_eq!(envs[name].as_deref(), Some("n"), "{name}");
        }
        for name in ["PIDASH_TOKEN", "OPENDASH_TOKEN"] {
            assert_eq!(envs[name], None, "{name}");
        }
        assert_eq!(envs["HOME"].as_deref(), Some("/h"));
        let record = parse_sync(envs[SYNC_ENV].as_deref().expect("record"));
        assert_eq!(record.get("RUN_ID"), Some(&hash(OsStr::new("r1"))));
        assert!(!record.contains_key("TOKEN"));
    }
}

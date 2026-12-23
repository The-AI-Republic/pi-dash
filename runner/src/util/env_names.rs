//! Both spellings of the runner's environment variables.
//!
//! Every variable the runner reads or sets exists as `OPENDASH_X` and as
//! the older `PIDASH_X` (rename design P6). Rather than teach each reader
//! both names, the process makes the two spellings agree once, at start
//! ([`normalize_process_env`]), and every child it launches gets both
//! ([`mirror_command_env`]). Readers may then use either spelling.
//!
//! When both spellings are set to different values, the Open Dash one
//! wins. This is temporary: the `PIDASH_` spelling is removed at P6 step 3.

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};

/// Prefix of the Open Dash spelling.
pub const PREFIX: &str = "OPENDASH_";
/// Prefix of the older spelling, still read and still set.
pub const LEGACY_PREFIX: &str = "PIDASH_";

/// The part after either prefix: `PIDASH_RUN_ID` -> `RUN_ID`. `None` for a
/// name with neither prefix.
pub fn suffix(name: &str) -> Option<&str> {
    let rest = name
        .strip_prefix(PREFIX)
        .or_else(|| name.strip_prefix(LEGACY_PREFIX))?;
    (!rest.is_empty()).then_some(rest)
}

/// The value of every paired variable in `vars`, by suffix: the Open Dash
/// spelling when it is set, else the legacy one.
fn agreed<'a>(vars: impl IntoIterator<Item = (&'a str, &'a OsStr)>) -> BTreeMap<String, OsString> {
    let mut values: BTreeMap<String, OsString> = BTreeMap::new();
    for (name, value) in vars {
        let Some(rest) = suffix(name) else { continue };
        if name.starts_with(PREFIX) || !values.contains_key(rest) {
            values.insert(rest.to_owned(), value.to_owned());
        }
    }
    values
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
    let values = agreed(vars.iter().map(|(n, v)| (n.as_str(), v.as_os_str())));
    for (rest, value) in &values {
        // SAFETY: called from `main` before the async runtime or any other
        // thread is started, so nothing reads the environment concurrently.
        unsafe {
            std::env::set_var(format!("{PREFIX}{rest}"), value);
            std::env::set_var(format!("{LEGACY_PREFIX}{rest}"), value);
        }
    }
}

/// Give a child both spellings of every runner variable set on `cmd`.
///
/// Call after the last `cmd.env(…)`. A variable removed on `cmd` is removed
/// under both spellings. What the child inherits already has both, because
/// this process normalized its own environment at start.
pub fn mirror_command_env(cmd: &mut tokio::process::Command) {
    let mut set: Vec<(String, OsString)> = Vec::new();
    let mut removed: Vec<String> = Vec::new();
    for (name, value) in cmd.as_std().get_envs() {
        let Some(name) = name.to_str() else { continue };
        let Some(rest) = suffix(name) else { continue };
        match value {
            Some(value) => set.push((name.to_owned(), value.to_owned())),
            None => removed.push(rest.to_owned()),
        }
    }
    for rest in removed {
        cmd.env_remove(format!("{PREFIX}{rest}"));
        cmd.env_remove(format!("{LEGACY_PREFIX}{rest}"));
    }
    for (rest, value) in agreed(set.iter().map(|(n, v)| (n.as_str(), v.as_os_str()))) {
        cmd.env(format!("{PREFIX}{rest}"), &value);
        cmd.env(format!("{LEGACY_PREFIX}{rest}"), &value);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agreed_of(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        agreed(pairs.iter().map(|(n, v)| (*n, OsStr::new(*v))))
            .into_iter()
            .map(|(k, v)| (k, v.to_string_lossy().into_owned()))
            .collect()
    }

    #[test]
    fn suffix_covers_both_prefixes_only() {
        assert_eq!(suffix("PIDASH_RUN_ID"), Some("RUN_ID"));
        assert_eq!(suffix("OPENDASH_RUN_ID"), Some("RUN_ID"));
        assert_eq!(suffix("PIDASH_"), None);
        assert_eq!(suffix("PATH"), None);
        assert_eq!(suffix("MY_PIDASH_RUN_ID"), None);
    }

    #[test]
    fn one_spelling_fills_the_other() {
        let values = agreed_of(&[
            ("PIDASH_API_URL", "https://old"),
            ("OPENDASH_TOKEN", "t"),
            ("PATH", "/bin"),
        ]);
        assert_eq!(values["API_URL"], "https://old");
        assert_eq!(values["TOKEN"], "t");
        assert_eq!(values.len(), 2);
    }

    /// Either order of the two names in the environment.
    #[test]
    fn the_open_dash_spelling_wins() {
        for pairs in [
            [("PIDASH_PROJECT", "old"), ("OPENDASH_PROJECT", "new")],
            [("OPENDASH_PROJECT", "new"), ("PIDASH_PROJECT", "old")],
        ] {
            assert_eq!(agreed_of(&pairs)["PROJECT"], "new");
        }
    }

    #[test]
    fn a_child_gets_both_spellings() {
        let mut cmd = tokio::process::Command::new("true");
        cmd.env("PIDASH_RUN_ID", "r1")
            .env("OPENDASH_AGENT_NAME", "n")
            .env("PIDASH_PROJECT", "old")
            .env("OPENDASH_PROJECT", "new")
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
        for name in ["PIDASH_PROJECT", "OPENDASH_PROJECT"] {
            assert_eq!(envs[name].as_deref(), Some("new"), "{name}");
        }
        for name in ["PIDASH_TOKEN", "OPENDASH_TOKEN"] {
            assert_eq!(envs[name], None, "{name}");
        }
        assert_eq!(envs["HOME"].as_deref(), Some("/h"));
    }
}

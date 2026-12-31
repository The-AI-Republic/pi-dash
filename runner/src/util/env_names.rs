//! Open Dash environment variable naming (`OPENDASH_*`).
//!
//! Runner release `0.1.44` (OPENDASH-522) drops the older `PIDASH_*` spelling:
//! the runner, CLI, and agents read and export `OPENDASH_*` exclusively.
//! When the runner or CLI starts with any `PIDASH_*` variable set and no
//! `OPENDASH_*` twin, [`warn_legacy_env_vars`] prints a single warning line
//! naming the old and new variables and ignores the legacy value.

use std::collections::BTreeSet;

/// Prefix of every Open Dash runner/CLI environment variable.
pub const PREFIX: &str = "OPENDASH_";

/// Retired prefix recognised only to emit the one-line startup warning.
const RETIRED_PREFIX: &str = "PIDASH_";

/// Format the one-line startup warning for any `PIDASH_<X>` present in `names`
/// without a corresponding `OPENDASH_<X>` twin. Never reads or includes values.
pub fn legacy_warning_line<'a>(names: impl IntoIterator<Item = &'a str>) -> Option<String> {
    let mut opendash_suffixes: BTreeSet<&'a str> = BTreeSet::new();
    let mut legacy_suffixes: BTreeSet<&'a str> = BTreeSet::new();
    for name in names {
        if let Some(rest) = name.strip_prefix(PREFIX)
            && !rest.is_empty()
        {
            opendash_suffixes.insert(rest);
        } else if let Some(rest) = name.strip_prefix(RETIRED_PREFIX)
            && !rest.is_empty()
        {
            legacy_suffixes.insert(rest);
        }
    }
    let lone: Vec<&str> = legacy_suffixes
        .into_iter()
        .filter(|rest| !opendash_suffixes.contains(rest))
        .collect();
    match lone.as_slice() {
        [] => None,
        [only] => Some(format!(
            "warning: {RETIRED_PREFIX}{only} is no longer used; set {PREFIX}{only} instead (value ignored)."
        )),
        many => {
            let pairs = many
                .iter()
                .map(|rest| format!("{RETIRED_PREFIX}{rest} -> {PREFIX}{rest}"))
                .collect::<Vec<_>>()
                .join(", ");
            Some(format!(
                "warning: legacy {RETIRED_PREFIX}* variables are no longer used and were ignored; rename: {pairs}."
            ))
        }
    }
}

/// Print a single warning line on stderr when the process started with any
/// `PIDASH_*` variable set and no `OPENDASH_*` twin. The legacy values are
/// never read or used.
pub fn warn_legacy_env_vars() {
    let names: Vec<String> = std::env::vars_os()
        .filter_map(|(name, _)| name.into_string().ok())
        .collect();
    if let Some(line) = legacy_warning_line(names.iter().map(String::as_str)) {
        eprintln!("{line}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_legacy_vars_produces_no_warning() {
        assert_eq!(
            legacy_warning_line(["PATH", "HOME", "OPENDASH_RUN_ID", "OPENDASH_CONFIG_DIR"]),
            None
        );
    }

    #[test]
    fn bare_prefix_or_non_prefix_is_ignored() {
        assert_eq!(
            legacy_warning_line(["PIDASH_", "MY_PIDASH_RUN_ID", "OPENDASH_"]),
            None
        );
    }

    #[test]
    fn legacy_with_opendash_twin_is_silent() {
        assert_eq!(
            legacy_warning_line([
                "PIDASH_CONFIG_DIR",
                "OPENDASH_CONFIG_DIR",
                "PIDASH_RUN_ID",
                "OPENDASH_RUN_ID",
            ]),
            None
        );
    }

    #[test]
    fn single_lone_legacy_var_warns_on_one_line() {
        let line = legacy_warning_line(["PATH", "PIDASH_CONFIG_DIR"]).expect("warning");
        assert!(!line.contains('\n'), "must be one line: {line:?}");
        assert!(line.contains("PIDASH_CONFIG_DIR"), "{line}");
        assert!(line.contains("OPENDASH_CONFIG_DIR"), "{line}");
    }

    #[test]
    fn multiple_lone_legacy_vars_warn_on_one_sorted_line() {
        let line = legacy_warning_line([
            "PIDASH_TOKEN",
            "PIDASH_API_URL",
            "PIDASH_RUN_ID",
            "OPENDASH_RUN_ID",
        ])
        .expect("warning");
        assert!(!line.contains('\n'), "must be one line: {line:?}");
        assert!(
            line.contains("PIDASH_API_URL -> OPENDASH_API_URL"),
            "{line}"
        );
        assert!(line.contains("PIDASH_TOKEN -> OPENDASH_TOKEN"), "{line}");
        assert!(
            !line.contains("PIDASH_RUN_ID"),
            "paired variable must not warn: {line}"
        );
        assert!(
            line.find("PIDASH_API_URL") < line.find("PIDASH_TOKEN"),
            "sorted order: {line}"
        );
    }
}

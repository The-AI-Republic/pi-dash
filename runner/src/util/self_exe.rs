//! Canonical path of this process's own binary, with the `opendash`
//! alias resolved to its `pidash` sibling (NEWPIDASH-451, design §5 P2).
//!
//! `pidash update` installs an `opendash` alias beside `pidash` (a symlink
//! on Unix, a copy on Windows), and every self-path site (service units,
//! the update swap, the runtime-bin link, the mismatch warning) must record
//! or compare the `pidash` path even when this process was invoked as
//! `opendash`. `std::env::current_exe()` returns the symlink path on macOS
//! and the invoked path on Windows, so neither platform can rely on it
//! directly.

use std::path::{Path, PathBuf};

/// File name of the `pidash` binary on this platform.
pub fn pidash_bin_name() -> &'static str {
    if cfg!(target_os = "windows") {
        "pidash.exe"
    } else {
        "pidash"
    }
}

/// File name of the alias installed beside it.
pub fn alias_bin_name() -> &'static str {
    if cfg!(target_os = "windows") {
        "opendash.exe"
    } else {
        "opendash"
    }
}

/// Map an `opendash[.exe]` file name to its `pidash[.exe]` sibling.
/// Canonicalizes first so a symlinked invocation compares equal to the
/// install path; unmatched names pass through unchanged.
pub fn resolve_self_path(path: &Path) -> PathBuf {
    let canon = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let is_alias = match canon.file_name().and_then(|n| n.to_str()) {
        Some(name) if cfg!(target_os = "windows") => name.eq_ignore_ascii_case(alias_bin_name()),
        Some(name) => name == alias_bin_name(),
        None => false,
    };
    if is_alias {
        canon.with_file_name(pidash_bin_name())
    } else {
        canon
    }
}

/// This process's own binary with the alias resolved: the `pidash` path to
/// record in service units and to swap on update.
pub fn self_exe() -> PathBuf {
    resolve_self_path(&std::env::current_exe().unwrap_or_else(|_| PathBuf::from("pidash")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn non_alias_path_passes_through_canonicalized() {
        let exe = std::env::current_exe().unwrap();
        let resolved = resolve_self_path(&exe);
        assert_eq!(resolved, exe.canonicalize().unwrap());
    }

    #[test]
    fn alias_file_name_maps_to_pidash_sibling() {
        let dir = tempfile::tempdir().unwrap();
        let pidash = dir.path().join(pidash_bin_name());
        std::fs::write(&pidash, b"fake-pidash").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let alias = dir.path().join(alias_bin_name());
            symlink(&pidash, &alias).unwrap();
            // Through the symlink: canonicalization alone already lands on
            // pidash; the mapping keeps working when it does not (copy).
            assert_eq!(resolve_self_path(&alias), pidash.canonicalize().unwrap());
        }
        // Through the bare alias path (as on Windows, where the alias is a
        // copy that canonicalizes to itself): the file name maps over.
        let direct = dir.path().join(alias_bin_name());
        std::fs::write(&direct, b"fake-opendash").unwrap();
        assert_eq!(
            resolve_self_path(&direct),
            pidash
                .canonicalize()
                .unwrap()
                .with_file_name(pidash_bin_name())
        );
    }

    #[test]
    fn similar_names_are_not_aliases() {
        let dir = tempfile::tempdir().unwrap();
        let lookalike = dir.path().join(format!("{}x", alias_bin_name()));
        std::fs::write(&lookalike, b"x").unwrap();
        assert_eq!(
            resolve_self_path(&lookalike),
            lookalike.canonicalize().unwrap()
        );
    }
}

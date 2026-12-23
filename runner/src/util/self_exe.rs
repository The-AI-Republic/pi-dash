//! This process's own binary, and the release line of the install it
//! belongs to (design §5 "P2, rev 5").
//!
//! The runner ships two commands built from this one code base, `pidash` and
//! `opendash`, and two release lines:
//!
//! - a **`pidash` install** (`pidash-v*` releases) has both commands as real
//!   files side by side; its service runs `pidash` and both commands update
//!   both files from `pidash-v*`;
//! - an **`opendash` install** (`opendash-v*` releases) has only `opendash`,
//!   which its service runs and which updates from `opendash-v*`.
//!
//! Runners 0.1.38 to 0.1.40 installed `opendash` as an alias of `pidash` (a
//! symlink on Unix, a copy on Windows); such an install is a `pidash`
//! install too. So an `opendash` binary with a `pidash` sibling resolves to
//! that sibling, the binary its service runs and its update replaces, and
//! one without a sibling is an `opendash` install of its own.
//! `std::env::current_exe()` returns the symlink path on macOS and the
//! invoked path on Windows, so neither platform can rely on it directly.

use std::path::{Path, PathBuf};

/// A release line: which commands an install has and where it updates from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Line {
    /// `pidash-v*`: `pidash` and `opendash`; the service runs `pidash`.
    Pidash,
    /// `opendash-v*`: `opendash` only.
    Opendash,
}

impl Line {
    /// The command whose binary the install's service runs and its update
    /// replaces first.
    pub fn command(self) -> &'static str {
        match self {
            Line::Pidash => "pidash",
            Line::Opendash => "opendash",
        }
    }

    /// That command's file name on this platform.
    pub fn bin_name(self) -> &'static str {
        match self {
            Line::Pidash => pidash_bin_name(),
            Line::Opendash => opendash_bin_name(),
        }
    }

    /// File names of every command an install of this line has.
    pub fn bin_names(self) -> &'static [&'static str] {
        const PIDASH_UNIX: &[&str] = &["pidash", "opendash"];
        const PIDASH_WINDOWS: &[&str] = &["pidash.exe", "opendash.exe"];
        const OPENDASH_UNIX: &[&str] = &["opendash"];
        const OPENDASH_WINDOWS: &[&str] = &["opendash.exe"];
        match (self, cfg!(target_os = "windows")) {
            (Line::Pidash, false) => PIDASH_UNIX,
            (Line::Pidash, true) => PIDASH_WINDOWS,
            (Line::Opendash, false) => OPENDASH_UNIX,
            (Line::Opendash, true) => OPENDASH_WINDOWS,
        }
    }

    /// Prefix of this line's release tags.
    pub fn tag_prefix(self) -> &'static str {
        match self {
            Line::Pidash => "pidash-v",
            Line::Opendash => "opendash-v",
        }
    }

    /// The immutable tag of `version` on this line.
    pub fn tag_for(self, version: &str) -> String {
        format!("{}{version}", self.tag_prefix())
    }

    /// This line's release archive for `target` (cargo-dist's names).
    pub fn archive_name(self, target: &str) -> String {
        let ext = if target.contains("windows") {
            "zip"
        } else {
            "tar.xz"
        };
        format!("{}-{target}.{ext}", self.command())
    }

    /// The cargo-dist app name of this line's install receipt.
    pub fn app_name(self) -> &'static str {
        self.command()
    }
}

/// File name of the `pidash` binary on this platform.
pub fn pidash_bin_name() -> &'static str {
    if cfg!(target_os = "windows") {
        "pidash.exe"
    } else {
        "pidash"
    }
}

/// File name of the `opendash` binary on this platform.
pub fn opendash_bin_name() -> &'static str {
    if cfg!(target_os = "windows") {
        "opendash.exe"
    } else {
        "opendash"
    }
}

/// Former name of [`opendash_bin_name`], from when `opendash` was only an
/// alias installed beside `pidash`.
pub fn alias_bin_name() -> &'static str {
    opendash_bin_name()
}

fn is_named(path: &Path, name: &str) -> bool {
    match path.file_name().and_then(|n| n.to_str()) {
        Some(file) if cfg!(target_os = "windows") => file.eq_ignore_ascii_case(name),
        Some(file) => file == name,
        None => false,
    }
}

/// Resolve `path` to the binary of its install: canonicalized, and an
/// `opendash[.exe]` with a `pidash[.exe]` sibling mapped to that sibling (a
/// `pidash` install, or a 0.1.38–0.1.40 alias). Any other name, and an
/// `opendash` without the sibling (an `opendash` install), stays as it is.
pub fn resolve_self_path(path: &Path) -> PathBuf {
    resolve_self_path_with(path, |p| p.is_file())
}

fn resolve_self_path_with(path: &Path, is_file: impl Fn(&Path) -> bool) -> PathBuf {
    let canon = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    if is_named(&canon, opendash_bin_name()) {
        let sibling = canon.with_file_name(pidash_bin_name());
        if is_file(&sibling) {
            return sibling;
        }
    }
    canon
}

/// This process's own binary, resolved as [`resolve_self_path`] does: the
/// path to record in service units and to swap on update.
pub fn self_exe() -> PathBuf {
    resolve_self_path(&std::env::current_exe().unwrap_or_else(|_| PathBuf::from("pidash")))
}

/// The line of the install a binary at `exe` (already resolved) belongs to.
pub fn line_of(exe: &Path) -> Line {
    if is_named(exe, opendash_bin_name()) {
        Line::Opendash
    } else {
        Line::Pidash
    }
}

/// The line of this process's install.
pub fn install_line() -> Line {
    line_of(&self_exe())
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
    fn opendash_beside_pidash_resolves_to_pidash() {
        let dir = tempfile::tempdir().unwrap();
        let pidash = dir.path().join(pidash_bin_name());
        std::fs::write(&pidash, b"fake-pidash").unwrap();
        let pidash = pidash.canonicalize().unwrap();
        #[cfg(unix)]
        {
            // A 0.1.38–0.1.40 alias: the symlink canonicalizes onto pidash.
            let alias = dir.path().join(alias_bin_name());
            std::os::unix::fs::symlink(&pidash, &alias).unwrap();
            assert_eq!(resolve_self_path(&alias), pidash);
            std::fs::remove_file(&alias).unwrap();
        }
        // A real `opendash` file beside `pidash` (a `pidash-v` install, or
        // the Windows alias copy): the file name maps to the sibling.
        let opendash = dir.path().join(opendash_bin_name());
        std::fs::write(&opendash, b"fake-opendash").unwrap();
        assert_eq!(resolve_self_path(&opendash), pidash);
        assert_eq!(line_of(&resolve_self_path(&opendash)), Line::Pidash);
    }

    #[test]
    fn opendash_alone_is_an_opendash_install() {
        let dir = tempfile::tempdir().unwrap();
        let opendash = dir.path().join(opendash_bin_name());
        std::fs::write(&opendash, b"fake-opendash").unwrap();
        let resolved = resolve_self_path(&opendash);
        assert_eq!(resolved, opendash.canonicalize().unwrap());
        assert_eq!(line_of(&resolved), Line::Opendash);
    }

    #[test]
    fn a_pidash_sibling_that_is_not_a_file_does_not_count() {
        let dir = tempfile::tempdir().unwrap();
        let opendash = dir.path().join(opendash_bin_name());
        std::fs::write(&opendash, b"x").unwrap();
        let resolved = resolve_self_path_with(&opendash, |_| false);
        assert_eq!(resolved, opendash.canonicalize().unwrap());
    }

    #[test]
    fn similar_names_are_not_aliases() {
        let dir = tempfile::tempdir().unwrap();
        let lookalike = dir.path().join(format!("{}x", alias_bin_name()));
        std::fs::write(&lookalike, b"x").unwrap();
        std::fs::write(dir.path().join(pidash_bin_name()), b"p").unwrap();
        assert_eq!(
            resolve_self_path(&lookalike),
            lookalike.canonicalize().unwrap()
        );
        assert_eq!(line_of(&lookalike), Line::Pidash);
    }

    #[test]
    fn lines_name_their_commands_tags_and_archives() {
        assert_eq!(Line::Pidash.tag_for("1.2.3"), "pidash-v1.2.3");
        assert_eq!(Line::Opendash.tag_for("1.2.3"), "opendash-v1.2.3");
        assert_eq!(
            Line::Pidash.archive_name("x86_64-unknown-linux-gnu"),
            "pidash-x86_64-unknown-linux-gnu.tar.xz"
        );
        assert_eq!(
            Line::Opendash.archive_name("x86_64-pc-windows-msvc"),
            "opendash-x86_64-pc-windows-msvc.zip"
        );
        assert_eq!(Line::Pidash.bin_names().len(), 2);
        assert_eq!(Line::Opendash.bin_names(), &[opendash_bin_name()]);
        assert_eq!(Line::Pidash.bin_names()[0], pidash_bin_name());
    }
}

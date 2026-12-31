// Copyright (c) 2023-present AI Republic, Inc. and contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.

//! Shared work-folder resolution and copy-on-first-use migration
//! (`.pidash/` -> `.opendash/`, design §5 P6 C12).
//!
//! Every runner and CLI path that uses the per-work-folder directory (and the
//! home-folder `~/.opendash/` when no config-dir override is set) resolves it
//! through this module so the folder name and fallback rule live in one place:
//!
//! 1. `.opendash/` exists: use it; do not copy anything from `.pidash/`.
//! 2. Only `.pidash/` exists: safely copy `.pidash/` to a sibling temp folder
//!    and rename it to `.opendash/`, then use `.opendash/`. `.pidash/` is
//!    never moved, modified, or deleted so downgrading to an older runner
//!    still works.
//! 3. Neither exists: create `.opendash/`.
//!
//! A failed copy logs a warning, removes any partial temp folder so no
//! half-filled `.opendash/` is left behind, and falls back to an empty
//! `.opendash/` so the run still starts.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use uuid::Uuid;

/// The Open Dash work-folder directory name.
pub const WORK_FOLDER_NAME: &str = ".opendash";

/// Legacy Pi Dash work-folder directory name, copied on first use and kept
/// in fallback seams until P6 step 3 removes it.
pub const LEGACY_WORK_FOLDER_NAME: &str = ".pidash";

/// Default relative path to the workpad snapshot file.
pub const DEFAULT_WORKPAD_FILE: &str = ".opendash/workpad.md";

/// Legacy relative path to the workpad snapshot file.
pub const LEGACY_WORKPAD_FILE: &str = ".pidash/workpad.md";

/// Path to `<root>/.opendash`.
pub fn work_folder(root: &Path) -> PathBuf {
    root.join(WORK_FOLDER_NAME)
}

/// Path to `<root>/.pidash`.
pub fn legacy_work_folder(root: &Path) -> PathBuf {
    root.join(LEGACY_WORK_FOLDER_NAME)
}

/// Ensure `<root>/.opendash` exists according to the copy-on-first-use rule.
///
/// - If `<root>/.opendash` already exists, returns it without touching
///   `<root>/.pidash`.
/// - If only `<root>/.pidash` exists (as a directory), copies its contents
///   into a sibling temp folder and renames it into place as `<root>/.opendash`.
///   On copy failure, removes the temp folder, logs a warning, and creates an
///   empty `<root>/.opendash` so callers can carry on.
/// - If neither exists, creates an empty `<root>/.opendash`.
pub fn ensure_work_folder(root: &Path) -> io::Result<PathBuf> {
    ensure_work_folder_with(root, copy_tree)
}

/// Core implementation parameterised on the copy function so tests can inject
/// mid-copy failures deterministically (including under root / Windows).
fn ensure_work_folder_with<F>(root: &Path, copy_fn: F) -> io::Result<PathBuf>
where
    F: FnOnce(&Path, &Path) -> io::Result<()>,
{
    let target = work_folder(root);
    if fs::symlink_metadata(&target).is_ok() {
        return Ok(target);
    }

    let legacy = legacy_work_folder(root);
    if fs::metadata(&legacy).is_ok_and(|meta| meta.is_dir()) {
        match copy_dir_atomically(&legacy, &target, copy_fn) {
            Ok(()) => return Ok(target),
            Err(err) => {
                // Another process may have won the race and renamed its copy
                // into place between our existence check and `rename`.
                if fs::symlink_metadata(&target).is_ok() {
                    return Ok(target);
                }
                tracing::warn!(
                    src = %legacy.display(),
                    dst = %target.display(),
                    error = %err,
                    "failed to copy .pidash/ to .opendash/; continuing with an empty .opendash/"
                );
            }
        }
    }

    fs::create_dir_all(&target)?;
    Ok(target)
}

/// Copy `src` into a sibling temp directory beside `dst`, then rename it to
/// `dst`. On any error, removes the staging directory so neither a partial
/// `dst` nor a stray temp directory is left behind.
fn copy_dir_atomically<F>(src: &Path, dst: &Path, copy_fn: F) -> io::Result<()>
where
    F: FnOnce(&Path, &Path) -> io::Result<()>,
{
    let parent = dst.parent().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("work folder path {} has no parent", dst.display()),
        )
    })?;
    fs::create_dir_all(parent)?;

    let staging = parent.join(format!(
        "{WORK_FOLDER_NAME}.tmp.{}.{}",
        std::process::id(),
        Uuid::new_v4()
    ));
    fs::create_dir(&staging)?;

    let copy_result = (|| -> io::Result<()> {
        copy_fn(src, &staging)?;
        let src_meta = fs::metadata(src)?;
        fs::set_permissions(&staging, src_meta.permissions())?;
        Ok(())
    })();

    if let Err(err) = copy_result {
        remove_dir_all_best_effort(&staging);
        return Err(err);
    }

    if let Err(err) = fs::rename(&staging, dst) {
        remove_dir_all_best_effort(&staging);
        return Err(err);
    }

    Ok(())
}

/// Recursively copy `src` into the already-created `dst` directory.
///
/// - Regular files are copied with their permissions preserved.
/// - Subdirectories are created, populated, and then given the source
///   directory's permissions (so read-only subdirectories copy cleanly).
/// - Symlinks are copied as symlinks without following them.
/// - Special filesystem entries (sockets, FIFOs, devices) are skipped with a
///   warning so a stray socket cannot abort copying the folder.
fn copy_tree(src: &Path, dst: &Path) -> io::Result<()> {
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let src_path = entry.path();
        let dst_path = dst.join(entry.file_name());
        let meta = fs::symlink_metadata(&src_path)?;
        let file_type = meta.file_type();

        if file_type.is_symlink() {
            let link_target = fs::read_link(&src_path)?;
            create_symlink(&link_target, &src_path, &dst_path)?;
        } else if file_type.is_dir() {
            fs::create_dir(&dst_path)?;
            copy_tree(&src_path, &dst_path)?;
            fs::set_permissions(&dst_path, meta.permissions())?;
        } else if file_type.is_file() {
            fs::copy(&src_path, &dst_path)?;
            fs::set_permissions(&dst_path, meta.permissions())?;
        } else {
            tracing::warn!(
                path = %src_path.display(),
                "skipping special file while copying .pidash/ to .opendash/"
            );
        }
    }
    Ok(())
}

fn create_symlink(link_target: &Path, _src_link: &Path, dst_link: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(link_target, dst_link)
    }
    #[cfg(windows)]
    {
        if fs::metadata(_src_link).is_ok_and(|meta| meta.is_dir()) {
            std::os::windows::fs::symlink_dir(link_target, dst_link)
        } else {
            std::os::windows::fs::symlink_file(link_target, dst_link)
        }
    }
}

/// Remove a staging directory, loosening read-only directory permissions on
/// Unix if a copied read-only subdirectory blocks removal.
fn remove_dir_all_best_effort(path: &Path) {
    if fs::remove_dir_all(path).is_ok() {
        return;
    }
    #[cfg(unix)]
    {
        make_dirs_writable(path);
        let _ = fs::remove_dir_all(path);
    }
}

#[cfg(unix)]
fn make_dirs_writable(dir: &Path) {
    use std::os::unix::fs::PermissionsExt;
    if let Ok(meta) = fs::symlink_metadata(dir)
        && meta.file_type().is_dir()
    {
        let mut perms = meta.permissions();
        perms.set_mode(perms.mode() | 0o700);
        let _ = fs::set_permissions(dir, perms);
        if let Ok(entries) = fs::read_dir(dir) {
            for entry in entries.flatten() {
                make_dirs_writable(&entry.path());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_legacy_copies_everything_and_leaves_legacy_unchanged() {
        let tmp = tempfile::tempdir().unwrap();
        let legacy = tmp.path().join(".pidash");
        fs::create_dir_all(legacy.join("nested/deeper")).unwrap();
        fs::write(legacy.join("context.md"), "ctx-v1").unwrap();
        fs::write(legacy.join("nested/deeper/note.txt"), "deep-note").unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let script = legacy.join("script.sh");
            fs::write(&script, "#!/bin/sh\necho hi\n").unwrap();
            fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();

            let secret = legacy.join("secret.txt");
            fs::write(&secret, "top-secret").unwrap();
            fs::set_permissions(&secret, fs::Permissions::from_mode(0o600)).unwrap();

            // Symlinks (both valid relative and dangling) must be copied as
            // symlinks without following them.
            std::os::unix::fs::symlink("context.md", legacy.join("link-to-ctx")).unwrap();
            std::os::unix::fs::symlink("/nonexistent/target/path", legacy.join("dangling-link"))
                .unwrap();
        }

        let got = ensure_work_folder(tmp.path()).unwrap();
        assert_eq!(got, tmp.path().join(".opendash"));
        assert_eq!(
            fs::read_to_string(got.join("context.md")).unwrap(),
            "ctx-v1"
        );
        assert_eq!(
            fs::read_to_string(got.join("nested/deeper/note.txt")).unwrap(),
            "deep-note"
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let script_mode = fs::metadata(got.join("script.sh"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(script_mode, 0o755, "executable permissions preserved");
            let secret_mode = fs::metadata(got.join("secret.txt"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(secret_mode, 0o600, "private permissions preserved");

            let link_meta = fs::symlink_metadata(got.join("link-to-ctx")).unwrap();
            assert!(link_meta.file_type().is_symlink());
            assert_eq!(
                fs::read_link(got.join("link-to-ctx")).unwrap(),
                PathBuf::from("context.md")
            );

            let dangling_meta = fs::symlink_metadata(got.join("dangling-link")).unwrap();
            assert!(dangling_meta.file_type().is_symlink());
            assert_eq!(
                fs::read_link(got.join("dangling-link")).unwrap(),
                PathBuf::from("/nonexistent/target/path")
            );
        }

        // Legacy folder is unchanged (never moved, modified, or deleted).
        assert!(legacy.is_dir());
        assert_eq!(
            fs::read_to_string(legacy.join("context.md")).unwrap(),
            "ctx-v1"
        );
        assert_eq!(
            fs::read_to_string(legacy.join("nested/deeper/note.txt")).unwrap(),
            "deep-note"
        );
    }

    #[test]
    fn both_exist_uses_opendash_without_copying_from_legacy() {
        let tmp = tempfile::tempdir().unwrap();
        let legacy = tmp.path().join(".pidash");
        let new = tmp.path().join(".opendash");
        fs::create_dir_all(&legacy).unwrap();
        fs::create_dir_all(&new).unwrap();
        fs::write(legacy.join("context.md"), "legacy-ctx").unwrap();
        fs::write(legacy.join("only-in-legacy.txt"), "old").unwrap();
        fs::write(new.join("context.md"), "new-ctx").unwrap();

        let got = ensure_work_folder(tmp.path()).unwrap();
        assert_eq!(got, new);
        assert_eq!(
            fs::read_to_string(new.join("context.md")).unwrap(),
            "new-ctx",
            "existing .opendash/ files must not be overwritten"
        );
        assert!(
            !new.join("only-in-legacy.txt").exists(),
            "nothing may be copied from .pidash/ when .opendash/ already exists"
        );
        assert_eq!(
            fs::read_to_string(legacy.join("context.md")).unwrap(),
            "legacy-ctx"
        );
    }

    #[test]
    fn neither_exists_creates_only_opendash() {
        let tmp = tempfile::tempdir().unwrap();
        let got = ensure_work_folder(tmp.path()).unwrap();
        assert_eq!(got, tmp.path().join(".opendash"));
        assert!(got.is_dir());
        assert!(!tmp.path().join(".pidash").exists());
    }

    #[test]
    fn failed_copy_leaves_no_partial_opendash_and_continues_with_empty_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let legacy = tmp.path().join(".pidash");
        fs::create_dir_all(&legacy).unwrap();
        fs::write(legacy.join("first.txt"), "a").unwrap();
        fs::write(legacy.join("second.txt"), "b").unwrap();

        // Simulate a copy that writes one file into staging and then fails
        // partway through.
        let got = ensure_work_folder_with(tmp.path(), |_src, staging| {
            fs::write(staging.join("first.txt"), "partial")?;
            Err(io::Error::other("simulated disk failure"))
        })
        .unwrap();

        assert_eq!(got, tmp.path().join(".opendash"));
        assert!(got.is_dir(), "empty .opendash/ must exist so run can start");
        assert_eq!(
            fs::read_dir(&got).unwrap().count(),
            0,
            "no partial files may end up in .opendash/"
        );
        // No staging temp dirs left beside .opendash/.
        let top_entries: Vec<String> = fs::read_dir(tmp.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert!(
            top_entries.iter().all(|n| !n.starts_with(".opendash.tmp.")),
            "staging dir must be cleaned up: {top_entries:?}"
        );
        // Legacy folder is untouched.
        assert_eq!(fs::read_to_string(legacy.join("first.txt")).unwrap(), "a");
    }

    #[cfg(unix)]
    #[test]
    fn unreadable_legacy_file_falls_back_to_empty_opendash() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::tempdir().unwrap();
        let legacy = tmp.path().join(".pidash");
        fs::create_dir_all(&legacy).unwrap();
        fs::write(legacy.join("readable.txt"), "ok").unwrap();
        let blocked = legacy.join("blocked.txt");
        fs::write(&blocked, "nope").unwrap();
        fs::set_permissions(&blocked, fs::Permissions::from_mode(0o000)).unwrap();

        // Under root, mode 0o000 is still readable; only assert failure when
        // the OS enforces the permission.
        let enforced = fs::read(&blocked).is_err();

        let got = ensure_work_folder(tmp.path()).unwrap();

        // Restore permissions so tempdir cleanup succeeds.
        fs::set_permissions(&blocked, fs::Permissions::from_mode(0o600)).unwrap();

        assert_eq!(got, tmp.path().join(".opendash"));
        assert!(got.is_dir());
        if enforced {
            assert_eq!(
                fs::read_dir(&got).unwrap().count(),
                0,
                "unreadable file must not leave a partial copy in .opendash/"
            );
        }
    }

    #[test]
    fn concurrent_calls_produce_complete_opendash_with_no_leftover_temps() {
        let tmp = tempfile::tempdir().unwrap();
        let legacy = tmp.path().join(".pidash");
        fs::create_dir_all(&legacy).unwrap();
        for i in 0..10 {
            fs::write(legacy.join(format!("file-{i}.txt")), format!("body-{i}")).unwrap();
        }

        let root = tmp.path().to_path_buf();
        let handles: Vec<_> = (0..6)
            .map(|_| {
                let root = root.clone();
                std::thread::spawn(move || ensure_work_folder(&root).unwrap())
            })
            .collect();
        for h in handles {
            assert_eq!(h.join().unwrap(), root.join(".opendash"));
        }

        for i in 0..10 {
            assert_eq!(
                fs::read_to_string(root.join(format!(".opendash/file-{i}.txt"))).unwrap(),
                format!("body-{i}")
            );
        }
        let leftover_temps: Vec<_> = fs::read_dir(&root)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with(".opendash.tmp.")
            })
            .collect();
        assert!(
            leftover_temps.is_empty(),
            "no leftover temp dirs after concurrent calls"
        );
    }
}

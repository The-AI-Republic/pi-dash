// Copyright (c) 2023-present AI Republic, Inc. and contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.

//! Finish the Pi Dash → Open Dash rename on macOS for apps that came to Open
//! Dash through the updater.
//!
//! The Tauri updater unpacks a new version into the folder the running app
//! lives in, so a Mac that installed Pi Dash keeps `Pi Dash.app` after it
//! updates to Open Dash. Finder, Launchpad and Spotlight show that folder
//! name. On the first launch from such a folder the app renames it to
//! `Open Dash.app` and starts again from the new place, because a running
//! app reads its resources through the path it was started from.
//!
//! Nothing outside the bundle points into it: the CLI is copied out of the
//! bundle on set-up and the daemon runs that copy (see `opendash_cli`).

#![cfg_attr(not(target_os = "macos"), allow(dead_code))]

use std::path::{Path, PathBuf};

/// The folder name the updater leaves behind on Macs that installed Pi Dash.
const LEGACY_BUNDLE: &str = "Pi Dash.app";
/// The folder name a fresh Open Dash install has.
const CURRENT_BUNDLE: &str = "Open Dash.app";

/// For the executable at `exe` (`…/Pi Dash.app/Contents/MacOS/<binary>`),
/// the bundle to rename and its new path, or `None` when there is nothing to
/// do: the app is not in a `Pi Dash.app` bundle, it runs from a read-only
/// App Translocation copy, or an `Open Dash.app` already stands beside it (a
/// fresh install next to the old one: both stay as they are).
pub(crate) fn legacy_rename(exe: &Path) -> Option<(PathBuf, PathBuf)> {
    let macos_dir = exe.parent()?;
    let contents = macos_dir.parent()?;
    let bundle = contents.parent()?;
    if macos_dir.file_name()? != "MacOS" || contents.file_name()? != "Contents" {
        return None;
    }
    if bundle.file_name()? != LEGACY_BUNDLE {
        return None;
    }
    if bundle
        .components()
        .any(|c| c.as_os_str() == "AppTranslocation")
    {
        return None;
    }
    let target = bundle.with_file_name(CURRENT_BUNDLE);
    if target.exists() {
        return None;
    }
    Some((bundle.to_path_buf(), target))
}

/// Rename `Pi Dash.app` to `Open Dash.app` and start the app again from
/// there. Returns `true` when the app should exit now (a helper reopens it
/// once this process has gone); `false` to carry on as usual, which is also
/// the answer whenever anything fails: the app then keeps working under the
/// old name and tries again on its next launch.
#[cfg(target_os = "macos")]
pub(crate) fn rename_legacy_bundle_and_relaunch() -> bool {
    use std::process::{Command, Stdio};

    // A launch with arguments carries something to act on; keep it.
    if std::env::args_os().len() > 1 {
        return false;
    }
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let Some((bundle, target)) = legacy_rename(&exe) else {
        return false;
    };
    if let Err(e) = std::fs::rename(&bundle, &target) {
        eprintln!("bundle_rename: leaving {} as it is: {e}", bundle.display());
        return false;
    }
    // Wait for this process to exit (the single-instance lock goes with
    // it), then open the renamed app.
    let helper = Command::new("/bin/sh")
        .arg("-c")
        .arg(r#"while kill -0 "$0" 2>/dev/null; do sleep 0.2; done; exec /usr/bin/open "$1""#)
        .arg(std::process::id().to_string())
        .arg(&target)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    match helper {
        Ok(_) => true,
        Err(e) => {
            eprintln!("bundle_rename: cannot relaunch, renaming back: {e}");
            if let Err(e) = std::fs::rename(&target, &bundle) {
                eprintln!("bundle_rename: renaming back failed: {e}");
            }
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn exe_in(bundle: &Path) -> PathBuf {
        bundle.join("Contents/MacOS/pi-dash-desktop")
    }

    #[test]
    fn renames_a_pi_dash_bundle_to_open_dash() {
        let apps = tempfile::tempdir().unwrap();
        let bundle = apps.path().join("Pi Dash.app");
        assert_eq!(
            legacy_rename(&exe_in(&bundle)),
            Some((bundle.clone(), apps.path().join("Open Dash.app")))
        );
    }

    #[test]
    fn leaves_an_open_dash_bundle_alone() {
        let apps = tempfile::tempdir().unwrap();
        assert_eq!(
            legacy_rename(&exe_in(&apps.path().join("Open Dash.app"))),
            None
        );
    }

    #[test]
    fn leaves_other_names_alone() {
        let apps = tempfile::tempdir().unwrap();
        assert_eq!(
            legacy_rename(&exe_in(&apps.path().join("Pi Dash 2.app"))),
            None
        );
        assert_eq!(
            legacy_rename(&apps.path().join("target/release/pi-dash-desktop")),
            None
        );
    }

    #[test]
    fn keeps_both_when_open_dash_is_already_installed() {
        let apps = tempfile::tempdir().unwrap();
        std::fs::create_dir(apps.path().join("Open Dash.app")).unwrap();
        assert_eq!(
            legacy_rename(&exe_in(&apps.path().join("Pi Dash.app"))),
            None
        );
    }

    #[test]
    fn skips_a_translocated_copy() {
        let exe = Path::new(
            "/private/var/folders/x/AppTranslocation/ABC/d/Pi Dash.app/Contents/MacOS/pi-dash-desktop",
        );
        assert_eq!(legacy_rename(exe), None);
    }
}

//! The move of an install's legacy `pidash` folder to its Open Dash name
//! (`util::paths::move_and_link`), as an integration test so that it also
//! runs on Windows: the crate's unit tests do not build there, and Windows
//! is where the move differs (a directory junction for the link, and a
//! rename that fails while a file in the folder is open).

use std::path::Path;

use pidash::util::paths::move_and_link;

fn is_link(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|meta| meta.is_symlink())
}

fn is_real_dir(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir())
}

#[test]
fn the_folder_moves_and_the_old_path_still_reaches_it() {
    let tmp = tempfile::tempdir().unwrap();
    let new = tmp.path().join("opendash").join("config");
    let legacy = tmp.path().join("pidash").join("config");

    // Nothing to move.
    assert!(!move_and_link(&legacy, &new).unwrap());

    std::fs::create_dir_all(legacy.join("nested")).unwrap();
    std::fs::write(legacy.join("config.toml"), "x = 1").unwrap();
    std::fs::write(legacy.join("nested").join("a"), "a").unwrap();
    assert!(move_and_link(&legacy, &new).unwrap());

    assert!(is_real_dir(&new));
    assert!(is_link(&legacy), "the old path is a link, not a folder");
    assert_eq!(
        std::fs::read_to_string(legacy.join("config.toml")).unwrap(),
        "x = 1"
    );
    assert_eq!(
        std::fs::read_to_string(legacy.join("nested").join("a")).unwrap(),
        "a"
    );
    // A write through the old path lands in the moved folder.
    std::fs::write(legacy.join("later"), "b").unwrap();
    assert_eq!(std::fs::read_to_string(new.join("later")).unwrap(), "b");

    // The next start finds a link and does nothing.
    assert!(!move_and_link(&legacy, &new).unwrap());
    assert!(is_real_dir(&new));
}

#[test]
fn two_populated_folders_are_never_merged() {
    let tmp = tempfile::tempdir().unwrap();
    let new = tmp.path().join("opendash");
    let legacy = tmp.path().join("pidash");
    for dir in [&new, &legacy] {
        std::fs::create_dir(dir).unwrap();
        std::fs::write(dir.join("config.toml"), dir.display().to_string()).unwrap();
    }
    assert!(move_and_link(&legacy, &new).is_err());
    for dir in [&new, &legacy] {
        assert!(is_real_dir(dir));
        assert_eq!(
            std::fs::read_to_string(dir.join("config.toml")).unwrap(),
            dir.display().to_string()
        );
    }
}

#[test]
fn a_folder_with_an_open_file_is_moved_whole_or_not_at_all() {
    // Windows may refuse to rename a folder while a file in it is open;
    // Unix does not mind. Either way the install is in exactly one place
    // afterwards and still readable at the legacy path.
    let tmp = tempfile::tempdir().unwrap();
    let new = tmp.path().join("opendash");
    let legacy = tmp.path().join("pidash");
    std::fs::create_dir(&legacy).unwrap();
    std::fs::write(legacy.join("config.toml"), "x = 1").unwrap();

    let held = std::fs::File::open(legacy.join("config.toml")).unwrap();
    match move_and_link(&legacy, &new) {
        Ok(moved) => {
            assert!(moved);
            assert!(is_link(&legacy));
            assert!(is_real_dir(&new));
        }
        Err(err) => {
            eprintln!("not moved while a file was open: {err}");
            assert!(is_real_dir(&legacy));
            assert!(!new.exists());
        }
    }
    assert_eq!(
        std::fs::read_to_string(legacy.join("config.toml")).unwrap(),
        "x = 1"
    );
    drop(held);

    // With the file closed, a start that had to wait now moves it.
    if is_real_dir(&legacy) {
        assert!(move_and_link(&legacy, &new).unwrap());
    }
    assert!(is_link(&legacy));
    assert_eq!(
        std::fs::read_to_string(new.join("config.toml")).unwrap(),
        "x = 1"
    );
}

/// The Windows pipe name is a hash of the socket path as text, so the
/// default install must report the same path before and after the move.
#[cfg(windows)]
#[test]
fn the_default_pipe_name_does_not_follow_the_folder_move() {
    let data_dir = |org: &str| {
        directories::ProjectDirs::from("so", org, org)
            .unwrap()
            .data_dir()
            .to_path_buf()
    };
    let (new, legacy) = (data_dir("opendash"), data_dir("pidash"));
    let at = |data_dir: &Path| pidash::util::paths::Paths {
        config_dir: data_dir.to_path_buf(),
        data_dir: data_dir.to_path_buf(),
        runtime_dir: data_dir.join("runtime"),
        machine_context_dir: data_dir.to_path_buf(),
    };
    let expected = legacy.join("runtime").join("pidash.sock");
    assert_eq!(at(&legacy).ipc_socket_path(), expected);
    assert_eq!(at(&new).ipc_socket_path(), expected);
    // An isolated install keeps a pipe of its own.
    let own = Path::new(r"C:\own");
    assert_eq!(
        at(own).ipc_socket_path(),
        own.join("runtime").join("pidash.sock")
    );
}

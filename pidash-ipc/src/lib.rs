//! Shared desktop ↔ daemon IPC for Open Dash.
//!
//! This crate holds the wire protocol (`protocol`), the cross-platform
//! transport client (`client`, Unix socket on macOS/Linux, named pipe on
//! Windows), and the leaf DTOs (`dto`) that the `Response` enum reaches
//! into. It was extracted from the runner so the desktop app — and the
//! direct-chat client in PDASHOSS01-159 — can talk to a running daemon
//! without depending on the whole runner crate (which pulls in a
//! GUI-hostile dependency tree and is deliberately excluded from the
//! runner's Cargo workspace via `exclude = ["desktop"]`).
//!
//! The runner re-exports every type from its original module path, so no
//! runner-internal call site changed. There is **no wire-format change**:
//! `IPC_VERSION` stays at 3. The first real protocol change will come from
//! PDASHOSS01-159's local-chat message types.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

pub mod client;
pub mod dto;
#[cfg(windows)]
pub mod job;
pub mod protocol;
#[cfg(windows)]
pub mod windows_pipe;

// Convenience flat re-exports so downstream clients can `use opendash_ipc::{...}`
// without threading through the submodule layout.
pub use client::Client;
pub use dto::*;
pub use protocol::*;

/// Socket file name inside `<runtime_dir>` (`<runtime_dir>/opendash.sock`).
pub const IPC_SOCKET_NAME: &str = "opendash.sock";

/// Legacy Pi Dash socket file name, kept as the fallback and dual-listen seam
/// until P6 step 3 removes it (`docs/rename/frozen-identifiers.md` C8).
pub const LEGACY_IPC_SOCKET_NAME: &str = "pidash.sock";

/// Windows named-pipe prefix (`\\.\pipe\opendash-<id>`).
pub const WINDOWS_PIPE_PREFIX: &str = r"\\.\pipe\opendash-";

/// Legacy Pi Dash Windows named-pipe prefix (`\\.\pipe\pidash-<id>`), kept
/// until P6 step 3 removes it (`docs/rename/frozen-identifiers.md` C8).
pub const LEGACY_WINDOWS_PIPE_PREFIX: &str = r"\\.\pipe\pidash-";

/// Primary IPC socket path inside `runtime_dir`: `<runtime_dir>/opendash.sock`.
pub fn socket_path(runtime_dir: &Path) -> PathBuf {
    runtime_dir.join(IPC_SOCKET_NAME)
}

/// Legacy IPC socket path corresponding to `path`, when `path` names the
/// primary socket (`<dir>/opendash.sock` → `Some(<dir>/pidash.sock)`).
///
/// Returns `None` for any other path (a custom `--socket` path or a path that
/// already names the legacy socket), so fallback and dual-listen only apply to
/// the standard socket name.
///
/// P6 step 3 (`OPENDASH-503`): returning `None` here retires the legacy socket
/// and named pipe across both the client fallback and the runner's dual-listen
/// in one place.
pub fn legacy_socket_path(path: &Path) -> Option<PathBuf> {
    (path.file_name() == Some(OsStr::new(IPC_SOCKET_NAME)))
        .then(|| path.with_file_name(LEGACY_IPC_SOCKET_NAME))
}

/// Windows named-pipe name derived deterministically from the socket path.
///
/// macOS/Linux bind a Unix socket at `<runtime_dir>/opendash.sock` (with a
/// legacy compatibility socket at `<runtime_dir>/pidash.sock`); Windows has no
/// filesystem sockets, so the same path is hashed into a stable pipe name both
/// ends agree on. Paths ending in [`LEGACY_IPC_SOCKET_NAME`] keep the legacy
/// `\\.\pipe\pidash-<id>` prefix and hash that exact legacy path, matching
/// pre-rename runners (e.g. 0.1.39) and older desktop builds byte-for-byte.
/// Kept here (rather than in `client`) because the runner's IPC *server* needs
/// the identical derivation.
pub fn windows_pipe_name(path: &Path) -> String {
    let id = uuid::Uuid::new_v5(
        &uuid::Uuid::NAMESPACE_OID,
        path.to_string_lossy().as_bytes(),
    );
    let prefix = if path.file_name() == Some(OsStr::new(LEGACY_IPC_SOCKET_NAME)) {
        LEGACY_WINDOWS_PIPE_PREFIX
    } else {
        WINDOWS_PIPE_PREFIX
    };
    format!("{prefix}{id}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn socket_path_uses_opendash_name_and_maps_to_legacy_sibling() {
        let dir = Path::new("/run/user/1000/pidash");
        let primary = socket_path(dir);
        assert_eq!(primary, dir.join("opendash.sock"));
        assert_eq!(
            legacy_socket_path(&primary),
            Some(dir.join(LEGACY_IPC_SOCKET_NAME))
        );
        // An already-legacy path or a custom path has no secondary fallback.
        assert_eq!(legacy_socket_path(&dir.join(LEGACY_IPC_SOCKET_NAME)), None);
        assert_eq!(legacy_socket_path(&dir.join("custom.sock")), None);
    }

    #[test]
    fn windows_pipe_name_uses_opendash_prefix_for_primary_and_legacy_for_old_sock() {
        let dir = Path::new(r"C:\Users\dev\AppData\Roaming\pidash\pidash\data\runtime");
        let primary = socket_path(dir);
        let legacy = legacy_socket_path(&primary).unwrap();

        let new_pipe = windows_pipe_name(&primary);
        let expected_new_id = uuid::Uuid::new_v5(
            &uuid::Uuid::NAMESPACE_OID,
            primary.to_string_lossy().as_bytes(),
        );
        assert_eq!(new_pipe, format!("{WINDOWS_PIPE_PREFIX}{expected_new_id}"));

        // Legacy pipe must match the exact 0.1.39 derivation: UUID v5 of the
        // `pidash.sock` path under the legacy prefix.
        let old_pipe = windows_pipe_name(&legacy);
        let expected_old_id = uuid::Uuid::new_v5(
            &uuid::Uuid::NAMESPACE_OID,
            legacy.to_string_lossy().as_bytes(),
        );
        assert_eq!(
            old_pipe,
            format!("{LEGACY_WINDOWS_PIPE_PREFIX}{expected_old_id}")
        );
        assert_ne!(new_pipe, old_pipe);
    }
}

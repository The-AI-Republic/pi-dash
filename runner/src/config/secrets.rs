//! Where the daemon and engine credentials are kept (design §4.3,
//! `[auth] credentials_store`).
//!
//! The secrets are the `[cli]` tokens: the default workspace's `mt_` token,
//! every `[[cli.workspaces]]` token and the engine credential (`ec_`).
//! Per-runner refresh tokens stay in their own 0600 files.
//!
//! | `credentials_store` | Where the secrets go                                                         |
//! | ------------------- | ---------------------------------------------------------------------------- |
//! | `auto` (default)    | The OS keychain once a sign-in moved them there and while it answers, else `config.toml` (0600) |
//! | `keyring`           | The OS keychain only; a write fails when it does not answer                   |
//! | `file`              | `config.toml` (0600), as before                                              |
//!
//! The rest of the runner never sees the difference: [`hydrate`] fills the
//! secrets into the in-memory [`Config`] when `config.toml` is loaded, and
//! [`plan_write`] takes them out again when it is written. While they are in
//! the keychain the file records that (`[auth] secrets_in = "keyring"`) and
//! which items it holds (`keyring_items`), and keeps every non-secret field
//! (workspace slugs, the engine credential's expiry).
//!
//! **Migration.** Under `auto`, plaintext tokens move into the keychain at
//! the next sign-in ([`super::file::migrate_credentials_store`], called by
//! `pidash auth login`), never as a side effect of another command.
//!
//! **Fallback.** A keychain that does not answer (a headless Linux server
//! with no Secret Service, a locked keyring under a systemd user service) is
//! detected by a probe with a timeout; `auto` then keeps the file, and
//! `pidash doctor` says so. Secrets already in a keychain that stopped
//! answering are never overwritten with blanks: the write fails instead.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use super::schema::{
    AuthSection, Config, CredentialsStoreMode, OpenDashAgentCredential, SECRETS_IN_KEYRING,
    WorkspaceCredential,
};
use crate::util::paths::Paths;

/// Keychain service name of every item.
pub const KEYRING_SERVICE: &str = "opendash";
/// Service name from before the Open Dash rename. The daemon copies items
/// found under it to [`KEYRING_SERVICE`] the first time it reads them.
pub const LEGACY_KEYRING_SERVICE: &str = "pidash";
/// Item of the default workspace's daemon credential.
pub const ITEM_DEFAULT_MACHINE_TOKEN: &str = "machine-token";
/// Prefix of the items of the other workspaces' daemon credentials.
pub const ITEM_WORKSPACE_PREFIX: &str = "machine-token:";
/// Item of the engine credential.
pub const ITEM_ENGINE_CREDENTIAL: &str = "engine-credential";
/// Item read to find out whether the keychain answers.
const PROBE_ITEM: &str = "probe";
/// `OPENDASH_KEYRING=off` makes the keychain report itself unavailable (CI,
/// containers, a user who wants the file without editing the config).
pub const KEYRING_ENV: &str = "OPENDASH_KEYRING";
/// How long one keychain call may take before it counts as not answering.
/// Shared with the agent keychain presence probe
/// ([`crate::agent::keychain`]), which bounds its search by the same
/// timeout.
pub(crate) const KEYRING_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, thiserror::Error, PartialEq, Eq)]
#[error("the OS keychain is not available: {message}")]
pub struct SecretError {
    pub message: String,
    /// The keychain answers, but this item can never be read back as it
    /// is: duplicate items (`Ambiguous`) or a value that is not UTF-8
    /// (`BadEncoding`). Waiting or unlocking does not help; only removing
    /// or replacing the item does.
    pub permanent: bool,
}

impl SecretError {
    /// A keychain that does not answer now (locked, no session, timed out).
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            permanent: false,
        }
    }

    /// An item the keychain answers for but can never return.
    pub fn permanent(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            permanent: true,
        }
    }
}

/// A `keyring` error as a [`SecretError`], permanent for the item-level
/// failures that no unlock fixes.
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
fn keyring_error(e: keyring::Error) -> SecretError {
    match e {
        keyring::Error::Ambiguous(_) => {
            SecretError::permanent("the keychain holds more than one Open Dash item with this name")
        }
        keyring::Error::BadEncoding(_) => {
            SecretError::permanent("the keychain item is not valid text")
        }
        other => SecretError::new(other.to_string()),
    }
}

/// One OS credential store (or a stand-in for tests).
pub trait SecretBackend: Send + Sync {
    /// Human name, for `pidash doctor`.
    fn name(&self) -> &'static str;
    /// `Ok(None)` when the store answers but holds no such item.
    fn get(&self, item: &str) -> Result<Option<String>, SecretError>;
    fn set(&self, item: &str, value: &str) -> Result<(), SecretError>;
    /// Deleting a missing item is not an error.
    fn delete(&self, item: &str) -> Result<(), SecretError>;
    /// Every value stored under `item`, duplicates included: what [`get`]
    /// cannot return for an `Ambiguous` item can still be read one by one,
    /// so a sign-out can revoke those tokens before it forgets them.
    /// Values that cannot be read at all are left out.
    ///
    /// [`get`]: SecretBackend::get
    fn get_all(&self, item: &str) -> Vec<String> {
        self.get(item).ok().flatten().into_iter().collect()
    }
    /// Whether the store answers at all.
    fn probe(&self) -> Result<(), SecretError> {
        self.get(PROBE_ITEM).map(|_| ())
    }
}

/// Whether a read that finds an item where an older version left it also
/// copies it to the current location. Off by default: only the daemon
/// copies, at start, where the folders move too.
static MOVE_LEGACY_ITEMS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Let this process copy keychain items from their legacy location when it
/// reads them. Called by the daemon at start, where the folders move too.
pub fn move_legacy_items_on_read() {
    MOVE_LEGACY_ITEMS.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// The real OS keychain through the `keyring` crate. Items are scoped by the
/// config directory, so two isolated installs never share a credential.
struct OsKeyring {
    scope: String,
    /// The same install's config directory under its other default name
    /// (legacy `pidash` folder vs `opendash` folder), when `scope` is one
    /// of the two defaults. Items written before the folder move carry it.
    legacy_scope: Option<String>,
}

impl OsKeyring {
    /// The keychain for the install whose config directory is `config_dir`.
    /// The two default config directories are one install: the scope is
    /// always the Open Dash one, and the legacy one is only read from.
    fn for_config_dir(config_dir: &std::path::Path) -> Self {
        let (scope, legacy_scope) = scopes_for(
            config_dir,
            crate::util::paths::default_config_dirs()
                .as_ref()
                .map(|(new, legacy)| (new.as_path(), legacy.as_path())),
        );
        Self {
            scope,
            legacy_scope,
        }
    }

    fn user(&self, item: &str) -> String {
        format!("{item}@{}", self.scope)
    }

    /// The refusals recorded for this install, in its config directory: the
    /// Open Dash folder, or the legacy one while the install still lives
    /// there (the daemon's folder move has not happened or failed, so the
    /// Open Dash folder does not exist). Every process makes the same choice.
    fn refusals(&self) -> Refusals {
        Refusals::for_scope(&refusals_dir(&self.scope, self.legacy_scope.as_deref()))
    }

    /// Every `(service, user)` an item may be stored under, the current
    /// one first. The rest are where a version from before the rename, or
    /// from before the folder move, left it.
    fn locations(&self, item: &str) -> Vec<(&'static str, String)> {
        let mut out = vec![(KEYRING_SERVICE, self.user(item))];
        // The probe is never stored: one lookup answers it.
        if item == PROBE_ITEM {
            return out;
        }
        if let Some(legacy) = &self.legacy_scope {
            out.push((KEYRING_SERVICE, format!("{item}@{legacy}")));
        }
        out.push((LEGACY_KEYRING_SERVICE, self.user(item)));
        if let Some(legacy) = &self.legacy_scope {
            out.push((LEGACY_KEYRING_SERVICE, format!("{item}@{legacy}")));
        }
        out
    }
}

/// Where an install's refusals file lives: its scope's folder, or the
/// legacy scope's when only that one exists.
fn refusals_dir(scope: &str, legacy_scope: Option<&str>) -> String {
    match legacy_scope {
        Some(legacy)
            if !std::path::Path::new(scope).is_dir() && std::path::Path::new(legacy).is_dir() =>
        {
            legacy.to_string()
        }
        _ => scope.to_string(),
    }
}

/// The scope to store under and the legacy scope to also read, for an
/// install at `config_dir`, given the two default config directories.
fn scopes_for(
    config_dir: &std::path::Path,
    defaults: Option<(&std::path::Path, &std::path::Path)>,
) -> (String, Option<String>) {
    match defaults {
        Some((new, legacy)) if config_dir == new || config_dir == legacy => (
            new.display().to_string(),
            Some(legacy.display().to_string()),
        ),
        _ => (config_dir.display().to_string(), None),
    }
}

/// Whether refusals are remembered. macOS only: there a read the user
/// denies or cancels in its access dialog comes back as
/// `keyring::Error::PlatformFailure`, and asking again opens the dialog
/// again. On Linux the same kind of error can mean a keyring that is still
/// locked at boot, which must be retried; Windows asks nothing.
const REMEMBER_REFUSALS: bool = cfg!(target_os = "macos");

/// File in the config directory listing the keychain items macOS refused
/// to a given `pidash` binary.
const REFUSALS_FILE: &str = "keychain-refused";

/// Keychain items macOS refused to this `pidash` binary.
///
/// A refused read (the user clicked Deny or Cancel in the access dialog) is
/// remembered in a small file in the install's config directory, so it is
/// shared by the daemon, the agents' commands and the desktop app's
/// commands, each a separate process. While an item is listed for this
/// binary, a background process does not read it at all, so no dialog
/// opens; it gets "access was refused" instead, like a keychain that does
/// not answer. A command run in a terminal still reads it, so the user can
/// be asked again on purpose. Only a refusal by the user is recorded
/// ([`is_user_refusal`]): a locked keychain or a session with no screen is
/// retried as before.
///
/// An entry applies to one binary (path, size, modification time): a new
/// `pidash` is a new program to macOS and gets one new chance. Any answer
/// from the keychain for the item other than a refusal (a value, or "no
/// such item") removes its entries, and so does a write or delete (signing
/// in again).
///
/// Every change is a read-modify-write under an advisory lock on
/// `keychain-refused.lock`, so processes never lose each other's entries.
/// Each item also has a generation, bumped whenever its refusals are
/// cleared: a read captures it before asking, and its refusal is recorded
/// only if nothing cleared the item meanwhile. A dialog answered Deny after
/// a terminal sign-in therefore cannot block the new sign-in.
#[derive(Clone)]
struct Refusals {
    path: std::path::PathBuf,
    binary: String,
}

/// Marks a generation line in the refusals file: `#cleared\t<item>\t<n>`.
const CLEARED_MARK: &str = "#cleared";

/// The parsed refusals file.
#[derive(Debug, Default, PartialEq, Eq)]
struct RefusalList {
    /// `(binary, item)` pairs.
    refused: Vec<(String, String)>,
    /// How often each item's refusals were cleared.
    cleared: Vec<(String, u64)>,
}

impl RefusalList {
    fn parse(text: &str) -> Self {
        let mut out = Self::default();
        for line in text.lines() {
            let mut parts = line.split('\t');
            match (parts.next(), parts.next(), parts.next()) {
                (Some(CLEARED_MARK), Some(item), Some(n)) => {
                    if let Ok(n) = n.parse() {
                        out.cleared.push((item.to_string(), n));
                    }
                }
                (Some(binary), Some(item), None) if binary != CLEARED_MARK => {
                    out.refused.push((binary.to_string(), item.to_string()));
                }
                _ => {}
            }
        }
        out
    }

    fn render(&self) -> String {
        let mut text: String = self
            .refused
            .iter()
            .map(|(binary, item)| format!("{binary}\t{item}\n"))
            .collect();
        for (item, n) in &self.cleared {
            text.push_str(&format!("{CLEARED_MARK}\t{item}\t{n}\n"));
        }
        text
    }

    fn generation(&self, item: &str) -> u64 {
        self.cleared
            .iter()
            .find(|(i, _)| i == item)
            .map_or(0, |(_, n)| *n)
    }

    fn bump(&mut self, item: &str) {
        match self.cleared.iter_mut().find(|(i, _)| i == item) {
            Some((_, n)) => *n += 1,
            None => self.cleared.push((item.to_string(), 1)),
        }
    }
}

impl Refusals {
    fn new(dir: &std::path::Path, binary: String) -> Self {
        Self {
            path: dir.join(REFUSALS_FILE),
            binary,
        }
    }

    /// For the running binary, in the config directory `scope`.
    fn for_scope(scope: &str) -> Self {
        Self::new(std::path::Path::new(scope), running_binary().to_string())
    }

    fn read(&self) -> RefusalList {
        RefusalList::parse(&std::fs::read_to_string(&self.path).unwrap_or_default())
    }

    #[cfg(test)]
    fn entries(&self) -> Vec<(String, String)> {
        self.read().refused
    }

    /// Change the file under the cross-process lock. `change` returns
    /// whether it changed anything; only then is the file rewritten.
    fn update(&self, change: impl FnOnce(&mut RefusalList) -> bool) {
        use fs2::FileExt;
        let Some(dir) = self.path.parent() else {
            return;
        };
        if !dir.is_dir() {
            return;
        }
        let lock = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.path.with_extension("lock"));
        let Ok(lock) = lock else {
            return;
        };
        if lock.lock_exclusive().is_err() {
            return;
        }
        let mut list = self.read();
        if change(&mut list) {
            self.write(&list);
        }
        let _ = fs2::FileExt::unlock(&lock);
    }

    fn write(&self, list: &RefusalList) {
        if list.refused.is_empty() && list.cleared.is_empty() {
            let _ = std::fs::remove_file(&self.path);
            return;
        }
        // Replace, never half-write: readers in other processes see the old
        // list or the new one. The temporary name is unique per call, so
        // two threads of one process never share it.
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let tmp = self
            .path
            .with_extension(format!("tmp-{}-{n}", std::process::id()));
        if std::fs::write(&tmp, list.render()).is_err()
            || std::fs::rename(&tmp, &self.path).is_err()
        {
            let _ = std::fs::remove_file(&tmp);
        }
    }

    /// Whether `item` was refused to this binary.
    fn is_refused(&self, item: &str) -> bool {
        self.read()
            .refused
            .iter()
            .any(|(binary, refused)| binary == &self.binary && refused == item)
    }

    /// The item's generation, to pass to [`Self::record_since`].
    fn generation(&self, item: &str) -> u64 {
        self.read().generation(item)
    }

    /// Record that `item` was refused to this binary, unless its refusals
    /// were cleared since `generation` was read (a sign-in, a delete, or a
    /// successful read happened meanwhile). The probe is never recorded:
    /// it is never stored, so nothing would ever clear it.
    fn record_since(&self, item: &str, generation: u64) {
        if item == PROBE_ITEM {
            return;
        }
        let binary = self.binary.clone();
        self.update(|list| {
            if list.generation(item) != generation
                || list.refused.iter().any(|(b, i)| b == &binary && i == item)
            {
                return false;
            }
            list.refused.push((binary, item.to_string()));
            true
        });
    }

    #[cfg(test)]
    fn record(&self, item: &str) {
        self.record_since(item, self.generation(item));
    }

    /// Forget every refusal of `item`, for any binary, after the keychain
    /// answered for it. Writes nothing when none is recorded, so an
    /// ordinary read costs no file write.
    fn forget(&self, item: &str) {
        if !self.read().refused.iter().any(|(_, i)| i == item) {
            return;
        }
        self.update(|list| {
            list.refused.retain(|(_, i)| i != item);
            list.bump(item);
            true
        });
    }

    /// Forget every refusal of `item` after a write or delete, and make any
    /// read still waiting in a dialog unable to record one.
    fn clear(&self, item: &str) {
        self.update(|list| {
            list.refused.retain(|(_, i)| i != item);
            list.bump(item);
            true
        });
    }
}

/// Whether a keychain error is the user refusing access in macOS's dialog:
/// `errSecUserCanceled` (-128, Deny or Cancel) or `errSecAuthFailed`
/// (-25293, the password was not given). keyring 3 passes the
/// `security_framework` error inside `PlatformFailure`; its status code is
/// read from it, or, should that type ever not match, from its `Debug`
/// form (`Error { code: -128, .. }`). Anything else, notably
/// `errSecInteractionNotAllowed` (-25308: the keychain is locked or the
/// session has no screen to show a dialog on), is transient and retried.
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
fn is_user_refusal(e: &keyring::Error) -> bool {
    let keyring::Error::PlatformFailure(inner) = e else {
        return false;
    };
    refusal_status(status_of(inner.as_ref()))
}

const USER_REFUSAL_STATUS: [i32; 2] = [-128, -25293];

fn refusal_status(code: Option<i32>) -> bool {
    code.is_some_and(|c| USER_REFUSAL_STATUS.contains(&c))
}

/// The OSStatus a macOS keychain error carries.
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
fn status_of(inner: &(dyn std::error::Error + Send + Sync + 'static)) -> Option<i32> {
    #[cfg(target_os = "macos")]
    if let Some(e) = inner.downcast_ref::<security_framework::base::Error>() {
        return Some(e.code());
    }
    status_in_debug(&format!("{inner:?}"))
}

/// `-128` from `Error { code: -128, message: ".." }`.
fn status_in_debug(text: &str) -> Option<i32> {
    let rest = &text[text.find("code: ")? + "code: ".len()..];
    let end = rest
        .find(|c: char| c != '-' && !c.is_ascii_digit())
        .unwrap_or(rest.len());
    rest[..end].parse().ok()
}

/// The running `pidash` binary as macOS tells programs apart closely
/// enough for [`Refusals`]: a replaced file has a new size or time.
fn running_binary() -> &'static str {
    static BINARY: OnceLock<String> = OnceLock::new();
    BINARY.get_or_init(|| {
        let exe = crate::util::self_exe::self_exe();
        let (len, modified) = std::fs::metadata(&exe)
            .map(|m| {
                let modified = m
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map_or(0, |d| d.as_secs());
                (m.len(), modified)
            })
            .unwrap_or((0, 0));
        format!("{}:{len}:{modified}", exe.display())
    })
}

/// Set by long-running processes (the daemon): never ask for a refused
/// item again, even with a terminal on stdin (`pidash run` in a terminal
/// tab), or every config reload would open the dialog again.
static NEVER_ASK_AGAIN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Mark this process as one that never asks again for a refused item.
pub fn never_ask_again_for_refused_items() {
    NEVER_ASK_AGAIN.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// Whether a person is at this command: only then may a refused item be
/// asked for again. The daemon, agents' commands and the desktop app's
/// commands have no terminal on stdin; the daemon also opts out in case it
/// runs in a terminal ([`never_ask_again_for_refused_items`]).
fn asked_from_a_terminal() -> bool {
    use std::io::IsTerminal;
    !NEVER_ASK_AGAIN.load(std::sync::atomic::Ordering::Relaxed) && std::io::stdin().is_terminal()
}

/// What a read does to an item's recorded refusals.
#[cfg_attr(
    not(any(target_os = "linux", target_os = "macos", target_os = "windows")),
    allow(dead_code)
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RefusalChange {
    /// The user refused: record it (unless cleared meanwhile).
    Record,
    /// The keychain answered (a value, or no such item): clear refusals.
    Forget,
    /// No answer either way (a transient error): leave them as they are.
    Keep,
}

/// One location's answer to a read.
#[cfg_attr(
    not(any(target_os = "linux", target_os = "macos", target_os = "windows")),
    allow(dead_code)
)]
#[derive(Debug)]
enum LocationAnswer<E> {
    Values(Vec<String>),
    NoEntry,
    Failed(E),
}

/// `get` over the item's locations, current first: the first value wins;
/// a user refusal anywhere stops the read (asking the next location would
/// open another dialog) and is recorded; another failure at the current
/// location is the answer, at a legacy one it is the answer only if no
/// location has the item. `ask(i)` reads location `i`.
#[cfg_attr(
    not(any(target_os = "linux", target_os = "macos", target_os = "windows")),
    allow(dead_code)
)]
fn settle_get<E>(
    locations: usize,
    mut ask: impl FnMut(usize) -> LocationAnswer<E>,
    is_refusal: impl Fn(&E) -> bool,
) -> (Result<Option<(usize, String)>, E>, RefusalChange) {
    let mut legacy_error = None;
    for index in 0..locations {
        match ask(index) {
            LocationAnswer::Values(values) => match values.into_iter().next() {
                Some(value) => return (Ok(Some((index, value))), RefusalChange::Forget),
                None => continue,
            },
            LocationAnswer::NoEntry => continue,
            LocationAnswer::Failed(e) if is_refusal(&e) => {
                return (Err(e), RefusalChange::Record);
            }
            LocationAnswer::Failed(e) if index == 0 => return (Err(e), RefusalChange::Keep),
            LocationAnswer::Failed(e) => {
                legacy_error.get_or_insert(e);
            }
        }
    }
    match legacy_error {
        Some(e) => (Err(e), RefusalChange::Keep),
        // "No such item" is an answer too: nothing is refused.
        None => (Ok(None), RefusalChange::Forget),
    }
}

/// `get_all` over the item's locations: every value found. A user refusal
/// stops it (no more dialogs) and is recorded, unless the current location
/// already answered with a value (the item is readable; only an old copy
/// was refused). A transient failure anywhere leaves refusals as they are.
#[cfg_attr(
    not(any(target_os = "linux", target_os = "macos", target_os = "windows")),
    allow(dead_code)
)]
fn settle_get_all<E>(
    locations: usize,
    mut ask: impl FnMut(usize) -> LocationAnswer<E>,
    is_refusal: impl Fn(&E) -> bool,
) -> (Vec<String>, RefusalChange) {
    let mut values = Vec::new();
    let mut current_answered = false;
    let mut transient = false;
    for index in 0..locations {
        match ask(index) {
            LocationAnswer::Values(found) => {
                if index == 0 && !found.is_empty() {
                    current_answered = true;
                }
                values.extend(found);
            }
            LocationAnswer::NoEntry => {}
            LocationAnswer::Failed(e) if is_refusal(&e) => {
                let change = if current_answered {
                    RefusalChange::Keep
                } else {
                    RefusalChange::Record
                };
                return (values, change);
            }
            LocationAnswer::Failed(_) => transient = true,
        }
    }
    let change = if transient {
        RefusalChange::Keep
    } else {
        RefusalChange::Forget
    };
    (values, change)
}

fn refused_error(item: &str) -> SecretError {
    SecretError::new(format!(
        "macOS refused this program access to the saved Open Dash sign-in ({item}), so it \
         is not asked for again in the background. Run `opendash auth status` in a \
         terminal to be asked again, or sign in again"
    ))
}

/// Run one keychain call on its own thread with a timeout: a Secret Service
/// that is present but stuck must not hang a CLI command or the daemon.
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
fn bounded<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, SecretError> + Send + 'static,
) -> Result<T, SecretError> {
    bounded_calls(1, f)
}

/// [`bounded`] for work that makes up to `calls` keychain calls: each gets
/// [`KEYRING_TIMEOUT`].
fn bounded_calls<T: Send + 'static>(
    calls: usize,
    f: impl FnOnce() -> Result<T, SecretError> + Send + 'static,
) -> Result<T, SecretError> {
    let calls = u32::try_from(calls.max(1)).unwrap_or(u32::MAX);
    let gate = GATE_CALLS.then_some(&KEYCHAIN_GATE);
    bounded_on(gate, KEYRING_TIMEOUT.saturating_mul(calls), f)
}

/// Whether keychain calls go one at a time ([`KeychainGate`]). macOS only:
/// only there does a call wait in a dialog. Elsewhere a call that never
/// returns (a stuck Secret Service connection) must not block every later
/// one, which may well succeed.
const GATE_CALLS: bool = cfg!(target_os = "macos");

/// How long a call may hold the gate before a new call may go ahead anyway:
/// far longer than any caller waits, so at most one new dialog per this
/// long, but a dialog left open for good does not cut the process off from
/// the keychain for good.
const GATE_CEILING: Duration = Duration::from_secs(10 * 60);

/// Lets one keychain call run at a time in this process.
///
/// A timeout ends the wait, not the call: on macOS a read of an item an
/// earlier `pidash` binary created opens a password dialog, and the call
/// stays blocked in it after the caller gives up. Without the gate every
/// retry (the daemon reloads its config, a CLI command runs again) started
/// another call, and so another dialog, faster than anyone could answer
/// them. With it, a call waits for the one in flight, within its own
/// budget, and fails as "not answering" if that one is still in a dialog:
/// at most one dialog per process. The waiting call never opens one.
/// Released when the call returns (answered, denied or cancelled), even if
/// it panics; a read answered after its caller gave up still finishes, and
/// the daemon's copy of a legacy item still happens. A call that holds it
/// longer than its ceiling ([`GATE_CEILING`]) is passed over: the gate goes
/// to the next call, and the old call's late release no longer frees it.
struct KeychainGate {
    /// The holder's token and when it took the gate; `None` when free. One
    /// lock for both, so a waiter never pairs a new holder with an old
    /// start time.
    holder: std::sync::Mutex<Option<(u64, std::time::Instant)>>,
    next: std::sync::atomic::AtomicU64,
    ceiling: Duration,
}

static KEYCHAIN_GATE: KeychainGate = KeychainGate::new(GATE_CEILING);

/// Held by the thread making the call; releases the gate when dropped, if
/// it still holds it.
struct GateHeld(&'static KeychainGate, u64);

impl Drop for GateHeld {
    fn drop(&mut self) {
        let mut holder = self.0.lock();
        if holder.is_some_and(|(token, _)| token == self.1) {
            *holder = None;
        }
    }
}

impl KeychainGate {
    const fn new(ceiling: Duration) -> Self {
        Self {
            holder: std::sync::Mutex::new(None),
            next: std::sync::atomic::AtomicU64::new(1),
            ceiling,
        }
    }

    /// The holder slot. A panic while it is locked cannot leave it wrong
    /// (every change is one assignment), so a poisoned lock is used as is.
    fn lock(&self) -> std::sync::MutexGuard<'_, Option<(u64, std::time::Instant)>> {
        self.holder
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    #[cfg(test)]
    fn is_held(&self) -> bool {
        self.lock().is_some()
    }

    /// Take the gate, waiting until `deadline` at most.
    fn acquire(&'static self, deadline: std::time::Instant) -> Option<GateHeld> {
        let token = self.next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        loop {
            {
                let mut holder = self.lock();
                let takeable = match *holder {
                    None => true,
                    Some((_, since)) => since.elapsed() >= self.ceiling,
                };
                if takeable {
                    *holder = Some((token, std::time::Instant::now()));
                    return Some(GateHeld(self, token));
                }
            }
            if std::time::Instant::now() >= deadline {
                return None;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

/// Run `f` on its own thread, once `gate` (if any) is free, all within
/// `budget`.
fn bounded_on<T: Send + 'static>(
    gate: Option<&'static KeychainGate>,
    budget: Duration,
    f: impl FnOnce() -> Result<T, SecretError> + Send + 'static,
) -> Result<T, SecretError> {
    let deadline = std::time::Instant::now() + budget;
    let held = match gate {
        Some(gate) => match gate.acquire(deadline) {
            Some(held) => Some(held),
            None => {
                return Err(SecretError::new(
                    "the keychain is still busy with an earlier request \
                     (it may be waiting for you to approve it in a dialog)",
                ));
            }
        },
        None => None,
    };
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let held = held;
        let out = f();
        // Free the gate before the caller sees the answer, so its next call
        // never finds the gate still taken by this one.
        drop(held);
        let _ = tx.send(out);
    });
    rx.recv_timeout(deadline.saturating_duration_since(std::time::Instant::now()))
        .unwrap_or_else(|_| Err(SecretError::new("the keychain did not answer in time")))
}

#[cfg(test)]
mod refusal_tests {
    use super::*;

    fn refusals(dir: &std::path::Path, binary: &str) -> Refusals {
        Refusals::new(dir, binary.to_string())
    }

    #[test]
    fn a_refused_item_is_remembered_for_this_binary_only() {
        let dir = tempfile::tempdir().unwrap();
        let old = refusals(dir.path(), "/bin/pidash:1:1");
        old.record("engine-credential");
        assert!(old.is_refused("engine-credential"));
        assert!(!old.is_refused("machine-token"), "only the refused item");
        // Another process of the same binary sees it: it is on disk.
        assert!(refusals(dir.path(), "/bin/pidash:1:1").is_refused("engine-credential"));
        // A new binary is a new program to macOS and gets a new chance.
        assert!(!refusals(dir.path(), "/bin/pidash:2:2").is_refused("engine-credential"));
    }

    #[test]
    fn recording_twice_keeps_one_entry() {
        let dir = tempfile::tempdir().unwrap();
        let r = refusals(dir.path(), "b");
        r.record("machine-token");
        r.record("machine-token");
        assert_eq!(r.entries().len(), 1);
    }

    #[test]
    fn clearing_forgets_the_item_for_every_binary_and_keeps_the_others() {
        let dir = tempfile::tempdir().unwrap();
        let old = refusals(dir.path(), "old");
        let new = refusals(dir.path(), "new");
        old.record("engine-credential");
        new.record("engine-credential");
        new.record("machine-token");
        new.clear("engine-credential");
        assert!(!old.is_refused("engine-credential"));
        assert!(!new.is_refused("engine-credential"));
        assert!(new.is_refused("machine-token"));
    }

    #[test]
    fn a_read_that_finds_nothing_refused_writes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let r = refusals(dir.path(), "b");
        r.forget("machine-token");
        assert!(!dir.path().join(REFUSALS_FILE).exists());
        r.record("machine-token");
        r.forget("machine-token");
        assert!(r.entries().is_empty());
        assert_eq!(r.generation("machine-token"), 1);
    }

    /// A dialog answered Deny after a sign-in (or any clear) since the read
    /// began does not record a refusal against the new sign-in.
    #[test]
    fn a_refusal_answered_after_a_clear_is_not_recorded() {
        let dir = tempfile::tempdir().unwrap();
        let r = refusals(dir.path(), "b");
        let before = r.generation("engine-credential");
        r.clear("engine-credential"); // a terminal sign-in meanwhile
        r.record_since("engine-credential", before);
        assert!(!r.is_refused("engine-credential"));
        // A refusal from a read that began after the clear is recorded.
        r.record_since("engine-credential", r.generation("engine-credential"));
        assert!(r.is_refused("engine-credential"));
    }

    #[test]
    fn the_probe_is_never_recorded() {
        let dir = tempfile::tempdir().unwrap();
        let r = refusals(dir.path(), "b");
        r.record(PROBE_ITEM);
        assert!(!r.is_refused(PROBE_ITEM));
        assert!(!dir.path().join(REFUSALS_FILE).exists());
    }

    #[test]
    fn the_file_round_trips_refusals_and_generations() {
        let list = RefusalList {
            refused: vec![("/bin/pidash:1:2".into(), "machine-token".into())],
            cleared: vec![("engine-credential".into(), 3)],
        };
        assert_eq!(RefusalList::parse(&list.render()), list);
    }

    /// Processes recording different items at once lose none of them.
    #[test]
    fn concurrent_records_lose_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_path_buf();
        let threads: Vec<_> = (0..8)
            .map(|i| {
                let path = path.clone();
                std::thread::spawn(move || refusals(&path, "b").record(&format!("item-{i}")))
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        assert_eq!(refusals(&path, "b").entries().len(), 8);
        let leftovers: Vec<_> = std::fs::read_dir(&path)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp-"))
            .collect();
        assert!(leftovers.is_empty(), "temporary files left behind");
    }

    use LocationAnswer::{Failed, NoEntry, Values};

    fn refusal(e: &&str) -> bool {
        *e == "denied"
    }

    fn answers(
        list: Vec<LocationAnswer<&'static str>>,
    ) -> impl FnMut(usize) -> LocationAnswer<&'static str> {
        let mut list: Vec<Option<LocationAnswer<&'static str>>> =
            list.into_iter().map(Some).collect();
        move |i| list[i].take().expect("location asked twice")
    }

    /// A refusal at a legacy location stops `get` (no further dialogs) and is
    /// recorded, not cleared by a later location's value.
    #[test]
    fn get_stops_at_a_refusal_anywhere() {
        let (result, change) = settle_get(
            3,
            answers(vec![NoEntry, Failed("denied"), Values(vec!["v".into()])]),
            refusal,
        );
        assert_eq!(result, Err("denied"));
        assert_eq!(change, RefusalChange::Record);
    }

    #[test]
    fn get_settles_values_absence_and_transient_errors() {
        let (r, c) = settle_get(
            2,
            answers(vec![NoEntry, Values(vec!["old".into()])]),
            refusal,
        );
        assert_eq!(
            (r, c),
            (Ok(Some((1, "old".to_string()))), RefusalChange::Forget)
        );
        let (r, c) = settle_get(2, answers(vec![NoEntry, NoEntry]), refusal);
        assert_eq!((r, c), (Ok(None), RefusalChange::Forget));
        let (r, c) = settle_get(1, answers(vec![Failed("locked")]), refusal);
        assert_eq!((r, c), (Err("locked"), RefusalChange::Keep));
        // A legacy failure is the answer only if no location has the item.
        let (r, c) = settle_get(
            3,
            answers(vec![NoEntry, Failed("locked"), Values(vec!["v".into()])]),
            refusal,
        );
        assert_eq!(
            (r, c),
            (Ok(Some((2, "v".to_string()))), RefusalChange::Forget)
        );
        let (r, c) = settle_get(2, answers(vec![NoEntry, Failed("locked")]), refusal);
        assert_eq!((r, c), (Err("locked"), RefusalChange::Keep));
    }

    /// `get_all` records a refusal only when the current location gave
    /// nothing, and a transient error neither records nor clears.
    #[test]
    fn get_all_records_only_when_the_current_location_is_unreadable() {
        let (values, change) = settle_get_all(
            3,
            answers(vec![Values(vec!["a".into()]), Failed("denied"), NoEntry]),
            refusal,
        );
        assert_eq!(values, ["a"]);
        assert_eq!(change, RefusalChange::Keep);
        let (values, change) = settle_get_all(2, answers(vec![Failed("denied"), NoEntry]), refusal);
        assert!(values.is_empty());
        assert_eq!(change, RefusalChange::Record);
        let (values, change) = settle_get_all(
            2,
            answers(vec![Values(vec!["a".into()]), Failed("locked")]),
            refusal,
        );
        assert_eq!(values, ["a"]);
        assert_eq!(change, RefusalChange::Keep);
        let (_, change) =
            settle_get_all(2, answers(vec![Values(vec!["a".into()]), NoEntry]), refusal);
        assert_eq!(change, RefusalChange::Forget);
    }

    /// While the install still lives in the legacy folder (the Open Dash one
    /// does not exist), the refusals file goes there.
    #[test]
    fn refusals_live_in_the_folder_the_install_uses() {
        let tmp = tempfile::tempdir().unwrap();
        let new = tmp.path().join("opendash");
        let legacy = tmp.path().join("pidash");
        let (new_s, legacy_s) = (new.display().to_string(), legacy.display().to_string());
        std::fs::create_dir_all(&legacy).unwrap();
        assert_eq!(refusals_dir(&new_s, Some(&legacy_s)), legacy_s);
        std::fs::create_dir_all(&new).unwrap();
        assert_eq!(refusals_dir(&new_s, Some(&legacy_s)), new_s);
        assert_eq!(refusals_dir(&new_s, None), new_s);
        std::fs::remove_dir_all(&new).unwrap();
        std::fs::remove_dir_all(&legacy).unwrap();
        assert_eq!(
            refusals_dir(&new_s, Some(&legacy_s)),
            new_s,
            "neither: the scope"
        );
    }

    #[test]
    fn only_a_user_refusal_counts() {
        assert!(refusal_status(Some(-128)), "errSecUserCanceled");
        assert!(refusal_status(Some(-25293)), "errSecAuthFailed");
        assert!(!refusal_status(Some(-25308)), "errSecInteractionNotAllowed");
        assert!(!refusal_status(None));
        assert_eq!(
            status_in_debug(r#"Error { code: -128, message: "User canceled the operation." }"#),
            Some(-128)
        );
        assert_eq!(status_in_debug("Error { code: -25308 }"), Some(-25308));
        assert_eq!(status_in_debug("no code here"), None);
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
        {
            assert!(!is_user_refusal(&keyring::Error::NoEntry));
            let transient = keyring::Error::PlatformFailure("Error { code: -25308 }".into());
            assert!(!is_user_refusal(&transient));
        }
    }

    /// The real error macOS returns for Deny, wrapped as keyring wraps it.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_security_framework_status_is_read_from_the_error() {
        let denied = keyring::Error::PlatformFailure(Box::new(
            security_framework::base::Error::from_code(-128),
        ));
        assert!(is_user_refusal(&denied));
        let locked = keyring::Error::PlatformFailure(Box::new(
            security_framework::base::Error::from_code(-25308),
        ));
        assert!(!is_user_refusal(&locked));
    }

    #[test]
    fn the_daemon_never_counts_as_a_person_at_a_terminal() {
        never_ask_again_for_refused_items();
        assert!(!asked_from_a_terminal());
    }

    #[test]
    fn a_missing_or_garbled_file_refuses_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let r = refusals(dir.path(), "b");
        assert!(!r.is_refused("machine-token"));
        std::fs::write(dir.path().join(REFUSALS_FILE), "no tab here\n\n").unwrap();
        assert!(!r.is_refused("machine-token"));
        r.record("machine-token");
        assert!(r.is_refused("machine-token"));
    }

    #[test]
    fn the_running_binary_is_identified_by_path_size_and_time() {
        let id = running_binary();
        assert!(id.matches(':').count() >= 2, "{id}");
        assert_eq!(id, running_binary(), "stable within a process");
    }
}

#[cfg(test)]
mod gate_tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc;

    const SHORT: Duration = Duration::from_millis(200);

    /// A call stuck in a dialog: blocks until `release` is sent.
    fn stuck(release: mpsc::Receiver<()>) -> impl FnOnce() -> Result<u8, SecretError> + Send {
        move || {
            let _ = release.recv();
            Ok(1)
        }
    }

    #[test]
    fn a_call_stuck_in_a_dialog_times_out_and_blocks_no_second_dialog() {
        static GATE: KeychainGate = KeychainGate::new(Duration::from_secs(600));
        let (release, rx) = mpsc::channel();
        let first = bounded_on(Some(&GATE), SHORT, stuck(rx));
        assert_eq!(
            first,
            Err(SecretError::new("the keychain did not answer in time"))
        );

        // A retry while the first call is still in its dialog never reaches
        // the keychain: no second dialog.
        let ran = Arc::new(AtomicUsize::new(0));
        let counter = ran.clone();
        let retry = bounded_on(Some(&GATE), SHORT, move || {
            counter.fetch_add(1, Ordering::SeqCst);
            Ok(2)
        });
        assert!(retry.is_err(), "the retry must fail while the gate is held");
        assert!(retry.unwrap_err().message.contains("still busy"));
        assert_eq!(ran.load(Ordering::SeqCst), 0, "the retry must not run");

        // Once the dialog is answered the gate is free again.
        release.send(()).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            match bounded_on(Some(&GATE), SHORT, || Ok(3)) {
                Ok(v) => {
                    assert_eq!(v, 3);
                    break;
                }
                Err(_) if std::time::Instant::now() < deadline => continue,
                Err(e) => panic!("the gate was never released: {e}"),
            }
        }
    }

    #[test]
    fn a_call_waits_for_one_that_answers_within_its_budget() {
        static GATE: KeychainGate = KeychainGate::new(Duration::from_secs(600));
        let (release, rx) = mpsc::channel();
        let first =
            std::thread::spawn(move || bounded_on(Some(&GATE), Duration::from_secs(5), stuck(rx)));
        // Let the first call take the gate, then answer it shortly after the
        // second call starts waiting.
        while !GATE.is_held() {
            std::thread::yield_now();
        }
        let answer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            release.send(()).unwrap();
        });
        assert_eq!(
            bounded_on(Some(&GATE), Duration::from_secs(5), || Ok(2)),
            Ok(2)
        );
        assert_eq!(first.join().unwrap(), Ok(1));
        answer.join().unwrap();
    }

    #[test]
    fn a_panicking_call_releases_the_gate() {
        static GATE: KeychainGate = KeychainGate::new(Duration::from_secs(600));
        let out: Result<u8, SecretError> =
            bounded_on(Some(&GATE), SHORT, || panic!("keychain crashed"));
        assert!(out.is_err());
        assert_eq!(bounded_on(Some(&GATE), SHORT, || Ok(5)), Ok(5));
    }

    /// A dialog left open for good does not cut the process off: past the
    /// ceiling the next call goes ahead, and the old call's late release
    /// does not free the gate the new call holds.
    #[test]
    fn a_call_stuck_past_the_ceiling_is_passed_over() {
        static GATE: KeychainGate = KeychainGate::new(Duration::from_millis(300));
        let (release, rx) = mpsc::channel();
        assert!(bounded_on(Some(&GATE), Duration::from_millis(50), stuck(rx)).is_err());
        std::thread::sleep(Duration::from_millis(350));
        let (release2, rx2) = mpsc::channel();
        let second =
            std::thread::spawn(move || bounded_on(Some(&GATE), Duration::from_secs(5), stuck(rx2)));
        // The first call answers late: its release must not free the gate
        // the second call now holds.
        std::thread::sleep(Duration::from_millis(50));
        release.send(()).unwrap();
        std::thread::sleep(Duration::from_millis(50));
        assert!(
            GATE.is_held(),
            "the late release freed the new holder's gate"
        );
        release2.send(()).unwrap();
        assert_eq!(second.join().unwrap(), Ok(1));
    }

    /// The holder and its start time change together: a call that has just
    /// taken the gate from an overdue one is not itself passed over by the
    /// next waiter.
    #[test]
    fn a_fresh_holder_is_not_passed_over() {
        static GATE: KeychainGate = KeychainGate::new(Duration::from_millis(300));
        let (_release, rx) = mpsc::channel::<()>();
        assert!(bounded_on(Some(&GATE), Duration::from_millis(20), stuck(rx)).is_err());
        std::thread::sleep(Duration::from_millis(350));
        let (release2, rx2) = mpsc::channel();
        let second =
            std::thread::spawn(move || bounded_on(Some(&GATE), Duration::from_secs(5), stuck(rx2)));
        std::thread::sleep(Duration::from_millis(30));
        // The second call holds a fresh gate: a third waits out its budget.
        assert!(bounded_on(Some(&GATE), Duration::from_millis(100), || Ok(3)).is_err());
        release2.send(()).unwrap();
        assert_eq!(second.join().unwrap(), Ok(1));
    }

    /// Without a gate (every OS but macOS), a stuck call does not block the
    /// next one.
    #[test]
    fn without_a_gate_a_stuck_call_blocks_nothing() {
        let (release, rx) = mpsc::channel();
        assert!(bounded_on(None, SHORT, stuck(rx)).is_err());
        assert_eq!(bounded_on(None, SHORT, || Ok(7)), Ok(7));
        release.send(()).unwrap();
    }
}

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
impl SecretBackend for OsKeyring {
    fn name(&self) -> &'static str {
        if cfg!(target_os = "macos") {
            "macOS Keychain"
        } else if cfg!(target_os = "windows") {
            "Windows Credential Manager"
        } else {
            "Secret Service"
        }
    }

    fn get(&self, item: &str) -> Result<Option<String>, SecretError> {
        let locations = self.locations(item);
        let move_found = MOVE_LEGACY_ITEMS.load(std::sync::atomic::Ordering::Relaxed);
        let refusals = self.refusals();
        // Refused before: a background process does not ask again (no
        // dialog); a person at a terminal may.
        if REMEMBER_REFUSALS && refusals.is_refused(item) && !asked_from_a_terminal() {
            return Err(refused_error(item));
        }
        // Captured before asking: a refusal answered after a sign-in (which
        // bumps it) is not recorded.
        let generation = if REMEMBER_REFUSALS {
            refusals.generation(item)
        } else {
            0
        };
        let item = item.to_string();
        // One call per location, plus the write of a copy.
        bounded_calls(locations.len() + 1, move || {
            let (result, change) = settle_get(
                locations.len(),
                |index| {
                    let (service, user) = &locations[index];
                    match keyring::Entry::new(service, user).and_then(|e| e.get_password()) {
                        Ok(v) => LocationAnswer::Values(vec![v]),
                        Err(keyring::Error::NoEntry) => LocationAnswer::NoEntry,
                        Err(e) => LocationAnswer::Failed(e),
                    }
                },
                is_user_refusal,
            );
            // Recorded here, on the thread making the call, so a dialog
            // answered after the caller gave up counts too.
            if REMEMBER_REFUSALS {
                match change {
                    RefusalChange::Record => refusals.record_since(&item, generation),
                    RefusalChange::Forget => refusals.forget(&item),
                    RefusalChange::Keep => {}
                }
            }
            let found = result.map_err(keyring_error)?;
            if let Some((index, value)) = &found
                && *index > 0
                && move_found
            {
                // Found where an older version left it: copy it to the
                // current location. The old item stays, so an older binary
                // still running (until the daemon restarts after an
                // upgrade) keeps its sign-in; sign-out clears both.
                let (service, user) = &locations[0];
                let current = keyring::Entry::new(service, user).map_err(keyring_error)?;
                let _ = current.set_password(value);
            }
            Ok(found.map(|(_, value)| value))
        })
    }

    fn set(&self, item: &str, value: &str) -> Result<(), SecretError> {
        let user = self.user(item);
        let value = value.to_string();
        let result = bounded(move || {
            let entry = keyring::Entry::new(KEYRING_SERVICE, &user).map_err(keyring_error)?;
            match entry.set_password(&value) {
                // Duplicates make the item unwritable: remove them all,
                // then store the one value.
                Err(keyring::Error::Ambiguous(dups)) => {
                    for d in dups {
                        d.delete_credential().map_err(keyring_error)?;
                    }
                    entry.set_password(&value).map_err(keyring_error)
                }
                other => other.map_err(keyring_error),
            }
        });
        // A new value (a sign-in) is readable by this binary: forget refusals.
        if REMEMBER_REFUSALS && result.is_ok() {
            self.refusals().clear(item);
        }
        result
    }

    fn get_all(&self, item: &str) -> Vec<String> {
        let locations = self.locations(item);
        let refusals = self.refusals();
        // As in `get`: a refused item is not asked for in the background.
        if REMEMBER_REFUSALS && refusals.is_refused(item) && !asked_from_a_terminal() {
            return Vec::new();
        }
        let generation = if REMEMBER_REFUSALS {
            refusals.generation(item)
        } else {
            0
        };
        let item = item.to_string();
        bounded_calls(locations.len(), move || {
            let (values, change) = settle_get_all(
                locations.len(),
                |index| {
                    let (service, user) = &locations[index];
                    match keyring::Entry::new(service, user).and_then(|e| e.get_password()) {
                        Ok(v) => LocationAnswer::Values(vec![v]),
                        Err(keyring::Error::Ambiguous(dups)) => LocationAnswer::Values(
                            dups.iter().filter_map(|d| d.get_password().ok()).collect(),
                        ),
                        Err(keyring::Error::NoEntry) => LocationAnswer::NoEntry,
                        Err(e) => LocationAnswer::Failed(e),
                    }
                },
                is_user_refusal,
            );
            if REMEMBER_REFUSALS {
                match change {
                    RefusalChange::Record => refusals.record_since(&item, generation),
                    RefusalChange::Forget => refusals.forget(&item),
                    RefusalChange::Keep => {}
                }
            }
            Ok::<_, SecretError>(values)
        })
        .unwrap_or_default()
    }

    fn delete(&self, item: &str) -> Result<(), SecretError> {
        // Every location: an item left where an older version stored it
        // would otherwise come back on the next read.
        let locations = self.locations(item);
        bounded_calls(locations.len(), move || {
            // Every location is tried, whatever the others answer. The
            // result is the current location's: a failure at a legacy one
            // is not a failed sign-out.
            let mut result = Ok(());
            for (index, (service, user)) in locations.iter().enumerate() {
                let outcome = keyring::Entry::new(service, user)
                    .map_err(keyring_error)
                    .and_then(|entry| match entry.delete_credential() {
                        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
                        // Duplicates: delete every one of them.
                        Err(keyring::Error::Ambiguous(dups)) => {
                            for d in dups {
                                match d.delete_credential() {
                                    Ok(()) | Err(keyring::Error::NoEntry) => {}
                                    Err(e) => return Err(keyring_error(e)),
                                }
                            }
                            Ok(())
                        }
                        Err(e) => Err(keyring_error(e)),
                    });
                if index == 0 {
                    result = outcome;
                }
            }
            result
        })
        .inspect(|()| {
            if REMEMBER_REFUSALS {
                self.refusals().clear(item);
            }
        })
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
impl SecretBackend for OsKeyring {
    fn name(&self) -> &'static str {
        "OS keychain"
    }
    fn get(&self, _item: &str) -> Result<Option<String>, SecretError> {
        Err(SecretError::new("no keychain support on this platform"))
    }
    fn set(&self, _item: &str, _value: &str) -> Result<(), SecretError> {
        Err(SecretError::new("no keychain support on this platform"))
    }
    fn delete(&self, _item: &str) -> Result<(), SecretError> {
        Err(SecretError::new("no keychain support on this platform"))
    }
}

/// A keychain that never answers (`OPENDASH_KEYRING=off`).
struct Disabled;

impl SecretBackend for Disabled {
    fn name(&self) -> &'static str {
        "disabled"
    }
    fn get(&self, _item: &str) -> Result<Option<String>, SecretError> {
        Err(SecretError::new(format!("{KEYRING_ENV}=off")))
    }
    fn set(&self, _item: &str, _value: &str) -> Result<(), SecretError> {
        Err(SecretError::new(format!("{KEYRING_ENV}=off")))
    }
    fn delete(&self, _item: &str) -> Result<(), SecretError> {
        Err(SecretError::new(format!("{KEYRING_ENV}=off")))
    }
}

/// In-memory keychain for tests. `set_available(false)` makes it behave
/// like a headless Linux box with no Secret Service.
#[derive(Default)]
pub struct MemoryKeyring {
    items: Mutex<HashMap<String, String>>,
    unavailable: std::sync::atomic::AtomicBool,
    failing_gets: Mutex<std::collections::HashSet<String>>,
    broken: Mutex<std::collections::HashSet<String>>,
}

impl MemoryKeyring {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn unavailable() -> Arc<Self> {
        let k = Self::default();
        k.set_available(false);
        Arc::new(k)
    }

    pub fn set_available(&self, available: bool) {
        self.unavailable
            .store(!available, std::sync::atomic::Ordering::SeqCst);
    }

    /// Make reads of `item` fail (or succeed again) while every other call,
    /// the probe included, keeps answering: a keychain that times out on
    /// some items only.
    pub fn fail_get_of(&self, item: &str, fail: bool) {
        let mut f = self.failing_gets.lock().expect("memory keyring poisoned");
        if fail {
            f.insert(item.to_string());
        } else {
            f.remove(item);
        }
    }

    /// Make `item` permanently unreadable, like duplicate Secret Service
    /// items: reads fail with a permanent error until the item is set or
    /// deleted (which, like the OS backend, clears the duplicates).
    pub fn break_item(&self, item: &str) {
        self.broken
            .lock()
            .expect("memory keyring poisoned")
            .insert(item.to_string());
    }

    /// Snapshot of the stored items.
    pub fn items(&self) -> HashMap<String, String> {
        self.items.lock().expect("memory keyring poisoned").clone()
    }

    fn check(&self) -> Result<(), SecretError> {
        if self.unavailable.load(std::sync::atomic::Ordering::SeqCst) {
            Err(SecretError::new("no Secret Service on this test host"))
        } else {
            Ok(())
        }
    }
}

impl SecretBackend for MemoryKeyring {
    fn name(&self) -> &'static str {
        "in-memory test keyring"
    }
    fn get(&self, item: &str) -> Result<Option<String>, SecretError> {
        self.check()?;
        if self
            .failing_gets
            .lock()
            .expect("memory keyring poisoned")
            .contains(item)
        {
            return Err(SecretError::new(format!("reading {item} timed out")));
        }
        if self
            .broken
            .lock()
            .expect("memory keyring poisoned")
            .contains(item)
        {
            return Err(SecretError::permanent(format!("{item} is ambiguous")));
        }
        Ok(self
            .items
            .lock()
            .expect("memory keyring poisoned")
            .get(item)
            .cloned())
    }
    fn get_all(&self, item: &str) -> Vec<String> {
        if self.check().is_err() {
            return Vec::new();
        }
        self.items
            .lock()
            .expect("memory keyring poisoned")
            .get(item)
            .cloned()
            .into_iter()
            .collect()
    }
    fn set(&self, item: &str, value: &str) -> Result<(), SecretError> {
        self.check()?;
        self.broken
            .lock()
            .expect("memory keyring poisoned")
            .remove(item);
        self.items
            .lock()
            .expect("memory keyring poisoned")
            .insert(item.to_string(), value.to_string());
        Ok(())
    }
    fn delete(&self, item: &str) -> Result<(), SecretError> {
        self.check()?;
        self.broken
            .lock()
            .expect("memory keyring poisoned")
            .remove(item);
        self.items
            .lock()
            .expect("memory keyring poisoned")
            .remove(item);
        Ok(())
    }
}

type Overrides = Mutex<HashMap<PathBuf, Arc<dyn SecretBackend>>>;

fn overrides() -> &'static Overrides {
    static O: OnceLock<Overrides> = OnceLock::new();
    O.get_or_init(Default::default)
}

/// Use `backend` for the install whose config directory is `config_dir`
/// (tests: each test's temp dir gets its own keychain, and the real one is
/// never touched).
pub fn use_backend_for(config_dir: &Path, backend: Arc<dyn SecretBackend>) {
    overrides()
        .lock()
        .expect("keyring overrides poisoned")
        .insert(config_dir.to_path_buf(), backend);
}

/// The keychain for this install.
pub fn backend_for(paths: &Paths) -> Arc<dyn SecretBackend> {
    if let Some(b) = overrides()
        .lock()
        .expect("keyring overrides poisoned")
        .get(&paths.config_dir)
    {
        return b.clone();
    }
    // Unit tests never reach the developer's real keychain.
    if cfg!(test) || std::env::var(KEYRING_ENV).is_ok_and(|v| v.eq_ignore_ascii_case("off")) {
        return Arc::new(Disabled);
    }
    Arc::new(OsKeyring::for_config_dir(&paths.config_dir))
}

/// Which keychain items the command holding a [`ForgetUnreadable`] owns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ForgetScope {
    /// Every item: a full `pidash auth logout`.
    All,
    /// Only these items. Broken items outside the list are kept as they
    /// are (still listed, never deleted), so signing in or out of one
    /// workspace or the engine never drops another credential's item.
    Items(Vec<String>),
}

impl ForgetScope {
    /// The items of workspace `slug`: its own item, and the default item
    /// when `slug` is the default workspace.
    pub fn workspace(slug: &str, is_default: bool) -> Vec<String> {
        let mut items = vec![format!("{ITEM_WORKSPACE_PREFIX}{slug}")];
        if is_default {
            items.push(ITEM_DEFAULT_MACHINE_TOKEN.to_string());
        }
        items
    }

    fn covers(&self, item: &str) -> bool {
        match self {
            ForgetScope::All => true,
            ForgetScope::Items(items) => items.iter().any(|i| i == item),
        }
    }
}

type ForgetRegistry = Mutex<HashMap<PathBuf, Vec<(u64, ForgetScope)>>>;

fn forgetting() -> &'static ForgetRegistry {
    static F: OnceLock<ForgetRegistry> = OnceLock::new();
    F.get_or_init(Default::default)
}

/// While held, config writes of the install at `paths` may forget keychain
/// items the keychain can never return ([`SecretError::permanent`]) that
/// fall in `scope`: they are dropped from the file and deleted from the
/// keychain (which also removes duplicates). Broken items outside `scope`
/// are kept as they are, so the write goes ahead without touching them.
/// Held by `pidash auth login` and `pidash auth logout`, the way out for
/// such an item; every other write keeps refusing. Items that are only
/// unreadable for now (a locked keychain) are never forgotten.
#[must_use]
pub struct ForgetUnreadable(PathBuf, u64);

pub fn forget_unreadable(paths: &Paths, scope: ForgetScope) -> ForgetUnreadable {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let key = paths.config_dir.clone();
    forgetting()
        .lock()
        .expect("forget registry poisoned")
        .entry(key.clone())
        .or_default()
        .push((id, scope));
    ForgetUnreadable(key, id)
}

impl ForgetUnreadable {
    /// Widen this guard to `items` too (a command that learns which
    /// workspace it signs out only after it read the config).
    pub fn add(&self, items: Vec<String>) {
        let mut f = forgetting().lock().expect("forget registry poisoned");
        if let Some((_, scope)) = f
            .get_mut(&self.0)
            .and_then(|v| v.iter_mut().find(|(id, _)| *id == self.1))
            && let ForgetScope::Items(mine) = scope
        {
            mine.extend(items);
        }
    }
}

impl Drop for ForgetUnreadable {
    fn drop(&mut self) {
        let mut f = forgetting().lock().expect("forget registry poisoned");
        if let Some(v) = f.get_mut(&self.0) {
            v.retain(|(id, _)| *id != self.1);
            if v.is_empty() {
                f.remove(&self.0);
            }
        }
    }
}

/// The scopes held for the install at `paths`; `None` when no sign-in or
/// sign-out is running.
fn forget_scopes(paths: &Paths) -> Option<Vec<ForgetScope>> {
    forgetting()
        .lock()
        .expect("forget registry poisoned")
        .get(&paths.config_dir)
        .map(|v| v.iter().map(|(_, s)| s.clone()).collect())
}

/// Every value the keychain still holds for the broken items of `cfg` that
/// `scope` covers, read one duplicate at a time. A sign-out revokes these
/// tokens on the server before it forgets the items, so an item that could
/// not be read never leaves a live token behind.
pub fn recover_broken_values(paths: &Paths, cfg: &Config, scope: &ForgetScope) -> Vec<String> {
    if cfg.auth.broken_keyring_items.is_empty() {
        return Vec::new();
    }
    let backend = backend_for(paths);
    let mut out: Vec<String> = Vec::new();
    for item in cfg
        .auth
        .broken_keyring_items
        .iter()
        .filter(|i| scope.covers(i))
    {
        for v in backend.get_all(item) {
            if !out.contains(&v) {
                out.push(v);
            }
        }
    }
    out
}

/// Every secret in `cfg`, as `(item, value)`.
fn collect(cfg: &Config) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let Some(cli) = cfg.cli.as_ref() else {
        return out;
    };
    if let Some(t) = cli.token.as_deref().filter(|t| !t.is_empty()) {
        out.push((ITEM_DEFAULT_MACHINE_TOKEN.to_string(), t.to_string()));
    }
    for w in &cli.workspaces {
        if !w.token.is_empty() && !w.slug.is_empty() {
            out.push((
                format!("{ITEM_WORKSPACE_PREFIX}{}", w.slug),
                w.token.clone(),
            ));
        }
    }
    if let Some(ec) = cli
        .engine_credential
        .as_ref()
        .filter(|c| !c.token.is_empty())
    {
        out.push((ITEM_ENGINE_CREDENTIAL.to_string(), ec.token.clone()));
    }
    out
}

/// Take every secret out of `cfg` (the copy that is written to the file).
fn blank(cfg: &mut Config) {
    if let Some(cli) = cfg.cli.as_mut() {
        if cli.token.as_deref().is_some_and(|t| !t.is_empty()) {
            cli.token = None;
        }
        for w in &mut cli.workspaces {
            w.token.clear();
        }
        if let Some(ec) = cli.engine_credential.as_mut() {
            ec.token.clear();
        }
    }
}

/// Put `value` back where `item` belongs in `cfg`.
fn assign(cfg: &mut Config, item: &str, value: String) {
    let cli = cfg.cli.get_or_insert_with(Default::default);
    if item == ITEM_DEFAULT_MACHINE_TOKEN {
        cli.token = Some(value);
    } else if item == ITEM_ENGINE_CREDENTIAL {
        cli.engine_credential
            .get_or_insert_with(OpenDashAgentCredential::default)
            .token = value;
    } else if let Some(slug) = item.strip_prefix(ITEM_WORKSPACE_PREFIX) {
        match cli.workspaces.iter_mut().find(|w| w.slug == slug) {
            Some(w) => w.token = value,
            None => cli.workspaces.push(WorkspaceCredential {
                slug: slug.to_string(),
                token: value,
            }),
        }
    }
}

/// The keychain items [`hydrate`] could not read.
#[derive(Debug, Clone, thiserror::Error, PartialEq, Eq)]
#[error("{} of {total} keychain item(s) could not be read ({}): {first}", unread.len(), unread.join(", "))]
pub struct PartialRead {
    /// Items whose read failed; their secrets are missing from the config.
    pub unread: Vec<String>,
    /// How many items the file says the keychain holds.
    pub total: usize,
    /// The first error, for the message.
    pub first: SecretError,
}

/// Fill the secrets of a freshly parsed `cfg` in from the keychain, when the
/// file says they are there. Every item is tried, so one item that does not
/// answer does not hide the others. Items that could not be read are left
/// empty (the daemon then runs without them) and recorded in
/// `cfg.auth.unread_keyring_items`, which makes [`plan_write`] refuse to
/// write this config: it would otherwise drop or delete them.
pub fn hydrate(paths: &Paths, cfg: &mut Config) -> Result<(), PartialRead> {
    cfg.auth.unread_keyring_items.clear();
    cfg.auth.broken_keyring_items.clear();
    if !cfg.auth.secrets_in_keyring() {
        return Ok(());
    }
    let backend = backend_for(paths);
    let items = cfg.auth.keyring_items.clone();
    let mut unread = Vec::new();
    let mut broken = Vec::new();
    let mut first = None;
    for item in &items {
        match backend.get(item) {
            Ok(Some(value)) => assign(cfg, item, value),
            Ok(None) => {}
            Err(e) => {
                unread.push(item.clone());
                if e.permanent {
                    broken.push(item.clone());
                }
                first.get_or_insert(e);
            }
        }
    }
    match first {
        None => Ok(()),
        Some(first) => {
            cfg.auth.unread_keyring_items = unread.clone();
            cfg.auth.broken_keyring_items = broken;
            Err(PartialRead {
                unread,
                total: items.len(),
                first,
            })
        }
    }
}

/// What [`super::file::write_config`] writes, and what to clean up after.
pub struct WritePlan {
    /// The config to serialise: secrets blanked when they are in the
    /// keychain, and `[auth]` describing where they are.
    pub config: Config,
    /// Keychain items to delete once the file is written.
    pub delete_after: Vec<String>,
}

/// Decide where `cfg`'s secrets go and store them there.
///
/// `on_disk` is the `[auth]` table of the file being replaced (the truth
/// about where the secrets are now). `migrate` is set by a sign-in: under
/// `auto` it moves plaintext tokens into a keychain that answers.
pub fn plan_write(
    paths: &Paths,
    cfg: &Config,
    on_disk: &AuthSection,
    migrate: bool,
) -> anyhow::Result<WritePlan> {
    let mode = cfg.auth.credentials_store;
    let now_in_keyring = on_disk.secrets_in_keyring();
    let secrets = collect(cfg);
    let backend = backend_for(paths);
    let needs_keyring = now_in_keyring
        || mode == CredentialsStoreMode::Keyring
        || (mode == CredentialsStoreMode::Auto && migrate && !secrets.is_empty());
    let keyring_ok = if needs_keyring {
        backend.probe()
    } else {
        Err(SecretError::new("not probed"))
    };
    if now_in_keyring && let Err(e) = &keyring_ok {
        // The secrets are in a keychain that no longer answers: they were
        // not loaded, so writing the file now would replace them with
        // nothing.
        anyhow::bail!(
            "the credentials are stored in the {} and it is not answering ({e}); \
             unlock it (or sign in to the desktop session) and try again",
            backend.name()
        );
    }
    let waiting: Vec<&String> = cfg
        .auth
        .unread_keyring_items
        .iter()
        .filter(|i| !cfg.auth.broken_keyring_items.contains(i))
        .collect();
    if now_in_keyring && !waiting.is_empty() {
        // Some secrets were not read when this config was loaded (a locked
        // keychain, a prompt nobody answered). Writing it would store only
        // the ones that were read and delete the rest.
        anyhow::bail!(
            "the {} did not return every Open Dash credential when the config was loaded \
             (unread: {}); unlock it (or sign in to the desktop session) and try again",
            backend.name(),
            cfg.auth.unread_keyring_items.join(", ")
        );
    }
    let scopes = forget_scopes(paths);
    if now_in_keyring && !cfg.auth.broken_keyring_items.is_empty() && scopes.is_none() {
        // The keychain answers but can never return these items (duplicate
        // items, a value that is not text). Waiting does not help; signing
        // in or out again replaces or forgets them.
        anyhow::bail!(
            "the {} holds Open Dash credential(s) it cannot return ({}): duplicate or \
             damaged items. Run `opendash auth logout` (add --local-only if the server \
             is unreachable) or `opendash auth login` to forget and replace them, or \
             remove the duplicates with your keychain tool",
            backend.name(),
            cfg.auth.broken_keyring_items.join(", ")
        );
    }
    // Under a sign-in or sign-out: a broken item is forgotten when the
    // command owns it (its scope) or this write stores a new value for it
    // (the set replaces the duplicates). Any other broken item belongs to
    // another credential and is kept exactly as it is.
    let secret_items: Vec<&str> = secrets.iter().map(|(i, _)| i.as_str()).collect();
    let kept_broken: Vec<String> = if now_in_keyring {
        cfg.auth
            .broken_keyring_items
            .iter()
            .filter(|i| !secret_items.contains(&i.as_str()))
            .filter(|i| {
                !scopes
                    .as_deref()
                    .unwrap_or_default()
                    .iter()
                    .any(|s| s.covers(i))
            })
            .cloned()
            .collect()
    } else {
        Vec::new()
    };
    let forgotten: Vec<&String> = cfg
        .auth
        .broken_keyring_items
        .iter()
        .filter(|i| now_in_keyring && !kept_broken.contains(i))
        .collect();
    if !forgotten.is_empty() {
        tracing::warn!(
            items = %forgotten.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", "),
            "forgetting keychain items that cannot be read back"
        );
    }
    let to_keyring = match mode {
        CredentialsStoreMode::File => false,
        CredentialsStoreMode::Keyring => {
            if let Err(e) = &keyring_ok {
                anyhow::bail!(
                    "[auth] credentials_store = \"keyring\" but the {} is not available ({e}); \
                     set credentials_store = \"auto\" or \"file\" to use config.toml",
                    backend.name()
                );
            }
            true
        }
        CredentialsStoreMode::Auto => (now_in_keyring || migrate) && keyring_ok.is_ok(),
    };
    if !to_keyring && !kept_broken.is_empty() {
        // Moving the secrets to the file would have to drop these items,
        // which belong to credentials this command does not own.
        anyhow::bail!(
            "the {} holds Open Dash credential(s) it cannot return ({}); sign them out \
             (`opendash auth logout`) before moving the credentials to config.toml",
            backend.name(),
            kept_broken.join(", ")
        );
    }

    let mut out = cfg.clone();
    if to_keyring {
        let mut items = Vec::with_capacity(secrets.len());
        for (item, value) in &secrets {
            backend
                .set(item, value)
                .map_err(|e| anyhow::anyhow!("storing {item} in the {}: {e}", backend.name()))?;
            items.push(item.clone());
        }
        // Broken items of other credentials stay listed, so the next load
        // still reports them and nothing deletes them.
        items.extend(kept_broken.iter().cloned());
        items.sort();
        items.dedup();
        let delete_after = on_disk
            .keyring_items
            .iter()
            .filter(|i| !items.contains(i))
            .cloned()
            .collect();
        blank(&mut out);
        out.auth.secrets_in = (!items.is_empty()).then(|| SECRETS_IN_KEYRING.to_string());
        out.auth.keyring_items = items;
        Ok(WritePlan {
            config: out,
            delete_after,
        })
    } else {
        out.auth.secrets_in = None;
        out.auth.keyring_items.clear();
        let delete_after = if now_in_keyring {
            on_disk.keyring_items.clone()
        } else {
            Vec::new()
        };
        Ok(WritePlan {
            config: out,
            delete_after,
        })
    }
}

/// Delete the keychain items a write left behind. Best-effort.
pub fn finish_write(paths: &Paths, plan: &WritePlan) {
    if plan.delete_after.is_empty() {
        return;
    }
    let backend = backend_for(paths);
    for item in &plan.delete_after {
        if let Err(e) = backend.delete(item) {
            tracing::warn!(item, "deleting a stale keychain item failed: {e}");
        }
    }
}

/// What `pidash doctor` reports about the credential store.
pub struct StoreReport {
    pub ok: bool,
    pub detail: String,
}

/// Which store holds the credentials of `cfg`, and whether that matches
/// `[auth] credentials_store`.
pub fn describe(paths: &Paths, cfg: &Config) -> StoreReport {
    let mode = cfg.auth.credentials_store;
    let backend = backend_for(paths);
    if cfg.auth.secrets_in_keyring() {
        if !cfg.auth.broken_keyring_items.is_empty()
            && cfg.auth.broken_keyring_items.len() == cfg.auth.unread_keyring_items.len()
        {
            return StoreReport {
                ok: false,
                detail: format!(
                    "credentials_store = {}: in the {}, which holds {} item(s) it cannot \
                     return ({}: duplicate or damaged); config writes are refused. Run \
                     `opendash auth logout` or `opendash auth login` to forget and replace them, \
                     or remove the duplicates with your keychain tool",
                    mode.as_str(),
                    backend.name(),
                    cfg.auth.broken_keyring_items.len(),
                    cfg.auth.broken_keyring_items.join(", ")
                ),
            };
        }
        if !cfg.auth.unread_keyring_items.is_empty() {
            return StoreReport {
                ok: false,
                detail: format!(
                    "credentials_store = {}: in the {}, which did not return {} of {} item(s) \
                     ({}); config writes are refused until it does",
                    mode.as_str(),
                    backend.name(),
                    cfg.auth.unread_keyring_items.len(),
                    cfg.auth.keyring_items.len(),
                    cfg.auth.unread_keyring_items.join(", ")
                ),
            };
        }
        return match backend.probe() {
            Ok(()) => StoreReport {
                ok: true,
                detail: format!(
                    "credentials_store = {}: in the {} ({} item(s))",
                    mode.as_str(),
                    backend.name(),
                    cfg.auth.keyring_items.len()
                ),
            },
            Err(e) => StoreReport {
                ok: false,
                detail: format!(
                    "credentials_store = {}: in the {}, which is not answering ({e})",
                    mode.as_str(),
                    backend.name()
                ),
            },
        };
    }
    let file = paths.config_path().display().to_string();
    match mode {
        CredentialsStoreMode::File => StoreReport {
            ok: true,
            detail: format!("credentials_store = file: in {file} (0600)"),
        },
        CredentialsStoreMode::Keyring => StoreReport {
            ok: collect(cfg).is_empty(),
            detail: match backend.probe() {
                Ok(()) => format!(
                    "credentials_store = keyring: the {} answers; credentials move there at the next `opendash auth login`",
                    backend.name()
                ),
                Err(e) => format!(
                    "credentials_store = keyring but the {} is not available ({e})",
                    backend.name()
                ),
            },
        },
        CredentialsStoreMode::Auto => match backend.probe() {
            Ok(()) => StoreReport {
                ok: true,
                detail: format!(
                    "credentials_store = auto: in {file} (0600); the {} answers, so the next \
                     `opendash auth login` moves them there",
                    backend.name()
                ),
            },
            Err(e) => StoreReport {
                ok: true,
                detail: format!(
                    "credentials_store = auto: in {file} (0600) — fallback, no keychain answered ({e})"
                ),
            },
        },
    }
}

/// Short name of where the secrets of `cfg` are: `"keychain"` or `"file"`.
pub fn location(cfg: &Config) -> &'static str {
    if cfg.auth.secrets_in_keyring() {
        "keychain"
    } else {
        "file"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::file::{
        load_config, migrate_credentials_store, mutate_config, write_config,
    };
    use crate::config::schema::{CliSection, DaemonConfig};

    fn paths(root: &Path) -> Paths {
        Paths {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
            runtime_dir: root.join("runtime"),
            machine_context_dir: root.join("config"),
        }
    }

    fn signed_in(mode: CredentialsStoreMode) -> Config {
        Config {
            version: 2,
            daemon: DaemonConfig {
                cloud_url: "https://cloud.example".into(),
                ..DaemonConfig::default()
            },
            runners: vec![],
            cli: Some(CliSection {
                token: Some("mt_acme".into()),
                workspace_slug: Some("acme".into()),
                workspaces: vec![WorkspaceCredential {
                    slug: "beta".into(),
                    token: "mt_beta".into(),
                }],
                engine_credential: Some(OpenDashAgentCredential {
                    token: "ec_secret".into(),
                    expires_at: Some(chrono::Utc::now() + chrono::Duration::days(14)),
                }),
                ..Default::default()
            }),
            engine: Default::default(),
            auth: AuthSection {
                credentials_store: mode,
                ..Default::default()
            },
            auth_event: None,
        }
    }

    fn file_text(p: &Paths) -> String {
        std::fs::read_to_string(p.config_path()).unwrap()
    }

    fn setup(
        mode: CredentialsStoreMode,
        keyring: Arc<MemoryKeyring>,
    ) -> (tempfile::TempDir, Paths) {
        let tmp = tempfile::tempdir().unwrap();
        let p = paths(tmp.path());
        use_backend_for(&p.config_dir, keyring);
        write_config(&p, &signed_in(mode)).unwrap();
        (tmp, p)
    }

    type Tokens = (Option<String>, Option<String>, Option<String>);

    fn tokens(cfg: &Config) -> Tokens {
        let cli = cfg.cli.clone().unwrap();
        (
            cli.token,
            cli.workspaces.first().map(|w| w.token.clone()),
            cli.engine_credential.map(|c| c.token),
        )
    }

    #[test]
    fn file_mode_keeps_the_tokens_in_the_0600_file() {
        let keyring = MemoryKeyring::new();
        let (_tmp, p) = setup(CredentialsStoreMode::File, keyring.clone());
        migrate_credentials_store(&p).unwrap();
        assert!(file_text(&p).contains("ec_secret"));
        assert!(
            keyring.items().is_empty(),
            "file mode never uses the keychain"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(p.config_path())
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[test]
    fn auto_moves_plaintext_into_the_keychain_at_the_next_sign_in_only() {
        let keyring = MemoryKeyring::new();
        let (_tmp, p) = setup(CredentialsStoreMode::Auto, keyring.clone());
        // An ordinary write (e.g. `runner add`) does not migrate.
        mutate_config(&p, |_| Ok(())).unwrap();
        assert!(file_text(&p).contains("mt_acme"));
        assert!(keyring.items().is_empty());

        // The next sign-in does.
        let (_, location) = migrate_credentials_store(&p).unwrap();
        assert_eq!(location, "keychain");
        let text = file_text(&p);
        for secret in ["mt_acme", "mt_beta", "ec_secret"] {
            assert!(!text.contains(secret), "{secret} left in the file:\n{text}");
        }
        assert!(text.contains("expires_at"), "non-secret fields stay");
        assert!(text.contains("slug = \"beta\""));
        let items = keyring.items();
        assert_eq!(
            items.get(ITEM_DEFAULT_MACHINE_TOKEN).map(String::as_str),
            Some("mt_acme")
        );
        assert_eq!(
            items.get("machine-token:beta").map(String::as_str),
            Some("mt_beta")
        );
        assert_eq!(
            items.get(ITEM_ENGINE_CREDENTIAL).map(String::as_str),
            Some("ec_secret")
        );

        // Every reader sees the tokens as before.
        let cfg = load_config(&p).unwrap();
        assert_eq!(
            tokens(&cfg),
            (
                Some("mt_acme".into()),
                Some("mt_beta".into()),
                Some("ec_secret".into())
            )
        );
        assert_eq!(
            cfg.cli.as_ref().unwrap().token_for_workspace(Some("beta")),
            Some("mt_beta")
        );

        // Later ordinary writes keep them in the keychain, and a signed-out
        // workspace's item is deleted.
        mutate_config(&p, |cfg| {
            cfg.cli.as_mut().unwrap().remove_workspace_token("beta");
            Ok(())
        })
        .unwrap();
        assert!(!file_text(&p).contains("mt_acme"));
        assert!(!keyring.items().contains_key("machine-token:beta"));
        assert!(keyring.items().contains_key(ITEM_DEFAULT_MACHINE_TOKEN));
    }

    #[test]
    fn auto_falls_back_cleanly_to_the_file_without_a_keychain() {
        // A headless Linux server: no Secret Service.
        let keyring = MemoryKeyring::unavailable();
        let (_tmp, p) = setup(CredentialsStoreMode::Auto, keyring);
        let (_, location) = migrate_credentials_store(&p).unwrap();
        assert_eq!(location, "file");
        assert!(file_text(&p).contains("ec_secret"));
        let cfg = load_config(&p).unwrap();
        assert_eq!(tokens(&cfg).0.as_deref(), Some("mt_acme"));
        let report = describe(&p, &cfg);
        assert!(report.ok);
        assert!(report.detail.contains("fallback"), "{}", report.detail);
    }

    #[test]
    fn keyring_mode_refuses_to_fall_back() {
        let tmp = tempfile::tempdir().unwrap();
        let p = paths(tmp.path());
        use_backend_for(&p.config_dir, MemoryKeyring::unavailable());
        let err = write_config(&p, &signed_in(CredentialsStoreMode::Keyring)).unwrap_err();
        assert!(
            err.to_string().contains("credentials_store = \"keyring\""),
            "{err}"
        );
        assert!(!p.config_path().exists(), "nothing written in plaintext");

        // With a keychain, `keyring` stores there on any write.
        let tmp = tempfile::tempdir().unwrap();
        let p = paths(tmp.path());
        let keyring = MemoryKeyring::new();
        use_backend_for(&p.config_dir, keyring.clone());
        write_config(&p, &signed_in(CredentialsStoreMode::Keyring)).unwrap();
        assert!(!file_text(&p).contains("ec_secret"));
        assert_eq!(keyring.items().len(), 3);
        assert!(
            describe(&p, &load_config(&p).unwrap())
                .detail
                .contains("in the in-memory test keyring")
        );
    }

    #[test]
    fn a_keychain_that_stops_answering_is_never_overwritten_with_blanks() {
        let keyring = MemoryKeyring::new();
        let (_tmp, p) = setup(CredentialsStoreMode::Auto, keyring.clone());
        migrate_credentials_store(&p).unwrap();
        keyring.set_available(false);
        // Loading continues, signed out.
        let cfg = load_config(&p).unwrap();
        assert_eq!(tokens(&cfg).0, None);
        // Writing refuses rather than dropping the secrets.
        let err = mutate_config(&p, |_| Ok(())).unwrap_err();
        assert!(format!("{err:#}").contains("not answering"), "{err:#}");
        keyring.set_available(true);
        assert_eq!(
            tokens(&load_config(&p).unwrap()).2.as_deref(),
            Some("ec_secret")
        );
    }

    #[test]
    fn a_keychain_that_answers_some_reads_only_is_never_partly_overwritten() {
        let keyring = MemoryKeyring::new();
        let (_tmp, p) = setup(CredentialsStoreMode::Auto, keyring.clone());
        migrate_credentials_store(&p).unwrap();
        let before = keyring.items();
        assert_eq!(before.len(), 3);
        // The probe and the other items answer; the engine credential does not.
        keyring.fail_get_of(ITEM_ENGINE_CREDENTIAL, true);
        assert!(keyring.probe().is_ok());
        let cfg = load_config(&p).unwrap();
        assert_eq!(
            tokens(&cfg),
            (
                Some("mt_acme".into()),
                Some("mt_beta".into()),
                Some(String::new())
            ),
        );
        assert_eq!(cfg.auth.unread_keyring_items, vec![ITEM_ENGINE_CREDENTIAL]);
        let report = describe(&p, &cfg);
        assert!(!report.ok);
        assert!(
            report.detail.contains("did not return 1 of 3"),
            "{}",
            report.detail
        );
        // Every kind of write is refused.
        let err = mutate_config(&p, |_| Ok(())).unwrap_err();
        assert!(
            format!("{err:#}").contains("did not return every"),
            "{err:#}"
        );
        let err = write_config(&p, &cfg).unwrap_err();
        assert!(
            format!("{err:#}").contains(ITEM_ENGINE_CREDENTIAL),
            "{err:#}"
        );
        let err = migrate_credentials_store(&p).unwrap_err();
        assert!(
            format!("{err:#}").contains("did not return every"),
            "{err:#}"
        );
        // Nothing was deleted or changed, and the file still says keyring.
        assert_eq!(keyring.items(), before);
        assert!(file_text(&p).contains("secrets_in = \"keyring\""));
        // Once the keychain answers again, everything is back.
        keyring.fail_get_of(ITEM_ENGINE_CREDENTIAL, false);
        let cfg = load_config(&p).unwrap();
        assert!(cfg.auth.unread_keyring_items.is_empty());
        assert_eq!(tokens(&cfg).2.as_deref(), Some("ec_secret"));
        mutate_config(&p, |_| Ok(())).unwrap();
        assert_eq!(keyring.items(), before);
    }

    #[test]
    fn an_item_that_can_never_be_read_is_forgotten_only_by_sign_in_or_out() {
        let keyring = MemoryKeyring::new();
        let (_tmp, p) = setup(CredentialsStoreMode::Auto, keyring.clone());
        migrate_credentials_store(&p).unwrap();
        keyring.break_item(ITEM_ENGINE_CREDENTIAL);
        let cfg = load_config(&p).unwrap();
        assert_eq!(cfg.auth.broken_keyring_items, vec![ITEM_ENGINE_CREDENTIAL]);
        let report = describe(&p, &cfg);
        assert!(!report.ok);
        assert!(
            report.detail.contains("opendash auth logout"),
            "{}",
            report.detail
        );
        // An ordinary write is refused and names the way out.
        let err = mutate_config(&p, |_| Ok(())).unwrap_err();
        let msg = format!("{err:#}");
        assert!(
            msg.contains("cannot return") && msg.contains("opendash auth login"),
            "{msg}"
        );
        assert!(file_text(&p).contains(ITEM_ENGINE_CREDENTIAL));

        // An item that is only locked is never forgotten, even by logout.
        let other = format!("{ITEM_WORKSPACE_PREFIX}beta");
        keyring.fail_get_of(&other, true);
        {
            let _forget = forget_unreadable(&p, ForgetScope::All);
            let err = mutate_config(&p, |_| Ok(())).unwrap_err();
            assert!(
                format!("{err:#}").contains("did not return every"),
                "{err:#}"
            );
        }
        keyring.fail_get_of(&other, false);

        // Under sign-in/out the broken item is dropped and deleted; the
        // others stay in the keychain.
        {
            let _forget = forget_unreadable(&p, ForgetScope::All);
            mutate_config(&p, |_| Ok(())).unwrap();
        }
        let after = load_config(&p).unwrap();
        assert!(after.auth.unread_keyring_items.is_empty());
        assert!(
            !after
                .auth
                .keyring_items
                .iter()
                .any(|i| i == ITEM_ENGINE_CREDENTIAL)
        );
        assert!(!keyring.items().contains_key(ITEM_ENGINE_CREDENTIAL));
        assert_eq!(tokens(&after).0.as_deref(), Some("mt_acme"));
        // And ordinary writes work again.
        mutate_config(&p, |_| Ok(())).unwrap();
    }

    #[test]
    fn a_scoped_sign_out_never_forgets_another_credentials_broken_item() {
        let keyring = MemoryKeyring::new();
        let (_tmp, p) = setup(CredentialsStoreMode::Auto, keyring.clone());
        migrate_credentials_store(&p).unwrap();
        let beta = format!("{ITEM_WORKSPACE_PREFIX}beta");
        keyring.break_item(&beta);
        // A scoped sign-out: forgets the engine credential only.
        {
            let _forget =
                forget_unreadable(&p, ForgetScope::Items(vec![ITEM_ENGINE_CREDENTIAL.into()]));
            mutate_config(&p, |cfg| {
                cfg.cli.as_mut().unwrap().engine_credential = None;
                Ok(())
            })
            .unwrap();
        }
        assert!(!keyring.items().contains_key(ITEM_ENGINE_CREDENTIAL));
        // beta's item is still listed and still in the keychain.
        assert!(keyring.items().contains_key(&beta));
        let after = load_config(&p).unwrap();
        assert_eq!(after.auth.broken_keyring_items, vec![beta.clone()]);
        assert_eq!(tokens(&after).0.as_deref(), Some("mt_acme"));
        // So ordinary writes are still refused until beta is dealt with.
        assert!(mutate_config(&p, |_| Ok(())).is_err());

        // Moving to the file would drop beta's item: refused.
        {
            let _forget = forget_unreadable(&p, ForgetScope::Items(Vec::new()));
            let err = mutate_config(&p, |cfg| {
                cfg.auth.credentials_store = CredentialsStoreMode::File;
                Ok(())
            })
            .unwrap_err();
            assert!(format!("{err:#}").contains(&beta), "{err:#}");
        }

        // A sign-out of beta reads its token for the revoke, then forgets it.
        let cfg = load_config(&p).unwrap();
        let scope = ForgetScope::Items(ForgetScope::workspace("beta", false));
        assert_eq!(recover_broken_values(&p, &cfg, &scope), vec!["mt_beta"]);
        assert!(
            recover_broken_values(
                &p,
                &cfg,
                &ForgetScope::Items(vec![ITEM_ENGINE_CREDENTIAL.into()])
            )
            .is_empty()
        );
        {
            let _forget = forget_unreadable(&p, scope);
            mutate_config(&p, |cfg| {
                cfg.cli.as_mut().unwrap().remove_workspace_token("beta");
                Ok(())
            })
            .unwrap();
        }
        assert!(!keyring.items().contains_key(&beta));
        let after = load_config(&p).unwrap();
        assert!(after.auth.broken_keyring_items.is_empty());
        mutate_config(&p, |_| Ok(())).unwrap();
    }

    #[test]
    fn switching_to_file_moves_the_secrets_back_and_clears_the_keychain() {
        let keyring = MemoryKeyring::new();
        let (_tmp, p) = setup(CredentialsStoreMode::Auto, keyring.clone());
        migrate_credentials_store(&p).unwrap();
        mutate_config(&p, |cfg| {
            cfg.auth.credentials_store = CredentialsStoreMode::File;
            Ok(())
        })
        .unwrap();
        assert!(file_text(&p).contains("ec_secret"));
        assert!(keyring.items().is_empty());
        assert_eq!(location(&load_config(&p).unwrap()), "file");
    }

    #[test]
    fn keychain_off_reports_unavailable() {
        assert!(Disabled.probe().is_err());
    }

    /// Round trip through the real OS keychain. Ignored by default (CI has
    /// none, and tests must not write to a developer's keychain); run with
    /// `cargo test os_keychain_round_trip -- --ignored` on a desktop
    /// session. Cleans up after itself.
    #[test]
    #[ignore]
    fn os_keychain_round_trip() {
        let backend = OsKeyring {
            scope: format!("pidash-test-{}", uuid::Uuid::new_v4()),
            legacy_scope: None,
        };
        backend
            .probe()
            .expect("no OS keychain answers on this host");
        assert_eq!(backend.get("item").unwrap(), None);
        backend.set("item", "secret-value").unwrap();
        assert_eq!(
            backend.get("item").unwrap().as_deref(),
            Some("secret-value")
        );
        backend.delete("item").unwrap();
        assert_eq!(backend.get("item").unwrap(), None);
        backend.delete("item").unwrap();
    }

    /// An item stored by a version from before the rename (old service
    /// name, old config folder as scope) is found, moved to the current
    /// location, and gone from the old one. Real keychain; ignored like
    /// [`os_keychain_round_trip`].
    #[test]
    #[ignore]
    fn os_keychain_moves_a_legacy_item() {
        let id = uuid::Uuid::new_v4();
        let backend = OsKeyring {
            scope: format!("opendash-test-{id}"),
            legacy_scope: Some(format!("pidash-test-{id}")),
        };
        backend
            .probe()
            .expect("no OS keychain answers on this host");
        let old_user = format!("item@pidash-test-{id}");
        let old = keyring::Entry::new(LEGACY_KEYRING_SERVICE, &old_user).unwrap();
        old.set_password("legacy-secret").unwrap();

        // Any command: found, and left where it is.
        assert_eq!(
            backend.get("item").unwrap().as_deref(),
            Some("legacy-secret")
        );
        assert_eq!(old.get_password().unwrap(), "legacy-secret");

        // The daemon: found and copied; the old item stays for an older
        // binary still running.
        move_legacy_items_on_read();
        assert_eq!(
            backend.get("item").unwrap().as_deref(),
            Some("legacy-secret")
        );
        assert_eq!(old.get_password().unwrap(), "legacy-secret");
        let current = keyring::Entry::new(KEYRING_SERVICE, &backend.user("item")).unwrap();
        assert_eq!(current.get_password().unwrap(), "legacy-secret");

        backend.delete("item").unwrap();
        assert_eq!(backend.get("item").unwrap(), None);
    }

    #[test]
    fn the_two_default_config_folders_are_one_keychain_scope() {
        use std::path::Path;
        let new = Path::new("/home/u/.config/opendash");
        let legacy = Path::new("/home/u/.config/pidash");
        let defaults = Some((new, legacy));
        // Either default folder: stored under the Open Dash one, the
        // legacy one also read.
        for dir in [new, legacy] {
            assert_eq!(
                scopes_for(dir, defaults),
                (
                    "/home/u/.config/opendash".to_owned(),
                    Some("/home/u/.config/pidash".to_owned())
                )
            );
        }
        // An install with its own folder keeps its own scope.
        assert_eq!(
            scopes_for(Path::new("/opt/app/config"), defaults),
            ("/opt/app/config".to_owned(), None)
        );
        assert_eq!(
            scopes_for(legacy, None),
            ("/home/u/.config/pidash".to_owned(), None)
        );

        let backend = OsKeyring {
            scope: "new".to_owned(),
            legacy_scope: Some("old".to_owned()),
        };
        assert_eq!(
            backend.locations(PROBE_ITEM),
            vec![("opendash", "probe@new".to_owned())]
        );
        assert_eq!(
            backend.locations("item"),
            vec![
                ("opendash", "item@new".to_owned()),
                ("opendash", "item@old".to_owned()),
                ("pidash", "item@new".to_owned()),
                ("pidash", "item@old".to_owned()),
            ]
        );
    }
}

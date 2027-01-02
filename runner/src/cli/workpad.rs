// Copyright (c) 2023-present AI Republic, Inc. and contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.

//! `pidash workpad …` subcommands.
//!
//! The workpad is the shared memory of the agent runs on one issue (In
//! Progress, review and test; `.ai_design/unified_workpad/design.md`). It used
//! to live in a dedicated `## Agent Workpad` IssueComment; with the comment
//! thread now reserved for human ↔ agent conversation, the workpad is a
//! plain markdown field on the issue itself and these commands are the
//! agent's read/write channel.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use clap::{Args, Subcommand};
use serde_json::json;
use sha2::{Digest, Sha256};

use crate::api_client::{
    ApiClient, CliEnv, CliError, EXIT_INVALID, EXIT_SERVER, EXIT_UNKNOWN, report_error,
};
use crate::util::work_folder;

use super::resolve::resolve_issue;
use super::state::ISSUE_ENV;

#[derive(Debug, Args)]
pub struct WorkpadArgs {
    #[command(subcommand)]
    pub command: WorkpadCommand,
}

#[derive(Debug, Subcommand)]
pub enum WorkpadCommand {
    /// Fetch the agent workpad for a work item.
    ///
    /// Defaults the work-item identifier to `OPENDASH_ISSUE_IDENTIFIER` when
    /// omitted, so the agent can call `pidash workpad get` with no args.
    Get {
        /// Work item identifier, e.g. `ENG-42`. Defaults to
        /// `OPENDASH_ISSUE_IDENTIFIER`.
        identifier: Option<String>,
        /// Write the body to this file (default `.opendash/workpad.md`) and
        /// the hash to its `workpad.sha256` sibling instead of printing
        /// the body, so a refresh does not load the whole workpad into
        /// the agent's context. Prints `{updated_at, body_sha256, path}`.
        /// `--to-file` with no path uses the default.
        #[arg(long = "to-file", value_name = "PATH", num_args = 0..=1, default_missing_value = DEFAULT_BODY_FILE)]
        to_file: Option<PathBuf>,
    },
    /// Overwrite the agent workpad.
    ///
    /// Refuses an empty or whitespace-only body unless `--allow-empty` is
    /// passed, to prevent a failed `workpad get` (e.g. 429) that produced an
    /// empty file from silently wiping the stored workpad. Pass
    /// `--allow-empty` when a clear is intentional.
    ///
    /// Sends the `workpad.sha256` sibling as the `if_body_sha256` guard and
    /// rewrites it from the response; on a 412 the command fails and tells
    /// the agent to run `workpad get --to-file`, re-apply its edit, and
    /// retry. The body file is kept: pass `--remove` for the old delete
    /// behaviour (`--keep` is accepted as a no-op).
    Update {
        /// Work item identifier, e.g. `ENG-42`. Defaults to
        /// `OPENDASH_ISSUE_IDENTIFIER`.
        identifier: Option<String>,
        /// Path to a file containing the workpad body (markdown).
        /// Defaults to `.opendash/workpad.md` (also picking up edits written
        /// to `.pidash/workpad.md` when a mismatched prompt named the legacy
        /// folder).
        #[arg(long = "body-file", value_name = "PATH")]
        body_file: Option<PathBuf>,
        /// Allow an empty or whitespace-only body to clear the workpad.
        /// Without this flag an empty body is rejected so an accidental
        /// empty file cannot wipe the stored workpad.
        #[arg(long = "allow-empty")]
        allow_empty: bool,
        /// Keep the body file after a successful upload instead of deleting it.
        /// Accepted for back-compat; the file is always kept now.
        #[arg(long = "keep")]
        keep: bool,
        /// Delete the body file after a successful upload (the old default).
        #[arg(long = "remove")]
        remove: bool,
    },
}

/// Default body path: the runner materialises the run's workpad snapshot
/// here before the agent launches (NEWPIDASH-320 §6.1, OPENDASH-518).
pub const DEFAULT_BODY_FILE: &str = work_folder::DEFAULT_WORKPAD_FILE;

/// Workpad filename inside the work folder.
pub const WORKPAD_FILE_NAME: &str = "workpad.md";

/// Hash-file name: `workpad update` sends the sibling file's content as
/// the `if_body_sha256` guard and rewrites it from the response;
/// `workpad get --to-file` writes it next to the body.
pub const HASH_FILE_NAME: &str = "workpad.sha256";

pub async fn run(args: WorkpadArgs, paths: &crate::util::paths::Paths) -> i32 {
    let env = match CliEnv::resolve(paths) {
        Ok(e) => e,
        Err(e) => return report_error(&e),
    };
    let client = match ApiClient::new(env) {
        Ok(c) => c,
        Err(e) => return report_error(&CliError::new(EXIT_UNKNOWN, format!("{e}"))),
    };

    let result = match args.command {
        WorkpadCommand::Get {
            identifier,
            to_file,
        } => cmd_get(&client, identifier, to_file).await,
        WorkpadCommand::Update {
            identifier,
            body_file,
            allow_empty,
            keep,
            remove,
        } => cmd_update(&client, identifier, body_file, allow_empty, keep, remove).await,
    };
    match result {
        Ok(()) => 0,
        Err(e) => report_error(&e),
    }
}

/// The hash-file sibling of a body path: `<dir>/workpad.sha256`.
fn hash_path_for(body_file: &Path) -> PathBuf {
    match body_file.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join(HASH_FILE_NAME),
        _ => PathBuf::from(HASH_FILE_NAME),
    }
}

fn read_guard_hash(body_file: &Path) -> Option<String> {
    let text = std::fs::read_to_string(hash_path_for(body_file)).ok()?;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn write_guard_hash(body_file: &Path, hash: &str) -> Result<(), CliError> {
    std::fs::write(hash_path_for(body_file), format!("{hash}\n")).map_err(|e| {
        CliError::new(
            EXIT_UNKNOWN,
            format!(
                "failed writing workpad hash file {}: {e}",
                hash_path_for(body_file).display()
            ),
        )
    })
}

fn sha256_hex(text: &str) -> String {
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn file_mtime(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).ok()?.modified().ok()
}

/// Which workpad file `workpad update` reads, where its guard hash is read
/// from and written to, and whether `.opendash/workpad.md` should be kept in
/// sync after a fallback upload from `.pidash/workpad.md`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ResolvedWorkpad {
    body_file: PathBuf,
    guard_read_anchor: PathBuf,
    guard_write_anchor: Option<PathBuf>,
    sync_primary: Option<PathBuf>,
}

/// Resolve the source file for `workpad update`.
///
/// An explicit `--body-file` is always honoured verbatim. When omitted, the
/// default is `.opendash/workpad.md`, with a mismatch safeguard for prompts
/// from older servers or custom prompt overrides that still name
/// `.pidash/workpad.md`:
///
/// - If `.opendash/workpad.md` is missing and `.pidash/workpad.md` exists,
///   read `.pidash/workpad.md`.
/// - If both exist, prefer `.opendash/workpad.md` whenever it was edited
///   (its content differs from `.opendash/workpad.sha256`). If
///   `.opendash/workpad.md` is untouched since run start / last sync and
///   `.pidash/workpad.md` was written or edited at or after it with different
///   content, upload `.pidash/workpad.md` using `.opendash/workpad.sha256` as
///   the guard so the agent's notes are never silently dropped.
///
/// On the default fallback path, updated guard hashes are written only under
/// `.opendash/` (never mutating `.pidash/`).
fn resolve_workpad_source(
    base_dir: &Path,
    explicit: Option<PathBuf>,
    allow_empty: bool,
) -> ResolvedWorkpad {
    if let Some(path) = explicit {
        return ResolvedWorkpad {
            guard_read_anchor: path.clone(),
            guard_write_anchor: Some(path.clone()),
            body_file: path,
            sync_primary: None,
        };
    }

    let primary = work_folder::work_folder(base_dir).join(WORKPAD_FILE_NAME);
    let legacy = work_folder::legacy_work_folder(base_dir).join(WORKPAD_FILE_NAME);
    let primary_exists = primary.is_file();
    let legacy_exists = legacy.is_file();

    if !primary_exists && legacy_exists {
        let guard_read_anchor = if hash_path_for(&primary).is_file() {
            primary.clone()
        } else {
            legacy.clone()
        };
        let primary_dir_exists = primary.parent().is_some_and(|p| p.is_dir());
        return ResolvedWorkpad {
            body_file: legacy,
            guard_read_anchor,
            guard_write_anchor: primary_dir_exists.then_some(primary.clone()),
            sync_primary: primary_dir_exists.then_some(primary),
        };
    }

    if primary_exists
        && legacy_exists
        && let (Ok(primary_body), Ok(legacy_body)) = (
            std::fs::read_to_string(&primary),
            std::fs::read_to_string(&legacy),
        )
    {
        let primary_guard = read_guard_hash(&primary);
        let primary_edited = primary_guard
            .as_deref()
            .is_some_and(|guard| sha256_hex(&primary_body) != guard);
        let legacy_acceptable = allow_empty || !legacy_body.trim().is_empty();
        let legacy_newer = match (file_mtime(&legacy), file_mtime(&primary)) {
            (Some(leg), Some(pri)) => {
                if primary_guard.is_some() {
                    leg >= pri
                } else {
                    leg > pri
                }
            }
            _ => false,
        };
        if !primary_edited && legacy_acceptable && legacy_newer && legacy_body != primary_body {
            let guard_read_anchor = if primary_guard.is_some() || !hash_path_for(&legacy).is_file()
            {
                primary.clone()
            } else {
                legacy.clone()
            };
            return ResolvedWorkpad {
                body_file: legacy,
                guard_read_anchor,
                guard_write_anchor: Some(primary.clone()),
                sync_primary: Some(primary),
            };
        }
    }

    ResolvedWorkpad {
        guard_read_anchor: primary.clone(),
        guard_write_anchor: Some(primary.clone()),
        body_file: primary,
        sync_primary: None,
    }
}

async fn cmd_get(
    client: &ApiClient,
    identifier: Option<String>,
    to_file: Option<PathBuf>,
) -> Result<(), CliError> {
    cmd_get_in(client, Path::new("."), identifier, to_file).await
}

async fn cmd_get_in(
    client: &ApiClient,
    base_dir: &Path,
    identifier: Option<String>,
    to_file: Option<PathBuf>,
) -> Result<(), CliError> {
    let current_issue = std::env::var(ISSUE_ENV).ok();
    let ident = resolve_identifier(identifier.as_deref(), current_issue.as_deref())?;
    let issue = resolve_issue(client, ident).await?;
    let path = format!(
        "workspaces/{}/projects/{}/work-items/{}/workpad/",
        client.env.workspace_slug, issue.project_id, issue.id
    );
    let resp = client.get(&path).await?;
    let Some(dest) = to_file else {
        println!(
            "{}",
            serde_json::to_string(&resp).expect("serialize JSON value")
        );
        return Ok(());
    };
    let body = resp
        .get("body")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| CliError::new(EXIT_SERVER, "workpad response missing 'body'"))?;
    let hash = resp
        .get("body_sha256")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| {
            CliError::new(
                EXIT_SERVER,
                "workpad response missing 'body_sha256' (old server: needs the new API deploy)",
            )
        })?;
    let is_default_dest = dest == Path::new(DEFAULT_BODY_FILE);
    let dest = if dest.is_relative() && base_dir != Path::new(".") {
        base_dir.join(&dest)
    } else {
        dest
    };
    if is_default_dest {
        work_folder::ensure_work_folder(base_dir).map_err(|e| {
            CliError::new(
                EXIT_UNKNOWN,
                format!(
                    "failed preparing workpad directory {}: {e}",
                    work_folder::work_folder(base_dir).display()
                ),
            )
        })?;
    } else if let Some(parent) = dest.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).map_err(|e| {
            CliError::new(
                EXIT_UNKNOWN,
                format!(
                    "failed creating workpad directory {}: {e}",
                    parent.display()
                ),
            )
        })?;
    }
    std::fs::write(&dest, body).map_err(|e| {
        CliError::new(
            EXIT_UNKNOWN,
            format!("failed writing workpad file {}: {e}", dest.display()),
        )
    })?;
    write_guard_hash(&dest, hash)?;
    let updated_at = resp
        .get("updated_at")
        .cloned()
        .unwrap_or(serde_json::Value::Null);
    println!(
        "{}",
        serde_json::to_string(&json!({
            "updated_at": updated_at,
            "body_sha256": hash,
            "path": dest.display().to_string(),
        }))
        .expect("serialize JSON value")
    );
    Ok(())
}

async fn cmd_update(
    client: &ApiClient,
    identifier: Option<String>,
    body_file: Option<PathBuf>,
    allow_empty: bool,
    keep: bool,
    remove: bool,
) -> Result<(), CliError> {
    cmd_update_in(
        client,
        Path::new("."),
        identifier,
        body_file,
        allow_empty,
        keep,
        remove,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn cmd_update_in(
    client: &ApiClient,
    base_dir: &Path,
    identifier: Option<String>,
    body_file: Option<PathBuf>,
    allow_empty: bool,
    keep: bool,
    remove: bool,
) -> Result<(), CliError> {
    let _ = keep;
    if body_file.is_none()
        && !work_folder::work_folder(base_dir).exists()
        && work_folder::legacy_work_folder(base_dir).is_dir()
    {
        let _ = work_folder::ensure_work_folder(base_dir);
    }
    let resolved = resolve_workpad_source(base_dir, body_file, allow_empty);
    let body = load_workpad_body(&resolved.body_file)?;
    check_workpad_body(&body, allow_empty)?;
    let current_issue = std::env::var(ISSUE_ENV).ok();
    let ident = resolve_identifier(identifier.as_deref(), current_issue.as_deref())?;
    let issue = resolve_issue(client, ident).await?;
    let path = format!(
        "workspaces/{}/projects/{}/work-items/{}/workpad/",
        client.env.workspace_slug, issue.project_id, issue.id
    );
    let mut payload = json!({ "body": body });
    if let Some(guard) = read_guard_hash(&resolved.guard_read_anchor) {
        payload["if_body_sha256"] = json!(guard);
    }
    // Any HTTP/network/validation error propagates here and leaves the body
    // file in place, so the agent can retry without losing its edits.
    let resp = match client.patch(&path, &payload).await {
        Ok(resp) => resp,
        Err(err) if err.status == Some(412) => {
            return Err(CliError::new(
                EXIT_INVALID,
                "workpad changed since you read it: run `pidash workpad get --to-file`, re-apply your edit, and retry",
            )
            .with_detail(err.detail.unwrap_or_default())
            .with_status(412));
        }
        Err(err) => return Err(err),
    };
    // Rewrite the guard from the response when the server reports one, so
    // two consecutive updates succeed without an intervening get.
    let mut wrote_primary_guard = false;
    if let Some(hash) = resp.get("body_sha256").and_then(serde_json::Value::as_str)
        && let Some(anchor) = &resolved.guard_write_anchor
    {
        write_guard_hash(anchor, hash)?;
        wrote_primary_guard = resolved
            .sync_primary
            .as_ref()
            .is_some_and(|primary| anchor == primary);
    }
    // Keep `.opendash/workpad.md` aligned with `.opendash/workpad.sha256`
    // after a mismatch fallback upload from `.pidash/workpad.md`, so a later
    // edit to `.pidash/workpad.md` in the same run is still detected cleanly.
    // Only sync when `.opendash/workpad.sha256` was updated so an unguarded
    // `.opendash/workpad.md` never shadows subsequent `.pidash/workpad.md`
    // edits within the same timestamp tick.
    if let Some(primary) = &resolved.sync_primary
        && !remove
        && wrote_primary_guard
        && let Err(err) = std::fs::write(primary, &body)
    {
        tracing::debug!(path = %primary.display(), error = %err, "could not sync primary workpad snapshot");
    }
    println!(
        "{}",
        serde_json::to_string(&resp).expect("serialize JSON value")
    );
    // Only past this point — a confirmed successful upload — does `--remove`
    // delete the local staging copy (`--keep` is a no-op: the file stays by
    // default). A cleanup failure must not turn a successful upload into a
    // failed command: warn and still exit 0.
    if let Some(warning) = warn_on_cleanup(cleanup_body_file(&resolved.body_file, !remove)) {
        eprintln!("{warning}");
    }
    Ok(())
}

/// What happened to the `--body-file` after a successful upload.
#[derive(Debug)]
enum Cleanup {
    /// Removed the regular file.
    Deleted,
    /// `--keep` was passed; left in place.
    Kept,
    /// Not a regular file we own (stdin `-`, a directory, symlink, missing,
    /// etc.); nothing to delete.
    Skipped,
    /// Removal was attempted on a regular file but failed. Non-fatal.
    Failed(String),
}

/// Decide whether to delete the body file after a successful upload, and do it.
///
/// Deletes **only** a plain regular file at `path`. Skips the stdin sentinel
/// `-`, directories, symlinks, and anything already gone. Never returns an
/// error: a removal failure is reported as [`Cleanup::Failed`] so the caller
/// can warn while still exiting 0.
fn cleanup_body_file(path: &Path, keep: bool) -> Cleanup {
    if keep {
        return Cleanup::Kept;
    }
    if is_stdin(path) {
        return Cleanup::Skipped;
    }
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_file() => match std::fs::remove_file(path) {
            Ok(()) => Cleanup::Deleted,
            Err(e) => Cleanup::Failed(format!(
                "could not delete workpad body file {} after upload: {e}",
                path.display()
            )),
        },
        // Directory, symlink, fifo, or already removed — not ours to delete.
        Ok(_) | Err(_) => Cleanup::Skipped,
    }
}

/// The stdin sentinel some CLIs accept for `--body-file`. We never write it,
/// but guard against ever deleting a file literally named `-` by mistake.
fn is_stdin(path: &Path) -> bool {
    path.as_os_str() == "-"
}

/// Map a cleanup outcome to a stderr warning line, if any. Only
/// [`Cleanup::Failed`] warns; every other outcome is silent and successful.
fn warn_on_cleanup(outcome: Cleanup) -> Option<String> {
    match outcome {
        Cleanup::Failed(msg) => Some(format!("warning: {msg}")),
        Cleanup::Deleted | Cleanup::Kept | Cleanup::Skipped => None,
    }
}

fn resolve_identifier<'a>(
    explicit: Option<&'a str>,
    current_issue: Option<&'a str>,
) -> Result<&'a str, CliError> {
    explicit.or(current_issue).ok_or_else(|| {
        CliError::new(
            EXIT_INVALID,
            "workpad requires an issue identifier or OPENDASH_ISSUE_IDENTIFIER",
        )
    })
}

fn load_workpad_body(path: &Path) -> Result<String, CliError> {
    std::fs::read_to_string(path).map_err(|e| {
        CliError::new(
            EXIT_UNKNOWN,
            format!("failed reading workpad body file {}: {e}", path.display()),
        )
    })
}

/// Refuse an empty or whitespace-only workpad body unless `--allow-empty`.
/// This prevents a failed `workpad get` (e.g. 429) that produced an empty
/// file from silently wiping the stored workpad.
fn check_workpad_body(body: &str, allow_empty: bool) -> Result<(), CliError> {
    if !allow_empty && body.trim().is_empty() {
        return Err(CliError::new(
            EXIT_INVALID,
            "workpad body is empty (empty or whitespace-only); pass --allow-empty to clear intentionally and do not upload an empty file when a get failed (e.g. 429)",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{
        Cleanup, check_workpad_body, cleanup_body_file, load_workpad_body, resolve_identifier,
        warn_on_cleanup,
    };

    #[test]
    fn resolve_prefers_explicit_arg() {
        let target = resolve_identifier(Some("ENG-42"), Some("ENG-7")).expect("target");
        assert_eq!(target, "ENG-42");
    }

    #[test]
    fn resolve_falls_back_to_env() {
        let target = resolve_identifier(None, Some("ENG-7")).expect("target");
        assert_eq!(target, "ENG-7");
    }

    #[test]
    fn resolve_requires_context() {
        let err = resolve_identifier(None, None).expect_err("missing target");
        assert_eq!(
            err.message,
            "workpad requires an issue identifier or OPENDASH_ISSUE_IDENTIFIER"
        );
    }

    #[test]
    fn load_workpad_body_reads_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("pad.md");
        std::fs::write(&path, "## Agent Workpad\n\nphase: implementing\n").expect("write file");

        let body = load_workpad_body(&path).expect("body");
        assert!(body.contains("phase: implementing"));
    }

    #[test]
    fn empty_workpad_body_is_rejected_without_allow_empty() {
        use crate::api_client::EXIT_INVALID;

        for body in ["", "   ", "\n\t \n"] {
            let err = check_workpad_body(body, false).expect_err("empty must be rejected");
            assert_eq!(err.exit_code, EXIT_INVALID);
            assert!(err.message.contains("--allow-empty"));
        }
    }

    #[test]
    fn empty_workpad_body_is_allowed_with_allow_empty() {
        for body in ["", "   ", "\n"] {
            check_workpad_body(body, true).expect("allow-empty passes");
        }
    }

    #[test]
    fn non_empty_workpad_body_passes() {
        check_workpad_body("hello", false).expect("non-empty passes");
        check_workpad_body("  hello  ", false).expect("non-empty with spaces passes");
    }

    // --- cleanup after a successful upload ---------------------------------

    #[test]
    fn cleanup_deletes_regular_file_on_success() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("pad.md");
        std::fs::write(&path, "body").expect("write file");

        let outcome = cleanup_body_file(&path, false);

        assert!(matches!(outcome, Cleanup::Deleted));
        assert!(!path.exists(), "body file must be gone after a success");
        assert!(
            warn_on_cleanup(outcome).is_none(),
            "delete emits no warning"
        );
    }

    #[test]
    fn cleanup_keeps_file_with_keep_flag() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("pad.md");
        std::fs::write(&path, "body").expect("write file");

        let outcome = cleanup_body_file(&path, true);

        assert!(matches!(outcome, Cleanup::Kept));
        assert!(path.exists(), "--keep must leave the body file in place");
        assert!(warn_on_cleanup(outcome).is_none());
    }

    #[test]
    fn cleanup_skips_stdin_sentinel() {
        // A file literally named `-` must never be deleted (stdin sentinel).
        let outcome = cleanup_body_file(Path::new("-"), false);
        assert!(matches!(outcome, Cleanup::Skipped));
    }

    #[test]
    fn cleanup_skips_directory() {
        let dir = tempfile::tempdir().expect("tempdir");
        let outcome = cleanup_body_file(dir.path(), false);
        assert!(matches!(outcome, Cleanup::Skipped));
        assert!(dir.path().exists(), "a directory must not be removed");
    }

    #[test]
    fn cleanup_skips_missing_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let missing = dir.path().join("gone.md");
        let outcome = cleanup_body_file(&missing, false);
        assert!(matches!(outcome, Cleanup::Skipped));
    }

    /// A removal failure must surface as `Failed` (→ a stderr warning) while
    /// leaving the file in place, so a successful upload still exits 0.
    #[cfg(unix)]
    #[test]
    fn cleanup_failure_is_non_fatal_and_keeps_file() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("pad.md");
        std::fs::write(&path, "body").expect("write file");

        // Drop write on the containing directory so `remove_file` is denied.
        let ro = std::fs::Permissions::from_mode(0o555);
        std::fs::set_permissions(dir.path(), ro).expect("chmod ro");

        // Under a euid that bypasses permission checks (e.g. root in CI) the
        // removal would still succeed; probe for that and skip the assertion.
        let probe = std::fs::File::create(dir.path().join(".probe"));
        let enforced = probe.is_err();

        let outcome = cleanup_body_file(&path, false);

        // Restore perms so the tempdir can be cleaned up.
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755))
            .expect("chmod rw");

        if enforced {
            assert!(
                matches!(outcome, Cleanup::Failed(_)),
                "a denied removal must report Failed, got {outcome:?}",
            );
            assert!(path.exists(), "file must survive a failed delete");
            let warning = warn_on_cleanup(outcome).expect("failure warns");
            assert!(warning.starts_with("warning:"));
        }
    }

    /// A server predating the workpad guard answers no `body_sha256`;
    /// `--to-file` must fail loudly pointing at the server deploy (not the
    /// runner) and write nothing, so no unguarded sha file is ever stored.
    #[tokio::test]
    async fn get_to_file_blames_the_server_deploy_when_sha_is_absent() {
        let handler: crate::opendash_agent::test_server::Handler = std::sync::Arc::new(|req| {
            if req.path.ends_with("/work-items/ENG-7/") {
                return (200, r#"{"id":"iid-1","project":"pid-1"}"#.to_string());
            }
            assert!(req.path.contains("/workpad/"), "unexpected {}", req.path);
            (
                200,
                r#"{"body":"hello","updated_at":"2026-01-01T00:00:00Z"}"#.to_string(),
            )
        });
        let server = crate::opendash_agent::test_server::start(handler).await;
        let client = crate::api_client::ApiClient::new(crate::api_client::CliEnv {
            api_url: server.url.clone(),
            workspace_slug: "ws".to_string(),
            token: "tok".to_string(),
            run_id: None,
        })
        .expect("client");
        let dir = tempfile::tempdir().expect("tempdir");
        let dest = dir.path().join("wd.md");
        let err = super::cmd_get(&client, Some("ENG-7".to_string()), Some(dest.clone()))
            .await
            .expect_err("old server must fail --to-file");
        assert!(err.message.contains("new API deploy"), "{}", err.message);
        assert!(!dest.exists(), "no body file may be written on failure");
    }

    /// Mismatch safeguard (OPENDASH-518): a new runner materialises
    /// `.opendash/workpad.md` + `.opendash/workpad.sha256`, but an older
    /// server or customised prompt told the agent to edit `.pidash/workpad.md`.
    /// `workpad update` (with no `--body-file`) must upload the `.pidash/`
    /// edits with the current run's guard hash instead of silently dropping
    /// them, and consecutive edits to `.pidash/workpad.md` must also succeed.
    #[tokio::test]
    async fn update_uploads_legacy_workpad_edits_on_prompt_mismatch() {
        use std::sync::{Arc, Mutex};

        let uploaded: Arc<Mutex<Vec<serde_json::Value>>> = Arc::new(Mutex::new(Vec::new()));
        let uploaded_cb = uploaded.clone();
        let handler: crate::opendash_agent::test_server::Handler = Arc::new(move |req| {
            if req.path.ends_with("/work-items/ENG-7/") {
                return (200, r#"{"id":"iid-1","project":"pid-1"}"#.to_string());
            }
            assert!(req.path.contains("/workpad/"), "unexpected {}", req.path);
            let payload: serde_json::Value = serde_json::from_str(&req.body).expect("json body");
            let body = payload["body"].as_str().unwrap_or_default().to_string();
            let new_sha = super::sha256_hex(&body);
            uploaded_cb.lock().unwrap().push(payload);
            (
                200,
                serde_json::json!({
                    "body": body,
                    "body_sha256": new_sha,
                    "updated_at": "2026-12-29T00:00:00Z"
                })
                .to_string(),
            )
        });
        let server = crate::opendash_agent::test_server::start(handler).await;
        let client = crate::api_client::ApiClient::new(crate::api_client::CliEnv {
            api_url: server.url.clone(),
            workspace_slug: "ws".to_string(),
            token: "tok".to_string(),
            run_id: None,
        })
        .expect("client");

        let dir = tempfile::tempdir().expect("tempdir");
        // Runner materialised the initial snapshot in `.opendash/`.
        let initial = "### Keep in mind\n- initial\n";
        let initial_sha = super::sha256_hex(initial);
        std::fs::create_dir_all(dir.path().join(".opendash")).unwrap();
        std::fs::write(dir.path().join(".opendash/workpad.md"), initial).unwrap();
        std::fs::write(
            dir.path().join(".opendash/workpad.sha256"),
            format!("{initial_sha}\n"),
        )
        .unwrap();

        // Agent followed a `.pidash/` prompt and wrote its notes to
        // `.pidash/workpad.md`.
        let edit_1 = "### Keep in mind\n- agent edit 1\n";
        std::fs::create_dir_all(dir.path().join(".pidash")).unwrap();
        std::fs::write(dir.path().join(".pidash/workpad.md"), edit_1).unwrap();

        super::cmd_update_in(
            &client,
            dir.path(),
            Some("ENG-7".to_string()),
            None,
            false,
            false,
            false,
        )
        .await
        .expect("first mismatch update succeeds");

        // Second edit to `.pidash/workpad.md` in the same run must also upload.
        let edit_2 = "### Keep in mind\n- agent edit 2\n";
        std::fs::write(dir.path().join(".pidash/workpad.md"), edit_2).unwrap();

        super::cmd_update_in(
            &client,
            dir.path(),
            Some("ENG-7".to_string()),
            None,
            false,
            false,
            false,
        )
        .await
        .expect("second mismatch update succeeds");

        let seen = uploaded.lock().unwrap();
        assert_eq!(seen.len(), 2);
        assert_eq!(seen[0]["body"], edit_1);
        assert_eq!(seen[0]["if_body_sha256"], initial_sha);
        assert_eq!(seen[1]["body"], edit_2);
        assert_eq!(seen[1]["if_body_sha256"], super::sha256_hex(edit_1));
    }

    #[test]
    fn resolve_workpad_source_prefers_edited_opendash_over_legacy() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join(".opendash")).unwrap();
        std::fs::create_dir_all(dir.path().join(".pidash")).unwrap();

        let initial_sha = super::sha256_hex("initial");
        std::fs::write(
            dir.path().join(".opendash/workpad.md"),
            "edited-in-opendash",
        )
        .unwrap();
        std::fs::write(
            dir.path().join(".opendash/workpad.sha256"),
            format!("{initial_sha}\n"),
        )
        .unwrap();
        std::fs::write(dir.path().join(".pidash/workpad.md"), "legacy-content").unwrap();

        let resolved = super::resolve_workpad_source(dir.path(), None, false);
        assert_eq!(resolved.body_file, dir.path().join(".opendash/workpad.md"));
        assert!(resolved.sync_primary.is_none());
    }

    #[test]
    fn resolve_workpad_source_uses_legacy_when_opendash_missing() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join(".pidash")).unwrap();
        std::fs::write(dir.path().join(".pidash/workpad.md"), "legacy-only").unwrap();

        let resolved = super::resolve_workpad_source(dir.path(), None, false);
        assert_eq!(resolved.body_file, dir.path().join(".pidash/workpad.md"));
    }

    #[test]
    fn resolve_workpad_source_ignores_older_stale_legacy_file() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join(".pidash")).unwrap();
        let legacy = dir.path().join(".pidash/workpad.md");
        std::fs::write(&legacy, "stale-previous-run").unwrap();
        // Give the legacy file an unambiguously older mtime.
        let past = std::time::SystemTime::now() - std::time::Duration::from_secs(60);
        std::fs::File::options()
            .write(true)
            .open(&legacy)
            .unwrap()
            .set_modified(past)
            .unwrap();

        std::fs::create_dir_all(dir.path().join(".opendash")).unwrap();
        let current = "current-snapshot";
        std::fs::write(dir.path().join(".opendash/workpad.md"), current).unwrap();
        std::fs::write(
            dir.path().join(".opendash/workpad.sha256"),
            format!("{}\n", super::sha256_hex(current)),
        )
        .unwrap();

        let resolved = super::resolve_workpad_source(dir.path(), None, false);
        assert_eq!(resolved.body_file, dir.path().join(".opendash/workpad.md"));
    }

    #[tokio::test]
    async fn get_to_file_default_copies_legacy_folder_first() {
        let handler: crate::opendash_agent::test_server::Handler = std::sync::Arc::new(|req| {
            if req.path.ends_with("/work-items/ENG-7/") {
                return (200, r#"{"id":"iid-1","project":"pid-1"}"#.to_string());
            }
            (
                200,
                r#"{"body":"fresh","body_sha256":"abc123","updated_at":"2026-12-29T00:00:00Z"}"#
                    .to_string(),
            )
        });
        let server = crate::opendash_agent::test_server::start(handler).await;
        let client = crate::api_client::ApiClient::new(crate::api_client::CliEnv {
            api_url: server.url.clone(),
            workspace_slug: "ws".to_string(),
            token: "tok".to_string(),
            run_id: None,
        })
        .expect("client");

        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join(".pidash")).unwrap();
        std::fs::write(dir.path().join(".pidash/keep.txt"), "copied").unwrap();

        super::cmd_get_in(
            &client,
            dir.path(),
            Some("ENG-7".to_string()),
            Some(std::path::PathBuf::from(super::DEFAULT_BODY_FILE)),
        )
        .await
        .expect("get --to-file succeeds");

        assert_eq!(
            std::fs::read_to_string(dir.path().join(".opendash/workpad.md")).unwrap(),
            "fresh"
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join(".opendash/keep.txt")).unwrap(),
            "copied"
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join(".pidash/keep.txt")).unwrap(),
            "copied"
        );
    }

    /// When `.opendash/` exists without a `workpad.md` snapshot (e.g. an older
    /// server that did not attach a snapshot to the assign frame) and the agent
    /// writes consecutive edits to `.pidash/workpad.md`, both updates must
    /// upload cleanly without ever creating or mutating `.pidash/workpad.sha256`.
    #[tokio::test]
    async fn update_fallback_without_initial_snapshot_never_mutates_legacy_and_keeps_subsequent_edits()
     {
        use std::sync::{Arc, Mutex};

        let uploaded: Arc<Mutex<Vec<serde_json::Value>>> = Arc::new(Mutex::new(Vec::new()));
        let uploaded_cb = uploaded.clone();
        let handler: crate::opendash_agent::test_server::Handler = Arc::new(move |req| {
            if req.path.ends_with("/work-items/ENG-7/") {
                return (200, r#"{"id":"iid-1","project":"pid-1"}"#.to_string());
            }
            let payload: serde_json::Value = serde_json::from_str(&req.body).expect("json body");
            let body = payload["body"].as_str().unwrap_or_default().to_string();
            let new_sha = super::sha256_hex(&body);
            uploaded_cb.lock().unwrap().push(payload);
            (
                200,
                serde_json::json!({
                    "body": body,
                    "body_sha256": new_sha,
                    "updated_at": "2026-12-29T00:00:00Z"
                })
                .to_string(),
            )
        });
        let server = crate::opendash_agent::test_server::start(handler).await;
        let client = crate::api_client::ApiClient::new(crate::api_client::CliEnv {
            api_url: server.url.clone(),
            workspace_slug: "ws".to_string(),
            token: "tok".to_string(),
            run_id: None,
        })
        .expect("client");

        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join(".opendash")).unwrap();
        std::fs::create_dir_all(dir.path().join(".pidash")).unwrap();
        std::fs::write(dir.path().join(".pidash/workpad.md"), "edit-1").unwrap();

        super::cmd_update_in(
            &client,
            dir.path(),
            Some("ENG-7".to_string()),
            None,
            false,
            false,
            false,
        )
        .await
        .expect("first update succeeds");

        assert!(
            !dir.path().join(".pidash/workpad.sha256").exists(),
            "legacy .pidash/ must never be mutated with a guard file"
        );
        assert!(dir.path().join(".opendash/workpad.sha256").is_file());

        std::fs::write(dir.path().join(".pidash/workpad.md"), "edit-2").unwrap();
        super::cmd_update_in(
            &client,
            dir.path(),
            Some("ENG-7".to_string()),
            None,
            false,
            false,
            false,
        )
        .await
        .expect("second update succeeds even within the same timestamp tick");

        let seen = uploaded.lock().unwrap();
        assert_eq!(seen.len(), 2);
        assert_eq!(seen[0]["body"], "edit-1");
        assert_eq!(seen[1]["body"], "edit-2");
        assert_eq!(seen[1]["if_body_sha256"], super::sha256_hex("edit-1"));
        assert!(!dir.path().join(".pidash/workpad.sha256").exists());
    }

    /// Older self-hosted server that neither attaches a snapshot nor returns
    /// `body_sha256`: consecutive edits to `.pidash/workpad.md` must still all
    /// upload (no unguarded `.opendash/workpad.md` created to shadow edit 2).
    #[tokio::test]
    async fn update_fallback_without_server_sha_keeps_consecutive_legacy_edits() {
        use std::sync::{Arc, Mutex};

        let uploaded: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let uploaded_cb = uploaded.clone();
        let handler: crate::opendash_agent::test_server::Handler = Arc::new(move |req| {
            if req.path.ends_with("/work-items/ENG-7/") {
                return (200, r#"{"id":"iid-1","project":"pid-1"}"#.to_string());
            }
            let payload: serde_json::Value = serde_json::from_str(&req.body).expect("json body");
            let body = payload["body"].as_str().unwrap_or_default().to_string();
            uploaded_cb.lock().unwrap().push(body.clone());
            (
                200,
                serde_json::json!({
                    "body": body,
                    "updated_at": "2026-12-29T00:00:00Z"
                })
                .to_string(),
            )
        });
        let server = crate::opendash_agent::test_server::start(handler).await;
        let client = crate::api_client::ApiClient::new(crate::api_client::CliEnv {
            api_url: server.url.clone(),
            workspace_slug: "ws".to_string(),
            token: "tok".to_string(),
            run_id: None,
        })
        .expect("client");

        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join(".opendash")).unwrap();
        std::fs::create_dir_all(dir.path().join(".pidash")).unwrap();
        std::fs::write(dir.path().join(".pidash/workpad.md"), "edit-1").unwrap();

        super::cmd_update_in(
            &client,
            dir.path(),
            Some("ENG-7".to_string()),
            None,
            false,
            false,
            false,
        )
        .await
        .expect("first update succeeds");

        std::fs::write(dir.path().join(".pidash/workpad.md"), "edit-2").unwrap();
        super::cmd_update_in(
            &client,
            dir.path(),
            Some("ENG-7".to_string()),
            None,
            false,
            false,
            false,
        )
        .await
        .expect("second update succeeds");

        let seen = uploaded.lock().unwrap();
        assert_eq!(*seen, vec!["edit-1".to_string(), "edit-2".to_string()]);
    }
}

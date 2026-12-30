#![forbid(unsafe_code)]

//! `ops`: Django management-command ports (D-37, PIDASHCONV-74), shared by
//! the OSS and cloud binaries (PIDASHCONV-919).
//!
//! One module per command issue; each issue owns its `mod` line, its enum
//! variants and its match arms below, and nothing else. Groups stay in the
//! order boot, users, repair, instance, prompting so sibling rebases stay
//! mechanical. Subcommand names are the Django command names verbatim so
//! runbooks transfer unchanged.
//!
//! * [`boot`] — the boot + storage commands (PIDASHCONV-806).
//! * [`users`] — the users + membership commands (PIDASHCONV-807).
//! * [`repair`] — the data-repair commands (PIDASHCONV-808).
//! * [`instance`] — the instance lifecycle commands (PIDASHCONV-809).
//! * [`prompting`] — the prompting revalidate command (PIDASHCONV-810;
//!   the legacy `reseed_*_template` commands were removed in NEWPIDASH-404).
//! * [`https_cutover`] — the HTTPS cutover command (PDASHOSS01-402).
//!
//! # Embedding (the cloud binary)
//!
//! The OSS binary holds [`OpsCommand`] directly under its `ops` mode and
//! dispatches with [`run`]. A second binary embeds the same command set
//! plus its own commands by flattening [`OpsCommand`] into its own
//! subcommand enum — no extra nesting level, so `ops <command>` argv,
//! help text and exit codes stay identical — and forwarding the OSS arm
//! to [`run`]:
//!
//! ```rust,ignore
//! #[derive(clap::Subcommand)]
//! enum CloudOps {
//!     #[command(flatten)]
//!     Oss(opendash_ops::OpsCommand),
//!     CloudGrantAdmin(cloud_args::CloudGrantAdminArgs),
//! }
//!
//! async fn run_cloud(command: CloudOps) -> Result<(), Box<dyn std::error::Error>> {
//!     match command {
//!         CloudOps::Oss(oss) => opendash_ops::run(oss).await,
//!         CloudOps::CloudGrantAdmin(args) => cloud_commands::run_grant_admin(args).await,
//!     }
//! }
//! ```
//!
//! The flatten shape is pinned by `extension_flatten_embeds_oss_set`
//! below (parse-level, no I/O): if clap ever stops merging the OSS
//! variants into the embedding enum, that test fails.

pub mod boot;
pub mod https_cutover;
pub mod instance;
pub mod prompting;
pub mod repair;
pub mod users;

use clap::Subcommand;
use opendash_services::ops::storage;
use std::time::Duration;

/// An ops failure: the one-line stderr message for paths where Python
/// raises out of `handle` (traceback, exit 1). The exit code matches
/// Python; the text is a single line instead of a traceback.
#[derive(Debug)]
pub struct OpsFailure(pub String);

impl std::fmt::Display for OpsFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl std::error::Error for OpsFailure {}

/// Instance-group failure shape (PIDASHCONV-809): Django `CommandError`
/// renders as `CommandError: {msg}` on stderr with exit 1 (verified
/// against the 4.2 oracle); anything else that fails (database, broker,
/// SMTP setup) renders as `Error: {msg}` with exit 1 — tracebacks are
/// not portable, so only the exit code is asserted on those paths.
/// (Named `InstanceFailure`, not `OpsFailure`: PIDASHCONV-806 owns the
/// `OpsFailure` struct for the boot/storage runners above.)
#[derive(Debug)]
pub enum InstanceFailure {
    Command(String),
    Fatal(String),
}

impl std::fmt::Display for InstanceFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Command(message) => write!(f, "CommandError: {message}"),
            Self::Fatal(message) => write!(f, "Error: {message}"),
        }
    }
}

/// The stderr bytes for an instance-group failure. Django writes a
/// `CommandError` through `stderr.style_func = style.ERROR`, which is
/// red bold (`termcolors` `ERROR`) only when `supports_color()` (stdout
/// is a tty) and stderr is a tty; the style wraps the message *with* its
/// newline. Everything else prints plain. (`DJANGO_COLORS` palettes are
/// not honored.) This matters for `rotate-setup-proof`, which only runs
/// on a terminal.
pub fn instance_failure_text(error: &InstanceFailure, styled: bool) -> String {
    match error {
        InstanceFailure::Command(_) if styled => format!("\x1b[31;1m{error}\n\x1b[0m"),
        _ => format!("{error}\n"),
    }
}

impl From<opendash_jobs::license::commands::CommandError> for InstanceFailure {
    fn from(error: opendash_jobs::license::commands::CommandError) -> Self {
        Self::Command(error.to_string())
    }
}

/// Connect the primary pool from `DATABASE_URL`, like `serve` (missing
/// or unreachable database is a boot error, never per-command output).
pub async fn connect_primary() -> Result<sqlx::PgPool, InstanceFailure> {
    let db = opendash_db::DbConfig::from_env()
        .map_err(|error| InstanceFailure::Fatal(error.to_string()))?;
    let pools = opendash_db::Pools::connect(&db, None)
        .await
        .map_err(|error| InstanceFailure::Fatal(error.to_string()))?;
    Ok(pools.primary().clone())
}

/// Management commands, grouped by owning issue.
#[derive(Debug, Subcommand)]
#[command(rename_all = "snake_case")]
pub enum OpsCommand {
    // --- boot (PIDASHCONV-806) ---
    // No `about`: Django sets no help text on `wait_for_db`
    // (`db/management/commands/wait_for_db.py` has no `help` attribute),
    // so `--help` shows the command name only. A doc comment here would
    // wrongly become clap's `about`.
    #[command(name = "wait_for_db")]
    WaitForDb,
    /// Wait for database migrations to complete before starting Celery worker/beat.
    #[command(
        name = "wait_for_migrations",
        about = "Wait for database migrations to complete before starting Celery worker/beat"
    )]
    WaitForMigrations,
    /// Check that database migrations are complete; exit 1 when any are pending.
    ///
    /// New-system-only fail-fast gate (NEWPIDASH-378): one read-only probe,
    /// no polling — entrypoints run this under `set -e` so a pending
    /// schema fails startup instead of hanging it.
    #[command(
        name = "check_migrations",
        about = "Check that database migrations are complete; exit 1 when any are pending"
    )]
    CheckMigrations,
    /// Clear Cache before starting the server to remove stale values.
    #[command(
        name = "clear_cache",
        about = "Clear Cache before starting the server to remove stale values"
    )]
    ClearCache(boot::ClearCacheArgs),
    /// Create the default bucket for the instance.
    #[command(
        name = "create_bucket",
        about = "Create the default bucket for the instance"
    )]
    CreateBucket,
    /// Create the default bucket for the instance.
    ///
    /// (The stale copy of create_bucket's help — ported as is from
    /// `update_bucket.py:16`.)
    #[command(
        name = "update_bucket",
        about = "Create the default bucket for the instance"
    )]
    UpdateBucket,
    // --- users (PIDASHCONV-807) ---
    /// Make the user with the given email active.
    ActivateUser(users::ActivateUserArgs),
    /// Reset password of the user with the given email.
    ResetPassword(users::ResetPasswordArgs),
    /// Add a new instance admin.
    CreateInstanceAdmin(users::CreateInstanceAdminArgs),
    /// Add a member to a project. If present in the workspace.
    CreateProjectMember(users::CreateProjectMemberArgs),
    /// Create dump issues, cycles etc. for a project in a given workspace.
    CreateDummyData(users::CreateDummyDataArgs),
    // --- repair (PIDASHCONV-808) ---
    /// Create Description records for existing IssueComment.
    #[command(name = "copy_issue_comment_to_description")]
    CopyIssueCommentToDescription,
    /// Fix duplicate sequences.
    #[command(name = "fix_duplicate_sequences")]
    FixDuplicateSequences(repair::FixArgs),
    /// Creates IssueVersion records for existing Issues in batches.
    #[command(name = "sync_issue_version")]
    SyncIssueVersion,
    /// Creates IssueDescriptionVersion records for existing Issues in batches.
    #[command(name = "sync_issue_description_version")]
    SyncIssueDescriptionVersion,
    /// Updates the slug of a soft-deleted workspace by appending the epoch timestamp.
    #[command(name = "update_deleted_workspace_slug")]
    UpdateDeletedWorkspaceSlug(repair::SlugArgs),
    // --- instance (PIDASHCONV-809) ---
    /// Instance lifecycle: configure, register, pods, mail, dry-run.
    #[command(subcommand)]
    Instance(instance::InstanceCommand),
    // --- prompting (PIDASHCONV-810; reseed commands removed NEWPIDASH-404) ---
    /// Re-validate active prompt-section overrides; flag broken ones.
    #[command(name = "revalidate_section_overrides")]
    RevalidateSectionOverrides(prompting::RevalidateArgs),
    // --- https cutover (PDASHOSS01-402) ---
    /// After switching to HTTPS: end every session, approval and machine credential issued over HTTP.
    #[command(
        name = "https_cutover",
        about = "After switching to HTTPS: end every session, approval and machine credential issued over HTTP."
    )]
    HttpsCutover(https_cutover::HttpsCutoverArgs),
}

/// Print one stdout line (Django's `self.stdout.write` appends `\n`).
fn emit(line: &str) {
    println!("{line}");
}

async fn run_create_bucket() -> Result<(), OpsFailure> {
    let env = storage::S3Env::from_env();
    let mut out = emit;
    // Setup failures land in the outer `except Exception` arm (stdout,
    // exit 0); only the symbolic-code `ValueError` escapes.
    let target = match storage::resolve_create_target(&env) {
        Ok(target) => target,
        // The client-build `ValueError` precedes the `Checking bucket...`
        // print (`create_bucket.py:20-30`), so it stands alone ...
        Err(error @ storage::S3SetupError::InvalidEndpoint(_)) => {
            out(&format!("An error occurred: {error}"));
            return Ok(());
        }
        // ... while the `None`-bucket `TypeError` arises at the
        // `head_bucket` call, after `Checking bucket...` prints (:30-32).
        Err(error @ storage::S3SetupError::BucketNone) => {
            out(storage::CHECKING_BUCKET);
            out(&format!("An error occurred: {error}"));
            return Ok(());
        }
    };
    let ops = storage::ReqwestS3::new(&target);
    storage::run_create_bucket(&ops, &target.bucket, &mut out)
        .await
        .map_err(|error| OpsFailure(error.to_string()))
}

async fn run_update_bucket() -> Result<(), OpsFailure> {
    let env = storage::S3Env::from_env();
    let mut out = emit;
    let target = match storage::resolve_update_target(&env) {
        Ok(storage::UpdateSetup::Ready(target)) => target,
        Ok(storage::UpdateSetup::MissingBucket) => {
            out(storage::PLEASE_SET_BUCKET);
            return Ok(());
        }
        // `get_s3_client()` at `update_bucket.py:138` is outside any
        // `try`: the client-build `ValueError` escapes `handle`
        // (traceback, exit 1).
        Err(error) => return Err(OpsFailure(error.to_string())),
    };
    let ops = storage::ReqwestS3::new(&target);
    storage::run_update_bucket(
        &ops,
        &target.bucket,
        &|path, content| std::fs::write(path, content),
        &mut out,
    )
    .await
    .map_err(|error| OpsFailure(error.to_string()))
}

/// Production poll sleeps, matching the Python `time.sleep` calls.
pub const WAIT_FOR_DB_SLEEP: Duration = Duration::from_secs(1);
pub const WAIT_FOR_MIGRATIONS_SLEEP: Duration = Duration::from_secs(10);

/// Render a boot-group failure exactly (one stderr line, exit 1):
/// the shared `Mode::Ops` dispatch belongs to the sibling groups, so the
/// boot group exits from inside its arms (like the repair group does).
fn boot_exit(error: OpsFailure) -> Box<dyn std::error::Error> {
    use std::io::Write;
    let _ = std::io::stdout().flush();
    eprintln!("{error}");
    std::process::exit(1);
}

/// Run one `ops` subcommand.
///
/// The groups keep their own failure conventions: boot, users and
/// repair runners print Django's exact bytes and exit 1 from inside the
/// group runner; instance failures render as `CommandError: …` /
/// `Error: …` on stderr with exit 1 from inside the arm; prompting
/// runners return `Err` (a boot/DB failure `main` renders as a CLI boot
/// error, exit 1 — there is no Django-oracle shape for failures, only
/// for the documented matrices). Users runners need exit codes and
/// injected stdio, so they dispatch through [`run_users`], which exits
/// from inside on failure (the repair precedent) and returns `Ok` on
/// success. Success prints Django's lines to stdout and returns `Ok`
/// (exit 0).
pub async fn run(command: OpsCommand) -> Result<(), Box<dyn std::error::Error>> {
    match command {
        // --- boot (PIDASHCONV-806) ---
        OpsCommand::WaitForDb => boot::run_wait_for_db().await.map_err(boot_exit),
        OpsCommand::WaitForMigrations => boot::run_wait_for_migrations().await.map_err(boot_exit),
        OpsCommand::CheckMigrations => boot::run_check_migrations().await.map_err(boot_exit),
        OpsCommand::ClearCache(args) => boot::run_clear_cache(args.key.as_deref())
            .await
            .map_err(boot_exit),
        OpsCommand::CreateBucket => run_create_bucket().await.map_err(boot_exit),
        OpsCommand::UpdateBucket => run_update_bucket().await.map_err(boot_exit),
        // --- users (PIDASHCONV-807) ---
        users_command @ (OpsCommand::ActivateUser(_)
        | OpsCommand::ResetPassword(_)
        | OpsCommand::CreateInstanceAdmin(_)
        | OpsCommand::CreateProjectMember(_)
        | OpsCommand::CreateDummyData(_)) => run_users(users_command).await,
        // --- repair (PIDASHCONV-808) ---
        OpsCommand::CopyIssueCommentToDescription => {
            repair::run_copy().await;
            Ok(())
        }
        OpsCommand::FixDuplicateSequences(args) => {
            repair::run_fix(args).await;
            Ok(())
        }
        OpsCommand::SyncIssueVersion => {
            repair::run_sync_version().await;
            Ok(())
        }
        OpsCommand::SyncIssueDescriptionVersion => {
            repair::run_sync_description_version().await;
            Ok(())
        }
        OpsCommand::UpdateDeletedWorkspaceSlug(args) => {
            repair::run_slug(args).await;
            Ok(())
        }
        // --- instance (PIDASHCONV-809) ---
        OpsCommand::Instance(cmd) => {
            instance::run(cmd).await.unwrap_or_else(|error| {
                use std::io::IsTerminal as _;
                let styled = std::io::stdout().is_terminal() && std::io::stderr().is_terminal();
                eprint!("{}", instance_failure_text(&error, styled));
                std::process::exit(1);
            });
            Ok(())
        }
        // --- prompting (PIDASHCONV-810; reseed removed NEWPIDASH-404) ---
        OpsCommand::RevalidateSectionOverrides(args) => prompting::run_revalidate(args).await,
        // --- https cutover (PDASHOSS01-402): `CommandError` shape, like instance ---
        OpsCommand::HttpsCutover(args) => {
            https_cutover::run(args).await.unwrap_or_else(|error| {
                eprintln!("{error}");
                std::process::exit(1);
            });
            Ok(())
        }
    }
}

/// Standard IO for one users-command run: prompts and results flow
/// through these so unit tests can drive the commands with in-memory
/// buffers. The binary passes the locked stdio handles.
pub struct OpsIo<'a> {
    pub stdin: &'a mut dyn std::io::BufRead,
    pub stdout: &'a mut dyn std::io::Write,
    pub stderr: &'a mut dyn std::io::Write,
    /// Whether stdin is a controlling terminal. CPython's `getpass`
    /// only opens `/dev/tty` and suppresses echo when this is true;
    /// otherwise it takes `fallback_getpass`. Unit tests drive
    /// in-memory buffers and pass `false`.
    pub stdin_is_terminal: bool,
}

/// Users subgroup entry (PIDASHCONV-807). Connects from the
/// environment (boot failures print Django's `CommandError` shape and
/// exit 1), wires the locked stdio handles, and dispatches to the
/// `users::run_*` runners, which return the process exit code.
/// Nonzero codes exit from inside (the repair precedent); success
/// returns `Ok`. Output stays byte-exact: nothing on this path
/// emits tracing events (the ops contract suite pins the exact
/// bytes).
async fn run_users(command: OpsCommand) -> Result<(), Box<dyn std::error::Error>> {
    let db = match opendash_db::DbConfig::from_env() {
        Ok(db) => db,
        Err(error) => {
            eprintln!("CommandError: {error}");
            std::process::exit(1);
        }
    };
    let pools = match opendash_db::Pools::connect(&db, None).await {
        Ok(pools) => pools,
        Err(error) => {
            eprintln!("CommandError: {error}");
            std::process::exit(1);
        }
    };
    let stdin = std::io::stdin();
    let stdin_is_terminal = {
        use std::io::IsTerminal;
        stdin.is_terminal()
    };
    let mut stdin = stdin.lock();
    let stdout = std::io::stdout();
    let mut stdout = stdout.lock();
    let stderr = std::io::stderr();
    let mut stderr = stderr.lock();
    let mut io = OpsIo {
        stdin: &mut stdin,
        stdout: &mut stdout,
        stderr: &mut stderr,
        stdin_is_terminal,
    };
    let code = match command {
        OpsCommand::ActivateUser(args) => {
            users::run_activate_user(pools.primary(), &args, &mut io).await
        }
        OpsCommand::ResetPassword(args) => {
            users::run_reset_password(pools.primary(), &args, &mut io).await
        }
        OpsCommand::CreateInstanceAdmin(args) => {
            users::run_create_instance_admin(pools.primary(), &args, &mut io).await
        }
        OpsCommand::CreateProjectMember(args) => {
            users::run_create_project_member(pools.primary(), &args, &mut io).await
        }
        OpsCommand::CreateDummyData(args) => {
            users::run_create_dummy_data(pools.primary(), &args, &mut io).await
        }
        _ => unreachable!("run_users only receives users commands"),
    };
    match code {
        Ok(0) => Ok(()),
        Ok(code) => std::process::exit(code),
        Err(error) => error.exit(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::{Args, Parser, Subcommand};

    #[test]
    fn instance_failure_text_matches_django_styling() {
        let command = InstanceFailure::Command("Setup is already complete.".to_owned());
        // `style.ERROR` (red bold) wraps the message and its newline.
        assert_eq!(
            instance_failure_text(&command, true),
            "\x1b[31;1mCommandError: Setup is already complete.\n\x1b[0m"
        );
        assert_eq!(
            instance_failure_text(&command, false),
            "CommandError: Setup is already complete.\n"
        );
        // Non-CommandError failures are never styled.
        let fatal = InstanceFailure::Fatal("boom".to_owned());
        assert_eq!(instance_failure_text(&fatal, true), "Error: boom\n");
    }

    /// Stand-in for a cloud command (`cloud_grant_admin` arrives with
    /// C-01): proves the embedding enum carries its own variants
    /// alongside the flattened OSS set.
    #[derive(Debug, Args)]
    struct ProbeCloudArgs {
        /// Admin email.
        email: String,
    }

    /// The cloud embedding shape from the crate docs: the OSS set merges
    /// in with no extra nesting level.
    #[derive(Debug, Parser)]
    struct ProbeCloudCli {
        #[command(subcommand)]
        command: ProbeCloudOps,
    }

    #[derive(Debug, Subcommand)]
    enum ProbeCloudOps {
        #[command(flatten)]
        Oss(OpsCommand),
        #[command(name = "cloud_grant_admin")]
        CloudGrantAdmin(ProbeCloudArgs),
    }

    /// A second binary embeds the OSS command set by flattening
    /// [`OpsCommand`] — OSS argv parses to the `Oss` arm with no extra
    /// level, cloud argv to the cloud arm, and the `Oss` arm forwards to
    /// [`run`]. Parse-level only: the forwarded future is built, never
    /// polled, so the test performs no I/O.
    #[test]
    fn extension_flatten_embeds_oss_set() {
        // One command per group parses flat, exactly like `pidash-api ops`.
        let oss_argv: &[&[&str]] = &[
            &["cloud", "wait_for_db"],
            &["cloud", "activate_user", "a@b.com"],
            &["cloud", "fix_duplicate_sequences", "FX-7"],
            &["cloud", "instance", "configure-instance"],
            &["cloud", "revalidate_section_overrides"],
        ];
        for argv in oss_argv {
            match ProbeCloudCli::try_parse_from(*argv)
                .expect("oss argv parses")
                .command
            {
                ProbeCloudOps::Oss(oss) => {
                    // Async fns are lazy: building the future proves the
                    // `run(oss).await` forward compiles; dropping it
                    // unpolled runs nothing.
                    let _forward = run(oss);
                }
                ProbeCloudOps::CloudGrantAdmin(_) => panic!("{argv:?} took the cloud arm"),
            }
        }
        match ProbeCloudCli::try_parse_from(["cloud", "cloud_grant_admin", "a@b.com"])
            .expect("cloud argv parses")
            .command
        {
            ProbeCloudOps::CloudGrantAdmin(args) => assert_eq!(args.email, "a@b.com"),
            ProbeCloudOps::Oss(_) => panic!("cloud argv took the oss arm"),
        }
        // The OSS set contributes no `oss` nesting level.
        assert!(ProbeCloudCli::try_parse_from(["cloud", "oss", "wait_for_db"]).is_err());
    }
}

use anyhow::Result;
use clap::{CommandFactory, Parser, Subcommand};

mod agent_install;
mod ai;
pub mod auth;
mod comment;
pub mod config_cmd;
pub mod connect;
pub mod context;
pub mod docs;
pub mod doctor;
mod install;
pub mod issue;
pub mod managed;
pub mod opendash_agent_cmd;
// `pub` so the CLI contract tests can drive the label subcommands directly.
pub mod label;
// `pub` so the CLI contract tests can drive `member list` directly.
pub mod member;
// `pub` so the CLI contract tests can drive the page subcommands directly.
pub mod page;
pub mod pr_ready;
mod project;
mod recheck;
mod reconnect;
mod remove;
pub mod resolve;
mod restart;
mod run;
pub mod run_cmd;
// `runner` is `pub` so the TUI can call its library functions
// (`add`, `remove`) directly without going through clap.
pub mod runner;
pub mod runner_ops;
mod scheduler;
mod start;
pub mod state;
mod status;
mod stop;
mod tui;
mod uninstall;
pub mod update;
mod workpad;
mod workspace;

/// Re-exported for integration tests that want to exercise the daemon-entry
/// error paths without routing through clap.
pub use run::Args as RunArgs;

/// Whether a top-level `pidash` subcommand may run inside an agent run
/// (NEWPIDASH-320 §6.5). Agent commands are the run's own tools (issue,
/// comment, workpad, …); everything that manages the runner, its service
/// or the operator's login is refused in-run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandClass {
    Agent,
    Operator,
}

use CommandClass::{Agent, Operator};

/// Every top-level subcommand and its class, keyed by the clap command
/// name. The single source of truth for the in-run refusal and the
/// filtered `--help`. `command_name`'s exhaustive match fails to compile
/// on a new variant, and `every_subcommand_is_classified` fails on a
/// name missing here.
const COMMAND_CLASSES: &[(&str, CommandClass)] = &[
    ("login", Operator),
    ("auth", Operator),
    ("connect", Operator),
    ("config", Operator),
    ("runner", Operator),
    ("project", Agent),
    ("context", Agent),
    ("install", Operator),
    ("uninstall", Operator),
    ("start", Operator),
    ("stop", Operator),
    ("restart", Operator),
    ("reconnect", Operator),
    ("recheck", Operator),
    ("status", Operator),
    ("tui", Operator),
    ("doctor", Operator),
    ("update", Operator),
    ("engine", Operator),
    ("remove", Operator),
    ("ai", Operator),
    ("issue", Agent),
    ("label", Agent),
    ("member", Agent),
    ("comment", Agent),
    ("page", Agent),
    ("state", Agent),
    ("scheduler", Agent),
    ("workpad", Agent),
    ("workspace", Operator),
    ("run", Agent),
    ("docs", Agent),
    ("__run", Operator),
    ("__managed", Operator),
    // The Open Dash Agent's own model-token helper (`__engine model-token`,
    // set as the provider auth command in its Codex config). The engine is
    // the agent of an engine run, so it calls this with `OPENDASH_RUN_ID` set:
    // refusing it fails every engine run on its first model call. Hidden
    // from help by clap, so allowing it adds nothing to the agent's list.
    ("__engine", Agent),
];

/// The clap command name for a parsed subcommand. Exhaustive on purpose:
/// adding a variant without a name here is a compile error, which forces
/// the author to also pick its [`CommandClass`] in [`COMMAND_CLASSES`].
fn command_name(cmd: &Command) -> &'static str {
    match cmd {
        Command::Login(_) => "login",
        Command::Auth(_) => "auth",
        Command::Connect(_) => "connect",
        Command::Config(_) => "config",
        Command::Runner(_) => "runner",
        Command::Project(_) => "project",
        Command::Context(_) => "context",
        Command::Install(_) => "install",
        Command::Uninstall(_) => "uninstall",
        Command::Start(_) => "start",
        Command::Stop(_) => "stop",
        Command::Restart(_) => "restart",
        Command::Reconnect(_) => "reconnect",
        Command::Recheck(_) => "recheck",
        Command::Status(_) => "status",
        Command::Tui(_) => "tui",
        Command::Doctor(_) => "doctor",
        Command::Update(_) => "update",
        Command::Engine(_) => "engine",
        Command::Remove(_) => "remove",
        Command::Ai(_) => "ai",
        Command::Issue(_) => "issue",
        Command::Docs(_) => "docs",
        Command::Label(_) => "label",
        Command::Member(_) => "member",
        Command::Comment(_) => "comment",
        Command::Page(_) => "page",
        Command::State(_) => "state",
        Command::Scheduler(_) => "scheduler",
        Command::Workpad(_) => "workpad",
        Command::Workspace(_) => "workspace",
        Command::RunCmd(_) => "run",
        Command::Run(_) => "__run",
        Command::Managed(_) => "__managed",
        Command::EngineHelper(_) => "__engine",
    }
}

/// The class of a parsed subcommand, or `None` when its name is missing
/// from [`COMMAND_CLASSES`] (a bug the classification test catches).
pub fn classify_command(cmd: &Command) -> Option<CommandClass> {
    classify_name(command_name(cmd))
}

/// The class for a clap command name, or `None` when unclassified.
/// Table lookup, so tests can pin every pinned name without building
/// arg structs.
pub fn classify_name(name: &str) -> Option<CommandClass> {
    COMMAND_CLASSES
        .iter()
        .find(|(entry, _)| *entry == name)
        .map(|(_, class)| *class)
}

/// Error JSON printed when an operator command is refused inside a run.
pub const OPERATOR_REFUSED_ERROR: &str =
    r#"{"error": "operator command not available inside an agent run"}"#;

/// Whether this process runs inside an agent run: the daemon exports
/// `OPENDASH_RUN_ID` on every agent process (see `util::shell::RunEnv`).
/// Chat sessions never set it.
pub fn in_agent_run() -> bool {
    std::env::var_os(crate::api_client::RUN_ID_ENV).is_some_and(|v| !v.is_empty())
}

/// Operator bypass for genuine debugging inside a shell that inherited
/// the run variable (NEWPIDASH-320 §6.5).
pub fn operator_bypassed() -> bool {
    std::env::var_os("OPENDASH_ALLOW_OPERATOR").is_some_and(|v| v == "1")
}

/// The refusal for an operator subcommand named on the command line,
/// checked before clap parsing (NEWPIDASH-320 §6.5). Clap validates
/// required flags first, so a refusal inside `run()` would come back as
/// a usage error instead of the refusal JSON for commands like
/// `pidash runner add` (whose `--project` is required). Help and version
/// requests are exempt: reading help is never an operation.
pub fn early_operator_refusal(argv: &[String]) -> Option<&'static str> {
    let run_id = std::env::var(crate::api_client::RUN_ID_ENV).ok();
    early_refusal_for(argv, run_id.as_deref(), operator_bypassed())
}

/// Pure core of [`early_operator_refusal`] for unit tests.
fn early_refusal_for(argv: &[String], run_id: Option<&str>, bypass: bool) -> Option<&'static str> {
    if run_id.is_none_or(|id| id.is_empty()) || bypass {
        return None;
    }
    if argv.iter().any(|arg| {
        arg == "-h" || arg == "--help" || arg == "-V" || arg == "--version" || arg == "help"
    }) {
        return None;
    }
    // Skip the binary name plus global flags and their values; the first
    // remaining positional is the subcommand.
    let mut args = argv.iter().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--config-dir" || arg == "--data-dir" || arg == "--log" {
            args.next();
            continue;
        }
        if arg.starts_with('-') {
            continue;
        }
        if classify_name(arg) == Some(Operator) {
            return Some(OPERATOR_REFUSED_ERROR);
        }
        return None;
    }
    None
}

/// The refusal for `cmd` inside an agent run, if it is refused: operator
/// commands exit non-zero with [`OPERATOR_REFUSED_ERROR`] unless the
/// bypass is set. Pure over its inputs so the rule is unit-testable.
pub fn refusal_for(
    class: Option<CommandClass>,
    run_id: Option<&str>,
    bypass: bool,
) -> Option<&'static str> {
    if run_id.is_some_and(|id| !id.is_empty()) && !bypass && class == Some(Operator) {
        Some(OPERATOR_REFUSED_ERROR)
    } else {
        None
    }
}

/// The notice printed when a person types `pidash`: the command is now
/// `opendash` (`pidash` keeps working for compatibility; design C1/C11).
pub const PIDASH_DEPRECATION_NOTICE: &str = "warning: `pidash` is now `opendash`. Please use the \
`opendash` command instead; `pidash` is deprecated and kept only for compatibility. \
(Set OPENDASH_NO_DEPRECATION_WARNING=1 to hide this.)";

/// Whether an `opendash` command (a real file from rev 5 on, an alias on
/// 0.1.38–0.1.40) sits beside this binary, so the notice
/// names a command that exists.
pub fn opendash_alias_installed() -> bool {
    use crate::util::self_exe::{alias_bin_name, self_exe};
    self_exe().with_file_name(alias_bin_name()).exists()
}

/// Hidden commands services and the desktop app start; never warned.
const INTERNAL_COMMANDS: [&str; 3] = ["__run", "__managed", "connect"];

/// Whether to print [`PIDASH_DEPRECATION_NOTICE`]. Only for a person at a
/// terminal who typed `pidash` and has `opendash` available: never for
/// `opendash`, internal commands, agent runs (`OPENDASH_RUN_ID`, whose
/// prompts use `pidash` by design), output piped to a script or service
/// log, when the alias is not installed beside this binary, or when
/// `OPENDASH_NO_DEPRECATION_WARNING` is set.
pub fn should_warn_pidash_deprecated(
    invoked: &str,
    argv: &[String],
    stderr_is_terminal: bool,
    alias_installed: bool,
    env: &dyn Fn(&str) -> Option<String>,
) -> bool {
    let set = |key: &str| env(key).is_some_and(|v| !v.trim().is_empty());
    let name = invoked.to_ascii_lowercase();
    let name = name.strip_suffix(".exe").unwrap_or(&name);
    name == "pidash"
        && stderr_is_terminal
        && alias_installed
        && !set("OPENDASH_RUN_ID")
        && !set("OPENDASH_NO_DEPRECATION_WARNING")
        && !argv
            .get(1)
            .is_some_and(|cmd| INTERNAL_COMMANDS.contains(&cmd.as_str()))
}

/// Whether this invocation should render the filtered top-level help
/// (NEWPIDASH-320 §6.5): inside an agent run, `pidash --help`, `pidash -h`
/// and the equivalent `opendash help` list only agent commands. Pure over
/// its inputs so the rule is unit-testable; per-command help (`pidash
/// <cmd> --help`, `opendash help <cmd>`) keeps clap's default rendering.
pub fn wants_filtered_help_for(argv: &[String], in_run: bool, bypassed: bool) -> bool {
    if !in_run || bypassed || argv.len() != 2 {
        return false;
    }
    matches!(argv[1].as_str(), "--help" | "-h" | "help")
}

/// Env-reading wrapper for [`wants_filtered_help_for`].
pub fn wants_filtered_help(argv: &[String]) -> bool {
    wants_filtered_help_for(argv, in_agent_run(), operator_bypassed())
}

/// Top-level help with operator commands hidden, for agent runs
/// (NEWPIDASH-320 §6.5). `pidash --help` inside a run lists only agent
/// commands, plus a note saying the rest are refused.
pub fn agent_help() -> String {
    let mut cmd = Cli::command();
    let hidden: Vec<&str> = COMMAND_CLASSES
        .iter()
        .filter(|(_, class)| *class == Operator)
        .map(|(name, _)| *name)
        .collect();
    // `Command::hide` takes ownership, so swap each hidden subcommand out,
    // hide it, and put it back.
    for sub in cmd.get_subcommands_mut() {
        if hidden.contains(&sub.get_name()) {
            let owned = std::mem::replace(sub, clap::Command::new(""));
            *sub = owned.hide(true);
        }
    }
    cmd.after_help(
        "Inside an agent run (OPENDASH_RUN_ID is set) only the agent commands above are available; \
         operator commands are refused. Set OPENDASH_ALLOW_OPERATOR=1 to bypass for debugging.",
    )
    .render_help()
    .to_string()
}

#[doc(hidden)]
pub async fn run_for_tests(args: RunArgs, paths: &crate::util::paths::Paths) -> anyhow::Result<()> {
    run::run(args, paths, false).await
}

#[derive(Debug, Parser)]
#[command(name = "pidash", version, about, long_about = None)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Option<Command>,

    /// Override config directory (XDG config by default).
    #[arg(long, global = true, env = "OPENDASH_CONFIG_DIR")]
    pub config_dir: Option<std::path::PathBuf>,

    /// Override data directory (XDG data by default).
    #[arg(long, global = true, env = "OPENDASH_DATA_DIR")]
    pub data_dir: Option<std::path::PathBuf>,

    /// Log level filter (trace|debug|info|warn|error).
    #[arg(long, global = true, env = "OPENDASH_LOG", default_value = "info")]
    pub log: String,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Log this host in to Open Dash (same as `opendash auth login`; see
    /// `opendash auth` for status and logout).
    Login(auth::login::Args),

    /// Authenticate this host as a user (`auth login` / `status` /
    /// `logout`). Mints a CLI token used by `pidash` commands and by
    /// `pidash runner add` to register runners.
    Auth(auth::AuthArgs),

    /// Deprecated compatibility path for one-time enrollment tokens.
    #[command(hide = true)]
    Connect(connect::Args),

    /// Manage local CLI configuration.
    Config(config_cmd::ConfigArgs),

    /// Manage runners under the active connection (add / list / remove).
    Runner(runner::RunnerArgs),

    /// Read Open Dash projects in the active workspace.
    Project(project::ProjectArgs),

    /// Initialize or inspect local Open Dash workspace context.
    Context(context::ContextArgs),

    /// Install the OS service (systemd user unit / launchd agent).
    Install(install::Args),

    /// Uninstall the OS service unit.
    Uninstall(uninstall::Args),

    /// Start the installed service.
    Start(start::Args),

    /// Stop the installed service.
    Stop(stop::Args),

    /// Restart the installed service.
    Restart(restart::Args),

    /// Retry the cloud connection now instead of waiting out the backoff
    /// (all runners, or just `<runner>`).
    Reconnect(reconnect::Args),

    /// Check again, inside the service, whether runners are ready (agent
    /// on the service's PATH, provider signed in). Keeps the enrollment.
    Recheck(recheck::Args),

    /// Print service + daemon status.
    Status(status::Args),

    /// Attach an interactive TUI to the running daemon.
    Tui(tui::Args),

    /// Run preflight checks (Codex installed, logged in; git configured; cloud reachable).
    Doctor(doctor::Args),

    /// Swap the on-disk `pidash` binary for the latest GitHub release.
    /// The running daemon keeps its loaded copy; pass `--restart` to
    /// also restart so the new code takes effect immediately.
    Update(update::Args),

    /// The Open Dash Agent engine shipped with this release (`engine install`
    /// / `path` / `status` / `pause` / `resume`). Installed next to pidash,
    /// never on PATH.
    Engine(opendash_agent_cmd::OpenDashAgentArgs),

    /// Deregister with the cloud and delete local credentials.
    Remove(remove::Args),

    /// Send a command to the connected Open Dash cloud AI assistant and print
    /// its reply. BYOK: requires an LLM provider + key configured in Open Dash.
    Ai(ai::AiArgs),

    /// Read or update an Open Dash work item (fetch, change state, edit fields).
    Issue(issue::IssueArgs),

    /// Show the on-demand CLI reference (`docs <topic>` for the full text
    /// behind the prompt's core commands).
    Docs(docs::DocsArgs),

    /// Manage a project's labels (`label list` / `create` / `update` /
    /// `delete`). Attaching a label to a work item lives on `pidash issue`.
    Label(label::LabelArgs),

    /// List a project's members (`member list`), to resolve a person's name
    /// to the UUID `pidash issue --assignee` also accepts.
    Member(member::MemberArgs),

    /// List, post, or edit work-item comments.
    Comment(comment::CommentArgs),

    /// Read project pages — the project-scoped wiki (`page list` / `page get`).
    Page(page::PageArgs),

    /// Inspect workflow states on a project.
    State(state::StateArgs),

    /// Project schedulers: `scheduler list` / `scheduler get <id>` /
    /// `scheduler runs <id>`; for project admins `scheduler install` /
    /// `update` / `run-now` / `uninstall`; for workspace admins
    /// `scheduler create` / `edit` / `delete`.
    Scheduler(scheduler::SchedulerArgs),

    /// Read or overwrite the coding agent's per-issue workpad.
    Workpad(workpad::WorkpadArgs),

    /// Verify the CLI's Open Dash credentials end-to-end.
    Workspace(workspace::WorkspaceArgs),

    /// Report this agent run's outcome to Open Dash (`run yield`). Used by
    /// the agent from inside a run; reads the run id from `OPENDASH_RUN_ID`.
    #[command(name = "run")]
    RunCmd(run_cmd::RunCmdArgs),

    /// Internal: run the daemon in the foreground. Invoked by systemd/launchd
    /// via the generated unit file. Not a user-facing verb.
    #[command(name = "__run", hide = true)]
    Run(run::Args),

    /// Internal: provisioning verbs driven by the Open Dash desktop app, which
    /// owns the config directory these operate on. Not a user-facing verb —
    /// configure a runner with `pidash runner add` instead.
    #[command(name = "__managed", hide = true)]
    Managed(managed::ManagedArgs),

    /// Internal: verbs the Open Dash Agent runs (its model-token auth
    /// helper). Not a user-facing verb.
    #[command(name = "__engine", hide = true)]
    EngineHelper(opendash_agent_cmd::OpenDashAgentHelperArgs),
}

pub async fn run(cli: Cli) -> Result<()> {
    crate::util::logging::init(&cli.log)?;
    // The daemon, before it resolves or opens anything, moves the folders
    // an install from before the Open Dash rename lives in. Only the
    // daemon: every other command may run beside a daemon that is still
    // using them.
    if matches!(cli.command, Some(Command::Run(_))) {
        let migration = crate::util::paths::migrate_legacy_default_dirs(
            cli.config_dir.as_deref(),
            cli.data_dir.as_deref(),
        );
        for note in &migration.moved {
            tracing::info!("{note}");
        }
        for note in &migration.failed {
            tracing::warn!("{note}");
        }
        // Only the daemon moves keychain items too, for the same reason.
        crate::config::secrets::move_legacy_items_on_read();
    }
    // A keychain item macOS refused to this binary is asked for again only by
    // a one-shot command a person runs in a terminal (`opendash auth status`,
    // as the refusal message says). Long-running and internal commands never
    // ask again, terminal or not: each config reload or poll would reopen the
    // dialog.
    if !may_ask_again_from_a_terminal(cli.command.as_ref()) {
        crate::config::secrets::never_ask_again_for_refused_items();
    }
    let is_standard_install =
        crate::util::paths::is_standard_install(cli.config_dir.as_deref(), cli.data_dir.as_deref());
    let paths = crate::util::paths::Paths::resolve(cli.config_dir.clone(), cli.data_dir.clone())?;
    tracing::debug!(?paths, "resolved runner paths");

    // One-shot commands exit quietly when their stdout reader goes away
    // (`pidash … | head`). The daemon keeps the default panic behaviour.
    if quiet_on_broken_pipe(cli.command.as_ref()) {
        crate::util::broken_pipe::install();
    }

    let Some(command) = cli.command else {
        return run_default(&paths).await;
    };

    // Operator commands are refused inside an agent run (NEWPIDASH-320
    // §6.5): they manage the runner or the operator's login, never the
    // run. `OPENDASH_ALLOW_OPERATOR=1` bypasses for debugging.
    let run_id = std::env::var(crate::api_client::RUN_ID_ENV).ok();
    if let Some(error) = refusal_for(
        classify_command(&command),
        run_id.as_deref(),
        operator_bypassed(),
    ) {
        eprintln!("{error}");
        std::process::exit(2);
    }

    match command {
        Command::Login(args) => auth::login::run(args, &paths).await,
        Command::Auth(args) => auth::run(args, &paths).await,
        Command::Connect(args) => connect::run(args, &paths).await,
        Command::Config(args) => config_cmd::run(args, &paths).await,
        Command::Runner(args) => runner::run(args, &paths).await,
        Command::Project(args) => run_crud(project::run(args, &paths).await),
        Command::Context(args) => run_crud(context::run(args, &paths).await),
        Command::Install(args) => install::run(args, &paths).await,
        Command::Uninstall(args) => uninstall::run(args, &paths).await,
        Command::Start(args) => start::run(args, &paths).await,
        Command::Stop(args) => stop::run(args, &paths).await,
        Command::Restart(args) => restart::run(args, &paths).await,
        Command::Reconnect(args) => reconnect::run(args, &paths).await,
        Command::Recheck(args) => recheck::run(args, &paths).await,
        Command::Status(args) => status::run(args, &paths).await,
        Command::Tui(args) => tui::run(args, &paths).await,
        Command::Doctor(args) => doctor::run(args, &paths).await,
        Command::Update(args) => update::run(args, &paths).await,
        Command::Engine(args) => opendash_agent_cmd::run(args, &paths).await,
        Command::Remove(args) => remove::run(args, &paths).await,
        Command::Ai(args) => ai::run(args, &paths).await,
        Command::Issue(args) => run_crud(issue::run(args, &paths).await),
        Command::Docs(args) => run_crud(docs::run(args)),
        Command::Label(args) => run_crud(label::run(args, &paths).await),
        Command::Member(args) => run_crud(member::run(args, &paths).await),
        Command::Comment(args) => run_crud(comment::run(args, &paths).await),
        Command::Page(args) => run_crud(page::run(args, &paths).await),
        Command::State(args) => run_crud(state::run(args, &paths).await),
        Command::Scheduler(args) => run_crud(scheduler::run(args, &paths).await),
        Command::Workpad(args) => run_crud(workpad::run(args, &paths).await),
        Command::Workspace(args) => run_crud(workspace::run(args, &paths).await),
        Command::RunCmd(args) => run_crud(run_cmd::run(args, &paths).await),
        Command::Run(args) => run::run(args, &paths, is_standard_install).await,
        Command::Managed(args) => managed::run(args, &paths).await,
        Command::EngineHelper(args) => opendash_agent_cmd::run_helper(args, &paths).await,
    }
}

/// No-subcommand entrypoint. Acts as a first-run launcher: if this
/// host has no config yet, drop straight into `opendash auth login` so
/// the user lands in the device-code flow immediately after the
/// install one-liner. If config already exists, fall through to
/// clap's help so the bare command behaves like every other CLI.
async fn run_default(paths: &crate::util::paths::Paths) -> Result<()> {
    if !paths.config_path().exists() {
        let args = auth::AuthArgs {
            command: auth::AuthCommand::Login(auth::login::Args {
                url: None,
                no_browser: false,
                workspace: None,
                force: false,
                device_code_stdin: false,
                engine: false,
            }),
        };
        return auth::run(args, paths).await;
    }
    // Inside an agent run the bare command lists only agent commands
    // (NEWPIDASH-320 §6.5), like `pidash --help` does.
    if in_agent_run() && !operator_bypassed() {
        print!("{}", agent_help());
    } else {
        // `print_help` writes through a fallible writer rather than
        // `println!`, so a closed stdout comes back as an error the panic
        // hook never sees; exit the same quiet way.
        crate::util::broken_pipe::exit_on_broken_pipe(Cli::command().print_help())?;
        println!();
    }
    Ok(())
}

fn run_crud(code: i32) -> Result<()> {
    if code == 0 {
        Ok(())
    } else {
        std::process::exit(code);
    }
}

/// Whether `command` is one a person runs once and waits for, so a refused
/// keychain item may be asked for again when it runs in a terminal. Not the
/// daemon (`__run`), the TUI (it polls the config every half second), or
/// the internal verbs other programs run (`__managed`, `__engine`).
fn may_ask_again_from_a_terminal(command: Option<&Command>) -> bool {
    !matches!(
        command,
        Some(Command::Run(_) | Command::Tui(_) | Command::Managed(_) | Command::EngineHelper(_))
    )
}

/// Whether `command` gets the broken-pipe hook (see `util::broken_pipe`).
/// Everything except the long-running daemon (`pidash __run`), whose
/// behaviour on a broken socket or child pipe must not change. The
/// short-lived Open Dash Agent helper (`pidash __engine`) is covered too: if
/// the agent stops reading its stdout, it exits 141 instead of panicking.
fn quiet_on_broken_pipe(command: Option<&Command>) -> bool {
    !matches!(command, Some(Command::Run(_)))
}

#[cfg(test)]
mod broken_pipe_scope_tests {
    use super::*;

    fn command(argv: &[&str]) -> Option<Command> {
        Cli::try_parse_from(argv).expect("parse argv").command
    }

    /// Only one-shot commands may ask for a refused keychain item again.
    #[test]
    fn long_running_and_internal_commands_never_ask_again() {
        for argv in [
            &["pidash", "__run"][..],
            &["pidash", "tui"][..],
            &["pidash", "__engine", "model-token"][..],
        ] {
            assert!(
                !may_ask_again_from_a_terminal(command(argv).as_ref()),
                "{argv:?} may ask again"
            );
        }
        for argv in [
            &["pidash", "auth", "status"][..],
            &["pidash", "status"][..],
            &["pidash"][..],
        ] {
            assert!(
                may_ask_again_from_a_terminal(command(argv).as_ref()),
                "{argv:?} may not ask again"
            );
        }
    }

    #[test]
    fn one_shot_commands_exit_quietly_on_broken_pipe() {
        for argv in [
            &["pidash", "comment", "list", "ENG-1"][..],
            &["pidash", "issue", "get", "ENG-1"][..],
            &["pidash", "workspace", "me"][..],
            &["pidash", "status"][..],
            &["pidash", "__engine", "model-token"][..],
            &["pidash"][..],
        ] {
            assert!(quiet_on_broken_pipe(command(argv).as_ref()), "{argv:?}");
        }
    }

    #[test]
    fn daemon_keeps_default_panic_behaviour() {
        assert!(!quiet_on_broken_pipe(
            command(&["pidash", "__run"]).as_ref()
        ));
    }
}

#[cfg(test)]
mod prompt_contract;

#[cfg(test)]
mod tests {
    use super::{COMMAND_CLASSES, CommandClass, agent_help, classify_name, refusal_for};
    use clap::CommandFactory;

    fn warn(invoked: &str, args: &[&str], tty: bool, alias: bool, env: &[(&str, &str)]) -> bool {
        let argv: Vec<String> = std::iter::once(invoked)
            .chain(args.iter().copied())
            .map(str::to_owned)
            .collect();
        let env: Vec<(String, String)> = env
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        let lookup = move |key: &str| env.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone());
        super::should_warn_pidash_deprecated(invoked, &argv, tty, alias, &lookup)
    }

    /// A person typing `pidash` at a terminal, with `opendash` installed,
    /// is told to use `opendash`.
    #[test]
    fn pidash_at_a_terminal_warns() {
        assert!(warn("pidash", &["status"], true, true, &[]));
        assert!(warn("pidash", &[], true, true, &[]));
        assert!(warn("PIDASH.EXE", &["status"], true, true, &[]));
    }

    /// Never for `opendash`, internal commands, agent runs, scripts and
    /// service logs, a missing alias, or when switched off.
    #[test]
    fn pidash_warning_stays_out_of_machines_and_agents() {
        assert!(!warn("opendash", &["status"], true, true, &[]));
        assert!(!warn("opendash.exe", &["status"], true, true, &[]));
        for internal in ["__run", "__managed", "connect"] {
            assert!(!warn("pidash", &[internal], true, true, &[]), "{internal}");
        }
        assert!(!warn(
            "pidash",
            &["issue"],
            true,
            true,
            &[("OPENDASH_RUN_ID", "r1")]
        ));
        assert!(!warn("pidash", &["status"], false, true, &[]));
        assert!(!warn("pidash", &["status"], true, false, &[]));
        assert!(!warn(
            "pidash",
            &["status"],
            true,
            true,
            &[("OPENDASH_NO_DEPRECATION_WARNING", "1")]
        ));
        // Blank values count as unset.
        assert!(warn(
            "pidash",
            &["status"],
            true,
            true,
            &[("OPENDASH_RUN_ID", " ")]
        ));
    }

    /// Every name clap serves must appear in [`COMMAND_CLASSES`]. A new
    /// subcommand without a class fails here.
    #[test]
    fn every_subcommand_is_classified() {
        let mut missing = Vec::new();
        for sub in super::Cli::command().get_subcommands() {
            let name = sub.get_name();
            if !COMMAND_CLASSES.iter().any(|(entry, _)| *entry == name) {
                missing.push(name.to_string());
            }
        }
        assert!(
            missing.is_empty(),
            "unclassified subcommands (add them to COMMAND_CLASSES): {missing:?}"
        );
        // The table must not name commands that do not exist either.
        let top = super::Cli::command();
        let served: Vec<&str> = top.get_subcommands().map(|s| s.get_name()).collect();
        let stale: Vec<&&str> = COMMAND_CLASSES
            .iter()
            .map(|(name, _)| name)
            .filter(|name| !served.contains(name))
            .collect();
        assert!(stale.is_empty(), "stale classification entries: {stale:?}");
    }

    /// The table pins the required classes, including the three the
    /// design calls out: `ai` is operator, `run` and `docs` are agent.
    #[test]
    fn pinned_commands_classify_correctly() {
        for name in [
            "login",
            "auth",
            "config",
            "runner",
            "install",
            "uninstall",
            "start",
            "stop",
            "restart",
            "reconnect",
            "recheck",
            "status",
            "tui",
            "doctor",
            "update",
            "engine",
            "remove",
            "ai",
            "workspace",
            "__run",
            "__managed",
        ] {
            assert_eq!(classify_name(name), Some(CommandClass::Operator), "{name}");
        }
        for name in [
            "project",
            "context",
            "issue",
            "label",
            "member",
            "comment",
            "page",
            "state",
            "scheduler",
            "workpad",
            "run",
            "docs",
            "__engine",
        ] {
            assert_eq!(classify_name(name), Some(CommandClass::Agent), "{name}");
        }
        assert_eq!(classify_name("not-a-command"), None);
    }

    /// The pre-parse refusal fires for operator subcommands even when
    /// required flags are missing (clap would otherwise usage-error
    /// first). Help requests pass through; agent commands and runs
    /// outside runs pass.
    #[test]
    fn early_refusal_fires_before_parsing() {
        use super::early_refusal_for;
        let argv = |words: &[&str]| words.iter().map(|w| w.to_string()).collect::<Vec<_>>();
        // Operator, no required flags given — still the refusal JSON.
        assert_eq!(
            early_refusal_for(&argv(&["pidash", "runner", "add"]), Some("run-1"), false),
            Some(super::OPERATOR_REFUSED_ERROR)
        );
        assert_eq!(
            early_refusal_for(&argv(&["pidash", "ai"]), Some("run-1"), false),
            Some(super::OPERATOR_REFUSED_ERROR)
        );
        // Global flags before the subcommand do not hide it.
        assert_eq!(
            early_refusal_for(
                &argv(&["pidash", "--config-dir", "/tmp/x", "update"]),
                Some("run-1"),
                false
            ),
            Some(super::OPERATOR_REFUSED_ERROR)
        );
        // Help passes through to clap's rendering.
        assert_eq!(
            early_refusal_for(&argv(&["pidash", "runner", "--help"]), Some("run-1"), false),
            None
        );
        assert_eq!(
            early_refusal_for(&argv(&["pidash", "--help"]), Some("run-1"), false),
            None
        );
        // Agent commands, bypasses and outside-run invocations pass.
        assert_eq!(
            early_refusal_for(
                &argv(&["pidash", "issue", "get", "ENG-42"]),
                Some("run-1"),
                false
            ),
            None
        );
        assert_eq!(
            early_refusal_for(&argv(&["pidash", "runner", "add"]), Some("run-1"), true),
            None
        );
        assert_eq!(
            early_refusal_for(&argv(&["pidash", "runner", "add"]), None, false),
            None
        );
        assert_eq!(
            early_refusal_for(&argv(&["pidash"]), Some("run-1"), false),
            None
        );
    }

    /// The in-run refusal rule: operator commands refuse with the exact
    /// JSON unless bypassed; agent commands and runs outside runs pass.
    #[test]
    fn refusal_rule() {
        assert_eq!(
            refusal_for(Some(CommandClass::Operator), Some("run-1"), false),
            Some(super::OPERATOR_REFUSED_ERROR)
        );
        assert_eq!(
            refusal_for(Some(CommandClass::Operator), Some("run-1"), true),
            None
        );
        assert_eq!(refusal_for(Some(CommandClass::Operator), None, false), None);
        assert_eq!(
            refusal_for(Some(CommandClass::Operator), Some(""), false),
            None
        );
        assert_eq!(
            refusal_for(Some(CommandClass::Agent), Some("run-1"), false),
            None
        );
        assert_eq!(refusal_for(None, Some("run-1"), false), None);
    }

    /// Bare `opendash help` is the same top-level request as `opendash --help`
    /// (NEWPIDASH-320 review): it renders the filtered list in a run, while
    /// per-command `opendash help <cmd>` keeps clap's default rendering.
    #[test]
    fn filtered_help_covers_help_subcommand_form() {
        use super::wants_filtered_help_for;
        let argv = |words: &[&str]| words.iter().map(|w| w.to_string()).collect::<Vec<_>>();
        assert!(wants_filtered_help_for(
            &argv(&["pidash", "--help"]),
            true,
            false
        ));
        assert!(wants_filtered_help_for(
            &argv(&["pidash", "-h"]),
            true,
            false
        ));
        assert!(wants_filtered_help_for(
            &argv(&["pidash", "help"]),
            true,
            false
        ));
        assert!(!wants_filtered_help_for(
            &argv(&["pidash", "help", "issue"]),
            true,
            false
        ));
        assert!(!wants_filtered_help_for(
            &argv(&["pidash", "issue", "--help"]),
            true,
            false
        ));
        assert!(!wants_filtered_help_for(
            &argv(&["pidash", "--help"]),
            false,
            false
        ));
        assert!(!wants_filtered_help_for(
            &argv(&["pidash", "help"]),
            true,
            true
        ));
        assert!(!wants_filtered_help_for(&argv(&["pidash"]), true, false));
    }

    /// The engine fetches its model token with `__engine model-token` from
    /// inside its own run (`OPENDASH_RUN_ID` set): neither refusal may stop
    /// it, and agent help still does not list the hidden helper.
    #[test]
    fn engine_model_token_helper_runs_inside_a_run() {
        use super::early_refusal_for;
        let argv: Vec<String> = ["pidash", "__engine", "model-token"]
            .iter()
            .map(|s| (*s).to_owned())
            .collect();
        assert_eq!(early_refusal_for(&argv, Some("run-1"), false), None);
        assert_eq!(
            refusal_for(classify_name("__engine"), Some("run-1"), false),
            None
        );
        assert!(!agent_help().contains("__engine"));
    }

    /// `pidash --help` inside a run lists agent commands and no operator
    /// command, plus the refusal note.
    #[test]
    fn agent_help_hides_operator_commands() {
        let help = agent_help();
        for agent in ["issue", "comment", "workpad", "state", "run", "docs"] {
            assert!(help.contains(agent), "help should list {agent}");
        }
        for operator in [
            "runner",
            "install",
            "update",
            "reconnect",
            "login",
            "auth",
            "config",
            "engine",
        ] {
            // Match the command entry line, not prose that names it.
            assert!(
                !help.lines().any(|l| l.trim_start().starts_with(operator)),
                "help should hide {operator}"
            );
        }
        assert!(help.contains("OPENDASH_ALLOW_OPERATOR=1"));
    }
}

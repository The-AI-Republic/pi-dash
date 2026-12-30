//! The program both commands run: `pidash` (`src/main.rs`) and `opendash`
//! (`src/bin/opendash.rs`) differ only in the name they pass in, which is
//! shown when argv[0] has none (design §5 "P2, rev 5").

use anyhow::Result;
use clap::{CommandFactory, FromArgMatches};

use crate::cli;

/// Parse the CLI as `command`, with usage showing `invoked` (argv[0]'s file
/// name), so `opendash --help` reads as opendash and `opendash --version`
/// says `opendash <version>`. `Command::get_matches` keeps clap's native
/// `--help`/`--version` exit behavior; the second parse cannot fail after it.
fn parse_with_invoked_name(command: &'static str, invoked: &str) -> cli::Cli {
    let matches = cli::Cli::command()
        .name(command)
        .bin_name(invoked)
        .get_matches();
    cli::Cli::from_arg_matches(&matches).unwrap_or_else(|e| e.exit())
}

/// Run the CLI as `command` (`pidash` or `opendash`).
pub fn main(command: &'static str) -> Result<()> {
    // First, before any thread exists: every `OPENDASH_X` / `PIDASH_X`
    // variable is made to agree under both spellings, so the rest of the
    // program (and clap's `env =`) may read either.
    crate::util::env_names::normalize_process_env();
    // Warn before clap parsing so even an unknown-subcommand error (a wrong
    // build lacking the verb) carries the explanation (NEWPIDASH-363).
    crate::util::shell::warn_if_runner_exe_mismatch();
    let argv: Vec<String> = std::env::args().collect();
    // Inside an agent run, operator commands are refused before clap
    // parsing (NEWPIDASH-320 §6.5): clap would otherwise answer with a
    // usage error for commands with required flags (e.g. `pidash runner
    // add`) instead of the refusal JSON.
    if let Some(error) = cli::early_operator_refusal(&argv) {
        eprintln!("{error}");
        std::process::exit(2);
    }
    // Inside an agent run, a bare top-level help request (`pidash --help`
    // or the equivalent `pidash help`) lists only agent commands.
    // Subcommand help keeps clap's default rendering: an operator command
    // is refused when actually run.
    if cli::wants_filtered_help(&argv) {
        // This help is printed before `cli::run` installs the broken-pipe
        // hook, so install it here too (never reached for `pidash __run`).
        crate::util::broken_pipe::install();
        print!("{}", cli::agent_help());
        return Ok(());
    }
    // Usage shows the invoked name: `opendash --help` reads as opendash
    // while the `pidash` command names themselves never change (C11).
    let invoked = argv
        .first()
        .and_then(|a| std::path::Path::new(a).file_name())
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| command.to_string());
    let alias_installed = cli::opendash_alias_installed();
    if cli::should_warn_pidash_deprecated(
        &invoked,
        &argv,
        std::io::IsTerminal::is_terminal(&std::io::stderr()),
        alias_installed,
        &|key| std::env::var(key).ok(),
    ) {
        eprintln!("{}", cli::PIDASH_DEPRECATION_NOTICE);
    }
    let cli = parse_with_invoked_name(command, &invoked);
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    runtime.block_on(cli::run(cli))
}

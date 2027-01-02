// `deny`, not `forbid`: the macOS process inspector (util::procinfo) calls
// `sysctl` through libc, and doctor's probe spawn (cli::doctor,
// `detach_from_terminal`) drops the controlling terminal in a `pre_exec`
// hook, and util::env_names writes the process environment once at start,
// before any thread exists. Each carries its own `#[allow(unsafe_code)]` and
// a SAFETY note;
// everything else stays unsafe-free.
#![deny(unsafe_code)]
#![deny(rust_2018_idioms)]

pub mod acp;
pub mod agent;
pub mod antigravity;
pub mod api_client;
pub mod approval;
pub mod chat_guidance;
pub mod claude_code;
pub mod cli;
pub mod cloud;
pub mod codex;
pub mod config;
pub mod cursor_agent;
pub mod daemon;
pub mod entry;
pub mod grok;
pub mod history;
pub mod ipc;
pub mod muse_code;
pub mod openclaw;
pub mod opendash_agent;
pub mod release;
pub mod sample;
pub mod service;
pub mod tui;
pub mod util;
pub mod workspace;

/// Cloud this CLI talks to when the user hasn't said otherwise — i.e. the
/// AI Republic-hosted Open Dash. The released `install.sh` runs straight into
/// `pidash auth login`, and making that first run stop to ask for a URL meant
/// every hosted user typed our own production hostname in by hand. Self-hosted
/// installs override it with `--url` (or a pre-seeded `[daemon].cloud_url`).
///
/// Only a fresh host with no saved `[daemon].cloud_url` uses it. Hosts signed
/// in before the Open Dash rename keep the address they saved,
/// `https://pidash.airepublic.com`, which the same cloud keeps serving.
pub const DEFAULT_CLOUD_URL: &str = "https://opendash.airepublic.com";

pub const PROTOCOL_VERSION: u32 = 3;
pub const RUNNER_VERSION: &str = env!("CARGO_PKG_VERSION");

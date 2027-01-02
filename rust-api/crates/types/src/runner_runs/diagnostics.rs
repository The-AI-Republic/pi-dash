//! Human-facing diagnostics for terminal agent runs (D-15, stage 5).
//!
//! Port of `apps/api/pi_dash/runner/diagnostics.py:1-245`:
//!
//! * `infer_agent_label` (`:103-128`) → [`infer_agent_label`].
//! * `enrich_run_error` (`:149-170`) → [`enrich_run_error`].
//! * `classify_run_error` (`:173-245`) → [`classify_run_error`] (text rules)
//!   and [`classify_run_error_for_reason`] (PDASHOSS01-183: the
//!   `failure_reason=` keyword — a stored canonical reason routes through
//!   `_REASON_DISPLAY` / `_diagnostic_from_reason` first, the text rules
//!   stay the fallback).
//! * `AgentRunSerializer.get_error_diagnostic`
//!   (`serializers.py:266-272`, the list-serialization `None` contract) →
//!   [`error_diagnostic`]: the caller passes the `is_list` flag.
//!
//! Translation notes:
//!
//! * Python takes the Django `Runner` row and reads attributes off it; the
//!   port takes [`RunnerInfo`], a plain borrow of the same four signals
//!   (`name`, `host_label`, `capabilities`, dev-machine label/host label).
//!   `None` and `""` collapse identically on both sides; non-string
//!   attribute values are unrepresentable here (real rows hold strings).
//! * `error`/`model` are `Option<&str>`: `None` behaves as Python's
//!   `(value or "")`. Truthy non-string inputs would raise `AttributeError`
//!   in Python (`.strip()` on a list); they cannot be expressed here.
//! * `str.strip()` is Rust's `is_whitespace` set plus U+001C..=U+001F
//!   (verified over the BMP: the only delta); `str.splitlines()` splits
//!   on `\r`, `\x0b`, `\x0c` and the other non-`\n` boundaries too, so
//!   [`split_lines`] replicates the full boundary set instead of using
//!   `str::lines`.
//! * The enriched-label recovery slices the original line by the
//!   lowercased match index, exactly as Python does — including the
//!   off-by-expansion result when a pre-marker char lowercases to more
//!   than one char (verified: `"İ auth x"` recovers `"İ"` on both).
//! * `\b` in the `grok`/`muse`/`401|403` patterns is Unicode-aware on both
//!   sides (`regex` crate default, like Python `re` on `str`).
//!
//! Fixture: `rust-api/fixtures/runner_runs/fx-run-01-types-pure.golden.json`
//! (FX-RUN-01 `diagnostics`).
//!
//! Ported bugs: none found in this unit on read-through.

use std::sync::OnceLock;

use opendash_compat::py::py_strip;
use serde::{Deserialize, Serialize};

/// Marker separating guidance from the raw error (`diagnostics.py:17`).
const ENRICHED_RAW_ERROR_MARKER: &str = "Raw agent error:";
/// Synthetic header suffix for enriched auth failures (`diagnostics.py:18`).
const AUTH_HEADER_SUFFIX: &str = "authentication_failed";

fn auth_status_re() -> &'static regex::Regex {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    RE.get_or_init(|| regex::Regex::new(r"\b(401|403)\b").expect("auth status pattern compiles"))
}

fn grok_re() -> &'static regex::Regex {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    RE.get_or_init(|| regex::Regex::new(r"\bgrok\b").expect("grok pattern compiles"))
}

fn antigravity_re() -> &'static regex::Regex {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    RE.get_or_init(|| regex::Regex::new(r"\bantigravity\b").expect("antigravity pattern compiles"))
}

fn muse_re() -> &'static regex::Regex {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    RE.get_or_init(|| regex::Regex::new(r"\bmuse\b").expect("muse pattern compiles"))
}

/// Python `str.splitlines()` boundaries (`\r\n` counts as one).
fn split_lines(text: &str) -> Vec<&str> {
    if text.is_empty() {
        return Vec::new();
    }
    let mut lines = Vec::new();
    let mut start = 0;
    let mut iter = text.char_indices().peekable();
    while let Some((i, ch)) = iter.next() {
        let boundary_len = match ch {
            '\n' => 1,
            '\r' => {
                if iter.peek().map(|(_, c)| *c) == Some('\n') {
                    iter.next();
                    2
                } else {
                    1
                }
            }
            '\u{b}' | '\u{c}' | '\u{1c}' | '\u{1d}' | '\u{1e}' | '\u{85}' | '\u{2028}'
            | '\u{2029}' => ch.len_utf8(),
            _ => continue,
        };
        lines.push(&text[start..i]);
        start = i + boundary_len;
    }
    if start < text.len() {
        lines.push(&text[start..]);
    }
    lines
}

/// First non-empty (stripped) line (`diagnostics.py:36-41`).
fn first_non_empty_line(value: &str) -> String {
    for line in split_lines(value) {
        let line = py_strip(line);
        if !line.is_empty() {
            return line.to_string();
        }
    }
    String::new()
}

/// Deep text walk over a capabilities value (`diagnostics.py:44-55`):
/// strings yield themselves, mappings yield keys then values in order,
/// sequences yield their items, everything else yields nothing.
fn iter_text_values<'v>(value: &'v serde_json::Value, out: &mut Vec<&'v str>) {
    match value {
        serde_json::Value::String(s) => out.push(s),
        serde_json::Value::Object(map) => {
            for (key, item) in map {
                out.push(key);
                iter_text_values(item, out);
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                iter_text_values(item, out);
            }
        }
        _ => {}
    }
}

/// Map one text signal to an agent display name, `""` when it says nothing
/// (`diagnostics.py:58-87`).
fn match_agent_label(value: &str, from_model: bool) -> &'static str {
    let lowered = value.to_lowercase();
    if lowered.contains("claude_code")
        || lowered.contains("claude-code")
        || lowered.contains("claude code")
        || lowered.contains("claude")
    {
        return "Claude Code";
    }
    if lowered.contains("codex") {
        return "Codex";
    }
    if lowered.contains("cursor_agent")
        || lowered.contains("cursor-agent")
        || lowered.contains("cursor")
    {
        return "Cursor";
    }
    if lowered.contains("openclaw")
        || lowered.contains("open-claw")
        || lowered.contains("open_claw")
        || lowered.contains("acpx")
    {
        return "OpenClaw";
    }
    if !from_model && grok_re().is_match(&lowered) {
        return "Grok";
    }
    // NEWPIDASH-396: the runner reports `agent_kind: "antigravity"` on the
    // wire; match the word here too so free-text mentions classify. Gated
    // on `!from_model` like Grok: a model slug never names the agent.
    if !from_model && antigravity_re().is_match(&lowered) {
        return "Antigravity";
    }
    // Bare "muse" needs a word boundary ("museum", "amused"); the explicit
    // spellings stay substring matches ("muse_code" has no boundary).
    if lowered.contains("muse_code")
        || lowered.contains("muse-code")
        || lowered.contains("muse code")
        || muse_re().is_match(&lowered)
    {
        return "Muse Code";
    }
    ""
}

/// Recover the agent label from an enriched error's `AI agent:` line
/// (`diagnostics.py:90-100`).
fn agent_label_from_enriched_error(detail: &str) -> String {
    for line in split_lines(detail) {
        let line = py_strip(line);
        if !line.to_lowercase().starts_with("ai agent:") {
            continue;
        }
        let body = line.split_once(':').map(|(_, b)| py_strip(b)).unwrap_or("");
        let lowered = body.to_lowercase();
        if let Some(byte_idx) = lowered.find(" auth ") {
            if byte_idx > 0 {
                // Slice the original by the lowercased char count, as
                // Python's `body[:idx]` does (see module notes).
                let take = lowered[..byte_idx].chars().count();
                let prefix: String = body.chars().take(take).collect();
                return py_strip(&prefix).to_string();
            }
        }
    }
    String::new()
}

/// The runner signals `infer_agent_label`/`enrich_run_error` read: the
/// `Runner` row's `name`/`host_label`/`capabilities` plus the dev machine's
/// `label`/`host_label`. All borrows; `None` behaves as Python's
/// `(value or "")`.
#[derive(Debug, Clone, Copy, Default)]
pub struct RunnerInfo<'a> {
    pub name: Option<&'a str>,
    pub host_label: Option<&'a str>,
    pub capabilities: Option<&'a serde_json::Value>,
    pub dev_machine: Option<DevMachineInfo<'a>>,
}

/// The dev-machine half of [`RunnerInfo`]: `label` wins over `host_label`,
/// exactly as the `or` chain in `_runner_location` resolves.
#[derive(Debug, Clone, Copy, Default)]
pub struct DevMachineInfo<'a> {
    pub label: Option<&'a str>,
    pub host_label: Option<&'a str>,
}

/// Best-effort display name for the local agent behind a run
/// (`diagnostics.py:103-128`): model, then capabilities, then name/host
/// label, with the raw error text as a last resort.
pub fn infer_agent_label(
    runner: Option<&RunnerInfo>,
    error: Option<&str>,
    model: Option<&str>,
) -> &'static str {
    let label = match_agent_label(model.unwrap_or(""), true);
    if !label.is_empty() {
        return label;
    }
    if let Some(runner) = runner {
        if let Some(capabilities) = runner.capabilities {
            let mut texts = Vec::new();
            iter_text_values(capabilities, &mut texts);
            for text in texts {
                let label = match_agent_label(text, false);
                if !label.is_empty() {
                    return label;
                }
            }
        }
        for attr in [runner.name.unwrap_or(""), runner.host_label.unwrap_or("")] {
            let label = match_agent_label(attr, false);
            if !label.is_empty() {
                return label;
            }
        }
    }
    match_agent_label(error.unwrap_or(""), false)
}

/// Where the operator must go to re-authenticate
/// (`diagnostics.py:131-146`).
fn runner_location(runner: Option<&RunnerInfo>) -> String {
    let runner_name = py_strip(runner.and_then(|r| r.name).unwrap_or(""));
    let dev_raw = match runner.and_then(|r| r.dev_machine) {
        Some(dev) => {
            let label = dev.label.unwrap_or("");
            if label.is_empty() {
                dev.host_label.unwrap_or("")
            } else {
                label
            }
        }
        None => "",
    };
    let mut machine_label = py_strip(dev_raw);
    if machine_label.is_empty() {
        machine_label = py_strip(runner.and_then(|r| r.host_label).unwrap_or(""));
    }
    if !machine_label.is_empty() && !runner_name.is_empty() {
        format!("dev machine \"{machine_label}\" for runner \"{runner_name}\"")
    } else if !runner_name.is_empty() {
        format!("dev machine for runner \"{runner_name}\"")
    } else if !machine_label.is_empty() {
        format!("dev machine \"{machine_label}\"")
    } else {
        "dev machine".to_string()
    }
}

/// Synthetic header line for an enriched auth failure
/// (`diagnostics.py:22-33`): the first `401`/`403` in the text, else bare.
fn auth_header(detail: &str) -> String {
    if let Some(caps) = auth_status_re().captures(detail) {
        format!("{} {AUTH_HEADER_SUFFIX}", &caps[1])
    } else {
        AUTH_HEADER_SUFFIX.to_string()
    }
}

/// Who failed: the spawned agent, or Open Dash itself
/// (`classify_run_error`, `diagnostics.py:173-245`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunErrorSource {
    Agent,
    #[serde(rename = "opendash_cloud", alias = "pidash_cloud")]
    PidashCloud,
    #[serde(rename = "opendash_runner", alias = "pidash_runner")]
    PidashRunner,
    Unknown,
}

impl RunErrorSource {
    /// The verbatim wire value (`agent`, …).
    pub fn value(&self) -> &'static str {
        match self {
            RunErrorSource::Agent => "agent",
            RunErrorSource::PidashCloud => "opendash_cloud",
            RunErrorSource::PidashRunner => "opendash_runner",
            RunErrorSource::Unknown => "unknown",
        }
    }
}

impl std::fmt::Display for RunErrorSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.value())
    }
}

/// Stable category the UI renders without text matching
/// (`classify_run_error`, `diagnostics.py:173-245`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunErrorKind {
    AgentAuthentication,
    AgentModelAccess,
    RunnerRegistration,
    RunnerLifecycle,
    AgentStalled,
    Unknown,
    // Kinds introduced by the stored taxonomy (`_REASON_DISPLAY`,
    // PDASHOSS01-183); the text rules never produce them.
    WorkspaceSetup,
    GitAuth,
    RunnerNetwork,
    MaxTurns,
    Internal,
    AgentQuota,
    AgentRateLimit,
    ProviderServerError,
    ProviderNetwork,
    AgentContextOverflow,
    AgentMissingExecutable,
    AgentMissingConfig,
    AgentUnsupportedVersion,
    AgentOutput,
    AgentCrash,
}

impl RunErrorKind {
    /// The verbatim wire value (`agent_authentication`, …).
    pub fn value(&self) -> &'static str {
        match self {
            RunErrorKind::AgentAuthentication => "agent_authentication",
            RunErrorKind::AgentModelAccess => "agent_model_access",
            RunErrorKind::RunnerRegistration => "runner_registration",
            RunErrorKind::RunnerLifecycle => "runner_lifecycle",
            RunErrorKind::AgentStalled => "agent_stalled",
            RunErrorKind::Unknown => "unknown",
            RunErrorKind::WorkspaceSetup => "workspace_setup",
            RunErrorKind::GitAuth => "git_auth",
            RunErrorKind::RunnerNetwork => "runner_network",
            RunErrorKind::MaxTurns => "max_turns",
            RunErrorKind::Internal => "internal",
            RunErrorKind::AgentQuota => "agent_quota",
            RunErrorKind::AgentRateLimit => "agent_rate_limit",
            RunErrorKind::ProviderServerError => "provider_server_error",
            RunErrorKind::ProviderNetwork => "provider_network",
            RunErrorKind::AgentContextOverflow => "agent_context_overflow",
            RunErrorKind::AgentMissingExecutable => "agent_missing_executable",
            RunErrorKind::AgentMissingConfig => "agent_missing_config",
            RunErrorKind::AgentUnsupportedVersion => "agent_unsupported_version",
            RunErrorKind::AgentOutput => "agent_output",
            RunErrorKind::AgentCrash => "agent_crash",
        }
    }
}

impl std::fmt::Display for RunErrorKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.value())
    }
}

/// Compact diagnostic for a stored run error (`diagnostics.py:173-245`),
/// serialized in the Python dict key order. `failure_reason` is present
/// only on diagnostics derived from a stored canonical reason
/// (`_diagnostic_from_reason`); the text rules never emit the key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunErrorDiagnostic {
    pub source: RunErrorSource,
    pub source_label: String,
    pub kind: RunErrorKind,
    pub summary: String,
    pub action: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_reason: Option<String>,
    /// `diagnostic["quota"]` (PDASHOSS01-435): present only for an
    /// `agent_error.provider_quota_limit` reason.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quota: Option<QuotaContext>,
}

/// `quota_context` (`diagnostics.py`, PDASHOSS01-435): which provider
/// account ran out, on which runner, when the limit resets and what the
/// provider said. Every key is always emitted (`null` when unknown).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct QuotaContext {
    pub provider: Option<String>,
    pub runner_name: Option<String>,
    pub resets_at: Option<String>,
    pub provider_message: Option<String>,
}

/// Compact diagnostic for a stored run error, or `None` when empty
/// (`diagnostics.py:173-245`).
pub fn classify_run_error(error: Option<&str>) -> Option<RunErrorDiagnostic> {
    let detail = py_strip(error.unwrap_or(""));
    if detail.is_empty() {
        return None;
    }
    let lowered = detail.to_lowercase();
    let summary = first_non_empty_line(detail);
    let agent_label = agent_label_from_enriched_error(detail);

    if lowered.contains("invalid authentication credentials")
        || lowered.contains("authentication_failed")
        || lowered.contains("failed to authenticate")
    {
        let action_agent = if agent_label.is_empty() {
            "the agent CLI"
        } else {
            agent_label.as_str()
        };
        let source_label = if agent_label.is_empty() {
            "Agent CLI"
        } else {
            agent_label.as_str()
        };
        return Some(RunErrorDiagnostic {
            source: RunErrorSource::Agent,
            source_label: source_label.to_string(),
            kind: RunErrorKind::AgentAuthentication,
            summary,
            action: format!("Re-authenticate {action_agent} on the runner machine, then restart the Open Dash runner."),
            failure_reason: None,
            quota: None,
        });
    }
    if lowered.contains("selected model")
        && (lowered.contains("may not exist") || lowered.contains("may not have access"))
    {
        return Some(RunErrorDiagnostic {
            source: RunErrorSource::Agent,
            source_label: "Agent CLI".to_string(),
            kind: RunErrorKind::AgentModelAccess,
            summary,
            action: "Choose a model the agent account can access, then retry the run.".to_string(),
            failure_reason: None,
            quota: None,
        });
    }
    if lowered.contains("runner_not_found")
        || lowered.contains("runner_gone")
        || lowered.contains("run_not_owned_by_runner")
    {
        return Some(RunErrorDiagnostic {
            source: RunErrorSource::PidashCloud,
            source_label: "Open Dash cloud".to_string(),
            kind: RunErrorKind::RunnerRegistration,
            summary,
            action: "Remove or re-add the stale local runner registration.".to_string(),
            failure_reason: None,
            quota: None,
        });
    }
    if lowered.contains("daemon shutdown requested")
        || lowered.contains("runner revoked")
        || lowered.contains("session_evicted")
    {
        return Some(RunErrorDiagnostic {
            source: RunErrorSource::PidashRunner,
            source_label: "Open Dash runner".to_string(),
            kind: RunErrorKind::RunnerLifecycle,
            summary,
            action:
                "Check runner service status and restart the runner if it should still accept work."
                    .to_string(),
            failure_reason: None,
            quota: None,
        });
    }
    if lowered.contains("agent stalled") || lowered.contains("without new agent events") {
        return Some(RunErrorDiagnostic {
            source: RunErrorSource::Agent,
            source_label: "Agent CLI".to_string(),
            kind: RunErrorKind::AgentStalled,
            summary,
            action:
                "Inspect the runner machine for a stuck agent process or long-running tool call."
                    .to_string(),
            failure_reason: None,
            quota: None,
        });
    }
    Some(RunErrorDiagnostic {
        source: RunErrorSource::Unknown,
        source_label: "Unknown".to_string(),
        kind: RunErrorKind::Unknown,
        summary,
        action: String::new(),
        failure_reason: None,
        quota: None,
    })
}

/// `_REASON_DISPLAY` (`diagnostics.py`, PDASHOSS01-183): stored reason →
/// `(kind, source, source_label, action)`. The auth action is composed
/// with the recovered agent label at classification time.
fn reason_display(
    reason: &str,
) -> Option<(RunErrorKind, RunErrorSource, &'static str, &'static str)> {
    use RunErrorKind as K;
    use RunErrorSource as S;
    Some(match reason {
        "workspace_setup" => (
            K::WorkspaceSetup,
            S::PidashRunner,
            "Open Dash runner",
            "Fix the runner machine's workspace / repository clone configuration, then re-run.",
        ),
        "git_auth" => (
            K::GitAuth,
            S::PidashRunner,
            "Open Dash runner",
            "Fix the runner machine's git credentials for this repository, then re-run.",
        ),
        "network" => (
            K::RunnerNetwork,
            S::PidashRunner,
            "Open Dash runner",
            "Retried automatically — check the runner machine's network if it persists.",
        ),
        "runner_offline" => (
            K::RunnerLifecycle,
            S::PidashRunner,
            "Open Dash runner",
            "Check runner service status and restart the runner if it should still accept work.",
        ),
        "daemon_restart" => (
            K::RunnerLifecycle,
            S::PidashRunner,
            "Open Dash runner",
            "The runner daemon restarted; the next run picks the work back up.",
        ),
        "assign_rejected_busy" => (
            K::RunnerLifecycle,
            S::PidashRunner,
            "Open Dash runner",
            "Retried automatically — the runner was still finishing its previous run.",
        ),
        "agent_start_timeout" => (
            K::RunnerLifecycle,
            S::PidashRunner,
            "Open Dash runner",
            "Retried automatically — the engine did not start in time; check the runner machine if it persists.",
        ),
        "timeout" => (
            K::AgentStalled,
            S::Agent,
            "Agent CLI",
            "Inspect the runner machine for a stuck agent process or long-running tool call.",
        ),
        "max_turns" => (
            K::MaxTurns,
            S::Agent,
            "Agent CLI",
            "The agent hit its turn budget; re-run to continue, or split the task.",
        ),
        "internal" => (K::Internal, S::PidashCloud, "Open Dash cloud", ""),
        "agent_error.provider_auth_or_access" => {
            (K::AgentAuthentication, S::Agent, "Agent CLI", "")
        }
        "agent_error.provider_quota_limit" => (
            K::AgentQuota,
            S::Agent,
            "Agent CLI",
            "The provider account is out of quota or credits. Add credits or raise the limit, then re-run.",
        ),
        "agent_error.provider_capacity_or_rate_limit" => (
            K::AgentRateLimit,
            S::Agent,
            "Agent CLI",
            "The provider is rate-limiting or at capacity; this usually clears on its own. Re-run later.",
        ),
        "agent_error.provider_server_error" => (
            K::ProviderServerError,
            S::Agent,
            "Agent CLI",
            "Provider-side server error; re-run later.",
        ),
        "agent_error.provider_network" => (
            K::ProviderNetwork,
            S::Agent,
            "Agent CLI",
            "Retried automatically — check the runner machine's network if it persists.",
        ),
        "agent_error.context_overflow" => (
            K::AgentContextOverflow,
            S::Agent,
            "Agent CLI",
            "The session outgrew the model's context window; the next run starts a fresh session automatically.",
        ),
        "agent_error.model_not_found_or_unavailable" => (
            K::AgentModelAccess,
            S::Agent,
            "Agent CLI",
            "Choose a model the agent account can access, then retry the run.",
        ),
        "agent_error.missing_executable" => (
            K::AgentMissingExecutable,
            S::Agent,
            "Agent CLI",
            "Install the agent CLI on the runner machine (or fix its PATH), then restart the Open Dash runner.",
        ),
        "agent_error.missing_config" => (
            K::AgentMissingConfig,
            S::Agent,
            "Agent CLI",
            "Fix the agent CLI's configuration (API key / config file) on the runner machine, then re-run.",
        ),
        "agent_error.unsupported_version" => (
            K::AgentUnsupportedVersion,
            S::Agent,
            "Agent CLI",
            "Update the agent CLI on the runner machine to a supported version, then re-run.",
        ),
        "agent_error.empty_or_unparseable_output" => (
            K::AgentOutput,
            S::Agent,
            "Agent CLI",
            "The agent produced no parseable output; re-run. If it persists, inspect the agent CLI on the runner machine.",
        ),
        "agent_error.process_failure" => (
            K::AgentCrash,
            S::Agent,
            "Agent CLI",
            "Inspect the run's error detail / stderr tail on the runner machine.",
        ),
        "agent_error.unknown" => (K::Unknown, S::Unknown, "Unknown", ""),
        _ => return None,
    })
}

// -- Provider-quota context (PDASHOSS01-435) --------------------------------
//
// Port of the quota block in `diagnostics.py`. The reset-time patterns
// spell each keyword `i` as `[iİı]` because Python `re.IGNORECASE` folds
// U+0130/U+0131 onto `i` and the `regex` crate does not (see the module
// notes in `failure.rs`); the captured text is left untouched on both
// sides.

const QUOTA_REASON: &str = "agent_error.provider_quota_limit";
const QUOTA_HEADER_PREFIX: &str = "Provider quota limit:";
const QUOTA_FIELD_PROVIDER: &str = "Provider: ";
const QUOTA_FIELD_RUNNER: &str = "Runner: ";
const QUOTA_FIELD_RESETS: &str = "Resets at: ";
const QUOTA_FIELD_MESSAGE: &str = "Provider message: ";
const QUOTA_UNKNOWN: &str = "unknown";
const QUOTA_NOT_REPORTED: &str = "not reported";
const QUOTA_MESSAGE_MAX_CHARS: usize = 500;
/// `_QUOTA_LINE_PREFIXES`, stripped in order.
const QUOTA_LINE_PREFIXES: [&str; 5] = [
    "Core error:",
    "watchdog:",
    "diagnostic signal:",
    "stderr JSON error:",
    "stderr:",
];

fn quota_regex(cell: &'static OnceLock<regex::Regex>, pattern: &str) -> &'static regex::Regex {
    cell.get_or_init(|| regex::Regex::new(pattern).expect("quota reset pattern compiles"))
}

fn reset_epoch_re() -> &'static regex::Regex {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    quota_regex(&RE, r"(?i)usage l[iİı]m[iİı]t reached\|([0-9]{9,11})")
}

fn reset_json_num_re() -> &'static regex::Regex {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    quota_regex(&RE, r#"(?i)"resets_?at"\s*:\s*([0-9]{9,11})"#)
}

fn reset_json_str_re() -> &'static regex::Regex {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    quota_regex(&RE, r#"(?i)"resets_?at"\s*:\s*"([^"\n]{1,64})""#)
}

fn reset_try_again_re() -> &'static regex::Regex {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    quota_regex(&RE, r"(?i)\btry aga[iİı]n (at|[iİı]n)\s+([^\n;|]{1,120})")
}

fn reset_resets_re() -> &'static regex::Regex {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    quota_regex(
        &RE,
        r"(?i)\bresets?\s+(?:(at|on|[iİı]n)\s+)?([^\n;|]{1,120})",
    )
}

/// `_epoch_iso`: `datetime.fromtimestamp(n, tz=utc).isoformat()`.
fn epoch_iso(raw: &str) -> Option<String> {
    let secs: i64 = raw.parse().ok()?;
    let at = chrono::DateTime::<chrono::Utc>::from_timestamp(secs, 0)?;
    Some(at.format("%Y-%m-%dT%H:%M:%S+00:00").to_string())
}

/// `_clean_reset_text`.
fn clean_reset_text(value: &str) -> String {
    let value = match value.find(". ") {
        Some(cut) => &value[..cut],
        None => value,
    };
    py_strip(py_strip(value).trim_end_matches('.')).to_string()
}

/// `extract_quota_reset` (`diagnostics.py`): the reset time as the
/// provider reported it; epochs become ISO-8601 UTC, wording is kept.
pub fn extract_quota_reset(detail: &str) -> Option<String> {
    for re in [reset_epoch_re(), reset_json_num_re()] {
        if let Some(caps) = re.captures(detail) {
            return epoch_iso(&caps[1]);
        }
    }
    if let Some(caps) = reset_json_str_re().captures(detail) {
        let value = py_strip(&caps[1]);
        if !value.is_empty() {
            return Some(value.to_string());
        }
    }
    for re in [reset_try_again_re(), reset_resets_re()] {
        let Some(caps) = re.captures(detail) else {
            continue;
        };
        let value = clean_reset_text(caps.get(2).map_or("", |m| m.as_str()));
        if value.is_empty() {
            continue;
        }
        let lead = caps.get(1).map_or("", |m| m.as_str()).to_lowercase();
        if lead == "in" {
            return Some(format!("in {value}"));
        }
        return Some(value);
    }
    None
}

/// `extract_quota_message` (`diagnostics.py`): the first line the quota
/// classifier rule matches, with the runner's assembly prefixes removed.
pub fn extract_quota_message(detail: &str) -> Option<String> {
    for line in split_lines(detail) {
        let mut cleaned = py_strip(line);
        if let Some(rest) = cleaned.strip_prefix("- ") {
            cleaned = py_strip(rest);
        }
        for prefix in QUOTA_LINE_PREFIXES {
            if let Some(rest) = cleaned.strip_prefix(prefix) {
                cleaned = py_strip(rest);
            }
        }
        if !cleaned.is_empty() && crate::runner_runs::failure::matches_quota_text(cleaned) {
            return Some(cleaned.chars().take(QUOTA_MESSAGE_MAX_CHARS).collect());
        }
    }
    None
}

/// `_single_line`: `" ".join(value.split())`.
fn single_line(value: &str) -> String {
    value
        .split(|c: char| c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c))
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// `_enrich_quota_error` (`diagnostics.py`).
fn enrich_quota_error(detail: &str, runner: Option<&RunnerInfo>, model: Option<&str>) -> String {
    let provider = infer_agent_label(runner, Some(detail), model);
    let runner_name = single_line(runner.and_then(|r| r.name).unwrap_or(""));
    let resets_at = extract_quota_reset(detail);
    let message = extract_quota_message(detail);

    let mut subject = if provider.is_empty() {
        "the AI agent".to_string()
    } else {
        provider.to_string()
    };
    if !runner_name.is_empty() {
        subject = format!("{subject} on runner \"{runner_name}\"");
    }
    let reset_clause = match &resets_at {
        Some(at) => format!("resets at {at}"),
        None => "reset time not reported".to_string(),
    };
    let or = |value: &str, missing: &'static str| -> String {
        if value.is_empty() {
            missing.to_string()
        } else {
            value.to_string()
        }
    };
    format!(
        "{QUOTA_HEADER_PREFIX} {subject}; {reset_clause}.\n{QUOTA_FIELD_PROVIDER}{}\n{QUOTA_FIELD_RUNNER}{}\n{QUOTA_FIELD_RESETS}{}\n{QUOTA_FIELD_MESSAGE}{}\n\n{ENRICHED_RAW_ERROR_MARKER}\n{detail}",
        or(provider, QUOTA_UNKNOWN),
        or(&runner_name, QUOTA_UNKNOWN),
        or(resets_at.as_deref().unwrap_or(""), QUOTA_NOT_REPORTED),
        or(message.as_deref().unwrap_or(""), QUOTA_NOT_REPORTED),
    )
}

/// `quota_context` (`diagnostics.py`): parsed from the enriched header
/// when present, otherwise extracted from the raw text.
pub fn quota_context(detail: &str) -> QuotaContext {
    if detail.starts_with(QUOTA_HEADER_PREFIX) && detail.contains(ENRICHED_RAW_ERROR_MARKER) {
        let header = detail.split(ENRICHED_RAW_ERROR_MARKER).next().unwrap_or("");
        let prefixes = [
            QUOTA_FIELD_PROVIDER,
            QUOTA_FIELD_RUNNER,
            QUOTA_FIELD_RESETS,
            QUOTA_FIELD_MESSAGE,
        ];
        let mut fields: [Option<String>; 4] = Default::default();
        for line in split_lines(header) {
            for (slot, prefix) in fields.iter_mut().zip(prefixes) {
                if slot.is_none() {
                    if let Some(rest) = line.strip_prefix(prefix) {
                        *slot = Some(py_strip(rest).to_string());
                    }
                }
            }
        }
        let value = |slot: &Option<String>, missing: &str| -> Option<String> {
            match slot.as_deref() {
                None | Some("") => None,
                Some(v) if v == missing => None,
                Some(v) => Some(v.to_string()),
            }
        };
        return QuotaContext {
            provider: value(&fields[0], QUOTA_UNKNOWN),
            runner_name: value(&fields[1], QUOTA_UNKNOWN),
            resets_at: value(&fields[2], QUOTA_NOT_REPORTED),
            provider_message: value(&fields[3], QUOTA_NOT_REPORTED),
        };
    }
    QuotaContext {
        provider: None,
        runner_name: None,
        resets_at: extract_quota_reset(detail),
        provider_message: extract_quota_message(detail),
    }
}

/// `_quota_action` (`diagnostics.py`).
fn quota_action(quota: &QuotaContext) -> String {
    let mut subject = match &quota.provider {
        Some(provider) => format!("The {provider} account"),
        None => "The provider account".to_string(),
    };
    if let Some(runner_name) = &quota.runner_name {
        subject = format!("{subject} on runner \"{runner_name}\"");
    }
    let reset_clause = match &quota.resets_at {
        Some(at) => format!(" (resets {at})"),
        None => String::new(),
    };
    format!(
        "{subject} is out of quota or credits{reset_clause}. Add credits or raise the limit, then re-run."
    )
}

/// `_diagnostic_from_reason` (`diagnostics.py`, PDASHOSS01-183).
fn diagnostic_from_reason(reason: &str, detail: &str) -> Option<RunErrorDiagnostic> {
    let (kind, source, source_label, action) = reason_display(reason)?;
    let summary = first_non_empty_line(detail);
    let agent_label = agent_label_from_enriched_error(detail);
    let action = if kind == RunErrorKind::AgentAuthentication {
        let action_agent = if agent_label.is_empty() {
            "the agent CLI"
        } else {
            agent_label.as_str()
        };
        format!("Re-authenticate {action_agent} on the runner machine, then restart the Open Dash runner.")
    } else {
        action.to_string()
    };
    let source_label = if source == RunErrorSource::Agent && !agent_label.is_empty() {
        agent_label.clone()
    } else {
        source_label.to_string()
    };
    let (action, source_label, quota) = if reason == QUOTA_REASON {
        let quota = quota_context(detail);
        let source_label = quota.provider.clone().unwrap_or(source_label);
        (quota_action(&quota), source_label, Some(quota))
    } else {
        (action, source_label, None)
    };
    Some(RunErrorDiagnostic {
        source,
        source_label,
        kind,
        summary,
        action,
        failure_reason: Some(reason.to_string()),
        quota,
    })
}

/// `classify_run_error(error, failure_reason=…)` (`diagnostics.py`,
/// PDASHOSS01-183): a stored canonical reason (stripped, non-empty, known
/// to `_REASON_DISPLAY`) wins — even over an empty error — so display and
/// ticker policy cannot drift; anything else falls back to
/// [`classify_run_error`]'s text rules.
pub fn classify_run_error_for_reason(
    error: Option<&str>,
    failure_reason: Option<&str>,
) -> Option<RunErrorDiagnostic> {
    let detail = py_strip(error.unwrap_or(""));
    let reason = py_strip(failure_reason.unwrap_or(""));
    if !reason.is_empty() {
        if let Some(diagnostic) = diagnostic_from_reason(reason, detail) {
            return Some(diagnostic);
        }
    }
    classify_run_error(error)
}

/// The serializer's `error_diagnostic` field (`serializers.py:266-272`):
/// list views skip the classifier's per-row scans and render `None`;
/// detail views pass the run's stored `failure_reason`.
pub fn error_diagnostic(
    error: Option<&str>,
    failure_reason: Option<&str>,
    is_list: bool,
) -> Option<RunErrorDiagnostic> {
    if is_list {
        None
    } else {
        classify_run_error_for_reason(error, failure_reason)
    }
}

/// Add operator guidance before persisting known agent failures
/// (`diagnostics.py:149-170`): empty and already-enriched errors pass
/// through (stripped); only `agent_authentication` is enriched.
pub fn enrich_run_error(
    error: Option<&str>,
    runner: Option<&RunnerInfo>,
    model: Option<&str>,
) -> String {
    enrich_run_error_for_reason(error, runner, model, None)
}

/// `enrich_run_error(error, runner=…, model=…, failure_reason=…)`
/// (`diagnostics.py`, PDASHOSS01-435): the write path passes the reason it
/// just classified; a provider-quota failure gets the quota header naming
/// the provider, runner, reset time and provider message.
pub fn enrich_run_error_for_reason(
    error: Option<&str>,
    runner: Option<&RunnerInfo>,
    model: Option<&str>,
    failure_reason: Option<&str>,
) -> String {
    let detail = py_strip(error.unwrap_or(""));
    if detail.is_empty() || detail.contains(ENRICHED_RAW_ERROR_MARKER) {
        return detail.to_string();
    }
    if py_strip(failure_reason.unwrap_or("")) == QUOTA_REASON {
        return enrich_quota_error(detail, runner, model);
    }
    let diagnostic = classify_run_error(Some(detail));
    match diagnostic {
        Some(d) if d.kind == RunErrorKind::AgentAuthentication => {}
        _ => return detail.to_string(),
    }
    let agent_label = infer_agent_label(runner, Some(detail), model);
    let auth_subject = if agent_label.is_empty() {
        "AI agent auth".to_string()
    } else {
        format!("{agent_label} auth")
    };
    let agent_command = if agent_label.is_empty() {
        "the AI agent"
    } else {
        agent_label
    };
    format!(
        "{}\nAI agent: {auth_subject} appears expired or invalid. Go to the {} and re-authenticate {agent_command}, then restart the Open Dash runner.\n\n{ENRICHED_RAW_ERROR_MARKER}\n{detail}",
        auth_header(detail),
        runner_location(runner),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    static FIXTURE: &str =
        include_str!("../../../../fixtures/runner_runs/fx-run-01-types-pure.golden.json");

    fn fixture() -> Value {
        serde_json::from_str(FIXTURE).expect("fixture parses")
    }

    fn diag_section(fx: &Value) -> &serde_json::Map<String, Value> {
        fx.get("diagnostics")
            .and_then(Value::as_object)
            .expect("diagnostics section")
    }

    fn runner<'a>(
        name: Option<&'a str>,
        host_label: Option<&'a str>,
        capabilities: Option<&'a Value>,
        dev_machine: Option<DevMachineInfo<'a>>,
    ) -> RunnerInfo<'a> {
        RunnerInfo {
            name,
            host_label,
            capabilities,
            dev_machine,
        }
    }

    #[test]
    fn infer_agent_label_replays_fixture_vectors() {
        let fx = fixture();
        let vectors = diag_section(&fx)
            .get("infer_agent_label")
            .and_then(Value::as_array)
            .expect("infer vectors");
        assert_eq!(vectors.len(), 17);
        let caps_executor = json!({"executor": "codex"});
        let caps_list = json!(["cursor_agent"]);
        let caps_nested = json!({"a": {"b": ["openclaw"]}});
        let caps_cursor = json!(["cursor"]);
        let caps_codex = json!(["codex"]);
        // (case, runner, error, model, expected-out from the fixture)
        let r_codex = runner(Some(""), Some(""), Some(&caps_executor), None);
        let r_list = runner(Some(""), Some(""), Some(&caps_list), None);
        let r_nested = runner(Some(""), Some(""), Some(&caps_nested), None);
        let r_grok = runner(Some("grok-runner-1"), Some(""), None, None);
        let r_museum = runner(Some("museum-host"), Some(""), None, None);
        let r_muse = runner(Some("muse_code daemon"), Some(""), None, None);
        let r_host = runner(Some(""), Some("My Claude box"), None, None);
        let r_plain = runner(Some("plain"), Some(""), None, None);
        let r_model_caps = runner(Some(""), Some(""), Some(&caps_cursor), None);
        let r_caps_name = runner(Some("cursor box"), Some(""), Some(&caps_codex), None);
        let r_name_host = runner(Some("codex"), Some("cursor"), None, None);
        type InferCase<'x> = (
            &'x str,
            Option<&'x RunnerInfo<'x>>,
            Option<&'x str>,
            Option<&'x str>,
        );
        let cases: &[InferCase] = &[
            ("model-claude", None, None, Some("claude-opus-4-5")),
            ("model-grok-weak", None, None, Some("grok-4.3")),
            ("model-empty", None, None, None),
            ("caps-codex", Some(&r_codex), None, None),
            ("caps-list", Some(&r_list), None, None),
            ("caps-nested", Some(&r_nested), None, None),
            ("runner-name-grok", Some(&r_grok), None, None),
            ("runner-name-museum", Some(&r_museum), None, None),
            ("runner-name-muse-code", Some(&r_muse), None, None),
            ("host-label", Some(&r_host), None, None),
            ("error-fallback", None, Some("claude crashed"), None),
            (
                "error-path-mention",
                Some(&r_plain),
                Some("/Users/claude/x failed"),
                None,
            ),
            (
                "precedence-model-over-caps",
                Some(&r_model_caps),
                None,
                Some("codex"),
            ),
            ("precedence-caps-over-name", Some(&r_caps_name), None, None),
            ("precedence-name-over-host", Some(&r_name_host), None, None),
            ("nothing", None, None, None),
            ("runner-none", None, Some(""), None),
        ];
        for (v, (case, r, err, model)) in vectors.iter().zip(cases.iter()) {
            assert_eq!(
                v.get("case").and_then(Value::as_str),
                Some(*case),
                "case order"
            );
            let expected = v.get("out").and_then(Value::as_str).expect("out");
            assert_eq!(
                infer_agent_label(*r, *err, *model),
                expected,
                "infer_agent_label({case})"
            );
        }
    }

    #[test]
    fn enrich_run_error_replays_fixture_vectors() {
        let fx = fixture();
        let vectors = diag_section(&fx)
            .get("enrich_run_error")
            .and_then(Value::as_array)
            .expect("enrich vectors");
        assert_eq!(vectors.len(), 8);
        let r_auth = runner(
            Some("r1"),
            Some(""),
            None,
            Some(DevMachineInfo {
                label: Some("mac"),
                host_label: None,
            }),
        );
        for v in vectors {
            let case = v.get("case").and_then(Value::as_str).unwrap_or("?");
            let input = v.get("in").and_then(Value::as_str).unwrap_or("");
            let expected = v.get("out").and_then(Value::as_str).expect("out");
            let actual = match case {
                "auth-with-runner" => enrich_run_error(Some(input), Some(&r_auth), None),
                "auth-with-model" => enrich_run_error(Some(input), None, Some("codex-mini")),
                _ => enrich_run_error(Some(input), None, None),
            };
            assert_eq!(actual, expected, "enrich_run_error({case})");
        }
    }

    /// Unescape a Python string literal body (`\\n` → newline, …).
    fn unescape_py(body: &str) -> String {
        let mut out = String::with_capacity(body.len());
        let mut chars = body.chars();
        while let Some(ch) = chars.next() {
            if ch != '\\' {
                out.push(ch);
                continue;
            }
            match chars.next() {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some('r') => out.push('\r'),
                Some('\\') => out.push('\\'),
                Some('\'') => out.push('\''),
                Some('"') => out.push('"'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        }
        out
    }

    /// The fixture records classify inputs as Python reprs; `None`/`[]`
    /// both classify as `None` (`(value or "").strip()` is empty).
    fn classify_input(repr: &str) -> Option<String> {
        match repr {
            "None" | "[]" => None,
            s if s.starts_with('\'') && s.ends_with('\'') && s.len() >= 2 => {
                Some(unescape_py(&s[1..s.len() - 1]))
            }
            other => panic!("unmapped classify repr {other}"),
        }
    }

    #[test]
    fn classify_run_error_replays_fixture_vectors_in_order() {
        let fx = fixture();
        let vectors = diag_section(&fx)
            .get("classify_run_error")
            .and_then(Value::as_array)
            .expect("classify vectors");
        assert_eq!(vectors.len(), 18);
        for v in vectors {
            let input = v.get("in").and_then(Value::as_str).expect("in repr");
            let expected = v.get("out").expect("out");
            let parsed = classify_input(input);
            let actual = classify_run_error(parsed.as_deref());
            let actual_value = actual
                .map(|d| serde_json::to_value(&d).expect("serializes"))
                .unwrap_or(Value::Null);
            assert_eq!(&actual_value, expected, "classify_run_error({input})");
            if let Some(obj) = actual_value.as_object() {
                let keys: Vec<&str> = obj.keys().map(String::as_str).collect();
                assert_eq!(
                    keys,
                    ["source", "source_label", "kind", "summary", "action"],
                    "diagnostic key order"
                );
            }
        }
    }

    #[test]
    fn error_diagnostic_list_flag_skips_classifier() {
        let err = Some("Invalid authentication credentials for model");
        assert!(error_diagnostic(err, None, true).is_none());
        let detail = error_diagnostic(err, None, false).expect("detail classifies");
        assert_eq!(detail.kind, RunErrorKind::AgentAuthentication);
        assert!(error_diagnostic(None, None, false).is_none());
        assert!(error_diagnostic(err, None, true).is_none());
        assert!(error_diagnostic(None, Some("timeout"), true).is_none());
        let stored = error_diagnostic(None, Some("timeout"), false).expect("reason classifies");
        assert_eq!(stored.kind, RunErrorKind::AgentStalled);
        assert_eq!(stored.failure_reason.as_deref(), Some("timeout"));
    }

    #[test]
    fn classify_for_reason_replays_fx_run_10() {
        let fx: Value = serde_json::from_str(include_str!(
            "../../../../fixtures/runner_runs/fx-run-10-failure.golden.json"
        ))
        .expect("FX-RUN-10 parses");
        let rows = fx["diagnostics"].as_array().expect("diagnostics rows");
        assert_eq!(rows.len(), 216);
        for row in rows {
            let error = row["error"].as_str().expect("error");
            let reason = row["failure_reason"].as_str().expect("reason");
            let actual = classify_run_error_for_reason(Some(error), Some(reason))
                .map(|d| serde_json::to_value(&d).expect("serializes"))
                .unwrap_or(Value::Null);
            assert_eq!(
                actual, row["out"],
                "classify_run_error({error:?}, {reason:?})"
            );
            if let Some(obj) = actual.as_object() {
                // Key order is the Python dict order, `failure_reason` last.
                let keys: Vec<&str> = obj.keys().map(String::as_str).collect();
                let expected: Vec<&str> = row["out"]
                    .as_object()
                    .expect("object")
                    .keys()
                    .map(String::as_str)
                    .collect();
                assert_eq!(keys, expected, "key order");
            }
        }
    }

    fn fx_run_10() -> Value {
        serde_json::from_str(include_str!(
            "../../../../fixtures/runner_runs/fx-run-10-failure.golden.json"
        ))
        .expect("FX-RUN-10 parses")
    }

    #[test]
    fn quota_reset_replays_fx_run_10() {
        // PDASHOSS01-435: `extract_quota_reset` vectors.
        let fx = fx_run_10();
        let rows = fx["quota_reset"].as_array().expect("quota_reset rows");
        assert!(!rows.is_empty());
        for row in rows {
            let raw = row["raw"].as_str().expect("raw");
            let expected = row["out"].as_str().map(str::to_string);
            assert_eq!(
                extract_quota_reset(raw),
                expected,
                "extract_quota_reset({raw:?})"
            );
        }
    }

    #[test]
    fn quota_enrich_replays_fx_run_10() {
        // PDASHOSS01-435: `enrich_run_error(failure_reason=...)` and the
        // `quota` diagnostic read back from the enriched error.
        let fx = fx_run_10();
        let rows = fx["quota_enrich"].as_array().expect("quota_enrich rows");
        assert!(!rows.is_empty());
        for row in rows {
            let case = row["case"].as_str().expect("case");
            let raw = row["raw"].as_str().expect("raw");
            let reason = row["reason"]
                .as_str()
                .unwrap_or("agent_error.provider_quota_limit");
            let caps = row["runner"]["capabilities"].clone();
            let runner_name = row["runner"]["name"].as_str();
            let info = runner_name.map(|name| RunnerInfo {
                name: Some(name),
                host_label: Some(""),
                capabilities: Some(&caps),
                dev_machine: None,
            });
            let enriched = enrich_run_error_for_reason(
                Some(raw),
                info.as_ref(),
                row["model"].as_str(),
                Some(reason),
            );
            assert_eq!(
                enriched,
                row["out"].as_str().expect("out"),
                "enrich({case})"
            );
            if row["diagnostic"].is_null() {
                continue;
            }
            let diagnostic = classify_run_error_for_reason(Some(&enriched), Some(reason))
                .map(|d| serde_json::to_value(&d).expect("serializes"))
                .unwrap_or(Value::Null);
            assert_eq!(diagnostic, row["diagnostic"], "diagnostic({case})");
        }
    }

    #[test]
    fn quota_key_is_absent_for_other_reasons() {
        let d =
            classify_run_error_for_reason(Some("boom"), Some("agent_error.provider_server_error"))
                .expect("classifies");
        let value = serde_json::to_value(&d).expect("serializes");
        assert!(value.get("quota").is_none());
    }

    #[test]
    fn engine_start_timeout_diagnostic_names_the_runner() {
        // NEWPIDASH-420: the stored start-timeout reason renders as a
        // runner-side lifecycle diagnostic (not "Unknown"), so the failure
        // comment says what happened and that the retry was free.
        let detail = classify_run_error_for_reason(
            Some("timed out waiting for muse exec's run.lifecycle.started record: deadline has elapsed"),
            Some("agent_start_timeout"),
        )
        .expect("classifies");
        assert_eq!(detail.source, RunErrorSource::PidashRunner);
        assert_eq!(detail.kind, RunErrorKind::RunnerLifecycle);
        assert_eq!(
            detail.failure_reason.as_deref(),
            Some("agent_start_timeout")
        );
        assert!(detail.action.contains("Retried automatically"));
    }

    #[test]
    fn runner_gone_classifies_as_runner_registration() {
        // PDASHOSS01-306: the daemon surfaces `runner_gone` the same way as
        // `runner_not_found` (`diagnostics.py:212`).
        let detail = classify_run_error(Some("bootstrap failed: runner_gone")).expect("classifies");
        assert_eq!(detail.source, RunErrorSource::PidashCloud);
        assert_eq!(detail.source.value(), "opendash_cloud");
        assert_eq!(detail.kind, RunErrorKind::RunnerRegistration);
        assert_eq!(detail.summary, "bootstrap failed: runner_gone");
    }

    #[test]
    fn run_error_source_emits_open_dash_and_accepts_legacy_wire_values() {
        assert_eq!(
            serde_json::to_string(&RunErrorSource::PidashCloud).unwrap(),
            "\"opendash_cloud\""
        );
        assert_eq!(
            serde_json::to_string(&RunErrorSource::PidashRunner).unwrap(),
            "\"opendash_runner\""
        );
        assert_eq!(
            serde_json::from_str::<RunErrorSource>("\"opendash_cloud\"").unwrap(),
            RunErrorSource::PidashCloud
        );
        assert_eq!(
            serde_json::from_str::<RunErrorSource>("\"pidash_cloud\"").unwrap(),
            RunErrorSource::PidashCloud
        );
        assert_eq!(
            serde_json::from_str::<RunErrorSource>("\"opendash_runner\"").unwrap(),
            RunErrorSource::PidashRunner
        );
        assert_eq!(
            serde_json::from_str::<RunErrorSource>("\"pidash_runner\"").unwrap(),
            RunErrorSource::PidashRunner
        );
    }

    #[test]
    fn diagnostics_match_python_edges() {
        // Verified against the live Python functions before encoding.
        // splitlines boundaries in the summary (not just \n).
        assert_eq!(classify_run_error(Some("a\rb")).expect("d").summary, "a");
        assert_eq!(classify_run_error(Some("x\r\ny")).expect("d").summary, "x");
        assert_eq!(classify_run_error(Some("p\x0bq")).expect("d").summary, "p");
        // Lowercase-expansion slice recovery (İ lowercases to two chars).
        assert_eq!(agent_label_from_enriched_error("AI agent: İ auth x"), "İ");
        // Word-boundary labels.
        assert_eq!(match_agent_label("museum-host", false), "");
        assert_eq!(match_agent_label("amused box", false), "");
        assert_eq!(match_agent_label("muse", false), "Muse Code");
        assert_eq!(match_agent_label("grokking", false), "");
        assert_eq!(match_agent_label("my_grok", false), "");
        assert_eq!(match_agent_label("a grok b", false), "Grok");
        assert_eq!(
            match_agent_label("antigravity run failed", false),
            "Antigravity"
        );
        assert_eq!(match_agent_label("antigravity", true), "");
        assert_eq!(match_agent_label("grok-4.3", true), "");
        // Auth header: first 401/403 wins; bare otherwise.
        assert_eq!(auth_header("error 4010 bad"), "authentication_failed");
        assert_eq!(auth_header("403 then 401"), "403 authentication_failed");
        // strip() parity incl. U+001C..=U+001F.
        assert_eq!(py_strip("\u{1c}y\u{1d}"), "y");
        assert!(classify_run_error(Some(" \u{1c} ")).is_none());
        // Runner-location branches.
        let none = runner_location(None);
        assert_eq!(none, "dev machine");
        let r = runner(Some("r1"), Some("h1"), None, None);
        assert_eq!(
            runner_location(Some(&r)),
            "dev machine \"h1\" for runner \"r1\""
        );
        let r = runner(Some("r1"), Some(""), None, None);
        assert_eq!(runner_location(Some(&r)), "dev machine for runner \"r1\"");
        let r = runner(Some(""), Some("h1"), None, None);
        assert_eq!(runner_location(Some(&r)), "dev machine \"h1\"");
        let r = runner(
            Some(""),
            Some(""),
            None,
            Some(DevMachineInfo {
                label: None,
                host_label: Some("mh"),
            }),
        );
        assert_eq!(runner_location(Some(&r)), "dev machine \"mh\"");
    }
}

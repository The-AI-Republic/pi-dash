//! Observability scalars for the per-active-run snapshot the runner sends
//! to the cloud on every poll. Designed to be agent-agnostic and
//! presentation-only; the cloud watchdog and the web UI consume these as
//! descriptive scalars (`.ai_design/runner_agent_bridge/design.md` §4.1).

use crate::agent::BridgeEvent;

// `TokenUsage` moved to the shared `opendash-ipc` crate (PDASHOSS01-158) as a
// field of the `ObservabilitySnapshot` wire type; re-exported here so every
// `daemon::observability::TokenUsage` call site is unchanged.
pub use opendash_ipc::dto::TokenUsage;

/// Maximum length for `last_event_kind` — matches the cloud's
/// `RunnerLiveState.last_event_kind` column.
pub const KIND_MAX: usize = 64;

/// Maximum length for `last_event_summary` — matches the cloud's
/// `RunnerLiveState.last_event_summary` column.
pub const SUMMARY_MAX: usize = 200;

/// Classify a `BridgeEvent` into a short kind label, for the live-state
/// `last_event_kind` field. Length-capped to `KIND_MAX`.
pub fn kind_of(event: &BridgeEvent) -> String {
    let raw = match event {
        BridgeEvent::RunStarted { .. } => "run/started".to_string(),
        BridgeEvent::Raw { method, .. } => method.clone(),
        BridgeEvent::ApprovalRequest { .. } => "approval/request".to_string(),
        BridgeEvent::AwaitingReauth { .. } => "auth/awaiting_reauth".to_string(),
        BridgeEvent::Completed { .. } => "run/completed".to_string(),
        BridgeEvent::Failed { .. } => "run/failed".to_string(),
    };
    truncate(&raw, KIND_MAX)
}

/// Build a structure-only one-line summary of a `BridgeEvent` for the
/// live-state `last_event_summary` field. This must NEVER include prompt
/// text, model output, or file content — only method names, ids,
/// durations, exit codes. Length-capped to `SUMMARY_MAX`.
///
/// Returns `String` rather than `Option<String>` because every variant
/// produces a non-empty summary today; callers that want to defer
/// stamping (e.g. on a quiet idle tick) should not call this in the
/// first place.
pub fn summary_of(event: &BridgeEvent) -> String {
    let raw = match event {
        BridgeEvent::RunStarted { thread_id, .. } => {
            format!("run started thread={thread_id}")
        }
        BridgeEvent::Raw { method, .. } => {
            // Only the method name and an opaque tag for the params shape.
            // Never inline `params` content — those carry user prompts and
            // model output for many codex methods.
            format!("raw method={method}")
        }
        BridgeEvent::ApprovalRequest {
            approval_id, kind, ..
        } => {
            format!("approval request id={approval_id} kind={kind:?}")
        }
        BridgeEvent::AwaitingReauth { .. } => "awaiting reauth".to_string(),
        BridgeEvent::Completed { .. } => "run completed".to_string(),
        BridgeEvent::Failed { reason, .. } => {
            format!("run failed reason={reason:?}")
        }
    };
    truncate(&raw, SUMMARY_MAX)
}

fn truncate(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    // Truncate on a char boundary.
    let mut end = max;
    while !s.is_char_boundary(end) && end > 0 {
        end -= 1;
    }
    s[..end].to_string()
}

/// A token-usage frame, split into the counters the agent reported for the
/// whole thread so far and — when the protocol reports it — the most recent
/// model request on its own. `cumulative.raw` holds the reported usage object
/// verbatim.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenUsageFrame {
    pub cumulative: TokenUsage,
    pub last: Option<TokenUsage>,
}

/// Best-effort parser for a token-usage Raw frame. Returns `None` if the
/// method isn't a usage frame or the params don't carry input and output
/// counts. Failures are non-fatal — the supervisor just skips the frame.
///
/// Accepts the shapes seen on the wire:
///   - `thread/tokenUsage/updated` (codex app-server v2, what the bundled
///     engine emits): `{ "tokenUsage": { "total": {...}, "last": {...} } }`
///     with camelCase counters (`inputTokens`, `cachedInputTokens`, …).
///   - `codex/event/token_count`: `{ "msg": { "info": { "total_token_usage":
///     {...}, "last_token_usage": {...} } } }` (or `info` at the top level),
///     and the older `{ "usage": {...} }` / flat snake_case forms.
///
/// `total_tokens` is optional: when the agent omits it the total is
/// `input + output`. Everything else in the usage object is kept under
/// `raw` so the cloud can store counters we don't model yet.
pub fn parse_token_usage(method: &str, params: &serde_json::Value) -> Option<TokenUsageFrame> {
    let (container, cumulative, last) = match method {
        "thread/tokenUsage/updated" => {
            let container = params.get("tokenUsage")?;
            (container, container.get("total")?, container.get("last"))
        }
        "codex/event/token_count" => {
            let info = params
                .get("msg")
                .and_then(|m| m.get("info"))
                .or_else(|| params.get("info"));
            match info {
                Some(info) => (
                    info,
                    info.get("total_token_usage")?,
                    info.get("last_token_usage"),
                ),
                None => {
                    let usage = params.get("usage").unwrap_or(params);
                    (usage, usage, None)
                }
            }
        }
        _ => return None,
    };
    let mut cumulative = usage_counters(cumulative)?;
    cumulative.raw = Some(container.clone());
    Some(TokenUsageFrame {
        cumulative,
        last: last.and_then(usage_counters),
    })
}

/// Map one provider usage object onto the canonical counters. Mirrors the
/// cloud's `pi_dash.runner.services.usage.normalize_usage` — keep the key
/// lists in sync.
fn usage_counters(usage: &serde_json::Value) -> Option<TokenUsage> {
    let pick = |keys: &[&str]| {
        keys.iter()
            .find_map(|k| usage.get(*k).and_then(|v| v.as_u64()))
    };
    let nested = |outer: &str, inner: &str| {
        usage
            .get(outer)
            .and_then(|o| o.get(inner))
            .and_then(|v| v.as_u64())
    };
    let mut input = pick(&["inputTokens", "input_tokens", "prompt_tokens"])?;
    let output = pick(&["outputTokens", "output_tokens", "completion_tokens"])?;
    let cache_read = pick(&[
        "cachedInputTokens",
        "cached_input_tokens",
        "cache_read_input_tokens",
    ])
    .or_else(|| nested("prompt_tokens_details", "cached_tokens"))
    .or_else(|| nested("input_tokens_details", "cached_tokens"));
    let cache_write = pick(&[
        "cacheWriteInputTokens",
        "cache_write_input_tokens",
        "cache_creation_input_tokens",
    ]);
    let reasoning = pick(&["reasoningOutputTokens", "reasoning_output_tokens"])
        .or_else(|| nested("completion_tokens_details", "reasoning_tokens"))
        .or_else(|| nested("output_tokens_details", "reasoning_tokens"));
    // Anthropic reports cache reads / writes *beside* `input_tokens` rather
    // than inside it; fold them in so `input` means the same thing for every
    // provider.
    if usage.get("cache_read_input_tokens").is_some()
        || usage.get("cache_creation_input_tokens").is_some()
    {
        input = input
            .saturating_add(cache_read.unwrap_or(0))
            .saturating_add(cache_write.unwrap_or(0));
    }
    let total = pick(&["totalTokens", "total_tokens"]).unwrap_or(input.saturating_add(output));
    Some(TokenUsage {
        input,
        output,
        total,
        cache_read,
        cache_write,
        reasoning,
        raw: None,
    })
}

/// Turns thread-cumulative usage frames into this run's usage.
///
/// Codex reports usage for the whole thread. Every issue run starts a fresh
/// agent session (no run resumes another run's thread), so the thread total
/// normally starts at zero. The baseline still guards against a first frame
/// that already carries earlier thread usage, so a run never reports tokens
/// it did not spend and workspace rollups do not double count. The baseline
/// is the thread total *before* the first request seen in this run
/// (`cumulative - last` on the first frame); when a frame carries no
/// per-request figure the baseline is zero, i.e. the counters are taken as-is.
#[derive(Debug, Default)]
pub struct RunTokenMeter {
    baseline: Option<TokenUsage>,
}

impl RunTokenMeter {
    pub fn observe(&mut self, frame: TokenUsageFrame) -> TokenUsage {
        let TokenUsageFrame { cumulative, last } = frame;
        let baseline = self.baseline.get_or_insert_with(|| match &last {
            Some(last) => subtract(&cumulative, last),
            None => TokenUsage::default(),
        });
        let mut usage = subtract(&cumulative, baseline);
        usage.raw = cumulative.raw;
        usage
    }
}

fn subtract(a: &TokenUsage, b: &TokenUsage) -> TokenUsage {
    let opt = |a: Option<u64>, b: Option<u64>| a.map(|a| a.saturating_sub(b.unwrap_or(0)));
    TokenUsage {
        input: a.input.saturating_sub(b.input),
        output: a.output.saturating_sub(b.output),
        total: a.total.saturating_sub(b.total),
        cache_read: opt(a.cache_read, b.cache_read),
        cache_write: opt(a.cache_write, b.cache_write),
        reasoning: opt(a.reasoning, b.reasoning),
        raw: None,
    }
}

/// Plain-data extract of a shell command the agent kicked off. Mirrors
/// `crate::daemon::state::ExecCommandSnapshot`'s shape sans the
/// timestamp (which the caller stamps with `Utc::now()`). Decoupling
/// the parser shape from `StateHandle` lets us unit-test the dispatch
/// logic without any tokio runtime.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecCommandHint {
    pub command: String,
    pub cwd: Option<String>,
    pub tool_call_id: Option<String>,
}

/// Plain-data extract for a command-tool completion. Kept separate from
/// [`ExecCommandHint`] because some protocols echo only the tool id on
/// completion, not the command text.
///
/// `tool_call_id` is non-optional: completion events without an id cannot
/// be matched against any stored command, so we drop them at parse time
/// rather than carrying a `None` that would force every consumer to
/// re-decide what to do with it. `success` is best-effort — `Some(true)`
/// for a clean completion, `Some(false)` for a non-success terminal state
/// (codex `failed` status or Claude `is_error: true`), `None` when the
/// protocol frame doesn't surface an outcome.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecCommandCompletionHint {
    pub tool_call_id: String,
    pub success: Option<bool>,
}

/// Single dispatch table for "what shell command did the agent just
/// kick off?" given a `BridgeEvent::Raw` `(method, params)`. Returns
/// `Some` only for the methods we know how to extract a command from
/// today: codex `item/started` (commandExecution items) and Claude
/// `assistant/message` (Bash tool_use blocks). Unit-testable in
/// isolation; the supervisor calls this from `handle_bridge_event`
/// without owning the routing logic itself, so a typo in either method
/// name is caught by tests rather than by silently absent command-tool
/// context in production failures.
pub fn extract_exec_command_hint(
    method: &str,
    params: &serde_json::Value,
) -> Option<ExecCommandHint> {
    match method {
        "item/started" => {
            let item = params.get("item")?;
            if item.get("type").and_then(|v| v.as_str()) != Some("commandExecution") {
                return None;
            }
            if item.get("status").and_then(|v| v.as_str()) != Some("inProgress") {
                return None;
            }
            let command = item.get("command").and_then(|v| v.as_str())?.trim();
            if command.is_empty() {
                return None;
            }
            let cwd = item
                .get("cwd")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
            Some(ExecCommandHint {
                command: command.to_string(),
                cwd,
                tool_call_id: item
                    .get("id")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string()),
            })
        }
        "assistant/message" => parse_claude_bash_tool_use(params),
        _ => None,
    }
}

/// Extract command-tool completions from bridge Raw events. This lets the
/// failure-detail builder say whether the last observed command had already
/// completed before an agent/API failure occurred, and whether it ended
/// cleanly. Claude may echo multiple tool_result blocks in one message, so
/// callers must consider every hint.
///
/// Hints without an explicit tool id are dropped here, not surfaced as
/// `None`: the only useful operation on a completion hint is matching it
/// against a stored command's id, and a `None` id can never match
/// anything meaningful. See also [`crate::daemon::state::StateHandle::note_exec_command_completed`].
pub fn extract_exec_command_completion_hints(
    method: &str,
    params: &serde_json::Value,
) -> Vec<ExecCommandCompletionHint> {
    match method {
        "item/completed" => {
            let Some(item) = params.get("item") else {
                return Vec::new();
            };
            if item.get("type").and_then(|v| v.as_str()) != Some("commandExecution") {
                return Vec::new();
            }
            let Some(tool_call_id) = item.get("id").and_then(|v| v.as_str()) else {
                return Vec::new();
            };
            // Codex item/completed carries a status string. Treat any
            // value other than "completed" (e.g. "failed", "errored") as
            // an unsuccessful terminal — the command did finish, but the
            // failure-detail wording should not call it a clean
            // completion. Missing status leaves success as `None`.
            let success = item
                .get("status")
                .and_then(|v| v.as_str())
                .map(|status| status == "completed");
            vec![ExecCommandCompletionHint {
                tool_call_id: tool_call_id.to_string(),
                success,
            }]
        }
        "user/toolResult" => parse_claude_tool_results(params),
        _ => Vec::new(),
    }
}

/// Best-effort extractor for Bash `tool_use` blocks in a Claude
/// `assistant/message` Raw frame. Returns the last valid Bash command if
/// the message content array contains any `{"type":"tool_use","name":"Bash"}`
/// block with a string `input.command`; `None` otherwise. Used to populate
/// `last_exec_command` for failure-detail enrichment, in parallel with the
/// codex `item/started` / `commandExecution` capture path.
///
/// Other tool_use blocks (Read, Edit, Grep, …) are intentionally ignored
/// — Bash is the call most likely to hang on network / sandbox issues
/// and the only one whose `input.command` resembles a shell command we'd
/// want to surface verbatim. Future tools can be added as new arms if
/// they prove to be common stall sources.
///
/// Last-wins limitation: when a single assistant message carries more
/// than one Bash block, only the trailing one is stored. Earlier Bash
/// calls in the same message are not tracked for completion — if one of
/// them is the call that hangs, the failure-detail will name the wrong
/// command. In practice Claude usually serialises Bash calls across
/// successive messages, so this is a known acceptable loss of fidelity
/// rather than a silent bug.
fn parse_claude_bash_tool_use(message: &serde_json::Value) -> Option<ExecCommandHint> {
    let content = message.get("content")?.as_array()?;
    let mut last_bash: Option<ExecCommandHint> = None;
    for block in content {
        let is_tool_use = block.get("type").and_then(|v| v.as_str()) == Some("tool_use");
        let is_bash = block.get("name").and_then(|v| v.as_str()) == Some("Bash");
        if is_tool_use && is_bash {
            let Some(cmd) = block
                .get("input")
                .and_then(|input| input.get("command"))
                .and_then(|command| command.as_str())
                .map(str::trim)
            else {
                continue;
            };
            if cmd.is_empty() {
                continue;
            }
            last_bash = Some(ExecCommandHint {
                command: cmd.to_string(),
                cwd: None,
                tool_call_id: block
                    .get("id")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string()),
            });
        }
    }
    last_bash
}

/// Pull command-tool completion hints out of a Claude `user/toolResult`
/// raw frame. Blocks without a `tool_use_id` are dropped — they cannot
/// match a stored command. The `is_error` field, when present, drives
/// the `success` flag (`is_error: true` ⇒ `Some(false)`).
fn parse_claude_tool_results(message: &serde_json::Value) -> Vec<ExecCommandCompletionHint> {
    let Some(content) = message.get("content").and_then(|v| v.as_array()) else {
        return Vec::new();
    };
    content
        .iter()
        .filter_map(|block| {
            if block.get("type").and_then(|v| v.as_str()) != Some("tool_result") {
                return None;
            }
            let tool_call_id = block
                .get("tool_use_id")
                .and_then(|v| v.as_str())?
                .to_string();
            let success = block
                .get("is_error")
                .and_then(|v| v.as_bool())
                .map(|is_error| !is_error);
            Some(ExecCommandCompletionHint {
                tool_call_id,
                success,
            })
        })
        .collect()
}

/// Secret-like env names set inline on an observed agent command.
///
/// `PIDASHCONV-75` (tracked by PDASHOSS01-228): agent engines are known to
/// silently drop inline `VAR=value cmd` prefix assignments for secret-looking
/// names — the reporter's `DATABASE_URL=… manage.py migrate` fell back to the
/// default `DATABASE_URL` and migrated the shared postgres database, with no
/// signal anywhere that the value never reached the command. The runner is
/// not in the execution path (it only observes the engine's event stream),
/// so it cannot reject or fix the command — but it can remove the silence.
///
/// Returns the *names* (never the values) of leading `NAME=value` prefix
/// assignments whose name looks secret-like, for every simple command in the
/// pipeline/list: segments split on `&&`, `||`, `;`, `|` and newlines, then
/// leading `[A-Za-z_][A-Za-z0-9_]*=` words scanned until the first
/// non-assignment word (the program). `--flag=value` words never match (the
/// name pattern excludes `-`), and `make VAR=1`-style trailing assignments
/// are ignored — engines scrub the shell *prefix* form, so that is the form
/// worth warning about. Deduplicated, order of first appearance.
pub fn inline_secret_env_names(command: &str) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for segment in command.split(['\n', ';', '|']).flat_map(|s| s.split("&&")) {
        for word in segment.split_whitespace() {
            // `(subshell` / `{ group` openers precede the simple command.
            let word = word.trim_start_matches(['(', '{']);
            if word.is_empty() {
                continue;
            }
            let Some(name) = word.split_once('=').map(|(name, _)| name) else {
                break; // first non-assignment word is the program
            };
            let valid = !name.is_empty()
                && !name.starts_with(|c: char| c.is_ascii_digit())
                && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
            if !valid {
                break;
            }
            if is_secret_like_env_name(name) && !names.iter().any(|n| n == name) {
                names.push(name.to_string());
            }
        }
    }
    names
}

/// Whether an env-var name looks like it carries a credential or a
/// credential-bearing connection string. Substrings cover the classic secret
/// names (and match the default excludes agent engines are known to scrub);
/// suffixes cover connection strings like `DATABASE_URL` / `REDIS_URL` —
/// exactly the names the PIDASHCONV-75 incident saw dropped. An occasional
/// false positive (`BASE_URL=… npm test`) costs one advisory line; a false
/// negative costs a migrate against the wrong database.
fn is_secret_like_env_name(name: &str) -> bool {
    const SUBSTRINGS: &[&str] = &[
        "KEY",
        "SECRET",
        "TOKEN",
        "PASSWORD",
        "PASSWD",
        "CREDENTIAL",
        "AUTH",
    ];
    const SUFFIXES: &[&str] = &["_URL", "_URI", "_DSN"];
    let upper = name.to_ascii_uppercase();
    SUBSTRINGS.iter().any(|s| upper.contains(s)) || SUFFIXES.iter().any(|s| upper.ends_with(s))
}

/// Maximum length for a forwarded agent narrative message. Bounds the
/// mirrored payload so a single very long assistant turn can't balloon a
/// `RunEvents` batch (the cloud additionally caps event payload bytes and
/// truncates, but we cap at the source too to keep the wire small).
pub const AGENT_MESSAGE_TEXT_MAX: usize = 4000;

/// Extract the agent's human-readable narrative — the "let me first explore
/// the original color of the button…" prose a user sees in their terminal
/// when running the agent CLI directly — from a `BridgeEvent::Raw`
/// `(method, params)`. Returns `Some(text)` only for the per-message
/// narrative frames we know how to read today; high-frequency token deltas
/// (`stream_event/*`, codex `*/delta`) are intentionally *not* matched here
/// so they stay compacted and the mirrored event volume stays bounded.
///
/// Unlike [`summary_of`], this DOES surface model output verbatim — that is
/// the whole point of the feature (the agent-run transcript). It is only
/// ever routed to durable run-event records, never to the structure-only
/// observability `last_event_summary` field.
///
/// Agent-agnostic:
///   - Claude: `assistant/message` → concatenated `text` content blocks.
///   - Codex: `item/completed` with an `agentMessage` item → its `text`.
///
/// The result is trimmed and length-capped to [`AGENT_MESSAGE_TEXT_MAX`];
/// an empty or whitespace-only narrative yields `None`.
pub fn extract_agent_message_text(method: &str, params: &serde_json::Value) -> Option<String> {
    let text = match method {
        "assistant/message" => parse_claude_assistant_text(params),
        "item/completed" => parse_codex_agent_message_text(params),
        _ => None,
    }?;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(truncate(trimmed, AGENT_MESSAGE_TEXT_MAX))
}

/// Concatenate the visible `text` content blocks of a Claude
/// `assistant/message` frame into a single narrative string. `thinking` and
/// `tool_use` blocks are intentionally skipped — the former is internal
/// reasoning, the latter is captured through the command-hint path — so the
/// result mirrors the assistant prose a terminal user reads. Blocks are
/// joined with a blank line, matching how the CLI renders successive text
/// segments.
fn parse_claude_assistant_text(message: &serde_json::Value) -> Option<String> {
    let content = message.get("content")?.as_array()?;
    let mut parts: Vec<&str> = Vec::new();
    for block in content {
        if block.get("type").and_then(|v| v.as_str()) != Some("text") {
            continue;
        }
        if let Some(text) = block.get("text").and_then(|v| v.as_str()) {
            let text = text.trim();
            if !text.is_empty() {
                parts.push(text);
            }
        }
    }
    if parts.is_empty() {
        return None;
    }
    Some(parts.join("\n\n"))
}

/// Pull the agent's message text out of a codex `item/completed` frame when
/// the completed item is an `agentMessage`. Command/file-change/reasoning
/// items carry no user-facing narrative and are skipped.
fn parse_codex_agent_message_text(params: &serde_json::Value) -> Option<String> {
    let item = params.get("item")?;
    if item.get("type").and_then(|v| v.as_str()) != Some("agentMessage") {
        return None;
    }
    item.get("text")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cloud::protocol::{ApprovalKind, FailureReason};
    use serde_json::json;
    use uuid::Uuid;

    fn run_id() -> Uuid {
        Uuid::nil()
    }

    #[test]
    fn kind_of_uses_raw_method() {
        let ev = BridgeEvent::Raw {
            run_id: run_id(),
            method: "codex/event/token_count".into(),
            params: json!({}),
        };
        assert_eq!(kind_of(&ev), "codex/event/token_count");
    }

    #[test]
    fn kind_of_caps_length() {
        let long = "x".repeat(200);
        let ev = BridgeEvent::Raw {
            run_id: run_id(),
            method: long,
            params: json!({}),
        };
        assert_eq!(kind_of(&ev).len(), KIND_MAX);
    }

    #[test]
    fn summary_of_does_not_leak_params() {
        // Even when params carry user-content, summary_of must never
        // surface them. We assert the summary contains the method name
        // but does NOT contain the embedded `prompt` or `output` content.
        let ev = BridgeEvent::Raw {
            run_id: run_id(),
            method: "tool/exec".into(),
            params: json!({"prompt": "rm -rf /etc", "output": "secret data"}),
        };
        let s = summary_of(&ev);
        assert!(s.contains("method=tool/exec"));
        assert!(!s.contains("rm -rf"), "summary leaked params content: {s}");
        assert!(
            !s.contains("secret data"),
            "summary leaked params content: {s}"
        );
    }

    #[test]
    fn summary_of_caps_length() {
        let long = "x".repeat(500);
        let ev = BridgeEvent::Raw {
            run_id: run_id(),
            method: long,
            params: json!({}),
        };
        let s = summary_of(&ev);
        assert!(s.len() <= SUMMARY_MAX);
    }

    #[test]
    fn summary_of_failed_includes_reason_classifier() {
        let ev = BridgeEvent::Failed {
            run_id: run_id(),
            reason: FailureReason::Timeout,
            detail: Some("user-detail".into()),
        };
        let s = summary_of(&ev);
        assert!(s.contains("Timeout"));
        // Detail string carries operator-supplied text; we deliberately
        // do not echo it through, only the classifier.
        assert!(!s.contains("user-detail"));
    }

    #[test]
    fn summary_of_approval_includes_kind() {
        let ev = BridgeEvent::ApprovalRequest {
            run_id: run_id(),
            approval_id: "abc".into(),
            kind: ApprovalKind::CommandExecution,
            payload: json!({"cmd": "ls"}),
            reason: Some("test".into()),
        };
        let s = summary_of(&ev);
        assert!(s.contains("approval request"));
        assert!(s.contains("kind="));
        assert!(!s.contains("\"cmd\""));
    }

    #[test]
    fn parse_token_usage_accepts_legacy_usage_block() {
        let params = json!({
            "usage": {"input_tokens": 100, "output_tokens": 250, "total_tokens": 350}
        });
        let u = parse_token_usage("codex/event/token_count", &params)
            .unwrap()
            .cumulative;
        assert_eq!((u.input, u.output, u.total), (100, 250, 350));
        assert_eq!(u.raw, Some(params["usage"].clone()));
    }

    #[test]
    fn parse_token_usage_accepts_flat_block_without_total() {
        let params = json!({"input_tokens": 10, "output_tokens": 20});
        let u = parse_token_usage("codex/event/token_count", &params)
            .unwrap()
            .cumulative;
        assert_eq!((u.input, u.output, u.total), (10, 20, 30));
    }

    #[test]
    fn parse_token_usage_reads_app_server_v2_frame() {
        // Verbatim shape of a bundled-engine frame from runner history.
        let params = json!({
            "threadId": "t1",
            "turnId": "turn1",
            "tokenUsage": {
                "last": {"cacheWriteInputTokens": 0, "cachedInputTokens": 11008,
                         "inputTokens": 21763, "outputTokens": 551,
                         "reasoningOutputTokens": 133, "totalTokens": 22314},
                "modelContextWindow": 258400,
                "total": {"cacheWriteInputTokens": 5, "cachedInputTokens": 11008,
                          "inputTokens": 21763, "outputTokens": 551,
                          "reasoningOutputTokens": 133, "totalTokens": 22314,
                          "someFutureCounter": 9}
            }
        });
        let frame = parse_token_usage("thread/tokenUsage/updated", &params).unwrap();
        let u = &frame.cumulative;
        assert_eq!((u.input, u.output, u.total), (21763, 551, 22314));
        assert_eq!(u.cache_read, Some(11008));
        assert_eq!(u.cache_write, Some(5));
        assert_eq!(u.reasoning, Some(133));
        // Unknown counters survive verbatim under raw.
        let raw = u.raw.as_ref().unwrap();
        assert_eq!(raw["total"]["someFutureCounter"], json!(9));
        assert_eq!(raw["modelContextWindow"], json!(258400));
        assert_eq!(frame.last.as_ref().map(|l| l.total), Some(22314));
    }

    #[test]
    fn parse_token_usage_reads_legacy_event_msg_info() {
        let params = json!({"msg": {"type": "token_count", "info": {
            "total_token_usage": {"input_tokens": 58604, "cached_input_tokens": 40960,
                                  "cache_write_input_tokens": 0, "output_tokens": 617,
                                  "reasoning_output_tokens": 120, "total_tokens": 59221},
            "last_token_usage": {"input_tokens": 29503, "cached_input_tokens": 28928,
                                 "output_tokens": 255, "reasoning_output_tokens": 17,
                                 "total_tokens": 29758}
        }}});
        let frame = parse_token_usage("codex/event/token_count", &params).unwrap();
        assert_eq!(frame.cumulative.cache_read, Some(40960));
        assert_eq!(frame.cumulative.reasoning, Some(120));
        assert_eq!(frame.last.map(|l| l.input), Some(29503));
    }

    #[test]
    fn usage_counters_folds_anthropic_cache_into_input() {
        let usage = json!({"input_tokens": 2, "cache_creation_input_tokens": 15222,
                           "cache_read_input_tokens": 15553, "output_tokens": 8});
        let u = usage_counters(&usage).unwrap();
        assert_eq!(u.input, 2 + 15222 + 15553);
        assert_eq!(u.cache_read, Some(15553));
        assert_eq!(u.cache_write, Some(15222));
        assert_eq!(u.total, u.input + 8);
    }

    #[test]
    fn usage_counters_reads_openai_nested_details() {
        let usage = json!({"prompt_tokens": 1000, "completion_tokens": 300, "total_tokens": 1300,
                           "prompt_tokens_details": {"cached_tokens": 600},
                           "completion_tokens_details": {"reasoning_tokens": 120}});
        let u = usage_counters(&usage).unwrap();
        assert_eq!((u.input, u.output, u.total), (1000, 300, 1300));
        assert_eq!(u.cache_read, Some(600));
        assert_eq!(u.reasoning, Some(120));
        assert_eq!(u.cache_write, None);
    }

    #[test]
    fn parse_token_usage_ignores_other_methods_and_garbage() {
        let usage = json!({"input_tokens": 10, "output_tokens": 20});
        assert!(parse_token_usage("item/completed", &usage).is_none());
        assert!(
            parse_token_usage("codex/event/token_count", &json!({"unrelated": true})).is_none()
        );
        assert!(
            parse_token_usage("thread/tokenUsage/updated", &json!({"tokenUsage": {}})).is_none()
        );
    }

    fn v2_frame(total: (u64, u64, u64), last: (u64, u64, u64)) -> TokenUsageFrame {
        let obj = |(i, c, o): (u64, u64, u64)| json!({"inputTokens": i, "cachedInputTokens": c, "outputTokens": o, "totalTokens": i + o});
        parse_token_usage(
            "thread/tokenUsage/updated",
            &json!({"tokenUsage": {"total": obj(total), "last": obj(last)}}),
        )
        .unwrap()
    }

    #[test]
    fn run_token_meter_fresh_thread_reports_totals_as_is() {
        let mut meter = RunTokenMeter::default();
        let u = meter.observe(v2_frame((100, 40, 10), (100, 40, 10)));
        assert_eq!(
            (u.input, u.output, u.total, u.cache_read),
            (100, 10, 110, Some(40))
        );
        let u = meter.observe(v2_frame((250, 90, 30), (150, 50, 20)));
        assert_eq!(
            (u.input, u.output, u.total, u.cache_read),
            (250, 30, 280, Some(90))
        );
        assert!(u.raw.is_some());
    }

    #[test]
    fn run_token_meter_subtracts_earlier_thread_usage() {
        // The first frame already reports 1000/100 of earlier thread usage;
        // this run's first request adds 200/20.
        let mut meter = RunTokenMeter::default();
        let u = meter.observe(v2_frame((1200, 500, 120), (200, 80, 20)));
        assert_eq!(
            (u.input, u.output, u.total, u.cache_read),
            (200, 20, 220, Some(80))
        );
        let u = meter.observe(v2_frame((1500, 700, 150), (300, 200, 30)));
        assert_eq!(
            (u.input, u.output, u.total, u.cache_read),
            (500, 50, 550, Some(280))
        );
        // raw stays the verbatim, thread-cumulative object.
        assert_eq!(u.raw.unwrap()["total"]["inputTokens"], json!(1500));
    }

    #[test]
    fn parse_claude_bash_tool_use_extracts_command_and_id() {
        let msg = json!({
            "id": "msg_1",
            "role": "assistant",
            "content": [
                {"type": "text", "text": "Let me check."},
                {
                    "type": "tool_use",
                    "id": "tu_1",
                    "name": "Bash",
                    "input": {"command": "git fetch origin", "description": "sync"},
                },
            ],
        });
        let hint = parse_claude_bash_tool_use(&msg).unwrap();
        assert_eq!(hint.command, "git fetch origin");
        assert_eq!(hint.tool_call_id.as_deref(), Some("tu_1"));
    }

    #[test]
    fn parse_claude_bash_tool_use_uses_last_bash_block() {
        let msg = json!({
            "content": [
                {
                    "type": "tool_use",
                    "id": "tu_1",
                    "name": "Bash",
                    "input": {"command": "git status"},
                },
                {
                    "type": "tool_use",
                    "id": "tu_read",
                    "name": "Read",
                    "input": {"file_path": "/tmp/foo"},
                },
                {
                    "type": "tool_use",
                    "id": "tu_2",
                    "name": "Bash",
                    "input": {"command": "npm test"},
                },
            ],
        });
        let hint = parse_claude_bash_tool_use(&msg).unwrap();
        assert_eq!(hint.command, "npm test");
        assert_eq!(hint.tool_call_id.as_deref(), Some("tu_2"));
    }

    #[test]
    fn parse_claude_bash_tool_use_ignores_non_bash_tools() {
        // A Read tool_use should NOT populate last_exec_command — Read
        // hangs are far rarer than Bash and we want the extractor narrow
        // to avoid noise in the failure-detail string.
        let msg = json!({
            "content": [
                {
                    "type": "tool_use",
                    "name": "Read",
                    "input": {"file_path": "/tmp/foo"},
                },
            ],
        });
        assert!(parse_claude_bash_tool_use(&msg).is_none());
    }

    #[test]
    fn parse_claude_bash_tool_use_returns_none_when_no_tool_use() {
        let msg = json!({
            "content": [{"type": "text", "text": "just thinking"}],
        });
        assert!(parse_claude_bash_tool_use(&msg).is_none());
    }

    #[test]
    fn parse_claude_bash_tool_use_returns_none_on_empty_command() {
        let msg = json!({
            "content": [
                {"type": "tool_use", "name": "Bash", "input": {"command": "  "}},
            ],
        });
        assert!(parse_claude_bash_tool_use(&msg).is_none());
    }

    #[test]
    fn parse_claude_tool_results_extracts_all_tool_use_ids() {
        let msg = json!({
            "role": "user",
            "content": [
                {"type": "text", "text": "done"},
                {"type": "tool_result", "tool_use_id": "tu_1", "content": "ok"},
                {"type": "tool_result", "tool_use_id": "tu_2", "content": "also ok"},
            ],
        });
        let hints = parse_claude_tool_results(&msg);
        let ids = hints
            .iter()
            .map(|hint| hint.tool_call_id.as_str())
            .collect::<Vec<_>>();
        assert_eq!(ids, vec!["tu_1", "tu_2"]);
        // is_error absent ⇒ success is None
        assert!(hints.iter().all(|hint| hint.success.is_none()));
    }

    #[test]
    fn parse_claude_tool_results_propagates_is_error_into_success() {
        let msg = json!({
            "content": [
                {"type": "tool_result", "tool_use_id": "tu_ok", "is_error": false, "content": "ok"},
                {"type": "tool_result", "tool_use_id": "tu_err", "is_error": true, "content": "boom"},
            ],
        });
        let hints = parse_claude_tool_results(&msg);
        assert_eq!(hints.len(), 2);
        assert_eq!(hints[0].tool_call_id, "tu_ok");
        assert_eq!(hints[0].success, Some(true));
        assert_eq!(hints[1].tool_call_id, "tu_err");
        assert_eq!(hints[1].success, Some(false));
    }

    #[test]
    fn parse_claude_tool_results_drops_blocks_without_tool_use_id() {
        // A tool_result without a tool_use_id can't match any stored
        // command. Surfacing it as a completion hint would risk a
        // spurious match against a stored command whose own tool_call_id
        // was absent — exactly the regression this PR is designed to
        // prevent. The parser must drop these blocks at the boundary.
        let msg = json!({
            "content": [
                {"type": "tool_result", "content": "no id here"},
                {"type": "tool_result", "tool_use_id": "tu_real", "content": "fine"},
            ],
        });
        let hints = parse_claude_tool_results(&msg);
        assert_eq!(hints.len(), 1);
        assert_eq!(hints[0].tool_call_id, "tu_real");
    }

    // ---- extract_exec_command_hint dispatch tests ------------------------
    //
    // These guard the supervisor's wiring against method-name typos. If
    // `handle_bridge_event` ever stops passing `"item/started"` /
    // `"assistant/message"` here, the production code silently degrades to
    // "no command-tool context" forever — these tests catch that at
    // compile-fixed string level.

    #[test]
    fn extract_exec_command_hint_handles_codex_item_started() {
        let params = json!({
            "item": {
                "type": "commandExecution",
                "status": "inProgress",
                "command": "git fetch origin",
                "cwd": "/tmp/x",
            },
        });
        let hint = extract_exec_command_hint("item/started", &params).unwrap();
        assert_eq!(hint.command, "git fetch origin");
        assert_eq!(hint.cwd.as_deref(), Some("/tmp/x"));
        assert!(hint.tool_call_id.is_none());
    }

    #[test]
    fn extract_exec_command_hint_skips_codex_completed_items() {
        // Only `inProgress` items count — completed items shouldn't
        // overwrite the live `last_exec_command` with a stale one.
        let params = json!({
            "item": {
                "type": "commandExecution",
                "status": "completed",
                "command": "git status",
            },
        });
        assert!(extract_exec_command_hint("item/started", &params).is_none());
    }

    #[test]
    fn extract_exec_command_hint_skips_non_command_items() {
        let params = json!({
            "item": {"type": "fileEdit", "status": "inProgress"},
        });
        assert!(extract_exec_command_hint("item/started", &params).is_none());
    }

    #[test]
    fn extract_exec_command_hint_handles_claude_assistant_message() {
        let params = json!({
            "content": [
                {
                    "type": "tool_use",
                    "id": "tu_2",
                    "name": "Bash",
                    "input": {"command": "npm install"},
                },
            ],
        });
        let hint = extract_exec_command_hint("assistant/message", &params).unwrap();
        assert_eq!(hint.command, "npm install");
        // Claude tool_use blocks don't carry cwd; the working dir is
        // implicit from the run's workspace_root.
        assert!(hint.cwd.is_none());
        assert_eq!(hint.tool_call_id.as_deref(), Some("tu_2"));
    }

    // ---- inline_secret_env_names tests -----------------------------------
    //
    // The incident shape (PIDASHCONV-75 / PDASHOSS01-228): an inline
    // `DATABASE_URL=… manage.py migrate` whose assignment the engine
    // scrubbed, silently migrating the shared postgres database. The
    // detector's job is to make that inline form loud, and only that form —
    // `export` on its own line and file-sourcing survive scrubbing and must
    // stay silent.

    #[test]
    fn inline_secret_env_names_flags_the_incident_command() {
        let names = inline_secret_env_names(
            "DATABASE_URL=postgres://u:p@host/db REDIS_URL=redis://host:6379 \
             python manage.py migrate",
        );
        assert_eq!(names, vec!["DATABASE_URL", "REDIS_URL"]);
    }

    #[test]
    fn inline_secret_env_names_flags_classic_secret_names() {
        for cmd in [
            "API_KEY=abc ./deploy.sh",
            "MY_SECRET=x AUTH_TOKEN=y run-thing",
            "PGPASSWORD=hunter2 psql -h db",
        ] {
            assert!(!inline_secret_env_names(cmd).is_empty(), "missed: {cmd}");
        }
    }

    #[test]
    fn inline_secret_env_names_scans_every_pipeline_segment() {
        let names = inline_secret_env_names(
            "cd /app && DATABASE_URL=postgres://x alembic upgrade head; ls",
        );
        assert_eq!(names, vec!["DATABASE_URL"]);
    }

    #[test]
    fn inline_secret_env_names_ignores_export_and_plain_commands() {
        for cmd in [
            // The forms that survive engine scrubbing must stay silent.
            "export DATABASE_URL=postgres://u:p@host/db",
            "source .env && python manage.py migrate",
            // No env prefix at all.
            "git fetch origin",
            // `--flag=value` is not an assignment.
            "pytest --junit-xml=out.xml",
            // Trailing make-style variables are not the scrubbed shell form.
            "make DATABASE_URL=postgres://x migrate",
            // Non-secret inline names are legitimate and common.
            "CI=1 NODE_ENV=test pnpm test",
        ] {
            assert!(
                inline_secret_env_names(cmd).is_empty(),
                "false positive on: {cmd}"
            );
        }
    }

    #[test]
    fn inline_secret_env_names_dedupes_and_never_returns_values() {
        let names = inline_secret_env_names("DB_PASSWORD=s3cret cmd1 && DB_PASSWORD=s3cret cmd2");
        assert_eq!(names, vec!["DB_PASSWORD"]);
        assert!(names.iter().all(|n| !n.contains("s3cret")));
    }

    #[test]
    fn extract_exec_command_completion_hints_handles_codex_item_completed() {
        let params = json!({
            "item": {"id": "it_1", "type": "commandExecution", "status": "completed"},
        });
        let hints = extract_exec_command_completion_hints("item/completed", &params);
        assert_eq!(hints.len(), 1);
        assert_eq!(hints[0].tool_call_id, "it_1");
        assert_eq!(hints[0].success, Some(true));
    }

    #[test]
    fn extract_exec_command_completion_hints_marks_failed_codex_item_unsuccessful() {
        let params = json!({
            "item": {"id": "it_2", "type": "commandExecution", "status": "failed"},
        });
        let hints = extract_exec_command_completion_hints("item/completed", &params);
        assert_eq!(hints.len(), 1);
        assert_eq!(hints[0].tool_call_id, "it_2");
        assert_eq!(
            hints[0].success,
            Some(false),
            "a failed item/completed must not be reported as a clean completion"
        );
    }

    #[test]
    fn extract_exec_command_completion_hints_drops_codex_item_completed_without_id() {
        // Without an item id there is nothing to match against the stored
        // command; emitting a hint here would spuriously mark unrelated
        // commands as completed.
        let params = json!({
            "item": {"type": "commandExecution", "status": "completed"},
        });
        let hints = extract_exec_command_completion_hints("item/completed", &params);
        assert!(hints.is_empty());
    }

    #[test]
    fn extract_exec_command_completion_hints_handles_claude_tool_results() {
        let params = json!({
            "content": [
                {"type": "tool_result", "tool_use_id": "tu_3", "content": "done"},
                {"type": "tool_result", "tool_use_id": "tu_4", "content": "also done"},
            ],
        });
        let hints = extract_exec_command_completion_hints("user/toolResult", &params);
        let ids = hints
            .iter()
            .map(|hint| hint.tool_call_id.as_str())
            .collect::<Vec<_>>();
        assert_eq!(ids, vec!["tu_3", "tu_4"]);
    }

    #[test]
    fn extract_exec_command_hint_returns_none_on_unknown_method() {
        let params = json!({"anything": true});
        assert!(extract_exec_command_hint("turn/started", &params).is_none());
        assert!(extract_exec_command_hint("codex/event/token_count", &params).is_none());
        assert!(extract_exec_command_hint("totally/made/up", &params).is_none());
    }

    #[test]
    fn extract_agent_message_text_reads_claude_text_blocks() {
        // A Claude assistant message mixing narrative text with a tool_use
        // block: only the visible prose is surfaced, tool_use is dropped.
        let params = json!({
            "role": "assistant",
            "content": [
                {"type": "text", "text": "Let me first explore the original color of the home page button."},
                {"type": "tool_use", "name": "Bash", "input": {"command": "grep -r button"}},
                {"type": "text", "text": "Found it — updating the class."},
            ],
        });
        let text = extract_agent_message_text("assistant/message", &params).expect("narrative");
        assert_eq!(
            text,
            "Let me first explore the original color of the home page button.\n\nFound it — updating the class."
        );
    }

    #[test]
    fn extract_agent_message_text_skips_claude_thinking_only() {
        // Thinking is internal reasoning, not the terminal narrative.
        let params = json!({
            "role": "assistant",
            "content": [
                {"type": "thinking", "thinking": "internal chain of thought"},
            ],
        });
        assert!(extract_agent_message_text("assistant/message", &params).is_none());
    }

    #[test]
    fn extract_agent_message_text_reads_codex_agent_message() {
        let params = json!({
            "item": {
                "id": "it_9",
                "type": "agentMessage",
                "text": "Let me first explore the original color of the button.",
            },
        });
        let text = extract_agent_message_text("item/completed", &params).expect("narrative");
        assert_eq!(
            text,
            "Let me first explore the original color of the button."
        );
    }

    #[test]
    fn extract_agent_message_text_skips_codex_non_message_items() {
        let params = json!({
            "item": {"id": "it_1", "type": "commandExecution", "command": "ls"},
        });
        assert!(extract_agent_message_text("item/completed", &params).is_none());
    }

    #[test]
    fn extract_agent_message_text_ignores_token_deltas_and_unknowns() {
        // High-frequency delta frames must NOT be surfaced here — they stay
        // compacted so mirrored event volume stays bounded.
        assert!(
            extract_agent_message_text("stream_event/content_block_delta", &json!({"event": {}}))
                .is_none()
        );
        assert!(
            extract_agent_message_text("item/agentMessage/delta", &json!({"delta": "x"})).is_none()
        );
        assert!(extract_agent_message_text("user/toolResult", &json!({})).is_none());
    }

    #[test]
    fn extract_agent_message_text_caps_length() {
        let long = "a".repeat(AGENT_MESSAGE_TEXT_MAX + 500);
        let params = json!({
            "content": [{"type": "text", "text": long}],
        });
        let text = extract_agent_message_text("assistant/message", &params).expect("narrative");
        assert_eq!(text.len(), AGENT_MESSAGE_TEXT_MAX);
    }

    #[test]
    fn extract_agent_message_text_none_on_empty_text() {
        let params = json!({"content": [{"type": "text", "text": "   "}]});
        assert!(extract_agent_message_text("assistant/message", &params).is_none());
    }
}

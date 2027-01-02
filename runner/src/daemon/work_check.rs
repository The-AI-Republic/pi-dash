//! "Stopped without doing any work" safety net for issue runs
//! (OPENDASH-524).
//!
//! An agent can end a turn normally without doing anything: a provider
//! notice the runner does not recognise, a refusal worded as chat, a
//! misunderstanding. The cloud then shows a green "Done". To make that
//! visible, the run lane watches the agent's events; when an issue run
//! completes without a single tool call, the runner adds to `done_payload`
//!
//! ```json
//! { "no_tool_calls": true, "last_agent_message": "<shortened>" }
//! ```
//!
//! and the issue page shows a warning instead of "Done". Display only: the
//! run still completes, and the schedule and budget are unchanged. Chat
//! turns never pass through here. Older clouds ignore the extra keys.
//!
//! Tool use is read from each driver's own frames ([`is_tool_call`]); a
//! driver without a known tool frame would report [`ToolVisibility::Unknown`]
//! and never set the flag. Every current driver has one.

use crate::acp::agent_message::LatestAgentMessage;
use crate::config::schema::AgentKind;

/// `done_payload` key set when the run made no tool call.
pub const NO_TOOL_CALLS_KEY: &str = "no_tool_calls";
/// `done_payload` key carrying the agent's last message (shortened).
pub const LAST_AGENT_MESSAGE_KEY: &str = "last_agent_message";
/// Longest last message recorded, in characters (the tail is kept, where
/// an agent's closing notice sits).
pub const LAST_AGENT_MESSAGE_MAX_CHARS: usize = 500;

/// Codex `item/*` types that are the agent talking or thinking rather than
/// using a tool. Any other started item counts as a tool call, so an item
/// type added later errs toward "did work" (no warning).
const CODEX_NON_TOOL_ITEMS: [&str; 5] = [
    "agentMessage",
    "reasoning",
    "userMessage",
    "plan",
    "contextCompaction",
];

/// Whether a driver's events show tool use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolVisibility {
    /// The driver emits recognisable tool-call frames.
    Known,
    /// The driver cannot tell; the flag is never set.
    Unknown,
}

impl ToolVisibility {
    pub fn for_agent(kind: AgentKind) -> Self {
        match kind {
            // Codex `item/started`, Claude `tool_use` blocks, cursor-agent and
            // Muse `tool_call/*`, ACP `session/update/tool_call`.
            AgentKind::Codex
            | AgentKind::OpenDashAgent
            | AgentKind::ClaudeCode
            | AgentKind::CursorAgent
            | AgentKind::OpenClaw
            | AgentKind::Grok
            | AgentKind::Antigravity
            | AgentKind::MuseCode => ToolVisibility::Known,
        }
    }
}

/// Per-run tally of tool calls and the agent's last message.
#[derive(Debug)]
pub struct WorkCheck {
    visibility: ToolVisibility,
    tool_calls: u64,
    /// Last whole message from drivers that emit whole messages.
    last_message: Option<String>,
    /// ACP drivers stream chunks; assembled here.
    acp_message: LatestAgentMessage,
    /// Whether the latest message came from ACP chunks.
    last_is_acp: bool,
}

impl WorkCheck {
    pub fn new(visibility: ToolVisibility) -> Self {
        Self {
            visibility,
            tool_calls: 0,
            last_message: None,
            acp_message: LatestAgentMessage::default(),
            last_is_acp: false,
        }
    }

    pub fn for_agent(kind: AgentKind) -> Self {
        Self::new(ToolVisibility::for_agent(kind))
    }

    /// Fold in one `Raw` frame.
    pub fn observe_raw(&mut self, method: &str, params: &serde_json::Value) {
        if is_tool_call(method, params) {
            self.tool_calls = self.tool_calls.saturating_add(1);
        }
        if method == "session/update/agent_message_chunk" {
            self.acp_message.observe(params);
            self.last_is_acp = true;
        } else if let Some(text) =
            crate::daemon::observability::extract_agent_message_text(method, params)
        {
            self.last_message = Some(text);
            self.last_is_acp = false;
        }
    }

    /// An approval request is the agent asking to run a tool.
    pub fn observe_approval_request(&mut self) {
        self.tool_calls = self.tool_calls.saturating_add(1);
    }

    /// `done_payload` with the no-work flag added when the run made no tool
    /// call and the driver can tell. Otherwise unchanged. A non-object
    /// payload is left alone.
    pub fn annotate(&self, done_payload: serde_json::Value) -> serde_json::Value {
        if self.visibility != ToolVisibility::Known || self.tool_calls > 0 {
            return done_payload;
        }
        let serde_json::Value::Object(mut map) = done_payload else {
            return done_payload;
        };
        map.insert(NO_TOOL_CALLS_KEY.into(), serde_json::Value::Bool(true));
        if let Some(text) = self.last_message_text() {
            map.insert(
                LAST_AGENT_MESSAGE_KEY.into(),
                serde_json::Value::String(text),
            );
        }
        serde_json::Value::Object(map)
    }

    fn last_message_text(&self) -> Option<String> {
        let raw = if self.last_is_acp {
            Some(self.acp_message.text())
        } else {
            self.last_message.as_deref()
        }?;
        let text = raw.trim();
        (!text.is_empty()).then(|| shorten_tail(text, LAST_AGENT_MESSAGE_MAX_CHARS))
    }
}

/// True when a `Raw` frame is a tool call in its driver's protocol.
pub fn is_tool_call(method: &str, params: &serde_json::Value) -> bool {
    match method {
        // ACP (Grok, Antigravity, OpenClaw).
        "session/update/tool_call" => true,
        // Codex app-server.
        "item/started" => params
            .get("item")
            .and_then(|item| item.get("type"))
            .and_then(|t| t.as_str())
            .is_some_and(|t| !CODEX_NON_TOOL_ITEMS.contains(&t)),
        // Claude Code (and Claude-shaped messages): a `tool_use` block.
        "assistant/message" => params
            .get("content")
            .and_then(|c| c.as_array())
            .is_some_and(|blocks| {
                blocks.iter().any(|b| {
                    b.get("type")
                        .and_then(|t| t.as_str())
                        .is_some_and(|t| t.ends_with("tool_use"))
                })
            }),
        // cursor-agent `tool_call/<subtype>`, Muse `tool_call/started`.
        m => m.starts_with("tool_call/"),
    }
}

/// The last `max` characters of `text`, with a leading `…` when cut.
fn shorten_tail(text: &str, max: usize) -> String {
    let count = text.chars().count();
    if count <= max {
        return text.to_string();
    }
    let tail: String = text.chars().skip(count - (max - 1)).collect();
    format!("…{}", tail.trim_start())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn done() -> serde_json::Value {
        json!({"conclusion": "end_turn"})
    }

    fn acp_chunk(id: &str, text: &str) -> serde_json::Value {
        json!({"sessionId": "s1", "update": {
            "sessionUpdate": "agent_message_chunk",
            "messageId": id,
            "content": {"type": "text", "text": text},
        }})
    }

    #[test]
    fn codex_run_without_tools_is_flagged_with_its_last_message() {
        let mut check = WorkCheck::for_agent(AgentKind::Codex);
        check.observe_raw(
            "item/started",
            &json!({"item": {"type": "agentMessage", "id": "m1"}}),
        );
        check.observe_raw(
            "item/completed",
            &json!({"item": {"type": "agentMessage", "text": "I can't access the repository."}}),
        );
        let out = check.annotate(done());
        assert_eq!(out[NO_TOOL_CALLS_KEY], json!(true));
        assert_eq!(
            out[LAST_AGENT_MESSAGE_KEY],
            json!("I can't access the repository.")
        );
        assert_eq!(
            out["conclusion"],
            json!("end_turn"),
            "existing keys are kept"
        );
    }

    #[test]
    fn codex_run_with_a_command_is_unchanged() {
        let mut check = WorkCheck::for_agent(AgentKind::Codex);
        check.observe_raw(
            "item/started",
            &json!({"item": {"type": "commandExecution", "command": "ls"}}),
        );
        assert_eq!(check.annotate(done()), done());
    }

    #[test]
    fn claude_tool_use_counts_as_work() {
        let mut check = WorkCheck::for_agent(AgentKind::ClaudeCode);
        check.observe_raw(
            "assistant/message",
            &json!({"content": [
                {"type": "text", "text": "Reading the file."},
                {"type": "tool_use", "name": "Read", "input": {}},
            ]}),
        );
        assert_eq!(check.annotate(done()), done());
    }

    #[test]
    fn claude_text_only_run_is_flagged() {
        let mut check = WorkCheck::for_agent(AgentKind::ClaudeCode);
        check.observe_raw(
            "assistant/message",
            &json!({"content": [{"type": "text", "text": "Usage limit hit; try later."}]}),
        );
        let out = check.annotate(done());
        assert_eq!(out[NO_TOOL_CALLS_KEY], json!(true));
        assert_eq!(
            out[LAST_AGENT_MESSAGE_KEY],
            json!("Usage limit hit; try later.")
        );
    }

    #[test]
    fn acp_chunks_assemble_the_last_message() {
        let mut check = WorkCheck::for_agent(AgentKind::Grok);
        check.observe_raw("session/update/agent_message_chunk", &acp_chunk("a", "old"));
        check.observe_raw(
            "session/update/agent_message_chunk",
            &acp_chunk("b", "Sorry, "),
        );
        check.observe_raw(
            "session/update/agent_message_chunk",
            &acp_chunk("b", "I stopped."),
        );
        let out = check.annotate(done());
        assert_eq!(out[NO_TOOL_CALLS_KEY], json!(true));
        assert_eq!(out[LAST_AGENT_MESSAGE_KEY], json!("Sorry, I stopped."));
    }

    #[test]
    fn acp_tool_call_counts_as_work() {
        let mut check = WorkCheck::for_agent(AgentKind::Antigravity);
        check.observe_raw(
            "session/update/tool_call",
            &json!({"update": {"sessionUpdate": "tool_call", "toolCallId": "t1"}}),
        );
        assert_eq!(check.annotate(done()), done());
    }

    #[test]
    fn cursor_and_muse_tool_frames_count_as_work() {
        for kind in [AgentKind::CursorAgent, AgentKind::MuseCode] {
            let mut check = WorkCheck::for_agent(kind);
            check.observe_raw("tool_call/started", &json!({}));
            assert_eq!(check.annotate(done()), done(), "{kind:?}");
        }
    }

    #[test]
    fn approval_request_counts_as_work() {
        let mut check = WorkCheck::for_agent(AgentKind::Codex);
        check.observe_approval_request();
        assert_eq!(check.annotate(done()), done());
    }

    #[test]
    fn unknown_visibility_never_flags() {
        let check = WorkCheck::new(ToolVisibility::Unknown);
        assert_eq!(check.annotate(done()), done());
    }

    #[test]
    fn no_message_sets_only_the_flag() {
        let check = WorkCheck::for_agent(AgentKind::Codex);
        let out = check.annotate(done());
        assert_eq!(out[NO_TOOL_CALLS_KEY], json!(true));
        assert!(out.get(LAST_AGENT_MESSAGE_KEY).is_none());
    }

    #[test]
    fn long_message_is_shortened_to_its_tail() {
        let mut check = WorkCheck::for_agent(AgentKind::ClaudeCode);
        let long = format!("{}THE END", "x".repeat(2_000));
        check.observe_raw(
            "assistant/message",
            &json!({"content": [{"type": "text", "text": long}]}),
        );
        let out = check.annotate(done());
        let text = out[LAST_AGENT_MESSAGE_KEY].as_str().unwrap();
        assert_eq!(text.chars().count(), LAST_AGENT_MESSAGE_MAX_CHARS);
        assert!(text.starts_with('…') && text.ends_with("THE END"));
    }

    #[test]
    fn non_object_payload_is_left_alone() {
        let check = WorkCheck::for_agent(AgentKind::Codex);
        assert_eq!(
            check.annotate(serde_json::Value::Null),
            serde_json::Value::Null
        );
    }
}

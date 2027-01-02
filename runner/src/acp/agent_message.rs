//! The agent's latest chat message on an ACP stream, and the out-of-quota
//! notice check that reads it (OPENDASH-524). Shared by the native ACP
//! bridge ([`crate::acp::bridge`], Grok / Antigravity) and the OpenClaw
//! bridge ([`crate::openclaw::bridge`]) so both apply one rule.
//!
//! Antigravity does not fail a turn when the account is out of quota: it
//! streams the notice as ordinary `agent_message_chunk` text and answers
//! `session/prompt` with `stopReason: "end_turn"`:
//!
//! ```text
//! ⚠ Individual quota reached. Please upgrade your subscription to increase your limits. Resets in 94h38m9s.
//! ```
//!
//! Left alone, that run records as completed. The bridges keep the text of
//! the agent's latest message ([`LatestAgentMessage`]) and, on a successful
//! stop reason, fail the run when that message ends with the notice
//! ([`quota_failure`]). The match follows the notice's full wording — not
//! just the word "quota" — so an agent that finishes real work and writes
//! about quotas still completes. Only Antigravity's wording is confirmed;
//! add another agent's only from its source or docs.

use crate::cloud::protocol::FailureReason;

/// Most of the latest message kept in memory, in bytes. The notice sits at
/// the end of the message, so the tail is what is kept.
pub const LATEST_MESSAGE_MAX_BYTES: usize = 16 * 1024;

/// The text of the agent's latest message, assembled from
/// `agent_message_chunk` updates. Chunks that share a `messageId` belong to
/// one message; a new id starts a new message. Chunks without an id
/// continue the current message.
#[derive(Debug, Default, Clone)]
pub struct LatestAgentMessage {
    message_id: Option<String>,
    text: String,
}

impl LatestAgentMessage {
    /// Fold one `session/update` `params` object in. Anything other than
    /// an `agent_message_chunk` carrying text is ignored.
    pub fn observe(&mut self, params: &serde_json::Value) {
        let update = params.get("update").unwrap_or(params);
        if update.get("sessionUpdate").and_then(|v| v.as_str()) != Some("agent_message_chunk") {
            return;
        }
        let Some(text) = chunk_text(update) else {
            return;
        };
        let message_id = update
            .get("messageId")
            .or_else(|| params.get("messageId"))
            .and_then(|v| v.as_str());
        if let Some(id) = message_id
            && self.message_id.as_deref() != Some(id)
        {
            self.message_id = Some(id.to_owned());
            self.text.clear();
        }
        self.text.push_str(text);
        self.cap();
    }

    /// The latest message's text (its tail, past [`LATEST_MESSAGE_MAX_BYTES`]).
    pub fn text(&self) -> &str {
        &self.text
    }

    fn cap(&mut self) {
        if self.text.len() <= LATEST_MESSAGE_MAX_BYTES {
            return;
        }
        let mut cut = self.text.len() - LATEST_MESSAGE_MAX_BYTES;
        while !self.text.is_char_boundary(cut) {
            cut += 1;
        }
        self.text.drain(..cut);
    }
}

/// `content.text` of a text chunk. ACP sends one content block per chunk.
fn chunk_text(update: &serde_json::Value) -> Option<&str> {
    let content = update.get("content")?;
    if content.get("type").and_then(|v| v.as_str()) != Some("text") {
        return None;
    }
    content.get("text").and_then(|v| v.as_str())
}

const QUOTA_REACHED: &str = "quota reached.";
const UPGRADE: &str = "please upgrade your subscription to increase your limits.";
const RESETS_IN: &str = "resets in ";
/// Longest reset wording accepted after `Resets in ` (e.g. `94h38m9s`).
const RESET_TEXT_MAX: usize = 40;

/// The out-of-quota notice `text` ends with, or `None`. Matches
/// Antigravity's notice: an optional `⚠` and qualifier word, `quota
/// reached.`, the upgrade sentence, and an optional `Resets in <time>.`,
/// at the very end of the text (trailing whitespace aside). Text before the
/// notice is allowed and not returned. ASCII case-insensitive.
pub fn quota_notice(text: &str) -> Option<&str> {
    let text = text.trim_end();
    // ASCII lowering keeps byte offsets aligned with `text`.
    let lower = text.to_ascii_lowercase();
    let at = lower.rfind(QUOTA_REACHED)?;
    let rest = lower[at + QUOTA_REACHED.len()..].trim_start();
    let rest = rest.strip_prefix(UPGRADE)?.trim_start();
    if !rest.is_empty() && !is_reset_sentence(rest) {
        return None;
    }
    Some(text[notice_start(text, at)..].trim())
}

/// `resets in <time>.` with a short, single-line time.
fn is_reset_sentence(rest: &str) -> bool {
    let Some(time) = rest
        .strip_prefix(RESETS_IN)
        .and_then(|r| r.strip_suffix('.'))
    else {
        return false;
    };
    let time = time.trim();
    !time.is_empty() && time.len() <= RESET_TEXT_MAX && !time.contains('\n')
}

/// Where the notice starts on its line: at a `⚠` when the line has one
/// before `quota reached`, else at the qualifier word (`Individual`) just
/// before it.
fn notice_start(text: &str, quota_at: usize) -> usize {
    let line_start = text[..quota_at].rfind('\n').map_or(0, |i| i + 1);
    let lead = &text[line_start..quota_at];
    if let Some(warn) = lead.rfind('⚠') {
        return line_start + warn;
    }
    let trimmed = lead.trim_end();
    let word_start = trimmed.rfind(char::is_whitespace).map_or(0, |i| i + 1);
    let word = &trimmed[word_start..];
    if !word.is_empty() && word.chars().all(|c| c.is_ascii_alphabetic()) {
        line_start + word_start
    } else {
        quota_at
    }
}

/// The failure for a turn that stopped normally but whose latest message
/// ends with an out-of-quota notice: `AgentCrash` (the reason the cloud
/// runs its text classifier on) with `"<label>: <notice>"` as detail, the
/// notice collapsed onto one line so the cloud reads its reset time.
pub fn quota_failure(label: &str, latest: &LatestAgentMessage) -> Option<(FailureReason, String)> {
    let notice = quota_notice(latest.text())?;
    let notice = notice.split_whitespace().collect::<Vec<_>>().join(" ");
    Some((FailureReason::AgentCrash, format!("{label}: {notice}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const NOTICE: &str = "⚠ Individual quota reached. Please upgrade your subscription to increase your limits. Resets in 94h38m9s.";

    fn chunk(id: Option<&str>, text: &str) -> serde_json::Value {
        let mut update = json!({
            "sessionUpdate": "agent_message_chunk",
            "content": {"type": "text", "text": text},
        });
        if let Some(id) = id {
            update["messageId"] = json!(id);
        }
        json!({"sessionId": "s1", "update": update})
    }

    #[test]
    fn matches_the_exact_notice() {
        assert_eq!(quota_notice(&format!("\n{NOTICE}\n")), Some(NOTICE));
    }

    #[test]
    fn matches_after_normal_text_and_returns_only_the_notice() {
        let text = format!("Fixed the parser.\n{NOTICE}");
        assert_eq!(quota_notice(&text), Some(NOTICE));
        let inline = format!("Fixed the parser. {NOTICE}");
        assert_eq!(quota_notice(&inline), Some(NOTICE));
    }

    #[test]
    fn matches_without_the_reset_sentence_or_the_glyph() {
        let bare =
            "Individual quota reached. Please upgrade your subscription to increase your limits.";
        assert_eq!(quota_notice(bare), Some(bare));
    }

    #[test]
    fn ignores_text_that_only_talks_about_quotas() {
        for text in [
            "I added handling for when the quota is reached.",
            "Handled the case where the quota reached. zero",
            "The quota reached. Please upgrade your subscription to increase your limits. Then I carried on and fixed the bug.",
            "quota exceeded",
            "",
        ] {
            assert_eq!(quota_notice(text), None, "{text:?}");
        }
    }

    #[test]
    fn notice_must_end_the_message() {
        let text = format!("{NOTICE}\nAfter the reset I finished the work.");
        assert_eq!(quota_notice(&text), None);
    }

    #[test]
    fn chunks_with_one_message_id_join_and_a_new_id_starts_over() {
        let mut latest = LatestAgentMessage::default();
        latest.observe(&chunk(Some("a"), "hello "));
        latest.observe(&chunk(Some("a"), "world"));
        assert_eq!(latest.text(), "hello world");
        latest.observe(&chunk(Some("b"), "next"));
        assert_eq!(latest.text(), "next");
        latest.observe(&chunk(None, " more"));
        assert_eq!(latest.text(), "next more");
    }

    #[test]
    fn non_message_updates_are_ignored() {
        let mut latest = LatestAgentMessage::default();
        latest.observe(&chunk(Some("a"), "kept"));
        latest.observe(&json!({"update": {"sessionUpdate": "tool_call", "title": "x"}}));
        latest.observe(&json!({"update": {
            "sessionUpdate": "agent_thought_chunk",
            "content": {"type": "text", "text": "thinking"}
        }}));
        assert_eq!(latest.text(), "kept");
    }

    #[test]
    fn memory_is_capped_to_the_tail() {
        let mut latest = LatestAgentMessage::default();
        for _ in 0..40 {
            latest.observe(&chunk(Some("a"), &"é".repeat(300)));
        }
        latest.observe(&chunk(Some("a"), &format!("\n{NOTICE}")));
        assert!(latest.text().len() <= LATEST_MESSAGE_MAX_BYTES);
        assert_eq!(quota_notice(latest.text()), Some(NOTICE));
    }

    #[test]
    fn quota_failure_is_agent_crash_with_the_labelled_notice() {
        let mut latest = LatestAgentMessage::default();
        latest.observe(&chunk(Some("step-1"), &format!("\n{NOTICE}\n")));
        let (reason, detail) = quota_failure("antigravity", &latest).expect("notice");
        assert!(matches!(reason, FailureReason::AgentCrash));
        assert_eq!(detail, format!("antigravity: {NOTICE}"));
    }
}

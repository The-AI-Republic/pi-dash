//! Runner-side transcript preparation for `ServerMsg::TranscriptRequest`
//! (PDASHOSS01-178).
//!
//! The complete run transcript lives only on the runner machine as
//! `<runner data dir>/history/runs/<run_id>.jsonl` (`history::jsonl`). On a
//! cloud request the runner filters out the high-frequency token-delta
//! frames, caps the payload, gzips it, and hands the base64 bytes back in
//! `ClientMsg::TranscriptReply`. The cloud relays it to the waiting browser
//! request and never stores it.

use std::io::{BufRead, BufReader, Write};

use base64::Engine as _;
use flate2::Compression;
use flate2::write::GzEncoder;

/// Hard cap on the filtered JSONL (uncompressed). Lines past the cap are
/// dropped at a line boundary and the reply carries `truncated: true`.
pub const TRANSCRIPT_MAX_FILTERED_BYTES: usize = 4 * 1024 * 1024;

/// Cap on the gzipped payload. Base64 inflates by ~4/3, so 3 MiB compressed
/// stays under the cloud API's 5 MiB request-body limit.
pub const TRANSCRIPT_MAX_GZIP_BYTES: usize = 3 * 1024 * 1024;

/// High-frequency token-delta frames dropped from the transcript. They
/// carry partial chunks of text already present in the completed frames.
/// Any `*Delta` / `*/delta` method is partial output (Codex uses
/// `item/agentMessage/delta`, `item/reasoning/textDelta`,
/// `item/commandExecution/outputDelta`, `item/fileChange/outputDelta`),
/// matching the web viewer's filter.
pub fn is_transcript_delta_method(method: &str) -> bool {
    if method == "stream_event" || method.starts_with("stream_event/") {
        return true;
    }
    method.to_ascii_lowercase().ends_with("delta")
}

/// Filter raw JSONL text: drop delta frames and unparseable lines, then
/// keep whole lines until `max_filtered_bytes` would be exceeded.
/// Returns the kept lines and whether anything was dropped for size.
pub fn filter_transcript_lines(raw: &str, max_filtered_bytes: usize) -> (Vec<String>, bool) {
    filter_transcript_reader(BufReader::new(raw.as_bytes()), max_filtered_bytes)
}

/// Streaming form of [`filter_transcript_lines`]: reads one line at a time
/// so a large (unpruned) history file never needs to fit in memory whole.
pub fn filter_transcript_reader<R: BufRead>(
    mut reader: R,
    max_filtered_bytes: usize,
) -> (Vec<String>, bool) {
    let mut kept: Vec<String> = Vec::new();
    let mut used = 0usize;
    let mut truncated = false;
    let mut buf: Vec<u8> = Vec::new();
    loop {
        buf.clear();
        match reader.read_until(b'\n', &mut buf) {
            Ok(0) => break,
            Ok(_) => {}
            Err(_) => {
                truncated = true;
                break;
            }
        }
        let raw_line = String::from_utf8_lossy(&buf);
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
            // Partial trailing line while a run is still writing, or a
            // corrupt record: skip it like `read_all` does.
            continue;
        };
        let kind = value.get("kind").and_then(|v| v.as_str()).unwrap_or("");
        if kind == "codex_event"
            && let Some(method) = value.get("method").and_then(|v| v.as_str())
            && is_transcript_delta_method(method)
        {
            continue;
        }
        let needed = line.len() + 1;
        if used + needed > max_filtered_bytes {
            truncated = true;
            break;
        }
        used += needed;
        kept.push(line.to_owned());
    }
    (kept, truncated)
}

/// Gzip the kept lines as newline-terminated JSONL.
pub fn gzip_lines(lines: &[String]) -> std::io::Result<Vec<u8>> {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    for line in lines {
        encoder.write_all(line.as_bytes())?;
        encoder.write_all(b"\n")?;
    }
    encoder.finish()
}

/// A prepared transcript upload: gzipped filtered JSONL (not yet base64)
/// plus whether the payload was capped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranscriptPayload {
    pub gzip: Vec<u8>,
    pub truncated: bool,
}

/// Filter, cap, gzip. If the compressed payload exceeds `max_gzip_bytes`,
/// drop trailing lines (halving) until it fits; if even one line is too
/// large, return an empty gzip body with `truncated: true`.
pub fn build_transcript_payload(
    raw: &str,
    max_filtered_bytes: usize,
    max_gzip_bytes: usize,
) -> TranscriptPayload {
    build_transcript_payload_from_reader(
        BufReader::new(raw.as_bytes()),
        max_filtered_bytes,
        max_gzip_bytes,
    )
}

/// Streaming form of [`build_transcript_payload`] over any reader (used
/// with the history file so it is read line by line).
pub fn build_transcript_payload_from_reader<R: BufRead>(
    reader: R,
    max_filtered_bytes: usize,
    max_gzip_bytes: usize,
) -> TranscriptPayload {
    let (mut lines, mut truncated) = filter_transcript_reader(reader, max_filtered_bytes);
    loop {
        let gzip = gzip_lines(&lines).unwrap_or_default();
        if gzip.len() <= max_gzip_bytes {
            return TranscriptPayload { gzip, truncated };
        }
        truncated = true;
        if lines.len() <= 1 {
            let empty = gzip_lines(&[]).unwrap_or_default();
            return TranscriptPayload {
                gzip: empty,
                truncated: true,
            };
        }
        lines.truncate(lines.len() / 2);
    }
}

/// Encode the gzip bytes as standard base64 for `ClientMsg::TranscriptReply`.
pub fn encode_transcript_data(payload: &TranscriptPayload) -> String {
    base64::engine::general_purpose::STANDARD.encode(&payload.gzip)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read as _;

    fn gunzip(bytes: &[u8]) -> String {
        let mut decoder = flate2::read::GzDecoder::new(bytes);
        let mut out = String::new();
        decoder.read_to_string(&mut out).expect("gunzip");
        out
    }

    fn line(kind: &str, extra: serde_json::Value) -> String {
        let mut map = serde_json::Map::new();
        map.insert("kind".into(), serde_json::Value::String(kind.into()));
        if let serde_json::Value::Object(extra) = extra {
            map.extend(extra);
        }
        serde_json::Value::Object(map).to_string()
    }

    #[test]
    fn drops_only_token_delta_frames() {
        let raw = [
            line("header", serde_json::json!({"run_id": "r"})),
            line(
                "codex_event",
                serde_json::json!({"method": "stream_event/content_block_delta", "params": {"delta": "x"}}),
            ),
            line(
                "codex_event",
                serde_json::json!({"method": "stream_event", "params": {}}),
            ),
            line(
                "codex_event",
                serde_json::json!({"method": "item/agentMessage/delta", "params": {"delta": "y"}}),
            ),
            line(
                "codex_event",
                serde_json::json!({"method": "item/reasoning/textDelta", "params": {"delta": "r"}}),
            ),
            line(
                "codex_event",
                serde_json::json!({"method": "item/commandExecution/outputDelta", "params": {"delta": "o"}}),
            ),
            line(
                "codex_event",
                serde_json::json!({"method": "item/fileChange/outputDelta", "params": {"delta": "f"}}),
            ),
            line(
                "codex_event",
                serde_json::json!({"method": "item/completed", "params": {"item": {"type": "agentMessage", "text": "hi"}}}),
            ),
            line(
                "codex_event",
                serde_json::json!({"method": "assistant/message", "params": {"content": [{"type": "text", "text": "hello"}]}}),
            ),
            line("footer", serde_json::json!({"final_status": "completed"})),
        ]
        .join("\n");
        let (kept, truncated) = filter_transcript_lines(&raw, TRANSCRIPT_MAX_FILTERED_BYTES);
        assert!(!truncated);
        let methods: Vec<String> = kept
            .iter()
            .map(|l| {
                let v: serde_json::Value = serde_json::from_str(l).unwrap();
                v.get("method")
                    .and_then(|m| m.as_str())
                    .unwrap_or("")
                    .to_owned()
            })
            .collect();
        assert_eq!(methods, vec!["", "item/completed", "assistant/message", ""]);
        assert!(kept[0].contains("\"header\""));
        assert!(kept[1].contains("agentMessage"));
    }

    #[test]
    fn skips_bad_and_empty_lines() {
        let raw = "\nnot json\n{\"kind\":\"lifecycle\",\"state\":\"running\"}\n";
        let (kept, truncated) = filter_transcript_lines(raw, 1024);
        assert!(!truncated);
        assert_eq!(kept.len(), 1);
        assert!(kept[0].contains("lifecycle"));
    }

    #[test]
    fn caps_at_line_boundary_and_marks_truncated() {
        let first = line("codex_event", serde_json::json!({"method": "a"}));
        let second = line("codex_event", serde_json::json!({"method": "b"}));
        let raw = format!("{first}\n{second}\n");
        let (kept, truncated) = filter_transcript_lines(&raw, first.len() + 1 + second.len() / 2);
        assert!(truncated);
        assert_eq!(kept, vec![first]);
    }

    #[test]
    fn gzip_payload_round_trips_filtered_lines() {
        let raw = [
            line("header", serde_json::json!({})),
            line(
                "codex_event",
                serde_json::json!({"method": "item/agentMessage/delta", "params": {"delta": "x"}}),
            ),
            line(
                "codex_event",
                serde_json::json!({"method": "assistant/message", "params": {"content": [{"type": "text", "text": "hello"}]}}),
            ),
        ]
        .join("\n");
        let payload = build_transcript_payload(
            &raw,
            TRANSCRIPT_MAX_FILTERED_BYTES,
            TRANSCRIPT_MAX_GZIP_BYTES,
        );
        assert!(!payload.truncated);
        let text = gunzip(&payload.gzip);
        assert_eq!(text.lines().count(), 2);
        assert!(!text.contains("delta"));
        assert!(text.contains("hello"));
        assert!(payload.gzip.len() < raw.len());
        let encoded = encode_transcript_data(&payload);
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .expect("base64");
        assert_eq!(gunzip(&decoded), text);
    }

    #[test]
    fn compressed_cap_trims_trailing_lines() {
        // Incompressible-ish random-ish content so gzip stays large.
        let mut raw = String::new();
        for i in 0..200 {
            let chunk: String = (0..200)
                .map(|j| {
                    let c = ((i * 31 + j * 17) % 26 + 65) as u8 as char;
                    if (i + j) % 7 == 0 { '0' } else { c }
                })
                .collect();
            raw.push_str(&line(
                "codex_event",
                serde_json::json!({"method": "item/completed", "params": {"text": chunk}}),
            ));
            raw.push('\n');
        }
        let full = build_transcript_payload(
            &raw,
            TRANSCRIPT_MAX_FILTERED_BYTES,
            TRANSCRIPT_MAX_GZIP_BYTES,
        );
        let tiny = build_transcript_payload(&raw, TRANSCRIPT_MAX_FILTERED_BYTES, 1024);
        assert!(tiny.truncated);
        assert!(tiny.gzip.len() <= 1024);
        assert!(tiny.gzip.len() <= full.gzip.len() || full.truncated);
        assert!(gunzip(&tiny.gzip).lines().count() < 200);
    }

    #[test]
    fn streaming_reader_matches_string_filter_and_stops_at_cap() {
        let first = line(
            "codex_event",
            serde_json::json!({"method": "item/completed", "params": {"n": 1}}),
        );
        let second = line(
            "codex_event",
            serde_json::json!({"method": "item/completed", "params": {"n": 2}}),
        );
        let raw = format!(
            "{first}\n{}\n{second}\n",
            line(
                "codex_event",
                serde_json::json!({"method": "item/reasoning/textDelta", "params": {"delta": "x"}})
            )
        );
        let (kept, truncated) = filter_transcript_reader(raw.as_bytes(), first.len() + 1);
        assert!(truncated);
        assert_eq!(kept, vec![first]);
        let payload = build_transcript_payload_from_reader(
            raw.as_bytes(),
            TRANSCRIPT_MAX_FILTERED_BYTES,
            TRANSCRIPT_MAX_GZIP_BYTES,
        );
        assert!(!payload.truncated);
        let text = gunzip(&payload.gzip);
        assert_eq!(text.lines().count(), 2);
        assert!(!text.contains("Delta"));
    }

    #[test]
    fn empty_input_yields_empty_valid_gzip() {
        let payload =
            build_transcript_payload("", TRANSCRIPT_MAX_FILTERED_BYTES, TRANSCRIPT_MAX_GZIP_BYTES);
        assert!(!payload.truncated);
        assert_eq!(gunzip(&payload.gzip), "");
    }
}

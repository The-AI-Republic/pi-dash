//! Agent-run transcript relay (PDASHOSS01-178, new system only).
//!
//! The transcript lives only on the runner machine in
//! `<runner data dir>/history/runs/<run_id>.jsonl`. The cloud never stores
//! or caches it: [`fetch_run_transcript`] subscribes to an ephemeral
//! Redis pub/sub channel keyed by a random request id, enqueues
//! `transcript_request` on the runner's outbox, waits for the runner's
//! reply, and returns the parsed entries to the web handler.
//! [`publish_transcript_reply`] is the runner upload side: it publishes
//! the reply frame on that channel (Redis keeps nothing when no waiter is
//! subscribed).
//!
//! Access is owner-only: the caller must own the runner **and** its dev
//! machine (when one is attached). Everyone else gets [`TranscriptOutcome::Forbidden`]
//! before any runner contact.

use std::io::Read as _;
use std::time::Duration;

use base64::Engine as _;
use flate2::read::GzDecoder;
use opendash_db::config::RunnerSettings;
use opendash_db::entity as orm;
use opendash_db::pool::sea_orm_connection;
use opendash_db::redis::{open_client, RedisHandle};
use opendash_db::runner_sessions::outbox as session_outbox;
use opendash_db::runner_sessions::outbox::OutboxError;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QuerySelect};
use serde_json::{json, Map, Value};
use uuid::Uuid;

/// Lowest runner version that understands `ServerMsg::TranscriptRequest`.
/// The next runner release after 0.1.43; clients below it get the
/// `runner_too_old` state and are never sent the message.
pub const TRANSCRIPT_MIN_RUNNER_VERSION: &str = "0.1.44";

/// Extra time on top of one runner long-poll slice for the runner to read
/// the history file and upload the reply. The default slice is 25 s, so
/// the default wait is 45 s; `LONG_POLL_INTERVAL_SECS` can be up to 55 s,
/// so the wait is always derived from the configured interval rather than
/// fixed.
pub const TRANSCRIPT_UPLOAD_MARGIN_SECS: u64 = 20;

/// How long the request waits for the runner's reply: one configured
/// long-poll slice plus [`TRANSCRIPT_UPLOAD_MARGIN_SECS`].
pub fn transcript_wait_timeout(long_poll_interval_secs: i64) -> Duration {
    let interval = u64::try_from(long_poll_interval_secs).unwrap_or(25).max(1);
    Duration::from_secs(interval + TRANSCRIPT_UPLOAD_MARGIN_SECS)
}

/// Pub/sub channel prefix for one in-flight transcript request. The
/// channel holds nothing; messages are delivered only to a live
/// subscriber and discarded otherwise.
pub const TRANSCRIPT_CHANNEL_PREFIX: &str = "transcript:reply:";

/// Failure publishing a relay frame (Redis unreachable or unparsable URL).
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("transcript relay unavailable")]
pub struct TranscriptRelayError;

/// Malformed runner transcript payload (bad base64 or gzip).
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("invalid transcript payload")]
pub struct TranscriptPayloadError;

/// Result of one web transcript request, mapped to HTTP by the handler.
#[derive(Debug, Clone, PartialEq)]
pub enum TranscriptOutcome {
    /// The runner answered with its filtered transcript.
    Available {
        truncated: bool,
        entries: Vec<Value>,
    },
    /// Runner answered `not_found` / `disabled`: the local history file is
    /// gone or the runner refuses transcript requests.
    NoLongerAvailable { detail: Option<String> },
    /// The runner has no active session; the request was not buffered.
    RunnerOffline,
    /// The runner's reported version predates transcript support.
    RunnerTooOld,
    /// The runner looked online but did not answer within the wait.
    TimedOut,
    /// Caller is not the owner of the runner (and its dev machine).
    Forbidden,
    /// No run with this id exists.
    RunNotFound,
    /// Redis (the outbox + relay) is not configured or failed.
    RelayUnavailable,
    /// An unexpected server-side failure.
    Internal,
}

/// Per-request pub/sub channel name.
pub fn transcript_channel(request_id: &str) -> String {
    format!("{TRANSCRIPT_CHANNEL_PREFIX}{request_id}")
}

/// Parse a semver-ish runner version (`0.1.44`, `v0.1.44`, `0.1.44-rc1`)
/// into `(major, minor, patch)`. Returns `None` for anything else.
pub fn parse_runner_version(raw: &str) -> Option<(u64, u64, u64)> {
    let core = raw.trim().trim_start_matches('v');
    let core = core.split(['-', '+']).next().unwrap_or(core);
    let mut parts = core.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next().unwrap_or("0").parse().ok()?;
    let patch = parts.next().unwrap_or("0").parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

/// Whether `runner_version` meets the transcript feature floor. An
/// unparsable or empty version (a runner that never reported one) is
/// treated as too old.
pub fn runner_supports_transcript(runner_version: &str) -> bool {
    let floor =
        parse_runner_version(TRANSCRIPT_MIN_RUNNER_VERSION).expect("floor version is valid semver");
    match parse_runner_version(runner_version) {
        Some(version) => version >= floor,
        None => false,
    }
}

/// Owner-only transcript access: the caller must own the runner and, when
/// a dev machine is attached, own that machine too.
pub fn is_transcript_owner(
    actor_id: Uuid,
    runner_owner_id: Uuid,
    dev_machine_owner_id: Option<Uuid>,
) -> bool {
    if actor_id != runner_owner_id {
        return false;
    }
    dev_machine_owner_id.is_none_or(|owner| owner == actor_id)
}

/// Build the outbox message for `ServerMsg::TranscriptRequest`.
pub fn transcript_request_message(request_id: Uuid, run_id: Uuid) -> Map<String, Value> {
    let mut message = Map::new();
    message.insert("mid".to_owned(), Value::String(request_id.to_string()));
    message.insert(
        "type".to_owned(),
        Value::String("transcript_request".to_owned()),
    );
    message.insert(
        "request_id".to_owned(),
        Value::String(request_id.to_string()),
    );
    message.insert("run_id".to_owned(), Value::String(run_id.to_string()));
    message
}

/// Decode a runner's gzip+base64 transcript payload into the entries the
/// web viewer renders. Malformed lines are skipped (the runner's own
/// reader is equally tolerant).
pub fn render_available(
    truncated: bool,
    data: &str,
) -> Result<TranscriptOutcome, TranscriptPayloadError> {
    let gzip = base64::engine::general_purpose::STANDARD
        .decode(data)
        .map_err(|_| TranscriptPayloadError)?;
    let mut decoder = GzDecoder::new(gzip.as_slice());
    let mut text = String::new();
    decoder
        .read_to_string(&mut text)
        .map_err(|_| TranscriptPayloadError)?;
    let entries: Vec<Value> = text
        .lines()
        .filter_map(|line| {
            let line = line.trim();
            if line.is_empty() {
                return None;
            }
            serde_json::from_str::<Value>(line).ok()
        })
        .collect();
    Ok(TranscriptOutcome::Available { truncated, entries })
}

/// Publish one reply frame on the request's ephemeral channel. Keeps
/// nothing: with no live subscriber Redis drops the publish.
pub async fn publish_transcript_reply(
    redis_url: Option<&str>,
    frame: &Value,
    request_id: &str,
) -> Result<(), TranscriptRelayError> {
    let client = redis_url
        .and_then(|url| open_client(url).ok())
        .ok_or(TranscriptRelayError)?;
    let mut connection = client
        .get_multiplexed_async_connection()
        .await
        .map_err(|_| TranscriptRelayError)?;
    let channel = transcript_channel(request_id);
    let _: i64 = redis::cmd("PUBLISH")
        .arg(&channel)
        .arg(frame.to_string())
        .query_async(&mut connection)
        .await
        .map_err(|_| TranscriptRelayError)?;
    Ok(())
}

/// One relay frame as published on [`transcript_channel`].
#[derive(Debug, Clone, serde::Deserialize)]
struct RelayFrame {
    runner_id: Uuid,
    run_id: Uuid,
    request_id: Uuid,
    status: String,
    #[serde(default)]
    truncated: bool,
    #[serde(default)]
    data: Option<String>,
}

/// Target facts looked up from the run + runner + dev machine rows.
#[derive(Debug, Clone, PartialEq, Eq)]
struct TranscriptTarget {
    runner_id: Uuid,
    runner_owner_id: Uuid,
    runner_version: String,
    dev_machine_owner_id: Option<Uuid>,
}

enum TargetLookup {
    Found(TranscriptTarget),
    RunNotFound,
    /// The run has no runner (cloud runs, or a runner that was deleted) or
    /// its runner row is gone, so nobody can be the runner owner. Callers
    /// get `Forbidden`, matching the rule that everyone without access
    /// gets a 403 before any runner contact.
    Forbidden,
    Internal,
}

async fn lookup_target(pool: &sqlx::PgPool, run_id: Uuid) -> TargetLookup {
    use orm::agent_run::{Column as RunColumn, Entity as RunEntity};
    let run = RunEntity::find()
        .select_only()
        .columns([RunColumn::Id, RunColumn::RunnerId])
        .filter(RunColumn::Id.eq(run_id))
        .into_tuple::<(Uuid, Option<Uuid>)>()
        .one(&sea_orm_connection(pool))
        .await;
    let run = match run {
        Ok(Some((_id, runner_id))) => runner_id,
        Ok(None) => return TargetLookup::RunNotFound,
        Err(_) => return TargetLookup::Internal,
    };
    let Some(runner_id) = run else {
        return TargetLookup::Forbidden;
    };

    use orm::runner::{Column as RunnerColumn, Entity as RunnerEntity};
    let runner = RunnerEntity::find()
        .select_only()
        .columns([
            RunnerColumn::OwnerId,
            RunnerColumn::RunnerVersion,
            RunnerColumn::DevMachineId,
        ])
        .filter(RunnerColumn::Id.eq(runner_id))
        .into_tuple::<(Uuid, String, Option<Uuid>)>()
        .one(&sea_orm_connection(pool))
        .await;
    let (runner_owner_id, runner_version, dev_machine_id) = match runner {
        Ok(Some(row)) => row,
        Ok(None) => return TargetLookup::Forbidden,
        Err(_) => return TargetLookup::Internal,
    };
    let dev_machine_owner_id = match dev_machine_id {
        None => None,
        Some(machine_id) => {
            use orm::dev_machine::{Column as MachineColumn, Entity as MachineEntity};
            match MachineEntity::find()
                .select_only()
                .column(MachineColumn::OwnerId)
                .filter(MachineColumn::Id.eq(machine_id))
                .into_tuple::<Uuid>()
                .one(&sea_orm_connection(pool))
                .await
            {
                Ok(owner) => owner,
                Err(_) => return TargetLookup::Internal,
            }
        }
    };
    TargetLookup::Found(TranscriptTarget {
        runner_id,
        runner_owner_id,
        runner_version,
        dev_machine_owner_id,
    })
}

/// Full on-demand transcript fetch for the web handler: ownership check,
/// version floor, subscribe → enqueue → wait → decode.
pub async fn fetch_run_transcript(
    pool: &sqlx::PgPool,
    actor_id: Uuid,
    run_id: Uuid,
    redis_url: Option<&str>,
    redis_handle: Option<&RedisHandle>,
    settings: &RunnerSettings,
) -> TranscriptOutcome {
    let target = match lookup_target(pool, run_id).await {
        TargetLookup::Found(target) => target,
        TargetLookup::RunNotFound => return TranscriptOutcome::RunNotFound,
        TargetLookup::Forbidden => return TranscriptOutcome::Forbidden,
        TargetLookup::Internal => return TranscriptOutcome::Internal,
    };
    if !is_transcript_owner(
        actor_id,
        target.runner_owner_id,
        target.dev_machine_owner_id,
    ) {
        return TranscriptOutcome::Forbidden;
    }
    if !runner_supports_transcript(&target.runner_version) {
        return TranscriptOutcome::RunnerTooOld;
    }
    let (Some(redis_url), Some(handle)) = (redis_url.filter(|url| !url.is_empty()), redis_handle)
    else {
        return TranscriptOutcome::RelayUnavailable;
    };
    let Some(redis) = open_client(redis_url).ok() else {
        return TranscriptOutcome::RelayUnavailable;
    };

    let request_id = Uuid::new_v4();
    let channel = transcript_channel(&request_id.to_string());
    // Subscribe BEFORE enqueueing so a fast reply cannot be lost between
    // the two steps (the channel stores nothing).
    let mut pubsub = match handle.subscribe(&channel).await {
        Ok(pubsub) => pubsub,
        Err(_) => return TranscriptOutcome::Internal,
    };

    let message = transcript_request_message(request_id, run_id);
    match session_outbox::enqueue_for_runner(
        Some(&redis),
        pool,
        settings,
        target.runner_id,
        &message,
    )
    .await
    {
        Ok(Some(_stream_id)) => {}
        Ok(None) => return TranscriptOutcome::RunnerOffline,
        Err(OutboxError::RunnerOffline { .. }) => return TranscriptOutcome::RunnerOffline,
        Err(_) => return TranscriptOutcome::Internal,
    }

    let deadline =
        tokio::time::Instant::now() + transcript_wait_timeout(settings.long_poll_interval_secs);
    loop {
        let Some(remaining) = deadline.checked_duration_since(tokio::time::Instant::now()) else {
            return TranscriptOutcome::TimedOut;
        };
        let payload = match tokio::time::timeout(remaining, handle.next_payload(&mut pubsub)).await
        {
            Err(_) => return TranscriptOutcome::TimedOut,
            Ok(Ok(payload)) => payload,
            Ok(Err(_)) => return TranscriptOutcome::Internal,
        };
        let Ok(frame) = serde_json::from_slice::<RelayFrame>(&payload) else {
            continue;
        };
        if frame.runner_id != target.runner_id
            || frame.run_id != run_id
            || frame.request_id != request_id
        {
            continue;
        }
        match frame.status.as_str() {
            "available" => {
                let Some(data) = frame.data.as_deref() else {
                    return TranscriptOutcome::Internal;
                };
                return match render_available(frame.truncated, data) {
                    Ok(outcome) => outcome,
                    Err(_) => TranscriptOutcome::Internal,
                };
            }
            "not_found" => return TranscriptOutcome::NoLongerAvailable { detail: None },
            "disabled" => {
                return TranscriptOutcome::NoLongerAvailable {
                    detail: Some("Transcript sharing is turned off on this runner.".to_owned()),
                };
            }
            _ => continue,
        }
    }
}

/// Build the reply frame the daemon upload handler publishes.
pub fn reply_frame(
    runner_id: Uuid,
    run_id: Uuid,
    request_id: Uuid,
    status: &str,
    truncated: bool,
    data: Option<&str>,
) -> Value {
    json!({
        "runner_id": runner_id,
        "run_id": run_id,
        "request_id": request_id,
        "status": status,
        "truncated": truncated,
        "data": data,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_floor_accepts_next_release_and_newer() {
        assert!(runner_supports_transcript("0.1.44"));
        assert!(runner_supports_transcript("0.1.45"));
        assert!(runner_supports_transcript("0.2.0"));
        assert!(runner_supports_transcript("1.0.0"));
        assert!(runner_supports_transcript("0.1.44-rc1"));
        assert!(runner_supports_transcript("v0.1.44"));
    }

    #[test]
    fn version_floor_rejects_current_and_garbage() {
        assert!(!runner_supports_transcript("0.1.43"));
        assert!(!runner_supports_transcript("0.1.9"));
        assert!(!runner_supports_transcript("0.0.99"));
        assert!(!runner_supports_transcript(""));
        assert!(!runner_supports_transcript("unknown"));
        assert!(!runner_supports_transcript("0.1.44.1"));
    }

    #[test]
    fn wait_timeout_follows_the_configured_long_poll_interval() {
        assert_eq!(transcript_wait_timeout(25), Duration::from_secs(45));
        assert_eq!(transcript_wait_timeout(55), Duration::from_secs(75));
        assert_eq!(transcript_wait_timeout(1), Duration::from_secs(21));
        assert_eq!(transcript_wait_timeout(0), Duration::from_secs(21));
        assert_eq!(transcript_wait_timeout(-5), Duration::from_secs(45));
    }

    #[test]
    fn owner_check_requires_runner_and_machine_owner() {
        let owner = Uuid::new_v4();
        let other = Uuid::new_v4();
        assert!(is_transcript_owner(owner, owner, None));
        assert!(is_transcript_owner(owner, owner, Some(owner)));
        assert!(!is_transcript_owner(other, owner, None));
        assert!(!is_transcript_owner(other, owner, Some(owner)));
        assert!(!is_transcript_owner(owner, owner, Some(other)));
        assert!(!is_transcript_owner(owner, other, Some(owner)));
    }

    #[test]
    fn channel_is_keyed_by_request_id() {
        let id = Uuid::parse_str("11111111-2222-4333-8444-555555555555").unwrap();
        assert_eq!(
            transcript_channel(&id.to_string()),
            "transcript:reply:11111111-2222-4333-8444-555555555555"
        );
    }

    #[test]
    fn request_message_matches_the_outbox_contract() {
        let request_id = Uuid::new_v4();
        let run_id = Uuid::new_v4();
        let message = transcript_request_message(request_id, run_id);
        assert_eq!(message["type"], json!("transcript_request"));
        assert_eq!(message["mid"], json!(request_id.to_string()));
        assert_eq!(message["request_id"], json!(request_id.to_string()));
        assert_eq!(message["run_id"], json!(run_id.to_string()));
    }

    #[test]
    fn render_available_decodes_gzip_lines() {
        use flate2::write::GzEncoder;
        use flate2::Compression;
        use std::io::Write as _;

        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder
            .write_all(b"{\"kind\":\"header\",\"run_id\":\"r\"}\nnot json\n{\"kind\":\"footer\"}\n")
            .unwrap();
        let gzip = encoder.finish().unwrap();
        let b64 = base64::engine::general_purpose::STANDARD.encode(&gzip);
        let outcome = render_available(true, &b64).expect("decodes");
        match outcome {
            TranscriptOutcome::Available { truncated, entries } => {
                assert!(truncated);
                assert_eq!(entries.len(), 2);
                assert_eq!(entries[0]["kind"], json!("header"));
                assert_eq!(entries[1]["kind"], json!("footer"));
            }
            other => panic!("expected Available, got {other:?}"),
        }
    }

    #[test]
    fn render_available_rejects_non_base64_or_non_gzip() {
        assert!(render_available(false, "***").is_err());
        let plain = base64::engine::general_purpose::STANDARD.encode(b"{}");
        assert!(render_available(false, &plain).is_err());
    }

    #[test]
    fn reply_frame_carries_identity_and_status() {
        let runner_id = Uuid::new_v4();
        let run_id = Uuid::new_v4();
        let request_id = Uuid::new_v4();
        let frame = reply_frame(runner_id, run_id, request_id, "not_found", false, None);
        assert_eq!(frame["runner_id"], json!(runner_id));
        assert_eq!(frame["run_id"], json!(run_id));
        assert_eq!(frame["request_id"], json!(request_id));
        assert_eq!(frame["status"], json!("not_found"));
        assert_eq!(frame["truncated"], json!(false));
        assert!(frame["data"].is_null());
    }
}

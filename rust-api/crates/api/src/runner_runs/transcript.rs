//! Agent-run transcript endpoints (PDASHOSS01-178, new system only).
//!
//! Thin HTTP layer over `pidash_services::runner_runs::transcript`, which
//! owns the ownership lookup, the outbox request, the ephemeral Redis
//! pub/sub relay and the gzip decode. The cloud never stores or caches
//! transcript content.
//!
//! * [`run_transcript`] — `POST /api/runners/runs/{run_id}/transcript/`
//!   (session auth, runner-owner only). Returns one of the five states:
//!   `available`, `no_longer_available`, `runner_offline`,
//!   `runner_too_old`, `timed_out`.
//! * [`daemon_transcript_reply`] — `POST /api/v1/runner/runs/{run_id}/transcript/`
//!   (daemon auth). Verifies the run belongs to the runner and publishes
//!   `ClientMsg::TranscriptReply` on `transcript:reply:{request_id}`.

#![allow(clippy::result_large_err)]

use axum::extract::{Path, Request, State};
use axum::http::StatusCode;
use axum::response::Response;
use axum::Extension;
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;

use pidash_services::runner_runs::transcript::{self as transcript_service, TranscriptOutcome};

use super::run_endpoints::resolve_run;
use super::{
    ALLOW_RUN_DAEMON, ALLOW_RUN_TRANSCRIPT, authenticate_daemon, is_uuid_path_segment,
    json_response, pool_of, server_error, view_response,
};
use crate::license::{UNAUTHENTICATED_BODY, resolve_actor};
use crate::middleware::SessionHandle;
use crate::state::AppState;

/// Compact 403 body for a caller who is not the runner's owner.
pub const TRANSCRIPT_FORBIDDEN_BODY: &str = r#"{"error":"forbidden"}"#;

/// 404 body shared with the run endpoints.
pub const RUN_NOT_FOUND_BODY: &str = r#"{"error":"not found"}"#;

/// 503 body when Redis (outbox + relay) is not configured or reachable.
pub const TRANSCRIPT_RELAY_UNAVAILABLE_BODY: &str = r#"{"error":"transcript relay unavailable"}"#;

/// 400 body for a malformed runner reply.
pub const INVALID_REPLY_BODY: &str = r#"{"error":"invalid transcript reply"}"#;

fn state_response(state: &str) -> Response {
    json_response(StatusCode::OK, json!({ "state": state }).to_string())
}

/// Fields a runner sends in `ClientMsg::TranscriptReply`.
#[derive(Debug, Clone, Deserialize)]
pub struct RunnerReplyBody {
    pub request_id: Uuid,
    pub run_id: Uuid,
    pub status: String,
    #[serde(default)]
    pub truncated: bool,
    #[serde(default)]
    pub data: Option<String>,
}

impl RunnerReplyBody {
    /// Validate the status token and required payload shape.
    pub fn is_valid(&self) -> bool {
        match self.status.as_str() {
            "available" => self.data.is_some(),
            "not_found" | "disabled" => true,
            _ => false,
        }
    }
}

fn outcome_response(outcome: TranscriptOutcome) -> Response {
    match outcome {
        TranscriptOutcome::Available {
            truncated,
            entries,
        } => json_response(
            StatusCode::OK,
            json!({
                "state": "available",
                "truncated": truncated,
                "entries": entries,
            })
            .to_string(),
        ),
        TranscriptOutcome::NoLongerAvailable { detail: None } => {
            state_response("no_longer_available")
        }
        TranscriptOutcome::NoLongerAvailable { detail: Some(detail) } => json_response(
            StatusCode::OK,
            json!({
                "state": "no_longer_available",
                "detail": detail,
            })
            .to_string(),
        ),
        TranscriptOutcome::RunnerOffline => state_response("runner_offline"),
        TranscriptOutcome::RunnerTooOld => state_response("runner_too_old"),
        TranscriptOutcome::TimedOut => state_response("timed_out"),
        TranscriptOutcome::Forbidden => {
            json_response(StatusCode::FORBIDDEN, TRANSCRIPT_FORBIDDEN_BODY.to_owned())
        }
        TranscriptOutcome::RunNotFound => {
            json_response(StatusCode::NOT_FOUND, RUN_NOT_FOUND_BODY.to_owned())
        }
        TranscriptOutcome::RelayUnavailable => json_response(
            StatusCode::SERVICE_UNAVAILABLE,
            TRANSCRIPT_RELAY_UNAVAILABLE_BODY.to_owned(),
        ),
        TranscriptOutcome::Internal => server_error(),
    }
}

// ---------------------------------------------------------------------------
// Web endpoint: POST /api/runners/runs/{run_id}/transcript/
// ---------------------------------------------------------------------------

/// `POST /api/runners/runs/{run_id}/transcript/` (PDASHOSS01-178).
pub async fn run_transcript(
    State(state): State<AppState>,
    Path(run_raw): Path<String>,
    extension: Option<Extension<SessionHandle>>,
) -> Response {
    view_response(
        run_transcript_inner(state, run_raw, extension).await,
        ALLOW_RUN_TRANSCRIPT,
    )
}

async fn run_transcript_inner(
    state: AppState,
    run_raw: String,
    extension: Option<Extension<SessionHandle>>,
) -> Response {
    if !is_uuid_path_segment(&run_raw) {
        return json_response(StatusCode::NOT_FOUND, RUN_NOT_FOUND_BODY.to_owned());
    }
    let run_id: Uuid = run_raw.parse().expect("checked segment");
    let pool = match pool_of(&state) {
        Ok(pool) => pool.clone(),
        Err(response) => return response,
    };
    let actor = match resolve_actor(&pool, state.settings().secret_key.as_bytes(), extension).await
    {
        Ok(Some(actor)) => actor,
        Ok(None) => {
            return json_response(StatusCode::UNAUTHORIZED, UNAUTHENTICATED_BODY.to_owned());
        }
        Err(_) => return server_error(),
    };
    let outcome = transcript_service::fetch_run_transcript(
        &pool,
        actor.id,
        run_id,
        state.settings().redis.url.as_deref(),
        state.redis(),
        &state.settings().runner,
    )
    .await;
    outcome_response(outcome)
}

// ---------------------------------------------------------------------------
// Daemon endpoint: POST /api/v1/runner/runs/{run_id}/transcript/
// ---------------------------------------------------------------------------

/// `POST /api/v1/runner/runs/{run_id}/transcript/` — receives
/// `ClientMsg::TranscriptReply`, verifies the run belongs to the runner,
/// and publishes it on the request's ephemeral channel.
pub async fn daemon_transcript_reply(
    State(state): State<AppState>,
    Path(run_raw): Path<String>,
    req: Request,
) -> Response {
    view_response(
        daemon_transcript_reply_inner(state, run_raw, req).await,
        ALLOW_RUN_DAEMON,
    )
}

async fn daemon_transcript_reply_inner(
    state: AppState,
    run_raw: String,
    req: Request,
) -> Response {
    if !is_uuid_path_segment(&run_raw) {
        return json_response(
            StatusCode::NOT_FOUND,
            r#"{"error":"run_not_found"}"#.to_owned(),
        );
    }
    let run_id: Uuid = run_raw.parse().expect("checked segment");
    let pool = match pool_of(&state) {
        Ok(pool) => pool.clone(),
        Err(response) => return response,
    };
    let secret = state.settings().secret_key.clone();
    let runner = match authenticate_daemon(&pool, secret.as_bytes(), req.headers()).await {
        Ok(runner) => runner,
        Err(response) => return response,
    };
    let resolved = match resolve_run(&pool, run_id, runner.as_ref()).await {
        Ok(resolved) => resolved,
        Err(response) => return response,
    };
    let Some(runner) = runner else {
        // `resolve_run` already 403s anonymous callers.
        return server_error();
    };
    let (_parts, body) = req.into_parts();
    let bytes = match axum::body::to_bytes(body, usize::MAX).await {
        Ok(bytes) => bytes,
        Err(_) => return server_error(),
    };
    let reply: RunnerReplyBody = match serde_json::from_slice(&bytes) {
        Ok(reply) => reply,
        Err(_) => {
            return json_response(StatusCode::BAD_REQUEST, INVALID_REPLY_BODY.to_owned());
        }
    };
    if !reply.is_valid() || reply.run_id != resolved.id {
        return json_response(StatusCode::BAD_REQUEST, INVALID_REPLY_BODY.to_owned());
    }
    let frame = transcript_service::reply_frame(
        runner.id,
        reply.run_id,
        reply.request_id,
        &reply.status,
        reply.truncated,
        reply.data.as_deref(),
    );
    if transcript_service::publish_transcript_reply(
        state.settings().redis.url.as_deref(),
        &frame,
        &reply.request_id.to_string(),
    )
    .await
    .is_err()
    {
        return json_response(
            StatusCode::SERVICE_UNAVAILABLE,
            TRANSCRIPT_RELAY_UNAVAILABLE_BODY.to_owned(),
        );
    }
    json_response(StatusCode::OK, r#"{"ok":true}"#.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reply_body_validation_matches_status_shape() {
        let request_id = Uuid::new_v4();
        let run_id = Uuid::new_v4();
        let available = RunnerReplyBody {
            request_id,
            run_id,
            status: "available".into(),
            truncated: false,
            data: Some("H4sI".into()),
        };
        assert!(available.is_valid());
        let missing_data = RunnerReplyBody {
            data: None,
            ..available.clone()
        };
        assert!(!missing_data.is_valid());
        let not_found = RunnerReplyBody {
            status: "not_found".into(),
            data: None,
            ..available.clone()
        };
        assert!(not_found.is_valid());
        let disabled = RunnerReplyBody {
            status: "disabled".into(),
            data: None,
            ..available.clone()
        };
        assert!(disabled.is_valid());
        let bogus = RunnerReplyBody {
            status: "wat".into(),
            data: None,
            ..available
        };
        assert!(!bogus.is_valid());
    }

    #[test]
    fn outcome_mapping_covers_the_five_states_and_denials() {
        let status_of = |outcome: TranscriptOutcome| {
            let response = outcome_response(outcome);
            (response.status(), response.into_body())
        };
        assert_eq!(
            status_of(TranscriptOutcome::RunnerOffline).0,
            StatusCode::OK
        );
        assert_eq!(
            status_of(TranscriptOutcome::RunnerTooOld).0,
            StatusCode::OK
        );
        assert_eq!(status_of(TranscriptOutcome::TimedOut).0, StatusCode::OK);
        assert_eq!(
            status_of(TranscriptOutcome::NoLongerAvailable { detail: None }).0,
            StatusCode::OK
        );
        assert_eq!(
            status_of(TranscriptOutcome::Forbidden).0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            status_of(TranscriptOutcome::RunNotFound).0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            status_of(TranscriptOutcome::RelayUnavailable).0,
            StatusCode::SERVICE_UNAVAILABLE
        );
    }
}

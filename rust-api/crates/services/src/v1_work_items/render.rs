//! v1 write-response and activity before-image rendering.
//!
//! The v1 handlers render from the snapshots the shared issue-update
//! operation loads (`UpdateGrant::issue` and `IssueUpdated::after`) instead
//! of re-fetching the row themselves. These wrappers turn a [`LoadedIssue`]
//! into the same response body and `current_instance` image the read
//! service renders for a `DecodedIssue`, mapping read failures onto the
//! operation's opaque internal error.

use chrono_tz::Tz;
use serde_json::Value;
use uuid::Uuid;

use crate::operations::error::OpError;
use crate::read::{self, DecodedIssue, LoadedIssue};

/// Render the v1 PATCH response for an issue snapshot, as the acting user
/// sees it (`active_run` shows the runner they may view).
pub async fn write_response(
    pool: &sqlx::PgPool,
    issue: &LoadedIssue,
    tz: &Tz,
    web_base: Option<&str>,
    actor_id: Uuid,
) -> Result<Value, OpError> {
    let decoded = DecodedIssue::from_loaded(issue, tz);
    read::render_write_response_as(pool, &decoded, tz, web_base, actor_id)
        .await
        .map_err(|_| OpError::Internal)
}

/// Render the `current_instance` before-image for an issue snapshot (no
/// `active_run` block: the image is persisted).
pub async fn current_instance(
    pool: &sqlx::PgPool,
    issue: &LoadedIssue,
    tz: &Tz,
    web_base: Option<&str>,
) -> Result<Value, OpError> {
    let decoded = DecodedIssue::from_loaded(issue, tz);
    read::render_current_instance(pool, &decoded, tz, web_base)
        .await
        .map_err(|_| OpError::Internal)
}

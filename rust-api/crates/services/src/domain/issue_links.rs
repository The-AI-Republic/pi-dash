//! `domain::issue_links`: the scoped work-item link write (NEWPIDASH-459).
//!
//! The v1 and app link creates gated the caller against the URL's project
//! and then inserted the row with the URL's issue id unchecked — a caller
//! could link onto another project's work item through a path they belong
//! to. The
//! insert takes a [`ScopedIssue`], which can only be built by loading the
//! row filtered by both its id and the gated project id, so the handler
//! cannot write the row without one. Validation and activity stay with the
//! caller (design D6).
//!
//! [`ScopedIssue`]: super::scope::ScopedIssue

use chrono::{DateTime, Utc};
use sea_orm::{ConnectionTrait, EntityTrait, Set};
use uuid::Uuid;

use opendash_db::entity::issue_links;

use super::scope::ScopedIssue;

/// One `issue_links` row: explicit audit (`created_by` binds the actor, the
/// column stays `NULL` for the cleared override; `updated_by` is never
/// written), explicit stamps, and the validated `metadata` (the app create
/// binds caller-supplied metadata while v1 binds `{}`).
pub struct LinkInsert {
    pub id: Uuid,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub created_by: Option<Uuid>,
    pub title: Option<String>,
    pub url: String,
    pub metadata: serde_json::Value,
}

/// The `issue_links` `INSERT` (bare entity insert, no `ActiveModelBehavior`
/// hooks). The project, workspace and issue come from the scoped handle.
pub async fn insert_link(
    db: &impl ConnectionTrait,
    issue: &ScopedIssue,
    input: &LinkInsert,
) -> Result<(), sea_orm::DbErr> {
    issue_links::Entity::insert(issue_links::ActiveModel {
        id: Set(input.id),
        created_at: Set(input.created_at.fixed_offset()),
        updated_at: Set(input.updated_at.fixed_offset()),
        created_by_id: Set(input.created_by),
        updated_by_id: Set(None),
        project_id: Set(issue.project_id()),
        workspace_id: Set(issue.workspace_id()),
        issue_id: Set(issue.id()),
        title: Set(input.title.clone()),
        url: Set(input.url.clone()),
        metadata: Set(input.metadata.clone()),
        deleted_at: Set(None),
    })
    .exec(db)
    .await
    .map(|_| ())
}

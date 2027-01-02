//! `domain::social`: the scoped reaction, vote and subscriber writes
//! (NEWPIDASH-459).
//!
//! These rows used to be inserted directly in the api handlers after a
//! permission gate on the URL's project, with the target work item (or
//! comment) id taken from the URL unchecked — a caller could write onto
//! another project's rows through a path they belong to. Every function
//! here takes a [`ScopedIssue`] or [`ScopedComment`], which can only be
//! built by loading the row filtered by both its id and the gated project
//! id, so handlers cannot write these rows without one. Reads, validation
//! and activity fan-out stay with the callers (design D6).
//!
//! [`ScopedIssue`]: super::scope::ScopedIssue
//! [`ScopedComment`]: super::scope::ScopedComment

use chrono::{DateTime, Utc};
use sea_orm::{ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter, QuerySelect, Set};
use uuid::Uuid;

use opendash_db::entity::{comment_reactions, issue_reactions, issue_subscribers, issue_votes};

use super::scope::{ScopedComment, ScopedIssue};

/// One `issue_reactions` row: explicit audit (`BaseModel.save` binds the
/// actor as `created_by`, never `updated_by`) and explicit stamps.
pub struct IssueReactionInsert {
    pub id: Uuid,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub created_by: Option<Uuid>,
    pub actor_id: Uuid,
    pub reaction: String,
}

/// The `issue_reactions` `INSERT` (`BaseModel.save`: no `updated_by`, no
/// `deleted_at`). The project, workspace and issue come from the scoped
/// handle.
pub async fn insert_issue_reaction(
    db: &impl ConnectionTrait,
    issue: &ScopedIssue,
    input: &IssueReactionInsert,
) -> Result<(), sea_orm::DbErr> {
    issue_reactions::Entity::insert(issue_reactions::ActiveModel {
        id: Set(input.id),
        created_at: Set(input.created_at.fixed_offset()),
        updated_at: Set(input.updated_at.fixed_offset()),
        created_by_id: Set(input.created_by),
        updated_by_id: Set(None),
        deleted_at: Set(None),
        workspace_id: Set(issue.workspace_id()),
        project_id: Set(issue.project_id()),
        actor_id: Set(input.actor_id),
        issue_id: Set(issue.id()),
        reaction: Set(input.reaction.clone()),
    })
    .exec_without_returning(db)
    .await
    .map(|_| ())
}

/// One `comment_reactions` row: same audit shape as
/// [`IssueReactionInsert`].
pub struct CommentReactionInsert {
    pub id: Uuid,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub created_by: Option<Uuid>,
    pub actor_id: Uuid,
    pub reaction: String,
}

/// The `comment_reactions` `INSERT`. The project, workspace and comment
/// come from the scoped handle.
pub async fn insert_comment_reaction(
    db: &impl ConnectionTrait,
    comment: &ScopedComment,
    input: &CommentReactionInsert,
) -> Result<(), sea_orm::DbErr> {
    comment_reactions::Entity::insert(comment_reactions::ActiveModel {
        id: Set(input.id),
        created_at: Set(input.created_at.fixed_offset()),
        updated_at: Set(input.updated_at.fixed_offset()),
        created_by_id: Set(input.created_by),
        updated_by_id: Set(None),
        deleted_at: Set(None),
        workspace_id: Set(comment.issue().workspace_id()),
        project_id: Set(comment.issue().project_id()),
        actor_id: Set(input.actor_id),
        comment_id: Set(comment.id()),
        reaction: Set(input.reaction.clone()),
    })
    .exec_without_returning(db)
    .await
    .map(|_| ())
}

/// One `issue_subscribers` row: explicit audit (the subscriber create binds
/// the actor as `created_by`, never `updated_by`) and the client-set
/// soft-delete stamp (the app create binds validated `deleted_at` input).
pub struct SubscriberInsert {
    pub id: Uuid,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub deleted_at: Option<DateTime<Utc>>,
    pub created_by: Option<Uuid>,
    pub subscriber_id: Uuid,
}

/// The `issue_subscribers` `INSERT`. The project, workspace and issue come
/// from the scoped handle.
pub async fn insert_subscriber(
    db: &impl ConnectionTrait,
    issue: &ScopedIssue,
    input: &SubscriberInsert,
) -> Result<(), sea_orm::DbErr> {
    issue_subscribers::Entity::insert(issue_subscribers::ActiveModel {
        id: Set(input.id),
        created_at: Set(input.created_at.fixed_offset()),
        updated_at: Set(input.updated_at.fixed_offset()),
        deleted_at: Set(input.deleted_at.map(|stamp| stamp.fixed_offset())),
        created_by_id: Set(input.created_by),
        updated_by_id: Set(None),
        project_id: Set(issue.project_id()),
        workspace_id: Set(issue.workspace_id()),
        issue_id: Set(issue.id()),
        subscriber_id: Set(input.subscriber_id),
    })
    .exec_without_returning(db)
    .await
    .map(|_| ())
}

/// Rows per bulk `INSERT` statement: 9 binds a row keeps the statement well
/// under Postgres' 65,535-bind ceiling (the port of the old `unnest` form,
/// which bound two arrays, had no ceiling to hit).
const INSERT_CHUNK: usize = 5_000;

/// The bulk idempotent subscribe (`bulk_create(..., ignore_conflicts=True)`:
/// no transaction, no activity). The `issue_ids` must already be scoped to
/// (`workspace_id`, `project_id`) — the only producer is the scoped bulk
/// selection (`fetch_bulk_issues` filters slug + project + live) — and the
/// rows carry that same scope, so nothing outside it can be written.
#[allow(clippy::too_many_arguments)]
pub async fn insert_subscribers_many(
    db: &impl ConnectionTrait,
    workspace_id: Uuid,
    project_id: Uuid,
    subscriber_id: Uuid,
    actor_id: Uuid,
    now: DateTime<Utc>,
    issue_ids: &[Uuid],
) -> Result<(), sea_orm::DbErr> {
    use sea_orm::sea_query::OnConflict;
    let stamp = now.fixed_offset();
    for chunk in issue_ids.chunks(INSERT_CHUNK) {
        let rows = chunk
            .iter()
            .map(|&issue_id| issue_subscribers::ActiveModel {
                id: Set(Uuid::new_v4()),
                created_at: Set(stamp),
                updated_at: Set(stamp),
                created_by_id: Set(Some(actor_id)),
                updated_by_id: Set(Some(actor_id)),
                issue_id: Set(issue_id),
                project_id: Set(project_id),
                subscriber_id: Set(subscriber_id),
                workspace_id: Set(workspace_id),
                deleted_at: Set(None),
            });
        issue_subscribers::Entity::insert_many(rows)
            .on_conflict(OnConflict::new().do_nothing().to_owned())
            .exec_without_returning(db)
            .await
            .map(|_| ())?;
    }
    Ok(())
}

/// Record a public-board vote: the actor's live vote on this issue in this
/// project is updated in place, otherwise a row is inserted (`created_by`
/// and `updated_by` both bind the actor — the view assigns before saving).
/// Returns the vote row id. The issue (and therefore the project the vote
/// lands in) comes from the scoped handle.
pub async fn record_vote(
    db: &impl ConnectionTrait,
    issue: &ScopedIssue,
    actor_id: Uuid,
    vote: i32,
    now: DateTime<Utc>,
) -> Result<Uuid, sea_orm::DbErr> {
    let existing: Option<Uuid> = issue_votes::Entity::find()
        .select_only()
        .column(issue_votes::Column::Id)
        .filter(issue_votes::Column::IssueId.eq(issue.id()))
        .filter(issue_votes::Column::ActorId.eq(actor_id))
        .filter(issue_votes::Column::ProjectId.eq(issue.project_id()))
        .filter(issue_votes::Column::DeletedAt.is_null())
        .into_tuple()
        .one(db)
        .await?;
    let stamp = now.fixed_offset();
    match existing {
        Some(id) => {
            issue_votes::Entity::update_many()
                .col_expr(
                    issue_votes::Column::Vote,
                    sea_orm::sea_query::Expr::value(vote),
                )
                .col_expr(
                    issue_votes::Column::UpdatedAt,
                    sea_orm::sea_query::Expr::value(stamp),
                )
                .col_expr(
                    issue_votes::Column::UpdatedById,
                    sea_orm::sea_query::Expr::value(Some(actor_id)),
                )
                .filter(issue_votes::Column::Id.eq(id))
                .filter(issue_votes::Column::DeletedAt.is_null())
                .exec(db)
                .await?;
            Ok(id)
        }
        None => {
            let id = Uuid::new_v4();
            issue_votes::Entity::insert(issue_votes::ActiveModel {
                id: Set(id),
                created_at: Set(stamp),
                updated_at: Set(stamp),
                created_by_id: Set(Some(actor_id)),
                updated_by_id: Set(Some(actor_id)),
                deleted_at: Set(None),
                workspace_id: Set(issue.workspace_id()),
                project_id: Set(issue.project_id()),
                issue_id: Set(issue.id()),
                actor_id: Set(actor_id),
                vote: Set(vote),
            })
            .exec_without_returning(db)
            .await?;
            Ok(id)
        }
    }
}

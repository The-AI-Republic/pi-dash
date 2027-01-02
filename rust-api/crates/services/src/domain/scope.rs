//! Work-item scope handles (NEWPIDASH-459).
//!
//! Several write paths gate the caller against the project named in the URL
//! and then act on a work item (or comment) id from the URL without checking
//! it belongs to that project, so a caller can write onto another project's
//! rows through a path they belong to. Route-layer checks missed three
//! surfaces already (NEWPIDASH-170 fixed the main-app routes; the v1 comment
//! and link creates and the public-board comment/reaction/vote creates were
//! still unscoped), so the scope is enforced here, in the services domain
//! layer, below the handlers.
//!
//! A [`ScopedIssue`] (plus [`ScopedComment`]) can only be built by
//! [`ScopedIssue::resolve`] ([`ScopedComment::resolve`]), which loads the
//! row filtered by both its id and the gated project id
//! (`deleted_at IS NULL`). A miss — a bogus id or an id from another
//! project — answers [`ScopeError::NotFound`], and every domain write for
//! these tables takes the handle, not raw ids, so handlers cannot write
//! these rows without one.

use sea_orm::{ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter, QuerySelect};
use uuid::Uuid;

use opendash_db::entity::{issue_comments, issues};

/// A work item proven to belong to the gated project: the only way to name
/// the target of a comment, reaction, subscriber, vote or link write.
/// Fields stay private so the only constructor is [`ScopedIssue::resolve`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScopedIssue {
    id: Uuid,
    project_id: Uuid,
    workspace_id: Uuid,
    /// The row's author, for caller-side rules that need it (the app
    /// comment guest-view check).
    created_by: Option<Uuid>,
}

/// A comment proven to belong to the gated project, with its work item's
/// scope attached for activity rows. Fields stay private so the only
/// constructor is [`ScopedComment::resolve`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScopedComment {
    id: Uuid,
    issue: ScopedIssue,
}

/// Why a scope resolution failed: the row is missing, soft-deleted, or in
/// another project ([`ScopeError::NotFound`]), or the lookup itself failed.
#[derive(Debug)]
pub enum ScopeError {
    NotFound,
    Db(sea_orm::DbErr),
}

impl std::fmt::Display for ScopeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ScopeError::NotFound => write!(f, "scoped row not found"),
            ScopeError::Db(error) => write!(f, "scope lookup failed: {error}"),
        }
    }
}

impl std::error::Error for ScopeError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            ScopeError::NotFound => None,
            ScopeError::Db(error) => Some(error),
        }
    }
}

impl From<sea_orm::DbErr> for ScopeError {
    fn from(error: sea_orm::DbErr) -> Self {
        ScopeError::Db(error)
    }
}

impl ScopeError {
    /// Fold into a database error for system writers (sweeps, seeds,
    /// syncs): their rows are their own issues, so a miss is a data
    /// inconsistency, and the existing `is_not_found` handling keeps
    /// working.
    pub fn into_db_err(self) -> sea_orm::DbErr {
        match self {
            ScopeError::NotFound => sea_orm::DbErr::RecordNotFound("scoped issue".to_owned()),
            ScopeError::Db(error) => error,
        }
    }
}

impl ScopedIssue {
    /// Load the live work item with this id in this project. Anything else
    /// — a bogus id, a soft-deleted row, a row from another project — is
    /// [`ScopeError::NotFound`], which callers render as the route's
    /// existing 404.
    pub async fn resolve(
        db: &impl ConnectionTrait,
        issue_id: Uuid,
        project_id: Uuid,
    ) -> Result<Self, ScopeError> {
        let row: Option<(Uuid, Uuid, Uuid, Option<Uuid>)> = issues::Entity::find()
            .select_only()
            .columns([
                issues::Column::Id,
                issues::Column::ProjectId,
                issues::Column::WorkspaceId,
                issues::Column::CreatedById,
            ])
            .filter(issues::Column::Id.eq(issue_id))
            .filter(issues::Column::ProjectId.eq(project_id))
            .filter(issues::Column::DeletedAt.is_null())
            .into_tuple()
            .one(db)
            .await?;
        let Some((id, resolved_project, workspace_id, created_by)) = row else {
            return Err(ScopeError::NotFound);
        };
        Ok(ScopedIssue {
            id,
            project_id: resolved_project,
            workspace_id,
            created_by,
        })
    }

    pub fn id(&self) -> Uuid {
        self.id
    }

    pub fn project_id(&self) -> Uuid {
        self.project_id
    }

    pub fn workspace_id(&self) -> Uuid {
        self.workspace_id
    }

    pub fn created_by(&self) -> Option<Uuid> {
        self.created_by
    }
}

impl ScopedComment {
    /// Load the live comment with this id in this project, with its work
    /// item's scope attached. A bogus id, a soft-deleted row, or a comment
    /// from another project is [`ScopeError::NotFound`].
    pub async fn resolve(
        db: &impl ConnectionTrait,
        comment_id: Uuid,
        project_id: Uuid,
    ) -> Result<Self, ScopeError> {
        use sea_orm::RelationTrait;
        let row: Option<(Uuid, Uuid, Uuid, Uuid, Option<Uuid>)> = issue_comments::Entity::find()
            .select_only()
            .columns([
                issue_comments::Column::Id,
                issue_comments::Column::IssueId,
                issue_comments::Column::ProjectId,
                issue_comments::Column::WorkspaceId,
            ])
            .column_as(issues::Column::CreatedById, "issue_created_by")
            .join(
                sea_orm::JoinType::InnerJoin,
                issue_comments::Relation::Issues.def(),
            )
            .filter(issue_comments::Column::Id.eq(comment_id))
            .filter(issue_comments::Column::ProjectId.eq(project_id))
            .filter(issue_comments::Column::DeletedAt.is_null())
            .into_tuple()
            .one(db)
            .await?;
        let Some((id, issue_id, resolved_project, workspace_id, issue_created_by)) = row else {
            return Err(ScopeError::NotFound);
        };
        Ok(ScopedComment {
            id,
            issue: ScopedIssue {
                id: issue_id,
                project_id: resolved_project,
                workspace_id,
                created_by: issue_created_by,
            },
        })
    }

    pub fn id(&self) -> Uuid {
        self.id
    }

    /// The comment's work-item scope (the issue, project and workspace the
    /// comment row names — all three name the same project by construction).
    pub fn issue(&self) -> ScopedIssue {
        self.issue
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scope_error_display() {
        assert_eq!(
            ScopeError::NotFound.to_string(),
            "scoped row not found".to_owned()
        );
    }

    #[test]
    fn handles_expose_resolved_scope() {
        let issue = ScopedIssue {
            id: Uuid::nil(),
            project_id: Uuid::nil(),
            workspace_id: Uuid::nil(),
            created_by: None,
        };
        assert_eq!(issue.id(), Uuid::nil());
        assert_eq!(issue.project_id(), Uuid::nil());
        assert_eq!(issue.workspace_id(), Uuid::nil());
        let comment = ScopedComment {
            id: Uuid::nil(),
            issue,
        };
        assert_eq!(comment.id(), Uuid::nil());
        assert_eq!(comment.issue(), issue);
    }
}

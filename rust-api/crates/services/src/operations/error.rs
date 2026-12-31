//! Typed operation errors.
//!
//! Operations return [`OpError`]; each frontend's surface layer renders its
//! own status code and body from it. No HTTP status or wire shape belongs
//! here.

use std::fmt;

use chrono::{DateTime, Utc};

/// What went wrong inside an operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpError {
    Unauthenticated,
    Forbidden(ForbidReason),
    NotFound(Entity),
    ProjectArchived(ArchivedInfo),
    Invalid(Vec<FieldViolation>),
    Rule(RuleViolation),
    Conflict(ConflictKind),
    Stale { current_sha: String },
    Internal,
}

/// Why an actor is not allowed to perform an action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ForbidReason {
    /// No active membership in the workspace or project.
    NotMember,
    /// A member, but without a role the action requires.
    RoleTooLow,
    /// The actor has no runner assigned to the issue.
    NotIssueRunner,
    /// The action is a human action and the caller is inside an agent run.
    AgentRefused(String),
    /// The creator bypass no longer applies because the creator changed.
    CreatorChanged,
    /// The field carries authority and needs a role-earned grant.
    RoleOnlyField(Field),
    /// Only the row's own author or owner may perform the action.
    OwnerOnly,
    /// The actor is a guest and the object is outside their read scope.
    GuestScoped,
    /// Only a project admin or the object's creator may perform the action.
    NotAdminOrCreator,
    /// Any other named reason (a stable reason id, never wire text).
    Custom(&'static str),
}

/// The entity an operation could not find.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Entity {
    Workspace,
    Project,
    ProjectMember,
    WorkspaceAsset,
    Issue,
    Comment,
    Relation,
    IssueLink,
    Attachment,
    Workpad,
    PullRequest,
    CodeReviewLink,
    Label,
    State,
    Cycle,
    Module,
    Page,
    Sticky,
    Member,
    Invitation,
    IntakeIssue,
    Scheduler,
    SchedulerBinding,
    Runner,
    Pod,
    Run,
    User,
    View,
}

impl Entity {
    pub const fn as_str(self) -> &'static str {
        match self {
            Entity::Workspace => "workspace",
            Entity::Project => "project",
            Entity::ProjectMember => "project member",
            Entity::WorkspaceAsset => "workspace asset",
            Entity::Issue => "issue",
            Entity::Comment => "comment",
            Entity::Relation => "relation",
            Entity::IssueLink => "issue link",
            Entity::Attachment => "attachment",
            Entity::Workpad => "workpad",
            Entity::PullRequest => "pull request",
            Entity::CodeReviewLink => "code review link",
            Entity::Label => "label",
            Entity::State => "state",
            Entity::Cycle => "cycle",
            Entity::Module => "module",
            Entity::Page => "page",
            Entity::Sticky => "sticky",
            Entity::Member => "member",
            Entity::Invitation => "invitation",
            Entity::IntakeIssue => "intake issue",
            Entity::Scheduler => "scheduler",
            Entity::SchedulerBinding => "scheduler binding",
            Entity::Runner => "runner",
            Entity::Pod => "pod",
            Entity::Run => "run",
            Entity::User => "user",
            Entity::View => "view",
        }
    }
}

/// Facts about an archived project needed to render the refusal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchivedInfo {
    pub identifier: String,
    pub archived_at: DateTime<Utc>,
}

/// A field that can carry a field error or a role-only restriction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Field {
    Name,
    Description,
    State,
    Parent,
    Assignees,
    Labels,
    Priority,
    StartDate,
    TargetDate,
    AssignedPod,
    AssignedRunner,
    WorkType,
    CreatedBy,
    EstimatePoint,
    Type,
    DeletedAt,
    Point,
    DescriptionStripped,
    ComplexityScore,
    SequenceId,
    SortOrder,
    CompletedAt,
    ArchivedAt,
    IsDraft,
    ExternalSource,
    ExternalId,
    GitWorkBranch,
    CreatedVia,
    AgentExecutor,
    Project,
    Title,
    Body,
    Url,
    RelationType,
    Workpad,
    Email,
    Role,
    Other(&'static str),
}

impl Field {
    /// The canonical field key.
    pub const fn key(self) -> &'static str {
        match self {
            Field::Name => "name",
            Field::Description => "description",
            Field::State => "state",
            Field::Parent => "parent",
            Field::Assignees => "assignees",
            Field::Labels => "labels",
            Field::Priority => "priority",
            Field::StartDate => "start_date",
            Field::TargetDate => "target_date",
            Field::AssignedPod => "assigned_pod",
            Field::AssignedRunner => "assigned_runner",
            Field::WorkType => "work_type",
            Field::CreatedBy => "created_by",
            Field::EstimatePoint => "estimate_point",
            Field::Type => "type",
            Field::DeletedAt => "deleted_at",
            Field::Point => "point",
            Field::DescriptionStripped => "description_stripped",
            Field::ComplexityScore => "complexity_score",
            Field::SequenceId => "sequence_id",
            Field::SortOrder => "sort_order",
            Field::CompletedAt => "completed_at",
            Field::ArchivedAt => "archived_at",
            Field::IsDraft => "is_draft",
            Field::ExternalSource => "external_source",
            Field::ExternalId => "external_id",
            Field::GitWorkBranch => "git_work_branch",
            Field::CreatedVia => "created_via",
            Field::AgentExecutor => "agent_executor",
            Field::Project => "project",
            Field::Title => "title",
            Field::Body => "body",
            Field::Url => "url",
            Field::RelationType => "relation_type",
            Field::Workpad => "workpad",
            Field::Email => "email",
            Field::Role => "role",
            Field::Other(name) => name,
        }
    }
}

/// One invalid field: its field id, the rule id that failed, and the key
/// the caller used (when there is one) so a renderer can echo it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldViolation {
    pub field: Field,
    /// Stable rule id (for example `required`, `invalid`, `max_length`).
    pub rule: &'static str,
    /// The key the caller used, when known.
    pub wire: Option<String>,
    /// The exact frontend message when a wire adapter produced the
    /// violation (dynamic bounds, choices, echoes, and so on). `None`
    /// leaves rendering to the frontend's rule table.
    pub message: Option<String>,
    /// The list-item index for an indexed list-field error.
    pub index: Option<usize>,
}

impl FieldViolation {
    pub fn new(field: Field, rule: &'static str, wire: Option<String>) -> Self {
        Self {
            field,
            rule,
            wire,
            message: None,
            index: None,
        }
    }

    /// Attach the exact frontend message.
    pub fn with_message(mut self, message: impl Into<String>) -> Self {
        self.message = Some(message.into());
        self
    }

    /// Attach the list-item index for an indexed list-field error.
    pub fn with_index(mut self, index: usize) -> Self {
        self.index = Some(index);
        self
    }
}

/// An object-level rule that refused the operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RuleViolation {
    StartExceedsTarget,
    StateWrongProject,
    ParentWrongProject,
    EstimatePointWrongProject,
    InvalidHtml,
    HtmlContentInvalid,
    BinaryInvalid,
    PodWrongProject,
    PodReassignActiveRun,
    WorkTypeLocked,
    UnknownWorkType,
    RunnerNotFound,
    RunnerWrongProject,
    RunnerPodMismatch,
    RunnerRevoked,
    RunnerOwnerNotOnIssue,
    ActiveRunInProgress,
    ExecutorUnknown,
    ExecutorMidFlight,
    Custom(String),
}

/// A duplicate or state conflict.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConflictKind {
    /// An issue already exists for the same external source and id.
    ExternalDuplicate {
        /// The issue being updated when the duplicate was found.
        existing: String,
        /// The other issue that holds the duplicate external pair.
        conflicting: String,
    },
    /// The issue is synced with git and cannot take this change here.
    GitSynced,
    /// A row with the same unique value already exists.
    AlreadyExists(Entity),
    /// Any other named conflict.
    Custom(String),
}

impl fmt::Display for OpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            OpError::Unauthenticated => write!(f, "unauthenticated"),
            OpError::Forbidden(reason) => write!(f, "forbidden ({reason:?})"),
            OpError::NotFound(entity) => write!(f, "{} not found", entity.as_str()),
            OpError::ProjectArchived(info) => {
                write!(f, "project {} is archived", info.identifier)
            }
            OpError::Invalid(violations) => {
                write!(f, "invalid input ({} field violation(s))", violations.len())
            }
            OpError::Rule(rule) => write!(f, "rule violation: {rule:?}"),
            OpError::Conflict(kind) => write!(f, "conflict: {kind:?}"),
            OpError::Stale { current_sha } => write!(f, "stale: current sha {current_sha}"),
            OpError::Internal => write!(f, "internal error"),
        }
    }
}

impl std::error::Error for OpError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unauthenticated_and_internal_are_distinct() {
        assert_ne!(OpError::Unauthenticated, OpError::Internal);
        assert_eq!(OpError::Unauthenticated.to_string(), "unauthenticated");
        assert_eq!(OpError::Internal.to_string(), "internal error");
    }

    #[test]
    fn forbidden_carries_its_reason() {
        let reason = ForbidReason::RoleOnlyField(Field::CreatedBy);
        assert_eq!(
            OpError::Forbidden(reason.clone()),
            OpError::Forbidden(ForbidReason::RoleOnlyField(Field::CreatedBy))
        );
        assert_ne!(
            OpError::Forbidden(reason),
            OpError::Forbidden(ForbidReason::RoleTooLow)
        );
        let refused = OpError::Forbidden(ForbidReason::AgentRefused("delete".to_owned()));
        assert!(refused.to_string().contains("AgentRefused"));
    }

    #[test]
    fn not_found_names_the_entity() {
        assert_eq!(
            OpError::NotFound(Entity::Project).to_string(),
            "project not found"
        );
        assert_eq!(
            OpError::NotFound(Entity::Issue),
            OpError::NotFound(Entity::Issue)
        );
        assert_ne!(
            OpError::NotFound(Entity::Issue),
            OpError::NotFound(Entity::Comment)
        );
        assert_eq!(Entity::CodeReviewLink.as_str(), "code review link");
    }

    #[test]
    fn archived_info_carries_identifier_and_instant() {
        let at = DateTime::parse_from_rfc3339("2026-11-13T18:57:37Z")
            .unwrap()
            .with_timezone(&Utc);
        let info = ArchivedInfo {
            identifier: "PROJ".to_owned(),
            archived_at: at,
        };
        let error = OpError::ProjectArchived(info);
        assert_eq!(error.to_string(), "project PROJ is archived");
    }

    #[test]
    fn field_violations_carry_field_rule_and_wire_name() {
        let violation = FieldViolation::new(Field::Name, "required", Some("title".to_owned()));
        assert_eq!(violation.field.key(), "name");
        assert_eq!(violation.rule, "required");
        assert_eq!(violation.wire.as_deref(), Some("title"));
        assert_eq!(
            OpError::Invalid(vec![violation.clone()]).to_string(),
            "invalid input (1 field violation(s))"
        );
        assert_ne!(
            OpError::Invalid(vec![violation]),
            OpError::Invalid(Vec::new())
        );
    }

    #[test]
    fn field_keys_include_known_and_other_fields() {
        assert_eq!(Field::CreatedBy.key(), "created_by");
        assert_eq!(Field::AssignedRunner.key(), "assigned_runner");
        assert_eq!(Field::Other("custom_key").key(), "custom_key");
    }

    #[test]
    fn rule_conflict_and_stale_carry_their_parts() {
        assert_eq!(
            OpError::Rule(RuleViolation::StartExceedsTarget).to_string(),
            "rule violation: StartExceedsTarget"
        );
        assert_eq!(
            OpError::Conflict(ConflictKind::ExternalDuplicate {
                existing: "abc".to_owned(),
                conflicting: "def".to_owned(),
            }),
            OpError::Conflict(ConflictKind::ExternalDuplicate {
                existing: "abc".to_owned(),
                conflicting: "def".to_owned(),
            })
        );
        assert_ne!(
            OpError::Conflict(ConflictKind::GitSynced),
            OpError::Conflict(ConflictKind::AlreadyExists(Entity::Issue))
        );
        let stale = OpError::Stale {
            current_sha: "deadbeef".to_owned(),
        };
        assert_eq!(stale.to_string(), "stale: current sha deadbeef");
    }
}

//! The one permission table and the authorization entry points.
//!
//! One [`Action`] per in-scope action, one [`Rule`] per action in [`rule`],
//! and the authorization entry points [`authorize_project`] and
//! [`authorize_workspace`]. A rule never takes the frontend surface: every
//! frontend reaches the same decision for the same actor and object.
//!
//! Authorization loads one [`MemberFacts`] set, decides against the one rule,
//! checks the archived-project rule and returns a grant
//! ([`ProjectGrant`] or [`WorkspaceGrant`]). A grant records how it was
//! earned ([`GrantBasis`]); an exception admits the action, not every field.
//! The rule names the fields that still need a role-earned grant in
//! `role_only_fields`, and a creator's grant is re-checked on the locked row.
//!
//! A list authorization also yields the row scope the read loader requires
//! ([`IssueListAccess`], with private fields). The list loader takes that
//! access as a required argument; a list cannot be loaded without it.

use std::fmt;

use chrono::{DateTime, Utc};
use pidash_auth::permissions::allow::{
    decide_allow, AllowFacts, AllowLevel, AllowSpec, CreatorGate,
};
use pidash_auth::permissions::Role;
use pidash_auth::TenantScope;
use pidash_db::entity::{
    cycles, issues, modules, project_members, projects, workspace_members, workspaces,
};
use pidash_db::v1_projects::models::project::{
    classify_lookup, normalize_identifier, ProjectLookup,
};
use pidash_types::WorkspaceId;
use sea_orm::entity::prelude::DateTimeWithTimeZone;
use sea_orm::{
    ColumnTrait, DatabaseConnection, EntityTrait, FromQueryResult, JoinType, QueryFilter,
    QuerySelect, RelationTrait,
};
use uuid::Uuid;

use crate::operations::actor::{Actor, RunContext};
use crate::operations::deps::Deps;
use crate::operations::error::{ArchivedInfo, Entity, Field, ForbidReason, OpError};
use crate::read::identity::is_user_active;

// ---------------------------------------------------------------------------
// Actions and the one rule table
// ---------------------------------------------------------------------------

/// One in-scope action.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Action {
    CodeReviewLinkCreate,
    CodeReviewLinkDelete,
    CodeReviewLinkList,
    CycleAddIssues,
    CycleArchive,
    CycleArchivedList,
    CycleCreate,
    CycleDelete,
    CycleGet,
    CycleGetIssue,
    CycleList,
    CycleListIssues,
    CycleRemoveIssue,
    CycleTransfer,
    CycleUnarchive,
    CycleUpdate,
    IssueActivityList,
    IssueCreate,
    IssueDelete,
    IssueGet,
    IssueList,
    IssueMove,
    IssueReTick,
    IssueSearch,
    IssueUpdate,
    ModuleAddIssues,
    ModuleArchive,
    ModuleArchivedList,
    ModuleCreate,
    ModuleDelete,
    ModuleGet,
    ModuleList,
    ModuleListIssues,
    ModuleRemoveIssue,
    ModuleUnarchive,
    ModuleUpdate,
    PrLinkAttach,
    PrLinkDetach,
    PrLinkList,
    ProjectCreate,
    ProjectDelete,
    ProjectList,
    ProjectUpdate,
    ProjectMemberAdd,
    ProjectMemberGet,
    ProjectMemberList,
    ProjectMemberRemove,
    ProjectMemberUpdate,
    RelationAdd,
    RelationList,
    RelationRemove,
    SchedulerCreate,
    SchedulerDelete,
    SchedulerList,
    SchedulerPatch,
    SchedulerRunNow,
    SchedulerRuns,
    SchedulerBindingInstall,
    SchedulerBindingList,
    SchedulerBindingPatch,
    SchedulerBindingUninstall,
    StateCreate,
    StateDelete,
    StateGet,
    StateList,
    StateUpdate,
    WorkpadGet,
    WorkpadUpdate,
}

impl Action {
    /// Every action in the table, in stable order.
    pub const ALL: [Action; 68] = [
        Action::CodeReviewLinkCreate,
        Action::CodeReviewLinkDelete,
        Action::CodeReviewLinkList,
        Action::CycleAddIssues,
        Action::CycleArchive,
        Action::CycleArchivedList,
        Action::CycleCreate,
        Action::CycleDelete,
        Action::CycleGet,
        Action::CycleGetIssue,
        Action::CycleList,
        Action::CycleListIssues,
        Action::CycleRemoveIssue,
        Action::CycleTransfer,
        Action::CycleUnarchive,
        Action::CycleUpdate,
        Action::IssueActivityList,
        Action::IssueCreate,
        Action::IssueDelete,
        Action::IssueGet,
        Action::IssueList,
        Action::IssueMove,
        Action::IssueReTick,
        Action::IssueSearch,
        Action::IssueUpdate,
        Action::ModuleAddIssues,
        Action::ModuleArchive,
        Action::ModuleArchivedList,
        Action::ModuleCreate,
        Action::ModuleDelete,
        Action::ModuleGet,
        Action::ModuleList,
        Action::ModuleListIssues,
        Action::ModuleRemoveIssue,
        Action::ModuleUnarchive,
        Action::ModuleUpdate,
        Action::PrLinkAttach,
        Action::PrLinkDetach,
        Action::PrLinkList,
        Action::ProjectCreate,
        Action::ProjectDelete,
        Action::ProjectList,
        Action::ProjectUpdate,
        Action::ProjectMemberAdd,
        Action::ProjectMemberGet,
        Action::ProjectMemberList,
        Action::ProjectMemberRemove,
        Action::ProjectMemberUpdate,
        Action::RelationAdd,
        Action::RelationList,
        Action::RelationRemove,
        Action::SchedulerCreate,
        Action::SchedulerDelete,
        Action::SchedulerList,
        Action::SchedulerPatch,
        Action::SchedulerRunNow,
        Action::SchedulerRuns,
        Action::SchedulerBindingInstall,
        Action::SchedulerBindingList,
        Action::SchedulerBindingPatch,
        Action::SchedulerBindingUninstall,
        Action::StateCreate,
        Action::StateDelete,
        Action::StateGet,
        Action::StateList,
        Action::StateUpdate,
        Action::WorkpadGet,
        Action::WorkpadUpdate,
    ];

    /// The catalogue action id.
    pub const fn as_str(self) -> &'static str {
        match self {
            Action::CodeReviewLinkCreate => "code_review_link.create",
            Action::CodeReviewLinkDelete => "code_review_link.delete",
            Action::CodeReviewLinkList => "code_review_link.list",
            Action::CycleAddIssues => "cycle.add_issues",
            Action::CycleArchive => "cycle.archive",
            Action::CycleArchivedList => "cycle.archived_list",
            Action::CycleCreate => "cycle.create",
            Action::CycleDelete => "cycle.delete",
            Action::CycleGet => "cycle.get",
            Action::CycleGetIssue => "cycle.get_issue",
            Action::CycleList => "cycle.list",
            Action::CycleListIssues => "cycle.list_issues",
            Action::CycleRemoveIssue => "cycle.remove_issue",
            Action::CycleTransfer => "cycle.transfer",
            Action::CycleUnarchive => "cycle.unarchive",
            Action::CycleUpdate => "cycle.update",
            Action::IssueActivityList => "issue.activity_list",
            Action::IssueCreate => "issue.create",
            Action::IssueDelete => "issue.delete",
            Action::IssueGet => "issue.get",
            Action::IssueList => "issue.list",
            Action::IssueMove => "issue.move",
            Action::IssueReTick => "issue.retick",
            Action::IssueSearch => "issue.search",
            Action::IssueUpdate => "issue.update",
            Action::ModuleAddIssues => "module.add_issues",
            Action::ModuleArchive => "module.archive",
            Action::ModuleArchivedList => "module.archived_list",
            Action::ModuleCreate => "module.create",
            Action::ModuleDelete => "module.delete",
            Action::ModuleGet => "module.get",
            Action::ModuleList => "module.list",
            Action::ModuleListIssues => "module.list_issues",
            Action::ModuleRemoveIssue => "module.remove_issue",
            Action::ModuleUnarchive => "module.unarchive",
            Action::ModuleUpdate => "module.update",
            Action::PrLinkAttach => "pr_link.attach",
            Action::PrLinkDetach => "pr_link.detach",
            Action::PrLinkList => "pr_link.list",
            Action::ProjectCreate => "project.create",
            Action::ProjectDelete => "project.delete",
            Action::ProjectList => "project.list",
            Action::ProjectUpdate => "project.update",
            Action::ProjectMemberAdd => "project_member.add",
            Action::ProjectMemberGet => "project_member.get",
            Action::ProjectMemberList => "project_member.list",
            Action::ProjectMemberRemove => "project_member.remove",
            Action::ProjectMemberUpdate => "project_member.update",
            Action::RelationAdd => "relation.add",
            Action::RelationList => "relation.list",
            Action::RelationRemove => "relation.remove",
            Action::SchedulerCreate => "scheduler.create",
            Action::SchedulerDelete => "scheduler.delete",
            Action::SchedulerList => "scheduler.list",
            Action::SchedulerPatch => "scheduler.patch",
            Action::SchedulerRunNow => "scheduler.run_now",
            Action::SchedulerRuns => "scheduler.runs",
            Action::SchedulerBindingInstall => "scheduler_binding.install",
            Action::SchedulerBindingList => "scheduler_binding.list",
            Action::SchedulerBindingPatch => "scheduler_binding.patch",
            Action::SchedulerBindingUninstall => "scheduler_binding.uninstall",
            Action::StateCreate => "state.create",
            Action::StateDelete => "state.delete",
            Action::StateGet => "state.get",
            Action::StateList => "state.list",
            Action::StateUpdate => "state.update",
            Action::WorkpadGet => "workpad.get",
            Action::WorkpadUpdate => "workpad.update",
        }
    }
}

/// The level at which a rule is decided.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Level {
    /// The actor needs an allowed active workspace membership.
    Workspace,
    /// The actor needs an allowed active project membership (or a bypass).
    Project,
    /// Any active signed-in user; no membership is required.
    SignedIn,
}

impl Level {
    /// The stable label used by the generated matrix.
    pub const fn as_str(self) -> &'static str {
        match self {
            Level::Workspace => "Workspace",
            Level::Project => "Project",
            Level::SignedIn => "SignedIn",
        }
    }
}

/// A set of roles (Admin, Member, Guest).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RoleSet {
    bits: u8,
}

impl RoleSet {
    /// No role.
    pub const NONE: Self = Self { bits: 0 };
    /// Admin only.
    pub const ADMIN: Self = Self { bits: 1 };
    /// Member only.
    pub const MEMBER: Self = Self { bits: 2 };
    /// Guest only.
    pub const GUEST: Self = Self { bits: 4 };
    /// Admin or Member.
    pub const ADMIN_MEMBER: Self = Self { bits: 1 | 2 };
    /// Admin, Member or Guest.
    pub const ALL: Self = Self { bits: 1 | 2 | 4 };

    /// Whether `role` is in this set.
    pub const fn contains(self, role: Role) -> bool {
        let bit = match role {
            Role::Admin => 1,
            Role::Member => 2,
            Role::Guest => 4,
        };
        self.bits & bit != 0
    }

    /// Whether the set has no role.
    pub const fn is_empty(self) -> bool {
        self.bits == 0
    }

    /// The stable label used by the generated matrix.
    pub const fn label(self) -> &'static str {
        match self.bits {
            0 => "none",
            1 => "Admin",
            2 => "Member",
            4 => "Guest",
            3 => "Admin, Member",
            5 => "Admin, Guest",
            6 => "Member, Guest",
            _ => "Admin, Member, Guest",
        }
    }
}

/// What a rule does when the target project is archived.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ArchivedRule {
    /// Refuse with [`OpError::ProjectArchived`].
    Refuse,
    /// Allow; the read's own loader handles archived rows.
    Allow,
}

impl ArchivedRule {
    /// The stable label used by the generated matrix.
    pub const fn as_str(self) -> &'static str {
        match self {
            ArchivedRule::Refuse => "Refuse",
            ArchivedRule::Allow => "Allow",
        }
    }
}

/// A project setting a rule reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Setting {
    /// `projects.guest_view_all_features`: a guest who is off sees only
    /// issues they created.
    GuestViewAllFeatures,
    /// `projects.members_can_edit_states`.
    MembersCanEditStates,
    /// `projects.network == 0` (a secret project).
    SecretProject,
}

impl Setting {
    /// The stored column/name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Setting::GuestViewAllFeatures => "guest_view_all_features",
            Setting::MembersCanEditStates => "members_can_edit_states",
            Setting::SecretProject => "secret_project",
        }
    }
}

/// A named custom check for a rule that does not reduce to the fields above.
///
/// The check runs on project-scoped decisions after the field-based decision
/// and can only further restrict. The second argument is the target object id
/// passed to [`authorize_project`] as `creator_of`, when one is known.
#[derive(Clone, Copy)]
pub struct CustomCheck {
    /// Stable name used in the generated matrix and in `ForbidReason::Custom`.
    pub name: &'static str,
    /// The check itself.
    pub check: fn(&MemberFacts, Option<Uuid>) -> bool,
}

impl CustomCheck {
    /// Build a named custom check.
    pub const fn new(name: &'static str, check: fn(&MemberFacts, Option<Uuid>) -> bool) -> Self {
        Self { name, check }
    }

    /// Evaluate the check against the loaded facts.
    pub fn evaluate(&self, facts: &MemberFacts, target: Option<Uuid>) -> bool {
        (self.check)(facts, target)
    }
}

impl PartialEq for CustomCheck {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name
    }
}

impl Eq for CustomCheck {}

impl fmt::Debug for CustomCheck {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("CustomCheck").field(&self.name).finish()
    }
}

/// One permission rule. The fields are the full vocabulary a rule may use;
/// no rule reads the frontend or the human/agent distinction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rule {
    /// At which level the membership is checked.
    pub level: Level,
    /// Roles allowed at that level.
    pub roles: RoleSet,
    /// The object's creator is admitted when they are an active workspace
    /// member (the web reference's creator gate).
    pub creator_bypass: bool,
    /// Only the row's own author or owner.
    pub owner_only: bool,
    /// Any active project member may pass when they are a workspace admin.
    pub workspace_admin_bypass: bool,
    /// What happens to an archived project.
    pub archived: ArchivedRule,
    /// Refuse a deactivated (or missing) user.
    pub require_active_user: bool,
    /// Project settings the decision reads.
    pub settings: &'static [Setting],
    /// Fields a bypass does not cover; a change needs a role-earned grant.
    pub role_only_fields: &'static [Field],
    /// Optional custom check for rules that do not reduce to fields.
    pub custom: Option<CustomCheck>,
}

const ROLE_ONLY_CREATED_BY: &[Field] = &[Field::CreatedBy];
const SETTINGS_GUEST_VIEW: &[Setting] = &[Setting::GuestViewAllFeatures];
const SETTINGS_MEMBERS_CAN_EDIT_STATES: &[Setting] = &[Setting::MembersCanEditStates];

/// Project admin or active workspace admin, with or without a project row.
/// The web project PATCH/DELETE inline check admits a workspace admin without
/// a project membership row (DR-128), and the default rule applies that
/// workspace-admin exception on every frontend (DR-130).
fn project_admin_or_workspace_admin(facts: &MemberFacts, _target: Option<Uuid>) -> bool {
    facts.has_project_role(Role::Admin) || facts.is_workspace_admin()
}

/// `can_mutate_states`: a project admin always; a project member when the
/// project sets `members_can_edit_states`; a workspace admin holding any
/// active project membership otherwise (project.py `can_mutate_states`).
fn can_mutate_states(facts: &MemberFacts, _target: Option<Uuid>) -> bool {
    facts.has_project_role(Role::Admin)
        || facts.is_workspace_admin()
        || facts.project_setting(Setting::MembersCanEditStates)
}

const CUSTOM_PROJECT_ADMIN_OR_WORKSPACE_ADMIN: CustomCheck = CustomCheck::new(
    "project_admin_or_workspace_admin",
    project_admin_or_workspace_admin,
);
const CUSTOM_CAN_MUTATE_STATES: CustomCheck =
    CustomCheck::new("can_mutate_states", can_mutate_states);

/// The one permission table: one rule per action.
pub const fn rule(action: Action) -> Rule {
    match action {
        Action::CodeReviewLinkCreate => Rule {
            level: Level::Project,
            roles: RoleSet::ADMIN_MEMBER,
            creator_bypass: false,
            owner_only: false,
            workspace_admin_bypass: false,
            archived: ArchivedRule::Refuse,
            require_active_user: true,
            settings: &[],
            role_only_fields: &[],
            custom: None,
        },
        Action::CodeReviewLinkDelete => Rule {
            level: Level::Project,
            roles: RoleSet::ADMIN_MEMBER,
            creator_bypass: false,
            owner_only: false,
            workspace_admin_bypass: false,
            archived: ArchivedRule::Refuse,
            require_active_user: true,
            settings: &[],
            role_only_fields: &[],
            custom: None,
        },
        Action::CodeReviewLinkList => Rule {
            level: Level::Project,
            roles: RoleSet::ALL,
            creator_bypass: false,
            owner_only: false,
            workspace_admin_bypass: false,
            archived: ArchivedRule::Refuse,
            require_active_user: true,
            settings: &[],
            role_only_fields: &[],
            custom: None,
        },
        Action::CycleAddIssues => Rule {
            level: Level::Project,
            roles: RoleSet::ADMIN_MEMBER,
            creator_bypass: false,
            owner_only: false,
            workspace_admin_bypass: true,
            archived: ArchivedRule::Allow,
            require_active_user: true,
            settings: &[],
            role_only_fields: &[],
            custom: None,
        },
        Action::CycleArchive => Rule {
            level: Level::Project,
            roles: RoleSet::ADMIN_MEMBER,
            creator_bypass: false,
            owner_only: false,
            workspace_admin_bypass: true,
            archived: ArchivedRule::Allow,
            require_active_user: true,
            settings: &[],
            role_only_fields: &[],
            custom: None,
        },
        Action::CycleArchivedList => Rule {
            level: Level::Project,
            roles: RoleSet::ALL,
            creator_bypass: false,
            owner_only: false,
            workspace_admin_bypass: true,
            archived: ArchivedRule::Allow,
            require_active_user: true,
            settings: &[],
            role_only_fields: &[],
            custom: None,
        },
        Action::CycleCreate => Rule {
            level: Level::Project,
            roles: RoleSet::ADMIN_MEMBER,
            creator_bypass: false,
            owner_only: false,
            workspace_admin_bypass: true,
            archived: ArchivedRule::Allow,
            require_active_user: true,
            settings: &[],
            role_only_fields: &[],
            custom: None,
        },
        Action::CycleDelete => Rule {
            level: Level::Project,
            roles: RoleSet::ADMIN,
            creator_bypass: true,
            owner_only: false,
            workspace_admin_bypass: true,
            archived: ArchivedRule::Allow,
            require_active_user: true,
            settings: &[],
            role_only_fields: &[],
            custom: None,
        },
        Action::CycleGet => Rule {
            level: Level::Project,
            roles: RoleSet::ALL,
            creator_bypass: false,
            owner_only: false,
            workspace_admin_bypass: true,
            archived: ArchivedRule::Allow,
            require_active_user: true,
            settings: &[],
            role_only_fields: &[],
            custom: None,
        },
        Action::CycleGetIssue => Rule {
            level: Level::Project,
            roles: RoleSet::ALL,
            creator_bypass: false,
            owner_only: false,
            workspace_admin_bypass: true,
            archived: ArchivedRule::Allow,
            require_active_user: true,
            settings: SETTINGS_GUEST_VIEW,
            role_only_fields: &[],
            custom: None,
        },
        Action::CycleList => Rule {
            level: Level::Project,
            roles: RoleSet::ALL,
            creator_bypass: false,
            owner_only: false,
            workspace_admin_bypass: true,
            archived: ArchivedRule::Allow,
            require_active_user: true,
            settings: &[],
            role_only_fields: &[],
            custom: None,
        },
        Action::CycleListIssues => Rule {
            level: Level::Project,
            roles: RoleSet::ALL,
            creator_bypass: false,
            owner_only: false,
            workspace_admin_bypass: true,
            archived: ArchivedRule::Allow,
            require_active_user: true,
            settings: SETTINGS_GUEST_VIEW,
            role_only_fields: &[],
            custom: None,
        },
        Action::CycleRemoveIssue => Rule {
            level: Level::Project,
            roles: RoleSet::ADMIN_MEMBER,
            creator_bypass: false,
            owner_only: false,
            workspace_admin_bypass: true,
            archived: ArchivedRule::Allow,
            require_active_user: true,
            settings: &[],
            role_only_fields: &[],
            custom: None,
        },
        Action::CycleTransfer => Rule {
            level: Level::Project,
            roles: RoleSet::ADMIN_MEMBER,
            creator_bypass: false,
            owner_only: false,
            workspace_admin_bypass: true,
            archived: ArchivedRule::Allow,
            require_active_user: true,
            settings: &[],
            role_only_fields: &[],
            custom: None,
        },
        Action::CycleUnarchive => Rule {
            level: Level::Project,
            roles: RoleSet::ADMIN_MEMBER,
            creator_bypass: false,
            owner_only: false,
            workspace_admin_bypass: true,
            archived: ArchivedRule::Allow,
            require_active_user: true,
            settings: &[],
            role_only_fields: &[],
            custom: None,
        },
        Action::CycleUpdate => Rule {
            level: Level::Project,
            roles: RoleSet::ADMIN_MEMBER,
            creator_bypass: false,
            owner_only: false,
            workspace_admin_bypass: true,
            archived: ArchivedRule::Allow,
            require_active_user: true,
            settings: &[],
            role_only_fields: &[],
            custom: None,
        },
        Action::IssueActivityList => Rule {
            level: Level::Project,
            roles: RoleSet::ALL,
            creator_bypass: false,
            owner_only: false,
            workspace_admin_bypass: true,
            archived: ArchivedRule::Refuse,
            require_active_user: true,
            settings: &[],
            role_only_fields: &[],
            custom: None,
        },
        Action::IssueCreate => Rule {
            level: Level::Project,
            roles: RoleSet::ADMIN_MEMBER,
            creator_bypass: false,
            owner_only: false,
            workspace_admin_bypass: true,
            archived: ArchivedRule::Refuse,
            require_active_user: true,
            settings: &[],
            // DR-17 / DR-24: `created_by` keeps the role-only rule.
            role_only_fields: ROLE_ONLY_CREATED_BY,
            custom: None,
        },
        Action::IssueDelete => Rule {
            level: Level::Project,
            roles: RoleSet::ADMIN,
            creator_bypass: true,
            owner_only: false,
            workspace_admin_bypass: true,
            archived: ArchivedRule::Refuse,
            require_active_user: true,
            settings: &[],
            role_only_fields: &[],
            custom: None,
        },
        Action::IssueGet => Rule {
            level: Level::Project,
            roles: RoleSet::ALL,
            creator_bypass: true,
            owner_only: false,
            workspace_admin_bypass: true,
            archived: ArchivedRule::Refuse,
            require_active_user: true,
            settings: SETTINGS_GUEST_VIEW,
            role_only_fields: &[],
            custom: None,
        },
        Action::IssueList => Rule {
            level: Level::Project,
            roles: RoleSet::ALL,
            creator_bypass: false,
            owner_only: false,
            workspace_admin_bypass: true,
            archived: ArchivedRule::Refuse,
            require_active_user: true,
            settings: SETTINGS_GUEST_VIEW,
            role_only_fields: &[],
            custom: None,
        },
        Action::IssueMove => Rule {
            level: Level::Project,
            roles: RoleSet::ADMIN_MEMBER,
            creator_bypass: false,
            owner_only: false,
            workspace_admin_bypass: true,
            archived: ArchivedRule::Refuse,
            require_active_user: true,
            settings: &[],
            role_only_fields: &[],
            custom: None,
        },
        Action::IssueReTick => Rule {
            level: Level::Project,
            roles: RoleSet::ADMIN_MEMBER,
            creator_bypass: false,
            owner_only: false,
            workspace_admin_bypass: false,
            archived: ArchivedRule::Refuse,
            require_active_user: true,
            settings: &[],
            role_only_fields: &[],
            custom: None,
        },
        Action::IssueSearch => Rule {
            level: Level::SignedIn,
            roles: RoleSet::NONE,
            creator_bypass: false,
            owner_only: false,
            workspace_admin_bypass: false,
            archived: ArchivedRule::Allow,
            require_active_user: true,
            settings: &[],
            role_only_fields: &[],
            custom: None,
        },
        Action::IssueUpdate => Rule {
            level: Level::Project,
            roles: RoleSet::ADMIN_MEMBER,
            creator_bypass: true,
            owner_only: false,
            workspace_admin_bypass: true,
            archived: ArchivedRule::Refuse,
            require_active_user: true,
            settings: &[],
            role_only_fields: ROLE_ONLY_CREATED_BY,
            custom: None,
        },
        Action::ModuleAddIssues => Rule {
            level: Level::Project,
            roles: RoleSet::ADMIN_MEMBER,
            creator_bypass: false,
            owner_only: false,
            workspace_admin_bypass: true,
            archived: ArchivedRule::Allow,
            require_active_user: true,
            settings: &[],
            role_only_fields: &[],
            custom: None,
        },
        Action::ModuleArchive => Rule {
            level: Level::Project,
            roles: RoleSet::ADMIN_MEMBER,
            creator_bypass: false,
            owner_only: false,
            workspace_admin_bypass: false,
            archived: ArchivedRule::Allow,
            require_active_user: true,
            settings: &[],
            role_only_fields: &[],
            custom: None,
        },
        Action::ModuleArchivedList => Rule {
            level: Level::Project,
            roles: RoleSet::ALL,
            creator_bypass: false,
            owner_only: false,
            workspace_admin_bypass: true,
            archived: ArchivedRule::Allow,
            require_active_user: true,
            settings: &[],
            role_only_fields: &[],
            custom: None,
        },
        Action::ModuleCreate => Rule {
            level: Level::Project,
            roles: RoleSet::ADMIN_MEMBER,
            creator_bypass: false,
            owner_only: false,
            workspace_admin_bypass: true,
            archived: ArchivedRule::Allow,
            require_active_user: true,
            settings: &[],
            role_only_fields: &[],
            custom: None,
        },
        Action::ModuleDelete => Rule {
            level: Level::Project,
            roles: RoleSet::ADMIN,
            creator_bypass: true,
            owner_only: false,
            workspace_admin_bypass: true,
            archived: ArchivedRule::Allow,
            require_active_user: true,
            settings: &[],
            role_only_fields: &[],
            custom: None,
        },
        Action::ModuleGet => Rule {
            level: Level::Project,
            roles: RoleSet::ALL,
            creator_bypass: false,
            owner_only: false,
            workspace_admin_bypass: true,
            archived: ArchivedRule::Allow,
            require_active_user: true,
            settings: &[],
            role_only_fields: &[],
            custom: None,
        },
        Action::ModuleList => Rule {
            level: Level::Project,
            roles: RoleSet::ALL,
            creator_bypass: false,
            owner_only: false,
            workspace_admin_bypass: true,
            archived: ArchivedRule::Allow,
            require_active_user: true,
            settings: &[],
            role_only_fields: &[],
            custom: None,
        },
        Action::ModuleListIssues => Rule {
            level: Level::Project,
            roles: RoleSet::ALL,
            creator_bypass: false,
            owner_only: false,
            workspace_admin_bypass: true,
            archived: ArchivedRule::Allow,
            require_active_user: true,
            settings: SETTINGS_GUEST_VIEW,
            role_only_fields: &[],
            custom: None,
        },
        Action::ModuleRemoveIssue => Rule {
            level: Level::Project,
            roles: RoleSet::ADMIN_MEMBER,
            creator_bypass: false,
            owner_only: false,
            workspace_admin_bypass: true,
            archived: ArchivedRule::Allow,
            require_active_user: true,
            settings: &[],
            role_only_fields: &[],
            custom: None,
        },
        Action::ModuleUnarchive => Rule {
            level: Level::Project,
            roles: RoleSet::ADMIN_MEMBER,
            creator_bypass: false,
            owner_only: false,
            workspace_admin_bypass: false,
            archived: ArchivedRule::Allow,
            require_active_user: true,
            settings: &[],
            role_only_fields: &[],
            custom: None,
        },
        Action::ModuleUpdate => Rule {
            level: Level::Project,
            roles: RoleSet::ADMIN_MEMBER,
            creator_bypass: false,
            owner_only: false,
            workspace_admin_bypass: true,
            archived: ArchivedRule::Allow,
            require_active_user: true,
            settings: &[],
            role_only_fields: &[],
            custom: None,
        },
        Action::PrLinkAttach => Rule {
            level: Level::Project,
            roles: RoleSet::ADMIN_MEMBER,
            creator_bypass: false,
            owner_only: false,
            workspace_admin_bypass: false,
            archived: ArchivedRule::Refuse,
            require_active_user: true,
            settings: &[],
            role_only_fields: &[],
            custom: None,
        },
        Action::PrLinkDetach => Rule {
            level: Level::Project,
            roles: RoleSet::ADMIN_MEMBER,
            creator_bypass: false,
            owner_only: false,
            workspace_admin_bypass: false,
            archived: ArchivedRule::Refuse,
            require_active_user: true,
            settings: &[],
            role_only_fields: &[],
            custom: None,
        },
        Action::PrLinkList => Rule {
            level: Level::Project,
            roles: RoleSet::ALL,
            creator_bypass: false,
            owner_only: false,
            workspace_admin_bypass: false,
            archived: ArchivedRule::Refuse,
            require_active_user: true,
            settings: &[],
            role_only_fields: &[],
            custom: None,
        },
        Action::ProjectCreate => Rule {
            level: Level::Workspace,
            roles: RoleSet::ADMIN_MEMBER,
            creator_bypass: false,
            owner_only: false,
            workspace_admin_bypass: false,
            archived: ArchivedRule::Allow,
            require_active_user: true,
            settings: &[],
            role_only_fields: &[],
            custom: None,
        },
        Action::ProjectDelete => Rule {
            level: Level::SignedIn,
            roles: RoleSet::NONE,
            creator_bypass: false,
            owner_only: false,
            workspace_admin_bypass: false,
            archived: ArchivedRule::Allow,
            require_active_user: true,
            settings: &[],
            role_only_fields: &[],
            custom: Some(CUSTOM_PROJECT_ADMIN_OR_WORKSPACE_ADMIN),
        },
        Action::ProjectList => Rule {
            level: Level::Workspace,
            roles: RoleSet::ALL,
            creator_bypass: false,
            owner_only: false,
            workspace_admin_bypass: false,
            archived: ArchivedRule::Allow,
            require_active_user: true,
            settings: &[],
            role_only_fields: &[],
            custom: None,
        },
        Action::ProjectUpdate => Rule {
            level: Level::SignedIn,
            roles: RoleSet::NONE,
            creator_bypass: false,
            owner_only: false,
            workspace_admin_bypass: false,
            archived: ArchivedRule::Allow,
            require_active_user: true,
            settings: &[],
            role_only_fields: &[],
            custom: Some(CUSTOM_PROJECT_ADMIN_OR_WORKSPACE_ADMIN),
        },
        Action::ProjectMemberAdd => Rule {
            level: Level::Project,
            roles: RoleSet::ADMIN,
            creator_bypass: false,
            owner_only: false,
            workspace_admin_bypass: true,
            archived: ArchivedRule::Allow,
            require_active_user: true,
            settings: &[],
            role_only_fields: &[],
            custom: None,
        },
        Action::ProjectMemberGet => Rule {
            level: Level::Project,
            roles: RoleSet::ALL,
            creator_bypass: false,
            owner_only: false,
            workspace_admin_bypass: true,
            archived: ArchivedRule::Allow,
            require_active_user: true,
            settings: &[],
            role_only_fields: &[],
            custom: None,
        },
        Action::ProjectMemberList => Rule {
            level: Level::Project,
            roles: RoleSet::ALL,
            creator_bypass: false,
            owner_only: false,
            workspace_admin_bypass: true,
            archived: ArchivedRule::Allow,
            require_active_user: true,
            settings: &[],
            role_only_fields: &[],
            custom: None,
        },
        Action::ProjectMemberRemove => Rule {
            level: Level::Project,
            roles: RoleSet::ADMIN,
            creator_bypass: false,
            owner_only: false,
            workspace_admin_bypass: true,
            archived: ArchivedRule::Allow,
            require_active_user: true,
            settings: &[],
            role_only_fields: &[],
            custom: None,
        },
        Action::ProjectMemberUpdate => Rule {
            level: Level::Project,
            roles: RoleSet::ADMIN,
            creator_bypass: false,
            owner_only: false,
            workspace_admin_bypass: true,
            archived: ArchivedRule::Allow,
            require_active_user: true,
            settings: &[],
            role_only_fields: &[],
            custom: None,
        },
        Action::RelationAdd => Rule {
            level: Level::Project,
            roles: RoleSet::ADMIN_MEMBER,
            creator_bypass: false,
            owner_only: false,
            workspace_admin_bypass: false,
            archived: ArchivedRule::Refuse,
            require_active_user: true,
            settings: &[],
            role_only_fields: &[],
            custom: None,
        },
        Action::RelationList => Rule {
            level: Level::Project,
            roles: RoleSet::ALL,
            creator_bypass: false,
            owner_only: false,
            workspace_admin_bypass: false,
            archived: ArchivedRule::Refuse,
            require_active_user: true,
            settings: &[],
            role_only_fields: &[],
            custom: None,
        },
        Action::RelationRemove => Rule {
            level: Level::Project,
            roles: RoleSet::ADMIN_MEMBER,
            creator_bypass: false,
            owner_only: false,
            workspace_admin_bypass: false,
            archived: ArchivedRule::Refuse,
            require_active_user: true,
            settings: &[],
            role_only_fields: &[],
            custom: None,
        },
        Action::SchedulerCreate => Rule {
            level: Level::Workspace,
            roles: RoleSet::ADMIN,
            creator_bypass: false,
            owner_only: false,
            workspace_admin_bypass: false,
            archived: ArchivedRule::Allow,
            require_active_user: true,
            settings: &[],
            role_only_fields: &[],
            custom: None,
        },
        Action::SchedulerDelete => Rule {
            level: Level::Workspace,
            roles: RoleSet::ADMIN,
            creator_bypass: false,
            owner_only: false,
            workspace_admin_bypass: false,
            archived: ArchivedRule::Allow,
            require_active_user: true,
            settings: &[],
            role_only_fields: &[],
            custom: None,
        },
        Action::SchedulerList => Rule {
            level: Level::Workspace,
            roles: RoleSet::ALL,
            creator_bypass: false,
            owner_only: false,
            workspace_admin_bypass: false,
            archived: ArchivedRule::Allow,
            require_active_user: true,
            settings: &[],
            role_only_fields: &[],
            custom: None,
        },
        Action::SchedulerPatch => Rule {
            level: Level::Workspace,
            roles: RoleSet::ADMIN,
            creator_bypass: false,
            owner_only: false,
            workspace_admin_bypass: false,
            archived: ArchivedRule::Allow,
            require_active_user: true,
            settings: &[],
            role_only_fields: &[],
            custom: None,
        },
        Action::SchedulerRunNow => Rule {
            level: Level::Project,
            roles: RoleSet::ADMIN,
            creator_bypass: false,
            owner_only: false,
            workspace_admin_bypass: true,
            archived: ArchivedRule::Refuse,
            require_active_user: true,
            settings: &[],
            role_only_fields: &[],
            custom: None,
        },
        Action::SchedulerRuns => Rule {
            level: Level::Project,
            roles: RoleSet::ALL,
            creator_bypass: false,
            owner_only: false,
            workspace_admin_bypass: true,
            archived: ArchivedRule::Allow,
            require_active_user: true,
            settings: &[],
            role_only_fields: &[],
            custom: None,
        },
        Action::SchedulerBindingInstall => Rule {
            level: Level::Project,
            roles: RoleSet::ADMIN,
            creator_bypass: false,
            owner_only: false,
            workspace_admin_bypass: true,
            archived: ArchivedRule::Allow,
            require_active_user: true,
            settings: &[],
            role_only_fields: &[],
            custom: None,
        },
        Action::SchedulerBindingList => Rule {
            level: Level::Project,
            roles: RoleSet::ALL,
            creator_bypass: false,
            owner_only: false,
            workspace_admin_bypass: true,
            archived: ArchivedRule::Allow,
            require_active_user: true,
            settings: &[],
            role_only_fields: &[],
            custom: None,
        },
        Action::SchedulerBindingPatch => Rule {
            level: Level::Project,
            roles: RoleSet::ADMIN,
            creator_bypass: false,
            owner_only: false,
            workspace_admin_bypass: true,
            archived: ArchivedRule::Allow,
            require_active_user: true,
            settings: &[],
            role_only_fields: &[],
            custom: None,
        },
        Action::SchedulerBindingUninstall => Rule {
            level: Level::Project,
            roles: RoleSet::ADMIN,
            creator_bypass: false,
            owner_only: false,
            workspace_admin_bypass: true,
            archived: ArchivedRule::Allow,
            require_active_user: true,
            settings: &[],
            role_only_fields: &[],
            custom: None,
        },
        Action::StateCreate => Rule {
            level: Level::Project,
            roles: RoleSet::ADMIN_MEMBER,
            creator_bypass: false,
            owner_only: false,
            workspace_admin_bypass: true,
            archived: ArchivedRule::Allow,
            require_active_user: true,
            settings: SETTINGS_MEMBERS_CAN_EDIT_STATES,
            role_only_fields: &[],
            custom: Some(CUSTOM_CAN_MUTATE_STATES),
        },
        Action::StateDelete => Rule {
            level: Level::Project,
            roles: RoleSet::ADMIN_MEMBER,
            creator_bypass: false,
            owner_only: false,
            workspace_admin_bypass: true,
            archived: ArchivedRule::Allow,
            require_active_user: true,
            settings: SETTINGS_MEMBERS_CAN_EDIT_STATES,
            role_only_fields: &[],
            custom: Some(CUSTOM_CAN_MUTATE_STATES),
        },
        Action::StateGet => Rule {
            level: Level::Project,
            roles: RoleSet::ALL,
            creator_bypass: false,
            owner_only: false,
            workspace_admin_bypass: false,
            archived: ArchivedRule::Allow,
            require_active_user: true,
            settings: &[],
            role_only_fields: &[],
            custom: None,
        },
        Action::StateList => Rule {
            level: Level::Project,
            roles: RoleSet::ALL,
            creator_bypass: false,
            owner_only: false,
            workspace_admin_bypass: true,
            archived: ArchivedRule::Allow,
            require_active_user: true,
            settings: &[],
            role_only_fields: &[],
            custom: None,
        },
        Action::StateUpdate => Rule {
            level: Level::Project,
            roles: RoleSet::ADMIN_MEMBER,
            creator_bypass: false,
            owner_only: false,
            workspace_admin_bypass: true,
            archived: ArchivedRule::Allow,
            require_active_user: true,
            settings: SETTINGS_MEMBERS_CAN_EDIT_STATES,
            role_only_fields: &[],
            custom: Some(CUSTOM_CAN_MUTATE_STATES),
        },
        Action::WorkpadGet => Rule {
            level: Level::Project,
            roles: RoleSet::ALL,
            creator_bypass: false,
            owner_only: false,
            workspace_admin_bypass: false,
            archived: ArchivedRule::Refuse,
            require_active_user: true,
            settings: &[],
            role_only_fields: &[],
            custom: None,
        },
        Action::WorkpadUpdate => Rule {
            level: Level::Project,
            roles: RoleSet::ADMIN_MEMBER,
            creator_bypass: false,
            owner_only: false,
            workspace_admin_bypass: false,
            archived: ArchivedRule::Refuse,
            require_active_user: true,
            settings: &[],
            role_only_fields: &[],
            custom: None,
        },
    }
}

// ---------------------------------------------------------------------------
// Project / workspace references and the authorized list scope
// ---------------------------------------------------------------------------

/// A project reference as a frontend received it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProjectRef<'a> {
    /// A UUID path segment; it passes through to the project lookup.
    Id {
        workspace_slug: &'a str,
        project_id: Uuid,
    },
    /// A project identifier, normalized on lookup (`strip().upper()`).
    Identifier {
        workspace_slug: &'a str,
        identifier: &'a str,
    },
}

impl<'a> ProjectRef<'a> {
    /// Classify a raw path segment exactly like `Project.resolve`: a UUID is
    /// an id lookup; anything else is an identifier lookup.
    pub fn from_path(workspace_slug: &'a str, raw: &'a str) -> Self {
        match classify_lookup(raw) {
            ProjectLookup::Pk(project_id) => Self::Id {
                workspace_slug,
                project_id,
            },
            ProjectLookup::Identifier(_) => Self::Identifier {
                workspace_slug,
                identifier: raw,
            },
        }
    }

    /// A project looked up by UUID.
    pub const fn by_id(workspace_slug: &'a str, project_id: Uuid) -> Self {
        Self::Id {
            workspace_slug,
            project_id,
        }
    }

    /// A project looked up by identifier (or a raw path segment).
    pub const fn by_identifier(workspace_slug: &'a str, identifier: &'a str) -> Self {
        Self::Identifier {
            workspace_slug,
            identifier,
        }
    }

    /// The workspace slug the reference is scoped to.
    pub const fn workspace_slug(&self) -> &'a str {
        match self {
            ProjectRef::Id { workspace_slug, .. }
            | ProjectRef::Identifier { workspace_slug, .. } => workspace_slug,
        }
    }

    /// The lookup to execute.
    pub fn lookup(&self) -> ProjectLookup {
        match self {
            ProjectRef::Id { project_id, .. } => ProjectLookup::Pk(*project_id),
            ProjectRef::Identifier { identifier, .. } => {
                ProjectLookup::Identifier(normalize_identifier(identifier))
            }
        }
    }
}

/// A workspace reference (a workspace slug).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WorkspaceRef<'a> {
    slug: &'a str,
}

impl<'a> WorkspaceRef<'a> {
    /// A workspace reference for `slug`.
    pub const fn new(slug: &'a str) -> Self {
        Self { slug }
    }

    /// The workspace slug.
    pub const fn slug(&self) -> &'a str {
        self.slug
    }
}

/// The scope a list caller asks for (design §5.4). The operation turns it
/// into an [`IssueListAccess`] through [`authorize_project`] or
/// [`authorize_workspace`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IssueListScope<'a> {
    /// One project.
    Project(ProjectRef<'a>),
    /// Every project the actor may read in the workspace.
    Workspace(WorkspaceRef<'a>),
}

/// The authorized row scope a list read loader requires.
///
/// Fields are private: an access can only be obtained from a grant, so a list
/// loader cannot be called with an unauthorized scope.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssueListAccess {
    workspace_id: Option<Uuid>,
    workspace_slug: String,
    project_id: Option<Uuid>,
    actor_id: Uuid,
    guest_scoped: bool,
}

impl IssueListAccess {
    /// The workspace id, when the workspace was resolved.
    pub fn workspace_id(&self) -> Option<Uuid> {
        self.workspace_id
    }

    /// The workspace slug.
    pub fn workspace_slug(&self) -> &str {
        &self.workspace_slug
    }

    /// The project id for a project-scoped list; `None` for a workspace list.
    pub fn project_id(&self) -> Option<Uuid> {
        self.project_id
    }

    /// The actor whose visibility the scope encodes.
    pub fn actor_id(&self) -> Uuid {
        self.actor_id
    }

    /// For a project scope, the actor is a guest and
    /// `guest_view_all_features` is off: only issues they created are visible.
    /// Always false for a workspace scope, whose loader applies the
    /// per-project membership and guest rule row by row.
    pub fn is_guest_scoped(&self) -> bool {
        self.guest_scoped
    }

    /// True for an authorized workspace-wide list.
    pub fn is_workspace_scope(&self) -> bool {
        self.project_id.is_none()
    }
}

// ---------------------------------------------------------------------------
// Grants and membership facts
// ---------------------------------------------------------------------------

/// How a grant was earned.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GrantBasis {
    /// An allowed role in the membership.
    Role,
    /// The creator exception.
    Creator,
    /// The workspace-admin exception.
    WorkspaceAdmin,
}

impl GrantBasis {
    /// The stable label used by the generated matrix.
    pub const fn as_str(self) -> &'static str {
        match self {
            GrantBasis::Role => "Role",
            GrantBasis::Creator => "Creator",
            GrantBasis::WorkspaceAdmin => "WorkspaceAdmin",
        }
    }
}

/// Facts about one actor in one project, loaded once per request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemberFacts {
    workspace_slug: String,
    workspace_id: Uuid,
    project_id: Uuid,
    project_identifier: String,
    project_archived_at: Option<DateTime<Utc>>,
    guest_view_all_features: bool,
    members_can_edit_states: bool,
    secret_project: bool,
    project_roles: Vec<Role>,
    workspace_roles: Vec<Role>,
    user_active: bool,
    creator: bool,
}

impl MemberFacts {
    /// Whether the user row exists and is active.
    pub fn user_active(&self) -> bool {
        self.user_active
    }

    /// Whether the actor holds `role` in the project.
    pub fn has_project_role(&self, role: Role) -> bool {
        self.project_roles.contains(&role)
    }

    /// Whether the actor holds any role in `roles` in the project.
    pub fn has_project_role_in(&self, roles: RoleSet) -> bool {
        self.project_roles.iter().any(|role| roles.contains(*role))
    }

    /// Whether the actor holds `role` in the workspace.
    pub fn has_workspace_role(&self, role: Role) -> bool {
        self.workspace_roles.contains(&role)
    }

    /// Whether the actor holds any active project membership.
    pub fn is_project_member(&self) -> bool {
        !self.project_roles.is_empty()
    }

    /// Whether the actor holds any active workspace membership.
    pub fn is_workspace_member(&self) -> bool {
        !self.workspace_roles.is_empty()
    }

    /// Whether the actor is an active workspace admin (`role == Admin`).
    pub fn is_workspace_admin(&self) -> bool {
        self.workspace_roles.contains(&Role::Admin)
    }

    /// Whether the creator probe matched the actor.
    pub fn is_creator(&self) -> bool {
        self.creator
    }

    /// The resolved project id.
    pub fn project_id(&self) -> Uuid {
        self.project_id
    }

    /// The resolved project identifier (empty when an id lookup missed).
    pub fn project_identifier(&self) -> &str {
        &self.project_identifier
    }

    /// The resolved workspace id (`Uuid::nil()` when the workspace is absent).
    pub fn workspace_id(&self) -> Uuid {
        self.workspace_id
    }

    /// Whether the project carries `setting`.
    pub fn project_setting(&self, setting: Setting) -> bool {
        match setting {
            Setting::GuestViewAllFeatures => self.guest_view_all_features,
            Setting::MembersCanEditStates => self.members_can_edit_states,
            Setting::SecretProject => self.secret_project,
        }
    }

    fn highest_project_role(&self) -> Option<Role> {
        if self.project_roles.contains(&Role::Admin) {
            Some(Role::Admin)
        } else if self.project_roles.contains(&Role::Member) {
            Some(Role::Member)
        } else if self.project_roles.contains(&Role::Guest) {
            Some(Role::Guest)
        } else {
            None
        }
    }
}

/// Facts about one actor in one workspace, loaded once per request.
#[derive(Debug, Clone, PartialEq, Eq)]
struct WorkspaceFacts {
    workspace_slug: String,
    workspace_id: Option<Uuid>,
    workspace_roles: Vec<Role>,
    user_active: bool,
}

impl WorkspaceFacts {
    fn has_workspace_role(&self, roles: RoleSet) -> bool {
        self.workspace_roles
            .iter()
            .any(|role| roles.contains(*role))
    }

    fn is_workspace_member(&self) -> bool {
        !self.workspace_roles.is_empty()
    }

    fn is_workspace_admin(&self) -> bool {
        self.workspace_roles.contains(&Role::Admin)
    }
}

/// Proof that authorization passed for this action on this project.
#[derive(Debug, Clone)]
pub struct ProjectGrant {
    actor: Actor,
    action: Action,
    basis: GrantBasis,
    facts: MemberFacts,
}

impl ProjectGrant {
    /// The actor the grant was issued to.
    pub fn actor(&self) -> &Actor {
        &self.actor
    }

    /// The granted actor's user id.
    pub fn actor_id(&self) -> Uuid {
        self.actor.user_id
    }

    /// Return this grant with the actor's resolved run context replaced.
    /// Used when the frontend resolves a request-scoped run id after the
    /// grant was opened (the grant keeps its actor, so `apply` sees it).
    pub fn with_actor_run(mut self, run: Option<RunContext>) -> Self {
        self.actor.run = run;
        self
    }

    /// The action the grant covers.
    pub fn action(&self) -> Action {
        self.action
    }

    /// How the grant was earned.
    pub fn basis(&self) -> GrantBasis {
        self.basis
    }

    /// The workspace id.
    pub fn workspace_id(&self) -> Uuid {
        self.facts.workspace_id
    }

    /// The workspace slug.
    pub fn workspace_slug(&self) -> &str {
        &self.facts.workspace_slug
    }

    /// The project id.
    pub fn project_id(&self) -> Uuid {
        self.facts.project_id
    }

    /// The project identifier.
    pub fn project_identifier(&self) -> &str {
        &self.facts.project_identifier
    }

    /// Whether the project carries `setting`.
    pub fn project_setting(&self, setting: Setting) -> bool {
        self.facts.project_setting(setting)
    }

    /// The read scope a list loader must take for this grant.
    pub fn list_access(&self) -> IssueListAccess {
        IssueListAccess {
            workspace_id: Some(self.facts.workspace_id),
            workspace_slug: self.facts.workspace_slug.clone(),
            project_id: Some(self.facts.project_id),
            actor_id: self.actor.user_id,
            guest_scoped: self.is_guest_scoped(),
        }
    }

    /// True when the actor is a project guest and the rule reads
    /// `guest_view_all_features`, which is off: their read is restricted to
    /// issues they created.
    pub fn is_guest_scoped(&self) -> bool {
        rule(self.action)
            .settings
            .contains(&Setting::GuestViewAllFeatures)
            && self.facts.highest_project_role() == Some(Role::Guest)
            && !self.facts.project_setting(Setting::GuestViewAllFeatures)
    }

    /// Refuse a guest read of an issue they did not create when the project
    /// is guest-scoped (`ForbidReason::GuestScoped`).
    pub fn check_guest_scope(&self, created_by: Option<Uuid>) -> Result<(), OpError> {
        if self.is_guest_scoped() && created_by != Some(self.actor.user_id) {
            Err(OpError::Forbidden(ForbidReason::GuestScoped))
        } else {
            Ok(())
        }
    }

    /// Check a field the rule marks role-only. Only a role-earned grant
    /// reaches such a field; creator and workspace-admin grants do not.
    pub fn check_role_only_field(&self, field: Field) -> Result<(), OpError> {
        if rule(self.action).role_only_fields.contains(&field) && self.basis != GrantBasis::Role {
            Err(OpError::Forbidden(ForbidReason::RoleOnlyField(field)))
        } else {
            Ok(())
        }
    }

    /// Re-check a creator grant on the locked row: if the row now names
    /// another creator, refuse with `ForbidReason::CreatorChanged`.
    pub fn check_creator_unchanged(&self, current_created_by: Option<Uuid>) -> Result<(), OpError> {
        if self.basis == GrantBasis::Creator && current_created_by != Some(self.actor.user_id) {
            Err(OpError::Forbidden(ForbidReason::CreatorChanged))
        } else {
            Ok(())
        }
    }
}

/// Proof that authorization passed for this action on this workspace.
#[derive(Debug, Clone)]
pub struct WorkspaceGrant {
    actor: Actor,
    action: Action,
    basis: GrantBasis,
    workspace_id: Option<Uuid>,
    workspace_slug: String,
}

impl WorkspaceGrant {
    /// The actor the grant was issued to.
    pub fn actor(&self) -> &Actor {
        &self.actor
    }

    /// The granted actor's user id.
    pub fn actor_id(&self) -> Uuid {
        self.actor.user_id
    }

    /// The action the grant covers.
    pub fn action(&self) -> Action {
        self.action
    }

    /// How the grant was earned. A signed-in rule reports `Role` as the
    /// base level (no exception was used).
    pub fn basis(&self) -> GrantBasis {
        self.basis
    }

    /// The resolved workspace id, when the workspace row exists.
    pub fn workspace_id(&self) -> Option<Uuid> {
        self.workspace_id
    }

    /// The workspace slug.
    pub fn workspace_slug(&self) -> &str {
        &self.workspace_slug
    }

    /// The read scope a workspace list loader must take for this grant.
    pub fn list_access(&self) -> IssueListAccess {
        IssueListAccess {
            workspace_id: self.workspace_id,
            workspace_slug: self.workspace_slug.clone(),
            project_id: None,
            actor_id: self.actor.user_id,
            guest_scoped: false,
        }
    }

    /// Check a field the rule marks role-only.
    pub fn check_role_only_field(&self, field: Field) -> Result<(), OpError> {
        if rule(self.action).role_only_fields.contains(&field) && self.basis != GrantBasis::Role {
            Err(OpError::Forbidden(ForbidReason::RoleOnlyField(field)))
        } else {
            Ok(())
        }
    }
}

// ---------------------------------------------------------------------------
// Authorization entry points
// ---------------------------------------------------------------------------

/// Authorize one project-scoped action and return its grant.
///
/// The user-active check runs first (a deactivated user is always refused),
/// then the membership facts load once, the rule is decided, and the
/// archived-project rule is checked. `creator_of` is the issue id used by the
/// creator probe for actions with a creator bypass.
pub async fn authorize_project(
    deps: &Deps,
    actor: &Actor,
    action: Action,
    project: ProjectRef<'_>,
    creator_of: Option<Uuid>,
) -> Result<ProjectGrant, OpError> {
    let action_rule = rule(action);
    let user_active = load_user_active(deps, actor.user_id).await?;
    if action_rule.require_active_user && !user_active {
        return Err(OpError::Unauthenticated);
    }
    let facts = load_member_facts(
        deps,
        actor,
        action,
        project,
        action_rule,
        creator_of,
        user_active,
    )
    .await?;
    let basis = decide_project_basis(action_rule, &facts, creator_of)?;
    check_archived(action_rule, &facts)?;
    Ok(ProjectGrant {
        actor: actor.clone(),
        action,
        basis,
        facts,
    })
}

/// Authorize one workspace-scoped action or list and return its grant.
///
/// A workspace-scoped issue list uses `Action::IssueList`: its rule is
/// project-level, but the workspace call checks the actor's active workspace
/// membership against the rule's roles (all roles), and the list loader
/// applies each project's membership and guest rule row by row. A `SignedIn`
/// rule needs only an active user.
pub async fn authorize_workspace(
    deps: &Deps,
    actor: &Actor,
    action: Action,
    workspace: WorkspaceRef<'_>,
) -> Result<WorkspaceGrant, OpError> {
    let action_rule = rule(action);
    let user_active = load_user_active(deps, actor.user_id).await?;
    if action_rule.require_active_user && !user_active {
        return Err(OpError::Unauthenticated);
    }
    let facts =
        load_workspace_facts(deps, actor, workspace.slug(), action_rule, user_active).await?;
    let basis = decide_workspace_basis(action_rule, &facts)?;
    Ok(WorkspaceGrant {
        actor: actor.clone(),
        action,
        basis,
        workspace_id: facts.workspace_id,
        workspace_slug: facts.workspace_slug,
    })
}

// ---------------------------------------------------------------------------
// Pure decisions
// ---------------------------------------------------------------------------

fn decide_project_basis(
    action_rule: Rule,
    facts: &MemberFacts,
    target: Option<Uuid>,
) -> Result<GrantBasis, OpError> {
    if action_rule.require_active_user && !facts.user_active {
        return Err(OpError::Unauthenticated);
    }
    match action_rule.level {
        Level::SignedIn => {
            check_custom(action_rule, facts, target)?;
            Ok(GrantBasis::Role)
        }
        Level::Workspace => {
            let role_ok = facts
                .workspace_roles
                .iter()
                .any(|role| action_rule.roles.contains(*role));
            let admin_bypass = action_rule.workspace_admin_bypass
                && facts.is_workspace_member()
                && facts.is_workspace_admin();
            let allow_facts = AllowFacts {
                workspace: WorkspaceId::from(facts.workspace_slug.clone()),
                authenticated: true,
                is_workspace_member: facts.is_workspace_member(),
                has_allowed_workspace_role: role_ok || admin_bypass,
                is_creator: facts.creator,
                has_allowed_project_role: false,
                is_project_member: false,
                is_workspace_admin: action_rule.workspace_admin_bypass
                    && facts.is_workspace_admin(),
            };
            let scope = TenantScope::new(WorkspaceId::from(facts.workspace_slug.clone()));
            let spec = AllowSpec {
                level: AllowLevel::Workspace,
                creator_gate: CreatorGate::App,
                creator_bypass: action_rule.creator_bypass,
            };
            if !decide_allow(&spec, &scope, &allow_facts) {
                return Err(OpError::Forbidden(forbid_reason(action_rule, facts)));
            }
            let basis = if role_ok {
                GrantBasis::Role
            } else if admin_bypass {
                GrantBasis::WorkspaceAdmin
            } else if action_rule.creator_bypass && facts.is_workspace_member() && facts.creator {
                GrantBasis::Creator
            } else {
                GrantBasis::Role
            };
            check_custom(action_rule, facts, target)?;
            Ok(basis)
        }
        Level::Project => {
            let role_ok = facts.has_project_role_in(action_rule.roles);
            let allow_facts = AllowFacts {
                workspace: WorkspaceId::from(facts.workspace_slug.clone()),
                authenticated: true,
                is_workspace_member: facts.is_workspace_member(),
                has_allowed_workspace_role: false,
                is_creator: facts.creator,
                has_allowed_project_role: role_ok,
                is_project_member: facts.is_project_member(),
                is_workspace_admin: action_rule.workspace_admin_bypass
                    && facts.is_workspace_admin(),
            };
            let scope = TenantScope::new(WorkspaceId::from(facts.workspace_slug.clone()));
            let spec = AllowSpec {
                level: AllowLevel::Project,
                creator_gate: CreatorGate::App,
                creator_bypass: action_rule.creator_bypass,
            };
            if !decide_allow(&spec, &scope, &allow_facts) {
                return Err(OpError::Forbidden(forbid_reason(action_rule, facts)));
            }
            let creator_bypass =
                action_rule.creator_bypass && facts.is_workspace_member() && facts.creator;
            let admin_bypass = action_rule.workspace_admin_bypass
                && facts.is_project_member()
                && facts.is_workspace_admin();
            let basis = if role_ok {
                GrantBasis::Role
            } else if creator_bypass {
                GrantBasis::Creator
            } else if admin_bypass {
                GrantBasis::WorkspaceAdmin
            } else {
                GrantBasis::Role
            };
            check_custom(action_rule, facts, target)?;
            Ok(basis)
        }
    }
}

fn decide_workspace_basis(
    action_rule: Rule,
    facts: &WorkspaceFacts,
) -> Result<GrantBasis, OpError> {
    if action_rule.require_active_user && !facts.user_active {
        return Err(OpError::Unauthenticated);
    }
    match action_rule.level {
        Level::SignedIn => Ok(GrantBasis::Role),
        Level::Workspace | Level::Project => {
            let role_ok = facts.has_workspace_role(action_rule.roles);
            let admin_bypass = action_rule.workspace_admin_bypass
                && facts.is_workspace_member()
                && facts.is_workspace_admin();
            let allow_facts = AllowFacts {
                workspace: WorkspaceId::from(facts.workspace_slug.clone()),
                authenticated: true,
                is_workspace_member: facts.is_workspace_member(),
                has_allowed_workspace_role: role_ok || admin_bypass,
                is_creator: false,
                has_allowed_project_role: false,
                is_project_member: false,
                is_workspace_admin: action_rule.workspace_admin_bypass
                    && facts.is_workspace_admin(),
            };
            let scope = TenantScope::new(WorkspaceId::from(facts.workspace_slug.clone()));
            let spec = AllowSpec {
                level: AllowLevel::Workspace,
                creator_gate: CreatorGate::App,
                creator_bypass: action_rule.creator_bypass,
            };
            if !decide_allow(&spec, &scope, &allow_facts) {
                return Err(OpError::Forbidden(if !facts.is_workspace_member() {
                    ForbidReason::NotMember
                } else {
                    ForbidReason::RoleTooLow
                }));
            }
            if action_rule.custom.is_some() {
                // Custom checks need project facts; no workspace-scoped
                // action uses one today.
                let name = action_rule.custom.map(|check| check.name).unwrap_or("");
                return Err(OpError::Forbidden(ForbidReason::Custom(name)));
            }
            let basis = if role_ok {
                GrantBasis::Role
            } else if admin_bypass {
                GrantBasis::WorkspaceAdmin
            } else {
                GrantBasis::Role
            };
            Ok(basis)
        }
    }
}

fn check_custom(
    action_rule: Rule,
    facts: &MemberFacts,
    target: Option<Uuid>,
) -> Result<(), OpError> {
    if let Some(custom) = action_rule.custom {
        if !custom.evaluate(facts, target) {
            return Err(OpError::Forbidden(ForbidReason::Custom(custom.name)));
        }
    }
    Ok(())
}

fn forbid_reason(action_rule: Rule, facts: &MemberFacts) -> ForbidReason {
    if action_rule.level == Level::Workspace {
        if !facts.is_workspace_member() {
            return ForbidReason::NotMember;
        }
        return ForbidReason::RoleTooLow;
    }
    // The web reference's creator gate refuses a non-workspace-member before
    // any role check when the action has a creator exception.
    if action_rule.creator_bypass && !facts.is_workspace_member() {
        return ForbidReason::NotMember;
    }
    if !facts.is_project_member() {
        ForbidReason::NotMember
    } else {
        ForbidReason::RoleTooLow
    }
}

fn check_archived(action_rule: Rule, facts: &MemberFacts) -> Result<(), OpError> {
    if action_rule.archived == ArchivedRule::Refuse {
        if let Some(archived_at) = facts.project_archived_at {
            return Err(OpError::ProjectArchived(ArchivedInfo {
                identifier: facts.project_identifier.clone(),
                archived_at,
            }));
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Loaders
// ---------------------------------------------------------------------------

async fn load_user_active(deps: &Deps, user_id: Uuid) -> Result<bool, OpError> {
    is_user_active(deps.pool(), user_id)
        .await
        .map_err(|_| OpError::Internal)
}

/// The project columns the decision reads (no large JSON columns).
#[derive(Debug, Clone, FromQueryResult)]
struct ProjectAuthRow {
    id: Uuid,
    workspace_id: Uuid,
    identifier: String,
    archived_at: Option<DateTimeWithTimeZone>,
    guest_view_all_features: bool,
    members_can_edit_states: bool,
    network: i16,
}

fn project_query(slug: &str, lookup: &ProjectLookup) -> sea_orm::Select<projects::Entity> {
    let query = projects::Entity::find()
        .select_only()
        .columns([
            projects::Column::Id,
            projects::Column::WorkspaceId,
            projects::Column::Identifier,
            projects::Column::ArchivedAt,
            projects::Column::GuestViewAllFeatures,
            projects::Column::MembersCanEditStates,
            projects::Column::Network,
        ])
        .join(JoinType::InnerJoin, projects::Relation::Workspaces.def())
        .filter(workspaces::Column::Slug.eq(slug.to_owned()))
        .filter(projects::Column::DeletedAt.is_null());
    match lookup {
        ProjectLookup::Pk(id) => query.filter(projects::Column::Id.eq(*id)),
        ProjectLookup::Identifier(name) => {
            query.filter(projects::Column::Identifier.eq(name.clone()))
        }
    }
}

fn workspace_roles_query(slug: &str, user_id: Uuid) -> sea_orm::Select<workspace_members::Entity> {
    workspace_members::Entity::find()
        .select_only()
        .column(workspace_members::Column::Role)
        .join(
            JoinType::InnerJoin,
            workspace_members::Relation::Workspaces.def(),
        )
        .filter(workspaces::Column::Slug.eq(slug.to_owned()))
        .filter(workspace_members::Column::MemberId.eq(user_id))
        .filter(workspace_members::Column::IsActive.eq(true))
        .filter(workspace_members::Column::DeletedAt.is_null())
}

fn project_roles_query(
    slug: &str,
    project_id: Uuid,
    user_id: Uuid,
) -> sea_orm::Select<project_members::Entity> {
    project_members::Entity::find()
        .select_only()
        .column(project_members::Column::Role)
        .join(
            JoinType::InnerJoin,
            project_members::Relation::Workspaces.def(),
        )
        .filter(workspaces::Column::Slug.eq(slug.to_owned()))
        .filter(project_members::Column::ProjectId.eq(project_id))
        .filter(project_members::Column::MemberId.eq(user_id))
        .filter(project_members::Column::IsActive.eq(true))
        .filter(project_members::Column::DeletedAt.is_null())
}

fn creator_query(issue_id: Uuid, user_id: Uuid) -> sea_orm::Select<issues::Entity> {
    issues::Entity::find()
        .select_only()
        .column(issues::Column::Id)
        .filter(issues::Column::Id.eq(issue_id))
        .filter(issues::Column::CreatedById.eq(user_id))
        .filter(issues::Column::DeletedAt.is_null())
}

fn cycle_creator_query(target_id: Uuid, user_id: Uuid) -> sea_orm::Select<cycles::Entity> {
    cycles::Entity::find()
        .select_only()
        .column(cycles::Column::Id)
        .filter(cycles::Column::Id.eq(target_id))
        .filter(cycles::Column::CreatedById.eq(user_id))
        .filter(cycles::Column::DeletedAt.is_null())
}

fn module_creator_query(target_id: Uuid, user_id: Uuid) -> sea_orm::Select<modules::Entity> {
    modules::Entity::find()
        .select_only()
        .column(modules::Column::Id)
        .filter(modules::Column::Id.eq(target_id))
        .filter(modules::Column::CreatedById.eq(user_id))
        .filter(modules::Column::DeletedAt.is_null())
}

fn workspace_id_query(slug: &str) -> sea_orm::Select<workspaces::Entity> {
    workspaces::Entity::find()
        .select_only()
        .column(workspaces::Column::Id)
        .filter(workspaces::Column::Slug.eq(slug.to_owned()))
}

fn workspace_member_roles_query(
    workspace_id: Uuid,
    user_id: Uuid,
) -> sea_orm::Select<workspace_members::Entity> {
    workspace_members::Entity::find()
        .select_only()
        .column(workspace_members::Column::Role)
        .filter(workspace_members::Column::WorkspaceId.eq(workspace_id))
        .filter(workspace_members::Column::MemberId.eq(user_id))
        .filter(workspace_members::Column::IsActive.eq(true))
        .filter(workspace_members::Column::DeletedAt.is_null())
}

fn roles_from_values(values: Vec<i16>) -> Vec<Role> {
    values
        .into_iter()
        .filter_map(|value| Role::from_value(i32::from(value)))
        .collect()
}

async fn load_member_facts(
    deps: &Deps,
    actor: &Actor,
    action: Action,
    project: ProjectRef<'_>,
    action_rule: Rule,
    creator_of: Option<Uuid>,
    user_active: bool,
) -> Result<MemberFacts, OpError> {
    let db = pidash_db::pool::sea_orm_connection(deps.pool());
    let slug = project.workspace_slug();
    let lookup = project.lookup();
    let row: Option<ProjectAuthRow> = project_query(slug, &lookup)
        .into_model::<ProjectAuthRow>()
        .one(&db)
        .await
        .map_err(|_| OpError::Internal)?;
    if row.is_none() && matches!(&lookup, ProjectLookup::Identifier(_)) {
        return Err(OpError::NotFound(Entity::Project));
    }
    let project_id = row.as_ref().map(|row| row.id).unwrap_or_else(|| {
        if let ProjectLookup::Pk(id) = lookup {
            id
        } else {
            Uuid::nil()
        }
    });
    let workspace_id = match &row {
        Some(row) => row.workspace_id,
        None => workspace_id_query(slug)
            .into_tuple::<Uuid>()
            .one(&db)
            .await
            .map_err(|_| OpError::Internal)?
            .unwrap_or_else(Uuid::nil),
    };
    let workspace_roles = roles_from_values(load_workspace_roles(&db, slug, actor.user_id).await?);
    let project_roles =
        roles_from_values(load_project_roles(&db, slug, project_id, actor.user_id).await?);
    let creator = if action_rule.creator_bypass {
        match creator_of {
            Some(target_id) => load_creator(&db, action, target_id, actor.user_id).await?,
            None => false,
        }
    } else {
        false
    };
    let (
        project_identifier,
        project_archived_at,
        guest_view_all_features,
        members_can_edit_states,
        secret_project,
    ) = match row {
        Some(row) => (
            row.identifier,
            row.archived_at.map(|value| value.with_timezone(&Utc)),
            row.guest_view_all_features,
            row.members_can_edit_states,
            row.network == 0,
        ),
        None => (String::new(), None, false, false, false),
    };
    Ok(MemberFacts {
        workspace_slug: slug.to_owned(),
        workspace_id,
        project_id,
        project_identifier,
        project_archived_at,
        guest_view_all_features,
        members_can_edit_states,
        secret_project,
        project_roles,
        workspace_roles,
        user_active,
        creator,
    })
}

async fn load_workspace_roles(
    db: &DatabaseConnection,
    slug: &str,
    user_id: Uuid,
) -> Result<Vec<i16>, OpError> {
    workspace_roles_query(slug, user_id)
        .into_tuple::<i16>()
        .all(db)
        .await
        .map_err(|_| OpError::Internal)
}

async fn load_project_roles(
    db: &DatabaseConnection,
    slug: &str,
    project_id: Uuid,
    user_id: Uuid,
) -> Result<Vec<i16>, OpError> {
    project_roles_query(slug, project_id, user_id)
        .into_tuple::<i16>()
        .all(db)
        .await
        .map_err(|_| OpError::Internal)
}

async fn load_creator(
    db: &DatabaseConnection,
    action: Action,
    target_id: Uuid,
    user_id: Uuid,
) -> Result<bool, OpError> {
    let hit: Option<Uuid> = match action {
        Action::CycleDelete => cycle_creator_query(target_id, user_id)
            .into_tuple()
            .one(db)
            .await
            .map_err(|_| OpError::Internal)?,
        Action::ModuleDelete => module_creator_query(target_id, user_id)
            .into_tuple()
            .one(db)
            .await
            .map_err(|_| OpError::Internal)?,
        _ => creator_query(target_id, user_id)
            .into_tuple()
            .one(db)
            .await
            .map_err(|_| OpError::Internal)?,
    };
    Ok(hit.is_some())
}

async fn load_workspace_facts(
    deps: &Deps,
    actor: &Actor,
    slug: &str,
    action_rule: Rule,
    user_active: bool,
) -> Result<WorkspaceFacts, OpError> {
    let db = pidash_db::pool::sea_orm_connection(deps.pool());
    let workspace_id: Option<Uuid> = workspaces::Entity::find()
        .select_only()
        .column(workspaces::Column::Id)
        .filter(workspaces::Column::Slug.eq(slug.to_owned()))
        .filter(workspaces::Column::DeletedAt.is_null())
        .into_tuple()
        .one(&db)
        .await
        .map_err(|_| OpError::Internal)?;
    let workspace_roles = if action_rule.level == Level::SignedIn {
        Vec::new()
    } else if let Some(workspace_id) = workspace_id {
        let values = workspace_member_roles_query(workspace_id, actor.user_id)
            .into_tuple::<i16>()
            .all(&db)
            .await
            .map_err(|_| OpError::Internal)?;
        roles_from_values(values)
    } else {
        Vec::new()
    };
    Ok(WorkspaceFacts {
        workspace_slug: slug.to_owned(),
        workspace_id,
        workspace_roles,
        user_active,
    })
}

// ---------------------------------------------------------------------------
// Generated authorization matrix
// ---------------------------------------------------------------------------

struct BeforeRow {
    action: Action,
    web: &'static str,
    v1: &'static str,
    mcp: &'static str,
}

const BEFORE_ROWS: [BeforeRow; 68] = [
    BeforeRow {
        action: Action::CodeReviewLinkCreate,
        web: "project Admin/Member (ProjectEntity write), no workspace-admin bypass; archived 409; created_by actor",
        v1: "project Admin/Member (ProjectEntity write); archived 409; created_by actor",
        mcp: "not exposed",
    },
    BeforeRow {
        action: Action::CodeReviewLinkDelete,
        web: "project Admin/Member (ProjectEntity write), no workspace-admin bypass; archived 409; soft-delete",
        v1: "project Admin/Member (ProjectEntity write); archived 409; soft-delete",
        mcp: "not exposed",
    },
    BeforeRow {
        action: Action::CodeReviewLinkList,
        web: "project active member (ProjectEntity GET), no workspace-admin bypass; archived 409; bare 20-key array",
        v1: "project active member (ProjectEntity GET); archived 409; paginated 19-key envelope",
        mcp: "not exposed",
    },
    BeforeRow {
        action: Action::CycleAddIssues,
        web: "project Admin/Member, workspace-admin bypass; archived project allowed",
        v1: "project Admin/Member (ProjectEntity write); archived project allowed",
        mcp: "not exposed",
    },
    BeforeRow {
        action: Action::CycleArchive,
        web: "project Admin/Member, workspace-admin bypass; completed-cycle check, dateless 500",
        v1: "project Admin/Member; completed-cycle check, dateless 500",
        mcp: "not exposed",
    },
    BeforeRow {
        action: Action::CycleArchivedList,
        web: "project active member (Admin/Member/Guest), workspace-admin bypass; archived-project filter",
        v1: "project active member (ProjectEntity GET); no project-archived filter",
        mcp: "not exposed",
    },
    BeforeRow {
        action: Action::CycleCreate,
        web: "project Admin/Member, workspace-admin bypass; archived project insert/500",
        v1: "project Admin/Member; date XOR/order checks",
        mcp: "not exposed",
    },
    BeforeRow {
        action: Action::CycleDelete,
        web: "project Admin, creator or workspace-admin bypass; archived project allowed",
        v1: "project Admin/Member then creator (owned_by) or Admin; archived project allowed",
        mcp: "not exposed",
    },
    BeforeRow {
        action: Action::CycleGet,
        web: "project active member (Admin/Member/Guest), workspace-admin bypass; archived-project filter",
        v1: "project active member (ProjectEntity GET); no project-archived filter",
        mcp: "not exposed",
    },
    BeforeRow {
        action: Action::CycleGetIssue,
        web: "project active member (Admin/Member/Guest), workspace-admin bypass; guest reads own issues unless guest_view_all_features",
        v1: "project active member (ProjectEntity GET); no guest scoping",
        mcp: "not exposed",
    },
    BeforeRow {
        action: Action::CycleList,
        web: "project active member (Admin/Member/Guest), workspace-admin bypass; archived-project filter; cycle_view=current bare array",
        v1: "project active member (ProjectEntity GET); no project-archived filter",
        mcp: "not exposed",
    },
    BeforeRow {
        action: Action::CycleListIssues,
        web: "project active member (Admin/Member/Guest), workspace-admin bypass; guest rows own unless guest_view_all_features; archived-project filter",
        v1: "project active member (ProjectEntity GET); project archived filter; no guest scoping",
        mcp: "not exposed",
    },
    BeforeRow {
        action: Action::CycleRemoveIssue,
        web: "project Admin/Member, workspace-admin bypass; archived project allowed",
        v1: "project Admin/Member (ProjectEntity write); archived project allowed",
        mcp: "not exposed",
    },
    BeforeRow {
        action: Action::CycleTransfer,
        web: "project Admin/Member, workspace-admin bypass; old-cycle completed check",
        v1: "project Admin/Member; old-cycle completed check",
        mcp: "not exposed",
    },
    BeforeRow {
        action: Action::CycleUnarchive,
        web: "project Admin/Member, workspace-admin bypass; archived project allowed",
        v1: "project Admin/Member (ProjectEntity write); archived project allowed",
        mcp: "not exposed",
    },
    BeforeRow {
        action: Action::CycleUpdate,
        web: "project Admin/Member, workspace-admin bypass; archived edit 400, completed check",
        v1: "project Admin/Member; archived edit 400, completed check, owned_by restamp (PB-1724)",
        mcp: "not exposed",
    },
    BeforeRow {
        action: Action::IssueActivityList,
        web: "project active member (Admin/Member/Guest), workspace-admin bypass; archived 409",
        v1: "project active member (ProjectEntity GET); archived 409",
        mcp: "not exposed",
    },
    BeforeRow {
        action: Action::IssueCreate,
        web: "project Admin/Member, workspace-admin bypass; archived 409",
        v1: "project Admin/Member; archived 409",
        mcp: "project Admin/Member; no archived gate",
    },
    BeforeRow {
        action: Action::IssueDelete,
        web: "project Admin, creator or workspace-admin bypass; archived 409",
        v1: "project Admin/Member, then creator or project Admin; archived 409",
        mcp: "not exposed",
    },
    BeforeRow {
        action: Action::IssueGet,
        web: "project active member (Admin/Member/Guest), creator or workspace-admin bypass; archived 409; guest reads own issues unless guest_view_all_features",
        v1: "project active member (ProjectEntity GET); archived 409; no guest scoping",
        mcp: "active project membership any role; archived rows excluded; no guest scoping",
    },
    BeforeRow {
        action: Action::IssueList,
        web: "project active member (Admin/Member/Guest), workspace-admin bypass; archived 409; guest rows own unless guest_view_all_features; workspace list needs any workspace role and scopes each project",
        v1: "project active member (ProjectEntity GET); archived 409; no guest scoping",
        mcp: "active project membership any role; archived rows excluded; no guest scoping",
    },
    BeforeRow {
        action: Action::IssueMove,
        web: "project Admin/Member, workspace-admin bypass; archived 409",
        v1: "project Admin/Member; archived 409",
        mcp: "project Admin/Member for source and target; archived rows excluded",
    },
    BeforeRow {
        action: Action::IssueReTick,
        web: "any active workspace member; no archived gate",
        v1: "project Admin/Member; archived 409",
        mcp: "not exposed",
    },
    BeforeRow {
        action: Action::IssueSearch,
        web: "signed-in only; rows join active project membership; guests scoped to own issues; archived excluded",
        v1: "signed-in only (AuthOnly); rows join active project membership; archived excluded",
        mcp: "active project membership any role; archived rows excluded",
    },
    BeforeRow {
        action: Action::IssueUpdate,
        web: "project Admin/Member, creator or workspace-admin bypass; archived 409; created_by role-only",
        v1: "project Admin/Member; archived 409; created_by role-only",
        mcp: "project Admin/Member; archived rows excluded",
    },
    BeforeRow {
        action: Action::ModuleAddIssues,
        web: "project Admin/Member, workspace-admin bypass; archived project allowed",
        v1: "project Admin/Member (ProjectEntity write); archived project allowed",
        mcp: "not exposed",
    },
    BeforeRow {
        action: Action::ModuleArchive,
        web: "project Admin/Member (Entity write), no workspace-admin bypass; status check",
        v1: "project Admin/Member; status check",
        mcp: "not exposed",
    },
    BeforeRow {
        action: Action::ModuleArchivedList,
        web: "project active member (Admin/Member/Guest), workspace-admin bypass; archived list",
        v1: "project active member (ProjectEntity GET); paginated",
        mcp: "not exposed",
    },
    BeforeRow {
        action: Action::ModuleCreate,
        web: "project Admin/Member, workspace-admin bypass; min-10000 sort order",
        v1: "project Admin/Member; module_view/name/date checks",
        mcp: "not exposed",
    },
    BeforeRow {
        action: Action::ModuleDelete,
        web: "project Admin, creator or workspace-admin bypass (fallthrough); archived project allowed",
        v1: "project Admin/Member gate, then creator (created_by) or Admin; archived project allowed",
        mcp: "not exposed",
    },
    BeforeRow {
        action: Action::ModuleGet,
        web: "project active member (Admin/Member/Guest), workspace-admin bypass",
        v1: "project active member (ProjectEntity GET)",
        mcp: "not exposed",
    },
    BeforeRow {
        action: Action::ModuleList,
        web: "project active member (Admin/Member/Guest), workspace-admin bypass; fields= override",
        v1: "project active member (ProjectEntity GET)",
        mcp: "not exposed",
    },
    BeforeRow {
        action: Action::ModuleListIssues,
        web: "project active member (Admin/Member/Guest), workspace-admin bypass; guest rows own unless guest_view_all_features; project archived filter",
        v1: "project active member (ProjectEntity GET); project archived filter; no guest scoping",
        mcp: "not exposed",
    },
    BeforeRow {
        action: Action::ModuleRemoveIssue,
        web: "project Admin/Member, workspace-admin bypass; missing bridge 500",
        v1: "project Admin/Member; missing bridge 404",
        mcp: "not exposed",
    },
    BeforeRow {
        action: Action::ModuleUnarchive,
        web: "project Admin/Member (Entity write), no workspace-admin bypass",
        v1: "project Admin/Member",
        mcp: "not exposed",
    },
    BeforeRow {
        action: Action::ModuleUpdate,
        web: "PATCH project Admin/Member, workspace-admin bypass; PUT Gate::Open IsAuthenticated only (PB-0384); archived guard on PATCH",
        v1: "project Admin/Member; archived edit 400",
        mcp: "not exposed",
    },
    BeforeRow {
        action: Action::PrLinkAttach,
        web: "project Admin/Member (ProjectEntity write), no workspace-admin bypass; archived 409; writes generic row plus legacy mirror",
        v1: "project Admin/Member (ProjectEntity write); archived 409; writes generic row only",
        mcp: "project Admin/Member, no workspace-admin bypass; archived before write guard; generic row only, created_by/updated_by NULL",
    },
    BeforeRow {
        action: Action::PrLinkDetach,
        web: "project Admin/Member (ProjectEntity write), no workspace-admin bypass; archived 409; legacy delete cascades to generic",
        v1: "project Admin/Member (ProjectEntity write); archived 409; generic row only",
        mcp: "not exposed",
    },
    BeforeRow {
        action: Action::PrLinkList,
        web: "project active member (ProjectEntity GET), no workspace-admin bypass; archived 409; legacy table, bare 15-key array",
        v1: "project active member (ProjectEntity GET); archived 409; generic table, paginated 14-key envelope",
        mcp: "active project membership any role; archived refused; generic table, {workspace_slug, issue_id, count, results}",
    },
    BeforeRow {
        action: Action::ProjectCreate,
        web: "workspace Admin/Member (Workspace ADMIN_MEMBER gate)",
        v1: "workspace Admin/Member (ProjectBase POST)",
        mcp: "not exposed",
    },
    BeforeRow {
        action: Action::ProjectDelete,
        web: "project Admin or workspace Admin (inline, no project row needed); archived project allowed",
        v1: "project Admin or project member + workspace Admin (ProjectBase DELETE); archived project allowed",
        mcp: "not exposed",
    },
    BeforeRow {
        action: Action::ProjectList,
        web: "workspace active member (Admin/Member/Guest); row scope: admin all, member member-or-public, guest own/member; archived rows included",
        v1: "workspace active member (ProjectBase GET); row scope member-or-public (secret hidden); archived rows included",
        mcp: "workspace active membership; row scope member-or-public; archived rows excluded (DIFF-46)",
    },
    BeforeRow {
        action: Action::ProjectUpdate,
        web: "PATCH project Admin or workspace Admin (no project row needed); PUT authenticated only (PB-0546/0547/0549); archived PATCH 400",
        v1: "project Admin or project member + workspace Admin (ProjectBase PATCH); archived 400",
        mcp: "not exposed",
    },
    BeforeRow {
        action: Action::ProjectMemberAdd,
        web: "project Admin, workspace-admin bypass with a project row",
        v1: "project Admin (ProjectAdmin gate, no workspace-admin bypass)",
        mcp: "not exposed",
    },
    BeforeRow {
        action: Action::ProjectMemberGet,
        web: "project active member (Project gate ALL), workspace-admin bypass with a project row; archived rows readable; guest gets role-fields shape",
        v1: "any active project row anywhere in workspace (ProjectMember SAFE, BUG-7 PB-1800); archived rows readable",
        mcp: "not exposed",
    },
    BeforeRow {
        action: Action::ProjectMemberList,
        web: "project active member (Project gate ALL), workspace-admin bypass with a project row; archived rows readable",
        v1: "any active project row anywhere in workspace (ProjectMember SAFE, BUG-7 PB-1800); archived rows readable",
        mcp: "not exposed",
    },
    BeforeRow {
        action: Action::ProjectMemberRemove,
        web: "project Admin, workspace-admin bypass with a project row",
        v1: "project Admin (ProjectAdmin gate, no workspace-admin bypass)",
        mcp: "not exposed",
    },
    BeforeRow {
        action: Action::ProjectMemberUpdate,
        web: "project gate ALL then inline project Admin or workspace Admin with a project row; any-field self-patch 400 (PB-0561)",
        v1: "project Admin or workspace Admin with a project row (ProjectAdmin PATCH override)",
        mcp: "not exposed",
    },
    BeforeRow {
        action: Action::RelationAdd,
        web: "project Admin/Member (ProjectEntity write), no workspace-admin bypass; archived 409; stores unknown relation types verbatim, allows self relations",
        v1: "project Admin/Member (ProjectEntity write); archived 409; serializer choices or agent relate endpoint",
        mcp: "project Admin/Member, no workspace-admin bypass; archived before write guard; 10-name vocabulary, raw self and duplicate targets",
    },
    BeforeRow {
        action: Action::RelationList,
        web: "project active member (ProjectEntity GET), no workspace-admin bypass; archived 409; 8 full-row buckets, no source-existence check",
        v1: "project active member (ProjectEntity GET); archived 409; 8 UUID buckets or grouped summary view, missing source 404",
        mcp: "active project membership any role; archived refused; 10-lane grouped summary view, missing source issue error",
    },
    BeforeRow {
        action: Action::RelationRemove,
        web: "project Admin/Member (ProjectEntity write), no workspace-admin bypass; archived 409; single related_issue, newest edge",
        v1: "project Admin/Member (ProjectEntity write); archived 409; unrelate endpoint idempotent",
        mcp: "project Admin/Member, no workspace-admin bypass; archived before write guard; unrelate idempotent",
    },
    BeforeRow {
        action: Action::SchedulerCreate,
        web: "workspace Admin; archived projects unaffected (workspace-scoped)",
        v1: "workspace Admin/Member then workspace Admin decorator; archived projects unaffected",
        mcp: "same as v1 via workspace admin gate",
    },
    BeforeRow {
        action: Action::SchedulerDelete,
        web: "workspace Admin; archived projects unaffected (workspace-scoped)",
        v1: "workspace Admin/Member then workspace Admin decorator; archived projects unaffected",
        mcp: "same as v1 via workspace admin gate",
    },
    BeforeRow {
        action: Action::SchedulerList,
        web: "any active workspace member; active_binding_count counts all live workspace bindings",
        v1: "any active workspace member; bindings limited to non-archived projects with active membership",
        mcp: "same as v1",
    },
    BeforeRow {
        action: Action::SchedulerPatch,
        web: "workspace Admin; archived projects unaffected (workspace-scoped)",
        v1: "workspace Admin/Member then workspace Admin decorator; archived projects unaffected",
        mcp: "same as v1 via workspace admin gate",
    },
    BeforeRow {
        action: Action::SchedulerRunNow,
        web: "not exposed",
        v1: "project Admin/Member then project Admin or workspace-admin decorator; archived project 409 project_archived",
        mcp: "same as v1; archived project 409",
    },
    BeforeRow {
        action: Action::SchedulerRuns,
        web: "project active member (Admin/Member/Guest), workspace-admin bypass; private-runner runs filtered; archived project included",
        v1: "project active member (ProjectEntity GET); all runs; archived project included",
        mcp: "same as v1",
    },
    BeforeRow {
        action: Action::SchedulerBindingInstall,
        web: "project Admin with workspace-admin bypass; archived project allowed",
        v1: "project Admin/Member then project Admin or workspace-admin decorator; archived project allowed",
        mcp: "same as v1",
    },
    BeforeRow {
        action: Action::SchedulerBindingList,
        web: "project active member (Admin/Member/Guest), workspace-admin bypass; archived project included",
        v1: "project active member (ProjectEntity GET); archived project included",
        mcp: "same as v1",
    },
    BeforeRow {
        action: Action::SchedulerBindingPatch,
        web: "project Admin with workspace-admin bypass; archived project allowed",
        v1: "project Admin/Member then project Admin or workspace-admin decorator; archived project allowed",
        mcp: "same as v1",
    },
    BeforeRow {
        action: Action::SchedulerBindingUninstall,
        web: "project Admin with workspace-admin bypass; archived project allowed",
        v1: "project Admin/Member then project Admin or workspace-admin decorator; archived project allowed",
        mcp: "same as v1",
    },
    BeforeRow {
        action: Action::StateCreate,
        web: "project Admin/Member, workspace-admin bypass; can_mutate_states (Member needs members_can_edit_states, workspace Admin passes); archived guard not run on writes",
        v1: "project active member then can_mutate_states (Member needs members_can_edit_states, workspace Admin passes); archived guard not run on writes",
        mcp: "not exposed",
    },
    BeforeRow {
        action: Action::StateDelete,
        web: "project Admin/Member, workspace-admin bypass; can_mutate_states (Member needs members_can_edit_states, workspace Admin passes); archived guard not run on writes",
        v1: "project active member then can_mutate_states (Member needs members_can_edit_states, workspace Admin passes); archived guard not run on writes",
        mcp: "not exposed",
    },
    BeforeRow {
        action: Action::StateGet,
        web: "authenticated gate then active project membership join; archived project 404; non-member 404",
        v1: "project active member (ProjectStateEntity GET); archived project 404",
        mcp: "not exposed",
    },
    BeforeRow {
        action: Action::StateList,
        web: "project active member (Project gate ALL), workspace-admin bypass; archived project filtered empty",
        v1: "project active member (ProjectStateEntity GET); archived project filtered empty",
        mcp: "active project membership any role; archived project 409 project_archived (DIFF-46); soft-deleted membership guard off (BUG-944-1)",
    },
    BeforeRow {
        action: Action::StateUpdate,
        web: "project Admin/Member, workspace-admin bypass; can_mutate_states (Member needs members_can_edit_states, workspace Admin passes); archived guard not run on writes",
        v1: "project active member then can_mutate_states (Member needs members_can_edit_states, workspace Admin passes); archived guard not run on writes",
        mcp: "not exposed",
    },
    BeforeRow {
        action: Action::WorkpadGet,
        web: "not exposed",
        v1: "project active member (ProjectEntity GET); archived 409; {body, updated_at, body_sha256}, no guest scoping",
        mcp: "active project membership any role; archived refused; {body, updated_at} without body_sha256, no guest scoping",
    },
    BeforeRow {
        action: Action::WorkpadUpdate,
        web: "not exposed",
        v1: "project Admin/Member (ProjectEntity write); archived 409; run-header 16 000-character cap",
        mcp: "project Admin/Member, no workspace-admin bypass; archived before write guard; no run-header cap",
    },
];

fn yes_no(value: bool) -> &'static str {
    if value {
        "yes"
    } else {
        "no"
    }
}

fn settings_label(settings: &[Setting]) -> String {
    if settings.is_empty() {
        "—".to_owned()
    } else {
        settings
            .iter()
            .map(|setting| setting.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    }
}

fn fields_label(fields: &[Field]) -> String {
    if fields.is_empty() {
        "—".to_owned()
    } else {
        fields
            .iter()
            .map(|field| field.key())
            .collect::<Vec<_>>()
            .join(", ")
    }
}

fn custom_label(custom: Option<CustomCheck>) -> &'static str {
    match custom {
        Some(check) => check.name,
        None => "—",
    }
}

fn role_cell(action_rule: Rule, role: Role) -> &'static str {
    if action_rule.roles.contains(role) {
        "role"
    } else {
        "—"
    }
}

/// Render the before-and-after authorization matrix.
fn write_markdown_table(out: &mut String, headers: &[&str], rows: &[Vec<String>]) {
    use std::fmt::Write as _;

    let mut widths: Vec<usize> = headers.iter().map(|cell| cell.chars().count()).collect();
    for row in rows {
        assert_eq!(row.len(), headers.len());
        for (width, cell) in widths.iter_mut().zip(row) {
            *width = (*width).max(cell.chars().count());
        }
    }
    let write_row = |out: &mut String, cells: &[String]| {
        for (cell, width) in cells.iter().zip(&widths) {
            let pad = width.saturating_sub(cell.chars().count());
            write!(out, "| {}{} ", cell, " ".repeat(pad)).unwrap();
        }
        writeln!(out, "|").unwrap();
    };
    write_row(
        out,
        &headers.iter().map(|h| (*h).to_owned()).collect::<Vec<_>>(),
    );
    for width in &widths {
        write!(out, "| {} ", "-".repeat(*width)).unwrap();
    }
    writeln!(out, "|").unwrap();
    for row in rows {
        write_row(out, row);
    }
}

pub fn render_matrix() -> String {
    use std::fmt::Write as _;

    let mut out = String::new();
    writeln!(out, "# Authorization matrix").unwrap();
    writeln!(out).unwrap();
    writeln!(
        out,
        "Generated by `operations::authz::render_matrix` from the one rule table; do not edit by hand."
    )
    .unwrap();
    writeln!(out).unwrap();
    writeln!(out, "## After: one rule per action").unwrap();
    writeln!(out).unwrap();
    let after_rows = Action::ALL
        .iter()
        .map(|action| {
            let action_rule = rule(*action);
            vec![
                format!("`{}`", action.as_str()),
                action_rule.level.as_str().to_owned(),
                action_rule.roles.label().to_owned(),
                yes_no(action_rule.creator_bypass).to_owned(),
                yes_no(action_rule.owner_only).to_owned(),
                yes_no(action_rule.workspace_admin_bypass).to_owned(),
                action_rule.archived.as_str().to_owned(),
                yes_no(action_rule.require_active_user).to_owned(),
                settings_label(action_rule.settings),
                fields_label(action_rule.role_only_fields),
                custom_label(action_rule.custom).to_owned(),
            ]
        })
        .collect::<Vec<_>>();
    write_markdown_table(
        &mut out,
        &[
            "Action",
            "Level",
            "Roles",
            "Creator bypass",
            "Owner only",
            "Workspace-admin bypass",
            "Archived",
            "Active user",
            "Settings",
            "Role-only fields",
            "Custom",
        ],
        &after_rows,
    );
    writeln!(out).unwrap();
    writeln!(out, "## After: action × role × bypass").unwrap();
    writeln!(out).unwrap();
    let bypass_rows = Action::ALL
        .iter()
        .map(|action| {
            let action_rule = rule(*action);
            vec![
                format!("`{}`", action.as_str()),
                role_cell(action_rule, Role::Admin).to_owned(),
                role_cell(action_rule, Role::Member).to_owned(),
                role_cell(action_rule, Role::Guest).to_owned(),
                yes_no(action_rule.creator_bypass).to_owned(),
                yes_no(action_rule.workspace_admin_bypass).to_owned(),
                action_rule.archived.as_str().to_owned(),
            ]
        })
        .collect::<Vec<_>>();
    write_markdown_table(
        &mut out,
        &[
            "Action",
            "Admin",
            "Member",
            "Guest",
            "Creator exception",
            "Workspace-admin exception",
            "Archived",
        ],
        &bypass_rows,
    );
    writeln!(out).unwrap();
    writeln!(
        out,
        "A creator exception requires an active workspace membership; a workspace-admin exception requires an active project membership and workspace role Admin."
    )
    .unwrap();
    writeln!(out).unwrap();
    writeln!(out, "## Before: frontend gates (transcribed)").unwrap();
    writeln!(out).unwrap();
    let before_rows = BEFORE_ROWS
        .iter()
        .map(|row| {
            vec![
                format!("`{}`", row.action.as_str()),
                row.web.to_owned(),
                row.v1.to_owned(),
                row.mcp.to_owned(),
            ]
        })
        .collect::<Vec<_>>();
    write_markdown_table(&mut out, &["Action", "Web", "V1", "MCP"], &before_rows);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::operations::actor::{Credential, Surface};

    const WS: &str = "acme";

    fn test_actor() -> Actor {
        Actor {
            user_id: Uuid::from_u128(1),
            timezone: Some("UTC".to_owned()),
            credential: Credential::Session,
            surface: Surface::Web,
            run: None,
        }
    }

    fn test_facts() -> MemberFacts {
        MemberFacts {
            workspace_slug: WS.to_owned(),
            workspace_id: Uuid::from_u128(10),
            project_id: Uuid::from_u128(20),
            project_identifier: "PRJ".to_owned(),
            project_archived_at: None,
            guest_view_all_features: false,
            members_can_edit_states: false,
            secret_project: false,
            project_roles: vec![Role::Member],
            workspace_roles: vec![Role::Member],
            user_active: true,
            creator: false,
        }
    }

    fn facts_with(project_roles: &[Role], workspace_roles: &[Role]) -> MemberFacts {
        MemberFacts {
            project_roles: project_roles.to_vec(),
            workspace_roles: workspace_roles.to_vec(),
            ..test_facts()
        }
    }

    fn grant_for(action: Action, basis: GrantBasis, facts: MemberFacts) -> ProjectGrant {
        ProjectGrant {
            actor: test_actor(),
            action,
            basis,
            facts,
        }
    }

    fn workspace_facts(roles: &[Role]) -> WorkspaceFacts {
        WorkspaceFacts {
            workspace_slug: WS.to_owned(),
            workspace_id: Some(Uuid::from_u128(10)),
            workspace_roles: roles.to_vec(),
            user_active: true,
        }
    }

    #[test]
    fn rule_table_covers_every_action() {
        assert_eq!(Action::ALL.len(), 68);
        let mut ids: Vec<&str> = Action::ALL.iter().map(|action| action.as_str()).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), 68);
        for row in &BEFORE_ROWS {
            assert!(Action::ALL.contains(&row.action));
        }
        assert_eq!(BEFORE_ROWS.len(), Action::ALL.len());
        let search = rule(Action::IssueSearch);
        assert_eq!(search.level, Level::SignedIn);
        assert!(search.roles.is_empty());
        assert_eq!(search.archived, ArchivedRule::Allow);
        let get = rule(Action::IssueGet);
        assert_eq!(get.settings, SETTINGS_GUEST_VIEW);
        assert!(get.creator_bypass);
        let update = rule(Action::IssueUpdate);
        assert!(update.role_only_fields.contains(&Field::CreatedBy));
        let create = rule(Action::IssueCreate);
        assert!(create.role_only_fields.contains(&Field::CreatedBy));
        assert!(!rule(Action::IssueReTick).workspace_admin_bypass);
        assert!(!rule(Action::IssueReTick).creator_bypass);
    }

    #[test]
    fn cycle_and_module_rules_follow_converged_frontend_decisions() {
        // Every cycle and module action is project-scoped, allows archived
        // projects (each frontend keeps its own archived filter in its
        // operation scope, DR-89) and requires an active user.
        for action in Action::ALL {
            if !action.as_str().starts_with("cycle.") && !action.as_str().starts_with("module.") {
                continue;
            }
            let action_rule = rule(action);
            assert_eq!(action_rule.level, Level::Project, "{}", action.as_str());
            assert_eq!(
                action_rule.archived,
                ArchivedRule::Allow,
                "{}",
                action.as_str()
            );
            assert!(action_rule.require_active_user, "{}", action.as_str());
            assert!(!action_rule.owner_only, "{}", action.as_str());
            assert!(action_rule.custom.is_none(), "{}", action.as_str());
            assert!(
                action_rule.role_only_fields.is_empty(),
                "{}",
                action.as_str()
            );
        }

        // Reads admit every project role (Admin/Member/Guest) and carry the
        // web workspace-admin bypass; only the issue reads carry guest scope.
        for action in [
            Action::CycleArchivedList,
            Action::CycleGet,
            Action::CycleGetIssue,
            Action::CycleList,
            Action::CycleListIssues,
            Action::ModuleArchivedList,
            Action::ModuleGet,
            Action::ModuleList,
            Action::ModuleListIssues,
        ] {
            let action_rule = rule(action);
            assert_eq!(action_rule.roles, RoleSet::ALL, "{}", action.as_str());
            assert!(action_rule.workspace_admin_bypass, "{}", action.as_str());
            assert!(!action_rule.creator_bypass, "{}", action.as_str());
            let guest_scoped = matches!(
                action,
                Action::CycleGetIssue | Action::CycleListIssues | Action::ModuleListIssues
            );
            assert_eq!(
                action_rule.settings == SETTINGS_GUEST_VIEW,
                guest_scoped,
                "{}",
                action.as_str()
            );
        }

        // Writes need Admin/Member plus the web workspace-admin bypass,
        // except the module archive routes (web Entity gate has no bypass).
        for action in [
            Action::CycleAddIssues,
            Action::CycleArchive,
            Action::CycleCreate,
            Action::CycleRemoveIssue,
            Action::CycleTransfer,
            Action::CycleUnarchive,
            Action::CycleUpdate,
            Action::ModuleAddIssues,
            Action::ModuleCreate,
            Action::ModuleRemoveIssue,
            Action::ModuleUpdate,
        ] {
            let action_rule = rule(action);
            assert_eq!(
                action_rule.roles,
                RoleSet::ADMIN_MEMBER,
                "{}",
                action.as_str()
            );
            assert!(action_rule.workspace_admin_bypass, "{}", action.as_str());
            assert!(!action_rule.creator_bypass, "{}", action.as_str());
        }
        for action in [Action::ModuleArchive, Action::ModuleUnarchive] {
            let action_rule = rule(action);
            assert_eq!(
                action_rule.roles,
                RoleSet::ADMIN_MEMBER,
                "{}",
                action.as_str()
            );
            assert!(!action_rule.workspace_admin_bypass, "{}", action.as_str());
            assert!(!action_rule.creator_bypass, "{}", action.as_str());
        }

        // Delete admits project Admin, the workspace-admin fallthrough and
        // the App creator fast path (workspace-member creator), like
        // IssueDelete. The shared creator fact is created_by_id (web
        // reference; v1's owned_by rule PB-1724 converges with a DIFF row).
        for action in [Action::CycleDelete, Action::ModuleDelete] {
            let action_rule = rule(action);
            assert_eq!(action_rule.roles, RoleSet::ADMIN, "{}", action.as_str());
            assert!(action_rule.workspace_admin_bypass, "{}", action.as_str());
            assert!(action_rule.creator_bypass, "{}", action.as_str());
            assert_eq!(action_rule.settings, &[], "{}", action.as_str());
        }

        // module.update converges the web PUT Gate::Open omission onto the
        // PATCH/v1 project gate (Admin/Member + workspace-admin bypass).
        let module_update = rule(Action::ModuleUpdate);
        assert_eq!(module_update.roles, RoleSet::ADMIN_MEMBER);
        assert!(module_update.workspace_admin_bypass);
        assert!(!module_update.creator_bypass);

        // Creator facts: delete exceptions probe the matching entity row.
        let mut creator_guest = facts_with(&[Role::Guest], &[Role::Member]);
        creator_guest.creator = true;
        assert_eq!(
            decide_project_basis(rule(Action::CycleDelete), &creator_guest, None).unwrap(),
            GrantBasis::Creator
        );
        let waiter = facts_with(&[Role::Guest], &[Role::Member]);
        assert_eq!(
            decide_project_basis(rule(Action::ModuleDelete), &waiter, None).unwrap_err(),
            OpError::Forbidden(ForbidReason::RoleTooLow)
        );
        let mut no_workspace_creator = facts_with(&[], &[]);
        no_workspace_creator.creator = true;
        assert_eq!(
            decide_project_basis(rule(Action::CycleDelete), &no_workspace_creator, None)
                .unwrap_err(),
            OpError::Forbidden(ForbidReason::NotMember)
        );
    }

    #[test]
    fn create_roles_workspace_admin_and_active_user() {
        let action = Action::IssueCreate;
        for role in [Role::Admin, Role::Member] {
            let facts = facts_with(&[role], &[Role::Member]);
            assert_eq!(
                decide_project_basis(rule(action), &facts, None).unwrap(),
                GrantBasis::Role
            );
        }
        let guest = facts_with(&[Role::Guest], &[Role::Member]);
        assert_eq!(
            decide_project_basis(rule(action), &guest, None).unwrap_err(),
            OpError::Forbidden(ForbidReason::RoleTooLow)
        );
        let outsider = facts_with(&[], &[Role::Member]);
        assert_eq!(
            decide_project_basis(rule(action), &outsider, None).unwrap_err(),
            OpError::Forbidden(ForbidReason::NotMember)
        );
        let guest_admin_facts = facts_with(&[Role::Guest], &[Role::Admin]);
        assert_eq!(
            decide_project_basis(rule(action), &guest_admin_facts, None).unwrap(),
            GrantBasis::WorkspaceAdmin
        );
        let admin_without_project = facts_with(&[], &[Role::Admin]);
        assert_eq!(
            decide_project_basis(rule(action), &admin_without_project, None).unwrap_err(),
            OpError::Forbidden(ForbidReason::NotMember)
        );
        let mut inactive = test_facts();
        inactive.user_active = false;
        assert_eq!(
            decide_project_basis(rule(action), &inactive, None).unwrap_err(),
            OpError::Unauthenticated
        );
    }

    #[test]
    fn update_creator_exception_needs_workspace_membership_and_role_wins() {
        let action = Action::IssueUpdate;
        let mut creator_guest = facts_with(&[Role::Guest], &[Role::Member]);
        creator_guest.creator = true;
        assert_eq!(
            decide_project_basis(rule(action), &creator_guest, None).unwrap(),
            GrantBasis::Creator
        );
        let guest_only = facts_with(&[Role::Guest], &[Role::Member]);
        assert_eq!(
            decide_project_basis(rule(action), &guest_only, None).unwrap_err(),
            OpError::Forbidden(ForbidReason::RoleTooLow)
        );
        let mut creator_no_workspace = facts_with(&[Role::Guest], &[]);
        creator_no_workspace.creator = true;
        assert_eq!(
            decide_project_basis(rule(action), &creator_no_workspace, None).unwrap_err(),
            OpError::Forbidden(ForbidReason::NotMember)
        );
        let mut creator_outsider = facts_with(&[], &[Role::Member]);
        creator_outsider.creator = true;
        assert_eq!(
            decide_project_basis(rule(action), &creator_outsider, None).unwrap(),
            GrantBasis::Creator
        );
        let mut creator_member = facts_with(&[Role::Member], &[Role::Member]);
        creator_member.creator = true;
        assert_eq!(
            decide_project_basis(rule(action), &creator_member, None).unwrap(),
            GrantBasis::Role
        );
        let guest_ws_admin = facts_with(&[Role::Guest], &[Role::Admin]);
        assert_eq!(
            decide_project_basis(rule(action), &guest_ws_admin, None).unwrap(),
            GrantBasis::WorkspaceAdmin
        );
    }

    #[test]
    fn delete_roles_creator_and_workspace_admin() {
        let action = Action::IssueDelete;
        let admin = facts_with(&[Role::Admin], &[Role::Member]);
        assert_eq!(
            decide_project_basis(rule(action), &admin, None).unwrap(),
            GrantBasis::Role
        );
        let member = facts_with(&[Role::Member], &[Role::Member]);
        assert_eq!(
            decide_project_basis(rule(action), &member, None).unwrap_err(),
            OpError::Forbidden(ForbidReason::RoleTooLow)
        );
        let mut creator_member = facts_with(&[Role::Member], &[Role::Member]);
        creator_member.creator = true;
        assert_eq!(
            decide_project_basis(rule(action), &creator_member, None).unwrap(),
            GrantBasis::Creator
        );
        let mut creator_guest = facts_with(&[Role::Guest], &[Role::Member]);
        creator_guest.creator = true;
        assert_eq!(
            decide_project_basis(rule(action), &creator_guest, None).unwrap(),
            GrantBasis::Creator
        );
        let guest_admin = facts_with(&[Role::Guest], &[Role::Admin]);
        assert_eq!(
            decide_project_basis(rule(action), &guest_admin, None).unwrap(),
            GrantBasis::WorkspaceAdmin
        );
    }

    #[test]
    fn move_keeps_workspace_admin_bypass_while_retick_does_not() {
        let member = facts_with(&[Role::Member], &[Role::Member]);
        assert_eq!(
            decide_project_basis(rule(Action::IssueMove), &member, None).unwrap(),
            GrantBasis::Role
        );
        let guest_admin = facts_with(&[Role::Guest], &[Role::Admin]);
        assert_eq!(
            decide_project_basis(rule(Action::IssueMove), &guest_admin, None).unwrap(),
            GrantBasis::WorkspaceAdmin
        );
        assert_eq!(
            decide_project_basis(rule(Action::IssueReTick), &guest_admin, None).unwrap_err(),
            OpError::Forbidden(ForbidReason::RoleTooLow)
        );
        let mut creator_guest = facts_with(&[Role::Guest], &[Role::Member]);
        creator_guest.creator = true;
        assert_eq!(
            decide_project_basis(rule(Action::IssueReTick), &creator_guest, None).unwrap_err(),
            OpError::Forbidden(ForbidReason::RoleTooLow)
        );
        assert_eq!(
            decide_project_basis(rule(Action::IssueReTick), &member, None).unwrap(),
            GrantBasis::Role
        );
    }

    #[test]
    fn get_guest_scoping_and_creator_bypass() {
        let guest = facts_with(&[Role::Guest], &[Role::Member]);
        let grant = grant_for(
            Action::IssueGet,
            decide_project_basis(rule(Action::IssueGet), &guest, None).unwrap(),
            guest.clone(),
        );
        assert!(grant.is_guest_scoped());
        let actor_id = test_actor().user_id;
        let other = Uuid::from_u128(99);
        assert_eq!(
            grant.check_guest_scope(Some(other)).unwrap_err(),
            OpError::Forbidden(ForbidReason::GuestScoped)
        );
        assert_eq!(
            grant.check_guest_scope(None).unwrap_err(),
            OpError::Forbidden(ForbidReason::GuestScoped)
        );
        assert!(grant.check_guest_scope(Some(actor_id)).is_ok());

        let mut open = guest.clone();
        open.guest_view_all_features = true;
        let open_grant = grant_for(Action::IssueGet, GrantBasis::Role, open);
        assert!(!open_grant.is_guest_scoped());
        assert!(open_grant.check_guest_scope(Some(other)).is_ok());

        let member = facts_with(&[Role::Member], &[Role::Member]);
        assert!(!grant_for(Action::IssueGet, GrantBasis::Role, member).is_guest_scoped());

        let mut creator_guest = facts_with(&[Role::Guest], &[Role::Member]);
        creator_guest.creator = true;
        let creator_guest_grant = grant_for(
            Action::IssueGet,
            decide_project_basis(rule(Action::IssueGet), &creator_guest, None).unwrap(),
            creator_guest,
        );
        // Guest is an allowed role for get, so role wins the basis; the
        // creator still sees their own issue through the guest scope.
        assert_eq!(creator_guest_grant.basis(), GrantBasis::Role);
        assert!(creator_guest_grant.is_guest_scoped());
        assert!(creator_guest_grant
            .check_guest_scope(Some(actor_id))
            .is_ok());

        let mut creator_outsider = facts_with(&[], &[Role::Member]);
        creator_outsider.creator = true;
        let creator_grant = grant_for(
            Action::IssueGet,
            decide_project_basis(rule(Action::IssueGet), &creator_outsider, None).unwrap(),
            creator_outsider,
        );
        assert_eq!(creator_grant.basis(), GrantBasis::Creator);
        assert!(!creator_grant.is_guest_scoped());

        let mut creator_no_workspace = facts_with(&[], &[]);
        creator_no_workspace.creator = true;
        assert_eq!(
            decide_project_basis(rule(Action::IssueGet), &creator_no_workspace, None).unwrap_err(),
            OpError::Forbidden(ForbidReason::NotMember)
        );
    }

    #[test]
    fn archived_rule_refuses_or_allows() {
        let at = DateTime::<Utc>::from_timestamp(1_700_000_000, 0).unwrap();
        let mut facts = test_facts();
        facts.project_archived_at = Some(at);
        assert_eq!(
            check_archived(rule(Action::IssueGet), &facts).unwrap_err(),
            OpError::ProjectArchived(ArchivedInfo {
                identifier: "PRJ".to_owned(),
                archived_at: at,
            })
        );
        assert!(check_archived(rule(Action::IssueSearch), &facts).is_ok());
        assert!(check_archived(rule(Action::IssueList), &facts).is_err());
        assert!(check_archived(rule(Action::IssueReTick), &facts).is_err());
    }

    #[test]
    fn role_only_fields_need_role_earned_grant() {
        let facts = facts_with(&[Role::Guest], &[Role::Member]);
        let creator = grant_for(Action::IssueUpdate, GrantBasis::Creator, facts.clone());
        assert_eq!(
            creator.check_role_only_field(Field::CreatedBy).unwrap_err(),
            OpError::Forbidden(ForbidReason::RoleOnlyField(Field::CreatedBy))
        );
        assert!(creator.check_role_only_field(Field::Name).is_ok());
        let ws_admin = grant_for(
            Action::IssueUpdate,
            GrantBasis::WorkspaceAdmin,
            facts.clone(),
        );
        assert!(ws_admin.check_role_only_field(Field::CreatedBy).is_err());
        let role = grant_for(Action::IssueUpdate, GrantBasis::Role, facts.clone());
        assert!(role.check_role_only_field(Field::CreatedBy).is_ok());
        let create_admin = grant_for(Action::IssueCreate, GrantBasis::WorkspaceAdmin, facts);
        assert!(create_admin
            .check_role_only_field(Field::CreatedBy)
            .is_err());
        let get_creator = grant_for(Action::IssueGet, GrantBasis::Creator, test_facts());
        assert!(get_creator.check_role_only_field(Field::CreatedBy).is_ok());
    }

    #[test]
    fn creator_grant_rechecks_locked_row() {
        let actor_id = test_actor().user_id;
        let other = Uuid::from_u128(99);
        let mut facts = facts_with(&[Role::Guest], &[Role::Member]);
        facts.creator = true;
        let creator = grant_for(Action::IssueUpdate, GrantBasis::Creator, facts.clone());
        assert!(creator.check_creator_unchanged(Some(actor_id)).is_ok());
        assert_eq!(
            creator.check_creator_unchanged(Some(other)).unwrap_err(),
            OpError::Forbidden(ForbidReason::CreatorChanged)
        );
        assert_eq!(
            creator.check_creator_unchanged(None).unwrap_err(),
            OpError::Forbidden(ForbidReason::CreatorChanged)
        );
        let role = grant_for(Action::IssueUpdate, GrantBasis::Role, facts);
        assert!(role.check_creator_unchanged(Some(other)).is_ok());
    }

    #[test]
    fn workspace_authorization_and_list_scope() {
        let facts = workspace_facts(&[Role::Member]);
        let basis = decide_workspace_basis(rule(Action::IssueList), &facts).unwrap();
        assert_eq!(basis, GrantBasis::Role);
        let grant = WorkspaceGrant {
            actor: test_actor(),
            action: Action::IssueList,
            basis,
            workspace_id: facts.workspace_id,
            workspace_slug: facts.workspace_slug.clone(),
        };
        let access = grant.list_access();
        assert_eq!(access.workspace_id(), facts.workspace_id);
        assert_eq!(access.workspace_slug(), WS);
        assert_eq!(access.project_id(), None);
        assert_eq!(access.actor_id(), test_actor().user_id);
        assert!(!access.is_guest_scoped());
        assert!(access.is_workspace_scope());

        let guest = workspace_facts(&[Role::Guest]);
        assert_eq!(
            decide_workspace_basis(rule(Action::IssueList), &guest).unwrap(),
            GrantBasis::Role
        );
        let outsider = workspace_facts(&[]);
        assert_eq!(
            decide_workspace_basis(rule(Action::IssueList), &outsider).unwrap_err(),
            OpError::Forbidden(ForbidReason::NotMember)
        );
        let mut inactive = workspace_facts(&[Role::Member]);
        inactive.user_active = false;
        assert_eq!(
            decide_workspace_basis(rule(Action::IssueList), &inactive).unwrap_err(),
            OpError::Unauthenticated
        );

        let signed_in = workspace_facts(&[]);
        assert_eq!(
            decide_workspace_basis(rule(Action::IssueSearch), &signed_in).unwrap(),
            GrantBasis::Role
        );
        let mut inactive = workspace_facts(&[]);
        inactive.user_active = false;
        assert_eq!(
            decide_workspace_basis(rule(Action::IssueSearch), &inactive).unwrap_err(),
            OpError::Unauthenticated
        );
    }

    #[test]
    fn project_list_access_encodes_guest_scope() {
        let guest = facts_with(&[Role::Guest], &[Role::Member]);
        let grant = grant_for(Action::IssueList, GrantBasis::Role, guest);
        let access = grant.list_access();
        assert_eq!(access.project_id(), Some(Uuid::from_u128(20)));
        assert_eq!(access.workspace_id(), Some(Uuid::from_u128(10)));
        assert_eq!(access.actor_id(), Uuid::from_u128(1));
        assert!(access.is_guest_scoped());
        assert!(!access.is_workspace_scope());

        let mut open = facts_with(&[Role::Guest], &[Role::Member]);
        open.guest_view_all_features = true;
        let open_grant = grant_for(Action::IssueList, GrantBasis::Role, open);
        assert!(!open_grant.list_access().is_guest_scoped());
    }

    #[test]
    fn project_ref_classifies_uuid_and_identifier() {
        let id = Uuid::from_u128(0x1234);
        let id_text = id.to_string();
        let by_id = ProjectRef::from_path(WS, &id_text);
        assert_eq!(
            by_id,
            ProjectRef::Id {
                workspace_slug: WS,
                project_id: id
            }
        );
        assert_eq!(by_id.lookup(), ProjectLookup::Pk(id));
        assert_eq!(by_id.workspace_slug(), WS);

        let raw = "  eng  ";
        let by_identifier = ProjectRef::from_path(WS, raw);
        assert_eq!(
            by_identifier,
            ProjectRef::Identifier {
                workspace_slug: WS,
                identifier: raw
            }
        );
        assert_eq!(
            by_identifier.lookup(),
            ProjectLookup::Identifier("ENG".to_owned())
        );
        assert_eq!(
            ProjectRef::by_identifier(WS, "eng").lookup(),
            ProjectLookup::Identifier("ENG".to_owned())
        );
        assert_eq!(ProjectRef::by_id(WS, id).workspace_slug(), WS);
        let workspace = WorkspaceRef::new(WS);
        assert_eq!(workspace.slug(), WS);
    }

    #[test]
    fn membership_queries_carry_live_and_tenant_filters() {
        use sea_orm::{DbBackend, QueryTrait};

        let project_sql = project_query(WS, &ProjectLookup::Identifier("ENG".to_owned()))
            .build(DbBackend::Postgres)
            .to_string();
        assert!(
            project_sql.contains(r#""projects"."identifier" = "#),
            "{project_sql}"
        );
        assert!(
            project_sql.contains(r#""projects"."deleted_at" IS NULL"#),
            "{project_sql}"
        );
        assert!(
            project_sql.contains(r#""workspaces"."slug" = "#),
            "{project_sql}"
        );
        assert!(project_sql.contains("INNER JOIN"), "{project_sql}");

        let workspace_roles_sql = workspace_roles_query(WS, Uuid::nil())
            .build(DbBackend::Postgres)
            .to_string();
        assert!(workspace_roles_sql.contains(r#""workspace_members"."member_id" = "#));
        assert!(workspace_roles_sql.contains(r#""workspace_members"."is_active" = TRUE"#));
        assert!(workspace_roles_sql.contains(r#""workspace_members"."deleted_at" IS NULL"#));
        assert!(workspace_roles_sql.contains(r#""workspaces"."slug" = "#));

        let project_roles_sql = project_roles_query(WS, Uuid::nil(), Uuid::nil())
            .build(DbBackend::Postgres)
            .to_string();
        assert!(project_roles_sql.contains(r#""project_members"."project_id" = "#));
        assert!(project_roles_sql.contains(r#""project_members"."is_active" = TRUE"#));
        assert!(project_roles_sql.contains(r#""project_members"."deleted_at" IS NULL"#));
        assert!(project_roles_sql.contains(r#""workspaces"."slug" = "#));

        let creator_sql = creator_query(Uuid::nil(), Uuid::nil())
            .build(DbBackend::Postgres)
            .to_string();
        assert!(creator_sql.contains(r#""issues"."created_by_id" = "#));
        assert!(creator_sql.contains(r#""issues"."deleted_at" IS NULL"#));

        let cycle_creator_sql = cycle_creator_query(Uuid::nil(), Uuid::nil())
            .build(DbBackend::Postgres)
            .to_string();
        assert!(cycle_creator_sql.contains(r#""cycles"."created_by_id" = "#));
        assert!(cycle_creator_sql.contains(r#""cycles"."deleted_at" IS NULL"#));

        let module_creator_sql = module_creator_query(Uuid::nil(), Uuid::nil())
            .build(DbBackend::Postgres)
            .to_string();
        assert!(module_creator_sql.contains(r#""modules"."created_by_id" = "#));
        assert!(module_creator_sql.contains(r#""modules"."deleted_at" IS NULL"#));

        let workspace_roles_by_id_sql = workspace_member_roles_query(Uuid::nil(), Uuid::nil())
            .build(DbBackend::Postgres)
            .to_string();
        assert!(workspace_roles_by_id_sql.contains(r#""workspace_members"."workspace_id" = "#));
        assert!(workspace_roles_by_id_sql.contains(r#""workspace_members"."is_active" = TRUE"#));
        assert!(workspace_roles_by_id_sql.contains(r#""workspace_members"."deleted_at" IS NULL"#));

        let workspace_id_sql = workspace_id_query(WS)
            .build(DbBackend::Postgres)
            .to_string();
        assert!(workspace_id_sql.contains(r#""workspaces"."slug" = "#));
    }

    #[test]
    fn scheduler_rules_follow_converged_frontend_decisions() {
        // Workspace-scoped definition actions: list admits every active
        // workspace role; create/patch/delete require workspace Admin on
        // web and v1/MCP. Archived projects do not apply.
        let list = rule(Action::SchedulerList);
        assert_eq!(list.level, Level::Workspace);
        assert_eq!(list.roles, RoleSet::ALL);
        assert_eq!(list.archived, ArchivedRule::Allow);
        assert!(list.require_active_user);
        for action in [
            Action::SchedulerCreate,
            Action::SchedulerPatch,
            Action::SchedulerDelete,
        ] {
            let action_rule = rule(action);
            assert_eq!(action_rule.level, Level::Workspace, "{}", action.as_str());
            assert_eq!(action_rule.roles, RoleSet::ADMIN, "{}", action.as_str());
            assert_eq!(
                action_rule.archived,
                ArchivedRule::Allow,
                "{}",
                action.as_str()
            );
            assert!(action_rule.require_active_user, "{}", action.as_str());
            assert!(!action_rule.creator_bypass, "{}", action.as_str());
            assert!(!action_rule.workspace_admin_bypass, "{}", action.as_str());
        }

        // Project-scoped reads admit every project role with the web
        // workspace-admin bypass; no guest scope and archived projects are
        // allowed per action (DR-121).
        for action in [Action::SchedulerBindingList, Action::SchedulerRuns] {
            let action_rule = rule(action);
            assert_eq!(action_rule.level, Level::Project, "{}", action.as_str());
            assert_eq!(action_rule.roles, RoleSet::ALL, "{}", action.as_str());
            assert!(action_rule.workspace_admin_bypass, "{}", action.as_str());
            assert_eq!(
                action_rule.archived,
                ArchivedRule::Allow,
                "{}",
                action.as_str()
            );
            assert!(action_rule.settings.is_empty(), "{}", action.as_str());
        }

        // Project-scoped writes require project Admin with the workspace-
        // admin exception (DR-117: web ProjectAdmin admits a workspace admin
        // with any active project membership). run_now refuses an archived
        // project (DR-121, DIFF-47).
        for action in [
            Action::SchedulerBindingInstall,
            Action::SchedulerBindingPatch,
            Action::SchedulerBindingUninstall,
            Action::SchedulerRunNow,
        ] {
            let action_rule = rule(action);
            assert_eq!(action_rule.level, Level::Project, "{}", action.as_str());
            assert_eq!(action_rule.roles, RoleSet::ADMIN, "{}", action.as_str());
            assert!(action_rule.workspace_admin_bypass, "{}", action.as_str());
            assert!(!action_rule.creator_bypass, "{}", action.as_str());
            let expected_archived = if action == Action::SchedulerRunNow {
                ArchivedRule::Refuse
            } else {
                ArchivedRule::Allow
            };
            assert_eq!(
                action_rule.archived,
                expected_archived,
                "{}",
                action.as_str()
            );
        }

        // A workspace admin holding a project Guest membership passes the
        // project Admin exception on binding writes (DR-117); a plain
        // project Member does not.
        let guest_admin = facts_with(&[Role::Guest], &[Role::Admin]);
        assert_eq!(
            decide_project_basis(rule(Action::SchedulerBindingPatch), &guest_admin, None).unwrap(),
            GrantBasis::WorkspaceAdmin
        );
        let member = facts_with(&[Role::Member], &[Role::Member]);
        assert_eq!(
            decide_project_basis(rule(Action::SchedulerBindingPatch), &member, None).unwrap_err(),
            OpError::Forbidden(ForbidReason::RoleTooLow)
        );
        let outsider = facts_with(&[], &[]);
        assert_eq!(
            decide_project_basis(rule(Action::SchedulerBindingPatch), &outsider, None).unwrap_err(),
            OpError::Forbidden(ForbidReason::NotMember)
        );
    }

    #[test]
    fn i09_rules_follow_converged_frontend_decisions() {
        // Every relation, workpad, PR-link and code-review-link action is
        // project-scoped, refuses archived projects (both frontends and MCP
        // answer project_archived after the permission gate), requires an
        // active user and has no creator or workspace-admin exception
        // (project.py ProjectEntityPermission only).
        let reads = [
            Action::CodeReviewLinkList,
            Action::PrLinkList,
            Action::RelationList,
            Action::WorkpadGet,
        ];
        let writes = [
            Action::CodeReviewLinkCreate,
            Action::CodeReviewLinkDelete,
            Action::PrLinkAttach,
            Action::PrLinkDetach,
            Action::RelationAdd,
            Action::RelationRemove,
            Action::WorkpadUpdate,
        ];
        for action in reads.iter().chain(writes.iter()).copied() {
            let action_rule = rule(action);
            assert_eq!(action_rule.level, Level::Project, "{}", action.as_str());
            assert_eq!(
                action_rule.archived,
                ArchivedRule::Refuse,
                "{}",
                action.as_str()
            );
            assert!(action_rule.require_active_user, "{}", action.as_str());
            assert!(!action_rule.owner_only, "{}", action.as_str());
            assert!(!action_rule.creator_bypass, "{}", action.as_str());
            assert!(!action_rule.workspace_admin_bypass, "{}", action.as_str());
            assert!(action_rule.settings.is_empty(), "{}", action.as_str());
            assert!(
                action_rule.role_only_fields.is_empty(),
                "{}",
                action.as_str()
            );
            assert!(action_rule.custom.is_none(), "{}", action.as_str());
        }
        // Reads admit all three project roles; writes only Admin/Member.
        for action in reads {
            assert_eq!(rule(action).roles, RoleSet::ALL, "{}", action.as_str());
            let guest = facts_with(&[Role::Guest], &[Role::Member]);
            assert_eq!(
                decide_project_basis(rule(action), &guest, None).unwrap(),
                GrantBasis::Role,
                "{}",
                action.as_str()
            );
        }
        for action in writes {
            let action_rule = rule(action);
            assert_eq!(
                action_rule.roles,
                RoleSet::ADMIN_MEMBER,
                "{}",
                action.as_str()
            );
            // Guest and non-member are refused at the gate; archived is
            // checked only after the gate.
            let guest = facts_with(&[Role::Guest], &[Role::Member]);
            assert_eq!(
                decide_project_basis(action_rule, &guest, None).unwrap_err(),
                OpError::Forbidden(ForbidReason::RoleTooLow),
                "{}",
                action.as_str()
            );
            let outsider = facts_with(&[], &[]);
            assert_eq!(
                decide_project_basis(action_rule, &outsider, None).unwrap_err(),
                OpError::Forbidden(ForbidReason::NotMember),
                "{}",
                action.as_str()
            );
            // No workspace-admin exception: a workspace admin holding only a
            // project Guest membership is still refused, while a workspace
            // admin with project Member passes on the role itself.
            let guest_admin = facts_with(&[Role::Guest], &[Role::Admin]);
            assert_eq!(
                decide_project_basis(action_rule, &guest_admin, None).unwrap_err(),
                OpError::Forbidden(ForbidReason::RoleTooLow),
                "{}",
                action.as_str()
            );
            let member = facts_with(&[Role::Member], &[Role::Member]);
            assert_eq!(
                decide_project_basis(action_rule, &member, None).unwrap(),
                GrantBasis::Role,
                "{}",
                action.as_str()
            );
            // Archived project is refused after the gate.
            let mut archived = facts_with(&[Role::Member], &[Role::Member]);
            archived.project_archived_at = Some(Utc::now());
            assert!(
                matches!(
                    check_archived(action_rule, &archived),
                    Err(OpError::ProjectArchived(_))
                ),
                "{}",
                action.as_str()
            );
        }
        // Creator exception does not admit any of these actions.
        let mut creator = facts_with(&[], &[Role::Member]);
        creator.creator = true;
        for action in reads.iter().chain(writes.iter()).copied() {
            assert!(matches!(
                decide_project_basis(rule(action), &creator, None),
                Err(OpError::Forbidden(_))
            ));
        }
    }

    #[test]
    fn i13_rules_follow_converged_frontend_decisions() {
        // Workspace project list and create: active Admin/Member (list also
        // Guest), no workspace-admin bypass field, active user required.
        for action in [Action::ProjectCreate, Action::ProjectList] {
            let action_rule = rule(action);
            assert_eq!(action_rule.level, Level::Workspace, "{}", action.as_str());
            assert!(action_rule.require_active_user, "{}", action.as_str());
            assert!(!action_rule.creator_bypass, "{}", action.as_str());
            assert!(action_rule.custom.is_none(), "{}", action.as_str());
        }
        assert_eq!(rule(Action::ProjectCreate).roles, RoleSet::ADMIN_MEMBER);
        assert_eq!(rule(Action::ProjectList).roles, RoleSet::ALL);
        assert_eq!(rule(Action::ProjectCreate).archived, ArchivedRule::Allow);
        assert_eq!(rule(Action::ProjectList).archived, ArchivedRule::Allow);
        for action in [Action::ProjectCreate, Action::ProjectList] {
            for role in [Role::Admin, Role::Member] {
                let facts = facts_with(&[], &[role]);
                assert_eq!(
                    decide_project_basis(rule(action), &facts, None).unwrap(),
                    GrantBasis::Role,
                    "{} {role:?}",
                    action.as_str()
                );
            }
            let outsider = facts_with(&[], &[]);
            assert_eq!(
                decide_project_basis(rule(action), &outsider, None).unwrap_err(),
                OpError::Forbidden(ForbidReason::NotMember),
                "{}",
                action.as_str()
            );
        }
        let workspace_guest = facts_with(&[], &[Role::Guest]);
        assert_eq!(
            decide_project_basis(rule(Action::ProjectList), &workspace_guest, None).unwrap(),
            GrantBasis::Role
        );
        assert_eq!(
            decide_project_basis(rule(Action::ProjectCreate), &workspace_guest, None).unwrap_err(),
            OpError::Forbidden(ForbidReason::RoleTooLow)
        );

        // Project update/delete converge the web inline check: project Admin
        // or workspace Admin, no project row needed for a workspace Admin;
        // archived project allowed (the update operation keeps its 400).
        for action in [Action::ProjectUpdate, Action::ProjectDelete] {
            let action_rule = rule(action);
            assert_eq!(action_rule.level, Level::SignedIn, "{}", action.as_str());
            assert_eq!(action_rule.roles, RoleSet::NONE, "{}", action.as_str());
            assert_eq!(action_rule.archived, ArchivedRule::Allow);
            assert_eq!(
                action_rule.custom.map(|check| check.name),
                Some("project_admin_or_workspace_admin")
            );
            let project_admin = facts_with(&[Role::Admin], &[Role::Member]);
            assert_eq!(
                decide_project_basis(action_rule, &project_admin, None).unwrap(),
                GrantBasis::Role
            );
            let workspace_admin_no_row = facts_with(&[], &[Role::Admin]);
            assert_eq!(
                decide_project_basis(action_rule, &workspace_admin_no_row, None).unwrap(),
                GrantBasis::Role
            );
            for denied in [
                facts_with(&[Role::Member], &[Role::Member]),
                facts_with(&[Role::Guest], &[Role::Member]),
                facts_with(&[], &[Role::Member]),
                facts_with(&[Role::Member], &[Role::Guest]),
            ] {
                assert!(
                    matches!(
                        decide_project_basis(action_rule, &denied, None),
                        Err(OpError::Forbidden(_))
                    ),
                    "{}",
                    action.as_str()
                );
            }
            let mut archived_admin = facts_with(&[Role::Admin], &[Role::Member]);
            archived_admin.project_archived_at = Some(Utc::now());
            assert!(check_archived(action_rule, &archived_admin).is_ok());
        }

        // Project member reads and writes: web project-scoped gate with the
        // workspace-admin bypass (requires a project row); the v1 BUG-7
        // workspace-wide read scope (PB-1800) is not carried into the rule.
        for action in [
            Action::ProjectMemberList,
            Action::ProjectMemberGet,
            Action::ProjectMemberAdd,
            Action::ProjectMemberUpdate,
            Action::ProjectMemberRemove,
        ] {
            let action_rule = rule(action);
            assert_eq!(action_rule.level, Level::Project, "{}", action.as_str());
            assert!(action_rule.workspace_admin_bypass, "{}", action.as_str());
            assert_eq!(action_rule.archived, ArchivedRule::Allow);
            assert!(action_rule.require_active_user);
            assert!(!action_rule.creator_bypass);
            assert!(action_rule.custom.is_none());
            assert!(action_rule.settings.is_empty());
        }
        for action in [Action::ProjectMemberList, Action::ProjectMemberGet] {
            assert_eq!(rule(action).roles, RoleSet::ALL, "{}", action.as_str());
            let guest = facts_with(&[Role::Guest], &[Role::Member]);
            assert_eq!(
                decide_project_basis(rule(action), &guest, None).unwrap(),
                GrantBasis::Role
            );
            // A workspace Admin holding a project Guest row passes on the
            // project role itself; ALL already admits every project role.
            let guest_admin = facts_with(&[Role::Guest], &[Role::Admin]);
            assert_eq!(
                decide_project_basis(rule(action), &guest_admin, None).unwrap(),
                GrantBasis::Role
            );
            let admin_no_row = facts_with(&[], &[Role::Admin]);
            assert_eq!(
                decide_project_basis(rule(action), &admin_no_row, None).unwrap_err(),
                OpError::Forbidden(ForbidReason::NotMember)
            );
        }
        for action in [
            Action::ProjectMemberAdd,
            Action::ProjectMemberUpdate,
            Action::ProjectMemberRemove,
        ] {
            assert_eq!(rule(action).roles, RoleSet::ADMIN, "{}", action.as_str());
            let member = facts_with(&[Role::Member], &[Role::Member]);
            assert_eq!(
                decide_project_basis(rule(action), &member, None).unwrap_err(),
                OpError::Forbidden(ForbidReason::RoleTooLow)
            );
            let guest = facts_with(&[Role::Guest], &[Role::Member]);
            assert_eq!(
                decide_project_basis(rule(action), &guest, None).unwrap_err(),
                OpError::Forbidden(ForbidReason::RoleTooLow)
            );
            let guest_admin = facts_with(&[Role::Guest], &[Role::Admin]);
            assert_eq!(
                decide_project_basis(rule(action), &guest_admin, None).unwrap(),
                GrantBasis::WorkspaceAdmin
            );
            let admin_no_row = facts_with(&[], &[Role::Admin]);
            assert_eq!(
                decide_project_basis(rule(action), &admin_no_row, None).unwrap_err(),
                OpError::Forbidden(ForbidReason::NotMember)
            );
        }

        // State reads: every project role; state.get has no workspace-admin
        // bypass (the web read joins an active project membership), state.list
        // carries it. Archived projects are filtered by the loader, so both
        // rules allow archived.
        let state_get = rule(Action::StateGet);
        assert_eq!(state_get.level, Level::Project);
        assert_eq!(state_get.roles, RoleSet::ALL);
        assert!(!state_get.workspace_admin_bypass);
        assert_eq!(state_get.archived, ArchivedRule::Allow);
        let state_list = rule(Action::StateList);
        assert_eq!(state_list.level, Level::Project);
        assert_eq!(state_list.roles, RoleSet::ALL);
        assert!(state_list.workspace_admin_bypass);
        assert_eq!(state_list.archived, ArchivedRule::Allow);
        let guest = facts_with(&[Role::Guest], &[Role::Member]);
        assert_eq!(
            decide_project_basis(state_get, &guest, None).unwrap(),
            GrantBasis::Role
        );
        assert_eq!(
            decide_project_basis(state_list, &guest, None).unwrap(),
            GrantBasis::Role
        );
        let guest_admin = facts_with(&[Role::Guest], &[Role::Admin]);
        assert_eq!(
            decide_project_basis(state_get, &guest_admin, None).unwrap(),
            GrantBasis::Role
        );
        assert_eq!(
            decide_project_basis(state_list, &guest_admin, None).unwrap(),
            GrantBasis::Role
        );
        let admin_no_row = facts_with(&[], &[Role::Admin]);
        assert_eq!(
            decide_project_basis(state_get, &admin_no_row, None).unwrap_err(),
            OpError::Forbidden(ForbidReason::NotMember)
        );
        assert_eq!(
            decide_project_basis(state_list, &admin_no_row, None).unwrap_err(),
            OpError::Forbidden(ForbidReason::NotMember)
        );

        // State writes: project Admin/Member with the workspace-admin bypass
        // plus can_mutate_states; a Member needs members_can_edit_states
        // unless a workspace Admin; archived projects are allowed (the
        // writes skip the archived guard).
        for action in [
            Action::StateCreate,
            Action::StateUpdate,
            Action::StateDelete,
        ] {
            let action_rule = rule(action);
            assert_eq!(action_rule.level, Level::Project, "{}", action.as_str());
            assert_eq!(
                action_rule.roles,
                RoleSet::ADMIN_MEMBER,
                "{}",
                action.as_str()
            );
            assert!(action_rule.workspace_admin_bypass, "{}", action.as_str());
            assert_eq!(action_rule.archived, ArchivedRule::Allow);
            assert_eq!(action_rule.settings, SETTINGS_MEMBERS_CAN_EDIT_STATES);
            assert_eq!(
                action_rule.custom.map(|check| check.name),
                Some("can_mutate_states")
            );

            let admin = facts_with(&[Role::Admin], &[Role::Member]);
            assert_eq!(
                decide_project_basis(action_rule, &admin, None).unwrap(),
                GrantBasis::Role
            );
            let mut member = facts_with(&[Role::Member], &[Role::Member]);
            assert_eq!(
                decide_project_basis(action_rule, &member, None).unwrap_err(),
                OpError::Forbidden(ForbidReason::Custom("can_mutate_states"))
            );
            member.members_can_edit_states = true;
            assert_eq!(
                decide_project_basis(action_rule, &member, None).unwrap(),
                GrantBasis::Role
            );
            let mut member_ws_admin = facts_with(&[Role::Member], &[Role::Admin]);
            assert_eq!(
                decide_project_basis(action_rule, &member_ws_admin, None).unwrap(),
                GrantBasis::Role
            );
            member_ws_admin.members_can_edit_states = true;
            assert_eq!(
                decide_project_basis(action_rule, &member_ws_admin, None).unwrap(),
                GrantBasis::Role
            );
            let guest_admin = facts_with(&[Role::Guest], &[Role::Admin]);
            assert_eq!(
                decide_project_basis(action_rule, &guest_admin, None).unwrap(),
                GrantBasis::WorkspaceAdmin
            );
            let guest = facts_with(&[Role::Guest], &[Role::Member]);
            assert_eq!(
                decide_project_basis(action_rule, &guest, None).unwrap_err(),
                OpError::Forbidden(ForbidReason::RoleTooLow)
            );
            let admin_no_row = facts_with(&[], &[Role::Admin]);
            assert_eq!(
                decide_project_basis(action_rule, &admin_no_row, None).unwrap_err(),
                OpError::Forbidden(ForbidReason::NotMember)
            );
            let mut archived_admin = facts_with(&[Role::Admin], &[Role::Member]);
            archived_admin.project_archived_at = Some(Utc::now());
            assert!(check_archived(action_rule, &archived_admin).is_ok());
        }

        // Deactivated user is refused everywhere.
        for action in [
            Action::ProjectCreate,
            Action::ProjectList,
            Action::ProjectUpdate,
            Action::ProjectDelete,
            Action::ProjectMemberList,
            Action::ProjectMemberGet,
            Action::ProjectMemberAdd,
            Action::ProjectMemberUpdate,
            Action::ProjectMemberRemove,
            Action::StateList,
            Action::StateGet,
            Action::StateCreate,
            Action::StateUpdate,
            Action::StateDelete,
        ] {
            let mut inactive = facts_with(&[Role::Admin], &[Role::Admin]);
            inactive.user_active = false;
            assert_eq!(
                decide_project_basis(rule(action), &inactive, None).unwrap_err(),
                OpError::Unauthenticated,
                "{}",
                action.as_str()
            );
        }
    }

    #[test]
    fn matrix_matches_generated_doc() {
        let rendered = render_matrix();
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../docs/operations/authz-matrix.md"
        );
        if std::env::var_os("UPDATE_AUTHZ_MATRIX").is_some() {
            std::fs::write(path, &rendered).expect("write authz-matrix.md");
        }
        let on_disk = std::fs::read_to_string(path).expect("authz-matrix.md exists");
        assert_eq!(rendered, on_disk);
        for action in Action::ALL {
            assert!(rendered.contains(action.as_str()), "{}", action.as_str());
        }
        assert!(rendered.contains("## Before: frontend gates (transcribed)"));
        assert!(rendered.contains("## After: one rule per action"));
        assert!(rendered.contains("## After: action × role × bypass"));
    }
}

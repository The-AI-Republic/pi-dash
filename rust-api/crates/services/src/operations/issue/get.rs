//! The shared "get an issue" operation, used by every frontend's issue
//! read (web retrieve and identifier routes, v1 detail and by-identifier,
//! and the MCP tool).
//!
//! Authorization runs through [`Action::IssueGet`] so the permission
//! decision, the creator exception, the archived-project refusal and the
//! guest scope are shared. The frontend's visibility scope is a typed
//! option ([`IssueScope`]): web reads the live manager scope, the JSON API
//! reads `issue_objects` (DR-75 keeps the opposite answers explicit through
//! this named option).
//!
//! The operation returns loaded entities plus the grant; it never renders
//! a response body or knows wire field names. Frontend read helpers below
//! load the presentation inputs (detail reads, identifier flags, expanded
//! relations, v1 render data) and enqueue the recent-visit job.

use serde_json::Value;
use uuid::Uuid;

use crate::operations::actor::Actor;
use crate::operations::authz::{authorize_project, Action, ProjectGrant, ProjectRef};
use crate::operations::deps::Deps;
use crate::operations::error::{Entity, OpError};
use crate::read::{
    find_project_by_identifier, issue_is_intake, issue_synced, issue_type_is_epic, load_issue,
    load_issue_by_sequence_rows, ActiveRunOptions, DecodedIssue, ExpandAnchor, IdentifierMatch,
    IssueRenderData, IssueScope, LoadedIssue, RenderRequest, WebIssueReads,
};

/// Proof that the actor may read this issue, with the loaded issue.
///
/// Carries the authorizing actor and grant so a frontend never makes a
/// second permission check.
pub struct GetGrant {
    authz: ProjectGrant,
    issue: LoadedIssue,
    scope: IssueScope,
}

impl GetGrant {
    /// The loaded issue, for rendering only.
    pub fn issue(&self) -> &LoadedIssue {
        &self.issue
    }

    /// The project grant the read authorization produced.
    pub fn authz(&self) -> &ProjectGrant {
        &self.authz
    }

    /// The visibility scope the lookup used.
    pub fn scope(&self) -> IssueScope {
        self.scope
    }
}

/// Authorize an issue read by its project reference and issue id, then load
/// the issue under `scope`.
///
/// Order: authorization (active user, membership/creator decision,
/// archived-project refusal), then the issue lookup (`NotFound(Issue)` when
/// no row matches the scope), then the guest scope check on the loaded
/// row's creator.
pub async fn by_id(
    deps: &Deps,
    actor: &Actor,
    project: ProjectRef<'_>,
    issue_id: Uuid,
    scope: IssueScope,
) -> Result<GetGrant, OpError> {
    let authz = authorize_project(deps, actor, Action::IssueGet, project, Some(issue_id)).await?;
    let issue = load_issue(
        deps.pool(),
        authz.workspace_slug(),
        authz.project_id(),
        issue_id,
        scope,
        true,
        Some(actor.user_id),
    )
    .await
    .map_err(|_| OpError::Internal)?
    .ok_or(OpError::NotFound(Entity::Issue))?;
    authz.check_guest_scope(issue.model.created_by_id)?;
    Ok(GetGrant {
        authz,
        issue,
        scope,
    })
}

/// How a by-identifier lookup treats several issues with the same sequence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DuplicateSequence {
    /// Take the newest row (the web identifier route's `LIMIT 1`).
    First,
    /// Several rows are an internal error (the v1 route's `.get()`
    /// `MultipleObjectsReturned`).
    Refuse,
}

/// Authorize an issue read by project identifier and issue sequence number,
/// then load the issue under `scope`.
///
/// The project is resolved first (live project rows in the workspace slug,
/// exact or case-insensitive per `match_mode`); a miss is
/// `NotFound(Project)`. The issue is then loaded by sequence (`None`
/// sequence, or no matching row, is `NotFound(Issue)` after the
/// authorization decision runs with no creator probe). The creator exception
/// uses the loaded issue's id, and the guest scope check runs on the loaded
/// row's creator.
#[allow(clippy::too_many_arguments)]
pub async fn by_identifier(
    deps: &Deps,
    actor: &Actor,
    workspace_slug: &str,
    project_identifier: &str,
    sequence: Option<i64>,
    scope: IssueScope,
    match_mode: IdentifierMatch,
    duplicates: DuplicateSequence,
) -> Result<GetGrant, OpError> {
    let project_id =
        find_project_by_identifier(deps.pool(), workspace_slug, project_identifier, match_mode)
            .await
            .map_err(|_| OpError::Internal)?
            .ok_or(OpError::NotFound(Entity::Project))?;
    let loaded = match sequence {
        Some(sequence) => {
            let rows = load_issue_by_sequence_rows(
                deps.pool(),
                workspace_slug,
                project_id,
                sequence,
                scope,
                true,
                Some(actor.user_id),
            )
            .await
            .map_err(|_| OpError::Internal)?;
            match rows.len() {
                0 => None,
                1 => rows.into_iter().next(),
                _ if duplicates == DuplicateSequence::First => rows.into_iter().next(),
                _ => return Err(OpError::Internal),
            }
        }
        None => None,
    };
    let authz = authorize_project(
        deps,
        actor,
        Action::IssueGet,
        ProjectRef::by_id(workspace_slug, project_id),
        loaded.as_ref().map(|issue| issue.model.id),
    )
    .await?;
    let issue = loaded.ok_or(OpError::NotFound(Entity::Issue))?;
    authz.check_guest_scope(issue.model.created_by_id)?;
    Ok(GetGrant {
        authz,
        issue,
        scope,
    })
}

/// Load the web detail reads (ticker, clock policy, runs, blockers, sync
/// flag, epic flag, assigned runner) for one authorized issue.
pub async fn web_detail_reads(deps: &Deps, issue: &LoadedIssue) -> Result<WebIssueReads, OpError> {
    crate::read::load_web_issue_reads(deps.pool(), issue)
        .await
        .map_err(|_| OpError::Internal)
}

/// The web identifier render flags.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WebIdentifierFlags {
    pub is_intake: bool,
    pub is_epic: bool,
    pub is_synced: bool,
}

/// Whether the issue has a pending or snoozed intake row (the identifier
/// `is_intake` flag; the full identifier route renders it directly).
pub async fn web_issue_is_intake(deps: &Deps, issue: &LoadedIssue) -> Result<bool, OpError> {
    issue_is_intake(
        deps.pool(),
        &issue.refs.workspace_slug,
        issue.model.project_id,
        issue.model.id,
    )
    .await
    .map_err(|_| OpError::Internal)
}

/// Load the `is_intake` / `is_epic` / `is_synced` flags of the web
/// identifier lite route (coalesced `is_epic`: a missing type row reads as
/// `false`).
pub async fn web_identifier_flags(
    deps: &Deps,
    issue: &LoadedIssue,
) -> Result<WebIdentifierFlags, OpError> {
    let pool = deps.pool();
    let is_intake = web_issue_is_intake(deps, issue).await?;
    let is_epic = match issue.model.type_id {
        Some(type_id) => issue_type_is_epic(pool, type_id)
            .await
            .map_err(|_| OpError::Internal)?
            .unwrap_or(false),
        None => false,
    };
    let is_synced = issue_synced(pool, issue.model.id, issue.model.external_source.as_deref())
        .await
        .map_err(|_| OpError::Internal)?;
    Ok(WebIdentifierFlags {
        is_intake,
        is_epic,
        is_synced,
    })
}

/// Load the nested `?expand=` values for the web retrieve route.
pub async fn web_detail_expand(
    deps: &Deps,
    issue: &LoadedIssue,
    timezone: &chrono_tz::Tz,
    expands: &[String],
) -> Result<Vec<(String, Value)>, OpError> {
    let anchor = ExpandAnchor {
        issue_id: issue.model.id,
        workspace_id: issue.model.workspace_id,
        project_id: issue.model.project_id,
        created_by_id: issue.model.created_by_id,
        updated_by_id: issue.model.updated_by_id,
        state_id: issue.model.state_id,
        parent_id: issue.model.parent_id,
        estimate_point_id: issue.model.estimate_point_id,
    };
    crate::read::load_dynamic_expand(
        deps.pool(),
        &anchor,
        timezone,
        crate::read::DETAIL_EXPAND_FIELDS,
        expands,
    )
    .await
    .map_err(|_| OpError::Internal)
}

/// The v1 issue view inputs: the decoded row and the loaded render data.
pub struct V1IssueView {
    pub decoded: DecodedIssue,
    pub data: IssueRenderData,
}

/// Load the v1 render data for one authorized issue.
pub async fn v1_render_data(
    deps: &Deps,
    issue: &LoadedIssue,
    tz: &chrono_tz::Tz,
    request: &RenderRequest<'_>,
    run: ActiveRunOptions,
) -> Result<V1IssueView, OpError> {
    let decoded = DecodedIssue::from_loaded(issue, tz);
    let data = crate::read::load_issue_render_data(deps.pool(), &decoded, tz, request, run)
        .await
        .map_err(|_| OpError::Internal)?;
    Ok(V1IssueView { decoded, data })
}

/// Record the recent-visit job for the web read routes.
///
/// The enqueue is best-effort, matching the old handlers: the job hook is
/// invoked after the issue was authorized and loaded.
pub async fn enqueue_recent_visit(
    deps: &Deps,
    workspace_slug: &str,
    issue_id: Uuid,
    user_id: Uuid,
    project_id: Uuid,
) {
    let mut kwargs = serde_json::Map::new();
    kwargs.insert("slug".to_owned(), Value::String(workspace_slug.to_owned()));
    kwargs.insert("entity_name".to_owned(), Value::String("issue".to_owned()));
    kwargs.insert(
        "entity_identifier".to_owned(),
        Value::String(issue_id.to_string()),
    );
    kwargs.insert("user_id".to_owned(), Value::String(user_id.to_string()));
    kwargs.insert(
        "project_id".to_owned(),
        Value::String(project_id.to_string()),
    );
    deps.enqueue()
        .enqueue_task(
            crate::domain::activity::RECENT_VISITED_TASK,
            Vec::new(),
            kwargs,
        )
        .await;
}

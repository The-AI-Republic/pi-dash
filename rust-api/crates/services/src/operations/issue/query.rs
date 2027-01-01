//! Typed input for the shared issue-list operation.
//!
//! Each frontend's query adapter parses its wire parameters into these
//! types; the operation compiles ordering, paging and the read scope. No
//! HTTP status or wire shape names live here.

use uuid::Uuid;

use crate::read::issue_list_engine::{FilterLayers, IssueListFilters};

/// A typed issue-list request.
#[derive(Debug, Clone)]
pub struct IssueListQuery {
    /// Compiled filter layers (rich tree, legacy predicates, updated bound).
    pub filters: IssueListFilters,
    /// The requested ordering key (already validated by the frontend's
    /// order adapter).
    pub order_by: String,
    /// Grouping keys, when the caller groups the list.
    pub group_by: Option<String>,
    /// Sub-grouping key, when present.
    pub sub_group_by: Option<String>,
    /// Requested page size (already range-validated by the adapter).
    pub per_page: i64,
    /// The raw cursor token, parsed by the operation's paging kernel.
    pub cursor: Option<String>,
    /// Restrict to these issue ids (`issues/list/`).
    pub issue_ids: Option<Vec<Uuid>>,
    /// Include the issue description in the rows (v2 list).
    pub description: bool,
    /// Requested expansion names, parsed by the frontend adapter.
    pub expand: Option<Vec<String>>,
    /// Work-item list filter tokens (v1 list), parsed by its adapter.
    pub work_item_filters: Option<WorkItemListFilters>,
    /// External-id early lookup (`(external_id, external_source)`), when
    /// both are present on the v1 list.
    pub external_lookup: Option<(String, String)>,
}

/// Typed filter tokens for the v1 work-item list (`views/issue.py`'s
/// legacy filter compiler input).
#[derive(Debug, Clone, Default)]
pub struct WorkItemListFilters {
    pub state: Option<String>,
    pub state_group: Option<String>,
    pub parent: Option<String>,
    pub labels: Option<String>,
    pub priority: Option<String>,
    pub assignees: Option<String>,
}

/// What the frontend asks the list loader to include.
///
/// The variants name the read shape a frontend needs, not a wire
/// rendering: the operation returns loaded rows and paging data and the
/// frontend's renderer shapes the body.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IssueListInclude {
    /// Project issue list (grouped or flat); `epic_only` is the epics
    /// collection's boundary.
    Main { epic_only: bool },
    /// `issues-detail/` rows: detail permission scope and detail annotations.
    Detail,
    /// `issues/list/` `.values()` rows (unpaginated).
    FlatValues,
    /// `issues/list/` serializer rows (unpaginated, rich filter only).
    FlatSerializer,
    /// `v2/issues/` cursor page over `updated_at`.
    V2,
    /// Workspace-wide view list across every readable project.
    Workspace,
    /// v1 work-item list.
    V1,
    /// Decoded issue rows ordered plainly, project- or workspace-scoped.
    Decoded,
}

/// The read scope a list uses.
pub use crate::operations::authz::IssueListScope;

/// Which filter layers a shape applies.
pub fn layers_for(include: IssueListInclude) -> FilterLayers {
    match include {
        IssueListInclude::Main { .. } => FilterLayers::FULL,
        // The detail path enforces the guest rule through its permission
        // scope expression, so the flat `created_by` predicate is not
        // repeated.
        IssueListInclude::Detail => FilterLayers::NO_GUEST,
        // DR-73: the guest read scope applies to every list frontend,
        // including the web `issues/list/?issues=` branch (both shapes).
        IssueListInclude::FlatValues => FilterLayers::FULL,
        IssueListInclude::FlatSerializer => FilterLayers {
            rich: true,
            legacy: false,
            guest_scope: true,
        },
        IssueListInclude::V2 => FilterLayers::V2,
        IssueListInclude::Workspace | IssueListInclude::V1 => FilterLayers::FULL,
        IssueListInclude::Decoded => FilterLayers::FULL,
    }
}

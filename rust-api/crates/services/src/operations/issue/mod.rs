//! Typed issue operations.
//!
//! The shared update pilot starts with the typed change the frontends'
//! wire adapters build. Operations take [`change::IssueChange`], never a
//! JSON body or a wire field name.

pub mod change;
pub mod delete;
pub mod get;
pub mod list;
pub mod query;
pub mod sql;
pub mod update;
pub mod validate;

pub use crate::read::issue_list_engine::IssueListFilters;
pub use change::{
    Description, IssueChange, Patch, Priority, RefCheck, RefTarget, SequenceId, WireBody, WireNames,
};
pub use delete::{DeleteActivity, DeleteGrant, DeleteOptions};
pub use get::{
    by_id, by_identifier, enqueue_recent_visit, web_detail_expand, web_detail_reads,
    web_identifier_flags, web_issue_is_intake, DuplicateSequence, GetGrant, V1IssueView,
    WebIdentifierFlags,
};
pub use list::{
    authorize_scope, list, list_with_auth, IssueDecodedPage, IssueListAuth, IssueListError,
    IssueListPage, IssueV1Page, IssueWorkspacePage,
};
pub use query::{IssueListInclude, IssueListQuery, IssueListScope, WorkItemListFilters};

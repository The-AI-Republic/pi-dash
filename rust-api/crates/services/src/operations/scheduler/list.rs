//! The shared "list schedulers" operation: the web workspace list and the
//! v1 workspace scheduler list.
//!
//! Authorization runs through [`Action::SchedulerList`] on the workspace
//! (`authorize_workspace_list`): any active workspace member, with the
//! `SCHEDULER_ENABLED` kill switch checked in the same step so a malformed
//! query never replaces a permission or disabled answer. `list_workspace`
//! takes the grant, applies paging and the workspace-list visibility rule
//! (live bindings on non-archived projects where the caller holds an active
//! project membership), calls the read loaders and returns loaded rows plus
//! paging data — never a rendered body or a wire field name.

use std::collections::HashMap;

use uuid::Uuid;

use crate::operations::actor::Actor;
use crate::operations::authz::{authorize_workspace, Action, WorkspaceGrant, WorkspaceRef};
use crate::operations::deps::Deps;
use crate::operations::error::OpError;
use crate::paginator::{offset_window, Cursor, PageError};
use crate::read::scheduler::{
    load_visible_workspace_bindings, load_workspace_lite, load_workspace_schedulers, BindingRow,
    SchedulerRow, WorkspaceLiteRow,
};

/// A failure while loading a scheduler list.
#[derive(Debug)]
pub enum SchedulerListError {
    /// Authorization refusal from the authorize step.
    Auth(OpError),
    /// The action's feature flag is switched off on this instance.
    Disabled,
    /// A paging parameter was rejected (`BadPaginationError` detail).
    BadDetail(String),
    /// Generic backend failure.
    ServerError,
}

impl From<OpError> for SchedulerListError {
    fn from(error: OpError) -> Self {
        SchedulerListError::Auth(error)
    }
}

impl From<crate::read::Error> for SchedulerListError {
    fn from(_: crate::read::Error) -> Self {
        SchedulerListError::ServerError
    }
}

fn page_error(error: PageError) -> SchedulerListError {
    use PageError as E;
    match error {
        E::InvalidCursor
        | E::InvalidPerPage
        | E::PerPageTooLarge(_)
        | E::OffsetTooLarge
        | E::NegativeOffset => SchedulerListError::BadDetail(error.detail()),
        E::NegativeSlice | E::ZeroLimit | E::NonFiniteCursor | E::MissingOrderKey => {
            SchedulerListError::ServerError
        }
    }
}

/// The paging a caller asks for: every row (web) or one cursor window
/// (v1).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ListWindow {
    /// No paging: return every live scheduler of the workspace.
    All,
    /// One `OffsetPaginator` window over the full ordered list.
    Offset { per_page: i64, cursor: Cursor },
}

/// The joins and annotations a frontend renders for this list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ListInclude {
    /// Load the caller-visible workspace bindings for the returned page.
    pub bindings: bool,
    /// Load the workspace name/slug for the v1 `expand=workspace` value.
    pub workspace_lite: bool,
}

impl ListInclude {
    /// Web renders `active_binding_count` from the visible bindings only.
    pub const WEB: Self = Self {
        bindings: true,
        workspace_lite: false,
    };
    /// v1 renders nested bindings and may expand the workspace.
    pub const V1: Self = Self {
        bindings: true,
        workspace_lite: true,
    };
}

/// The typed workspace scheduler-list query.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ListQuery {
    pub window: ListWindow,
    pub include: ListInclude,
}

impl ListQuery {
    /// The web list: every scheduler, visible binding counts only.
    pub fn web() -> Self {
        Self {
            window: ListWindow::All,
            include: ListInclude::WEB,
        }
    }
}

/// The loaded workspace scheduler page.
#[derive(Debug)]
pub struct WorkspaceListPage {
    /// The granted workspace id.
    pub workspace_id: Uuid,
    /// The schedulers in the requested window, ordered by name.
    pub rows: Vec<SchedulerRow>,
    /// Visible bindings grouped by scheduler id, newest first.
    pub bindings: HashMap<Uuid, Vec<BindingRow>>,
    /// The workspace-lite row when included.
    pub workspace_lite: Option<WorkspaceLiteRow>,
    /// Total live schedulers in the workspace before paging.
    pub total_count: i64,
    /// The requested page size (`None` for [`ListWindow::All`]).
    pub per_page: Option<i64>,
    /// The requested page offset (`0` when unpaged).
    pub offset: i128,
    /// Whether another row exists past this window.
    pub has_more: bool,
}

fn group_bindings(rows: Vec<BindingRow>) -> HashMap<Uuid, Vec<BindingRow>> {
    let mut grouped: HashMap<Uuid, Vec<BindingRow>> = HashMap::new();
    for row in rows {
        grouped.entry(row.scheduler_id).or_default().push(row);
    }
    grouped
}

/// Authorize `scheduler.list` for the workspace and check the scheduler
/// kill switch.
///
/// Callers that parse paging parameters call this first so an
/// authorization or disabled answer keeps its precedence over a malformed
/// query.
pub async fn authorize_workspace_list(
    deps: &Deps,
    actor: &Actor,
    workspace: WorkspaceRef<'_>,
) -> Result<WorkspaceGrant, SchedulerListError> {
    let grant = authorize_workspace(deps, actor, Action::SchedulerList, workspace).await?;
    if !deps.settings().scheduler_enabled {
        return Err(SchedulerListError::Disabled);
    }
    Ok(grant)
}

/// Slice the evaluated rows into the requested window: `queryset[offset:stop]`
/// over the full list, the back-slice rule for mismatched reverse cursors,
/// and `has_more` for the next cursor.
fn window_rows<'a, T>(
    rows: &'a [T],
    per_page: i64,
    cursor: &Cursor,
) -> Result<(&'a [T], bool), SchedulerListError> {
    let window = offset_window(per_page, cursor.offset, cursor.value, cursor.is_prev, None)
        .map_err(page_error)?;
    let start = (window.offset as usize).min(rows.len());
    let stop = (window.stop as usize).min(rows.len());
    let window_rows = &rows[start..stop];
    // Backwards walk with a mismatched cursor value reads nothing
    // (`results[-(limit+1):]` on the lazy queryset raises into the 500).
    if !cursor.value.equals_limit(per_page) && cursor.is_prev {
        return Err(SchedulerListError::ServerError);
    }
    let has_more = window_rows.len() as i64 > per_page;
    // `results[:limit]` over the evaluated window (negative limits already
    // errored in `offset_window`).
    let trim = usize::try_from(per_page)
        .unwrap_or(usize::MAX)
        .min(window_rows.len());
    Ok((&window_rows[..trim], has_more))
}

/// Load the granted workspace's scheduler page and its included
/// annotations.
pub async fn list_workspace(
    deps: &Deps,
    grant: &WorkspaceGrant,
    query: &ListQuery,
) -> Result<WorkspaceListPage, SchedulerListError> {
    let workspace_id = grant
        .workspace_id()
        .ok_or(SchedulerListError::ServerError)?;
    let all_rows = load_workspace_schedulers(deps.pool(), workspace_id).await?;
    let total_count = all_rows.len() as i64;
    let (rows, has_more, per_page, offset) = match query.window {
        ListWindow::All => (all_rows, false, None, 0),
        ListWindow::Offset { per_page, cursor } => {
            let (page, has_more) = window_rows(&all_rows, per_page, &cursor)?;
            (page.to_vec(), has_more, Some(per_page), cursor.offset)
        }
    };
    let scheduler_ids: Vec<Uuid> = rows.iter().map(|row| row.id).collect();
    let bindings = if query.include.bindings {
        let loaded =
            load_visible_workspace_bindings(deps.pool(), &scheduler_ids, grant.actor_id()).await?;
        group_bindings(loaded)
    } else {
        HashMap::new()
    };
    let workspace_lite = if query.include.workspace_lite {
        Some(
            load_workspace_lite(deps.pool(), workspace_id)
                .await?
                .ok_or(SchedulerListError::ServerError)?,
        )
    } else {
        None
    };
    Ok(WorkspaceListPage {
        workspace_id,
        rows,
        bindings,
        workspace_lite,
        total_count,
        per_page,
        offset,
        has_more,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paginator::CursorValue;

    fn rows(n: i64) -> Vec<i64> {
        (0..n).collect()
    }

    fn cursor(per_page: i64, page: i128, is_prev: bool) -> Cursor {
        Cursor::new(CursorValue::Int(per_page), page, is_prev, false)
    }

    #[test]
    fn first_page_returns_limit_rows_and_more_flag() {
        let all = rows(5);
        let (page, has_more) = window_rows(&all, 2, &cursor(2, 0, false)).unwrap();
        assert_eq!(page, &[0, 1]);
        assert!(has_more);
    }

    #[test]
    fn last_page_sets_no_more_and_clamps_to_list() {
        let all = rows(5);
        let (page, has_more) = window_rows(&all, 2, &cursor(2, 2, false)).unwrap();
        assert_eq!(page, &[4]);
        assert!(!has_more);
    }

    #[test]
    fn empty_workspace_list_returns_empty_page() {
        let all: Vec<i64> = Vec::new();
        let (page, has_more) = window_rows(&all, 1000, &cursor(1000, 0, false)).unwrap();
        assert!(page.is_empty());
        assert!(!has_more);
    }

    #[test]
    fn mismatched_prev_cursor_is_server_error() {
        let all = rows(5);
        let mismatched = Cursor::new(CursorValue::Int(3), 0, true, false);
        assert!(matches!(
            window_rows(&all, 2, &mismatched),
            Err(SchedulerListError::ServerError)
        ));
    }

    #[test]
    fn negative_per_page_is_server_error() {
        let all = rows(5);
        assert!(matches!(
            window_rows(&all, -1, &cursor(-1, 0, false)),
            Err(SchedulerListError::ServerError)
        ));
    }

    #[test]
    fn web_and_v1_includes_are_distinct() {
        assert_eq!(ListQuery::web().window, ListWindow::All);
        assert!(ListQuery::web().include.bindings);
        assert!(!ListQuery::web().include.workspace_lite);
        let v1 = std::hint::black_box(ListInclude::V1);
        assert!(v1.bindings);
        assert!(v1.workspace_lite);
    }
}

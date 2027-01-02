//! The shared "list project scheduler bindings" operation: the web flat
//! binding list and the v1/MCP project scheduler list (definitions with
//! their project bindings).
//!
//! Authorization runs through [`Action::SchedulerBindingList`] on the
//! project (`authorize_project_binding_list`), with the
//! `SCHEDULER_ENABLED` kill switch checked in the same step so a
//! malformed query never replaces a permission or disabled answer.
//! `list_bindings` takes the grant and returns frontend-neutral loaded
//! rows plus paging data — never a rendered body or a wire field name.

use std::collections::HashMap;

use uuid::Uuid;

use crate::operations::actor::Actor;
use crate::operations::authz::{authorize_project, Action, ProjectGrant, ProjectRef};
use crate::operations::deps::Deps;
use crate::paginator::{offset_window, Cursor};
use crate::read::scheduler::{
    load_project_binding_list, load_project_bindings, load_project_schedulers, load_workspace_lite,
    BindingListRow, BindingRow, SchedulerRow, WorkspaceLiteRow,
};

use super::list::{ListWindow, SchedulerListError};

/// The typed project binding-list query.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum BindingListQuery {
    /// The web binding list: every live binding of the project, newest
    /// first, rendered flat.
    Web,
    /// The v1/MCP project scheduler list: definitions installed on the
    /// project with their project bindings, paged by cursor.
    Project {
        window: ListWindow,
        include_workspace: bool,
    },
}

/// The loaded v1/MCP project scheduler-list page.
#[derive(Debug)]
pub struct ProjectBindingListPage {
    /// The granted workspace id.
    pub workspace_id: Uuid,
    /// The schedulers in the requested window, ordered by name.
    pub rows: Vec<SchedulerRow>,
    /// Project bindings grouped by scheduler id, newest first.
    pub bindings: HashMap<Uuid, Vec<BindingRow>>,
    /// The workspace-lite row when `expand=workspace` was requested.
    pub workspace_lite: Option<WorkspaceLiteRow>,
    /// Total schedulers installed on the project before paging.
    pub total_count: i64,
    /// The requested page size.
    pub per_page: Option<i64>,
    /// The requested page offset (`0` when unpaged).
    pub offset: i128,
    /// Whether another row exists past this window.
    pub has_more: bool,
}

/// The loaded project binding-list result for either frontend shape.
#[derive(Debug)]
pub enum BindingListPage {
    /// The web flat binding list, newest first.
    Web(Vec<BindingListRow>),
    /// The v1/MCP project scheduler list.
    Project(ProjectBindingListPage),
}

fn page_error(error: crate::paginator::PageError) -> SchedulerListError {
    use crate::paginator::PageError as E;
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

/// Slice evaluated rows into the requested window: `queryset[offset:stop]`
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

fn group_bindings(rows: Vec<BindingRow>) -> HashMap<Uuid, Vec<BindingRow>> {
    let mut grouped: HashMap<Uuid, Vec<BindingRow>> = HashMap::new();
    for row in rows {
        grouped.entry(row.scheduler_id).or_default().push(row);
    }
    grouped
}

/// Authorize `scheduler_binding.list` for the project and check the
/// scheduler kill switch.
///
/// Callers that parse paging parameters call this first so an
/// authorization or disabled answer keeps its precedence over a malformed
/// query.
pub async fn authorize_project_binding_list(
    deps: &Deps,
    actor: &Actor,
    project: ProjectRef<'_>,
) -> Result<ProjectGrant, SchedulerListError> {
    let grant = authorize_project(deps, actor, Action::SchedulerBindingList, project, None).await?;
    if !deps.settings().scheduler_enabled {
        return Err(SchedulerListError::Disabled);
    }
    Ok(grant)
}

/// Load the granted project's bindings or installed schedulers according
/// to the requested frontend shape.
pub async fn list_bindings(
    deps: &Deps,
    grant: &ProjectGrant,
    query: &BindingListQuery,
) -> Result<BindingListPage, SchedulerListError> {
    match query {
        BindingListQuery::Web => {
            let rows =
                load_project_binding_list(deps.pool(), grant.project_id(), grant.workspace_slug())
                    .await?;
            Ok(BindingListPage::Web(rows))
        }
        BindingListQuery::Project {
            window,
            include_workspace,
        } => {
            let all_rows =
                load_project_schedulers(deps.pool(), grant.workspace_slug(), grant.project_id())
                    .await?;
            let total_count = all_rows.len() as i64;
            let (rows, has_more, per_page, offset) = match window {
                ListWindow::All => (all_rows, false, None, 0),
                ListWindow::Offset { per_page, cursor } => {
                    let (page, has_more) = window_rows(&all_rows, *per_page, cursor)?;
                    (page.to_vec(), has_more, Some(*per_page), cursor.offset)
                }
            };
            let scheduler_ids: Vec<Uuid> = rows.iter().map(|row| row.id).collect();
            let bindings = group_bindings(
                load_project_bindings(deps.pool(), &scheduler_ids, grant.project_id()).await?,
            );
            let workspace_lite = if *include_workspace {
                Some(
                    load_workspace_lite(deps.pool(), grant.workspace_id())
                        .await?
                        .ok_or(SchedulerListError::ServerError)?,
                )
            } else {
                None
            };
            Ok(BindingListPage::Project(ProjectBindingListPage {
                workspace_id: grant.workspace_id(),
                rows,
                bindings,
                workspace_lite,
                total_count,
                per_page,
                offset,
                has_more,
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paginator::CursorValue;

    fn cursor(per_page: i64, offset: i128, is_prev: bool) -> Cursor {
        Cursor::new(CursorValue::Int(per_page), offset, is_prev, false)
    }

    #[test]
    fn first_page_returns_limit_rows_and_more_flag() {
        let all: Vec<i64> = (0..5).collect();
        let (page, has_more) = window_rows(&all, 2, &cursor(2, 0, false)).unwrap();
        assert_eq!(page, &[0, 1]);
        assert!(has_more);
    }

    #[test]
    fn last_page_sets_no_more_and_clamps_to_list() {
        let all: Vec<i64> = (0..5).collect();
        let (page, has_more) = window_rows(&all, 2, &cursor(2, 2, false)).unwrap();
        assert_eq!(page, &[4]);
        assert!(!has_more);
    }

    #[test]
    fn empty_list_returns_empty_page() {
        let all: Vec<i64> = Vec::new();
        let (page, has_more) = window_rows(&all, 10, &cursor(10, 0, false)).unwrap();
        assert!(page.is_empty());
        assert!(!has_more);
    }

    #[test]
    fn mismatched_prev_cursor_is_server_error() {
        let all: Vec<i64> = (0..5).collect();
        let mismatched = Cursor::new(CursorValue::Int(3), 0, true, false);
        assert!(matches!(
            window_rows(&all, 2, &mismatched),
            Err(SchedulerListError::ServerError)
        ));
    }

    #[test]
    fn negative_per_page_is_server_error() {
        let all: Vec<i64> = (0..5).collect();
        assert!(matches!(
            window_rows(&all, -1, &cursor(-1, 0, false)),
            Err(SchedulerListError::ServerError)
        ));
    }

    #[test]
    fn query_shapes_are_distinct() {
        assert_eq!(BindingListQuery::Web, BindingListQuery::Web);
        let project = BindingListQuery::Project {
            window: ListWindow::Offset {
                per_page: 30,
                cursor: cursor(30, 0, false),
            },
            include_workspace: true,
        };
        assert_ne!(BindingListQuery::Web, project);
    }
}

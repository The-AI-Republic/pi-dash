//! The shared "list scheduler runs" operation: the web binding-runs page
//! and the v1/MCP project scheduler runs list.
//!
//! Authorization runs through [`Action::SchedulerRuns`] on the project
//! (`authorize_project_runs`), with the `SCHEDULER_ENABLED` kill switch
//! checked in the same step so a malformed query never replaces a
//! permission or disabled answer. Callers check the binding/scheduler
//! guard with `require_installed_binding` before parsing pagination, so a
//! missing install keeps its 404 precedence over bad paging. `list_runs`
//! takes the grant and target and returns frontend-neutral loaded rows
//! plus paging data — never a rendered body or a wire field name.

use std::collections::HashMap;

use serde_json::Value;
use uuid::Uuid;

use pidash_db::runner_runs::{AgentRun, AgentRunToolCall};

use crate::domain::issue_assignment::{build_dispatch_wait, RunWaitInputs};
use crate::operations::actor::Actor;
use crate::operations::authz::{authorize_project, Action, ProjectGrant, ProjectRef};
use crate::operations::deps::Deps;
use crate::operations::error::OpError;
use crate::paginator::{offset_window, Cursor};
use crate::read::scheduler::{
    load_binding_details, load_binding_runs_count, load_binding_runs_page, load_issues_by_run,
    load_pinned_runner_name, load_project_runs_installed, load_project_scheduler_runs,
    load_tool_calls_for_runs, load_web_binding_exists, IssueTouchRow, PodMiniStrings, RunRow,
    SchedulerBindingStrings,
};

use super::list::ListWindow;

/// A failure while loading scheduler runs.
#[derive(Debug)]
pub enum RunsError {
    /// Authorization refusal from the authorize step.
    Auth(OpError),
    /// The action's feature flag is switched off on this instance.
    Disabled,
    /// The binding or scheduler install was not found in the project.
    NotFound,
    /// A paging parameter was rejected (`BadPaginationError` detail).
    BadDetail(String),
    /// Generic backend failure.
    ServerError,
}

impl From<OpError> for RunsError {
    fn from(error: OpError) -> Self {
        RunsError::Auth(error)
    }
}

impl From<crate::read::Error> for RunsError {
    fn from(_: crate::read::Error) -> Self {
        RunsError::ServerError
    }
}

fn page_error(error: crate::paginator::PageError) -> RunsError {
    use crate::paginator::PageError as E;
    match error {
        E::InvalidCursor
        | E::InvalidPerPage
        | E::PerPageTooLarge(_)
        | E::OffsetTooLarge
        | E::NegativeOffset => RunsError::BadDetail(error.detail()),
        E::NegativeSlice | E::ZeroLimit | E::NonFiniteCursor | E::MissingOrderKey => {
            RunsError::ServerError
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
) -> Result<(&'a [T], bool), RunsError> {
    let window = offset_window(per_page, cursor.offset, cursor.value, cursor.is_prev, None)
        .map_err(page_error)?;
    let start = (window.offset as usize).min(rows.len());
    let stop = (window.stop as usize).min(rows.len());
    let window_rows = &rows[start..stop];
    // Backwards walk with a mismatched cursor value reads nothing
    // (`results[-(limit+1):]` on the lazy queryset raises into the 500).
    if !cursor.value.equals_limit(per_page) && cursor.is_prev {
        return Err(RunsError::ServerError);
    }
    let has_more = window_rows.len() as i64 > per_page;
    // `results[:limit]` over the evaluated window (negative limits already
    // errored in `offset_window`).
    let trim = usize::try_from(per_page)
        .unwrap_or(usize::MAX)
        .min(window_rows.len());
    Ok((&window_rows[..trim], has_more))
}

/// Which scheduler install the runs are scoped to: the web binding id or
/// the v1/MCP scheduler id (the binding on the project is resolved by the
/// install guard).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunsTarget {
    Binding(Uuid),
    Scheduler(Uuid),
}

/// The typed scheduler-runs query.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum RunsQuery {
    /// The web binding-runs page: an unbounded page number and clamped
    /// per-page size.
    Web { page: i64, per_page: i64 },
    /// The v1/MCP project runs list: a cursor window over all runs.
    Project { window: ListWindow },
}

/// One loaded web binding-run row: the run, its pod-mini strings, tool
/// calls, optional binding detail and read-time extras.
#[derive(Debug)]
pub struct SchedulerRunRecord {
    pub run: AgentRun,
    pub pod: PodMiniStrings,
    pub tool_calls: Vec<AgentRunToolCall>,
    pub binding: Option<SchedulerBindingStrings>,
    pub pinned_runner_name: Option<String>,
    pub dispatch_wait: Value,
}

/// The loaded web binding-runs page.
#[derive(Debug)]
pub struct WebRunsPage {
    pub rows: Vec<SchedulerRunRecord>,
    pub total_count: i64,
    pub page: i64,
    pub per_page: i64,
}

/// The loaded v1/MCP project scheduler-runs page.
#[derive(Debug)]
pub struct ProjectRunsPage {
    pub rows: Vec<RunRow>,
    pub issues: HashMap<Uuid, Vec<IssueTouchRow>>,
    pub total_count: i64,
    pub per_page: Option<i64>,
    pub offset: i128,
    pub has_more: bool,
}

/// The loaded scheduler-runs result for either frontend shape.
#[derive(Debug)]
pub enum RunsPage {
    Web(WebRunsPage),
    Project(ProjectRunsPage),
}

/// Authorize `scheduler.runs` for the project and check the scheduler
/// kill switch.
///
/// Callers parse paging parameters after this and the binding guard, so
/// an authorization or disabled answer keeps its precedence over a
/// malformed query.
pub async fn authorize_project_runs(
    deps: &Deps,
    actor: &Actor,
    project: ProjectRef<'_>,
) -> Result<ProjectGrant, RunsError> {
    let grant = authorize_project(deps, actor, Action::SchedulerRuns, project, None).await?;
    if !deps.settings().scheduler_enabled {
        return Err(RunsError::Disabled);
    }
    Ok(grant)
}

/// Check the binding/scheduler install exists in the granted project
/// (the handler's `get_object_or_404` guard, after authorization and the
/// flag and before pagination parsing).
pub async fn require_installed_binding(
    deps: &Deps,
    grant: &ProjectGrant,
    target: RunsTarget,
) -> Result<(), RunsError> {
    let installed = match target {
        RunsTarget::Binding(binding_id) => {
            load_web_binding_exists(
                deps.pool(),
                binding_id,
                grant.project_id(),
                grant.workspace_slug(),
            )
            .await?
        }
        RunsTarget::Scheduler(scheduler_id) => {
            load_project_runs_installed(
                deps.pool(),
                scheduler_id,
                grant.project_id(),
                grant.workspace_slug(),
            )
            .await?
        }
    };
    if installed {
        Ok(())
    } else {
        Err(RunsError::NotFound)
    }
}

/// Compute the web page offset with the same saturation as the handler:
/// `page` is unbounded above and floors at 1.
fn web_offset(page: i64, per_page: i64) -> u64 {
    let offset = i128::from(page - 1) * i128::from(per_page);
    offset.max(0).min(i128::from(u64::MAX)) as u64
}

/// Load the granted project's runs for the requested frontend shape.
pub async fn list_runs(
    deps: &Deps,
    grant: &ProjectGrant,
    target: RunsTarget,
    query: &RunsQuery,
) -> Result<RunsPage, RunsError> {
    let actor_id = grant.actor_id();
    match (target, query) {
        (RunsTarget::Binding(binding_id), RunsQuery::Web { page, per_page }) => {
            let total_count = load_binding_runs_count(deps.pool(), binding_id, actor_id).await?;
            let offset = web_offset(*page, *per_page);
            let loaded = load_binding_runs_page(
                deps.pool(),
                binding_id,
                actor_id,
                (*per_page).max(0) as u64,
                offset,
            )
            .await?;
            let run_ids: Vec<Uuid> = loaded.iter().map(|(run, _)| run.id).collect();
            let mut tool_calls = load_tool_calls_for_runs(deps.pool(), &run_ids).await?;
            let binding_ids: Vec<Uuid> = loaded
                .iter()
                .filter_map(|(run, _)| run.scheduler_binding_id)
                .collect();
            let bindings = load_binding_details(deps.pool(), &binding_ids).await?;
            let mut rows = Vec::with_capacity(loaded.len());
            for (run, pod) in loaded {
                let calls = tool_calls.remove(&run.id).unwrap_or_default();
                // Set-but-unresolvable binding id: Django raises on the FK
                // access — a 500, never a null detail.
                let binding = match run.scheduler_binding_id {
                    None => None,
                    Some(id) => Some(bindings.get(&id).cloned().ok_or(RunsError::ServerError)?),
                };
                let pinned_runner_name = match run.pinned_runner_id {
                    None => None,
                    Some(id) => load_pinned_runner_name(deps.pool(), id).await?,
                };
                let inputs = RunWaitInputs {
                    id: run.id,
                    status: run.status.value().to_owned(),
                    pinned_runner_id: run.pinned_runner_id,
                    pin_kind: run.pin_kind.clone(),
                    work_item_id: run.work_item_id,
                    pod_id: run.pod_id,
                    created_by_id: run.created_by_id,
                    trigger: run.trigger.clone(),
                    created_at: run.created_at.fixed_offset(),
                };
                let dispatch_wait = build_dispatch_wait(deps.orm(), &inputs, None)
                    .await
                    .map_err(|_| RunsError::ServerError)?;
                rows.push(SchedulerRunRecord {
                    run,
                    pod,
                    tool_calls: calls,
                    binding,
                    pinned_runner_name,
                    dispatch_wait,
                });
            }
            Ok(RunsPage::Web(WebRunsPage {
                rows,
                total_count,
                page: *page,
                per_page: *per_page,
            }))
        }
        (RunsTarget::Scheduler(scheduler_id), RunsQuery::Project { window }) => {
            let all_rows = load_project_scheduler_runs(
                deps.pool(),
                grant.workspace_slug(),
                scheduler_id,
                grant.project_id(),
                actor_id,
            )
            .await?;
            let total_count = all_rows.len() as i64;
            let (rows, has_more, per_page, offset) = match window {
                ListWindow::All => (all_rows, false, None, 0),
                ListWindow::Offset { per_page, cursor } => {
                    let (page_rows, has_more) = window_rows(&all_rows, *per_page, cursor)?;
                    (page_rows.to_vec(), has_more, Some(*per_page), cursor.offset)
                }
            };
            let run_ids: Vec<Uuid> = rows.iter().map(|row| row.id).collect();
            let issues = load_issues_by_run(deps.pool(), &run_ids, actor_id).await?;
            Ok(RunsPage::Project(ProjectRunsPage {
                rows,
                issues,
                total_count,
                per_page,
                offset,
                has_more,
            }))
        }
        _ => Err(RunsError::ServerError),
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
            Err(RunsError::ServerError)
        ));
    }

    #[test]
    fn negative_per_page_is_server_error() {
        let all: Vec<i64> = (0..5).collect();
        assert!(matches!(
            window_rows(&all, -1, &cursor(-1, 0, false)),
            Err(RunsError::ServerError)
        ));
    }

    #[test]
    fn web_offset_saturates_huge_pages_and_floors_at_zero() {
        assert_eq!(web_offset(1, 20), 0);
        assert_eq!(web_offset(3, 20), 40);
        assert_eq!(web_offset(i64::MAX, 200), u64::MAX);
        assert_eq!(web_offset(0, 20), 0);
    }

    #[test]
    fn query_shapes_are_distinct() {
        assert_eq!(
            RunsQuery::Web {
                page: 1,
                per_page: 20
            },
            RunsQuery::Web {
                page: 1,
                per_page: 20
            }
        );
        let project = RunsQuery::Project {
            window: ListWindow::Offset {
                per_page: 30,
                cursor: cursor(30, 0, false),
            },
        };
        assert_ne!(
            RunsQuery::Web {
                page: 1,
                per_page: 20
            },
            project
        );
    }
}

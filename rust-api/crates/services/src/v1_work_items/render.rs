//! v1 write-response and activity before-image presentation.
//!
//! Wire-only: the operation preloads the read values
//! (`IssueRenderData`) and these helpers turn a [`LoadedIssue`] snapshot
//! plus those values into the same response body and `current_instance`
//! image the read service renders for a `DecodedIssue`. No queries, no
//! domain calls; only read types and this frontend's own serializer.

use chrono_tz::Tz;
use serde_json::Value;
use uuid::Uuid;

use crate::operations::error::OpError;
use crate::read::{
    ActiveRunOptions, ActiveRunRender, DecodedIssue, IssueRenderData, IssueRenderQuery,
    LoadedIssue, RenderRequest,
};

use super::filter_fields;
use super::shape_issue as shape;

/// The read query for a v1 write response: every field kept, no `expand`,
/// `active_run` shown to the acting user when a run is active.
pub fn write_response_query(web_base: Option<&str>, acting_user: Uuid) -> IssueRenderQuery {
    let kept = filter_fields(shape::FIELDS_IN_ORDER, None)
        .expect("filter_fields without specs keeps every field");
    IssueRenderQuery {
        kept,
        expand: Vec::new(),
        is_list: false,
        viewer: None,
        web_base: web_base.map(str::to_owned),
        run: ActiveRunOptions {
            render: ActiveRunRender::OmitWhenIdle,
            viewer: Some(acting_user),
        },
    }
}

/// The read query for the persisted `current_instance` before-image: every
/// field kept, no `expand`, no `active_run` block.
pub fn current_instance_query(web_base: Option<&str>) -> IssueRenderQuery {
    let kept = filter_fields(shape::FIELDS_IN_ORDER, None)
        .expect("filter_fields without specs keeps every field");
    IssueRenderQuery {
        kept,
        expand: Vec::new(),
        is_list: false,
        viewer: None,
        web_base: web_base.map(str::to_owned),
        run: ActiveRunOptions {
            render: ActiveRunRender::Omit,
            viewer: None,
        },
    }
}

/// Render one decoded issue from preloaded read values (`shape_issue`).
pub fn render_issue_from_data(
    decoded: &DecodedIssue,
    req: &RenderRequest<'_>,
    data: &IssueRenderData,
) -> Result<Value, OpError> {
    let url = shape::issue_url(
        req.web_base,
        Some(decoded.workspace_slug.as_str()),
        Some(decoded.project_identifier.as_str()),
        Some(decoded.sequence_id),
    );
    let row = shape::IssueRow {
        id: &decoded.id,
        type_id: decoded.type_id.as_deref(),
        url,
        created_at: &decoded.created_at,
        updated_at: &decoded.updated_at,
        deleted_at: decoded.deleted_at.as_deref(),
        point: decoded.point,
        name: &decoded.name,
        description_html: &decoded.description_html,
        description_binary: decoded.description_binary.as_deref(),
        priority: &decoded.priority,
        complexity_score: decoded.complexity_score,
        start_date: decoded.start_date.as_deref(),
        target_date: decoded.target_date.as_deref(),
        sequence_id: decoded.sequence_id,
        sort_order: decoded.sort_order,
        completed_at: decoded.completed_at.as_deref(),
        archived_at: decoded.archived_at.as_deref(),
        is_draft: decoded.is_draft,
        external_source: decoded.external_source.as_deref(),
        external_id: decoded.external_id.as_deref(),
        git_work_branch: &decoded.git_work_branch,
        created_via: decoded.created_via.as_deref(),
        agent_executor: decoded.agent_executor.as_deref(),
        work_type: decoded.work_type.as_deref(),
        created_by: decoded.created_by.as_deref(),
        updated_by: decoded.updated_by.as_deref(),
        project: &decoded.project,
        workspace: &decoded.workspace,
        parent: decoded.parent.as_deref(),
        state: decoded.state.as_deref(),
        estimate_point: decoded.estimate_point.as_deref(),
        assigned_pod: decoded.assigned_pod.as_deref(),
        assigned_runner: decoded.assigned_runner.as_deref(),
        assigned_runner_detail: data.assigned_runner_detail.as_ref(),
        dispatch_wait: data.dispatch_wait.as_ref(),
        state_detail: decoded.state_detail(),
    };

    let assignee_refs: Vec<&str> = data.assignee_ids.iter().map(String::as_str).collect();
    let label_refs: Vec<&str> = data.label_ids.iter().map(String::as_str).collect();
    let user_rows: Vec<crate::v1_projects::ser_collab::UserLiteRow<'_>> = data
        .owned_assignees
        .iter()
        .map(|row| crate::v1_projects::ser_collab::UserLiteRow {
            id: &row.id,
            first_name: &row.first_name,
            last_name: &row.last_name,
            email: row.email.as_deref(),
            avatar: &row.avatar,
            avatar_url: row.avatar_url.as_deref(),
            display_name: &row.display_name,
        })
        .collect();

    let blockers = data
        .blocker_rows
        .as_ref()
        .map(|rows| shape::BlockerSummary {
            blocked_by: rows
                .blocked_by
                .iter()
                .map(|(identifier, state, group)| shape::SummaryItem {
                    identifier: identifier.clone(),
                    state: state.as_deref(),
                    state_group: group.as_deref(),
                })
                .collect(),
            blocking: rows
                .blocking
                .iter()
                .map(|(identifier, state, group)| shape::SummaryItem {
                    identifier: identifier.clone(),
                    state: state.as_deref(),
                    state_group: group.as_deref(),
                })
                .collect(),
            has_open_blockers: rows.has_open_blockers,
        });

    let relations = data.relations.as_ref().map(|grouped| {
        let mut relation_lists: Vec<Vec<shape::RelationItem<'_>>> =
            Vec::with_capacity(grouped.len());
        for (_, items) in grouped {
            relation_lists.push(
                items
                    .iter()
                    .map(|item| shape::RelationItem {
                        id: &item.id,
                        identifier: format!("{}-{}", item.project_identifier, item.sequence_id),
                        name: &item.name,
                        state: item.state.as_deref(),
                        state_group: item.state_group.as_deref(),
                    })
                    .collect(),
            );
        }
        // The ten lists in `RELATION_TYPES` order (the fetch returns them in
        // that order); absent groups (never — the fetch always returns ten)
        // read as empty.
        let at = |index: usize| relation_lists.get(index).map(Vec::as_slice).unwrap_or(&[]);
        shape::GroupedRelations {
            blocked_by: at(0).to_vec(),
            blocking: at(1).to_vec(),
            relates_to: at(2).to_vec(),
            duplicate: at(3).to_vec(),
            start_before: at(4).to_vec(),
            start_after: at(5).to_vec(),
            finish_before: at(6).to_vec(),
            finish_after: at(7).to_vec(),
            implemented_by: at(8).to_vec(),
            implements: at(9).to_vec(),
        }
    });

    let rendered = shape::render_issue(&shape::RepresentationInput {
        row: &row,
        fields: req.field_specs,
        expand: req.expand,
        is_list: req.is_list,
        assignee_ids: &assignee_refs,
        assignee_rows: &user_rows,
        label_ids: &label_refs,
        expanded_labels: &data.expanded_labels,
        blockers: blockers.as_ref(),
        relations: relations.as_ref(),
        code_reviews: data.code_reviews.as_deref(),
        active_run: data.active_run.as_ref().map(Option::as_ref),
        expansions: &data.expansions,
    })
    .map_err(|_| OpError::Internal)?;
    Ok(Value::Object(rendered))
}

/// Render the v1 PATCH response for an issue snapshot, as the acting user
/// sees it (`active_run` shows the runner they may view).
pub fn write_response(
    issue: &LoadedIssue,
    tz: &Tz,
    query: &IssueRenderQuery,
    data: &IssueRenderData,
) -> Result<Value, OpError> {
    let decoded = DecodedIssue::from_loaded(issue, tz);
    render_issue_from_data(&decoded, &query.request(), data)
}

/// Render the `current_instance` before-image for an issue snapshot (no
/// `active_run` block: the image is persisted).
pub fn current_instance(
    issue: &LoadedIssue,
    tz: &Tz,
    query: &IssueRenderQuery,
    data: &IssueRenderData,
) -> Result<Value, OpError> {
    let decoded = DecodedIssue::from_loaded(issue, tz);
    render_issue_from_data(&decoded, &query.request(), data)
}

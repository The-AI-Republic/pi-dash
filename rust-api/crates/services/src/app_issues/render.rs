//! Web update-response rendering from the snapshots the shared issue-update
//! operation loads (`UpdateGrant::issue` and `IssueUpdated::after`) and the
//! read loaders it preloads (`WebIssueReads`, `SavedM2m`).
//!
//! Wire-only: no queries, no domain calls. The handlers keep the HTTP
//! shell; these helpers turn the snapshot plus the preloaded read values
//! into the web detail `current_instance` image and the 43-key PUT
//! response.

use chrono_tz::Tz;
use serde_json::{Map, Value};

use crate::operations::error::OpError;
use crate::operations::issue::get::WebIdentifierFlags;
use crate::read::{LoadedIssue, SavedM2m, WebIssueReads};

use super::agent_runs::RenderedAgentRun;
use super::serializers_create::{issue_create_to_representation, IssueCreateRow};
use super::serializers_detail::{
    issue_detail_to_representation, AgentTickerInput, IssueDetailBaseRow, IssueDetailRow,
};

fn internal() -> OpError {
    OpError::Internal
}

fn detail_map(
    issue: &LoadedIssue,
    timezone: &Tz,
    with_subscribed: bool,
    is_intake: Option<bool>,
    coalesce_counts: bool,
    reads: &WebIssueReads,
) -> Result<Map<String, Value>, OpError> {
    let model = &issue.model;
    let annotations = issue.annotations.clone().unwrap_or_default();
    let state_ref = match (
        issue.refs.state_group.as_deref(),
        issue.refs.state_name.as_deref(),
    ) {
        (Some(group), Some(name)) => Some(pidash_types::orchestration::StateRef { group, name }),
        _ => None,
    };
    let id = model.id.to_string();
    let state_id = model.state_id.map(|value| value.to_string());
    let estimate_point = model.estimate_point_id.map(|value| value.to_string());
    let project_id = model.project_id.to_string();
    let parent_id = model.parent_id.map(|value| value.to_string());
    let cycle_id = annotations.cycle_id.map(|value| value.to_string());
    let type_id = model.type_id.map(|value| value.to_string());
    let assigned_pod_id = model.assigned_pod_id.map(|value| value.to_string());
    let assigned_runner_id = model.assigned_runner_id.map(|value| value.to_string());
    let module_ids: Vec<String> = annotations
        .module_ids
        .iter()
        .map(ToString::to_string)
        .collect();
    let label_ids: Vec<String> = annotations
        .label_ids
        .iter()
        .map(ToString::to_string)
        .collect();
    let assignee_ids_vec: Vec<String> = annotations
        .assignee_ids
        .iter()
        .map(ToString::to_string)
        .collect();
    let module_refs: Vec<&str> = module_ids.iter().map(String::as_str).collect();
    let label_refs: Vec<&str> = label_ids.iter().map(String::as_str).collect();
    let assignee_refs: Vec<&str> = assignee_ids_vec.iter().map(String::as_str).collect();
    let created_at = pidash_compat::datetime::render_datetime_in(&model.created_at, timezone);
    let updated_at = pidash_compat::datetime::render_datetime_in(&model.updated_at, timezone);
    let completed_at = model
        .completed_at
        .as_ref()
        .map(|dt| pidash_compat::datetime::render_datetime_in(dt, timezone));
    let archived_at = model.archived_at.map(|date| date.to_string());
    let start_date = model.start_date.map(|date| date.to_string());
    let target_date = model.target_date.map(|date| date.to_string());
    let created_by = model.created_by_id.map(|value| value.to_string());
    let updated_by = model.updated_by_id.map(|value| value.to_string());
    let count = |value: Option<i64>| {
        if coalesce_counts {
            Some(value.unwrap_or(0))
        } else {
            value
        }
    };
    let base = IssueDetailBaseRow {
        id: id.as_str(),
        name: model.name.as_str(),
        state_id: state_id.as_deref(),
        sort_order: model.sort_order,
        completed_at: completed_at.as_deref(),
        estimate_point: estimate_point.as_deref(),
        priority: model.priority.as_str(),
        complexity_score: model.complexity_score,
        start_date: start_date.as_deref(),
        target_date: target_date.as_deref(),
        sequence_id: model.sequence_id,
        project_id: project_id.as_str(),
        parent_id: parent_id.as_deref(),
        cycle_id: Some(cycle_id.as_deref()),
        type_id: type_id.as_deref(),
        is_epic: reads.is_epic(),
        assigned_pod_id: assigned_pod_id.as_deref(),
        assigned_runner_id: assigned_runner_id.as_deref(),
        agent_executor: model.agent_executor.as_deref(),
        work_type: model.work_type.as_deref(),
        module_ids: Some(module_refs),
        label_ids: Some(label_refs),
        assignee_ids: Some(assignee_refs),
        sub_issues_count: Some(count(annotations.sub_issues_count)),
        created_at: created_at.as_str(),
        updated_at: updated_at.as_str(),
        created_by: created_by.as_deref(),
        updated_by: updated_by.as_deref(),
        attachment_count: Some(count(annotations.attachment_count)),
        link_count: Some(count(annotations.link_count)),
        is_draft: model.is_draft,
        archived_at: archived_at.as_deref(),
        is_synced: reads.synced(),
    };
    let ticker_input = reads.ticker().map(|ticker| AgentTickerInput {
        ticker,
        policy: reads.policy(),
        state: state_ref,
    });
    let runs = reads.runs();
    let latest_row = runs.latest.as_ref().map(RenderedAgentRun::detail_row);
    let active_row = runs.active.as_ref().map(RenderedAgentRun::detail_row);
    let detail = IssueDetailRow {
        base,
        description_html: model.description_html.as_str(),
        is_subscribed: annotations.is_subscribed.unwrap_or(false),
        is_intake,
        ticker: ticker_input,
        latest_run: latest_row,
        active_run: active_row,
        run_count: runs.count,
        run_total_tokens: runs.total_tokens,
        blockers: reads.blockers(),
        assigned_runner_detail: reads.assigned_runner_detail().cloned(),
    };
    let view = issue_detail_to_representation(&detail);
    let value = serde_json::to_value(&view).map_err(|_| internal())?;
    let Value::Object(mut body) = value else {
        return Err(internal());
    };
    if !with_subscribed {
        body.remove("is_subscribed");
    }
    Ok(body)
}

/// Render the PATCH `current_instance` before-image: the 36-key detail form
/// (no `is_subscribed`), spaced exactly like Python's `json.dumps`.
pub fn current_instance(
    issue: &LoadedIssue,
    timezone: &Tz,
    reads: &WebIssueReads,
) -> Result<String, OpError> {
    let body = detail_map(issue, timezone, false, None, false, reads)?;
    pidash_compat::py::spaced_json(&Value::Object(body)).ok_or_else(internal)
}

/// Render the web issue retrieve response (37 keys, `is_intake` omitted,
/// counts null when zero).
pub fn retrieve_response(
    issue: &LoadedIssue,
    timezone: &Tz,
    reads: &WebIssueReads,
) -> Result<String, OpError> {
    let body = detail_map(issue, timezone, true, None, false, reads)?;
    serde_json::to_string(&Value::Object(body)).map_err(|_| internal())
}

/// Render the web identifier full response (38 keys, `is_intake` present,
/// counts coalesced to zero).
pub fn identifier_full_response(
    issue: &LoadedIssue,
    timezone: &Tz,
    is_intake: bool,
    reads: &WebIssueReads,
) -> Result<String, OpError> {
    let body = detail_map(issue, timezone, true, Some(is_intake), true, reads)?;
    serde_json::to_string(&Value::Object(body)).map_err(|_| internal())
}

/// Apply the expanded relation values to a rendered retrieve body.
pub fn apply_expand_values(body: &mut Map<String, Value>, values: Vec<(String, Value)>) {
    for (name, value) in values {
        body.insert(name, value);
    }
}

/// Parse a rendered JSON object body into a map for nested expansion.
pub fn parse_body(body: &str) -> Result<Map<String, Value>, OpError> {
    match serde_json::from_str::<Value>(body).map_err(|_| internal())? {
        Value::Object(map) => Ok(map),
        _ => Err(internal()),
    }
}

/// Render the web identifier lite response: the 15-key hand-built body in
/// source order, datetimes in UTC (`Z`), `sort_order` in Python float repr.
pub fn identifier_lite_response(
    issue: &LoadedIssue,
    flags: &WebIdentifierFlags,
) -> Result<String, OpError> {
    let model = &issue.model;
    let created_at = pidash_compat::datetime::render_datetime(&model.created_at);
    let updated_at = pidash_compat::datetime::render_datetime(&model.updated_at);
    let archived_at: Option<String> =
        model
            .archived_at
            .map(|date| date.to_string())
            .and_then(|text| {
                chrono::DateTime::parse_from_rfc3339(&text)
                    .ok()
                    .map(|aware| pidash_compat::datetime::render_datetime(&aware))
            });
    let mut body = String::from("{");
    let push_value = |body: &mut String, first: bool, key: &str, value: Value| {
        if !first {
            body.push(',');
        }
        let rendered = serde_json::to_string(&value).unwrap_or_else(|_| "null".to_owned());
        body.push_str(&format!(
            "{}:{}",
            serde_json::to_string(key).unwrap_or_else(|_| "\"\"".to_owned()),
            rendered
        ));
    };
    let id = model.id.to_string();
    let project_id = model.project_id.to_string();
    let created_by = model.created_by_id.map(|value| value.to_string());
    let updated_by = model.updated_by_id.map(|value| value.to_string());
    push_value(&mut body, true, "id", Value::String(id));
    push_value(
        &mut body,
        false,
        "sequence_id",
        Value::from(model.sequence_id),
    );
    push_value(&mut body, false, "name", Value::String(model.name.clone()));
    push_value(
        &mut body,
        false,
        "description_html",
        Value::String(model.description_html.clone()),
    );
    body.push_str(",\"sort_order\":");
    body.push_str(&pidash_compat::py::py_float_str(model.sort_order));
    push_value(&mut body, false, "project_id", Value::String(project_id));
    push_value(&mut body, false, "created_at", Value::String(created_at));
    push_value(&mut body, false, "updated_at", Value::String(updated_at));
    push_value(
        &mut body,
        false,
        "created_by",
        created_by.map(Value::String).unwrap_or(Value::Null),
    );
    push_value(
        &mut body,
        false,
        "updated_by",
        updated_by.map(Value::String).unwrap_or(Value::Null),
    );
    push_value(&mut body, false, "is_draft", Value::Bool(model.is_draft));
    push_value(&mut body, false, "is_epic", Value::Bool(flags.is_epic));
    push_value(&mut body, false, "is_intake", Value::Bool(flags.is_intake));
    push_value(&mut body, false, "is_synced", Value::Bool(flags.is_synced));
    push_value(
        &mut body,
        false,
        "archived_at",
        archived_at.map(Value::String).unwrap_or(Value::Null),
    );
    body.push('}');
    Ok(body)
}

/// Render `serializer.data` after a PUT save off the post-write snapshot:
/// the 43-key create representation plus the fresh m2m members, datetimes
/// in the request user's zone, `assignee_ids`/`label_ids` echoed from the
/// raw input.
pub fn put_response(
    issue: &LoadedIssue,
    timezone: &Tz,
    saved: &SavedM2m,
    initial_assignees: Option<&Value>,
    initial_labels: Option<&Value>,
) -> Result<String, OpError> {
    let model = &issue.model;
    let id = model.id.to_string();
    let project = model.project_id.to_string();
    let workspace = model.workspace_id.to_string();
    let state = model.state_id.map(|value| value.to_string());
    let state_id = model.state_id.map(|value| value.to_string());
    let parent = model.parent_id.map(|value| value.to_string());
    let parent_id = model.parent_id.map(|value| value.to_string());
    let estimate_point = model.estimate_point_id.map(|value| value.to_string());
    let issue_type = model.type_id.map(|value| value.to_string());
    let assigned_pod_id = model.assigned_pod_id.map(|value| value.to_string());
    let assigned_runner_id = model.assigned_runner_id.map(|value| value.to_string());
    let created_at = pidash_compat::datetime::render_datetime_in(&model.created_at, timezone);
    let updated_at = pidash_compat::datetime::render_datetime_in(&model.updated_at, timezone);
    let deleted_at = model
        .deleted_at
        .as_ref()
        .map(|dt| pidash_compat::datetime::render_datetime_in(dt, timezone));
    let completed_at = model
        .completed_at
        .as_ref()
        .map(|dt| pidash_compat::datetime::render_datetime_in(dt, timezone));
    let archived_at = model.archived_at.map(|date| date.to_string());
    let start_date = model.start_date.map(|date| date.to_string());
    let target_date = model.target_date.map(|date| date.to_string());
    let created_by = model.created_by_id.map(|value| value.to_string());
    let updated_by = model.updated_by_id.map(|value| value.to_string());
    let assignee_strs: Vec<String> = saved.assignees.iter().map(ToString::to_string).collect();
    let label_strs: Vec<String> = saved.labels.iter().map(ToString::to_string).collect();
    let assignee_refs: Vec<&str> = assignee_strs.iter().map(String::as_str).collect();
    let label_refs: Vec<&str> = label_strs.iter().map(String::as_str).collect();
    let create_row = IssueCreateRow {
        id: id.as_str(),
        project: project.as_str(),
        workspace: workspace.as_str(),
        project_id: project.as_str(),
        workspace_id: workspace.as_str(),
        state: state.as_deref(),
        state_id: state_id.as_deref(),
        estimate_point: estimate_point.as_deref(),
        parent: parent.as_deref(),
        parent_id: parent_id.as_deref(),
        issue_type: issue_type.as_deref(),
        assigned_pod_id: assigned_pod_id.as_deref(),
        assigned_runner_id: assigned_runner_id.as_deref(),
        assignees: &assignee_refs,
        labels: &label_refs,
        name: model.name.as_str(),
        description_json: &model.description_json,
        description_html: model.description_html.as_str(),
        description_stripped: model.description_stripped.as_deref(),
        description_binary: model.description_binary.as_deref(),
        priority: model.priority.as_str(),
        complexity_score: model.complexity_score,
        start_date: start_date.as_deref(),
        target_date: target_date.as_deref(),
        sequence_id: model.sequence_id,
        sort_order: model.sort_order,
        completed_at: completed_at.as_deref(),
        archived_at: archived_at.as_deref(),
        is_draft: model.is_draft,
        external_source: model.external_source.as_deref(),
        external_id: model.external_id.as_deref(),
        git_work_branch: model.git_work_branch.as_str(),
        created_via: model.created_via.as_deref(),
        agent_executor: model.agent_executor.as_deref(),
        work_type: model.work_type.as_deref(),
        point: model.point,
        deleted_at: deleted_at.as_deref(),
        created_at: created_at.as_str(),
        updated_at: updated_at.as_str(),
        created_by: created_by.as_deref(),
        updated_by: updated_by.as_deref(),
    };
    let view = issue_create_to_representation(&create_row, initial_assignees, initial_labels);
    serde_json::to_string(&view).map_err(|_| internal())
}

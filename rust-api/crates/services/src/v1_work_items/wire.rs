//! v1 wire adapter for the typed issue change.
//!
//! Maps `IssueSerializer` field names onto [`IssueChange`] with the same
//! shapes and messages as the legacy v1 field pass (`parse_issue_write`):
//! `skip_blank_fields`, the markdown/legacy/HTML description precedence
//! (the markdown channel is tagged [`Description::Markdown`] for the
//! operation to convert), twin `type_id`/`type` keys, DRF-compatible
//! scalar messages and the parsed references [`IssueChange::refs`] for the
//! operation's lazy probes. Form list fields reach validation as arrays
//! (DR-32): only [`activity_body`] projects them to the QueryDict
//! last-wins scalar the old activity job stored.

use std::collections::BTreeMap;

use chrono_tz::Tz;
use serde_json::{Map, Value};
use uuid::Uuid;

use crate::operations::error::Field;
use crate::operations::fields::{self, FieldParse};
use crate::operations::issue::change::{
    indexed_violations, message_violations, violation, Description, IssueChange, IssueRef, Patch,
    PodRef, Priority, RefCheck, RefTarget, SequenceId, StateRef, WireBody,
};

const AGENT_EXECUTORS: &[&str] = &["local_runner", "cloud_agent", "managed_runner"];
/// `WRITE_BODY_SPEC.skip_blank_fields`: a present-but-empty form value for
/// these non-`allow_blank` scalars is dropped before parsing.
const SKIP_BLANK_FIELDS: &[&str] = &[
    "priority",
    "complexity_score",
    "sequence_id",
    "sort_order",
    "is_draft",
];

/// The v1 adapter for PATCH (`partial=True`).
pub fn issue_change(body: &WireBody<'_>, timezone: &Tz, timezone_name: &str) -> IssueChange {
    let from_form = body.is_html;
    let mut change = IssueChange::default();
    let Value::Object(original) = body.value else {
        change.body_errors.push(violation(
            Field::Other("non_field_errors"),
            "non_field_errors",
            format!(
                "Invalid data. Expected a dictionary, but got {}.",
                fields::json_type_name(body.value)
            ),
        ));
        return change;
    };

    // `WRITE_BODY_SPEC`: blank non-`allow_blank` scalars were skipped by
    // negotiation. Form list fields are NOT projected here (DR-32):
    // validation sees the arrays, exactly as web does.
    let mut body_map = original.clone();
    if from_form {
        for key in SKIP_BLANK_FIELDS {
            if body_map.get(*key) == Some(&Value::String(String::new())) {
                body_map.remove(*key);
            }
        }
    }
    let map = &body_map;
    let mut refs: Vec<RefCheck> = Vec::new();

    // FIELDS_IN_ORDER: assignees, labels, type_id, deleted_at, point, name,
    // description_html, priority, complexity_score, start_date, target_date,
    // sequence_id, sort_order, completed_at, archived_at, is_draft,
    // external_source, external_id, git_work_branch, created_via,
    // agent_executor, work_type, created_by, parent, state, estimate_point,
    // type, assigned_pod, assigned_runner.

    change.assignees = list_field(
        map,
        Field::Assignees,
        "assignees",
        RefTarget::User,
        &mut refs,
    );
    if !change.assignees.is_absent() {
        change.wire.set(Field::Assignees, "assignees");
    }
    change.labels = list_field(map, Field::Labels, "labels", RefTarget::Label, &mut refs);
    if !change.labels.is_absent() {
        change.wire.set(Field::Labels, "labels");
    }

    let type_id = pk_field(
        map,
        Field::Type,
        "type_id",
        RefTarget::IssueType,
        from_form,
        &mut refs,
    );

    change.deleted_at = field_parse(
        Field::DeletedAt,
        "deleted_at",
        fields::parse_optional_datetime(map.get("deleted_at"), from_form, timezone, timezone_name),
    );
    if !change.deleted_at.is_absent() {
        change.wire.set(Field::DeletedAt, "deleted_at");
    }

    change.point = match int_optional(map, Field::Point, "point", from_form, true, Some((0, 12))) {
        Patch::Absent => Patch::Absent,
        Patch::Set(value) => Patch::Set(value.map(|number| number as i32)),
        Patch::Invalid(violations) => Patch::Invalid(violations),
    };
    if !change.point.is_absent() {
        change.wire.set(Field::Point, "point");
    }

    change.name = match map.get("name") {
        None => Patch::Absent,
        Some(value) => {
            let errors = fields::char_field_errors(value, false, false, Some(255));
            if errors.is_empty() {
                Patch::Set(fields::char_field_value(value))
            } else {
                Patch::Invalid(message_violations(Field::Name, "name", errors))
            }
        }
    };
    if !change.name.is_absent() {
        change.wire.set(Field::Name, "name");
    }

    let (description, description_wire) = description_field(map);
    change.description = description;
    if let Some(wire) = description_wire {
        change.wire.set(Field::Description, wire);
    }

    change.priority = match map.get("priority") {
        None => Patch::Absent,
        Some(value) if value.is_null() => Patch::Invalid(message_violations(
            Field::Priority,
            "priority",
            vec!["This field may not be null.".to_owned()],
        )),
        Some(value) => match fields::parse_drf_choice(value, Priority::VALUES) {
            Ok(choice) => match Priority::from_wire(choice) {
                Some(priority) => Patch::Set(priority),
                None => Patch::Invalid(message_violations(
                    Field::Priority,
                    "priority",
                    vec![format!("\"{choice}\" is not a valid choice.")],
                )),
            },
            Err(message) => Patch::Invalid(message_violations(
                Field::Priority,
                "priority",
                vec![message],
            )),
        },
    };
    if !change.priority.is_absent() {
        change.wire.set(Field::Priority, "priority");
    }

    change.complexity_score = match fields::parse_optional_int(
        map.get("complexity_score"),
        from_form,
        false,
        Some((0, 10)),
    ) {
        FieldParse::Absent => Patch::Absent,
        FieldParse::Value(Some(number)) => Patch::Set(number as i32),
        FieldParse::Value(None) => Patch::Invalid(message_violations(
            Field::ComplexityScore,
            "complexity_score",
            vec!["This field may not be null.".to_owned()],
        )),
        FieldParse::Errors(messages) => Patch::Invalid(message_violations(
            Field::ComplexityScore,
            "complexity_score",
            messages,
        )),
    };
    if !change.complexity_score.is_absent() {
        change.wire.set(Field::ComplexityScore, "complexity_score");
    }

    change.start_date = field_parse(
        Field::StartDate,
        "start_date",
        fields::parse_optional_date(map.get("start_date"), from_form),
    );
    if !change.start_date.is_absent() {
        change.wire.set(Field::StartDate, "start_date");
    }
    change.target_date = field_parse(
        Field::TargetDate,
        "target_date",
        fields::parse_optional_date(map.get("target_date"), from_form),
    );
    if !change.target_date.is_absent() {
        change.wire.set(Field::TargetDate, "target_date");
    }

    change.sequence_id = match fields::parse_optional_int_full(map.get("sequence_id"), from_form) {
        FieldParse::Absent => Patch::Absent,
        FieldParse::Value((value, overflow)) => Patch::Set(SequenceId { value, overflow }),
        FieldParse::Errors(messages) => Patch::Invalid(message_violations(
            Field::SequenceId,
            "sequence_id",
            messages,
        )),
    };
    if !change.sequence_id.is_absent() {
        change.wire.set(Field::SequenceId, "sequence_id");
    }

    change.sort_order = match map.get("sort_order") {
        None => Patch::Absent,
        Some(value) if value.is_null() => Patch::Invalid(message_violations(
            Field::SortOrder,
            "sort_order",
            vec!["This field may not be null.".to_owned()],
        )),
        Some(value) => match fields::parse_drf_float(value) {
            Ok(number) => Patch::Set(number),
            Err(message) => Patch::Invalid(message_violations(
                Field::SortOrder,
                "sort_order",
                vec![message.to_owned()],
            )),
        },
    };
    if !change.sort_order.is_absent() {
        change.wire.set(Field::SortOrder, "sort_order");
    }

    change.completed_at = field_parse(
        Field::CompletedAt,
        "completed_at",
        fields::parse_optional_datetime(
            map.get("completed_at"),
            from_form,
            timezone,
            timezone_name,
        ),
    );
    if !change.completed_at.is_absent() {
        change.wire.set(Field::CompletedAt, "completed_at");
    }
    change.archived_at = field_parse(
        Field::ArchivedAt,
        "archived_at",
        fields::parse_optional_date(map.get("archived_at"), from_form),
    );
    if !change.archived_at.is_absent() {
        change.wire.set(Field::ArchivedAt, "archived_at");
    }

    change.is_draft = match map.get("is_draft") {
        None => Patch::Absent,
        Some(value) if value.is_null() => Patch::Invalid(message_violations(
            Field::IsDraft,
            "is_draft",
            vec!["This field may not be null.".to_owned()],
        )),
        Some(value) => match fields::parse_drf_bool(value) {
            Ok(flag) => Patch::Set(flag),
            Err(message) => Patch::Invalid(message_violations(
                Field::IsDraft,
                "is_draft",
                vec![message.to_owned()],
            )),
        },
    };
    if !change.is_draft.is_absent() {
        change.wire.set(Field::IsDraft, "is_draft");
    }

    change.external_source = field_parse(
        Field::ExternalSource,
        "external_source",
        fields::parse_optional_char(map.get("external_source"), Some(255)),
    );
    if !change.external_source.is_absent() {
        change.wire.set(Field::ExternalSource, "external_source");
    }
    change.external_id = field_parse(
        Field::ExternalId,
        "external_id",
        fields::parse_optional_char(map.get("external_id"), Some(255)),
    );
    if !change.external_id.is_absent() {
        change.wire.set(Field::ExternalId, "external_id");
    }

    change.git_work_branch = match map.get("git_work_branch") {
        None => Patch::Absent,
        Some(value) => {
            let shape_errors = fields::char_shape_errors(value, true, false);
            if !shape_errors.is_empty() {
                Patch::Invalid(message_violations(
                    Field::GitWorkBranch,
                    "git_work_branch",
                    shape_errors,
                ))
            } else {
                let coerced = fields::char_field_value(value);
                let errors = fields::branch_errors(&coerced);
                if errors.is_empty() {
                    Patch::Set(coerced)
                } else {
                    Patch::Invalid(message_violations(
                        Field::GitWorkBranch,
                        "git_work_branch",
                        errors,
                    ))
                }
            }
        }
    };
    if !change.git_work_branch.is_absent() {
        change.wire.set(Field::GitWorkBranch, "git_work_branch");
    }

    change.created_via = field_parse(
        Field::CreatedVia,
        "created_via",
        fields::parse_optional_char(map.get("created_via"), Some(32)),
    );
    if !change.created_via.is_absent() {
        change.wire.set(Field::CreatedVia, "created_via");
    }

    change.agent_executor = match map.get("agent_executor") {
        None => Patch::Absent,
        Some(Value::Null) => Patch::Set(None),
        Some(Value::String(text)) if text.is_empty() => Patch::Set(Some(String::new())),
        Some(value) => match fields::parse_drf_choice(value, AGENT_EXECUTORS) {
            Ok(choice) => Patch::Set(Some(choice.to_owned())),
            Err(message) => Patch::Invalid(message_violations(
                Field::AgentExecutor,
                "agent_executor",
                vec![message],
            )),
        },
    };
    if !change.agent_executor.is_absent() {
        change.wire.set(Field::AgentExecutor, "agent_executor");
    }

    change.work_type = field_parse(
        Field::WorkType,
        "work_type",
        fields::parse_optional_char(map.get("work_type"), Some(32)),
    );
    if !change.work_type.is_absent() {
        change.wire.set(Field::WorkType, "work_type");
    }

    let created_by = pk_field(
        map,
        Field::CreatedBy,
        "created_by",
        RefTarget::User,
        from_form,
        &mut refs,
    );
    change.created_by = created_by.value;
    if created_by.present {
        change.wire.set(Field::CreatedBy, "created_by");
    }
    let parent = pk_field(
        map,
        Field::Parent,
        "parent",
        RefTarget::IssueLive,
        from_form,
        &mut refs,
    );
    change.parent = map_pk_patch(parent.value, |id| IssueRef { id });
    if parent.present {
        change.wire.set(Field::Parent, "parent");
    }
    let state = pk_field(
        map,
        Field::State,
        "state",
        RefTarget::StateLive,
        from_form,
        &mut refs,
    );
    change.state = map_pk_patch(state.value, |id| StateRef { id });
    if state.present {
        change.wire.set(Field::State, "state");
    }
    let estimate_point = pk_field(
        map,
        Field::EstimatePoint,
        "estimate_point",
        RefTarget::EstimatePoint,
        from_form,
        &mut refs,
    );
    change.estimate_point = estimate_point.value;
    if estimate_point.present {
        change.wire.set(Field::EstimatePoint, "estimate_point");
    }

    let issue_type = pk_field(
        map,
        Field::Type,
        "type",
        RefTarget::IssueType,
        from_form,
        &mut refs,
    );
    let mut type_violations = Vec::new();
    let type_id_value = match type_id.value {
        Patch::Absent => None,
        Patch::Set(value) => Some(value),
        Patch::Invalid(violations) => {
            type_violations.extend(violations);
            None
        }
    };
    let type_value = match issue_type.value {
        Patch::Absent => None,
        Patch::Set(value) => Some(value),
        Patch::Invalid(violations) => {
            type_violations.extend(violations);
            None
        }
    };
    if !type_violations.is_empty() {
        let wire = type_violations
            .first()
            .and_then(|violation| violation.wire.clone())
            .unwrap_or_else(|| "type".to_owned());
        change.issue_type = Patch::Invalid(type_violations);
        change.wire.set(Field::Type, wire);
    } else if issue_type.present {
        if let Some(value) = type_value {
            change.issue_type = Patch::Set(value);
        }
        change.wire.set(Field::Type, "type");
    } else if type_id.present {
        if let Some(value) = type_id_value {
            change.issue_type = Patch::Set(value);
        }
        change.wire.set(Field::Type, "type_id");
    }

    let assigned_pod = pk_field(
        map,
        Field::AssignedPod,
        "assigned_pod",
        RefTarget::PodLive,
        from_form,
        &mut refs,
    );
    change.assigned_pod = map_pk_patch(assigned_pod.value, |id| PodRef { id });
    if assigned_pod.present {
        change.wire.set(Field::AssignedPod, "assigned_pod");
    }
    let assigned_runner = pk_field(
        map,
        Field::AssignedRunner,
        "assigned_runner",
        RefTarget::Runner,
        from_form,
        &mut refs,
    );
    change.assigned_runner = assigned_runner.value;
    if assigned_runner.present {
        change.wire.set(Field::AssignedRunner, "assigned_runner");
    }

    change.refs = refs;
    change
}

struct PkField {
    present: bool,
    value: Patch<Option<Uuid>>,
}

#[derive(Debug)]
struct PkProbe {
    id: Uuid,
    raw: String,
}

fn pk_field(
    map: &Map<String, Value>,
    field: Field,
    wire: &'static str,
    target: RefTarget,
    from_form: bool,
    refs: &mut Vec<RefCheck>,
) -> PkField {
    let Some(value) = map.get(wire) else {
        return PkField {
            present: false,
            value: Patch::Absent,
        };
    };
    if value.is_null() || (from_form && value == &Value::String(String::new())) {
        return PkField {
            present: true,
            value: Patch::Set(None),
        };
    }
    match parse_pk_input(value) {
        Ok(probe) => {
            refs.push(RefCheck {
                field,
                wire: wire.to_owned(),
                target,
                id: probe.id,
                echo: probe.raw,
                index: None,
            });
            PkField {
                present: true,
                value: Patch::Set(Some(probe.id)),
            }
        }
        Err(message) => PkField {
            present: true,
            value: Patch::Invalid(message_violations(field, wire, vec![message])),
        },
    }
}

fn parse_pk_input(value: &Value) -> Result<PkProbe, String> {
    if value.is_boolean() {
        return Err("Incorrect type. Expected pk value, received bool.".to_owned());
    }
    match fields::parse_uuid_input(value) {
        Ok(id) => Ok(PkProbe {
            id,
            raw: match value {
                Value::String(text) => text.clone(),
                _ => fields::py_repr(value),
            },
        }),
        Err(()) => Err(fields::invalid_uuid_message(value)),
    }
}

enum ListParse {
    Value(Vec<PkProbe>),
    Messages(Vec<String>),
    Indexed(Vec<(usize, Vec<String>)>),
}

fn parse_pk_list(value: &Value) -> ListParse {
    match value {
        Value::Array(items) => {
            let mut probes = Vec::with_capacity(items.len());
            let mut failures: Vec<(usize, Vec<String>)> = Vec::new();
            for (index, item) in items.iter().enumerate() {
                match parse_pk_input(item) {
                    Ok(probe) => probes.push(probe),
                    Err(message) => failures.push((index, vec![message])),
                }
            }
            if failures.is_empty() {
                ListParse::Value(probes)
            } else {
                ListParse::Indexed(failures)
            }
        }
        Value::Null => ListParse::Messages(vec!["This field may not be null.".to_owned()]),
        _ => ListParse::Messages(vec![format!(
            "Expected a list of items but got type \"{}\".",
            fields::json_type_name(value)
        )]),
    }
}

/// The normalized activity body for one v1 write: form `assignees`/`labels`
/// arrays project to their last scalar (what `QueryDict.dict()` exposed to
/// the old serializer), then markdown/legacy description inputs are
/// converted the way the views normalized them before saving. Validation
/// and the write itself consume [`issue_change`]; this image is only what
/// the activity jobs store.
pub fn activity_body(body: &WireBody<'_>) -> Value {
    use crate::operations::legacy::issues::markdown_to_html_port;
    use crate::v1_work_items::shape_issue::{
        normalize_description_input, LegacyInput, MarkdownInput, NormalizeAction,
    };

    let mut data = body.value.clone();
    if body.is_html {
        if let Value::Object(map) = &mut data {
            for key in SKIP_BLANK_FIELDS {
                if map.get(*key) == Some(&Value::String(String::new())) {
                    map.remove(*key);
                }
            }
            pidash_compat::http::project_list_scalars(map, &["assignees", "labels"]);
        }
    }
    let Value::Object(map) = &data else {
        return data;
    };
    let markdown = match map.get("description_markdown") {
        None => MarkdownInput::Absent,
        Some(Value::Null) => MarkdownInput::Null,
        Some(Value::String(text)) => MarkdownInput::Text(text),
        Some(_) => MarkdownInput::NonString,
    };
    let legacy = match map.get("description") {
        None => LegacyInput::Absent,
        Some(Value::Null) => LegacyInput::Null,
        Some(Value::String(text)) => LegacyInput::Text(text),
        Some(_) => LegacyInput::NonString,
    };
    let html_present = map.contains_key("description_html");
    match normalize_description_input(markdown, legacy, html_present, &markdown_to_html_port) {
        Ok(outcome) => {
            let Value::Object(next) = &mut data else {
                return data;
            };
            match outcome.action {
                NormalizeAction::Unchanged => {}
                NormalizeAction::DropKeys => {
                    next.shift_remove("description_markdown");
                    next.shift_remove("description");
                }
                NormalizeAction::SetHtml(html) => {
                    next.shift_remove("description_markdown");
                    next.shift_remove("description");
                    next.insert("description_html".to_owned(), Value::String(html));
                }
            }
            data
        }
        // The operation's description validation reports the same error
        // before any activity is written; keep the projected body for the
        // caller's payload construction.
        Err(_) => data,
    }
}

fn list_field(
    map: &Map<String, Value>,
    field: Field,
    wire: &'static str,
    target: RefTarget,
    refs: &mut Vec<RefCheck>,
) -> Patch<Vec<Uuid>> {
    let Some(value) = map.get(wire) else {
        return Patch::Absent;
    };
    match parse_pk_list(value) {
        ListParse::Value(probes) => {
            let mut ids = Vec::with_capacity(probes.len());
            for (index, probe) in probes.iter().enumerate() {
                refs.push(RefCheck {
                    field,
                    wire: wire.to_owned(),
                    target,
                    id: probe.id,
                    echo: probe.raw.clone(),
                    index: Some(index),
                });
                ids.push(probe.id);
            }
            Patch::Set(ids)
        }
        ListParse::Messages(messages) => Patch::Invalid(message_violations(field, wire, messages)),
        ListParse::Indexed(failures) => {
            let indexed: BTreeMap<usize, Vec<String>> = failures.into_iter().collect();
            Patch::Invalid(indexed_violations(field, wire, indexed))
        }
    }
}

fn field_parse<T>(field: Field, wire: &'static str, parsed: FieldParse<T>) -> Patch<T> {
    match parsed {
        FieldParse::Absent => Patch::Absent,
        FieldParse::Value(value) => Patch::Set(value),
        FieldParse::Errors(messages) => Patch::Invalid(message_violations(field, wire, messages)),
    }
}

fn int_optional(
    map: &Map<String, Value>,
    field: Field,
    wire: &'static str,
    from_form: bool,
    allow_null: bool,
    min_max: Option<(i64, i64)>,
) -> Patch<Option<i64>> {
    field_parse(
        field,
        wire,
        fields::parse_optional_int(map.get(wire), from_form, allow_null, min_max),
    )
}

fn map_pk_patch<T>(patch: Patch<Option<Uuid>>, map: impl FnOnce(Uuid) -> T) -> Patch<Option<T>> {
    match patch {
        Patch::Absent => Patch::Absent,
        Patch::Set(value) => Patch::Set(value.map(map)),
        Patch::Invalid(violations) => Patch::Invalid(violations),
    }
}

/// `normalize_view_body`/`normalize_description_input` precedence: a
/// non-null markdown key (or the legacy `description` key when no
/// `description_html` is present) becomes [`Description::Markdown`] for the
/// operation to convert; otherwise the normalized body's
/// `description_html` is parsed as a v1 `TextField`.
fn description_field(map: &Map<String, Value>) -> (Patch<Description>, Option<&'static str>) {
    match map.get("description_markdown") {
        Some(Value::String(text)) => {
            return (
                Patch::Set(Description::Markdown(text.clone())),
                Some("description_markdown"),
            );
        }
        Some(value) if !value.is_null() => {
            return (
                Patch::Invalid(message_violations(
                    Field::Description,
                    "description_markdown",
                    vec!["Must be a string.".to_owned()],
                )),
                Some("description_markdown"),
            );
        }
        _ => {}
    }
    let html_present = map.contains_key("description_html");
    if !html_present {
        if let Some(Value::String(text)) = map.get("description") {
            return (
                Patch::Set(Description::Markdown(text.clone())),
                Some("description_markdown"),
            );
        }
        return (Patch::Absent, None);
    }
    match map.get("description_html") {
        None => (Patch::Absent, None),
        Some(value) => {
            let errors = fields::char_field_errors(value, true, false, None);
            if errors.is_empty() {
                (
                    Patch::Set(Description::Html(fields::char_field_value(value))),
                    Some("description_html"),
                )
            } else {
                (
                    Patch::Invalid(message_violations(
                        Field::Description,
                        "description_html",
                        errors,
                    )),
                    Some("description_html"),
                )
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::operations::fields as kernel;
    use serde_json::json;
    use std::str::FromStr;

    fn utc() -> (Tz, &'static str) {
        (Tz::UTC, "UTC")
    }

    fn change(value: Value) -> IssueChange {
        let (tz, name) = utc();
        issue_change(&WireBody::json(&value), &tz, name)
    }

    fn form(value: Value) -> IssueChange {
        let (tz, name) = utc();
        issue_change(&WireBody::form(&value), &tz, name)
    }

    fn errors<T>(patch: &Patch<T>) -> Vec<String> {
        patch
            .violations()
            .iter()
            .map(|violation| violation.message.clone().unwrap_or_default())
            .collect()
    }

    fn indexed_errors<T>(patch: &Patch<T>) -> Vec<(Option<usize>, String)> {
        patch
            .violations()
            .iter()
            .map(|violation| {
                (
                    violation.index,
                    violation.message.clone().unwrap_or_default(),
                )
            })
            .collect()
    }

    #[test]
    fn every_v1_writable_column_maps_to_one_typed_patch() {
        let ids: Vec<Uuid> = (1..=12).map(Uuid::from_u128).collect();
        let body = json!({
            "assignees": [ids[0]],
            "labels": [ids[1]],
            "type_id": ids[2],
            "deleted_at": "2026-01-02T03:04:05Z",
            "point": 3,
            "name": "  Renamed  ",
            "description_markdown": "# Hi",
            "description_html": "<p>ignored</p>",
            "priority": "high",
            "complexity_score": 7,
            "start_date": "2026-01-02",
            "target_date": "2026-02-02",
            "sequence_id": 42,
            "sort_order": 1.5,
            "completed_at": "2026-01-03T00:00:00Z",
            "archived_at": "2026-01-04",
            "is_draft": true,
            "external_source": "gh",
            "external_id": "99",
            "git_work_branch": "feat/x",
            "created_via": "web",
            "agent_executor": "local_runner",
            "work_type": "general",
            "created_by": ids[4],
            "parent": ids[5],
            "state": ids[6],
            "estimate_point": ids[7],
            "type": ids[3],
            "assigned_pod": ids[8],
            "assigned_runner": ids[9],
        });
        let c = change(body);
        assert_eq!(c.assignees, Patch::Set(vec![ids[0]]));
        assert_eq!(c.labels, Patch::Set(vec![ids[1]]));
        assert_eq!(c.issue_type, Patch::Set(Some(ids[3])));
        assert_eq!(
            c.description,
            Patch::Set(Description::Markdown("# Hi".to_owned()))
        );
        assert_eq!(
            c.deleted_at,
            Patch::Set(Some("2026-01-02T03:04:05Z".parse().unwrap()))
        );
        assert_eq!(c.point, Patch::Set(Some(3)));
        assert_eq!(c.name, Patch::Set("Renamed".to_owned()));
        assert_eq!(c.priority, Patch::Set(Priority::High));
        assert_eq!(c.complexity_score, Patch::Set(7));
        assert_eq!(
            c.start_date,
            Patch::Set(Some(chrono::NaiveDate::from_ymd_opt(2026, 1, 2).unwrap()))
        );
        assert_eq!(
            c.target_date,
            Patch::Set(Some(chrono::NaiveDate::from_ymd_opt(2026, 2, 2).unwrap()))
        );
        assert_eq!(
            c.sequence_id,
            Patch::Set(SequenceId {
                value: 42,
                overflow: false
            })
        );
        assert_eq!(c.sort_order, Patch::Set(1.5));
        assert_eq!(
            c.completed_at,
            Patch::Set(Some("2026-01-03T00:00:00Z".parse().unwrap()))
        );
        assert_eq!(
            c.archived_at,
            Patch::Set(Some(chrono::NaiveDate::from_ymd_opt(2026, 1, 4).unwrap()))
        );
        assert_eq!(c.is_draft, Patch::Set(true));
        assert_eq!(c.external_source, Patch::Set(Some("gh".to_owned())));
        assert_eq!(c.external_id, Patch::Set(Some("99".to_owned())));
        assert_eq!(c.git_work_branch, Patch::Set("feat/x".to_owned()));
        assert_eq!(c.created_via, Patch::Set(Some("web".to_owned())));
        assert_eq!(
            c.agent_executor,
            Patch::Set(Some("local_runner".to_owned()))
        );
        assert_eq!(c.work_type, Patch::Set(Some("general".to_owned())));
        assert_eq!(c.created_by, Patch::Set(Some(ids[4])));
        assert_eq!(c.parent, Patch::Set(Some(IssueRef { id: ids[5] })));
        assert_eq!(c.state, Patch::Set(Some(StateRef { id: ids[6] })));
        assert_eq!(c.estimate_point, Patch::Set(Some(ids[7])));
        assert_eq!(c.assigned_pod, Patch::Set(Some(PodRef { id: ids[8] })));
        assert_eq!(c.assigned_runner, Patch::Set(Some(ids[9])));
        assert_eq!(c.wire.get(Field::Description), Some("description_markdown"));
        assert_eq!(c.wire.get(Field::Type), Some("type"));
        // Refs ride FIELDS_IN_ORDER, with the v1 live scopes.
        let refs: Vec<_> = c
            .refs
            .iter()
            .map(|r| (r.field, r.wire.as_str(), r.target, r.index))
            .collect();
        assert_eq!(
            refs,
            vec![
                (Field::Assignees, "assignees", RefTarget::User, Some(0)),
                (Field::Labels, "labels", RefTarget::Label, Some(0)),
                (Field::Type, "type_id", RefTarget::IssueType, None),
                (Field::CreatedBy, "created_by", RefTarget::User, None),
                (Field::Parent, "parent", RefTarget::IssueLive, None),
                (Field::State, "state", RefTarget::StateLive, None),
                (
                    Field::EstimatePoint,
                    "estimate_point",
                    RefTarget::EstimatePoint,
                    None
                ),
                (Field::Type, "type", RefTarget::IssueType, None),
                (Field::AssignedPod, "assigned_pod", RefTarget::PodLive, None),
                (
                    Field::AssignedRunner,
                    "assigned_runner",
                    RefTarget::Runner,
                    None
                ),
            ]
        );
    }

    #[test]
    fn form_list_fields_reach_the_list_parser() {
        // DR-32: form `assignees`/`labels` arrays reach validation as
        // arrays, exactly like JSON; invalid items are indexed errors.
        let c = form(json!({
            "assignees": ["a", "b"],
            "labels": [],
        }));
        let indexed: Vec<_> = c
            .assignees
            .violations()
            .iter()
            .map(|v| (v.index, v.wire.as_deref(), v.message.as_deref()))
            .collect();
        assert_eq!(
            indexed,
            vec![
                (
                    Some(0),
                    Some("assignees"),
                    Some("\u{201c}a\u{201d} is not a valid UUID.")
                ),
                (
                    Some(1),
                    Some("assignees"),
                    Some("\u{201c}b\u{201d} is not a valid UUID.")
                ),
            ]
        );
        assert_eq!(c.labels, Patch::Set(Vec::new()));

        let id = Uuid::from_u128(1);
        let c = form(json!({"labels": [id.to_string()]}));
        assert_eq!(c.labels, Patch::Set(vec![id]));
        assert_eq!(c.refs.len(), 1);
        assert_eq!(c.refs[0].field, Field::Labels);
        assert_eq!(c.refs[0].wire, "labels");
        assert_eq!(c.refs[0].index, Some(0));
    }

    #[test]
    fn activity_body_projects_form_lists_and_normalizes_descriptions() {
        let id = Uuid::from_u128(1).to_string();
        let value = json!({
            "labels": [id],
            "description_markdown": "hello markdown",
        });
        let form_body = activity_body(&WireBody::form(&value));
        assert_eq!(form_body["labels"], Value::String(id.clone()));
        assert_eq!(
            form_body["description_html"],
            Value::String(
                crate::operations::legacy::issues::markdown_to_html_port("hello markdown")
                    .expect("converts")
            )
        );
        assert!(form_body.get("description_markdown").is_none());

        // JSON keeps the array and still normalizes the markdown channel.
        let json_body = activity_body(&WireBody::json(&value));
        assert_eq!(json_body["labels"], json!([id]));
        assert!(json_body.get("description_markdown").is_none());
        assert!(json_body["description_html"]
            .as_str()
            .is_some_and(|html| html.contains("hello markdown")));

        // Legacy `description` converts only without `description_html`;
        // null markdown drops the keys.
        let legacy = activity_body(&WireBody::json(&json!({"description": "legacy"})));
        assert!(legacy.get("description").is_none());
        assert!(legacy["description_html"].as_str().is_some());
        let dropped = activity_body(&WireBody::json(&json!({
            "description_markdown": null,
            "description": 5,
        })));
        assert_eq!(dropped, json!({}));
    }

    #[test]
    fn form_skips_blank_non_allow_blank_scalars_but_json_errors() {
        let c = form(json!({
            "priority": "",
            "complexity_score": "",
            "sequence_id": "",
            "sort_order": "",
            "is_draft": "",
        }));
        assert!(c.priority.is_absent());
        assert!(c.complexity_score.is_absent());
        assert!(c.sequence_id.is_absent());
        assert!(c.sort_order.is_absent());
        assert!(c.is_draft.is_absent());

        let c = change(json!({
            "priority": "",
            "complexity_score": "",
            "sequence_id": "",
            "sort_order": "",
            "is_draft": "",
        }));
        assert_eq!(errors(&c.priority), vec!["\"\" is not a valid choice."]);
        assert_eq!(
            errors(&c.complexity_score),
            vec!["A valid integer is required."]
        );
        assert_eq!(errors(&c.sequence_id), vec!["A valid integer is required."]);
        assert_eq!(errors(&c.sort_order), vec!["A valid number is required."]);
        assert_eq!(errors(&c.is_draft), vec!["Must be a valid boolean."]);
    }

    #[test]
    fn description_precedence_matches_normalize_view_body() {
        // Markdown string wins even when description_html is unusable.
        let c = change(json!({
            "description_markdown": "**md**",
            "description_html": ["bad"],
        }));
        assert_eq!(
            c.description,
            Patch::Set(Description::Markdown("**md**".to_owned()))
        );
        assert_eq!(c.wire.get(Field::Description), Some("description_markdown"));

        // A non-string markdown key is the 400 description_markdown error.
        let c = change(json!({"description_markdown": 5, "description_html": "<p>x</p>"}));
        assert_eq!(errors(&c.description), vec!["Must be a string."]);
        assert_eq!(
            c.description.violations()[0].wire.as_deref(),
            Some("description_markdown")
        );

        // Null markdown falls back to the legacy description key.
        let c = change(json!({"description_markdown": null, "description": "legacy"}));
        assert_eq!(
            c.description,
            Patch::Set(Description::Markdown("legacy".to_owned()))
        );
        assert_eq!(c.wire.get(Field::Description), Some("description_markdown"));

        // HTML present suppresses the legacy description key.
        let c = change(json!({"description": "legacy", "description_html": "<p>x</p>"}));
        assert_eq!(
            c.description,
            Patch::Set(Description::Html("<p>x</p>".to_owned()))
        );
        assert_eq!(c.wire.get(Field::Description), Some("description_html"));

        // A non-string legacy description is silently dropped.
        let c = change(json!({"description": 42}));
        assert!(c.description.is_absent());

        // HTML null errors after the legacy key was suppressed.
        let c = change(json!({"description": "legacy", "description_html": null}));
        assert_eq!(errors(&c.description), vec!["This field may not be null."]);
        assert_eq!(c.wire.get(Field::Description), Some("description_html"));

        // HTML numbers coerce and strings trim, like the v1 TextField.
        let c = change(json!({"description_html": 5}));
        assert_eq!(c.description, Patch::Set(Description::Html("5".to_owned())));
        let c = change(json!({"description_html": "  <p>x</p>  "}));
        assert_eq!(
            c.description,
            Patch::Set(Description::Html("<p>x</p>".to_owned()))
        );
        let c = change(json!({"description_html": true}));
        assert_eq!(errors(&c.description), vec!["Not a valid string."]);
    }

    #[test]
    fn twin_type_keys_keep_errors_and_second_value_wins() {
        let a = Uuid::from_u128(1);
        let b = Uuid::from_u128(2);
        let c = change(json!({"type_id": a, "type": null}));
        assert_eq!(c.issue_type, Patch::Set(None));
        assert_eq!(c.wire.get(Field::Type), Some("type"));
        let c = change(json!({"type_id": a, "type": b}));
        assert_eq!(c.issue_type, Patch::Set(Some(b)));
        let c = change(json!({"type_id": null}));
        assert_eq!(c.issue_type, Patch::Set(None));
        assert_eq!(c.wire.get(Field::Type), Some("type_id"));

        let c = change(json!({"type_id": "bad", "type": b}));
        let Patch::Invalid(violations) = &c.issue_type else {
            panic!("expected invalid type");
        };
        assert_eq!(violations.len(), 1);
        assert_eq!(violations[0].wire.as_deref(), Some("type_id"));
        assert_eq!(
            violations[0].message.as_deref(),
            Some("“bad” is not a valid UUID.")
        );

        let c = change(json!({"type_id": "bad", "type": false}));
        let Patch::Invalid(violations) = &c.issue_type else {
            panic!("expected invalid type");
        };
        let keyed: Vec<_> = violations
            .iter()
            .map(|v| (v.wire.as_deref(), v.message.as_deref()))
            .collect();
        assert_eq!(
            keyed,
            vec![
                (Some("type_id"), Some("“bad” is not a valid UUID.")),
                (
                    Some("type"),
                    Some("Incorrect type. Expected pk value, received bool.")
                ),
            ]
        );
        assert_eq!(c.wire.get(Field::Type), Some("type_id"));
    }

    #[test]
    fn optional_pk_blank_form_null_and_json_errors() {
        let id = Uuid::from_u128(1);
        let c = form(json!({
            "state": "",
            "parent": "",
            "assigned_pod": "",
            "assigned_runner": "",
            "created_by": "",
            "estimate_point": "",
        }));
        assert_eq!(c.state, Patch::Set(None));
        assert_eq!(c.parent, Patch::Set(None));
        assert_eq!(c.assigned_pod, Patch::Set(None));
        assert_eq!(c.assigned_runner, Patch::Set(None));
        assert_eq!(c.created_by, Patch::Set(None));
        assert_eq!(c.estimate_point, Patch::Set(None));
        assert!(c.refs.is_empty());

        let c = change(json!({"state": "", "parent": true, "assigned_pod": 0}));
        assert_eq!(errors(&c.state), vec!["“” is not a valid UUID."]);
        assert_eq!(
            errors(&c.parent),
            vec!["Incorrect type. Expected pk value, received bool."]
        );
        assert_eq!(c.assigned_pod, Patch::Set(Some(PodRef { id: Uuid::nil() })));
        let pod_ref = c
            .refs
            .iter()
            .find(|r| r.field == Field::AssignedPod)
            .unwrap();
        assert_eq!(pod_ref.echo, "0");
        assert_eq!(pod_ref.target, RefTarget::PodLive);

        let c = change(json!({"state": id, "parent": null}));
        assert_eq!(c.state, Patch::Set(Some(StateRef { id })));
        assert_eq!(c.parent, Patch::Set(None));
    }

    #[test]
    fn list_items_carry_indexed_errors_and_refs() {
        let id = Uuid::from_u128(1);
        let other = Uuid::from_u128(2);
        let c = change(json!({"assignees": [id, other]}));
        assert_eq!(c.assignees, Patch::Set(vec![id, other]));
        let refs: Vec<_> = c
            .refs
            .iter()
            .map(|r| (r.index, r.id, r.echo.as_str(), r.target))
            .collect();
        assert_eq!(
            refs,
            vec![
                (Some(0), id, id.to_string().as_str(), RefTarget::User),
                (Some(1), other, other.to_string().as_str(), RefTarget::User),
            ]
        );

        let c = change(json!({"labels": [id, "nope", null]}));
        assert_eq!(
            indexed_errors(&c.labels),
            vec![
                (Some(1), "“nope” is not a valid UUID.".to_owned()),
                (Some(2), "“None” is not a valid UUID.".to_owned()),
            ]
        );
        assert_eq!(c.labels.violations()[0].wire.as_deref(), Some("labels"));
        assert!(c.refs.is_empty());

        let c = change(json!({"labels": "not a list"}));
        assert_eq!(
            errors(&c.labels),
            vec!["Expected a list of items but got type \"str\"."]
        );
        let c = change(json!({"labels": null}));
        assert_eq!(errors(&c.labels), vec!["This field may not be null."]);
    }

    #[test]
    fn scalar_errors_match_the_existing_v1_kernel() {
        let direct_char = kernel::char_field_errors(&json!("   "), false, false, Some(255));
        assert_eq!(direct_char, vec!["This field may not be blank."]);
        let c = change(json!({"name": "   "}));
        assert_eq!(errors(&c.name), direct_char);

        let long = "a".repeat(256);
        let direct = kernel::char_field_errors(&json!(long), false, false, Some(255));
        let c = change(json!({"name": "a".repeat(256)}));
        assert_eq!(errors(&c.name), direct);

        let direct = kernel::char_field_errors(&json!("a\u{0}b"), false, false, Some(255));
        let c = change(json!({"name": "a\u{0}b"}));
        assert_eq!(errors(&c.name), direct);
        assert_eq!(errors(&c.name), vec!["Null characters are not allowed."]);

        let c = change(json!({"name": null}));
        assert_eq!(errors(&c.name), vec!["This field may not be null."]);
        let c = form(json!({"name": ""}));
        assert_eq!(errors(&c.name), vec!["This field may not be blank."]);
    }

    #[test]
    fn integer_bounds_null_and_form_blanks_match_the_kernel() {
        let c = change(json!({"point": null, "complexity_score": null}));
        assert_eq!(c.point, Patch::Set(None));
        assert_eq!(
            errors(&c.complexity_score),
            vec!["This field may not be null."]
        );

        let c = form(json!({"point": "", "complexity_score": ""}));
        assert_eq!(c.point, Patch::Set(None));
        assert!(c.complexity_score.is_absent());

        let c = change(json!({"point": 13, "complexity_score": -1}));
        assert_eq!(
            errors(&c.point),
            vec!["Ensure this value is less than or equal to 12."]
        );
        assert_eq!(
            errors(&c.complexity_score),
            vec!["Ensure this value is greater than or equal to 0."]
        );

        let c = change(json!({"point": "3.0"}));
        assert_eq!(c.point, Patch::Set(Some(3)));
        let c = change(json!({"point": "abc"}));
        assert_eq!(errors(&c.point), vec!["A valid integer is required."]);
    }

    #[test]
    fn sequence_overflow_rides_the_typed_value() {
        let c = change(json!({"sequence_id": "9999999999999999999999999"}));
        match c.sequence_id {
            Patch::Set(sequence) => assert!(sequence.overflow),
            other => panic!("expected sequence value, got {other:?}"),
        }
        let c = change(json!({"sequence_id": null}));
        assert_eq!(errors(&c.sequence_id), vec!["This field may not be null."]);
    }

    #[test]
    fn dates_and_datetimes_follow_v1_form_and_json_arms() {
        let c = form(json!({"start_date": "", "completed_at": ""}));
        assert_eq!(c.start_date, Patch::Set(None));
        assert_eq!(c.completed_at, Patch::Set(None));

        let c = change(json!({"start_date": "2026-13-01", "completed_at": "nope"}));
        assert_eq!(errors(&c.start_date), vec![kernel::DATE_INVALID_MESSAGE]);
        assert_eq!(
            errors(&c.completed_at),
            vec![kernel::DATETIME_INVALID_MESSAGE]
        );

        let berlin = Tz::from_str("Europe/Berlin").unwrap();
        let c = issue_change(
            &WireBody::json(&json!({"completed_at": "2026-01-02T03:04:05"})),
            &berlin,
            "Europe/Berlin",
        );
        assert_eq!(
            c.completed_at,
            Patch::Set(Some("2026-01-02T02:04:05Z".parse().unwrap()))
        );
    }

    #[test]
    fn char_choice_bool_float_and_branch_fields_use_v1_kernel_rules() {
        let c = change(json!({
            "external_source": "",
            "external_id": 5,
            "created_via": "web",
            "work_type": 42,
            "agent_executor": "",
            "git_work_branch": "   ",
            "priority": "bogus",
            "is_draft": "yes",
            "sort_order": "2.5",
        }));
        assert_eq!(c.external_source, Patch::Set(Some(String::new())));
        assert_eq!(c.external_id, Patch::Set(Some("5".to_owned())));
        assert_eq!(c.created_via, Patch::Set(Some("web".to_owned())));
        assert_eq!(c.work_type, Patch::Set(Some("42".to_owned())));
        assert_eq!(c.agent_executor, Patch::Set(Some(String::new())));
        assert_eq!(c.git_work_branch, Patch::Set(String::new()));
        assert_eq!(
            errors(&c.priority),
            vec!["\"bogus\" is not a valid choice."]
        );
        assert_eq!(c.is_draft, Patch::Set(true));
        assert_eq!(c.sort_order, Patch::Set(2.5));

        let c = change(json!({"agent_executor": null, "work_type": null}));
        assert_eq!(c.agent_executor, Patch::Set(None));
        assert_eq!(c.work_type, Patch::Set(None));
        let c = change(json!({"agent_executor": "bogus"}));
        assert_eq!(
            errors(&c.agent_executor),
            vec!["\"bogus\" is not a valid choice."]
        );

        let branch = format!("!{}\u{0}", "a".repeat(128));
        let direct = kernel::branch_errors(&branch);
        assert_eq!(direct.len(), 3);
        let c = change(json!({"git_work_branch": branch}));
        assert_eq!(errors(&c.git_work_branch), direct);
        let c = change(json!({"git_work_branch": null}));
        assert_eq!(
            errors(&c.git_work_branch),
            vec!["This field may not be null."]
        );

        let c = change(json!({
            "sort_order": null,
            "is_draft": null,
        }));
        assert_eq!(errors(&c.sort_order), vec!["This field may not be null."]);
        assert_eq!(errors(&c.is_draft), vec!["This field may not be null."]);

        let c = change(json!({
            "external_source": true,
            "created_via": "x".repeat(33),
        }));
        assert_eq!(errors(&c.external_source), vec!["Not a valid string."]);
        assert_eq!(
            errors(&c.created_via),
            vec!["Ensure this field has no more than 32 characters."]
        );
    }

    #[test]
    fn non_object_body_is_a_body_error() {
        let c = change(json!([]));
        assert_eq!(c.body_errors.len(), 1);
        assert_eq!(c.body_errors[0].wire.as_deref(), Some("non_field_errors"));
        assert_eq!(
            c.body_errors[0].message.as_deref(),
            Some("Invalid data. Expected a dictionary, but got list.")
        );
        let c = change(json!(7));
        assert_eq!(
            c.body_errors[0].message.as_deref(),
            Some("Invalid data. Expected a dictionary, but got int.")
        );
    }

    #[test]
    fn empty_json_and_unknown_keys_ignore_read_only_fields() {
        let c = change(json!({
            "id": Uuid::from_u128(1),
            "url": "http://example",
            "description_binary": "x",
            "created_at": "2026-01-01T00:00:00Z",
            "updated_by": null,
            "project": Uuid::from_u128(2),
            "workspace": Uuid::from_u128(3),
            "bogus": 1,
        }));
        assert!(c.is_empty());
        assert!(c.body_errors.is_empty());
        assert!(c.refs.is_empty());
    }
}

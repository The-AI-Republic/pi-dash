//! Web wire adapter for the typed issue change.
//!
//! Maps `IssueCreateSerializer` field names onto [`IssueChange`] using the
//! shared web field kernel (`operations::fields::web`). The field pass
//! order, HTML-form `get_value` rules, twin-key precedence (`state`/`state_id`
//! and `parent`/`parent_id`), upload handling and DRF-compatible messages
//! follow the existing web field pass; no database probe runs here, so
//! parsed references ride [`IssueChange::refs`] for the operation.

use chrono::{NaiveDate, Utc};
use chrono_tz::Tz;
use serde_json::{Map, Value};
use uuid::Uuid;

use crate::operations::error::{Field, FieldViolation};
use crate::operations::fields::web::{self, IntegerValue, ListOutcome};
use crate::operations::issue::change::{
    indexed_violations, message_violations, violation, Description, IssueChange, IssueRef, Patch,
    PodRef, Priority, RefCheck, RefTarget, SequenceId, StateRef, WireBody, WireNames,
};

const HTML_FALSE: Value = Value::Bool(false);
/// `git_work_branch` model `RegexValidator` message (same as the field pass).
const BRANCH_MESSAGE: &str = "Branch name may contain only letters, numbers, and . _ / -";

/// The web adapter for PATCH / partial update.
pub fn issue_change(body: &WireBody<'_>, timezone: &Tz) -> IssueChange {
    issue_change_with_partial(body, timezone, true)
}

/// The web adapter for a full update (PUT): `name` is required and an
/// HTML-form missing boolean defaults to false.
pub fn issue_change_full(body: &WireBody<'_>, timezone: &Tz) -> IssueChange {
    issue_change_with_partial(body, timezone, false)
}

fn issue_change_with_partial(body: &WireBody<'_>, timezone: &Tz, partial: bool) -> IssueChange {
    let ctx = WebContext {
        map: body.value.as_object(),
        is_html: body.is_html,
        upload_keys: body.upload_keys,
    };
    let mut change = IssueChange::default();
    let mut refs: Vec<RefCheck> = Vec::new();

    // FIELD_TABLE order: state_id, parent_id, assigned_pod_id,
    // assigned_runner_id, label_ids, assignee_ids, deleted_at, point, name,
    // description_json, description_html, description_stripped, priority,
    // complexity_score, start_date, target_date, sequence_id, sort_order,
    // completed_at, archived_at, is_draft, external_source, external_id,
    // git_work_branch, created_via, agent_executor, work_type, parent,
    // state, estimate_point, type.
    let state_id = web_pk_key(
        &ctx,
        Field::State,
        "state_id",
        true,
        partial,
        RefTarget::StateAll,
        &mut refs,
    );
    let parent_id = web_pk_key(
        &ctx,
        Field::Parent,
        "parent_id",
        true,
        partial,
        RefTarget::IssueAll,
        &mut refs,
    );
    let assigned_pod = web_pk_key(
        &ctx,
        Field::AssignedPod,
        "assigned_pod_id",
        true,
        partial,
        RefTarget::PodAll,
        &mut refs,
    );
    let assigned_runner = web_pk_key(
        &ctx,
        Field::AssignedRunner,
        "assigned_runner_id",
        true,
        partial,
        RefTarget::Runner,
        &mut refs,
    );
    let labels = web_uuid_list(
        &ctx,
        Field::Labels,
        "label_ids",
        partial,
        RefTarget::Label,
        &mut refs,
    );
    let assignees = web_uuid_list(
        &ctx,
        Field::Assignees,
        "assignee_ids",
        partial,
        RefTarget::User,
        &mut refs,
    );

    change.deleted_at = nullable(
        &ctx,
        Field::DeletedAt,
        "deleted_at",
        Shape::DateTime,
        partial,
        |raw| parse_datetime(raw, timezone),
    );
    change.point = nullable(
        &ctx,
        Field::Point,
        "point",
        Shape::Integer,
        partial,
        |raw| parse_integer_in(raw, 0, 12).map(|n| n as i32),
    );
    change.name = non_null(
        &ctx,
        Field::Name,
        "name",
        Shape::Char { allow_blank: false },
        partial,
        !partial,
        |raw| parse_char_shape(raw, Some(255), false, false),
    );
    let json_patch: Patch<Value> = non_null(
        &ctx,
        Field::Description,
        "description_json",
        Shape::Json,
        partial,
        false,
        web::parse_json_value,
    );
    let html_patch: Patch<String> = non_null(
        &ctx,
        Field::Description,
        "description_html",
        Shape::Char { allow_blank: true },
        partial,
        false,
        |raw| parse_char_shape(raw, None, true, false),
    );
    let json_sent = !json_patch.is_absent();
    let html_sent = !html_patch.is_absent();
    let mut description_errors = Vec::new();
    let json_value = match json_patch {
        Patch::Absent => None,
        Patch::Set(value) => Some(value),
        Patch::Invalid(violations) => {
            description_errors.extend(violations);
            None
        }
    };
    let html_value = match html_patch {
        Patch::Absent => None,
        Patch::Set(value) => Some(value),
        Patch::Invalid(violations) => {
            description_errors.extend(violations);
            None
        }
    };
    change.description = if !description_errors.is_empty() {
        Patch::Invalid(description_errors)
    } else {
        match (html_value, json_value) {
            (Some(html), Some(json)) => Patch::Set(Description::HtmlJson { html, json }),
            (Some(html), None) => Patch::Set(Description::Html(html)),
            (None, Some(json)) => Patch::Set(Description::Json(json)),
            (None, None) => Patch::Absent,
        }
    };
    if html_sent {
        change.wire.set(Field::Description, "description_html");
    } else if json_sent {
        change.wire.set(Field::Description, "description_json");
    }

    change.description_stripped = nullable(
        &ctx,
        Field::DescriptionStripped,
        "description_stripped",
        Shape::Char { allow_blank: true },
        partial,
        |raw| parse_char_shape(raw, None, true, false),
    );
    change.priority = non_null(
        &ctx,
        Field::Priority,
        "priority",
        Shape::Choice { allow_blank: false },
        partial,
        false,
        parse_priority,
    );
    change.complexity_score = non_null(
        &ctx,
        Field::ComplexityScore,
        "complexity_score",
        Shape::Integer,
        partial,
        false,
        |raw| parse_integer_in(raw, 0, 10).map(|n| n as i32),
    );
    change.start_date = nullable(
        &ctx,
        Field::StartDate,
        "start_date",
        Shape::Date,
        partial,
        parse_date,
    );
    change.target_date = nullable(
        &ctx,
        Field::TargetDate,
        "target_date",
        Shape::Date,
        partial,
        parse_date,
    );
    change.sequence_id = non_null(
        &ctx,
        Field::SequenceId,
        "sequence_id",
        Shape::Integer,
        partial,
        false,
        |raw| {
            parse_integer_in(raw, i64::from(i32::MIN), i64::from(i32::MAX)).map(|value| {
                SequenceId {
                    value,
                    overflow: false,
                }
            })
        },
    );
    change.sort_order = non_null(
        &ctx,
        Field::SortOrder,
        "sort_order",
        Shape::Float,
        partial,
        false,
        web::parse_float,
    );
    // `completed_at` input is parsed (invalid input still 400s) but never
    // applied: Django's save hook recomputes it from the state group, and
    // DIFF-62 keeps the stored stamp unless the group changes (DR-37).
    change.completed_at = match nullable(
        &ctx,
        Field::CompletedAt,
        "completed_at",
        Shape::DateTime,
        partial,
        |raw| parse_datetime(raw, timezone),
    ) {
        Patch::Set(_) => Patch::Absent,
        other => other,
    };
    change.archived_at = nullable(
        &ctx,
        Field::ArchivedAt,
        "archived_at",
        Shape::Date,
        partial,
        parse_date,
    );
    change.is_draft = non_null(
        &ctx,
        Field::IsDraft,
        "is_draft",
        Shape::Boolean,
        partial,
        false,
        web::parse_boolean,
    );
    change.external_source = nullable(
        &ctx,
        Field::ExternalSource,
        "external_source",
        Shape::Char { allow_blank: true },
        partial,
        |raw| parse_char_shape(raw, Some(255), true, false),
    );
    change.external_id = nullable(
        &ctx,
        Field::ExternalId,
        "external_id",
        Shape::Char { allow_blank: true },
        partial,
        |raw| parse_char_shape(raw, Some(255), true, false),
    );
    change.git_work_branch = non_null(
        &ctx,
        Field::GitWorkBranch,
        "git_work_branch",
        Shape::Char { allow_blank: true },
        partial,
        false,
        |raw| parse_char_shape(raw, Some(128), true, true),
    );
    change.created_via = nullable(
        &ctx,
        Field::CreatedVia,
        "created_via",
        Shape::Char { allow_blank: true },
        partial,
        |raw| parse_char_shape(raw, Some(32), true, false),
    );
    change.agent_executor = nullable(
        &ctx,
        Field::AgentExecutor,
        "agent_executor",
        Shape::Choice { allow_blank: true },
        partial,
        parse_agent_executor,
    );
    change.work_type = nullable(
        &ctx,
        Field::WorkType,
        "work_type",
        Shape::Char { allow_blank: true },
        partial,
        |raw| parse_char_shape(raw, Some(32), true, false),
    );

    let parent = web_pk_key(
        &ctx,
        Field::Parent,
        "parent",
        true,
        partial,
        RefTarget::IssueLive,
        &mut refs,
    );
    let state = web_pk_key(
        &ctx,
        Field::State,
        "state",
        true,
        partial,
        RefTarget::StateLive,
        &mut refs,
    );
    let estimate_point = web_pk_key(
        &ctx,
        Field::EstimatePoint,
        "estimate_point",
        true,
        partial,
        RefTarget::EstimatePoint,
        &mut refs,
    );
    let issue_type = web_pk_key(
        &ctx,
        Field::Type,
        "type",
        true,
        partial,
        RefTarget::IssueType,
        &mut refs,
    );

    let state_patch = combine_pk_keys(
        Field::State,
        "state_id",
        state_id,
        "state",
        state,
        &mut change.wire,
    );
    change.state = map_pk_patch(state_patch, |id| StateRef { id });
    let parent_patch = combine_pk_keys(
        Field::Parent,
        "parent_id",
        parent_id,
        "parent",
        parent,
        &mut change.wire,
    );
    change.parent = map_pk_patch(parent_patch, |id| IssueRef { id });
    change.assigned_pod = map_pk_patch(assigned_pod.value, |id| PodRef { id });
    change.assigned_runner = assigned_runner.value;
    if assigned_pod.present {
        change.wire.set(Field::AssignedPod, "assigned_pod_id");
    }
    if assigned_runner.present {
        change.wire.set(Field::AssignedRunner, "assigned_runner_id");
    }
    // Web PUT ignores valid `label_ids`: labels are kept and never wiped
    // (PB-0292, DR-33). Invalid entries and reference checks still run.
    change.labels = if !partial {
        match labels {
            Patch::Set(_) => Patch::Absent,
            other => other,
        }
    } else {
        labels
    };
    change.assignees = assignees;
    if !labels_absent(&change.labels) {
        change.wire.set(Field::Labels, "label_ids");
    }
    if !labels_absent(&change.assignees) {
        change.wire.set(Field::Assignees, "assignee_ids");
    }
    change.estimate_point = estimate_point.value;
    if estimate_point.present {
        change.wire.set(Field::EstimatePoint, "estimate_point");
    }
    change.issue_type = issue_type.value;
    if issue_type.present {
        change.wire.set(Field::Type, "type");
    }
    change.refs = refs;
    change
}

fn labels_absent<T>(patch: &Patch<T>) -> bool {
    patch.is_absent()
}

struct WebContext<'a> {
    map: Option<&'a Map<String, Value>>,
    is_html: bool,
    upload_keys: &'a [&'a str],
}

impl<'a> WebContext<'a> {
    fn has_upload(&self, key: &str) -> bool {
        self.upload_keys.contains(&key)
    }

    fn raw(&self, key: &str) -> Option<&'a Value> {
        self.map.and_then(|map| map.get(key))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Shape {
    Pk,
    UuidList,
    Char { allow_blank: bool },
    Choice { allow_blank: bool },
    Integer,
    Float,
    Boolean,
    Date,
    DateTime,
    Json,
}

impl Shape {
    fn is_list(self) -> bool {
        matches!(self, Self::UuidList)
    }

    fn is_bool(self) -> bool {
        matches!(self, Self::Boolean)
    }

    fn allow_blank(self) -> bool {
        matches!(
            self,
            Self::Char { allow_blank: true } | Self::Choice { allow_blank: true }
        )
    }

    fn file_invalid_message(self) -> &'static str {
        match self {
            Self::Char { .. } => web::MSG_INVALID_STR,
            Self::Integer => web::MSG_INVALID_INT,
            Self::Float => web::MSG_INVALID_FLOAT,
            Self::Boolean => web::MSG_INVALID_BOOL,
            Self::Date => web::MSG_DATE_INVALID,
            Self::DateTime => web::MSG_DATETIME_INVALID,
            Self::Pk => "Incorrect type. Expected pk value, received file.",
            Self::UuidList => "Expected a list of items but got type \"file\".",
            Self::Json => web::MSG_JSON_INVALID,
            Self::Choice { .. } => "\"<file>\" is not a valid choice.",
        }
    }
}

enum Resolved<'a> {
    Skip,
    Null,
    Raw(&'a Value),
}

#[allow(clippy::too_many_arguments)]
fn resolve_input<'a>(
    ctx: &WebContext<'a>,
    field: Field,
    wire: &'static str,
    shape: Shape,
    allow_null: bool,
    allow_blank: bool,
    required: bool,
    partial: bool,
) -> Result<Resolved<'a>, FieldViolation> {
    let has_upload = ctx.has_upload(wire);
    if has_upload && !shape.is_list() {
        return Err(violation(field, wire, shape.file_invalid_message()));
    }
    let raw_value = ctx.raw(wire);
    let resolved = if has_upload {
        match raw_value {
            Some(raw) => Resolved::Raw(raw),
            None => return Err(violation(field, wire, shape.file_invalid_message())),
        }
    } else {
        match raw_value {
            None => {
                if ctx.is_html {
                    if !partial && shape.is_bool() {
                        Resolved::Raw(&HTML_FALSE)
                    } else {
                        Resolved::Skip
                    }
                } else if required {
                    return Err(violation(field, wire, web::MSG_REQUIRED));
                } else {
                    Resolved::Skip
                }
            }
            Some(raw) => {
                if ctx.is_html {
                    if let Value::String(text) = raw {
                        if text.is_empty() {
                            if allow_null {
                                if allow_blank {
                                    Resolved::Raw(raw)
                                } else {
                                    Resolved::Null
                                }
                            } else if !required {
                                if allow_blank {
                                    Resolved::Raw(raw)
                                } else {
                                    Resolved::Skip
                                }
                            } else {
                                Resolved::Raw(raw)
                            }
                        } else {
                            Resolved::Raw(raw)
                        }
                    } else {
                        Resolved::Raw(raw)
                    }
                } else {
                    Resolved::Raw(raw)
                }
            }
        }
    };
    if let Resolved::Raw(raw) = resolved {
        if raw.is_null() {
            if allow_null {
                return Ok(Resolved::Null);
            }
            return Err(violation(field, wire, web::MSG_NULL));
        }
    }
    Ok(resolved)
}

fn non_null<'a, T>(
    ctx: &WebContext<'a>,
    field: Field,
    wire: &'static str,
    shape: Shape,
    partial: bool,
    required: bool,
    parse: impl FnOnce(&'a Value) -> Result<T, Vec<String>>,
) -> Patch<T> {
    match resolve_input(
        ctx,
        field,
        wire,
        shape,
        false,
        shape.allow_blank(),
        required,
        partial,
    ) {
        Err(violation) => Patch::Invalid(vec![violation]),
        Ok(Resolved::Skip) => Patch::Absent,
        Ok(Resolved::Null) => unreachable!("non-null field resolved to null"),
        Ok(Resolved::Raw(raw)) => match parse(raw) {
            Ok(value) => Patch::Set(value),
            Err(messages) => Patch::Invalid(message_violations(field, wire, messages)),
        },
    }
}

fn nullable<'a, T>(
    ctx: &WebContext<'a>,
    field: Field,
    wire: &'static str,
    shape: Shape,
    partial: bool,
    parse: impl FnOnce(&'a Value) -> Result<T, Vec<String>>,
) -> Patch<Option<T>> {
    match resolve_input(
        ctx,
        field,
        wire,
        shape,
        true,
        shape.allow_blank(),
        false,
        partial,
    ) {
        Err(violation) => Patch::Invalid(vec![violation]),
        Ok(Resolved::Skip) => Patch::Absent,
        Ok(Resolved::Null) => Patch::Set(None),
        Ok(Resolved::Raw(raw)) => match parse(raw) {
            Ok(value) => Patch::Set(Some(value)),
            Err(messages) => Patch::Invalid(message_violations(field, wire, messages)),
        },
    }
}

struct PkKey {
    present: bool,
    value: Patch<Option<Uuid>>,
}

#[allow(clippy::too_many_arguments)]
fn web_pk_key(
    ctx: &WebContext<'_>,
    field: Field,
    wire: &'static str,
    allow_null: bool,
    partial: bool,
    target: RefTarget,
    refs: &mut Vec<RefCheck>,
) -> PkKey {
    match resolve_input(
        ctx,
        field,
        wire,
        Shape::Pk,
        allow_null,
        false,
        false,
        partial,
    ) {
        Err(violation) => PkKey {
            present: true,
            value: Patch::Invalid(vec![violation]),
        },
        Ok(Resolved::Skip) => PkKey {
            present: false,
            value: Patch::Absent,
        },
        Ok(Resolved::Null) => PkKey {
            present: true,
            value: Patch::Set(None),
        },
        Ok(Resolved::Raw(raw)) => match web::parse_uuid_pk(raw) {
            Ok(id) => {
                refs.push(RefCheck {
                    field,
                    wire: wire.to_owned(),
                    target,
                    id,
                    echo: pk_echo(raw, id),
                    index: None,
                });
                PkKey {
                    present: true,
                    value: Patch::Set(Some(id)),
                }
            }
            Err(messages) => PkKey {
                present: true,
                value: Patch::Invalid(message_violations(field, wire, messages)),
            },
        },
    }
}

fn web_uuid_list(
    ctx: &WebContext<'_>,
    field: Field,
    wire: &'static str,
    partial: bool,
    target: RefTarget,
    refs: &mut Vec<RefCheck>,
) -> Patch<Vec<Uuid>> {
    match resolve_input(
        ctx,
        field,
        wire,
        Shape::UuidList,
        false,
        false,
        false,
        partial,
    ) {
        Err(violation) => Patch::Invalid(vec![violation]),
        Ok(Resolved::Skip) => Patch::Absent,
        Ok(Resolved::Null) => unreachable!("non-null list resolved to null"),
        Ok(Resolved::Raw(raw)) => match web::parse_uuid_list(raw) {
            ListOutcome::Messages(messages) => {
                Patch::Invalid(message_violations(field, wire, messages))
            }
            ListOutcome::Indexed(indexed) => {
                Patch::Invalid(indexed_violations(field, wire, indexed))
            }
            ListOutcome::Ids(ids) => {
                if let Value::Array(items) = raw {
                    for (index, id) in ids.iter().enumerate() {
                        let echo = items.get(index).map(list_item_echo).unwrap_or_default();
                        refs.push(RefCheck {
                            field,
                            wire: wire.to_owned(),
                            target,
                            id: *id,
                            echo,
                            index: Some(index),
                        });
                    }
                }
                Patch::Set(ids)
            }
        },
    }
}

fn combine_pk_keys(
    field: Field,
    first_wire: &'static str,
    first: PkKey,
    second_wire: &'static str,
    second: PkKey,
    wire: &mut WireNames,
) -> Patch<Option<Uuid>> {
    let first_present = first.present;
    let second_present = second.present;
    let mut violations = Vec::new();
    let first_value = match first.value {
        Patch::Absent => None,
        Patch::Set(value) => Some(value),
        Patch::Invalid(items) => {
            violations.extend(items);
            None
        }
    };
    let second_value = match second.value {
        Patch::Absent => None,
        Patch::Set(value) => Some(value),
        Patch::Invalid(items) => {
            violations.extend(items);
            None
        }
    };
    if !violations.is_empty() {
        if let Some(wire_name) = violations
            .first()
            .and_then(|violation| violation.wire.clone())
        {
            wire.set(field, wire_name);
        }
        return Patch::Invalid(violations);
    }
    if second_present {
        wire.set(field, second_wire);
        match second_value {
            Some(value) => Patch::Set(value),
            None => Patch::Absent,
        }
    } else if first_present {
        wire.set(field, first_wire);
        match first_value {
            Some(value) => Patch::Set(value),
            None => Patch::Absent,
        }
    } else {
        Patch::Absent
    }
}

fn map_pk_patch<T>(patch: Patch<Option<Uuid>>, map: impl FnOnce(Uuid) -> T) -> Patch<Option<T>> {
    match patch {
        Patch::Absent => Patch::Absent,
        Patch::Set(value) => Patch::Set(value.map(map)),
        Patch::Invalid(violations) => Patch::Invalid(violations),
    }
}

fn pk_echo(raw: &Value, id: Uuid) -> String {
    match raw {
        Value::String(text) => text.clone(),
        Value::Number(number) => web::json_number_str(number),
        _ => id.hyphenated().to_string(),
    }
}

fn list_item_echo(raw: &Value) -> String {
    match raw {
        Value::String(text) => text.clone(),
        Value::Number(number) => web::json_number_str(number),
        other => web::uuid_echo(other),
    }
}

fn char_is_blank(raw: &Value) -> bool {
    match raw {
        Value::String(text) => text.trim().is_empty(),
        Value::Number(number) => web::json_number_str(number).trim().is_empty(),
        Value::Bool(_) | Value::Null | Value::Array(_) | Value::Object(_) => false,
    }
}

fn branch_name_valid(text: &str) -> bool {
    text.bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'/' | b'-'))
}

fn parse_char_shape(
    raw: &Value,
    max_length: Option<usize>,
    allow_blank: bool,
    branch_regex: bool,
) -> Result<String, Vec<String>> {
    if char_is_blank(raw) {
        if allow_blank {
            return Ok(String::new());
        }
        return Err(vec![web::MSG_BLANK.to_owned()]);
    }
    let text = web::parse_char(raw, max_length)?;
    if branch_regex && !branch_name_valid(&text) {
        return Err(vec![BRANCH_MESSAGE.to_owned()]);
    }
    Ok(text)
}

fn parse_integer_in(raw: &Value, min: i64, max: i64) -> Result<i64, Vec<String>> {
    match web::parse_integer(raw)? {
        IntegerValue::Int(number) => {
            if number < min {
                return Err(vec![format!(
                    "Ensure this value is greater than or equal to {min}."
                )]);
            }
            if number > max {
                return Err(vec![format!(
                    "Ensure this value is less than or equal to {max}."
                )]);
            }
            Ok(number)
        }
        IntegerValue::TooBig => Err(vec![format!(
            "Ensure this value is less than or equal to {max}."
        )]),
        IntegerValue::TooSmall => Err(vec![format!(
            "Ensure this value is greater than or equal to {min}."
        )]),
    }
}

fn parse_date(raw: &Value) -> Result<NaiveDate, Vec<String>> {
    match raw {
        Value::String(text) => {
            web::parse_drf_date(text).ok_or_else(|| vec![web::MSG_DATE_INVALID.to_owned()])
        }
        _ => Err(vec![web::MSG_DATE_INVALID.to_owned()]),
    }
}

fn parse_datetime(raw: &Value, timezone: &Tz) -> Result<chrono::DateTime<Utc>, Vec<String>> {
    match raw {
        Value::String(text) => web::parse_drf_datetime(text, timezone),
        _ => Err(vec![web::MSG_DATETIME_INVALID.to_owned()]),
    }
}

fn parse_priority(raw: &Value) -> Result<Priority, Vec<String>> {
    let choice = web::parse_choice(raw, Priority::VALUES, false)?;
    Priority::from_wire(&choice).ok_or_else(|| vec![format!("\"{choice}\" is not a valid choice.")])
}

fn parse_agent_executor(raw: &Value) -> Result<String, Vec<String>> {
    web::parse_choice(
        raw,
        &["local_runner", "cloud_agent", "managed_runner"],
        true,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::operations::fields::web as kernel;
    use serde_json::json;
    use std::str::FromStr;

    fn utc() -> Tz {
        Tz::UTC
    }

    fn change(value: Value) -> IssueChange {
        issue_change(&WireBody::json(&value), &utc())
    }

    fn form(value: Value) -> IssueChange {
        issue_change(&WireBody::form(&value), &utc())
    }

    fn errors<T>(patch: &Patch<T>) -> Vec<String> {
        patch
            .violations()
            .iter()
            .map(|v| v.message.clone().unwrap_or_default())
            .collect()
    }

    fn violation_messages(violations: &[FieldViolation]) -> Vec<String> {
        violations
            .iter()
            .map(|v| v.message.clone().unwrap_or_default())
            .collect()
    }

    #[test]
    fn every_writable_column_maps_to_one_typed_patch() {
        let id = Uuid::from_u128(1);
        let id2 = Uuid::from_u128(2);
        let body = json!({
            "name": "  Renamed  ",
            "description_json": {"type": "doc"},
            "description_html": "<p>hi</p>",
            "description_stripped": "ignored",
            "state_id": id,
            "parent_id": id,
            "assigned_pod_id": id,
            "assigned_runner_id": id,
            "label_ids": [id],
            "assignee_ids": [id, id2],
            "deleted_at": "2026-01-02T03:04:05Z",
            "point": 3,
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
            "estimate_point": id,
            "type": id,
        });
        let c = change(body);
        assert_eq!(c.name, Patch::Set("Renamed".to_owned()));
        assert_eq!(
            c.description,
            Patch::Set(Description::HtmlJson {
                html: "<p>hi</p>".to_owned(),
                json: json!({"type": "doc"}),
            })
        );
        assert_eq!(
            c.description_stripped,
            Patch::Set(Some("ignored".to_owned()))
        );
        assert_eq!(c.state, Patch::Set(Some(StateRef { id })));
        assert_eq!(c.parent, Patch::Set(Some(IssueRef { id })));
        assert_eq!(c.assigned_pod, Patch::Set(Some(PodRef { id })));
        assert_eq!(c.assigned_runner, Patch::Set(Some(id)));
        assert_eq!(c.labels, Patch::Set(vec![id]));
        assert_eq!(c.assignees, Patch::Set(vec![id, id2]));
        assert_eq!(
            c.deleted_at,
            Patch::Set(Some("2026-01-02T03:04:05Z".parse().unwrap()))
        );
        assert_eq!(c.point, Patch::Set(Some(3)));
        assert_eq!(c.priority, Patch::Set(Priority::High));
        assert_eq!(c.complexity_score, Patch::Set(7));
        assert_eq!(
            c.start_date,
            Patch::Set(Some(NaiveDate::from_ymd_opt(2026, 1, 2).unwrap()))
        );
        assert_eq!(
            c.target_date,
            Patch::Set(Some(NaiveDate::from_ymd_opt(2026, 2, 2).unwrap()))
        );
        assert_eq!(
            c.sequence_id,
            Patch::Set(SequenceId {
                value: 42,
                overflow: false
            })
        );
        assert_eq!(c.sort_order, Patch::Set(1.5));
        assert!(c.completed_at.is_absent());
        assert_eq!(
            c.archived_at,
            Patch::Set(Some(NaiveDate::from_ymd_opt(2026, 1, 4).unwrap()))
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
        assert_eq!(c.estimate_point, Patch::Set(Some(id)));
        assert_eq!(c.issue_type, Patch::Set(Some(id)));
        assert_eq!(c.wire.get(Field::State), Some("state_id"));
        assert_eq!(c.wire.get(Field::Parent), Some("parent_id"));
        assert_eq!(c.wire.get(Field::Type), Some("type"));
    }

    #[test]
    fn scalar_errors_match_the_existing_web_kernel() {
        // Each adapter error carries the same message the moved web kernel
        // produces for the same scalar input.
        let cases = [
            (
                json!({"name": "   "}),
                kernel::parse_char(&json!("x"), Some(255)).err(),
                vec!["This field may not be blank.".to_owned()],
            ),
            (
                json!({"point": 13}),
                None,
                vec!["Ensure this value is less than or equal to 12.".to_owned()],
            ),
            (
                json!({"complexity_score": -1}),
                None,
                vec!["Ensure this value is greater than or equal to 0.".to_owned()],
            ),
            (
                json!({"sort_order": "bogus"}),
                kernel::parse_float(&json!("bogus")).err(),
                vec!["A valid number is required.".to_owned()],
            ),
            (
                json!({"is_draft": "maybe"}),
                kernel::parse_boolean(&json!("maybe")).err(),
                vec!["Must be a valid boolean.".to_owned()],
            ),
            (
                json!({"priority": "bogus"}),
                kernel::parse_choice(&json!("bogus"), Priority::VALUES, false).err(),
                vec!["\"bogus\" is not a valid choice.".to_owned()],
            ),
        ];
        for (body, kernel_error, expected) in cases {
            let c = change(body);
            let actual = match &c.name {
                Patch::Invalid(v) => violation_messages(v),
                _ => match &c.point {
                    Patch::Invalid(v) => violation_messages(v),
                    _ => match &c.complexity_score {
                        Patch::Invalid(v) => violation_messages(v),
                        _ => match &c.sort_order {
                            Patch::Invalid(v) => violation_messages(v),
                            _ => match &c.is_draft {
                                Patch::Invalid(v) => violation_messages(v),
                                _ => match &c.priority {
                                    Patch::Invalid(v) => violation_messages(v),
                                    _ => Vec::new(),
                                },
                            },
                        },
                    },
                },
            };
            if let Some(kernel_error) = kernel_error {
                assert_eq!(kernel_error, expected);
            }
            assert_eq!(actual, expected);
        }
    }

    #[test]
    fn max_length_and_nul_follow_the_web_field_pass() {
        let long = "a".repeat(256);
        let c = change(json!({"name": long}));
        assert_eq!(
            errors(&c.name),
            vec!["Ensure this field has no more than 255 characters."]
        );
        let c = change(json!({"name": "a\u{0}b"}));
        assert_eq!(errors(&c.name), vec!["Null characters are not allowed."]);
        let c = change(json!({"git_work_branch": "!!! /"}));
        assert_eq!(
            errors(&c.git_work_branch),
            vec!["Branch name may contain only letters, numbers, and . _ / -"]
        );
    }

    #[test]
    fn twins_validate_both_keys_and_second_wins() {
        let a = Uuid::from_u128(1);
        let b = Uuid::from_u128(2);
        let c = change(json!({"state_id": a, "state": b, "parent_id": a, "parent": null}));
        assert_eq!(c.state, Patch::Set(Some(StateRef { id: b })));
        assert_eq!(c.parent, Patch::Set(None));
        assert_eq!(c.wire.get(Field::State), Some("state"));
        assert_eq!(c.wire.get(Field::Parent), Some("parent"));
        let state_refs: Vec<_> = c
            .refs
            .iter()
            .filter(|r| r.field == Field::State)
            .map(|r| (r.wire.as_str(), r.id, r.target))
            .collect();
        assert_eq!(
            state_refs,
            vec![
                ("state_id", a, RefTarget::StateAll),
                ("state", b, RefTarget::StateLive),
            ]
        );
        assert_eq!(
            c.refs.iter().filter(|r| r.field == Field::Parent).count(),
            1
        );
    }

    #[test]
    fn twin_errors_keep_both_wire_keys_in_field_order() {
        let c = change(json!({"state_id": "bad", "state": false}));
        let Patch::Invalid(violations) = &c.state else {
            panic!("expected invalid state");
        };
        let wires: Vec<_> = violations
            .iter()
            .map(|v| (v.wire.as_deref(), v.message.as_deref()))
            .collect();
        assert_eq!(
            wires,
            vec![
                (Some("state_id"), Some("“bad” is not a valid UUID.")),
                (
                    Some("state"),
                    Some("Incorrect type. Expected pk value, received bool.")
                ),
            ]
        );
    }

    #[test]
    fn lists_carry_indexed_errors_and_refs() {
        let id = Uuid::from_u128(7);
        let c = change(json!({"label_ids": [id, "00000000-0000-0000-0000-000000000009"]}));
        assert_eq!(c.labels, Patch::Set(vec![id, Uuid::from_u128(9)]));
        assert_eq!(c.refs.len(), 2);
        assert_eq!(c.refs[0].index, Some(0));
        assert_eq!(c.refs[1].index, Some(1));
        assert_eq!(c.refs[1].echo, "00000000-0000-0000-0000-000000000009");

        let c = change(json!({"label_ids": [id, "nope", null]}));
        let Patch::Invalid(violations) = &c.labels else {
            panic!("expected invalid labels");
        };
        let indexed: Vec<_> = violations
            .iter()
            .map(|v| (v.index, v.wire.as_deref(), v.message.as_deref()))
            .collect();
        assert_eq!(
            indexed,
            vec![
                (
                    Some(1),
                    Some("label_ids"),
                    Some("“nope” is not a valid UUID.")
                ),
                (
                    Some(2),
                    Some("label_ids"),
                    Some("This field may not be null.")
                ),
            ]
        );
        let c = change(json!({"label_ids": "not a list"}));
        assert_eq!(
            errors(&c.labels),
            vec!["Expected a list of items but got type \"str\"."]
        );
    }

    #[test]
    fn put_ignores_valid_labels_but_keeps_invalid_and_refs() {
        let id = Uuid::from_u128(7);
        let c = issue_change_full(
            &WireBody::json(&json!({"name": "x", "label_ids": [id]})),
            &utc(),
        );
        assert!(c.labels.is_absent());
        let label_refs: Vec<_> = c
            .refs
            .iter()
            .filter(|r| r.field == Field::Labels)
            .map(|r| (r.id, r.index))
            .collect();
        assert_eq!(label_refs, vec![(id, Some(0))]);

        let c = issue_change_full(
            &WireBody::json(&json!({"name": "x", "label_ids": ["nope"]})),
            &utc(),
        );
        assert_eq!(errors(&c.labels), vec!["“nope” is not a valid UUID."]);
        assert_eq!(c.wire.get(Field::Labels), Some("label_ids"));
    }

    #[test]
    fn form_blanks_follow_html_get_value_rules() {
        let c = form(json!({
            "state_id": "",
            "name": "",
            "external_source": "",
            "priority": "",
            "complexity_score": "",
            "is_draft": "",
            "description_stripped": "",
        }));
        assert_eq!(c.state, Patch::Set(None));
        assert!(c.name.is_absent());
        assert_eq!(c.external_source, Patch::Set(Some(String::new())));
        assert_eq!(c.description_stripped, Patch::Set(Some(String::new())));
        assert!(c.priority.is_absent());
        assert!(c.complexity_score.is_absent());
        assert!(c.is_draft.is_absent());
    }

    #[test]
    fn form_missing_boolean_defaults_only_on_full_updates() {
        let c = form(json!({}));
        assert!(c.is_draft.is_absent());
        let c = issue_change_full(&WireBody::form(&json!({})), &utc());
        assert_eq!(c.is_draft, Patch::Set(false));
        assert!(c.name.is_absent());

        let c = issue_change_full(&WireBody::json(&json!({})), &utc());
        assert!(c.is_draft.is_absent());
        assert_eq!(errors(&c.name), vec!["This field is required."]);
    }

    #[test]
    fn uploads_are_file_objects_for_every_shape_except_text_plus_file_list() {
        let upload_keys = ["name", "label_ids"];
        let body = json!({"label_ids": ["00000000-0000-0000-0000-000000000001"]});
        let c = issue_change(&WireBody::form_with_uploads(&body, &upload_keys), &utc());
        assert_eq!(errors(&c.name), vec!["Not a valid string."]);
        assert_eq!(c.labels, Patch::Set(vec![Uuid::from_u128(1)]));

        let c = issue_change(
            &WireBody::form_with_uploads(&json!({}), &["label_ids"]),
            &utc(),
        );
        assert_eq!(
            errors(&c.labels),
            vec!["Expected a list of items but got type \"file\"."]
        );
    }

    #[test]
    fn descriptions_keep_both_channels_and_errors() {
        let c = change(json!({"description_json": {"a": 1}}));
        assert_eq!(
            c.description,
            Patch::Set(Description::Json(json!({"a": 1})))
        );
        let c = change(json!({"description_html": 5}));
        assert_eq!(c.description, Patch::Set(Description::Html("5".to_owned())));
        assert_eq!(c.wire.get(Field::Description), Some("description_html"));
        let c = change(json!({"description_json": null, "description_html": []}));
        let Patch::Invalid(violations) = &c.description else {
            panic!("expected invalid description");
        };
        let keyed: Vec<_> = violations
            .iter()
            .map(|v| (v.wire.as_deref(), v.message.as_deref()))
            .collect();
        assert_eq!(
            keyed,
            vec![
                (
                    Some("description_json"),
                    Some("This field may not be null.")
                ),
                (Some("description_html"), Some("Not a valid string.")),
            ]
        );
    }

    #[test]
    fn unknown_keys_are_ignored_and_empty_body_is_empty() {
        let c = change(json!({"created_by": "ignored", "bogus": 1}));
        assert!(c.is_empty());
    }

    #[test]
    fn date_and_datetime_errors_and_timezone_conversion() {
        let c = change(json!({"start_date": "2026-13-01", "completed_at": "nope"}));
        assert_eq!(
            errors(&c.start_date),
            vec!["Date has wrong format. Use one of these formats instead: YYYY-MM-DD."]
        );
        assert_eq!(errors(&c.completed_at), vec![kernel::MSG_DATETIME_INVALID]);
        let berlin = Tz::from_str("Europe/Berlin").unwrap();
        let c = issue_change(
            &WireBody::json(&json!({"completed_at": "2026-01-02T03:04:05"})),
            &berlin,
        );
        // Valid `completed_at` is validated for its timezone form but the
        // update discards it (the save hook recomputes from the state group).
        assert!(c.completed_at.is_absent());
        let c = issue_change_full(
            &WireBody::form(&json!({"name": "x", "completed_at": "not-a-date"})),
            &utc(),
        );
        assert_eq!(errors(&c.completed_at), vec![kernel::MSG_DATETIME_INVALID]);
    }

    #[test]
    fn integer_overflow_reports_bounds() {
        let body: Value = serde_json::from_str(r#"{"point": 99999999999999999999999}"#).unwrap();
        let c = change(body);
        assert_eq!(
            errors(&c.point),
            vec!["Ensure this value is less than or equal to 12."]
        );
        let body: Value =
            serde_json::from_str(r#"{"sequence_id": 99999999999999999999999}"#).unwrap();
        let c = change(body);
        assert_eq!(
            errors(&c.sequence_id),
            vec!["Ensure this value is less than or equal to 2147483647."]
        );
    }
}

//! The typed change an issue update carries.
//!
//! A frontend's wire adapter maps its field names and scalar values onto
//! an [`IssueChange`]. Each writable column appears exactly once as a
//! [`Patch`]: absent, a typed value, or the field violations the adapter
//! could not type. Object-level rules and the write itself live in the
//! operation, never here.

use std::collections::BTreeMap;

use chrono::{DateTime, NaiveDate, Utc};
use serde_json::Value;
use uuid::Uuid;

use crate::operations::error::{Field, FieldViolation};

/// One field's state in a change: absent, set to a typed value, or
/// invalid because the adapter could not turn the input into the field's
/// type.
///
/// The invalid arm keeps every violation the field pass produced for the
/// writer's key(s): a scalar may report several messages, and a
/// frontend's twin keys (for example `state_id` and `state`) can both
/// fail.
#[derive(Debug, Clone, PartialEq, Default)]
pub enum Patch<T> {
    #[default]
    Absent,
    Set(T),
    Invalid(Vec<FieldViolation>),
}

impl<T> Patch<T> {
    /// Whether the caller did not send the field.
    pub fn is_absent(&self) -> bool {
        matches!(self, Self::Absent)
    }

    /// Whether the adapter could not type the field.
    pub fn is_invalid(&self) -> bool {
        matches!(self, Self::Invalid(_))
    }

    /// The field violations, when the field is invalid.
    pub fn violations(&self) -> &[FieldViolation] {
        match self {
            Self::Invalid(violations) => violations,
            _ => &[],
        }
    }
}

/// The issue's description change, tagged by the frontend adapter.
///
/// Web may send `description_html` and `description_json` together, so
/// the decoded form keeps both channels instead of forcing one to win.
/// v1's markdown inputs arrive tagged [`Description::Markdown`] and the
/// operation converts them (the adapter does not reject a value).
#[derive(Debug, Clone, PartialEq)]
pub enum Description {
    Html(String),
    Markdown(String),
    Json(Value),
    HtmlJson { html: String, json: Value },
}

impl Description {
    /// The HTML channel, when present.
    pub fn html(&self) -> Option<&str> {
        match self {
            Self::Html(html) | Self::HtmlJson { html, .. } => Some(html),
            Self::Markdown(_) | Self::Json(_) => None,
        }
    }

    /// The JSON channel, when present.
    pub fn json(&self) -> Option<&Value> {
        match self {
            Self::Json(json) | Self::HtmlJson { json, .. } => Some(json),
            Self::Html(_) | Self::Markdown(_) => None,
        }
    }

    /// The markdown input, when it still needs conversion.
    pub fn markdown(&self) -> Option<&str> {
        match self {
            Self::Markdown(markdown) => Some(markdown),
            _ => None,
        }
    }

    /// Whether the description came from a markdown input.
    pub fn is_markdown(&self) -> bool {
        matches!(self, Self::Markdown(_))
    }
}

/// The issue priority choice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Priority {
    Urgent,
    High,
    Medium,
    Low,
    None,
}

impl Priority {
    /// The choice keys, in DRF declaration order.
    pub const VALUES: &'static [&'static str] = &["urgent", "high", "medium", "low", "none"];

    /// Parse a validated choice key.
    pub fn from_wire(value: &str) -> Option<Self> {
        match value {
            "urgent" => Some(Self::Urgent),
            "high" => Some(Self::High),
            "medium" => Some(Self::Medium),
            "low" => Some(Self::Low),
            "none" => Some(Self::None),
            _ => None,
        }
    }

    /// The stored/wire choice key.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Urgent => "urgent",
            Self::High => "high",
            Self::Medium => "medium",
            Self::Low => "low",
            Self::None => "none",
        }
    }
}

/// A nullable state reference: only the target id. The adapter's
/// existence-check metadata (wire key, echo, query scope) rides
/// [`IssueChange::refs`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct StateRef {
    pub id: Uuid,
}

/// A nullable parent issue reference.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct IssueRef {
    pub id: Uuid,
}

/// A nullable pod reference.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PodRef {
    pub id: Uuid,
}

/// The `sequence_id` value plus v1's save-time overflow flag.
///
/// Python validates an arbitrary-precision integer and the `int4` column
/// raises at save; the legacy field pass carries that flag alongside the
/// saturated value. Web bounds the field to `i32` at the field pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SequenceId {
    pub value: i64,
    /// The parsed magnitude exceeded `i64` (save-time overflow in v1).
    pub overflow: bool,
}

/// The table/scope an input reference is checked against, preserving the
/// field passes' manager scopes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefTarget {
    User,
    Label,
    IssueLive,
    IssueAll,
    StateLive,
    StateAll,
    PodLive,
    PodAll,
    Runner,
    EstimatePoint,
    IssueType,
}

/// One reference input the adapter parsed and could not check without a
/// database: the operation's lazy existence probes consume these.
///
/// `wire` is the caller's key and `echo` its original spelling, so a
/// miss renders the same `Invalid pk "..." - object does not exist.`
/// message as the frontend's field pass. List items carry their index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefCheck {
    pub field: Field,
    pub wire: String,
    pub target: RefTarget,
    pub id: Uuid,
    pub echo: String,
    pub index: Option<usize>,
}

/// The wire key the caller sent for each canonical field, when it differs
/// from the canonical name (or to echo it back on an operation error).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WireNames {
    names: BTreeMap<Field, String>,
}

impl WireNames {
    /// Record the caller's key for `field` (a later call wins).
    pub fn set(&mut self, field: Field, wire: impl Into<String>) {
        self.names.insert(field, wire.into());
    }

    /// The caller's key for `field`, when it was sent.
    pub fn get(&self, field: Field) -> Option<&str> {
        self.names.get(&field).map(String::as_str)
    }

    /// Whether no wire name was recorded.
    pub fn is_empty(&self) -> bool {
        self.names.is_empty()
    }
}

/// One negotiated frontend body handed to a wire adapter.
///
/// Only the adapters consume this: it is the parsed JSON/form value, the
/// HTML-form flag and, for web, the keys carrying uploads (whose presence
/// the field pass treats as file objects). Operations take [`IssueChange`].
#[derive(Debug, Clone, Copy)]
pub struct WireBody<'a> {
    pub value: &'a Value,
    pub is_html: bool,
    pub upload_keys: &'a [&'a str],
}

impl<'a> WireBody<'a> {
    /// A JSON body.
    pub fn json(value: &'a Value) -> Self {
        Self {
            value,
            is_html: false,
            upload_keys: &[],
        }
    }

    /// An HTML-form body with no uploads.
    pub fn form(value: &'a Value) -> Self {
        Self {
            value,
            is_html: true,
            upload_keys: &[],
        }
    }

    /// An HTML-form body with the keys that carry at least one upload.
    pub fn form_with_uploads(value: &'a Value, upload_keys: &'a [&'a str]) -> Self {
        Self {
            value,
            is_html: true,
            upload_keys,
        }
    }
}

/// The typed input to "update an issue".
#[derive(Debug, Clone, Default, PartialEq)]
pub struct IssueChange {
    pub name: Patch<String>,
    pub description: Patch<Description>,
    pub state: Patch<Option<StateRef>>,
    pub parent: Patch<Option<IssueRef>>,
    pub assignees: Patch<Vec<Uuid>>,
    pub labels: Patch<Vec<Uuid>>,
    pub priority: Patch<Priority>,
    pub start_date: Patch<Option<NaiveDate>>,
    pub target_date: Patch<Option<NaiveDate>>,
    pub assigned_pod: Patch<Option<PodRef>>,
    pub assigned_runner: Patch<Option<Uuid>>,
    pub work_type: Patch<Option<String>>,
    pub deleted_at: Patch<Option<DateTime<Utc>>>,
    pub point: Patch<Option<i32>>,
    pub description_stripped: Patch<Option<String>>,
    pub complexity_score: Patch<i32>,
    pub sequence_id: Patch<SequenceId>,
    pub sort_order: Patch<f64>,
    pub completed_at: Patch<Option<DateTime<Utc>>>,
    pub archived_at: Patch<Option<NaiveDate>>,
    pub is_draft: Patch<bool>,
    pub external_source: Patch<Option<String>>,
    pub external_id: Patch<Option<String>>,
    pub git_work_branch: Patch<String>,
    pub created_via: Patch<Option<String>>,
    pub agent_executor: Patch<Option<String>>,
    pub created_by: Patch<Option<Uuid>>,
    pub estimate_point: Patch<Option<Uuid>>,
    pub issue_type: Patch<Option<Uuid>>,
    /// Every parsed reference the field pass would probe for existence,
    /// in the frontend's field order (including twin-key shadows).
    pub refs: Vec<RefCheck>,
    /// Whole-body field-pass failures (a non-mapping body in v1).
    pub body_errors: Vec<FieldViolation>,
    /// The caller's wire key per canonical field.
    pub wire: WireNames,
}

impl IssueChange {
    /// Whether no field (or body) carries a change.
    pub fn is_empty(&self) -> bool {
        self.name.is_absent()
            && self.description.is_absent()
            && self.state.is_absent()
            && self.parent.is_absent()
            && self.assignees.is_absent()
            && self.labels.is_absent()
            && self.priority.is_absent()
            && self.start_date.is_absent()
            && self.target_date.is_absent()
            && self.assigned_pod.is_absent()
            && self.assigned_runner.is_absent()
            && self.work_type.is_absent()
            && self.deleted_at.is_absent()
            && self.point.is_absent()
            && self.description_stripped.is_absent()
            && self.complexity_score.is_absent()
            && self.sequence_id.is_absent()
            && self.sort_order.is_absent()
            && self.completed_at.is_absent()
            && self.archived_at.is_absent()
            && self.is_draft.is_absent()
            && self.external_source.is_absent()
            && self.external_id.is_absent()
            && self.git_work_branch.is_absent()
            && self.created_via.is_absent()
            && self.agent_executor.is_absent()
            && self.created_by.is_absent()
            && self.estimate_point.is_absent()
            && self.issue_type.is_absent()
            && self.body_errors.is_empty()
    }
}

/// Map an exact frontend message onto a stable rule id.
pub(crate) fn rule_for_message(message: &str) -> &'static str {
    if message == "This field is required." {
        "required"
    } else if message == "This field may not be null." {
        "null"
    } else if message == "This field may not be blank." {
        "blank"
    } else if message == "Null characters are not allowed." {
        "null_characters"
    } else if message.starts_with("Ensure this field has no more than ") {
        "max_length"
    } else if message.starts_with("Ensure this value is greater than or equal to ") {
        "min_value"
    } else if message.starts_with("Ensure this value is less than or equal to ") {
        "max_value"
    } else if message.starts_with("Invalid pk \"") {
        "does_not_exist"
    } else if message.starts_with("Expected a list of items but got type ") {
        "not_a_list"
    } else if message.ends_with(" is not a valid choice.") {
        "choice"
    } else if message.starts_with('\u{201c}') && message.ends_with(" is not a valid UUID.") {
        "uuid"
    } else {
        "invalid"
    }
}

/// One adapter-produced violation with its exact wire message.
pub(crate) fn violation(field: Field, wire: &str, message: impl Into<String>) -> FieldViolation {
    let message = message.into();
    let rule = rule_for_message(&message);
    FieldViolation::new(field, rule, Some(wire.to_owned())).with_message(message)
}

/// Several messages for one wire key.
pub(crate) fn message_violations(
    field: Field,
    wire: &str,
    messages: Vec<String>,
) -> Vec<FieldViolation> {
    messages
        .into_iter()
        .map(|message| violation(field, wire, message))
        .collect()
}

/// Indexed list-field failures as indexed violations (index ascending).
pub(crate) fn indexed_violations(
    field: Field,
    wire: &str,
    indexed: std::collections::BTreeMap<usize, Vec<String>>,
) -> Vec<FieldViolation> {
    let mut out = Vec::new();
    for (index, messages) in indexed {
        for message in messages {
            out.push(violation(field, wire, message).with_index(index));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patch_defaults_to_absent_and_exposes_invalid_arms() {
        let absent: Patch<String> = Patch::default();
        assert!(absent.is_absent());
        assert!(!absent.is_invalid());
        assert!(absent.violations().is_empty());

        let invalid: Patch<String> = Patch::Invalid(vec![FieldViolation::new(
            Field::Name,
            "required",
            Some("name".to_owned()),
        )
        .with_message("This field is required.")]);
        assert!(invalid.is_invalid());
        assert_eq!(invalid.violations().len(), 1);
        assert_eq!(
            invalid.violations()[0].message.as_deref(),
            Some("This field is required.")
        );
    }

    #[test]
    fn description_channels_round_trip() {
        let both = Description::HtmlJson {
            html: "<p>a</p>".to_owned(),
            json: serde_json::json!({"type": "doc"}),
        };
        assert_eq!(both.html(), Some("<p>a</p>"));
        assert_eq!(both.json(), Some(&serde_json::json!({"type": "doc"})));
        assert!(!both.is_markdown());

        let markdown = Description::Markdown("**hi**".to_owned());
        assert_eq!(markdown.markdown(), Some("**hi**"));
        assert!(markdown.is_markdown());
        assert_eq!(markdown.html(), None);
    }

    #[test]
    fn priority_round_trips_every_choice() {
        for value in Priority::VALUES {
            assert_eq!(
                Priority::from_wire(value).map(Priority::as_str),
                Some(*value)
            );
        }
        assert_eq!(Priority::from_wire("bogus"), None);
    }

    #[test]
    fn wire_names_record_and_lookup() {
        let mut wire = WireNames::default();
        assert!(wire.is_empty());
        wire.set(Field::State, "state_id");
        assert_eq!(wire.get(Field::State), Some("state_id"));
        assert_eq!(wire.get(Field::Parent), None);
    }
}

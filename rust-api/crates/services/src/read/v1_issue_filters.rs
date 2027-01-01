#![forbid(unsafe_code)]

//! Work-item list filter compilation shared by the v1 handler adapter and
//! the `issue.list` operation. Moved from `v1_work_items::queries_core` so
//! the operation layer does not import a frontend-named module; the
//! original module re-exports these items for existing callers.

use std::collections::HashMap;

use chrono::NaiveDate;

use crate::app_issues::params::ParamError;
use crate::read::issue_ordering::STATE_ORDER;
use pidash_db::issue_filters::{issue_filters_get, FilterValue, IssueFilter};

/// `WORK_ITEM_LIST_FILTER_KEYS` (`utils/issue_filters.py:482`).
pub const WORK_ITEM_LIST_FILTER_KEYS: &[&str] = &[
    "state",
    "state_group",
    "parent",
    "labels",
    "priority",
    "assignees",
];

/// `VALID_PRIORITIES` (`utils/issue_filters.py:484`). Same values as
/// [`PRIORITY_ORDER`] (which serves the ordering `CASE`); the equality is
/// pinned by test so the two Python spellings cannot drift apart here.
pub const VALID_PRIORITIES: &[&str] = &["urgent", "high", "medium", "low", "none"];

/// Every predicate key this compiler can emit, in first-write order: the
/// four legacy leaves (via [`issue_filters_get`]) then the two
/// through-model pairs. Named for app-domain reuse — app
/// analytics/cycle/intake/issue/module/view import the same
/// `utils/issue_filters.py` util, and their ports can reuse these keys plus
/// [`filter_joins_sql`]/[`filter_where_sql`].
pub const COMPILED_PREDICATE_KEYS: &[&str] = &[
    "state__in",
    "state__group__in",
    "priority__in",
    "parent__isnull",
    "parent__in",
    "label_issue__label_id__in",
    "label_issue__deleted_at__isnull",
    "issue_assignee__assignee_id__in",
    "issue_assignee__deleted_at__isnull",
];

/// `IssueFilterError` (`utils/issue_filters.py:485-486`): `str(err)` is
/// user-facing and the view renders it as `{"error": str(e)}` at 400
/// (`views/issue.py:368-370`). [`WorkItemFilterError::body`] is that exact
/// body, via the shared [`ParamError`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum WorkItemFilterError {
    /// A resolution/validation failure; the message is the Python `str(e)`.
    #[error("{0}")]
    Message(String),
    /// The db kernel's `DateOverflow`, unreachable here (no date leaf can
    /// appear in `normalized`) — mapped the way the kernel documents: the
    /// handler answers 500, as Python's uncaught `OverflowError` would.
    #[error("relative date magnitude overflows the calendar")]
    DateOverflow,
}

impl WorkItemFilterError {
    fn message(text: impl Into<String>) -> Self {
        Self::Message(text.into())
    }

    /// The exact 400 body Django renders (`{"error": ...}`).
    pub fn body(&self) -> String {
        match self {
            Self::Message(text) => ParamError::error(text.clone()).body(),
            Self::DateOverflow => {
                ParamError::error("relative date magnitude overflows the calendar").body()
            }
        }
    }
}

/// `_split_tokens` (`utils/issue_filters.py:489-493`): comma-split, strip,
/// drop empties; `None` yields no tokens.
pub fn split_tokens(raw: Option<&str>) -> Vec<String> {
    match raw {
        None => Vec::new(),
        Some(text) => text
            .split(',')
            .map(str::trim)
            .filter(|token| !token.is_empty())
            .map(str::to_owned)
            .collect(),
    }
}

/// `_is_uuid` (`utils/issue_filters.py:495-500`): `uuid.UUID(str(value))`
/// accepts hyphenated, simple, braced and `urn:` forms, exactly like
/// `Uuid::parse_str`.
pub fn is_uuid(value: &str) -> bool {
    uuid::Uuid::parse_str(value).is_ok()
}

/// Lowercase-sort with a deterministic tiebreak (ported quirk 10): Python
/// sorts a hash-ordered *set* by `str.lower`, so ties across names that
/// differ only by case render in an arbitrary order; the port orders ties
/// by the original string.
fn sort_valid_names(names: &std::collections::HashSet<String>) -> Vec<String> {
    let mut valid: Vec<String> = names.iter().cloned().collect();
    valid.sort_by(|a, b| {
        a.to_lowercase()
            .cmp(&b.to_lowercase())
            .then_with(|| a.cmp(b))
    });
    valid
}

/// `_resolve_states` (`utils/issue_filters.py:503-520`): UUID tokens pass
/// through verbatim; names resolve case-insensitively against the
/// project-state rows the caller loaded with [`states_lookup_sql`].
/// Duplicate names resolve repeatedly (Python extends per name, unknown or
/// not, in input order).
pub fn resolve_states(
    tokens: &[String],
    states: &[(String, String)],
) -> Result<Vec<String>, WorkItemFilterError> {
    let mut ids: Vec<String> = tokens.iter().filter(|t| is_uuid(t)).cloned().collect();
    let names: Vec<&String> = tokens.iter().filter(|t| !is_uuid(t)).collect();
    if !names.is_empty() {
        let mut by_name: HashMap<String, Vec<String>> = HashMap::new();
        for (id, name) in states {
            by_name
                .entry(name.to_lowercase())
                .or_default()
                .push(id.clone());
        }
        let unknown: Vec<String> = names
            .iter()
            .filter(|name| !by_name.contains_key(&name.to_lowercase()))
            .map(|name| (*name).clone())
            .collect();
        if !unknown.is_empty() {
            let known: std::collections::HashSet<String> =
                states.iter().map(|(_, name)| name.clone()).collect();
            let valid = sort_valid_names(&known).join(", ");
            return Err(WorkItemFilterError::message(format!(
                "Unknown state name(s): {}. Valid states: {valid}.",
                unknown.join(", ")
            )));
        }
        for name in names {
            if let Some(found) = by_name.get(&name.to_lowercase()) {
                ids.extend(found.iter().cloned());
            }
        }
    }
    Ok(ids)
}

/// `_resolve_labels` (`utils/issue_filters.py:522-543`): UUID tokens pass
/// through verbatim; names resolve case-insensitively against the scoped
/// label rows the caller loaded with [`labels_lookup_sql`]. An empty scope
/// renders the `(none)` fallback (ported quirk 9).
pub fn resolve_labels(
    tokens: &[String],
    labels: &[(String, String)],
) -> Result<Vec<String>, WorkItemFilterError> {
    let mut ids: Vec<String> = tokens.iter().filter(|t| is_uuid(t)).cloned().collect();
    let names: Vec<&String> = tokens.iter().filter(|t| !is_uuid(t)).collect();
    if !names.is_empty() {
        let mut by_name: HashMap<String, Vec<String>> = HashMap::new();
        for (id, name) in labels {
            by_name
                .entry(name.to_lowercase())
                .or_default()
                .push(id.clone());
        }
        let unknown: Vec<String> = names
            .iter()
            .filter(|name| !by_name.contains_key(&name.to_lowercase()))
            .map(|name| (*name).clone())
            .collect();
        if !unknown.is_empty() {
            let known: std::collections::HashSet<String> =
                labels.iter().map(|(_, name)| name.clone()).collect();
            let mut valid = sort_valid_names(&known).join(", ");
            if valid.is_empty() {
                valid = "(none)".to_owned();
            }
            return Err(WorkItemFilterError::message(format!(
                "Unknown label name(s): {}. Valid labels: {valid}.",
                unknown.join(", ")
            )));
        }
        for name in names {
            if let Some(found) = by_name.get(&name.to_lowercase()) {
                ids.extend(found.iter().cloned());
            }
        }
    }
    Ok(ids)
}

/// Split one parent token (`utils/issue_filters.py:551-556`):
/// `rpartition("-")` with a non-empty identifier and an ASCII-digit
/// sequence. Python's `sequence.isdigit()` is Unicode-aware and `int()`
/// then raises on non-ASCII digits (an uncaught 500); the port answers 400
/// there — unreachable from real identifiers, and a one-line divergence
/// (ported quirk 13).
/// Overflowing magnitudes stay valid-but-unknown: Postgres widens the
/// comparison and matches nothing, so Python reports "Unknown parent".
fn split_parent_token(token: &str) -> Result<Option<(&str, i64)>, WorkItemFilterError> {
    if is_uuid(token) {
        return Ok(None);
    }
    let invalid = || {
        WorkItemFilterError::message(format!(
            "Invalid parent '{token}': expected an issue UUID, an identifier like PROJ-123, or null."
        ))
    };
    let Some((identifier, sequence)) = token.rsplit_once('-') else {
        return Err(invalid());
    };
    if identifier.is_empty() || sequence.is_empty() || !sequence.bytes().all(|b| b.is_ascii_digit())
    {
        return Err(invalid());
    }
    match sequence.parse::<i64>() {
        Ok(number) => Ok(Some((identifier, number))),
        // `int()` is unbounded in Python and the comparison then matches
        // nothing: "Unknown parent", not "Invalid parent".
        Err(_) => Err(WorkItemFilterError::message(format!(
            "Unknown parent issue '{token}'."
        ))),
    }
}

/// `_resolve_parents` (`utils/issue_filters.py:545-571`): UUID tokens pass
/// through verbatim; `PROJ-123` identifiers resolve through `resolve`, which
/// the handler implements with [`parent_lookup_sql`] (returning the row id
/// or `None`). The identifier match is `iexact`; `resolve` receives the raw
/// identifier token and the parsed sequence number.
pub fn resolve_parents(
    tokens: &[String],
    resolve: impl Fn(&str, i64) -> Option<String>,
) -> Result<Vec<String>, WorkItemFilterError> {
    let mut ids = Vec::with_capacity(tokens.len());
    for token in tokens {
        match split_parent_token(token)? {
            None => ids.push(token.clone()),
            Some((identifier, sequence)) => match resolve(identifier, sequence) {
                Some(id) => ids.push(id),
                None => {
                    return Err(WorkItemFilterError::message(format!(
                        "Unknown parent issue '{token}'."
                    )));
                }
            },
        }
    }
    Ok(ids)
}

/// `work_item_list_filters` (`utils/issue_filters.py:573-654`): resolve the
/// six agent-facing keys into kwargs for `Issue.objects.filter`, in Python
/// validation order (state, state_group, priority, parent, labels,
/// assignees — the first failure wins).
///
/// `params` is the single-value query map (`QueryDict.get` takes the *last*
/// value on repeats; the handler collapses repeats that way). `states` and
/// `labels` are the `(id, name)` rows from [`states_lookup_sql`] and
/// [`labels_lookup_sql`]; `resolve_parent` answers one
/// [`parent_lookup_sql`] per identifier token. `today` feeds the db kernel
/// (no date leaf can appear in `normalized`, so it is never read).
/// Absent or blank keys are ignored: empty params yield an empty filter.
pub fn compile_work_item_filters(
    params: &HashMap<String, String>,
    states: &[(String, String)],
    labels: &[(String, String)],
    resolve_parent: impl Fn(&str, i64) -> Option<String>,
    today: NaiveDate,
) -> Result<IssueFilter, WorkItemFilterError> {
    let mut normalized: HashMap<String, String> = HashMap::new();

    let tokens = split_tokens(params.get("state").map(String::as_str));
    if !tokens.is_empty() {
        normalized.insert(
            "state".to_owned(),
            resolve_states(&tokens, states)?.join(","),
        );
    }

    let groups: Vec<String> = split_tokens(params.get("state_group").map(String::as_str))
        .iter()
        .map(|group| group.to_lowercase())
        .collect();
    if !groups.is_empty() {
        let invalid: Vec<&str> = groups
            .iter()
            .filter(|group| !STATE_ORDER.contains(&group.as_str()))
            .map(String::as_str)
            .collect();
        if !invalid.is_empty() {
            return Err(WorkItemFilterError::message(format!(
                "Unknown state group(s): {}. Valid groups: {}.",
                invalid.join(", "),
                STATE_ORDER.join(", ")
            )));
        }
        normalized.insert("state_group".to_owned(), groups.join(","));
    }

    let priorities: Vec<String> = split_tokens(params.get("priority").map(String::as_str))
        .iter()
        .map(|priority| priority.to_lowercase())
        .collect();
    if !priorities.is_empty() {
        let invalid: Vec<&str> = priorities
            .iter()
            .filter(|priority| !VALID_PRIORITIES.contains(&priority.as_str()))
            .map(String::as_str)
            .collect();
        if !invalid.is_empty() {
            return Err(WorkItemFilterError::message(format!(
                "Unknown priority value(s): {}. Valid priorities: {}.",
                invalid.join(", "),
                VALID_PRIORITIES.join(", ")
            )));
        }
        normalized.insert("priority".to_owned(), priorities.join(","));
    }

    let parents = split_tokens(params.get("parent").map(String::as_str));
    if !parents.is_empty() {
        let nulls = parents
            .iter()
            .filter(|p| p.to_lowercase() == "null" || p.to_lowercase() == "none")
            .count();
        if nulls > 0 && nulls != parents.len() {
            return Err(WorkItemFilterError::message(
                "parent=null cannot be combined with specific parent issues.",
            ));
        }
        // `filter_parent` spells "top-level only" as the literal "None".
        let value = if nulls > 0 {
            "None".to_owned()
        } else {
            resolve_parents(&parents, resolve_parent)?.join(",")
        };
        normalized.insert("parent".to_owned(), value);
    }

    let mut filters = if normalized.is_empty() {
        IssueFilter::default()
    } else {
        issue_filters_get(&normalized, "", today).map_err(|_| WorkItemFilterError::DateOverflow)?
    };

    let tokens = split_tokens(params.get("labels").map(String::as_str));
    if !tokens.is_empty() {
        // Through-model in one join so a soft-deleted label link never
        // matches (`filter_labels` would join M2M and through separately).
        filters.set(
            "label_issue__label_id__in".to_owned(),
            FilterValue::Strings(resolve_labels(&tokens, labels)?),
        );
        filters.set(
            "label_issue__deleted_at__isnull".to_owned(),
            FilterValue::Flag(true),
        );
    }

    let tokens = split_tokens(params.get("assignees").map(String::as_str));
    if !tokens.is_empty() {
        let invalid: Vec<&str> = tokens
            .iter()
            .filter(|token| !is_uuid(token))
            .map(String::as_str)
            .collect();
        if !invalid.is_empty() {
            return Err(WorkItemFilterError::message(format!(
                "Invalid assignee id(s): {}. Expected user UUIDs.",
                invalid.join(", ")
            )));
        }
        filters.set(
            "issue_assignee__assignee_id__in".to_owned(),
            FilterValue::Strings(tokens),
        );
        filters.set(
            "issue_assignee__deleted_at__isnull".to_owned(),
            FilterValue::Flag(true),
        );
    }

    Ok(filters)
}

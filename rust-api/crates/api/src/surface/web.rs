//! The web request surface: session → `Actor`, `OpError` → web response,
//! and the one shared request-body negotiation entry.
//!
//! The web issue update handlers call this surface for session resolution,
//! body negotiation and `OpError` rendering.

use std::collections::BTreeMap;

use axum::extract::{FromRequestParts, Request};
use axum::http::{header, request::Parts, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::{Map, Value};
use uuid::Uuid;

use pidash_services::operations::actor::{Actor, Credential, Surface};
use pidash_services::operations::error::{
    ArchivedInfo, ConflictKind, Entity, FieldViolation, ForbidReason, OpError, RuleViolation,
};

use crate::middleware::SessionHandle;
use crate::state::AppState;
use crate::v1_cycles_modules::body::{self as shared_body, BodySpec, FilePart, NegotiatedBody};
use crate::v1_cycles_modules::json::{
    self as shared_json, to_serde_publish, JsonFail, JSON_PARSE_PREFIX,
};

/// Exact bytes of the DRF `IsAuthenticated` denial (`401`).
pub const UNAUTHENTICATED_BODY: &str =
    r#"{"detail":"Authentication credentials were not provided."}"#;
/// `handle_exception`'s `ObjectDoesNotExist` branch (`404`).
pub const NOT_FOUND_BODY: &str = r#"{"error":"The required object does not exist."}"#;
/// `Project.resolve` miss (`404`, `{"detail":"Project not found"}`).
pub const PROJECT_NOT_FOUND_BODY: &str = r#"{"detail":"Project not found"}"#;

/// Why the web surface could not turn a request into a successful
/// response.
///
/// Transport failures live beside [`OpError`] so a handler can use one
/// `WebResult` throughout: an operation error goes through
/// [`render_error`], a body negotiation failure through the web
/// transport arms below.
#[derive(Debug)]
pub enum WebError {
    /// An operation refused the request.
    Op(OpError),
    /// `415`, DRF `UnsupportedMediaType`.
    UnsupportedMediaType(String),
    /// `400`, `{"detail": ...}` (`ParseError` / body-layer detail).
    BadDetail(String),
    /// `502`, truncated request-body read.
    TruncatedBody,
    /// `500`, generic branch.
    ServerError,
}

impl From<OpError> for WebError {
    fn from(error: OpError) -> Self {
        Self::Op(error)
    }
}

impl IntoResponse for WebError {
    fn into_response(self) -> Response {
        match self {
            WebError::Op(error) => render_error(error),
            WebError::UnsupportedMediaType(message) => {
                detail_response(StatusCode::UNSUPPORTED_MEDIA_TYPE, &message)
            }
            WebError::BadDetail(message) => detail_response(StatusCode::BAD_REQUEST, &message),
            WebError::TruncatedBody => crate::middleware::truncated_body(),
            WebError::ServerError => json_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                pidash_compat::response::SERVER_ERROR_BODY,
            ),
        }
    }
}

/// A web handler result: `Ok` or a [`WebError`] rendered in web shape.
pub type WebResult<T> = Result<T, WebError>;

/// The web session's authenticated actor.
///
/// This is the one session-to-[`Actor`] extractor: it reads
/// `_auth_user_id` from the request session (marking the session
/// accessed, like Django's `request.user` read), loads the active user's
/// stored timezone, and builds the shared actor with
/// [`Credential::Session`] and [`Surface::Web`]. A missing/malformed
/// session user, an inactive user or a missing user row is unauthenticated
/// (`401`); a database or state failure is internal (`500`).
#[derive(Debug, Clone)]
pub struct WebSession {
    actor: Actor,
}

impl WebSession {
    /// The authenticated actor for the operation.
    pub fn as_actor(&self) -> &Actor {
        &self.actor
    }

    /// Consume the extractor and return the actor.
    pub fn into_actor(self) -> Actor {
        self.actor
    }

    /// The validated session timezone the response renderers use.
    pub fn timezone(&self) -> chrono_tz::Tz {
        self.actor
            .timezone
            .as_deref()
            .and_then(|name| name.parse().ok())
            .unwrap_or(chrono_tz::Tz::UTC)
    }

    /// Resolve a session handle (from the extractor or a handler's
    /// `Extension`) into the authenticated web actor. Missing/malformed
    /// sessions, missing users and inactive users are unauthenticated
    /// (`401`); a database failure or an unparseable stored timezone is
    /// internal (`500`).
    pub async fn resolve(
        state: &AppState,
        handle: Option<&SessionHandle>,
    ) -> Result<Self, WebError> {
        let user_id = session_user_id(handle)?;
        let pool = state
            .pools()
            .map(|pools| pools.primary())
            .ok_or(WebError::Op(OpError::Internal))?;
        let (timezone, active) = pidash_services::read::fetch_session_user(pool, user_id)
            .await
            .map_err(|_| WebError::Op(OpError::Internal))?
            .ok_or(WebError::Op(OpError::Unauthenticated))?;
        if !active {
            return Err(WebError::Op(OpError::Unauthenticated));
        }
        timezone
            .parse::<chrono_tz::Tz>()
            .map_err(|_| WebError::Op(OpError::Internal))?;
        Ok(Self {
            actor: Actor {
                user_id,
                timezone: Some(timezone),
                credential: Credential::Session,
                surface: Surface::Web,
                // The web frontend sends no run id.
                run: None,
            },
        })
    }
}

impl FromRequestParts<AppState> for WebSession {
    type Rejection = WebError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        Self::resolve(state, parts.extensions.get::<SessionHandle>()).await
    }
}

/// Read `_auth_user_id` from the live session. Any failure (no session
/// handle, no key, a non-string or non-UUID id) is anonymous.
fn session_user_id(handle: Option<&SessionHandle>) -> Result<Uuid, WebError> {
    let handle = handle.ok_or(WebError::Op(OpError::Unauthenticated))?;
    let mut session = handle.snapshot();
    let raw = session
        .get("_auth_user_id")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or(WebError::Op(OpError::Unauthenticated))?;
    raw.parse::<Uuid>()
        .map_err(|_| WebError::Op(OpError::Unauthenticated))
}

/// One negotiated web request body: the text map, uploaded files per key,
/// and whether the body came from an HTML form (where repeated values and
/// blanks follow HTML-input semantics rather than JSON's).
#[derive(Debug, Clone)]
pub struct Body {
    pub value: Value,
    pub files: BTreeMap<String, Vec<FilePart>>,
    pub is_html: bool,
}

/// The one web request-body negotiation entry: read the body (after the
/// body-limit layer already ran), run the shared DRF content-type
/// negotiation (`empty` / JSON text / form / multipart) with the caller's
/// [`BodySpec`], and parse JSON text through the shared CPython-error
/// parser. Transport failures render as the web statuses:
/// `415`/`400 {"detail": ...}`, `400` JSON parse detail, `500` recursion
/// or body-layer server error, and `502` for a truncated body read.
#[allow(clippy::result_large_err)]
pub async fn negotiate(request: Request, spec: &BodySpec) -> Result<Body, WebError> {
    let (parts, body) = request.into_parts();
    let bytes = crate::middleware::body_limit::read_request_bytes(body)
        .await
        .map_err(|_| WebError::TruncatedBody)?;
    let negotiated =
        shared_body::negotiate_body(&parts.headers, &bytes, spec).map_err(body_error)?;
    match negotiated {
        NegotiatedBody::Empty => Ok(Body {
            value: Value::Object(Map::new()),
            files: BTreeMap::new(),
            is_html: false,
        }),
        NegotiatedBody::JsonText { text, .. } => {
            match shared_json::parse_request_data(text.as_bytes()) {
                Ok(parsed) => Ok(Body {
                    value: to_serde_publish(&parsed),
                    files: BTreeMap::new(),
                    is_html: false,
                }),
                Err(JsonFail::Message(detail)) => {
                    Err(WebError::BadDetail(format!("{JSON_PARSE_PREFIX}{detail}")))
                }
                Err(JsonFail::Recursion) => Err(WebError::ServerError),
            }
        }
        NegotiatedBody::Form { map, files, .. } => Ok(Body {
            value: Value::Object(map),
            files,
            is_html: true,
        }),
    }
}

fn body_error(error: shared_body::BodyError) -> WebError {
    match error {
        shared_body::BodyError::UnsupportedMediaType(message) => {
            WebError::UnsupportedMediaType(message)
        }
        shared_body::BodyError::ParseDetail(message) => WebError::BadDetail(message),
        shared_body::BodyError::ServerError => WebError::ServerError,
    }
}

/// The one `OpError` → web response renderer.
///
/// Statuses and bodies are the web frontend's wire shape: `401` DRF
/// unauthenticated, `403` allow-style permission body (with the
/// not-issue-runner and agent-refusal bodies where they apply), `404`
/// the object/project miss bodies, `409` archived/conflict bodies, `400`
/// serializer-style field/rule errors, `412` the stale-write body, and
/// `500` the stock server-error body.
pub fn render_error(error: OpError) -> Response {
    match error {
        OpError::Unauthenticated => json_response(StatusCode::UNAUTHORIZED, UNAUTHENTICATED_BODY),
        OpError::Forbidden(reason) => forbidden_response(&reason),
        OpError::NotFound(Entity::Project) => {
            json_response(StatusCode::NOT_FOUND, PROJECT_NOT_FOUND_BODY)
        }
        OpError::NotFound(_) => json_response(StatusCode::NOT_FOUND, NOT_FOUND_BODY),
        OpError::ProjectArchived(info) => json_response(StatusCode::CONFLICT, archived_body(&info)),
        OpError::Invalid(violations) => {
            json_response(StatusCode::BAD_REQUEST, invalid_body(&violations))
        }
        OpError::Rule(rule) => json_response(StatusCode::BAD_REQUEST, rule_body(&rule)),
        OpError::Conflict(kind) => json_response(StatusCode::CONFLICT, conflict_body(kind)),
        OpError::Stale { current_sha } => {
            json_response(StatusCode::PRECONDITION_FAILED, stale_body(&current_sha))
        }
        OpError::Internal => json_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            pidash_compat::response::SERVER_ERROR_BODY,
        ),
    }
}

fn forbidden_response(reason: &ForbidReason) -> Response {
    match reason {
        ForbidReason::NotIssueRunner => json_response(
            StatusCode::FORBIDDEN,
            pidash_services::domain::project_settings::not_issue_runner_body(),
        ),
        ForbidReason::AgentRefused(action) => {
            let message = format!(
                "{action} is a human action; it cannot be requested from inside an agent run"
            );
            json_response(
                StatusCode::FORBIDDEN,
                pidash_compat::response::error_body(&message),
            )
        }
        ForbidReason::NotMember
        | ForbidReason::RoleTooLow
        | ForbidReason::CreatorChanged
        | ForbidReason::RoleOnlyField(_)
        | ForbidReason::OwnerOnly
        | ForbidReason::GuestScoped
        | ForbidReason::NotAdminOrCreator
        | ForbidReason::Custom(_) => json_response(
            StatusCode::FORBIDDEN,
            crate::permissions::PERMISSION_DENIED_BODY,
        ),
    }
}

fn archived_body(info: &ArchivedInfo) -> String {
    let project = crate::project_archived::ArchivedProject {
        identifier: info.identifier.clone(),
        archived_at: info.archived_at,
    };
    crate::project_archived::archived_body(&project)
}

/// Serializer-style field error map in the order violations arrive,
/// echoing the caller's wire key when one is known. A plain field renders
/// `{"field": ["message", ...]}`; a list field's per-index violations
/// render DRF's dict shape `{"field": {"0": ["message"], "2": [...]}}`.
/// Repeated keys merge without dropping either message.
fn invalid_body(violations: &[FieldViolation]) -> String {
    struct Group {
        scalar: Vec<Value>,
        indexed: Map<String, Value>,
        has_indexed: bool,
    }
    fn message(violation: &FieldViolation) -> &str {
        violation.message.as_deref().unwrap_or(violation.rule)
    }
    let mut map: Map<String, Value> = Map::new();
    let mut groups: Vec<(String, Group)> = Vec::new();
    for violation in violations {
        let key = violation
            .wire
            .clone()
            .unwrap_or_else(|| violation.field.key().to_owned());
        let position = match groups.iter().position(|(existing, _)| *existing == key) {
            Some(position) => position,
            None => {
                groups.push((
                    key,
                    Group {
                        scalar: Vec::new(),
                        indexed: Map::new(),
                        has_indexed: false,
                    },
                ));
                groups.len() - 1
            }
        };
        let group = &mut groups[position].1;
        match violation.index {
            Some(index) => {
                group.has_indexed = true;
                let slot = group
                    .indexed
                    .entry(index.to_string())
                    .or_insert_with(|| Value::Array(Vec::new()));
                if let Value::Array(items) = slot {
                    items.push(Value::String(message(violation).to_owned()));
                }
            }
            None => group
                .scalar
                .push(Value::String(message(violation).to_owned())),
        }
    }
    for (key, group) in groups {
        let value = if group.has_indexed {
            let mut indexed = group.indexed;
            if !group.scalar.is_empty() {
                indexed.insert("non_field_errors".to_owned(), Value::Array(group.scalar));
            }
            Value::Object(indexed)
        } else {
            Value::Array(group.scalar)
        };
        map.insert(key, value);
    }
    Value::Object(map).to_string()
}

fn rule_body(rule: &RuleViolation) -> String {
    match rule {
        RuleViolation::StartExceedsTarget => {
            r#"{"non_field_errors":["Start date cannot exceed target date"]}"#.to_owned()
        }
        RuleViolation::StateWrongProject => {
            r#"{"non_field_errors":["State is not valid please pass a valid state_id"]}"#
                .to_owned()
        }
        RuleViolation::ParentWrongProject => {
            r#"{"non_field_errors":["Parent is not valid issue_id please pass a valid issue_id"]}"#
                .to_owned()
        }
        RuleViolation::EstimatePointWrongProject => {
            r#"{"non_field_errors":["Estimate point is not valid please pass a valid estimate_point_id"]}"#
                .to_owned()
        }
        RuleViolation::InvalidHtml => {
            r#"{"non_field_errors":["Invalid HTML passed"]}"#.to_owned()
        }
        RuleViolation::HtmlContentInvalid => {
            r#"{"error":["html content is not valid"]}"#.to_owned()
        }
        RuleViolation::BinaryInvalid => {
            r#"{"description_binary":["Invalid binary data"]}"#.to_owned()
        }
        RuleViolation::PodWrongProject => {
            r#"{"assigned_pod_id":["pod is in a different project"]}"#.to_owned()
        }
        RuleViolation::PodReassignActiveRun => {
            r#"{"assigned_pod_id":["cannot reassign pod while the issue has an active run"]}"#
                .to_owned()
        }
        RuleViolation::WorkTypeLocked => {
            r#"{"error":"work_type is locked while the issue is being worked; only a human can change it"}"#
                .to_owned()
        }
        RuleViolation::UnknownWorkType => serde_json::json!({
            "work_type": [pidash_services::prompting::work_types::unknown_work_type_message()],
        })
        .to_string(),
        RuleViolation::RunnerNotFound => {
            r#"{"assigned_runner":["runner not found"]}"#.to_owned()
        }
        RuleViolation::RunnerWrongProject => {
            r#"{"assigned_runner":["runner is in a different project"]}"#.to_owned()
        }
        RuleViolation::RunnerPodMismatch => {
            r#"{"assigned_runner":["runner is in a different pod"]}"#.to_owned()
        }
        RuleViolation::RunnerRevoked => {
            r#"{"assigned_runner":["runner has been revoked"]}"#.to_owned()
        }
        RuleViolation::RunnerOwnerNotOnIssue => {
            r#"{"assigned_runner":["the runner's owner is not on this issue"]}"#.to_owned()
        }
        RuleViolation::ActiveRunInProgress => {
            r#"{"assigned_runner":["the issue has an active run; changes take effect on the next run"]}"#
                .to_owned()
        }
        RuleViolation::ExecutorUnknown => {
            r#"{"agent_executor":["unknown agent executor"]}"#.to_owned()
        }
        RuleViolation::ExecutorMidFlight => {
            r#"{"agent_executor":["cannot change the execution target while the issue has an active run"]}"#
                .to_owned()
        }
        RuleViolation::Custom(message) => {
            pidash_compat::response::error_body(message)
        }
    }
}

fn conflict_body(kind: ConflictKind) -> String {
    match kind {
        ConflictKind::ExternalDuplicate { existing, .. } => {
            let mut map = Map::with_capacity(2);
            map.insert(
                "error".to_owned(),
                Value::String(
                    "Issue with the same external id and external source already exists".to_owned(),
                ),
            );
            map.insert("id".to_owned(), Value::String(existing));
            Value::Object(map).to_string()
        }
        ConflictKind::GitSynced => pidash_compat::response::error_body(
            "This issue is synced from a Git provider. Unbind the project's repository to edit.",
        ),
        ConflictKind::AlreadyExists(entity) => {
            pidash_compat::response::error_body(&format!("{} already exists", entity.as_str()))
        }
        ConflictKind::Custom(message) => pidash_compat::response::error_body(&message),
    }
}

fn stale_body(current_sha: &str) -> String {
    let mut map = Map::with_capacity(2);
    map.insert(
        "error".to_owned(),
        Value::String("workpad changed since you read it".to_owned()),
    );
    map.insert(
        "body_sha256".to_owned(),
        Value::String(current_sha.to_owned()),
    );
    Value::Object(map).to_string()
}

fn detail_response(status: StatusCode, message: &str) -> Response {
    let body = format!(
        "{{\"detail\":{}}}",
        serde_json::to_string(message).expect("detail message serializes")
    );
    json_response(status, body)
}

fn json_response(status: StatusCode, body: impl Into<String>) -> Response {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json")
        .body(axum::body::Body::from(body.into()))
        .expect("json response")
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{TimeZone, Utc};
    use http_body_util::BodyExt as _;
    use pidash_services::operations::error::Field;

    use crate::middleware::RequestSession;

    fn state() -> AppState {
        AppState::with_settings("0.1.0", pidash_db::config::Settings::test_defaults())
    }

    async fn response_parts(response: Response) -> (StatusCode, String) {
        let status = response.status();
        let bytes = response
            .into_body()
            .collect()
            .await
            .expect("collect body")
            .to_bytes();
        (
            status,
            String::from_utf8(bytes.to_vec()).expect("utf8 body"),
        )
    }

    fn empty_request() -> Request {
        Request::builder()
            .uri("/")
            .body(axum::body::Body::empty())
            .expect("request")
    }

    fn request_with(
        content_type: Option<&str>,
        content_length: Option<&str>,
        body: &str,
    ) -> Request {
        let mut builder = Request::builder().method("POST").uri("/");
        if let Some(content_type) = content_type {
            builder = builder.header(header::CONTENT_TYPE, content_type);
        }
        if let Some(content_length) = content_length {
            builder = builder.header(header::CONTENT_LENGTH, content_length);
        }
        builder
            .body(axum::body::Body::from(body.to_owned()))
            .expect("request")
    }

    #[test]
    fn session_user_id_reads_a_uuid_or_is_anonymous() {
        let handle = SessionHandle::new(RequestSession::empty());
        assert!(session_user_id(Some(&handle)).is_err());

        let mut session = RequestSession::empty();
        session.set(
            "_auth_user_id".to_owned(),
            Value::String(Uuid::nil().to_string()),
        );
        let handle = SessionHandle::new(session);
        assert_eq!(session_user_id(Some(&handle)).ok(), Some(Uuid::nil()));

        let mut session = RequestSession::empty();
        session.set(
            "_auth_user_id".to_owned(),
            Value::String("not-a-uuid".to_owned()),
        );
        let handle = SessionHandle::new(session);
        assert!(session_user_id(Some(&handle)).is_err());

        assert!(session_user_id(None).is_err());
    }

    #[tokio::test]
    async fn extractor_rejects_missing_session_with_401() {
        let state = state();
        let (mut parts, _) = empty_request().into_parts();
        let error = WebSession::from_request_parts(&mut parts, &state)
            .await
            .expect_err("no session rejects");
        let (status, body) = response_parts(error.into_response()).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(body, UNAUTHENTICATED_BODY);
    }

    #[tokio::test]
    async fn extractor_rejects_malformed_session_id_with_401() {
        let state = state();
        let mut session = RequestSession::empty();
        session.set(
            "_auth_user_id".to_owned(),
            Value::String("bogus".to_owned()),
        );
        let (mut parts, _) = empty_request().into_parts();
        parts.extensions.insert(SessionHandle::new(session));
        let error = WebSession::from_request_parts(&mut parts, &state)
            .await
            .expect_err("malformed id rejects");
        let (status, _) = response_parts(error.into_response()).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn extractor_without_pools_is_internal() {
        let state = state();
        let mut session = RequestSession::empty();
        session.set(
            "_auth_user_id".to_owned(),
            Value::String(Uuid::new_v4().to_string()),
        );
        let (mut parts, _) = empty_request().into_parts();
        parts.extensions.insert(SessionHandle::new(session));
        let error = WebSession::from_request_parts(&mut parts, &state)
            .await
            .expect_err("no pools rejects");
        let (status, body) = response_parts(error.into_response()).await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(body, pidash_compat::response::SERVER_ERROR_BODY);
    }

    #[tokio::test]
    async fn render_error_covers_web_statuses_and_bodies() {
        let cases: Vec<(OpError, StatusCode, String)> = vec![
            (
                OpError::Unauthenticated,
                StatusCode::UNAUTHORIZED,
                UNAUTHENTICATED_BODY.to_owned(),
            ),
            (
                OpError::Forbidden(ForbidReason::RoleTooLow),
                StatusCode::FORBIDDEN,
                crate::permissions::PERMISSION_DENIED_BODY.to_owned(),
            ),
            (
                OpError::Forbidden(ForbidReason::NotIssueRunner),
                StatusCode::FORBIDDEN,
                pidash_services::domain::project_settings::not_issue_runner_body(),
            ),
            (
                OpError::Forbidden(ForbidReason::AgentRefused("Run AI".to_owned())),
                StatusCode::FORBIDDEN,
                r#"{"error":"Run AI is a human action; it cannot be requested from inside an agent run"}"#
                    .to_owned(),
            ),
            (
                OpError::NotFound(Entity::Project),
                StatusCode::NOT_FOUND,
                PROJECT_NOT_FOUND_BODY.to_owned(),
            ),
            (
                OpError::NotFound(Entity::Issue),
                StatusCode::NOT_FOUND,
                NOT_FOUND_BODY.to_owned(),
            ),
            (
                OpError::ProjectArchived(ArchivedInfo {
                    identifier: "PROJ".to_owned(),
                    archived_at: Utc.with_ymd_and_hms(2026, 11, 13, 18, 57, 37).unwrap(),
                }),
                StatusCode::CONFLICT,
                crate::project_archived::archived_body(&crate::project_archived::ArchivedProject {
                    identifier: "PROJ".to_owned(),
                    archived_at: Utc.with_ymd_and_hms(2026, 11, 13, 18, 57, 37).unwrap(),
                }),
            ),
            (
                OpError::Invalid(vec![
                    FieldViolation::new(Field::Name, "required", None),
                    FieldViolation::new(Field::Labels, "invalid", Some("label_ids".to_owned())),
                ]),
                StatusCode::BAD_REQUEST,
                r#"{"name":["required"],"label_ids":["invalid"]}"#.to_owned(),
            ),
            (
                OpError::Rule(RuleViolation::WorkTypeLocked),
                StatusCode::BAD_REQUEST,
                r#"{"error":"work_type is locked while the issue is being worked; only a human can change it"}"#
                    .to_owned(),
            ),
            (
                OpError::Conflict(ConflictKind::ExternalDuplicate {
                    existing: "issue-1".to_owned(),
                    conflicting: "issue-2".to_owned(),
                }),
                StatusCode::CONFLICT,
                r#"{"error":"Issue with the same external id and external source already exists","id":"issue-1"}"#
                    .to_owned(),
            ),
            (
                OpError::Stale {
                    current_sha: "abc123".to_owned(),
                },
                StatusCode::PRECONDITION_FAILED,
                r#"{"error":"workpad changed since you read it","body_sha256":"abc123"}"#
                    .to_owned(),
            ),
            (
                OpError::Internal,
                StatusCode::INTERNAL_SERVER_ERROR,
                pidash_compat::response::SERVER_ERROR_BODY.to_owned(),
            ),
        ];
        for (error, expected_status, expected_body) in cases {
            let (status, body) = response_parts(render_error(error)).await;
            assert_eq!(status, expected_status);
            assert_eq!(body, expected_body);
        }
    }

    #[test]
    fn invalid_body_merges_repeated_wire_keys() {
        let body = invalid_body(&[
            FieldViolation::new(Field::Labels, "invalid", Some("labels".to_owned())),
            FieldViolation::new(Field::Labels, "max_length", Some("labels".to_owned())),
        ]);
        assert_eq!(body, r#"{"labels":["invalid","max_length"]}"#);
    }

    #[tokio::test]
    async fn negotiate_empty_content_length_is_empty_object() {
        let request = request_with(Some("application/json"), Some("0"), "");
        let body = negotiate(
            request,
            &BodySpec {
                list_fields: &[],
                skip_blank_fields: &[],
            },
        )
        .await
        .expect("empty body");
        assert_eq!(body.value, Value::Object(Map::new()));
        assert!(body.files.is_empty());
        assert!(!body.is_html);
    }

    #[tokio::test]
    async fn negotiate_json_parses_values() {
        let json = r#"{"assignee_ids":["a","b"],"name":"Work"}"#;
        let request = request_with(
            Some("application/json"),
            Some(&json.len().to_string()),
            json,
        );
        let body = negotiate(
            request,
            &BodySpec {
                list_fields: &["assignee_ids"],
                skip_blank_fields: &[],
            },
        )
        .await
        .expect("json body");
        assert_eq!(
            body.value,
            serde_json::json!({"assignee_ids": ["a", "b"], "name": "Work"})
        );
        assert!(body.files.is_empty());
        assert!(!body.is_html);
    }

    #[tokio::test]
    async fn negotiate_form_uses_list_fields_and_marks_html() {
        let form = "assignee_ids=a&assignee_ids=b&name=Work";
        let request = request_with(
            Some("application/x-www-form-urlencoded"),
            Some(&form.len().to_string()),
            form,
        );
        let body = negotiate(
            request,
            &BodySpec {
                list_fields: &["assignee_ids"],
                skip_blank_fields: &[],
            },
        )
        .await
        .expect("form body");
        assert_eq!(
            body.value,
            serde_json::json!({"assignee_ids": ["a", "b"], "name": "Work"})
        );
        assert!(body.is_html);
    }

    #[tokio::test]
    async fn negotiate_maps_transport_and_parse_failures() {
        let request = request_with(None, Some("2"), "{}");
        let error = negotiate(
            request,
            &BodySpec {
                list_fields: &[],
                skip_blank_fields: &[],
            },
        )
        .await
        .expect_err("missing content type");
        let (status, body) = response_parts(error.into_response()).await;
        assert_eq!(status, StatusCode::UNSUPPORTED_MEDIA_TYPE);
        assert!(
            body.starts_with(r#"{"detail":"Unsupported media type"#),
            "{body}"
        );

        let request = request_with(Some("application/json"), Some("1"), "{");
        let error = negotiate(
            request,
            &BodySpec {
                list_fields: &[],
                skip_blank_fields: &[],
            },
        )
        .await
        .expect_err("malformed json");
        let (status, body) = response_parts(error.into_response()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(
            body.starts_with(r#"{"detail":"JSON parse error - "#),
            "{body}"
        );
    }
}

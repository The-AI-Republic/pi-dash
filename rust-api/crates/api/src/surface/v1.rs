//! The v1 request surface: API-key / machine-token → `Actor` (including the
//! run context) and `OpError` → v1 response.
//!
//! A v1 write handler resolves the caller through [`V1Actor`], resolves an
//! issue-scoped run context when the action reads one, calls the typed
//! operation and renders a refusal through [`render_error`].

use axum::extract::FromRequestParts;
use axum::http::{request::Parts, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::{Map, Value};
use uuid::Uuid;

use pidash_services::operations::actor::{Actor, Credential, RunContext, Surface};
use pidash_services::operations::error::{
    ArchivedInfo, ConflictKind, Entity, FieldViolation, ForbidReason, OpError, RuleViolation,
};

use crate::state::AppState;
use crate::v1_work_items::auth_reads;
use crate::v1_work_items::perms;

/// The authenticated v1 actor, credential kind, and parsed run header.
#[derive(Debug, Clone)]
pub struct V1Actor {
    actor: Actor,
}

impl V1Actor {
    /// The authenticated actor for the operation.
    pub fn as_actor(&self) -> &Actor {
        &self.actor
    }

    /// Consume the extractor and return the actor.
    pub fn into_actor(self) -> Actor {
        self.actor
    }

    /// Resolve the agent run context for an issue-scoped request.
    ///
    /// A non-blank run header must name a run the caller may speak for
    /// (`400` when it is not a UUID or not theirs); an unknown id, a run on
    /// another issue or a finished run resolves to no run. A blank/missing
    /// header infers the caller's active run on this issue, marked
    /// non-explicit so the operation's human run-policy gate still applies.
    pub async fn resolve_issue_run(
        mut self,
        state: &AppState,
        headers: &HeaderMap,
        issue_id: Uuid,
    ) -> Result<Self, V1Error> {
        let raw = perms::run_id_header(headers)
            .map(|value| value.to_str().unwrap_or("\u{fffd}").to_owned());
        let header_present = raw
            .as_deref()
            .map(str::trim)
            .is_some_and(|header| !header.is_empty());
        let pool = state
            .pools()
            .map(|pools| pools.primary())
            .ok_or(V1Error::Op(OpError::Internal))?;
        let db = pidash_db::pool::sea_orm_connection(pool);
        let (run_by_id, newest_runs) = if header_present {
            let raw = raw.as_deref().unwrap_or("").trim();
            let run_id = Uuid::parse_str(raw).map_err(|_| V1Error::InvalidRunHeader)?;
            let run = auth_reads::run_facts_by_id(&db, run_id)
                .await
                .map_err(internal)?
                .map(auth_reads::RunFactsRow::into_facts);
            (run, Vec::new())
        } else {
            let runs = auth_reads::newest_run_facts_on_issue(&db, issue_id)
                .await
                .map_err(internal)?;
            let runs: Vec<perms::RunFacts> = runs
                .into_iter()
                .map(auth_reads::RunFactsRow::into_facts)
                .collect();
            (None, runs)
        };
        let (run, error) = perms::resolve_moved_by_run(
            raw.as_deref(),
            Some(self.actor.user_id),
            issue_id,
            run_by_id.as_ref(),
            &newest_runs,
        );
        if let Some(error) = error {
            return Err(match error {
                perms::ResolveRunError::NotUuid => V1Error::InvalidRunHeader,
                perms::ResolveRunError::NotYours => V1Error::RunNotYours,
            });
        }
        self.actor.run = run.map(|run_id| RunContext {
            run_id,
            explicit: header_present,
        });
        Ok(self)
    }

    /// Resolve the API-key (or machine-token) credential without parsing
    /// the run header. Handlers that resolve an issue-scoped run after
    /// their authorization/lookup call this, then [`resolve_issue_run`]
    /// so a malformed header keeps the old error precedence.
    ///
    /// [`resolve_issue_run`]: Self::resolve_issue_run
    pub async fn resolve_auth(state: &AppState, headers: &HeaderMap) -> Result<Self, V1Error> {
        let raw = headers
            .get(pidash_auth::token::API_KEY_HEADER)
            .and_then(|value| value.to_str().ok())
            .unwrap_or("");
        if raw.is_empty() {
            return Err(V1Error::Op(OpError::Unauthenticated));
        }
        let kind =
            pidash_auth::token::classify_token(raw).ok_or(V1Error::Op(OpError::Unauthenticated))?;
        let pool = state
            .pools()
            .map(|pools| pools.primary())
            .ok_or(V1Error::Op(OpError::Internal))?;
        let secret_key = state.settings().secret_key.as_bytes();
        let user_id = match kind {
            pidash_auth::token::TokenKind::Api => resolve_api_token(pool, raw).await?,
            pidash_auth::token::TokenKind::Machine => {
                resolve_machine_token(pool, raw, secret_key).await?
            }
        };
        let timezone =
            auth_reads::user_timezone(&pidash_db::pool::sea_orm_connection(pool), user_id)
                .await
                .map_err(internal)?;
        if matches!(kind, pidash_auth::token::TokenKind::Api) {
            let _ = pidash_services::domain::tokens::touch_api_token_last_used_by_token(
                &pidash_db::pool::sea_orm_connection(pool),
                raw,
            )
            .await;
        }
        crate::middleware::publish_logger_user_id(&user_id.to_string());
        let credential = match kind {
            pidash_auth::token::TokenKind::Api => Credential::ApiToken,
            pidash_auth::token::TokenKind::Machine => Credential::MachineToken,
        };
        Ok(Self {
            actor: Actor {
                user_id,
                timezone,
                credential,
                surface: Surface::V1,
                run: None,
            },
        })
    }

    /// Resolve the API-key (or machine-token) credential and the optional
    /// run header from the request headers.
    pub async fn resolve(state: &AppState, headers: &HeaderMap) -> Result<Self, V1Error> {
        let mut actor = Self::resolve_auth(state, headers).await?;
        actor.actor.run = parse_run_context(headers)?;
        Ok(actor)
    }
}

impl FromRequestParts<AppState> for V1Actor {
    type Rejection = V1Error;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        Self::resolve(state, &parts.headers).await
    }
}

async fn resolve_api_token(pool: &sqlx::PgPool, presented: &str) -> Result<Uuid, V1Error> {
    let row = auth_reads::live_api_token(&pidash_db::pool::sea_orm_connection(pool), presented)
        .await
        .map_err(internal)?;
    let Some(auth_reads::ApiTokenLookup {
        token,
        is_active,
        expired_at,
        user_id,
    }) = row
    else {
        return Err(V1Error::InvalidToken);
    };
    let now_unix = chrono::Utc::now().timestamp();
    let token_row = pidash_auth::token::ApiTokenRow {
        token,
        is_active,
        expired_at_unix: expired_at.map(|dt| dt.timestamp()),
    };
    pidash_auth::token::validate_api_token(Some(&token_row), presented, now_unix)
        .map_err(|_| V1Error::InvalidToken)?;
    if !pidash_services::read::is_user_active(pool, user_id)
        .await
        .map_err(internal)?
    {
        return Err(V1Error::InvalidToken);
    }
    Ok(user_id)
}

async fn resolve_machine_token(
    pool: &sqlx::PgPool,
    presented: &str,
    secret_key: &[u8],
) -> Result<Uuid, V1Error> {
    let presented_hash = pidash_auth::token::hash_token(presented, secret_key);
    let row = auth_reads::machine_token_with_device(
        &pidash_db::pool::sea_orm_connection(pool),
        &presented_hash,
    )
    .await
    .map_err(internal)?;
    let Some(auth_reads::MachineTokenLookup {
        token_hash,
        user_id,
        workspace_id,
        revoked_at,
        dev_revoked,
        expires_at,
        ..
    }) = row
    else {
        return Err(V1Error::InvalidToken);
    };
    let token_row = pidash_auth::token::MachineTokenRow {
        token_hash,
        revoked_at_unix: revoked_at.map(|dt| dt.timestamp()),
        dev_machine_revoked: dev_revoked.unwrap_or(false),
        expires_at_unix: expires_at.map(|dt| dt.timestamp()),
    };
    pidash_auth::token::validate_machine_token_static(
        Some(&token_row),
        &presented_hash,
        chrono::Utc::now().timestamp(),
    )
    .map_err(|_| V1Error::InvalidToken)?;
    if !pidash_services::read::is_user_active(pool, user_id)
        .await
        .map_err(internal)?
    {
        return Err(V1Error::InvalidToken);
    }
    let member = auth_reads::is_active_workspace_member(
        &pidash_db::pool::sea_orm_connection(pool),
        workspace_id,
        user_id,
    )
    .await
    .map_err(internal)?;
    if !member {
        let _ = pidash_services::domain::tokens::revoke_machine_token_by_hash(
            &pidash_db::pool::sea_orm_connection(pool),
            &presented_hash,
        )
        .await;
        return Err(V1Error::InvalidToken);
    }
    let _ = pidash_services::domain::tokens::touch_machine_token_last_used_by_hash(
        &pidash_db::pool::sea_orm_connection(pool),
        &presented_hash,
    )
    .await;
    Ok(user_id)
}

fn internal<E: std::fmt::Display>(error: E) -> V1Error {
    tracing::warn!(%error, site = "v1-surface", "v1 request surface database failure");
    V1Error::Op(OpError::Internal)
}

/// Parse the agent-run header (`X-Open-Dash-Run-Id` or
/// `X-Pi-Dash-Run-Id`): absent or blank is no run context, a UUID is an
/// explicit run context, anything else rejects with `400`.
fn parse_run_context(headers: &HeaderMap) -> Result<Option<RunContext>, V1Error> {
    let raw =
        perms::run_id_header(headers).map(|value| value.to_str().unwrap_or("\u{fffd}").to_owned());
    let Some(raw) = raw.as_deref().map(str::trim).filter(|raw| !raw.is_empty()) else {
        return Ok(None);
    };
    let run_id = Uuid::parse_str(raw).map_err(|_| V1Error::InvalidRunHeader)?;
    Ok(Some(RunContext {
        run_id,
        explicit: true,
    }))
}

/// The credential kind an API-key header names, without resolving the
/// token again. For handlers that authenticated through their own preamble
/// and build an operation [`Actor`] directly.
pub fn credential_from_headers(headers: &HeaderMap) -> Credential {
    let raw = headers
        .get(pidash_auth::token::API_KEY_HEADER)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    match pidash_auth::token::classify_token(raw) {
        Some(pidash_auth::token::TokenKind::Machine) => Credential::MachineToken,
        _ => Credential::ApiToken,
    }
}

/// Why the v1 surface could not turn a request into a successful response.
#[derive(Debug)]
pub enum V1Error {
    /// An operation refused the request.
    Op(OpError),
    /// `403`, invalid/expired/inactive API or machine token.
    InvalidToken,
    /// `400`, the run header is not a UUID.
    InvalidRunHeader,
    /// `400`, the run header names a run the caller may not speak for.
    RunNotYours,
}

impl From<OpError> for V1Error {
    fn from(error: OpError) -> Self {
        Self::Op(error)
    }
}

impl IntoResponse for V1Error {
    fn into_response(self) -> Response {
        match self {
            V1Error::Op(error) => render_error(error),
            V1Error::InvalidToken => v1_json_response(
                StatusCode::FORBIDDEN,
                r#"{"Detail":"Given API token is not valid"}"#,
            ),
            V1Error::InvalidRunHeader => {
                v1_json_response(StatusCode::BAD_REQUEST, perms::HEADER_NOT_UUID_BODY)
            }
            V1Error::RunNotYours => {
                v1_json_response(StatusCode::BAD_REQUEST, perms::HEADER_NOT_YOURS_BODY)
            }
        }
    }
}

/// A v1 handler result: `Ok` or a [`V1Error`] rendered in v1 shape.
pub type V1Result<T> = Result<T, V1Error>;

/// The one `OpError` → v1 response renderer.
///
/// Statuses and bodies are the v1 wire shape: `401` DRF unauthenticated,
/// `403` the class denial body (with not-issue-runner and agent-refusal
/// bodies where they apply), `404` capital-D `Detail` for projects and the
/// generic resource body otherwise, `409` archived/conflicts, `400`
/// serializer field/rule errors, `412` stale, and `500` the stock server
/// error. Every JSON body is U+2028/U+2029-escaped like the v1 handlers.
pub fn render_error(error: OpError) -> Response {
    match error {
        OpError::Unauthenticated => {
            v1_json_response(StatusCode::UNAUTHORIZED, perms::UNAUTHENTICATED_BODY)
        }
        OpError::Forbidden(reason) => forbidden_response(&reason),
        OpError::NotFound(Entity::Project) => {
            v1_json_response(StatusCode::NOT_FOUND, r#"{"Detail":"Project not found"}"#)
        }
        OpError::NotFound(_) => v1_json_response(
            StatusCode::NOT_FOUND,
            crate::v1_work_items::handlers_core::RESOURCE_NOT_FOUND_BODY,
        ),
        OpError::ProjectArchived(info) => {
            v1_json_response(StatusCode::CONFLICT, archived_body(&info))
        }
        OpError::Invalid(violations) => {
            v1_json_response(StatusCode::BAD_REQUEST, invalid_body(&violations))
        }
        OpError::Rule(RuleViolation::WorkTypeLocked) => v1_json_response(
            StatusCode::FORBIDDEN,
            rule_body(&RuleViolation::WorkTypeLocked),
        ),
        OpError::Rule(rule) => v1_json_response(StatusCode::BAD_REQUEST, rule_body(&rule)),
        OpError::Conflict(kind) => v1_json_response(StatusCode::CONFLICT, conflict_body(kind)),
        OpError::Stale { current_sha } => {
            v1_json_response(StatusCode::PRECONDITION_FAILED, stale_body(&current_sha))
        }
        OpError::Internal => v1_json_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            pidash_compat::response::SERVER_ERROR_BODY,
        ),
    }
}

fn forbidden_response(reason: &ForbidReason) -> Response {
    match reason {
        ForbidReason::NotIssueRunner => v1_json_response(
            StatusCode::FORBIDDEN,
            pidash_services::domain::project_settings::not_issue_runner_body(),
        ),
        ForbidReason::AgentRefused(action) => {
            v1_json_response(StatusCode::FORBIDDEN, perms::refusal_body(action))
        }
        ForbidReason::NotMember
        | ForbidReason::RoleTooLow
        | ForbidReason::CreatorChanged
        | ForbidReason::RoleOnlyField(_)
        | ForbidReason::OwnerOnly
        | ForbidReason::GuestScoped
        | ForbidReason::NotAdminOrCreator
        | ForbidReason::Custom(_) => {
            v1_json_response(StatusCode::FORBIDDEN, perms::CLASS_DENIAL_BODY)
        }
    }
}

fn archived_body(info: &ArchivedInfo) -> String {
    let project = crate::project_archived::ArchivedProject {
        identifier: info.identifier.clone(),
        archived_at: info.archived_at,
    };
    crate::project_archived::archived_body(&project)
}

fn invalid_body(violations: &[FieldViolation]) -> String {
    // Preserve the first-seen key order while grouping one field's
    // scalar messages into an array and its list-item failures into an
    // index-keyed object (`{"0": ["..."]}`), like DRF's serializer errors.
    struct KeyErrors {
        scalars: Vec<String>,
        indexed: std::collections::BTreeMap<usize, Vec<String>>,
    }
    let mut keys: Vec<(String, KeyErrors)> = Vec::new();
    for violation in violations {
        let key = violation
            .wire
            .clone()
            .unwrap_or_else(|| violation.field.key().to_owned());
        let message = violation
            .message
            .clone()
            .unwrap_or_else(|| violation.rule.to_owned());
        let slot = match keys.iter_mut().find(|(existing, _)| *existing == key) {
            Some((_, slot)) => slot,
            None => {
                keys.push((
                    key,
                    KeyErrors {
                        scalars: Vec::new(),
                        indexed: std::collections::BTreeMap::new(),
                    },
                ));
                &mut keys.last_mut().expect("pushed").1
            }
        };
        match violation.index {
            Some(index) => slot.indexed.entry(index).or_default().push(message),
            None => slot.scalars.push(message),
        }
    }
    let mut map: Map<String, Value> = Map::new();
    for (key, errors) in keys {
        let value = if errors.indexed.is_empty() {
            Value::Array(errors.scalars.into_iter().map(Value::String).collect())
        } else {
            let mut obj: Map<String, Value> = Map::new();
            for (index, messages) in errors.indexed {
                obj.insert(
                    index.to_string(),
                    Value::Array(messages.into_iter().map(Value::String).collect()),
                );
            }
            Value::Object(obj)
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
            r#"{"assigned_pod":["pod is in a different project"]}"#.to_owned()
        }
        RuleViolation::PodReassignActiveRun => {
            r#"{"assigned_pod":["cannot reassign pod while the issue has an active run"]}"#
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
        RuleViolation::Custom(message) => pidash_compat::response::error_body(message),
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

fn v1_json_response(status: StatusCode, body: impl Into<String>) -> Response {
    pidash_compat::response::json_response(
        status,
        pidash_compat::response::escape_u2028(&body.into()),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::extract::Request;
    use chrono::{TimeZone, Utc};
    use http_body_util::BodyExt as _;
    use pidash_services::operations::error::Field;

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

    #[tokio::test]
    async fn resolve_without_api_key_is_401() {
        let state = state();
        let headers = HeaderMap::new();
        let error = V1Actor::resolve(&state, &headers)
            .await
            .expect_err("missing api key rejects");
        let (status, body) = response_parts(error.into_response()).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(body, perms::UNAUTHENTICATED_BODY);
    }

    #[tokio::test]
    async fn resolve_without_pools_is_500() {
        let state = state();
        let headers = {
            let mut headers = HeaderMap::new();
            headers.insert(
                pidash_auth::token::API_KEY_HEADER,
                "some-token".parse().expect("header"),
            );
            headers
        };
        let error = V1Actor::resolve(&state, &headers)
            .await
            .expect_err("no pools rejects");
        let (status, body) = response_parts(error.into_response()).await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(body, pidash_compat::response::SERVER_ERROR_BODY);
    }

    #[tokio::test]
    async fn extractor_without_api_key_is_401() {
        let state = state();
        let request = Request::builder()
            .uri("/")
            .body(axum::body::Body::empty())
            .expect("request");
        let (mut parts, _) = request.into_parts();
        let error = V1Actor::from_request_parts(&mut parts, &state)
            .await
            .expect_err("missing api key rejects");
        let (status, _) = response_parts(error.into_response()).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn parse_run_context_covers_header_variants() {
        let mut headers = HeaderMap::new();
        assert!(parse_run_context(&headers).expect("absent").is_none());

        headers.insert(perms::RUN_ID_HEADER_OPEN_DASH, "   ".parse().unwrap());
        assert!(parse_run_context(&headers).expect("blank").is_none());

        headers.insert(
            perms::RUN_ID_HEADER_OPEN_DASH,
            Uuid::nil().to_string().parse().unwrap(),
        );
        let run = parse_run_context(&headers).expect("valid").expect("some");
        assert_eq!(run.run_id, Uuid::nil());
        assert!(run.explicit);

        headers.insert(perms::RUN_ID_HEADER, "not-a-uuid".parse().unwrap());
        headers.remove(perms::RUN_ID_HEADER_OPEN_DASH);
        let error = parse_run_context(&headers).expect_err("invalid");
        let (status, body) = response_parts(error.into_response()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body, perms::HEADER_NOT_UUID_BODY);

        let legacy = Uuid::from_u128(7).to_string();
        headers.insert(perms::RUN_ID_HEADER, legacy.parse().unwrap());
        assert_eq!(
            parse_run_context(&headers)
                .expect("legacy")
                .expect("some")
                .run_id,
            Uuid::from_u128(7)
        );

        let mut both = headers.clone();
        both.insert(
            perms::RUN_ID_HEADER_OPEN_DASH,
            Uuid::from_u128(9).to_string().parse().unwrap(),
        );
        assert_eq!(
            parse_run_context(&both)
                .expect("both")
                .expect("some")
                .run_id,
            Uuid::from_u128(9)
        );
    }

    #[tokio::test]
    async fn render_error_covers_v1_statuses_and_bodies() {
        let archived_at = Utc.with_ymd_and_hms(2026, 11, 13, 18, 57, 37).unwrap();
        let cases: Vec<(OpError, StatusCode, String)> = vec![
            (
                OpError::Unauthenticated,
                StatusCode::UNAUTHORIZED,
                perms::UNAUTHENTICATED_BODY.to_owned(),
            ),
            (
                OpError::Forbidden(ForbidReason::RoleTooLow),
                StatusCode::FORBIDDEN,
                perms::CLASS_DENIAL_BODY.to_owned(),
            ),
            (
                OpError::Forbidden(ForbidReason::NotIssueRunner),
                StatusCode::FORBIDDEN,
                pidash_services::domain::project_settings::not_issue_runner_body(),
            ),
            (
                OpError::Forbidden(ForbidReason::AgentRefused("Run AI".to_owned())),
                StatusCode::FORBIDDEN,
                perms::refusal_body("Run AI"),
            ),
            (
                OpError::NotFound(Entity::Project),
                StatusCode::NOT_FOUND,
                r#"{"Detail":"Project not found"}"#.to_owned(),
            ),
            (
                OpError::NotFound(Entity::Issue),
                StatusCode::NOT_FOUND,
                crate::v1_work_items::handlers_core::RESOURCE_NOT_FOUND_BODY.to_owned(),
            ),
            (
                OpError::ProjectArchived(ArchivedInfo {
                    identifier: "PROJ".to_owned(),
                    archived_at,
                }),
                StatusCode::CONFLICT,
                crate::project_archived::archived_body(&crate::project_archived::ArchivedProject {
                    identifier: "PROJ".to_owned(),
                    archived_at,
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
                OpError::Invalid(vec![
                    FieldViolation::new(Field::Name, "required", None)
                        .with_message("This field may not be blank."),
                    FieldViolation::new(Field::Assignees, "invalid", Some("assignees".to_owned()))
                        .with_message("\u{201c}b\u{201d} is not a valid UUID.")
                        .with_index(1),
                ]),
                StatusCode::BAD_REQUEST,
                "{\"name\":[\"This field may not be blank.\"],\"assignees\":{\"1\":[\"\u{201c}b\u{201d} is not a valid UUID.\"]}}"
                    .to_owned(),
            ),
            (
                OpError::Rule(RuleViolation::WorkTypeLocked),
                StatusCode::FORBIDDEN,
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
                OpError::Conflict(ConflictKind::GitSynced),
                StatusCode::CONFLICT,
                r#"{"error":"This issue is synced from a Git provider. Unbind the project's repository to edit."}"#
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

    #[tokio::test]
    async fn transport_errors_render_v1_bodies() {
        let (status, body) = response_parts(V1Error::InvalidToken.into_response()).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(body, r#"{"Detail":"Given API token is not valid"}"#);

        let (status, body) = response_parts(V1Error::InvalidRunHeader.into_response()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body, perms::HEADER_NOT_UUID_BODY);

        let (status, body) = response_parts(V1Error::RunNotYours.into_response()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body, perms::HEADER_NOT_YOURS_BODY);
    }

    #[tokio::test]
    async fn render_error_escapes_u2028() {
        let (_, body) = response_parts(render_error(OpError::Conflict(ConflictKind::Custom(
            "line\u{2028}sep".to_owned(),
        ))))
        .await;
        assert!(body.contains("\\u2028"), "{body}");
        assert!(!body.contains('\u{2028}'));
    }
}

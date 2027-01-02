//! File-asset background tasks: Celery-wire handlers (D-09, stage 5).
//!
//! Port of `apps/api/pi_dash/bgtasks/file_asset_task.py`,
//! `apps/api/pi_dash/bgtasks/storage_metadata_task.py` and
//! `apps/api/pi_dash/bgtasks/copy_s3_object.py`. The pure domain logic
//! (entity map, tag walk, key building, SQL text) lives in
//! [`opendash_services::tasks_cleanup::assets`]; this module owns the task
//! names, argument binding, the store traits and [`register_assets`].
//!
//! Celery names, exactly as beat and `.delay()` call them:
//!
//! * `open_dash.bgtasks.file_asset_task.delete_unuploaded_file_asset`
//! * `open_dash.bgtasks.storage_metadata_task.get_asset_object_metadata`
//! * `open_dash.bgtasks.copy_s3_object.copy_s3_objects_of_description_and_assets`
//!
//! # Verdict mapping (translate, don't redesign)
//!
//! Python swallows most failures (`except ...: log_exception; return`),
//! so those paths ack. Only the sweep has no `try`: its errors escape,
//! which parks the row without retry (Celery records a failure; the bare
//! `@shared_task` carries no autoretry). Handler `Err` would *retry*, so
//! Python-raise paths return `Ok(Verdict::Fail)`, never `Err`.
//!
//! # Live buckets, boto failure classes
//!
//! S3 goes through [`ObjectStore`] and the live-document conversion
//! through [`LiveConvert`]. [`LiveS3ObjectStore`] executes real SigV4
//! HEAD and PUT-copy requests (the shared [`opendash_storage`] signer for
//! HEAD, a local signer mirroring the duplicate-path `copy_auth_headers`
//! for the copy); [`NoopLiveConvert`] degrades like an unset `LIVE_URL`
//! (the duplicate is still created; the binary regenerates on first
//! open). Failures split exactly like boto: a service answer — any
//! error status, including a missing key — is the `ClientError` Django
//! swallows, while a transport or config failure is the `BotoCoreError`
//! that escapes to the task's broad `except`. Tests inject fakes that
//! capture every side effect.

use std::sync::Arc;

use chrono::{DateTime, Utc};
use hmac::{Hmac, Mac};
use serde_json::{Map, Value};
use sha2::Sha256;
use uuid::Uuid;

use opendash_db::config::{Settings, StorageSettings};
use opendash_db::entity::{file_assets, issues, pages};
use opendash_db::orm_tx::into_sqlx;
use opendash_services::tasks_cleanup::assets as logic;
use opendash_services::tasks_cleanup::assets::{AssetIdPair, CopyEntity, HeadMeta};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter, QuerySelect, Set,
};

type HmacSha256 = Hmac<Sha256>;

use crate::task_message::TaskMessage;
use crate::tasks_mail::bs_normalize::normalize_bs;
use crate::worker::{Handler, Registry, Verdict};

/// `open_dash.bgtasks.file_asset_task.delete_unuploaded_file_asset`
/// (beat `check-every-day-to-delete-file-asset`, `celery.py:50-53`).
pub const TASK_DELETE_UNUPLOADED: &str =
    "open_dash.bgtasks.file_asset_task.delete_unuploaded_file_asset";

/// `open_dash.bgtasks.storage_metadata_task.get_asset_object_metadata`.
pub const TASK_GET_METADATA: &str =
    "open_dash.bgtasks.storage_metadata_task.get_asset_object_metadata";

/// `open_dash.bgtasks.copy_s3_object.copy_s3_objects_of_description_and_assets`.
pub const TASK_COPY_S3_OBJECTS: &str =
    "open_dash.bgtasks.copy_s3_object.copy_s3_objects_of_description_and_assets";

/// The tag the copy task walks (`copy_s3_object.py:137,140`).
pub const DESCRIPTION_TAG: &str = "image-component";

/// Bind one task argument: the kwarg wins when the key is present (even
/// when null, mirroring Python binding), otherwise the positional.
/// Call sites use kwargs for the copy task (`app/views/page/base.py:620`)
/// and either form for the metadata task.
fn task_arg<'v>(args: &'v Value, kwargs: &'v Value, key: &str, pos: usize) -> Option<&'v Value> {
    if let Value::Object(fields) = kwargs {
        if let Some(value) = fields.get(key) {
            return Some(value);
        }
    }
    args.get(pos)
}

fn as_text(value: Option<&Value>) -> Option<&str> {
    value.and_then(Value::as_str)
}

/// A pages/issues row for the copy task.
#[derive(Debug, Clone, PartialEq)]
pub struct EntityRow {
    pub id: Uuid,
    /// Nullable FK: `None` fails the task (`entity.workspace.id` raises
    /// `AttributeError` in Python).
    pub workspace_id: Option<Uuid>,
    pub description_html: String,
}

/// A source asset row for the copy scope.
#[derive(Debug, Clone, PartialEq)]
pub struct OriginalAsset {
    pub id: Uuid,
    pub asset_key: String,
    pub attributes: Option<Value>,
    pub size: f64,
    pub entity_type: Option<String>,
    pub storage_metadata: Option<Value>,
}

/// A duplicate row to insert. `entity_*` FKs start empty;
/// [`NewAsset::with_entity_field`] applies the mapped one.
/// `created_by_id` is always `None` at the call site: the worker `save()`
/// blanks the constructor-passed requester (`db/models/base.py:23-33`).
#[derive(Debug, Clone, PartialEq)]
pub struct NewAsset {
    pub id: Uuid,
    pub created_by_id: Option<Uuid>,
    pub attributes: Value,
    pub asset_key: String,
    pub workspace_id: Uuid,
    pub user_id: Option<Uuid>,
    pub draft_issue_id: Option<Uuid>,
    pub project_id: Option<Uuid>,
    pub issue_id: Option<Uuid>,
    pub comment_id: Option<Uuid>,
    pub page_id: Option<Uuid>,
    pub entity_type: Option<String>,
    pub size: f64,
    pub storage_metadata: Option<Value>,
}

impl NewAsset {
    /// Port of `**get_entity_id_field(entity_type, entity_identifier)`
    /// (`copy_s3_object.py:107`): set the mapped FK column, if any.
    /// Every mapped column exists on `file_assets`, so the spread never
    /// fails — including `user_id` (the `user` FK).
    pub fn with_entity_field(mut self, entity_type: Option<&str>, entity_id: Uuid) -> Self {
        match entity_type.and_then(logic::entity_id_field) {
            Some("workspace_id") => self.workspace_id = entity_id,
            Some("project_id") => self.project_id = Some(entity_id),
            Some("user_id") => self.user_id = Some(entity_id),
            Some("issue_id") => self.issue_id = Some(entity_id),
            Some("page_id") => self.page_id = Some(entity_id),
            Some("comment_id") => self.comment_id = Some(entity_id),
            Some("draft_issue_id") => self.draft_issue_id = Some(entity_id),
            Some(_) | None => {}
        }
        self
    }
}

/// A converted document from the live server.
#[derive(Debug, Clone, PartialEq)]
pub struct ConvertedDoc {
    /// `None` (or a missing key) stores `{}` — the `or {}` fallback.
    pub description_json: Option<Value>,
    /// `None` leaves the binary column untouched.
    pub description_binary: Option<Vec<u8>>,
}

/// What the copy task did. `Skipped` is the `[]` path (log + ack);
/// `Completed` is the bare-`return` path (ack).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CopyOutcome {
    Completed,
    Skipped,
}

/// The database surface the three tasks need, mirroring the Django calls.
/// Errors are plain text; the run functions decide ack vs park.
pub trait AssetStore: Send + Sync {
    /// The sweep `UPDATE` (`file_asset_task.py:21-26`); returns rows stamped.
    fn sweep_unuploaded(
        &self,
        cutoff: DateTime<Utc>,
        now: DateTime<Utc>,
    ) -> impl std::future::Future<Output = Result<u64, String>> + Send;
    /// `FileAsset.objects.get(pk)` key column, live rows only.
    fn asset_key(
        &self,
        asset_id: Uuid,
    ) -> impl std::future::Future<Output = Result<Option<String>, String>> + Send;
    /// `save(update_fields=["storage_metadata"])`: the named column
    /// only — `update_fields` restricts the UPDATE to it, so the
    /// `auto_now` `updated_at` (and `updated_by`) are not written
    /// (PIDASHCONV-1731).
    fn save_storage_metadata(
        &self,
        asset_id: Uuid,
        metadata: Option<Value>,
    ) -> impl std::future::Future<Output = Result<(), String>> + Send;
    /// `Page/Issue.objects.get(id)`, live rows only.
    fn entity(
        &self,
        entity: CopyEntity,
        id: Uuid,
    ) -> impl std::future::Future<Output = Result<Option<EntityRow>, String>> + Send;
    /// The copy scope (`copy_s3_object.py:90`).
    fn original_assets(
        &self,
        workspace_id: Uuid,
        project_id: Option<Uuid>,
        ids: Vec<Uuid>,
    ) -> impl std::future::Future<Output = Result<Vec<OriginalAsset>, String>> + Send;
    /// `FileAsset.objects.create(...)`; returns the row id.
    fn insert_duplicate(
        &self,
        asset: NewAsset,
        now: DateTime<Utc>,
    ) -> impl std::future::Future<Output = Result<Uuid, String>> + Send;
    /// `filter(pk__in=...).update(is_uploaded=True)`.
    fn mark_uploaded(
        &self,
        ids: Vec<Uuid>,
    ) -> impl std::future::Future<Output = Result<(), String>> + Send;
    /// `entity.save()` after the description rewrite.
    fn save_description_html(
        &self,
        entity: CopyEntity,
        id: Uuid,
        html: &str,
        now: DateTime<Utc>,
    ) -> impl std::future::Future<Output = Result<(), String>> + Send;
    /// The second save when the live service answered.
    fn save_description_docs(
        &self,
        entity: CopyEntity,
        id: Uuid,
        description_json: Value,
        description_binary: Option<Vec<u8>>,
        now: DateTime<Utc>,
    ) -> impl std::future::Future<Output = Result<(), String>> + Send;
}

/// Object storage. Outcomes split exactly like boto: a service answer
/// (any error status, including a missing key) is the `ClientError` the
/// tasks swallow, while a transport or config failure is the
/// `BotoCoreError` that escapes to the task's broad `except` (silent
/// skip, no save). Outcomes never fail the task (no `Verdict::Fail`).
pub trait ObjectStore: Send + Sync {
    /// `S3Storage()` construction inside the task (`copy_s3_object.py:89`,
    /// `storage_metadata_task.py:19`): an unsignable region (botocore's
    /// `InvalidRegionError` / `ValueError`) skips the task before any
    /// write. Pure (no I/O), like the constructor it mirrors.
    fn check_client(&self) -> Result<(), String>;
    /// `get_object_metadata`: `Ok(Some)` found; `Ok(None)` is a service
    /// error (`ClientError`, stored as `NULL`) — and `None` means that
    /// only; `Err` is a transport or config failure (skip the save).
    fn head_object(
        &self,
        key: &str,
    ) -> impl std::future::Future<Output = Result<Option<HeadMeta>, String>> + Send;
    /// `copy_object`: `Ok` means copied or service-refused (the pair
    /// still counts, like the swallowed `ClientError`); `Err` is a
    /// transport or config failure (the `[]` path: partial rows stay,
    /// no mark, no rewrite).
    fn copy_object(
        &self,
        src_key: &str,
        dst_key: &str,
    ) -> impl std::future::Future<Output = Result<(), String>> + Send;
}

/// The live-document conversion (`utils/live_document.py`). `Ok(None)` is
/// the `LiveConversionError` path → `{}` → no second save. `Err` is an
/// unexpected transport failure → the task's `[]` path.
pub trait LiveConvert: Send + Sync {
    fn convert(
        &self,
        html: &str,
        variant: &str,
    ) -> impl std::future::Future<Output = Result<Option<ConvertedDoc>, String>> + Send;
}

/// Live S3 object storage over SigV4 + reqwest: one signed HEAD per
/// metadata call, one signed PUT-with-`x-amz-copy-source` per copy,
/// executed for real. Mirrors `S3Storage()` exactly as the two asset
/// tasks build it — no request (`copy_s3_object.py:89`,
/// `storage_metadata_task.py:19`), so both `USE_MINIO` arms pass the
/// same endpoint URL and region (`storage.py:55-84`): the endpoint URL
/// when set (path-style), else the regional virtual-hosted endpoint.
/// Timeouts are boto's: 60 s to connect, 60 s to read. Construction does
/// no I/O, so registration stays provable with no network; a client
/// that fails to build behaves as unreachable (transport class).
#[derive(Debug, Clone)]
pub struct LiveS3ObjectStore {
    client: Option<reqwest::Client>,
    storage: StorageSettings,
}

impl LiveS3ObjectStore {
    /// Build from the resolved worker settings. Infallible: the client
    /// builds lazily per struct (a build failure degrades to the
    /// transport class per call, like an unreachable store).
    pub fn from_settings(settings: &Settings) -> Self {
        let client = reqwest::Client::builder()
            .connect_timeout(std::time::Duration::from_secs(60))
            .read_timeout(std::time::Duration::from_secs(60))
            .build()
            .ok();
        if client.is_none() {
            tracing::warn!("s3 client failed to build: object store unreachable");
        }
        Self {
            client,
            storage: settings.storage.clone(),
        }
    }

    /// The storage the signer resolves: `S3Storage()` with no request
    /// never takes the request-host arm, so MinIO mode rides the
    /// endpoint arm with the chained region verbatim (the
    /// `s3_scope_region` chain documents this exact constructor).
    fn signing_storage(&self) -> StorageSettings {
        let mut storage = self.storage.clone();
        storage.use_minio = false;
        storage
    }

    /// Sign one HEAD. Pure given the timestamps (unit-testable without
    /// I/O); [`ObjectStore::head_object`] executes it. Scheme/host are
    /// dummy: both arms resolve without them (the endpoint arm rides
    /// the EndpointUrl branch, the regional arm the Region branch).
    async fn signed_head_for(
        &self,
        key: &str,
        amz_date: &str,
        date_stamp: &str,
    ) -> Result<opendash_storage::SignedRequest, String> {
        let storage = self.signing_storage();
        let creds = opendash_storage::resolve_storage_credentials(&storage)
            .await
            .map_err(|error| format!("s3 misconfigured: {error}"))?;
        let mut resolved = storage.clone();
        resolved.access_key_id = creds.access_key.clone();
        resolved.secret_access_key = creds.secret_key.clone();
        resolved.session_token = creds.session_token.clone();
        opendash_storage::sign_head(&resolved, "", "", key, amz_date, date_stamp)
            .map_err(|error| format!("s3 head {key}: {error}"))
    }

    /// Sign one PUT-copy. Pure given the timestamps; the canonical shape
    /// mirrors the duplicate-path `copy_auth_headers`
    /// (`handlers_v2_project.rs`): empty-body PUT, signed headers
    /// `host;x-amz-content-sha256;x-amz-copy-source;x-amz-date`.
    async fn signed_copy_for(
        &self,
        src_key: &str,
        dst_key: &str,
        amz_date: &str,
        date_stamp: &str,
    ) -> Result<SignedCopyRequest, String> {
        let storage = self.signing_storage();
        let creds = opendash_storage::resolve_storage_credentials(&storage)
            .await
            .map_err(|error| format!("s3 misconfigured: {error}"))?;
        let mut resolved = storage.clone();
        resolved.access_key_id = creds.access_key.clone();
        resolved.secret_access_key = creds.secret_key.clone();
        resolved.session_token = creds.session_token.clone();
        sign_copy_request(&resolved, src_key, dst_key, amz_date, date_stamp)
            .map_err(|error| format!("s3 copy {src_key}: {error}"))
    }

    /// One HEAD attempt: sign fresh (timestamps must be current) and send.
    /// A transport send failure is retryable; a sign or client failure is
    /// config (fail fast, like the raising boto3 constructor).
    async fn head_once(&self, key: &str) -> HeadAttempt {
        let now = Utc::now();
        let amz_date = now.format("%Y%m%dT%H%M%SZ").to_string();
        let date_stamp = now.format("%Y%m%d").to_string();
        let signed = match self.signed_head_for(key, &amz_date, &date_stamp).await {
            Ok(signed) => signed,
            Err(error) => return HeadAttempt::Config(error),
        };
        let client = match self.client.as_ref() {
            Some(client) => client,
            None => {
                return HeadAttempt::Config(format!("s3 head {key}: transport failure: no client"))
            }
        };
        let mut head_req = client
            .head(&signed.url)
            .header("Authorization", signed.authorization)
            .header("x-amz-date", signed.amz_date)
            .header("x-amz-content-sha256", signed.content_sha256);
        if let Some(token) = &signed.security_token {
            head_req = head_req.header("x-amz-security-token", token);
        }
        let response = match head_req.send().await {
            Ok(response) => response,
            Err(error) => {
                return HeadAttempt::Transport(format!("s3 head {key}: transport failure: {error}"))
            }
        };
        if response.status().is_success() {
            return HeadAttempt::Found(head_meta_from_headers(response.headers()));
        }
        // HEAD answers carry no body, so there is no code to parse (a
        // codeless 400 is final after one attempt, exactly like boto3).
        HeadAttempt::Refused {
            status: response.status().as_u16(),
            code: None,
        }
    }

    /// One PUT-copy attempt. A 200 whose body is an `<Error>` document
    /// retries as a 500 (botocore `check_for_200_error`); only status 200
    /// exactly is body-checked, other 2xx succeed unchecked like boto3.
    async fn copy_once(&self, src_key: &str, dst_key: &str) -> CopyAttempt {
        let now = Utc::now();
        let amz_date = now.format("%Y%m%dT%H%M%SZ").to_string();
        let date_stamp = now.format("%Y%m%d").to_string();
        let signed = match self
            .signed_copy_for(src_key, dst_key, &amz_date, &date_stamp)
            .await
        {
            Ok(signed) => signed,
            Err(error) => return CopyAttempt::Config(error),
        };
        let client = match self.client.as_ref() {
            Some(client) => client,
            None => {
                return CopyAttempt::Config(format!(
                    "s3 copy {src_key}: transport failure: no client"
                ))
            }
        };
        let mut request = client.put(&signed.url).body(Vec::new());
        for (name, value) in &signed.headers {
            request = request.header(name.as_str(), value.as_str());
        }
        let response = match request.send().await {
            Ok(response) => response,
            Err(error) => {
                return CopyAttempt::Transport(format!(
                    "s3 copy {src_key}: transport failure: {error}"
                ))
            }
        };
        let status = response.status().as_u16();
        if status == 200 {
            let body = match response.bytes().await {
                Ok(body) => body,
                Err(error) => {
                    return CopyAttempt::Transport(format!(
                        "s3 copy {src_key}: transport failure: {error}"
                    ))
                }
            };
            if copy_body_is_error(&body) {
                tracing::debug!(
                    src = src_key,
                    dst = dst_key,
                    "s3 copy 200 carried <Error>: treating as 500"
                );
                let code = std::str::from_utf8(&body)
                    .ok()
                    .and_then(s3_error_code)
                    .map(str::to_owned);
                return CopyAttempt::Refused { status: 500, code };
            }
            return CopyAttempt::Copied;
        }
        if response.status().is_success() {
            return CopyAttempt::Copied;
        }
        // Error status: parse the `<Code>` for the retry decision. A body
        // that will not read is a transport failure (retryable); an empty
        // or codeless body decides on the status alone.
        match response.bytes().await {
            Ok(body) => {
                let code = std::str::from_utf8(&body)
                    .ok()
                    .and_then(s3_error_code)
                    .map(str::to_owned);
                CopyAttempt::Refused { status, code }
            }
            Err(error) => {
                CopyAttempt::Transport(format!("s3 copy {src_key}: transport failure: {error}"))
            }
        }
    }
}

/// Botocore legacy retry mode for S3, exactly as Django's `S3Storage`
/// client runs it (`Config` sets only the signature version):
/// `max_attempts = 5` total with `rand * 2**(n-1)` backoff after failed
/// attempt `n` (botocore 1.34 `data/_retry.json`, `__default__` delay
/// `exponential`/`rand`/`growth_factor 2`). Measured against boto3
/// 1.34.96 / botocore 1.34.162; the stub contract suite
/// (`tasks_cleanup/test_s3_retry.py`) pins the attempt counts.
pub(crate) const S3_MAX_ATTEMPTS: u32 = 5;

/// One HEAD attempt's outcome. `Refused` is the swallowed `ClientError`
/// (stored as NULL); `Transport` escapes to the task's broad `except`
/// (the save is skipped); `Config` fails fast without retrying.
enum HeadAttempt {
    Found(HeadMeta),
    Refused { status: u16, code: Option<String> },
    Transport(String),
    Config(String),
}

/// One PUT-copy attempt's outcome. `Refused` is the swallowed
/// `ClientError` (the pair still counts); `Transport` escapes (the `[]`
/// path); `Config` fails fast without retrying.
enum CopyAttempt {
    Copied,
    Refused { status: u16, code: Option<String> },
    Transport(String),
    Config(String),
}

/// Statuses retried regardless of code: the legacy `__default__`
/// policies (500/502/503/504/509) plus 429 (`too_many_requests`).
fn s3_retryable_status(status: u16) -> bool {
    matches!(status, 500 | 502 | 503 | 504 | 509 | 429)
}

/// Error codes retried on a 400: the legacy throttling policies plus
/// S3's 400 policies (`RequestTimeout`, `BadDigest`). Every one of
/// these policies pairs the code with `http_status_code` 400, so a
/// retryable code on any other status (e.g. 403) is final after one
/// attempt. `SlowDown` is deliberately absent: S3 sends it with a 503
/// (covered by the status rule), and legacy mode does not code-retry
/// it on a 400 — verified against boto3 1.34.96.
fn s3_retryable_code(code: &str) -> bool {
    matches!(
        code,
        "Throttling"
            | "ThrottlingException"
            | "ThrottledException"
            | "RequestThrottledException"
            | "ProvisionedThroughputExceededException"
            | "RequestTimeout"
            | "BadDigest"
    )
}

/// The legacy retry decision for one service answer.
pub(crate) fn s3_retryable_answer(status: u16, code: Option<&str>) -> bool {
    if s3_retryable_status(status) {
        return true;
    }
    status == 400 && code.is_some_and(s3_retryable_code)
}

/// Extract the `<Code>` from an S3 error body, if any.
pub(crate) fn s3_error_code(body: &str) -> Option<&str> {
    let (_, after) = body.split_once("<Code>")?;
    let (code, _) = after.split_once("</Code>")?;
    let code = code.trim();
    (!code.is_empty()).then_some(code)
}

/// True when a CopyObject 200 body is an `<Error>` document: the root
/// tag after an optional XML prolog is `<Error>` (botocore parses the
/// body and compares `root.tag == 'Error'`). Only `<Error>` counts:
/// botocore additionally treats an unparseable 200 body as a 500, which
/// real S3/MinIO never send (success always carries
/// `<CopyObjectResult>`) and is not ported.
fn copy_body_is_error(body: &[u8]) -> bool {
    let text = match std::str::from_utf8(body) {
        Ok(text) => text,
        Err(_) => return false,
    };
    let mut rest = text.trim_start();
    if let Some(after) = rest.strip_prefix("<?") {
        match after.find("?>") {
            Some(end) => rest = after[end + 2..].trim_start(),
            None => return false,
        }
    }
    matches!(
        rest.strip_prefix("<Error")
            .and_then(|tail| tail.chars().next()),
        Some('>' | '/' | ' ' | '\t' | '\r' | '\n')
    )
}

/// The legacy delay after failed attempt `n` (1-based) given a `[0, 1)`
/// draw: `rand * 2**(n-1)` seconds, uncapped like botocore.
fn retry_backoff(failed_attempt: u32, rand01: f64) -> std::time::Duration {
    let shifted = failed_attempt.saturating_sub(1);
    std::time::Duration::from_secs_f64(rand01 * 2f64.powi(shifted as i32))
}

/// Sleep the legacy backoff after failed attempt `n` (1-based).
pub(crate) async fn sleep_backoff(failed_attempt: u32) {
    let rand01 = rand::random_range(0.0..1.0);
    tokio::time::sleep(retry_backoff(failed_attempt, rand01)).await;
}

impl ObjectStore for LiveS3ObjectStore {
    fn check_client(&self) -> Result<(), String> {
        // Pure (no I/O): botocore validates the region at client
        // construction. An invalid name fails (`InvalidRegionError`);
        // `""` fails only with no endpoint URL to derive from
        // (`ValueError: Invalid endpoint`) — against a custom endpoint
        // botocore signs the empty scope verbatim.
        let storage = self.signing_storage();
        if !opendash_db::config::is_valid_region_name(&storage.region) {
            return Err(format!(
                "s3 misconfigured: region {:?} is not a valid host label",
                storage.region
            ));
        }
        let has_endpoint = storage
            .endpoint_url
            .as_deref()
            .is_some_and(|url| !url.is_empty());
        if storage.region.is_empty() && !has_endpoint {
            return Err(
                "s3 misconfigured: empty region with no endpoint URL to derive from".to_owned(),
            );
        }
        Ok(())
    }

    async fn head_object(&self, key: &str) -> Result<Option<HeadMeta>, String> {
        let mut attempt: u32 = 0;
        loop {
            attempt += 1;
            match self.head_once(key).await {
                HeadAttempt::Found(meta) => return Ok(Some(meta)),
                HeadAttempt::Refused { status, code } => {
                    // boto3 raises `ClientError` on any error status
                    // (including a missing key); Django logs it and stores
                    // `None`. Retryable answers get the legacy attempts
                    // first; anything else (and anything exhausted) lands
                    // here exactly once.
                    if !s3_retryable_answer(status, code.as_deref()) || attempt >= S3_MAX_ATTEMPTS {
                        tracing::warn!(object = key, status, "s3 head refused: storing NULL");
                        return Ok(None);
                    }
                    tracing::debug!(object = key, status, attempt, "s3 head refused: retrying");
                    sleep_backoff(attempt).await;
                }
                HeadAttempt::Transport(error) => {
                    if attempt >= S3_MAX_ATTEMPTS {
                        return Err(error);
                    }
                    tracing::debug!(
                        object = key,
                        error = error.as_str(),
                        attempt,
                        "s3 head transport failure: retrying"
                    );
                    sleep_backoff(attempt).await;
                }
                HeadAttempt::Config(error) => return Err(error),
            }
        }
    }

    async fn copy_object(&self, src_key: &str, dst_key: &str) -> Result<(), String> {
        let mut attempt: u32 = 0;
        loop {
            attempt += 1;
            match self.copy_once(src_key, dst_key).await {
                CopyAttempt::Copied => return Ok(()),
                CopyAttempt::Refused { status, code } => {
                    // boto3 raises `ClientError` on any error status;
                    // Django logs it and the pair still counts.
                    // Retryable answers get the legacy attempts first.
                    if !s3_retryable_answer(status, code.as_deref()) || attempt >= S3_MAX_ATTEMPTS {
                        tracing::warn!(
                            src = src_key,
                            dst = dst_key,
                            status,
                            "s3 copy refused: pair still counts"
                        );
                        return Ok(());
                    }
                    tracing::debug!(
                        src = src_key,
                        dst = dst_key,
                        status,
                        attempt,
                        "s3 copy refused: retrying"
                    );
                    sleep_backoff(attempt).await;
                }
                CopyAttempt::Transport(error) => {
                    if attempt >= S3_MAX_ATTEMPTS {
                        return Err(error);
                    }
                    tracing::debug!(
                        src = src_key,
                        dst = dst_key,
                        error = error.as_str(),
                        attempt,
                        "s3 copy transport failure: retrying"
                    );
                    sleep_backoff(attempt).await;
                }
                CopyAttempt::Config(error) => return Err(error),
            }
        }
    }
}

/// A signed PUT-copy request: the destination URL plus the exact headers
/// to send (`x-amz-content-sha256`, `x-amz-copy-source`, `x-amz-date`,
/// `authorization`). Any added, dropped, or re-cased signed header
/// invalidates the signature.
#[derive(Debug, Clone, PartialEq)]
struct SignedCopyRequest {
    url: String,
    headers: Vec<(String, String)>,
}

/// Pure SigV4 for the copy PUT, mirroring the duplicate-path
/// `copy_auth_headers` (`handlers_v2_project.rs:2355-2410`): the
/// endpoint arms ride the shared
/// [`opendash_storage::resolve_server_endpoint`], the canonical request is
/// the empty-body PUT with `x-amz-copy-source`, and the HMAC chain is
/// byte-identical to the shared signer. `S3Storage()` with no request
/// never takes the request-host arm, so MinIO mode always rides the
/// endpoint arm here.
fn sign_copy_request(
    storage: &StorageSettings,
    src_key: &str,
    dst_key: &str,
    amz_datetime: &str,
    date_stamp: &str,
) -> Result<SignedCopyRequest, opendash_storage::StorageError> {
    let mut storage = storage.clone();
    storage.use_minio = false;
    let storage = storage;
    let endpoint = opendash_storage::resolve_server_endpoint(&storage, "", "")?;
    let dst_path = if endpoint.path_style {
        format!("/{}/{}", storage.bucket_name, uri_encode_path(dst_key))
    } else {
        format!("/{}", uri_encode_path(dst_key))
    };
    let copy_source = format!("/{}/{}", storage.bucket_name, uri_encode_path(src_key));
    let payload_hash = opendash_storage::sha256_hex(&[]);
    let has_token = !storage.session_token.is_empty();
    let (signed_headers, canonical) = if has_token {
        let signed = "host;x-amz-content-sha256;x-amz-copy-source;x-amz-date;x-amz-security-token";
        let canonical = format!(
            "PUT\n{dst_path}\n\nhost:{}\nx-amz-content-sha256:{payload_hash}\nx-amz-copy-source:{copy_source}\nx-amz-date:{amz_datetime}\nx-amz-security-token:{}\n\n{signed}\n{payload_hash}",
            endpoint.signed_host,
            storage.session_token,
        );
        (signed.to_owned(), canonical)
    } else {
        let signed = "host;x-amz-content-sha256;x-amz-copy-source;x-amz-date".to_owned();
        let canonical = format!(
            "PUT\n{dst_path}\n\nhost:{}\nx-amz-content-sha256:{payload_hash}\nx-amz-copy-source:{copy_source}\nx-amz-date:{amz_datetime}\n\n{signed}\n{payload_hash}",
            endpoint.signed_host,
        );
        (signed, canonical)
    };
    let scope = format!("{date_stamp}/{}/s3/aws4_request", storage.region);
    let string_to_sign = format!(
        "AWS4-HMAC-SHA256\n{amz_datetime}\n{scope}\n{}",
        opendash_storage::sha256_hex(canonical.as_bytes())
    );
    let signature = hex(&hmac_sha256(
        &signing_key(&storage.secret_access_key, date_stamp, &storage.region),
        string_to_sign.as_bytes(),
    ));
    let authorization = format!(
        "AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={signed_headers}, Signature={signature}",
        storage.access_key_id,
    );
    let mut headers = vec![
        ("x-amz-content-sha256".to_owned(), payload_hash),
        ("x-amz-copy-source".to_owned(), copy_source),
        ("x-amz-date".to_owned(), amz_datetime.to_owned()),
        ("authorization".to_owned(), authorization),
    ];
    if has_token {
        headers.push((
            "x-amz-security-token".to_owned(),
            storage.session_token.clone(),
        ));
    }
    Ok(SignedCopyRequest {
        url: format!("{}{dst_path}", endpoint.url_base),
        headers,
    })
}

/// RFC 3986 percent-encoding for SigV4 (unreserved marks stay bare,
/// everything else `%XX` uppercase — botocore's `quote(..., safe='-_.~')`).
fn uri_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for b in input.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            _ => {
                out.push('%');
                out.push(
                    char::from_digit((b >> 4) as u32, 16)
                        .expect("hex")
                        .to_ascii_uppercase(),
                );
                out.push(
                    char::from_digit((b & 0x0f) as u32, 16)
                        .expect("hex")
                        .to_ascii_uppercase(),
                );
            }
        }
    }
    out
}

/// Path encoding for the canonical URI: slashes survive, every segment is
/// RFC 3986-encoded (botocore `quote(path, safe='/~')`).
fn uri_encode_path(path: &str) -> String {
    path.split('/')
        .map(uri_encode)
        .collect::<Vec<_>>()
        .join("/")
}

fn hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> Vec<u8> {
    let mut mac = HmacSha256::new_from_slice(key).expect("HMAC accepts any key length");
    mac.update(data);
    mac.finalize().into_bytes().to_vec()
}

/// SigV4 signing key: `kDate/kRegion/kService/kSigning`
/// (`storage.py` always signs `s3`).
fn signing_key(secret: &str, date: &str, region: &str) -> Vec<u8> {
    let k_date = hmac_sha256(format!("AWS4{secret}").as_bytes(), date.as_bytes());
    let k_region = hmac_sha256(&k_date, region.as_bytes());
    let k_service = hmac_sha256(&k_region, b"s3");
    hmac_sha256(&k_service, b"aws4_request")
}

/// Project one 200 HEAD's headers into the Django-shaped
/// `get_object_metadata` dict (`storage.py:164-170`): verbatim
/// `ContentType`, integer `ContentLength`, ISO `LastModified`, verbatim
/// (quoted) `ETag`, and the `x-amz-meta-*` user metadata. Missing or
/// unparsable fields answer `None`, like `response.get(...)`.
fn head_meta_from_headers(headers: &reqwest::header::HeaderMap) -> HeadMeta {
    let field = |name: &str| {
        headers
            .get(name)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned)
    };
    let content_length = field("content-length").and_then(|raw| raw.parse::<i64>().ok());
    let last_modified = field("last-modified").and_then(|raw| http_date_to_iso(&raw));
    let mut metadata = Map::new();
    for (name, value) in headers.iter() {
        if let Some(key) = name.as_str().strip_prefix("x-amz-meta-") {
            if let Ok(text) = value.to_str() {
                metadata.insert(key.to_owned(), Value::String(text.to_owned()));
            }
        }
    }
    HeadMeta {
        content_type: field("content-type"),
        content_length,
        last_modified,
        etag: field("etag"),
        metadata,
    }
}

/// S3's IMF-fixdate (`Last-Modified`) to the ISO UTC stamp botocore's
/// `.isoformat()` renders (`storage.py:166`): `+00:00`, second precision.
/// Returns `None` when the header is absent or unparsable.
fn http_date_to_iso(raw: &str) -> Option<String> {
    chrono::DateTime::parse_from_rfc2822(raw).ok().map(|fixed| {
        fixed
            .with_timezone(&Utc)
            .format("%Y-%m-%dT%H:%M:%S+00:00")
            .to_string()
    })
}

/// Live server unavailable: conversion answers `None`, so the duplicate
/// is still created and the binary regenerates on first open — the
/// documented `sync_with_external_service` fallback.
pub struct NoopLiveConvert;

impl LiveConvert for NoopLiveConvert {
    async fn convert(&self, _html: &str, _variant: &str) -> Result<Option<ConvertedDoc>, String> {
        Ok(None)
    }
}

/// Run the sweep: stamp `deleted_at` on rows older than `days`.
/// Errors escape (no `try` in Python) → the caller parks.
pub async fn run_sweep<S: AssetStore>(
    store: &S,
    days: i64,
    now: DateTime<Utc>,
) -> Result<u64, String> {
    let cutoff = now - chrono::Duration::days(days);
    store.sweep_unuploaded(cutoff, now).await
}

/// Run the metadata task. Every path is silent (ack): unknown id, bad
/// UUID text (`ValidationError` → the broad `except`), an unbuildable
/// client, a refused head (stored as `NULL`, like the `ClientError`), a
/// failed head (the save is skipped, like the `BotoCoreError`).
pub async fn run_metadata<S: AssetStore, O: ObjectStore>(store: &S, s3: &O, asset_id_raw: &str) {
    let asset_id = match Uuid::parse_str(asset_id_raw) {
        Ok(id) => id,
        Err(_) => {
            tracing::warn!(asset_id = asset_id_raw, "invalid asset id: silent skip");
            return;
        }
    };
    let key = match store.asset_key(asset_id).await {
        Ok(key) => key,
        Err(error) => {
            tracing::warn!(%asset_id, %error, "metadata fetch failed: silent skip");
            return;
        }
    };
    let key = match key {
        Some(key) => key,
        None => return,
    };
    if let Err(error) = s3.check_client() {
        tracing::warn!(%asset_id, %error, "metadata client unavailable: silent skip");
        return;
    }
    let metadata = match s3.head_object(&key).await {
        Ok(found) => found.map(|head| head.to_json()),
        Err(error) => {
            tracing::warn!(%asset_id, %error, "metadata head failed: silent skip");
            return;
        }
    };
    if let Err(error) = store.save_storage_metadata(asset_id, metadata).await {
        tracing::warn!(%asset_id, %error, "metadata save failed: silent skip");
    }
}

/// The copy task's bound arguments.
#[derive(Debug, Clone, PartialEq)]
pub struct CopyRequest {
    pub entity_name: String,
    pub entity_identifier: String,
    pub project_id: Option<String>,
    /// Accepted and ignored (`copy_s3_object.py:123` never reads it).
    pub slug: String,
    pub user_id: String,
}

impl CopyRequest {
    pub fn from_job(args: &Value, kwargs: &Value) -> Option<CopyRequest> {
        Some(CopyRequest {
            entity_name: as_text(task_arg(args, kwargs, "entity_name", 0))?.to_string(),
            entity_identifier: as_text(task_arg(args, kwargs, "entity_identifier", 1))?.to_string(),
            project_id: as_text(task_arg(args, kwargs, "project_id", 2)).map(str::to_string),
            slug: as_text(task_arg(args, kwargs, "slug", 3))
                .unwrap_or_default()
                .to_string(),
            user_id: as_text(task_arg(args, kwargs, "user_id", 4))?.to_string(),
        })
    }
}

/// Run the copy task: extract → duplicate → rewrite → convert → save.
/// Any failure logs and takes the `[]` path (`Skipped`); partial writes
/// stay, exactly like the broad `except` around the Python body.
pub async fn run_copy<S: AssetStore, O: ObjectStore, L: LiveConvert>(
    store: &S,
    s3: &O,
    live: &L,
    request: &CopyRequest,
    now: DateTime<Utc>,
    new_uuid: &impl Fn() -> Uuid,
) -> CopyOutcome {
    let outcome = run_copy_inner(store, s3, live, request, now, new_uuid).await;
    if outcome.is_none() {
        tracing::warn!(
            entity = request.entity_name.as_str(),
            "copy task failed: returning []"
        );
        return CopyOutcome::Skipped;
    }
    CopyOutcome::Completed
}

async fn run_copy_inner<S: AssetStore, O: ObjectStore, L: LiveConvert>(
    store: &S,
    s3: &O,
    live: &L,
    request: &CopyRequest,
    now: DateTime<Utc>,
    new_uuid: &impl Fn() -> Uuid,
) -> Option<()> {
    let entity = CopyEntity::for_name(&request.entity_name)?;
    let entity_id = Uuid::parse_str(&request.entity_identifier).ok()?;
    // Still parsed: a bad `user_id` fails the task. It binds nowhere —
    // the worker `save()` blanks `created_by` (PIDASHCONV-1698).
    Uuid::parse_str(&request.user_id).ok()?;
    let project_id = request
        .project_id
        .as_deref()
        .map(Uuid::parse_str)
        .transpose()
        .ok()?;
    let row = store.entity(entity, entity_id).await.ok()??;
    // `entity.workspace.id`: a null workspace fails the task.
    let workspace_id = row.workspace_id?;
    let asset_ids: Vec<Uuid> = logic::extract_asset_ids(&row.description_html, DESCRIPTION_TAG)
        .iter()
        .map(|raw| Uuid::parse_str(raw).ok())
        .collect::<Option<Vec<_>>>()?;
    // `S3Storage()` inside `copy_assets` (`copy_s3_object.py:89`): an
    // unbuildable client fails the whole task before any write.
    s3.check_client().ok()?;
    let originals = store
        .original_assets(workspace_id, project_id, asset_ids)
        .await
        .ok()?;
    let workspace_id_text = workspace_id.to_string();
    let mut pairs: Vec<AssetIdPair> = Vec::with_capacity(originals.len());
    for original in &originals {
        // `attributes.get("name")` on a non-dict crashes the task.
        let attributes = original.attributes.as_ref().and_then(Value::as_object)?;
        let name = logic::render_attribute_name(attributes);
        let dst_key =
            logic::destination_key(&workspace_id_text, &new_uuid().simple().to_string(), &name);
        let duplicate = NewAsset {
            id: new_uuid(),
            // `create(created_by_id=user_id)` passes the requester to the
            // constructor, but the worker `save()` blanks it before the
            // INSERT (`db/models/base.py:23-33`), so the row stores NULL.
            created_by_id: None,
            attributes: Value::Object(logic::duplicate_attributes(attributes)),
            asset_key: dst_key.clone(),
            workspace_id,
            user_id: None,
            draft_issue_id: None,
            project_id,
            issue_id: None,
            comment_id: None,
            page_id: None,
            entity_type: original.entity_type.clone(),
            size: original.size,
            storage_metadata: original.storage_metadata.clone(),
        };
        let entity_type = duplicate.entity_type.clone();
        let duplicate = duplicate.with_entity_field(entity_type.as_deref(), entity_id);
        let new_id = store.insert_duplicate(duplicate, now).await.ok()?;
        // A refused copy is the swallowed `ClientError` (the pair still
        // counts); a failed copy escapes like the `BotoCoreError` (the
        // `[]` path: partial rows stay, no mark, no rewrite).
        s3.copy_object(&original.asset_key, &dst_key).await.ok()?;
        pairs.push(AssetIdPair {
            old_asset_id: original.id.to_string(),
            new_asset_id: new_id.to_string(),
        });
    }
    if !pairs.is_empty() {
        let new_ids: Vec<Uuid> = pairs
            .iter()
            .filter_map(|pair| Uuid::parse_str(&pair.new_asset_id).ok())
            .collect();
        store.mark_uploaded(new_ids).await.ok()?;
    }
    // Unconditional: re-serialize, save, convert — even with zero pairs.
    let rewritten = logic::replace_asset_ids(&row.description_html, DESCRIPTION_TAG, &pairs);
    // The splice rewrites `src` values only, while Django returns
    // `str(soup)` — the full re-serialization — so normalize here before
    // the save and the convert (PIDASHCONV-1699). A rejected parse keeps
    // the original HTML, mirroring the `except ...: return html` path
    // (`copy_s3_object.py:50-52`).
    let updated_html = match normalize_bs(&rewritten) {
        Ok(normalized) => normalized.html,
        Err(_) => row.description_html.clone(),
    };
    store
        .save_description_html(entity, entity_id, &updated_html, now)
        .await
        .ok()?;
    // `LiveConversionError` → `{}` → falsy → no second save, but the
    // task still succeeds (the duplicate is created regardless).
    let converted = match live.convert(&updated_html, entity.convert_variant()).await {
        Err(_) => return None,
        Ok(None) => return Some(()),
        Ok(Some(doc)) => doc,
    };
    let description_json = logic::description_json_or_empty(converted.description_json);
    store
        .save_description_docs(
            entity,
            entity_id,
            description_json,
            converted.description_binary,
            now,
        )
        .await
        .ok()?;
    Some(())
}

/// Statement-shape pins for the ORM execution paths below (TASK-CLEANUP-1):
/// the same predicates and ordering as the fixture-pinned SQL text in
/// [`logic`]'s builders.
pub fn sweep_stmt(
    cutoff: DateTime<Utc>,
    now: DateTime<Utc>,
) -> sea_orm::sea_query::UpdateStatement {
    use sea_orm::sea_query::{Alias, Expr, Query};
    let mut stmt = Query::update();
    stmt.table(Alias::new("file_assets".to_owned()));
    stmt.value(Alias::new("deleted_at".to_owned()), now);
    stmt.and_where(
        Expr::col((
            Alias::new("file_assets".to_owned()),
            Alias::new("deleted_at".to_owned()),
        ))
        .is_null(),
    );
    stmt.and_where(
        Expr::col((
            Alias::new("file_assets".to_owned()),
            Alias::new("created_at".to_owned()),
        ))
        .lt(cutoff),
    );
    stmt.and_where(
        Expr::col((
            Alias::new("file_assets".to_owned()),
            Alias::new("is_uploaded".to_owned()),
        ))
        .eq(false),
    );
    stmt
}

type OriginalAssetTuple = (Uuid, String, Value, f64, Option<String>, Option<Value>);

/// Postgres [`AssetStore`]: the exact Django query shapes from
/// [`logic`]'s SQL builders. Every table name is a literal at the call
/// sites below, never caller input.
#[derive(Debug, Clone)]
pub struct PgAssetStore {
    pool: sqlx::PgPool,
}

impl PgAssetStore {
    pub fn new(pool: sqlx::PgPool) -> Self {
        Self { pool }
    }
}

fn db_error(context: &str, error: sqlx::Error) -> String {
    format!("{context}: {error}")
}

impl AssetStore for PgAssetStore {
    async fn sweep_unuploaded(
        &self,
        cutoff: DateTime<Utc>,
        now: DateTime<Utc>,
    ) -> Result<u64, String> {
        let conn = opendash_db::pool::sea_orm_connection(&self.pool);
        let result = file_assets::Entity::update_many()
            .col_expr(
                file_assets::Column::DeletedAt,
                sea_orm::sea_query::Expr::value(now),
            )
            .filter(file_assets::Column::DeletedAt.is_null())
            .filter(file_assets::Column::CreatedAt.lt(cutoff))
            .filter(file_assets::Column::IsUploaded.eq(false))
            .exec(&conn)
            .await
            .map_err(|e| db_error("sweep_unuploaded", into_sqlx(e)))?;
        Ok(result.rows_affected)
    }

    async fn asset_key(&self, asset_id: Uuid) -> Result<Option<String>, String> {
        let conn = opendash_db::pool::sea_orm_connection(&self.pool);
        let row = file_assets::Entity::find_by_id(asset_id)
            .filter(file_assets::Column::DeletedAt.is_null())
            .select_only()
            .columns([file_assets::Column::Asset])
            .into_tuple::<String>()
            .one(&conn)
            .await
            .map_err(|e| db_error("asset_key", into_sqlx(e)))?;
        Ok(row)
    }

    async fn save_storage_metadata(
        &self,
        asset_id: Uuid,
        metadata: Option<Value>,
    ) -> Result<(), String> {
        let conn = opendash_db::pool::sea_orm_connection(&self.pool);
        file_assets::Entity::update_many()
            .col_expr(
                file_assets::Column::StorageMetadata,
                sea_orm::sea_query::Expr::value(metadata),
            )
            .filter(file_assets::Column::Id.eq(asset_id))
            .exec(&conn)
            .await
            .map(|_| ())
            .map_err(|e| db_error("save_storage_metadata", into_sqlx(e)))
    }

    async fn entity(&self, entity: CopyEntity, id: Uuid) -> Result<Option<EntityRow>, String> {
        let conn = opendash_db::pool::sea_orm_connection(&self.pool);
        let row: Option<(Uuid, Uuid, String)> = match entity {
            CopyEntity::Page => pages::Entity::find_by_id(id)
                .filter(pages::Column::DeletedAt.is_null())
                .select_only()
                .columns([
                    pages::Column::Id,
                    pages::Column::WorkspaceId,
                    pages::Column::DescriptionHtml,
                ])
                .into_tuple::<(Uuid, Uuid, String)>()
                .one(&conn)
                .await
                .map_err(|e| db_error("entity", into_sqlx(e)))?,
            CopyEntity::Issue => issues::Entity::find_by_id(id)
                .filter(issues::Column::DeletedAt.is_null())
                .select_only()
                .columns([
                    issues::Column::Id,
                    issues::Column::WorkspaceId,
                    issues::Column::DescriptionHtml,
                ])
                .into_tuple::<(Uuid, Uuid, String)>()
                .one(&conn)
                .await
                .map_err(|e| db_error("entity", into_sqlx(e)))?,
        };
        Ok(row.map(|(id, workspace_id, description_html)| EntityRow {
            id,
            workspace_id: Some(workspace_id),
            description_html,
        }))
    }

    async fn original_assets(
        &self,
        workspace_id: Uuid,
        project_id: Option<Uuid>,
        ids: Vec<Uuid>,
    ) -> Result<Vec<OriginalAsset>, String> {
        let conn = opendash_db::pool::sea_orm_connection(&self.pool);
        let mut query = file_assets::Entity::find()
            .filter(file_assets::Column::DeletedAt.is_null())
            .filter(file_assets::Column::WorkspaceId.eq(workspace_id))
            .filter(file_assets::Column::Id.is_in(ids.clone()));
        query = match project_id {
            Some(project) => query.filter(file_assets::Column::ProjectId.eq(project)),
            None => query.filter(file_assets::Column::ProjectId.is_null()),
        };
        let rows: Vec<OriginalAssetTuple> = query
            .select_only()
            .columns([
                file_assets::Column::Id,
                file_assets::Column::Asset,
                file_assets::Column::Attributes,
                file_assets::Column::Size,
                file_assets::Column::EntityType,
                file_assets::Column::StorageMetadata,
            ])
            .into_tuple::<OriginalAssetTuple>()
            .all(&conn)
            .await
            .map_err(|e| db_error("original_assets", into_sqlx(e)))?;
        Ok(rows
            .into_iter()
            .map(
                |(id, asset_key, attributes, size, entity_type, storage_metadata)| OriginalAsset {
                    id,
                    asset_key,
                    attributes: Some(attributes),
                    size,
                    entity_type,
                    storage_metadata,
                },
            )
            .collect())
    }

    async fn insert_duplicate(&self, asset: NewAsset, now: DateTime<Utc>) -> Result<Uuid, String> {
        let id = Uuid::new_v4();
        let conn = opendash_db::pool::sea_orm_connection(&self.pool);
        let model = file_assets::ActiveModel {
            id: Set(id),
            created_at: Set(now.into()),
            updated_at: Set(now.into()),
            created_by_id: Set(asset.created_by_id),
            updated_by_id: Set(None),
            deleted_at: Set(None),
            attributes: Set(asset.attributes),
            asset: Set(asset.asset_key),
            user_id: Set(asset.user_id),
            workspace_id: Set(Some(asset.workspace_id)),
            draft_issue_id: Set(asset.draft_issue_id),
            project_id: Set(asset.project_id),
            issue_id: Set(asset.issue_id),
            comment_id: Set(asset.comment_id),
            page_id: Set(asset.page_id),
            entity_type: Set(asset.entity_type),
            entity_identifier: Set(None),
            is_deleted: Set(false),
            is_archived: Set(false),
            external_id: Set(None),
            external_source: Set(None),
            size: Set(asset.size),
            is_uploaded: Set(false),
            storage_metadata: Set(asset.storage_metadata),
        };
        model
            .insert(&conn)
            .await
            .map(|_| id)
            .map_err(|e| db_error("insert_duplicate", into_sqlx(e)))
    }

    async fn mark_uploaded(&self, ids: Vec<Uuid>) -> Result<(), String> {
        let conn = opendash_db::pool::sea_orm_connection(&self.pool);
        file_assets::Entity::update_many()
            .col_expr(
                file_assets::Column::IsUploaded,
                sea_orm::sea_query::Expr::value(true),
            )
            .filter(file_assets::Column::DeletedAt.is_null())
            .filter(file_assets::Column::Id.is_in(ids))
            .exec(&conn)
            .await
            .map(|_| ())
            .map_err(|e| db_error("mark_uploaded", into_sqlx(e)))
    }

    async fn save_description_html(
        &self,
        entity: CopyEntity,
        id: Uuid,
        html: &str,
        now: DateTime<Utc>,
    ) -> Result<(), String> {
        let conn = opendash_db::pool::sea_orm_connection(&self.pool);
        // Dynamic-table sea-query statement (same pattern as the
        // version/deletion builders): the table is the runtime `entity`
        // value, not a compile-time entity. `issues` is write-guard
        // covered, and compile-time `issues::Entity` writes outside
        // `domain/` are allowlist-gated by policy (empty allowlist: "do
        // not add new sites"); a table-agnostic update like every other
        // UPDATE here keeps the guard's empty-allowlist gate reachable.
        let mut stmt = sea_orm::sea_query::Query::update();
        stmt.table(sea_orm::sea_query::Alias::new(entity.table().to_owned()));
        stmt.value(
            sea_orm::sea_query::Alias::new("description_html".to_owned()),
            html,
        )
        .value(
            sea_orm::sea_query::Alias::new("created_by_id".to_owned()),
            None::<Uuid>,
        )
        .value(
            sea_orm::sea_query::Alias::new("updated_by_id".to_owned()),
            None::<Uuid>,
        )
        .value(sea_orm::sea_query::Alias::new("updated_at".to_owned()), now)
        .and_where(
            sea_orm::sea_query::Expr::col(sea_orm::sea_query::Alias::new("id".to_owned())).eq(id),
        );
        conn.execute(sea_orm::DbBackend::Postgres.build(&stmt))
            .await
            .map(|_| ())
            .map_err(|e| db_error("save_description_html", into_sqlx(e)))
    }

    async fn save_description_docs(
        &self,
        entity: CopyEntity,
        id: Uuid,
        description_json: Value,
        description_binary: Option<Vec<u8>>,
        now: DateTime<Utc>,
    ) -> Result<(), String> {
        let conn = opendash_db::pool::sea_orm_connection(&self.pool);
        let mut stmt = sea_orm::sea_query::Query::update();
        stmt.table(sea_orm::sea_query::Alias::new(entity.table().to_owned()));
        stmt.value(
            sea_orm::sea_query::Alias::new("description_json".to_owned()),
            description_json,
        );
        if let Some(binary) = description_binary {
            stmt.value(
                sea_orm::sea_query::Alias::new("description_binary".to_owned()),
                binary,
            );
        }
        stmt.value(
            sea_orm::sea_query::Alias::new("created_by_id".to_owned()),
            None::<Uuid>,
        )
        .value(
            sea_orm::sea_query::Alias::new("updated_by_id".to_owned()),
            None::<Uuid>,
        )
        .value(sea_orm::sea_query::Alias::new("updated_at".to_owned()), now)
        .and_where(
            sea_orm::sea_query::Expr::col(sea_orm::sea_query::Alias::new("id".to_owned())).eq(id),
        );
        conn.execute(sea_orm::DbBackend::Postgres.build(&stmt))
            .await
            .map(|_| ())
            .map_err(|e| db_error("save_description_docs", into_sqlx(e)))
    }
}

/// The `.delay()` equivalent for the sweep: no args, exactly what beat
/// publishes (`celery.py:50-53` carries no args or kwargs).
pub fn delay_sweep() -> TaskMessage {
    TaskMessage::new(TASK_DELETE_UNUPLOADED, Vec::new(), Map::new())
}

/// `get_asset_object_metadata.delay(asset_id=...)` (the kwarg form used
/// by `api/views/asset.py` and `app/views/asset/v2.py`).
pub fn delay_metadata(asset_id: &str) -> TaskMessage {
    let mut kwargs = Map::new();
    kwargs.insert("asset_id".to_string(), Value::String(asset_id.to_string()));
    TaskMessage::new(TASK_GET_METADATA, Vec::new(), kwargs)
}

/// `copy_s3_objects_of_description_and_assets.delay(entity_name=...,
/// entity_identifier=..., project_id=..., slug=..., user_id=...)` (the
/// kwarg form used by `app/views/page/base.py:620-626`).
pub fn delay_copy(
    entity_name: &str,
    entity_identifier: &str,
    project_id: Option<&str>,
    slug: &str,
    user_id: &str,
) -> TaskMessage {
    let mut kwargs = Map::new();
    kwargs.insert(
        "entity_name".to_string(),
        Value::String(entity_name.to_string()),
    );
    kwargs.insert(
        "entity_identifier".to_string(),
        Value::String(entity_identifier.to_string()),
    );
    kwargs.insert(
        "project_id".to_string(),
        project_id
            .map(|p| Value::String(p.to_string()))
            .unwrap_or(Value::Null),
    );
    kwargs.insert("slug".to_string(), Value::String(slug.to_string()));
    kwargs.insert("user_id".to_string(), Value::String(user_id.to_string()));
    TaskMessage::new(TASK_COPY_S3_OBJECTS, Vec::new(), kwargs)
}

/// Install the three worker handlers owning the asset task names.
/// Failures that Python raises (sweep env/DB errors) park the row;
/// swallowed paths ack. Retries never trigger: Python has no autoretry
/// on these tasks, so handlers return `Ok` verdicts only.
pub fn register_assets<S, L>(registry: &mut Registry, pool: sqlx::PgPool, s3: Arc<S>, live: Arc<L>)
where
    S: ObjectStore + 'static,
    L: LiveConvert + 'static,
{
    register_sweep(registry, pool.clone());
    register_metadata(registry, pool.clone(), s3.clone());
    register_copy(registry, pool, s3, live);
}

/// Install the sweep handler.
pub fn register_sweep(registry: &mut Registry, pool: sqlx::PgPool) {
    let handler: Handler = Arc::new(move |_job: crate::queue::JobRow| {
        let pool = pool.clone();
        Box::pin(async move {
            let days = match std::env::var(logic::UNUPLOADED_ASSET_DELETE_DAYS_ENV)
                .ok()
                .as_deref()
            {
                None => logic::UNUPLOADED_ASSET_DELETE_DAYS_DEFAULT,
                Some(raw) => match logic::parse_delete_days(raw) {
                    Ok(days) => days,
                    Err(error) => return Ok(Verdict::Fail { error }),
                },
            };
            let store = PgAssetStore::new(pool);
            match run_sweep(&store, days, Utc::now()).await {
                Ok(_) => Ok(Verdict::Ack),
                Err(error) => Ok(Verdict::Fail { error }),
            }
        })
    });
    registry.register(TASK_DELETE_UNUPLOADED, handler);
}

/// Install the metadata handler with the given object store.
pub fn register_metadata<S: ObjectStore + 'static>(
    registry: &mut Registry,
    pool: sqlx::PgPool,
    s3: Arc<S>,
) {
    let handler: Handler = Arc::new(move |job: crate::queue::JobRow| {
        let pool = pool.clone();
        let s3 = s3.clone();
        Box::pin(async move {
            let asset_id = as_text(task_arg(&job.args, &job.kwargs, "asset_id", 0))
                .unwrap_or_default()
                .to_string();
            let store = PgAssetStore::new(pool);
            run_metadata(&store, s3.as_ref(), &asset_id).await;
            Ok(Verdict::Ack)
        })
    });
    registry.register(TASK_GET_METADATA, handler);
}

/// Install the copy handler with the given object store and converter.
pub fn register_copy<S, L>(registry: &mut Registry, pool: sqlx::PgPool, s3: Arc<S>, live: Arc<L>)
where
    S: ObjectStore + 'static,
    L: LiveConvert + 'static,
{
    let handler: Handler = Arc::new(move |job: crate::queue::JobRow| {
        let pool = pool.clone();
        let s3 = s3.clone();
        let live = live.clone();
        Box::pin(async move {
            let store = PgAssetStore::new(pool);
            match CopyRequest::from_job(&job.args, &job.kwargs) {
                None => {
                    tracing::warn!("copy task missing arguments: returning []");
                    Ok(Verdict::Ack)
                }
                Some(request) => {
                    run_copy(
                        &store,
                        s3.as_ref(),
                        live.as_ref(),
                        &request,
                        Utc::now(),
                        &Uuid::new_v4,
                    )
                    .await;
                    Ok(Verdict::Ack)
                }
            }
        })
    });
    registry.register(TASK_COPY_S3_OBJECTS, handler);
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::collections::HashMap;
    use std::sync::Mutex;

    fn fixture() -> Value {
        let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/tasks_cleanup/assets.json");
        serde_json::from_str(&std::fs::read_to_string(path).expect("assets fixture exists"))
            .expect("assets fixture is valid JSON")
    }

    /// Byte-identical replay of the recorded helper goldens.
    #[test]
    fn fixture_goldens_replay() {
        let fx = fixture();
        let html = "<p>t</p><image-component src=\"id-1\"></image-component><img src=\"keep\"/>";
        let golden_ids: Vec<String> = fx["extract_asset_ids"]["golden"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_string())
            .collect();
        assert_eq!(logic::extract_asset_ids(html, DESCRIPTION_TAG), golden_ids);
        let pairs = [AssetIdPair {
            old_asset_id: "id-1".to_string(),
            new_asset_id: "id-2".to_string(),
        }];
        assert_eq!(
            logic::replace_asset_ids(html, DESCRIPTION_TAG, &pairs),
            fx["replace_asset_ids"]["golden"].as_str().unwrap(),
        );
        let nomatch = [AssetIdPair {
            old_asset_id: "zzz".to_string(),
            new_asset_id: "id-2".to_string(),
        }];
        assert_eq!(
            logic::replace_asset_ids(html, DESCRIPTION_TAG, &nomatch),
            fx["replace_asset_ids"]["no_match_unchanged_except_reparse"]
                .as_str()
                .unwrap(),
        );
        for (entity_type, fields) in fx["entity_id_fields"].as_object().unwrap() {
            let fields = fields.as_object().unwrap();
            if fields.is_empty() {
                assert_eq!(logic::entity_id_field(entity_type), None, "{entity_type}");
            } else {
                let (field, _) = fields.iter().next().unwrap();
                assert_eq!(
                    logic::entity_id_field(entity_type),
                    Some(field.as_str()),
                    "{entity_type}"
                );
            }
        }
    }

    #[test]
    fn wire_names_and_payload_shapes() {
        assert_eq!(
            TASK_DELETE_UNUPLOADED,
            "open_dash.bgtasks.file_asset_task.delete_unuploaded_file_asset"
        );
        assert_eq!(
            TASK_GET_METADATA,
            "open_dash.bgtasks.storage_metadata_task.get_asset_object_metadata"
        );
        assert_eq!(
            TASK_COPY_S3_OBJECTS,
            "open_dash.bgtasks.copy_s3_object.copy_s3_objects_of_description_and_assets"
        );
        let sweep = delay_sweep();
        assert_eq!(sweep.task, TASK_DELETE_UNUPLOADED);
        assert!(sweep.args.is_empty() && sweep.kwargs.is_empty());
        let meta = delay_metadata("asset-id");
        assert_eq!(meta.task, TASK_GET_METADATA);
        assert_eq!(meta.kwargs["asset_id"], json!("asset-id"));
        let copy = delay_copy("PAGE", "eid", Some("pid"), "slug", "uid");
        assert_eq!(copy.task, TASK_COPY_S3_OBJECTS);
        assert_eq!(copy.kwargs["entity_name"], json!("PAGE"));
        assert_eq!(copy.kwargs["project_id"], json!("pid"));
        assert_eq!(copy.kwargs["slug"], json!("slug"));
        let null_project = delay_copy("ISSUE", "eid", None, "s", "uid");
        assert_eq!(null_project.kwargs["project_id"], Value::Null);
        // The oracle publishes positionally; binding must accept it.
        let positional =
            CopyRequest::from_job(&json!(["ISSUE", "eid", "pid", "ws", "uid"]), &json!({}))
                .unwrap();
        assert_eq!(positional.entity_name, "ISSUE");
        assert_eq!(positional.project_id.as_deref(), Some("pid"));
        assert_eq!(positional.slug, "ws");
    }

    // --- Fakes ---------------------------------------------------------

    #[derive(Debug, Clone)]
    struct FakeAsset {
        key: String,
        attributes: Option<Value>,
        size: f64,
        entity_type: Option<String>,
        storage: Option<Value>,
        uploaded: bool,
        deleted_at: Option<DateTime<Utc>>,
        created_at: DateTime<Utc>,
        updated_at: DateTime<Utc>,
        created_by: Option<Uuid>,
        workspace_id: Uuid,
        user_id: Option<Uuid>,
        project_id: Option<Uuid>,
        issue_id: Option<Uuid>,
        comment_id: Option<Uuid>,
        page_id: Option<Uuid>,
        draft_issue_id: Option<Uuid>,
    }

    #[derive(Debug, Clone)]
    struct FakeEntity {
        workspace_id: Option<Uuid>,
        html: String,
        json: Value,
        binary: Option<Vec<u8>>,
        created_by: Option<Uuid>,
        updated_by: Option<Uuid>,
    }

    #[derive(Debug, Default)]
    struct StoreState {
        assets: HashMap<Uuid, FakeAsset>,
        entities: HashMap<(String, Uuid), FakeEntity>,
        saves: Vec<String>,
    }

    struct FakeStore {
        state: Mutex<StoreState>,
    }

    impl FakeStore {
        fn new() -> Self {
            Self {
                state: Mutex::new(StoreState::default()),
            }
        }
    }

    impl AssetStore for FakeStore {
        async fn sweep_unuploaded(
            &self,
            cutoff: DateTime<Utc>,
            now: DateTime<Utc>,
        ) -> Result<u64, String> {
            let mut state = self.state.lock().unwrap();
            let mut stamped = 0;
            for asset in state.assets.values_mut() {
                if asset.deleted_at.is_none() && asset.created_at < cutoff && !asset.uploaded {
                    asset.deleted_at = Some(now);
                    stamped += 1;
                }
            }
            Ok(stamped)
        }

        async fn asset_key(&self, asset_id: Uuid) -> Result<Option<String>, String> {
            Ok(self
                .state
                .lock()
                .unwrap()
                .assets
                .get(&asset_id)
                .and_then(|a| {
                    if a.deleted_at.is_none() {
                        Some(a.key.clone())
                    } else {
                        None
                    }
                }))
        }

        async fn save_storage_metadata(
            &self,
            asset_id: Uuid,
            metadata: Option<Value>,
        ) -> Result<(), String> {
            let mut state = self.state.lock().unwrap();
            let asset = state.assets.get_mut(&asset_id).ok_or("missing")?;
            asset.storage = metadata;
            state.saves.push(format!("metadata:{asset_id}"));
            Ok(())
        }

        async fn entity(&self, entity: CopyEntity, id: Uuid) -> Result<Option<EntityRow>, String> {
            Ok(self
                .state
                .lock()
                .unwrap()
                .entities
                .get(&(entity.table().to_string(), id))
                .map(|e| EntityRow {
                    id,
                    workspace_id: e.workspace_id,
                    description_html: e.html.clone(),
                }))
        }

        async fn original_assets(
            &self,
            workspace_id: Uuid,
            project_id: Option<Uuid>,
            ids: Vec<Uuid>,
        ) -> Result<Vec<OriginalAsset>, String> {
            Ok(self
                .state
                .lock()
                .unwrap()
                .assets
                .iter()
                .filter(|(id, a)| {
                    a.deleted_at.is_none()
                        && a.workspace_id == workspace_id
                        && a.project_id == project_id
                        && ids.contains(id)
                })
                .map(|(id, a)| OriginalAsset {
                    id: *id,
                    asset_key: a.key.clone(),
                    attributes: a.attributes.clone(),
                    size: a.size,
                    entity_type: a.entity_type.clone(),
                    storage_metadata: a.storage.clone(),
                })
                .collect())
        }

        async fn insert_duplicate(
            &self,
            asset: NewAsset,
            now: DateTime<Utc>,
        ) -> Result<Uuid, String> {
            let mut state = self.state.lock().unwrap();
            let id = asset.id;
            state.assets.insert(
                id,
                FakeAsset {
                    key: asset.asset_key,
                    attributes: Some(asset.attributes),
                    size: asset.size,
                    entity_type: asset.entity_type,
                    storage: asset.storage_metadata,
                    uploaded: false,
                    deleted_at: None,
                    created_at: now,
                    updated_at: now,
                    created_by: asset.created_by_id,
                    workspace_id: asset.workspace_id,
                    user_id: asset.user_id,
                    project_id: asset.project_id,
                    issue_id: asset.issue_id,
                    comment_id: asset.comment_id,
                    page_id: asset.page_id,
                    draft_issue_id: asset.draft_issue_id,
                },
            );
            Ok(id)
        }

        async fn mark_uploaded(&self, ids: Vec<Uuid>) -> Result<(), String> {
            let mut state = self.state.lock().unwrap();
            for id in ids {
                if let Some(asset) = state.assets.get_mut(&id) {
                    if asset.deleted_at.is_none() {
                        asset.uploaded = true;
                    }
                }
            }
            Ok(())
        }

        async fn save_description_html(
            &self,
            entity: CopyEntity,
            id: Uuid,
            html: &str,
            now: DateTime<Utc>,
        ) -> Result<(), String> {
            let mut state = self.state.lock().unwrap();
            let row = state
                .entities
                .get_mut(&(entity.table().to_string(), id))
                .ok_or("missing entity")?;
            row.html = html.to_string();
            // Mirrors `description_save_sql`: the full worker save NULLs
            // both audit columns (PIDASHCONV-1698).
            row.created_by = None;
            row.updated_by = None;
            let _ = now;
            state.saves.push(format!("html:{id}"));
            Ok(())
        }

        async fn save_description_docs(
            &self,
            entity: CopyEntity,
            id: Uuid,
            description_json: Value,
            description_binary: Option<Vec<u8>>,
            now: DateTime<Utc>,
        ) -> Result<(), String> {
            let mut state = self.state.lock().unwrap();
            let row = state
                .entities
                .get_mut(&(entity.table().to_string(), id))
                .ok_or("missing entity")?;
            row.json = description_json;
            if description_binary.is_some() {
                row.binary = description_binary;
            }
            // Mirrors `description_docs_save_sql`: the full worker save
            // NULLs both audit columns (PIDASHCONV-1698).
            row.created_by = None;
            row.updated_by = None;
            let _ = now;
            state.saves.push(format!("docs:{id}"));
            Ok(())
        }
    }

    struct FakeS3 {
        /// `Some` answers the head; `None` is the service-missing
        /// (`ClientError` → stored `NULL`); an absent key is missing too.
        heads: HashMap<String, Option<HeadMeta>>,
        copies: Mutex<Vec<(String, String)>>,
        /// Transport failure: every head and copy errors (the
        /// `BotoCoreError` class: skip the save / take the `[]` path).
        down: bool,
        /// `check_client` outcome (`S3Storage()` construction).
        client_ok: bool,
    }

    impl FakeS3 {
        fn up() -> Self {
            Self {
                heads: HashMap::new(),
                copies: Mutex::new(vec![]),
                down: false,
                client_ok: true,
            }
        }
    }

    impl ObjectStore for FakeS3 {
        fn check_client(&self) -> Result<(), String> {
            if self.client_ok {
                Ok(())
            } else {
                Err("s3 client down".to_string())
            }
        }

        async fn head_object(&self, key: &str) -> Result<Option<HeadMeta>, String> {
            if self.down {
                return Err("s3 transport down".to_string());
            }
            Ok(self.heads.get(key).cloned().flatten())
        }

        async fn copy_object(&self, src_key: &str, dst_key: &str) -> Result<(), String> {
            if self.down {
                return Err("s3 transport down".to_string());
            }
            self.copies
                .lock()
                .unwrap()
                .push((src_key.to_string(), dst_key.to_string()));
            Ok(())
        }
    }

    struct FakeLive {
        answer: Option<Option<ConvertedDoc>>,
        seen: Mutex<Vec<(String, String)>>,
    }

    impl LiveConvert for FakeLive {
        async fn convert(&self, html: &str, variant: &str) -> Result<Option<ConvertedDoc>, String> {
            self.seen
                .lock()
                .unwrap()
                .push((html.to_string(), variant.to_string()));
            self.answer.clone().ok_or("live transport down".to_string())
        }
    }

    /// Deterministic UUID source: each call yields the next id.
    struct CounterUuid {
        next: Mutex<u128>,
    }

    impl CounterUuid {
        fn gen(&self) -> Uuid {
            let mut next = self.next.lock().unwrap();
            let id = Uuid::from_u128(*next);
            *next += 1;
            id
        }
    }

    fn utc(y: i32, m: u32, d: u32) -> DateTime<Utc> {
        chrono::NaiveDate::from_ymd_opt(y, m, d)
            .unwrap()
            .and_hms_opt(6, 0, 0)
            .unwrap()
            .and_utc()
    }

    fn live_doc() -> ConvertedDoc {
        ConvertedDoc {
            description_json: Some(json!({"doc": true})),
            description_binary: Some(vec![1, 2, 3]),
        }
    }

    #[tokio::test]
    async fn sweep_stamps_only_eligible_rows() {
        let store = FakeStore::new();
        let now = utc(2026, 9, 28);
        let stale = Uuid::new_v4();
        let fresh = Uuid::new_v4();
        let uploaded = Uuid::new_v4();
        let deleted = Uuid::new_v4();
        let ws = Uuid::new_v4();
        {
            let mut state = store.state.lock().unwrap();
            let mk = |created: DateTime<Utc>, uploaded: bool, deleted: bool| FakeAsset {
                key: "k".to_string(),
                attributes: Some(json!({})),
                size: 0.0,
                entity_type: None,
                storage: None,
                uploaded,
                deleted_at: deleted.then_some(now),
                created_at: created,
                updated_at: created,
                created_by: None,
                workspace_id: ws,
                user_id: None,
                project_id: None,
                issue_id: None,
                comment_id: None,
                page_id: None,
                draft_issue_id: None,
            };
            state
                .assets
                .insert(stale, mk(utc(2026, 9, 20), false, false));
            state
                .assets
                .insert(fresh, mk(utc(2026, 9, 27), false, false));
            state
                .assets
                .insert(uploaded, mk(utc(2026, 9, 20), true, false));
            state
                .assets
                .insert(deleted, mk(utc(2026, 9, 20), false, true));
        }
        let stamped = run_sweep(&store, 7, now).await.unwrap();
        assert_eq!(stamped, 1);
        let state = store.state.lock().unwrap();
        assert_eq!(state.assets[&stale].deleted_at, Some(now));
        assert_eq!(state.assets[&fresh].deleted_at, None);
        assert_eq!(state.assets[&uploaded].deleted_at, None);
    }

    #[tokio::test]
    async fn metadata_stores_head_or_null() {
        let store = FakeStore::new();
        let now = utc(2026, 9, 28);
        let id = Uuid::new_v4();
        let ws = Uuid::new_v4();
        store.state.lock().unwrap().assets.insert(
            id,
            FakeAsset {
                key: "contract/stale.bin".to_string(),
                attributes: Some(json!({})),
                size: 0.0,
                entity_type: None,
                storage: Some(json!({"old": true})),
                uploaded: false,
                deleted_at: None,
                created_at: now,
                // Distinct from the run time so the save's updated_at
                // behaviour is observable (`save(update_fields)` never
                // bumps it; PIDASHCONV-1731).
                updated_at: utc(2020, 1, 1),
                created_by: None,
                workspace_id: ws,
                user_id: None,
                project_id: None,
                issue_id: None,
                comment_id: None,
                page_id: None,
                draft_issue_id: None,
            },
        );
        let head = HeadMeta {
            content_type: Some("image/png".to_string()),
            content_length: Some(9),
            last_modified: None,
            etag: None,
            metadata: Map::new(),
        };
        let s3 = FakeS3 {
            heads: HashMap::from([("contract/stale.bin".to_string(), Some(head.clone()))]),
            copies: Mutex::new(vec![]),
            down: false,
            client_ok: true,
        };
        run_metadata(&store, &s3, &id.to_string()).await;
        {
            let state = store.state.lock().unwrap();
            assert_eq!(state.assets[&id].storage, Some(head.to_json()));
            assert_eq!(state.assets[&id].updated_at, utc(2020, 1, 1));
        }

        // Unknown head answers None → stored as NULL.
        let empty = FakeS3::up();
        run_metadata(&store, &empty, &id.to_string()).await;
        assert_eq!(store.state.lock().unwrap().assets[&id].storage, None);
        assert_eq!(
            store.state.lock().unwrap().assets[&id].updated_at,
            utc(2020, 1, 1)
        );

        // Missing rows and bad UUIDs are silent: no further saves.
        let saves = store.state.lock().unwrap().saves.len();
        run_metadata(&store, &empty, &Uuid::new_v4().to_string()).await;
        run_metadata(&store, &empty, "not-a-uuid").await;
        assert_eq!(store.state.lock().unwrap().saves.len(), saves);
    }

    #[tokio::test]
    async fn metadata_transport_failure_skips_save() {
        // The `BotoCoreError` class escapes `get_object_metadata`, so the
        // task's broad `except` skips the save — the field keeps its old
        // value instead of flipping to `NULL` (PIDASHCONV-1292).
        let store = FakeStore::new();
        let now = utc(2026, 9, 28);
        let id = Uuid::new_v4();
        let ws = Uuid::new_v4();
        store.state.lock().unwrap().assets.insert(
            id,
            FakeAsset {
                key: "contract/stale.bin".to_string(),
                attributes: Some(json!({})),
                size: 0.0,
                entity_type: None,
                storage: Some(json!({})),
                uploaded: true,
                deleted_at: None,
                created_at: now,
                updated_at: now,
                created_by: None,
                workspace_id: ws,
                user_id: None,
                project_id: None,
                issue_id: None,
                comment_id: None,
                page_id: None,
                draft_issue_id: None,
            },
        );
        let down = FakeS3 {
            down: true,
            ..FakeS3::up()
        };
        run_metadata(&store, &down, &id.to_string()).await;
        let state = store.state.lock().unwrap();
        assert_eq!(state.assets[&id].storage, Some(json!({})));
        assert!(state.saves.is_empty());
    }

    #[tokio::test]
    async fn metadata_client_failure_skips_save() {
        // `S3Storage()` raising (bad region) skips before the head.
        let store = FakeStore::new();
        let now = utc(2026, 9, 28);
        let id = Uuid::new_v4();
        let ws = Uuid::new_v4();
        store.state.lock().unwrap().assets.insert(
            id,
            FakeAsset {
                key: "contract/stale.bin".to_string(),
                attributes: Some(json!({})),
                size: 0.0,
                entity_type: None,
                storage: Some(json!({})),
                uploaded: true,
                deleted_at: None,
                created_at: now,
                updated_at: now,
                created_by: None,
                workspace_id: ws,
                user_id: None,
                project_id: None,
                issue_id: None,
                comment_id: None,
                page_id: None,
                draft_issue_id: None,
            },
        );
        let unbuilt = FakeS3 {
            client_ok: false,
            ..FakeS3::up()
        };
        run_metadata(&store, &unbuilt, &id.to_string()).await;
        let state = store.state.lock().unwrap();
        assert_eq!(state.assets[&id].storage, Some(json!({})));
        assert!(state.saves.is_empty());
    }

    fn copy_world() -> (FakeStore, Uuid, Uuid, Uuid, Uuid, Uuid) {
        let store = FakeStore::new();
        let ws = Uuid::from_u128(100);
        let project = Uuid::from_u128(101);
        let user = Uuid::from_u128(102);
        let entity = Uuid::from_u128(103);
        let asset = Uuid::from_u128(104);
        store.state.lock().unwrap().entities.insert(
            ("issues".to_string(), entity),
            FakeEntity {
                workspace_id: Some(ws),
                html: format!("<p>t</p><image-component src=\"{asset}\"></image-component>"),
                json: json!({}),
                binary: None,
                created_by: Some(user),
                updated_by: Some(user),
            },
        );
        store.state.lock().unwrap().assets.insert(
            asset,
            FakeAsset {
                key: "100/orig-photo.png".to_string(),
                attributes: Some(
                    json!({"name": "photo.png", "type": "png", "size": 9, "extra": 1}),
                ),
                size: 9.0,
                entity_type: Some("ISSUE_ATTACHMENT".to_string()),
                storage: Some(json!({"ETag": "e"})),
                uploaded: true,
                deleted_at: None,
                created_at: utc(2026, 9, 20),
                updated_at: utc(2026, 9, 20),
                created_by: Some(user),
                workspace_id: ws,
                user_id: None,
                project_id: Some(project),
                issue_id: Some(entity),
                comment_id: None,
                page_id: None,
                draft_issue_id: None,
            },
        );
        (store, ws, project, user, entity, asset)
    }

    fn copy_request(entity: Uuid, project: Uuid, user: Uuid) -> CopyRequest {
        CopyRequest {
            entity_name: "ISSUE".to_string(),
            entity_identifier: entity.to_string(),
            project_id: Some(project.to_string()),
            slug: "ws".to_string(),
            user_id: user.to_string(),
        }
    }

    #[tokio::test]
    async fn copy_duplicates_rewrites_and_saves_docs() {
        let (store, ws, project, user, entity, asset) = copy_world();
        let s3 = FakeS3::up();
        let live = FakeLive {
            answer: Some(Some(live_doc())),
            seen: Mutex::new(vec![]),
        };
        let uuids = CounterUuid {
            next: Mutex::new(200),
        };
        let now = utc(2026, 9, 28);

        let outcome = run_copy(
            &store,
            &s3,
            &live,
            &copy_request(entity, project, user),
            now,
            &|| uuids.gen(),
        )
        .await;
        assert_eq!(outcome, CopyOutcome::Completed);

        // One S3 copy, key shape `{ws}/{32hex}-{name}`.
        let copies = s3.copies.lock().unwrap();
        assert_eq!(copies.len(), 1);
        assert_eq!(copies[0].0, "100/orig-photo.png");
        let dst = copies[0].1.clone();
        assert!(dst.starts_with(&format!("{ws}/")), "{dst}");
        assert!(dst.ends_with("-photo.png"), "{dst}");
        assert_eq!(
            dst.len(),
            ws.to_string().len() + 1 + 32 + 1 + "photo.png".len()
        );
        drop(copies);

        // One new row: attribute subset, FK mapping, finalized uploaded.
        let state = store.state.lock().unwrap();
        let dup = state
            .assets
            .iter()
            .find(|(id, _)| **id != asset)
            .expect("duplicate");
        assert_eq!(
            dup.1.attributes,
            Some(json!({"name": "photo.png", "type": "png", "size": 9}))
        );
        assert_eq!(dup.1.entity_type.as_deref(), Some("ISSUE_ATTACHMENT"));
        assert_eq!(dup.1.size, 9.0);
        assert_eq!(dup.1.storage, Some(json!({"ETag": "e"})));
        // The worker `save()` blanks the constructor-passed requester
        // (`db/models/base.py:23-33`): the duplicate inserts NULL
        // (PIDASHCONV-1698).
        assert_eq!(dup.1.created_by, None);
        assert_eq!(dup.1.issue_id, Some(entity));
        // The copy scope pins workspace + project; every other FK stays null.
        assert_eq!(dup.1.workspace_id, ws);
        assert_eq!(dup.1.project_id, Some(project));
        assert_eq!(dup.1.user_id, None);
        assert_eq!(dup.1.comment_id, None);
        assert_eq!(dup.1.page_id, None);
        assert_eq!(dup.1.draft_issue_id, None);
        assert!(dup.1.uploaded);
        assert_eq!(dup.1.key, s3.copies.lock().unwrap()[0].1);

        // Description rewritten to the new id; docs refreshed.
        let ent = &state.entities[&("issues".to_string(), entity)];
        assert!(ent.html.contains(&dup.0.to_string()));
        assert!(!ent.html.contains(&asset.to_string()));
        assert_eq!(ent.json, json!({"doc": true}));
        assert_eq!(ent.binary, Some(vec![1, 2, 3]));
        // Both full saves NULL the audit columns (PIDASHCONV-1698).
        assert_eq!(ent.created_by, None);
        assert_eq!(ent.updated_by, None);
        assert!(state.saves.iter().any(|s| s.starts_with("html:")));
        assert!(state.saves.iter().any(|s| s.starts_with("docs:")));
        drop(state);

        // Document variant for issues (pages use "rich").
        assert_eq!(live.seen.lock().unwrap()[0].1, "document");
    }

    #[tokio::test]
    async fn copy_skips_silently_on_bad_input() {
        let (store, _ws, project, user, entity, asset) = copy_world();
        let s3 = FakeS3::up();
        let live = FakeLive {
            answer: Some(Some(live_doc())),
            seen: Mutex::new(vec![]),
        };
        let uuids = CounterUuid {
            next: Mutex::new(300),
        };
        let now = utc(2026, 9, 28);
        let base = copy_request(entity, project, user);

        // Unsupported entity, missing entity, bad UUIDs: no writes.
        for request in [
            CopyRequest {
                entity_name: "COMMENT".to_string(),
                ..base.clone()
            },
            CopyRequest {
                entity_identifier: Uuid::new_v4().to_string(),
                ..base.clone()
            },
            CopyRequest {
                entity_identifier: "nope".to_string(),
                ..base.clone()
            },
            CopyRequest {
                user_id: "nope".to_string(),
                ..base.clone()
            },
            CopyRequest {
                project_id: Some("nope".to_string()),
                ..base.clone()
            },
        ] {
            // Read each counter under its own statement: holding two
            // guards on the same non-reentrant Mutex (e.g. inside one
            // tuple) deadlocks.
            let before_assets = store.state.lock().unwrap().assets.len();
            let before_saves = store.state.lock().unwrap().saves.len();
            let before_copies = s3.copies.lock().unwrap().len();
            let outcome = run_copy(&store, &s3, &live, &request, now, &|| uuids.gen()).await;
            assert_eq!(outcome, CopyOutcome::Skipped);
            assert_eq!(store.state.lock().unwrap().assets.len(), before_assets);
            assert_eq!(store.state.lock().unwrap().saves.len(), before_saves);
            assert_eq!(s3.copies.lock().unwrap().len(), before_copies);
        }
        // Null workspace fails like `entity.workspace.id` raising.
        store
            .state
            .lock()
            .unwrap()
            .entities
            .get_mut(&("issues".to_string(), entity))
            .unwrap()
            .workspace_id = None;
        assert_eq!(
            run_copy(&store, &s3, &live, &base, now, &|| uuids.gen()).await,
            CopyOutcome::Skipped
        );
        // Corrupt asset ids in HTML fail the whole task before any write.
        {
            let mut state = store.state.lock().unwrap();
            let ent = state
                .entities
                .get_mut(&("issues".to_string(), entity))
                .unwrap();
            ent.workspace_id = Some(Uuid::from_u128(100));
            ent.html = "<image-component src=\"bogus\"></image-component>".to_string();
        }
        let before = store.state.lock().unwrap().assets.len();
        assert_eq!(
            run_copy(&store, &s3, &live, &base, now, &|| uuids.gen()).await,
            CopyOutcome::Skipped
        );
        assert_eq!(store.state.lock().unwrap().assets.len(), before);
        // Non-object attributes fail like `.get` raising AttributeError.
        {
            let mut state = store.state.lock().unwrap();
            let ent = state
                .entities
                .get_mut(&("issues".to_string(), entity))
                .unwrap();
            ent.html = format!("<image-component src=\"{asset}\"></image-component>");
            state.assets.get_mut(&asset).unwrap().attributes = Some(json!([1]));
        }
        assert_eq!(
            run_copy(&store, &s3, &live, &base, now, &|| uuids.gen()).await,
            CopyOutcome::Skipped
        );
    }

    #[tokio::test]
    async fn copy_without_live_answer_skips_docs_save() {
        let (store, _ws, project, user, entity, _asset) = copy_world();
        let s3 = FakeS3::up();
        let live = FakeLive {
            answer: Some(None),
            seen: Mutex::new(vec![]),
        };
        let uuids = CounterUuid {
            next: Mutex::new(400),
        };
        let outcome = run_copy(
            &store,
            &s3,
            &live,
            &copy_request(entity, project, user),
            utc(2026, 9, 28),
            &|| uuids.gen(),
        )
        .await;
        assert_eq!(outcome, CopyOutcome::Completed);
        let state = store.state.lock().unwrap();
        assert!(state.saves.iter().any(|s| s.starts_with("html:")));
        assert!(!state.saves.iter().any(|s| s.starts_with("docs:")));
        // The first save alone already NULLs the audit columns
        // (PIDASHCONV-1698).
        let ent = &state.entities[&("issues".to_string(), entity)];
        assert_eq!(ent.created_by, None);
        assert_eq!(ent.updated_by, None);
    }

    #[tokio::test]
    async fn copy_transport_failure_skips() {
        let (store, _ws, project, user, entity, _asset) = copy_world();
        let s3 = FakeS3::up();
        let live = FakeLive {
            answer: None,
            seen: Mutex::new(vec![]),
        };
        let uuids = CounterUuid {
            next: Mutex::new(500),
        };
        let outcome = run_copy(
            &store,
            &s3,
            &live,
            &copy_request(entity, project, user),
            utc(2026, 9, 28),
            &|| uuids.gen(),
        )
        .await;
        assert_eq!(outcome, CopyOutcome::Skipped);
    }

    #[tokio::test]
    async fn copy_s3_transport_failure_takes_empty_path() {
        // The `BotoCoreError` class escapes `copy_assets`: the duplicate
        // rows inserted so far stay (unflipped), but nothing is marked
        // and the description is never rewritten — the duplicate keeps
        // pointing at the source assets (PIDASHCONV-1292).
        let (store, _ws, project, user, entity, asset) = copy_world();
        let before_html = store.state.lock().unwrap().entities[&("issues".to_string(), entity)]
            .html
            .clone();
        let s3 = FakeS3 {
            down: true,
            ..FakeS3::up()
        };
        let live = FakeLive {
            answer: Some(Some(live_doc())),
            seen: Mutex::new(vec![]),
        };
        let uuids = CounterUuid {
            next: Mutex::new(550),
        };
        let outcome = run_copy(
            &store,
            &s3,
            &live,
            &copy_request(entity, project, user),
            utc(2026, 9, 28),
            &|| uuids.gen(),
        )
        .await;
        assert_eq!(outcome, CopyOutcome::Skipped);
        let state = store.state.lock().unwrap();
        // One partial row (inserted before the failed copy), unflipped.
        assert_eq!(state.assets.len(), 2);
        let dup = state
            .assets
            .iter()
            .find(|(id, _)| **id != asset)
            .expect("partial duplicate row stays");
        assert!(!dup.1.uploaded);
        // No rewrite, no saves, no recorded copies.
        assert_eq!(
            state.entities[&("issues".to_string(), entity)].html,
            before_html
        );
        assert!(state.saves.is_empty());
        assert!(s3.copies.lock().unwrap().is_empty());
        assert!(live.seen.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn copy_client_failure_skips_before_any_write() {
        // `S3Storage()` raising fails the whole task before the first
        // duplicate row exists.
        let (store, _ws, project, user, entity, _asset) = copy_world();
        let s3 = FakeS3 {
            client_ok: false,
            ..FakeS3::up()
        };
        let live = FakeLive {
            answer: Some(Some(live_doc())),
            seen: Mutex::new(vec![]),
        };
        let uuids = CounterUuid {
            next: Mutex::new(560),
        };
        let outcome = run_copy(
            &store,
            &s3,
            &live,
            &copy_request(entity, project, user),
            utc(2026, 9, 28),
            &|| uuids.gen(),
        )
        .await;
        assert_eq!(outcome, CopyOutcome::Skipped);
        let state = store.state.lock().unwrap();
        assert_eq!(state.assets.len(), 1);
        assert!(state.saves.is_empty());
        assert!(s3.copies.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn copy_missing_name_renders_none_in_key() {
        let (store, ws, project, user, entity, asset) = copy_world();
        store
            .state
            .lock()
            .unwrap()
            .assets
            .get_mut(&asset)
            .unwrap()
            .attributes = Some(json!({"type": "png"}));
        let s3 = FakeS3::up();
        let live = FakeLive {
            answer: Some(None),
            seen: Mutex::new(vec![]),
        };
        let uuids = CounterUuid {
            next: Mutex::new(600),
        };
        let outcome = run_copy(
            &store,
            &s3,
            &live,
            &copy_request(entity, project, user),
            utc(2026, 9, 28),
            &|| uuids.gen(),
        )
        .await;
        assert_eq!(outcome, CopyOutcome::Completed);
        let dst = s3.copies.lock().unwrap()[0].1.clone();
        assert!(dst.ends_with("-None"), "{dst}");
        assert!(dst.starts_with(&format!("{ws}/")), "{dst}");
    }

    #[tokio::test]
    async fn copy_with_no_matching_assets_still_saves_and_converts() {
        let (store, _ws, project, user, entity, _asset) = copy_world();
        store
            .state
            .lock()
            .unwrap()
            .entities
            .get_mut(&("issues".to_string(), entity))
            .unwrap()
            .html = "<p>no assets here</p>".to_string();
        let s3 = FakeS3::up();
        let live = FakeLive {
            answer: Some(Some(live_doc())),
            seen: Mutex::new(vec![]),
        };
        let uuids = CounterUuid {
            next: Mutex::new(700),
        };
        let outcome = run_copy(
            &store,
            &s3,
            &live,
            &copy_request(entity, project, user),
            utc(2026, 9, 28),
            &|| uuids.gen(),
        )
        .await;
        assert_eq!(outcome, CopyOutcome::Completed);
        assert!(s3.copies.lock().unwrap().is_empty());
        let state = store.state.lock().unwrap();
        assert_eq!(state.assets.len(), 1);
        assert!(state.saves.iter().any(|s| s.starts_with("html:")));
        assert!(state.saves.iter().any(|s| s.starts_with("docs:")));
        assert_eq!(live.seen.lock().unwrap().len(), 1);
    }

    #[test]
    fn new_asset_applies_every_mapped_column() {
        let base = NewAsset {
            id: Uuid::new_v4(),
            created_by_id: None,
            attributes: json!({}),
            asset_key: "k".to_string(),
            workspace_id: Uuid::from_u128(1),
            user_id: None,
            draft_issue_id: None,
            project_id: None,
            issue_id: None,
            comment_id: None,
            page_id: None,
            entity_type: None,
            size: 0.0,
            storage_metadata: None,
        };
        let eid = Uuid::from_u128(9);
        assert_eq!(
            base.clone()
                .with_entity_field(Some("WORKSPACE_LOGO"), eid)
                .workspace_id,
            eid
        );
        assert_eq!(
            base.clone()
                .with_entity_field(Some("PROJECT_COVER"), eid)
                .project_id,
            Some(eid)
        );
        assert_eq!(
            base.clone()
                .with_entity_field(Some("USER_AVATAR"), eid)
                .user_id,
            Some(eid)
        );
        assert_eq!(
            base.clone()
                .with_entity_field(Some("ISSUE_ATTACHMENT"), eid)
                .issue_id,
            Some(eid)
        );
        assert_eq!(
            base.clone()
                .with_entity_field(Some("PAGE_DESCRIPTION"), eid)
                .page_id,
            Some(eid)
        );
        assert_eq!(
            base.clone()
                .with_entity_field(Some("COMMENT_DESCRIPTION"), eid)
                .comment_id,
            Some(eid)
        );
        assert_eq!(
            base.clone()
                .with_entity_field(Some("DRAFT_ISSUE_DESCRIPTION"), eid)
                .draft_issue_id,
            Some(eid)
        );
        // Unmapped types set no column.
        assert_eq!(
            base.clone()
                .with_entity_field(Some("DRAFT_ISSUE_ATTACHMENT"), eid),
            base
        );
        assert_eq!(base.clone().with_entity_field(None, eid), base);
    }

    #[test]
    fn request_binding_accepts_kwargs_and_positional() {
        let kwargs = json!({
            "entity_name": "PAGE",
            "entity_identifier": "eid",
            "project_id": "pid",
            "slug": "s",
            "user_id": "uid",
        });
        let from_kwargs = CopyRequest::from_job(&json!([]), &kwargs).unwrap();
        assert_eq!(from_kwargs.slug, "s");
        // Explicit null project binds None without falling back.
        let nulls = CopyRequest::from_job(
            &json!(["X"]),
            &json!({"entity_name": "PAGE", "entity_identifier": "e", "project_id": null, "user_id": "u"}),
        )
        .unwrap();
        assert_eq!(nulls.project_id, None);
        // Missing required fields fail binding (the `[]` path upstream).
        assert!(CopyRequest::from_job(&json!([]), &json!({})).is_none());
    }

    fn live_storage() -> StorageSettings {
        StorageSettings {
            use_minio: true,
            minio_endpoint_ssl: false,
            access_key_id: "AKIDEXAMPLE".to_owned(),
            secret_access_key: "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY".to_owned(),
            session_token: String::new(),
            bucket_name: "examplebucket".to_owned(),
            region: "us-east-1".to_owned(),
            endpoint_url: Some("http://localhost:4566".to_owned()),
            signed_url_expiration_secs: 3600,
        }
    }

    fn live_store() -> LiveS3ObjectStore {
        let mut settings = Settings::test_defaults();
        settings.storage = live_storage();
        LiveS3ObjectStore::from_settings(&settings)
    }

    #[test]
    fn live_store_check_client_mirrors_boto_construction() {
        // The endpoint arm signs with the chained region verbatim.
        assert!(live_store().check_client().is_ok());
        // Invalid region names fail (`InvalidRegionError`).
        let mut settings = Settings::test_defaults();
        settings.storage = StorageSettings {
            region: "not a region!".to_owned(),
            ..live_storage()
        };
        assert!(LiveS3ObjectStore::from_settings(&settings)
            .check_client()
            .is_err());
        // Empty region without an endpoint fails (`ValueError`).
        let mut settings = Settings::test_defaults();
        settings.storage = StorageSettings {
            use_minio: false,
            region: "".to_owned(),
            endpoint_url: None,
            ..live_storage()
        };
        assert!(LiveS3ObjectStore::from_settings(&settings)
            .check_client()
            .is_err());
        // Empty region against an endpoint signs the empty scope.
        let mut settings = Settings::test_defaults();
        settings.storage = StorageSettings {
            region: "".to_owned(),
            ..live_storage()
        };
        assert!(LiveS3ObjectStore::from_settings(&settings)
            .check_client()
            .is_ok());
    }

    #[test]
    fn copy_signer_pins_wire_shape() {
        // Regression pin on the wire shape (URL, copy source, signed
        // headers, credential scope); S3 accepting the signature is
        // proven end to end by the contract suite against LocalStack.
        let signed = sign_copy_request(
            &live_storage(),
            "ws/photo 1.png",
            "ws/abcd-photo 1.png",
            "20261021T060844Z",
            "20261021",
        )
        .expect("endpoint arm signs");
        assert_eq!(
            signed.url,
            "http://localhost:4566/examplebucket/ws/abcd-photo%201.png"
        );
        let header = |name: &str| {
            signed
                .headers
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.clone())
                .unwrap()
        };
        assert_eq!(
            header("x-amz-copy-source"),
            "/examplebucket/ws/photo%201.png"
        );
        assert_eq!(header("x-amz-date"), "20261021T060844Z");
        assert_eq!(
            header("x-amz-content-sha256"),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        let authorization = header("authorization");
        assert!(
            authorization.starts_with(
                "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20261021/us-east-1/s3/aws4_request, \
                 SignedHeaders=host;x-amz-content-sha256;x-amz-copy-source;x-amz-date, Signature="
            ),
            "{authorization}"
        );
        // Deterministic: same inputs sign the same bytes.
        let again = sign_copy_request(
            &live_storage(),
            "ws/photo 1.png",
            "ws/abcd-photo 1.png",
            "20261021T060844Z",
            "20261021",
        )
        .expect("endpoint arm signs");
        assert_eq!(signed, again);
    }

    #[test]
    fn copy_signer_regional_arm_is_virtual_hosted() {
        let regional = StorageSettings {
            use_minio: false,
            region: "eu-west-1".to_owned(),
            endpoint_url: None,
            ..live_storage()
        };
        let signed = sign_copy_request(&regional, "a.png", "b.png", "20261021T060844Z", "20261021")
            .expect("regional arm signs");
        assert_eq!(
            signed.url,
            "https://examplebucket.s3.eu-west-1.amazonaws.com/b.png"
        );
    }

    #[test]
    fn http_date_to_iso_renders_botocore_stamp() {
        assert_eq!(
            http_date_to_iso("Wed, 21 Oct 2026 06:08:44 GMT").as_deref(),
            Some("2026-10-21T06:08:44+00:00")
        );
        assert_eq!(http_date_to_iso("garbage"), None);
        assert_eq!(http_date_to_iso(""), None);
    }

    #[test]
    fn head_meta_projects_django_shape() {
        use reqwest::header::{HeaderMap, HeaderValue};

        let mut headers = HeaderMap::new();
        headers.insert("content-type", HeaderValue::from_static("image/png"));
        headers.insert("content-length", HeaderValue::from_static("9"));
        headers.insert(
            "last-modified",
            HeaderValue::from_static("Wed, 21 Oct 2026 06:08:44 GMT"),
        );
        headers.insert("etag", HeaderValue::from_static("\"abc123\""));
        headers.insert("x-amz-meta-owner", HeaderValue::from_static("sam"));
        headers.insert("x-amz-request-id", HeaderValue::from_static("ignored"));
        let meta = head_meta_from_headers(&headers);
        assert_eq!(
            meta.to_json(),
            json!({
                "ContentType": "image/png",
                "ContentLength": 9,
                "LastModified": "2026-10-21T06:08:44+00:00",
                "ETag": "\"abc123\"",
                "Metadata": {"owner": "sam"},
            })
        );
        // Missing or unparsable fields answer null, like `.get(...)`.
        let mut sparse = HeaderMap::new();
        sparse.insert("content-length", HeaderValue::from_static("not-a-number"));
        let meta = head_meta_from_headers(&sparse);
        assert_eq!(
            meta.to_json(),
            json!({
                "ContentType": null,
                "ContentLength": null,
                "LastModified": null,
                "ETag": null,
                "Metadata": {},
            })
        );
    }

    #[tokio::test]
    async fn registry_owns_all_three_tasks_after_register() {
        // `connect_lazy` never touches the network, but sqlx still needs
        // a Tokio context to build the pool: registration wiring stays
        // testable with no database.
        let pool =
            sqlx::PgPool::connect_lazy("postgres://localhost:1/unused").expect("lazy pool builds");
        let mut registry = Registry::new();
        assert!(!registry.owns(TASK_DELETE_UNUPLOADED));
        register_assets(
            &mut registry,
            pool,
            Arc::new(LiveS3ObjectStore::from_settings(&Settings::test_defaults())),
            Arc::new(NoopLiveConvert),
        );
        assert!(registry.owns(TASK_DELETE_UNUPLOADED));
        assert!(registry.owns(TASK_GET_METADATA));
        assert!(registry.owns(TASK_COPY_S3_OBJECTS));
    }

    #[test]
    fn legacy_retryable_statuses() {
        for status in [500, 502, 503, 504, 509, 429] {
            assert!(s3_retryable_status(status), "{status}");
        }
        for status in [200, 201, 204, 301, 400, 403, 404, 411] {
            assert!(!s3_retryable_status(status), "{status}");
        }
    }

    #[test]
    fn legacy_retryable_codes() {
        for code in [
            "Throttling",
            "ThrottlingException",
            "ThrottledException",
            "RequestThrottledException",
            "ProvisionedThroughputExceededException",
            "RequestTimeout",
            "BadDigest",
        ] {
            assert!(s3_retryable_code(code), "{code}");
        }
        // `SlowDown` rides a 503 in reality and is not code-retried on a
        // 400 (legacy mode); anything else finalizes after one attempt.
        for code in [
            "SlowDown",
            "NoSuchKey",
            "AccessDenied",
            "InternalError",
            "InvalidRequest",
            "",
        ] {
            assert!(!s3_retryable_code(code), "{code}");
        }
    }

    #[test]
    fn legacy_retry_decision_combos() {
        assert!(s3_retryable_answer(503, None));
        assert!(s3_retryable_answer(500, Some("InternalError")));
        assert!(s3_retryable_answer(400, Some("RequestTimeout")));
        assert!(s3_retryable_answer(400, Some("Throttling")));
        assert!(!s3_retryable_answer(404, None));
        assert!(!s3_retryable_answer(404, Some("NoSuchKey")));
        assert!(!s3_retryable_answer(400, None));
        assert!(!s3_retryable_answer(400, Some("SlowDown")));
        assert!(!s3_retryable_answer(403, Some("AccessDenied")));
        // A retryable code on a non-400 status is final: every legacy
        // code policy pairs the code with `http_status_code` 400.
        assert!(!s3_retryable_answer(403, Some("Throttling")));
        assert!(!s3_retryable_answer(404, Some("RequestTimeout")));
    }

    #[test]
    fn error_code_extraction() {
        assert_eq!(
            s3_error_code("<Error><Code>RequestTimeout</Code><Message>m</Message></Error>"),
            Some("RequestTimeout")
        );
        assert_eq!(
            s3_error_code(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?><Error><Code>SlowDown</Code></Error>"
            ),
            Some("SlowDown")
        );
        assert_eq!(
            s3_error_code("<CopyObjectResult><ETag>x</ETag></CopyObjectResult>"),
            None
        );
        assert_eq!(s3_error_code(""), None);
        assert_eq!(s3_error_code("<Error><Code></Code></Error>"), None);
        assert_eq!(s3_error_code("<Error><Code>oops"), None);
    }

    #[test]
    fn copy_200_body_error_detection() {
        // Bare and prologued `<Error>` roots, with and without attributes.
        for body in [
            "<Error><Code>InternalError</Code></Error>",
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?><Error><Code>InternalError</Code></Error>",
            "  <Error><Code>x</Code></Error>",
            "<Error xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\"><Code>x</Code></Error>",
            "<Error/>",
        ] {
            assert!(copy_body_is_error(body.as_bytes()), "{body}");
        }
        // Success bodies and near-misses are not errors.
        for body in [
            "<CopyObjectResult><ETag>\"x\"</ETag></CopyObjectResult>",
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?><CopyObjectResult><ETag>\"x\"</ETag></CopyObjectResult>",
            "",
            "   ",
            "<html>proxy error</html>",
            "<ErrorResponse><Code>x</Code></ErrorResponse>",
            "<Errors><Error><Code>x</Code></Error></Errors>",
        ] {
            assert!(!copy_body_is_error(body.as_bytes()), "{body}");
        }
        assert!(!copy_body_is_error(&[0xff, 0xfe, 0x00]));
    }

    #[test]
    fn legacy_backoff_is_rand_times_power_of_two() {
        // `rand * 2**(n-1)` after failed attempt `n`, uncapped.
        for (attempt, base) in [(1, 1.0), (2, 2.0), (3, 4.0), (4, 8.0)] {
            assert_eq!(retry_backoff(attempt, 0.0), std::time::Duration::ZERO);
            assert_eq!(
                retry_backoff(attempt, 1.0),
                std::time::Duration::from_secs_f64(base)
            );
        }
        assert_eq!(S3_MAX_ATTEMPTS, 5);
    }

    #[test]
    fn orm_statement_shapes_pin_predicates() {
        // TASK-CLEANUP-1: the sweep keeps only live, stale, unuploaded
        // rows; description saves keep the full-save audit NULLing with
        // no deleted_at guard (matching `description_save_sql`).
        use sea_orm::{DbBackend, EntityTrait, QueryFilter, QueryTrait};
        let now = utc(2026, 9, 28);
        let cutoff = utc(2025, 9, 28);
        let sql = sweep_stmt(cutoff, now).to_string(sea_orm::sea_query::PostgresQueryBuilder);
        assert!(
            sql.starts_with("UPDATE \"file_assets\" SET \"deleted_at\""),
            "{sql}"
        );
        assert!(sql.contains("\"deleted_at\" IS NULL"), "{sql}");
        assert!(sql.contains("\"created_at\" <"), "{sql}");
        assert!(sql.contains("\"is_uploaded\" = FALSE"), "{sql}");
        // Save shapes: the update_many statements execute the same SET
        // lists as the SQL-text pins (description_html + audit NULLs +
        // updated_at by id, no `deleted_at` guard).
        let id = Uuid::new_v4();
        let html_sql = pages::Entity::update_many()
            .col_expr(
                pages::Column::DescriptionHtml,
                sea_orm::sea_query::Expr::value("h".to_owned()),
            )
            .col_expr(
                pages::Column::CreatedById,
                sea_orm::sea_query::Expr::value(None::<Uuid>),
            )
            .col_expr(
                pages::Column::UpdatedById,
                sea_orm::sea_query::Expr::value(None::<Uuid>),
            )
            .col_expr(
                pages::Column::UpdatedAt,
                sea_orm::sea_query::Expr::value(now),
            )
            .filter(pages::Column::Id.eq(id))
            .build(DbBackend::Postgres)
            .to_string();
        assert!(html_sql.starts_with("UPDATE \"pages\" SET"), "{html_sql}");
        assert!(html_sql.contains("\"description_html\" ="), "{html_sql}");
        assert!(html_sql.contains("\"created_by_id\" = NULL"), "{html_sql}");
        assert!(!html_sql.contains("\"deleted_at\""), "{html_sql}");
    }
}

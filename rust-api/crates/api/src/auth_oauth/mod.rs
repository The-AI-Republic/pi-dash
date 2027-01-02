//! D-17 authentication guards (api layer, stage 5).
//!
//! Ports the guard units of
//! `apps/api/pi_dash/authentication/views/cli/device.py` (flow constants,
//! `DeviceCodeStartThrottle`, `_verification_uri`, the six endpoint gate
//! triples) and the auth shape of the sixteen OAuth views
//! (`authentication/views/app+space/{google,github,gitlab,gitea}.py`).
//!
//! * [`guards`] — constants, throttle spec, URI builder, device matrix,
//!   OAuth view shape (PIDASHCONV-331, AUTHOAUTH-F9).
//! * [`login`] — shared `django.contrib.auth.login()` session semantics
//!   for the four providers (PIDASHCONV-1357).
//! * [`device_flow`] — device start / approve / token-poll handlers +
//!   route registration (PIDASHCONV-342, AUTHOAUTH-F12).
//! * [`device_session`] — workspaces list, machine-token exchange, revoke
//!   handlers + routes (PIDASHCONV-343, AUTHOAUTH-F12).
//! * [`oauth_gitea`] — Gitea app + space initiate/callback handlers +
//!   routes (PIDASHCONV-341, AUTHOAUTH-F10/F11).
//! * [`oauth_github`] — GitHub app + space initiate/callback handlers +
//!   routes (PIDASHCONV-336, AUTHOAUTH-F10/F11 github rows).
//! * [`oauth_gitlab`] — GitLab app + space initiate/callback handlers +
//!   routes (PIDASHCONV-339, AUTHOAUTH-F10/F11).
//! * [`oauth_google`] — Google app + space initiate/callback handlers +
//!   routes (PIDASHCONV-335, AUTHOAUTH-F10/F11).
//!
//! Each provider mounts its own router under the Auth group arm.
//!
//! [`routes`] merges both ported device families; merges keep both sides.
//! Provider families expose their own sub-routers, mounted on the Auth
//! group arm in `overlay.rs` (PIDASHCONV-341 precedent).
//!
//! # Wiring note
//!
//! The crate root declares `pub mod auth_oauth;` (one-line wiring in the
//! port PR, following the PIDASHCONV-284 precedent).

pub mod device_flow;
pub mod device_session;
pub mod guards;
pub mod handoff;
pub mod login;
pub mod oauth_gitea;
pub mod oauth_github;
pub mod oauth_gitlab;
pub mod oauth_google;

use opendash_db::entity::file_assets;
use opendash_services::domain::identity;

pub use guards::{
    device_endpoint_guard, device_start_cache_key, device_start_throttle_rate,
    initiate_session_keys, verification_uri, DeviceEndpointGuard, OauthProvider,
    DEVICE_CODE_MIN_POLL_GAP_SECS, DEVICE_CODE_POLL_INTERVAL_SECS, DEVICE_CODE_START_MAX_RETRIES,
    DEVICE_CODE_TTL_SECS, DEVICE_ENDPOINT_GUARDS, DEVICE_START_THROTTLE_RATE_STR,
    DEVICE_START_THROTTLE_SCOPE, OAUTH_APP_INITIATE_SESSION_KEYS, OAUTH_CALLBACK_SESSION_KEYS,
    OAUTH_SPACE_GITEA_INITIATE_SESSION_KEYS, OAUTH_SPACE_INITIATE_SESSION_KEYS, OAUTH_VIEW_BASE,
    OAUTH_VIEW_METHOD,
};

/// Bounded S3 client for the avatar flow (`PIDASHCONV-1728`).
///
/// `S3Storage` via boto3 carries botocore's defaults — 60s connect and 60s
/// read, plus retries — and the avatar adapters swallow any failure to the
/// provider-URL fallback (`adapter/base.py:198-215,236-254`). `Client::new()`
/// has no connect/read timeout, so a stalled S3/MinIO (including a hung
/// stalled MinIO endpoint) hangs the OAuth
/// callback forever. This helper mirrors `build_s3_client` in
/// `crates/jobs/src/tasks_cleanup/expiry.rs:205-210` (PIDASHCONV-1291): the
/// same 60s/60s pair bounds PUT/HEAD/DELETE while the provider image
/// download keeps its tighter 10s per-request timeout. Construction never
/// fails in practice (no custom TLS config); on the unreachable build error
/// we fall back to `Client::new()` rather than panic — the call then hangs
/// instead of 500ing, which the fallback contract treats as a failure.
pub(crate) fn avatar_s3_client() -> reqwest::Client {
    reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(60))
        .read_timeout(std::time::Duration::from_secs(60))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new())
}

/// Routes for the ported device families (PIDASHCONV-342 + PIDASHCONV-343).
pub fn routes() -> axum::Router<crate::state::AppState> {
    device_flow::routes()
        .merge(device_session::routes())
        .merge(handoff::routes())
}

/// Shared `delete_old_avatar` row write (`adapter/base.py:244-248`,
/// PIDASHCONV-1321): soft-delete the asset the way
/// `SoftDeleteModel.delete(soft=True)` does (`db/mixins.py:72-78` —
/// `deleted_at` stamp through a full `save()`, so `updated_at` moves and,
/// with the anonymous callback user, both audit columns NULL), enqueue
/// `soft_delete_related_objects("db", "fileasset", pk, using=None)`
/// best-effort (the intake-handler precedent), then clear the user's FK +
/// avatar string. Django order (asset delete — stamp AND enqueue — before
/// the user save) is safe here because the row write is an UPDATE, not a
/// DELETE: no deferred FK can fire. A failed asset write returns with the
/// user untouched (Django's `except` around the whole body).
pub(crate) async fn soft_delete_avatar_asset(
    pool: &sqlx::PgPool,
    user_id: uuid::Uuid,
    asset_id: uuid::Uuid,
    now: chrono::DateTime<chrono::Utc>,
) {
    use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
    let db = opendash_db::pool::sea_orm_connection(pool);
    if file_assets::Entity::update_many()
        .col_expr(
            file_assets::Column::DeletedAt,
            sea_orm::sea_query::Expr::value(now),
        )
        .col_expr(
            file_assets::Column::UpdatedAt,
            sea_orm::sea_query::Expr::value(now),
        )
        .col_expr(
            file_assets::Column::CreatedById,
            sea_orm::sea_query::Expr::value(Option::<uuid::Uuid>::None),
        )
        .col_expr(
            file_assets::Column::UpdatedById,
            sea_orm::sea_query::Expr::value(Option::<uuid::Uuid>::None),
        )
        .filter(file_assets::Column::Id.eq(asset_id))
        .exec(&db)
        .await
        .is_err()
    {
        return;
    }
    let mut kwargs = serde_json::Map::new();
    kwargs.insert("using".to_owned(), serde_json::Value::Null);
    let message = opendash_jobs::TaskMessage::new(
        opendash_jobs::tasks_cleanup::deletion::SOFT_DELETE_TASK,
        vec![
            serde_json::Value::String("db".to_owned()),
            serde_json::Value::String("fileasset".to_owned()),
            serde_json::Value::String(asset_id.to_string()),
        ],
        kwargs,
    );
    let job = opendash_jobs::queue::NewJob::new(
        message.task.clone(),
        serde_json::Value::Array(message.args.clone()),
        serde_json::Value::Object(message.kwargs.clone()),
    );
    if let Err(error) = opendash_jobs::queue::enqueue(pool, &job).await {
        tracing::warn!(%error, task = message.task.as_str(), "avatar soft-delete enqueue failed; response stands");
    }
    let _ = identity::clear_avatar(&opendash_db::pool::sea_orm_connection(pool), user_id).await;
}

/// Shared `download_and_upload_avatar` (`adapter/base.py:139-218`,
/// PIDASHCONV-1323): provider download (10s timeout, `Content-Length`
/// pre-check, exact-match content-type allowlist, streaming size guard),
/// SigV4 PUT through the shared signer, HEAD metadata, `FileAsset` row.
/// ANY failure returns `None` so the caller falls back to the provider URL
/// (`except Exception: log_exception; return None`). `provider` names the
/// `attributes["name"]` (`{provider}-avatar.{extension}`); `max_bytes` is
/// `settings.DATA_UPLOAD_MAX_MEMORY_SIZE` (`FILE_SIZE_LIMIT`, default
/// `5242880`). `storage` / `scheme` / `host` mirror the
/// `S3Storage(request, is_server=True)` server-side call the avatar flow
/// makes (`base.py:187`): MinIO mode signs the internal endpoint. The google callback keeps its own
/// older copy; gitea, github and gitlab share this one.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn download_and_upload_avatar(
    client: &reqwest::Client,
    pool: &sqlx::PgPool,
    storage: &opendash_db::config::StorageSettings,
    scheme: &str,
    host: &str,
    provider: &str,
    avatar_url: &str,
    user_id: uuid::Uuid,
    max_bytes: u64,
    now: chrono::DateTime<chrono::Utc>,
) -> Option<uuid::Uuid> {
    // Server-to-server (`is_server=True`): MinIO's internal endpoint, not
    // the browser-facing Host, which the server may not reach.
    let server = opendash_storage::server_side_storage(storage, scheme, host);
    let (storage, scheme, host) = (
        &server.storage,
        server.scheme.as_str(),
        server.host.as_str(),
    );
    if avatar_url.is_empty() {
        return None;
    }
    // `get_avatar_download_headers` (`base.py:122-123`): empty for the
    // base adapter — no provider overrides it.
    let response = match client
        .get(avatar_url)
        .timeout(std::time::Duration::from_secs(10))
        .send()
        .await
    {
        Ok(response) => response,
        Err(error) => {
            tracing::warn!(%error, "avatar download failed; falling back to provider URL");
            return None;
        }
    };
    let mut response = match response.error_for_status() {
        Ok(response) => response,
        Err(error) => {
            tracing::warn!(%error, "avatar download status failed; falling back to provider URL");
            return None;
        }
    };
    let headers = response.headers().clone();
    // `if content_length and int(content_length) > max_size: return None`
    // (`base.py:155-158`): a missing (or empty) header imposes no limit;
    // an unparseable one raises in Python, i.e. the same `None` outcome. A
    // present-but-undecodable value never parses either — requests would
    // hand Python a raw string that `int()` rejects.
    match headers
        .get(reqwest::header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
    {
        None if headers.contains_key(reqwest::header::CONTENT_LENGTH) => {
            tracing::warn!("avatar undecodable length; falling back to provider URL");
            return None;
        }
        None | Some("") => {}
        Some(raw) => match raw.parse::<i64>() {
            Ok(length)
                if opendash_storage::content_length_allowed(Some(length), max_bytes as i64) => {}
            _ => {
                tracing::warn!(
                    "avatar over size limit or bad length; falling back to provider URL"
                );
                return None;
            }
        },
    }
    // Raw header value, defaulting exactly like Python (`base.py:160`);
    // the exact-match allowlist (and its bug) lives in the shared helper.
    // A present-but-undecodable value misses the allowlist, like Python's
    // raw-string lookup miss — only a truly missing header defaults.
    let content_type = match headers
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
    {
        Some(value) => value.to_owned(),
        None if headers.contains_key(reqwest::header::CONTENT_TYPE) => {
            tracing::warn!("avatar undecodable content type; falling back to provider URL");
            return None;
        }
        None => "image/jpeg".to_owned(),
    };
    let extension = match opendash_storage::avatar_extension(Some(&content_type)) {
        Some(extension) => extension,
        None => {
            tracing::warn!("avatar content type not allowed; falling back to provider URL");
            return None;
        }
    };
    let mut content = Vec::new();
    loop {
        let chunk = match response.chunk().await {
            Ok(Some(chunk)) => chunk,
            Ok(None) => break,
            Err(error) => {
                tracing::warn!(%error, "avatar stream failed; falling back to provider URL");
                return None;
            }
        };
        if !opendash_storage::chunk_fits(content.len() as u64, chunk.len() as u64, max_bytes) {
            tracing::warn!("avatar over size limit; falling back to provider URL");
            return None;
        }
        content.extend_from_slice(&chunk);
    }
    let file_size = content.len() as i64;
    // `f"{uuid4hex}-user-avatar.{extension}"` (`base.py:188`): the S3 key
    // and, verbatim, the `asset` column (`objects.create` stores the raw
    // string — `upload_to` never applies).
    let filename =
        opendash_storage::avatar_object_key(&uuid::Uuid::new_v4().simple().to_string(), extension);
    // Per-request credential resolution (NEWPIDASH-204): role creds rotate
    // hourly, so resolve here and sign with the resolved token. Static
    // keys (including MinIO placeholders) resolve without I/O.
    let resolved_storage = match opendash_storage::resolve_storage_credentials(storage).await {
        Ok(creds) => {
            let mut s = storage.clone();
            s.access_key_id = creds.access_key.clone();
            s.secret_access_key = creds.secret_key.clone();
            s.session_token = creds.session_token.clone();
            s
        }
        Err(error) => {
            tracing::warn!(%error, "avatar storage misconfigured; falling back to provider URL");
            return None;
        }
    };
    let amz_date = now.format("%Y%m%dT%H%M%SZ").to_string();
    let date_stamp = now.format("%Y%m%d").to_string();
    let Ok(signed) = opendash_storage::sign_put(
        &resolved_storage,
        scheme,
        host,
        &filename,
        &content_type,
        &content,
        &amz_date,
        &date_stamp,
    ) else {
        tracing::warn!("avatar storage endpoint invalid; falling back to provider URL");
        return None;
    };
    let security_token = signed.security_token.clone();
    let mut put_req = client
        .put(signed.url)
        .header("Authorization", signed.authorization)
        .header("x-amz-date", signed.amz_date)
        .header("x-amz-content-sha256", signed.content_sha256)
        .header(reqwest::header::CONTENT_TYPE, content_type.clone());
    if let Some(token) = &security_token {
        put_req = put_req.header("x-amz-security-token", token);
    }
    let put = match put_req.body(content).send().await {
        Ok(put) => put,
        Err(error) => {
            tracing::warn!(%error, "avatar S3 PUT failed; falling back to provider URL");
            return None;
        }
    };
    if !put.status().is_success() {
        tracing::warn!(status = %put.status(), "avatar S3 PUT rejected; falling back to provider URL");
        return None;
    }
    // `get_object_metadata` (`storage.py:156-174`): HEAD the stored key; a
    // HEAD failure records `None` (NULL metadata) while the row is still
    // created.
    let metadata = head_storage_metadata(client, storage, scheme, host, &filename, &now).await;
    let asset_id = uuid::Uuid::new_v4();
    if insert_avatar_file_asset(
        pool,
        asset_id,
        &filename,
        provider,
        extension,
        &content_type,
        file_size,
        user_id,
        metadata,
        now,
    )
    .await
    .is_err()
    {
        tracing::warn!("avatar FileAsset insert failed; falling back to provider URL");
        return None;
    }
    Some(asset_id)
}

/// Shared `S3Storage.get_object_metadata` (`storage.py:156-174`) executed
/// over a shared-signed HEAD: the response headers projected through the
/// shared mapper (`LastModified` HTTP-date → ISO-8601, `Metadata` the
/// `x-amz-meta-*` map — `{}` for avatar uploads). `None` on any failure,
/// exactly Python's logged-and-`None` contract.
pub(crate) async fn head_storage_metadata(
    client: &reqwest::Client,
    storage: &opendash_db::config::StorageSettings,
    scheme: &str,
    host: &str,
    object_key: &str,
    now: &chrono::DateTime<chrono::Utc>,
) -> Option<serde_json::Value> {
    // Server-to-server (`is_server=True`): MinIO's internal endpoint, not
    // the browser-facing Host, which the server may not reach.
    let server = opendash_storage::server_side_storage(storage, scheme, host);
    let (storage, scheme, host) = (
        &server.storage,
        server.scheme.as_str(),
        server.host.as_str(),
    );
    let resolved = opendash_storage::resolve_storage_credentials(storage)
        .await
        .ok()?;
    let mut resolved_storage = storage.clone();
    resolved_storage.access_key_id = resolved.access_key.clone();
    resolved_storage.secret_access_key = resolved.secret_key.clone();
    resolved_storage.session_token = resolved.session_token.clone();
    let amz_date = now.format("%Y%m%dT%H%M%SZ").to_string();
    let date_stamp = now.format("%Y%m%d").to_string();
    let Ok(signed) = opendash_storage::sign_head(
        &resolved_storage,
        scheme,
        host,
        object_key,
        &amz_date,
        &date_stamp,
    ) else {
        return None;
    };
    let security_token = signed.security_token.clone();
    let mut head_req = client
        .head(signed.url)
        .header("Authorization", signed.authorization)
        .header("x-amz-date", signed.amz_date)
        .header("x-amz-content-sha256", signed.content_sha256);
    if let Some(token) = &security_token {
        head_req = head_req.header("x-amz-security-token", token);
    }
    let head = head_req.send().await.ok()?;
    if !head.status().is_success() {
        return None;
    }
    let headers = head.headers();
    let header_str = |name: &str| {
        headers
            .get(name)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned)
    };
    let content_length = headers
        .get(reqwest::header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<i64>().ok());
    let last_modified = header_str("last-modified")
        .and_then(|value| chrono::DateTime::parse_from_rfc2822(&value).ok())
        .map(|dt| dt.to_rfc3339());
    Some(opendash_storage::head_to_storage_metadata(
        header_str("content-type").as_deref(),
        content_length,
        last_modified.as_deref(),
        header_str("etag").as_deref(),
        None,
    ))
}

/// Shared new `FileAsset` row (`base.py:197-206`):
/// `attributes={name, type, size}` (`{provider}-avatar.{extension}`),
/// `asset` the bare filename, `user` set (both audit columns NULL —
/// anonymous callback, PIDASHCONV-1730), entity
/// `USER_AVATAR`, uploaded flag, S3 head metadata (`None` → NULL when the
/// HEAD failed, like boto3's `None`). Every other column rides its Django
/// default (the reviewed column list mirrors the D-17 google port of the
/// same table).
#[allow(clippy::too_many_arguments)]
pub(crate) async fn insert_avatar_file_asset(
    pool: &sqlx::PgPool,
    id: uuid::Uuid,
    stored_key: &str,
    provider: &str,
    extension: &str,
    content_type: &str,
    file_size: i64,
    user_id: uuid::Uuid,
    storage_metadata: Option<serde_json::Value>,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<(), sqlx::Error> {
    use sea_orm::{ActiveModelTrait, Set};
    let attributes =
        opendash_storage::avatar_attributes(provider, extension, content_type, file_size);
    let now_tz = sea_orm::prelude::DateTimeWithTimeZone::from(now);
    let db = opendash_db::pool::sea_orm_connection(pool);
    file_assets::ActiveModel {
        id: Set(id),
        created_at: Set(now_tz),
        updated_at: Set(now_tz),
        attributes: Set(attributes),
        asset: Set(stored_key.to_owned()),
        // Django's BaseModel.save overwrites created_by with NULL on the
        // anonymous OAuth callback (login() runs after sign-up), so both
        // audit columns are NULL — same as soft_delete_avatar_asset.
        created_by_id: Set(None),
        updated_by_id: Set(None),
        workspace_id: Set(None),
        is_deleted: Set(false),
        deleted_at: Set(None),
        is_archived: Set(false),
        comment_id: Set(None),
        entity_type: Set(Some("USER_AVATAR".to_owned())),
        external_id: Set(None),
        external_source: Set(None),
        is_uploaded: Set(true),
        issue_id: Set(None),
        page_id: Set(None),
        project_id: Set(None),
        size: Set(file_size as f64),
        storage_metadata: Set(storage_metadata),
        user_id: Set(Some(user_id)),
        draft_issue_id: Set(None),
        entity_identifier: Set(None),
    }
    .insert(&db)
    .await
    .map_err(opendash_db::orm_tx::into_sqlx)?;
    Ok(())
}

/// Shared `delete_old_avatar` (`adapter/base.py:236-254`): when the user
/// carries a live avatar asset, delete the S3 object, soft-delete the row
/// and clear both columns. `FileAsset.DoesNotExist` (no row, or a
/// soft-deleted one — the manager filters `deleted_at IS NULL`) passes
/// silently; any other failure is logged and the flow continues
/// (`except Exception: log_exception; return`) — so this returns `()`
/// always and never fails the pipeline.
///
/// Row-delete policy mirrors `delete_files` exactly: the S3 multi-delete
/// is idempotent and its `ClientError` collapses to `False`, after which
/// Python still deletes the row — so any *answered* HTTP response (even
/// an error status) soft-deletes the row + clears the FK. Only a
/// *transport* failure (Python's non-`ClientError` raise, e.g. connection
/// loss) or a misconfigured backend (Python fails lazily on first use)
/// keeps the old avatar intact. The row write is a soft delete, never a
/// hard `DELETE`: the user's FK still points at the row, so a hard
/// delete would die on the deferred FK in autocommit (PIDASHCONV-1321).
#[allow(clippy::too_many_arguments)]
pub(crate) async fn delete_old_avatar(
    client: &reqwest::Client,
    pool: &sqlx::PgPool,
    storage: &opendash_db::config::StorageSettings,
    scheme: &str,
    host: &str,
    user_id: uuid::Uuid,
    avatar_asset_id: Option<uuid::Uuid>,
    now: chrono::DateTime<chrono::Utc>,
) {
    // Server-to-server (`is_server=True`): MinIO's internal endpoint, not
    // the browser-facing Host, which the server may not reach.
    let server = opendash_storage::server_side_storage(storage, scheme, host);
    let (storage, scheme, host) = (
        &server.storage,
        server.scheme.as_str(),
        server.host.as_str(),
    );
    use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QuerySelect};
    let Some(asset_id) = avatar_asset_id else {
        return;
    };
    let db = opendash_db::pool::sea_orm_connection(pool);
    let row: Option<String> = match file_assets::Entity::find_by_id(asset_id)
        .filter(file_assets::Column::DeletedAt.is_null())
        .select_only()
        .column(file_assets::Column::Asset)
        .into_tuple()
        .one(&db)
        .await
        .map_err(opendash_db::orm_tx::into_sqlx)
    {
        Ok(row) => row,
        Err(error) => {
            tracing::warn!(%error, "delete_old_avatar lookup failed");
            return;
        }
    };
    let Some(key) = row else {
        return;
    };
    let resolved_storage = match opendash_storage::resolve_storage_credentials(storage).await {
        Ok(creds) => {
            let mut s = storage.clone();
            s.access_key_id = creds.access_key.clone();
            s.secret_access_key = creds.secret_key.clone();
            s.session_token = creds.session_token.clone();
            s
        }
        Err(error) => {
            tracing::warn!(%error, "delete_old_avatar storage misconfigured; keeping old avatar");
            return;
        }
    };
    let amz_date = now.format("%Y%m%dT%H%M%SZ").to_string();
    let date_stamp = now.format("%Y%m%d").to_string();
    let Ok(signed) = opendash_storage::sign_delete(
        &resolved_storage,
        scheme,
        host,
        &key,
        &amz_date,
        &date_stamp,
    ) else {
        tracing::warn!("delete_old_avatar storage endpoint invalid; keeping old avatar");
        return;
    };
    let security_token = signed.security_token.clone();
    let mut delete_req = client
        .delete(signed.url)
        .header("Authorization", signed.authorization)
        .header("x-amz-date", signed.amz_date)
        .header("x-amz-content-sha256", signed.content_sha256);
    if let Some(token) = &security_token {
        delete_req = delete_req.header("x-amz-security-token", token);
    }
    match delete_req.send().await {
        Ok(_) => {}
        Err(error) => {
            tracing::warn!(%error, "delete_old_avatar S3 delete failed; keeping old avatar");
            return;
        }
    }
    soft_delete_avatar_asset(pool, user_id, asset_id, now).await;
}

#[cfg(test)]
mod tests {
    use super::avatar_s3_client;

    /// The avatar S3 client must be bounded like botocore (60s/60s,
    /// PIDASHCONV-1728): construction is infallible and the client is
    /// usable for S3 without hanging forever on a stalled store. This
    /// pins the helper's existence; the contract suite's static test
    /// pins the exact timeout values and wiring (a unit test cannot read
    /// `reqwest`'s private timeout fields).
    #[test]
    fn avatar_s3_client_is_constructible() {
        let _client = avatar_s3_client();
    }

    /// One-shot S3 stand-in: accepts a single connection (waiting at most
    /// 5s for it), answers 200 and returns the request line it read. The
    /// thread ends after that one request, so joining it is bounded.
    fn head_stub() -> (String, std::thread::JoinHandle<Option<String>>) {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind s3 stub");
        let port = listener.local_addr().expect("stub addr").port();
        listener.set_nonblocking(true).expect("nonblocking stub");
        let handle = std::thread::spawn(move || {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            let mut socket = loop {
                match listener.accept() {
                    Ok((socket, _)) => break socket,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        if std::time::Instant::now() >= deadline {
                            return None;
                        }
                        std::thread::sleep(std::time::Duration::from_millis(10));
                    }
                    Err(_) => return None,
                }
            };
            let _ = socket.set_nonblocking(false);
            let _ = socket.set_read_timeout(Some(std::time::Duration::from_secs(5)));
            let mut buf = [0u8; 4096];
            let read = socket.read(&mut buf).unwrap_or(0);
            let _ = socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            let request = String::from_utf8_lossy(&buf[..read]).into_owned();
            request.lines().next().map(str::to_owned)
        });
        (format!("http://127.0.0.1:{port}"), handle)
    }

    /// `S3Storage(request, is_server=True)` in MinIO mode: the HEAD goes to
    /// the internal endpoint (not the browser-facing Host, unreachable
    /// here) and is signed with the local-MinIO placeholder keys.
    #[tokio::test]
    async fn server_side_head_uses_internal_minio_endpoint_and_placeholder_keys() {
        // The endpoint's path (`/s3`, a gateway prefix) is kept.
        let (endpoint, stub) = head_stub();
        let storage = opendash_db::config::StorageSettings {
            use_minio: true,
            minio_endpoint_ssl: false,
            access_key_id: opendash_storage::PLACEHOLDER_ACCESS_KEY.to_owned(),
            secret_access_key: opendash_storage::PLACEHOLDER_SECRET_KEY.to_owned(),
            session_token: String::new(),
            bucket_name: "uploads".to_owned(),
            region: "us-east-1".to_owned(),
            endpoint_url: Some(format!("{endpoint}/s3")),
            signed_url_expiration_secs: 3600,
        };
        let metadata = super::head_storage_metadata(
            &reqwest::Client::new(),
            &storage,
            "http",
            "localhost:1",
            "k-user-avatar.png",
            &chrono::Utc::now(),
        )
        .await;
        assert!(metadata.is_some(), "HEAD did not succeed");
        let request_line = stub.join().expect("stub thread");
        assert_eq!(
            request_line.as_deref(),
            Some("HEAD /s3/uploads/k-user-avatar.png HTTP/1.1")
        );
    }
}

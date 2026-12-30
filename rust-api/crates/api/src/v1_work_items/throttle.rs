//! Per-token API throttle for the v1 work-item routes Rust serves itself
//! (PDASHOSS01-405: the `tree/` route).
//!
//! Ports `BaseAPIView.get_throttles` (`apps/api/pi_dash/api/views/base.py:118-131`)
//! with its two classes (`apps/api/pi_dash/api/rate_limit.py`):
//!
//! * the `X-Api-Key` names a live service token (`APIToken.objects.filter(
//!   token=..., is_service=True)`, so `deleted_at IS NULL`) →
//!   `ServiceTokenRateThrottle`, scope `service_token`, `300/minute`;
//! * otherwise → `ApiKeyRateThrottle`, scope `api_key`, `120/minute` or the
//!   `API_KEY_RATE_LIMIT` override (read once, like the class attribute).
//!
//! Both key the history on the raw token (`get_cache_key`: `"<scope>:<key>"`)
//! and run DRF's sliding window. Denial raises `Throttled`, which
//! `auth_exception_handler` rewrites to 429 + the 5900 dict, keeping DRF's
//! `Retry-After`. An allowed request sets `X-RateLimit-Remaining`
//! (`max(0, quota - history length)`) and `X-RateLimit-Reset`
//! (`int(now + duration)`), which `finalize_response` copies onto whatever
//! response the view then returns (a 400 or 404 included).
//!
//! Order: DRF `initial()` runs the throttle after authentication and the
//! permission gate, before the timezone and the view body.
//!
//! Cache: Django's own entry, so a token has one quota whichever server
//! answers. `django_redis` stores DRF's `"<scope>:<key>"` under
//! `":1:<scope>:<key>"` (default `KEY_PREFIX` "" and `VERSION` 1) as a
//! pickled `list` of `float` timestamps, newest first; this module reads
//! and writes exactly that ([`decode_pickled_history`] /
//! [`encode_pickled_history`], protocol 4 like Python's
//! `pickle.DEFAULT_PROTOCOL`). A missing client fails open with no headers.
//! A failed read or a value this codec cannot decode also fails open with
//! no headers, and the entry is left as it is: overwriting it with a
//! one-item history would reset Django's quota for the token on both
//! servers (PDASHOSS01-454). A failed re-cache fails open with headers (the
//! merged assistant/prompting precedent). The key holds the raw token, as
//! in Django, so it is never logged.

use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::http::{HeaderMap, HeaderValue};
use axum::response::Response;
use opendash_db::entity::api_tokens;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QuerySelect};
use sqlx::PgPool;

use crate::state::AppState;
use opendash_services::auth_session::guards::{allow_request, parse_rate, throttle_wait};

/// `ApiKeyRateThrottle.scope` (`rate_limit.py:21`).
pub const API_KEY_SCOPE: &str = "api_key";
/// `ServiceTokenRateThrottle.scope` (`rate_limit.py:62`).
pub const SERVICE_TOKEN_SCOPE: &str = "service_token";
/// `DEFAULT_API_KEY_RATE_LIMIT` (`rate_limit.py:12`).
pub const DEFAULT_API_KEY_RATE: &str = "120/minute";
/// `ServiceTokenRateThrottle.rate` (`rate_limit.py:63`).
pub const SERVICE_TOKEN_RATE: &str = "300/minute";
/// `get_api_key_rate_limit` env override (`rate_limit.py:17`).
pub const API_KEY_RATE_LIMIT_ENV: &str = "API_KEY_RATE_LIMIT";
/// Header the allowed request reports its remaining quota in.
pub const REMAINING_HEADER: &str = "X-RateLimit-Remaining";
/// Header the allowed request reports the window reset in.
pub const RESET_HEADER: &str = "X-RateLimit-Reset";

/// The throttle class `get_throttles` picks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThrottleClass {
    ApiKey,
    ServiceToken,
}

/// `(scope, requests, window_secs)` for a class. An unparsable
/// `API_KEY_RATE_LIMIT` keeps the default rather than unthrottling.
pub fn quota(class: ThrottleClass, api_key_rate: Option<&str>) -> (&'static str, u32, u64) {
    match class {
        ThrottleClass::ServiceToken => {
            let (n, secs) = parse_rate(Some(SERVICE_TOKEN_RATE)).expect("static rate parses");
            (SERVICE_TOKEN_SCOPE, n, secs)
        }
        ThrottleClass::ApiKey => {
            let (n, secs) = parse_rate(api_key_rate)
                .or_else(|| parse_rate(Some(DEFAULT_API_KEY_RATE)))
                .expect("static rate parses");
            (API_KEY_SCOPE, n, secs)
        }
    }
}

/// `get_cache_key` (`rate_limit.py:24-31,65-72`) as `django_redis` stores
/// it: `make_key` prefixes `"<KEY_PREFIX>:<VERSION>:"`, i.e. `":1:"`.
pub fn cache_key(scope: &str, api_key: &str) -> String {
    format!(":1:{scope}:{api_key}")
}

const PICKLE_PROTO: u8 = 0x80;
const PICKLE_FRAME: u8 = 0x95;
const PICKLE_EMPTY_LIST: u8 = b']';
const PICKLE_MEMOIZE: u8 = 0x94;
const PICKLE_BINPUT: u8 = b'q';
const PICKLE_LONG_BINPUT: u8 = b'r';
const PICKLE_MARK: u8 = b'(';
const PICKLE_BINFLOAT: u8 = b'G';
const PICKLE_BININT: u8 = b'J';
const PICKLE_BININT1: u8 = b'K';
const PICKLE_BININT2: u8 = b'M';
const PICKLE_APPEND: u8 = b'a';
const PICKLE_APPENDS: u8 = b'e';
const PICKLE_STOP: u8 = b'.';
/// `pickle._Pickler._BATCHSIZE`: items per `MARK ... APPENDS` run.
const PICKLE_BATCH: usize = 1000;
/// `pickle._FRAME_SIZE_MIN`: smaller payloads are written unframed.
const PICKLE_FRAME_MIN: usize = 4;

/// `pickle.dumps(history, protocol=4)` for a list of floats: the bytes
/// `django_redis`' `PickleSerializer` writes (one frame, which is what
/// Python emits for any history under 64 KiB, about 7,000 entries).
pub fn encode_pickled_history(history: &[f64]) -> Vec<u8> {
    let mut body = vec![PICKLE_EMPTY_LIST, PICKLE_MEMOIZE];
    for batch in history.chunks(PICKLE_BATCH) {
        if batch.len() > 1 {
            body.push(PICKLE_MARK);
        }
        for value in batch {
            body.push(PICKLE_BINFLOAT);
            body.extend_from_slice(&value.to_be_bytes());
        }
        body.push(if batch.len() > 1 {
            PICKLE_APPENDS
        } else {
            PICKLE_APPEND
        });
    }
    body.push(PICKLE_STOP);
    let mut out = vec![PICKLE_PROTO, 4];
    if body.len() >= PICKLE_FRAME_MIN {
        out.push(PICKLE_FRAME);
        out.extend_from_slice(&(body.len() as u64).to_le_bytes());
    }
    out.extend_from_slice(&body);
    out
}

/// `pickle.loads` for the one shape a DRF throttle history takes: a flat
/// list of numbers (any protocol 2-5 framing and memo opcodes). Anything
/// else is unreadable (`None`), which [`evaluate`] lets through untouched.
pub fn decode_pickled_history(raw: &[u8]) -> Option<Vec<f64>> {
    fn take<'a>(raw: &'a [u8], at: &mut usize, n: usize) -> Option<&'a [u8]> {
        let bytes = raw.get(*at..at.checked_add(n)?)?;
        *at += n;
        Some(bytes)
    }
    let mut at = 0;
    let mut list: Option<Vec<f64>> = None;
    // Values pushed since the last MARK (or since the list, for APPEND).
    let mut pending: Vec<f64> = Vec::new();
    loop {
        let op = *take(raw, &mut at, 1)?.first()?;
        match op {
            PICKLE_PROTO => {
                take(raw, &mut at, 1)?;
            }
            PICKLE_FRAME => {
                take(raw, &mut at, 8)?;
            }
            PICKLE_MEMOIZE => {}
            PICKLE_BINPUT => {
                take(raw, &mut at, 1)?;
            }
            PICKLE_LONG_BINPUT => {
                take(raw, &mut at, 4)?;
            }
            PICKLE_EMPTY_LIST if list.is_none() => list = Some(Vec::new()),
            PICKLE_MARK if list.is_some() && pending.is_empty() => {}
            PICKLE_BINFLOAT if list.is_some() => {
                let bytes: [u8; 8] = take(raw, &mut at, 8)?.try_into().ok()?;
                pending.push(f64::from_be_bytes(bytes));
            }
            PICKLE_BININT if list.is_some() => {
                let bytes: [u8; 4] = take(raw, &mut at, 4)?.try_into().ok()?;
                pending.push(f64::from(i32::from_le_bytes(bytes)));
            }
            PICKLE_BININT1 if list.is_some() => {
                pending.push(f64::from(*take(raw, &mut at, 1)?.first()?));
            }
            PICKLE_BININT2 if list.is_some() => {
                let bytes: [u8; 2] = take(raw, &mut at, 2)?.try_into().ok()?;
                pending.push(f64::from(u16::from_le_bytes(bytes)));
            }
            PICKLE_APPEND | PICKLE_APPENDS => {
                list.as_mut()?.append(&mut pending);
            }
            PICKLE_STOP if pending.is_empty() && at == raw.len() => return list,
            _ => return None,
        }
    }
}

/// Outcome of one throttle pass over a cached history.
#[derive(Debug, Clone, PartialEq)]
pub enum Verdict {
    /// Allowed: the history to re-cache and the two header values.
    Allow {
        history: Vec<f64>,
        remaining: u32,
        reset: i64,
    },
    /// Denied: the ceiled `Retry-After` seconds, when DRF would send one.
    Deny { retry_after: Option<i64> },
}

/// DRF `allow_request` plus the `rate_limit.py` header math.
pub fn decide(history: &[f64], requests: u32, window_secs: u64, now: f64) -> Verdict {
    let decision = allow_request(history, requests, window_secs, now);
    if !decision.allowed {
        let wait = throttle_wait(&decision.history, requests, window_secs, now);
        return Verdict::Deny {
            retry_after: opendash_services::auth_session::guards::retry_after_secs(wait),
        };
    }
    let used = u32::try_from(decision.history.len()).unwrap_or(u32::MAX);
    Verdict::Allow {
        remaining: requests.saturating_sub(used),
        reset: (now + window_secs as f64) as i64,
        history: decision.history,
    }
}

/// Header values an allowed request adds to its response.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RateHeaders {
    pub remaining: u32,
    pub reset: i64,
}

impl RateHeaders {
    /// `finalize_response`: copy both headers onto the outgoing response.
    pub fn apply(self, response: &mut Response) {
        let headers = response.headers_mut();
        headers.insert(REMAINING_HEADER, HeaderValue::from(self.remaining));
        headers.insert(RESET_HEADER, HeaderValue::from(self.reset));
    }
}

/// A throttled request: its ceiled `Retry-After`, if any.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Throttled {
    pub retry_after: Option<i64>,
}

/// What the cache read for a token's history returned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CacheRead {
    /// No entry: a fresh window.
    Missing,
    /// The raw `django_redis` value.
    Value(Vec<u8>),
    /// The read itself failed (connection, timeout, wrong type).
    Failed,
}

/// What [`check`] does with one cache read.
#[derive(Debug, Clone, PartialEq)]
pub enum Step {
    Deny(Throttled),
    /// Allowed: the pickled history to write back (if any) and the headers
    /// to report (if any).
    Allow {
        recache: Option<Vec<u8>>,
        headers: Option<RateHeaders>,
    },
}

/// One throttle pass over a cache read, with no I/O.
pub fn evaluate(read: CacheRead, requests: u32, window_secs: u64, now: f64) -> Step {
    // `None`: the current history is unknown, so this pass must neither
    // overwrite Django's entry nor report a remaining count.
    let known = match read {
        CacheRead::Missing => Some(Vec::new()),
        CacheRead::Value(raw) => {
            let decoded = decode_pickled_history(&raw);
            if decoded.is_none() {
                // Without this line an unreadable entry would skip the
                // token's quota with nothing in the logs to say so.
                tracing::debug!(
                    bytes = raw.len(),
                    "v1 throttle: cache value undecodable; failing open"
                );
            }
            decoded
        }
        CacheRead::Failed => None,
    };
    let Some(history) = known else {
        return Step::Allow {
            recache: None,
            headers: None,
        };
    };
    match decide(&history, requests, window_secs, now) {
        Verdict::Deny { retry_after } => Step::Deny(Throttled { retry_after }),
        Verdict::Allow {
            history,
            remaining,
            reset,
        } => Step::Allow {
            recache: Some(encode_pickled_history(&history)),
            headers: Some(RateHeaders { remaining, reset }),
        },
    }
}

/// `evaluate` inside a `v1_throttle` span carrying the quota scope, so
/// `evaluate`'s undecodable-value line names the quota it skips.
fn evaluate_in_scope(
    scope: &str,
    read: CacheRead,
    requests: u32,
    window_secs: u64,
    now: f64,
) -> Step {
    tracing::debug_span!("v1_throttle", scope)
        .in_scope(|| evaluate(read, requests, window_secs, now))
}

fn api_key_rate() -> Option<&'static str> {
    static RATE: OnceLock<Option<String>> = OnceLock::new();
    RATE.get_or_init(|| std::env::var(API_KEY_RATE_LIMIT_ENV).ok())
        .as_deref()
}

async fn is_service_token(pool: &PgPool, api_key: &str) -> bool {
    let db = opendash_db::pool::sea_orm_connection(pool);
    match api_tokens::Entity::find()
        .select_only()
        .column(api_tokens::Column::Id)
        .filter(api_tokens::Column::Token.eq(api_key))
        .filter(api_tokens::Column::IsService.eq(true))
        .filter(api_tokens::Column::DeletedAt.is_null())
        .into_tuple::<uuid::Uuid>()
        .one(&db)
        .await
    {
        Ok(found) => found.is_some(),
        Err(error) => {
            tracing::debug!(%error, "v1 throttle: service-token lookup failed; api_key quota applies");
            false
        }
    }
}

/// Run `check_throttles` for an authenticated, permitted request.
/// `Ok(None)` means no cache is configured (fail open, no headers).
pub async fn check(
    state: &AppState,
    pool: &PgPool,
    headers: &HeaderMap,
) -> Result<Option<RateHeaders>, Throttled> {
    let api_key = headers
        .get(opendash_auth::token::API_KEY_HEADER)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    // `get_cache_key` returns `None` for a missing key: DRF allows. The
    // preamble already 401s that case, so this is defensive.
    if api_key.is_empty() {
        return Ok(None);
    }
    let Some(redis) = state.redis() else {
        return Ok(None);
    };
    let class = if is_service_token(pool, api_key).await {
        ThrottleClass::ServiceToken
    } else {
        ThrottleClass::ApiKey
    };
    let (scope, requests, window_secs) = quota(class, api_key_rate());
    let key = cache_key(scope, api_key);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs_f64())
        .unwrap_or(0.0);
    let read = match redis.get_bytes(&key).await {
        Ok(Some(raw)) => CacheRead::Value(raw),
        Ok(None) => CacheRead::Missing,
        Err(error) => {
            tracing::debug!(%error, scope, "v1 throttle: cache read failed; failing open");
            CacheRead::Failed
        }
    };
    let step = evaluate_in_scope(scope, read, requests, window_secs, now);
    match step {
        Step::Deny(throttled) => Err(throttled),
        Step::Allow { recache, headers } => {
            if let Some(bytes) = recache {
                if let Err(error) = redis.set_ex_bytes(&key, &bytes, window_secs).await {
                    tracing::debug!(%error, scope, "v1 throttle: re-cache failed; allowance stands");
                }
            }
            Ok(headers)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quotas_match_rate_limit_py() {
        assert_eq!(quota(ThrottleClass::ApiKey, None), ("api_key", 120, 60));
        assert_eq!(
            quota(ThrottleClass::ApiKey, Some("100000/minute")),
            ("api_key", 100_000, 60)
        );
        assert_eq!(quota(ThrottleClass::ApiKey, Some("5/s")), ("api_key", 5, 1));
        assert_eq!(
            quota(ThrottleClass::ApiKey, Some("junk")),
            ("api_key", 120, 60)
        );
        // The override never touches the service quota.
        assert_eq!(
            quota(ThrottleClass::ServiceToken, Some("100000/minute")),
            ("service_token", 300, 60)
        );
    }

    #[test]
    fn cache_key_is_scope_colon_token() {
        assert_eq!(cache_key("api_key", "tok"), ":1:api_key:tok");
        assert_eq!(cache_key("service_token", "tok"), ":1:service_token:tok");
    }

    // Bytes from CPython `pickle.dumps(v, protocol=pickle.DEFAULT_PROTOCOL)`.
    const PY_EMPTY: &[u8] = b"\x80\x04]\x94.";
    const PY_ONE: &[u8] =
        b"\x80\x04\x95\r\x00\x00\x00\x00\x00\x00\x00]\x94G?\xf8\x00\x00\x00\x00\x00\x00a.";
    const PY_TWO: &[u8] = b"\x80\x04\x95\x17\x00\x00\x00\x00\x00\x00\x00]\x94(G?\xf8\x00\x00\x00\x00\x00\x00G@\x04\x00\x00\x00\x00\x00\x00e.";
    // `pickle.dumps([1.5, 2.5], protocol=2)`.
    const PY_TWO_P2: &[u8] =
        b"\x80\x02]q\x00(G?\xf8\x00\x00\x00\x00\x00\x00G@\x04\x00\x00\x00\x00\x00\x00e.";

    #[test]
    fn pickled_history_matches_cpython_bytes() {
        assert_eq!(encode_pickled_history(&[]), PY_EMPTY);
        assert_eq!(encode_pickled_history(&[1.5]), PY_ONE);
        assert_eq!(encode_pickled_history(&[1.5, 2.5]), PY_TWO);
    }

    #[test]
    fn pickled_history_decodes_python_output() {
        assert_eq!(decode_pickled_history(PY_EMPTY), Some(vec![]));
        assert_eq!(decode_pickled_history(PY_ONE), Some(vec![1.5]));
        assert_eq!(decode_pickled_history(PY_TWO), Some(vec![1.5, 2.5]));
        assert_eq!(decode_pickled_history(PY_TWO_P2), Some(vec![1.5, 2.5]));
    }

    #[test]
    fn pickled_history_roundtrips_across_batches() {
        // 2001 entries: two MARK..APPENDS runs plus a lone APPEND.
        let history: Vec<f64> = (0..2001)
            .map(|i| 1_700_000_000.0 + f64::from(i) / 8.0)
            .collect();
        assert_eq!(
            decode_pickled_history(&encode_pickled_history(&history)),
            Some(history)
        );
    }

    #[test]
    fn unreadable_values_are_not_histories() {
        assert_eq!(decode_pickled_history(b""), None);
        assert_eq!(decode_pickled_history(b"[1700000000.0]"), None);
        assert_eq!(decode_pickled_history(&PY_TWO[..PY_TWO.len() - 1]), None);
        // A pickled dict (`pickle.dumps({})`) is not a list.
        assert_eq!(decode_pickled_history(b"\x80\x04}\x94."), None);
    }

    #[test]
    fn first_request_spends_one_slot() {
        let now = 1_700_000_000.25;
        assert_eq!(
            decide(&[], 120, 60, now),
            Verdict::Allow {
                history: vec![now],
                remaining: 119,
                reset: 1_700_000_060,
            }
        );
    }

    #[test]
    fn the_121st_request_in_a_minute_is_throttled() {
        let now = 1_700_000_000.0;
        // 120 requests, one per half second, the oldest 59.5 s ago.
        let full: Vec<f64> = (0..120).map(|i| now - f64::from(i) * 0.5).collect();
        let Verdict::Deny { retry_after } = decide(&full, 120, 60, now) else {
            panic!("121st request must be throttled");
        };
        // DRF wait = (60 - 59.5) / (120 - 120 + 1) = 0.5 s, ceiled to 1.
        assert_eq!(retry_after, Some(1));
        // The last allowed request reports 0 remaining.
        let Verdict::Allow { remaining, .. } = decide(&full[1..], 120, 60, now) else {
            panic!("120th request must pass");
        };
        assert_eq!(remaining, 0);
    }

    #[test]
    fn expired_entries_free_their_slots() {
        let now = 1_700_000_000.0;
        let stale: Vec<f64> = (0..120).map(|_| now - 60.0).collect();
        let Verdict::Allow {
            history, remaining, ..
        } = decide(&stale, 120, 60, now)
        else {
            panic!("a window of expired entries must allow");
        };
        assert_eq!(history, vec![now]);
        assert_eq!(remaining, 119);
    }

    #[test]
    fn missing_entry_starts_a_window_and_is_written() {
        let now = 1_700_000_000.25;
        assert_eq!(
            evaluate(CacheRead::Missing, 120, 60, now),
            Step::Allow {
                recache: Some(encode_pickled_history(&[now])),
                headers: Some(RateHeaders {
                    remaining: 119,
                    reset: 1_700_000_060,
                }),
            }
        );
    }

    #[test]
    fn readable_entry_is_extended_and_written() {
        let now = 1_700_000_000.0;
        let cached = encode_pickled_history(&[now - 1.0, now - 2.0]);
        assert_eq!(
            evaluate(CacheRead::Value(cached), 120, 60, now),
            Step::Allow {
                recache: Some(encode_pickled_history(&[now, now - 1.0, now - 2.0])),
                headers: Some(RateHeaders {
                    remaining: 117,
                    reset: 1_700_000_060,
                }),
            }
        );
    }

    // PDASHOSS01-454: a value Rust cannot decode (say, after a django_redis
    // serializer or compressor change) is Django's history all the same.
    // Writing a one-item list over it would reset the token's quota on both
    // servers, so the request fails open without touching the entry and
    // without claiming a remaining count it does not know.
    #[test]
    fn unreadable_entry_fails_open_without_overwriting() {
        let now = 1_700_000_000.0;
        assert_eq!(
            evaluate(CacheRead::Value(b"\x80\x05junk".to_vec()), 120, 60, now),
            Step::Allow {
                recache: None,
                headers: None,
            }
        );
    }

    /// Run `f` with a thread-local DEBUG subscriber and return what it logged.
    fn debug_logs(f: impl FnOnce()) -> String {
        use std::sync::{Arc, Mutex};

        #[derive(Clone)]
        struct Buf(Arc<Mutex<Vec<u8>>>);
        impl std::io::Write for Buf {
            fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
                self.0.lock().expect("log buffer").extend_from_slice(data);
                Ok(data.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        let buf = Buf(Arc::new(Mutex::new(Vec::new())));
        let writer = buf.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::DEBUG)
            .with_ansi(false)
            .with_writer(move || writer.clone())
            .finish();
        tracing::subscriber::with_default(subscriber, f);
        let out = buf.0.lock().expect("log buffer").clone();
        String::from_utf8_lossy(&out).into_owned()
    }

    // PDASHOSS01-460: an undecodable entry used to fail open silently, so an
    // operator could not tell from the logs that Rust was skipping a token's
    // quota. It now leaves a debug line, like the read-error branch.
    #[test]
    fn unreadable_entry_is_logged() {
        let logs = debug_logs(|| {
            evaluate(
                CacheRead::Value(b"\x80\x05junk".to_vec()),
                120,
                60,
                1_700_000_000.0,
            );
        });
        assert!(logs.contains("DEBUG"), "no debug line: {logs:?}");
        assert!(
            logs.contains("v1 throttle: cache value undecodable; failing open"),
            "unexpected log: {logs:?}"
        );
        assert!(logs.contains("bytes=6"), "byte length missing: {logs:?}");
    }

    // PDASHOSS01-463: `check` evaluates inside the quota-scope span, so the
    // undecodable-value line must name the quota it skips. Both quotas are
    // covered: the scope is the only thing telling an operator which one.
    #[test]
    fn unreadable_entry_log_names_the_quota_scope() {
        for scope in ["api_key", "service_token"] {
            let logs = debug_logs(|| {
                evaluate_in_scope(
                    scope,
                    CacheRead::Value(b"\x80\x05junk".to_vec()),
                    120,
                    60,
                    1_700_000_000.0,
                );
            });
            assert!(
                logs.contains(&format!("v1_throttle{{scope=\"{scope}\"}}")),
                "quota scope missing: {logs:?}"
            );
            assert!(
                logs.contains("v1 throttle: cache value undecodable; failing open"),
                "unexpected log: {logs:?}"
            );
        }
    }

    /// A loopback Redis stand-in: every `GET` returns `value`, anything
    /// else (`CLIENT SETINFO` on connect, a `SET`) gets `+OK`. Returns the
    /// URL and the command names it received, in order.
    async fn redis_stub(
        value: &'static [u8],
    ) -> (String, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        /// One RESP array of bulk strings off the front of `buf`, if whole.
        fn command(buf: &[u8]) -> Option<(Vec<Vec<u8>>, usize)> {
            fn line(buf: &[u8], at: usize) -> Option<(&[u8], usize)> {
                let end = buf[at..].windows(2).position(|w| w == b"\r\n")? + at;
                Some((&buf[at..end], end + 2))
            }
            let (head, mut at) = line(buf, 0)?;
            let count: usize = std::str::from_utf8(head.strip_prefix(b"*")?)
                .ok()?
                .parse()
                .ok()?;
            let mut args = Vec::with_capacity(count);
            for _ in 0..count {
                let (len, next) = line(buf, at)?;
                let len: usize = std::str::from_utf8(len.strip_prefix(b"$")?)
                    .ok()?
                    .parse()
                    .ok()?;
                let end = next + len;
                if buf.len() < end + 2 {
                    return None;
                }
                args.push(buf[next..end].to_vec());
                at = end + 2;
            }
            Some((args, at))
        }

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind stub");
        let url = format!("redis://{}/", listener.local_addr().expect("stub addr"));
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = seen.clone();
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let log = log.clone();
                tokio::spawn(async move {
                    let mut pending = Vec::new();
                    let mut chunk = [0u8; 1024];
                    while let Ok(n) = socket.read(&mut chunk).await {
                        if n == 0 {
                            return;
                        }
                        pending.extend_from_slice(&chunk[..n]);
                        while let Some((args, used)) = command(&pending) {
                            pending.drain(..used);
                            let name = String::from_utf8_lossy(&args[0]).to_ascii_uppercase();
                            let reply = if name == "GET" {
                                let mut bulk = format!("${}\r\n", value.len()).into_bytes();
                                bulk.extend_from_slice(value);
                                bulk.extend_from_slice(b"\r\n");
                                bulk
                            } else {
                                b"+OK\r\n".to_vec()
                            };
                            log.lock().expect("stub log").push(name);
                            if socket.write_all(&reply).await.is_err() {
                                return;
                            }
                        }
                    }
                });
            }
        });
        (url, seen)
    }

    // PDASHOSS01-464: the scope test above proves `evaluate_in_scope`, not
    // that `check` uses it. This drives `check` end to end against a Redis
    // stub holding an undecodable value, so a `check` that went back to bare
    // `evaluate` (no span, no scope on the line) fails here. The database
    // is unreachable, so the service-token lookup fails and the `api_key`
    // quota applies, as in production.
    #[test]
    fn check_logs_undecodable_entry_with_the_quota_scope() {
        let mut commands = Vec::new();
        let logs = debug_logs(|| {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("runtime");
            runtime.block_on(async {
                let (url, seen) = redis_stub(b"\x80\x05junk").await;
                let state = AppState::new("test")
                    .with_redis(opendash_db::redis::RedisHandle::from_url(&url).expect("stub url"));
                let pool = sqlx::postgres::PgPoolOptions::new()
                    .acquire_timeout(std::time::Duration::from_millis(500))
                    .connect_lazy("postgresql://127.0.0.1:1/throttle_probe")
                    .expect("lazy pool");
                let mut headers = HeaderMap::new();
                headers.insert(
                    opendash_auth::token::API_KEY_HEADER,
                    HeaderValue::from_static("pidash_api_probe"),
                );
                // Fail open: allowed, no headers (the history is unknown).
                assert_eq!(check(&state, &pool, &headers).await, Ok(None));
                commands = seen.lock().expect("stub log").clone();
            });
        });
        assert!(
            commands.iter().any(|name| name == "GET"),
            "check never read the cache: {commands:?}"
        );
        assert!(
            !commands.iter().any(|name| name == "SET"),
            "check overwrote Django's entry: {commands:?}"
        );
        let line = logs
            .lines()
            .find(|line| line.contains("v1 throttle: cache value undecodable; failing open"))
            .unwrap_or_else(|| panic!("no undecodable-value line: {logs:?}"));
        assert!(
            line.contains("v1_throttle{scope=\"api_key\"}"),
            "quota scope missing from the line: {line:?}"
        );
        assert!(line.contains("bytes=6"), "byte length missing: {line:?}");
    }

    #[test]
    fn decodable_and_missing_entries_log_nothing() {
        let now = 1_700_000_000.0;
        let logs = debug_logs(|| {
            evaluate(CacheRead::Missing, 120, 60, now);
            evaluate(
                CacheRead::Value(encode_pickled_history(&[now - 1.0])),
                120,
                60,
                now,
            );
        });
        assert_eq!(logs, "");
    }

    #[test]
    fn failed_read_fails_open_without_overwriting() {
        assert_eq!(
            evaluate(CacheRead::Failed, 120, 60, 1_700_000_000.0),
            Step::Allow {
                recache: None,
                headers: None,
            }
        );
    }
}

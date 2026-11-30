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
//! Cache: the shared Redis, with the compact-JSON float history the other
//! Rust throttles write (`assistant::redis`). A missing client fails open
//! with no headers; a failed read or re-cache fails open (the merged
//! assistant/prompting precedent). The key holds the raw token, as in
//! Django, so it is never logged.

use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::http::{HeaderMap, HeaderValue};
use axum::response::Response;
use pidash_db::entity::api_tokens;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QuerySelect};
use sqlx::PgPool;

use crate::assistant::redis::{decode_throttle_history, encode_throttle_history};
use crate::state::AppState;
use pidash_services::auth_session::guards::{allow_request, parse_rate, throttle_wait};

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

/// `get_cache_key` (`rate_limit.py:24-31,65-72`).
pub fn cache_key(scope: &str, api_key: &str) -> String {
    format!("{scope}:{api_key}")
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
            retry_after: pidash_services::auth_session::guards::retry_after_secs(wait),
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

fn api_key_rate() -> Option<&'static str> {
    static RATE: OnceLock<Option<String>> = OnceLock::new();
    RATE.get_or_init(|| std::env::var(API_KEY_RATE_LIMIT_ENV).ok())
        .as_deref()
}

async fn is_service_token(pool: &PgPool, api_key: &str) -> bool {
    let db = pidash_db::pool::sea_orm_connection(pool);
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
        .get(pidash_auth::token::API_KEY_HEADER)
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
    let history = match redis.get_string(&key).await {
        Ok(Some(raw)) => decode_throttle_history(&raw),
        _ => Vec::new(),
    };
    match decide(&history, requests, window_secs, now) {
        Verdict::Deny { retry_after } => Err(Throttled { retry_after }),
        Verdict::Allow {
            history,
            remaining,
            reset,
        } => {
            if let Err(error) = redis
                .set_ex(&key, &encode_throttle_history(&history), window_secs)
                .await
            {
                tracing::debug!(%error, scope, "v1 throttle: re-cache failed; allowance stands");
            }
            Ok(Some(RateHeaders { remaining, reset }))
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
        assert_eq!(cache_key("api_key", "tok"), "api_key:tok");
        assert_eq!(cache_key("service_token", "tok"), "service_token:tok");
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
}

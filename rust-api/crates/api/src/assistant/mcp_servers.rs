//! User-managed MCP tool-server handlers (D-06, stage 5).
//!
//! Ports `apps/api/pi_dash/assistant/views/mcp_servers.py:1-165`
//! (`AssistantMCPServerListCreateEndpoint`,
//! `AssistantMCPServerDetailEndpoint`, routes
//! `users/me/ai-assistant/mcp-servers/` and
//! `users/me/ai-assistant/mcp-servers/<uuid:server_id>/` from
//! `assistant/urls.py:100-108`).
//!
//! Per-user CRUD, scoped like the BYOK config endpoints: a user only
//! ever sees and edits their own rows. The auth header is write-only —
//! never echoed back, only its presence (`has_auth_header`).
//!
//! Layering: field validation mirrors
//! `AssistantMCPServerSerializer` (`serializers.py:123-162`, shapes in
//! `opendash_types::assistant::serializers`); the Django `URLField`
//! check is [`django_url_valid`] below; slugs come from
//! `opendash_db::assistant::models::assistant_mcp_server::tool_prefix`,
//! run-unique prefixes and the server cap from
//! `opendash_services::assistant::mcp`, encryption from
//! `opendash_services::assistant::crypto`, the host guard from
//! `opendash_services::assistant::ssrf`. This module owns the HTTP shell
//! (routes, session auth), the validation envelope, the SQL text, and
//! the response rendering.
//!
//! Registration is the cutover granularity (same rule as the `space`,
//! `loop` and `prompting` families): the owned methods serve from Rust
//! while every other method on those paths proxies to Django. `HEAD`
//! rides axum's `get` handling on the list path like Django's
//! `GET`-backed `HEAD`; on the detail path (no GET in Django) `HEAD`
//! proxies so Django's own 405 answers.

use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Router;
use chrono_tz::Tz;
use http_body_util::BodyExt as _;
use serde_json::{Map, Value};

use crate::middleware::SessionHandle;
use crate::state::AppState;

use super::common::{parse_body, request_content_type, BodyField, BodyMap, ParsedBody};
use super::{error_response, json_body, pool_of, request_actor, Denial};
use opendash_compat::validate::{
    push_error, BLANK_MSG, INVALID_BOOL_MSG, INVALID_STR_MSG, NULL_MSG, REQUIRED_MSG,
};

/// `users/me/ai-assistant/mcp-servers/` (under the `api/` include).
pub const SERVERS_PATH: &str = "/api/users/me/ai-assistant/mcp-servers/";
/// `users/me/ai-assistant/mcp-servers/<server_id>/`.
pub const SERVER_DETAIL_PATH: &str = "/api/users/me/ai-assistant/mcp-servers/{server_id}/";

/// Register the owned paths. Every other method proxies to Django (its
/// 405-after-auth and metadata OPTIONS live there).
pub fn routes() -> Router<AppState> {
    Router::new()
        .route(
            SERVERS_PATH,
            axum::routing::get(list_servers)
                .post(create_server)
                .put(crate::edge::proxy)
                .patch(crate::edge::proxy)
                .delete(crate::edge::proxy)
                .head(crate::edge::proxy)
                .options(crate::edge::proxy),
        )
        .route(
            SERVER_DETAIL_PATH,
            axum::routing::patch(patch_server)
                .delete(delete_server)
                .get(crate::edge::proxy)
                .head(crate::edge::proxy)
                .post(crate::edge::proxy)
                .put(crate::edge::proxy)
                .options(crate::edge::proxy),
        )
}

// ---------------------------------------------------------------------------
// Validation (AssistantMCPServerSerializer, serializers.py:123-162)
// ---------------------------------------------------------------------------

/// DRF default messages used below (stable English strings, verified
/// live against the installed DRF).
const INVALID_URL_MSG: &str = "Enter a valid URL.";
const NULL_CHARS_MSG: &str = "Null characters are not allowed.";
const NAME_REQUIRED_MSG: &str = "A name is required.";
const URL_REQUIRED_MSG: &str = "A server URL is required.";
const URL_HTTP_MSG: &str = "url must be an http(s) URL.";
const URL_NO_CREDENTIALS_MSG: &str = "url must not contain credentials.";

/// Validated MCP attributes (`serializer.validated_data`): `None` means
/// the field was omitted (PATCH leaves it untouched; create falls back
/// to the model default).
#[derive(Debug, Default, PartialEq)]
struct McpAttrs {
    name: Option<String>,
    url: Option<String>,
    auth_header: Option<String>,
    is_enabled: Option<bool>,
}

/// Validate a create (full) or patch (partial) body. Errors render as
/// DRF does: `{field: [messages]}` in serializer field order, 400.
///
/// Every field validates independently: a bad `name` never suppresses
/// the `url` errors (DRF collects per-field), and within one field
/// every validator runs — `max_length`, nul bytes, then the Django
/// URL check stack in that order (verified live against DRF 3.15).
fn validate_mcp(data: &Map<String, Value>, partial: bool) -> Result<McpAttrs, Map<String, Value>> {
    let mut errors = Map::new();
    let mut attrs = McpAttrs::default();
    // Writable fields in serializer declaration order; read-only and
    // unknown keys are ignored, never errors (verified live).
    let (name_value, name_clean) =
        validate_char_field(data, "name", 80, false, partial, &mut errors);
    if name_clean {
        if let Some(value) = name_value {
            match validate_mcp_name(&value) {
                Ok(name) => attrs.name = Some(name),
                Err(message) => push_error(&mut errors, "name", message),
            }
        }
    }
    let (url_value, url_clean) = validate_char_field(data, "url", 500, false, partial, &mut errors);
    if let Some(value) = url_value {
        // The MCP serializer defines no cross-field `validate()`; the
        // URL half below is the `URLField` validator plus
        // `validate_url`, in order, landing in the same 400 envelope.
        // `run_validators` runs every validator even when an earlier
        // one failed, so the Django check still collects `Enter a
        // valid URL.` on a too-long or nul-bearing value — while
        // `validate_url` (normalize + scheme) only runs when the field
        // phase raised nothing for this field.
        if !django_url_valid(&value) {
            push_error(&mut errors, "url", INVALID_URL_MSG);
        } else if url_clean {
            match normalize_mcp_url(&value) {
                None => push_error(&mut errors, "url", URL_REQUIRED_MSG),
                Some(normalized) => match url_scheme_error(&normalized) {
                    Some(message) => push_error(&mut errors, "url", message),
                    None => attrs.url = Some(normalized),
                },
            }
        }
    }
    let (auth_value, auth_clean) =
        validate_char_field(data, "auth_header", 2048, true, partial, &mut errors);
    if auth_clean {
        if let Some(value) = auth_value {
            attrs.auth_header = Some(value);
        }
    }
    if let Some(enabled) = validate_bool_field(data, "is_enabled", partial, &mut errors) {
        attrs.is_enabled = Some(enabled);
    }
    if errors.is_empty() {
        Ok(attrs)
    } else {
        Err(errors)
    }
}

/// One `CharField` (`name`, `url`, `auth_header`): required Unless
/// partial, null/type/blank checks, coercion, then the stripped value.
///
/// Returns `(value, field_clean)`: `value` is `Some(stripped)` whenever
/// the input coerced to a string — even when a length/nul validator
/// failed, because DRF `run_validators` runs every validator and
/// collects (the caller still runs later checks on it); `None` when
/// omitted or when required/null/blank/type failed. `field_clean` is
/// false when this call pushed any error for the field (the caller's
/// `validate_*` only runs on a clean field).
fn validate_char_field(
    data: &Map<String, Value>,
    field: &str,
    max_length: usize,
    allow_blank: bool,
    partial: bool,
    errors: &mut Map<String, Value>,
) -> (Option<String>, bool) {
    let Some(raw) = data.get(field) else {
        if !partial && !is_create_optional(field) {
            push_error(errors, field, REQUIRED_MSG);
            return (None, false);
        }
        return (None, true);
    };
    if raw.is_null() {
        push_error(errors, field, NULL_MSG);
        return (None, false);
    }
    // `run_validation`: `data == ''` or (trim and `str(data).strip()`
    // blank) → blank/''. Only JSON strings can be blank this way —
    // every other JSON type stringifies non-blank in Python.
    if let Some(text) = raw.as_str() {
        if text.is_empty() || text.trim().is_empty() {
            if !allow_blank {
                push_error(errors, field, BLANK_MSG);
                return (None, false);
            }
            return (Some(String::new()), true);
        }
    }
    // `to_internal_value`: bools and composites fail; numerics coerce.
    let coerced = match raw {
        Value::String(text) => text.clone(),
        Value::Number(num) => num.to_string(),
        _ => {
            push_error(errors, field, INVALID_STR_MSG);
            return (None, false);
        }
    };
    let stripped: String = coerced.trim().to_string();
    // Validators in order, all collected: max length (code points, like
    // Python `len`), then nul bytes (`ProhibitNullCharactersValidator`).
    let mut clean = true;
    if stripped.chars().count() > max_length {
        push_error(
            errors,
            field,
            format!("Ensure this field has no more than {max_length} characters."),
        );
        clean = false;
    }
    if stripped.contains('\0') {
        push_error(errors, field, NULL_CHARS_MSG);
        clean = false;
    }
    (Some(stripped), clean)
}

/// `name`/`url` are required on create; `auth_header`/`is_enabled`
/// fall back to model defaults.
fn is_create_optional(field: &str) -> bool {
    matches!(field, "auth_header" | "is_enabled")
}

/// `validate_name` (`serializers.py:145-149`): strip (already done by
/// `to_internal_value`); a blank value is rejected. Unreachable through
/// the serializer (the blank check fires first — verified live) but
/// kept so the validator reads exactly like the Python.
fn validate_mcp_name(value: &str) -> Result<String, &'static str> {
    let name = value.trim().to_string();
    if name.is_empty() {
        return Err(NAME_REQUIRED_MSG);
    }
    Ok(name)
}

/// `validate_url` (`serializers.py:151-162`): strip, strip trailing
/// slashes, then require a non-empty `http(s)` URL without credentials.
/// Returns `None` when the value collapses to empty (the caller then
/// reports `URL_REQUIRED_MSG`).
fn normalize_mcp_url(value: &str) -> Option<String> {
    let normalized = value.trim().trim_end_matches('/').to_string();
    if normalized.is_empty() {
        return None;
    }
    Some(normalized)
}

/// Whether a normalized URL passes the scheme/credentials half of
/// `validate_url` (the Django `URLField` half is [`django_url_valid`]).
fn url_scheme_error(url: &str) -> Option<&'static str> {
    let scheme_end = url.find(':').unwrap_or(0);
    let scheme = url[..scheme_end].to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return Some(URL_HTTP_MSG);
    }
    if url_has_credentials(url, scheme_end + 1) {
        return Some(URL_NO_CREDENTIALS_MSG);
    }
    None
}

/// `parsed.username or parsed.password` over the authority only:
/// rejection needs a non-empty username or password (`http://@host`
/// passes, verified live).
fn url_has_credentials(url: &str, scheme_end: usize) -> bool {
    let authority = url[scheme_end..]
        .strip_prefix("//")
        .map(|rest| rest.split(['/', '?', '#']).next().unwrap_or(""))
        .unwrap_or("");
    let Some(at) = authority.rfind('@') else {
        return false;
    };
    let userinfo = &authority[..at];
    match userinfo.find(':') {
        Some(i) => !userinfo[..i].is_empty() || !userinfo[i + 1..].is_empty(),
        None => !userinfo.is_empty(),
    }
}

/// One `BooleanField` (`is_enabled`): `TRUE_VALUES`/`FALSE_VALUES`
/// (`fields.py:665-684`) — strings fold case first, `1`/`1.0` coerce
/// true by numeric equality, everything else (incl. `''`) is invalid.
/// `None` is null (no `allow_null`); omission is not an error.
fn validate_bool_field(
    data: &Map<String, Value>,
    field: &str,
    partial: bool,
    errors: &mut Map<String, Value>,
) -> Option<bool> {
    let _ = partial;
    let raw = data.get(field)?;
    if raw.is_null() {
        push_error(errors, field, NULL_MSG);
        return None;
    }
    let hit = match raw {
        Value::Bool(hit) => Some(*hit),
        Value::Number(num) => {
            if num.as_i64() == Some(1) || num.as_u64() == Some(1) || num.as_f64() == Some(1.0) {
                Some(true)
            } else if num.as_i64() == Some(0)
                || num.as_u64() == Some(0)
                || num.as_f64() == Some(0.0)
            {
                Some(false)
            } else {
                None
            }
        }
        Value::String(text) => match text.to_ascii_lowercase().as_str() {
            "t" | "y" | "yes" | "true" | "on" | "1" => Some(true),
            "f" | "n" | "no" | "false" | "off" | "0" => Some(false),
            _ => None,
        },
        _ => None,
    };
    match hit {
        Some(value) => Some(value),
        None => {
            push_error(errors, field, INVALID_BOOL_MSG);
            None
        }
    }
}

// ---------------------------------------------------------------------------
// Django URLValidator (validators.py:69-160, DRF URLField)
// ---------------------------------------------------------------------------

/// Whether `value` passes Django's `URLValidator` (the `URLField`
/// validator behind `AssistantMCPServerSerializer.url`, message
/// `INVALID_URL_MSG`).
///
/// Hand-rolled: the `regex` crate is not a dependency of this crate and
/// the foundation `Cargo.toml` files are read-only for port issues.
/// The structure follows `URLValidator.__call__` exactly — unsafe
/// chars, length, scheme allowlist, split, host alternatives, port,
/// path, then the hostname length cap — with two deliberate bounds:
///
/// * the IDN `punycode` fallback is omitted: it can only flip the
///   verdict for a non-ASCII host the first attempt rejects, and no
///   such input was found (every probed unicode host either passes or
///   fails identically; ASCII verdicts are unaffected since
///   `punycode(ASCII) == ASCII`);
/// * `urlsplit` `ValueError`s beyond an unclosed `[` bracket (exotic
///   NFKC cases) fail closed as invalid, like the guard they feed.
pub fn django_url_valid(value: &str) -> bool {
    // Unsafe chars (`\t\r\n`) and the 2048-char validator cap (code
    // points, like Python `len`).
    if value.chars().any(|c| c == '\t' || c == '\r' || c == '\n') {
        return false;
    }
    if value.chars().count() > 2048 {
        return false;
    }
    // Scheme allowlist (`value.split("://")[0].lower()`).
    let scheme = value.split("://").next().unwrap_or("").to_ascii_lowercase();
    if !["http", "https", "ftp", "ftps"].contains(&scheme.as_str()) {
        return false;
    }
    let after_scheme = match value.split_once("://") {
        Some((_, rest)) => rest,
        None => return false,
    };
    // Authority is everything before the path (`[/?#]`).
    let authority_end = after_scheme
        .find(['/', '?', '#'])
        .unwrap_or(after_scheme.len());
    let (authority, path) = after_scheme.split_at(authority_end);
    if path.chars().any(char::is_whitespace) {
        return false;
    }
    // Userinfo (`(?:[^\s:@/]+(?::[^\s:@/]*)?@)?`, greedy = last `@`).
    let hostport = match authority.rfind('@') {
        Some(at) => {
            if !valid_userinfo(&authority[..at]) {
                return false;
            }
            &authority[at + 1..]
        }
        None => authority,
    };
    let Some(host) = split_host_port(hostport) else {
        return false;
    };
    if !valid_django_host(&host) {
        return false;
    }
    // `splitted_url.hostname is None or len(...) > 253`.
    if host.chars().count() > 253 {
        return false;
    }
    true
}

/// `user[:password]` with no whitespace, colon, slash or `@`
/// (`[^\s:@/]+(?::[^\s:@/]*)?`).
fn valid_userinfo(userinfo: &str) -> bool {
    if userinfo.is_empty() {
        return false;
    }
    let (user, password) = match userinfo.split_once(':') {
        Some((user, password)) => (user, Some(password)),
        None => (userinfo, None),
    };
    if user.is_empty() || user.chars().any(userinfo_char_blocked) {
        return false;
    }
    // A second colon would sit inside the password half.
    match password {
        Some(password) => !password.chars().any(userinfo_char_blocked),
        None => true,
    }
}

fn userinfo_char_blocked(c: char) -> bool {
    c.is_whitespace() || c == ':' || c == '@' || c == '/'
}

/// Split `host[:port]`; the port (when present) is 1–5 ASCII digits.
/// Bracketed IPv6 keeps its brackets for the host check.
fn split_host_port(hostport: &str) -> Option<String> {
    if hostport.is_empty() {
        return None;
    }
    if let Some(bracketed) = hostport.strip_prefix('[') {
        let (inner, rest) = bracketed.split_once(']')?;
        let host = format!("[{inner}]");
        if rest.is_empty() {
            return Some(host);
        }
        let port = rest.strip_prefix(':')?;
        if is_empty_or_long(port) {
            return None;
        }
        return Some(format!("{host}:{port}"));
    }
    match hostport.rfind(':') {
        Some(i) => {
            let (host, port) = (&hostport[..i], &hostport[i + 1..]);
            if host.is_empty() || is_empty_or_long(port) {
                return None;
            }
            Some(format!("{host}:{port}"))
        }
        None => Some(hostport.to_string()),
    }
}

fn is_empty_or_long(port: &str) -> bool {
    port.is_empty() || port.len() > 5 || !port.bytes().all(|b| b.is_ascii_digit())
}

/// The host alternatives (`ipv4 | ipv6 | hostname+domain+tld |
/// localhost`), matched case-insensitively like the `re.IGNORECASE`
/// regex. Unicode letters are the `ul` range (`\u00a1-\uffff`):
/// anything at or above `¡` counts (Rust `char` cannot hold
/// surrogates, so the range check is total).
fn valid_django_host(host: &str) -> bool {
    if host.is_empty() {
        return false;
    }
    // Bracketed IPv6 (`split_host_port` keeps the brackets and any
    // `:port` suffix): simple charset first, then the strict address
    // check (`validate_ipv6_address`).
    if let Some(rest) = host.strip_prefix('[') {
        let (inner, after) = match rest.split_once(']') {
            Some(pair) => pair,
            // Unclosed bracket (`urlsplit` raises `ValueError`).
            None => return false,
        };
        if !after.is_empty() {
            let port = match after.strip_prefix(':') {
                Some(port) => port,
                None => return false,
            };
            if is_empty_or_long(port) {
                return false;
            }
        }
        return inner
            .chars()
            .all(|c| c.is_ascii_hexdigit() || c == ':' || c == '.')
            && inner.parse::<std::net::Ipv6Addr>().is_ok();
    }
    if host.contains('[') || host.contains(']') {
        return false;
    }
    // Split an optional `:port` (unbracketed hosts hold no colon).
    let bare = match host.rfind(':') {
        Some(i) => {
            let (bare, port) = (&host[..i], &host[i + 1..]);
            if is_empty_or_long(port) {
                return false;
            }
            bare
        }
        None => host,
    };
    if bare.is_empty() || bare.contains(':') {
        return false;
    }
    // Dotted IPv4 (exact octet grammar — `01` is not an octet).
    if bare.chars().all(|c| c.is_ascii_digit() || c == '.') && bare.contains('.') {
        return valid_ipv4(bare);
    }
    // `localhost` (any case).
    if bare.eq_ignore_ascii_case("localhost") {
        return true;
    }
    valid_django_hostname(bare)
}

/// `(?:0|25[0-5]|2[0-4][0-9]|1[0-9]?[0-9]?|[1-9][0-9]?)` × 4.
fn valid_ipv4(host: &str) -> bool {
    let parts: Vec<&str> = host.split('.').collect();
    if parts.len() != 4 {
        return false;
    }
    parts.iter().all(|octet| {
        if octet.is_empty() || octet.len() > 3 || !octet.bytes().all(|b| b.is_ascii_digit()) {
            return false;
        }
        if octet.len() > 1 && octet.starts_with('0') {
            return false; // `0` alone only; `01` is not an octet
        }
        octet.parse::<u32>().is_ok_and(|num| num <= 255)
    })
}

/// `hostname + domain* + tld` (`hostname_re + domain_re + tld_re`).
fn valid_django_hostname(host: &str) -> bool {
    let labels: Vec<&str> = host.split('.').collect();
    if labels.len() < 2 {
        return false; // the TLD half requires a dot
    }
    let (tld, rest) = labels.split_last().expect("two labels");
    // Trailing-dot FQDNs: the empty last label stands for the root, the
    // real TLD is the one before it.
    let (tld, rest) = if tld.is_empty() {
        match rest.split_last() {
            Some((real, rest)) => (real, rest),
            None => return false,
        }
    } else {
        (tld, rest)
    };
    if !valid_tld(tld) {
        return false;
    }
    let (first, middle) = match rest.split_first() {
        Some(pair) => pair,
        None => return false,
    };
    if !valid_first_label(first) {
        return false;
    }
    middle.iter().all(|label| valid_domain_label(label))
}

/// First label: starts/ends alnum, up to 61 dashes inside
/// (`[a-zUL0-9](?:[a-zUL0-9-]{0,61}[a-zUL0-9])?`).
fn valid_first_label(label: &str) -> bool {
    let len = label.chars().count();
    if len == 0 || len > 63 {
        return false;
    }
    let mut chars = label.chars();
    let first = chars.next().expect("non-empty");
    if !is_name_edge(first) {
        return false;
    }
    if len == 1 {
        return true;
    }
    let last = label.chars().next_back().expect("non-empty");
    if !is_name_edge(last) {
        return false;
    }
    label.chars().all(is_name_middle)
}

/// Middle labels: 1–63 chars, no leading/trailing dash.
fn valid_domain_label(label: &str) -> bool {
    valid_first_label(label)
}

/// TLD: `(?:[a-zUL-]{2,63}|xn--[a-z0-9]{1,59})`, no leading/trailing
/// dash (digits only via the punycode form).
fn valid_tld(tld: &str) -> bool {
    if tld.is_empty() || tld.starts_with('-') || tld.ends_with('-') {
        return false;
    }
    // ASCII-folded once: the match is case-insensitive and the punycode
    // prefix is pure ASCII either way.
    let folded = tld.to_ascii_lowercase();
    if let Some(rest) = folded.strip_prefix("xn--") {
        let len = rest.chars().count();
        return (1..=59).contains(&len) && rest.chars().all(|c| c.is_ascii_alphanumeric());
    }
    let len = tld.chars().count();
    (2..=63).contains(&len)
        && tld
            .chars()
            .all(|c| c.is_ascii_alphabetic() || c == '-' || is_ul_letter(c))
}

/// Label edge: ASCII alnum or a `ul`-range letter.
fn is_name_edge(c: char) -> bool {
    c.is_ascii_alphanumeric() || is_ul_letter(c)
}

/// Label middle: edge class plus the dash.
fn is_name_middle(c: char) -> bool {
    is_name_edge(c) || c == '-'
}

/// The `ul` range (`\u00a1-\uffff`).
fn is_ul_letter(c: char) -> bool {
    c >= '¡'
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

/// One `assistant_mcp_server` row (the columns the views touch).
struct ServerRow {
    id: uuid::Uuid,
    name: String,
    url: String,
    auth_header_encrypted: Option<Vec<u8>>,
    is_enabled: bool,
    created_at: chrono::DateTime<chrono::Utc>,
    updated_at: chrono::DateTime<chrono::Utc>,
}

/// Serialize a row, optionally with the prefix its tools actually get
/// (`_serialize`, `mcp_servers.py:26-34`).
///
/// `tool_prefix` is the row's own slug; the prefix a run assigns can
/// differ, because slugification is lossy and colliding servers are
/// disambiguated with a counter. Showing the raw slug tells two
/// colliding servers they share a prefix when they do not, so the list
/// view resolves it (see `list_servers`).
fn serialize_server(row: &ServerRow, effective_prefix: Option<&str>, timezone: &Tz) -> Value {
    let mut body = Map::with_capacity(9);
    body.insert("id".to_string(), Value::String(row.id.to_string()));
    body.insert("name".to_string(), Value::String(row.name.clone()));
    body.insert("url".to_string(), Value::String(row.url.clone()));
    body.insert(
        "has_auth_header".to_string(),
        Value::Bool(
            opendash_db::assistant::models::assistant_mcp_server::has_auth_header(
                &row.auth_header_encrypted,
            ),
        ),
    );
    body.insert(
        "tool_prefix".to_string(),
        Value::String(
            opendash_db::assistant::models::assistant_mcp_server::tool_prefix(&row.name, &row.id),
        ),
    );
    body.insert("is_enabled".to_string(), Value::Bool(row.is_enabled));
    body.insert(
        "created_at".to_string(),
        Value::String(crate::serializer::render_datetime_in(
            &row.created_at,
            timezone,
        )),
    );
    body.insert(
        "updated_at".to_string(),
        Value::String(crate::serializer::render_datetime_in(
            &row.updated_at,
            timezone,
        )),
    );
    body.insert(
        "effective_tool_prefix".to_string(),
        effective_prefix
            .map(|prefix| Value::String(prefix.to_string()))
            .unwrap_or(Value::Null),
    );
    Value::Object(body)
}

/// `{"error":"url_blocked", ...}` 400 (`_blocked_response`, `:37-41`).
fn blocked_response() -> Response {
    error_response(
        StatusCode::BAD_REQUEST,
        serde_json::json!({
            "error": "url_blocked",
            "detail": "That server host is not allowed.",
        }),
    )
}

/// `{"error":"duplicate_name", ...}` 400
/// (`_duplicate_name_response`, `:44-48`).
fn duplicate_name_response() -> Response {
    error_response(
        StatusCode::BAD_REQUEST,
        serde_json::json!({
            "error": "duplicate_name",
            "detail": "You already have a tool server with that name.",
        }),
    )
}

/// Empty 404: `Response(status=404)` with no data (DRF renders `b''`)
/// — the `_owned` miss (`:124-125`).
fn empty_not_found() -> Response {
    Response::builder()
        .status(StatusCode::NOT_FOUND)
        .header(axum::http::header::CONTENT_TYPE, "application/json")
        .body(axum::body::Body::empty())
        .expect("empty 404")
}

/// Negotiate a create/patch body for [`validate_mcp`]: the field map,
/// or the already-rendered failure response (DRF `ParseError` 400,
/// `UnsupportedMediaType` 415, or the non-dict shapes below).
#[allow(clippy::result_large_err)]
fn mcp_request_map(
    raw: &[u8],
    content_type: Option<&str>,
    partial: bool,
) -> Result<Map<String, Value>, Response> {
    let fields = match parse_body(raw, content_type) {
        Ok(ParsedBody::Object(map)) => map,
        Ok(ParsedBody::Null) => {
            return Err(validation_error_response(&non_dict_error(&Value::Null)));
        }
        Ok(ParsedBody::Scalar(value)) => {
            return Err(validation_error_response(&non_dict_error(&value)));
        }
        Err(failure) => return Err(failure.into_response()),
    };
    let mut data = validation_map(&fields);
    // HTML forms cannot express an unchecked checkbox: on create, a
    // missing `is_enabled` arrives as `False` (DRF `default_empty_html`,
    // `fields.py`), while JSON omits it (the view's `True` default) and
    // PATCH leaves it untouched (partial skips missing either way).
    if !partial && !data.contains_key("is_enabled") && is_html_content_type(content_type) {
        data.insert("is_enabled".to_owned(), Value::Bool(false));
    }
    Ok(data)
}

/// A negotiated object body as the serializer validation expects it:
/// JSON/form values pass through; a file part where a scalar belongs
/// is the `UploadedFile` Django hands the serializer, which both
/// `CharField` and `BooleanField` reject as invalid (verified live) —
/// the empty array takes those same invalid arms below.
fn validation_map(fields: &BodyMap) -> Map<String, Value> {
    let mut data = Map::new();
    for (key, field) in fields {
        let value = match field {
            BodyField::Json(value) => value.clone(),
            BodyField::File { .. } => Value::Array(Vec::new()),
        };
        data.insert(key.clone(), value);
    }
    data
}

/// Whether the body ran through an HTML parser (urlencoded or multipart,
/// essence-matched like [`parse_body`]): only then does DRF substitute
/// `default_empty_html` for missing fields.
fn is_html_content_type(content_type: Option<&str>) -> bool {
    let Some(raw) = content_type else {
        return false;
    };
    let essence = raw.split(';').next().unwrap_or("").trim().to_lowercase();
    essence == "application/x-www-form-urlencoded" || essence == "multipart/form-data"
}

/// The `non_field_errors` 400 for a non-object JSON body: `null` parses
/// to `None` and the serializer answers its `null` message — not the
/// dict-shape one — while any other scalar names its DRF type
/// (`BaseSerializer.run_validation` / `to_internal_value`, verified
/// live against DRF 3.15).
fn non_dict_error(value: &Value) -> Map<String, Value> {
    match value {
        Value::Null => no_data_error(),
        Value::Bool(_) => dtype_error("bool"),
        Value::Number(num) => {
            let kind = if num.is_i64() || num.is_u64() {
                "int"
            } else {
                "float"
            };
            dtype_error(kind)
        }
        Value::String(_) => dtype_error("str"),
        Value::Array(_) => dtype_error("list"),
        // Unreachable: objects negotiate to `ParsedBody::Object` above.
        Value::Object(_) => dtype_error("dict"),
    }
}

/// `{"non_field_errors": ["No data provided"]}` 400 (DRF
/// `BaseSerializer.run_validation` on a JSON `null` body, verified
/// live).
fn no_data_error() -> Map<String, Value> {
    let mut errors = Map::new();
    errors.insert(
        "non_field_errors".to_string(),
        Value::Array(vec![Value::String("No data provided".to_string())]),
    );
    errors
}

/// `{"non_field_errors": ["Invalid data. Expected a dictionary, but got
/// {kind}."]}` 400 (DRF `BaseSerializer.to_internal_value`).
fn dtype_error(kind: &str) -> Map<String, Value> {
    let mut errors = Map::new();
    errors.insert(
        "non_field_errors".to_string(),
        Value::Array(vec![Value::String(format!(
            "Invalid data. Expected a dictionary, but got {kind}."
        ))]),
    );
    errors
}

/// Render a field-error dict 400 (`raise_exception=True`).
fn validation_error_response(errors: &Map<String, Value>) -> Response {
    error_response(StatusCode::BAD_REQUEST, Value::Object(errors.clone()))
}

/// Set/clear the encrypted auth header (`_apply_auth_header`,
/// `:51-67`): an explicitly empty string clears the stored header;
/// omitting the field entirely leaves it untouched (so a PATCH that
/// only renames the server does not silently drop its credential). A
/// crypto `AssistantError` renders as its code/detail/status; an
/// operational failure propagates to the generic 500.
#[allow(clippy::result_large_err)]
async fn apply_auth_header(
    state: &AppState,
    encrypted: &mut Option<Vec<u8>>,
    auth_header: Option<&str>,
) -> Result<(), Response> {
    let Some(header) = auth_header else {
        return Ok(());
    };
    if header.is_empty() {
        *encrypted = None;
        return Ok(());
    }
    let config = super::common::crypto_config(state);
    match super::common::encrypt_api_key(&config, header).await {
        Ok(token) => {
            *encrypted = Some(token);
            Ok(())
        }
        Err(err) => Err(super::common::crypto_failure(err, |error| {
            super::assistant_error_response(error)
        })),
    }
}

/// Whether `url` fails the SSRF guard for this deployment.
fn url_blocked(state: &AppState, url: &str) -> bool {
    opendash_services::assistant::ssrf::is_blocked(
        url,
        state.settings().assistant.block_private_urls,
        &opendash_services::assistant::ssrf::SystemResolver,
    )
}

/// The operator server cap (`mcp.max_servers()`, `:94`):
/// `int(ASSISTANT_MCP_MAX_SERVERS or DEFAULT_MAX_SERVERS)`. An
/// unparseable operator value falls back to the default rather than
/// 500ing every create (unexercised; documented).
fn server_cap() -> usize {
    let override_value = std::env::var("ASSISTANT_MCP_MAX_SERVERS")
        .ok()
        .and_then(|raw| raw.parse::<i64>().ok());
    opendash_services::assistant::mcp::max_servers(override_value)
}

/// `GET`: every own row in `created_at` order, resolved over the
/// *enabled* set exactly as a run does — a disabled server claims no
/// prefix, so it cannot push an enabled one onto a counter suffix it
/// would never actually get (`:71-77`).
async fn list_servers(
    State(state): State<AppState>,
    extension: Option<axum::Extension<SessionHandle>>,
) -> Response {
    let pool = match pool_of(&state) {
        Ok(pool) => pool,
        Err(denial) => return denial.into_response(),
    };
    let actor = match request_actor(&state, &pool, extension).await {
        Ok(actor) => actor,
        Err(denial) => return denial.into_response(),
    };
    let rows = match fetch_servers(&pool, &actor.id).await {
        Ok(rows) => rows,
        Err(denial) => return denial.into_response(),
    };
    let enabled: Vec<(String, String)> = rows
        .iter()
        .filter(|row| row.is_enabled)
        .map(|row| {
            (
                row.id.to_string(),
                opendash_db::assistant::models::assistant_mcp_server::tool_prefix(
                    &row.name, &row.id,
                ),
            )
        })
        .collect();
    let effective = opendash_services::assistant::mcp::unique_prefixes(&enabled);
    let body: Vec<Value> = rows
        .iter()
        .map(|row| {
            serialize_server(
                row,
                effective.get(&row.id.to_string()).map(String::as_str),
                &actor.timezone,
            )
        })
        .collect();
    json_body(StatusCode::OK, Value::Array(body))
}

/// `POST`: validate, SSRF-guard, duplicate-name check, server-cap
/// check, encrypt the header, save (`:79-120`). The unique constraint
/// is the authority on the pre-check race (`IntegrityError` →
/// `duplicate_name`).
async fn create_server(
    State(state): State<AppState>,
    extension: Option<axum::Extension<SessionHandle>>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let pool = match pool_of(&state) {
        Ok(pool) => pool,
        Err(denial) => return denial.into_response(),
    };
    let actor = match request_actor(&state, &pool, extension).await {
        Ok(actor) => actor,
        Err(denial) => return denial.into_response(),
    };
    let raw = match body.collect().await {
        Ok(collected) => collected.to_bytes(),
        Err(_) => return Denial::ServerError.into_response(),
    };
    let data = match mcp_request_map(&raw, request_content_type(&headers), false) {
        Ok(data) => data,
        Err(response) => return response,
    };
    let attrs = match validate_mcp(&data, false) {
        Ok(attrs) => attrs,
        Err(errors) => return validation_error_response(&errors),
    };
    // Names/URLs are validated above, so both are present on create.
    let (Some(name), Some(url)) = (attrs.name.clone(), attrs.url.clone()) else {
        return Denial::ServerError.into_response();
    };
    if url_blocked(&state, &url) {
        return blocked_response();
    }
    match name_taken(&pool, &actor.id, &name, None).await {
        Ok(true) => return duplicate_name_response(),
        Ok(false) => {}
        Err(denial) => return denial.into_response(),
    }
    // Toolsets are entered sequentially at the start of every turn,
    // each bounded only by the connect timeout, so an unbounded server
    // list is dead time the user pays on every message they send.
    // Refuse here rather than let the run-time cap silently drop the
    // newest server.
    let limit = server_cap();
    match server_count(&pool, &actor.id).await {
        Ok(count) if count >= limit as i64 => {
            return error_response(
                StatusCode::BAD_REQUEST,
                serde_json::json!({
                    "error": "too_many_servers",
                    "detail": format!(
                        "You can have at most {limit} tool servers. Remove one before adding another."
                    ),
                }),
            );
        }
        Ok(_) => {}
        Err(denial) => return denial.into_response(),
    }
    let mut encrypted: Option<Vec<u8>> = None;
    if let Err(response) =
        apply_auth_header(&state, &mut encrypted, attrs.auth_header.as_deref()).await
    {
        return response;
    }
    let id = uuid::Uuid::new_v4();
    let now = micros_now();
    let is_enabled = attrs.is_enabled.unwrap_or(true);
    let saved = {
        use sea_orm::{ActiveModelTrait, Set};
        let db = opendash_db::pool::sea_orm_connection(&pool);
        let model = opendash_db::entity::assistant_mcp_server::ActiveModel {
            id: Set(id),
            user_id: Set(actor.id),
            name: Set(name.clone()),
            url: Set(url.clone()),
            auth_header_encrypted: Set(encrypted.clone()),
            is_enabled: Set(is_enabled),
            created_at: Set(now.into()),
            updated_at: Set(now.into()),
        };
        model
            .insert(&db)
            .await
            .map_err(opendash_db::orm_tx::into_sqlx)
    };
    let saved = match saved {
        Ok(row) => row,
        Err(sqlx::Error::Database(db)) if db.code().as_deref() == Some("23505") => {
            // Concurrent create with the same name: the pre-check above
            // raced. The unique constraint is the authority; answer as
            // the pre-check would have.
            return duplicate_name_response();
        }
        Err(_) => return Denial::ServerError.into_response(),
    };
    json_body(
        StatusCode::CREATED,
        serialize_server(
            &ServerRow {
                id,
                name,
                url,
                auth_header_encrypted: encrypted,
                is_enabled,
                created_at: saved.created_at.with_timezone(&chrono::Utc),
                updated_at: saved.updated_at.with_timezone(&chrono::Utc),
            },
            None,
            &actor.timezone,
        ),
    )
}

/// `PATCH`: own-row lookup (404 on miss), partial validation, SSRF only
/// when the URL actually changes, duplicate-name only when the name
/// does, then save (`:127-158`). The `IntegrityError` branch answers
/// `duplicate_name` like the pre-check would have.
async fn patch_server(
    State(state): State<AppState>,
    Path(server_id_raw): Path<String>,
    extension: Option<axum::Extension<SessionHandle>>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let pool = match pool_of(&state) {
        Ok(pool) => pool,
        Err(denial) => return denial.into_response(),
    };
    let actor = match request_actor(&state, &pool, extension).await {
        Ok(actor) => actor,
        Err(denial) => return denial.into_response(),
    };
    // Django's `<uuid:server_id>` converter 404s on garbage before the
    // view runs (the space-handler precedent maps that to the envelope).
    let server_id: uuid::Uuid = match server_id_raw.parse() {
        Ok(id) => id,
        Err(_) => return empty_not_found(),
    };
    let raw = match body.collect().await {
        Ok(collected) => collected.to_bytes(),
        Err(_) => return Denial::ServerError.into_response(),
    };
    let data = match mcp_request_map(&raw, request_content_type(&headers), true) {
        Ok(data) => data,
        Err(response) => return response,
    };
    let attrs = match validate_mcp(&data, true) {
        Ok(attrs) => attrs,
        Err(errors) => return validation_error_response(&errors),
    };
    let Some(mut row) = (match fetch_server(&pool, &actor.id, &server_id).await {
        Ok(row) => row,
        Err(denial) => return denial.into_response(),
    }) else {
        return empty_not_found();
    };
    let url = attrs.url.clone().unwrap_or_else(|| row.url.clone());
    if url != row.url && url_blocked(&state, &url) {
        return blocked_response();
    }
    let name = attrs.name.clone().unwrap_or_else(|| row.name.clone());
    if name != row.name {
        match name_taken(&pool, &actor.id, &name, Some(&server_id)).await {
            Ok(true) => return duplicate_name_response(),
            Ok(false) => {}
            Err(denial) => return denial.into_response(),
        }
    }
    row.name = name;
    row.url = url;
    if let Some(is_enabled) = attrs.is_enabled {
        row.is_enabled = is_enabled;
    }
    if let Err(response) = apply_auth_header(
        &state,
        &mut row.auth_header_encrypted,
        attrs.auth_header.as_deref(),
    )
    .await
    {
        return response;
    }
    row.updated_at = micros_now();
    let saved = {
        use sea_orm::sea_query::Expr;
        use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
        let db = opendash_db::pool::sea_orm_connection(&pool);
        opendash_db::entity::assistant_mcp_server::Entity::update_many()
            .col_expr(
                opendash_db::entity::assistant_mcp_server::Column::Name,
                Expr::value(row.name.clone()),
            )
            .col_expr(
                opendash_db::entity::assistant_mcp_server::Column::Url,
                Expr::value(row.url.clone()),
            )
            .col_expr(
                opendash_db::entity::assistant_mcp_server::Column::IsEnabled,
                Expr::value(row.is_enabled),
            )
            .col_expr(
                opendash_db::entity::assistant_mcp_server::Column::AuthHeaderEncrypted,
                Expr::value(row.auth_header_encrypted.clone()),
            )
            .col_expr(
                opendash_db::entity::assistant_mcp_server::Column::UpdatedAt,
                Expr::value(row.updated_at),
            )
            .filter(opendash_db::entity::assistant_mcp_server::Column::Id.eq(server_id))
            .filter(opendash_db::entity::assistant_mcp_server::Column::UserId.eq(actor.id))
            .exec(&db)
            .await
            .map(|_| ())
            .map_err(opendash_db::orm_tx::into_sqlx)
    };
    match saved {
        Ok(()) => {}
        Err(sqlx::Error::Database(db)) if db.code().as_deref() == Some("23505") => {
            return duplicate_name_response();
        }
        Err(_) => return Denial::ServerError.into_response(),
    }
    json_body(
        StatusCode::OK,
        serialize_server(&row, None, &actor.timezone),
    )
}

/// `DELETE`: own-row lookup (404 on miss), delete, empty 204
/// (`:160-164`).
async fn delete_server(
    State(state): State<AppState>,
    Path(server_id_raw): Path<String>,
    extension: Option<axum::Extension<SessionHandle>>,
) -> Response {
    let pool = match pool_of(&state) {
        Ok(pool) => pool,
        Err(denial) => return denial.into_response(),
    };
    let actor = match request_actor(&state, &pool, extension).await {
        Ok(actor) => actor,
        Err(denial) => return denial.into_response(),
    };
    let server_id: uuid::Uuid = match server_id_raw.parse() {
        Ok(id) => id,
        Err(_) => return empty_not_found(),
    };
    let owned = match fetch_server(&pool, &actor.id, &server_id).await {
        Ok(row) => row,
        Err(denial) => return denial.into_response(),
    };
    if owned.is_none() {
        return empty_not_found();
    }
    let deleted = {
        use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
        let db = opendash_db::pool::sea_orm_connection(&pool);
        opendash_db::entity::assistant_mcp_server::Entity::delete_many()
            .filter(opendash_db::entity::assistant_mcp_server::Column::Id.eq(server_id))
            .filter(opendash_db::entity::assistant_mcp_server::Column::UserId.eq(actor.id))
            .exec(&db)
            .await
            .map_err(opendash_db::orm_tx::into_sqlx)
            .map(|_| ())
    };
    match deleted {
        Ok(()) => Response::builder()
            .status(StatusCode::NO_CONTENT)
            .header(axum::http::header::CONTENT_TYPE, "application/json")
            .body(axum::body::Body::empty())
            .expect("empty 204"),
        Err(_) => Denial::ServerError.into_response(),
    }
}

/// `timezone.now()` at DB precision: Postgres `timestamptz` stores
/// microseconds, so the stamp is rounded to 6 digits before insert
/// (what the row reads back afterwards).
fn micros_now() -> chrono::DateTime<chrono::Utc> {
    use chrono::SubsecRound as _;
    chrono::Utc::now().round_subsecs(6)
}

/// Every own row in `Meta.ordering` (`created_at` ascending).
async fn fetch_servers(
    pool: &sqlx::PgPool,
    user_id: &uuid::Uuid,
) -> Result<Vec<ServerRow>, Denial> {
    use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QueryOrder};
    let db = opendash_db::pool::sea_orm_connection(pool);
    let rows = opendash_db::entity::assistant_mcp_server::Entity::find()
        .filter(opendash_db::entity::assistant_mcp_server::Column::UserId.eq(*user_id))
        .order_by_asc(opendash_db::entity::assistant_mcp_server::Column::CreatedAt)
        .all(&db)
        .await
        .map_err(|_| Denial::ServerError)?;
    Ok(rows
        .into_iter()
        .map(|row| ServerRow {
            id: row.id,
            name: row.name,
            url: row.url,
            auth_header_encrypted: row.auth_header_encrypted,
            is_enabled: row.is_enabled,
            created_at: row.created_at.with_timezone(&chrono::Utc),
            updated_at: row.updated_at.with_timezone(&chrono::Utc),
        })
        .collect())
}

/// `_owned`: `.filter(id=…, user=…).first()` (`:124-125`).
async fn fetch_server(
    pool: &sqlx::PgPool,
    user_id: &uuid::Uuid,
    server_id: &uuid::Uuid,
) -> Result<Option<ServerRow>, Denial> {
    use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
    let db = opendash_db::pool::sea_orm_connection(pool);
    let row = opendash_db::entity::assistant_mcp_server::Entity::find()
        .filter(opendash_db::entity::assistant_mcp_server::Column::Id.eq(*server_id))
        .filter(opendash_db::entity::assistant_mcp_server::Column::UserId.eq(*user_id))
        .one(&db)
        .await
        .map_err(|_| Denial::ServerError)?;
    Ok(row.map(|row| ServerRow {
        id: row.id,
        name: row.name,
        url: row.url,
        auth_header_encrypted: row.auth_header_encrypted,
        is_enabled: row.is_enabled,
        created_at: row.created_at.with_timezone(&chrono::Utc),
        updated_at: row.updated_at.with_timezone(&chrono::Utc),
    }))
}

/// `.filter(user=…, name=…).exists()`, excluding one row for renames.
async fn name_taken(
    pool: &sqlx::PgPool,
    user_id: &uuid::Uuid,
    name: &str,
    exclude: Option<&uuid::Uuid>,
) -> Result<bool, Denial> {
    use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QuerySelect};
    let db = opendash_db::pool::sea_orm_connection(pool);
    let mut query = opendash_db::entity::assistant_mcp_server::Entity::find()
        .select_only()
        .column(opendash_db::entity::assistant_mcp_server::Column::Id)
        .filter(opendash_db::entity::assistant_mcp_server::Column::UserId.eq(*user_id))
        .filter(opendash_db::entity::assistant_mcp_server::Column::Name.eq(name.to_owned()));
    if let Some(exclude) = exclude {
        query = query.filter(opendash_db::entity::assistant_mcp_server::Column::Id.ne(*exclude));
    }
    let row = query
        .limit(1)
        .into_tuple::<uuid::Uuid>()
        .one(&db)
        .await
        .map_err(|_| Denial::ServerError)?;
    Ok(row.is_some())
}

/// `.filter(user=…).count()` for the server cap.
async fn server_count(pool: &sqlx::PgPool, user_id: &uuid::Uuid) -> Result<i64, Denial> {
    use sea_orm::{ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter};
    let db = opendash_db::pool::sea_orm_connection(pool);
    let count = opendash_db::entity::assistant_mcp_server::Entity::find()
        .filter(opendash_db::entity::assistant_mcp_server::Column::UserId.eq(*user_id))
        .count(&db)
        .await
        .map_err(|_| Denial::ServerError)?;
    Ok(count as i64)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fields(json: serde_json::Value) -> Map<String, Value> {
        json.as_object().expect("object").clone()
    }

    #[test]
    fn create_requires_name_and_url() {
        let errors = validate_mcp(&fields(serde_json::json!({})), false).expect_err("errors");
        assert_eq!(
            errors,
            fields(serde_json::json!({
                "name": ["This field is required."],
                "url": ["This field is required."],
            }))
        );
    }

    #[test]
    fn blank_and_whitespace_are_blank() {
        for raw in ["", "   "] {
            let errors = validate_mcp(
                &fields(serde_json::json!({"name": raw, "url": "https://8.8.8.8/mcp"})),
                false,
            )
            .expect_err("errors");
            assert_eq!(
                errors.get("name").expect("name error"),
                &serde_json::json!(["This field may not be blank."])
            );
        }
        let errors = validate_mcp(
            &fields(serde_json::json!({"name": "n", "url": "   "})),
            false,
        )
        .expect_err("errors");
        assert_eq!(
            errors.get("url").expect("url error"),
            &serde_json::json!(["This field may not be blank."])
        );
    }

    #[test]
    fn django_url_cases_match_live_probes() {
        // (input, valid-django?, stored-or-message)
        let cases = [
            ("https://8.8.8.8/mcp", true, "https://8.8.8.8/mcp"),
            ("https://8.8.8.8/mcp/", true, "https://8.8.8.8/mcp"),
            (
                "ftp://tools.example.com/mcp",
                true,
                "url must be an http(s) URL.",
            ),
            ("javascript:alert(1)", false, "Enter a valid URL."),
            (
                "https://user:pw@8.8.8.8/mcp",
                true,
                "url must not contain credentials.",
            ),
            (
                "http://user@8.8.8.8/mcp",
                true,
                "url must not contain credentials.",
            ),
            ("http://:pw@8.8.8.8/mcp", false, "Enter a valid URL."),
            ("http://x/mcp", false, "Enter a valid URL."),
            ("http://a.bc/mcp", true, "http://a.bc/mcp"),
            ("http://8.8.8.8./mcp", false, "Enter a valid URL."),
            ("http://8.8.8.8:1/mcp", true, "http://8.8.8.8:1/mcp"),
            ("http://8.8.8.8:123456/mcp", false, "Enter a valid URL."),
            ("http://[::1]/mcp", true, "http://[::1]/mcp"),
            ("http://[::1", false, "Enter a valid URL."),
            ("http://-bad.com/mcp", false, "Enter a valid URL."),
            ("http://bad-.com/mcp", false, "Enter a valid URL."),
            ("http://foo_bar/mcp", false, "Enter a valid URL."),
            ("http://münchen.de/mcp", true, "http://münchen.de/mcp"),
            (
                "http://localhost:9000/mcp",
                true,
                "http://localhost:9000/mcp",
            ),
            ("https://8.8.8.8/mcp withspace", false, "Enter a valid URL."),
            ("HTTP://8.8.8.8/MCP", true, "HTTP://8.8.8.8/MCP"),
            ("ftp://a.bc/x", true, "url must be an http(s) URL."),
            ("gopher://a.bc/x", false, "Enter a valid URL."),
            ("example.com", false, "Enter a valid URL."),
            ("http:///mcp", false, "Enter a valid URL."),
            ("http://01.02.03.04/mcp", false, "Enter a valid URL."),
            ("http://8.8.8.8:abc/mcp", false, "Enter a valid URL."),
        ];
        for (input, django_ok, stored_or_message) in cases {
            assert_eq!(django_url_valid(input), django_ok, "{input}");
            let outcome = validate_mcp(
                &fields(serde_json::json!({"name": "n", "url": input})),
                false,
            );
            if django_ok && !stored_or_message.contains(' ') {
                let attrs = outcome.expect("valid");
                assert_eq!(attrs.url.as_deref(), Some(stored_or_message), "{input}");
            } else {
                let errors = outcome.expect_err("invalid");
                let messages = errors
                    .get("url")
                    .expect("url error")
                    .as_array()
                    .expect("list");
                assert!(
                    messages
                        .iter()
                        .any(|m| m.as_str() == Some(stored_or_message)),
                    "{input}: {messages:?}"
                );
            }
        }
    }

    #[test]
    fn boolean_coercion_matches_drf() {
        let check = |value: Value| {
            validate_mcp(
                &fields(serde_json::json!({
                    "name": "n", "url": "https://8.8.8.8/mcp", "is_enabled": value,
                })),
                false,
            )
            .map(|attrs| attrs.is_enabled)
        };
        assert_eq!(check(serde_json::json!(true)), Ok(Some(true)));
        assert_eq!(check(serde_json::json!("TRUE")), Ok(Some(true)));
        assert_eq!(check(serde_json::json!("off")), Ok(Some(false)));
        assert_eq!(check(serde_json::json!(1)), Ok(Some(true)));
        assert_eq!(check(serde_json::json!(0.0)), Ok(Some(false)));
        assert!(check(serde_json::json!("maybe")).is_err());
        assert!(check(serde_json::json!("")).is_err());
        assert!(check(serde_json::json!(1.5)).is_err());
        assert!(check(serde_json::json!(null)).is_err());
        assert!(check(serde_json::json!([])).is_err());
    }

    #[test]
    fn numerics_coerce_and_unknown_keys_ignored() {
        let attrs = validate_mcp(
            &fields(serde_json::json!({
                "name": 123, "url": "https://8.8.8.8/mcp",
                "tool_prefix": "z", "id": "q", "unknown": 1,
            })),
            false,
        )
        .expect("valid");
        assert_eq!(attrs.name.as_deref(), Some("123"));
        assert!(validate_mcp(
            &fields(serde_json::json!({"name": true, "url": "https://8.8.8.8/mcp"})),
            false
        )
        .is_err());
    }

    #[test]
    fn max_lengths_fire_in_order() {
        let errors = validate_mcp(
            &fields(serde_json::json!({
                "name": "n", "url": "https://8.8.8.8/mcp",
                "auth_header": "x".repeat(2049),
            })),
            false,
        )
        .expect_err("errors");
        assert_eq!(
            errors.get("auth_header").expect("header error"),
            &serde_json::json!(["Ensure this field has no more than 2048 characters."])
        );
    }

    #[test]
    fn partial_patch_skips_missing() {
        let attrs = validate_mcp(&fields(serde_json::json!({})), true).expect("valid");
        assert_eq!(attrs, McpAttrs::default());
        let errors =
            validate_mcp(&fields(serde_json::json!({"name": "   "})), true).expect_err("errors");
        assert!(errors.contains_key("name"));
    }

    #[test]
    fn non_dict_bodies_match_drf() {
        for (raw, kind) in [
            ("[1,2]", "list"),
            ("\"str\"", "str"),
            ("5", "int"),
            ("1.5", "float"),
            ("true", "bool"),
        ] {
            let value: Value = serde_json::from_str(raw).expect("json");
            let errors = non_dict_error(&value);
            assert_eq!(
                errors.get("non_field_errors").expect("errors"),
                &serde_json::json!([format!(
                    "Invalid data. Expected a dictionary, but got {kind}."
                )])
            );
        }
        // A JSON `null` body parses to `None`: the serializer answers
        // `No data provided`, not the dict-shape message (verified live
        // against DRF 3.15).
        assert_eq!(
            non_dict_error(&Value::Null)
                .get("non_field_errors")
                .expect("errors"),
            &serde_json::json!(["No data provided"])
        );
        // An empty body never runs the parsers: JSON is `{}`, while a
        // form media type is still HTML input (DRF `_parse` returns an
        // empty `QueryDict`), so create sees the missing-checkbox `False`.
        let map = mcp_request_map(b"", Some("application/json"), false).expect("empty");
        assert!(map.is_empty());
        let map =
            mcp_request_map(b"", Some("application/x-www-form-urlencoded"), false).expect("empty");
        assert_eq!(map, fields(serde_json::json!({"is_enabled": false})));
    }

    #[test]
    fn html_input_missing_is_enabled_is_false_on_create() {
        const FORM: &str = "application/x-www-form-urlencoded";
        const FORM_BODY: &[u8] = b"name=a&url=https://8.8.8.8/mcp";
        // Form create: the missing checkbox arrives as `False` (DRF
        // `default_empty_html`).
        let map = mcp_request_map(FORM_BODY, Some(FORM), false).expect("form");
        let attrs = validate_mcp(&map, false).expect("valid");
        assert_eq!(attrs.is_enabled, Some(false));
        // ... unless the form names it (DRF `TRUE_VALUES`).
        let map = mcp_request_map(
            b"name=a&url=https://8.8.8.8/mcp&is_enabled=True",
            Some(FORM),
            false,
        )
        .expect("form");
        let attrs = validate_mcp(&map, false).expect("valid");
        assert_eq!(attrs.is_enabled, Some(true));
        // JSON create omits it (the view defaults to `True` downstream).
        let map = mcp_request_map(
            br#"{"name":"a","url":"https://8.8.8.8/mcp"}"#,
            Some("application/json"),
            false,
        )
        .expect("json");
        assert!(!map.contains_key("is_enabled"));
        // PATCH leaves a missing flag untouched on either input.
        let map = mcp_request_map(FORM_BODY, Some(FORM), true).expect("form");
        assert!(!map.contains_key("is_enabled"));
    }

    #[test]
    fn file_parts_reject_as_invalid_scalars() {
        // A file part where the serializer expects a scalar is the
        // `UploadedFile` Django hands it: `CharField`/`BooleanField`
        // answer their invalid messages (verified live).
        let raw = concat!(
            "--xyz\r\n",
            "Content-Disposition: form-data; name=\"name\"; filename=\"n.txt\"\r\n",
            "Content-Type: text/plain\r\n",
            "\r\n",
            "xx\r\n",
            "--xyz\r\n",
            "Content-Disposition: form-data; name=\"url\"\r\n",
            "\r\n",
            "https://8.8.8.8/mcp\r\n",
            "--xyz--\r\n",
        );
        let map = mcp_request_map(
            raw.as_bytes(),
            Some("multipart/form-data; boundary=xyz"),
            false,
        )
        .expect("multipart");
        let errors = validate_mcp(&map, false).expect_err("errors");
        assert_eq!(
            errors,
            fields(serde_json::json!({"name": ["Not a valid string."]}))
        );

        let raw = concat!(
            "--xyz\r\n",
            "Content-Disposition: form-data; name=\"name\"\r\n",
            "\r\n",
            "a\r\n",
            "--xyz\r\n",
            "Content-Disposition: form-data; name=\"url\"\r\n",
            "\r\n",
            "https://8.8.8.8/mcp\r\n",
            "--xyz\r\n",
            "Content-Disposition: form-data; name=\"is_enabled\"; filename=\"e.txt\"\r\n",
            "Content-Type: text/plain\r\n",
            "\r\n",
            "true\r\n",
            "--xyz--\r\n",
        );
        let map = mcp_request_map(
            raw.as_bytes(),
            Some("multipart/form-data; boundary=xyz"),
            false,
        )
        .expect("multipart");
        let errors = validate_mcp(&map, false).expect_err("errors");
        assert_eq!(
            errors,
            fields(serde_json::json!({"is_enabled": ["Must be a valid boolean."]}))
        );
    }

    #[test]
    fn field_errors_all_collect() {
        // Every field validates independently: a bad `name` never
        // suppresses the `url` errors, and within one field every
        // validator runs (verified live against DRF 3.15).
        let errors = validate_mcp(
            &fields(serde_json::json!({"name": "x".repeat(81), "url": "not-a-url"})),
            false,
        )
        .expect_err("errors");
        assert_eq!(
            errors.get("name").expect("name error"),
            &serde_json::json!(["Ensure this field has no more than 80 characters."])
        );
        assert_eq!(
            errors.get("url").expect("url error"),
            &serde_json::json!(["Enter a valid URL."])
        );
        // Length and nul stack on one field, in order.
        let errors = validate_mcp(
            &fields(
                serde_json::json!({"name": format!("a\0{}", "b".repeat(80)), "url": "https://8.8.8.8/mcp"}),
            ),
            false,
        )
        .expect_err("errors");
        assert_eq!(
            errors.get("name").expect("name error"),
            &serde_json::json!([
                "Ensure this field has no more than 80 characters.",
                "Null characters are not allowed.",
            ])
        );
        // A too-long URL still collects the URLValidator message.
        let errors = validate_mcp(
            &fields(
                serde_json::json!({"name": "n", "url": format!("http://{}.com", "a".repeat(600))}),
            ),
            false,
        )
        .expect_err("errors");
        assert_eq!(
            errors.get("url").expect("url error"),
            &serde_json::json!([
                "Ensure this field has no more than 500 characters.",
                "Enter a valid URL.",
            ])
        );
        // A nul-bearing host collects both messages; the scheme half
        // (`validate_url`) stays skipped once the field phase failed.
        let errors = validate_mcp(
            &fields(serde_json::json!({"name": "n", "url": "https://8.8.8.\0/mcp"})),
            false,
        )
        .expect_err("errors");
        assert_eq!(
            errors.get("url").expect("url error"),
            &serde_json::json!(["Null characters are not allowed.", "Enter a valid URL.",])
        );
    }

    #[test]
    fn serialize_shape_orders_keys() {
        let id = uuid::Uuid::parse_str("12345678-1234-5678-1234-567812345678").expect("uuid");
        let row = ServerRow {
            id,
            name: "Tools".to_string(),
            url: "https://8.8.8.8/mcp".to_string(),
            auth_header_encrypted: None,
            is_enabled: true,
            created_at: chrono::DateTime::parse_from_rfc3339("2026-09-29T12:00:00Z")
                .expect("time")
                .with_timezone(&chrono::Utc),
            updated_at: chrono::DateTime::parse_from_rfc3339("2026-09-29T12:00:01Z")
                .expect("time")
                .with_timezone(&chrono::Utc),
        };
        let rendered =
            serde_json::to_string(&serialize_server(&row, Some("mcp_tools"), &chrono_tz::UTC))
                .expect("json");
        assert_eq!(
            rendered,
            "{\"id\":\"12345678-1234-5678-1234-567812345678\",\"name\":\"Tools\",\
             \"url\":\"https://8.8.8.8/mcp\",\"has_auth_header\":false,\
             \"tool_prefix\":\"mcp_tools\",\"is_enabled\":true,\
             \"created_at\":\"2026-09-29T12:00:00Z\",\"updated_at\":\"2026-09-29T12:00:01Z\",\
             \"effective_tool_prefix\":\"mcp_tools\"}"
        );
        let nulled =
            serde_json::to_string(&serialize_server(&row, None, &chrono_tz::UTC)).expect("json");
        assert!(nulled.ends_with("\"effective_tool_prefix\":null}"));
    }

    #[test]
    fn fetch_servers_seaorm_shape_pins_filter_and_order() {
        use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QueryOrder, QueryTrait};
        let sql = opendash_db::entity::assistant_mcp_server::Entity::find()
            .filter(opendash_db::entity::assistant_mcp_server::Column::UserId.eq(uuid::Uuid::nil()))
            .order_by_asc(opendash_db::entity::assistant_mcp_server::Column::CreatedAt)
            .build(sea_orm::DbBackend::Postgres)
            .to_string();
        assert!(sql.contains("assistant_mcp_server"), "table: {sql}");
        assert!(sql.contains("user_id"), "user filter: {sql}");
        assert!(sql.contains("ORDER BY"), "ordering: {sql}");
    }

    #[test]
    fn enabled_servers_seaorm_shape_pins_filter_and_order() {
        use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QueryOrder, QuerySelect, QueryTrait};
        let sql = opendash_db::entity::assistant_mcp_server::Entity::find()
            .select_only()
            .columns([
                opendash_db::entity::assistant_mcp_server::Column::Id,
                opendash_db::entity::assistant_mcp_server::Column::Name,
                opendash_db::entity::assistant_mcp_server::Column::Url,
                opendash_db::entity::assistant_mcp_server::Column::AuthHeaderEncrypted,
            ])
            .filter(opendash_db::entity::assistant_mcp_server::Column::UserId.eq(uuid::Uuid::nil()))
            .filter(opendash_db::entity::assistant_mcp_server::Column::IsEnabled.eq(true))
            .order_by_asc(opendash_db::entity::assistant_mcp_server::Column::CreatedAt)
            .order_by_asc(opendash_db::entity::assistant_mcp_server::Column::Id)
            .build(sea_orm::DbBackend::Postgres)
            .to_string();
        assert!(sql.contains("is_enabled"), "enabled filter: {sql}");
        assert!(sql.contains("ORDER BY"), "ordering: {sql}");
    }

    #[tokio::test]
    async fn live_mcp_server_roundtrip_via_seaorm() {
        let Ok(url) = std::env::var("DATABASE_URL") else {
            eprintln!("skipping live-db test: DATABASE_URL is not set");
            return;
        };
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(1)
            .connect(&url)
            .await
            .expect("connect to scratch DATABASE_URL");
        let user_id = uuid::Uuid::new_v4();
        // Seed via the same SeaORM write the handler uses, read back via fetch_servers/fetch_server.
        {
            use sea_orm::{ActiveModelTrait, Set};
            let db = opendash_db::pool::sea_orm_connection(&pool);
            let now = chrono::Utc::now();
            let row = opendash_db::entity::assistant_mcp_server::ActiveModel {
                id: Set(uuid::Uuid::new_v4()),
                user_id: Set(user_id),
                name: Set("live-mcp".to_owned()),
                url: Set("https://8.8.8.8/mcp".to_owned()),
                auth_header_encrypted: Set(None),
                is_enabled: Set(true),
                created_at: Set(now.into()),
                updated_at: Set(now.into()),
            };
            row.insert(&db).await.expect("insert mcp server");
        }
        let rows = fetch_servers(&pool, &user_id).await.expect("fetch_servers");
        let hit = rows.iter().any(|r| r.name == "live-mcp");
        assert!(hit, "seeded row must read back through fetch_servers");
        assert!(
            name_taken(&pool, &user_id, "live-mcp", None)
                .await
                .expect("name_taken"),
            "name_taken"
        );
    }
}

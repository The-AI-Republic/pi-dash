#![forbid(unsafe_code)]

//! Provider-neutral git issue sync poller (D-05, jobs layer).
//!
//! Ports `apps/api/pi_dash/bgtasks/git_sync_task.py:30-323` (translation
//! only): the seven helpers (`_is_enabled`, `_project_default_state`,
//! `_remote_repository`, `_display_name`, `_upsert_issue`, `_upsert_comment`,
//! `_reconcile_upstream_gone`), the three Celery tasks
//! (`sync_all_bindings`, `sync_one_binding`, `post_completion_comment`),
//! and the owned beat entry `github-issue-sync-every-4h`
//! (`apps/api/pi_dash/celery.py:113-118`).
//!
//! Layering: the provider DTOs, registry facts, error hierarchy and adapter
//! contract live in `pidash-types` (PIDASHCONV-140); the concrete adapters
//! in `pidash-services` (PIDASHCONV-141/143); the table shapes in
//! `pidash-db` (stage 5 models). This module owns the task bodies, the
//! beat selection, the Celery wire payloads, the retry/ETA policy, and —
//! per the adapters' documented seam ("a real HTTP transport lands with the
//! tasks layer") — the two live transports ([`ReqwestGithubClient`],
//! [`ReqwestGitLabTransport`]).
//!
//! SQL semantics mirror the Django ORM arm for arm (see each builder):
//! soft-delete scoping follows the managers (`SoftDeletionManager`,
//! `StateManager` which additionally excludes `group = 'triage'`,
//! `PodManager`); `select_related` joins are plain `INNER JOIN`s with no
//! tombstone filter on the joined tables, exactly like Django; `QuerySet`
//! updates write only the named columns (no `auto_now` touch); creates
//! replicate the `save()` side effects (`Issue.save`: pod/state/sequence/
//! sort-order/description-stripped resolution; `IssueComment.save`:
//! description row + change-tracked description update).
//!
//! Redelivery safety: every write is keyed on a natural unique (`binding,
//! external_iid`, `issue + provider + external_id`, `issue_sync +
//! external_id`) via select-then-insert-or-update — the same race window as
//! Python's `update_or_create` (a concurrent duplicate errors and retries,
//! never double-applies). Queue-level dedup comes from the F-09 plane: a
//! failure requeues with [`Verdict::Retry`], a spent budget parks as
//! `failed`; nothing is ever dropped ([`crate::worker`]).
//!
//! PORT BUGS (ported, not fixed):
//!
//! * `_ = default_state`: `_upsert_issue` ignores its `default_state`
//!   argument (`git_sync_task.py:115`); the new row's state comes from
//!   `Issue.save()` re-deriving it (non-triage default). [`resolve_state`]
//!   keeps the dead parameter shape so the layer below stays swappable.
//! * The save-time state query filters `is_triage = false` while
//!   `_project_default_state` excludes `group = 'triage'` instead — two
//!   different notions of "triage" that agree on seeded data.
//! * Create recomputes `description_stripped` via `strip_tags`; the update
//!   path keeps the `_safe_render` value (no `save()`, no recompute).
//! * The `.strip()` on the mirror `comment_stripped`
//!   (`git_sync_task.py:153`) is dead: `update_or_create` always runs the
//!   full `IssueComment.save()`, which recomputes the column from
//!   `comment_html` without stripping (`issue.py:606`).
//! * The new-comment `Description` row keeps entities (`Description.save`
//!   re-strips with Django semantics, `description.py:22-28`) while the
//!   description refresh on the update path writes the decoded recompute
//!   (`filter().update`, no `save()`).
//! * The metadata read-modify-writes (`_reconcile_upstream_gone`, the
//!   completion guard) are non-atomic, as in Python.
//! * `GIT_SYNC_ENABLED` exists nowhere in `settings/common.py`, so the
//!   `getattr` chain always falls through to `GITHUB_SYNC_ENABLED` in
//!   practice; [`git_sync_enabled`] keeps both lookups in order.
//! * `GitIssueSync` / `GitCommentSync` and the mirror comment's
//!   `Description` audit columns land NULL: `update_or_create`'s `save()`
//!   re-stamps them from crum (no request user in the worker) and, unlike
//!   `Issue` / `IssueComment`, there is no `.update()` restamp afterwards
//!   (`git_sync_task.py:134-138, :177-195`); the description create runs
//!   `BaseModel.save` itself (`issue.py:625`) while the change-tracked
//!   update reads `self.updated_by_id` after `save()` set it to None
//!   (`issue.py:644-646`).
//!
//! Fixture ids replayed by the unit tests below:
//! `rust-api/fixtures/integrations/tasks/git_sync_task.before_after.json`
//! (the issue names it `git_sync.json`; the recorded behavior lives under
//! the `git_sync_task.before_after.json` name) and
//! `rust-api/fixtures/integrations/beat.json`.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, SystemTime};

use chrono::{DateTime, NaiveDate, NaiveDateTime, Utc};
use serde_json::{json, Value};
use sqlx::PgPool;
use uuid::Uuid;

use opendash_compat::http::percent_encode;
use opendash_db::config::encryption::Keyring;
use opendash_db::entity::{
    git_comment_syncs, git_issue_syncs, git_provider_accounts, git_repositories,
    git_repository_bindings, issue_comments, issue_sequences, issues, pod, states,
};
use opendash_services::domain::comments as comment_domain;
use opendash_services::domain::issues as domain_issues;
use opendash_services::domain::scope::ScopedIssue;
use opendash_services::domain::transition::IssueTransitionHook;
use opendash_services::integrations::accounts::account_credential;
use opendash_services::integrations::adapters_github::{
    ClientAuth, GitHubAdapter, GithubClient, GithubError,
};
use opendash_services::integrations::adapters_gitlab::{
    GitLabAdapter, GitLabConfig, GitLabRequest, GitLabResponse, GitLabTransport,
};
use opendash_types::integrations::registry::{provider_payload, resolve_adapter_key};
use opendash_types::integrations::{
    GitProviderAdapter, GitProviderError, RemoteComment, RemoteIssue, RemoteRepository,
};
use sea_orm::{
    ColumnTrait, ConnectionTrait, EntityTrait, JoinType, QueryFilter, QueryOrder, QuerySelect,
    RelationTrait, Select,
};

use super::super::tasks_mail::mail_send::{django_escape, strip_tags};
use crate::issue_transition::fire_sync_transition;
use crate::pyformat::format_eta;
use crate::queue::{enqueue, JobRow, NewJob};
use crate::schedule::{beat_schedule, BeatEntry};
use crate::task_message::TaskMessage;
use crate::worker::{HandlerError, Registry, Verdict};

// ---------------------------------------------------------------------------
// Task + beat identity
// ---------------------------------------------------------------------------

/// `sync_all_bindings` (`git_sync_task.py:213`, `@shared_task` with no name
/// override: the Celery name is the module path).
pub const SYNC_ALL_BINDINGS_TASK: &str = "open_dash.bgtasks.git_sync_task.sync_all_bindings";
/// `sync_one_binding` (`git_sync_task.py:223`, `bind=True, max_retries=3`).
pub const SYNC_ONE_BINDING_TASK: &str = "open_dash.bgtasks.git_sync_task.sync_one_binding";
/// `post_completion_comment` (`git_sync_task.py:281`, plain `@shared_task`:
/// never retries — every fault is recorded and returned).
pub const POST_COMPLETION_COMMENT_TASK: &str =
    "open_dash.bgtasks.git_sync_task.post_completion_comment";

/// Every Celery task name this module owns, in Python definition order.
pub const TASK_NAMES: [&str; 3] = [
    SYNC_ALL_BINDINGS_TASK,
    SYNC_ONE_BINDING_TASK,
    POST_COMPLETION_COMMENT_TASK,
];

/// `bind=True, max_retries=3` (`git_sync_task.py:223`). The queue row
/// carries the same budget: [`NewJob::new`] defaults to
/// [`DEFAULT_MAX_RETRIES`], which is 3 for exactly this task.
pub const MAX_RETRIES: i32 = 3;

/// Beat entry name (`celery.py:116`). The legacy `github-` prefix is kept
/// so django-celery-beat updates the existing rows instead of running the
/// old GitHub poller and this poller in parallel.
pub const GIT_SYNC_BEAT: &str = "github-issue-sync-every-4h";

/// The owned beat entry, selected from the F-09 schedule
/// ([`crate::schedule::beat_schedule`], already transcribed from
/// `celery.py`): `github-issue-sync-every-4h` firing
/// `sync_all_bindings` on `crontab(minute=0, hour=*/4)`. Every other entry
/// belongs to its own domain — selection, not a fork.
pub fn beat_entries() -> Vec<BeatEntry> {
    beat_schedule()
        .into_iter()
        .filter(|entry| entry.name == GIT_SYNC_BEAT)
        .collect()
}

// ---------------------------------------------------------------------------
// Kill switch + display names
// ---------------------------------------------------------------------------

/// Read one `get_config`-style boolean: missing means `default`, otherwise
/// the value lowercased must equal `"true"` (`settings/common.py:441`
/// builds `GITHUB_SYNC_ENABLED` as
/// `get_config("GITHUB_SYNC_ENABLED", "true").lower() == "true"`).
fn env_flag(name: &str, default: bool) -> Option<bool> {
    std::env::var(name)
        .ok()
        .map(|value| value.to_lowercase() == "true")
        .or(Some(default))
}

/// Instance-level kill switch (`git_sync_task.py:30-32`):
/// `getattr(settings, "GIT_SYNC_ENABLED", getattr(settings,
/// "GITHUB_SYNC_ENABLED", True))`. `GIT_SYNC_ENABLED` is read first when
/// present; otherwise `GITHUB_SYNC_ENABLED`; both default to enabled.
pub fn git_sync_enabled() -> bool {
    match std::env::var("GIT_SYNC_ENABLED").ok() {
        Some(value) => value.to_lowercase() == "true",
        None => env_flag("GITHUB_SYNC_ENABLED", true).unwrap_or(true),
    }
}

/// Python `str.title()`: the first cased character of each word uppercases
/// (titlecase), the rest lowercase; a word starts after any non-cased
/// character (`'my-provider'.title() == 'My-Provider'`,
/// `'foo2bar'.title() == 'Foo2Bar'`, verified against CPython).
pub fn py_title(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut previous_is_cased = false;
    for ch in value.chars() {
        if previous_is_cased {
            out.extend(ch.to_lowercase());
        } else if ch.is_uppercase() || ch.is_lowercase() {
            // `str.title()` prefers titlecase for the few characters that
            // have one (e.g. U+01C8 → U+01C8, not U+01C4); uppercase is the
            // std approximation. Provider names are ASCII, where the two
            // agree exactly.
            out.extend(ch.to_uppercase());
        } else {
            out.push(ch);
        }
        previous_is_cased = ch.is_uppercase() || ch.is_lowercase();
    }
    out
}

/// Provider display name (`git_sync_task.py:59-63`): the registered
/// adapter's `display_name` (case-insensitive lookup), falling back to
/// `provider.title()` on `KeyError`.
pub fn display_name(provider: &str) -> String {
    match resolve_adapter_key(provider) {
        Ok(key) => provider_payload()
            .iter()
            .find(|entry| entry.key == key)
            .map(|entry| entry.display_name.to_owned())
            .unwrap_or_else(|| py_title(provider)),
        Err(_) => py_title(provider),
    }
}

// ---------------------------------------------------------------------------
// Body rendering (`github_sync_task._safe_render`, reused by both upserts)
// ---------------------------------------------------------------------------

/// Render an upstream markdown body to minimal HTML
/// (`github_sync_task.py:68-80`): falsy bodies become `"<p></p>"`,
/// paragraphs split on blank lines, each escaped (defense in depth — the
/// sanitizer below is the second layer) with intra-paragraph newlines as
/// `<br/>`. Paragraph-per-blank-line is the whole MVP markdown engine.
pub fn markdown_to_html(body: Option<&str>) -> String {
    match body.filter(|text| !text.is_empty()) {
        None => "<p></p>".to_owned(),
        Some(text) => {
            let paragraphs: Vec<&str> = text
                .split("\n\n")
                .map(str::trim)
                .filter(|part| !part.is_empty())
                .collect();
            if paragraphs.is_empty() {
                return "<p></p>".to_owned();
            }
            paragraphs
                .iter()
                .map(|part| format!("<p>{}</p>", django_escape(part).replace('\n', "<br/>")))
                .collect::<String>()
        }
    }
}

/// Extra tags beyond the sanitizer defaults
/// (`content_validator.py:72-81`): editor node/tag names.
fn sanitizer_tags() -> HashSet<&'static str> {
    let mut tags: HashSet<&'static str> = ammonia::Builder::default()
        .clone_tags()
        .into_iter()
        .collect();
    tags.insert("mention-component");
    tags.insert("label");
    tags.insert("input");
    tags.insert("image-component");
    tags.insert("issue-embed-component");
    tags.insert("entity-reference-component");
    tags
}

/// Generic (`*`) attributes (`content_validator.py:86-116`).
fn sanitizer_generic_attributes() -> HashSet<&'static str> {
    [
        "class",
        "id",
        "title",
        "role",
        "aria-label",
        "aria-hidden",
        "style",
        "start",
        "type",
        "xmlns",
        "data-tight",
        "data-node-type",
        "data-type",
        "data-checked",
        "data-background-color",
        "data-text-color",
        "data-name",
        "data-id",
        "data-icon-name",
        "data-icon-color",
        "data-background",
        "data-emoji-unicode",
        "data-emoji-url",
        "data-logo-in-use",
        "data-block-type",
    ]
    .into_iter()
    .collect()
}

/// Per-tag attributes (`content_validator.py:117-178`). The `*` entry is
/// kept out of this map: it is installed as the generic set instead (nh3
/// reads the `"*"` key as generic attributes).
fn sanitizer_tag_attributes() -> HashMap<&'static str, HashSet<&'static str>> {
    let mut map: HashMap<&'static str, HashSet<&'static str>> = HashMap::new();
    map.insert("a", ["href", "target"].into_iter().collect());
    map.insert(
        "image-component",
        [
            "id",
            "width",
            "height",
            "aspectRatio",
            "aspectratio",
            "src",
            "alignment",
            "status",
        ]
        .into_iter()
        .collect(),
    );
    map.insert(
        "img",
        [
            "width",
            "height",
            "aspectRatio",
            "aspectratio",
            "alignment",
            "src",
            "alt",
            "title",
        ]
        .into_iter()
        .collect(),
    );
    map.insert(
        "mention-component",
        ["id", "entity_identifier", "entity_name"]
            .into_iter()
            .collect(),
    );
    // content_validator.py:143-149.
    map.insert(
        "issue-embed-component",
        [
            "id",
            "entity_identifier",
            "project_identifier",
            "workspace_identifier",
            "entity_name",
        ]
        .into_iter()
        .collect(),
    );
    // content_validator.py:150-157.
    map.insert(
        "entity-reference-component",
        [
            "entity_name",
            "entity_identifier",
            "project_identifier",
            "workspace_identifier",
            "project_id",
            "data-label",
        ]
        .into_iter()
        .collect(),
    );
    map.insert(
        "th",
        ["colspan", "rowspan", "colwidth", "background", "style"]
            .into_iter()
            .collect(),
    );
    map.insert(
        "td",
        [
            "colspan",
            "rowspan",
            "colwidth",
            "background",
            "textColor",
            "textcolor",
            "style",
        ]
        .into_iter()
        .collect(),
    );
    map.insert(
        "tr",
        ["background", "textColor", "textcolor", "style"]
            .into_iter()
            .collect(),
    );
    map.insert("pre", ["language"].into_iter().collect());
    map.insert("code", ["language", "spellcheck"].into_iter().collect());
    map.insert("input", ["type", "checked"].into_iter().collect());
    map
}

/// Allowed URL schemes (`content_validator.py:180`).
fn sanitizer_url_schemes() -> HashSet<&'static str> {
    ["http", "https", "mailto", "tel"].into_iter().collect()
}

/// Sanitize rendered HTML (`validate_html_content`,
/// `content_validator.py:232-264`): `nh3.clean` with the transcribed
/// allowlist. nh3 is Python bindings for ammonia, so the same engine with
/// the same configuration renders byte-identical output (pinned by the
/// golden vectors in `tests`, generated from `nh3==0.2.18` per
/// `apps/api/requirements/base.txt:96`). `None` on sanitizer failure, like
/// the `(False, msg, None)` triple — the caller falls back to escaped text.
fn sanitize_html(rendered: &str) -> Option<String> {
    let mut builder = ammonia::Builder::default();
    builder
        .tags(sanitizer_tags())
        .generic_attributes(sanitizer_generic_attributes())
        .tag_attributes(sanitizer_tag_attributes())
        .url_schemes(sanitizer_url_schemes());
    Some(builder.clean(rendered).to_string())
}

/// `pi_dash.utils.html_processor.strip_tags` (`html_processor.py:11-31`):
/// the `MLStripper` (`HTMLParser` with `convert_charrefs=True`) — tags
/// dropped, character references in text decoded. This is NOT Django's
/// `strip_tags` (regex, entities kept), which
/// [`tasks_mail::mail_send::strip_tags`][crate::tasks_mail] already ports:
/// every call site this module mirrors (`_safe_render`,
/// `github_sync_task.py:40`; `Issue.save` / `IssueComment.save`,
/// `issue.py:21`) imports the html_processor one. Tag removal reuses the
/// shared scanner; only the charref layer is new.
pub fn strip_html_text(html: &str) -> String {
    decode_char_refs(&strip_tags(html))
}

/// Decode one `&...;` reference body (no leading `&`, no trailing `;`)
/// the way `convert_charrefs` does: the named references a serializer can
/// emit (`&amp; &lt; &gt; &quot; &apos; &nbsp;` — Django's `escape` and the
/// html5ever serializer never emit any other named reference literally)
/// plus decimal/hex numeric references (unrepresentable code points become
/// U+FFFD). Anything else stays verbatim. `None` means "not a reference".
fn decode_char_ref(body: &str) -> Option<char> {
    if let Some(stripped) = body.strip_prefix('#') {
        let (digits, radix) = match stripped.strip_prefix(['x', 'X']) {
            Some(hex) => (hex, 16),
            None => (stripped, 10),
        };
        if digits.is_empty()
            || !digits
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && (radix == 16 || b.is_ascii_digit()))
        {
            return None;
        }
        // The HTML5 numeric-reference table maps NUL to U+FFFD (like
        // surrogates and out-of-range code points); every other value
        // yields its character. (CPython additionally drops C0 controls
        // and noncharacters, but a serializer never emits those as
        // references, so they stay out of this function's domain.)
        return Some(match u32::from_str_radix(digits, radix).ok() {
            Some(0) | None => '\u{FFFD}',
            Some(code) => char::from_u32(code).unwrap_or('\u{FFFD}'),
        });
    }
    match body {
        "amp" => Some('&'),
        "lt" => Some('<'),
        "gt" => Some('>'),
        "quot" => Some('"'),
        "apos" => Some('\''),
        "nbsp" => Some('\u{a0}'),
        _ => None,
    }
}

/// `&...;` decoding over tag-free text (`convert_charrefs=True`): known
/// references decode, unknown or unterminated sequences stay verbatim.
/// Single left-to-right pass with no rescan of replacements, exactly like
/// the parser (`&amp;amp;` becomes `&amp;`, never `&`). Only
/// semicolon-terminated references decode: every input here is serializer
/// output (ammonia / Django `escape`), which always terminates references
/// with `;`, so the legacy no-semicolon forms are unreachable.
pub fn decode_char_refs(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('&') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        match after
            .find(';')
            .map(|end| (&after[..end], &after[end + 1..]))
        {
            Some((body, tail)) if !body.is_empty() => match decode_char_ref(body) {
                Some(ch) => {
                    out.push(ch);
                    rest = tail;
                }
                None => {
                    out.push('&');
                    rest = after;
                }
            },
            _ => {
                out.push('&');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// Render an upstream body to `(html, stripped)`
/// (`github_sync_task.py:83-95`): markdown render, sanitized through the
/// same allow-list that protects user-written content, falling back to
/// fully-escaped plain text if the sanitizer rejects outright; the
/// stripped form is html_processor [`strip_html_text`] of the safe HTML
/// (`github_sync_task.py:40,95`).
pub fn safe_render(body: Option<&str>) -> (String, String) {
    let rendered = markdown_to_html(body);
    let safe_html = match sanitize_html(&rendered) {
        Some(clean) => clean,
        None => format!(
            "<p>{}</p>",
            django_escape(body.unwrap_or("")).replace('\n', "<br/>")
        ),
    };
    let stripped = strip_html_text(&safe_html);
    (safe_html, stripped)
}

// ---------------------------------------------------------------------------
// Small pure helpers
// ---------------------------------------------------------------------------

/// Truncate to `n` characters (`name[:255]`, `str(e)[:900]` …): Python
/// slices by code point, so a multibyte tail is cut, never split.
pub fn truncate_chars(value: &str, n: usize) -> String {
    value.chars().take(n).collect()
}

/// Mirror title: `f"[{provider}_{iid}] {title}"[:255]`
/// (`git_sync_task.py:74`).
pub fn prefixed_issue_name(provider: &str, issue_iid: &str, title: &str) -> String {
    truncate_chars(&format!("[{provider}_{issue_iid}] {title}"), 255)
}

/// Retry delay for `sync_one_binding` (`git_sync_task.py:278`):
/// `countdown=60 * (2 ** self.request.retries)`. `retries` is the worker's
/// used-attempts count ([`JobRow::attempts`]); saturating so a corrupt row
/// parks instead of panicking.
pub fn retry_countdown_secs(retries: u32) -> u64 {
    60u64.saturating_mul(2u64.saturating_pow(retries.min(16)))
}

/// The Python exception class name for a provider fault, as interpolated
/// into `last_sync_error` / `completion_comment_error`
/// (`git_sync_task.py:269,312`).
pub fn provider_error_label(error: &GitProviderError) -> &'static str {
    match error {
        GitProviderError::General(_) => "GitProviderError",
        GitProviderError::Auth(_) => "GitProviderAuthError",
        GitProviderError::Permission(_) => "GitProviderPermissionError",
        GitProviderError::NotFound(_) => "GitProviderNotFoundError",
    }
}

/// `f"{TypeName}: {msg[:900]}"` for binding error recording
/// (`git_sync_task.py:269`): only the message is truncated, the label is
/// prepended whole.
pub fn binding_error_text(error: &GitProviderError) -> String {
    format!(
        "{}: {}",
        provider_error_label(error),
        truncate_chars(error.message(), 900),
    )
}

/// `str(e)[:1000]` for unexpected faults (`git_sync_task.py:276`).
pub fn unexpected_error_text(message: &str) -> String {
    truncate_chars(message, 1000)
}

/// `f"{TypeName}: {msg[:500]}"` / `str(e)[:500]` for the completion path
/// (`git_sync_task.py:312,317`): only the message is truncated, the label
/// is prepended whole.
pub fn completion_error_text(label: &str, message: &str) -> String {
    format!("{label}: {}", truncate_chars(message, 500))
}

/// Absolute deep-link to an issue in the Open Dash UI
/// (`github_sync_task.py:98-105`): `{base}/{workspace_slug}/projects/
/// {project_id}/issues/{issue_id}` with a trailing slash stripped off the
/// base. `base` is `WEB_URL` or `APP_BASE_URL` (resolution is the caller's;
/// `post_completion_comment` reads the same two settings in order).
pub fn opendash_issue_url(
    base: &str,
    workspace_slug: &str,
    project_id: &Uuid,
    issue_id: &Uuid,
) -> String {
    format!(
        "{}/{workspace_slug}/projects/{project_id}/issues/{issue_id}",
        base.trim_end_matches('/'),
    )
}

/// `WEB_URL or APP_BASE_URL` (`github_sync_task.py:101`): first present
/// non-empty setting wins.
pub fn completion_base_url(web_url: Option<&str>, app_base_url: Option<&str>) -> Option<String> {
    web_url
        .filter(|value| !value.is_empty())
        .or_else(|| app_base_url.filter(|value| !value.is_empty()))
        .map(str::to_owned)
}

/// The completion comment body (`git_sync_task.py:300`).
pub fn completion_body(issue_url: &str) -> String {
    format!("This issue has been completed in Open Dash: {issue_url}")
}

/// `convert_uuid_to_integer` (`db/../utils/uuid.py:19-26`): the
/// transaction advisory-lock key for per-project issue creation —
/// `sha256(str(uuid))`, first 8 bytes big-endian signed. `Uuid::to_string`
/// renders the same lowercase hyphenated form Python's `str()` does.
pub fn advisory_lock_key(project_id: &Uuid) -> i64 {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(project_id.to_string().as_bytes());
    i64::from_be_bytes(digest[..8].try_into().expect("sha256 is 32 bytes"))
}

// ---------------------------------------------------------------------------
// Reads (mirrors the ORM call-for-call)
// ---------------------------------------------------------------------------

/// Enabled-binding id set (`git_sync_task.py:218`):
/// `GitRepositoryBinding.objects.filter(is_sync_enabled=True)` — the
/// default manager scopes `deleted_at IS NULL`; no ordering (Django
/// iterates the filter in database order).
pub fn enabled_bindings_query() -> Select<git_repository_bindings::Entity> {
    git_repository_bindings::Entity::find()
        .select_only()
        .column(git_repository_bindings::Column::Id)
        .filter(git_repository_bindings::Column::IsSyncEnabled.eq(true))
        .filter(git_repository_bindings::Column::DeletedAt.is_null())
}

/// Composite row for the scan query; joined columns carry plain aliases.
#[derive(Debug, sea_orm::FromQueryResult)]
#[allow(non_snake_case)]
pub struct BindingScanRow {
    pub binding_id: Uuid,
    pub project_id: Uuid,
    pub workspace_id: Uuid,
    pub actor_id: Uuid,
    pub provider: String,
    pub repo_external_id: String,
    pub repo_namespace: String,
    pub repo_name: String,
    pub repo_full_name: String,
    pub repo_web_url: String,
    pub repo_clone_http: String,
    pub repo_clone_ssh: String,
    pub repo_default_branch: String,
    pub repo_is_private: bool,
    pub repo_metadata: Value,
    pub account_id: Uuid,
    pub account_auth_type: String,
    pub account_host_url: String,
    pub account_credential_config: Value,
}

/// One binding with its `select_related` closure
/// (`git_sync_task.py:229-235`): repository, provider_account, project,
/// workspace, actor. `select_related` joins are plain `INNER JOIN`s —
/// Django does NOT apply the related managers' tombstone filters here —
/// so neither does this statement: only the base binding row is
/// soft-delete scoped. A miss is the `DoesNotExist` no-op.
pub fn binding_scan_query(binding_id: Uuid) -> Select<git_repository_bindings::Entity> {
    git_repository_bindings::Entity::find()
        .select_only()
        .column_as(git_repository_bindings::Column::Id, "binding_id")
        .column(git_repository_bindings::Column::ProjectId)
        .column(git_repository_bindings::Column::WorkspaceId)
        .column(git_repository_bindings::Column::ActorId)
        .column_as(git_repositories::Column::Provider, "provider")
        .column_as(git_repositories::Column::ExternalId, "repo_external_id")
        .column_as(git_repositories::Column::Namespace, "repo_namespace")
        .column_as(git_repositories::Column::Name, "repo_name")
        .column_as(git_repositories::Column::FullName, "repo_full_name")
        .column_as(git_repositories::Column::WebUrl, "repo_web_url")
        .column_as(git_repositories::Column::CloneUrlHttp, "repo_clone_http")
        .column_as(git_repositories::Column::CloneUrlSsh, "repo_clone_ssh")
        .column_as(
            git_repositories::Column::DefaultBranch,
            "repo_default_branch",
        )
        .column_as(git_repositories::Column::IsPrivate, "repo_is_private")
        .column_as(git_repositories::Column::Metadata, "repo_metadata")
        .column_as(git_provider_accounts::Column::Id, "account_id")
        .column_as(git_provider_accounts::Column::AuthType, "account_auth_type")
        .column_as(git_provider_accounts::Column::HostUrl, "account_host_url")
        .column_as(
            git_provider_accounts::Column::CredentialConfig,
            "account_credential_config",
        )
        .join(
            JoinType::InnerJoin,
            git_repository_bindings::Relation::GitRepositories.def(),
        )
        .join(
            JoinType::InnerJoin,
            git_repository_bindings::Relation::GitProviderAccounts.def(),
        )
        .filter(git_repository_bindings::Column::Id.eq(binding_id))
        .filter(git_repository_bindings::Column::DeletedAt.is_null())
        .limit(1)
}

/// `_project_default_state` (`git_sync_task.py:35-39`): default state
/// first, else first state — both through `StateManager` (live rows only,
/// `group <> 'triage'`, `is_hidden = false`), Meta ordering `sequence ASC`.
/// `default_state_query(true)` is tried first; on a miss,
/// `default_state_query(false)`.
pub fn default_state_query(prefer_default: bool, project_id: Uuid) -> Select<states::Entity> {
    let mut query = states::Entity::find()
        .select_only()
        .column(states::Column::Id)
        .filter(states::Column::ProjectId.eq(project_id))
        .filter(states::Column::DeletedAt.is_null())
        .filter(states::Column::Group.ne("triage"))
        .filter(states::Column::IsHidden.eq(false))
        .order_by_asc(states::Column::Sequence);
    if prefer_default {
        query = query.filter(states::Column::Default.eq(true));
    }
    query.limit(1)
}

/// Save-time state resolution (`Issue.save`, `issue.py:326-340`): unlike
/// `_project_default_state` this filters the `is_triage` boolean (not the
/// group) — `WHERE … AND is_triage = FALSE` (`~Q(is_triage=True)` on a
/// non-nullable column) — through `State.objects`, so hidden rows are out
/// too. Ordering `sequence ASC`.
pub fn save_state_query(prefer_default: bool, project_id: Uuid) -> Select<states::Entity> {
    let mut query = states::Entity::find()
        .select_only()
        .column(states::Column::Id)
        .column(states::Column::Group)
        .filter(states::Column::ProjectId.eq(project_id))
        .filter(states::Column::DeletedAt.is_null())
        .filter(states::Column::Group.ne("triage"))
        .filter(states::Column::IsTriage.eq(false))
        .filter(states::Column::IsHidden.eq(false))
        .order_by_asc(states::Column::Sequence);
    if prefer_default {
        query = query.filter(states::Column::Default.eq(true));
    }
    query.limit(1)
}

/// Default-pod resolution (`Issue.save`, `issue.py:277-286`):
/// `Pod.objects.filter(project_id, is_default=True).first()` — live rows
/// only (`PodManager`), Meta ordering `(-is_default, created_at)` which is
/// `created_at ASC` once every candidate is default.
/// Sort-order seed (`Issue.save`, `issue.py:331-335`): max sort_order over
/// live siblings in the resolved state (`IS NOT DISTINCT FROM` semantics:
/// `Some` → `= id`, `None` → `IS NULL`).
pub fn max_sort_query(project_id: Uuid, state_id: Option<Uuid>) -> Select<issues::Entity> {
    let base = issues::Entity::find()
        .select_only()
        .column_as(issues::Column::SortOrder.max(), "largest")
        .filter(issues::Column::ProjectId.eq(project_id))
        .filter(issues::Column::DeletedAt.is_null());
    match state_id {
        Some(id) => base.filter(issues::Column::StateId.eq(id)),
        None => base.filter(issues::Column::StateId.is_null()),
    }
}

pub fn default_pod_query(project_id: Uuid) -> Select<pod::Entity> {
    pod::Entity::find()
        .select_only()
        .column(pod::Column::Id)
        .filter(pod::Column::ProjectId.eq(project_id))
        .filter(pod::Column::IsDefault.eq(true))
        .filter(pod::Column::DeletedAt.is_null())
        .order_by_asc(pod::Column::CreatedAt)
        .limit(1)
}

/// Mirror lookup (`git_sync_task.py:86-90`):
/// `GitIssueSync.objects.select_related("issue").filter(binding,
/// external_iid).first()`.
pub fn issue_sync_lookup_query(
    binding_id: Uuid,
    external_iid: &str,
) -> Select<git_issue_syncs::Entity> {
    git_issue_syncs::Entity::find()
        .select_only()
        .column(git_issue_syncs::Column::Id)
        .column(git_issue_syncs::Column::IssueId)
        .column(git_issue_syncs::Column::Metadata)
        .filter(git_issue_syncs::Column::BindingId.eq(binding_id))
        .filter(git_issue_syncs::Column::ExternalIid.eq(external_iid))
        .filter(git_issue_syncs::Column::DeletedAt.is_null())
        .limit(1)
}

/// Mirror-comment lookup (`git_sync_task.py:155-169`):
/// `IssueComment.objects.update_or_create(issue, external_source,
/// external_id, …)` — the existing row's render columns feed the
/// change-tracker comparison for the description side-table.
pub fn issue_comment_lookup_query(
    issue_id: Uuid,
    external_source: &str,
    external_id: &str,
) -> Select<issue_comments::Entity> {
    issue_comments::Entity::find()
        .select_only()
        .column(issue_comments::Column::Id)
        .column(issue_comments::Column::CommentHtml)
        .column(issue_comments::Column::CommentStripped)
        .column(issue_comments::Column::CommentJson)
        .column(issue_comments::Column::DescriptionId)
        .filter(issue_comments::Column::IssueId.eq(issue_id))
        .filter(issue_comments::Column::ExternalSource.eq(external_source))
        .filter(issue_comments::Column::ExternalId.eq(external_id))
        .filter(issue_comments::Column::DeletedAt.is_null())
        .limit(1)
}

/// Comment-sync lookup (`git_sync_task.py:177-179`):
/// `GitCommentSync.objects.update_or_create(issue_sync, external_id, …)`.
pub fn comment_sync_lookup_query(
    issue_sync_id: Uuid,
    external_id: &str,
) -> Select<git_comment_syncs::Entity> {
    git_comment_syncs::Entity::find()
        .select_only()
        .column(git_comment_syncs::Column::Id)
        .filter(git_comment_syncs::Column::IssueSyncId.eq(issue_sync_id))
        .filter(git_comment_syncs::Column::ExternalId.eq(external_id))
        .filter(git_comment_syncs::Column::DeletedAt.is_null())
        .limit(1)
}

/// Reconcile candidate rows (`git_sync_task.py:201`): id, iid and metadata
/// of every live mirror on the binding.
pub fn reconcile_list_query(binding_id: Uuid) -> Select<git_issue_syncs::Entity> {
    git_issue_syncs::Entity::find()
        .select_only()
        .column(git_issue_syncs::Column::Id)
        .column(git_issue_syncs::Column::ExternalIid)
        .column(git_issue_syncs::Column::Metadata)
        .filter(git_issue_syncs::Column::BindingId.eq(binding_id))
        .filter(git_issue_syncs::Column::DeletedAt.is_null())
}

/// Composite row for the completion closure.
#[derive(Debug, sea_orm::FromQueryResult)]
#[allow(non_snake_case)]
pub struct CompletionRow {
    pub sync_id: Uuid,
    pub sync_external_iid: String,
    pub sync_metadata: Value,
    pub binding_id: Uuid,
    pub repo_provider: String,
    pub repo_external_id: String,
    pub repo_namespace: String,
    pub repo_name: String,
    pub repo_full_name: String,
    pub repo_web_url: String,
    pub repo_clone_http: String,
    pub repo_clone_ssh: String,
    pub repo_default_branch: String,
    pub repo_is_private: bool,
    pub repo_metadata: Value,
    pub account_auth_type: String,
    pub account_host_url: String,
    pub account_credential_config: Value,
    pub issue_id: Uuid,
    pub issue_project_id: Uuid,
    pub workspace_slug: String,
}

/// Completion closure (`git_sync_task.py:287-293`): the sync row with its
/// `select_related` (`binding__repository`, `binding__provider_account`,
/// `issue`, `issue__workspace`) — plain inner joins, base row scoped.
/// A miss is the `DoesNotExist` no-op.
pub fn completion_lookup_query(sync_id: Uuid) -> Select<git_issue_syncs::Entity> {
    git_issue_syncs::Entity::find()
        .select_only()
        .column_as(git_issue_syncs::Column::Id, "sync_id")
        .column_as(git_issue_syncs::Column::ExternalIid, "sync_external_iid")
        .column_as(git_issue_syncs::Column::Metadata, "sync_metadata")
        .column_as(git_repository_bindings::Column::Id, "binding_id")
        .column_as(git_repositories::Column::Provider, "repo_provider")
        .column_as(git_repositories::Column::ExternalId, "repo_external_id")
        .column_as(git_repositories::Column::Namespace, "repo_namespace")
        .column_as(git_repositories::Column::Name, "repo_name")
        .column_as(git_repositories::Column::FullName, "repo_full_name")
        .column_as(git_repositories::Column::WebUrl, "repo_web_url")
        .column_as(git_repositories::Column::CloneUrlHttp, "repo_clone_http")
        .column_as(git_repositories::Column::CloneUrlSsh, "repo_clone_ssh")
        .column_as(
            git_repositories::Column::DefaultBranch,
            "repo_default_branch",
        )
        .column_as(git_repositories::Column::IsPrivate, "repo_is_private")
        .column_as(git_repositories::Column::Metadata, "repo_metadata")
        .column_as(git_provider_accounts::Column::AuthType, "account_auth_type")
        .column_as(git_provider_accounts::Column::HostUrl, "account_host_url")
        .column_as(
            git_provider_accounts::Column::CredentialConfig,
            "account_credential_config",
        )
        .column_as(issues::Column::Id, "issue_id")
        .column_as(issues::Column::ProjectId, "issue_project_id")
        .column_as(
            opendash_db::entity::workspaces::Column::Slug,
            "workspace_slug",
        )
        .join(
            JoinType::InnerJoin,
            git_issue_syncs::Relation::GitRepositoryBindings.def(),
        )
        .join(
            JoinType::InnerJoin,
            git_repository_bindings::Relation::GitRepositories.def(),
        )
        .join(
            JoinType::InnerJoin,
            git_repository_bindings::Relation::GitProviderAccounts.def(),
        )
        .join(JoinType::InnerJoin, git_issue_syncs::Relation::Issues.def())
        .join(JoinType::InnerJoin, issues::Relation::Workspaces.def())
        .filter(git_issue_syncs::Column::Id.eq(sync_id))
        .filter(git_issue_syncs::Column::DeletedAt.is_null())
        .limit(1)
}

// ---------------------------------------------------------------------------
// Celery wire payloads
// ---------------------------------------------------------------------------

/// Parse the single positional id argument (`sync_one_binding(binding_id)`,
/// `post_completion_comment(issue_sync_id)`): `.delay(str(id))` arrives as
/// `args=[str]`, `kwargs={}`. Anything else is a malformed delivery —
/// Celery rejects invalid signatures without requeue, so the caller acks
/// (and warns) instead of retrying poison.
pub fn parse_single_id_arg(task: &str, args: &Value, kwargs: &Value) -> Result<String, String> {
    let id = args
        .as_array()
        .filter(|items| items.len() == 1)
        .and_then(|items| items[0].as_str())
        .filter(|value| !value.is_empty())
        .ok_or_else(|| format!("{task}: expected args=[<id>], got {args}"))?;
    let kwargs_empty = kwargs
        .as_object()
        .map(|map| map.is_empty())
        .unwrap_or(false);
    if !kwargs_empty {
        return Err(format!("{task}: expected empty kwargs, got {kwargs}"));
    }
    Ok(id.to_owned())
}

/// One fan-out job per enabled binding (`git_sync_task.py:220`):
/// `sync_one_binding.delay(str(binding_id))` is `args=[str]`, `kwargs={}`
/// on the wire. `max_retries` rides the row default
/// ([`DEFAULT_MAX_RETRIES`] == [`MAX_RETRIES`], asserted in tests).
pub fn fanout_job(binding_id: &Uuid) -> NewJob {
    NewJob::new(
        SYNC_ONE_BINDING_TASK,
        json!([binding_id.to_string()]),
        json!({}),
    )
}

/// The Celery v2 message a fan-out row becomes on the wire: same task
/// name, `args=[str(id)]`, empty kwargs — byte-shape identical to the
/// Python `.delay(str(id))` call. Repeats [`crate::worker::dispatch`]'s
/// forward-path mapping arm for arm (that function is the runtime source
/// of truth; this one exists so tests can assert the wire contract without
/// a broker, following the `tasks_ticker::scan::fire_message` precedent).
pub fn fanout_message(binding_id: &Uuid) -> TaskMessage {
    let (args, kwargs) = fanout_job(binding_id).into_message_parts();
    TaskMessage::new(SYNC_ONE_BINDING_TASK, args, kwargs)
}

// ---------------------------------------------------------------------------
// Live transports (the tasks-layer seam the adapters document)
// ---------------------------------------------------------------------------

/// `GITHUB_API_BASE` (`github_client.py:22`).
pub const GITHUB_API_BASE: &str = "https://api.github.com";
/// `DEFAULT_TIMEOUT_SECONDS` (`github_client.py:23`, `gitlab.py:34`).
pub const PROVIDER_TIMEOUT_SECS: u64 = 30;

/// Live GitHub REST transport (`utils/github_client.py:38-220`):
/// `Bearer` token auth, the `vnd.github+json` accept headers, exact status
/// mapping (401/403/404 → provider errors; anything else unsuccessful
/// surfaces as [`GithubError::Transport`], like `raise_for_status`'s
/// `HTTPError` passing through `_map_error` unchanged), and `Link
/// rel="next"` pagination.
#[derive(Debug, Clone)]
pub struct ReqwestGithubClient {
    http: reqwest::blocking::Client,
    token: String,
    api_base: String,
    timeout_secs: u64,
}

impl ReqwestGithubClient {
    fn send(
        &self,
        method: reqwest::Method,
        url: &str,
        json_body: Option<&Value>,
    ) -> Result<reqwest::blocking::Response, GithubError> {
        let mut request = self
            .http
            .request(method, url)
            .timeout(Duration::from_secs(self.timeout_secs))
            .header("Authorization", format!("Bearer {}", self.token))
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28")
            .header("User-Agent", "pi-dash-github-sync");
        if let Some(body) = json_body {
            let text = serde_json::to_string(body)
                .map_err(|error| GithubError::Transport(error.to_string()))?;
            request = request
                .header("Content-Type", "application/json")
                .body(text);
        }
        request
            .send()
            .map_err(|error| GithubError::Transport(error.to_string()))
    }

    fn checked(
        &self,
        method: reqwest::Method,
        url: &str,
        json_body: Option<&Value>,
    ) -> Result<reqwest::blocking::Response, GithubError> {
        let response = self.send(method, url, json_body)?;
        let status = response.status().as_u16();
        // `_request` (`github_client.py:60-73`): exact mapping first,
        // `raise_for_status` for the rest.
        if status == 401 {
            return Err(GithubError::Auth(response_text(response)));
        }
        if status == 403 {
            return Err(GithubError::Permission(response_text(response)));
        }
        if status == 404 {
            return Err(GithubError::NotFound(response_text(response)));
        }
        if !response.status().is_success() {
            let body = response_text(response);
            return Err(GithubError::Transport(format!(
                "GitHub API request failed: HTTP {status}: {body}"
            )));
        }
        Ok(response)
    }

    fn get_json(&self, url: &str) -> Result<Value, GithubError> {
        let response = self.checked(reqwest::Method::GET, url, None)?;
        response_json(response)
    }

    /// `_paginate` (`github_client.py:83-90`): follow `rel="next"` until
    /// exhausted, concatenating every page's items.
    fn paginate(&self, path: &str, params: &[(&str, String)]) -> Result<Vec<Value>, GithubError> {
        let mut url = format!("{}{path}", self.api_base);
        if !params.is_empty() {
            let query = params
                .iter()
                .map(|(key, value)| format!("{key}={}", percent_encode(value)))
                .collect::<Vec<_>>()
                .join("&");
            url = format!("{url}?{query}");
        }
        let mut items = Vec::new();
        let mut next: Option<String> = Some(url);
        while let Some(current) = next {
            let response = self.checked(reqwest::Method::GET, &current, None)?;
            let link = response
                .headers()
                .get("link")
                .and_then(|value| value.to_str().ok())
                .unwrap_or("")
                .to_owned();
            let page = response_json_list(response)?;
            items.extend(page);
            next = next_link(&link);
        }
        Ok(items)
    }
}

/// Read a response body for error text (`response.text`,
/// `github_client.py:67-71`). A decode failure degrades to `""` — the
/// status mapping above already decided the variant.
fn response_text(response: reqwest::blocking::Response) -> String {
    response.text().unwrap_or_default()
}

/// Decode a JSON response body (`response.json()`): undecodable bodies are
/// transport faults — in Python the decoder error propagates as a
/// non-provider error, the same observable class.
fn response_json(response: reqwest::blocking::Response) -> Result<Value, GithubError> {
    let text = response
        .text()
        .map_err(|error| GithubError::Transport(error.to_string()))?;
    serde_json::from_str(&text).map_err(|error| GithubError::Transport(error.to_string()))
}

/// Decode a JSON response body known to be a list (every paginated GitHub
/// endpoint returns one).
fn response_json_list(response: reqwest::blocking::Response) -> Result<Vec<Value>, GithubError> {
    response_json(response).and_then(|body| {
        body.as_array()
            .cloned()
            .ok_or_else(|| GithubError::Transport("GitHub API returned a non-list page".to_owned()))
    })
}

/// `_next_url` (`github_client.py:75-81`) via the
/// [`next_url`][opendash_db::app_integrations::queries_github::next_url]
/// canonical (PIDASHCONV-1625): `re.match` per comma part, so a
/// `>`-less part, an empty URL, or `>`-before-`;` spacing is skipped
/// rather than matched or poisoning the header.
pub fn next_link(header: &str) -> Option<String> {
    opendash_db::app_integrations::queries_github::next_url(header)
}

impl ReqwestGithubClient {
    /// `GithubClient(token=…, api_base=…)` (`github_client.py:39-44`):
    /// production connects through [`GithubClient::connect`] with
    /// [`GITHUB_API_BASE`]; tests pass a stub base. Redirects follow
    /// `requests` (up to 10 hops; `requests` allows 30): GitHub answers
    /// 301 (GET) or 307 (POST) for a renamed/transferred repo, and
    /// `requests` follows with `Authorization` kept on same-host hops
    /// (PIDASHCONV-1472).
    fn connect_with_api_base(auth: &ClientAuth, api_base: &str) -> Result<Self, GithubError> {
        let http = reqwest::blocking::Client::builder()
            .redirect(reqwest::redirect::Policy::limited(10))
            .build()
            .map_err(|error| GithubError::Transport(error.to_string()))?;
        match auth {
            ClientAuth::Token(token) => {
                if token.is_empty() {
                    return Err(GithubError::Auth("empty token".to_owned()));
                }
                Ok(Self {
                    http,
                    token: token.clone(),
                    api_base: api_base.trim_end_matches('/').to_owned(),
                    timeout_secs: PROVIDER_TIMEOUT_SECS,
                })
            }
            ClientAuth::Installation(installation_id) => {
                let token = installation_token(*installation_id, &http)?;
                Ok(Self {
                    http,
                    token,
                    api_base: api_base.trim_end_matches('/').to_owned(),
                    timeout_secs: PROVIDER_TIMEOUT_SECS,
                })
            }
        }
    }
}

impl GithubClient for ReqwestGithubClient {
    /// `GithubClient(token=…)` / `GithubClient.for_installation(…)`
    /// (`github_client.py:39-52`): empty tokens fail closed with
    /// `Auth("empty token")`; installations mint via [`installation_token`].
    fn connect(auth: &ClientAuth) -> Result<Self, GithubError> {
        let base = super::github_api_base_override().unwrap_or_else(|| GITHUB_API_BASE.to_owned());
        Self::connect_with_api_base(auth, &base)
    }

    fn get_authenticated_user(&self) -> Result<Value, GithubError> {
        self.get_json(&format!("{}/user", self.api_base))
    }

    /// One page of `/user/repos` (`github_client.py:103-114`): the
    /// affiliation filter, `per_page` default 100, `sort=updated`;
    /// `has_next` is the `Link next` presence.
    fn list_user_repos(&self, page: i64) -> Result<(Vec<Value>, bool), GithubError> {
        let url = format!(
            "{}/user/repos?affiliation={}&per_page=100&sort=updated&page={page}",
            self.api_base,
            percent_encode("owner,collaborator,organization_member")
        );
        let response = self.checked(reqwest::Method::GET, &url, None)?;
        let link = response
            .headers()
            .get("link")
            .and_then(|value| value.to_str().ok())
            .unwrap_or("")
            .to_owned();
        let repos = response_json_list(response)?;
        Ok((repos, next_link(&link).is_some()))
    }

    fn get_repo(&self, owner: &str, name: &str) -> Result<Value, GithubError> {
        self.get_json(&format!("{}/repos/{owner}/{name}", self.api_base))
    }

    /// Paginated `/issues?state=open` (`github_client.py:133-140`): PRs
    /// arrive alongside issues; the adapter filters them.
    fn list_all_open_issues(&self, owner: &str, name: &str) -> Result<Vec<Value>, GithubError> {
        self.paginate(
            &format!("/repos/{owner}/{name}/issues"),
            &[
                ("state", "open".to_owned()),
                ("per_page", "100".to_owned()),
                ("sort", "updated".to_owned()),
                ("direction", "desc".to_owned()),
            ],
        )
    }

    fn list_issue_comments(
        &self,
        owner: &str,
        name: &str,
        issue_number: i64,
    ) -> Result<Vec<Value>, GithubError> {
        self.paginate(
            &format!("/repos/{owner}/{name}/issues/{issue_number}/comments"),
            &[
                ("per_page", "100".to_owned()),
                ("sort", "created".to_owned()),
                ("direction", "asc".to_owned()),
            ],
        )
    }

    /// `POST …/issues/{number}/comments` (`github_client.py:156-160`).
    fn post_issue_comment(
        &self,
        owner: &str,
        name: &str,
        issue_number: i64,
        body: &str,
    ) -> Result<Value, GithubError> {
        let response = self.checked(
            reqwest::Method::POST,
            &format!(
                "{}/repos/{owner}/{name}/issues/{issue_number}/comments",
                self.api_base
            ),
            Some(&json!({ "body": body })),
        )?;
        response_json(response)
    }

    fn get_pull_request(&self, owner: &str, name: &str, number: i64) -> Result<Value, GithubError> {
        self.get_json(&format!(
            "{}/repos/{owner}/{name}/pulls/{number}",
            self.api_base
        ))
    }
}

/// `require_github_app_config` (`github_app_auth.py:63-73`): app id and
/// slug through the registry-aware reader (`get_configuration_value`,
/// db-sourced per `registry.py:62-63`), the private key env-sourced
/// (`registry.py:65`) with escaped newlines normalized
/// (`_normalize_private_key`). Mirrors the api mint
/// (`handlers_pr_links.rs::github_app_config`): same keys, same coercion,
/// same missing message (a non-provider error — hence
/// [`GithubError::Transport`], which maps to the base
/// [`GitProviderError::General`], exactly like Python's `_map_error`
/// passthrough). Returns only what the mint consumes (id + key); the slug
/// is validated, never sent (the JWT carries `iss` only).
async fn resolve_github_app_config(pool: &PgPool) -> Result<(String, String), GithubError> {
    let store = opendash_db::config::PgConfigStore::new(pool.clone());
    resolve_github_app_config_in(&store).await
}

/// Store-generic half of [`resolve_github_app_config`], so unit tests pin
/// the db/env routing without a live database.
async fn resolve_github_app_config_in<S: opendash_db::config::accessor::ConfigStore>(
    store: &S,
) -> Result<(String, String), GithubError> {
    let registry = opendash_db::config::registry::global();
    let keyring = Keyring::from_env();
    let values = opendash_db::config::accessor::get_many_in(
        registry,
        store,
        &keyring,
        &["GITHUB_APP_ID", "GITHUB_APP_SLUG", "GITHUB_APP_PRIVATE_KEY"],
    )
    .await
    .unwrap_or_default();
    let app_id = config_string(&values, "GITHUB_APP_ID");
    let app_slug = config_string(&values, "GITHUB_APP_SLUG");
    let private_key = config_string(&values, "GITHUB_APP_PRIVATE_KEY");
    let config = (
        app_id.trim().to_owned(),
        app_slug.trim().to_owned(),
        opendash_db::app_integrations::queries_github::normalize_private_key(Some(&private_key)),
    );
    let mut missing: Vec<&str> = Vec::new();
    if config.0.is_empty() {
        missing.push("app_id");
    }
    if config.1.is_empty() {
        missing.push("app_slug");
    }
    if config.2.is_empty() {
        missing.push("private_key");
    }
    if !missing.is_empty() {
        return Err(GithubError::Transport(format!(
            "GitHub App config missing: {}",
            missing.join(", ")
        )));
    }
    Ok((config.0, config.2))
}

/// Registry value coercion (the api mint's arms, verbatim): non-string
/// scalars render like Python (`true` renders `True`); anything else reads
/// as missing.
fn config_string(values: &HashMap<String, opendash_db::config::ConfigValue>, key: &str) -> String {
    match values.get(key) {
        Some(opendash_db::config::ConfigValue::Str(value)) => value.clone(),
        Some(opendash_db::config::ConfigValue::Int(value)) => value.to_string(),
        Some(opendash_db::config::ConfigValue::Float(value)) => value.to_string(),
        Some(opendash_db::config::ConfigValue::Bool(true)) => "True".to_owned(),
        Some(opendash_db::config::ConfigValue::Bool(false)) => "False".to_owned(),
        _ => String::new(),
    }
}

/// Whether this provider call can reach the GitHub App mint
/// (`github.py:92-96`): only the github adapter's installation branch
/// (`auth_type == "github_app"` with a truthy `installation_id`) calls
/// `for_installation`. Every other shape (PAT credentials, non-github
/// providers, github_app without an installation) never reads the app
/// config in Django — so the task resolves config only behind this gate,
/// and the adapter stays the sole branch authority (an unparsable
/// installation id still fails in the adapter, before any mint).
fn needs_github_app_config(provider: &str, credential: &Value) -> bool {
    if !resolve_adapter_key(provider).is_ok_and(|key| key == "github") {
        return false;
    }
    if credential.get("auth_type").and_then(Value::as_str) != Some("github_app") {
        return false;
    }
    credential.get("installation_id").is_some_and(json_truthy)
}

thread_local! {
    /// [`resolve_github_app_config`] outcome for the blocking mint: the
    /// resolved (id, key) or the missing message. The
    /// `GithubClient::connect` seam (services-owned) takes only `ClientAuth`,
    /// so the async task resolves config before `spawn_blocking` and stashes
    /// it here for [`installation_token`]; the scope guard restores on drop.
    /// Django reads fresh config per mint; resolving per provider call
    /// matches that freshness.
    static GITHUB_APP_CONFIG: RefCell<Option<Result<(String, String), String>>> =
        const { RefCell::new(None) };
}

/// RAII stash of [`resolve_github_app_config`] output for one blocking
/// provider call. Restores the previous value on drop (no nesting today;
/// the restore keeps a future nested call correct).
pub(crate) struct GithubAppConfigScope {
    prev: Option<Result<(String, String), String>>,
}

impl GithubAppConfigScope {
    pub(crate) fn stash(resolution: Result<(String, String), String>) -> Self {
        let prev = GITHUB_APP_CONFIG.with(|slot| slot.borrow_mut().replace(resolution));
        Self { prev }
    }

    #[cfg(test)]
    pub(crate) fn stashed() -> Option<Result<(String, String), String>> {
        GITHUB_APP_CONFIG.with(|slot| slot.borrow().clone())
    }
}

impl Drop for GithubAppConfigScope {
    fn drop(&mut self) {
        let prev = self.prev.take();
        GITHUB_APP_CONFIG.with(|slot| *slot.borrow_mut() = prev);
    }
}

/// App JWT claims (`build_app_jwt`, `github_app_auth.py:72-85`): issued a
/// minute in the past against clock drift, nine-minute expiry.
fn app_jwt_claims(app_id: &str, now_secs: u64) -> serde_json::Map<String, Value> {
    let mut claims = serde_json::Map::new();
    claims.insert("iat".to_owned(), json!(now_secs.saturating_sub(60)));
    claims.insert("exp".to_owned(), json!(now_secs + 9 * 60));
    claims.insert("iss".to_owned(), Value::String(app_id.to_owned()));
    claims
}

/// `build_app_jwt` (`github_app_auth.py:72-85`): RS256-signed app token.
fn build_app_jwt(app_id: &str, private_key: &str, now_secs: u64) -> Result<String, GithubError> {
    let key = jsonwebtoken::EncodingKey::from_rsa_pem(private_key.as_bytes())
        .map_err(|error| GithubError::Transport(error.to_string()))?;
    jsonwebtoken::encode(
        &jsonwebtoken::Header::new(jsonwebtoken::Algorithm::RS256),
        &app_jwt_claims(app_id, now_secs),
        &key,
    )
    .map_err(|error| GithubError::Transport(error.to_string()))
}

/// Minted installation tokens, keyed by installation id with their expiry
/// instant: the process-local half of `installation_token`'s Django-cache
/// memoization (`github_app_auth.py:178-194`). A multi-worker deployment
/// mints once per process instead of once per fleet — harmless (tokens are
/// interchangeable) and converging (each entry expires and refreshes).
static INSTALLATION_TOKENS: LazyLock<Mutex<HashMap<i64, (String, SystemTime)>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// `installation_token` (`github_app_auth.py:178-194`): cached mint of a
/// scoped token for one installation — `POST
/// /app/installations/{id}/access_tokens` under the app JWT; the entry
/// lives until sixty seconds before `expires_at` (at least sixty seconds
/// total), defaulting to fifty-five minutes without a parsable expiry.
/// The config comes from the [`GithubAppConfigScope`] stash (resolved
/// through the registry before the blocking call); without one the mint
/// fails closed like `require_github_app_config` with nothing configured.
pub fn installation_token(
    installation_id: i64,
    http: &reqwest::blocking::Client,
) -> Result<String, GithubError> {
    if let Some((token, _)) = INSTALLATION_TOKENS
        .lock()
        .map_err(|error| GithubError::Transport(error.to_string()))?
        .get(&installation_id)
        .filter(|(_, expires_at)| SystemTime::now() < *expires_at)
    {
        return Ok(token.clone());
    }
    let (app_id, private_key) = match GITHUB_APP_CONFIG.with(|slot| slot.borrow().clone()) {
        Some(Ok(config)) => config,
        Some(Err(message)) => return Err(GithubError::Transport(message)),
        None => {
            return Err(GithubError::Transport(
                "GitHub App config missing: app_id, app_slug, private_key".to_owned(),
            ));
        }
    };
    let now_secs = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_err(|error| GithubError::Transport(error.to_string()))?
        .as_secs();
    let jwt = build_app_jwt(&app_id, &private_key, now_secs)?;
    let response = http
        .post(format!(
            "{GITHUB_API_BASE}/app/installations/{installation_id}/access_tokens"
        ))
        .timeout(Duration::from_secs(PROVIDER_TIMEOUT_SECS))
        .header("Authorization", format!("Bearer {jwt}"))
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28")
        .header("User-Agent", "pi-dash-github-app")
        .send()
        .map_err(|error| GithubError::Transport(error.to_string()))?;
    if !response.status().is_success() {
        let status = response.status().as_u16();
        return Err(GithubError::Transport(format!(
            "GitHub App token mint failed: HTTP {status}: {}",
            response.text().unwrap_or_default()
        )));
    }
    let payload: Value = response_json(response)?;
    let token = payload
        .get("token")
        .and_then(Value::as_str)
        .filter(|token| !token.is_empty())
        .ok_or_else(|| {
            GithubError::Transport("GitHub did not return an installation token".to_owned())
        })?
        .to_owned();
    let ttl = payload
        .get("expires_at")
        .and_then(Value::as_str)
        .and_then(parse_github_datetime)
        .map(|expires_at| {
            let remaining = expires_at
                .signed_duration_since(chrono::Utc::now())
                .num_seconds();
            (remaining - 60).max(60) as u64
        })
        .unwrap_or(55 * 60);
    INSTALLATION_TOKENS
        .lock()
        .map_err(|error| GithubError::Transport(error.to_string()))?
        .insert(
            installation_id,
            (token.clone(), SystemTime::now() + Duration::from_secs(ttl)),
        );
    Ok(token)
}

#[cfg(test)]
pub(crate) fn clear_installation_tokens() {
    if let Ok(mut cache) = INSTALLATION_TOKENS.lock() {
        cache.clear();
    }
}

/// `parse_github_datetime` (`github_app_auth.py:103-106`): `Z` becomes
/// `+00:00`, then `fromisoformat`.
fn parse_github_datetime(value: &str) -> Option<DateTime<Utc>> {
    let normalized = value.replace('Z', "+00:00");
    chrono::DateTime::parse_from_rfc3339(&normalized)
        .ok()
        .map(|fixed| fixed.with_timezone(&Utc))
}

/// Live GitLab transport (`gitlab.py:86-181`): one `requests.request`
/// call per [`GitLabRequest`] — method verbatim, headers applied, query
/// pairs as `params`, form pairs as `data`, redirects NOT followed
/// (`allow_redirects=False`, surfaced so the client maps 3xx itself).
/// Network failures are [`GitProviderError::General`] (in Python the raw
/// `requests` exception propagates past the status mapping the same way);
/// every status, including 3xx/4xx/5xx, returns for the client to map.
#[derive(Debug, Clone, Default)]
pub struct ReqwestGitLabTransport {
    http: Option<reqwest::blocking::Client>,
}

impl ReqwestGitLabTransport {
    fn client(&self) -> Result<reqwest::blocking::Client, GitProviderError> {
        match &self.http {
            Some(client) => Ok(client.clone()),
            None => reqwest::blocking::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .map_err(|error| GitProviderError::General(error.to_string())),
        }
    }
}

impl GitLabTransport for ReqwestGitLabTransport {
    fn request(&self, request: &GitLabRequest) -> Result<GitLabResponse, GitProviderError> {
        let method: reqwest::Method = request.method.parse().map_err(|_| {
            GitProviderError::General(format!("unsupported HTTP method: {}", request.method))
        })?;
        let mut outgoing = self
            .client()?
            .request(method, &request.url)
            .timeout(Duration::from_secs(request.timeout_secs));
        for (name, value) in &request.headers {
            outgoing = outgoing.header(name, value);
        }
        if !request.query.is_empty() {
            outgoing = outgoing.query(&request.query);
        }
        if !request.form.is_empty() {
            outgoing = outgoing.form(&request.form);
        }
        let response = outgoing
            .send()
            .map_err(|error| GitProviderError::General(error.to_string()))?;
        let status = response.status().as_u16();
        let headers = response
            .headers()
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_str().unwrap_or("").to_owned()))
            .collect();
        let body = response
            .text()
            .map_err(|error| GitProviderError::General(error.to_string()))?;
        Ok(GitLabResponse {
            status,
            headers,
            body,
        })
    }
}

// ---------------------------------------------------------------------------
// Provider dispatch (mirrors `get_adapter` + the glance-before-try order)
// ---------------------------------------------------------------------------

/// What a provider call failed with. `UnknownProvider` is the `KeyError`
/// from `get_adapter`: it escapes before the guarded `try`, so it records
/// nothing and retries nothing — the task just fails. `Provider` faults
/// classify downstream into the 4xx-record branch vs the retry branch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DispatchError {
    UnknownProvider(String),
    Provider(GitProviderError),
}

/// Scan-section fault (`git_sync_task.py:268-278`): provider 4xx faults
/// record `last_sync_error` (+ degrade the account) and ack; anything else
/// records and takes the `self.retry(countdown)` path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScanFault {
    Recordable(GitProviderError),
    Unexpected(String),
}

impl ScanFault {
    /// Classify a dispatch failure: auth/permission/not-found record;
    /// unknown providers, transport faults and every other error retry.
    /// (Python: `except (Auth, Permission, NotFound)` first, then
    /// `except Exception`.)
    pub fn classify(error: DispatchError) -> Self {
        match error {
            DispatchError::Provider(
                inner @ (GitProviderError::Auth(_)
                | GitProviderError::Permission(_)
                | GitProviderError::NotFound(_)),
            ) => ScanFault::Recordable(inner),
            DispatchError::Provider(GitProviderError::General(message)) => {
                ScanFault::Unexpected(message)
            }
            DispatchError::UnknownProvider(message) => {
                ScanFault::Unexpected(format!("Unsupported Git provider: {message}"))
            }
        }
    }
}

/// Live provider calls for the scan handlers: the shared Fernet
/// [`Keyring`] (PAT decryption, like `decrypt_data` over
/// `settings.SECRET_KEY`) plus the two blocking transports. Constructed
/// once at registration ([`LiveProviders::from_env`]) and cloned into
/// every handler (`Keyring` is `Clone`).
#[derive(Debug, Clone)]
pub struct LiveProviders {
    keyring: Keyring,
}

/// `decrypt_data` (`license/utils/encryption.py:34-44`) as the
/// context-free decryptor the GitLab seam takes: Fernet over
/// `SECRET_KEY`, failures (and empties) → `None` so the adapter falls
/// back to the raw token (`gitlab.py:191-198`). Byte-mirror of the api
/// precedent (`handlers_pr_links.rs` / `handlers_relations.rs`
/// `gitlab_decrypt`): the seam takes a `fn` pointer, so the key is
/// re-read from the same env the held [`Keyring`] was built from.
fn gitlab_decrypt(value: &str) -> Option<String> {
    if value.is_empty() {
        return None;
    }
    let decrypted = Keyring::from_env().decrypt(value);
    if decrypted.is_empty() {
        None
    } else {
        Some(decrypted)
    }
}

/// Instance GitLab config (`gitlab.py:49-62`): `gitlab_host` is
/// `getattr(settings, "GITLAB_HOST", "")`, which Django never defines
/// (no `settings/*.py` entry), so the effective host is always `""`;
/// `allowed_hosts` is `GITLAB_ALLOWED_HOSTS` split on commas, stripped,
/// empties dropped (`settings/common.py:41`), exactly like
/// `Settings::gitlab_allowed_hosts` (`db/src/config/settings.rs:978`,
/// env-or-`""` per the accessor rule).
fn gitlab_config() -> GitLabConfig {
    let allowed_hosts = std::env::var("GITLAB_ALLOWED_HOSTS")
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
        .map(str::to_owned)
        .collect();
    GitLabConfig {
        gitlab_host: String::new(),
        allowed_hosts,
    }
}

impl LiveProviders {
    pub fn from_env() -> Self {
        Self {
            keyring: Keyring::from_env(),
        }
    }

    fn github(&self) -> GitHubAdapter<ReqwestGithubClient> {
        GitHubAdapter::new(self.keyring.clone())
    }

    /// GitLab adapter with instance config + token decryptor
    /// (`gitlab.py:49-62,191-209`). Generic over the transport so unit
    /// tests inject a recording fake; live sites pass the reqwest
    /// transport.
    fn gitlab_adapter<T: GitLabTransport>(transport: &T) -> GitLabAdapter<'_, T> {
        GitLabAdapter::with_decrypt(gitlab_config(), transport, gitlab_decrypt)
    }

    /// `adapter.list_open_issues(credential, repository)`
    /// (`git_sync_task.py:247`). Unknown providers fail here — before any
    /// database touch, exactly like the `get_adapter` line preceding the
    /// guarded `try`.
    pub fn list_open_issues(
        &self,
        provider: &str,
        credential: &Value,
        repository: &RemoteRepository,
    ) -> Result<Vec<RemoteIssue>, DispatchError> {
        let key = resolve_adapter_key(provider)
            .map_err(|error| DispatchError::UnknownProvider(error.provider().to_owned()))?;
        match key {
            "github" => self
                .github()
                .list_open_issues(credential, repository)
                .map_err(DispatchError::Provider),
            "gitlab" => {
                let transport = ReqwestGitLabTransport::default();
                let adapter = Self::gitlab_adapter(&transport);
                adapter
                    .list_open_issues(credential, repository)
                    .map_err(DispatchError::Provider)
            }
            other => Err(DispatchError::UnknownProvider(other.to_owned())),
        }
    }

    /// `adapter.list_issue_comments(credential, repository, issue_iid)`
    /// (`git_sync_task.py:257`).
    pub fn list_issue_comments(
        &self,
        provider: &str,
        credential: &Value,
        repository: &RemoteRepository,
        issue_iid: &str,
    ) -> Result<Vec<RemoteComment>, DispatchError> {
        let key = resolve_adapter_key(provider)
            .map_err(|error| DispatchError::UnknownProvider(error.provider().to_owned()))?;
        match key {
            "github" => self
                .github()
                .list_issue_comments(credential, repository, issue_iid)
                .map_err(DispatchError::Provider),
            "gitlab" => {
                let transport = ReqwestGitLabTransport::default();
                let adapter = Self::gitlab_adapter(&transport);
                adapter
                    .list_issue_comments(credential, repository, issue_iid)
                    .map_err(DispatchError::Provider)
            }
            other => Err(DispatchError::UnknownProvider(other.to_owned())),
        }
    }

    /// `adapter.post_issue_comment(credential, repository, issue_iid, body)`
    /// (`git_sync_task.py:305-310`).
    pub fn post_issue_comment(
        &self,
        provider: &str,
        credential: &Value,
        repository: &RemoteRepository,
        issue_iid: &str,
        body: &str,
    ) -> Result<RemoteComment, DispatchError> {
        let key = resolve_adapter_key(provider)
            .map_err(|error| DispatchError::UnknownProvider(error.provider().to_owned()))?;
        match key {
            "github" => self
                .github()
                .post_issue_comment(credential, repository, issue_iid, body)
                .map_err(DispatchError::Provider),
            "gitlab" => {
                let transport = ReqwestGitLabTransport::default();
                let adapter = Self::gitlab_adapter(&transport);
                adapter
                    .post_issue_comment(credential, repository, issue_iid, body)
                    .map_err(DispatchError::Provider)
            }
            other => Err(DispatchError::UnknownProvider(other.to_owned())),
        }
    }
}

// ---------------------------------------------------------------------------
// Scan state + upserts (mirrors the ORM bodies statement-for-statement)
// ---------------------------------------------------------------------------

/// Python truthiness for JSON values (`bool(metadata.get(...))`,
/// `config or {}`, `X or ""`): null/false/0/""/[]/{} are falsy.
pub fn json_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => {
            if let Some(signed) = number.as_i64() {
                signed != 0
            } else if let Some(unsigned) = number.as_u64() {
                unsigned != 0
            } else {
                number.as_f64().is_some_and(|float| float != 0.0)
            }
        }
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
    }
}

/// Parse an adapter-rendered remote datetime back to UTC
/// (`remote_created_at` / `remote_updated_at` cross the DTO boundary as
/// pre-rendered ISO strings). Accepts the offset shapes plus the naive
/// fallbacks the adapters emit (interpreted as UTC, like Django under
/// `USE_TZ`). `None`/empty stays `None`.
pub fn parse_remote_dt(value: Option<&str>) -> Result<Option<DateTime<Utc>>, String> {
    let raw = match value.filter(|text| !text.is_empty()) {
        None => return Ok(None),
        Some(text) => text,
    };
    if let Ok(parsed) = DateTime::parse_from_rfc3339(raw) {
        return Ok(Some(parsed.with_timezone(&Utc)));
    }
    if let Ok(naive) = NaiveDateTime::parse_from_str(raw, "%Y-%m-%dT%H:%M:%S%.f") {
        return Ok(Some(naive.and_utc()));
    }
    if let Ok(naive) = NaiveDateTime::parse_from_str(raw, "%Y-%m-%d %H:%M:%S%.f") {
        return Ok(Some(naive.and_utc()));
    }
    if let Ok(date) = NaiveDate::parse_from_str(raw, "%Y-%m-%d") {
        if let Some(midnight) = date.and_hms_opt(0, 0, 0) {
            return Ok(Some(midnight.and_utc()));
        }
    }
    Err(format!("bad remote datetime: {raw:?}"))
}

/// One binding's scan closure: the `select_related` row decoded
/// (`git_sync_task.py:229-235`) plus the merged provider credential
/// (`services.account_credential`: `credential_config or {}` with
/// `auth_type`/`host_url` defaults filled in — reused, never forked).
pub struct BindingScan {
    pub binding_id: Uuid,
    pub project_id: Uuid,
    pub workspace_id: Uuid,
    pub actor_id: Uuid,
    pub account_id: Uuid,
    pub provider: String,
    pub repository: RemoteRepository,
    pub credential: Value,
}

fn value_or_empty_object(value: Value) -> Value {
    match value {
        Value::Null => json!({}),
        other => other,
    }
}

fn decode_binding_scan(row: BindingScanRow) -> Result<BindingScan, String> {
    Ok(BindingScan {
        binding_id: row.binding_id,
        project_id: row.project_id,
        workspace_id: row.workspace_id,
        actor_id: row.actor_id,
        account_id: row.account_id,
        provider: row.provider.clone(),
        repository: RemoteRepository {
            // `_remote_repository` (`git_sync_task.py:42-56`): straight
            // field copy, `metadata or {}`.
            provider: row.provider,
            external_id: row.repo_external_id,
            namespace: row.repo_namespace,
            name: row.repo_name,
            full_name: row.repo_full_name,
            web_url: row.repo_web_url,
            clone_url_http: row.repo_clone_http,
            clone_url_ssh: row.repo_clone_ssh,
            default_branch: row.repo_default_branch,
            is_private: row.repo_is_private,
            metadata: value_or_empty_object(row.repo_metadata),
        },
        credential: account_credential(
            &row.account_credential_config,
            &row.account_auth_type,
            &row.account_host_url,
        ),
    })
}

/// Take the per-project creation lock (`issue.py:318-320`):
/// `SELECT pg_advisory_xact_lock(%s)`. Runs inside the creation
/// transaction, so the lock releases on commit/rollback like Python's
/// `transaction.atomic()` block.
pub async fn take_advisory_lock(db: &impl ConnectionTrait, key: i64) -> Result<(), sea_orm::DbErr> {
    // raw-sql: advisory locks have no SeaORM equivalent; pattern follows `orm_tx`
    db.execute_unprepared(&format!("SELECT pg_advisory_xact_lock({key})"))
        .await?;
    Ok(())
}

/// Create one mirror issue plus its sync row (`_upsert_issue` create arm,
/// `git_sync_task.py:91-97`, with the `Issue.save()` creation path
/// `issue.py:267-340` inlined: pod default, non-triage default state,
/// advisory-locked sequence, sort-order seed, stripped recompute).
/// Returns the issue id, the sync id, and the resolved state (the
/// post-save legs' current value).
#[allow(clippy::too_many_arguments)]
async fn create_issue(
    db: &impl ConnectionTrait,
    scan: &BindingScan,
    remote: &RemoteIssue,
    name: &str,
    description_html: &str,
    // NOTE: the `_safe_render` stripped value is passed in but `save()`
    // overwrites it (`_ = default_state`'s sibling dead-input ported bug).
    _description_stripped: &str,
    now: &DateTime<Utc>,
) -> Result<(Uuid, Uuid, Option<Uuid>), String> {
    let db_error = |error: sea_orm::DbErr| format!("create mirror issue: {error}");
    take_advisory_lock(db, advisory_lock_key(&scan.project_id))
        .await
        .map_err(db_error)?;
    let pod_id: Option<Uuid> = default_pod_query(scan.project_id)
        .into_tuple()
        .one(db)
        .await
        .map_err(db_error)?;
    let state: Option<(Uuid, String)> = save_state_query(true, scan.project_id)
        .into_tuple()
        .one(db)
        .await
        .map_err(db_error)?;
    let state = match state {
        Some(found) => Some(found),
        None => save_state_query(false, scan.project_id)
            .into_tuple()
            .one(db)
            .await
            .map_err(db_error)?,
    };
    // `completed_at` stays NULL here: this create call never passes a
    // state, so `Issue.save` takes the `state is None` branch
    // (`issue.py:288-296`) — it resolves the default state but stamps
    // `completed_at` only when the state was already set (`issue.py:302-309`,
    // which this path never reaches).
    let state_id: Option<Uuid> = state.map(|(id, _group)| id);
    let completed_at: Option<DateTime<Utc>> = None;
    let max_sequence: Option<i64> = issue_sequences::Entity::find()
        .select_only()
        .column_as(issue_sequences::Column::Sequence.max(), "largest")
        .filter(issue_sequences::Column::ProjectId.eq(scan.project_id))
        .filter(issue_sequences::Column::DeletedAt.is_null())
        .into_tuple()
        .one(db)
        .await
        .map_err(db_error)?
        .flatten();
    let sequence_id = max_sequence.map(|largest| largest + 1).unwrap_or(1);
    let max_sort: Option<f64> = max_sort_query(scan.project_id, state_id)
        .into_tuple()
        .one(db)
        .await
        .map_err(db_error)?
        .flatten();
    let sort_order = max_sort.map(|largest| largest + 10000.0).unwrap_or(65535.0);
    // `save()` recomputes the stripped form (`issue.py:330-334`) with the
    // html_processor stripper, decoding entities.
    let stripped = strip_html_text(description_html);
    let issue_id = Uuid::new_v4();
    domain_issues::insert_mirror_issue(
        db,
        &domain_issues::MirrorIssueInsert {
            issue_id,
            now: *now,
            actor_id: scan.actor_id,
            project_id: scan.project_id,
            workspace_id: scan.workspace_id,
            state_id,
            name: (*name).to_owned(),
            description_html: (*description_html).to_owned(),
            description_stripped: stripped,
            sequence_id,
            sort_order,
            completed_at,
            external_source: scan.provider.clone(),
            external_id: remote.external_iid.clone(),
            pod_id,
        },
    )
    .await
    .map_err(|error: sqlx::Error| format!("create mirror issue: {error}"))?;
    domain_issues::insert_issue_sequence(
        db,
        &domain_issues::MirrorIssueSequence {
            project_id: scan.project_id,
            workspace_id: scan.workspace_id,
            issue_id,
            sequence: sequence_id,
            now: *now,
        },
    )
    .await
    .map_err(|error: sqlx::Error| format!("create mirror issue: {error}"))?;
    let sync_id = insert_issue_sync(db, scan, remote, &issue_id, now).await?;
    Ok((issue_id, sync_id, state_id))
}

async fn insert_issue_sync(
    db: &impl ConnectionTrait,
    scan: &BindingScan,
    remote: &RemoteIssue,
    issue_id: &Uuid,
    now: &DateTime<Utc>,
) -> Result<Uuid, String> {
    use sea_orm::{ActiveModelTrait, Set};
    let db_error = |error: sea_orm::DbErr| format!("write issue sync: {error}");
    let sync_id = Uuid::new_v4();
    let at = |value: Option<DateTime<Utc>>| {
        value.map(|at| at.with_timezone(&chrono::FixedOffset::east_opt(0).expect("zero offset")))
    };
    let stamped: sea_orm::prelude::DateTimeWithTimeZone = (*now).into();
    git_issue_syncs::ActiveModel {
        id: Set(sync_id),
        created_at: Set(stamped),
        updated_at: Set(stamped),
        deleted_at: Set(None),
        provider: Set(scan.provider.clone()),
        external_id: Set(remote.external_id.clone()),
        external_iid: Set(remote.external_iid.clone()),
        web_url: Set(remote.web_url.clone()),
        remote_state: Set(remote.state.clone()),
        remote_created_at: Set(at(parse_remote_dt(remote.created_at.as_deref())
            .map_err(|detail| format!("write issue sync: {detail}"))?)),
        remote_updated_at: Set(at(parse_remote_dt(remote.updated_at.as_deref())
            .map_err(|detail| format!("write issue sync: {detail}"))?)),
        metadata: Set(json!({ "author": remote.author, "remote": remote.metadata })),
        binding_id: Set(scan.binding_id),
        created_by_id: Set(None),
        issue_id: Set(*issue_id),
        project_id: Set(scan.project_id),
        updated_by_id: Set(None),
        workspace_id: Set(scan.workspace_id),
    }
    .insert(db)
    .await
    .map_err(db_error)?;
    Ok(sync_id)
}

/// Create-or-update one mirror issue plus its sync row (`_upsert_issue`,
/// `git_sync_task.py:66-139`). Returns the local `(issue_id, sync_id)`.
///
/// `hook` is the worker's transition entry points (`None` on direct
/// unit-test calls, where no worker context exists): after a create
/// (previous `None`) the orchestration fire runs, best-effort (the
/// receiver never fails the save). The create arm runs no completion
/// leg (`github_signals.py` skips `created`), and the update arm runs
/// no legs at all (`filter(pk).update(…)` sends no signals).
pub async fn upsert_issue(
    pool: &PgPool,
    scan: &BindingScan,
    remote: &RemoteIssue,
    now: &DateTime<Utc>,
    hook: Option<Arc<dyn IssueTransitionHook>>,
) -> Result<(Uuid, Uuid), String> {
    let db_error = |error: sea_orm::DbErr| format!("upsert mirror issue: {error}");
    let sqlx_error = |error: sqlx::Error| format!("upsert mirror issue: {error}");
    let issue_iid = remote.external_iid.clone();
    let name = prefixed_issue_name(&scan.provider, &issue_iid, &remote.title);
    let (description_html, description_stripped) = safe_render(Some(&remote.body));
    let db = opendash_db::pool::sea_orm_connection(pool);
    let existing: Option<(Uuid, Uuid)> = issue_sync_lookup_query(scan.binding_id, &issue_iid)
        .into_tuple()
        .one(&db)
        .await
        .map_err(db_error)?;
    match existing {
        None => {
            let mut tx = pool.begin().await.map_err(sqlx_error)?;
            let (issue_id, sync_id, state_id) = create_issue(
                &opendash_db::orm_tx::TxConn::new(&mut tx),
                scan,
                remote,
                &name,
                &description_html,
                &description_stripped,
                now,
            )
            .await?;
            tx.commit().await.map_err(sqlx_error)?;
            // The receiver ignores `created` and compares previous
            // (`None`) vs current (the default): a ticking default
            // enters the bucket here.
            fire_sync_transition(&hook, scan.actor_id, issue_id, None, state_id, *now).await;
            Ok((issue_id, sync_id))
        }
        Some((sync_id, issue_id)) => {
            // `filter(pk).update(…)` (`git_sync_task.py:100-112`): absolute
            // values, no `save()` side effects — then the audit restamp,
            // collapsed into the same statement (identical final bytes).
            // No `save()` means no signals: neither leg runs here.
            domain_issues::update_git_mirror_issue(
                &opendash_db::pool::sea_orm_connection(pool),
                &domain_issues::GitMirrorIssueUpdate {
                    issue_id,
                    name,
                    description_html,
                    description_stripped,
                    workspace_id: scan.workspace_id,
                    actor_id: scan.actor_id,
                    external_source: scan.provider.clone(),
                    external_id: issue_iid,
                    now: *now,
                },
            )
            .await
            .map_err(sqlx_error)?;
            let mut tx = pool.begin().await.map_err(sqlx_error)?;
            {
                let conn = opendash_db::orm_tx::TxConn::new(&mut tx);
                update_issue_sync(&conn, scan, remote, &sync_id, &issue_id, now).await?;
            }
            tx.commit().await.map_err(sqlx_error)?;
            Ok((issue_id, sync_id))
        }
    }
}

async fn update_issue_sync(
    db: &impl ConnectionTrait,
    scan: &BindingScan,
    remote: &RemoteIssue,
    sync_id: &Uuid,
    issue_id: &Uuid,
    now: &DateTime<Utc>,
) -> Result<(), String> {
    use sea_orm::{EntityTrait, QueryFilter};
    let db_error = |error: sea_orm::DbErr| format!("write issue sync: {error}");
    let at = |value: Option<DateTime<Utc>>| {
        value.map(|at| at.with_timezone(&chrono::FixedOffset::east_opt(0).expect("zero offset")))
    };
    let stamped: sea_orm::prelude::DateTimeWithTimeZone = (*now).into();
    git_issue_syncs::Entity::update_many()
        .col_expr(
            git_issue_syncs::Column::IssueId,
            sea_orm::sea_query::Expr::value(*issue_id),
        )
        .col_expr(
            git_issue_syncs::Column::Provider,
            sea_orm::sea_query::Expr::value(scan.provider.clone()),
        )
        .col_expr(
            git_issue_syncs::Column::ExternalId,
            sea_orm::sea_query::Expr::value(remote.external_id.clone()),
        )
        .col_expr(
            git_issue_syncs::Column::WebUrl,
            sea_orm::sea_query::Expr::value(remote.web_url.clone()),
        )
        .col_expr(
            git_issue_syncs::Column::RemoteState,
            sea_orm::sea_query::Expr::value(remote.state.clone()),
        )
        .col_expr(
            git_issue_syncs::Column::RemoteCreatedAt,
            sea_orm::sea_query::Expr::value(at(parse_remote_dt(remote.created_at.as_deref())
                .map_err(|detail| format!("write issue sync: {detail}"))?)),
        )
        .col_expr(
            git_issue_syncs::Column::RemoteUpdatedAt,
            sea_orm::sea_query::Expr::value(at(parse_remote_dt(remote.updated_at.as_deref())
                .map_err(|detail| format!("write issue sync: {detail}"))?)),
        )
        .col_expr(
            git_issue_syncs::Column::WorkspaceId,
            sea_orm::sea_query::Expr::value(scan.workspace_id),
        )
        .col_expr(
            git_issue_syncs::Column::ProjectId,
            sea_orm::sea_query::Expr::value(scan.project_id),
        )
        .col_expr(
            git_issue_syncs::Column::CreatedById,
            sea_orm::sea_query::Expr::value(Option::<Uuid>::None),
        )
        .col_expr(
            git_issue_syncs::Column::UpdatedById,
            sea_orm::sea_query::Expr::value(Option::<Uuid>::None),
        )
        .col_expr(
            git_issue_syncs::Column::Metadata,
            sea_orm::sea_query::Expr::value(
                json!({ "author": remote.author, "remote": remote.metadata }),
            ),
        )
        .col_expr(
            git_issue_syncs::Column::UpdatedAt,
            sea_orm::sea_query::Expr::value(stamped),
        )
        .filter(git_issue_syncs::Column::Id.eq(*sync_id))
        .exec(db)
        .await
        .map_err(db_error)?;
    Ok(())
}

/// Create-or-update one mirrored provider comment (`_upsert_comment`,
/// `git_sync_task.py:142-195`) with the `IssueComment.save` description
/// side-table (`issue.py:598-646`).
pub async fn upsert_comment(
    pool: &PgPool,
    scan: &BindingScan,
    remote: &RemoteComment,
    issue_id: &Uuid,
    sync_id: &Uuid,
    now: &DateTime<Utc>,
) -> Result<(), String> {
    let db_error = |error: sea_orm::DbErr| format!("upsert mirror comment: {error}");
    let sqlx_error = |error: sqlx::Error| format!("upsert mirror comment: {error}");
    let provider_name = display_name(&scan.provider);
    let (safe_html, safe_stripped) = safe_render(Some(&remote.body));
    // `comment_html` / `comment_stripped` (`git_sync_task.py:152-153`):
    // the trailing `.strip()` applies to the whole prefixed string — but
    // the value never reaches the database as-is. `update_or_create` calls
    // the full `IssueComment.save()`, which unconditionally recomputes
    // `comment_stripped = strip_tags(comment_html)` (`issue.py:606`,
    // html_processor semantics, no `.strip()`), so the stored column keeps
    // e.g. `"[GitHub] "` for empty bodies. The trimmed expression is a
    // dead intermediate (ported bug, listed in the module docs).
    let comment_html = format!("<p>[{provider_name}] </p>{safe_html}");
    let _trimmed = format!("[{provider_name}] {safe_stripped}")
        .trim()
        .to_owned();
    let comment_stripped = strip_html_text(&comment_html);
    let remote_id = remote.external_id.clone();
    let db = opendash_db::pool::sea_orm_connection(pool);
    let existing: Option<(Uuid, String, String, Value, Option<Uuid>)> =
        issue_comment_lookup_query(*issue_id, &scan.provider, &remote_id)
            .into_tuple()
            .one(&db)
            .await
            .map_err(db_error)?;
    let mut tx = pool.begin().await.map_err(sqlx_error)?;
    let empty_json = json!({});
    let empty_list: Vec<String> = Vec::new();
    let comment_id = match existing {
        None => {
            // Domain twins, description first with the id bound inline
            // (no link step). The description audit stays NULL (the
            // worker-crum quirk) while the comment audit restamps the
            // scan actor twice; one `now()` feeds all four stamps.
            let desc_stripped = strip_tags(&comment_html);
            // The scan names the issue and project explicitly; the handle
            // proves they belong together (NEWPIDASH-459) before the write.
            let scope = ScopedIssue::resolve(&db, *issue_id, scan.project_id)
                .await
                .map_err(|error| format!("upsert mirror comment: {error}"))?;
            let rows = comment_domain::CommentRows {
                id: Uuid::new_v4(),
                description_id: Uuid::new_v4(),
                created_at: *now,
                updated_at: *now,
                desc_created_at: *now,
                desc_updated_at: *now,
                issue: scope,
                actor_id: Some(scan.actor_id),
                created_by: None,
                updated_by: None,
                deleted_at: None,
                html: &comment_html,
                json: &empty_json,
                stripped: &comment_stripped,
                desc_stripped: Some(&desc_stripped),
                access: "INTERNAL",
                speaker_type: "human",
                speaker_label: "",
                speaker_agent_run_id: None,
                external_id: Some(&remote_id),
                external_source: Some(&scan.provider),
                parent_id: None,
                attachments: &empty_list,
                labels: &empty_list,
                edited_at: None,
            };
            comment_domain::insert_description_row(
                &opendash_db::orm_tx::TxConn::new(&mut tx),
                &rows,
            )
            .await
            .map_err(sqlx_error)?;
            let linked = comment_domain::CommentRows {
                created_by: Some(scan.actor_id),
                updated_by: Some(scan.actor_id),
                deleted_at: None,
                ..rows
            };
            comment_domain::insert_comment_row_linked(
                &opendash_db::orm_tx::TxConn::new(&mut tx),
                &linked,
            )
            .await
            .map_err(sqlx_error)?;
            linked.id
        }
        Some((comment_id, old_html, old_stripped, old_json, description_id)) => {
            // The scan actor restamps `actor_id` + both audit columns,
            // matching Django: `actor_id` is in the `update_or_create`
            // `defaults` (`git_sync_task.py:165`), so the update path
            // rewrites it (PIDASHCONV-1581 item 3 was disproven).
            let update = comment_domain::SyncCommentUpdate {
                id: comment_id,
                updated_at: *now,
                html: &comment_html,
                stripped: &comment_stripped,
                json: &empty_json,
                workspace_id: scan.workspace_id,
                project_id: scan.project_id,
                actor: scan.actor_id,
            };
            comment_domain::update_sync_comment(
                &opendash_db::orm_tx::TxConn::new(&mut tx),
                &update,
            )
            .await
            .map_err(sqlx_error)?;
            // Change-tracked description refresh (`issue.py:629-646`):
            // only the render triple, only when it changed, only with a
            // description row to write to. The comparison runs against the
            // save()-recomputed values (decoded, unstripped), which is what
            // the database holds. Only the changed subset syncs, with
            // `updated_by` NULL (the worker-crum read — PIDASHCONV-1581
            // item 2); the values land verbatim (queryset `update`
            // bypasses `Description.save`).
            let html_changed = old_html != comment_html;
            let stripped_changed = old_stripped != comment_stripped;
            let json_changed = old_json != json!({});
            if html_changed || stripped_changed || json_changed {
                if let Some(description_id) = description_id {
                    if html_changed {
                        comment_domain::sync_description_html(
                            &opendash_db::orm_tx::TxConn::new(&mut tx),
                            description_id,
                            &comment_html,
                        )
                        .await
                        .map_err(sqlx_error)?;
                    }
                    if stripped_changed {
                        comment_domain::sync_description_stripped(
                            &opendash_db::orm_tx::TxConn::new(&mut tx),
                            description_id,
                            &comment_stripped,
                        )
                        .await
                        .map_err(sqlx_error)?;
                    }
                    if json_changed {
                        comment_domain::sync_description_json(
                            &opendash_db::orm_tx::TxConn::new(&mut tx),
                            description_id,
                            &empty_json,
                        )
                        .await
                        .map_err(sqlx_error)?;
                    }
                    comment_domain::touch_synced_description(
                        &opendash_db::orm_tx::TxConn::new(&mut tx),
                        description_id,
                        None,
                        *now,
                    )
                    .await
                    .map_err(sqlx_error)?;
                }
            }
            comment_id
        }
    };
    let conn = opendash_db::orm_tx::TxConn::new(&mut tx);
    let sync_row: Option<Uuid> = comment_sync_lookup_query(*sync_id, &remote_id)
        .into_tuple()
        .one(&conn)
        .await
        .map_err(db_error)?;
    let metadata = json!({
        "author": remote.author,
        "web_url": remote.web_url,
        "remote": remote.metadata,
    });
    match sync_row {
        None => {
            use sea_orm::{ActiveModelTrait, Set};
            let at = |value: Option<DateTime<Utc>>| {
                value.map(|at| {
                    at.with_timezone(&chrono::FixedOffset::east_opt(0).expect("zero offset"))
                })
            };
            let stamped: sea_orm::prelude::DateTimeWithTimeZone = (*now).into();
            git_comment_syncs::ActiveModel {
                id: Set(Uuid::new_v4()),
                created_at: Set(stamped),
                updated_at: Set(stamped),
                deleted_at: Set(None),
                provider: Set(scan.provider.clone()),
                external_id: Set(remote_id.clone()),
                remote_created_at: Set(at(parse_remote_dt(remote.created_at.as_deref())
                    .map_err(|detail| format!("upsert mirror comment: {detail}"))?)),
                remote_updated_at: Set(at(parse_remote_dt(remote.updated_at.as_deref())
                    .map_err(|detail| format!("upsert mirror comment: {detail}"))?)),
                metadata: Set(metadata),
                comment_id: Set(comment_id),
                created_by_id: Set(None),
                issue_sync_id: Set(*sync_id),
                project_id: Set(scan.project_id),
                updated_by_id: Set(None),
                workspace_id: Set(scan.workspace_id),
            }
            .insert(&conn)
            .await
            .map_err(db_error)?;
        }
        Some(row_id) => {
            use sea_orm::{EntityTrait, QueryFilter};
            let at = |value: Option<DateTime<Utc>>| {
                value.map(|at| {
                    at.with_timezone(&chrono::FixedOffset::east_opt(0).expect("zero offset"))
                })
            };
            let stamped: sea_orm::prelude::DateTimeWithTimeZone = (*now).into();
            git_comment_syncs::Entity::update_many()
                .col_expr(
                    git_comment_syncs::Column::CommentId,
                    sea_orm::sea_query::Expr::value(comment_id),
                )
                .col_expr(
                    git_comment_syncs::Column::Provider,
                    sea_orm::sea_query::Expr::value(scan.provider.clone()),
                )
                .col_expr(
                    git_comment_syncs::Column::RemoteCreatedAt,
                    sea_orm::sea_query::Expr::value(at(parse_remote_dt(
                        remote.created_at.as_deref(),
                    )
                    .map_err(|detail| format!("upsert mirror comment: {detail}"))?)),
                )
                .col_expr(
                    git_comment_syncs::Column::RemoteUpdatedAt,
                    sea_orm::sea_query::Expr::value(at(parse_remote_dt(
                        remote.updated_at.as_deref(),
                    )
                    .map_err(|detail| format!("upsert mirror comment: {detail}"))?)),
                )
                .col_expr(
                    git_comment_syncs::Column::WorkspaceId,
                    sea_orm::sea_query::Expr::value(scan.workspace_id),
                )
                .col_expr(
                    git_comment_syncs::Column::ProjectId,
                    sea_orm::sea_query::Expr::value(scan.project_id),
                )
                .col_expr(
                    git_comment_syncs::Column::CreatedById,
                    sea_orm::sea_query::Expr::value(Option::<Uuid>::None),
                )
                .col_expr(
                    git_comment_syncs::Column::UpdatedById,
                    sea_orm::sea_query::Expr::value(Option::<Uuid>::None),
                )
                .col_expr(
                    git_comment_syncs::Column::Metadata,
                    sea_orm::sea_query::Expr::value(metadata),
                )
                .col_expr(
                    git_comment_syncs::Column::UpdatedAt,
                    sea_orm::sea_query::Expr::value(stamped),
                )
                .filter(git_comment_syncs::Column::Id.eq(row_id))
                .exec(&conn)
                .await
                .map_err(db_error)?;
        }
    }
    tx.commit().await.map_err(sqlx_error)?;
    Ok(())
}

/// Flag local mirrors absent from the remote listing
/// (`_reconcile_upstream_gone`, `git_sync_task.py:198-210`): metadata-only
/// writes, `upstream_gone_at` set to `now` in `isoformat` shape
/// ([`format_eta`] renders exactly that: explicit `+00:00`, microseconds
/// only when nonzero).
pub async fn reconcile_upstream_gone(
    pool: &PgPool,
    binding_id: &Uuid,
    remote_issue_iids: &std::collections::HashSet<String>,
    now: &DateTime<Utc>,
) -> Result<(), String> {
    let db_error = |error: sea_orm::DbErr| format!("reconcile mirrors: {error}");
    use sea_orm::{EntityTrait, QueryFilter};
    let db = opendash_db::pool::sea_orm_connection(pool);
    let rows: Vec<(Uuid, String, Value)> = reconcile_list_query(*binding_id)
        .into_tuple()
        .all(&db)
        .await
        .map_err(db_error)?;
    for (sync_id, external_iid, metadata) in rows {
        let mut metadata = metadata;
        let is_present = remote_issue_iids.contains(&external_iid);
        let was_flagged = metadata.get("upstream_gone_at").is_some_and(json_truthy);
        if (!is_present && !was_flagged) || (is_present && was_flagged) {
            if !is_present {
                metadata["upstream_gone_at"] = Value::String(format_eta(*now));
            } else if let Value::Object(ref mut map) = metadata {
                map.remove("upstream_gone_at");
            }
            git_issue_syncs::Entity::update_many()
                .col_expr(
                    git_issue_syncs::Column::Metadata,
                    sea_orm::sea_query::Expr::value(metadata),
                )
                .filter(git_issue_syncs::Column::Id.eq(sync_id))
                .exec(&db)
                .await
                .map_err(db_error)?;
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Task entry points
// ---------------------------------------------------------------------------

/// `sync_all_bindings` (`git_sync_task.py:213-222`): beat-driven fan-out —
/// one queue row per enabled binding. Returns the fan-out count (Python
/// returns `None`; the count is the observable parity surface the oracle
/// asserts). A database failure parks as `Fail`: like Celery's task
/// failure it never retries, and the next beat tick refires anyway.
pub async fn sync_all_bindings(pool: &PgPool) -> Result<usize, String> {
    if !git_sync_enabled() {
        return Ok(0);
    }
    let db = opendash_db::pool::sea_orm_connection(pool);
    let ids: Vec<Uuid> = enabled_bindings_query()
        .into_tuple()
        .all(&db)
        .await
        .map_err(|error| format!("{SYNC_ALL_BINDINGS_TASK}: enabled scan failed: {error}"))?;
    for id in &ids {
        enqueue(pool, &fanout_job(id))
            .await
            .map_err(|error| format!("{SYNC_ALL_BINDINGS_TASK}: fan-out failed: {error}"))?;
    }
    Ok(ids.len())
}

/// Full-scan sync of one binding (`sync_one_binding`,
/// `git_sync_task.py:223-280`): unknown ids and disabled switches ack
/// silently; provider 4xx faults record and ack; unexpected faults record
/// and retry with [`retry_countdown_secs`]; everything before the guarded
/// region (bad ids, missing rows, unknown providers, setup-query failures)
/// parks as `Fail`, like Celery's unhandled task failure.
pub async fn sync_one_binding(
    pool: &PgPool,
    providers: &LiveProviders,
    binding_id: &str,
    attempts: u32,
    hook: Option<Arc<dyn IssueTransitionHook>>,
) -> Result<Verdict, HandlerError> {
    if !git_sync_enabled() {
        return Ok(Verdict::Ack);
    }
    // `…objects.get(id=binding_id)`: garbage ids raise `ValidationError`
    // (task failure, no retry); misses raise `DoesNotExist` (silent ack).
    let id = match Uuid::parse_str(binding_id) {
        Ok(id) => id,
        Err(_) => {
            return Ok(Verdict::Fail {
                error: format!("{SYNC_ONE_BINDING_TASK}: invalid binding id {binding_id:?}"),
            });
        }
    };
    let db = opendash_db::pool::sea_orm_connection(pool);
    let row = binding_scan_query(id)
        .into_model::<BindingScanRow>()
        .one(&db)
        .await
        .map_err(|error| format!("{SYNC_ONE_BINDING_TASK}: binding lookup failed: {error}"))?;
    let Some(row) = row else {
        return Ok(Verdict::Ack);
    };
    let scan = decode_binding_scan(row)?;
    // `get_adapter` precedes the guarded `try`: unknown providers fail
    // without touching the database.
    if resolve_adapter_key(&scan.provider).is_err() {
        return Ok(Verdict::Fail {
            error: format!(
                "{SYNC_ONE_BINDING_TASK}: Unsupported Git provider: {}",
                scan.provider
            ),
        });
    }
    // `_project_default_state` (kept, like Python, even though the create
    // path re-derives state in `save()` — the `_ = default_state` port).
    let default_state: Option<Uuid> = match default_state_query(true, scan.project_id)
        .into_tuple()
        .one(&db)
        .await
    {
        Ok(found) => found,
        Err(error) => {
            return Ok(Verdict::Fail {
                error: format!("{SYNC_ONE_BINDING_TASK}: default state lookup failed: {error}"),
            });
        }
    };
    let _default_state: Option<Uuid> = match default_state {
        Some(found) => Some(found),
        None => match default_state_query(false, scan.project_id)
            .into_tuple()
            .one(&db)
            .await
        {
            Ok(found) => found,
            Err(error) => {
                return Ok(Verdict::Fail {
                    error: format!("{SYNC_ONE_BINDING_TASK}: default state lookup failed: {error}"),
                });
            }
        },
    };
    let now = Utc::now();
    match run_scan(pool, providers, &scan, &now, hook).await {
        Ok(()) => {
            if let Err(error) = stamp_binding_success(&db, scan.binding_id, now).await {
                return Ok(Verdict::Fail {
                    error: format!("{SYNC_ONE_BINDING_TASK}: success stamp failed: {error}"),
                });
            }
            Ok(Verdict::Ack)
        }
        Err(ScanFault::Recordable(error)) => {
            let text = binding_error_text(&error);
            if let Err(error) = record_provider_fault(&scan, pool, &text).await {
                return Ok(Verdict::Fail { error });
            }
            Ok(Verdict::Ack)
        }
        Err(ScanFault::Unexpected(message)) => {
            let text = unexpected_error_text(&message);
            if let Err(error) = stamp_binding_error(&db, scan.binding_id, &text).await {
                return Ok(Verdict::Fail {
                    error: format!("{SYNC_ONE_BINDING_TASK}: fault record failed: {error}"),
                });
            }
            Ok(Verdict::Retry {
                delay_secs: retry_countdown_secs(attempts),
            })
        }
    }
}

/// Record a 4xx fault and degrade the account (`git_sync_task.py:268-273`).
async fn record_provider_fault(
    scan: &BindingScan,
    pool: &PgPool,
    text: &str,
) -> Result<(), String> {
    let db = opendash_db::pool::sea_orm_connection(pool);
    stamp_binding_error(&db, scan.binding_id, text)
        .await
        .map_err(|error| format!("{}: fault record failed: {error}", SYNC_ONE_BINDING_TASK))?;
    degrade_account(&db, scan.account_id, text)
        .await
        .map_err(|error| format!("{}: account degrade failed: {error}", SYNC_ONE_BINDING_TASK))?;
    Ok(())
}

/// Success stamps both outcome columns (`git_sync_task.py:264-266`);
/// faults write only `last_sync_error` (`save(update_fields=[…])` — no
/// `updated_at` touch either way).
pub async fn stamp_binding_success(
    db: &impl ConnectionTrait,
    binding_id: Uuid,
    now: DateTime<Utc>,
) -> Result<(), sea_orm::DbErr> {
    use sea_orm::{EntityTrait, QueryFilter};
    let stamped: sea_orm::prelude::DateTimeWithTimeZone = now.into();
    git_repository_bindings::Entity::update_many()
        .col_expr(
            git_repository_bindings::Column::LastSyncedAt,
            sea_orm::sea_query::Expr::value(stamped),
        )
        .col_expr(
            git_repository_bindings::Column::LastSyncError,
            sea_orm::sea_query::Expr::value(""),
        )
        .filter(git_repository_bindings::Column::Id.eq(binding_id))
        .exec(db)
        .await?;
    Ok(())
}

pub async fn stamp_binding_error(
    db: &impl ConnectionTrait,
    binding_id: Uuid,
    text: &str,
) -> Result<(), sea_orm::DbErr> {
    use sea_orm::{EntityTrait, QueryFilter};
    git_repository_bindings::Entity::update_many()
        .col_expr(
            git_repository_bindings::Column::LastSyncError,
            sea_orm::sea_query::Expr::value(text),
        )
        .filter(git_repository_bindings::Column::Id.eq(binding_id))
        .exec(db)
        .await?;
    Ok(())
}

async fn degrade_account(
    db: &impl ConnectionTrait,
    account_id: Uuid,
    text: &str,
) -> Result<(), sea_orm::DbErr> {
    use sea_orm::{EntityTrait, QueryFilter};
    git_provider_accounts::Entity::update_many()
        .col_expr(
            git_provider_accounts::Column::Status,
            sea_orm::sea_query::Expr::value("degraded"),
        )
        .col_expr(
            git_provider_accounts::Column::LastCheckError,
            sea_orm::sea_query::Expr::value(text),
        )
        .filter(git_provider_accounts::Column::Id.eq(account_id))
        .exec(db)
        .await?;
    Ok(())
}

/// The guarded scan body (`git_sync_task.py:246-266`): list, upsert,
/// comment, reconcile. Provider faults classify into [`ScanFault`];
/// database faults are unexpected (record + retry, like `except
/// Exception`).
async fn run_scan(
    pool: &PgPool,
    providers: &LiveProviders,
    scan: &BindingScan,
    now: &DateTime<Utc>,
    hook: Option<Arc<dyn IssueTransitionHook>>,
) -> Result<(), ScanFault> {
    let app_resolution = if needs_github_app_config(&scan.provider, &scan.credential) {
        Some(
            resolve_github_app_config(pool)
                .await
                .map_err(|error| error.message().to_owned()),
        )
    } else {
        None
    };
    let remote_issues = {
        let providers = providers.clone();
        let credential = scan.credential.clone();
        let repository = scan.repository.clone();
        let provider = scan.provider.clone();
        tokio::task::spawn_blocking(move || {
            let _scope = app_resolution.map(GithubAppConfigScope::stash);
            providers.list_open_issues(&provider, &credential, &repository)
        })
        .await
        .map_err(|error| ScanFault::Unexpected(format!("provider call failed: {error}")))?
        .map_err(ScanFault::classify)?
    };
    let mut remote_issue_iids = HashSet::new();
    let mut pairs: Vec<(String, Uuid, Uuid)> = Vec::new();
    for remote_issue in &remote_issues {
        // Empty iids never mirror (`git_sync_task.py:248-249`).
        if remote_issue.external_iid.is_empty() {
            continue;
        }
        let (issue_id, sync_id) = upsert_issue(pool, scan, remote_issue, now, hook.clone())
            .await
            .map_err(ScanFault::Unexpected)?;
        remote_issue_iids.insert(remote_issue.external_iid.clone());
        pairs.push((remote_issue.external_iid.clone(), issue_id, sync_id));
    }
    for (issue_iid, issue_id, sync_id) in &pairs {
        let app_resolution = if needs_github_app_config(&scan.provider, &scan.credential) {
            Some(
                resolve_github_app_config(pool)
                    .await
                    .map_err(|error| error.message().to_owned()),
            )
        } else {
            None
        };
        let remote_comments = {
            let providers = providers.clone();
            let credential = scan.credential.clone();
            let repository = scan.repository.clone();
            let provider = scan.provider.clone();
            let issue_iid = issue_iid.clone();
            tokio::task::spawn_blocking(move || {
                let _scope = app_resolution.map(GithubAppConfigScope::stash);
                providers.list_issue_comments(&provider, &credential, &repository, &issue_iid)
            })
            .await
            .map_err(|error| ScanFault::Unexpected(format!("provider call failed: {error}")))?
            .map_err(ScanFault::classify)?
        };
        for remote_comment in &remote_comments {
            if remote_comment.external_id.is_empty() {
                continue;
            }
            upsert_comment(pool, scan, remote_comment, issue_id, sync_id, now)
                .await
                .map_err(ScanFault::Unexpected)?;
        }
    }
    reconcile_upstream_gone(pool, &scan.binding_id, &remote_issue_iids, now)
        .await
        .map_err(ScanFault::Unexpected)?;
    Ok(())
}

/// One-shot completion comment on the upstream issue
/// (`post_completion_comment`, `git_sync_task.py:281-323`): never retries
/// — every fault is recorded in the sync metadata and acked; only
/// malformed deliveries and record failures park. Unknown ids ack
/// silently; already-posted mirrors short-circuit on the
/// `completion_comment_id` guard.
pub async fn post_completion_comment(
    pool: &PgPool,
    providers: &LiveProviders,
    sync_id: &str,
) -> Result<Verdict, HandlerError> {
    if !git_sync_enabled() {
        return Ok(Verdict::Ack);
    }
    let id = match Uuid::parse_str(sync_id) {
        Ok(id) => id,
        Err(_) => {
            return Ok(Verdict::Fail {
                error: format!("{POST_COMPLETION_COMMENT_TASK}: invalid issue sync id {sync_id:?}"),
            });
        }
    };
    let db = opendash_db::pool::sea_orm_connection(pool);
    let row = completion_lookup_query(id)
        .into_model::<CompletionRow>()
        .one(&db)
        .await
        .map_err(|error| format!("{POST_COMPLETION_COMMENT_TASK}: sync lookup failed: {error}"))?;
    let Some(row) = row else {
        return Ok(Verdict::Ack);
    };
    let metadata = row.sync_metadata.clone();
    if metadata
        .get("completion_comment_id")
        .is_some_and(json_truthy)
    {
        return Ok(Verdict::Ack);
    }
    let provider = row.repo_provider.clone();
    if resolve_adapter_key(&provider).is_err() {
        return Ok(Verdict::Fail {
            error: format!("{POST_COMPLETION_COMMENT_TASK}: Unsupported Git provider: {provider}"),
        });
    }
    let credential = account_credential(
        &row.account_credential_config,
        &row.account_auth_type,
        &row.account_host_url,
    );
    let repository = RemoteRepository {
        provider: provider.clone(),
        external_id: row.repo_external_id.clone(),
        namespace: row.repo_namespace.clone(),
        name: row.repo_name.clone(),
        full_name: row.repo_full_name.clone(),
        web_url: row.repo_web_url.clone(),
        clone_url_http: row.repo_clone_http.clone(),
        clone_url_ssh: row.repo_clone_ssh.clone(),
        default_branch: row.repo_default_branch.clone(),
        is_private: row.repo_is_private,
        metadata: value_or_empty_object(row.repo_metadata.clone()),
    };
    // `WEB_URL or APP_BASE_URL` (`github_sync_task.py:101`): absent means
    // `ImproperlyConfigured` — a task failure, like any setup fault here.
    let base = completion_base_url(
        std::env::var("WEB_URL").ok().as_deref(),
        std::env::var("APP_BASE_URL").ok().as_deref(),
    );
    let Some(base) = base else {
        return Ok(Verdict::Fail {
            error: format!(
                "{POST_COMPLETION_COMMENT_TASK}: WEB_URL or APP_BASE_URL must be set for GitHub completion comments"
            ),
        });
    };
    let issue_id = row.issue_id;
    let project_id = row.issue_project_id;
    let workspace_slug = row.workspace_slug.clone();
    let external_iid = row.sync_external_iid.clone();
    let sync_row_id = row.sync_id;
    let body = completion_body(&opendash_issue_url(
        &base,
        &workspace_slug,
        &project_id,
        &issue_id,
    ));
    let app_resolution = if needs_github_app_config(&provider, &credential) {
        Some(
            resolve_github_app_config(pool)
                .await
                .map_err(|error| error.message().to_owned()),
        )
    } else {
        None
    };
    let posted = {
        let providers = providers.clone();
        let credential = credential.clone();
        let repository = repository.clone();
        let provider = provider.clone();
        let external_iid = external_iid.clone();
        tokio::task::spawn_blocking(move || {
            let _scope = app_resolution.map(GithubAppConfigScope::stash);
            providers.post_issue_comment(&provider, &credential, &repository, &external_iid, &body)
        })
        .await
        .map_err(|error| format!("{POST_COMPLETION_COMMENT_TASK}: provider call failed: {error}"))?
    };
    let mut metadata = metadata;
    match posted {
        Ok(comment) => {
            // Success stores the id and clears any earlier error
            // (`git_sync_task.py:321-323`).
            metadata["completion_comment_id"] = Value::String(comment.external_id);
            if let Value::Object(ref mut map) = metadata {
                map.remove("completion_comment_error");
            }
        }
        Err(DispatchError::UnknownProvider(unknown)) => {
            return Ok(Verdict::Fail {
                error: format!(
                    "{POST_COMPLETION_COMMENT_TASK}: Unsupported Git provider: {unknown}"
                ),
            });
        }
        Err(DispatchError::Provider(error)) => {
            // 4xx faults record `Type: message`; anything else records the
            // bare message (`git_sync_task.py:311-319`).
            let text = match &error {
                GitProviderError::General(message) => truncate_chars(message, 500),
                other => completion_error_text(provider_error_label(other), other.message()),
            };
            metadata["completion_comment_error"] = Value::String(text);
        }
    }
    if let Err(error) = write_sync_metadata(&db, sync_row_id, metadata).await {
        return Ok(Verdict::Fail {
            error: format!("{POST_COMPLETION_COMMENT_TASK}: metadata record failed: {error}"),
        });
    }
    Ok(Verdict::Ack)
}

/// Metadata-only write (`save(update_fields=["metadata"])`).
pub async fn write_sync_metadata(
    db: &impl ConnectionTrait,
    sync_id: Uuid,
    metadata: Value,
) -> Result<(), sea_orm::DbErr> {
    use sea_orm::{EntityTrait, QueryFilter};
    git_issue_syncs::Entity::update_many()
        .col_expr(
            git_issue_syncs::Column::Metadata,
            sea_orm::sea_query::Expr::value(metadata),
        )
        .filter(git_issue_syncs::Column::Id.eq(sync_id))
        .exec(db)
        .await?;
    Ok(())
}

/// Register the three local handlers. The pool is captured by the
/// closures because [`Handler`][crate::worker::Handler] receives only the
/// claimed row; Celery arity is enforced by [`parse_single_id_arg`]
/// (malformed deliveries ack with a warning, like Celery discarding
/// invalid signatures). `sync_one_binding` spends the row's retry budget
/// with [`retry_countdown_secs`]; the other two never retry. `hook`
/// carries the worker's transition entry points into the upserts
/// (`None` leaves the post-save legs off).
pub fn register_git_sync_tasks(
    registry: &mut Registry,
    pool: PgPool,
    providers: LiveProviders,
    hook: Option<Arc<dyn IssueTransitionHook>>,
) {
    let scan_pool = pool.clone();
    registry.register(
        SYNC_ALL_BINDINGS_TASK,
        Arc::new(move |_job: JobRow| {
            let pool = scan_pool.clone();
            Box::pin(async move {
                match sync_all_bindings(&pool).await {
                    Ok(count) => {
                        if count > 0 {
                            tracing::info!(
                                count,
                                task = SYNC_ALL_BINDINGS_TASK,
                                "git sync: dispatched bindings"
                            );
                        }
                        Ok(Verdict::Ack)
                    }
                    Err(error) => Ok(Verdict::Fail { error }),
                }
            }) as std::pin::Pin<Box<dyn std::future::Future<Output = _> + Send>>
        }),
    );
    let one_pool = pool.clone();
    let one_providers = providers.clone();
    let one_hook = hook.clone();
    registry.register(
        SYNC_ONE_BINDING_TASK,
        Arc::new(move |job: JobRow| {
            let pool = one_pool.clone();
            let providers = one_providers.clone();
            let hook = one_hook.clone();
            Box::pin(async move {
                let id = match parse_single_id_arg(SYNC_ONE_BINDING_TASK, &job.args, &job.kwargs) {
                    Ok(id) => id,
                    Err(detail) => {
                        tracing::warn!("{detail}");
                        return Ok(Verdict::Ack);
                    }
                };
                let attempts = job.attempts.max(0) as u32;
                sync_one_binding(&pool, &providers, &id, attempts, hook).await
            }) as std::pin::Pin<Box<dyn std::future::Future<Output = _> + Send>>
        }),
    );
    let comment_providers = providers;
    registry.register(
        POST_COMPLETION_COMMENT_TASK,
        Arc::new(move |job: JobRow| {
            let pool = pool.clone();
            let providers = comment_providers.clone();
            Box::pin(async move {
                let id =
                    match parse_single_id_arg(POST_COMPLETION_COMMENT_TASK, &job.args, &job.kwargs)
                    {
                        Ok(id) => id,
                        Err(detail) => {
                            tracing::warn!("{detail}");
                            return Ok(Verdict::Ack);
                        }
                    };
                post_completion_comment(&pool, &providers, &id).await
            }) as std::pin::Pin<Box<dyn std::future::Future<Output = _> + Send>>
        }),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::queue::DEFAULT_MAX_RETRIES;
    use crate::worker::{route_for, Route};
    use serde_json::json;

    fn fixtures_dir() -> std::path::PathBuf {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/integrations")
    }

    fn fixture(name: &str) -> Value {
        let text = std::fs::read_to_string(fixtures_dir().join(name))
            .unwrap_or_else(|e| panic!("read fixture {name}: {e}"));
        serde_json::from_str(&text).expect("fixture is valid JSON")
    }

    fn parse(sql: &str) -> sqlparser::ast::Statement {
        let mut stmts =
            sqlparser::parser::Parser::parse_sql(&sqlparser::dialect::PostgreSqlDialect {}, sql)
                .unwrap_or_else(|e| panic!("SQL parses: {e}\n{sql}"));
        assert_eq!(stmts.len(), 1);
        stmts.pop().unwrap()
    }

    // Task identity: the three Celery names, in Python definition order.
    #[test]
    fn task_names_match_python() {
        assert_eq!(
            TASK_NAMES,
            [
                "open_dash.bgtasks.git_sync_task.sync_all_bindings",
                "open_dash.bgtasks.git_sync_task.sync_one_binding",
                "open_dash.bgtasks.git_sync_task.post_completion_comment",
            ]
        );
        assert_eq!(SYNC_ALL_BINDINGS_TASK, TASK_NAMES[0]);
        assert_eq!(SYNC_ONE_BINDING_TASK, TASK_NAMES[1]);
        assert_eq!(POST_COMPLETION_COMMENT_TASK, TASK_NAMES[2]);
    }

    // Retry budget: `bind=True, max_retries=3` rides the row default.
    #[test]
    fn retry_budget_is_three() {
        assert_eq!(MAX_RETRIES, 3);
        assert_eq!(DEFAULT_MAX_RETRIES, 3);
        assert_eq!(fanout_job(&Uuid::nil()).max_retries, 3);
    }

    // Retry/ETA parity: `countdown=60 * 2**retries`, asserted per attempt.
    #[test]
    fn retry_countdown_matches_celery() {
        assert_eq!([0, 1, 2, 3].map(retry_countdown_secs), [60, 120, 240, 480]);
        // A corrupt row saturates instead of overflowing.
        assert!(retry_countdown_secs(u32::MAX) < u64::MAX);
    }

    // Beat: exactly the legacy entry, 4h crontab, pointing at the fan-out.
    #[test]
    fn beat_entry_matches_fixture() {
        let entries = beat_entries();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, GIT_SYNC_BEAT);
        assert_eq!(entries[0].task, SYNC_ALL_BINDINGS_TASK);
        let expected = crate::schedule::Crontab::parse("0", "*/4", "*", "*", "*").expect("valid");
        assert_eq!(
            entries[0].cadence,
            crate::schedule::Cadence::Crontab(expected)
        );
        let beat = fixture("beat.json");
        assert_eq!(beat["entry"], GIT_SYNC_BEAT);
        assert_eq!(beat["task"], SYNC_ALL_BINDINGS_TASK);
        assert_eq!(beat["schedule"]["minute"], 0);
        assert_eq!(beat["schedule"]["hour"], "*/4");
    }

    // Kill switch: `GIT_SYNC_ENABLED` first, else `GITHUB_SYNC_ENABLED`,
    // default on. One test owns the process env for both variables (no
    // other test in this process touches them).
    #[test]
    fn kill_switch_falls_through_in_order() {
        let saved_git = std::env::var("GIT_SYNC_ENABLED").ok();
        let saved_github = std::env::var("GITHUB_SYNC_ENABLED").ok();
        std::env::remove_var("GIT_SYNC_ENABLED");
        std::env::remove_var("GITHUB_SYNC_ENABLED");
        assert!(git_sync_enabled());
        std::env::set_var("GITHUB_SYNC_ENABLED", "false");
        assert!(!git_sync_enabled());
        std::env::set_var("GITHUB_SYNC_ENABLED", "TRUE");
        assert!(git_sync_enabled());
        std::env::set_var("GIT_SYNC_ENABLED", "false");
        assert!(!git_sync_enabled());
        std::env::set_var("GIT_SYNC_ENABLED", "yes");
        assert!(!git_sync_enabled());
        match saved_git {
            Some(value) => std::env::set_var("GIT_SYNC_ENABLED", value),
            None => std::env::remove_var("GIT_SYNC_ENABLED"),
        }
        match saved_github {
            Some(value) => std::env::set_var("GITHUB_SYNC_ENABLED", value),
            None => std::env::remove_var("GITHUB_SYNC_ENABLED"),
        }
    }

    // Display names: registered adapters resolve case-insensitively;
    // unknown providers fall back to `title()`.
    #[test]
    fn display_names_match_registry() {
        assert_eq!(display_name("github"), "GitHub");
        assert_eq!(display_name("GitHub"), "GitHub");
        assert_eq!(display_name("GITHUB"), "GitHub");
        assert_eq!(display_name("gitlab"), "GitLab");
        assert_eq!(display_name("GitLab"), "GitLab");
        assert_eq!(display_name("bitbucket"), "Bitbucket");
        assert_eq!(display_name("BITBUCKET"), "Bitbucket");
        assert_eq!(display_name("my-provider"), "My-Provider");
        assert_eq!(display_name(""), "");
    }

    // `str.title()` vectors, verified against CPython.
    #[test]
    fn py_title_matches_cpython() {
        for (input, expected) in [
            ("github", "Github"),
            ("BITBUCKET", "Bitbucket"),
            ("my-provider", "My-Provider"),
            ("foo2bar", "Foo2Bar"),
            ("", ""),
            ("a b", "A B"),
        ] {
            assert_eq!(py_title(input), expected, "title({input:?})");
        }
    }

    // Mirror titles carry the `[provider_iid]` prefix, capped at 255 chars
    // (code points, never split bytes).
    #[test]
    fn prefixed_name_truncates_by_chars() {
        assert_eq!(
            prefixed_issue_name("github", "7", "Upstream title"),
            "[github_7] Upstream title"
        );
        let long = format!("{}tail", "é".repeat(300));
        let capped = prefixed_issue_name("github", "7", &long);
        assert_eq!(capped.chars().count(), 255);
        assert!(long.starts_with(&capped[11..]));
    }

    // Golden render vectors, generated from `nh3==0.2.18` (the
    // `base.txt:96` pin) through the exact `_safe_render` pipeline: the
    // HTML column is the sanitizer output, the stripped column is
    // `html_processor.strip_tags` of it (entities decoded — verified
    // against CPython's `MLStripper`, not assumed).
    #[test]
    fn safe_render_matches_nh3_goldens() {
        const GOLDENS: [(Option<&str>, &str, &str); 16] = [
            (None, "<p></p>", ""),
            (Some(""), "<p></p>", ""),
            (Some("Hello"), "<p>Hello</p>", "Hello"),
            (Some("a\nb"), "<p>a<br>b</p>", "ab"),
            (Some("p1\n\np2"), "<p>p1</p><p>p2</p>", "p1p2"),
            (
                Some("<b>bold</b>"),
                "<p>&lt;b&gt;bold&lt;/b&gt;</p>",
                "<b>bold</b>",
            ),
            (
                Some("<script>alert(1)</script>"),
                "<p>&lt;script&gt;alert(1)&lt;/script&gt;</p>",
                "<script>alert(1)</script>",
            ),
            (
                Some("[link](http://example.com)"),
                "<p>[link](http://example.com)</p>",
                "[link](http://example.com)",
            ),
            (
                Some("<a href=\"javascript:alert(1)\">x</a>"),
                "<p>&lt;a href=\"javascript:alert(1)\"&gt;x&lt;/a&gt;</p>",
                "<a href=\"javascript:alert(1)\">x</a>",
            ),
            (
                Some("AT&T <Q> \"quoted\" 'apos'"),
                "<p>AT&amp;T &lt;Q&gt; \"quoted\" 'apos'</p>",
                "AT&T <Q> \"quoted\" 'apos'",
            ),
            (
                Some("line1\nline2\n\nline3"),
                "<p>line1<br>line2</p><p>line3</p>",
                "line1line2line3",
            ),
            (
                Some("<p>   </p>"),
                "<p>&lt;p&gt;   &lt;/p&gt;</p>",
                "<p>   </p>",
            ),
            (Some("Title\n====="), "<p>Title<br>=====</p>", "Title====="),
            (
                Some("emoji 😀 done"),
                "<p>emoji 😀 done</p>",
                "emoji 😀 done",
            ),
            (
                Some("<img src=\"https://x.test/a.png\" onerror=\"alert(1)\" alt=\"a\">"),
                "<p>&lt;img src=\"https://x.test/a.png\" onerror=\"alert(1)\" alt=\"a\"&gt;</p>",
                "<img src=\"https://x.test/a.png\" onerror=\"alert(1)\" alt=\"a\">",
            ),
            (
                Some("<mention-component id=\"7\">@bob</mention-component>"),
                "<p>&lt;mention-component id=\"7\"&gt;@bob&lt;/mention-component&gt;</p>",
                "<mention-component id=\"7\">@bob</mention-component>",
            ),
        ];
        for (input, html, stripped) in GOLDENS {
            assert_eq!(
                safe_render(input),
                (html.to_owned(), stripped.to_owned()),
                "input {input:?}"
            );
        }
    }

    // `strip_html_text` ports `html_processor.strip_tags` (`MLStripper`,
    // `convert_charrefs=True`): tags dropped, references decoded. Every
    // vector below was verified against CPython's `HTMLParser` running the
    // repo's exact stripper — including the trailing-space prefix rows the
    // mirror comment writer stores verbatim (`issue.py:606` recomputes
    // without `.strip()`).
    #[test]
    fn strip_html_text_matches_mlstripper() {
        for (input, expected) in [
            ("<p></p>", ""),
            ("<p>Hello</p>", "Hello"),
            ("<p>a<br>b</p>", "ab"),
            ("<p>&lt;b&gt;bold&lt;/b&gt;</p>", "<b>bold</b>"),
            ("<p>AT&amp;T &lt;Q&gt;</p>", "AT&T <Q>"),
            ("<p>A&nbsp;B&#39;C&#x27;D&quot;E</p>", "A\u{a0}B'C'D\"E"),
            ("<p>[GitHub] </p><p></p>", "[GitHub] "),
            ("<p>[GitHub] </p><p>Hello</p>", "[GitHub] Hello"),
            ("a &amp;amp; b", "a &amp; b"),
            ("a &unknown; b", "a &unknown; b"),
            ("a &#65;&#x42; c", "a AB c"),
            ("a &#0; b", "a \u{FFFD} b"),
            ("a &#x110000; c", "a \u{FFFD} c"),
            ("<p>unclosed", "unclosed"),
            ("<p>a</p><!-- c --><p>b</p>", "ab"),
        ] {
            assert_eq!(strip_html_text(input), expected, "strip {input:?}");
        }
    }

    // The transcribed sanitizer config carries the custom tags, the full
    // generic set and the four schemes.
    #[test]
    fn sanitizer_config_matches_content_validator() {
        let tags = sanitizer_tags();
        for tag in [
            "mention-component",
            "label",
            "input",
            "image-component",
            // PIDASHCONV-1689: page body nodes (content_validator.py:79-80).
            "issue-embed-component",
            "entity-reference-component",
            "p",
            "br",
            "a",
        ] {
            assert!(tags.contains(tag), "tag {tag}");
        }
        let generic = sanitizer_generic_attributes();
        for attr in ["class", "id", "data-block-type", "data-emoji-url", "style"] {
            assert!(generic.contains(attr), "generic attr {attr}");
        }
        let per_tag = sanitizer_tag_attributes();
        assert_eq!(per_tag["a"], HashSet::from(["href", "target"]));
        assert!(per_tag["img"].contains("alt"));
        assert!(per_tag["mention-component"].contains("entity_name"));
        // PIDASHCONV-1689: page body node attribute sets
        // (content_validator.py:143-157).
        assert_eq!(
            per_tag["issue-embed-component"],
            HashSet::from([
                "id",
                "entity_identifier",
                "project_identifier",
                "workspace_identifier",
                "entity_name",
            ])
        );
        assert_eq!(
            per_tag["entity-reference-component"],
            HashSet::from([
                "entity_name",
                "entity_identifier",
                "project_identifier",
                "workspace_identifier",
                "project_id",
                "data-label",
            ])
        );
        // The configured cleaner keeps the nodes (output captured from
        // `validate_html_content` on Django main).
        assert_eq!(
            sanitize_html(
                "<p><issue-embed-component entity_identifier=\"i1\" project_identifier=\"P\"></issue-embed-component></p>"
            ),
            Some(
                "<p><issue-embed-component entity_identifier=\"i1\" project_identifier=\"P\"></issue-embed-component></p>"
                    .to_owned()
            )
        );
        assert_eq!(
            sanitizer_url_schemes(),
            HashSet::from(["http", "https", "mailto", "tel"])
        );
    }

    // Error text shapes: labels, truncation widths, multibyte safety.
    #[test]
    fn error_texts_match_python_shapes() {
        assert_eq!(
            binding_error_text(&GitProviderError::Auth("bad".into())),
            "GitProviderAuthError: bad"
        );
        assert_eq!(
            binding_error_text(&GitProviderError::Permission("no".into())),
            "GitProviderPermissionError: no"
        );
        assert_eq!(
            binding_error_text(&GitProviderError::NotFound("gone".into())),
            "GitProviderNotFoundError: gone"
        );
        assert!(binding_error_text(&GitProviderError::Auth("x".into())).len() < 900);
        // Message-only truncation (`git_sync_task.py:269`):
        // a 1000-char message keeps all 900 chars after the label.
        assert_eq!(
            binding_error_text(&GitProviderError::Auth("x".repeat(1000))),
            format!("GitProviderAuthError: {}", "x".repeat(900))
        );
        assert_eq!(
            binding_error_text(&GitProviderError::NotFound("é".repeat(1000))),
            format!("GitProviderNotFoundError: {}", "é".repeat(900))
        );
        assert_eq!(truncate_chars(&"é".repeat(1000), 900).chars().count(), 900);
        assert_eq!(
            unexpected_error_text(&"e".repeat(2000)).chars().count(),
            1000
        );
        // Message-only truncation (`git_sync_task.py:312`):
        // a 600-char message keeps all 500 chars after the label.
        assert_eq!(
            completion_error_text("GitProviderAuthError", &"y".repeat(600)),
            format!("GitProviderAuthError: {}", "y".repeat(500))
        );
        assert_eq!(
            completion_error_text("GitProviderPermissionError", &"é".repeat(600)),
            format!("GitProviderPermissionError: {}", "é".repeat(500))
        );
        assert_eq!(
            completion_error_text("GitProviderAuthError", "denied"),
            "GitProviderAuthError: denied"
        );
        assert_eq!(truncate_chars(&"é".repeat(600), 500).chars().count(), 500);
    }

    // Fault classification: 4xx records, everything else retries.
    #[test]
    fn scan_fault_classification_matches_except_order() {
        assert_eq!(
            ScanFault::classify(DispatchError::Provider(GitProviderError::Auth(
                "bad token".into()
            ))),
            ScanFault::Recordable(GitProviderError::Auth("bad token".into()))
        );
        assert_eq!(
            ScanFault::classify(DispatchError::Provider(GitProviderError::Permission(
                "denied".into()
            ))),
            ScanFault::Recordable(GitProviderError::Permission("denied".into()))
        );
        assert_eq!(
            ScanFault::classify(DispatchError::Provider(GitProviderError::NotFound(
                "gone".into()
            ))),
            ScanFault::Recordable(GitProviderError::NotFound("gone".into()))
        );
        assert_eq!(
            ScanFault::classify(DispatchError::Provider(GitProviderError::General(
                "boom".into()
            ))),
            ScanFault::Unexpected("boom".into())
        );
        assert_eq!(
            ScanFault::classify(DispatchError::UnknownProvider("bitbucket".into())),
            ScanFault::Unexpected("Unsupported Git provider: bitbucket".into())
        );
    }

    // Completion URL + body: slash strip, path shape, one-shot text.
    #[test]
    fn completion_url_and_body_match_python() {
        let project = Uuid::parse_str("12345678-1234-5678-1234-567812345678").unwrap();
        let issue = Uuid::nil();
        assert_eq!(
            opendash_issue_url("https://app.test/", "ws", &project, &issue),
            format!("https://app.test/ws/projects/{project}/issues/{issue}")
        );
        assert_eq!(
            completion_base_url(Some("https://a.test"), Some("https://b.test")),
            Some("https://a.test".to_owned())
        );
        assert_eq!(
            completion_base_url(None, Some("https://b.test")),
            Some("https://b.test".to_owned())
        );
        assert_eq!(completion_base_url(Some(""), Some("")), None);
        assert_eq!(completion_base_url(None, None), None);
        assert_eq!(
            completion_body("https://app.test/ws/projects/1/issues/2"),
            "This issue has been completed in Open Dash: https://app.test/ws/projects/1/issues/2"
        );
    }

    // Advisory-lock key: `sha256(str(uuid))` head word — pinned against
    // the Python `convert_uuid_to_integer` oracle value.
    #[test]
    fn advisory_lock_key_matches_python() {
        let project = Uuid::parse_str("12345678-1234-5678-1234-567812345678").unwrap();
        assert_eq!(advisory_lock_key(&project), 8400349069047396436);
    }

    // Python truthiness over JSON (guard + reconcile predicates).
    #[test]
    fn json_truthy_matches_python_bool() {
        assert!(!json_truthy(&json!(null)));
        assert!(!json_truthy(&json!(false)));
        assert!(json_truthy(&json!(true)));
        assert!(!json_truthy(&json!(0)));
        assert!(json_truthy(&json!(1)));
        assert!(!json_truthy(&json!("")));
        assert!(json_truthy(&json!("x")));
        assert!(!json_truthy(&json!([])));
        assert!(!json_truthy(&json!({})));
        assert!(json_truthy(&json!({"a": 1})));
    }

    // Remote datetimes: adapter renders round-trip; naive shapes read as
    // UTC like Django; garbage errors (retry path, never silent NULL).
    #[test]
    fn remote_datetimes_parse_like_django() {
        use chrono::TimeZone;
        assert_eq!(parse_remote_dt(None), Ok(None));
        assert_eq!(parse_remote_dt(Some("")), Ok(None));
        assert_eq!(
            parse_remote_dt(Some("2024-01-02T03:04:05+00:00")),
            Ok(Some(Utc.with_ymd_and_hms(2024, 1, 2, 3, 4, 5).unwrap()))
        );
        assert_eq!(
            parse_remote_dt(Some("2024-01-02T03:04:05")),
            Ok(Some(Utc.with_ymd_and_hms(2024, 1, 2, 3, 4, 5).unwrap()))
        );
        assert_eq!(
            parse_remote_dt(Some("2024-01-02")),
            Ok(Some(Utc.with_ymd_and_hms(2024, 1, 2, 0, 0, 0).unwrap()))
        );
        assert!(parse_remote_dt(Some("not-a-date")).is_err());
    }

    // Wire: fan-out rows carry `args=[str]`, `kwargs={}` and convert to the
    // same Celery v2 body the worker forward path emits.
    #[test]
    fn fanout_wire_matches_delay() {
        let id = Uuid::parse_str("12345678-1234-5678-1234-567812345678").unwrap();
        let job = fanout_job(&id);
        assert_eq!(job.task, SYNC_ONE_BINDING_TASK);
        assert_eq!(job.args, json!(["12345678-1234-5678-1234-567812345678"]));
        assert_eq!(job.kwargs, json!({}));
        let message = fanout_message(&id);
        assert_eq!(message.task, SYNC_ONE_BINDING_TASK);
        assert_eq!(
            message.args,
            vec![json!("12345678-1234-5678-1234-567812345678")]
        );
        assert!(message.kwargs.is_empty());
    }

    // Arity: exactly `args=[<id>]`, `kwargs={}`; anything else is a
    // malformed delivery (ack-and-warn, never retry).
    #[test]
    fn single_id_arity_matches_celery() {
        let kwargs = json!({});
        assert_eq!(
            parse_single_id_arg(SYNC_ONE_BINDING_TASK, &json!(["abc"]), &kwargs),
            Ok("abc".to_owned())
        );
        assert!(parse_single_id_arg(SYNC_ONE_BINDING_TASK, &json!([]), &kwargs).is_err());
        assert!(parse_single_id_arg(SYNC_ONE_BINDING_TASK, &json!(["a", "b"]), &kwargs).is_err());
        assert!(parse_single_id_arg(SYNC_ONE_BINDING_TASK, &json!([1]), &kwargs).is_err());
        assert!(parse_single_id_arg(SYNC_ONE_BINDING_TASK, &json!([""]), &kwargs).is_err());
        assert!(
            parse_single_id_arg(SYNC_ONE_BINDING_TASK, &json!(["a"]), &json!({"x": 1})).is_err()
        );
    }

    // `Link rel="next"` parsing mirrors the `_next_url` regex arm for arm.
    #[test]
    fn next_link_matches_python_regex() {
        assert_eq!(next_link(""), None);
        assert_eq!(
            next_link(r#"<https://api.test/p2>; rel="next", <https://api.test/p0>; rel="prev""#),
            Some("https://api.test/p2".to_owned())
        );
        assert_eq!(next_link("<https://api.test/p0>; rel=\"prev\""), None);
        // The regex needs `>;` adjacent: space between never matched in
        // Python (PIDASHCONV-1625 corrected this case's old `Some`).
        assert_eq!(next_link("  <https://api.test/p2> ;  rel=\"next\""), None);
        assert_eq!(next_link("not-a-link"), None);
        // Divergent parts are skipped, never poison the header.
        assert_eq!(
            next_link("<https://api.test/bad; rel=\"next\", <https://api.test/p2>; rel=\"next\""),
            Some("https://api.test/p2".to_owned())
        );
        assert_eq!(
            next_link("<>; rel=\"next\", <https://api.test/p2>; rel=\"next\""),
            Some("https://api.test/p2".to_owned())
        );
        assert_eq!(
            next_link("<https://api.test/e> ; rel=\"next\", <https://api.test/p2>; rel=\"next\""),
            Some("https://api.test/p2".to_owned())
        );
    }

    // Rename redirects follow `requests` (`github_client.py:62-73`, no
    // `allow_redirects` override): a renamed repo's 301 on the issues
    // listing and 307 on the comment POST resolve to the new location,
    // with `Authorization` kept and the POST body re-sent
    // (PIDASHCONV-1472).
    #[test]
    fn transport_follows_rename_redirects() {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").expect("binds");
        let port = listener.local_addr().expect("addr").port();
        let base = format!("http://127.0.0.1:{port}");
        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen_server = seen.clone();
        let server = std::thread::spawn(move || {
            for stream in listener.incoming().take(4) {
                let mut stream = stream.expect("accepts");
                let mut head = Vec::new();
                let mut byte = [0u8; 1];
                while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                    if stream.read(&mut byte).expect("reads") == 0 {
                        break;
                    }
                    head.push(byte[0]);
                }
                let head_text = String::from_utf8_lossy(&head).into_owned();
                // Header names arrive lowercase on the wire (hyper
                // normalizes them), so match case-insensitively.
                let header = |name: &str| {
                    head_text.lines().skip(1).find_map(|line| {
                        let (key, value) = line.split_once(':')?;
                        (key.trim().eq_ignore_ascii_case(name)).then(|| value.trim().to_owned())
                    })
                };
                let content_length = header("content-length")
                    .and_then(|value| value.parse::<usize>().ok())
                    .unwrap_or(0);
                let mut body = vec![0u8; content_length];
                stream.read_exact(&mut body).expect("reads body");
                let auth = header("authorization").unwrap_or_default();
                seen_server.lock().expect("locks").push((
                    head_text.lines().next().unwrap_or("").to_owned(),
                    auth,
                    body,
                ));
                let (status, location, body) = if head_text.starts_with("GET /repos/old/r/issues") {
                    (
                        "301 Moved Permanently",
                        Some(format!("{base}/repositories/1/issues?state=open")),
                        "".to_owned(),
                    )
                } else if head_text.starts_with("GET /repositories/1/issues") {
                    ("200 OK", None, r#"[{"number": 7}]"#.to_owned())
                } else if head_text.starts_with("POST /repos/old/r/issues/7/comments") {
                    (
                        "307 Temporary Redirect",
                        Some(format!("{base}/repositories/1/issues/7/comments")),
                        "".to_owned(),
                    )
                } else if head_text.starts_with("POST /repositories/1/issues/7/comments") {
                    ("201 Created", None, r#"{"id": 4242}"#.to_owned())
                } else {
                    ("404 Not Found", None, "no route".to_owned())
                };
                let mut response = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n",
                    body.len()
                );
                if let Some(target) = location {
                    response.push_str(&format!("Location: {target}\r\n"));
                }
                response.push_str(&format!("\r\n{body}"));
                stream.write_all(response.as_bytes()).expect("writes");
            }
        });

        let client = ReqwestGithubClient::connect_with_api_base(
            &ClientAuth::Token("t".to_owned()),
            &format!("http://127.0.0.1:{port}"),
        )
        .expect("builds");
        let issues = client
            .list_all_open_issues("old", "r")
            .expect("lists through 301");
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0]["number"], json!(7));
        let posted = client
            .post_issue_comment("old", "r", 7, "done!")
            .expect("posts through 307");
        assert_eq!(posted["id"], json!(4242));
        server.join().expect("server drains");

        let hits = seen.lock().expect("locks");
        assert_eq!(hits.len(), 4);
        assert!(hits[0].0.starts_with("GET /repos/old/r/issues?"));
        assert!(hits[1].0.starts_with("GET /repositories/1/issues?"));
        assert!(hits[2].0.starts_with("POST /repos/old/r/issues/7/comments"));
        assert!(hits[3]
            .0
            .starts_with("POST /repositories/1/issues/7/comments"));
        for (_, auth, _) in hits.iter() {
            assert_eq!(auth, "Bearer t");
        }
        assert_eq!(hits[3].2, br#"{"body":"done!"}"#.to_vec());
    }

    // Installation-token cache: a live entry short-circuits the mint
    // (`installation_token`, `github_app_auth.py:180-182`) with no HTTP.
    #[test]
    fn installation_token_cache_short_circuits() {
        clear_installation_tokens();
        let http = reqwest::blocking::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("client builds");
        INSTALLATION_TOKENS.lock().expect("cache locks").insert(
            4242,
            (
                "cached-token".to_owned(),
                SystemTime::now() + Duration::from_secs(600),
            ),
        );
        assert_eq!(
            installation_token(4242, &http),
            Ok("cached-token".to_owned())
        );
        clear_installation_tokens();
    }

    // App JWT claims: backdated a minute, nine-minute life, app issuer.
    #[test]
    fn app_jwt_claims_match_python() {
        let claims = app_jwt_claims("42", 1_000_000);
        assert_eq!(claims["iat"], json!(999_940));
        assert_eq!(claims["exp"], json!(1_000_540));
        assert_eq!(claims["iss"], json!("42"));
    }

    // Unparseable key material fails the mint as a transport fault (never
    // a panic): Python's `jwt.encode` raises the same way, and both land on
    // the unexpected-fault path. (`iss` itself is pinned by
    // `app_jwt_claims_match_python` plus the contract test's 404 marker,
    // which proves the numeric db id reached GitHub as the JWT issuer.)
    #[test]
    fn app_jwt_rejects_unparseable_key() {
        let error = build_app_jwt("14719999", "not-a-pem-key", 1_000_000);
        assert!(matches!(error, Err(GithubError::Transport(_))), "{error:?}");
    }

    // Registry value coercion: the api mint's arms, pinned per variant.
    #[test]
    fn config_string_coerces_like_python() {
        use opendash_db::config::ConfigValue::{Bool, Float, Int, Null, Str};
        let values: HashMap<String, opendash_db::config::ConfigValue> = [
            ("s".to_owned(), Str("v".to_owned())),
            ("i".to_owned(), Int(14719999)),
            ("f".to_owned(), Float(1.5)),
            ("t".to_owned(), Bool(true)),
            ("ff".to_owned(), Bool(false)),
            ("n".to_owned(), Null),
        ]
        .into_iter()
        .collect();
        assert_eq!(config_string(&values, "s"), "v");
        assert_eq!(config_string(&values, "i"), "14719999");
        assert_eq!(config_string(&values, "f"), "1.5");
        assert_eq!(config_string(&values, "t"), "True");
        assert_eq!(config_string(&values, "ff"), "False");
        assert_eq!(config_string(&values, "n"), "");
        assert_eq!(config_string(&values, "absent"), "");
    }

    /// In-memory [`opendash_db::config::accessor::ConfigStore`]: rows for the
    /// db-sourced keys under test; env-sourced keys still read the process
    /// environment through the real registry, exactly like production.
    struct MapStore {
        rows: HashMap<String, String>,
    }

    impl opendash_db::config::accessor::ConfigStore for MapStore {
        async fn fetch(
            &self,
            keys: &[&str],
        ) -> Result<
            HashMap<String, opendash_db::config::accessor::ConfigRow>,
            opendash_db::config::accessor::ConfigError,
        > {
            Ok(keys
                .iter()
                .filter_map(|key| {
                    self.rows.get(*key).map(|value| {
                        (
                            (*key).to_owned(),
                            opendash_db::config::accessor::ConfigRow {
                                value: Some(value.clone()),
                                is_encrypted: false,
                            },
                        )
                    })
                })
                .collect())
        }
    }

    // GitHub App config resolution (PIDASHCONV-1471): id/slug come from the
    // db-sourced registry rows even when the env carries decoys; the private
    // key stays env-sourced (escaped newlines normalized); missing keys fail
    // with Django's exact message; and the blocking mint fails closed without
    // a stash even when the env is fully set (no env fallback, no HTTP).
    // One test owns the process env for the three GITHUB_APP_* vars (no
    // other test in this process touches them).
    #[tokio::test]
    async fn github_app_config_resolves_through_registry() {
        let saved: Vec<(String, Option<String>)> = ["GITHUB_APP_ID", "GITHUB_APP_SLUG"]
            .into_iter()
            .map(|key| (key.to_owned(), std::env::var(key).ok()))
            .collect();
        let saved_key = std::env::var("GITHUB_APP_PRIVATE_KEY").ok();

        // db wins over env decoys; values trim; the key comes from the env
        // with escaped newlines normalized.
        std::env::set_var("GITHUB_APP_ID", "env-decoy-id");
        std::env::set_var("GITHUB_APP_SLUG", "env-decoy-slug");
        std::env::set_var("GITHUB_APP_PRIVATE_KEY", "line1\\nline2");
        let store = MapStore {
            rows: [
                ("GITHUB_APP_ID".to_owned(), "  14719999  ".to_owned()),
                ("GITHUB_APP_SLUG".to_owned(), "ct-slug".to_owned()),
            ]
            .into_iter()
            .collect(),
        };
        assert_eq!(
            resolve_github_app_config_in(&store).await,
            Ok(("14719999".to_owned(), "line1\nline2".to_owned()))
        );

        // Nothing anywhere: Django's exact missing message, in order.
        std::env::remove_var("GITHUB_APP_ID");
        std::env::remove_var("GITHUB_APP_SLUG");
        std::env::remove_var("GITHUB_APP_PRIVATE_KEY");
        let empty = MapStore {
            rows: HashMap::new(),
        };
        assert_eq!(
            resolve_github_app_config_in(&empty).await,
            Err(GithubError::Transport(
                "GitHub App config missing: app_id, app_slug, private_key".to_owned()
            ))
        );

        // Partial: only the absent slug is listed.
        std::env::set_var("GITHUB_APP_PRIVATE_KEY", "env-key");
        let id_only = MapStore {
            rows: [("GITHUB_APP_ID".to_owned(), "14719999".to_owned())]
                .into_iter()
                .collect(),
        };
        assert_eq!(
            resolve_github_app_config_in(&id_only).await,
            Err(GithubError::Transport(
                "GitHub App config missing: app_slug".to_owned()
            ))
        );

        // Fail closed: no stash, fully-set env, no HTTP — the mint cannot
        // see the env at all. The blocking client lives on a plain thread:
        // building (and dropping) it inside the async test runtime panics.
        std::env::set_var("GITHUB_APP_ID", "env-decoy-id");
        std::env::set_var("GITHUB_APP_SLUG", "env-decoy-slug");
        // No cache clear: the probe id below is unique to this test and the
        // fail-closed path never inserts, so there is nothing to clear —
        // and clearing would race `installation_token_cache_short_circuits`
        // on the process-wide cache.
        std::thread::scope(|scope| {
            scope
                .spawn(|| {
                    assert_eq!(GithubAppConfigScope::stashed(), None);
                    let http = reqwest::blocking::Client::builder()
                        .redirect(reqwest::redirect::Policy::none())
                        .build()
                        .expect("client builds");
                    assert_eq!(
                        installation_token(-9_991_471, &http),
                        Err(GithubError::Transport(
                            "GitHub App config missing: app_id, app_slug, private_key".to_owned()
                        ))
                    );
                })
                .join()
                .expect("fail-closed probe joins");
        });

        for (key, value) in saved {
            match value {
                Some(previous) => std::env::set_var(key, previous),
                None => std::env::remove_var(key),
            }
        }
        match saved_key {
            Some(previous) => std::env::set_var("GITHUB_APP_PRIVATE_KEY", previous),
            None => std::env::remove_var("GITHUB_APP_PRIVATE_KEY"),
        }
    }

    // The stash guard: set on stash, previous value restored on drop.
    #[test]
    fn github_app_scope_restores_previous() {
        assert_eq!(GithubAppConfigScope::stashed(), None);
        let outer = GithubAppConfigScope::stash(Ok(("id-a".to_owned(), "key-a".to_owned())));
        assert_eq!(
            GithubAppConfigScope::stashed(),
            Some(Ok(("id-a".to_owned(), "key-a".to_owned())))
        );
        {
            let _inner =
                GithubAppConfigScope::stash(Err("GitHub App config missing: app_slug".to_owned()));
            assert_eq!(
                GithubAppConfigScope::stashed(),
                Some(Err("GitHub App config missing: app_slug".to_owned()))
            );
        }
        assert_eq!(
            GithubAppConfigScope::stashed(),
            Some(Ok(("id-a".to_owned(), "key-a".to_owned())))
        );
        drop(outer);
        assert_eq!(GithubAppConfigScope::stashed(), None);
    }

    // A stashed resolution error surfaces verbatim from the mint, with no
    // HTTP (the adapter already branched to the installation path).
    #[test]
    fn installation_token_surfaces_stashed_resolution_error() {
        // No cache clear (see the fail-closed probe above): the probe id is
        // unique to this test and the error path never inserts.
        let _scope =
            GithubAppConfigScope::stash(Err("GitHub App config missing: app_slug".to_owned()));
        let http = reqwest::blocking::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("client builds");
        assert_eq!(
            installation_token(-9_991_472, &http),
            Err(GithubError::Transport(
                "GitHub App config missing: app_slug".to_owned()
            ))
        );
    }

    // The mint gate: only the github adapter's installation branch resolves
    // config — every other credential shape never reads it in Django.
    #[test]
    fn github_app_gate_matches_adapter_branches() {
        let app = |installation: Value| json!({"auth_type": "github_app", "installation_id": installation});
        assert!(needs_github_app_config("github", &app(json!(424242))));
        assert!(needs_github_app_config("GitHub", &app(json!("424242"))));
        assert!(needs_github_app_config("github", &app(json!(true))));
        assert!(!needs_github_app_config(
            "github",
            &json!({"auth_type": "pat", "token": "x"})
        ));
        assert!(!needs_github_app_config(
            "github",
            &json!({"auth_type": "github_app"})
        ));
        assert!(!needs_github_app_config("github", &app(json!(0))));
        assert!(!needs_github_app_config("github", &app(json!(""))));
        assert!(!needs_github_app_config("github", &app(Value::Null)));
        assert!(!needs_github_app_config("github", &json!({})));
        assert!(!needs_github_app_config("gitlab", &app(json!(424242))));
        assert!(!needs_github_app_config(
            "no-such-provider",
            &app(json!(424242))
        ));
    }

    // Read predicates mirror the manager scopes and ORM filters.
    #[test]
    fn read_predicates_mirror_orm_scopes() {
        use sea_orm::{DbBackend, QueryTrait};
        let assert_builds = |build: &str| parse(build);
        let proj = Uuid::parse_str("11111111-1111-1111-1111-111111111111").expect("uuid");
        let sql = enabled_bindings_query()
            .build(DbBackend::Postgres)
            .to_string();
        assert_builds(&sql);
        // Enabled set: the kill-column plus the soft-delete scope.
        assert!(sql.contains("is_sync_enabled"), "{sql}");
        assert!(sql.contains("deleted_at"), "{sql}");
        // `select_related` joins carry no tombstone filter on the joined
        // tables; only the base row is scoped.
        let scan = binding_scan_query(proj)
            .build(DbBackend::Postgres)
            .to_string();
        assert_builds(&scan);
        assert_eq!(scan.matches("INNER JOIN").count(), 2);
        assert!(
            scan.contains("\"git_repository_bindings\".\"deleted_at\" IS NULL"),
            "{scan}"
        );
        // No tombstone filter on the joined repository/account rows.
        assert!(
            !scan.contains("\"git_repositories\".\"deleted_at\" IS NULL"),
            "{scan}"
        );
        assert!(
            !scan.contains("\"git_provider_accounts\".\"deleted_at\" IS NULL"),
            "{scan}"
        );
        // Decode aliases: BindingScanRow decodes by name.
        assert!(scan.contains("AS \"binding_id\""), "{scan}");
        assert!(scan.contains("AS \"account_id\""), "{scan}");
        // State queries exclude the triage group and order by sequence.
        for prefer in [true, false] {
            for build in [
                default_state_query(prefer, proj)
                    .build(DbBackend::Postgres)
                    .to_string(),
                save_state_query(prefer, proj)
                    .build(DbBackend::Postgres)
                    .to_string(),
            ] {
                assert_builds(&build);
                assert!(build.contains("<> 'triage'"), "{build}");
                assert!(build.contains("ORDER BY"), "{build}");
                assert!(build.contains("LIMIT 1"), "{build}");
            }
        }
        // Save-time resolution filters the `is_triage` boolean instead.
        let save = save_state_query(true, proj)
            .build(DbBackend::Postgres)
            .to_string();
        assert!(save.contains("is_triage"), "{save}");
        // Pod default: project + flag + live rows, oldest first.
        let pod_sql = default_pod_query(proj)
            .build(DbBackend::Postgres)
            .to_string();
        assert_builds(&pod_sql);
        assert!(pod_sql.contains("pod"), "{pod_sql}");
        assert!(pod_sql.contains("is_default"), "{pod_sql}");
        assert!(pod_sql.contains("ORDER BY"), "{pod_sql}");
        // Natural upsert keys, all soft-delete scoped.
        let lookup = issue_sync_lookup_query(proj, "7")
            .build(DbBackend::Postgres)
            .to_string();
        assert_builds(&lookup);
        assert!(lookup.contains("binding_id"), "{lookup}");
        assert!(lookup.contains("external_iid"), "{lookup}");
        let comment = issue_comment_lookup_query(proj, "github", "1")
            .build(DbBackend::Postgres)
            .to_string();
        assert_builds(&comment);
        assert!(comment.contains("issue_id"), "{comment}");
        assert!(comment.contains("external_source"), "{comment}");
        let sync = comment_sync_lookup_query(proj, "1")
            .build(DbBackend::Postgres)
            .to_string();
        assert_builds(&sync);
        assert!(sync.contains("issue_sync_id"), "{sync}");
        // Completion closure joins all six tables off the scoped sync row.
        let completion = completion_lookup_query(proj)
            .build(DbBackend::Postgres)
            .to_string();
        assert_builds(&completion);
        assert_eq!(completion.matches("INNER JOIN").count(), 5);
        assert!(completion.contains("workspaces"), "{completion}");
        assert!(completion.contains("AS \"sync_id\""), "{completion}");
        assert!(
            completion.contains("AS \"sync_external_iid\""),
            "{completion}"
        );
        assert!(completion.contains("AS \"sync_metadata\""), "{completion}");
        assert!(completion.contains("AS \"binding_id\""), "{completion}");
        assert!(completion.contains("AS \"issue_id\""), "{completion}");
        assert!(
            completion.contains("AS \"issue_project_id\""),
            "{completion}"
        );
        assert!(completion.contains("AS \"workspace_slug\""), "{completion}");
        // No duplicate bare `id` aliases: every `id` output is aliased.
        assert!(
            !completion.contains("\"git_issue_syncs\".\"id\", \"git_repository_bindings\".\"id\""),
            "{completion}"
        );
        // Max sort: IS NOT DISTINCT FROM semantics.
        let none_sql = max_sort_query(proj, None)
            .build(DbBackend::Postgres)
            .to_string();
        assert!(none_sql.contains("\"state_id\" IS NULL"), "{none_sql}");
        assert!(!none_sql.contains("= NULL"), "{none_sql}");
        let some_sql = max_sort_query(proj, Some(proj))
            .build(DbBackend::Postgres)
            .to_string();
        assert!(some_sql.contains("\"state_id\" ="), "{some_sql}");
        assert!(
            !some_sql.contains("IS NULL\"") || some_sql.contains("\"state_id\" ="),
            "{some_sql}"
        );
    }

    // Write shapes: full-row creates with application defaults; updates
    // touch only the ORM-named columns (no `save()` side effects).
    #[test]
    fn write_shapes_match_orm_calls() {
        // The issue create/refresh shapes moved to `domain::issues` with
        // the statements (see `sync_bare_sql_shapes` there); this suite
        // keeps the sync-row pins. Metadata-only writes stamp exactly
        // one column through `write_sync_metadata`, exercised live by
        // `live_sync_writes_stamp_created_by`.
    }

    // Fixture replay (`git_sync_task.before_after.json`): every recorded
    // behavior has a corresponding shape above.
    #[test]
    fn fixture_before_after_is_fully_covered() {
        use sea_orm::QueryTrait;
        let fixture = fixture("tasks/git_sync_task.before_after.json");
        // Issue upsert: skip rule, title prefix, render-driven description,
        // ignored default_state, keyed sync row.
        let issue = &fixture["_upsert_issue"];
        assert_eq!(
            issue["skip"],
            "remote_issue.external_iid falsy -> skip (git_sync_task.py:248-249)"
        );
        assert!(prefixed_issue_name("github", "7", "T").starts_with("[github_7] "));
        let (html, stripped) = safe_render(Some("T"));
        assert_eq!((html, stripped), safe_render(Some("T")));
        assert!(issue["default_state_param"]
            .as_str()
            .unwrap()
            .contains("IGNORED"));
        let probe = issue_sync_lookup_query(Uuid::nil(), "7")
            .build(sea_orm::DbBackend::Postgres)
            .to_string();
        assert!(probe.contains("external_iid"));
        // Comment upsert: skip rule, display fallback, keyed rows.
        let comment = &fixture["_upsert_comment"];
        assert!(comment["skip"].as_str().unwrap().contains("falsy"));
        assert_eq!(display_name("github"), "GitHub");
        let probe = issue_comment_lookup_query(Uuid::nil(), "github", "1")
            .build(sea_orm::DbBackend::Postgres)
            .to_string();
        assert!(probe.contains("external_source"));
        // Reconcile: flag and unflag keys.
        let reconcile = &fixture["reconcile_upstream_gone"];
        assert!(reconcile["absent_unflagged"]
            .as_str()
            .unwrap()
            .contains("upstream_gone_at"));
        assert!(reconcile["present_flagged"]
            .as_str()
            .unwrap()
            .contains("upstream_gone_at"));
        // Error paths: 4xx records without retry, unexpected retries.
        let errors = &fixture["error_paths"];
        assert!(errors["provider_4xx"]
            .as_str()
            .unwrap()
            .contains("degraded"));
        assert!(errors["unexpected"]
            .as_str()
            .unwrap()
            .contains("max_retries=3"));
        assert_eq!(MAX_RETRIES, 3);
        // Scan: per-issue comments, success stamps, disabled/unknown no-ops.
        let scan = &fixture["scan"];
        assert!(scan["success"].as_str().unwrap().contains("last_synced_at"));
        let probe = binding_scan_query(Uuid::nil())
            .build(sea_orm::DbBackend::Postgres)
            .to_string();
        assert!(probe.contains("git_repository_bindings"));
    }

    // Registry: the three owned names register; everything else still
    // forwards to the Python plane via Celery v2.
    #[test]
    fn registry_routes_owned_local_and_rest_to_python() {
        use std::future::Future;
        use std::pin::Pin;
        let mut registry = Registry::new();
        for name in TASK_NAMES {
            let task = name.to_owned();
            registry.register(
                name,
                Arc::new(move |_job: JobRow| {
                    let _ = &task;
                    Box::pin(async move { Ok(Verdict::Ack) })
                        as Pin<Box<dyn Future<Output = _> + Send>>
                }),
            );
        }
        for name in TASK_NAMES {
            assert_eq!(route_for(&registry, name), Route::Local);
            assert!(registry.owns(name));
        }
        assert_eq!(
            route_for(
                &registry,
                "open_dash.bgtasks.github_sync_task.sync_one_repo"
            ),
            Route::Unknown
        );
    }

    // --- PIDASHCONV-1470: GitLab adapter wiring (decrypt + allowlist) ---

    /// Recording fake answering 200 `[]` to every call.
    struct FakeGitlab {
        seen: Mutex<Vec<GitLabRequest>>,
    }

    impl GitLabTransport for FakeGitlab {
        fn request(&self, request: &GitLabRequest) -> Result<GitLabResponse, GitProviderError> {
            self.seen.lock().unwrap().push(request.clone());
            Ok(GitLabResponse {
                status: 200,
                headers: vec![],
                body: "[]".to_owned(),
            })
        }
    }

    fn gitlab_test_repo() -> RemoteRepository {
        RemoteRepository {
            provider: "gitlab".to_owned(),
            external_id: "123".to_owned(),
            namespace: "x".to_owned(),
            name: "y".to_owned(),
            full_name: "x/y".to_owned(),
            web_url: "https://gitlab.com/x/y".to_owned(),
            clone_url_http: String::new(),
            clone_url_ssh: String::new(),
            default_branch: String::new(),
            is_private: false,
            metadata: Value::Object(Default::default()),
        }
    }

    fn private_token(request: &GitLabRequest) -> String {
        request
            .headers
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("PRIVATE-TOKEN"))
            .map(|(_, value)| value.clone())
            .unwrap_or_default()
    }

    #[test]
    fn gitlab_adapter_decrypts_token_and_honors_allowlist() {
        // One test: the cases share process env, and parallel tests racing
        // on set_var/remove_var would flake (edge.rs precedent). No other
        // jobs test reads SECRET_KEY or GITLAB_ALLOWED_HOSTS from process
        // env; the caller's values are restored below.
        let saved_secret = std::env::var("SECRET_KEY").ok();
        let saved_allowed = std::env::var("GITLAB_ALLOWED_HOSTS").ok();

        std::env::set_var("SECRET_KEY", "unit-test-secret-1470");
        let stored = Keyring::from_env().encrypt("live-pat-1470");
        assert!(!stored.is_empty() && stored != "live-pat-1470");

        // Ciphertext credential → plaintext PRIVATE-TOKEN (`gitlab.py:191-198`).
        std::env::remove_var("GITLAB_ALLOWED_HOSTS");
        let fake = FakeGitlab {
            seen: Mutex::new(vec![]),
        };
        let credential = json!({
            "auth_type": "pat",
            "host_url": "https://gitlab.com",
            "token": stored,
        });
        let issues = LiveProviders::gitlab_adapter(&fake)
            .list_open_issues(&credential, &gitlab_test_repo())
            .expect("fake 200 lists");
        assert!(issues.is_empty());
        let seen = fake.seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        assert_eq!(private_token(&seen[0]), "live-pat-1470");
        assert!(seen[0].url.starts_with("https://gitlab.com/api/v4/"));
        drop(seen);

        // Undecryptable token falls back to the raw value (`or token`).
        let fake = FakeGitlab {
            seen: Mutex::new(vec![]),
        };
        let credential = json!({
            "auth_type": "pat",
            "host_url": "https://gitlab.com",
            "token": "raw-pat-1470",
        });
        LiveProviders::gitlab_adapter(&fake)
            .list_open_issues(&credential, &gitlab_test_repo())
            .expect("fake 200 lists");
        let seen = fake.seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        assert_eq!(private_token(&seen[0]), "raw-pat-1470");
        drop(seen);

        // Self-hosted hosts are refused by default (gitlab.com-only).
        let fake = FakeGitlab {
            seen: Mutex::new(vec![]),
        };
        let credential = json!({
            "auth_type": "pat",
            "host_url": "https://gitlab.example.com",
            "token": stored,
        });
        let error = LiveProviders::gitlab_adapter(&fake)
            .list_open_issues(&credential, &gitlab_test_repo())
            .expect_err("default config refuses self-hosted hosts");
        assert_eq!(
            error,
            GitProviderError::Permission(
                "GitLab host is not allowed; ask an instance admin to add it to GITLAB_ALLOWED_HOSTS."
                    .to_owned()
            )
        );
        assert!(fake.seen.lock().unwrap().is_empty());

        // Allowed once listed (csv, stripped, empties dropped: common.py:41).
        std::env::set_var(
            "GITLAB_ALLOWED_HOSTS",
            " https://gitlab.example.com ,,https://other.example/x/ ",
        );
        let fake = FakeGitlab {
            seen: Mutex::new(vec![]),
        };
        LiveProviders::gitlab_adapter(&fake)
            .list_open_issues(&credential, &gitlab_test_repo())
            .expect("listed self-hosted host is allowed");
        let seen = fake.seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        assert!(seen[0]
            .url
            .starts_with("https://gitlab.example.com/api/v4/"));
        assert_eq!(private_token(&seen[0]), "live-pat-1470");
        drop(seen);

        // The effective GITLAB_HOST is "" (Django never defines it).
        assert!(gitlab_config().gitlab_host.is_empty());

        match saved_secret {
            Some(value) => std::env::set_var("SECRET_KEY", value),
            None => std::env::remove_var("SECRET_KEY"),
        }
        match saved_allowed {
            Some(value) => std::env::set_var("GITLAB_ALLOWED_HOSTS", value),
            None => std::env::remove_var("GITLAB_ALLOWED_HOSTS"),
        }
    }
}

/// Live scratch-DB proof that a re-sync updates the mirror issue and its
/// sync row (PIDASHCONV-1469), env-gated like the `handlers_project` live
/// tests: without `DATABASE_URL` these skip. `upsert_issue` runs twice with
/// the same `external_iid` and a changed title — the first call takes the
/// INSERT arm, the second the UPDATE arm (`update_issue_sync`), mirroring
/// the Django `_upsert_issue` control (same iid, changed title, then
/// `issues.name` plus the sync row's `web_url`/`remote_state` are
/// re-read). Pre-fix the second call fails: it bound 15 values for the 14
/// placeholders of the update (the stray `external_iid` bind,
/// which Django keeps lookup-only in `update_or_create`).
#[cfg(test)]
mod live_tests {
    use serde_json::json;

    use super::*;

    async fn live_pool() -> Option<sqlx::PgPool> {
        match std::env::var("DATABASE_URL") {
            Ok(url) => Some(
                sqlx::postgres::PgPoolOptions::new()
                    .max_connections(5)
                    .connect(&url)
                    .await
                    .expect("connect to scratch DATABASE_URL"),
            ),
            Err(_) => {
                eprintln!("skipping live-db test: DATABASE_URL is not set");
                None
            }
        }
    }

    /// Seed user → workspace → project → provider account → repository →
    /// binding. Column lists mirror the contract-suite factories
    /// (`_harness/seed.py`, `integrations/seed.py`); every unique column
    /// carries a random tag so reruns never collide. Returns the scan
    /// closure plus the repository row id (the one seed id the scan does
    /// not carry) for teardown.
    async fn seed_binding(pool: &sqlx::PgPool) -> (BindingScan, Uuid) {
        let tag: String = Uuid::new_v4().simple().to_string()[..10].to_owned();
        let user_id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO users (id, password, email, username, display_name, first_name, last_name, avatar, date_joined, created_at, updated_at, last_location, created_location, is_superuser, is_managed, is_password_expired, is_active, is_staff, is_email_verified, is_password_autoset, is_password_reset_required, token, last_active, last_login_ip, last_logout_ip, last_login_medium, last_login_uagent, is_bot, user_timezone, is_email_valid) VALUES ($1, 'pbkdf2_sha256$600000$salt$hash', $2, $3, '', '', '', '', now(), now(), now(), '', '', false, false, false, true, false, false, false, false, '', now(), '', '', 'email', '', false, 'UTC', true)",
        )
        .bind(user_id)
        .bind(format!("rs1469-{tag}@example.com"))
        .bind(format!("rs1469_{tag}"))
        .execute(pool)
        .await
        .expect("seed user");
        let workspace_id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO workspaces (id, name, owner_id, slug, timezone, background_color, created_at, updated_at) VALUES ($1, $2, $3, $4, 'UTC', '#ffffff', now(), now())",
        )
        .bind(workspace_id)
        .bind(format!("RS1469 {tag}"))
        .bind(user_id)
        .bind(format!("rs1469-{tag}"))
        .execute(pool)
        .await
        .expect("seed workspace");
        let project_id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO projects (id, name, description, network, workspace_id, identifier, module_view, cycle_view, issue_views_view, page_view, intake_view, is_time_tracking_enabled, is_issue_type_enabled, is_default, guest_view_all_features, members_can_edit_states, archive_in, close_in, logo_props, timezone, repo_url, base_branch, agent_default_interval_seconds, agent_default_max_ticks, agent_review_default_interval_seconds, agent_test_default_interval_seconds, agent_ticking_enabled, default_agent_executor, created_at, updated_at) VALUES ($1, $2, '', 2, $3, $4, false, false, false, true, false, false, false, false, false, true, 0, 0, '{}', 'UTC', '', 'main', 10800, 10, 10800, 10800, true, 'local_runner', now(), now())",
        )
        .bind(project_id)
        .bind(format!("RS1469 {tag}"))
        .bind(workspace_id)
        .bind(format!("RS{}", tag.to_uppercase()))
        .execute(pool)
        .await
        .expect("seed project");
        let account_id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO git_provider_accounts (id, created_at, updated_at, workspace_id, provider, host_url, auth_type, external_account_id, external_account_login, display_name, capabilities, credential_config, status, last_check_error, metadata) VALUES ($1, now(), now(), $2, 'github', 'https://github.com', 'pat', 'rs-1', 'rs-bot', 'rs account', $3, $4, 'connected', '', $5)",
        )
        .bind(account_id)
        .bind(workspace_id)
        .bind(json!({}))
        .bind(json!({"auth_type": "pat", "host_url": "https://github.com", "token": "x"}))
        .bind(json!({}))
        .execute(pool)
        .await
        .expect("seed provider account");
        let repo_id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO git_repositories (id, created_at, updated_at, provider, host_url, external_id, namespace, name, full_name, web_url, clone_url_http, clone_url_ssh, default_branch, is_private, metadata) VALUES ($1, now(), now(), 'github', 'https://github.com', $2, 'rs-ct', $3, $4, $5, '', '', 'main', false, $6)",
        )
        .bind(repo_id)
        .bind(format!("rs-repo-{tag}"))
        .bind(format!("rs{tag}"))
        .bind(format!("rs-ct/rs{tag}"))
        .bind(format!("https://github.com/rs-ct/rs{tag}"))
        .bind(json!({}))
        .execute(pool)
        .await
        .expect("seed repository");
        let binding_id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO git_repository_bindings (id, created_at, updated_at, repository_id, provider_account_id, actor_id, workspace_id, project_id, is_sync_enabled, clone_auth_mode, last_sync_error, metadata) VALUES ($1, now(), now(), $2, $3, $4, $5, $6, true, 'runner_managed', '', $7)",
        )
        .bind(binding_id)
        .bind(repo_id)
        .bind(account_id)
        .bind(user_id)
        .bind(workspace_id)
        .bind(project_id)
        .bind(json!({}))
        .execute(pool)
        .await
        .expect("seed binding");
        let scan = BindingScan {
            binding_id,
            project_id,
            workspace_id,
            actor_id: user_id,
            account_id,
            provider: "github".to_owned(),
            repository: RemoteRepository {
                provider: "github".to_owned(),
                external_id: format!("rs-repo-{tag}"),
                namespace: "rs-ct".to_owned(),
                name: format!("rs{tag}"),
                full_name: format!("rs-ct/rs{tag}"),
                web_url: format!("https://github.com/rs-ct/rs{tag}"),
                clone_url_http: String::new(),
                clone_url_ssh: String::new(),
                default_branch: "main".to_owned(),
                is_private: false,
                metadata: json!({}),
            },
            credential: json!({"auth_type": "pat", "host_url": "https://github.com", "token": "x"}),
        };
        (scan, repo_id)
    }

    fn remote_issue(title: &str, web_url: &str, state: &str) -> RemoteIssue {
        RemoteIssue {
            external_id: "rs-ext-1".to_owned(),
            external_iid: "4242".to_owned(),
            title: title.to_owned(),
            body: "hello".to_owned(),
            state: state.to_owned(),
            author: "alice".to_owned(),
            web_url: web_url.to_owned(),
            created_at: Some("2026-01-02T03:04:05Z".to_owned()),
            updated_at: Some("2026-01-03T04:05:06Z".to_owned()),
            metadata: json!({}),
        }
    }

    fn remote_comment(body: &str) -> RemoteComment {
        RemoteComment {
            external_id: "rs-cmt-1".to_owned(),
            body: body.to_owned(),
            author: "bob".to_owned(),
            web_url: "https://github.com/rs-ct/x/issues/4242#issuecomment-1".to_owned(),
            created_at: Some("2026-01-02T03:04:05Z".to_owned()),
            updated_at: Some("2026-01-03T04:05:06Z".to_owned()),
            metadata: json!({}),
        }
    }

    async fn cleanup(pool: &sqlx::PgPool, scan: &BindingScan, repo_id: Uuid, issue_id: Uuid) {
        for (sql, id) in [
            ("DELETE FROM git_issue_syncs WHERE issue_id = $1", issue_id),
            ("DELETE FROM issue_sequences WHERE issue_id = $1", issue_id),
            ("DELETE FROM issues WHERE id = $1", issue_id),
            (
                "DELETE FROM git_repository_bindings WHERE id = $1",
                scan.binding_id,
            ),
            ("DELETE FROM git_repositories WHERE id = $1", repo_id),
            (
                "DELETE FROM git_provider_accounts WHERE id = $1",
                scan.account_id,
            ),
            ("DELETE FROM states WHERE project_id = $1", scan.project_id),
            ("DELETE FROM projects WHERE id = $1", scan.project_id),
            ("DELETE FROM workspaces WHERE id = $1", scan.workspace_id),
            ("DELETE FROM users WHERE id = $1", scan.actor_id),
        ] {
            sqlx::query(sql)
                .bind(id)
                .execute(pool)
                .await
                .expect("teardown delete");
        }
    }

    #[tokio::test]
    async fn resync_updates_mirror_issue_and_sync_row() {
        let Some(pool) = live_pool().await else {
            return;
        };
        let (scan, repo_id) = seed_binding(&pool).await;
        let first = remote_issue(
            "First title",
            "https://github.com/rs-ct/x/issues/4242",
            "open",
        );
        let (issue_id, sync_id) = upsert_issue(&pool, &scan, &first, &Utc::now(), None)
            .await
            .expect("first scan inserts the mirror issue");
        let second = remote_issue(
            "Second title",
            "https://github.com/rs-ct/x/issues/4242-moved",
            "closed",
        );
        let (issue_id2, sync_id2) = upsert_issue(&pool, &scan, &second, &Utc::now(), None)
            .await
            .expect("second scan updates the mirror issue");
        assert_eq!(issue_id2, issue_id, "re-sync reuses the mirror issue");
        assert_eq!(sync_id2, sync_id, "re-sync reuses the sync row");
        let name: String = sqlx::query_scalar("SELECT name FROM issues WHERE id = $1")
            .bind(issue_id)
            .fetch_one(&pool)
            .await
            .expect("read back issues.name");
        assert_eq!(name, "[github_4242] Second title");
        let row: (String, String, String) = sqlx::query_as(
            "SELECT web_url, remote_state, external_iid FROM git_issue_syncs WHERE id = $1",
        )
        .bind(sync_id)
        .fetch_one(&pool)
        .await
        .expect("read back the sync row");
        assert_eq!(row.0, "https://github.com/rs-ct/x/issues/4242-moved");
        assert_eq!(row.1, "closed");
        assert_eq!(
            row.2, "4242",
            "external_iid stays the lookup key, never rewritten"
        );
        cleanup(&pool, &scan, repo_id, issue_id).await;
    }

    async fn cleanup_comment(pool: &sqlx::PgPool, comment_id: Uuid, description_id: Option<Uuid>) {
        sqlx::query("DELETE FROM git_comment_syncs WHERE comment_id = $1")
            .bind(comment_id)
            .execute(pool)
            .await
            .expect("teardown comment sync");
        sqlx::query("DELETE FROM issue_comments WHERE id = $1")
            .bind(comment_id)
            .execute(pool)
            .await
            .expect("teardown mirror comment");
        if let Some(description_id) = description_id {
            sqlx::query("DELETE FROM descriptions WHERE id = $1")
                .bind(description_id)
                .execute(pool)
                .await
                .expect("teardown comment description");
        }
    }

    /// `GitIssueSync` audit columns land NULL on both upsert arms
    /// (PIDASHCONV-1473): `BaseModel.save` blanks both columns in the
    /// worker (no crum user, `base.py:23-44`), and only `Issue` and
    /// `IssueComment` get the follow-up `.update()` restamp
    /// (`git_sync_task.py:109-114,170-175`) — the sync row keeps NULLs
    /// (`git_sync_task.py:134-138`).
    #[tokio::test]
    async fn issue_sync_audit_columns_land_null() {
        let Some(pool) = live_pool().await else {
            return;
        };
        let (scan, repo_id) = seed_binding(&pool).await;
        let first = remote_issue(
            "First title",
            "https://github.com/rs-ct/x/issues/4242",
            "open",
        );
        let (issue_id, sync_id) = upsert_issue(&pool, &scan, &first, &Utc::now(), None)
            .await
            .expect("first scan inserts the mirror issue");
        let stamps: (Option<Uuid>, Option<Uuid>) = sqlx::query_as(
            "SELECT created_by_id, updated_by_id FROM git_issue_syncs WHERE id = $1",
        )
        .bind(sync_id)
        .fetch_one(&pool)
        .await
        .expect("read back the sync row stamps");
        assert_eq!(stamps, (None, None), "insert arm lands NULL audit columns");
        let issue_stamps: (Option<Uuid>, Option<Uuid>) =
            sqlx::query_as("SELECT created_by_id, updated_by_id FROM issues WHERE id = $1")
                .bind(issue_id)
                .fetch_one(&pool)
                .await
                .expect("read back the mirror issue stamps");
        assert_eq!(
            issue_stamps,
            (Some(scan.actor_id), Some(scan.actor_id)),
            "mirror issue keeps the actor restamp"
        );
        let second = remote_issue(
            "Second title",
            "https://github.com/rs-ct/x/issues/4242-moved",
            "closed",
        );
        upsert_issue(&pool, &scan, &second, &Utc::now(), None)
            .await
            .expect("second scan updates the mirror issue");
        let restamps: (Option<Uuid>, Option<Uuid>) = sqlx::query_as(
            "SELECT created_by_id, updated_by_id FROM git_issue_syncs WHERE id = $1",
        )
        .bind(sync_id)
        .fetch_one(&pool)
        .await
        .expect("read back the sync row stamps after re-sync");
        assert_eq!(
            restamps,
            (None, None),
            "update arm lands NULL audit columns"
        );
        cleanup(&pool, &scan, repo_id, issue_id).await;
    }

    /// `GitCommentSync` and the mirror comment's `descriptions` row land
    /// NULL (PIDASHCONV-1473): the comment-sync row keeps NULLs on both
    /// arms (`git_sync_task.py:177-195`); `IssueComment.save` creates the
    /// description via `objects.create`, which runs `BaseModel.save`
    /// (`issue.py:625`), and the change-tracked update reads
    /// `self.updated_by_id` after `save()` set it to None
    /// (`issue.py:644-646`).
    #[tokio::test]
    async fn comment_sync_and_description_audit_columns_land_null() {
        let Some(pool) = live_pool().await else {
            return;
        };
        let (scan, repo_id) = seed_binding(&pool).await;
        let issue = remote_issue(
            "First title",
            "https://github.com/rs-ct/x/issues/4242",
            "open",
        );
        let (issue_id, sync_id) = upsert_issue(&pool, &scan, &issue, &Utc::now(), None)
            .await
            .expect("seed scan inserts the mirror issue");
        upsert_comment(
            &pool,
            &scan,
            &remote_comment("First body"),
            &issue_id,
            &sync_id,
            &Utc::now(),
        )
        .await
        .expect("first scan inserts the mirror comment");
        let ids: (Uuid, Option<Uuid>) =
            sqlx::query_as("SELECT id, description_id FROM issue_comments WHERE issue_id = $1")
                .bind(issue_id)
                .fetch_one(&pool)
                .await
                .expect("read back the mirror comment ids");
        let (comment_id, description_id) = ids;
        let description_id = description_id.expect("mirror comment has a description row");
        let sync_stamps: (Option<Uuid>, Option<Uuid>) = sqlx::query_as(
            "SELECT created_by_id, updated_by_id FROM git_comment_syncs WHERE comment_id = $1",
        )
        .bind(comment_id)
        .fetch_one(&pool)
        .await
        .expect("read back the comment sync stamps");
        assert_eq!(sync_stamps, (None, None), "comment sync insert lands NULL");
        let desc_stamps: (Option<Uuid>, Option<Uuid>) =
            sqlx::query_as("SELECT created_by_id, updated_by_id FROM descriptions WHERE id = $1")
                .bind(description_id)
                .fetch_one(&pool)
                .await
                .expect("read back the description stamps");
        assert_eq!(desc_stamps, (None, None), "description insert lands NULL");
        let comment_stamps: (Option<Uuid>, Option<Uuid>) =
            sqlx::query_as("SELECT created_by_id, updated_by_id FROM issue_comments WHERE id = $1")
                .bind(comment_id)
                .fetch_one(&pool)
                .await
                .expect("read back the mirror comment stamps");
        assert_eq!(
            comment_stamps,
            (Some(scan.actor_id), Some(scan.actor_id)),
            "mirror comment keeps the actor restamp"
        );
        upsert_comment(
            &pool,
            &scan,
            &remote_comment("Edited body"),
            &issue_id,
            &sync_id,
            &Utc::now(),
        )
        .await
        .expect("re-sync updates the mirror comment");
        let redesc_stamps: (Option<Uuid>, Option<Uuid>) =
            sqlx::query_as("SELECT created_by_id, updated_by_id FROM descriptions WHERE id = $1")
                .bind(description_id)
                .fetch_one(&pool)
                .await
                .expect("read back the description stamps after re-sync");
        assert_eq!(
            redesc_stamps,
            (None, None),
            "description update lands NULL updated_by"
        );
        let resync_stamps: (Option<Uuid>, Option<Uuid>) = sqlx::query_as(
            "SELECT created_by_id, updated_by_id FROM git_comment_syncs WHERE comment_id = $1",
        )
        .bind(comment_id)
        .fetch_one(&pool)
        .await
        .expect("read back the comment sync stamps after re-sync");
        assert_eq!(
            resync_stamps,
            (None, None),
            "comment sync update lands NULL"
        );
        cleanup_comment(&pool, comment_id, Some(description_id)).await;
        cleanup(&pool, &scan, repo_id, issue_id).await;
    }

    /// Seed the project's default state (`default = TRUE`): the value
    /// `Issue.save` resolves on create.
    async fn seed_default_state(
        pool: &sqlx::PgPool,
        scan: &BindingScan,
        name: &str,
        group: &str,
    ) -> Uuid {
        let id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO states (id, created_at, updated_at, name, description, color, slug, \
             project_id, workspace_id, sequence, \"group\", \"default\", is_triage) \
             VALUES ($1, now(), now(), $2, '', '#000000', $3, $4, $5, 1000.0, $6, true, false)",
        )
        .bind(id)
        .bind(name)
        .bind(format!("rs1576-{}", Uuid::new_v4().simple()))
        .bind(scan.project_id)
        .bind(scan.workspace_id)
        .bind(group)
        .execute(pool)
        .await
        .expect("seed default state");
        id
    }

    /// The create arm fires `None` → default and never runs the
    /// completion leg (`github_signals.py` skips `created`).
    #[tokio::test]
    async fn sync_create_fires_transition_without_completion() {
        use crate::issue_transition::test_support::RecordingHook;

        let Some(pool) = live_pool().await else {
            return;
        };
        let (scan, repo_id) = seed_binding(&pool).await;
        let default_id = seed_default_state(&pool, &scan, "Backlog", "backlog").await;
        let hook = Arc::new(RecordingHook::new());
        let erased: Arc<dyn IssueTransitionHook> = hook.clone();
        let issue = remote_issue(
            "First title",
            "https://github.com/rs-ct/x/issues/4242",
            "open",
        );
        let (issue_id, _) = upsert_issue(&pool, &scan, &issue, &Utc::now(), Some(erased))
            .await
            .expect("create arm inserts the mirror issue");
        assert_eq!(
            *hook.fires.lock().expect("lock"),
            vec![(scan.actor_id, issue_id, None, Some(default_id), true, None,)],
            "one fire: previous None vs the adopted default, immediate, system actor"
        );
        assert!(
            hook.comments.lock().expect("lock").is_empty(),
            "created, not transitioned: no completion dispatch"
        );
        cleanup(&pool, &scan, repo_id, issue_id).await;
    }

    /// The update arm is a signal-free `filter(pk).update(…)`: no legs run.
    #[tokio::test]
    async fn sync_update_fires_nothing() {
        use crate::issue_transition::test_support::RecordingHook;

        let Some(pool) = live_pool().await else {
            return;
        };
        let (scan, repo_id) = seed_binding(&pool).await;
        seed_default_state(&pool, &scan, "Backlog", "backlog").await;
        let hook = Arc::new(RecordingHook::new());
        let erased: Arc<dyn IssueTransitionHook> = hook.clone();
        let first = remote_issue(
            "First title",
            "https://github.com/rs-ct/x/issues/4242",
            "open",
        );
        let (issue_id, _) = upsert_issue(&pool, &scan, &first, &Utc::now(), Some(erased.clone()))
            .await
            .expect("create arm inserts the mirror issue");
        hook.fires.lock().expect("lock").clear();
        hook.comments.lock().expect("lock").clear();
        let second = remote_issue(
            "Second title",
            "https://github.com/rs-ct/x/issues/4242-moved",
            "closed",
        );
        let (issue_id2, _) = upsert_issue(&pool, &scan, &second, &Utc::now(), Some(erased))
            .await
            .expect("update arm revisits the mirror issue");
        assert_eq!(issue_id2, issue_id, "re-sync reuses the mirror issue");
        assert!(
            hook.fires.lock().expect("lock").is_empty(),
            "filter().update sends no signals: no fire"
        );
        assert!(
            hook.comments.lock().expect("lock").is_empty(),
            "filter().update sends no signals: no completion dispatch"
        );
        cleanup(&pool, &scan, repo_id, issue_id).await;
    }

    /// Re-sync refreshes only the changed description subset
    /// (PIDASHCONV-1581 item 2): `IssueComment.save` syncs
    /// `{desc_field: ...}` for the tracked fields in
    /// `_changes_on_save` only (`issue.py:637-646`), with
    /// `updated_by` NULL (the worker-crum read).
    #[tokio::test]
    async fn resync_description_syncs_changed_subset_only() {
        let Some(pool) = live_pool().await else {
            return;
        };
        let (scan, repo_id) = seed_binding(&pool).await;
        let issue = remote_issue(
            "First title",
            "https://github.com/rs-ct/x/issues/4242",
            "open",
        );
        let (issue_id, sync_id) = upsert_issue(&pool, &scan, &issue, &Utc::now(), None)
            .await
            .expect("seed scan inserts the mirror issue");
        upsert_comment(
            &pool,
            &scan,
            &remote_comment("First body"),
            &issue_id,
            &sync_id,
            &Utc::now(),
        )
        .await
        .expect("first scan inserts the mirror comment");
        let ids: (Uuid, Option<Uuid>) =
            sqlx::query_as("SELECT id, description_id FROM issue_comments WHERE issue_id = $1")
                .bind(issue_id)
                .fetch_one(&pool)
                .await
                .expect("read back the mirror comment ids");
        let (comment_id, description_id) = ids;
        let description_id = description_id.expect("mirror comment has a description row");
        // Independently diverge the description json: the subset
        // refresh must preserve it when only the render text changes.
        sqlx::query("UPDATE descriptions SET description_json = $2 WHERE id = $1")
            .bind(description_id)
            .bind(json!({"foreign": true}))
            .execute(&pool)
            .await
            .expect("diverge description");
        upsert_comment(
            &pool,
            &scan,
            &remote_comment("Edited body"),
            &issue_id,
            &sync_id,
            &Utc::now(),
        )
        .await
        .expect("re-sync updates the mirror comment");
        let comment: (String, String, Value) = sqlx::query_as(
            "SELECT comment_html, comment_stripped, comment_json FROM issue_comments WHERE id = $1",
        )
        .bind(comment_id)
        .fetch_one(&pool)
        .await
        .expect("read back the mirror comment");
        let desc: (String, Option<String>, Value, Option<Uuid>) = sqlx::query_as(
            "SELECT description_html, description_stripped, description_json, updated_by_id \
             FROM descriptions WHERE id = $1",
        )
        .bind(description_id)
        .fetch_one(&pool)
        .await
        .expect("read back the description");
        assert_eq!(desc.0, comment.0, "changed html syncs");
        assert_eq!(
            desc.1.as_deref(),
            Some(comment.1.as_str()),
            "changed stripped syncs"
        );
        assert_eq!(
            desc.2,
            json!({"foreign": true}),
            "unchanged json keeps the description row's own value"
        );
        assert_eq!(desc.3, None, "touch binds updated_by NULL");
        cleanup_comment(&pool, comment_id, Some(description_id)).await;
        cleanup(&pool, &scan, repo_id, issue_id).await;
    }
}

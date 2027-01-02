// Copyright (c) 2023-present AI Republic, Inc. and contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.

//! HTTP client for the `pidash` CRUD subcommands.
//!
//! Distinct from `cloud::register` (one-shot enrollment) and `cloud::ws`
//! (long-lived WebSocket). This module only implements the thin layer the
//! CLI needs to talk to the `/api/v1/` REST surface with an `X-Api-Key`
//! header and uniform error → exit-code mapping.

use std::time::Duration;

use anyhow::{Context, Result};
use reqwest::{Method, StatusCode};
use serde::Serialize;
use serde_json::Value;

/// CLI exit codes documented in the implementation plan (Open design question 1).
pub const EXIT_INVALID: i32 = 2;
pub const EXIT_AUTH: i32 = 3;
pub const EXIT_NOT_FOUND: i32 = 4;
pub const EXIT_SERVER: i32 = 5;
pub const EXIT_THROTTLED: i32 = 6;
/// The write was committed (the server confirmed it with a success response)
/// but the CLI could not produce the output asked for — today, `issue create
/// --output id` when the new item's identifier cannot be determined. Distinct
/// from `EXIT_SERVER` so retry logic can stop without risking a duplicate.
pub const EXIT_COMMITTED_INCOMPLETE: i32 = 7;
pub const EXIT_UNKNOWN: i32 = 1;

/// Error type that remembers a suggested process exit code.
///
/// `anyhow::Error` alone would lose the code distinction; we need it
/// to translate HTTP status into `std::process::ExitCode`.
#[derive(Debug)]
pub struct CliError {
    pub exit_code: i32,
    pub message: String,
    /// Optional upstream body (already trimmed) — surfaced in the stderr JSON
    /// so agents can inspect the server's error detail without a second call.
    pub detail: Option<String>,
    /// HTTP status that produced this error, when it came from a response
    /// (NEWPIDASH-320 §6.1: the workpad caller matches on 412 to print
    /// the re-read-and-retry instruction).
    pub status: Option<u16>,
}

impl CliError {
    pub fn new(exit_code: i32, message: impl Into<String>) -> Self {
        Self {
            exit_code,
            message: message.into(),
            detail: None,
            status: None,
        }
    }

    pub fn with_detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }

    pub fn with_status(mut self, status: u16) -> Self {
        self.status = Some(status);
        self
    }
}

impl std::fmt::Display for CliError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for CliError {}

/// Runtime configuration the CRUD subcommands need to talk to the cloud.
///
/// **Resolution order** (see `CliEnv::resolve`):
///   1. The runner config file at `~/.config/opendash/config.toml`.
///      `api_url` ← `[daemon].cloud_url`,
///      `workspace_slug` ← `[cli].workspace_slug` (falling back to the
///      primary `[[runner]].workspace_slug` for old configs),
///      `token` ← `[cli].token`.
///   2. If the file is missing, OR any required field is absent from
///      it, fall through to the corresponding env var
///      (`PIDASH_API_URL` / `PIDASH_WORKSPACE_SLUG` / `PIDASH_TOKEN`).
///
/// This means: an enrolled host doesn't need any env vars — the CLI
/// reads everything from the same config the daemon uses. Out-of-band
/// operator use (CI scripts, ad-hoc invocations) can still rely on env
/// vars. The agent path Just Works because the agent inherits the
/// runner's $HOME, so the CLI finds the config without anyone wiring
/// per-spawn env vars.
#[derive(Debug, Clone)]
pub struct CliEnv {
    pub api_url: String,
    pub workspace_slug: String,
    pub token: String,
    /// The agent run this CLI invocation belongs to, from `PIDASH_RUN_ID`
    /// (set by the daemon on the agent process). Sent as
    /// [`RUN_ID_HEADER`] on every mutating request so the cloud can tell a
    /// state move made from inside a run apart from a human's — account
    /// identity cannot, since the token resolves to the runner owner's
    /// account. `None` for operator / scripted use.
    pub run_id: Option<String>,
}

/// Header carrying [`CliEnv::run_id`]. The server accepts both this name and
/// the legacy `X-Pi-Dash-Run-Id` spelling (rename design §5 P6).
pub const RUN_ID_HEADER: &str = "X-Open-Dash-Run-Id";

/// Legacy spelling of [`RUN_ID_HEADER`], sent alongside it until every
/// deployed server accepts the new name. The Django fallback
/// (`apps/api/pi_dash/api/views/issue.py`) reads only this one, and it is
/// still the prod rollback target (rename design §5 P6, OPENDASH-502).
pub const LEGACY_RUN_ID_HEADER: &str = "X-Pi-Dash-Run-Id";

/// Environment variable the daemon sets on the agent process with the
/// current `AgentRun` id. See `util::shell::RunEnv`.
pub const RUN_ID_ENV: &str = "PIDASH_RUN_ID";

/// Environment variable the daemon sets on the agent process with the
/// agent's display name plus model (NEWPIDASH-320 §6.3), e.g.
/// `Claude Code (claude-opus-4-8)`. `comment add` and `run finish`
/// default `--as-agent` from it.
pub const AGENT_NAME_ENV: &str = "PIDASH_AGENT_NAME";

fn run_id_from_env() -> Option<String> {
    std::env::var(RUN_ID_ENV)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// The daemon-exported agent name, if this process runs inside an agent
/// run. Explicit flags always win over this default.
pub fn agent_name_from_env() -> Option<String> {
    std::env::var(AGENT_NAME_ENV)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

impl CliEnv {
    /// Env-only loader, retained as a fallback for callers without
    /// a `Paths` handle and as the leaf step of `resolve`.
    pub fn from_env() -> Result<Self, CliError> {
        let api_url = std::env::var("PIDASH_API_URL")
            .map_err(|_| CliError::new(EXIT_INVALID, "PIDASH_API_URL is not set"))?;
        let workspace_slug = std::env::var("PIDASH_WORKSPACE_SLUG")
            .map_err(|_| CliError::new(EXIT_INVALID, "PIDASH_WORKSPACE_SLUG is not set"))?;
        let token = std::env::var("PIDASH_TOKEN")
            .map_err(|_| CliError::new(EXIT_INVALID, "PIDASH_TOKEN is not set"))?;
        Ok(Self {
            api_url: api_url.trim_end_matches('/').to_string(),
            workspace_slug,
            token,
            run_id: run_id_from_env(),
        })
    }

    /// Preferred entrypoint for CLI subcommands invoked from a path
    /// where `Paths` is in scope. Reads the runner config file and
    /// falls back to env vars per-field for anything missing.
    ///
    /// Returns `CliError(EXIT_INVALID)` if NEITHER source has a
    /// required value, with a message naming the specific field so
    /// the user knows what to add.
    pub fn resolve(paths: &crate::util::paths::Paths) -> Result<Self, CliError> {
        let cfg = crate::config::file::load_config_opt(paths).ok().flatten();
        let from_cfg_url = cfg
            .as_ref()
            .map(|c| c.daemon.cloud_url.trim().to_string())
            .filter(|s| !s.is_empty());
        let from_cfg_workspace = cfg.as_ref().and_then(|c| {
            c.cli
                .as_ref()
                .and_then(|s| s.workspace_slug.as_deref())
                .or_else(|| c.runners.first().and_then(|r| r.workspace_slug.as_deref()))
                .map(str::to_string)
                .filter(|s| !s.is_empty())
        });
        let from_cfg_token = cfg.as_ref().and_then(|c| {
            c.cli
                .as_ref()
                .and_then(|s| s.token.as_deref())
                .map(str::to_string)
                .filter(|s| !s.is_empty())
        });

        let api_url = from_cfg_url
            .or_else(|| std::env::var("PIDASH_API_URL").ok())
            .ok_or_else(|| {
                CliError::new(
                    EXIT_INVALID,
                    "no cloud URL configured: set [daemon].cloud_url in \
                     pidash config or export PIDASH_API_URL",
                )
            })?;
        let workspace_slug = from_cfg_workspace
            .or_else(|| std::env::var("PIDASH_WORKSPACE_SLUG").ok())
            .ok_or_else(|| {
                CliError::new(
                    EXIT_INVALID,
                    "no workspace slug configured: set [[runner]].workspace_slug \
                     in pidash config or export PIDASH_WORKSPACE_SLUG",
                )
            })?;
        let token = from_cfg_token
            .or_else(|| std::env::var("PIDASH_TOKEN").ok())
            .ok_or_else(|| {
                // Most common cause: the user enrolled a runner but
                // never ran `pidash auth login` (which writes
                // `[cli].token`). Point them at the fix directly
                // rather than the generic "set this field" wording.
                CliError::new(
                    EXIT_INVALID,
                    "not logged in: run `opendash auth login` to authenticate this host, \
                     or export PIDASH_TOKEN for one-off scripted use",
                )
            })?;

        Ok(Self {
            api_url: api_url.trim_end_matches('/').to_string(),
            workspace_slug,
            token,
            run_id: run_id_from_env(),
        })
    }

    /// Build a full URL under `/api/v1/` from a path fragment that must not
    /// start with a leading slash (e.g. `workspaces/acme/users/me/`).
    pub fn v1(&self, tail: &str) -> String {
        format!("{}/api/v1/{}", self.api_url, tail.trim_start_matches('/'))
    }
}

/// Thin HTTP client scoped to a single CLI invocation.
pub struct ApiClient {
    pub env: CliEnv,
    http: reqwest::Client,
}

impl ApiClient {
    pub fn new(env: CliEnv) -> Result<Self> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .user_agent(format!("pidash-cli/{}", crate::RUNNER_VERSION))
            .build()
            .context("build http client")?;
        Ok(Self { env, http })
    }

    pub async fn get(&self, path: &str) -> Result<Value, CliError> {
        self.request(Method::GET, path, None::<&()>).await
    }

    pub async fn patch<B: Serialize + ?Sized>(
        &self,
        path: &str,
        body: &B,
    ) -> Result<Value, CliError> {
        self.request(Method::PATCH, path, Some(body)).await
    }

    pub async fn post<B: Serialize + ?Sized>(
        &self,
        path: &str,
        body: &B,
    ) -> Result<Value, CliError> {
        self.request(Method::POST, path, Some(body)).await
    }

    /// Bodiless DELETE. The server's JSON response (if any) is returned the
    /// same way as for the other verbs.
    pub async fn delete(&self, path: &str) -> Result<Value, CliError> {
        self.request(Method::DELETE, path, None::<&()>).await
    }

    /// Bodiless DELETE with an `If-Match` precondition: the server answers
    /// 412 instead of deleting when the row's `updated_at` is not
    /// `expected`.
    pub async fn delete_if_match(&self, path: &str, expected: &str) -> Result<Value, CliError> {
        self.request_with(
            Method::DELETE,
            path,
            None::<&()>,
            Some(("If-Match", expected)),
        )
        .await
    }

    /// POST a multipart/form-data upload to an **absolute** URL (not under
    /// `/api/v1/`), sending no Open Dash credentials.
    ///
    /// This is the S3/MinIO presigned-POST step of an asset upload: the
    /// `fields` returned by the asset endpoint are appended first, then the
    /// binary as a `file` part last (S3 requires `key`/policy fields to
    /// precede the file). The presigned policy is the only authorization S3
    /// needs, so the `X-Api-Key` header is deliberately omitted.
    pub async fn post_multipart(
        &self,
        url: &str,
        fields: &serde_json::Map<String, Value>,
        filename: &str,
        content_type: &str,
        bytes: Vec<u8>,
    ) -> Result<(), CliError> {
        let mut form = reqwest::multipart::Form::new();
        for (key, value) in fields {
            // Presigned POST fields are strings; anything else is a malformed
            // response from our own asset endpoint.
            let text = value.as_str().ok_or_else(|| {
                CliError::new(
                    EXIT_SERVER,
                    format!("presigned upload field {key} was not a string"),
                )
            })?;
            form = form.text(key.clone(), text.to_string());
        }
        let part = reqwest::multipart::Part::bytes(bytes)
            .file_name(filename.to_string())
            .mime_str(content_type)
            .map_err(|e| CliError::new(EXIT_INVALID, format!("invalid content type: {e}")))?;
        form = form.part("file", part);

        let resp = self
            .http
            .post(url)
            .multipart(form)
            .send()
            .await
            .map_err(|e| CliError::new(EXIT_UNKNOWN, format!("POST {url}: {e}")))?;
        let status = resp.status();
        if status.is_success() {
            return Ok(());
        }
        let text = resp.text().await.unwrap_or_default();
        Err(map_error_status(status, text))
    }

    async fn request<B: Serialize + ?Sized>(
        &self,
        method: Method,
        path: &str,
        body: Option<&B>,
    ) -> Result<Value, CliError> {
        self.request_with(method, path, body, None).await
    }

    async fn request_with<B: Serialize + ?Sized>(
        &self,
        method: Method,
        path: &str,
        body: Option<&B>,
        extra_header: Option<(&str, &str)>,
    ) -> Result<Value, CliError> {
        let url = self.env.v1(path);
        let mut req = self
            .http
            .request(method.clone(), &url)
            .header("X-Api-Key", &self.env.token)
            .header("Accept", "application/json");
        if let Some((name, value)) = extra_header {
            req = req.header(name, value);
        }
        // Reads are attributed to nobody; every write carries the run id so
        // the cloud knows it came from inside this agent run.
        if method != Method::GET
            && let Some(run_id) = &self.env.run_id
        {
            req = req
                .header(RUN_ID_HEADER, run_id)
                .header(LEGACY_RUN_ID_HEADER, run_id);
        }
        if let Some(payload) = body {
            req = req.json(payload);
        }
        let resp = req
            .send()
            .await
            .map_err(|e| CliError::new(EXIT_UNKNOWN, format!("{method} {url}: {e}")))?;
        let status = resp.status();
        let text = resp.text().await.map_err(|e| {
            CliError::new(
                EXIT_UNKNOWN,
                format!("{method} {url}: failed reading response body: {e}"),
            )
        })?;
        if status.is_success() {
            if text.is_empty() {
                return Ok(Value::Null);
            }
            return serde_json::from_str(&text).map_err(|e| {
                CliError::new(EXIT_SERVER, format!("invalid JSON from {url}: {e}"))
                    .with_detail(text)
            });
        }
        Err(map_error_status(status, text))
    }
}

fn map_error_status(status: StatusCode, body: String) -> CliError {
    let exit_code = match status.as_u16() {
        400 | 409 | 412 | 422 => EXIT_INVALID,
        401 | 403 => EXIT_AUTH,
        404 => EXIT_NOT_FOUND,
        429 => EXIT_THROTTLED,
        500..=599 => EXIT_SERVER,
        _ => EXIT_UNKNOWN,
    };
    // 401 and 403 share EXIT_AUTH (a scripting contract) but must not share
    // a message: an expired token and a permission denial have different
    // fixes, and agent process reports quote this string as evidence.
    let msg = match status.as_u16() {
        400 | 409 | 422 => "invalid request",
        412 => "precondition failed",
        401 => "authentication failed",
        403 => "permission denied",
        404 => "not found",
        429 => "throttled",
        500..=599 => "server error",
        _ => "request failed",
    };
    let message = match server_reason(&body) {
        Some(reason) => match server_code(&body) {
            Some(code) => format!("HTTP {status}: {msg}: {code}: {reason}"),
            None => format!("HTTP {status}: {msg}: {reason}"),
        },
        None => format!("HTTP {status}: {msg}"),
    };
    CliError::new(exit_code, message)
        .with_detail(body)
        .with_status(status.as_u16())
}

/// Pull the human-readable reason out of an Open Dash error body so it lands in
/// the message an operator actually reads, not just the stderr `detail` blob.
///
/// The cloud answers with two shapes: DRF's `{"detail": "..."}` (e.g. the
/// project-role check in `ProjectEntityPermission`) and the hand-rolled
/// `{"error": "..."}` used by the issue views. Anything else — non-JSON,
/// other keys, non-string values — yields `None`; the raw body still rides
/// along as `detail`.
fn server_reason(body: &str) -> Option<String> {
    let value: Value = serde_json::from_str(body).ok()?;
    let reason = value
        .get("detail")
        .or_else(|| value.get("error"))?
        .as_str()?
        .trim();
    if reason.is_empty() {
        return None;
    }
    Some(reason.to_string())
}

/// Pull the machine-readable `code` out of an error body so it lands in the
/// operator-facing message next to the reason (DIFF-45/NEWPIDASH-236: every
/// archived-project read answers `409` with `code: "project_archived"`; the
/// CLI must print the message *and* the code, not just a generic 409).
/// Bodies without a `code` (every pre-existing error) yield `None` and render
/// exactly as before.
fn server_code(body: &str) -> Option<String> {
    let value: Value = serde_json::from_str(body).ok()?;
    let code = value.get("code")?.as_str()?.trim();
    if code.is_empty() {
        return None;
    }
    Some(code.to_string())
}

/// Emit a JSON error payload to stderr and return the recommended exit code.
///
/// Used by every CLI subcommand to keep the stderr contract uniform:
/// `{"error": "<short>"}` or `{"error": "<short>", "detail": "<upstream body>"}`.
pub fn report_error(err: &CliError) -> i32 {
    let payload = match &err.detail {
        Some(d) => serde_json::json!({"error": err.message, "detail": d}),
        None => serde_json::json!({"error": err.message}),
    };
    eprintln!("{payload}");
    err.exit_code
}

#[cfg(test)]
mod resolve_tests {
    use super::*;
    use crate::config::file::write_config;
    use crate::config::schema::{
        AgentSection, ApprovalPolicySection, ClaudeCodeSection, CliSection, CodexSection, Config,
        CursorAgentSection, DaemonConfig, RunnerConfig, WorkspaceSection,
    };
    use crate::util::paths::Paths;
    use tempfile::tempdir;

    fn paths_for(root: &std::path::Path) -> Paths {
        Paths {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
            runtime_dir: root.join("runtime"),
            machine_context_dir: root.join("config"),
        }
    }

    fn make_config(token: &str) -> Config {
        Config {
            engine: Default::default(),
            auth: Default::default(),
            auth_event: None,
            version: 2,
            daemon: DaemonConfig {
                cloud_url: "https://cloud.example/".into(),
                dev_machine_id: None,
                log_level: "info".into(),
                log_retention_days: 14,
                agent_observability_v1: false,
                agent_watchdog: Default::default(),
                auto_update: true,
                max_concurrent_agent_runs: 3,
            },
            runners: vec![RunnerConfig {
                name: "r1".into(),
                runner_id: uuid::Uuid::new_v4(),
                workspace_slug: Some("acme".into()),
                project_slug: Some("WEB".into()),
                pod_id: None,
                workspace: WorkspaceSection {
                    working_dir: std::path::PathBuf::from("/tmp/wd"),
                },
                agent: AgentSection::default(),
                codex: CodexSection::default(),
                claude_code: ClaudeCodeSection::default(),
                cursor_agent: CursorAgentSection::default(),
                openclaw: Default::default(),
                grok: Default::default(),
                antigravity: Default::default(),
                muse_code: Default::default(),
                approval_policy: ApprovalPolicySection::default(),
                pull_requests: Default::default(),
            }],
            cli: Some(CliSection {
                token: Some(token.into()),
                workspace_slug: None,
                ..Default::default()
            }),
        }
    }

    #[test]
    fn resolve_reads_url_workspace_token_from_config_file() {
        // The new behaviour: with a populated config file on disk, the
        // CLI reads URL, workspace, and token from the same file the
        // daemon uses. This is the happy-path that fixes the runner's
        // "PIDASH_API_URL is not set" bug — no env vars needed.
        //
        // Resolver tries config FIRST, so this assertion holds
        // regardless of whether the test process has PIDASH_*  exported
        // (the env path is never reached when config has all three).
        let tmp = tempdir().unwrap();
        let paths = paths_for(tmp.path());
        write_config(&paths, &make_config("tok-from-cfg")).unwrap();

        let env = CliEnv::resolve(&paths).expect("resolve should succeed");
        // Trailing slash in the config is stripped by the resolver so
        // `v1()` builds clean URLs.
        assert_eq!(env.api_url, "https://cloud.example");
        assert_eq!(env.workspace_slug, "acme");
        assert_eq!(env.token, "tok-from-cfg");
    }
}

#[cfg(test)]
mod error_rendering_tests {
    use super::*;
    use reqwest::StatusCode;

    const PROJECT_ARCHIVED_BODY: &str = r#"{"error":"Project NEWFRONT is archived (since 2026-11-13T18:57:37Z). Unarchive it to read or change its work items.","code":"project_archived","project":"NEWFRONT","project_identifier":"NEWFRONT","archived_at":"2026-11-13T18:57:37Z"}"#;

    #[test]
    fn project_archived_renders_code_and_message_with_nonzero_exit() {
        let err = map_error_status(StatusCode::CONFLICT, PROJECT_ARCHIVED_BODY.to_string());
        assert_eq!(err.exit_code, EXIT_INVALID);
        assert_ne!(err.exit_code, 0);
        assert_eq!(
            err.message,
            "HTTP 409 Conflict: invalid request: project_archived: Project NEWFRONT is archived (since 2026-11-13T18:57:37Z). Unarchive it to read or change its work items."
        );
        // The full body still rides along as detail for agents.
        assert_eq!(err.detail.as_deref(), Some(PROJECT_ARCHIVED_BODY));
    }

    #[test]
    fn codeless_409_renders_exactly_as_before() {
        let err = map_error_status(StatusCode::CONFLICT, r#"{"error":"conflict"}"#.to_string());
        assert_eq!(err.exit_code, EXIT_INVALID);
        assert_eq!(err.message, "HTTP 409 Conflict: invalid request: conflict");
    }

    #[test]
    fn server_code_ignores_non_json_and_non_string_code() {
        assert_eq!(server_code("<html>no</html>"), None);
        assert_eq!(server_code(r#"{"error":"x"}"#), None);
        assert_eq!(server_code(r#"{"error":"x","code":409}"#), None);
        assert_eq!(server_code(r#"{"error":"x","code":"  "}"#), None);
    }
}

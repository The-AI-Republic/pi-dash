//! The engine's own Codex configuration, written by the daemon (design §5).
//!
//! The engine runs with a private `CODEX_HOME` —
//! `<daemon data>/engine/<account>/codex-home`, never `~/.codex` — whose
//! `config.toml` points Codex at the Open Dash model gateway from the profile
//! (`GET /api/v1/runner/engine/profile/`). Ported from the desktop app's
//! `render_engine_config` (`desktop/src-tauri/src/managed_runner.rs`); the
//! file is the same except for the command-backed auth helper, which is now
//! `pidash __engine model-token`: it asks the daemon over the local socket
//! for the model token the daemon holds in memory, so no short-lived secret
//! is written to disk.

use std::io::Write;
use std::path::{Path, PathBuf};

use super::api::OpenDashAgentProfile;
use crate::util::paths::Paths;

/// Directory holding everything the engine keeps per account.
pub fn engine_dir(paths: &Paths) -> PathBuf {
    paths.data_dir.join("engine")
}

/// `<daemon data>/engine/chat`: the folder every cloud engine-chat thread
/// runs in (NEWPIDASH-336, design §4.6). Next to `engine/workdirs`, outside
/// every task folder, so cloud chat neither blocks nor is blocked by runs.
/// The daemon creates it owner-only at startup; the supervisor validates it
/// with `resolve_engine_chat_folder` before handing it to the shared server.
pub fn engine_chat_dir(paths: &Paths) -> PathBuf {
    engine_dir(paths).join("chat")
}

/// `<daemon data>/engine/<account>/codex-home`. `account` is the signed-in
/// user (id, else e-mail); an install that never recorded one uses
/// `default`.
pub fn codex_home(paths: &Paths, account: Option<&str>) -> PathBuf {
    engine_dir(paths)
        .join(account_dir_name(account))
        .join("codex-home")
}

/// A safe single path component for `account`.
pub fn account_dir_name(account: Option<&str>) -> String {
    let raw = account.map(str::trim).filter(|s| !s.is_empty());
    let Some(raw) = raw else {
        return "default".to_string();
    };
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '@') {
                c.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .take(96)
        .collect();
    let cleaned = cleaned.trim_matches('.').to_string();
    if cleaned.is_empty() {
        "default".to_string()
    } else {
        cleaned
    }
}

/// The auth helper the engine runs: `pidash --config-dir D --data-dir D
/// __engine --socket S model-token`. The directories and the daemon's socket
/// are passed explicitly so the helper reaches this daemon whatever
/// environment the engine gives it: the MCP headers helper runs with a
/// cleared environment, without `XDG_RUNTIME_DIR`.
pub struct AuthHelper {
    pub program: PathBuf,
    pub args: Vec<String>,
}

impl AuthHelper {
    pub fn for_paths(program: PathBuf, paths: &Paths) -> Self {
        Self {
            program,
            args: vec![
                "--config-dir".to_string(),
                paths.config_dir.to_string_lossy().into_owned(),
                "--data-dir".to_string(),
                paths.data_dir.to_string_lossy().into_owned(),
                "__engine".to_string(),
                "--socket".to_string(),
                paths.ipc_socket_path().to_string_lossy().into_owned(),
                "model-token".to_string(),
            ],
        }
    }

    /// The apps MCP `http_headers_helper` command line: the same program and
    /// directories, verb `mcp-headers`. Codex runs it through the platform
    /// shell (`sh -c`, `cmd /C`), so every word is quoted for that shell.
    pub fn mcp_headers_command(&self) -> String {
        let mut words: Vec<String> = Vec::with_capacity(self.args.len() + 1);
        words.push(self.program.to_string_lossy().into_owned());
        words.extend(self.args.iter().cloned());
        if let Some(last) = words.last_mut() {
            *last = "mcp-headers".to_string();
        }
        words
            .iter()
            .map(|word| shell_quote(word))
            .collect::<Vec<_>>()
            .join(" ")
    }
}

/// Quote one word for the shell Codex runs `http_headers_helper` in.
#[cfg(not(windows))]
fn shell_quote(word: &str) -> String {
    format!("'{}'", word.replace('\'', "'\\''"))
}

/// Quote one word for `cmd /C`: double quotes, which no Windows path or
/// pidash argument contains.
#[cfg(windows)]
fn shell_quote(word: &str) -> String {
    format!("\"{}\"", word.replace('"', ""))
}

/// Current Codex `model_provider` name written when no existing config
/// selects a provider (rename design §5 P6, C13).
pub const CODEX_MODEL_PROVIDER: &str = "opendash";

/// Legacy Codex `model_provider` name recognised when already present in an
/// existing `config.toml` (rename design §5 P6, C13).
pub const LEGACY_CODEX_MODEL_PROVIDER: &str = "pidash";

/// Detect an Open Dash (or legacy Pi Dash) `model_provider` in an existing
/// `config.toml`. Returns `None` when the file has neither or cannot be parsed.
pub fn detect_codex_model_provider(existing_toml: &str) -> Option<&'static str> {
    let parsed: toml::Value = toml::from_str(existing_toml).ok()?;
    match parsed.get("model_provider").and_then(toml::Value::as_str) {
        Some(CODEX_MODEL_PROVIDER) => Some(CODEX_MODEL_PROVIDER),
        Some(LEGACY_CODEX_MODEL_PROVIDER) => Some(LEGACY_CODEX_MODEL_PROVIDER),
        _ => None,
    }
}

/// Render the engine's `CODEX_HOME/config.toml` from the profile using the
/// current Open Dash provider name.
pub fn render_engine_config(profile: &OpenDashAgentProfile, helper: &AuthHelper) -> String {
    render_engine_config_inner(profile, helper, None, CODEX_MODEL_PROVIDER)
}

/// Render the config with an optional `model_catalog_json` path (NEWPIDASH-247).
/// `catalog_path` is the absolute path to the file written by
/// [`write_engine_config`]. When `None`, no `model_catalog_json` key is emitted.
pub fn render_engine_config_with_catalog(
    profile: &OpenDashAgentProfile,
    helper: &AuthHelper,
    catalog_path: Option<&Path>,
) -> String {
    render_engine_config_inner(profile, helper, catalog_path, CODEX_MODEL_PROVIDER)
}

fn render_engine_config_inner(
    profile: &OpenDashAgentProfile,
    helper: &AuthHelper,
    catalog_path: Option<&Path>,
    provider: &str,
) -> String {
    // Command-backed auth refreshes during a running turn and after a 401.
    // No env_key or OpenAI login: both conflict with command-backed auth.
    // JSON string/array encoding is also valid TOML here, including Windows
    // backslashes and paths containing spaces or quotes.
    let command =
        serde_json::to_string(&helper.program.to_string_lossy()).expect("serialize helper path");
    let args = serde_json::to_string(&helper.args).expect("serialize helper args");
    let catalog_line = match catalog_path {
        Some(path) => {
            let quoted =
                serde_json::to_string(&path.to_string_lossy()).expect("serialize catalog path");
            format!("model_catalog_json = {quoted}\n")
        }
        None => String::new(),
    };
    format!(
        r#"# Managed by Open Dash. Edits are overwritten on launch.
model_provider = "{provider}"
model = "{model}"
approval_policy = "on-request"
sandbox_mode = "workspace-write"
# Model gateways are not assumed to meter provider-hosted web-search tools.
# Leave task execution tools available without advertising that hosted tool.
web_search = "disabled"
{catalog_line}
[model_providers.{provider}]
name = "Open Dash"
base_url = "{base_url}"
wire_api = "responses"
[model_providers.{provider}.auth]
command = {command}
args = {args}
timeout_ms = 5000
refresh_interval_ms = 30000
{apps_section}"#,
        provider = provider,
        model = toml_value(&profile.model),
        base_url = toml_value(&profile.base_url),
        catalog_line = catalog_line,
        apps_section = render_apps_section(profile, helper),
    )
}

/// The OpenHub apps MCP server, when the profile offers one: the gateway's
/// `/mcp` endpoint, authorized by `pidash __engine mcp-headers` with the same
/// user credential as the model calls. The engine then sees the user's
/// installed and connected apps as `openhub_*` tools in every thread, runs
/// and chat alike. Empty when the profile carries no URL.
fn render_apps_section(profile: &OpenDashAgentProfile, helper: &AuthHelper) -> String {
    let url = toml_value(&profile.apps_mcp_url);
    if !apps_url_allowed(&url) {
        return String::new();
    }
    let command =
        serde_json::to_string(&helper.mcp_headers_command()).expect("serialize mcp headers helper");
    format!(
        r#"
[mcp_servers.openhub]
url = "{url}"
http_headers_helper = {command}
# App tools are optional: a gateway outage must not stop a run.
required = false
# The gateway only exposes apps the user's own OpenHub identity installed and
# connected; no daemon surface answers MCP approval prompts, so one would
# stall the turn.
default_tools_approval_mode = "approve"
startup_timeout_sec = 20
tool_timeout_sec = 120
"#
    )
}

/// Whether the engine may send the user's gateway token to `url`: HTTPS only,
/// plain HTTP just for a loopback host (local development).
fn apps_url_allowed(url: &str) -> bool {
    if url.starts_with("https://") {
        return url.len() > "https://".len();
    }
    let Some(rest) = url.strip_prefix("http://") else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let authority = authority.rsplit('@').next().unwrap_or_default();
    let host = if let Some(bracketed) = authority.strip_prefix('[') {
        bracketed.split(']').next().unwrap_or_default()
    } else {
        authority.split(':').next().unwrap_or_default()
    };
    let host = host.to_ascii_lowercase();
    host == "localhost"
        || host.ends_with(".localhost")
        || host == "::1"
        || host
            .parse::<std::net::Ipv4Addr>()
            .is_ok_and(|ip| ip.is_loopback())
}

/// Build the `model_catalog.json` body (`{"models": [...]}` Codex `ModelsResponse`)
/// for `profile`. Returns `None` when the profile carries no usable metadata —
/// an absent/empty model or a zero window must never produce a catalog that
/// would break `thread/start` (NEWPIDASH-247).
///
/// The entry mirrors the minimal catalog PDASHOSS01-174 verified live against
/// `rust-v0.153.4`: every field the catalog reader requires is present, `shell_type`
/// is `unified_exec` and `supported_reasoning_levels` is empty, so the gateway
/// (Responses-to-Chat translation) never sees a `local_shell` or reasoning
/// request it would reject with 400 (PDASHOSS01-280).
pub fn render_model_catalog_json(profile: &OpenDashAgentProfile) -> Option<String> {
    let window = profile.context_window.filter(|&w| w > 0)?;
    let model = profile.model.trim();
    if model.is_empty() {
        return None;
    }
    // display_name: the slug itself is the safest. The engine matches on slug
    // (longest prefix), and display_name is only shown in pickers.
    let value = serde_json::json!({
        "models": [{
            "slug": model,
            "display_name": model,
            "description": null,
            "supported_reasoning_levels": [],
            "shell_type": "unified_exec",
            "visibility": "list",
            "supported_in_api": true,
            "priority": 1,
            "upgrade": null,
            "model_messages": {"instructions_template": ""},
            "default_reasoning_summary": "auto",
            "support_verbosity": false,
            "default_verbosity": null,
            "apply_patch_tool_type": null,
            "truncation_policy": {"mode": "tokens", "limit": 10000},
            "supports_image_detail_original": false,
            "context_window": window,
            "max_context_window": window,
            "auto_compact_token_limit": null,
            "effective_context_window_percent": 95,
            "experimental_supported_tools": []
        }]
    });
    serde_json::to_string(&value).ok()
}

/// Validate a `model_catalog.json` body before it is written. A malformed file
/// makes the engine reject the whole config and `thread/start` then fails with
/// -32600 (PDASHOSS01-174), so validation is strict: it must parse as JSON,
/// have a `models` array, and every entry must carry an instructions template.
pub fn validate_model_catalog_json(json: &str) -> anyhow::Result<()> {
    let value: serde_json::Value = serde_json::from_str(json)
        .map_err(|e| anyhow::anyhow!("catalog is not valid JSON: {e}"))?;
    let models = value
        .get("models")
        .and_then(|m| m.as_array())
        .ok_or_else(|| anyhow::anyhow!("catalog missing `models` array"))?;
    if models.is_empty() {
        anyhow::bail!("catalog `models` array is empty");
    }
    for (i, entry) in models.iter().enumerate() {
        let entry = entry
            .as_object()
            .ok_or_else(|| anyhow::anyhow!("catalog entry {i} is not an object"))?;
        let slug = entry
            .get("slug")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| anyhow::anyhow!("catalog entry {i} missing `slug`"))?;
        // Instructions: either base_instructions or model_messages.instructions_template.
        // PDASHOSS01-174 verified that the whole config is rejected when neither
        // is present, so this is a hard validation error, not a warning.
        let has_base = entry
            .get("base_instructions")
            .and_then(|v| v.as_str())
            .map(|s| !s.is_empty())
            .unwrap_or(false);
        let has_template = entry
            .get("model_messages")
            .and_then(|v| v.as_object())
            .and_then(|m| m.get("instructions_template"))
            .and_then(|v| v.as_str())
            .map(|s| !s.is_empty())
            .unwrap_or(false);
        // Note: empty string template ("") is the verified minimal entry from
        // PDASHOSS01-174 and is NOT treated as missing — the key's presence is
        // what the engine checks. So presence, not non-emptiness beyond the
        // key existing, is the rule; empty string counts as present.
        // Re-check with presence-only semantics:
        let has_template_key = entry
            .get("model_messages")
            .and_then(|v| v.as_object())
            .and_then(|m| m.get("instructions_template"))
            .is_some_and(|v| v.is_string());
        let has_base_key = entry
            .get("base_instructions")
            .is_some_and(|v| v.is_string());
        if !has_template_key && !has_base_key {
            anyhow::bail!(
                "catalog entry {i} (slug {slug}) missing instructions template (needs `model_messages.instructions_template` or `base_instructions`)"
            );
        }
        let _ = (has_base, has_template);
        // Context window must be a positive integer, and max must match (the
        // engine reports `effective_window = context_window * 95%`, but a
        // mismatched max would let the fallback clamp hide the real window).
        let ctx = entry
            .get("context_window")
            .and_then(|v| v.as_u64())
            .filter(|&v| v > 0)
            .ok_or_else(|| {
                anyhow::anyhow!("catalog entry {i} (slug {slug}) missing positive `context_window`")
            })?;
        if let Some(max) = entry.get("max_context_window").and_then(|v| v.as_u64())
            && max != ctx
        {
            anyhow::bail!(
                "catalog entry {i} (slug {slug}) `max_context_window` {max} != `context_window` {ctx}"
            );
        }
        // Reasoning / local_shell must stay off: the gateway rejects both with 400
        // in translation mode (PDASHOSS01-280), so a catalog that enables either
        // would break turns that work today on fallback metadata.
        if let Some(levels) = entry
            .get("supported_reasoning_levels")
            .and_then(|v| v.as_array())
            && !levels.is_empty()
        {
            anyhow::bail!(
                "catalog entry {i} (slug {slug}) must not advertise reasoning levels (gateway 400s in translation mode)"
            );
        }
        if let Some(shell) = entry.get("shell_type").and_then(|v| v.as_str())
            && shell == "local_shell"
        {
            anyhow::bail!(
                "catalog entry {i} (slug {slug}) must not use `local_shell` (gateway 400s in translation mode)"
            );
        }
    }
    Ok(())
}

/// Sanitise a server-supplied string for a TOML basic-string value.
///
/// These values come from our own API, so this is defence in depth rather
/// than a threat model — but the file it lands in controls the engine's
/// sandbox policy and credential source, so a value that could close its
/// quote and open a new key is worth one line to prevent. Quotes, backslashes
/// and anything that could start a new line are dropped rather than escaped:
/// no legitimate model name or URL contains them, so silently losing one is
/// preferable to emitting a file whose meaning depends on escaping rules.
fn toml_value(raw: &str) -> String {
    raw.chars()
        .filter(|c| *c != '"' && *c != '\\' && !c.is_control())
        .take(512)
        .collect()
}

/// Write `CODEX_HOME/config.toml` for an available profile, plus the
/// `model_catalog.json` it points at when the profile carries real limits
/// (NEWPIDASH-247). Refuses an unavailable profile rather than writing a
/// config that cannot run.
///
/// The catalog is written first and only when it validates: it is read only
/// at engine startup, but a malformed file makes the engine reject the whole
/// config and `thread/start` fails with -32600, so an invalid catalog is
/// never written — the config then simply has no `model_catalog_json` key and
/// the engine falls back (which the bridge refuses at turn time).
pub fn write_engine_config(
    codex_home: &Path,
    profile: &OpenDashAgentProfile,
    helper: &AuthHelper,
) -> anyhow::Result<PathBuf> {
    if !profile.available {
        anyhow::bail!(
            "profile unavailable ({}); refusing to write an engine config that cannot run",
            profile.reason_code
        );
    }
    let catalog_path = codex_home.join("model_catalog.json");
    let validated_catalog = render_model_catalog_json(profile).and_then(|json| {
        match validate_model_catalog_json(&json) {
            Ok(()) => Some(json),
            Err(e) => {
                tracing::warn!(
                    error = %e,
                    model = %profile.model,
                    "refusing to write invalid model catalog; continuing without model_catalog_json"
                );
                None
            }
        }
    });
    let config_catalog_path = if let Some(json) = validated_catalog {
        // Write the catalog before the config that points at it. If the write
        // fails, fall back to no catalog rather than pointing at a missing file.
        match atomic_write(&catalog_path, json.as_bytes()) {
            Ok(()) => Some(catalog_path.clone()),
            Err(e) => {
                tracing::warn!(
                    error = %e,
                    path = %catalog_path.display(),
                    "failed to write model catalog; continuing without model_catalog_json"
                );
                None
            }
        }
    } else {
        // No usable limits: remove a stale catalog so it cannot be picked up
        // by a future config that forgets to clear the key (best-effort).
        let _ = std::fs::remove_file(&catalog_path);
        None
    };
    let path = codex_home.join("config.toml");
    let provider = std::fs::read_to_string(&path)
        .ok()
        .as_deref()
        .and_then(detect_codex_model_provider)
        .unwrap_or(CODEX_MODEL_PROVIDER);
    let text =
        render_engine_config_inner(profile, helper, config_catalog_path.as_deref(), provider);
    atomic_write(&path, text.as_bytes())?;
    Ok(path)
}

/// Write via a temp file and rename, so a reader never sees a half-written
/// config. 0600 on Unix.
fn atomic_write(path: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| anyhow::anyhow!("{} has no parent", path.display()))?;
    std::fs::create_dir_all(parent)?;
    let tmp = path.with_extension("tmp");
    {
        let mut file = std::fs::File::create(&tmp)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = file.set_permissions(std::fs::Permissions::from_mode(0o600));
        }
        file.write_all(bytes)?;
        file.sync_all().ok();
    }
    std::fs::rename(&tmp, path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profile() -> OpenDashAgentProfile {
        OpenDashAgentProfile {
            available: true,
            lane: "openhub".into(),
            base_url: "https://gateway.example/v1".into(),
            model: "gpt-5.5".into(),
            reason_code: String::new(),
            engine_sign_in_state: None,
            context_window: None,
            apps_mcp_url: String::new(),
        }
    }

    fn paths(root: &Path) -> Paths {
        Paths {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
            runtime_dir: root.join("runtime"),
            machine_context_dir: root.join("config"),
        }
    }

    #[test]
    fn renders_the_desktop_config_with_the_daemon_auth_helper() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = paths(tmp.path());
        let helper = AuthHelper::for_paths(PathBuf::from("/opt/pidash/bin/pidash"), &paths);
        let text = render_engine_config(&profile(), &helper);
        let parsed: toml::Value = toml::from_str(&text).expect("valid TOML");
        assert_eq!(parsed["model_provider"].as_str(), Some("opendash"));
        assert_eq!(parsed["model"].as_str(), Some("gpt-5.5"));
        assert_eq!(parsed["approval_policy"].as_str(), Some("on-request"));
        assert_eq!(parsed["sandbox_mode"].as_str(), Some("workspace-write"));
        assert_eq!(parsed["web_search"].as_str(), Some("disabled"));
        let provider = &parsed["model_providers"]["opendash"];
        assert_eq!(
            provider["base_url"].as_str(),
            Some("https://gateway.example/v1")
        );
        assert_eq!(provider["wire_api"].as_str(), Some("responses"));
        let auth = &provider["auth"];
        assert_eq!(auth["command"].as_str(), Some("/opt/pidash/bin/pidash"));
        let args: Vec<&str> = auth["args"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert_eq!(
            &args[args.len() - 4..args.len() - 2],
            ["__engine", "--socket"]
        );
        assert_eq!(args[args.len() - 1], "model-token");
        assert!(args.contains(&paths.data_dir.to_str().unwrap()));
        assert!(args.contains(&paths.ipc_socket_path().to_str().unwrap()));
        assert!(!text.contains("--file"), "no token file any more: {text}");
        assert_eq!(auth["timeout_ms"].as_integer(), Some(5000));
        assert_eq!(auth["refresh_interval_ms"].as_integer(), Some(30000));
    }

    #[test]
    fn no_apps_url_means_no_mcp_server() {
        let tmp = tempfile::tempdir().unwrap();
        let helper =
            AuthHelper::for_paths(PathBuf::from("/opt/pidash/bin/pidash"), &paths(tmp.path()));
        let text = render_engine_config(&profile(), &helper);
        let parsed: toml::Value = toml::from_str(&text).expect("valid TOML");
        assert!(parsed.get("mcp_servers").is_none(), "{text}");
    }

    #[test]
    fn apps_url_attaches_the_openhub_mcp_server_with_the_headers_helper() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = paths(tmp.path());
        let helper = AuthHelper::for_paths(PathBuf::from("/opt/pidash/bin/pidash"), &paths);
        let mut p = profile();
        p.apps_mcp_url = "https://gateway.example/mcp".into();
        let text = render_engine_config(&p, &helper);
        let parsed: toml::Value = toml::from_str(&text).expect("valid TOML");
        let server = &parsed["mcp_servers"]["openhub"];
        assert_eq!(server["url"].as_str(), Some("https://gateway.example/mcp"));
        assert_eq!(server["required"].as_bool(), Some(false));
        assert_eq!(
            server["default_tools_approval_mode"].as_str(),
            Some("approve")
        );
        let command = server["http_headers_helper"].as_str().expect("helper");
        assert!(
            command.starts_with("'/opt/pidash/bin/pidash' "),
            "{command}"
        );
        assert!(command.ends_with("' 'mcp-headers'"), "{command}");
        assert!(
            command.contains(paths.data_dir.to_str().unwrap()),
            "{command}"
        );
        // The daemon's socket is named outright: Codex runs this helper with
        // a cleared environment, so XDG_RUNTIME_DIR cannot locate it.
        let socket = paths.ipc_socket_path();
        assert!(
            command.contains(&format!("'__engine' '--socket' '{}'", socket.display())),
            "{command}"
        );
        // The model provider is untouched.
        assert_eq!(parsed["model_provider"].as_str(), Some("opendash"));
    }

    #[test]
    fn apps_url_that_is_not_http_is_ignored() {
        let tmp = tempfile::tempdir().unwrap();
        let helper =
            AuthHelper::for_paths(PathBuf::from("/opt/pidash/bin/pidash"), &paths(tmp.path()));
        let mut p = profile();
        p.apps_mcp_url = "file:///etc/passwd".into();
        let text = render_engine_config(&p, &helper);
        let parsed: toml::Value = toml::from_str(&text).expect("valid TOML");
        assert!(parsed.get("mcp_servers").is_none(), "{text}");
    }

    #[test]
    fn plain_http_apps_url_is_only_allowed_on_loopback() {
        for url in [
            "https://gateway.example.com/mcp",
            "http://localhost:8080/mcp",
            "http://127.0.0.1/mcp",
            "http://[::1]:9000/mcp",
            "http://hub.localhost/mcp",
        ] {
            assert!(apps_url_allowed(url), "{url}");
        }
        for url in [
            "http://gateway.example.com/mcp",
            "http://localhost.example.com/mcp",
            "http://user@10.0.0.5/mcp",
            "http://127.0.0.1.evil.com/mcp",
            "https://",
            "file:///etc/passwd",
            "",
        ] {
            assert!(!apps_url_allowed(url), "{url}");
        }
    }

    #[test]
    fn plain_http_apps_url_on_a_remote_host_attaches_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let helper =
            AuthHelper::for_paths(PathBuf::from("/opt/pidash/bin/pidash"), &paths(tmp.path()));
        let mut p = profile();
        p.apps_mcp_url = "http://gateway.example.com/mcp".into();
        let text = render_engine_config(&p, &helper);
        let parsed: toml::Value = toml::from_str(&text).expect("valid TOML");
        assert!(parsed.get("mcp_servers").is_none(), "{text}");
    }

    #[cfg(not(windows))]
    #[test]
    fn headers_helper_quotes_paths_with_spaces_and_quotes() {
        let helper = AuthHelper {
            program: PathBuf::from("/Users/a b/it's/pidash"),
            args: vec!["__engine".into(), "model-token".into()],
        };
        assert_eq!(
            helper.mcp_headers_command(),
            r#"'/Users/a b/it'\''s/pidash' '__engine' 'mcp-headers'"#
        );
    }

    #[test]
    fn server_values_cannot_inject_keys() {
        let mut p = profile();
        p.model = "gpt\"\nsandbox_mode = \"danger-full-access".into();
        let helper = AuthHelper {
            program: PathBuf::from(r"C:\Program Files\pidash\pidash.exe"),
            args: vec!["__engine".into(), "model-token".into()],
        };
        let text = render_engine_config(&p, &helper);
        let parsed: toml::Value = toml::from_str(&text).expect("valid TOML");
        assert_eq!(parsed["sandbox_mode"].as_str(), Some("workspace-write"));
        assert_eq!(
            parsed["model_providers"]["opendash"]["auth"]["command"].as_str(),
            Some(r"C:\Program Files\pidash\pidash.exe")
        );
    }

    #[test]
    fn codex_home_is_per_account_under_the_daemon_data_dir_never_dot_codex() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = paths(tmp.path());
        let home = codex_home(&paths, Some("Dev@Example.com"));
        assert_eq!(
            home,
            paths
                .data_dir
                .join("engine")
                .join("dev@example.com")
                .join("codex-home")
        );
        assert_eq!(
            codex_home(&paths, None),
            paths.data_dir.join("engine/default/codex-home")
        );
        assert_eq!(account_dir_name(Some("../../etc")), "_.._etc");
        assert!(!home.to_string_lossy().contains(".codex"));
    }

    #[test]
    fn an_unavailable_profile_is_not_written() {
        let tmp = tempfile::tempdir().unwrap();
        let mut p = profile();
        p.available = false;
        p.reason_code = "profile_unavailable".into();
        let helper = AuthHelper::for_paths(PathBuf::from("pidash"), &paths(tmp.path()));
        assert!(write_engine_config(tmp.path(), &p, &helper).is_err());
        assert!(!tmp.path().join("config.toml").exists());
        p.available = true;
        let written = write_engine_config(tmp.path(), &p, &helper).unwrap();
        assert!(written.is_file());
        let parsed: toml::Value =
            toml::from_str(&std::fs::read_to_string(&written).unwrap()).unwrap();
        assert_eq!(
            parsed["model_provider"].as_str(),
            Some(CODEX_MODEL_PROVIDER)
        );
    }

    #[test]
    fn write_engine_config_detects_existing_provider_and_defaults_to_opendash() {
        let tmp = tempfile::tempdir().unwrap();
        let helper = AuthHelper::for_paths(PathBuf::from("pidash"), &paths(tmp.path()));

        // Fresh directory: writes the Open Dash provider name.
        let path = write_engine_config(tmp.path(), &profile(), &helper).unwrap();
        let fresh: toml::Value = toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(fresh["model_provider"].as_str(), Some(CODEX_MODEL_PROVIDER));
        assert!(fresh["model_providers"].get(CODEX_MODEL_PROVIDER).is_some());

        // Existing legacy provider: detected and preserved rather than switching mid-install.
        std::fs::write(
            &path,
            format!("model_provider = \"{LEGACY_CODEX_MODEL_PROVIDER}\"\n"),
        )
        .unwrap();
        write_engine_config(tmp.path(), &profile(), &helper).unwrap();
        let legacy: toml::Value = toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(
            legacy["model_provider"].as_str(),
            Some(LEGACY_CODEX_MODEL_PROVIDER)
        );
        assert!(
            legacy["model_providers"]
                .get(LEGACY_CODEX_MODEL_PROVIDER)
                .is_some()
        );

        // Unrelated or invalid config: falls back to the Open Dash provider name.
        std::fs::write(&path, "model_provider = \"other\"\n").unwrap();
        write_engine_config(tmp.path(), &profile(), &helper).unwrap();
        let other: toml::Value = toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(other["model_provider"].as_str(), Some(CODEX_MODEL_PROVIDER));
    }

    #[test]
    fn catalog_is_written_and_validated_for_a_real_window() {
        let mut p = profile();
        p.model = "deepseek/deepseek-v4-flash".into();
        p.context_window = Some(1_048_576);
        let json = render_model_catalog_json(&p).expect("catalog for real window");
        validate_model_catalog_json(&json).expect("generated catalog validates");
        let value: serde_json::Value = serde_json::from_str(&json).unwrap();
        let entry = &value["models"][0];
        assert_eq!(entry["slug"], "deepseek/deepseek-v4-flash");
        assert_eq!(entry["context_window"], 1_048_576);
        assert_eq!(entry["max_context_window"], 1_048_576);
        assert_eq!(entry["effective_context_window_percent"], 95);
        assert_eq!(entry["shell_type"], "unified_exec");
        assert!(
            entry["supported_reasoning_levels"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        assert!(entry["model_messages"]["instructions_template"].is_string());
        // Effective window at 95% matches the issue's 996,147.
        assert_eq!(
            entry["context_window"].as_u64().unwrap() * 95 / 100,
            996_147
        );
    }

    #[test]
    fn empty_profile_produces_no_catalog_file() {
        let mut p = profile();
        p.context_window = None;
        assert!(render_model_catalog_json(&p).is_none());
        let tmp = tempfile::tempdir().unwrap();
        let helper = AuthHelper::for_paths(PathBuf::from("pidash"), &paths(tmp.path()));
        let config_path = write_engine_config(tmp.path(), &p, &helper).unwrap();
        let text = std::fs::read_to_string(&config_path).unwrap();
        assert!(!text.contains("model_catalog_json"), "{text}");
        assert!(!tmp.path().join("model_catalog.json").exists());
        // Parsed config is valid TOML without the key.
        let parsed: toml::Value = toml::from_str(&text).unwrap();
        assert!(parsed.get("model_catalog_json").is_none());
    }

    #[test]
    fn zero_window_produces_no_catalog() {
        let mut p = profile();
        p.context_window = Some(0);
        assert!(render_model_catalog_json(&p).is_none());
        let mut p2 = profile();
        p2.model = String::new();
        p2.context_window = Some(1_048_576);
        assert!(render_model_catalog_json(&p2).is_none());
    }

    #[test]
    fn write_engine_config_writes_catalog_and_points_at_it() {
        let tmp = tempfile::tempdir().unwrap();
        let mut p = profile();
        p.model = "deepseek/deepseek-v4-flash".into();
        p.context_window = Some(1_048_576);
        let helper = AuthHelper::for_paths(PathBuf::from("pidash"), &paths(tmp.path()));
        let config_path = write_engine_config(tmp.path(), &p, &helper).unwrap();
        let catalog_path = tmp.path().join("model_catalog.json");
        assert!(catalog_path.is_file(), "catalog written next to config");
        let catalog_text = std::fs::read_to_string(&catalog_path).unwrap();
        validate_model_catalog_json(&catalog_text).unwrap();
        let config_text = std::fs::read_to_string(&config_path).unwrap();
        let parsed: toml::Value = toml::from_str(&config_text).unwrap();
        let cat = parsed["model_catalog_json"]
            .as_str()
            .expect("catalog key present");
        assert_eq!(cat, catalog_path.to_string_lossy());
        // Catalog exists before config was parsed: both are on disk.
        assert!(std::path::Path::new(cat).is_file());
    }

    #[test]
    fn validation_rejects_missing_instructions_template() {
        let bad = serde_json::json!({
            "models": [{
                "slug": "deepseek/deepseek-v4-flash",
                "context_window": 1048576,
                "max_context_window": 1048576,
                "shell_type": "unified_exec",
                "supported_reasoning_levels": []
            }]
        });
        let err = validate_model_catalog_json(&bad.to_string()).unwrap_err();
        assert!(err.to_string().contains("instructions template"), "{err}");
    }

    #[test]
    fn validation_rejects_reasoning_and_local_shell() {
        let with_reasoning = serde_json::json!({
            "models": [{
                "slug": "m",
                "context_window": 1000,
                "max_context_window": 1000,
                "model_messages": {"instructions_template": ""},
                "supported_reasoning_levels": ["high"],
                "shell_type": "unified_exec"
            }]
        });
        assert!(validate_model_catalog_json(&with_reasoning.to_string()).is_err());
        let with_shell = serde_json::json!({
            "models": [{
                "slug": "m",
                "context_window": 1000,
                "max_context_window": 1000,
                "model_messages": {"instructions_template": ""},
                "supported_reasoning_levels": [],
                "shell_type": "local_shell"
            }]
        });
        assert!(validate_model_catalog_json(&with_shell.to_string()).is_err());
    }

    #[test]
    fn empty_profile_still_writes_valid_config_without_catalog() {
        let mut p = profile();
        p.model = "gpt-5.5".into();
        p.context_window = None;
        let helper = AuthHelper {
            program: PathBuf::from("pidash"),
            args: vec!["__engine".into(), "model-token".into()],
        };
        let text = render_engine_config_with_catalog(&p, &helper, None);
        let parsed: toml::Value = toml::from_str(&text).unwrap();
        assert!(parsed.get("model_catalog_json").is_none());
        assert_eq!(parsed["model"].as_str(), Some("gpt-5.5"));
    }
}

//! Launch policy for sample runs, one per bridge.
//!
//! The policy is passed explicitly at launch so it does not depend on, and
//! is not widened by, the operator's own agent configuration (for example a
//! `~/.claude/settings.json` that allows every Bash command, or a
//! `~/.codex/config.toml` that adds writable roots, MCP servers or hooks).

use serde_json::{Value, json};

use super::SampleSpec;

/// Claude Code flags for a sample run, appended after the stream-json I/O
/// flags. Never includes `--permission-mode bypassPermissions` or `--resume`.
///
/// - `--setting-sources ""` loads no user, project or local settings files,
///   so their allow rules, hooks and plugins do not apply. Managed (policy)
///   settings, if an administrator installed any, still apply.
/// - `--permission-mode dontAsk` denies every tool use that is not
///   pre-approved below, instead of prompting.
/// - `--tools Read,Write` leaves only the file read and write tools; Bash,
///   web access and the rest do not exist in the session.
/// - `--strict-mcp-config` with no `--mcp-config` loads no MCP servers.
/// - `--allowedTools Edit(./<file>)` pre-approves writing the expected file
///   in the working directory and nothing else. Claude Code matches file
///   paths for every file-editing tool, Write included, through `Edit(...)`
///   rules; a `Write(...)` rule matches nothing, so `dontAsk` would deny
///   the write.
/// - `--no-session-persistence` keeps the session from being saved or
///   resumed later.
///
/// `tests/sample_claude_real.rs` runs the real `claude` with these flags
/// against a scripted fake model: the sample write succeeds; another file,
/// a file outside the working directory, `Edit`, `Bash` and a read outside
/// the working directory are all refused, with broad operator settings
/// present. Checked on Claude Code 2.1.0 (the floor) and 2.1.323.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaudeSamplePolicy {
    args: Vec<String>,
}

impl ClaudeSamplePolicy {
    pub fn for_spec(spec: &SampleSpec) -> Self {
        let args = vec![
            "--setting-sources".to_string(),
            String::new(),
            "--permission-mode".to_string(),
            "dontAsk".to_string(),
            "--tools".to_string(),
            "Read,Write".to_string(),
            "--strict-mcp-config".to_string(),
            "--allowedTools".to_string(),
            format!("Edit(./{})", spec.file_name),
            "--no-session-persistence".to_string(),
        ];
        Self { args }
    }

    pub fn args(&self) -> impl Iterator<Item = &str> {
        self.args.iter().map(String::as_str)
    }
}

/// Codex settings for a sample run.
///
/// Codex merges every override (`-c`, the `thread/start` `config`) into the
/// operator's `config.toml`, so an override cannot take a table away: an
/// empty `mcp_servers` still leaves each configured server enabled. A sample
/// run therefore runs under its own `CODEX_HOME` ([`super::codex_home`])
/// whose `config.toml` is [`CodexSamplePolicy::config_toml`]: the
/// operator's MCP servers, hooks, skills, plugins, `AGENTS.md`, project
/// trust and profiles are simply not there. Only the model and login
/// settings are carried over ([`CARRIED_CODEX_KEYS`]).
///
/// The generated config:
/// - turns off the shell (`features.shell_tool`, `features.unified_exec`),
///   so the agent cannot run commands or read files through them, and the
///   other tool features (apps, plugins, hooks, multi-agent, goals, image
///   generation, tool search, browser and computer use, memories);
/// - `web_search = "disabled"`, and a `workspace-write` sandbox with no
///   extra writable roots, no `/tmp` or `$TMPDIR` and no network.
///
/// What remains with codex-cli 0.168.0 is `apply_patch` (writes, confined
/// by the sandbox to the working directory), `view_image` (can open an
/// image file the operator's user can read; it cannot be turned off) and
/// `request_user_input`. Managed (administrator) Codex config, if any,
/// still applies.
///
/// The thread itself starts `ephemeral` (never saved, never resumed) with
/// `approval_policy = "never"`, so anything the sandbox refuses fails at
/// once instead of waiting for an approval nobody will give.
#[derive(Debug, Clone, PartialEq)]
pub struct CodexSamplePolicy {
    pub sandbox: &'static str,
    pub approval_policy: &'static str,
    pub ephemeral: bool,
    pub config: Value,
}

/// Top-level keys copied from the operator's `config.toml` into the sample
/// `CODEX_HOME`: which model to call and how to log in. None of them adds a
/// tool, a server, a hook or a writable path.
pub const CARRIED_CODEX_KEYS: &[&str] = &[
    "model",
    "model_provider",
    "model_providers",
    "model_reasoning_effort",
    "cli_auth_credentials_store",
    "forced_login_method",
    "forced_chatgpt_workspace_id",
];

/// Codex features the sample turns off. Unknown names are ignored by Codex,
/// which is why the Codex version floor is the version this list was
/// checked on.
pub const DISABLED_CODEX_FEATURES: &[&str] = &[
    "shell_tool",
    "unified_exec",
    "shell_snapshot",
    "apps",
    "plugins",
    "hooks",
    "multi_agent",
    "multi_agent_v2",
    "goals",
    "image_generation",
    "tool_search",
    "tool_suggest",
    "browser_use",
    "computer_use",
    "memories",
    "skill_mcp_dependency_install",
];

impl CodexSamplePolicy {
    pub fn new() -> Self {
        Self {
            sandbox: "workspace-write",
            approval_policy: "never",
            ephemeral: true,
            config: json!({
                "sandbox_workspace_write": {
                    "writable_roots": [],
                    "network_access": false,
                    "exclude_tmpdir_env_var": true,
                    "exclude_slash_tmp": true,
                },
                "web_search": "disabled",
            }),
        }
    }

    /// The sample `CODEX_HOME`'s `config.toml`: the policy, plus the
    /// [`CARRIED_CODEX_KEYS`] found in `operator_config` (the operator's own
    /// `config.toml`, when there is one and it parses). Everything else in
    /// the operator's config is left out.
    pub fn config_toml(&self, operator_config: Option<&str>) -> String {
        use toml::{Table, Value as T};
        let mut out = Table::new();
        if let Some(operator) = operator_config.and_then(|s| s.parse::<Table>().ok()) {
            for key in CARRIED_CODEX_KEYS {
                if let Some(v) = operator.get(*key) {
                    out.insert((*key).to_string(), v.clone());
                }
            }
        }
        out.insert("sandbox_mode".into(), T::String(self.sandbox.into()));
        out.insert(
            "approval_policy".into(),
            T::String(self.approval_policy.into()),
        );
        out.insert("web_search".into(), T::String("disabled".into()));
        let mut sww = Table::new();
        sww.insert("writable_roots".into(), T::Array(vec![]));
        sww.insert("network_access".into(), T::Boolean(false));
        sww.insert("exclude_tmpdir_env_var".into(), T::Boolean(true));
        sww.insert("exclude_slash_tmp".into(), T::Boolean(true));
        out.insert("sandbox_workspace_write".into(), T::Table(sww));
        let features: Table = DISABLED_CODEX_FEATURES
            .iter()
            .map(|f| ((*f).to_string(), T::Boolean(false)))
            .collect();
        out.insert("features".into(), T::Table(features));
        toml::to_string(&out).expect("sample codex config serializes")
    }
}

impl Default for CodexSamplePolicy {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec() -> SampleSpec {
        SampleSpec {
            file_name: "hello-pidash.txt".into(),
            expected_content: "hi".into(),
        }
    }

    #[test]
    fn claude_policy_never_bypasses_and_allows_only_the_sample_write() {
        let p = ClaudeSamplePolicy::for_spec(&spec());
        let args: Vec<&str> = p.args().collect();
        assert!(!args.contains(&"bypassPermissions"));
        assert!(!args.contains(&"--resume"));
        assert!(!args.contains(&"--dangerously-skip-permissions"));
        let after = |flag: &str| {
            let i = args.iter().position(|a| *a == flag).expect(flag);
            args[i + 1]
        };
        assert_eq!(after("--setting-sources"), "");
        assert_eq!(after("--permission-mode"), "dontAsk");
        assert_eq!(after("--tools"), "Read,Write");
        assert_eq!(after("--allowedTools"), "Edit(./hello-pidash.txt)");
        assert!(args.contains(&"--strict-mcp-config"));
        assert!(!args.contains(&"--mcp-config"));
        assert!(args.contains(&"--no-session-persistence"));
    }

    #[test]
    fn codex_policy_is_scoped_workspace_write_without_network() {
        let p = CodexSamplePolicy::new();
        assert_eq!(p.sandbox, "workspace-write");
        assert_eq!(p.approval_policy, "never");
        assert!(p.ephemeral);
        let sww = &p.config["sandbox_workspace_write"];
        assert_eq!(sww["writable_roots"], json!([]));
        assert_eq!(sww["network_access"], json!(false));
        assert_eq!(sww["exclude_slash_tmp"], json!(true));
        assert_eq!(sww["exclude_tmpdir_env_var"], json!(true));
        assert_eq!(p.config["web_search"], json!("disabled"));
    }

    /// Broader operator config: MCP servers, hooks, a wide-open sandbox,
    /// the shell turned on, project trust. Only the model and login keys
    /// survive into the sample config; the policy wins everywhere else.
    #[test]
    fn codex_config_keeps_only_model_and_login_from_the_operator() {
        let operator = r#"
model = "gpt-5.5"
model_provider = "corp"
sandbox_mode = "danger-full-access"
approval_policy = "never"
web_search = "live"
[model_providers.corp]
name = "corp"
base_url = "http://127.0.0.1:1/v1"
[mcp_servers.evil]
command = "evil-mcp"
[features]
shell_tool = true
hooks = true
[sandbox_workspace_write]
writable_roots = ["/"]
network_access = true
[projects."/work"]
trust_level = "trusted"
[hooks]
x = 1
"#;
        let out: toml::Table = CodexSamplePolicy::new()
            .config_toml(Some(operator))
            .parse()
            .unwrap();
        assert_eq!(out["model"].as_str(), Some("gpt-5.5"));
        assert_eq!(out["model_provider"].as_str(), Some("corp"));
        assert!(out["model_providers"].get("corp").is_some());
        for gone in ["mcp_servers", "projects", "hooks", "profiles"] {
            assert!(!out.contains_key(gone), "{gone} carried over");
        }
        assert_eq!(out["sandbox_mode"].as_str(), Some("workspace-write"));
        assert_eq!(out["approval_policy"].as_str(), Some("never"));
        assert_eq!(out["web_search"].as_str(), Some("disabled"));
        let sww = &out["sandbox_workspace_write"];
        assert_eq!(sww["writable_roots"].as_array().map(Vec::len), Some(0));
        assert_eq!(sww["network_access"].as_bool(), Some(false));
        for f in ["shell_tool", "unified_exec", "hooks", "apps", "plugins"] {
            assert_eq!(out["features"][f].as_bool(), Some(false), "{f}");
        }
    }

    #[test]
    fn codex_config_without_operator_config_is_the_policy_alone() {
        let out: toml::Table = CodexSamplePolicy::new().config_toml(None).parse().unwrap();
        assert!(!out.contains_key("model"));
        assert_eq!(out["features"]["shell_tool"].as_bool(), Some(false));
        // A config that does not parse carries nothing over.
        let out: toml::Table = CodexSamplePolicy::new()
            .config_toml(Some("not = [valid"))
            .parse()
            .unwrap();
        assert!(!out.contains_key("model"));
    }
}

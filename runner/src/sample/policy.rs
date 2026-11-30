//! Launch policy for sample runs, one per bridge.
//!
//! The policy is passed explicitly at launch so it does not depend on, and
//! is not widened by, the operator's own agent configuration (for example a
//! `~/.claude/settings.json` that allows every Bash command, or a
//! `~/.codex/config.toml` that adds writable roots or MCP servers).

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
/// - `--allowedTools Write(./<file>)` pre-approves writing the expected file
///   in the working directory and nothing else.
/// - `--no-session-persistence` keeps the session from being saved or
///   resumed later.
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
            format!("Write(./{})", spec.file_name),
            "--no-session-persistence".to_string(),
        ];
        Self { args }
    }

    pub fn args(&self) -> impl Iterator<Item = &str> {
        self.args.iter().map(String::as_str)
    }
}

/// Codex `thread/start` settings for a sample run.
///
/// - `workspace-write` sandbox: the working directory (the thread's `cwd`)
///   is the only writable root. The `config` override empties any extra
///   `writable_roots` from the local config and excludes `/tmp` and
///   `$TMPDIR`, which `workspace-write` otherwise also allows.
/// - `network_access = false` and `web_search = "disabled"`: no network.
/// - `mcp_servers = {}`: no MCP servers from the local config.
/// - `approval_policy = "never"`: anything the sandbox refuses fails at once
///   instead of waiting for an approval nobody will give.
/// - `ephemeral`: the thread is not persisted, so it cannot be resumed.
#[derive(Debug, Clone, PartialEq)]
pub struct CodexSamplePolicy {
    pub sandbox: &'static str,
    pub approval_policy: &'static str,
    pub ephemeral: bool,
    pub config: Value,
}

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
                "mcp_servers": {},
                "web_search": "disabled",
            }),
        }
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
        assert_eq!(after("--allowedTools"), "Write(./hello-pidash.txt)");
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
        assert_eq!(p.config["mcp_servers"], json!({}));
        assert_eq!(p.config["web_search"], json!("disabled"));
    }
}

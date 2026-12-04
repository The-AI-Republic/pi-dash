//! Provider version gate for sample runs.
//!
//! The sample's launch policy relies on flags and thread settings that older
//! agent CLIs do not have. Some older versions silently ignore what they do
//! not understand, which would run the sample with weaker settings than
//! intended, so the runner refuses to start a sample on a version below the
//! floor, or on a version it cannot read at all.

use std::time::Duration;

use semver::Version;

use crate::util::shell::{AgentEnv, login_shell_command_with_env};

use super::SampleError;

/// Agent families the sample supports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SampleProvider {
    ClaudeCode,
    Codex,
}

impl SampleProvider {
    pub fn display_name(self) -> &'static str {
        match self {
            Self::ClaudeCode => "Claude Code",
            Self::Codex => "Codex",
        }
    }

    /// Oldest version whose launch flags express the sample policy.
    ///
    /// Claude Code: `--setting-sources`, `--tools`, `--strict-mcp-config`,
    /// `--no-session-persistence` and the `dontAsk` permission mode. The
    /// policy was checked on 2.1.0 and 2.1.323 with the real CLI
    /// (`tests/sample_claude_real.rs`, `SAMPLE_CLAUDE_BIN` selects the build).
    /// Codex: the `features.shell_tool` / `features.unified_exec` switches
    /// and the other tool features the sample turns off, `thread/start` with
    /// `ephemeral`, and `web_search = "disabled"`. 0.168.0 is the version the
    /// resulting tool list was checked on (only `apply_patch`, `view_image`
    /// and `request_user_input` remain); an older CLI may not know a switch
    /// and would silently keep that tool.
    pub fn min_version(self) -> Version {
        match self {
            Self::ClaudeCode => Version::new(2, 1, 0),
            Self::Codex => Version::new(0, 168, 0),
        }
    }
}

/// How long `<binary> --version` may take before the probe gives up.
const PROBE_TIMEOUT: Duration = Duration::from_secs(20);

/// Run `<binary> --version` through the same login-shell wrapper and
/// [`AgentEnv`] the launch uses, and return the last non-empty stdout line.
///
/// The last line, not the first: a login shell's rc files run before the
/// binary, so anything they print comes first and cannot stand in for the
/// version. `None` when the probe fails, exits non-zero or times out.
pub async fn probe_version(binary: &str, env: &AgentEnv) -> Option<String> {
    let mut cmd = login_shell_command_with_env(binary, &["--version"], None, env);
    cmd.stdin(std::process::Stdio::null());
    cmd.kill_on_drop(true);
    let out = tokio::time::timeout(PROBE_TIMEOUT, cmd.output())
        .await
        .ok()?
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let line = text.lines().rev().find(|l| !l.trim().is_empty())?.trim();
    Some(line.chars().take(64).collect())
}

/// Read a version from the provider's exact `--version` line:
/// `2.1.323 (Claude Code)` or `codex-cli 0.168.0`. Pre-releases, build
/// metadata and any other text around the version are not accepted.
pub fn parse_version(provider: SampleProvider, line: &str) -> Option<Version> {
    let line = line.trim();
    let core = match provider {
        SampleProvider::ClaudeCode => line.strip_suffix(" (Claude Code)")?,
        SampleProvider::Codex => line.strip_prefix("codex-cli ")?,
    };
    let mut parts = core.split('.');
    let mut next = || -> Option<u64> {
        let p = parts.next()?;
        (!p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
            .then(|| p.parse().ok())
            .flatten()
    };
    let version = Version::new(next()?, next()?, next()?);
    parts.next().is_none().then_some(version)
}

/// Accept the installed version only when it is readable and at or above the
/// provider's floor. `output` is the line [`probe_version`] read, or
/// `None` when the probe failed.
pub fn check_provider_version(
    provider: SampleProvider,
    output: Option<&str>,
) -> Result<Version, SampleError> {
    let name = provider.display_name();
    let min = provider.min_version();
    let Some(output) = output.map(str::trim).filter(|s| !s.is_empty()) else {
        return Err(SampleError::Rejected(format!(
            "could not read the installed {name} version; the sample needs {name} {min} or newer \
             to enforce its permission policy"
        )));
    };
    let Some(found) = parse_version(provider, output) else {
        return Err(SampleError::Rejected(format!(
            "could not read a version from `{output}`; the sample needs {name} {min} or newer \
             to enforce its permission policy"
        )));
    };
    if found < min {
        return Err(SampleError::Rejected(format!(
            "{name} {found} cannot enforce the sample's permission policy; \
             update {name} to {min} or newer and start the sample again"
        )));
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_real_version_lines() {
        assert_eq!(
            parse_version(SampleProvider::ClaudeCode, "2.1.323 (Claude Code)"),
            Some(Version::new(2, 1, 323))
        );
        assert_eq!(
            parse_version(SampleProvider::Codex, "codex-cli 0.168.0"),
            Some(Version::new(0, 168, 0))
        );
        assert_eq!(parse_version(SampleProvider::ClaudeCode, "claude"), None);
    }

    /// Only the provider's exact `--version` shape counts: pre-releases,
    /// another provider's line and stray text around a version are not read
    /// as a supported version.
    #[test]
    fn version_lines_are_matched_strictly() {
        for line in [
            "2.1.0-beta (Claude Code)",
            "2.1.0",
            "welcome 9.9.9 (Claude Code)",
            "codex-cli 0.168.0",
        ] {
            assert_eq!(
                parse_version(SampleProvider::ClaudeCode, line),
                None,
                "{line}"
            );
        }
        for line in [
            "codex-cli v0.170.1-alpha.2",
            "codex-cli 0.170.1-alpha.2",
            "0.170.1",
            "motd codex-cli 9.9.9",
            "2.1.0 (Claude Code)",
        ] {
            assert_eq!(parse_version(SampleProvider::Codex, line), None, "{line}");
        }
    }

    /// The probe reads the last line the binary printed, so text a login
    /// shell's rc files print before it cannot stand in for the version.
    #[cfg(unix)]
    #[tokio::test]
    async fn probe_reads_the_binarys_own_last_line() {
        let dir = tempfile::tempdir().unwrap();
        let fake = dir.path().join("fake-codex");
        std::fs::write(
            &fake,
            "#!/bin/sh\necho 'codex-cli 9.9.9'\necho 'codex-cli 0.100.0'\n",
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        let line = probe_version(fake.to_str().unwrap(), &AgentEnv::default()).await;
        assert_eq!(line.as_deref(), Some("codex-cli 0.100.0"));
        assert!(check_provider_version(SampleProvider::Codex, line.as_deref()).is_err());
    }

    #[test]
    fn supported_versions_pass() {
        assert!(
            check_provider_version(SampleProvider::ClaudeCode, Some("2.1.0 (Claude Code)")).is_ok()
        );
        assert!(check_provider_version(SampleProvider::Codex, Some("codex-cli 0.168.0")).is_ok());
        assert!(check_provider_version(SampleProvider::Codex, Some("codex-cli 0.167.9")).is_err());
    }

    #[test]
    fn an_unsupported_provider_version_rejects_the_sample() {
        let err = check_provider_version(SampleProvider::ClaudeCode, Some("2.0.76 (Claude Code)"))
            .unwrap_err();
        let SampleError::Rejected(msg) = err else {
            panic!("expected a rejection")
        };
        assert!(msg.contains("2.0.76") && msg.contains("2.1.0"), "{msg}");

        assert!(matches!(
            check_provider_version(SampleProvider::Codex, Some("codex-cli 0.152.9")),
            Err(SampleError::Rejected(_))
        ));
    }

    #[test]
    fn an_unreadable_version_rejects_the_sample() {
        assert!(matches!(
            check_provider_version(SampleProvider::Codex, None),
            Err(SampleError::Rejected(_))
        ));
        assert!(matches!(
            check_provider_version(SampleProvider::ClaudeCode, Some("unknown")),
            Err(SampleError::Rejected(_))
        ));
    }
}

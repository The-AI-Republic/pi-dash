//! Provider version gate for sample runs.
//!
//! The sample's launch policy relies on flags and thread settings that older
//! agent CLIs do not have. Some older versions silently ignore what they do
//! not understand, which would run the sample with weaker settings than
//! intended, so the runner refuses to start a sample on a version below the
//! floor, or on a version it cannot read at all.

use semver::Version;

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
    /// `--no-session-persistence` and the `dontAsk` permission mode.
    /// Codex: `thread/start` with `ephemeral`, per-thread `config` overrides
    /// and the top-level `web_search` setting.
    pub fn min_version(self) -> Version {
        match self {
            Self::ClaudeCode => Version::new(2, 1, 0),
            Self::Codex => Version::new(0, 153, 0),
        }
    }
}

/// First `MAJOR.MINOR.PATCH` token in a `--version` line, e.g.
/// `2.1.323 (Claude Code)` or `codex-cli 0.168.0`.
pub fn parse_version(output: &str) -> Option<Version> {
    output
        .split(|c: char| c.is_whitespace() || c == '(' || c == ')' || c == ',')
        .map(|tok| tok.trim_start_matches('v'))
        .find_map(|tok| {
            let mut parts = tok.splitn(3, '.');
            let major = parts.next()?.parse::<u64>().ok()?;
            let minor = parts.next()?.parse::<u64>().ok()?;
            let rest = parts.next()?;
            let patch_digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
            let patch = patch_digits.parse::<u64>().ok()?;
            Some(Version::new(major, minor, patch))
        })
}

/// Accept the installed version only when it is readable and at or above the
/// provider's floor. `output` is the first line of `<binary> --version`, or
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
    let Some(found) = parse_version(output) else {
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
            parse_version("2.1.323 (Claude Code)"),
            Some(Version::new(2, 1, 323))
        );
        assert_eq!(
            parse_version("codex-cli 0.168.0"),
            Some(Version::new(0, 168, 0))
        );
        assert_eq!(
            parse_version("codex-cli v0.170.1-alpha.2"),
            Some(Version::new(0, 170, 1))
        );
        assert_eq!(parse_version("claude"), None);
    }

    #[test]
    fn supported_versions_pass() {
        assert!(
            check_provider_version(SampleProvider::ClaudeCode, Some("2.1.0 (Claude Code)")).is_ok()
        );
        assert!(check_provider_version(SampleProvider::Codex, Some("codex-cli 0.168.0")).is_ok());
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

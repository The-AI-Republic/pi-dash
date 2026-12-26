//! The first-run sample ticket.
//!
//! A sample run asks the agent to write one small file into the runner's
//! working directory. Three things set it apart from an ordinary issue run:
//!
//! 1. **Launch policy** ([`policy`]). Every sample run starts a fresh agent
//!    process and a fresh session (never resumed), with permission settings
//!    passed at launch that take precedence over the operator's local agent
//!    configuration. Claude Code runs without `bypassPermissions`, with only
//!    the Read and Write tools and only the expected file pre-approved. Codex
//!    runs under a sample-only `CODEX_HOME` with no shell, no MCP servers and
//!    no network, in a `workspace-write` sandbox rooted at the working
//!    directory; see [`policy::CodexSamplePolicy`] for exactly which tools
//!    remain.
//! 2. **Provider version gate** ([`version`]). An installed agent too old to
//!    honour that policy rejects the sample with a clear message instead of
//!    running it with weaker settings.
//! 3. **Runner-side verification** ([`verify`]). After the agent finishes,
//!    the runner itself reads the expected file from the working directory,
//!    refuses anything that is not a regular file inside it, checks the
//!    content, and reports the verified content with the completion. Missing
//!    or wrong output fails the run.
//!
//! The cloud marks a run as a sample by attaching a [`SampleSpec`] to the
//! `Assign` frame. Runs without one are untouched.

pub mod codex_home;
pub mod policy;
pub mod verify;
pub mod version;

use serde::{Deserialize, Serialize};

/// The sample launch policy version this runner applies, reported as
/// `sample_policy` on every session open. The cloud refuses to send a
/// sample to a runner that does not report it: an older runner ignores the
/// `sample` field and would run the prompt under the operator's own agent
/// configuration.
pub const SAMPLE_POLICY_VERSION: u32 = 1;

/// Longest file name a sample may ask for.
const MAX_FILE_NAME_LEN: usize = 128;
/// Longest expected content a sample may ask for.
pub const MAX_EXPECTED_CONTENT_LEN: usize = 4096;

/// What a sample run must produce: one file, directly inside the runner's
/// working directory, holding `expected_content`.
///
/// Wire shape on `Assign.sample`:
/// `{"file_name": "hello-pidash.txt", "expected_content": "..."}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SampleSpec {
    pub file_name: String,
    pub expected_content: String,
}

impl SampleSpec {
    /// Reject a spec the runner will not act on: the file name must be one
    /// plain path component (no separators, no `.`/`..`, no leading dot, no
    /// control characters), and the expected content must be non-empty,
    /// bounded and free of NUL bytes.
    pub fn validate(&self) -> Result<(), SampleError> {
        let name = self.file_name.as_str();
        let plain = !name.is_empty()
            && name.len() <= MAX_FILE_NAME_LEN
            && !name.starts_with('.')
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
        if !plain {
            return Err(SampleError::Rejected(format!(
                "the sample asks for an unsafe output file name {name:?}; \
                 it must be a single plain file name"
            )));
        }
        let content = self.expected_content.as_str();
        if content.trim().is_empty()
            || content.len() > MAX_EXPECTED_CONTENT_LEN
            || content.contains('\0')
        {
            return Err(SampleError::Rejected(
                "the sample's expected content is empty, too long or contains NUL bytes"
                    .to_string(),
            ));
        }
        Ok(())
    }
}

/// Why a sample run did not succeed. The two cases map to distinct
/// `RunFailed` reasons so the cloud can tell "never ran" from "ran but the
/// output was wrong".
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SampleError {
    /// The sample cannot be run safely: unsupported agent, provider version
    /// too old or unknown, a Git remote on the sample, or an invalid spec.
    #[error("sample rejected: {0}")]
    Rejected(String),
    /// The agent ran, but the expected output is missing, not a regular file
    /// inside the working directory, or has the wrong content.
    #[error("sample output check failed: {0}")]
    Verification(String),
}

impl SampleError {
    pub fn failure_reason(&self) -> crate::cloud::protocol::FailureReason {
        use crate::cloud::protocol::FailureReason;
        match self {
            Self::Rejected(_) => FailureReason::SampleRejected,
            Self::Verification(_) => FailureReason::SampleVerificationFailed,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(name: &str, content: &str) -> SampleSpec {
        SampleSpec {
            file_name: name.into(),
            expected_content: content.into(),
        }
    }

    #[test]
    fn accepts_a_plain_file_name() {
        assert!(
            spec("hello-pidash.txt", "Hello from Open Dash")
                .validate()
                .is_ok()
        );
    }

    #[test]
    fn rejects_names_that_could_leave_the_directory() {
        for bad in [
            "",
            ".",
            "..",
            "../x",
            "a/b",
            "a\\b",
            "/etc/passwd",
            ".hidden",
            "x\0y",
            "~",
            "C:x",
        ] {
            let err = spec(bad, "ok").validate().unwrap_err();
            assert!(matches!(err, SampleError::Rejected(_)), "{bad:?}");
        }
        assert!(spec(&"a".repeat(129), "ok").validate().is_err());
    }

    #[test]
    fn rejects_bad_expected_content() {
        assert!(spec("f.txt", "  ").validate().is_err());
        assert!(spec("f.txt", "a\0b").validate().is_err());
        assert!(spec("f.txt", &"a".repeat(4097)).validate().is_err());
    }

    #[test]
    fn wire_shape_round_trips() {
        let v: SampleSpec =
            serde_json::from_str(r#"{"file_name":"hello-pidash.txt","expected_content":"hi"}"#)
                .unwrap();
        assert_eq!(v, spec("hello-pidash.txt", "hi"));
    }
}

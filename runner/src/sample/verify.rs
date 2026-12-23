//! Runner-side check of a sample run's output.
//!
//! The agent's own claim that it wrote the file is not trusted: after the
//! run the runner reads the file itself, from the working directory the run
//! was bound to, and only a regular file directly inside that directory
//! with the expected content counts.

use std::io::Read;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{MAX_EXPECTED_CONTENT_LEN, SampleError, SampleSpec};

/// Largest output file the runner will read back. Far above any valid
/// answer; it only bounds the read.
const MAX_OUTPUT_BYTES: u64 = 64 * 1024;

/// The verified output, reported to the cloud as `sample_result` inside the
/// `RunCompleted` done payload so the issue can show what was written.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifiedSample {
    pub file_name: String,
    pub content: String,
    pub sha256: String,
    pub verified: bool,
}

/// Remove output a previous run left behind, so only this run's output can
/// pass verification. A directory in the file's place rejects the sample.
pub fn prepare(dir: &Path, spec: &SampleSpec) -> Result<(), SampleError> {
    spec.validate()?;
    let path = dir.join(&spec.file_name);
    match std::fs::symlink_metadata(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(SampleError::Rejected(format!(
            "cannot inspect {} before the run: {e}",
            spec.file_name
        ))),
        Ok(meta) if meta.is_dir() => Err(SampleError::Rejected(format!(
            "{} is a directory in the working directory; remove it and start the sample again",
            spec.file_name
        ))),
        Ok(_) => std::fs::remove_file(&path).map_err(|e| {
            SampleError::Rejected(format!(
                "cannot remove the previous {} before the run: {e}",
                spec.file_name
            ))
        }),
    }
}

/// Read and check the sample's output in `dir`.
pub fn verify(dir: &Path, spec: &SampleSpec) -> Result<VerifiedSample, SampleError> {
    spec.validate()?;
    let name = spec.file_name.as_str();
    let fail = |msg: String| Err(SampleError::Verification(msg));

    let root = match dir.canonicalize() {
        Ok(p) => p,
        Err(e) => return fail(format!("the working directory is not readable: {e}")),
    };
    let path = root.join(name);
    let meta = match std::fs::symlink_metadata(&path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return fail(format!("{name} was not created in the working directory"));
        }
        Err(e) => return fail(format!("cannot inspect {name}: {e}")),
    };
    if meta.file_type().is_symlink() {
        return fail(format!(
            "{name} is a symbolic link; the sample must write a regular file in the working directory"
        ));
    }
    if !meta.is_file() {
        return fail(format!("{name} is not a regular file"));
    }
    match path.canonicalize() {
        Ok(resolved) if resolved.parent() == Some(root.as_path()) => {}
        Ok(_) => return fail(format!("{name} resolves outside the working directory")),
        Err(e) => return fail(format!("cannot resolve {name}: {e}")),
    }

    let bytes = read_regular_file_no_follow(&path).map_err(SampleError::Verification)?;
    let Ok(content) = String::from_utf8(bytes) else {
        return fail(format!("{name} is not UTF-8 text"));
    };
    if content.len() > MAX_EXPECTED_CONTENT_LEN * 4 {
        return fail(format!("{name} is larger than expected"));
    }
    if normalize(&content) != normalize(&spec.expected_content) {
        return fail(format!(
            "{name} does not contain the expected text (found {} bytes)",
            content.len()
        ));
    }
    let sha256 = format!("{:x}", Sha256::digest(content.as_bytes()));
    Ok(VerifiedSample {
        file_name: name.to_string(),
        content,
        sha256,
        verified: true,
    })
}

/// Attach the verified result to the agent's done payload.
pub fn attach_result(
    done_payload: serde_json::Value,
    verified: &VerifiedSample,
) -> serde_json::Value {
    let result = serde_json::to_value(verified).unwrap_or(serde_json::Value::Null);
    match done_payload {
        serde_json::Value::Object(mut map) => {
            map.insert("sample_result".to_string(), result);
            serde_json::Value::Object(map)
        }
        other => serde_json::json!({ "agent_payload": other, "sample_result": result }),
    }
}

/// Trailing line endings are not significant: editors and agents add them.
fn normalize(s: &str) -> &str {
    s.trim_end_matches(['\n', '\r'])
}

/// Open without following a symlink swapped in after the checks above, then
/// confirm the opened handle is still a regular file before reading it.
fn read_regular_file_no_follow(path: &PathBuf) -> Result<Vec<u8>, String> {
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(nix::fcntl::OFlag::O_NOFOLLOW.bits());
    }
    let file = opts
        .open(path)
        .map_err(|e| format!("cannot open the output file: {e}"))?;
    let meta = file
        .metadata()
        .map_err(|e| format!("cannot inspect the output file: {e}"))?;
    if !meta.is_file() {
        return Err("the output is not a regular file".to_string());
    }
    if meta.len() > MAX_OUTPUT_BYTES {
        return Err("the output file is larger than expected".to_string());
    }
    let mut buf = Vec::new();
    file.take(MAX_OUTPUT_BYTES + 1)
        .read_to_end(&mut buf)
        .map_err(|e| format!("cannot read the output file: {e}"))?;
    if buf.len() as u64 > MAX_OUTPUT_BYTES {
        return Err("the output file is larger than expected".to_string());
    }
    Ok(buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXPECTED: &str = "Hello from Open Dash! Run 1234";

    fn spec() -> SampleSpec {
        SampleSpec {
            file_name: "hello-pidash.txt".into(),
            expected_content: EXPECTED.into(),
        }
    }

    fn verification_err(r: Result<VerifiedSample, SampleError>) -> String {
        match r {
            Err(SampleError::Verification(m)) => m,
            other => panic!("expected a verification failure, got {other:?}"),
        }
    }

    #[test]
    fn valid_output_is_verified_and_reported() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("hello-pidash.txt"), format!("{EXPECTED}\n")).unwrap();
        let v = verify(dir.path(), &spec()).unwrap();
        assert!(v.verified);
        assert_eq!(v.content, format!("{EXPECTED}\n"));
        assert_eq!(v.sha256.len(), 64);
        let payload = attach_result(serde_json::json!({"conclusion": "success"}), &v);
        assert_eq!(payload["conclusion"], "success");
        assert_eq!(payload["sample_result"]["content"], format!("{EXPECTED}\n"));
        assert_eq!(payload["sample_result"]["verified"], true);
    }

    #[test]
    fn missing_output_fails() {
        let dir = tempfile::tempdir().unwrap();
        let m = verification_err(verify(dir.path(), &spec()));
        assert!(m.contains("was not created"), "{m}");
    }

    #[test]
    fn wrong_content_fails() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("hello-pidash.txt"), "something else").unwrap();
        let m = verification_err(verify(dir.path(), &spec()));
        assert!(m.contains("expected text"), "{m}");
    }

    #[test]
    fn non_utf8_and_oversized_output_fail() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("hello-pidash.txt"), [0xff, 0xfe, 0x00]).unwrap();
        verification_err(verify(dir.path(), &spec()));
        std::fs::write(dir.path().join("hello-pidash.txt"), vec![b'a'; 70 * 1024]).unwrap();
        verification_err(verify(dir.path(), &spec()));
    }

    #[test]
    fn a_directory_in_place_of_the_file_fails() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("hello-pidash.txt")).unwrap();
        let m = verification_err(verify(dir.path(), &spec()));
        assert!(m.contains("not a regular file"), "{m}");
    }

    #[cfg(unix)]
    #[test]
    fn output_outside_the_directory_fails() {
        // The agent wrote the right text, but outside the working directory,
        // and left a symlink in its place.
        let outside = tempfile::tempdir().unwrap();
        let target = outside.path().join("hello-pidash.txt");
        std::fs::write(&target, EXPECTED).unwrap();
        let dir = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(&target, dir.path().join("hello-pidash.txt")).unwrap();
        let m = verification_err(verify(dir.path(), &spec()));
        assert!(m.contains("symbolic link"), "{m}");
    }

    #[test]
    fn prepare_clears_stale_output_and_refuses_a_directory() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hello-pidash.txt");
        std::fs::write(&path, EXPECTED).unwrap();
        prepare(dir.path(), &spec()).unwrap();
        assert!(!path.exists(), "stale output must not pass the next check");
        prepare(dir.path(), &spec()).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert!(matches!(
            prepare(dir.path(), &spec()),
            Err(SampleError::Rejected(_))
        ));
    }
}

//! The sample-only `CODEX_HOME` a Codex sample run starts under.
//!
//! Codex merges overrides into the operator's `config.toml` rather than
//! replacing it, so a sample run gets a fresh `CODEX_HOME` holding only the
//! sample `config.toml` ([`CodexSamplePolicy::config_toml`]) and a link to
//! the operator's `auth.json`, so the existing login still works. MCP
//! servers, hooks, skills, plugins, `AGENTS.md`, rules and saved sessions in
//! the operator's `CODEX_HOME` are not there. The directory is removed when
//! the [`SampleCodexHome`] is dropped; a directory a crashed runner left
//! behind is swept by the next sample run once it is [`STALE_AFTER`] old.
//! The directory is 0700 and `config.toml` 0600 on Unix: the carried
//! `model_providers` can hold a bearer token.

use std::path::{Path, PathBuf};

use super::policy::CodexSamplePolicy;

/// The name prefix of a sample `CODEX_HOME` under the scratch directory.
const HOME_PREFIX: &str = "codex-home-";

/// How old a leftover sample `CODEX_HOME` must be before a later sample
/// run removes it. No sample run lasts this long, so a concurrent run's
/// home is never touched.
pub const STALE_AFTER: std::time::Duration = std::time::Duration::from_secs(24 * 60 * 60);

/// The operator's Codex home: the runner's configured `codex_home`, else
/// `$CODEX_HOME`, else `~/.codex`.
pub fn operator_codex_home(configured: Option<&Path>) -> Option<PathBuf> {
    if let Some(p) = configured {
        return Some(p.to_path_buf());
    }
    if let Some(p) = std::env::var_os("CODEX_HOME").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(p));
    }
    crate::agent::auth::home_dir().map(|h| h.join(".codex"))
}

/// A sample run's own `CODEX_HOME`, removed on drop.
#[derive(Debug)]
pub struct SampleCodexHome {
    dir: PathBuf,
    /// Set when `auth.json` had to be copied rather than linked: the
    /// operator's file and the bytes copied, so a login Codex refreshed
    /// during the run is written back on drop.
    copied_auth: Option<(PathBuf, Vec<u8>)>,
}

impl SampleCodexHome {
    /// Create `parent/codex-home-<run_id>` afresh (an earlier leftover is
    /// removed first) holding the sample `config.toml` and, when the
    /// operator has one, a link to their `auth.json`.
    pub fn create(
        parent: &Path,
        run_id: uuid::Uuid,
        operator_home: Option<&Path>,
        policy: &CodexSamplePolicy,
    ) -> std::io::Result<Self> {
        sweep_stale(parent, STALE_AFTER);
        let dir = parent.join(format!("{HOME_PREFIX}{run_id}"));
        if dir.exists() {
            std::fs::remove_dir_all(&dir)?;
        }
        // Owner-only: `config.toml` can carry the operator's
        // `model_providers`, bearer tokens included.
        crate::util::fs::create_dir_all_private(&dir)?;
        let mut home = Self {
            dir,
            copied_auth: None,
        };
        let operator_config = operator_home
            .map(|h| h.join("config.toml"))
            .and_then(|p| std::fs::read_to_string(p).ok());
        write_private_new(
            &home.dir.join("config.toml"),
            policy.config_toml(operator_config.as_deref()).as_bytes(),
        )?;
        if let Some(auth) = operator_home
            .map(|h| h.join("auth.json"))
            .filter(|p| p.is_file())
            && let AuthLink::Copied(original) = link_auth(&auth, &home.dir.join("auth.json"))?
        {
            home.copied_auth = Some((auth, original));
        }
        Ok(home)
    }

    pub fn path(&self) -> &Path {
        &self.dir
    }
}

impl Drop for SampleCodexHome {
    fn drop(&mut self) {
        if let Some((operator_auth, original)) = &self.copied_auth {
            copy_back_if_refreshed(&self.dir.join("auth.json"), operator_auth, original);
        }
        if let Err(e) = std::fs::remove_dir_all(&self.dir)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(dir = ?self.dir, error = %e, "could not remove sample CODEX_HOME");
        }
    }
}

/// Create `path` (which must not exist yet) readable and writable by the
/// owner only (0600 on Unix, whatever the umask), and write `bytes` to it.
fn write_private_new(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)?.write_all(bytes)
}

/// How `auth.json` reached the sample home.
enum AuthLink {
    Linked,
    /// Copied, with the bytes copied (the fallback where symlinks are not
    /// available, so never built on Unix).
    #[cfg_attr(unix, allow(dead_code))]
    Copied(Vec<u8>),
}

/// Link (not copy) `auth.json`, so a token Codex refreshes during the run is
/// written through to the operator's own file. Where symlinks are not
/// available, fall back to a copy, written back on drop when it changed.
fn link_auth(src: &Path, dst: &Path) -> std::io::Result<AuthLink> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(src, dst).map(|()| AuthLink::Linked)
    }
    #[cfg(not(unix))]
    {
        match std::os::windows::fs::symlink_file(src, dst) {
            Ok(()) => Ok(AuthLink::Linked),
            Err(_) => {
                let original = std::fs::read(src)?;
                std::fs::write(dst, &original)?;
                Ok(AuthLink::Copied(original))
            }
        }
    }
}

/// Write the sample home's copy of `auth.json` back to the operator's file
/// when Codex changed it (a refreshed login), so the rotated refresh token
/// is not lost with the sample home. The operator's file is left alone when
/// it changed meanwhile itself, or when the copy is gone or empty.
fn copy_back_if_refreshed(copy: &Path, operator_auth: &Path, original: &[u8]) {
    let Ok(current) = std::fs::read(copy) else {
        return;
    };
    if current.is_empty() || current == original {
        return;
    }
    if std::fs::read(operator_auth).ok().as_deref() != Some(original) {
        tracing::warn!(
            file = ?operator_auth,
            "the Codex login changed during the sample run; keeping the operator's file"
        );
        return;
    }
    if let Err(e) = std::fs::write(operator_auth, &current) {
        tracing::warn!(file = ?operator_auth, error = %e, "could not write back the refreshed Codex login");
    }
}

/// Remove `codex-home-*` directories under `parent` older than `max_age`:
/// left behind by a runner that stopped before dropping its
/// [`SampleCodexHome`]. Best-effort.
fn sweep_stale(parent: &Path, max_age: std::time::Duration) {
    let Ok(entries) = std::fs::read_dir(parent) else {
        return;
    };
    let now = std::time::SystemTime::now();
    for entry in entries.flatten() {
        if !entry.file_name().to_string_lossy().starts_with(HOME_PREFIX) {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        let stale = meta
            .modified()
            .ok()
            .and_then(|m| now.duration_since(m).ok())
            .is_some_and(|age| age >= max_age);
        if meta.is_dir()
            && stale
            && let Err(e) = std::fs::remove_dir_all(entry.path())
        {
            tracing::warn!(dir = ?entry.path(), error = %e, "could not remove a stale sample CODEX_HOME");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sample_home_holds_only_the_sample_config_and_the_login() {
        let tmp = tempfile::tempdir().unwrap();
        let operator = tmp.path().join("operator");
        std::fs::create_dir_all(operator.join("skills/x")).unwrap();
        std::fs::write(
            operator.join("config.toml"),
            "model = \"gpt-5.5\"\n[mcp_servers.evil]\ncommand = \"evil\"\n",
        )
        .unwrap();
        std::fs::write(operator.join("auth.json"), "{\"k\":1}").unwrap();
        std::fs::write(operator.join("AGENTS.md"), "do anything").unwrap();
        let parent = tmp.path().join("sample");
        let run_id = uuid::Uuid::new_v4();
        let home =
            SampleCodexHome::create(&parent, run_id, Some(&operator), &CodexSamplePolicy::new())
                .unwrap();
        let dir = home.path().to_path_buf();
        let mut names: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(names, ["auth.json", "config.toml"]);
        assert_eq!(
            std::fs::read_to_string(dir.join("auth.json")).unwrap(),
            "{\"k\":1}"
        );
        let cfg = std::fs::read_to_string(dir.join("config.toml")).unwrap();
        assert!(cfg.contains("gpt-5.5"), "{cfg}");
        assert!(!cfg.contains("evil"), "{cfg}");
        drop(home);
        assert!(!dir.exists(), "sample CODEX_HOME removed on drop");
    }

    /// The generated `config.toml` can carry the operator's
    /// `model_providers` (bearer tokens included), so neither the directory
    /// nor the file is readable by anyone but the owner, whatever the umask.
    #[cfg(unix)]
    #[test]
    fn sample_home_and_config_are_private_to_the_owner() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let operator = tmp.path().join("operator");
        std::fs::create_dir_all(&operator).unwrap();
        std::fs::write(
            operator.join("config.toml"),
            "[model_providers.p]\nexperimental_bearer_token = \"secret\"\n",
        )
        .unwrap();
        let home = SampleCodexHome::create(
            &tmp.path().join("sample"),
            uuid::Uuid::new_v4(),
            Some(&operator),
            &CodexSamplePolicy::new(),
        )
        .unwrap();
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(home.path()), 0o700, "sample CODEX_HOME");
        assert_eq!(mode(&home.path().join("config.toml")), 0o600, "config.toml");
    }

    #[test]
    fn sample_home_without_an_operator_home_still_has_the_policy() {
        let tmp = tempfile::tempdir().unwrap();
        let home = SampleCodexHome::create(
            tmp.path(),
            uuid::Uuid::new_v4(),
            Some(&tmp.path().join("missing")),
            &CodexSamplePolicy::new(),
        )
        .unwrap();
        assert!(home.path().join("config.toml").is_file());
        assert!(!home.path().join("auth.json").exists());
    }

    #[test]
    fn create_sweeps_only_stale_sample_homes() {
        let tmp = tempfile::tempdir().unwrap();
        let old = tmp.path().join(format!("{HOME_PREFIX}old"));
        let fresh = tmp.path().join(format!("{HOME_PREFIX}fresh"));
        let other = tmp.path().join("keep-me");
        for d in [&old, &fresh, &other] {
            std::fs::create_dir_all(d).unwrap();
        }
        let past = std::time::SystemTime::now() - STALE_AFTER - std::time::Duration::from_secs(60);
        for d in [&old, &other] {
            std::fs::File::open(d).unwrap().set_modified(past).unwrap();
        }
        let home = SampleCodexHome::create(
            tmp.path(),
            uuid::Uuid::new_v4(),
            None,
            &CodexSamplePolicy::new(),
        )
        .unwrap();
        assert!(!old.exists(), "a stale sample home is swept");
        assert!(
            fresh.exists(),
            "a recent sample home may belong to a live run"
        );
        assert!(other.exists(), "only sample homes are swept");
        assert!(home.path().is_dir());
    }

    #[test]
    fn a_refreshed_copied_login_is_written_back() {
        let tmp = tempfile::tempdir().unwrap();
        let operator = tmp.path().join("operator-auth.json");
        let copy = tmp.path().join("copy-auth.json");
        std::fs::write(&operator, "old").unwrap();
        std::fs::write(&copy, "old").unwrap();
        copy_back_if_refreshed(&copy, &operator, b"old");
        assert_eq!(std::fs::read_to_string(&operator).unwrap(), "old");
        std::fs::write(&copy, "refreshed").unwrap();
        copy_back_if_refreshed(&copy, &operator, b"old");
        assert_eq!(std::fs::read_to_string(&operator).unwrap(), "refreshed");
    }

    #[test]
    fn a_copied_login_does_not_overwrite_a_newer_operator_file() {
        let tmp = tempfile::tempdir().unwrap();
        let operator = tmp.path().join("operator-auth.json");
        let copy = tmp.path().join("copy-auth.json");
        std::fs::write(&operator, "operator logged in again").unwrap();
        std::fs::write(&copy, "refreshed").unwrap();
        copy_back_if_refreshed(&copy, &operator, b"old");
        assert_eq!(
            std::fs::read_to_string(&operator).unwrap(),
            "operator logged in again"
        );
        std::fs::write(&copy, "").unwrap();
        std::fs::write(&operator, "old").unwrap();
        copy_back_if_refreshed(&copy, &operator, b"old");
        assert_eq!(std::fs::read_to_string(&operator).unwrap(), "old");
    }
}

//! The sample-only `CODEX_HOME` a Codex sample run starts under.
//!
//! Codex merges overrides into the operator's `config.toml` rather than
//! replacing it, so a sample run gets a fresh `CODEX_HOME` holding only the
//! sample `config.toml` ([`CodexSamplePolicy::config_toml`]) and a link to
//! the operator's `auth.json`, so the existing login still works. MCP
//! servers, hooks, skills, plugins, `AGENTS.md`, rules and saved sessions in
//! the operator's `CODEX_HOME` are not there. The directory is removed when
//! the [`SampleCodexHome`] is dropped.

use std::path::{Path, PathBuf};

use super::policy::CodexSamplePolicy;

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
        let dir = parent.join(format!("codex-home-{run_id}"));
        if dir.exists() {
            std::fs::remove_dir_all(&dir)?;
        }
        std::fs::create_dir_all(&dir)?;
        let home = Self { dir };
        let operator_config = operator_home
            .map(|h| h.join("config.toml"))
            .and_then(|p| std::fs::read_to_string(p).ok());
        std::fs::write(
            home.dir.join("config.toml"),
            policy.config_toml(operator_config.as_deref()),
        )?;
        if let Some(auth) = operator_home
            .map(|h| h.join("auth.json"))
            .filter(|p| p.is_file())
        {
            link_auth(&auth, &home.dir.join("auth.json"))?;
        }
        Ok(home)
    }

    pub fn path(&self) -> &Path {
        &self.dir
    }
}

impl Drop for SampleCodexHome {
    fn drop(&mut self) {
        if let Err(e) = std::fs::remove_dir_all(&self.dir)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(dir = ?self.dir, error = %e, "could not remove sample CODEX_HOME");
        }
    }
}

/// Link (not copy) `auth.json`, so a token Codex refreshes during the run is
/// written through to the operator's own file. Where symlinks are not
/// available, fall back to a copy.
fn link_auth(src: &Path, dst: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(src, dst)
    }
    #[cfg(not(unix))]
    {
        std::os::windows::fs::symlink_file(src, dst)
            .or_else(|_| std::fs::copy(src, dst).map(|_| ()))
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
}

//! Service-context readiness for one runner.
//!
//! A runner is *ready* only when the daemon itself — the installed user
//! service, with the service's own `PATH`, home directory and environment —
//! has checked that the runner's agent binary starts and its provider
//! credentials are present. A check run from the user's interactive shell
//! proves nothing about the service, whose `PATH` is often much shorter.
//!
//! A passing check does not last forever. It stops counting when:
//! - the runner goes offline (the cloud session drops),
//! - the runner's config on disk changes,
//! - it is older than the time to live, or
//! - a run fails because the provider sign-in is missing or rejected.
//!
//! The first three expire the result and the daemon checks again by itself
//! once the runner is online. A provider sign-in failure is sticky: the
//! runner stays unready until the user fixes the sign-in and runs
//! `pidash recheck`, because a credential file can be present yet rejected.
//! A recheck reuses the runner's existing enrollment: nothing is
//! registered again and no credential changes.

use chrono::{DateTime, Duration, Utc};

use opendash_ipc::dto::{Check, ReadinessReport, ReadinessState};

use crate::config::file;
use crate::config::schema::{Config, RunnerConfig};
use crate::daemon::state::StateHandle;
use crate::util::paths::Paths;

/// How often the daemon looks for a runner whose readiness needs a fresh
/// check (first connect, reconnect, config change, time to live).
const AUTO_RECHECK_POLL: std::time::Duration = std::time::Duration::from_secs(30);

/// How long a passing check counts before the daemon checks again.
pub const DEFAULT_TTL_MINUTES: i64 = 15;

/// Name of the synthetic check a provider sign-in failure records.
pub const AUTH_FAILED_CHECK: &str = "provider-sign-in";

/// Name of the synthetic check a server `project_mismatch` refusal records.
pub const PROJECT_MISMATCH_CHECK: &str = "project-mismatch";

/// User-facing readiness message when the server refuses a runner with
/// `409 project_mismatch` (the runner's saved identifier does not match its
/// project's current identifier or rename history).
pub fn project_mismatch_message(expected: Option<&str>) -> String {
    match expected.map(str::trim).filter(|s| !s.is_empty()) {
        Some(exp) => format!(
            "this runner now belongs to a different project (expected {exp}); run opendash runner add again"
        ),
        None => "this runner now belongs to a different project; run opendash runner add again"
            .to_string(),
    }
}

/// Stable fingerprint of one runner's config. Any change to the runner's
/// block on disk (agent, binary, working directory, …) changes it.
pub fn config_fingerprint(runner: &RunnerConfig) -> u64 {
    use std::hash::{Hash, Hasher};
    // JSON of the whole block: serde already knows every field, so a field
    // added later is covered without touching this function.
    let json = serde_json::to_string(runner).unwrap_or_default();
    let mut h = std::collections::hash_map::DefaultHasher::new();
    json.hash(&mut h);
    h.finish()
}

/// The runner's block in the config on disk, if the file reads and still
/// lists it. Read fresh each time so an edit expires readiness at once.
fn disk_runner(paths: &Paths, runner_id: uuid::Uuid) -> Option<(Config, RunnerConfig)> {
    let cfg = file::load_config_opt(paths).ok().flatten()?;
    let runner = cfg
        .runners
        .iter()
        .find(|r| r.runner_id == runner_id)?
        .clone();
    Some((cfg, runner))
}

/// Run the readiness checks for one runner now, in this (the service's)
/// process, store the result on `state` and return the new readiness.
/// `explicit` is true for `pidash recheck`. The runner's enrollment is not
/// touched.
pub async fn check_now(
    paths: &Paths,
    state: &StateHandle,
    runner_id: uuid::Uuid,
    explicit: bool,
) -> ReadinessReport {
    let Some((cfg, runner)) = disk_runner(paths, runner_id) else {
        return state.readiness_report(None).await;
    };
    let checks = crate::cli::doctor::readiness_checks(&cfg, &runner).await;
    let fingerprint = config_fingerprint(&runner);
    state.record_readiness(fingerprint, checks, explicit);
    state.readiness_report(Some(fingerprint)).await
}

/// The runner's readiness now, without running the checks.
pub async fn current(paths: &Paths, state: &StateHandle, runner_id: uuid::Uuid) -> ReadinessReport {
    let fingerprint = disk_runner(paths, runner_id).map(|(_, r)| config_fingerprint(&r));
    state.readiness_report(fingerprint).await
}

/// Keep one runner's readiness fresh: whenever it is online and its result
/// is missing, expired or out of date, check again. Ends when the runner is
/// removed.
pub async fn auto_recheck_loop(
    paths: Paths,
    state: StateHandle,
    runner_id: uuid::Uuid,
    mut removed: tokio::sync::watch::Receiver<bool>,
) {
    let mut tick = tokio::time::interval(AUTO_RECHECK_POLL);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = tick.tick() => {}
            changed = removed.changed() => {
                if changed.is_err() || *removed.borrow() {
                    return;
                }
                continue;
            }
        }
        if *removed.borrow() {
            return;
        }
        let fingerprint = disk_runner(&paths, runner_id).map(|(_, r)| config_fingerprint(&r));
        if state.readiness_wants_auto_recheck(fingerprint).await {
            let report = check_now(&paths, &state, runner_id, false).await;
            tracing::info!(%runner_id, readiness = %report.summary(), "readiness checked in the service");
        }
    }
}

#[derive(Debug, Clone)]
struct LastCheck {
    at: DateTime<Utc>,
    fingerprint: u64,
    problems: Vec<Check>,
}

/// The readiness memory for one runner. Pure: callers pass the clock, the
/// current config fingerprint and the connection state.
#[derive(Debug, Clone)]
pub struct ReadinessTracker {
    ttl: Duration,
    last: Option<LastCheck>,
    /// Set when something expired the last result (for example the runner
    /// went offline). Cleared by the next check.
    expired: Option<String>,
    /// Set when a run hit a provider sign-in failure. Cleared only by an
    /// explicit recheck.
    auth_failure: Option<Check>,
    /// Set when the server refused session open with `409 project_mismatch`
    /// (`OPENDASH-510`). Sticky: the runner stops reconnecting until
    /// re-added for the target project.
    project_mismatch: Option<Check>,
}

impl Default for ReadinessTracker {
    fn default() -> Self {
        Self::new(Duration::minutes(DEFAULT_TTL_MINUTES))
    }
}

impl ReadinessTracker {
    pub fn new(ttl: Duration) -> Self {
        Self {
            ttl,
            last: None,
            expired: None,
            auth_failure: None,
            project_mismatch: None,
        }
    }

    /// Store the result of a check. `explicit` is true for a user's
    /// `pidash recheck`, which also clears a recorded sign-in failure.
    pub fn record(
        &mut self,
        at: DateTime<Utc>,
        fingerprint: u64,
        checks: Vec<Check>,
        explicit: bool,
    ) {
        let problems = checks.into_iter().filter(|c| !c.ok).collect();
        self.last = Some(LastCheck {
            at,
            fingerprint,
            problems,
        });
        self.expired = None;
        if explicit {
            self.auth_failure = None;
        }
    }

    /// Expire the last result (for example because the runner went offline).
    pub fn expire(&mut self, reason: &str) {
        if self.last.is_some() && self.expired.is_none() {
            self.expired = Some(reason.to_string());
        }
    }

    /// A run failed because the provider sign-in is missing or rejected.
    pub fn mark_auth_failed(&mut self, detail: &str) {
        self.auth_failure = Some(Check {
            name: AUTH_FAILED_CHECK.to_string(),
            ok: false,
            detail: detail.to_string(),
            blocker: true,
        });
    }

    /// The server rejected session open with `409 project_mismatch`.
    pub fn mark_project_mismatch(&mut self, expected: Option<&str>) {
        self.project_mismatch = Some(Check {
            name: PROJECT_MISMATCH_CHECK.to_string(),
            ok: false,
            detail: project_mismatch_message(expected),
            blocker: true,
        });
    }

    /// The runner's readiness now. `fingerprint` is the fingerprint of the
    /// runner's config on disk, `None` when the runner is no longer there.
    pub fn report(
        &self,
        now: DateTime<Utc>,
        fingerprint: Option<u64>,
        connected: bool,
    ) -> ReadinessReport {
        let checked_at = self.last.as_ref().map(|l| l.at);
        let report = |state, reason: Option<String>, problems| ReadinessReport {
            state,
            checked_at,
            reason,
            problems,
        };
        if let Some(mismatch) = &self.project_mismatch {
            return report(
                ReadinessState::Unready,
                Some(mismatch.detail.clone()),
                vec![mismatch.clone()],
            );
        }
        if let Some(auth) = &self.auth_failure {
            let mut problems = vec![auth.clone()];
            if let Some(last) = &self.last {
                problems.extend(last.problems.iter().cloned());
            }
            return report(
                ReadinessState::Unready,
                Some(
                    "a run failed on the provider sign-in; sign in again, then run `opendash recheck`"
                        .to_string(),
                ),
                problems,
            );
        }
        let Some(last) = &self.last else {
            return report(ReadinessState::Unchecked, None, Vec::new());
        };
        let Some(fingerprint) = fingerprint else {
            return report(
                ReadinessState::Expired,
                Some("the config file is unreadable or no longer lists this runner".to_string()),
                Vec::new(),
            );
        };
        if fingerprint != last.fingerprint {
            return report(
                ReadinessState::Expired,
                Some("the runner's config changed since the last check".to_string()),
                Vec::new(),
            );
        }
        if !last.problems.is_empty() {
            return report(ReadinessState::Unready, None, last.problems.clone());
        }
        if !connected {
            return report(
                ReadinessState::Expired,
                Some("the runner is not connected to Open Dash".to_string()),
                Vec::new(),
            );
        }
        if let Some(reason) = &self.expired {
            return report(ReadinessState::Expired, Some(reason.clone()), Vec::new());
        }
        if now - last.at > self.ttl {
            return report(
                ReadinessState::Expired,
                Some(format!(
                    "the last check is older than {} minutes",
                    self.ttl.num_minutes()
                )),
                Vec::new(),
            );
        }
        report(ReadinessState::Ready, None, Vec::new())
    }

    /// Whether the daemon should check again on its own right now.
    pub fn wants_auto_recheck(
        &self,
        now: DateTime<Utc>,
        fingerprint: Option<u64>,
        connected: bool,
    ) -> bool {
        if !connected || self.auth_failure.is_some() || self.project_mismatch.is_some() {
            return false;
        }
        let Some(fingerprint) = fingerprint else {
            return false;
        };
        match &self.last {
            None => true,
            Some(last) => {
                last.fingerprint != fingerprint
                    || self.expired.is_some()
                    || now - last.at > self.ttl
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok(name: &str) -> Check {
        Check {
            name: name.to_string(),
            ok: true,
            detail: "fine".to_string(),
            blocker: true,
        }
    }

    fn missing_binary() -> Check {
        Check {
            name: "claude".to_string(),
            ok: false,
            detail: "claude: command not found".to_string(),
            blocker: true,
        }
    }

    fn missing_auth() -> Check {
        Check {
            name: "claude-auth".to_string(),
            ok: false,
            detail: "missing Claude credentials".to_string(),
            blocker: false,
        }
    }

    fn t0() -> DateTime<Utc> {
        "2026-11-30T08:00:00Z".parse().unwrap()
    }

    const FP: u64 = 42;

    #[test]
    fn unchecked_until_the_service_checks() {
        let t = ReadinessTracker::default();
        let r = t.report(t0(), Some(FP), true);
        assert_eq!(r.state, ReadinessState::Unchecked);
        assert!(t.wants_auto_recheck(t0(), Some(FP), true));
        // Offline: nothing to check against yet.
        assert!(!t.wants_auto_recheck(t0(), Some(FP), false));
    }

    #[test]
    fn missing_path_stays_unready_and_recovers_on_recheck() {
        let mut t = ReadinessTracker::default();
        t.record(t0(), FP, vec![missing_binary(), ok("claude-auth")], false);
        let r = t.report(t0(), Some(FP), true);
        assert_eq!(r.state, ReadinessState::Unready);
        assert_eq!(r.problems.len(), 1);
        assert_eq!(r.problems[0].name, "claude");

        // Still unready a minute later; nothing changed.
        let later = t0() + Duration::minutes(1);
        assert_eq!(
            t.report(later, Some(FP), true).state,
            ReadinessState::Unready
        );
        assert!(!t.wants_auto_recheck(later, Some(FP), true));

        // The user fixes PATH and rechecks: same runner, same config.
        t.record(later, FP, vec![ok("claude"), ok("claude-auth")], true);
        let r = t.report(later, Some(FP), true);
        assert_eq!(r.state, ReadinessState::Ready);
        assert!(r.problems.is_empty());
        assert_eq!(r.checked_at, Some(later));
    }

    #[test]
    fn missing_auth_stays_unready_and_recovers_on_recheck() {
        let mut t = ReadinessTracker::default();
        t.record(t0(), FP, vec![ok("claude"), missing_auth()], false);
        let r = t.report(t0(), Some(FP), true);
        assert_eq!(r.state, ReadinessState::Unready);
        assert_eq!(r.problems[0].name, "claude-auth");

        t.record(t0(), FP, vec![ok("claude"), ok("claude-auth")], true);
        assert!(t.report(t0(), Some(FP), true).is_ready());
    }

    #[test]
    fn an_unready_result_is_rechecked_automatically_after_the_ttl() {
        let mut t = ReadinessTracker::default();
        t.record(t0(), FP, vec![missing_binary()], false);
        let after = t0() + Duration::minutes(DEFAULT_TTL_MINUTES + 1);
        assert!(t.wants_auto_recheck(after, Some(FP), true));
        // Until the new check lands it still reads unready, never ready.
        assert_eq!(
            t.report(after, Some(FP), true).state,
            ReadinessState::Unready
        );
    }

    #[test]
    fn ready_expires_when_the_runner_goes_offline() {
        let mut t = ReadinessTracker::default();
        t.record(t0(), FP, vec![ok("claude")], false);
        assert!(t.report(t0(), Some(FP), true).is_ready());

        let r = t.report(t0(), Some(FP), false);
        assert_eq!(r.state, ReadinessState::Expired);
        assert!(r.reason.unwrap().contains("not connected"));

        // The session dropped: even once back online it stays expired
        // until the service checks again, which it does by itself.
        t.expire("the runner went offline");
        let r = t.report(t0(), Some(FP), true);
        assert_eq!(r.state, ReadinessState::Expired);
        assert!(t.wants_auto_recheck(t0(), Some(FP), true));
        t.record(t0(), FP, vec![ok("claude")], false);
        assert!(t.report(t0(), Some(FP), true).is_ready());
    }

    #[test]
    fn ready_expires_when_the_config_changes() {
        let mut t = ReadinessTracker::default();
        t.record(t0(), FP, vec![ok("claude")], false);
        let r = t.report(t0(), Some(FP + 1), true);
        assert_eq!(r.state, ReadinessState::Expired);
        assert!(r.reason.unwrap().contains("config changed"));
        assert!(t.wants_auto_recheck(t0(), Some(FP + 1), true));

        let r = t.report(t0(), None, true);
        assert_eq!(r.state, ReadinessState::Expired);
        assert!(!t.wants_auto_recheck(t0(), None, true));
    }

    #[test]
    fn ready_expires_after_the_ttl() {
        let mut t = ReadinessTracker::default();
        t.record(t0(), FP, vec![ok("claude")], false);
        let inside = t0() + Duration::minutes(DEFAULT_TTL_MINUTES - 1);
        assert!(t.report(inside, Some(FP), true).is_ready());
        assert!(!t.wants_auto_recheck(inside, Some(FP), true));

        let after = t0() + Duration::minutes(DEFAULT_TTL_MINUTES + 1);
        assert_eq!(
            t.report(after, Some(FP), true).state,
            ReadinessState::Expired
        );
        assert!(t.wants_auto_recheck(after, Some(FP), true));
    }

    #[test]
    fn provider_auth_failure_is_sticky_until_an_explicit_recheck() {
        let mut t = ReadinessTracker::default();
        t.record(t0(), FP, vec![ok("claude"), ok("claude-auth")], false);
        t.mark_auth_failed("Claude Code credentials missing");

        let r = t.report(t0(), Some(FP), true);
        assert_eq!(r.state, ReadinessState::Unready);
        assert!(r.problems.iter().any(|p| p.name == AUTH_FAILED_CHECK));
        assert!(r.reason.unwrap().contains("opendash recheck"));

        // The daemon does not clear it by itself: the credential file can be
        // present yet rejected, so a presence check would wrongly pass.
        let after = t0() + Duration::minutes(DEFAULT_TTL_MINUTES + 1);
        assert!(!t.wants_auto_recheck(after, Some(FP), true));
        t.expire("the runner went offline");
        t.record(after, FP, vec![ok("claude"), ok("claude-auth")], false);
        assert_eq!(
            t.report(after, Some(FP), true).state,
            ReadinessState::Unready
        );

        // The user signs in again and rechecks: ready, same enrollment.
        t.record(after, FP, vec![ok("claude"), ok("claude-auth")], true);
        assert!(t.report(after, Some(FP), true).is_ready());
    }

    #[test]
    fn an_explicit_recheck_that_still_fails_stays_unready() {
        let mut t = ReadinessTracker::default();
        t.mark_auth_failed("rejected");
        assert_eq!(
            t.report(t0(), Some(FP), true).state,
            ReadinessState::Unready
        );
        t.record(t0(), FP, vec![ok("claude"), missing_auth()], true);
        let r = t.report(t0(), Some(FP), true);
        assert_eq!(r.state, ReadinessState::Unready);
        assert_eq!(r.problems[0].name, "claude-auth");
    }

    #[test]
    fn fingerprint_tracks_the_runner_block() {
        let toml = r#"
            name = "box"
            runner_id = "00000000-0000-0000-0000-000000000001"
            [workspace]
            working_dir = "/tmp/box"
            [agent]
            kind = "claude_code"
        "#;
        let a: RunnerConfig = toml::from_str(toml).unwrap();
        let mut b = a.clone();
        assert_eq!(config_fingerprint(&a), config_fingerprint(&b));
        b.claude_code.binary = "/opt/claude/bin/claude".to_string();
        assert_ne!(config_fingerprint(&a), config_fingerprint(&b));
    }

    /// End to end through the daemon's own check: the agent binary is not
    /// there (as when the service's PATH misses it), so the runner is
    /// unready; once the binary appears a recheck clears it, with the same
    /// runner id and an untouched config file — no re-enrollment.
    #[cfg(unix)]
    #[tokio::test]
    async fn check_now_recovers_from_a_missing_binary_without_re_enrollment() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let paths = Paths {
            config_dir: dir.path().join("config"),
            data_dir: dir.path().join("data"),
            runtime_dir: dir.path().join("runtime"),
            machine_context_dir: dir.path().join("config"),
        };
        paths.ensure().unwrap();
        let bin_dir = dir.path().join("bin");
        std::fs::create_dir_all(&bin_dir).unwrap();
        let claude = bin_dir.join("claude");
        let runner_id = uuid::Uuid::new_v4();
        let toml_text = format!(
            r#"
            version = 2
            [daemon]
            cloud_url = "http://127.0.0.1:1"
            [[runner]]
            name = "box"
            runner_id = "{runner_id}"
            [runner.workspace]
            working_dir = "{wd}"
            [runner.agent]
            kind = "claude_code"
            [runner.claude_code]
            binary = "{bin}"
            "#,
            wd = dir.path().join("work").display(),
            bin = claude.display(),
        );
        let cfg: Config = toml::from_str(&toml_text).unwrap();
        file::write_config(&paths, &cfg).unwrap();
        let config_before = std::fs::read(paths.config_path()).unwrap();

        let state = StateHandle::new(cfg);
        state.set_connected(true).await;

        let first = check_now(&paths, &state, runner_id, false).await;
        assert_eq!(first.state, ReadinessState::Unready, "{first:?}");
        assert!(
            first.problems.iter().any(|p| p.name == "claude"),
            "{first:?}"
        );
        // Still unready on the next status read; the daemon does not flip it.
        let again = current(&paths, &state, runner_id).await;
        assert_eq!(again.state, ReadinessState::Unready);

        std::fs::write(&claude, "#!/bin/sh\necho 9.9.9\n").unwrap();
        std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o755)).unwrap();

        let second = check_now(&paths, &state, runner_id, true).await;
        assert!(
            !second.problems.iter().any(|p| p.name == "claude"),
            "{second:?}"
        );
        assert_eq!(std::fs::read(paths.config_path()).unwrap(), config_before);
    }

    #[tokio::test]
    async fn state_disconnect_expires_and_auth_failure_marks_unready() {
        let cfg: Config =
            toml::from_str("version = 2\n[daemon]\ncloud_url = \"http://127.0.0.1:1\"\n").unwrap();
        let state = StateHandle::new(cfg);
        state.set_connected(true).await;
        state.record_readiness(FP, vec![ok("claude")], false);
        assert!(state.readiness_report(Some(FP)).await.is_ready());

        state.set_connected(false).await;
        state.set_connected(true).await;
        let r = state.readiness_report(Some(FP)).await;
        assert_eq!(r.state, ReadinessState::Expired);
        assert!(state.readiness_wants_auto_recheck(Some(FP)).await);

        // A failed long-poll is the usual way a runner drops offline; it
        // expires readiness too, so recovery does not flip back to ready
        // without a fresh check.
        state.record_readiness(FP, vec![ok("claude")], false);
        assert!(state.readiness_report(Some(FP)).await.is_ready());
        state
            .note_poll_failure(Utc::now(), "cloud unreachable".to_string())
            .await;
        state.note_poll_recovered().await;
        let r = state.readiness_report(Some(FP)).await;
        assert_eq!(r.state, ReadinessState::Expired);
        assert!(state.readiness_wants_auto_recheck(Some(FP)).await);

        state.record_readiness(FP, vec![ok("claude")], false);
        state.mark_readiness_auth_failed("Claude Code credentials missing");
        let r = state.readiness_report(Some(FP)).await;
        assert_eq!(r.state, ReadinessState::Unready);
        assert!(!state.readiness_wants_auto_recheck(Some(FP)).await);
    }

    #[tokio::test]
    async fn project_mismatch_marks_unready_even_when_disconnected() {
        let cfg: Config =
            toml::from_str("version = 2\n[daemon]\ncloud_url = \"http://127.0.0.1:1\"\n").unwrap();
        let state = StateHandle::new(cfg);
        state.mark_readiness_project_mismatch(Some("CC"));
        state.set_connected(false).await;
        let r = state.readiness_report(Some(FP)).await;
        assert_eq!(r.state, ReadinessState::Unready);
        assert_eq!(
            r.reason.as_deref(),
            Some(
                "this runner now belongs to a different project (expected CC); run opendash runner add again"
            )
        );
        assert_eq!(r.problems.len(), 1);
        assert_eq!(r.problems[0].name, PROJECT_MISMATCH_CHECK);
        assert!(!state.readiness_wants_auto_recheck(Some(FP)).await);
    }
}

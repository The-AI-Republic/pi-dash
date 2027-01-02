// Copyright (c) 2023-present Pi Dash Software, Inc. and contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.

//! Draft pull requests at the end of an issue run (PDASHOSS01-436).
//!
//! Agents often open their pull request as a draft. Reviewers and merge
//! bots skip drafts, so a draft left behind by a finished run is never
//! reviewed or merged. `pidash run finish` therefore settles the run's
//! draft pull requests as part of closing the run:
//!
//! - The run finished its work (`--result done`) and the issue moves to a
//!   review, test or completed state: every open draft pull request of the
//!   run is marked ready for review (`gh pr ready`), after the server has
//!   accepted the finish.
//! - Any other finish (the run stopped incomplete, waits on a dependency or
//!   a person, or sends the issue back): the drafts stay drafts, and the
//!   finish comment says which pull requests stay drafts and why, so a
//!   person or a tool can see it on the issue. A finish without a comment
//!   (a timer tick where nothing changed) posts none: the reason is not
//!   repeated on every tick, and the drafts are named on stderr instead.
//! - While a run is active nothing here runs: only `run finish` calls it,
//!   so a pull request opened as a draft stays one until the run ends.
//!
//! The runner's `[runner.pull_requests] mark_ready_on_finish` setting (default on, per runner,
//! and a runner serves one project) turns all of this off; the daemon
//! hands it to the agent as [`PR_READY_ENV`].
//!
//! Which pull requests: the GitHub code reviews attached to the issue plus
//! the open pull request of the current branch, deduplicated, each asked
//! of `gh` for its live draft flag. Everything here is best effort: a
//! missing `gh`, a non-GitHub review or a failing call is reported on
//! stderr and never fails the finish.

use std::process::Command;

use serde_json::Value;

/// Environment variable carrying the runner's `mark_pr_ready_on_finish`
/// setting into the agent process: `0` turns marking ready off. Absent
/// (an older daemon, a manual `pidash run finish`) reads as on.
pub const PR_READY_ENV: &str = "OPENDASH_PR_READY_ON_FINISH";

/// Whether the setting in [`PR_READY_ENV`] allows marking pull requests
/// ready. Only an explicit "off" value disables it.
pub fn enabled_from_env(value: Option<&str>) -> bool {
    !matches!(
        value.map(|v| v.trim().to_ascii_lowercase()).as_deref(),
        Some("0" | "false" | "off" | "no")
    )
}

/// State groups an issue sits in once a run's work is ready for others.
const READY_GROUPS: &[&str] = &["review", "test", "completed"];

/// Whether a finish with this result into a state of this group should mark
/// the run's drafts ready. Only `done` into review, test or completed does:
/// `progressed`, `waiting_on_*` and `blocked` all mean the work is not
/// finished, and `done` into an earlier stage sends it back.
pub fn should_mark_ready(result_wire: &str, target_group: Option<&str>) -> bool {
    result_wire == "done" && target_group.is_some_and(|g| READY_GROUPS.contains(&g))
}

/// The group of the state named `to` in a states response (the paginated
/// envelope or a bare list), matched the way the finish endpoint matches
/// it: by name, ignoring case and surrounding space.
pub fn state_group<'a>(states: &'a Value, to: &str) -> Option<&'a str> {
    let list = states
        .get("results")
        .and_then(Value::as_array)
        .or_else(|| states.as_array())?;
    let needle = to.trim().to_lowercase();
    list.iter()
        .find(|s| {
            s.get("name")
                .and_then(Value::as_str)
                .is_some_and(|n| n.trim().to_lowercase() == needle)
        })
        .and_then(|s| s.get("group").and_then(Value::as_str))
}

/// GitHub pull request URLs attached to an issue (`code_reviews` in the
/// issue payload) that are not known to be closed or merged. The stored
/// draft flag may be stale, so it is not used to filter: [`GhPrs::view`]
/// asks for the live one.
pub fn attached_pr_urls(issue: &Value) -> Vec<String> {
    let Some(reviews) = issue.get("code_reviews").and_then(Value::as_array) else {
        return Vec::new();
    };
    reviews
        .iter()
        .filter(|r| r.get("merged").and_then(Value::as_bool) != Some(true))
        .filter(|r| {
            r.get("state")
                .and_then(Value::as_str)
                .is_none_or(|s| !matches!(s.to_ascii_lowercase().as_str(), "closed" | "merged"))
        })
        .filter_map(|r| r.get("url").and_then(Value::as_str))
        .filter(|u| is_github_pr_url(u))
        .map(str::to_owned)
        .collect()
}

fn is_github_pr_url(url: &str) -> bool {
    url.starts_with("https://github.com/") && url.contains("/pull/")
}

/// The live status of one pull request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrStatus {
    pub url: String,
    pub open: bool,
    pub draft: bool,
}

/// The pull request operations this module needs; `gh` in production.
pub trait GhPrs {
    /// The URL of the current branch's open pull request, if any.
    fn current_branch_pr(&self) -> Option<String>;
    /// The live status of the pull request at `url`.
    fn view(&self, url: &str) -> Result<PrStatus, String>;
    /// Mark the pull request at `url` ready for review.
    fn ready(&self, url: &str) -> Result<(), String>;
}

/// The run's open draft pull requests: attached ones first, then the
/// current branch's, each URL once. Lookups that fail become notes.
pub fn open_drafts(gh: &dyn GhPrs, issue: Option<&Value>) -> (Vec<String>, Vec<String>) {
    let mut candidates: Vec<String> = issue.map(attached_pr_urls).unwrap_or_default();
    if let Some(url) = gh.current_branch_pr() {
        candidates.push(url);
    }
    let mut seen = std::collections::HashSet::new();
    let mut drafts = Vec::new();
    let mut notes = Vec::new();
    for url in candidates {
        let key = url.trim_end_matches('/').to_owned();
        if !seen.insert(key) {
            continue;
        }
        match gh.view(&url) {
            Ok(status) if status.open && status.draft => drafts.push(status.url),
            Ok(_) => {}
            Err(e) => notes.push(format!("could not read pull request {url}: {e}")),
        }
    }
    (drafts, notes)
}

/// The paragraph appended to the finish comment when drafts stay drafts.
pub fn draft_reason(drafts: &[String], result_wire: &str, to: &str) -> String {
    let why = match result_wire {
        "progressed" => "the run stopped with work still to do in this stage",
        "waiting_on_external" => "the run is waiting on checks, a merge or another issue",
        "waiting_on_human" => "the run is waiting on an answer from a person",
        "blocked" => "the run is blocked until a person acts",
        _ => "the issue did not move to review, test or completion",
    };
    let list = drafts
        .iter()
        .map(|u| format!("- {u}"))
        .collect::<Vec<_>>()
        .join("\n");
    let noun = if drafts.len() == 1 {
        "This pull request stays a draft"
    } else {
        "These pull requests stay drafts"
    };
    format!(
        "{noun}: {why} (finished as `{result_wire}` in {}).\n\n{list}",
        to.trim()
    )
}

/// The finish comment with the draft reason appended. `None` when the run
/// sent no comment: a finish that says nothing (a timer tick where nothing
/// changed) must not start posting a comment on every tick.
pub fn with_draft_reason(comment: Option<String>, reason: &str) -> Option<String> {
    comment
        .filter(|c| !c.trim().is_empty())
        .map(|c| format!("{}\n\n{reason}\n", c.trim_end()))
}

/// Mark each draft ready; returns one line per pull request.
pub fn mark_ready(gh: &dyn GhPrs, drafts: &[String]) -> Vec<String> {
    drafts
        .iter()
        .map(|url| match gh.ready(url) {
            Ok(()) => format!("marked pull request ready for review: {url}"),
            Err(e) => format!("could not mark pull request {url} ready for review: {e}"),
        })
        .collect()
}

/// What `run finish` does with the run's drafts.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Plan {
    /// The comment to send with the finish: the run's own, with the draft
    /// reason appended when drafts stay drafts.
    pub comment: Option<String>,
    /// Drafts to mark ready once the server has accepted the finish.
    pub to_ready: Vec<String>,
    /// Lines for stderr (lookups that failed).
    pub notes: Vec<String>,
}

/// Decide, before the finish request, what happens to the run's drafts.
/// `target_group` is the group of the `--to` state (`None` when unknown,
/// which never marks anything ready).
pub fn plan(
    gh: &dyn GhPrs,
    enabled: bool,
    result_wire: &str,
    to: &str,
    target_group: Option<&str>,
    issue: Option<&Value>,
    comment: Option<String>,
) -> Plan {
    if !enabled {
        return Plan {
            comment,
            ..Plan::default()
        };
    }
    let (drafts, notes) = open_drafts(gh, issue);
    if should_mark_ready(result_wire, target_group) {
        return Plan {
            comment,
            to_ready: drafts,
            notes,
        };
    }
    let mut notes = notes;
    let comment = if drafts.is_empty() {
        comment
    } else {
        let reason = draft_reason(&drafts, result_wire, to);
        match with_draft_reason(comment, &reason) {
            Some(c) => Some(c),
            None => {
                notes.push(format!("no finish comment, so not posted: {reason}"));
                None
            }
        }
    };
    Plan {
        comment,
        to_ready: Vec::new(),
        notes,
    }
}

/// [`GhPrs`] through the GitHub CLI, run in the agent's working directory.
pub struct GhCli;

impl GhCli {
    fn run(args: &[&str]) -> Result<String, String> {
        let out = Command::new("gh")
            .args(args)
            .env("GH_PROMPT_DISABLED", "1")
            .output()
            .map_err(|e| format!("gh: {e}"))?;
        if out.status.success() {
            Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
        } else {
            let err = String::from_utf8_lossy(&out.stderr).trim().to_owned();
            Err(if err.is_empty() {
                format!("gh exited with {}", out.status)
            } else {
                err
            })
        }
    }
}

impl GhPrs for GhCli {
    fn current_branch_pr(&self) -> Option<String> {
        let branch = Command::new("git")
            .args(["rev-parse", "--abbrev-ref", "HEAD"])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
            .filter(|b| !b.is_empty() && b != "HEAD")?;
        Self::run(&[
            "pr", "list", "--head", &branch, "--state", "open", "--json", "url", "-q", ".[0].url",
        ])
        .ok()
        .filter(|u| !u.is_empty())
    }

    fn view(&self, url: &str) -> Result<PrStatus, String> {
        let raw = Self::run(&["pr", "view", url, "--json", "url,state,isDraft"])?;
        let v: Value = serde_json::from_str(&raw).map_err(|e| format!("gh pr view: {e}"))?;
        Ok(PrStatus {
            url: v
                .get("url")
                .and_then(Value::as_str)
                .unwrap_or(url)
                .to_owned(),
            open: v.get("state").and_then(Value::as_str) == Some("OPEN"),
            draft: v.get("isDraft").and_then(Value::as_bool) == Some(true),
        })
    }

    fn ready(&self, url: &str) -> Result<(), String> {
        Self::run(&["pr", "ready", url]).map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::cell::RefCell;
    use std::collections::HashMap;

    /// A fake GitHub: pull request URL → (open, draft); records `ready`.
    #[derive(Default)]
    pub struct FakeGh {
        pub prs: RefCell<HashMap<String, (bool, bool)>>,
        pub branch_pr: Option<String>,
        pub readied: RefCell<Vec<String>>,
    }

    impl FakeGh {
        fn with(prs: &[(&str, bool, bool)], branch_pr: Option<&str>) -> Self {
            Self {
                prs: RefCell::new(
                    prs.iter()
                        .map(|(u, o, d)| ((*u).to_owned(), (*o, *d)))
                        .collect(),
                ),
                branch_pr: branch_pr.map(str::to_owned),
                readied: RefCell::default(),
            }
        }
        fn is_draft(&self, url: &str) -> bool {
            self.prs.borrow()[url].1
        }
    }

    impl GhPrs for FakeGh {
        fn current_branch_pr(&self) -> Option<String> {
            self.branch_pr.clone()
        }
        fn view(&self, url: &str) -> Result<PrStatus, String> {
            let (open, draft) = *self.prs.borrow().get(url).ok_or("not found")?;
            Ok(PrStatus {
                url: url.to_owned(),
                open,
                draft,
            })
        }
        fn ready(&self, url: &str) -> Result<(), String> {
            self.readied.borrow_mut().push(url.to_owned());
            if let Some(pr) = self.prs.borrow_mut().get_mut(url) {
                pr.1 = false;
            }
            Ok(())
        }
    }

    const PR1: &str = "https://github.com/o/r/pull/1";
    const PR2: &str = "https://github.com/o/r/pull/2";

    fn states() -> Value {
        json!({"count": 4, "results": [
            {"id": "a", "name": "In Progress", "group": "started"},
            {"id": "b", "name": "In Review", "group": "review"},
            {"id": "c", "name": "Done", "group": "completed"},
            {"id": "d", "name": "In Test", "group": "test"},
        ]})
    }

    fn issue_with(reviews: Value) -> Value {
        json!({"id": "i", "code_reviews": reviews})
    }

    /// What `run finish` does with the drafts: plan, then (the server
    /// having accepted the finish) mark ready. Returns the comment sent.
    fn settle(gh: &FakeGh, enabled: bool, result: &str, to: &str, issue: &Value) -> Option<String> {
        settle_with(gh, enabled, result, to, issue, Some("Run note."))
    }

    fn settle_with(
        gh: &FakeGh,
        enabled: bool,
        result: &str,
        to: &str,
        issue: &Value,
        comment: Option<&str>,
    ) -> Option<String> {
        let p = plan(
            gh,
            enabled,
            result,
            to,
            state_group(&states(), to),
            Some(issue),
            comment.map(str::to_owned),
        );
        mark_ready(gh, &p.to_ready);
        p.comment
    }

    #[test]
    fn done_into_completed_leaves_the_pr_non_draft() {
        let gh = FakeGh::with(&[(PR1, true, true)], Some(PR1));
        let issue = issue_with(json!([{"url": PR1, "state": "open", "draft": true}]));
        assert_eq!(
            settle(&gh, true, "done", "Done", &issue).as_deref(),
            Some("Run note.")
        );
        assert!(!gh.is_draft(PR1));
        assert_eq!(*gh.readied.borrow(), vec![PR1.to_owned()]);
    }

    #[test]
    fn done_into_review_or_test_marks_every_attached_draft_ready() {
        for to in ["In Review", "in test "] {
            let gh = FakeGh::with(&[(PR1, true, true), (PR2, true, true)], None);
            let issue = issue_with(json!([{"url": PR1}, {"url": PR2}]));
            settle(&gh, true, "done", to, &issue);
            assert!(!gh.is_draft(PR1) && !gh.is_draft(PR2), "{to}");
        }
    }

    #[test]
    fn incomplete_or_waiting_runs_keep_the_draft_and_say_why() {
        for result in [
            "progressed",
            "waiting_on_external",
            "waiting_on_human",
            "blocked",
        ] {
            let gh = FakeGh::with(&[(PR1, true, true)], Some(PR1));
            let issue = issue_with(json!([]));
            let comment = settle(&gh, true, result, "In Progress", &issue).expect(result);
            assert!(gh.is_draft(PR1), "{result}");
            assert!(gh.readied.borrow().is_empty(), "{result}");
            assert!(comment.contains(PR1), "{comment}");
            assert!(comment.contains(&format!("`{result}`")), "{comment}");
        }
        let gh = FakeGh::with(&[(PR1, true, true)], Some(PR1));
        let comment = settle(
            &gh,
            true,
            "waiting_on_external",
            "In Progress",
            &issue_with(json!([])),
        )
        .unwrap();
        assert!(comment.contains("waiting on checks, a merge or another issue"));
    }

    #[test]
    fn done_back_to_an_earlier_stage_keeps_the_draft() {
        let gh = FakeGh::with(&[(PR1, true, true)], Some(PR1));
        let comment = settle(&gh, true, "done", "In Progress", &issue_with(json!([]))).unwrap();
        assert!(gh.is_draft(PR1));
        assert!(comment.contains("did not move to review, test or completion"));
    }

    #[test]
    fn an_active_run_never_touches_its_draft() {
        // A run is active until `run finish`; the only path that marks a
        // pull request ready needs a finished result and a target state.
        let gh = FakeGh::with(&[(PR1, true, true)], Some(PR1));
        let (drafts, _) = open_drafts(&gh, None);
        assert_eq!(drafts, vec![PR1.to_owned()]);
        assert!(!should_mark_ready("progressed", Some("started")));
        assert!(!should_mark_ready("done", None));
        assert!(gh.is_draft(PR1));
        assert!(gh.readied.borrow().is_empty());
    }

    #[test]
    fn the_setting_turns_auto_ready_off() {
        let gh = FakeGh::with(&[(PR1, true, true)], Some(PR1));
        let issue = issue_with(json!([{"url": PR1}]));
        assert_eq!(
            settle(&gh, false, "done", "Done", &issue).as_deref(),
            Some("Run note.")
        );
        assert!(gh.is_draft(PR1));
        assert_eq!(
            settle(&gh, false, "progressed", "In Progress", &issue).as_deref(),
            Some("Run note.")
        );
        for off in ["0", "false", " OFF ", "no"] {
            assert!(!enabled_from_env(Some(off)), "{off}");
        }
        for on in [None, Some("1"), Some("true"), Some("")] {
            assert!(enabled_from_env(on), "{on:?}");
        }
    }

    #[test]
    fn only_open_drafts_are_touched_and_each_url_once() {
        let gh = FakeGh::with(
            &[
                (PR1, true, true),
                (PR2, true, false),
                ("https://github.com/o/r/pull/3", false, true),
            ],
            Some(PR1),
        );
        let issue = issue_with(json!([
            {"url": PR1}, {"url": PR2}, {"url": "https://github.com/o/r/pull/3"},
            {"url": "https://github.com/o/r/pull/4", "merged": true},
            {"url": "https://github.com/o/r/pull/5", "state": "closed"},
            {"url": "https://gitlab.com/o/r/-/merge_requests/6"},
        ]));
        let (drafts, notes) = open_drafts(&gh, Some(&issue));
        assert_eq!(drafts, vec![PR1.to_owned()]);
        assert!(notes.is_empty(), "{notes:?}");
    }

    #[test]
    fn a_failing_lookup_is_a_note_not_an_error() {
        let gh = FakeGh::with(&[], None);
        let (drafts, notes) = open_drafts(&gh, Some(&issue_with(json!([{"url": PR1}]))));
        assert!(drafts.is_empty());
        assert_eq!(notes.len(), 1);
    }

    #[test]
    fn the_reason_is_appended_to_the_run_comment() {
        let reason = draft_reason(&[PR1.to_owned(), PR2.to_owned()], "blocked", "Todo");
        assert!(reason.starts_with("These pull requests stay drafts: the run is blocked"));
        let c = with_draft_reason(Some("Need access.\n".into()), &reason).unwrap();
        assert!(c.starts_with("Need access.\n\nThese pull requests"));
        assert!(c.contains(&format!("- {PR1}\n- {PR2}")));
    }

    #[test]
    fn a_silent_finish_posts_no_comment_but_keeps_the_draft() {
        // A timer tick that sends no comment must not post one each tick.
        let gh = FakeGh::with(&[(PR1, true, true)], Some(PR1));
        let issue = issue_with(json!([]));
        let p = plan(
            &gh,
            true,
            "waiting_on_external",
            "In Review",
            state_group(&states(), "In Review"),
            Some(&issue),
            None,
        );
        assert_eq!(p.comment, None);
        assert!(p.to_ready.is_empty());
        assert!(p.notes.iter().any(|n| n.contains(PR1)), "{:?}", p.notes);
    }

    #[test]
    fn state_group_accepts_a_bare_list_and_unknown_names() {
        let bare = json!([{"name": "Done", "group": "completed"}]);
        assert_eq!(state_group(&bare, " done"), Some("completed"));
        assert_eq!(state_group(&states(), "Nope"), None);
    }
}
